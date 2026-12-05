// The MCP gateway (Phase 15, D-043): reaching an organization's MCP servers
// and the admin service that discovers and approves their tools.
//
// Every connection goes through the egress guard (D-009): HTTPS on public
// addresses, or an origin the operator lists in
// `GATEWAY_MCP_PRIVATE_ENDPOINTS`, resolved and pinned per connection so a
// name that later resolves elsewhere is never followed. A server's secret is
// opened from the provider credential store only when connecting, and sent
// only to that server.
//
// Discovery calls the server's `initialize` and every page of `tools/list`
// with no database transaction open: the admin mutation coordinator holds
// the idempotency key first (authorizing the actor before anything is sent
// upstream), and the snapshot is written and audited after. Approval is an
// ordinary audited mutation. Reads need `catalog_read`; both writes need
// `catalog_write`.

use std::{sync::Arc, time::Duration};

use futures::StreamExt;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::application::admin_identities::{MutationOutcome, deterministic_target_id};
use crate::domain::{
    admin::{
        AdminIdempotencyKey, AdminOperation, AdminPermission, AdminScope, IdempotencyResultMetadata,
    },
    audit::{AuditAction, AuditTargetResource},
    credentials::{CredentialCipher, MCP_CREDENTIAL_FAMILY},
    identity::{OrganizationId, UserAccountId},
    mcp::{
        Drift, MAX_SNAPSHOT_TOOLS, McpAuth, Message, PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER,
        SESSION_HEADER, SnapshotTool, SseParser, diff, snapshot_digest,
    },
    version::{IfMatch, VersionConflict},
};
use crate::jobs::egress::{DeliveryPolicy, EgressError, pinned_client};
use crate::persistence::{
    admin::{AdminMutationRequest, AdminStore, AdminStoreError, HoldStart, MutationStart},
    mcp::{Approval, ApprovedSnapshot, McpStore, NewSnapshot, ServerRow, ServerView, Snapshot},
    provider_credentials::ProviderCredentialStore,
};

pub const ROUTE_MCP_SERVERS: &str = "/api/admin/v1/organizations/{org}/catalog/mcp-servers";
pub const ROUTE_MCP_TOOLS: &str =
    "/api/admin/v1/organizations/{org}/catalog/mcp-servers/{server}/tools";
pub const ROUTE_MCP_DISCOVER: &str =
    "/api/admin/v1/organizations/{org}/catalog/mcp-servers/{server}/discover";
pub const ROUTE_MCP_APPROVE: &str =
    "/api/admin/v1/organizations/{org}/catalog/mcp-servers/{server}/approve";

/// How long discovery holds its idempotency key while it calls the server.
const DISCOVERY_HOLD: Duration = Duration::from_secs(300);
/// The most `tools/list` pages discovery reads.
const MAX_LIST_PAGES: usize = 100;

/// The MCP gateway's settings (`GATEWAY_MCP_*`).
#[derive(Clone, Debug)]
pub struct McpSettings {
    /// `GATEWAY_MCP_PRIVATE_ENDPOINTS`: origins (`scheme://host[:port]`) of
    /// servers the gateway may reach over plain HTTP or at private
    /// addresses.
    pub private_origins: Vec<String>,
    /// The largest request body an agent may send.
    pub max_request_bytes: usize,
    /// The largest single message (a JSON body or one SSE event) a server
    /// may answer with.
    pub max_message_bytes: usize,
    /// The most one response (every event of a stream) may carry.
    pub max_response_bytes: usize,
    /// How long one request may take, from sending it to the last byte.
    pub call_timeout: Duration,
    pub connect_timeout: Duration,
    /// The longest wait for the next bytes of a response.
    pub read_timeout: Duration,
    /// How long a session may sit unused before it ends.
    pub session_idle: Duration,
}

impl Default for McpSettings {
    fn default() -> Self {
        Self {
            private_origins: Vec::new(),
            max_request_bytes: 1024 * 1024,
            max_message_bytes: 4 * 1024 * 1024,
            max_response_bytes: 16 * 1024 * 1024,
            call_timeout: Duration::from_secs(120),
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(60),
            session_idle: Duration::from_secs(30 * 60),
        }
    }
}

