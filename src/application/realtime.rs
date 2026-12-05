//! Realtime voice sessions (D-039): one client WebSocket relayed to one
//! provider WebSocket, every event read on the way.
//!
//! A session holds two kinds of reservation. Its own (response 0) holds
//! nothing; it is admitted as one request when the session opens and stays
//! in flight until the session ends, however it ends, so the session keeps
//! one concurrency slot throughout. Each response (1, 2, ...) is held before
//! it starts: the route's output cap in full and the conversation's input
//! so far, no more than the route's per-response input bound. The first is
//! taken before the session opens; a response spends the one held when it
//! starts, and the next is taken as soon as it settles. A client's
//! `response.create`, and the provider's `response.created` (server-side
//! turn detection), wait for the held one, grown in place when the
//! conversation outgrew it: only what the growth adds is checked against
//! budgets and token limits. Each `response.done` settles its response with
//! the usage it reports; one that reports none, or that the session's end
//! cuts off, settles unknown and is reconciled. When a budget or rate limit
//! refuses the next response, the client gets an `error` event and the
//! session closes (1008) and the provider's is cancelled.
//!
//! Every socket write waits at most [`SOCKET_WRITE_TIMEOUT`], and never
//! past the session's end: a peer that stops reading ends the session. What
//! the session holds is settled or released before the farewell frames are
//! written, and, should the session's task be dropped, by a task of its
//! own.
//!
//! Transport-agnostic: the client side is a sink and a stream of
//! [`RealtimeFrame`]s.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use futures::{Sink, SinkExt, Stream, StreamExt};
use serde_json::json;
use uuid::Uuid;

use super::{
    accounting::{AccountingService, AccountingServiceError},
    inference::{InferenceFacade, InferenceFacadeError, PublicOperation},
    trace_capture::Capture,
};
use crate::{
    domain::{
        accounting::Reservation,
        catalog::RealtimeLimits,
        identity::VerifiedIdentity,
        inference::{
            AudioCounters, CorrelationId, InferenceContext, ProviderError, TokenCounter, Usage,
        },
        model_card::{RequestTimings, millis},
        realtime::{
            self as protocol, CLOSE_ERROR, CLOSE_NORMAL, CLOSE_POLICY, Conversation, Dialect,
            ServerEvent, SessionRules, codes,
        },
    },
    provider::realtime::{RealtimeConnection, RealtimeFrame},
};

/// How long past the session's end its reservations live, so a held one
/// never expires while the session may still use it.
const RESERVATION_GRACE: Duration = Duration::from_secs(120);

/// The longest one write to either socket may wait for its peer to take
/// the frame. Five seconds: far longer than a reading peer needs for an
/// event (they are at most 1 MiB), short enough that one that stopped
/// reading neither holds the session's budget nor keeps it past its end.
/// A write that waits longer ends the session.
pub const SOCKET_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// What a refusal of the next response says to the client: the gateway's
/// code and why, as the HTTP problem would.
pub type RefusalText = Box<dyn Fn(InferenceFacadeError) -> (String, String) + Send + Sync>;

/// An opened session, its first response held and the provider connected,
/// ready to relay. Dropped before it ends (its task cancelled), what it
/// holds is settled and released by a task of its own.
pub struct RealtimeSession {
    accounting: AccountingService,
    identity: VerifiedIdentity,
    context: InferenceContext,
    session_id: Uuid,
    rules: SessionRules,
    limits: RealtimeLimits,
    started: Instant,
    upstream: RealtimeConnection,
    /// The session's own reservation (response 0): its one request and
    /// concurrency slot, released when the session ends.
    own: Option<Reservation>,
    /// The hold for the next response.
    next: Option<Held>,
    /// How many responses have started; the next is this plus one. Traces
    /// and the reservations' `realtime_response` number responses so,
    /// as Voice mode does.
    responses: u32,
    conversation: Conversation,
    /// The responses under way, oldest first.
    active: VecDeque<Active>,
    /// The user's speech since the last response started, for its trace.
    transcripts: Vec<String>,
}

