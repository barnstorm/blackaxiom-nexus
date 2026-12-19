//! Envelopes, intents, receipts and events.

use crate::error::{ErrorCode, NexusError, Result};
use crate::id::{QualifiedId, Tick};
use crate::json;
use crate::text::Text;
use crate::value::Value;
use std::collections::{BTreeMap, BTreeSet};

pub fn req<'a>(v: &'a Value, key: &str) -> Result<&'a Value> {
    v.get(key)
        .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("missing field {key:?}")))
}

pub fn req_str(v: &Value, key: &str) -> Result<String> {
    req(v, key)?
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must be a string")))
}

pub fn req_int(v: &Value, key: &str) -> Result<i64> {
    req(v, key)?
        .as_int()
        .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must be an integer")))
}

fn opt_str(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

/// A list of strings, or empty when the key is absent.
pub fn str_list(v: &Value, key: &str) -> Result<Vec<String>> {
    match v.get(key) {
        None => Ok(Vec::new()),
        Some(Value::List(l)) => l
            .iter()
            .map(|x| {
                x.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("{key:?} must hold strings")))
            })
            .collect(),
        Some(_) => Err(NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must be a list"))),
    }
}

fn strs(v: &[String]) -> Value {
    Value::List(v.iter().map(|s| Value::Str(s.into())).collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProtocolVersion {
    pub major: u32,
    pub minor: u32,
}

pub const PROTOCOL: ProtocolVersion = ProtocolVersion { major: 1, minor: 0 };

/// Negotiate the highest mutually supported minor within one compatible major version.
pub fn negotiate(local: (ProtocolVersion, ProtocolVersion), remote: (ProtocolVersion, ProtocolVersion)) -> Result<ProtocolVersion> {
    let (lmin, lmax) = local;
    let (rmin, rmax) = remote;
    if lmin.major != lmax.major || rmin.major != rmax.major {
        return Err(NexusError::new(ErrorCode::IncompatibleVersion, "ranges must not span major versions"));
    }
    if lmax.major != rmax.major {
        return Err(NexusError::new(ErrorCode::IncompatibleVersion, "incompatible major versions"));
    }
    let hi = lmax.minor.min(rmax.minor);
    if hi < lmin.minor.max(rmin.minor) {
        return Err(NexusError::new(ErrorCode::IncompatibleVersion, "no overlapping minor version"));
    }
    Ok(ProtocolVersion { major: lmax.major, minor: hi })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Envelope {
    pub protocol: ProtocolVersion,
    pub schema_id: String,
    pub schema_version: u32,
    pub message_id: String,
    pub session_id: String,
    pub source: String,
    pub destination: String,
    pub sequence: u64,
    pub logical_tick: Tick,
    pub correlation_id: String,
    pub causation_refs: Vec<String>,
    pub payload: Value,
}

impl Envelope {
    pub fn to_value(&self) -> Value {
        Value::map([
            ("protocol", Value::map([("major", (self.protocol.major as i64).into()), ("minor", (self.protocol.minor as i64).into())])),
            ("schema", Value::map([("id", self.schema_id.as_str().into()), ("version", (self.schema_version as i64).into())])),
            ("message_id", self.message_id.as_str().into()),
            ("session_id", self.session_id.as_str().into()),
            ("source", self.source.as_str().into()),
            ("destination", self.destination.as_str().into()),
            ("sequence", (self.sequence as i64).into()),
            ("logical_tick", self.logical_tick.into()),
            ("correlation_id", self.correlation_id.as_str().into()),
            ("causation_refs", strs(&self.causation_refs)),
            ("payload", self.payload.clone()),
        ])
    }

    /// Validates the envelope before the payload is interpreted.
    pub fn from_value(v: &Value) -> Result<Envelope> {
        let p = req(v, "protocol")?;
        let s = req(v, "schema")?;
        let sequence = req_int(v, "sequence")?;
        let u32_of = |x: i64| u32::try_from(x).map_err(|_| NexusError::new(ErrorCode::InvalidSchema, "version out of range"));
        let env = Envelope {
            protocol: ProtocolVersion { major: u32_of(req_int(p, "major")?)?, minor: u32_of(req_int(p, "minor")?)? },
            schema_id: req_str(s, "id")?,
            schema_version: u32_of(req_int(s, "version")?)?,
            message_id: req_str(v, "message_id")?,
            session_id: req_str(v, "session_id")?,
            source: req_str(v, "source")?,
            destination: req_str(v, "destination")?,
            sequence: u64::try_from(sequence).map_err(|_| NexusError::new(ErrorCode::InvalidSchema, "negative sequence"))?,
            logical_tick: req_int(v, "logical_tick")?,
            correlation_id: req_str(v, "correlation_id")?,
            causation_refs: str_list(v, "causation_refs")?,
            payload: req(v, "payload")?.clone(),
        };
        QualifiedId::parse(&env.schema_id)?;
        if env.protocol.major != PROTOCOL.major {
            return Err(NexusError::new(ErrorCode::IncompatibleVersion, "unsupported protocol major version"));
        }
        Ok(env)
    }

    pub fn encode(&self) -> String {
        json::encode(&self.to_value())
    }

    pub fn decode(s: &str) -> Result<Envelope> {
        Envelope::from_value(&json::parse(s)?)
    }
}

/// Proposed operation. `operation_id` is distinct from any transport message id and is
/// stable across retransmission.
///
/// # Correlation and causal references (NEXUS §5, §9, §10; NX-R01.T3)
///
/// An `Intent` also carries two tracing fields, kept under reserved top-level keys of `parameters` so that the
/// struct's shape, every struct literal, pattern and clone in every consumer are unchanged: `correlation_id` (the
/// one id that traces this operation across engines, NEXUS §20: "Trace one correlation ID across engines") and
/// `causation_refs` (the events that caused it, NEXUS §10: "Use causal references, not a fabricated global
/// sequence, to connect them"), the envelope's own names (NEXUS §5). They are read with
/// [`correlation_id`](Self::correlation_id) and [`causation_refs`](Self::causation_refs), set with
/// [`with_correlation`](Self::with_correlation) and [`with_causation`](Self::with_causation); the domain's own
/// parameters, without them, with [`domain_parameters`](Self::domain_parameters). They are left out of
/// [`payload_hash`](Self::payload_hash): a retry may be traced differently and be the same operation (NEXUS §9). A
/// value written before they existed has neither key and reads with none (the migration); a malformed one (a
/// non-text id, an empty id, a list that is not all text) is refused `InvalidSchema`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Intent {
    pub operation_id: String,
    pub issuer_id: String,
    pub actor_ref: Option<String>,
    pub action_type: String,
    pub schema_version: u32,
    pub effective_tick: Option<Tick>,
    /// The revision each authority is expected to be at when this is committed, by provider instance id
    /// (NEXUS §9 `expected_revisions: {world: r108}`): a provider whose current `Frontier.revision` differs
    /// answers `RevisionConflict` and changes nothing.
    pub expected_revisions: BTreeMap<String, String>,
    pub execution_epoch: Option<u64>,
    pub parameters: Value,
}

/// The reserved top-level key of an [`Intent`]'s `parameters` that carries its correlation id (NEXUS §5, §20).
pub const INTENT_CORRELATION_KEY: &str = "correlation_id";
/// The reserved top-level key of an [`Intent`]'s `parameters` that carries its causal references (NEXUS §5, §10).
pub const INTENT_CAUSATION_KEY: &str = "causation_refs";

impl Intent {
    pub fn to_value(&self) -> Value {
        let mut m: BTreeMap<Text, Value> = BTreeMap::new();
        m.insert("operation_id".into(), self.operation_id.as_str().into());
        m.insert("issuer_id".into(), self.issuer_id.as_str().into());
        m.insert("action_type".into(), self.action_type.as_str().into());
        m.insert("schema_version".into(), (self.schema_version as i64).into());
        m.insert("parameters".into(), self.parameters.clone());
        if let Some(a) = &self.actor_ref {
            m.insert("actor_ref".into(), a.as_str().into());
        }
        if let Some(t) = self.effective_tick {
            m.insert("effective_tick".into(), t.into());
        }
        if !self.expected_revisions.is_empty() {
            m.insert("expected_revisions".into(), Value::Map(self.expected_revisions.iter().map(|(k, v)| (k.into(), v.as_str().into())).collect()));
        }
        if let Some(ep) = self.execution_epoch {
            m.insert("execution_epoch".into(), (ep as i64).into());
        }
        Value::Map(m.into())
    }

    /// As `to_value`, with the parameters as the domain reads them: without the tracing fields, and the null
    /// value normalized to an empty object, as `without_tracing` leaves them. The tracing fields are not added:
    /// a reader that wants them asks `correlation_id` and `causation_refs`.
    pub fn to_domain_value(&self) -> Value {
        let mut m: BTreeMap<Text, Value> = BTreeMap::new();
        m.insert("operation_id".into(), self.operation_id.as_str().into());
        m.insert("issuer_id".into(), self.issuer_id.as_str().into());
        m.insert("action_type".into(), self.action_type.as_str().into());
        m.insert("schema_version".into(), (self.schema_version as i64).into());
        m.insert(
            "parameters".into(),
            if self.parameters == Value::Null { Value::map([]) } else { self.domain_parameters() },
        );
        if let Some(a) = &self.actor_ref {
            m.insert("actor_ref".into(), a.as_str().into());
        }
        if let Some(t) = self.effective_tick {
            m.insert("effective_tick".into(), t.into());
        }
        if !self.expected_revisions.is_empty() {
            m.insert("expected_revisions".into(), Value::Map(self.expected_revisions.iter().map(|(k, v)| (k.into(), v.as_str().into())).collect()));
        }
        if let Some(ep) = self.execution_epoch {
            m.insert("execution_epoch".into(), (ep as i64).into());
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Intent> {
        let execution_epoch = match v.get("execution_epoch") {
            None | Some(Value::Null) => None,
            Some(Value::Int(i)) if *i >= 0 => Some(*i as u64),
            _ => return Err(NexusError::new(ErrorCode::InvalidSchema, "execution_epoch must be a non-negative integer")),
        };
        let intent = Intent {
            operation_id: req_str(v, "operation_id")?,
            issuer_id: req_str(v, "issuer_id")?,
            actor_ref: opt_str(v, "actor_ref"),
            action_type: req_str(v, "action_type")?,
            schema_version: u32::try_from(req_int(v, "schema_version")?)
                .map_err(|_| NexusError::new(ErrorCode::InvalidSchema, "schema_version out of range"))?,
            effective_tick: v.get("effective_tick").and_then(Value::as_int),
            expected_revisions: match v.get("expected_revisions") {
                None | Some(Value::Null) => BTreeMap::new(),
                Some(Value::Map(m)) => m.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.into(), s.to_string()))).collect(),
                Some(_) => return Err(NexusError::new(ErrorCode::InvalidSchema, "expected_revisions must be an object of strings")),
            },
            execution_epoch,
            parameters: v.get("parameters").cloned().unwrap_or(Value::Map(BTreeMap::new().into())),
        };
        // The tracing fields are validated where they are read (NEXUS §5: the receiver validates before decoding).
        intent.correlation_id()?;
        intent.causation_refs()?;
        Ok(intent)
    }

    /// The correlation id that traces this operation across engines (NEXUS §20), or none. `InvalidSchema` when the
    /// key is present and is not non-empty text.
    pub fn correlation_id(&self) -> Result<Option<&str>> {
        match self.parameters.get(INTENT_CORRELATION_KEY) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Str(c)) if !c.is_empty() => Ok(Some(c.as_str())),
            Some(Value::Str(_)) => Err(NexusError::new(ErrorCode::InvalidSchema, "correlation_id must not be empty, or absent")),
            Some(_) => Err(NexusError::new(ErrorCode::InvalidSchema, "correlation_id must be text, or absent")),
        }
    }

    /// The events that caused this operation (NEXUS §10), in the order given; empty where none is named.
    /// `InvalidSchema` when the key is present and is not a list of non-empty text.
    pub fn causation_refs(&self) -> Result<Vec<String>> {
        match self.parameters.get(INTENT_CAUSATION_KEY) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::List(l)) => l
                .iter()
                .map(|x| {
                    x.as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "causation_refs must hold non-empty text"))
                })
                .collect(),
            Some(_) => Err(NexusError::new(ErrorCode::InvalidSchema, "causation_refs must be a list of text, or absent")),
        }
    }

    /// The parameters as the domain reads them: `parameters` without the two tracing keys.
    pub fn domain_parameters(&self) -> Value {
        match &self.parameters {
            Value::Map(m) if m.contains_key(INTENT_CORRELATION_KEY) || m.contains_key(INTENT_CAUSATION_KEY) => {
                Value::Map(m.iter().filter(|(k, _)| k.as_str() != INTENT_CORRELATION_KEY && k.as_str() != INTENT_CAUSATION_KEY).map(|(k, v)| (k.clone(), v.clone())).collect())
            }
            other => other.clone(),
        }
    }

    /// This intent, traced under `correlation` (non-empty text; an empty one clears it).
    pub fn with_correlation(mut self, correlation: impl Into<String>) -> Self {
        let c = correlation.into();
        self.parameters = Self::with_key(self.parameters, INTENT_CORRELATION_KEY, if c.is_empty() { None } else { Some(Value::Str(c.into())) });
        self
    }

    /// This intent, caused by `causes` (the events that caused it, NEXUS §10; duplicates are dropped, order kept).
    pub fn with_causation(mut self, causes: Vec<String>) -> Self {
        let mut seen = BTreeSet::new();
        let causes: Vec<String> = causes.into_iter().filter(|c| !c.is_empty() && seen.insert(c.clone())).collect();
        self.parameters = Self::with_key(self.parameters, INTENT_CAUSATION_KEY, if causes.is_empty() { None } else { Some(Value::List(causes.iter().map(|c| Value::Str(c.into())).collect())) });
        self
    }

    /// This intent with no tracing fields.
    pub fn without_tracing(mut self) -> Self {
        self.parameters = if self.parameters == Value::Null { Value::map([]) } else { self.domain_parameters() };
        self
    }

    /// Whether the form the world reads of this message differs from the message itself: its parameters carry
    /// either tracing field, or are the null value (which `without_tracing` normalizes to an empty object). A
    /// sender makes the domain form only when this holds; otherwise the message is sent as it is, uncopied.
    pub(crate) fn needs_domain_form(&self) -> bool {
        match &self.parameters {
            Value::Map(m) => m.contains_key(INTENT_CORRELATION_KEY) || m.contains_key(INTENT_CAUSATION_KEY),
            Value::Null => true,
            _ => false,
        }
    }

    fn with_key(parameters: Value, key: &str, value: Option<Value>) -> Value {
        let mut m = match parameters {
            Value::Map(m) => m,
            Value::Null => BTreeMap::new().into(),
            other => return other,
        };
        match value {
            Some(v) => {
                m.insert(key.into(), v);
            }
            // Looked for first: parameters that do not say it are shared, not copied.
            None if m.contains_key(key) => {
                m.remove(key);
            }
            None => {}
        }
        Value::Map(m)
    }

    /// Canonical hash of the semantic payload: what the operation does. The operation id, the tick it is
    /// scheduled for, the revisions it expects and the tracing fields are not part of it (NEXUS §9: a retry may carry
    /// a new tick, new expected revisions or another trace and still be the same operation; a different payload under
    /// the same id is refused).
    pub fn payload_hash(&self) -> String {
        // The canonical encoding of `to_value` less those fields, written without building it.
        let mut out = String::with_capacity(256);
        let mut text = |before: &str, value: &str| {
            out.push_str(before);
            json::write_str(value, &mut out);
        };
        text("{\"action_type\":", &self.action_type);
        if let Some(actor) = &self.actor_ref {
            text(",\"actor_ref\":", actor);
        }
        if let Some(epoch) = self.execution_epoch {
            out.push_str(&format!(",\"execution_epoch\":{}", epoch as i64));
        }
        out.push_str(",\"issuer_id\":");
        json::write_str(&self.issuer_id, &mut out);
        out.push_str(",\"parameters\":");
        match &self.parameters {
            Value::Map(m) => json::write_fields(m.iter().map(|(k, v)| (k.as_str(), v)).filter(|(k, _)| !matches!(*k, INTENT_CORRELATION_KEY | INTENT_CAUSATION_KEY)), &mut out),
            other => out.push_str(&json::encode(other)),
        }
        out.push_str(&format!(",\"schema_version\":{}}}", self.schema_version as i64));
        json::sha256_hex(out.as_bytes())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Queued,
    Accepted,
    Running,
    Completed,
    Failed,
    Rejected,
    Cancelled,
    Expired,
    Reconciling,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Queued => "queued",
            Status::Accepted => "accepted",
            Status::Running => "running",
            Status::Completed => "completed",
            Status::Failed => "failed",
            Status::Rejected => "rejected",
            Status::Cancelled => "cancelled",
            Status::Expired => "expired",
            Status::Reconciling => "reconciling",
        }
    }

    pub fn parse(s: &str) -> Option<Status> {
        use Status::*;
        [Queued, Accepted, Running, Completed, Failed, Rejected, Cancelled, Expired, Reconciling]
            .into_iter()
            .find(|x| x.as_str() == s)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Status::Completed | Status::Failed | Status::Rejected | Status::Cancelled | Status::Expired)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub operation_id: String,
    pub status: Status,
    pub code: Option<ErrorCode>,
    pub message: String,
    pub details: Value,
    pub authority_revision: Option<String>,
    pub event_refs: Vec<String>,
    pub external_task_id: Option<String>,
}

