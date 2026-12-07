//! An MCP server's policy (Phase 15 M2, D-044): who may use the server and
//! which of its tools, how often and how many at once each service account
//! may call them, and what a call costs.
//!
//! A server without a policy, or whose policy sets no `access`, is open to
//! every `mcp` key of the organization, as in M1. Once `access` is set the
//! server is closed to everyone it does not name: only the service accounts
//! and teams it lists may use it, and only the tools it lists (or every
//! approved tool, when it lists none). Limits and prices apply whether or
//! not access is set.
//!
//! Nothing here does I/O: the admin API validates and stores the policy,
//! and the proxy asks it what a caller may do.

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use super::mcp::MAX_TOOL_NAME_BYTES;

/// Service accounts, and teams, one policy may name.
pub const MAX_PRINCIPALS: usize = 200;
/// Tools one list or map of a policy may name.
pub const MAX_POLICY_TOOLS: usize = super::mcp::MAX_SNAPSHOT_TOOLS;
/// The largest calls-per-minute and calls-in-flight limit, as the gateway's
/// own rate limits take.
pub const MAX_CALL_LIMIT: u32 = super::rate_limit::MAX_LIMIT;
/// The largest price of one call, in minor units.
pub const MAX_CALL_PRICE_MINOR: i64 = 1_000_000_000_000;

/// Who may use a server, and which of its tools.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpAccess {
    /// Service accounts that may use the server.
    #[serde(default)]
    pub service_account_ids: Vec<Uuid>,
    /// Teams whose service accounts may use the server.
    #[serde(default)]
    pub team_ids: Vec<Uuid>,
    /// The tools they may see and call; absent for every approved tool.
    #[serde(default)]
    pub tools: Option<Vec<String>>,
}

/// Limits on one service account's calls of one tool.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CallLimit {
    /// Calls admitted in any 60 seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls_per_minute: Option<u32>,
    /// Calls in flight at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent: Option<u32>,
}

/// A server's limits: for every tool, and for chosen tools instead.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpLimits {
    /// The limits of every tool that has none of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<CallLimit>,
    /// A tool's own limits, which replace the default for it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, CallLimit>,
}

/// What a call of each priced tool costs.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpPrices {
    /// The currency of the prices and of the budgets they are charged to.
    pub currency: String,
    /// Minor units per call, by tool. A tool not listed costs nothing.
    #[serde(default)]
    pub tools: BTreeMap<String, i64>,
}

/// A policy as set: a write replaces the whole policy.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpPolicyInput {
    /// Absent: the server is open to every `mcp` key of the organization.
    #[serde(default)]
    pub access: Option<McpAccess>,
    #[serde(default)]
    pub limits: McpLimits,
    /// Absent: every call costs nothing.
    #[serde(default)]
    pub prices: Option<McpPrices>,
}

#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum McpPolicyError {
    #[error("access may name at most 200 service_account_ids and 200 team_ids")]
    TooManyPrincipals,
    #[error("a policy may name at most 1024 tools in each list or map")]
    TooManyTools,
    #[error("tool names must be 1 to 256 bytes")]
    InvalidToolName,
    #[error(
        "each limit sets calls_per_minute or max_concurrent, each between 1 and 1000000; `{0}` does not"
    )]
    InvalidLimit(String),
    #[error("prices.currency must be a three-letter code such as USD")]
    InvalidCurrency,
    #[error("each price must be between 0 and 1000000000000 minor units; `{0}`'s is not")]
    InvalidPrice(String),
    #[error("a listed team does not exist in this organization")]
    UnknownTeam,
    #[error("a listed service account does not exist in this organization")]
    UnknownServiceAccount,
}

fn valid_tool_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_TOOL_NAME_BYTES
}

impl CallLimit {
    fn valid(self) -> bool {
        let within = |limit: Option<u32>| limit.is_none_or(|l| (1..=MAX_CALL_LIMIT).contains(&l));
        (self.calls_per_minute.is_some() || self.max_concurrent.is_some())
            && within(self.calls_per_minute)
            && within(self.max_concurrent)
    }
}