/// The hold for the next response: its reservation (keyed by the
/// response's number, grown in place) and the input it covers.
struct Held {
    reservation: Reservation,
    response: u32,
    input_bound: u64,
}

struct Active {
    response_id: Option<String>,
    reservation: Reservation,
    started: Instant,
    first_event: Option<(Instant, DateTime<Utc>)>,
    capture: Option<Capture>,
}

/// How a session ended, for the transport's log and tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionEnd {
    ClientClosed,
    /// The client stopped reading: a write to it waited longer than
    /// [`SOCKET_WRITE_TIMEOUT`].
    ClientStalled,
    ProviderClosed,
    /// The provider's socket failed, or stopped reading.
    ProviderFailed,
    Expired,
    Refused,
}

/// What is written to each peer once the session's holds are settled.
#[derive(Default)]
struct Farewell {
    client: Vec<RealtimeFrame>,
    upstream: Vec<RealtimeFrame>,
}

/// Why a socket write failed.
enum WriteError {
    /// The peer's socket is closed or failed.
    Closed,
    /// The peer took nothing for [`SOCKET_WRITE_TIMEOUT`].
    Stalled,
    /// The session reached its end while the write waited.
    Expired,
}

/// Writes `frame` to `sink`, waiting at most [`SOCKET_WRITE_TIMEOUT`] and
/// never past `deadline`.
async fn write<S>(
    sink: &mut S,
    frame: RealtimeFrame,
    deadline: Option<tokio::time::Instant>,
) -> Result<(), WriteError>
where
    S: Sink<RealtimeFrame> + Unpin,
{
    let limit = tokio::time::Instant::now() + SOCKET_WRITE_TIMEOUT;
    let (until, expires) = match deadline {
        Some(deadline) if deadline <= limit => (deadline, true),
        _ => (limit, false),
    };
    match tokio::time::timeout_at(until, sink.send(frame)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err(WriteError::Closed),
        Err(_) if expires => Err(WriteError::Expired),
        Err(_) => Err(WriteError::Stalled),
    }
}

/// Writes `frames` and then closes `sink`, each bounded; the first that
/// fails ends it.
async fn write_all<S>(sink: &mut S, frames: Vec<RealtimeFrame>)
where
    S: Sink<RealtimeFrame> + Unpin,
{
    for frame in frames {
        if write(sink, frame, None).await.is_err() {
            return;
        }
    }
    let _ = tokio::time::timeout(SOCKET_WRITE_TIMEOUT, sink.close()).await;
}

impl InferenceFacade {
    /// Whether `alias` has a realtime route `identity` may open sessions on
    /// (D-039), as a client secret for it is minted. Nothing is held.
    pub async fn realtime_route(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
    ) -> Result<(), InferenceFacadeError> {
        let resolved = self
            .resolve(identity, alias, PublicOperation::Realtime, None)
            .await?;
        if !identity.scopes.contains(&resolved.alias.capability) {
            return Err(InferenceFacadeError::InsufficientScope);
        }
        Ok(())
    }

