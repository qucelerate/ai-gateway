//! Which model aliases an identity may call (D-056).
//!
//! A team, a service account, an API key and a user may each have a list of
//! allowed aliases: exact aliases, or patterns in which `*` stands for any
//! run of characters (`claude-*`). A request may use an alias only when it
//! matches an entry of every list that applies: its key's, the key's service
//! account's, that service account's team's and its owner's (requests carry
//! no other user). A scope with no list adds no limit; an empty list permits
//! nothing.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use super::identity::{ApiKeyId, ServiceAccountId, TeamId, UserAccountId};

/// The most entries one list may have.
pub const MAX_ENTRIES: usize = 200;
/// The longest entry, in bytes.
pub const MAX_ENTRY_BYTES: usize = 255;

/// The lists that apply to one identity. The default, with none, permits
/// every alias.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModelAccess {
    lists: Vec<Vec<String>>,
}

impl ModelAccess {
    /// No list applies: every alias is permitted.
    pub fn unrestricted() -> Self {
        Self::default()
    }

    /// The intersection of `lists`, each of which is one scope's entries.
    pub fn from_lists(lists: impl IntoIterator<Item = Vec<String>>) -> Self {
        Self {
            lists: lists.into_iter().collect(),
        }
    }

    pub fn is_unrestricted(&self) -> bool {
        self.lists.is_empty()
    }

    /// Whether `alias` matches an entry of every list.
    pub fn permits(&self, alias: &str) -> bool {
        self.lists
            .iter()
            .all(|list| list.iter().any(|entry| matches(entry, alias)))
    }
}

/// Whether `alias` matches `pattern`, where `*` matches any run of
/// characters (none included) and every other character only itself.
pub fn matches(pattern: &str, alias: &str) -> bool {
    let (pattern, alias) = (pattern.as_bytes(), alias.as_bytes());
    let (mut p, mut a) = (0, 0);
    // Where the last `*` was, and the alias position it is matched up to.
    let mut star: Option<(usize, usize)> = None;
    while a < alias.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some((p, a));
            p += 1;
        } else if p < pattern.len() && pattern[p] == alias[a] {
            p += 1;
            a += 1;
        } else if let Some((star_p, star_a)) = star {
            p = star_p + 1;
            a = star_a + 1;
            star = Some((star_p, star_a + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|byte| *byte == b'*')
}

/// What one list belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelAccessScope {
    Team(TeamId),
    ServiceAccount(ServiceAccountId),
    ApiKey(ApiKeyId),
    /// Applies to every service account the user owns, and their keys.
    User(UserAccountId),
}

impl ModelAccessScope {
    pub fn kind(self) -> &'static str {
        match self {
            Self::Team(_) => "team",
            Self::ServiceAccount(_) => "service-account",
            Self::ApiKey(_) => "api-key",
            Self::User(_) => "user",
        }
    }

    pub fn subject(self) -> Uuid {
        match self {
            Self::Team(id) => id.0,
            Self::ServiceAccount(id) => id.0,
            Self::ApiKey(id) => id.0,
            Self::User(id) => id.0,
        }
    }
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum ModelAccessError {
    #[error("aliases may have at most {MAX_ENTRIES} entries")]
    TooManyEntries,
    #[error("each alias or pattern must be 1 to {MAX_ENTRY_BYTES} bytes")]
    EntryLength,
    #[error("an alias or pattern may not contain whitespace or control characters")]
    EntryCharacters,
}

/// The body of a write.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelAccessInput {
    pub aliases: Vec<String>,
}

impl ModelAccessInput {
    /// The entries as stored: checked, without duplicates, sorted.
    pub fn validate(self) -> Result<Vec<String>, ModelAccessError> {
        if self.aliases.len() > MAX_ENTRIES {
            return Err(ModelAccessError::TooManyEntries);
        }
        for entry in &self.aliases {
            if entry.is_empty() || entry.len() > MAX_ENTRY_BYTES {
                return Err(ModelAccessError::EntryLength);
            }
            if entry.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(ModelAccessError::EntryCharacters);
            }
        }
        let mut aliases = self.aliases;
        aliases.sort_unstable();
        aliases.dedup();
        Ok(aliases)
    }
}

