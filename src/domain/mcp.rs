//! The MCP gateway (Phase 15, D-043): MCP servers in the catalog manifest,
//! tool snapshots and their drift, and the JSON-RPC and server-sent event
//! handling the proxy needs to show and call only approved tools.
//!
//! Nothing here does I/O: the proxy (`transport::mcp_gateway`) and discovery
//! (`application::mcp`) feed it messages and act on what it says.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::catalog::CatalogError;

/// The longest server name: one DNS label, so it fits any URL segment.
pub const MAX_SERVER_NAME_BYTES: usize = 63;
/// The longest server URL.
pub const MAX_SERVER_URL_BYTES: usize = 2048;
/// The longest header name an `auth: header` server may name.
pub const MAX_HEADER_NAME_BYTES: usize = 128;
/// The most tools one snapshot keeps; a server listing more is refused.
pub const MAX_SNAPSHOT_TOOLS: usize = 1024;
/// The longest tool name a snapshot keeps.
pub const MAX_TOOL_NAME_BYTES: usize = 256;
/// The longest tool description a snapshot keeps; longer ones are cut.
pub const MAX_TOOL_DESCRIPTION_BYTES: usize = 4096;
/// The protocol versions the gateway names when it initializes a session of
/// its own (discovery): the one it implements, then the one it takes.
pub const PROTOCOL_VERSION: &str = "2025-06-18";
pub const SESSION_HEADER: &str = "mcp-session-id";
pub const PROTOCOL_VERSION_HEADER: &str = "mcp-protocol-version";

/// How the gateway authenticates to an MCP server.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum McpAuth {
    /// No credential: a server open to the gateway's network.
    None,
    /// `Authorization: Bearer <secret>`.
    Bearer,
    /// `<header_name>: <secret>`.
    Header,
}

impl McpAuth {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Bearer => "bearer",
            Self::Header => "header",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Self::None),
            "bearer" => Some(Self::Bearer),
            "header" => Some(Self::Header),
            _ => None,
        }
    }
}

/// An MCP server in a catalog manifest (D-043).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerManifest {
    /// The server's name in `/api/mcp/v1/{name}`: lowercase letters, digits
    /// and hyphens, unique in the manifest.
    pub name: String,
    /// Its streamable HTTP endpoint.
    pub url: String,
    pub auth: McpAuth,
    /// The header the secret is sent in, with `auth: header` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_name: Option<String>,
    /// The key of the credential (`catalog/credentials/{key}`) holding the
    /// secret; required unless `auth` is `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// Headers the gateway sets itself, which a server's credential may not
/// name.
const RESERVED_HEADERS: &[&str] = &[
    "accept",
    "connection",
    "content-length",
    "content-type",
    "cookie",
    "host",
    "keep-alive",
    "last-event-id",
    "mcp-protocol-version",
    "mcp-session-id",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Whether `name` is a server name: 1 to 63 lowercase ASCII letters, digits
/// and hyphens, starting and ending with a letter or digit.
pub fn valid_server_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_SERVER_NAME_BYTES
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        && bytes[0] != b'-'
        && bytes[bytes.len() - 1] != b'-'
}

/// A server URL as the manifest may give it: `http` or `https` with a host,
/// no user name, password, query or fragment. Which hosts and schemes the
/// gateway may reach is the egress guard's to decide (D-009).
pub fn server_url(value: &str) -> Result<url::Url, &'static str> {
    const INVALID: &str = "must be an http or https URL with a host and no user name, password, \
                           query or fragment, such as https://mcp.example.com/mcp";
    if value.trim() != value || value.is_empty() || value.len() > MAX_SERVER_URL_BYTES {
        return Err(INVALID);
    }
    let url = url::Url::parse(value).map_err(|_| INVALID)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none_or(str::is_empty)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(INVALID);
    }
    Ok(url)
}

fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_HEADER_NAME_BYTES
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !RESERVED_HEADERS.contains(&name.to_ascii_lowercase().as_str())
        && !name.eq_ignore_ascii_case("authorization")
}