    /// Opens a realtime session on `alias` (D-039): resolves its route,
    /// holds the session (admitted as one request) and its first response,
    /// connects to the provider and holds its output to the route's cap.
    /// Before the WebSocket upgrade, so every refusal is an ordinary HTTP
    /// problem.
    pub async fn open_realtime(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
        correlation_id: CorrelationId,
    ) -> Result<RealtimeSession, InferenceFacadeError> {
        let session_id = Uuid::new_v4();
        let key = format!("realtime:{session_id}");
        let resolved = self
            .resolve(identity, alias, PublicOperation::Realtime, None)
            .await?;
        // The route's limits hold on every deployment it may reach; a
        // session never fails over once open, so only an open circuit moves
        // it to another before it starts.
        let (limits, tools) = (resolved.alias.realtime, resolved.alias.tools);
        let admitted = self
            .admitted(identity, resolved, correlation_id, &key)
            .await?;
        let (accounting, context) = (admitted.accounting, admitted.context);
        accounting.preflight(&context, None)?;
        let rules = SessionRules {
            output_cap: accounting.max_output_tokens(),
            tools,
            tokens_per_byte: accounting.tokens_per_byte(),
        };
        let mut session = RealtimeSession {
            accounting,
            identity: identity.clone(),
            context,
            session_id,
            rules,
            limits,
            started: Instant::now(),
            upstream: placeholder_connection(),
            own: None,
            next: None,
            responses: 0,
            conversation: Conversation::new(),
            active: VecDeque::new(),
            transcripts: Vec::new(),
        };
        let plan = session.accounting.plan_realtime_session(
            identity,
            &session.context,
            session_id,
            session.reservation_ttl(),
        )?;
        session.own = Some(session.accounting.reserve_realtime(plan).await?);
        if let Err(error) = session.ensure_next().await {
            session.finish().await;
            return Err(error);
        }
        let connected = session
            .accounting
            .provider()
            .connect_realtime(session.context.clone())
            .await;
        let mut upstream = match connected {
            Ok(upstream) => upstream,
            Err(error) => {
                session.refuse_holds(&error).await?;
                return Err(AccountingServiceError::Provider(error).into());
            }
        };
        let cap = protocol::initial_session_update(upstream.dialect, rules.output_cap);
        let sent = tokio::time::timeout(
            SOCKET_WRITE_TIMEOUT,
            upstream.sender.send(RealtimeFrame::Text(cap)),
        )
        .await
        .unwrap_or_else(|_| {
            Err(ProviderError::new(
                crate::domain::inference::ProviderErrorCategory::Timeout,
            ))
        });
        if let Err(error) = sent {
            session.refuse_holds(&error).await?;
            return Err(AccountingServiceError::Provider(error).into());
        }
        session.upstream = upstream;
        session.started = Instant::now();
        Ok(session)
    }
}

/// A connection that carries nothing, until the provider's replaces it.
fn placeholder_connection() -> RealtimeConnection {
    RealtimeConnection {
        sender: Box::pin(futures::sink::drain().sink_map_err(|never| match never {})),
        receiver: Box::pin(futures::stream::empty()),
        dialect: Dialect::Ga,
        provider_request_id: None,
    }
}

impl RealtimeSession {
    /// The session's id, which its reservations' idempotency keys carry.
    pub fn id(&self) -> Uuid {
        self.session_id
    }

    /// The dialect the provider speaks, which the client's events must too.
    pub fn dialect(&self) -> Dialect {
        self.upstream.dialect
    }

    /// How long the session has left before it reaches its longest
    /// duration.
    pub fn time_left(&self) -> Duration {
        self.max_duration().saturating_sub(self.started.elapsed())
    }

    /// How long the session may last.
    fn max_duration(&self) -> Duration {
        Duration::from_secs(u64::from(self.limits.max_session_seconds))
    }

    /// How long a reservation taken now lives: the rest of the session and
    /// a grace.
    fn reservation_ttl(&self) -> Duration {
        self.max_duration()
            .saturating_sub(self.started.elapsed())
            .saturating_add(RESERVATION_GRACE)
    }

    /// Holds the next response, covering the input the conversation holds
    /// now: the hold already taken where it does, else that hold grown in
    /// place (only what it adds checked and charged; refused, it stays as
    /// it was), else a new one.
    async fn ensure_next(&mut self) -> Result<(), InferenceFacadeError> {
        let want = self
            .conversation
            .input_estimate()
            .min(u64::from(self.limits.max_input_tokens));
        if self
            .next
            .as_ref()
            .is_some_and(|held| held.input_bound >= want)
        {
            return Ok(());
        }
        let response = self
            .next
            .as_ref()
            .map_or(self.responses.saturating_add(1), |held| held.response);
        let plan = self.accounting.plan_realtime(
            &self.identity,
            &self.context,
            self.session_id,
            response,
            want,
            self.reservation_ttl(),
        )?;
        match &mut self.next {
            Some(held) => {
                held.reservation = self
                    .accounting
                    .grow_realtime(&held.reservation, plan)
                    .await?;
                held.input_bound = want;
            }
            None => {
                let reservation = self.accounting.reserve_realtime(plan).await?;
                self.next = Some(Held {
                    reservation,
                    response,
                    input_bound: want,
                });
            }
        }
        Ok(())
    }