/// Why a server cannot be reached.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UpstreamError {
    /// The egress guard refuses the URL or the addresses it resolves to.
    NotAllowed,
    /// The name does not resolve.
    Unresolvable,
    /// The server's credential is not set, or is not an MCP server's.
    CredentialMissing,
    /// The credential could not be opened (no key configured, or another
    /// key sealed it).
    CredentialUnavailable,
    /// The release names an authentication the gateway does not know.
    Misconfigured,
}

impl UpstreamError {
    pub fn detail(self) -> &'static str {
        match self {
            Self::NotAllowed => {
                "the MCP server's URL is not allowed: it must be HTTPS on public addresses, or an origin the operator lists in GATEWAY_MCP_PRIVATE_ENDPOINTS; nothing was sent to it"
            }
            Self::Unresolvable => "the MCP server's host name does not resolve",
            Self::CredentialMissing => {
                "the MCP server's credential is not set; set it with PUT .../catalog/credentials/{key} and an api_key"
            }
            Self::CredentialUnavailable => "the MCP server's credential cannot be opened",
            Self::Misconfigured => "the MCP server's authentication is not one the gateway knows",
        }
    }
}

/// Reaching an organization's MCP servers through the egress guard, with
/// their sealed credentials.
#[derive(Clone)]
pub struct McpGateway {
    settings: Arc<McpSettings>,
    store: McpStore,
    credentials: ProviderCredentialStore,
    cipher: Option<CredentialCipher>,
}

/// A connection to one server: a client pinned to the addresses the
/// egress guard checked, and the credential to send.
pub struct Upstream {
    url: url::Url,
    client: reqwest::Client,
    auth: Option<(HeaderName, HeaderValue)>,
}

impl McpGateway {
    pub fn new(
        settings: Arc<McpSettings>,
        store: McpStore,
        credentials: ProviderCredentialStore,
        cipher: Option<CredentialCipher>,
    ) -> Self {
        Self {
            settings,
            store,
            credentials,
            cipher,
        }
    }

    pub fn settings(&self) -> &McpSettings {
        &self.settings
    }

    pub fn store(&self) -> &McpStore {
        &self.store
    }

    fn policy(&self, url: &url::Url) -> DeliveryPolicy {
        if self
            .settings
            .private_origins
            .contains(&url.origin().ascii_serialization())
        {
            DeliveryPolicy::operator_allowed()
        } else {
            DeliveryPolicy::public_only()
        }
    }

    /// Whether the egress guard admits `url` now (D-009): checked when a
    /// release is created or activated, as every connection checks it again.
    pub async fn check_destination(&self, url: &str) -> Result<(), UpstreamError> {
        let url = url::Url::parse(url).map_err(|_| UpstreamError::NotAllowed)?;
        pinned_client(&url, self.policy(&url), reqwest::Client::builder())
            .await
            .map(|_| ())
            .map_err(egress_error)
    }

    /// Checks every MCP server of a manifest against the egress guard; the
    /// refusal names the server and why.
    pub async fn check_manifest(
        &self,
        servers: &[crate::domain::mcp::McpServerManifest],
    ) -> Result<(), String> {
        for server in servers {
            if let Err(error) = self.check_destination(&server.url).await {
                return Err(format!(
                    "MCP server `{}`'s `url` is refused by the egress guard: {}",
                    server.name,
                    match error {
                        UpstreamError::Unresolvable => "its host name does not resolve",
                        _ =>
                            "it must be HTTPS on public addresses, or an origin the operator lists in GATEWAY_MCP_PRIVATE_ENDPOINTS",
                    }
                ));
            }
        }
        Ok(())
    }