/// Checks the manifest's MCP servers: names, URLs, authentication, and that
/// a credential key names no provider account of the same manifest (a key
/// holds one kind of secret).
pub fn validate_servers(
    servers: &[McpServerManifest],
    provider_keys: &HashSet<&str>,
) -> Result<(), CatalogError> {
    let mut names = HashSet::new();
    for server in servers {
        if !valid_server_name(&server.name) {
            return Err(CatalogError::InvalidGraph(format!(
                "MCP server `{}` has an invalid `name`: use 1 to 63 lowercase letters, digits and \
                 hyphens, starting and ending with a letter or digit",
                server.name
            )));
        }
        if !names.insert(server.name.as_str()) {
            return Err(CatalogError::InvalidGraph(format!(
                "MCP server `{}` is declared more than once; list each `name` once in `mcp_servers`",
                server.name
            )));
        }
        if let Err(rule) = server_url(&server.url) {
            return Err(CatalogError::InvalidGraph(format!(
                "MCP server `{}`'s `url` {rule}",
                server.name
            )));
        }
        match (server.auth, &server.header_name) {
            (McpAuth::Header, None) => {
                return Err(CatalogError::InvalidGraph(format!(
                    "MCP server `{}` has `auth: header` but no `header_name`; name the header the \
                     secret is sent in",
                    server.name
                )));
            }
            (McpAuth::Header, Some(header)) if !valid_header_name(header) => {
                return Err(CatalogError::InvalidGraph(format!(
                    "MCP server `{}`'s `header_name` `{header}` is not allowed: use letters, \
                     digits and hyphens, and not a header the gateway sets (Authorization: use \
                     `auth: bearer`)",
                    server.name
                )));
            }
            (McpAuth::None | McpAuth::Bearer, Some(_)) => {
                return Err(CatalogError::InvalidGraph(format!(
                    "MCP server `{}` has a `header_name` but `auth: {}`; `header_name` is only \
                     for `auth: header`",
                    server.name,
                    server.auth.as_str()
                )));
            }
            _ => {}
        }
        match (server.auth, &server.credential) {
            (McpAuth::None, Some(_)) => {
                return Err(CatalogError::InvalidGraph(format!(
                    "MCP server `{}` has a `credential` but `auth: none`; remove the credential or \
                     choose `bearer` or `header`",
                    server.name
                )));
            }
            (McpAuth::Bearer | McpAuth::Header, None) => {
                return Err(CatalogError::InvalidGraph(format!(
                    "MCP server `{}` has `auth: {}` but no `credential`; name the credential key \
                     its secret is set under",
                    server.name,
                    server.auth.as_str()
                )));
            }
            (_, Some(key)) => {
                if crate::domain::credentials::validate_adapter_instance_key(key).is_err() {
                    return Err(CatalogError::InvalidGraph(format!(
                        "MCP server `{}`'s `credential` `{key}` is not a valid credential key: \
                         use 1 to 128 bytes without control characters",
                        server.name
                    )));
                }
                if provider_keys.contains(key.as_str()) {
                    return Err(CatalogError::InvalidGraph(format!(
                        "MCP server `{}`'s `credential` `{key}` is also a provider's \
                         `adapter_instance_key`; give the server a credential key of its own",
                        server.name
                    )));
                }
            }
            (McpAuth::None, None) => {}
        }
    }
    Ok(())
}