    /// Releases what a session the provider refused to open holds: each
    /// hold on its own, whether or not the other was released. A hold that
    /// was not stays with the session, whose drop releases it then (as
    /// unused) on a task of its own; the first failure is returned.
    async fn refuse_holds(&mut self, error: &ProviderError) -> Result<(), InferenceFacadeError> {
        let mut failed = None;
        if let Some(held) = self.next.take() {
            if let Err(release) = self
                .accounting
                .realtime_refused(&held.reservation, error)
                .await
            {
                self.next = Some(held);
                failed.get_or_insert(release);
            }
        }
        if let Some(own) = self.own.take() {
            if let Err(release) = self.accounting.realtime_refused(&own, error).await {
                self.own = Some(own);
                failed.get_or_insert(release);
            }
        }
        failed.map_or(Ok(()), |error| Err(error.into()))
    }

    /// Relays the session between `client` and the provider until either
    /// closes or stops reading, the session reaches its longest duration,
    /// or a budget refuses the next response; then settles what it holds,
    /// and only then writes the last frames to each side.
    pub async fn run<S, R>(
        mut self,
        mut client_tx: S,
        mut client_rx: R,
        refusal_text: RefusalText,
    ) -> SessionEnd
    where
        S: Sink<RealtimeFrame> + Unpin + Send,
        R: Stream<Item = RealtimeFrame> + Unpin + Send,
    {
        let deadline = tokio::time::Instant::now()
            + self.max_duration().saturating_sub(self.started.elapsed());
        let expiry = tokio::time::sleep_until(deadline);
        tokio::pin!(expiry);
        let deadline = Some(deadline);
        let (end, farewell) = loop {
            tokio::select! {
                () = &mut expiry => break self.expired(),
                frame = client_rx.next() => match frame {
                    Some(RealtimeFrame::Text(text)) => match self.client_event(&text).await {
                        Ok(Some(text)) => {
                            match write(&mut self.upstream.sender, RealtimeFrame::Text(text), deadline).await {
                                Ok(()) => {}
                                Err(WriteError::Expired) => break self.expired(),
                                Err(WriteError::Closed | WriteError::Stalled) => break self.provider_failed(),
                            }
                        }
                        Ok(None) => {}
                        Err(Refused::Event(refusal)) => {
                            let error = protocol::error_event(
                                refusal.code,
                                &refusal.message,
                                refusal.event_id.as_deref(),
                            );
                            if let Err(error) = write(&mut client_tx, RealtimeFrame::Text(error), deadline).await {
                                break self.client_write_failed(error);
                            }
                        }
                        Err(Refused::Accounting(error)) => break self.refused(&refusal_text, error),
                    },
                    Some(RealtimeFrame::Close(_)) | None => {
                        break (SessionEnd::ClientClosed, Farewell::default());
                    }
                },
                frame = self.upstream.receiver.next() => match frame {
                    Some(Ok(RealtimeFrame::Text(text))) => {
                        if let Err(error) = self.server_event(&text).await {
                            break self.refused(&refusal_text, error);
                        }
                        if let Err(error) = write(&mut client_tx, RealtimeFrame::Text(text), deadline).await {
                            break self.client_write_failed(error);
                        }
                        if let Err(error) = self.after_server_event().await {
                            break self.refused(&refusal_text, error);
                        }
                    }
                    Some(Ok(RealtimeFrame::Close(close))) => {
                        let normal = close.as_ref().is_none_or(|(code, _)| *code == CLOSE_NORMAL);
                        if !normal {
                            break self.provider_failed();
                        }
                        break (
                            SessionEnd::ProviderClosed,
                            Farewell {
                                client: vec![RealtimeFrame::Close(Some((
                                    CLOSE_NORMAL,
                                    "provider closed the session".into(),
                                )))],
                                upstream: Vec::new(),
                            },
                        );
                    }
                    Some(Err(_)) | None => break self.provider_failed(),
                },
            }
        };
        // What the session holds first: neither peer can hold it up.
        self.finish().await;
        let Farewell {
            client,
            mut upstream,
        } = farewell;
        upstream.push(RealtimeFrame::Close(Some((CLOSE_NORMAL, String::new()))));
        tokio::join!(
            write_all(&mut client_tx, client),
            write_all(&mut self.upstream.sender, upstream),
        );
        end
    }

