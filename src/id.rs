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

/// Record identifier triple: (instance_id, namespace, local_id) (spec 4).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecordRef {
    pub instance_id: String,
    pub namespace: String,
    pub local_id: String,
}

impl RecordRef {
    pub fn new(instance_id: impl Into<String>, namespace: impl Into<String>, local_id: impl Into<String>) -> Result<Self> {
        let r = RecordRef { instance_id: instance_id.into(), namespace: namespace.into(), local_id: local_id.into() };
        if r.instance_id.is_empty() || r.namespace.is_empty() || r.local_id.is_empty() {
            return Err(NexusError::new(ErrorCode::InvalidSchema, "record ref segments must not be empty"));
        }
        QualifiedId::parse(&format!("{}:{}", r.namespace, r.local_id))?;
        Ok(r)
    }

    pub fn to_value(&self) -> crate::value::Value {
        crate::value::Value::map([
            ("instance_id", self.instance_id.as_str().into()),
            ("namespace", self.namespace.as_str().into()),
            ("local_id", self.local_id.as_str().into()),
        ])
    }

    pub fn from_value(v: &crate::value::Value) -> Result<Self> {
        let inst = crate::message::req_str(v, "instance_id")?;
        let ns = crate::message::req_str(v, "namespace")?;
        let local = crate::message::req_str(v, "local_id")?;
        Self::new(inst, ns, local)
    }
}

impl fmt::Display for RecordRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}:{}", self.instance_id, self.namespace, self.local_id)
    }
}

/// Committed position of a provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frontier {
    pub revision: Revision,
    pub cursor: Cursor,
    pub tick: Tick,
}

impl Frontier {
    pub fn to_value(&self) -> crate::value::Value {
        crate::value::Value::map([
            ("revision", self.revision.0.as_str().into()),
            ("cursor", (self.cursor as i64).into()),
            ("tick", self.tick.into()),
        ])
    }

    pub fn from_value(v: &crate::value::Value) -> Result<Self> {
        let rev = crate::message::req_str(v, "revision")?;
        let cursor = u64::try_from(crate::message::req_int(v, "cursor")?)
            .map_err(|_| NexusError::new(ErrorCode::InvalidSchema, "cursor must not be negative"))?;
        let tick = crate::message::req_int(v, "tick")?;
        Ok(Frontier { revision: Revision(rev), cursor, tick })
    }
}
