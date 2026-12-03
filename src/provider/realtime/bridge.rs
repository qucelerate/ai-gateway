//! A realtime session to a provider that speaks another protocol than
//! OpenAI's (Gemini Live, Amazon Nova Sonic), presented to the session as a
//! [`RealtimeConnection`] speaking OpenAI's GA events.
//!
//! One task per session reads the client's events (from the session) and
//! the provider's, and runs each through a [`Translator`]. Every queue is
//! bounded: events for the session wait in a channel and a short queue, and
//! while that queue is full the task reads neither side, so a session that
//! stops reading holds the provider back rather than the gateway's memory
//! growing. Every write to the provider waits at most
//! [`SOCKET_WRITE_TIMEOUT`]. When the session closes or drops its ends, the
//! provider's side is told (the translator's farewell) and closed; when the
//! provider's side ends or fails, the session gets the close or the error
//! after the events before it.

use std::{collections::VecDeque, time::Duration};

use futures::{Sink, SinkExt, Stream, StreamExt};
use serde_json::Value;
use tokio::time::Instant;

use super::{RealtimeConnection, RealtimeFrame};
use crate::domain::inference::{ProviderError, ProviderErrorCategory};

/// The longest one write to the provider may wait, as the session's own
/// writes (`application::realtime::SOCKET_WRITE_TIMEOUT`).
const SOCKET_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a closing session waits for the provider to end its side.
const CLOSE_GRACE: Duration = Duration::from_secs(2);
/// Client events the session may have sent and the task not yet read.
const CLIENT_CHANNEL: usize = 16;
/// Events for the session the task has sent and the session not yet read.
const SESSION_CHANNEL: usize = 64;
/// Events for the session translated and not yet sent: past this, the task
/// stops reading the client's events until the session reads.
const MAX_QUEUED: usize = 256;

/// What the provider sent: an event, or the end of its session.
#[derive(Debug)]
pub(crate) enum Inbound {
    Event(Value),
    Closed(Option<(u16, String)>),
}

/// What translating one event makes: events for the client (GA JSON), and
/// messages for the provider; or a failure that ends the session.
#[derive(Debug, Default)]
pub(crate) struct Outbox {
    pub client: Vec<String>,
    pub upstream: Vec<Value>,
    pub failure: Option<ProviderError>,
}

/// One session's translation between OpenAI's GA events and a provider's
/// protocol.
pub(crate) trait Translator: Send + 'static {
    /// The events the client gets as the session opens (`session.created`).
    fn opened(&mut self, out: &mut Outbox);
    /// A client event (already checked by the session).
    fn client_event(&mut self, text: &str, out: &mut Outbox);
    /// A provider message.
    fn upstream_event(&mut self, event: Value, out: &mut Outbox);
    /// When [`Translator::on_deadline`] is due.
    fn deadline(&self) -> Option<Instant>;
    fn on_deadline(&mut self, out: &mut Outbox);
    /// The session is closing: the provider's farewell messages.
    fn closing(&mut self, out: &mut Outbox);
    /// The provider's session ended.
    fn upstream_closed(&mut self, out: &mut Outbox);
}