    /// A client event to forward, `None` to drop it, or why it is refused.
    async fn client_event(&mut self, text: &str) -> Result<Option<String>, Refused> {
        let action = protocol::client_event(
            text,
            &self.rules,
            self.upstream.dialect,
            &mut self.conversation,
        )
        .map_err(Refused::Event)?;
        if action.creates_response {
            self.ensure_next().await.map_err(Refused::Accounting)?;
        }
        Ok(Some(action.text))
    }

    /// Acts on a provider event before it is forwarded: a response that
    /// starts takes the held reservation (grown first).
    async fn server_event(&mut self, text: &str) -> Result<(), InferenceFacadeError> {
        match protocol::server_event(text) {
            ServerEvent::ResponseCreated { response_id } => {
                self.ensure_next().await?;
                let held = self.next.take().expect("ensure_next holds a reservation");
                // A response starts: only now is it counted.
                self.responses = held.response;
                self.conversation.response_started();
                let transcripts = std::mem::take(&mut self.transcripts);
                let capture = match self.accounting.capture() {
                    Some(capture) => {
                        let (session_id, response) = (self.session_id, held.response);
                        capture
                            .begin_realtime(&self.identity, || {
                                json!({
                                    "operation": "realtime",
                                    "session_id": session_id,
                                    "response": response,
                                    "input_transcripts": transcripts,
                                })
                            })
                            .await
                    }
                    None => None,
                };
                let mut capture = capture;
                if let Some(capture) = &mut capture {
                    capture.provider_started();
                }
                self.active.push_back(Active {
                    response_id,
                    reservation: held.reservation,
                    started: Instant::now(),
                    first_event: None,
                    capture,
                });
            }
            ServerEvent::ResponseDone {
                response_id,
                status,
                usage,
                transcript,
            } => {
                let position = self
                    .active
                    .iter()
                    .position(|active| active.response_id == response_id)
                    .or_else(|| (!self.active.is_empty()).then_some(0));
                if let Some(active) = position.and_then(|position| self.active.remove(position)) {
                    let counted = usage.and_then(|usage| {
                        self.conversation
                            .response_done(usage.input_tokens, usage.output_tokens);
                        realtime_usage(&usage)
                    });
                    settle(
                        &self.accounting,
                        active,
                        usage,
                        counted,
                        status,
                        transcript,
                        self.upstream.provider_request_id.clone(),
                    )
                    .await;
                }
            }
            ServerEvent::InputTranscript(transcript) => {
                if !transcript.is_empty() {
                    self.transcripts.push(transcript);
                }
            }
            ServerEvent::Other => {
                if let Some(active) = self.active.back_mut() {
                    active
                        .first_event
                        .get_or_insert_with(|| (Instant::now(), Utc::now()));
                }
            }
        }
        Ok(())
    }

    /// After a provider event went to the client: with no response held,
    /// the next is taken now, so one is always held.
    async fn after_server_event(&mut self) -> Result<(), InferenceFacadeError> {
        if self.next.is_none() && self.active.is_empty() {
            self.ensure_next().await?;
        }
        Ok(())
    }