    /// A connection to `server`, resolved and checked now, with its
    /// credential opened.
    pub async fn connect(
        &self,
        organization_id: OrganizationId,
        server: &ServerRow,
    ) -> Result<Upstream, UpstreamError> {
        let url = url::Url::parse(&server.url).map_err(|_| UpstreamError::NotAllowed)?;
        let auth = match server.auth() {
            None => return Err(UpstreamError::Misconfigured),
            Some(McpAuth::None) => None,
            Some(auth) => {
                let key = server
                    .credential
                    .as_deref()
                    .ok_or(UpstreamError::Misconfigured)?;
                let secret = self.secret(organization_id, key).await?;
                let (name, value) = match auth {
                    McpAuth::Bearer => (AUTHORIZATION, format!("Bearer {}", secret.as_str())),
                    _ => (
                        HeaderName::from_bytes(
                            server.header_name.as_deref().unwrap_or_default().as_bytes(),
                        )
                        .map_err(|_| UpstreamError::Misconfigured)?,
                        secret.as_str().to_owned(),
                    ),
                };
                let value = Zeroizing::new(value);
                let mut value = HeaderValue::from_str(&value)
                    .map_err(|_| UpstreamError::CredentialUnavailable)?;
                value.set_sensitive(true);
                Some((name, value))
            }
        };
        let builder = reqwest::Client::builder()
            .connect_timeout(self.settings.connect_timeout)
            .read_timeout(self.settings.read_timeout);
        let client = pinned_client(&url, self.policy(&url), builder)
            .await
            .map_err(egress_error)?;
        Ok(Upstream { url, client, auth })
    }

    async fn secret(
        &self,
        organization_id: OrganizationId,
        key: &str,
    ) -> Result<Zeroizing<String>, UpstreamError> {
        let stored = self
            .credentials
            .sealed(organization_id, key)
            .await
            .map_err(|_| UpstreamError::CredentialUnavailable)?
            .filter(|stored| stored.family == MCP_CREDENTIAL_FAMILY)
            .ok_or(UpstreamError::CredentialMissing)?;
        self.cipher
            .as_ref()
            .ok_or(UpstreamError::CredentialUnavailable)?
            .open_mcp_secret(organization_id, key, &stored.key_id, &stored.ciphertext)
            .map_err(|_| UpstreamError::CredentialUnavailable)
    }

    /// Runs discovery against `server`: `initialize`, then every page of
    /// `tools/list`, within the call timeout. Ends the session it opened.
    pub async fn discover(
        &self,
        organization_id: OrganizationId,
        server: &ServerRow,
    ) -> Result<Discovery, DiscoveryError> {
        let upstream = self
            .connect(organization_id, server)
            .await
            .map_err(DiscoveryError::Upstream)?;
        tokio::time::timeout(self.settings.call_timeout, self.discover_on(&upstream))
            .await
            .map_err(|_| {
                DiscoveryError::Failed("the server did not finish within the call timeout".into())
            })?
    }