/// The hex SHA-256 of `value` as canonical JSON (object keys sorted at
/// every level, arrays in order, no whitespace): two schemas that differ
/// only in key order or spacing have one digest.
pub fn schema_digest(value: &Value) -> String {
    fn canonical(value: &Value, out: &mut String) {
        match value {
            Value::Object(map) => {
                out.push('{');
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                for (index, key) in keys.into_iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String(key.clone()).to_string());
                    out.push(':');
                    canonical(&map[key], out);
                }
                out.push('}');
            }
            Value::Array(values) => {
                out.push('[');
                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    canonical(value, out);
                }
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut text = String::new();
    canonical(value, &mut text);
    hex(&Sha256::digest(text.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A tool as a snapshot keeps it: no schema, only its digest.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SnapshotTool {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub input_schema_digest: String,
}

impl SnapshotTool {
    /// A tool from a `tools/list` result's entry; `None` when it has no
    /// usable name.
    pub fn from_listed(tool: &Value) -> Option<Self> {
        let name = tool.get("name")?.as_str()?;
        if name.is_empty() || name.len() > MAX_TOOL_NAME_BYTES {
            return None;
        }
        let description = tool
            .get("description")
            .and_then(Value::as_str)
            .map(|text| truncate(text, MAX_TOOL_DESCRIPTION_BYTES));
        Some(Self {
            name: name.to_owned(),
            description,
            input_schema_digest: schema_digest(tool.get("inputSchema").unwrap_or(&Value::Null)),
        })
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// The hex SHA-256 of a snapshot's tools, by name: equal for two
/// discoveries that found the same tools.
pub fn snapshot_digest(tools: &[SnapshotTool]) -> String {
    let mut sorted: Vec<&SnapshotTool> = tools.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    schema_digest(&serde_json::to_value(sorted).unwrap_or(Value::Null))
}

/// What changed between the approved snapshot and the latest one.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Drift {
    /// Tools the latest snapshot has and the approved one does not.
    pub added: Vec<String>,
    /// Tools the approved snapshot has and the latest one does not.
    pub removed: Vec<String>,
    /// Tools in both whose input schema differs.
    pub changed: Vec<String>,
}

impl Drift {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
}

/// The drift from `approved` to `current`, each list sorted by name.
pub fn diff(approved: &[SnapshotTool], current: &[SnapshotTool]) -> Drift {
    let approved: BTreeMap<&str, &str> = approved
        .iter()
        .map(|tool| (tool.name.as_str(), tool.input_schema_digest.as_str()))
        .collect();
    let current: BTreeMap<&str, &str> = current
        .iter()
        .map(|tool| (tool.name.as_str(), tool.input_schema_digest.as_str()))
        .collect();
    let mut drift = Drift::default();
    for (name, digest) in &current {
        match approved.get(name) {
            None => drift.added.push((*name).to_owned()),
            Some(approved) if approved != digest => drift.changed.push((*name).to_owned()),
            Some(_) => {}
        }
    }
    for name in approved.keys() {
        if !current.contains_key(name) {
            drift.removed.push((*name).to_owned());
        }
    }
    drift
}

/// Which tools agents may see and call on one server: the approved
/// snapshot's, less those the latest discovery or the session saw change,
/// and, under the server's access policy (D-044), those it permits.
#[derive(Clone, Debug, Default)]
pub struct ToolPolicy {
    /// Approved tools by name, with their schema digests.
    pub approved: HashMap<String, String>,
    /// Approved tools whose schema has since changed.
    pub drifted: HashSet<String>,
    /// The tools the caller may use under the server's access policy;
    /// `None` for every approved tool.
    pub permitted: Option<HashSet<String>>,
}

/// Why a tool call is refused before it reaches the server.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolRefusal {
    /// No approved snapshot of the server has the tool.
    NotApproved,
    /// The tool's input schema changed after it was approved.
    SchemaChanged,
    /// The server's access policy does not let the caller use the tool
    /// (D-044).
    NotPermitted,
}

impl ToolRefusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::NotApproved => "tool_not_approved",
            Self::SchemaChanged => "tool_schema_changed",
            Self::NotPermitted => "tool_not_permitted",
        }
    }

    pub fn message(self, tool: &str) -> String {
        match self {
            Self::NotApproved => format!(
                "tool `{tool}` is not approved on this gateway; an administrator approves a \
                 discovery of the server that lists it"
            ),
            Self::SchemaChanged => format!(
                "tool `{tool}`'s input schema changed after it was approved; an administrator \
                 approves a new discovery of the server before it can be called"
            ),
            Self::NotPermitted => format!(
                "tool `{tool}` is not one this service account may use on this server; an \
                 administrator grants it in the server's access policy"
            ),
        }
    }
}

impl ToolPolicy {
    pub fn check(&self, tool: &str) -> Result<(), ToolRefusal> {
        if !self.permits(tool) {
            Err(ToolRefusal::NotPermitted)
        } else if !self.approved.contains_key(tool) {
            Err(ToolRefusal::NotApproved)
        } else if self.drifted.contains(tool) {
            Err(ToolRefusal::SchemaChanged)
        } else {
            Ok(())
        }
    }

    /// Whether the access policy lets the caller use `tool`.
    pub fn permits(&self, tool: &str) -> bool {
        self.permitted
            .as_ref()
            .is_none_or(|permitted| permitted.contains(tool))
    }

    /// A session's record that its listing showed `name` with another
    /// schema than the approved one whose digest is `approved`: it holds
    /// only while that approval does, so approving the new schema ends it.
    pub fn drift_entry(name: &str, approved: &str) -> String {
        format!("{approved}:{name}")
    }