impl Receipt {
    pub fn new(operation_id: &str, status: Status) -> Receipt {
        Receipt {
            operation_id: operation_id.to_string(),
            status,
            code: None,
            message: String::new(),
            details: Value::Null,
            authority_revision: None,
            event_refs: Vec::new(),
            external_task_id: None,
        }
    }

    pub fn rejected(operation_id: &str, e: &NexusError) -> Receipt {
        Receipt {
            code: Some(e.code),
            message: e.message.clone(),
            details: e.details.clone(),
            ..Receipt::new(operation_id, Status::Rejected)
        }
    }

    pub fn from_value(v: &Value) -> Result<Receipt> {
        let status = req_str(v, "status")?;
        let code = match opt_str(v, "code") {
            None => None,
            Some(c) => Some(ErrorCode::parse(&c).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "unknown error code"))?),
        };
        Ok(Receipt {
            operation_id: req_str(v, "operation_id")?,
            status: Status::parse(&status).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "unknown status"))?,
            code,
            message: opt_str(v, "message").unwrap_or_default(),
            details: v.get("details").cloned().unwrap_or(Value::Null),
            authority_revision: opt_str(v, "authority_revision"),
            event_refs: str_list(v, "event_refs")?,
            external_task_id: opt_str(v, "external_task_id"),
        })
    }

    pub fn to_value(&self) -> Value {
        let mut m: BTreeMap<Text, Value> = BTreeMap::new();
        m.insert("operation_id".into(), self.operation_id.as_str().into());
        m.insert("status".into(), self.status.as_str().into());
        m.insert("message".into(), self.message.as_str().into());
        m.insert("details".into(), self.details.clone());
        m.insert("event_refs".into(), strs(&self.event_refs));
        if let Some(c) = self.code {
            m.insert("code".into(), c.as_str().into());
        }
        if let Some(r) = &self.authority_revision {
            m.insert("authority_revision".into(), r.as_str().into());
        }
        if let Some(tid) = &self.external_task_id {
            m.insert("external_task_id".into(), tid.as_str().into());
        }
        Value::Map(m.into())
    }
}