    async fn discover_on(&self, upstream: &Upstream) -> Result<Discovery, DiscoveryError> {
        let initialize = json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "qucelerate-ai-gateway", "version": env!("CARGO_PKG_VERSION")},
            },
        });
        let response = upstream
            .post(initialize.to_string().into_bytes(), None, None)
            .send()
            .await
            .map_err(|_| DiscoveryError::Failed("the server could not be reached".into()))?;
        let session = response
            .headers()
            .get(SESSION_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let result = self.result_of(response, &json!(1)).await?;
        let protocol_version = result
            .get("protocolVersion")
            .and_then(Value::as_str)
            .filter(|version| version.len() <= 64)
            .map(str::to_owned);
        let server_info = result
            .get("serverInfo")
            .filter(|info| info.is_object())
            .map(|info| {
                json!({
                    "name": info.get("name").and_then(Value::as_str).map(|s| truncate(s, 256)),
                    "version": info.get("version").and_then(Value::as_str).map(|s| truncate(s, 256)),
                })
            })
            .unwrap_or_else(|| json!({}));
        let outcome = async {
            let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
            let sent = upstream
                .post(
                    initialized.to_string().into_bytes(),
                    session.as_deref(),
                    protocol_version.as_deref(),
                )
                .send()
                .await
                .map_err(|_| DiscoveryError::Failed("the server could not be reached".into()))?;
            if !sent.status().is_success() {
                return Err(DiscoveryError::Failed(format!(
                    "the server answered notifications/initialized with HTTP {}",
                    sent.status().as_u16()
                )));
            }
            let mut tools: Vec<SnapshotTool> = Vec::new();
            let mut cursor: Option<String> = None;
            for page in 0..MAX_LIST_PAGES {
                let id = json!(page + 2);
                let mut request = json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"});
                if let Some(cursor) = &cursor {
                    request["params"] = json!({"cursor": cursor});
                }
                let response = upstream
                    .post(
                        request.to_string().into_bytes(),
                        session.as_deref(),
                        protocol_version.as_deref(),
                    )
                    .send()
                    .await
                    .map_err(|_| {
                        DiscoveryError::Failed("the server could not be reached".into())
                    })?;
                let result = self.result_of(response, &id).await?;
                for tool in result
                    .get("tools")
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        DiscoveryError::Failed("the server's tools/list result has no tools".into())
                    })?
                {
                    let Some(tool) = SnapshotTool::from_listed(tool) else {
                        continue;
                    };
                    if tools.iter().any(|seen| seen.name == tool.name) {
                        continue;
                    }
                    if tools.len() == MAX_SNAPSHOT_TOOLS {
                        return Err(DiscoveryError::Failed(format!(
                            "the server lists more than {MAX_SNAPSHOT_TOOLS} tools"
                        )));
                    }
                    tools.push(tool);
                }
                cursor = result
                    .get("nextCursor")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if cursor.is_none() {
                    tools.sort_by(|a, b| a.name.cmp(&b.name));
                    return Ok(tools);
                }
            }
            Err(DiscoveryError::Failed(format!(
                "the server's tools/list has more than {MAX_LIST_PAGES} pages"
            )))
        }
        .await;
        // The session discovery opened is ended either way; a server that
        // keeps no sessions answers 405, which is fine.
        if let Some(session) = &session {
            let _ = upstream
                .delete(session, protocol_version.as_deref())
                .send()
                .await;
        }
        Ok(Discovery {
            protocol_version,
            server_info,
            tools: outcome?,
        })
    }

    /// The result of the response to request `id`, from a JSON body or an
    /// event stream, within the message and response bounds.
    async fn result_of(
        &self,
        response: reqwest::Response,
        id: &Value,
    ) -> Result<Value, DiscoveryError> {
        let status = response.status();
        if !status.is_success() {
            return Err(DiscoveryError::Failed(format!(
                "the server answered HTTP {}",
                status.as_u16()
            )));
        }
        let stream = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.trim_start().starts_with("text/event-stream"));
        let message = if stream {
            let mut parser = SseParser::new(self.settings.max_message_bytes);
            let mut body = response.bytes_stream();
            let mut total = 0;
            let mut found = None;
            'read: while let Some(chunk) = body.next().await {
                let chunk = chunk.map_err(|_| {
                    DiscoveryError::Failed("the server's event stream failed".into())
                })?;
                total += chunk.len();
                if total > self.settings.max_response_bytes {
                    return Err(DiscoveryError::Failed(
                        "the server's response is too large".into(),
                    ));
                }
                let events = parser.push(&chunk).map_err(|_| {
                    DiscoveryError::Failed("an event from the server is too large".into())
                })?;
                for event in events {
                    let Some(message) = event
                        .data
                        .as_deref()
                        .and_then(|data| serde_json::from_str::<Value>(data).ok())
                    else {
                        continue;
                    };
                    if matches!(Message::classify(&message), Some(Message::Response { id: ref got }) if got == id)
                    {
                        found = Some(message);
                        break 'read;
                    }
                }
            }
            found.ok_or_else(|| {
                DiscoveryError::Failed("the server's event stream ended without a response".into())
            })?
        } else {
            let body = crate::jobs::egress::read_limited(response, self.settings.max_message_bytes)
                .await
                .map_err(|_| DiscoveryError::Failed("the server's response failed".into()))?
                .ok_or_else(|| {
                    DiscoveryError::Failed("the server's response is too large".into())
                })?;
            serde_json::from_slice::<Value>(&body)
                .map_err(|_| DiscoveryError::Failed("the server's response is not JSON".into()))?
        };
        if let Some(error) = message.get("error") {
            return Err(DiscoveryError::Failed(format!(
                "the server answered with JSON-RPC error {}: {}",
                error
                    .get("code")
                    .and_then(Value::as_i64)
                    .unwrap_or_default(),
                truncate(
                    error.get("message").and_then(Value::as_str).unwrap_or(""),
                    256
                )
            )));
        }
        message
            .get("result")
            .cloned()
            .filter(Value::is_object)
            .ok_or_else(|| DiscoveryError::Failed("the server's response has no result".into()))
    }
}

