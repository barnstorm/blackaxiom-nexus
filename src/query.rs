//! Shared fact and query shapes (NEXUS §8; ANIMUS §6.2; OMEN §20).
//!
//! Every world provider (EDICT or a game's own world) can answer these queries through
//! `Provider::query_at` using the shared vocabulary's predicate, attribute and relationship names.

use crate::error::{ErrorCode, NexusError, Result};
use crate::id::Tick;
use crate::message::{req, req_int, req_str};
use crate::value::Value;
use std::collections::BTreeMap;

/// One authoritative fact reported by a provider (ANIMUS §6.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    pub subject: String,
    pub predicate: String,
    pub arguments: Vec<Value>,
    pub value: Value,
    pub effective_tick: Tick,
    pub revision: String,
    pub authority: String,
}

impl Fact {
    pub fn new(subject: &str, predicate: &str, value: Value, effective_tick: Tick, revision: &str, authority: &str) -> Self {
        Fact {
            subject: subject.into(),
            predicate: predicate.into(),
            arguments: Vec::new(),
            value,
            effective_tick,
            revision: revision.into(),
            authority: authority.into(),
        }
    }

    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::new();
        m.insert("subject".into(), self.subject.as_str().into());
        m.insert("predicate".into(), self.predicate.as_str().into());
        if !self.arguments.is_empty() {
            m.insert("arguments".into(), Value::List(self.arguments.clone()));
        }
        m.insert("value".into(), self.value.clone());
        m.insert("effective_tick".into(), self.effective_tick.into());
        m.insert("revision".into(), self.revision.as_str().into());
        m.insert("authority".into(), self.authority.as_str().into());
        Value::Map(m)
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let arguments = match v.get("arguments") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::List(l)) => l.clone(),
            Some(_) => return Err(NexusError::new(ErrorCode::InvalidSchema, "fact arguments must be a list")),
        };
        Ok(Fact {
            subject: req_str(v, "subject")?,
            predicate: req_str(v, "predicate")?,
            arguments,
            value: req(v, "value")?.clone(),
            effective_tick: req_int(v, "effective_tick")?,
            revision: req_str(v, "revision")?,
            authority: req_str(v, "authority")?,
        })
    }
}

/// Canonical shared queries passed as `query: &Value` to `Provider::query_at`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SharedQuery {
    /// All facts matching optional subject and/or predicate. Returns `Fact` items.
    Facts { subject: Option<String>, predicate: Option<String> },
    /// Entities of a given `entity_type`. Returns `{id, entity_type, available}` items.
    EntitiesOfType { entity_type: String },
    /// Whether one entity is available. Returns `[{available: bool}]` (or empty if unknown).
    EntityAvailable { entity_id: String },
    /// One attribute value on an entity. Returns `[{value: ...}]` (or empty if absent).
    EntityAttr { entity_id: String, key: String },
    /// One directional relationship dimension value. Returns `[{value: int}]` (or empty if absent).
    Relationship { from: String, to: String, dimension: String },
    /// Whether an observer knows a predicate/fact. Returns `[{knows: bool, value?: ...}]`.
    ObserverKnows { observer_id: String, predicate: String },
    /// Value of a world fact by predicate (and optional subject). Returns `[{value: ...}]`.
    WorldFact { predicate: String, subject: Option<String> },
    /// What a holder believes, as the world keeps it (NEXUS §7: persistent beliefs are the world's, with
    /// authorised updates from agency), optionally about one subject. Returns `{id, holder, subject, predicate,
    /// value, confidence, sources, fact?}` items; the observer must hold the holder's belief policy or be
    /// unrestricted, else nothing.
    Beliefs { holder: String, subject: Option<String> },
    /// The goals a holder has, as the world keeps them (NEXUS §7: persistent goals are the world's, with
    /// authorised updates from agency), optionally one by name. Returns `{id, holder, name, status, deadline_tick?,
    /// priority?}` items with the world's status (active, completed, expired, cancelled).
    Goals { holder: String, name: Option<String> },
}