    /// The session reached its longest duration: the client is told and
    /// closed (1000).
    fn expired(&self) -> (SessionEnd, Farewell) {
        let message = format!(
            "the session reached its longest duration, {} seconds",
            self.limits.max_session_seconds
        );
        (
            SessionEnd::Expired,
            Farewell {
                client: vec![
                    RealtimeFrame::Text(protocol::error_event(
                        codes::SESSION_EXPIRED,
                        &message,
                        None,
                    )),
                    RealtimeFrame::Close(Some((CLOSE_NORMAL, "session expired".into()))),
                ],
                upstream: Vec::new(),
            },
        )
    }

    /// A write to the client failed: closed, stopped reading, or the
    /// session's end came while it waited.
    fn client_write_failed(&self, error: WriteError) -> (SessionEnd, Farewell) {
        match error {
            WriteError::Closed => (SessionEnd::ClientClosed, Farewell::default()),
            WriteError::Stalled => (SessionEnd::ClientStalled, Farewell::default()),
            WriteError::Expired => self.expired(),
        }
    }

    /// The provider's socket failed: the client is told and closed (1011).
    fn provider_failed(&self) -> (SessionEnd, Farewell) {
        (
            SessionEnd::ProviderFailed,
            Farewell {
                client: vec![
                    RealtimeFrame::Text(protocol::error_event(
                        codes::PROVIDER_FAILURE,
                        "the provider's realtime session failed",
                        None,
                    )),
                    RealtimeFrame::Close(Some((CLOSE_ERROR, "provider failure".into()))),
                ],
                upstream: Vec::new(),
            },
        )
    }

    /// A budget or limit refused the next response: the client is told and
    /// closed (1008), and the provider's response cancelled.
    fn refused(
        &self,
        refusal_text: &RefusalText,
        error: InferenceFacadeError,
    ) -> (SessionEnd, Farewell) {
        let (code, message) = refusal_text(error);
        (
            SessionEnd::Refused,
            Farewell {
                client: vec![
                    RealtimeFrame::Text(protocol::error_event(&code, &message, None)),
                    RealtimeFrame::Close(Some((CLOSE_POLICY, code))),
                ],
                upstream: vec![RealtimeFrame::Text(
                    json!({"type": "response.cancel", "event_id": "gateway_refused"}).to_string(),
                )],
            },
        )
    }

    /// Ends a session that never ran (its upgrade failed): what it holds is
    /// released and the provider's socket closes.
    pub async fn abandon(mut self) {
        self.finish().await;
        write_all(
            &mut self.upstream.sender,
            vec![RealtimeFrame::Close(Some((CLOSE_NORMAL, String::new())))],
        )
        .await;
    }

    /// Settles what the session still holds: responses cut off settle
    /// unknown; the unused next one and the session's own are released.
    /// On a task of its own, so this future dropped part way (its task
    /// cancelled) leaves the rest to run.
    async fn finish(&mut self) {
        let holdings = self.take_holdings();
        if holdings.is_empty() {
            return;
        }
        if let Err(error) = tokio::spawn(holdings.release()).await {
            tracing::warn!(session_id = %self.session_id, error = %error, "a realtime session's holds were not all released; they expire");
        }
    }

    /// Everything the session holds, taken out of it.
    fn take_holdings(&mut self) -> Holdings {
        Holdings {
            accounting: self.accounting.clone(),
            provider_request_id: self.upstream.provider_request_id.clone(),
            own: self.own.take(),
            next: self.next.take().map(|held| held.reservation),
            active: std::mem::take(&mut self.active),
        }
    }
}

impl Drop for RealtimeSession {
    /// A session dropped before it ended (its task cancelled) still settles
    /// and releases what it holds, on a task of its own.
    fn drop(&mut self) {
        let holdings = self.take_holdings();
        if holdings.is_empty() {
            return;
        }
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(holdings.release());
            }
            Err(_) => {
                tracing::warn!(session_id = %self.session_id, "a dropped realtime session's holds were not released; they expire");
            }
        }
    }
}

/// What a session holds when it ends.
struct Holdings {
    accounting: AccountingService,
    provider_request_id: Option<String>,
    own: Option<Reservation>,
    next: Option<Reservation>,
    active: VecDeque<Active>,
}