fn egress_error(error: EgressError) -> UpstreamError {
    match error {
        EgressError::DnsFailed | EgressError::DnsTimedOut => UpstreamError::Unresolvable,
        _ => UpstreamError::NotAllowed,
    }
}

fn truncate(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

impl Upstream {
    fn request(
        &self,
        method: reqwest::Method,
        session: Option<&str>,
        protocol_version: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let mut request = self
            .client
            .request(method, self.url.clone())
            .header(ACCEPT, "application/json, text/event-stream");
        if let Some(session) = session {
            request = request.header(SESSION_HEADER, session);
        }
        if let Some(version) = protocol_version {
            request = request.header(PROTOCOL_VERSION_HEADER, version);
        }
        if let Some((name, value)) = &self.auth {
            request = request.header(name.clone(), value.clone());
        }
        request
    }

    /// A POST of one JSON-RPC message.
    pub fn post(
        &self,
        body: Vec<u8>,
        session: Option<&str>,
        protocol_version: Option<&str>,
    ) -> reqwest::RequestBuilder {
        self.request(reqwest::Method::POST, session, protocol_version)
            .header(CONTENT_TYPE, "application/json")
            .body(body)
    }

    /// A DELETE ending the server's session.
    pub fn delete(&self, session: &str, protocol_version: Option<&str>) -> reqwest::RequestBuilder {
        self.request(reqwest::Method::DELETE, Some(session), protocol_version)
    }
}

/// What a discovery found.
#[derive(Clone, Debug)]
pub struct Discovery {
    pub protocol_version: Option<String>,
    pub server_info: Value,
    pub tools: Vec<SnapshotTool>,
}

#[derive(Clone, Debug)]
pub enum DiscoveryError {
    Upstream(UpstreamError),
    /// The server was reached but its answers were refused; the text says
    /// why.
    Failed(String),
}

#[derive(Debug)]
pub enum McpAdminError {
    Forbidden,
    NotFound,
    /// Discovery could not reach or use the server.
    Discovery(DiscoveryError),
    VersionConflict(VersionConflict),
    IdempotencyConflict,
    IdempotencyInProgress,
    Store(String),
    Admin(AdminStoreError),
}

impl From<sqlx::Error> for McpAdminError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(format!("{error:?}"))
    }
}

/// A server's tools as the admin API shows them.
#[derive(Clone, Debug, Serialize)]
pub struct ToolsView {
    pub server: String,
    /// The URL the active release names for it.
    pub url: String,
    /// The latest discovery at that URL.
    pub latest: Option<Snapshot>,
    /// The approval in force at that URL: what agents may see and call.
    pub approved: Option<ApprovedSnapshot>,
    /// From the approved snapshot (or none) to the latest; absent until a
    /// discovery has run.
    pub drift: Option<Drift>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApproveInput {
    pub snapshot_id: Uuid,
}

#[derive(Clone)]
pub struct McpAdminService {
    admin: AdminStore,
    gateway: McpGateway,
}

impl McpAdminService {
    pub fn new(admin: AdminStore, gateway: McpGateway) -> Self {
        Self { admin, gateway }
    }

    async fn authorize(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
        permission: AdminPermission,
    ) -> Result<(), McpAdminError> {
        let context = self
            .admin
            .authorization_context(actor, organization_id)
            .await
            .map_err(map_admin_error)?;
        if context.allows(permission, AdminScope::Organization(organization_id)) {
            Ok(())
        } else {
            Err(McpAdminError::Forbidden)
        }
    }

    /// The active release's server `name`.
    async fn active_server(
        &self,
        organization_id: OrganizationId,
        name: &str,
    ) -> Result<ServerRow, McpAdminError> {
        let store = self.gateway.store();
        let release = store
            .active_release(organization_id)
            .await?
            .ok_or(McpAdminError::NotFound)?;
        store
            .server_in_release(organization_id, release, name)
            .await?
            .ok_or(McpAdminError::NotFound)
    }