/// One scope's list, as the admin API shows it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ModelAccessView {
    pub id: Uuid,
    /// `team`, `service-account`, `api-key` or `user`.
    pub scope_kind: String,
    pub scope_id: Uuid,
    pub aliases: Vec<String>,
    pub version: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub updated_by: Option<Uuid>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|entry| (*entry).to_owned()).collect()
    }

    #[test]
    fn patterns_match_exactly_or_with_stars() {
        for (pattern, alias, expected) in [
            ("gpt-4o", "gpt-4o", true),
            ("gpt-4o", "gpt-4o-mini", false),
            ("gpt-4o", "gpt-4", false),
            ("claude-*", "claude-sonnet", true),
            ("claude-*", "claude-", true),
            ("claude-*", "claude", false),
            ("claude-*", "my-claude-x", false),
            ("*-mini", "gpt-4o-mini", true),
            ("*-mini", "gpt-4o-mini-2", false),
            ("*", "anything", true),
            ("*", "", true),
            ("a*b*c", "aXXbYYc", true),
            ("a*b*c", "abcabc", true),
            ("a*b*c", "acb", false),
            ("**", "x", true),
            ("emb*ing*", "embeddings-large", true),
            ("Claude-*", "claude-sonnet", false),
        ] {
            assert_eq!(matches(pattern, alias), expected, "{pattern} ~ {alias}");
        }
    }

    #[test]
    fn access_is_the_intersection_of_every_list() {
        assert!(ModelAccess::unrestricted().permits("any"));
        assert!(ModelAccess::unrestricted().is_unrestricted());
        let one = ModelAccess::from_lists([list(&["claude-*", "gpt-4o"])]);
        assert!(one.permits("claude-haiku"));
        assert!(one.permits("gpt-4o"));
        assert!(!one.permits("gpt-4o-mini"));
        let both = ModelAccess::from_lists([list(&["claude-*", "gpt-4o"]), list(&["*-haiku"])]);
        assert!(both.permits("claude-haiku"));
        assert!(!both.permits("claude-sonnet"));
        assert!(!both.permits("gpt-4o"));
        // An empty list permits nothing, whatever the others say.
        let empty = ModelAccess::from_lists([list(&["*"]), list(&[])]);
        assert!(!empty.permits("gpt-4o"));
        assert!(!empty.is_unrestricted());
    }

    #[test]
    fn input_is_checked_deduplicated_and_sorted() {
        let input = |entries: &[&str]| ModelAccessInput {
            aliases: list(entries),
        };
        assert_eq!(
            input(&["gpt-4o", "claude-*", "gpt-4o"]).validate(),
            Ok(list(&["claude-*", "gpt-4o"]))
        );
        assert_eq!(input(&[]).validate(), Ok(Vec::new()));
        assert_eq!(input(&[""]).validate(), Err(ModelAccessError::EntryLength));
        assert_eq!(
            input(&[&"a".repeat(256)]).validate(),
            Err(ModelAccessError::EntryLength)
        );
        assert!(input(&[&"a".repeat(255)]).validate().is_ok());
        assert_eq!(
            input(&["gpt 4o"]).validate(),
            Err(ModelAccessError::EntryCharacters)
        );
        assert_eq!(
            input(&["gpt\u{7}"]).validate(),
            Err(ModelAccessError::EntryCharacters)
        );
        let many: Vec<String> = (0..=MAX_ENTRIES).map(|n| format!("m{n}")).collect();
        assert_eq!(
            ModelAccessInput { aliases: many }.validate(),
            Err(ModelAccessError::TooManyEntries)
        );
    }
}