/// Visibility policy name; the provider interprets it against the observer.
pub type Visibility = String;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub event_id: String,
    pub source: String,
    pub sequence: u64,
    pub tick: Tick,
    pub event_type: String,
    pub actor_id: Option<String>,
    pub subject_ids: Vec<String>,
    pub payload: Value,
    pub cause_event_ids: Vec<String>,
    pub correlation_id: Option<String>,
    pub visibility: Visibility,
    pub schema_version: u32,
}

impl Event {
    /// This event saying `payload` instead, its own payload not copied.
    pub fn with_payload(&self, payload: Value) -> Event {
        Event {
            event_id: self.event_id.clone(),
            source: self.source.clone(),
            sequence: self.sequence,
            tick: self.tick,
            event_type: self.event_type.clone(),
            actor_id: self.actor_id.clone(),
            subject_ids: self.subject_ids.clone(),
            payload,
            cause_event_ids: self.cause_event_ids.clone(),
            correlation_id: self.correlation_id.clone(),
            visibility: self.visibility.clone(),
            schema_version: self.schema_version,
        }
    }

    /// The observers a `witnessed` event names (`crate::provider::WITNESSED`), in the order it lists them.
    pub fn witnesses(&self) -> Vec<String> {
        self.witnessed_by().map(str::to_string).collect()
    }

