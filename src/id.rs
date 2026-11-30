use crate::error::{ErrorCode, NexusError, Result};
use std::fmt;

/// Logical time: signed 64-bit ticks.
pub type Tick = i64;

/// Qualified identifier of the form `namespace:local`. The local part may itself
/// contain further `:` separators (e.g. `example:food`, `alife:agent:17`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct QualifiedId(String);

impl QualifiedId {
    pub fn parse(s: &str) -> Result<Self> {
        let bad = |m: &str| NexusError::new(ErrorCode::InvalidSchema, format!("invalid identifier {s:?}: {m}"));
        let (ns, local) = s.split_once(':').ok_or_else(|| bad("missing namespace"))?;
        if ns.is_empty() || local.is_empty() {
            return Err(bad("empty segment"));
        }
        if !ns.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-' | '.')) {
            return Err(bad("namespace must be [a-z0-9_.-]"));
        }
        if local.split(':').any(str::is_empty) || local.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(bad("invalid local part"));
        }
        Ok(QualifiedId(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn namespace(&self) -> &str {
        self.0.split_once(':').unwrap().0
    }

    pub fn local(&self) -> &str {
        self.0.split_once(':').unwrap().1
    }
}

impl fmt::Display for QualifiedId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Opaque revision. Revisions from different authorities must not be compared as integers;
/// equality is the only supported relation across authorities.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Revision(pub String);

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Stream-specific cursor: the sequence number of the last event consumed (0 = start).
pub type Cursor = u64;

/// Committed position of a provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frontier {
    pub revision: Revision,
    pub cursor: Cursor,
    pub tick: Tick,
}