impl SharedQuery {
    pub fn to_value(&self) -> Value {
        match self {
            SharedQuery::Facts { subject, predicate } => {
                let mut m = BTreeMap::new();
                m.insert("kind".into(), "facts".into());
                if let Some(s) = subject {
                    m.insert("subject".into(), s.as_str().into());
                }
                if let Some(p) = predicate {
                    m.insert("predicate".into(), p.as_str().into());
                }
                Value::Map(m)
            }
            SharedQuery::EntitiesOfType { entity_type } => Value::map([("kind", "entities_of_type".into()), ("entity_type", entity_type.as_str().into())]),
            SharedQuery::EntityAvailable { entity_id } => Value::map([("kind", "entity_available".into()), ("entity_id", entity_id.as_str().into())]),
            SharedQuery::EntityAttr { entity_id, key } => Value::map([("kind", "entity_attr".into()), ("entity_id", entity_id.as_str().into()), ("key", key.as_str().into())]),
            SharedQuery::Relationship { from, to, dimension } => {
                Value::map([("kind", "relationship".into()), ("from", from.as_str().into()), ("to", to.as_str().into()), ("dimension", dimension.as_str().into())])
            }
            SharedQuery::ObserverKnows { observer_id, predicate } => {
                Value::map([("kind", "observer_knows".into()), ("observer_id", observer_id.as_str().into()), ("predicate", predicate.as_str().into())])
            }
            SharedQuery::WorldFact { predicate, subject } => {
                let mut m = BTreeMap::new();
                m.insert("kind".into(), "world_fact".into());
                m.insert("predicate".into(), predicate.as_str().into());
                if let Some(s) = subject {
                    m.insert("subject".into(), s.as_str().into());
                }
                Value::Map(m)
            }
            SharedQuery::Beliefs { holder, subject } => {
                let mut m = BTreeMap::new();
                m.insert("kind".into(), "beliefs".into());
                m.insert("holder".into(), holder.as_str().into());
                if let Some(s) = subject {
                    m.insert("subject".into(), s.as_str().into());
                }
                Value::Map(m)
            }
            SharedQuery::Goals { holder, name } => {
                let mut m = BTreeMap::new();
                m.insert("kind".into(), "goals".into());
                m.insert("holder".into(), holder.as_str().into());
                if let Some(n) = name {
                    m.insert("name".into(), n.as_str().into());
                }
                Value::Map(m)
            }
        }
    }

    /// Parses a shared query if `v` names one of the shared query kinds; returns `Ok(None)` for
    /// engine-specific query kinds so a provider can fall through to its own queries.
    pub fn try_from_value(v: &Value) -> Result<Option<Self>> {
        let Some(kind) = v.get("kind").and_then(Value::as_str) else {
            return Ok(None);
        };
        let opt_s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        match kind {
            "facts" => Ok(Some(SharedQuery::Facts { subject: opt_s("subject"), predicate: opt_s("predicate") })),
            "entities_of_type" => Ok(Some(SharedQuery::EntitiesOfType { entity_type: req_str(v, "entity_type")? })),
            "entity_available" => Ok(Some(SharedQuery::EntityAvailable { entity_id: req_str(v, "entity_id")? })),
            "entity_attr" => Ok(Some(SharedQuery::EntityAttr { entity_id: req_str(v, "entity_id")?, key: req_str(v, "key")? })),
            "relationship" => Ok(Some(SharedQuery::Relationship {
                from: req_str(v, "from")?,
                to: req_str(v, "to")?,
                dimension: req_str(v, "dimension")?,
            })),
            "observer_knows" => Ok(Some(SharedQuery::ObserverKnows {
                observer_id: req_str(v, "observer_id")?,
                predicate: req_str(v, "predicate")?,
            })),
            "world_fact" => Ok(Some(SharedQuery::WorldFact { predicate: req_str(v, "predicate")?, subject: opt_s("subject") })),
            "beliefs" => Ok(Some(SharedQuery::Beliefs { holder: req_str(v, "holder")?, subject: opt_s("subject") })),
            "goals" => Ok(Some(SharedQuery::Goals { holder: req_str(v, "holder")?, name: opt_s("name") })),
            _ => Ok(None),
        }
    }
}

/// How much of a resource an account holds, as the world keeps it: the shared account-quantity query (SYS-06; NEXUS 13,
/// 15). Written `{kind: "balance", account, resource}` and answered with one item, [`Balance`] (`{balance, available}`),
/// or `UNKNOWN_REFERENCE` for an account the world does not keep. A host or a coordinator reading quantities (a change
/// of representation, ANIMUS 12.1) sends it to whatever fills the world slot; a world that keeps accounts answers it.
/// It is the query the reference world already answers (EDICT's `balance`), named here as the contract's so a world
/// that is not EDICT answers the same name (rule 2). It is kept apart from [`SharedQuery`] so that a world without
/// accounts, which matches every `SharedQuery`, is not obliged to answer it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BalanceQuery {
    pub account: String,
    pub resource: String,
}

impl BalanceQuery {
    /// The query's `kind`.
    pub const KIND: &'static str = "balance";

    pub fn to_value(&self) -> Value {
        Value::map([("kind", Self::KIND.into()), ("account", self.account.as_str().into()), ("resource", self.resource.as_str().into())])
    }

    /// Reads the query when `v` is one (`kind` is [`KIND`](Self::KIND)); `Ok(None)` for another kind, so that a world
    /// can try its other queries; `InvalidSchema` for a balance query without its account or resource.
    pub fn try_from_value(v: &Value) -> Result<Option<Self>> {
        if v.get("kind").and_then(Value::as_str) != Some(Self::KIND) {
            return Ok(None);
        }
        Ok(Some(BalanceQuery { account: req_str(v, "account")?, resource: req_str(v, "resource")? }))
    }
}

/// The answer to a [`BalanceQuery`]: the quantity held and the part of it not reserved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Balance {
    pub balance: i64,
    pub available: i64,
}

impl Balance {
    pub fn to_value(&self) -> Value {
        Value::map([("balance", self.balance.into()), ("available", self.available.into())])
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(Balance { balance: req_int(v, "balance")?, available: req_int(v, "available")? })
    }
}