impl Holdings {
    fn is_empty(&self) -> bool {
        self.own.is_none() && self.next.is_none() && self.active.is_empty()
    }

    /// Responses cut off settle unknown; the unused hold and the session's
    /// own reservation (its concurrency slot) are released.
    async fn release(mut self) {
        while let Some(active) = self.active.pop_front() {
            settle(
                &self.accounting,
                active,
                None,
                None,
                Some("cut_off".into()),
                String::new(),
                self.provider_request_id.clone(),
            )
            .await;
        }
        for reservation in [self.next.take(), self.own.take()].into_iter().flatten() {
            if let Err(error) = self.accounting.release_realtime_unused(&reservation).await {
                tracing::warn!(error = %error, trace_id = %reservation.trace_id.0, "an unused realtime reservation was not released; it expires");
            }
        }
    }
}

/// Settles `active` with `counted`, or unknown without it, and finishes its
/// trace with `usage`.
async fn settle(
    accounting: &AccountingService,
    active: Active,
    usage: Option<protocol::RealtimeUsage>,
    counted: Option<Usage>,
    status: Option<String>,
    transcript: String,
    provider_request_id: Option<String>,
) {
    let timings = RequestTimings {
        provider_latency_ms: Some(millis(active.started.elapsed())),
        first_event_ms: active
            .first_event
            .map(|(at, _)| millis(at.saturating_duration_since(active.started))),
        finish_reason: status.clone(),
    };
    if let Some(capture) = active.capture {
        capture.finish_realtime(
            active.reservation.trace_id.0,
            Some(json!({
                "status": status,
                "transcript": transcript,
                "usage": usage.map(|usage| json!({
                    "input_tokens": usage.input_tokens,
                    "output_tokens": usage.output_tokens,
                    "cached_tokens": usage.cached_tokens,
                    "input_audio_tokens": usage.input_audio_tokens,
                    "output_audio_tokens": usage.output_audio_tokens,
                })),
            })),
            active.first_event.map(|(_, at)| at),
        );
    }
    if let Err(error) = accounting
        .settle_realtime(&active.reservation, counted, provider_request_id, timings)
        .await
    {
        tracing::warn!(error = %error, trace_id = %active.reservation.trace_id.0, "a realtime response was not settled; it is reconciled");
    }
}

enum Refused {
    Event(protocol::Refusal),
    Accounting(InferenceFacadeError),
}

/// A response's usage as accounting counts it: the uncached audio input
/// and the audio output at their own rates, the rest as text.
fn realtime_usage(usage: &protocol::RealtimeUsage) -> Option<Usage> {
    Usage::complete(
        TokenCounter::exact(usage.input_tokens),
        TokenCounter::exact(usage.output_tokens),
        Some(TokenCounter::exact(usage.cached_tokens)),
        Some(TokenCounter::exact(0)),
        Some(TokenCounter::exact(0)),
    )
    .ok()
    .map(|counted| {
        counted.with_audio(AudioCounters {
            input_tokens: Some(TokenCounter::exact(usage.uncached_audio_input())),
            output_tokens: Some(TokenCounter::exact(usage.output_audio_tokens)),
            ..AudioCounters::default()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_counts_uncached_audio_apart() {
        let usage = realtime_usage(&protocol::RealtimeUsage {
            input_tokens: 100,
            output_tokens: 80,
            cached_tokens: 30,
            input_audio_tokens: 60,
            cached_audio_tokens: 10,
            output_audio_tokens: 60,
        })
        .unwrap();
        assert_eq!(usage.input_tokens().and_then(|c| c.value()), Some(100));
        assert_eq!(
            usage.cached_input_tokens().and_then(|c| c.value()),
            Some(30)
        );
        assert_eq!(usage.audio_input_tokens().and_then(|c| c.value()), Some(50));
        assert_eq!(
            usage.audio_output_tokens().and_then(|c| c.value()),
            Some(60)
        );
    }
}