    /// The active release's servers.
    pub async fn servers(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
    ) -> Result<Vec<ServerView>, McpAdminError> {
        self.authorize(actor, organization_id, AdminPermission::CatalogRead)
            .await?;
        Ok(self.gateway.store().active_servers(organization_id).await?)
    }

    /// The server's latest and approved snapshots and the drift between.
    pub async fn tools(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
        name: &str,
    ) -> Result<ToolsView, McpAdminError> {
        self.authorize(actor, organization_id, AdminPermission::CatalogRead)
            .await?;
        let server = self.active_server(organization_id, name).await?;
        let store = self.gateway.store();
        let latest = store
            .latest_snapshot(organization_id, &server.name, &server.url)
            .await?;
        let approved = store
            .approved_snapshot(organization_id, &server.name, &server.url)
            .await?;
        let drift = latest.as_ref().map(|latest| {
            diff(
                approved
                    .as_ref()
                    .map(|approved| approved.snapshot.tools.as_slice())
                    .unwrap_or_default(),
                &latest.tools,
            )
        });
        Ok(ToolsView {
            server: server.name,
            url: server.url,
            latest,
            approved,
            drift,
        })
    }

    /// Runs discovery and stores what it found as a new snapshot.
    pub async fn discover(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
        name: &str,
        idempotency_key: AdminIdempotencyKey,
        request_id: Uuid,
    ) -> Result<MutationOutcome<Snapshot>, McpAdminError> {
        let request = || AdminMutationRequest {
            actor_id: actor,
            organization_id,
            scope: AdminScope::Organization(organization_id),
            permission: AdminPermission::CatalogWrite,
            route: ROUTE_MCP_DISCOVER.into(),
            method: "POST".into(),
            operation: operation("mcp_server.discover"),
            idempotency_key: idempotency_key.clone(),
            target_id: server_id(organization_id, name),
            parent_id: None,
            target: AuditTargetResource::McpServer,
            audit_action: audit_action("mcp_server.discovered"),
            if_match: IfMatch::Any,
            request_id,
            body: json!({ "server": name }),
        };
        // Authorized, and the key claimed, before anything reaches the
        // server; a recorded result replays without calling it.
        let coordinator = self.admin.coordinator();
        let claim = match coordinator
            .hold(request(), DISCOVERY_HOLD)
            .await
            .map_err(map_admin_error)?
        {
            HoldStart::Replay(record) => {
                return self.replay_snapshot(organization_id, name, *record).await;
            }
            HoldStart::Held(claim) => claim,
        };
        let outcome = async {
            let server = self.active_server(organization_id, name).await?;
            let found = self
                .gateway
                .discover(organization_id, &server)
                .await
                .map_err(McpAdminError::Discovery)?;
            let digest = snapshot_digest(&found.tools);
            let mut mutation = match coordinator
                .resume(request(), claim)
                .await
                .map_err(map_admin_error)?
            {
                MutationStart::Replay(record) => {
                    return self.replay_snapshot(organization_id, name, record).await;
                }
                MutationStart::New(mutation) => mutation,
            };
            let tx = mutation.transaction();
            let id = McpStore::insert_snapshot(
                tx,
                &NewSnapshot {
                    organization_id,
                    server: &server.name,
                    url: &server.url,
                    release_id: server.release_id,
                    protocol_version: found.protocol_version.as_deref(),
                    server_info: found.server_info.clone(),
                    tools: &found.tools,
                    digest: &digest,
                    discovered_by: actor,
                },
            )
            .await?;
            let snapshot = McpStore::snapshot(tx, organization_id, &server.name, id)
                .await?
                .ok_or(McpAdminError::NotFound)?;
            let next = mutation.next_version();
            let target_id = mutation.target_id();
            mutation
                .commit(
                    None,
                    None,
                    Some(IdempotencyResultMetadata {
                        resource_id: target_id,
                        version: Some(next.get()),
                        secret_unavailable_on_replay: false,
                        snapshot: Some(json!({ "snapshot_id": id })),
                    }),
                )
                .await
                .map_err(map_admin_error)?;
            Ok(MutationOutcome {
                item: snapshot,
                replayed: false,
            })
        }
        .await;
        if outcome.is_err() {
            // `release` deletes only a claim still in progress, so one an
            // identical request already completed stays.
            if let Err(error) = coordinator.release(&request(), claim).await {
                tracing::warn!(error = %error, "releasing a discovery's key failed");
            }
        }
        outcome
    }