    /// The tools of a session's drift records (`entries`, from
    /// [`Self::drift_entry`]) whose approval still holds.
    pub fn still_drifted<'a>(
        approved: &'a HashMap<String, String>,
        entries: &'a [String],
    ) -> impl Iterator<Item = String> + 'a {
        entries.iter().filter_map(move |entry| {
            let (digest, name) = entry.split_once(':')?;
            (approved.get(name).map(String::as_str) == Some(digest)).then(|| name.to_owned())
        })
    }

    /// Keeps only the tools agents may see in a `tools/list` result's
    /// `tools`; returns the approved tools whose listed schema differs from
    /// the approved one (dropped too).
    pub fn filter_tools(&self, result: &mut Value) -> Vec<String> {
        let mut drifted = Vec::new();
        let Some(tools) = result.get_mut("tools").and_then(Value::as_array_mut) else {
            return drifted;
        };
        tools.retain(|tool| {
            let Some(name) = tool.get("name").and_then(Value::as_str) else {
                return false;
            };
            let Some(approved) = self.approved.get(name) else {
                return false;
            };
            if self.drifted.contains(name) || !self.permits(name) {
                return false;
            }
            let digest = schema_digest(tool.get("inputSchema").unwrap_or(&Value::Null));
            if &digest != approved {
                drifted.push(Self::drift_entry(name, approved));
                return false;
            }
            true
        });
        drifted
    }
}

/// A JSON-RPC message as the proxy needs to tell it.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    /// A request: its id and method.
    Request { id: Value, method: String },
    /// A notification: a method without an id.
    Notification { method: String },
    /// A response (result or error) to the request `id`.
    Response { id: Value },
}

impl Message {
    /// Classifies one JSON-RPC 2.0 message; `None` for anything else.
    pub fn classify(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return None;
        }
        let id = object.get("id").filter(|id| valid_id(id)).cloned();
        match (object.get("method").and_then(Value::as_str), id) {
            (Some(method), Some(id)) => Some(Self::Request {
                id,
                method: method.to_owned(),
            }),
            (Some(method), None) if !object.contains_key("id") => Some(Self::Notification {
                method: method.to_owned(),
            }),
            (None, Some(id)) if object.contains_key("result") || object.contains_key("error") => {
                Some(Self::Response { id })
            }
            _ => None,
        }
    }
}

fn valid_id(id: &Value) -> bool {
    id.is_string() || id.as_i64().is_some() || id.as_u64().is_some()
}

/// JSON-RPC error codes the gateway answers with.
pub mod codes {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    /// A method the gateway does not pass on (resources, prompts,
    /// completions: only tools are governed, D-043).
    pub const METHOD_NOT_FOUND: i64 = -32601;
    /// MCP's code for an unknown tool: also an unapproved or drifted one.
    pub const INVALID_PARAMS: i64 = -32602;
    /// The server could not be reached or answered with an error.
    pub const UPSTREAM_FAILED: i64 = -32050;
    /// The call outlasted the gateway's call timeout.
    pub const TIMEOUT: i64 = -32051;
    /// A message or the whole response outgrew the gateway's bounds.
    pub const TOO_LARGE: i64 = -32052;
    /// The call is over a limit (`rate_limited`, `concurrency_limited`):
    /// the server's policy's, or the gateway's own rate limits (D-044).
    /// `data.retry_after_seconds` says when to try again.
    pub const LIMITED: i64 = -32053;
    /// No budget can cover the call's price, or the end user may not make
    /// it (`budget_exceeded`, `end_user_not_registered`; D-044).
    pub const NOT_ADMITTED: i64 = -32054;
}

/// The client requests the gateway passes on: the lifecycle and the tools
/// it governs. Resources, prompts and completions have no approval of their
/// own yet, so a key reaches none of them (D-043); notifications and the
/// client's answers to the server's requests pass.
pub fn method_served(method: &str) -> bool {
    matches!(
        method,
        "initialize" | "ping" | "tools/list" | "tools/call" | "logging/setLevel"
    )
}

/// The server's capabilities an `initialize` result keeps: what
/// [`method_served`] passes on.
pub fn served_capabilities(result: &mut Value) -> bool {
    let Some(capabilities) = result
        .get_mut("capabilities")
        .and_then(Value::as_object_mut)
    else {
        return false;
    };
    let before = capabilities.len();
    capabilities.retain(|name, _| matches!(name.as_str(), "tools" | "logging" | "experimental"));
    capabilities.len() != before
}