impl McpPolicyInput {
    /// Checks the input and returns it with each list sorted and without
    /// repeats, so the same policy is always stored the same way.
    pub fn validate(mut self) -> Result<Self, McpPolicyError> {
        if let Some(access) = &mut self.access {
            // Counted as sent, repeats included.
            if access.service_account_ids.len() > MAX_PRINCIPALS
                || access.team_ids.len() > MAX_PRINCIPALS
            {
                return Err(McpPolicyError::TooManyPrincipals);
            }
            access.service_account_ids.sort_unstable();
            access.service_account_ids.dedup();
            access.team_ids.sort_unstable();
            access.team_ids.dedup();
            if let Some(tools) = &mut access.tools {
                if tools.len() > MAX_POLICY_TOOLS {
                    return Err(McpPolicyError::TooManyTools);
                }
                if !tools.iter().all(|tool| valid_tool_name(tool)) {
                    return Err(McpPolicyError::InvalidToolName);
                }
                tools.sort_unstable();
                tools.dedup();
            }
        }
        if self.limits.tools.len() > MAX_POLICY_TOOLS {
            return Err(McpPolicyError::TooManyTools);
        }
        if let Some(limit) = self.limits.default
            && !limit.valid()
        {
            return Err(McpPolicyError::InvalidLimit("default".into()));
        }
        for (tool, limit) in &self.limits.tools {
            if !valid_tool_name(tool) {
                return Err(McpPolicyError::InvalidToolName);
            }
            if !limit.valid() {
                return Err(McpPolicyError::InvalidLimit(tool.clone()));
            }
        }
        if let Some(prices) = &self.prices {
            if prices.currency.len() != 3
                || !prices.currency.bytes().all(|b| b.is_ascii_uppercase())
            {
                return Err(McpPolicyError::InvalidCurrency);
            }
            if prices.tools.len() > MAX_POLICY_TOOLS {
                return Err(McpPolicyError::TooManyTools);
            }
            for (tool, price) in &prices.tools {
                if !valid_tool_name(tool) {
                    return Err(McpPolicyError::InvalidToolName);
                }
                if !(0..=MAX_CALL_PRICE_MINOR).contains(price) {
                    return Err(McpPolicyError::InvalidPrice(tool.clone()));
                }
            }
        }
        Ok(self)
    }
}

/// A server's policy as the admin API shows it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct McpPolicyView {
    pub server: String,
    pub access: Option<McpAccess>,
    pub limits: McpLimits,
    pub prices: Option<McpPrices>,
    /// 0 while the server has no policy; then the `ETag` version.
    pub version: u64,
    pub updated_at: Option<DateTime<Utc>>,
}

impl McpPolicyView {
    /// A server without a policy: open to every `mcp` key, unlimited and
    /// unpriced.
    pub fn unset(server: &str) -> Self {
        Self {
            server: server.to_owned(),
            access: None,
            limits: McpLimits::default(),
            prices: None,
            version: 0,
            updated_at: None,
        }
    }
}

/// A server's policy in force, as the proxy applies it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpServerPolicy {
    pub access: Option<McpAccess>,
    pub limits: McpLimits,
    pub prices: Option<McpPrices>,
    /// Names the prices a reservation holds, in its price snapshot: when
    /// the policy was last written, or `unpriced` without one.
    pub price_version: String,
    /// Stored limits or prices no longer read (a hand edit): every call is
    /// refused rather than admitted unlimited or free.
    pub unreadable: bool,
}

impl Default for McpServerPolicy {
    /// No policy: open, unlimited and unpriced.
    fn default() -> Self {
        Self {
            access: None,
            limits: McpLimits::default(),
            prices: None,
            price_version: "unpriced".to_owned(),
            unreadable: false,
        }
    }
}

/// The price of one call of a tool.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CallPrice {
    pub currency: String,
    pub minor: i64,
}

/// The currency an unpriced call is reserved in when the server's policy
/// names none. Its reservation holds nothing, so no budget is read.
pub const UNPRICED_CURRENCY: &str = "USD";