    async fn replay_snapshot(
        &self,
        organization_id: OrganizationId,
        name: &str,
        record: crate::persistence::admin::AdminIdempotencyRecord,
    ) -> Result<MutationOutcome<Snapshot>, McpAdminError> {
        let id = record
            .response_metadata
            .and_then(|metadata| metadata.snapshot)
            .and_then(|snapshot| snapshot.get("snapshot_id").cloned())
            .and_then(|id| serde_json::from_value::<Uuid>(id).ok())
            .ok_or(McpAdminError::NotFound)?;
        let mut conn = self.gateway.store().pool().acquire().await?;
        let item = McpStore::snapshot(&mut conn, organization_id, name, id)
            .await?
            .ok_or(McpAdminError::NotFound)?;
        Ok(MutationOutcome {
            item,
            replayed: true,
        })
    }

    /// Approves one of the server's snapshots: from then on agents see and
    /// call its tools, while the server's URL stays the one it was
    /// discovered at.
    pub async fn approve(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
        name: &str,
        input: ApproveInput,
        idempotency_key: AdminIdempotencyKey,
        request_id: Uuid,
    ) -> Result<MutationOutcome<Approval>, McpAdminError> {
        let request = AdminMutationRequest {
            actor_id: actor,
            organization_id,
            scope: AdminScope::Organization(organization_id),
            permission: AdminPermission::CatalogWrite,
            route: ROUTE_MCP_APPROVE.into(),
            method: "POST".into(),
            operation: operation("mcp_server.approve"),
            idempotency_key,
            target_id: server_id(organization_id, name),
            parent_id: None,
            target: AuditTargetResource::McpServer,
            audit_action: audit_action("mcp_server.approved"),
            if_match: IfMatch::Any,
            request_id,
            body: json!({ "server": name, "snapshot_id": input.snapshot_id }),
        };
        match self
            .admin
            .coordinator()
            .begin(request)
            .await
            .map_err(map_admin_error)?
        {
            MutationStart::Replay(record) => {
                let snapshot = record
                    .response_metadata
                    .and_then(|metadata| metadata.snapshot)
                    .ok_or(McpAdminError::NotFound)?;
                Ok(MutationOutcome {
                    item: serde_json::from_value(snapshot).map_err(|_| {
                        McpAdminError::Store("recorded response snapshot is invalid".into())
                    })?,
                    replayed: true,
                })
            }
            MutationStart::New(mut mutation) => {
                let tx = mutation.transaction();
                McpStore::snapshot(tx, organization_id, name, input.snapshot_id)
                    .await?
                    .ok_or(McpAdminError::NotFound)?;
                let approval =
                    McpStore::approve(tx, organization_id, name, input.snapshot_id, actor).await?;
                let next = mutation.next_version();
                let target_id = mutation.target_id();
                mutation
                    .commit(
                        None,
                        None,
                        Some(IdempotencyResultMetadata {
                            resource_id: target_id,
                            version: Some(next.get()),
                            secret_unavailable_on_replay: false,
                            snapshot: Some(serde_json::to_value(&approval).map_err(|_| {
                                McpAdminError::Store("approval is not serializable".into())
                            })?),
                        }),
                    )
                    .await
                    .map_err(map_admin_error)?;
                Ok(MutationOutcome {
                    item: approval,
                    replayed: false,
                })
            }
        }
    }
}

impl<'de> Deserialize<'de> for Approval {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            id: Uuid,
            snapshot_id: Uuid,
            approved_by: Option<Uuid>,
            approved_at: chrono::DateTime<chrono::Utc>,
        }
        let wire = Wire::deserialize(deserializer)?;
        Ok(Approval {
            id: wire.id,
            snapshot_id: wire.snapshot_id,
            approved_by: wire.approved_by,
            approved_at: wire.approved_at,
        })
    }
}