/// A JSON-RPC error response to `id`, whose `data.reason` names why.
pub fn error_response(id: &Value, code: i64, message: &str, reason: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message, "data": {"reason": reason}},
    })
}

/// One server-sent event: its fields, and its bytes as received (with the
/// blank line ending it), passed on unchanged unless rewritten.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SseEvent {
    pub raw: Vec<u8>,
    pub event: Option<String>,
    pub id: Option<String>,
    pub data: Option<String>,
}

impl SseEvent {
    /// The event with new data: its type and id kept, any retry dropped.
    pub fn with_data(&self, data: &str) -> Vec<u8> {
        let mut out = String::new();
        if let Some(event) = &self.event {
            out.push_str("event: ");
            out.push_str(event);
            out.push('\n');
        }
        if let Some(id) = &self.id {
            out.push_str("id: ");
            out.push_str(id);
            out.push('\n');
        }
        for line in data.split('\n') {
            out.push_str("data: ");
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
        out.into_bytes()
    }
}

/// An event that outgrew the parser's bound.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EventTooLarge;

/// Splits a `text/event-stream` body into events as bytes arrive, holding
/// at most `max_event_bytes` of an unfinished event.
#[derive(Debug)]
pub struct SseParser {
    buffer: Vec<u8>,
    max_event_bytes: usize,
    /// The stream's start was read: a byte order mark there is dropped,
    /// as an event stream's reader drops it.
    started: bool,
}

impl SseParser {
    pub fn new(max_event_bytes: usize) -> Self {
        Self {
            buffer: Vec::new(),
            max_event_bytes,
            started: false,
        }
    }

    /// The events `chunk` completes, in order.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>, EventTooLarge> {
        self.buffer.extend_from_slice(chunk);
        if !self.started {
            const BOM: &[u8] = b"\xEF\xBB\xBF";
            if self.buffer.len() < BOM.len() && BOM.starts_with(&self.buffer) {
                // Perhaps a mark split across chunks: wait for more.
                return Ok(Vec::new());
            }
            if self.buffer.starts_with(BOM) {
                self.buffer.drain(..BOM.len());
            }
            self.started = true;
        }
        let mut events = Vec::new();
        while let Some(end) = event_end(&self.buffer) {
            let raw: Vec<u8> = self.buffer.drain(..end).collect();
            if raw.len() > self.max_event_bytes {
                return Err(EventTooLarge);
            }
            events.push(parse_event(raw));
        }
        if self.buffer.len() > self.max_event_bytes {
            return Err(EventTooLarge);
        }
        Ok(events)
    }

    /// What remains when the stream ends: an event not ended by a blank
    /// line, which the standard discards; passed on as received.
    pub fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.buffer)
    }
}

/// The length of the first complete event in `buffer` (through the blank
/// line that ends it, in any of the three line endings).
fn event_end(buffer: &[u8]) -> Option<usize> {
    let mut index = 0;
    let mut line_start = 0;
    while index < buffer.len() {
        let line_end = match buffer[index] {
            b'\n' => index + 1,
            b'\r' if buffer.get(index + 1) == Some(&b'\n') => index + 2,
            // A lone CR at the end may yet be followed by LF.
            b'\r' if index + 1 == buffer.len() => return None,
            b'\r' => index + 1,
            _ => {
                index += 1;
                continue;
            }
        };
        if index == line_start {
            return Some(line_end);
        }
        line_start = line_end;
        index = line_end;
    }
    None
}