impl McpServerPolicy {
    /// Whether a key of `service_account` (of `team`) may use the server at
    /// all.
    pub fn admits(&self, team: Option<Uuid>, service_account: Uuid) -> bool {
        match &self.access {
            None => true,
            Some(access) => {
                access.service_account_ids.contains(&service_account)
                    || team.is_some_and(|team| access.team_ids.contains(&team))
            }
        }
    }

    /// The tools an admitted caller may see and call: `None` for every
    /// approved tool.
    pub fn permitted_tools(&self) -> Option<HashSet<String>> {
        self.access
            .as_ref()
            .and_then(|access| access.tools.as_ref())
            .map(|tools| tools.iter().cloned().collect())
    }

    /// The limits on calls of `tool`: its own, else the server's default.
    pub fn limit(&self, tool: &str) -> Option<CallLimit> {
        self.limits.tools.get(tool).copied().or(self.limits.default)
    }

    /// What one call of `tool` costs: its price, or zero in the policy's
    /// currency (or [`UNPRICED_CURRENCY`]) when it has none.
    pub fn price(&self, tool: &str) -> CallPrice {
        match &self.prices {
            Some(prices) => CallPrice {
                currency: prices.currency.clone(),
                minor: prices.tools.get(tool).copied().unwrap_or(0),
            },
            None => CallPrice {
                currency: UNPRICED_CURRENCY.to_owned(),
                minor: 0,
            },
        }
    }
}

/// Which limit refused a call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CallLimitKind {
    CallsPerMinute,
    Concurrency,
}

impl CallLimitKind {
    /// The policy field that sets the limit.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CallsPerMinute => "calls_per_minute",
            Self::Concurrency => "max_concurrent",
        }
    }
}