    /// As [`witnesses`](Self::witnesses), to be read.
    pub fn witnessed_by(&self) -> impl Iterator<Item = &str> {
        self.payload.get("witnesses").and_then(Value::as_list).unwrap_or(&[]).iter().filter_map(Value::as_str)
    }

    /// Projects entity references in the event to actor IDs using the consumer's bindings.
    /// Call on an observer-scoped event. The committed payload and visibility stay intact.
    pub fn actor_fields(&self, mut actor_of: impl FnMut(&str) -> Option<String>) -> BTreeMap<Text, Value> {
        let mut fields: BTreeMap<_, _> = self.payload.as_map().into_iter().flatten()
            .filter_map(|(field, value)| Some((field.clone(), actor_of(value.as_str()?)?.into())))
            .collect();
        if let Some(actor) = self.actor_id.as_deref().and_then(actor_of) {
            fields.insert("actor".into(), actor.into());
        }
        fields
    }

    pub fn to_value(&self) -> Value {
        let mut m: BTreeMap<Text, Value> = BTreeMap::new();
        m.insert("event_id".into(), self.event_id.as_str().into());
        m.insert("source".into(), self.source.as_str().into());
        m.insert("sequence".into(), (self.sequence as i64).into());
        m.insert("tick".into(), self.tick.into());
        m.insert("type".into(), self.event_type.as_str().into());
        m.insert("subject_ids".into(), strs(&self.subject_ids));
        m.insert("payload".into(), self.payload.clone());
        m.insert("cause_event_ids".into(), strs(&self.cause_event_ids));
        m.insert("visibility".into(), self.visibility.as_str().into());
        m.insert("schema_version".into(), (self.schema_version as i64).into());
        if let Some(a) = &self.actor_id {
            m.insert("actor_id".into(), a.as_str().into());
        }
        if let Some(c) = &self.correlation_id {
            m.insert("correlation_id".into(), c.as_str().into());
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Event> {
        Ok(Event {
            event_id: req_str(v, "event_id")?,
            source: req_str(v, "source")?,
            sequence: u64::try_from(req_int(v, "sequence")?).map_err(|_| NexusError::new(ErrorCode::InvalidSchema, "negative sequence"))?,
            tick: req_int(v, "tick")?,
            event_type: req_str(v, "type")?,
            actor_id: opt_str(v, "actor_id"),
            subject_ids: str_list(v, "subject_ids")?,
            payload: req(v, "payload")?.clone(),
            cause_event_ids: str_list(v, "cause_event_ids")?,
            correlation_id: opt_str(v, "correlation_id"),
            visibility: req_str(v, "visibility")?,
            schema_version: u32::try_from(req_int(v, "schema_version")?).map_err(|_| NexusError::new(ErrorCode::InvalidSchema, "bad schema_version"))?,
        })
    }
}