/// The version resource every discovery and approval of a server advances.
fn server_id(organization_id: OrganizationId, name: &str) -> Uuid {
    deterministic_target_id(&["mcp_server", &organization_id.0.to_string(), name])
}

fn operation(value: &str) -> AdminOperation {
    AdminOperation::new(value).expect("operation constant is valid")
}

fn audit_action(value: &str) -> AuditAction {
    AuditAction::new(value).expect("audit action constant is valid")
}

fn map_admin_error(error: AdminStoreError) -> McpAdminError {
    match error {
        AdminStoreError::Authorization(_) => McpAdminError::Forbidden,
        AdminStoreError::ResourceNotFound => McpAdminError::NotFound,
        AdminStoreError::VersionConflict(conflict) => McpAdminError::VersionConflict(conflict),
        AdminStoreError::IdempotencyConflict => McpAdminError::IdempotencyConflict,
        AdminStoreError::IdempotencyInProgress => McpAdminError::IdempotencyInProgress,
        other => McpAdminError::Admin(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::mcp::SnapshotTool;

    /// The catalog contract's MCP schemas list exactly the fields the admin
    /// API's responses carry, and every field they always carry is required.
    #[test]
    fn responses_match_the_contract() {
        let contract: Value =
            serde_json::from_str(include_str!("../../openapi/admin-catalog-v1.json")).unwrap();
        let schema = |name: &str| contract["components"]["schemas"][name].clone();
        let check = |name: &str, value: &Value, optional: &[&str]| {
            let schema = schema(name);
            let mut properties: Vec<&str> = schema["properties"]
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            properties.sort_unstable();
            let mut carried: Vec<&str> = value
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .chain(optional.iter().copied())
                .collect();
            carried.sort_unstable();
            carried.dedup();
            assert_eq!(properties, carried, "{name}");
            let mut required: Vec<&str> = schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .map(|field| field.as_str().unwrap())
                .collect();
            required.sort_unstable();
            let mut always: Vec<&str> = value
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .filter(|key| !optional.contains(key))
                .collect();
            always.sort_unstable();
            assert_eq!(required, always, "{name}");
        };
        let now = chrono::Utc::now();
        let snapshot = Snapshot {
            id: Uuid::nil(),
            server: "github".into(),
            url: "https://mcp.example.com/mcp".into(),
            release_id: Uuid::nil(),
            protocol_version: None,
            server_info: json!({}),
            tools: vec![SnapshotTool {
                name: "search".into(),
                description: None,
                input_schema_digest: "0".repeat(64),
            }],
            tool_count: 1,
            digest: "0".repeat(64),
            discovered_by: None,
            discovered_at: now,
        };
        let approval = Approval {
            id: Uuid::nil(),
            snapshot_id: Uuid::nil(),
            approved_by: None,
            approved_at: now,
        };
        let view = ToolsView {
            server: "github".into(),
            url: snapshot.url.clone(),
            latest: Some(snapshot.clone()),
            approved: Some(ApprovedSnapshot {
                snapshot: snapshot.clone(),
                approval: approval.clone(),
            }),
            drift: Some(Drift::default()),
        };
        let view = serde_json::to_value(&view).unwrap();
        check("McpTools", &view, &[]);
        check("McpToolSnapshot", &view["latest"], &[]);
        check("McpApprovedSnapshot", &view["approved"], &[]);
        check("McpDrift", &view["drift"], &[]);
        check("McpTool", &view["latest"]["tools"][0], &["description"]);
        check(
            "McpApproval",
            &serde_json::to_value(&approval).unwrap(),
            &[],
        );
        let server = ServerView {
            name: "github".into(),
            url: snapshot.url.clone(),
            auth: "bearer".into(),
            header_name: None,
            credential: Some("mcp-github".into()),
            approved_at: None,
        };
        check(
            "McpServerView",
            &serde_json::to_value(&server).unwrap(),
            &["header_name", "credential"],
        );
    }
}