/// A call over one of its tool's limits, and how long until it could be
/// admitted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CallLimitBreach {
    pub kind: CallLimitKind,
    pub retry_after_seconds: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn policy(value: serde_json::Value) -> Result<McpPolicyInput, McpPolicyError> {
        serde_json::from_value::<McpPolicyInput>(value)
            .unwrap()
            .validate()
    }

    #[test]
    fn an_empty_policy_leaves_the_server_open_unlimited_and_free() {
        let input = policy(json!({})).unwrap();
        assert_eq!(input, McpPolicyInput::default());
        let applied = McpServerPolicy::default();
        assert!(applied.admits(None, Uuid::new_v4()));
        assert_eq!(applied.permitted_tools(), None);
        assert_eq!(applied.limit("search"), None);
        assert_eq!(
            applied.price("search"),
            CallPrice {
                currency: "USD".into(),
                minor: 0
            }
        );
    }

    #[test]
    fn access_denies_everyone_it_does_not_name() {
        let (account, team, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let input = policy(json!({"access": {
            "service_account_ids": [account, account],
            "team_ids": [team],
            "tools": ["search", "fetch", "search"]
        }}))
        .unwrap();
        let access = input.access.clone().unwrap();
        // Lists are kept sorted, without repeats.
        assert_eq!(access.service_account_ids, [account]);
        assert_eq!(access.tools.as_deref().unwrap(), ["fetch", "search"]);
        let applied = McpServerPolicy {
            access: input.access,
            ..McpServerPolicy::default()
        };
        assert!(applied.admits(None, account));
        assert!(applied.admits(Some(team), other));
        assert!(!applied.admits(Some(Uuid::new_v4()), other));
        assert!(!applied.admits(None, other));
        assert_eq!(
            applied.permitted_tools(),
            Some(HashSet::from(["search".to_owned(), "fetch".to_owned()]))
        );
        // Named, but nobody: closed to all.
        let closed = McpServerPolicy {
            access: Some(McpAccess::default()),
            ..McpServerPolicy::default()
        };
        assert!(!closed.admits(Some(team), account));
        // Every approved tool when the access lists none.
        let all = McpServerPolicy {
            access: Some(McpAccess {
                service_account_ids: vec![account],
                ..McpAccess::default()
            }),
            ..McpServerPolicy::default()
        };
        assert_eq!(all.permitted_tools(), None);
    }

    #[test]
    fn any_tool_name_is_a_key_of_its_own() {
        // JSON objects become ordinary maps: `__proto__` is just a name.
        let input = policy(json!({
            "limits": {"tools": {"__proto__": {"calls_per_minute": 7}}},
            "prices": {"currency": "USD", "tools": {"__proto__": 5, "constructor": 6}}
        }))
        .unwrap();
        let applied = McpServerPolicy {
            limits: input.limits.clone(),
            prices: input.prices.clone(),
            ..McpServerPolicy::default()
        };
        assert_eq!(
            applied
                .limit("__proto__")
                .and_then(|limit| limit.calls_per_minute),
            Some(7)
        );
        assert_eq!(applied.limit("toString"), None);
        assert_eq!(applied.price("__proto__").minor, 5);
        assert_eq!(applied.price("constructor").minor, 6);
        let written = serde_json::to_value(&input).unwrap();
        assert_eq!(
            written["limits"]["tools"]["__proto__"]["calls_per_minute"],
            7
        );
    }

    #[test]
    fn a_tool_limit_replaces_the_default() {
        let input = policy(json!({"limits": {
            "default": {"calls_per_minute": 60},
            "tools": {"slow": {"max_concurrent": 1}}
        }}))
        .unwrap();
        let applied = McpServerPolicy {
            limits: input.limits,
            ..McpServerPolicy::default()
        };
        assert_eq!(
            applied.limit("search"),
            Some(CallLimit {
                calls_per_minute: Some(60),
                max_concurrent: None
            })
        );
        assert_eq!(
            applied.limit("slow"),
            Some(CallLimit {
                calls_per_minute: None,
                max_concurrent: Some(1)
            })
        );
    }

    #[test]
    fn prices_are_per_tool_in_the_policy_currency() {
        let input =
            policy(json!({"prices": {"currency": "EUR", "tools": {"search": 25}}})).unwrap();
        let applied = McpServerPolicy {
            prices: input.prices,
            ..McpServerPolicy::default()
        };
        assert_eq!(
            applied.price("search"),
            CallPrice {
                currency: "EUR".into(),
                minor: 25
            }
        );
        assert_eq!(applied.price("other").minor, 0);
        assert_eq!(applied.price("other").currency, "EUR");
    }

    #[test]
    fn invalid_policies_are_refused_naming_the_rule() {
        let many: Vec<Uuid> = (0..=MAX_PRINCIPALS).map(|_| Uuid::new_v4()).collect();
        assert_eq!(
            policy(json!({"access": {"team_ids": many}})),
            Err(McpPolicyError::TooManyPrincipals)
        );
        assert_eq!(
            policy(json!({"access": {"tools": [""]}})),
            Err(McpPolicyError::InvalidToolName)
        );
        assert_eq!(
            policy(json!({"access": {"tools": ["x".repeat(257)]}})),
            Err(McpPolicyError::InvalidToolName)
        );
        assert_eq!(
            policy(json!({"limits": {"default": {}}})),
            Err(McpPolicyError::InvalidLimit("default".into()))
        );
        assert_eq!(
            policy(json!({"limits": {"tools": {"x": {"calls_per_minute": 0}}}})),
            Err(McpPolicyError::InvalidLimit("x".into()))
        );
        assert_eq!(
            policy(json!({"limits": {"tools": {"x": {"max_concurrent": 1_000_001}}}})),
            Err(McpPolicyError::InvalidLimit("x".into()))
        );
        for currency in ["usd", "US", "USDX", "U$D"] {
            assert_eq!(
                policy(json!({"prices": {"currency": currency}})),
                Err(McpPolicyError::InvalidCurrency),
                "{currency}"
            );
        }
        assert_eq!(
            policy(json!({"prices": {"currency": "USD", "tools": {"x": -1}}})),
            Err(McpPolicyError::InvalidPrice("x".into()))
        );
        assert!(
            serde_json::from_value::<McpPolicyInput>(json!({"acess": {}})).is_err(),
            "unknown fields are refused"
        );
    }
}