fn parse_event(raw: Vec<u8>) -> SseEvent {
    let text = String::from_utf8_lossy(&raw).into_owned();
    let mut event = SseEvent {
        raw,
        ..SseEvent::default()
    };
    let mut data: Option<String> = None;
    for line in text.split(['\n', '\r']).filter(|line| !line.is_empty()) {
        if line.starts_with(':') {
            continue;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => event.event = Some(value.to_owned()),
            "id" => event.id = Some(value.to_owned()),
            "data" => match &mut data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => data = Some(value.to_owned()),
            },
            _ => {}
        }
    }
    event.data = data;
    event
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(name: &str) -> McpServerManifest {
        McpServerManifest {
            name: name.to_owned(),
            url: "https://mcp.example.com/mcp".to_owned(),
            auth: McpAuth::Bearer,
            header_name: None,
            credential: Some(format!("mcp-{name}")),
        }
    }

    fn refusal(servers: &[McpServerManifest]) -> String {
        match validate_servers(servers, &HashSet::from(["openai-main"])) {
            Err(CatalogError::InvalidGraph(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn manifest_entries_are_validated_with_messages_naming_the_entry_and_rule() {
        assert!(validate_servers(&[server("github"), server("docs-2")], &HashSet::new()).is_ok());
        let open = McpServerManifest {
            auth: McpAuth::None,
            credential: None,
            ..server("open")
        };
        let header = McpServerManifest {
            auth: McpAuth::Header,
            header_name: Some("X-Api-Key".into()),
            ..server("header")
        };
        assert!(validate_servers(&[open.clone(), header.clone()], &HashSet::new()).is_ok());

        for name in ["", "GitHub", "-a", "a-", "a_b", "a/b", &"a".repeat(64)] {
            assert!(
                refusal(&[server(name)]).contains("has an invalid `name`"),
                "{name}"
            );
        }
        assert!(refusal(&[server("a"), server("a")]).contains("`a` is declared more than once"));
        for url in [
            "ftp://mcp.example.com/",
            "https://user:pw@mcp.example.com/",
            "https://mcp.example.com/mcp?token=x",
            "https://mcp.example.com/mcp#x",
            "not a url",
            " https://mcp.example.com/",
        ] {
            let message = refusal(&[McpServerManifest {
                url: url.into(),
                ..server("bad")
            }]);
            assert!(
                message.starts_with("MCP server `bad`'s `url` must be"),
                "{message}"
            );
        }
        assert!(
            refusal(&[McpServerManifest {
                header_name: None,
                ..header.clone()
            }])
            .contains("has `auth: header` but no `header_name`")
        );
        for name in ["Authorization", "mcp-session-id", "Content-Type", "X Bad"] {
            assert!(
                refusal(&[McpServerManifest {
                    header_name: Some(name.into()),
                    ..header.clone()
                }])
                .contains("is not allowed"),
                "{name}"
            );
        }
        assert!(
            refusal(&[McpServerManifest {
                header_name: Some("X-Key".into()),
                ..server("b")
            }])
            .contains("`header_name` is only for `auth: header`")
        );
        assert!(
            refusal(&[McpServerManifest {
                credential: Some("k".into()),
                ..open
            }])
            .contains("has a `credential` but `auth: none`")
        );
        assert!(
            refusal(&[McpServerManifest {
                credential: None,
                ..server("c")
            }])
            .contains("has `auth: bearer` but no `credential`")
        );
        assert!(
            refusal(&[McpServerManifest {
                credential: Some("openai-main".into()),
                ..server("d")
            }])
            .contains("is also a provider's `adapter_instance_key`")
        );
        assert!(
            refusal(&[McpServerManifest {
                credential: Some("bad\u{1}key".into()),
                ..server("e")
            }])
            .contains("is not a valid credential key")
        );
    }

    #[test]
    fn schema_digests_ignore_key_order_and_spacing() {
        let a: Value = serde_json::from_str(
            r#"{"type":"object","properties":{"q":{"type":"string"},"n":{"type":"integer"}}}"#,
        )
        .unwrap();
        let b: Value = serde_json::from_str(
            r#"{ "properties" : { "n": {"type":"integer"}, "q": {"type": "string"} }, "type": "object" }"#,
        )
        .unwrap();
        assert_eq!(schema_digest(&a), schema_digest(&b));
        let c = json!({"type": "object", "properties": {"q": {"type": "number"}}});
        assert_ne!(schema_digest(&a), schema_digest(&c));
        assert_eq!(schema_digest(&a).len(), 64);
    }

    fn tool(name: &str, schema: Value) -> SnapshotTool {
        SnapshotTool::from_listed(&json!({"name": name, "description": "d", "inputSchema": schema}))
            .unwrap()
    }

    #[test]
    fn drift_names_added_removed_and_changed_tools() {
        let approved = vec![
            tool("search", json!({"type": "object"})),
            tool("fetch", json!({"type": "object"})),
            tool("gone", json!({"type": "object"})),
        ];
        let current = vec![
            tool("fetch", json!({"type": "object", "required": ["url"]})),
            tool("search", json!({"type": "object"})),
            tool("new", json!({"type": "object"})),
        ];
        assert_eq!(
            diff(&approved, &current),
            Drift {
                added: vec!["new".into()],
                removed: vec!["gone".into()],
                changed: vec!["fetch".into()],
            }
        );
        assert!(diff(&approved, &approved).is_empty());
        assert_eq!(snapshot_digest(&approved), {
            let mut reversed = approved.clone();
            reversed.reverse();
            snapshot_digest(&reversed)
        });
        assert_ne!(snapshot_digest(&approved), snapshot_digest(&current));
        // A long description is cut at a character boundary.
        let long =
            SnapshotTool::from_listed(&json!({"name": "x", "description": "é".repeat(3000)}))
                .unwrap();
        assert!(long.description.unwrap().len() <= MAX_TOOL_DESCRIPTION_BYTES);
        assert!(SnapshotTool::from_listed(&json!({"description": "no name"})).is_none());
    }

    fn policy() -> ToolPolicy {
        ToolPolicy {
            approved: HashMap::from([
                ("search".into(), schema_digest(&json!({"type": "object"}))),
                ("fetch".into(), schema_digest(&json!({"type": "object"}))),
                ("stale".into(), schema_digest(&json!({"type": "object"}))),
            ]),
            drifted: HashSet::from(["stale".into()]),
            permitted: None,
        }
    }

    #[test]
    fn calls_are_checked_against_approval_and_drift() {
        let policy = policy();
        assert_eq!(policy.check("search"), Ok(()));
        assert_eq!(policy.check("unknown"), Err(ToolRefusal::NotApproved));
        assert_eq!(policy.check("stale"), Err(ToolRefusal::SchemaChanged));
        // Under an access policy (D-044), only what it permits, whether
        // approved or not.
        let limited = ToolPolicy {
            permitted: Some(HashSet::from(["search".to_owned(), "unknown".to_owned()])),
            ..policy.clone()
        };
        assert_eq!(limited.check("search"), Ok(()));
        assert_eq!(limited.check("fetch"), Err(ToolRefusal::NotPermitted));
        assert_eq!(limited.check("unknown"), Err(ToolRefusal::NotApproved));
        let mut listed = json!({"tools": [
            {"name": "search", "inputSchema": {"type": "object"}},
            {"name": "fetch", "inputSchema": {"type": "object"}}
        ]});
        assert!(limited.filter_tools(&mut listed).is_empty());
        assert_eq!(listed["tools"].as_array().unwrap().len(), 1);
        assert_eq!(listed["tools"][0]["name"], "search");
        assert!(
            ToolRefusal::NotApproved
                .message("x")
                .contains("`x` is not approved")
        );
    }

    #[test]
    fn tools_list_results_keep_only_approved_unchanged_tools() {
        let mut result = json!({"tools": [
            {"name": "search", "inputSchema": {"type": "object"}},
            {"name": "fetch", "inputSchema": {"type": "object", "required": ["url"]}},
            {"name": "stale", "inputSchema": {"type": "object"}},
            {"name": "unapproved", "inputSchema": {"type": "object"}},
            {"inputSchema": {"type": "object"}}
        ], "nextCursor": "c2"});
        let drifted = policy().filter_tools(&mut result);
        let approved = policy().approved;
        assert_eq!(
            drifted,
            vec![ToolPolicy::drift_entry("fetch", &approved["fetch"])]
        );
        // A drift record holds while its approval does.
        assert_eq!(
            ToolPolicy::still_drifted(&approved, &drifted).collect::<Vec<_>>(),
            ["fetch"]
        );
        let mut reapproved = approved.clone();
        reapproved.insert("fetch".into(), "another-digest".into());
        assert_eq!(ToolPolicy::still_drifted(&reapproved, &drifted).count(), 0);
        assert_eq!(
            result,
            json!({"tools": [{"name": "search", "inputSchema": {"type": "object"}}], "nextCursor": "c2"})
        );
    }

    #[test]
    fn messages_are_classified() {
        assert_eq!(
            Message::classify(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})),
            Some(Message::Request {
                id: json!(1),
                method: "tools/list".into()
            })
        );
        assert_eq!(
            Message::classify(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"})),
            Some(Message::Notification {
                method: "notifications/initialized".into()
            })
        );
        assert_eq!(
            Message::classify(&json!({"jsonrpc": "2.0", "id": "a", "result": {}})),
            Some(Message::Response { id: json!("a") })
        );
        for invalid in [
            json!([]),
            json!({"id": 1, "method": "x"}),
            json!({"jsonrpc": "2.0", "id": null, "method": "x"}),
            json!({"jsonrpc": "2.0", "id": {"a": 1}, "method": "x"}),
            json!({"jsonrpc": "2.0", "id": 1}),
        ] {
            assert_eq!(Message::classify(&invalid), None, "{invalid}");
        }
        let error = error_response(&json!(3), codes::TIMEOUT, "late", "timeout");
        assert_eq!(error["error"]["data"]["reason"], "timeout");
        assert_eq!(error["id"], 3);
    }

    #[test]
    fn sse_events_split_across_chunks_and_line_endings() {
        let mut parser = SseParser::new(1024);
        assert!(
            parser
                .push(b"event: message\nid: 1\nda")
                .unwrap()
                .is_empty()
        );
        let events = parser
            .push(b"ta: {\"a\":1}\n\n: comment\r\ndata: x\r\ndata: y\r\n\r\ndata: z\r")
            .unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event.as_deref(), Some("message"));
        assert_eq!(events[0].id.as_deref(), Some("1"));
        assert_eq!(events[0].data.as_deref(), Some("{\"a\":1}"));
        assert_eq!(events[0].raw, b"event: message\nid: 1\ndata: {\"a\":1}\n\n");
        assert_eq!(events[1].data.as_deref(), Some("x\ny"));
        let events = parser.push(b"\n\r\n").unwrap();
        assert_eq!(events[0].data.as_deref(), Some("z"));
        assert!(parser.finish().is_empty());
        assert_eq!(events[0].with_data("{}"), b"data: {}\n\n".to_vec());
        let mut small = SseParser::new(8);
        assert_eq!(small.push(b"data: 0123456789"), Err(EventTooLarge));
    }

    #[test]
    fn tools_list_filtering_works_on_an_sse_event() {
        let body = json!({"jsonrpc": "2.0", "id": 2, "result": {"tools": [
            {"name": "search", "inputSchema": {"type": "object"}},
            {"name": "unapproved", "inputSchema": {}}
        ]}});
        let mut parser = SseParser::new(4096);
        let events = parser
            .push(format!("event: message\nid: e1\ndata: {body}\n\n").as_bytes())
            .unwrap();
        let mut message: Value = serde_json::from_str(events[0].data.as_deref().unwrap()).unwrap();
        policy().filter_tools(&mut message["result"]);
        let rewritten = events[0].with_data(&message.to_string());
        let reparsed = SseParser::new(4096).push(&rewritten).unwrap();
        assert_eq!(reparsed[0].event.as_deref(), Some("message"));
        assert_eq!(reparsed[0].id.as_deref(), Some("e1"));
        let tools: Value = serde_json::from_str(reparsed[0].data.as_deref().unwrap()).unwrap();
        assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 1);
        assert_eq!(tools["result"]["tools"][0]["name"], "search");
    }

    #[test]
    fn only_lifecycle_and_tools_are_served() {
        for method in [
            "initialize",
            "ping",
            "tools/list",
            "tools/call",
            "logging/setLevel",
        ] {
            assert!(method_served(method), "{method}");
        }
        for method in [
            "resources/list",
            "resources/read",
            "prompts/get",
            "completion/complete",
        ] {
            assert!(!method_served(method), "{method}");
        }
        let mut result = json!({"capabilities": {"tools": {}, "resources": {"subscribe": true},
            "prompts": {}, "completions": {}, "logging": {}}});
        assert!(served_capabilities(&mut result));
        assert_eq!(result["capabilities"], json!({"tools": {}, "logging": {}}));
        assert!(!served_capabilities(&mut result));
    }

    #[test]
    fn a_byte_order_mark_at_the_stream_start_is_dropped() {
        let mut parser = SseParser::new(1024);
        // The mark split across chunks.
        assert!(parser.push(b"\xEF").unwrap().is_empty());
        let events = parser.push(b"\xBB\xBFdata: {\"id\":1}\n\n").unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data.as_deref(), Some("{\"id\":1}"));
        // Only at the start: later it is part of a line.
        let events = parser.push(b"\xEF\xBB\xBFdata: 2\n\n").unwrap();
        assert_eq!(events[0].data, None);
    }
}