/// The session's side of a translated provider session: `translator` between
/// it and the provider's `sink` and `stream`, on a task of its own.
pub(crate) fn bridge<T, Si, St>(
    provider: &'static str,
    translator: T,
    sink: Si,
    stream: St,
    provider_request_id: Option<String>,
) -> RealtimeConnection
where
    T: Translator,
    Si: Sink<Value, Error = ProviderError> + Send + Unpin + 'static,
    St: Stream<Item = Result<Inbound, ProviderError>> + Send + Unpin + 'static,
{
    let (client_tx, client_rx) = futures::channel::mpsc::channel::<RealtimeFrame>(CLIENT_CHANNEL);
    let (session_tx, session_rx) =
        tokio::sync::mpsc::channel::<Result<RealtimeFrame, ProviderError>>(SESSION_CHANNEL);
    tokio::spawn(run(
        provider, translator, sink, stream, client_rx, session_tx,
    ));
    let receiver = futures::stream::unfold(session_rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    RealtimeConnection {
        sender: Box::pin(client_tx.sink_map_err(move |_| {
            ProviderError::new(ProviderErrorCategory::Unavailable).with_provider(provider)
        })),
        receiver: Box::pin(receiver),
        dialect: crate::domain::realtime::Dialect::Ga,
        provider_request_id,
    }
}

struct Task<Si> {
    provider: &'static str,
    sink: Si,
    queued: VecDeque<Result<RealtimeFrame, ProviderError>>,
    /// The provider's side ended or failed: nothing more is written to it
    /// or read from it, and the task ends once the queue is sent.
    upstream_done: bool,
}

impl<Si> Task<Si>
where
    Si: Sink<Value, Error = ProviderError> + Unpin,
{
    /// Queues `out`'s client events and writes its provider messages, each
    /// write bounded; a failure queues the error and ends the provider's
    /// side.
    async fn dispatch(&mut self, out: &mut Outbox) {
        self.queued.extend(
            out.client
                .drain(..)
                .map(|text| Ok(RealtimeFrame::Text(text))),
        );
        for message in out.upstream.drain(..) {
            if self.upstream_done {
                break;
            }
            let sent = tokio::time::timeout(SOCKET_WRITE_TIMEOUT, self.sink.send(message)).await;
            if !matches!(sent, Ok(Ok(()))) {
                self.fail(
                    ProviderError::new(ProviderErrorCategory::Unavailable)
                        .with_provider(self.provider),
                );
            }
        }
        if let Some(failure) = out.failure.take() {
            self.fail(failure);
        }
    }

    fn fail(&mut self, error: ProviderError) {
        if !self.upstream_done {
            self.queued.push_back(Err(error));
            self.upstream_done = true;
        }
    }
}

async fn run<T, Si, St>(
    provider: &'static str,
    mut translator: T,
    sink: Si,
    mut stream: St,
    mut client_rx: futures::channel::mpsc::Receiver<RealtimeFrame>,
    session_tx: tokio::sync::mpsc::Sender<Result<RealtimeFrame, ProviderError>>,
) where
    T: Translator,
    Si: Sink<Value, Error = ProviderError> + Unpin,
    St: Stream<Item = Result<Inbound, ProviderError>> + Unpin,
{
    let mut task = Task {
        provider,
        sink,
        queued: VecDeque::new(),
        upstream_done: false,
    };
    let mut out = Outbox::default();
    translator.opened(&mut out);
    task.dispatch(&mut out).await;
    let mut client_open = true;
    while client_open && !(task.upstream_done && task.queued.is_empty()) {
        let deadline = translator.deadline().filter(|_| !task.upstream_done);
        let read_client = task.upstream_done || task.queued.len() < MAX_QUEUED;
        tokio::select! {
            biased;
            permit = session_tx.reserve(), if !task.queued.is_empty() => match permit {
                Ok(permit) => {
                    if let Some(item) = task.queued.pop_front() {
                        permit.send(item);
                    }
                }
                // The session dropped its end.
                Err(_) => client_open = false,
            },
            frame = client_rx.next(), if read_client => match frame {
                // After the provider's side ended, the session's events
                // are read only so it never waits on this task.
                Some(RealtimeFrame::Text(_)) if task.upstream_done => {}
                Some(RealtimeFrame::Text(text)) => {
                    translator.client_event(&text, &mut out);
                    task.dispatch(&mut out).await;
                }
                Some(RealtimeFrame::Close(_)) | None => client_open = false,
            },
            inbound = stream.next(), if !task.upstream_done && task.queued.is_empty() => match inbound {
                Some(Ok(Inbound::Event(event))) => {
                    translator.upstream_event(event, &mut out);
                    task.dispatch(&mut out).await;
                }
                Some(Ok(Inbound::Closed(close))) => {
                    translator.upstream_closed(&mut out);
                    task.dispatch(&mut out).await;
                    if !task.upstream_done {
                        task.queued.push_back(Ok(RealtimeFrame::Close(close)));
                        task.upstream_done = true;
                    }
                }
                None => {
                    translator.upstream_closed(&mut out);
                    task.dispatch(&mut out).await;
                    if !task.upstream_done {
                        task.queued.push_back(Ok(RealtimeFrame::Close(None)));
                        task.upstream_done = true;
                    }
                }
                Some(Err(error)) => {
                    translator.upstream_closed(&mut out);
                    out.upstream.clear();
                    task.dispatch(&mut out).await;
                    task.fail(error);
                }
            },
            () = sleep_until(deadline), if deadline.is_some() => {
                translator.on_deadline(&mut out);
                task.dispatch(&mut out).await;
            }
        }
    }
    let farewell = !client_open && !task.upstream_done;
    if farewell {
        // The session is over: the provider is told, and its side closed.
        translator.closing(&mut out);
        out.client.clear();
        task.dispatch(&mut out).await;
    }
    let _ = tokio::time::timeout(SOCKET_WRITE_TIMEOUT, task.sink.close()).await;
    if farewell && !task.upstream_done {
        // The provider's own end, briefly, so what was sent arrives before
        // the connection is dropped; what it says is no one's now.
        let _ = tokio::time::timeout(CLOSE_GRACE, async {
            while let Some(Ok(Inbound::Event(_))) = stream.next().await {}
        })
        .await;
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    /// Echoes each client event's type to the provider and each provider
    /// event to the client; says goodbye on closing.
    struct Echo;

    impl Translator for Echo {
        fn opened(&mut self, out: &mut Outbox) {
            out.client
                .push(json!({"type": "session.created"}).to_string());
        }
        fn client_event(&mut self, text: &str, out: &mut Outbox) {
            let event: Value = serde_json::from_str(text).unwrap();
            out.upstream.push(json!({"seen": event["type"]}));
        }
        fn upstream_event(&mut self, event: Value, out: &mut Outbox) {
            out.client.push(event.to_string());
        }
        fn deadline(&self) -> Option<Instant> {
            None
        }
        fn on_deadline(&mut self, _: &mut Outbox) {}
        fn closing(&mut self, out: &mut Outbox) {
            out.upstream.push(json!({"bye": true}));
        }
        fn upstream_closed(&mut self, _: &mut Outbox) {}
    }

    type Provider = (
        Arc<Mutex<Vec<Value>>>,
        futures::channel::mpsc::Sender<Result<Inbound, ProviderError>>,
        RealtimeConnection,
    );

    fn connection() -> Provider {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = sent.clone();
        let sink = futures::sink::unfold((), move |(), value: Value| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(value);
                Ok::<_, ProviderError>(())
            }
        });
        let (tx, rx) = futures::channel::mpsc::channel(4);
        let connection = bridge("test", Echo, Box::pin(sink), rx, None);
        (sent, tx, connection)
    }

    async fn next(connection: &mut RealtimeConnection) -> RealtimeFrame {
        tokio::time::timeout(Duration::from_secs(5), connection.receiver.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn events_are_translated_both_ways_and_the_close_said_goodbye() {
        let (sent, mut provider, mut connection) = connection();
        assert_eq!(
            next(&mut connection).await,
            RealtimeFrame::Text(json!({"type": "session.created"}).to_string())
        );
        connection
            .sender
            .send(RealtimeFrame::Text(json!({"type": "x"}).to_string()))
            .await
            .unwrap();
        provider
            .send(Ok(Inbound::Event(json!({"type": "y"}))))
            .await
            .unwrap();
        assert_eq!(
            next(&mut connection).await,
            RealtimeFrame::Text(json!({"type": "y"}).to_string())
        );
        connection
            .sender
            .send(RealtimeFrame::Close(None))
            .await
            .unwrap();
        for _ in 0..100 {
            if sent.lock().unwrap().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            *sent.lock().unwrap(),
            vec![json!({"seen": "x"}), json!({"bye": true})]
        );
    }

    #[tokio::test]
    async fn the_providers_end_reaches_the_session_after_its_events() {
        let (_, mut provider, mut connection) = connection();
        next(&mut connection).await;
        provider
            .send(Ok(Inbound::Event(json!({"type": "last"}))))
            .await
            .unwrap();
        provider
            .send(Err(ProviderError::new(
                ProviderErrorCategory::Authorization,
            )))
            .await
            .unwrap();
        assert_eq!(
            next(&mut connection).await,
            RealtimeFrame::Text(json!({"type": "last"}).to_string())
        );
        let error = connection.receiver.next().await.unwrap().unwrap_err();
        assert_eq!(error.category(), ProviderErrorCategory::Authorization);
        assert!(connection.receiver.next().await.is_none());
        // Writes after the end fail rather than wait.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            connection
                .sender
                .send(RealtimeFrame::Text("{}".into()))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_session_that_drops_its_ends_closes_the_providers() {
        let (sent, _provider, connection) = connection();
        drop(connection);
        for _ in 0..100 {
            if !sent.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(*sent.lock().unwrap(), vec![json!({"bye": true})]);
    }
}
