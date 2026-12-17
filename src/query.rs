//! Shared fact and query shapes (NEXUS §8; ANIMUS §6.2; OMEN §20).
//!
//! Every world provider (EDICT or a game's own world) can answer these queries through
//! `Provider::query_at` using the shared vocabulary's predicate, attribute and relationship names.

use crate::error::{ErrorCode, NexusError, Result};
use crate::id::Tick;
use crate::message::{req, req_int, req_str};
use crate::text::Text;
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
        Value::Map(m.into())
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
///
/// Optional capability-gated shared queries live beside `SharedQuery` in this module so that a world matching
/// every `SharedQuery` exhaustively is not obliged to implement optional services: [`BalanceQuery`] for account
/// quantities (`kind = "balance"`) and [`TopologyQuery`] for the six `topology.*` capabilities (`location`,
/// `connectivity`, `route`, `proximity`, `conditions`, `opportunities`; ANIMUS §6.4, EDICT §9, D6 follow-up).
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
                Value::Map(m.into())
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
                Value::Map(m.into())
            }
            SharedQuery::Beliefs { holder, subject } => {
                let mut m = BTreeMap::new();
                m.insert("kind".into(), "beliefs".into());
                m.insert("holder".into(), holder.as_str().into());
                if let Some(s) = subject {
                    m.insert("subject".into(), s.as_str().into());
                }
                Value::Map(m.into())
            }
            SharedQuery::Goals { holder, name } => {
                let mut m = BTreeMap::new();
                m.insert("kind".into(), "goals".into());
                m.insert("holder".into(), holder.as_str().into());
                if let Some(n) = name {
                    m.insert("name".into(), n.as_str().into());
                }
                Value::Map(m.into())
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

/// The six topology capability names a world may advertise in `ServiceDescriptor::capabilities` (ANIMUS §6.4;
/// EDICT §9; D6 follow-up).
///
/// Ownership in the shared vocabulary stays with `edict:topology` (the world describes its own facts, not the
/// protocol's rules; D6 follow-up, `ARCHITECTURE.md`). NEXUS publishes the identical strings here solely so every
/// provider and consumer checks one spelling with zero second names (Rule 2). A world advertises only the kinds it
/// serves and answers any unadvertised [`TopologyQuery`] with [`ErrorCode::Unsupported`].
pub mod topology {
    /// Semantic locations and containment ([`super::TopologyQuery::Location`], wire `kind = "location"`).
    pub const LOCATIONS: &str = "topology.locations";
    /// Connectivity and traversal cost ([`super::TopologyQuery::Connectivity`], wire `kind = "connectivity"`).
    pub const CONNECTIVITY: &str = "topology.connectivity";
    /// Route estimation and route validation ([`super::TopologyQuery::Route`], wire `kind = "route"`).
    pub const ROUTE: &str = "topology.route";
    /// Spatial queries and proximity ([`super::TopologyQuery::Proximity`], wire `kind = "proximity"`).
    pub const PROXIMITY: &str = "topology.proximity";
    /// Environmental conditions and applicable place policies ([`super::TopologyQuery::Conditions`], wire `kind = "conditions"`).
    pub const CONDITIONS: &str = "topology.conditions";
    /// Resource availability and interaction opportunities ([`super::TopologyQuery::Opportunities`], wire `kind = "opportunities"`).
    pub const OPPORTUNITIES: &str = "topology.opportunities";
    /// All six capability names in ANIMUS §6.4 order.
    pub const ALL: [&str; 6] = [LOCATIONS, CONNECTIVITY, ROUTE, PROXIMITY, CONDITIONS, OPPORTUNITIES];
}

fn req_non_empty(v: &Value, key: &str) -> Result<String> {
    let s = req_str(v, key)?;
    if s.is_empty() {
        return Err(NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must not be empty")));
    }
    Ok(s)
}

fn opt_non_empty(v: &Value, key: &str) -> Result<Option<String>> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Str(s)) if !s.is_empty() => Ok(Some(s.to_string())),
        Some(Value::Str(_)) => Err(NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must not be empty"))),
        Some(_) => Err(NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must be a string"))),
    }
}

fn req_bool(v: &Value, key: &str) -> Result<bool> {
    req(v, key)?
        .as_bool()
        .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must be a bool")))
}

fn opt_bool(v: &Value, key: &str) -> Result<Option<bool>> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must be a bool"))),
    }
}

fn opt_int(v: &Value, key: &str) -> Result<Option<i64>> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Int(n)) => Ok(Some(*n)),
        Some(_) => Err(NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must be an integer"))),
    }
}

fn opt_non_neg_int(v: &Value, key: &str) -> Result<Option<i64>> {
    match opt_int(v, key)? {
        Some(n) if n < 0 => Err(NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must not be negative"))),
        other => Ok(other),
    }
}

fn opt_usize(v: &Value, key: &str) -> Result<Option<usize>> {
    match opt_non_neg_int(v, key)? {
        None => Ok(None),
        Some(n) => usize::try_from(n)
            .map(Some)
            .map_err(|_| NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} out of range"))),
    }
}

fn opt_str_list(v: &Value, key: &str) -> Result<Vec<String>> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::List(l)) => l
            .iter()
            .map(|x| match x.as_str() {
                Some(s) if !s.is_empty() => Ok(s.to_string()),
                Some(_) => Err(NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must not hold empty strings"))),
                None => Err(NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must hold strings"))),
            })
            .collect(),
        Some(_) => Err(NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must be a list"))),
    }
}

fn req_non_empty_str_list(v: &Value, key: &str) -> Result<Vec<String>> {
    let Value::List(l) = req(v, key)? else {
        return Err(NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must be a list")));
    };
    if l.is_empty() {
        return Err(NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must not be empty")));
    }
    l.iter()
        .map(|x| match x.as_str() {
            Some(s) if !s.is_empty() => Ok(s.to_string()),
            Some(_) => Err(NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must not hold empty strings"))),
            None => Err(NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must hold strings"))),
        })
        .collect()
}

fn opt_map(v: &Value, key: &str) -> Result<BTreeMap<Text, Value>> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(Value::Map(m)) => Ok(m.clone().into_inner()),
        Some(_) => Err(NexusError::new(ErrorCode::InvalidSchema, format!("field {key:?} must be a map"))),
    }
}

fn str_list_val(items: &[String]) -> Value {
    Value::List(items.iter().map(|s| s.as_str().into()).collect())
}

/// Canonical shared topology queries passed as `query: &Value` to `Provider::query_at` (ANIMUS §6.4, §14.3;
/// EDICT §9; NEXUS §8; D6 follow-up).
///
/// Each variant maps one-to-one to one of the six `topology.*` capabilities owned by `edict:topology`
/// ([`topology`]). Topology is an optional world service (Rule 1; ANIMUS §6.4: *"Expose topology as a service,
/// not a required kernel representation... A provider can expose a graph, grid, continuous space, hierarchy, or
/// no spatial model"*): this enum is kept beside [`SharedQuery`] (for the same reason as [`BalanceQuery`]) so
/// that a world without topology, which matches every [`SharedQuery`], is not obliged to answer topology queries.
/// A world advertises only the [`topology`] capabilities it serves in `ServiceDescriptor::capabilities` and
/// answers any unadvertised `TopologyQuery` with [`ErrorCode::Unsupported`].
///
/// All location, route, actor, activity, action, and resource identifiers are opaque UTF-8 strings (ANIMUS §6.4).
/// All queries are read-only, observer-scoped (concealed entries are omitted; unknown facts are never reported as
/// permitted), and frontier-bound (NEXUS §8; EDICT §21.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TopologyQuery {
    /// Semantic locations and containment (`topology.locations`, wire `kind = "location"`).
    ///
    /// - Specification: ANIMUS §6.4 (*"Semantic locations and containment"*), §14.3 (*"A location exposes
    ///   affordances, capacity, access rules, hazards, and optional connections"*); EDICT §9 (*"Represent places
    ///   as a graph. A place may belong to a parent place... A place shall contain a type, tags, capacity values,
    ///   and references to applicable policies"*).
    /// - Wire shape: `{kind: "location", location?: String, within?: String}` (`location: Some(id)` matches
    ///   `AnimusKernel::ask_location`).
    /// - Response items: [`TopologyLocation`] (`0` items if unknown or concealed from the observer).
    Location { location: Option<String>, within: Option<String> },

    /// Directed connectivity and traversal cost (`topology.connectivity`, wire `kind = "connectivity"`).
    ///
    /// - Specification: ANIMUS §6.4 (*"Connectivity and traversal cost"*); EDICT §9 (*"A directed place link
    ///   shall contain source, destination, travel cost, availability conditions, and access conditions"*,
    ///   *"Find accessible adjacent places"*).
    /// - Wire shape: `{kind: "connectivity", from?: String, to?: String, who?: String}`.
    /// - Response items: [`TopologyLink`] (`0..N` observer-visible directed links in deterministic order).
    Connectivity { from: Option<String>, to: Option<String>, who: Option<String> },

    /// Route estimation and route validation (`topology.route`, wire `kind = "route"`).
    ///
    /// - Specification: ANIMUS §6.4 (*"Route estimation and route validation"*, *"A provider may return a
    ///   distance, duration, risk, or traversal restriction"*); EDICT §9 (*"Calculate a least-cost permitted
    ///   route"*, *"Use a configured tie-break rule for routes with equal cost"*).
    /// - Wire shape: `{kind: "route", from: String, to: String, who?: String}` (matches both EDICT's `route`
    ///   query and `AnimusKernel::ask_route`).
    /// - Response items: `0` items if no observer-visible route exists; `1` [`TopologyRoute`] item otherwise.
    Route { from: String, to: String, who: Option<String> },

    /// Spatial queries and proximity (`topology.proximity`, wire `kind = "proximity"`).
    ///
    /// - Specification: ANIMUS §6.4 (*"Spatial queries and proximity"*, *"The kernel must treat location and
    ///   route identifiers as opaque values... The planner uses the returned quantities, not a provider-specific
    ///   geometry"*). Pure graph worlds with no spatial geometry omit `topology.proximity` from
    ///   `ServiceDescriptor::capabilities` and answer [`ErrorCode::Unsupported`].
    /// - Wire shape: `{kind: "proximity", origin: String, max_distance?: int, limit?: int, who?: String}`
    ///   (`max_distance` and `limit`, when present, must be non-negative).
    /// - Response items: [`TopologyProximity`] ordered by increasing `distance`, then `location` id.
    Proximity { origin: String, max_distance: Option<i64>, limit: Option<usize>, who: Option<String> },

    /// Environmental conditions and applicable place policies (`topology.conditions`, wire `kind = "conditions"`).
    ///
    /// - Specification: ANIMUS §6.4 (*"Environmental conditions"*), §14.3 (hazards, access rules); EDICT §9
    ///   (*"Determine which policies apply to a place and activity"*).
    /// - Wire shape: `{kind: "conditions", location: String, activity?: String, who?: String}`.
    /// - Response items: `0` items if `location` is unknown or concealed; `1` [`TopologyConditions`] item
    ///   otherwise (`permitted` is omitted/`None` when unknown, never reported as `true`).
    Conditions { location: String, activity: Option<String>, who: Option<String> },

    /// Resource availability and interaction opportunities (`topology.opportunities`, wire `kind = "opportunities"`).
    ///
    /// - Specification: ANIMUS §6.4 (*"Resource availability and interaction opportunities"*), §14.3 (*"An agent
    ///   discovers available affordances through its observations or authorized queries. Reserve limited-capacity
    ///   opportunities before execution"*); EDICT §9 (*"Reserve capacity for a scheduled activity"*).
    /// - Wire shape: `{kind: "opportunities", location?: String, action?: String, resource?: String, who?: String}`.
    /// - Response items: [`TopologyOpportunity`] (`0..N` observer-visible offers, affordances, or resource
    ///   availability records in deterministic order).
    Opportunities { location: Option<String>, action: Option<String>, resource: Option<String>, who: Option<String> },
}

impl TopologyQuery {
    pub const KIND_LOCATION: &'static str = "location";
    pub const KIND_CONNECTIVITY: &'static str = "connectivity";
    pub const KIND_ROUTE: &'static str = "route";
    pub const KIND_PROXIMITY: &'static str = "proximity";
    pub const KIND_CONDITIONS: &'static str = "conditions";
    pub const KIND_OPPORTUNITIES: &'static str = "opportunities";

    /// The canonical wire `kind` string of this query.
    pub fn kind(&self) -> &'static str {
        match self {
            TopologyQuery::Location { .. } => Self::KIND_LOCATION,
            TopologyQuery::Connectivity { .. } => Self::KIND_CONNECTIVITY,
            TopologyQuery::Route { .. } => Self::KIND_ROUTE,
            TopologyQuery::Proximity { .. } => Self::KIND_PROXIMITY,
            TopologyQuery::Conditions { .. } => Self::KIND_CONDITIONS,
            TopologyQuery::Opportunities { .. } => Self::KIND_OPPORTUNITIES,
        }
    }

    /// The `topology.*` capability name (`edict:topology`) a provider advertises when it serves this query.
    pub fn capability(&self) -> &'static str {
        match self {
            TopologyQuery::Location { .. } => topology::LOCATIONS,
            TopologyQuery::Connectivity { .. } => topology::CONNECTIVITY,
            TopologyQuery::Route { .. } => topology::ROUTE,
            TopologyQuery::Proximity { .. } => topology::PROXIMITY,
            TopologyQuery::Conditions { .. } => topology::CONDITIONS,
            TopologyQuery::Opportunities { .. } => topology::OPPORTUNITIES,
        }
    }

    /// Maps a wire query `kind` string to its `topology.*` capability name, or `None` for non-topology kinds.
    pub fn capability_for_kind(kind: &str) -> Option<&'static str> {
        match kind {
            Self::KIND_LOCATION => Some(topology::LOCATIONS),
            Self::KIND_CONNECTIVITY => Some(topology::CONNECTIVITY),
            Self::KIND_ROUTE => Some(topology::ROUTE),
            Self::KIND_PROXIMITY => Some(topology::PROXIMITY),
            Self::KIND_CONDITIONS => Some(topology::CONDITIONS),
            Self::KIND_OPPORTUNITIES => Some(topology::OPPORTUNITIES),
            _ => None,
        }
    }

    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::new();
        m.insert("kind".into(), self.kind().into());
        match self {
            TopologyQuery::Location { location, within } => {
                if let Some(l) = location {
                    m.insert("location".into(), l.as_str().into());
                }
                if let Some(w) = within {
                    m.insert("within".into(), w.as_str().into());
                }
            }
            TopologyQuery::Connectivity { from, to, who } => {
                if let Some(f) = from {
                    m.insert("from".into(), f.as_str().into());
                }
                if let Some(t) = to {
                    m.insert("to".into(), t.as_str().into());
                }
                if let Some(w) = who {
                    m.insert("who".into(), w.as_str().into());
                }
            }
            TopologyQuery::Route { from, to, who } => {
                m.insert("from".into(), from.as_str().into());
                m.insert("to".into(), to.as_str().into());
                if let Some(w) = who {
                    m.insert("who".into(), w.as_str().into());
                }
            }
            TopologyQuery::Proximity { origin, max_distance, limit, who } => {
                m.insert("origin".into(), origin.as_str().into());
                if let Some(d) = max_distance {
                    m.insert("max_distance".into(), (*d).into());
                }
                if let Some(n) = limit {
                    m.insert("limit".into(), i64::try_from(*n).unwrap_or(i64::MAX).into());
                }
                if let Some(w) = who {
                    m.insert("who".into(), w.as_str().into());
                }
            }
            TopologyQuery::Conditions { location, activity, who } => {
                m.insert("location".into(), location.as_str().into());
                if let Some(a) = activity {
                    m.insert("activity".into(), a.as_str().into());
                }
                if let Some(w) = who {
                    m.insert("who".into(), w.as_str().into());
                }
            }
            TopologyQuery::Opportunities { location, action, resource, who } => {
                if let Some(l) = location {
                    m.insert("location".into(), l.as_str().into());
                }
                if let Some(a) = action {
                    m.insert("action".into(), a.as_str().into());
                }
                if let Some(r) = resource {
                    m.insert("resource".into(), r.as_str().into());
                }
                if let Some(w) = who {
                    m.insert("who".into(), w.as_str().into());
                }
            }
        }
        Value::Map(m.into())
    }

    /// Parses a topology query when `v` names one of the six canonical topology `kind` values.
    ///
    /// Returns `Ok(None)` for any other query kind or when `kind` is absent, so a provider can fall through to
    /// [`SharedQuery`], [`BalanceQuery`], or its own queries; returns [`ErrorCode::InvalidSchema`] when a
    /// topology query has missing, empty, negative, or mistyped parameters.
    pub fn try_from_value(v: &Value) -> Result<Option<Self>> {
        let Some(kind) = v.get("kind").and_then(Value::as_str) else {
            return Ok(None);
        };
        match kind {
            Self::KIND_LOCATION => Ok(Some(TopologyQuery::Location {
                location: opt_non_empty(v, "location")?,
                within: opt_non_empty(v, "within")?,
            })),
            Self::KIND_CONNECTIVITY => Ok(Some(TopologyQuery::Connectivity {
                from: opt_non_empty(v, "from")?,
                to: opt_non_empty(v, "to")?,
                who: opt_non_empty(v, "who")?,
            })),
            Self::KIND_ROUTE => Ok(Some(TopologyQuery::Route {
                from: req_non_empty(v, "from")?,
                to: req_non_empty(v, "to")?,
                who: opt_non_empty(v, "who")?,
            })),
            Self::KIND_PROXIMITY => Ok(Some(TopologyQuery::Proximity {
                origin: req_non_empty(v, "origin")?,
                max_distance: opt_non_neg_int(v, "max_distance")?,
                limit: opt_usize(v, "limit")?,
                who: opt_non_empty(v, "who")?,
            })),
            Self::KIND_CONDITIONS => Ok(Some(TopologyQuery::Conditions {
                location: req_non_empty(v, "location")?,
                activity: opt_non_empty(v, "activity")?,
                who: opt_non_empty(v, "who")?,
            })),
            Self::KIND_OPPORTUNITIES => Ok(Some(TopologyQuery::Opportunities {
                location: opt_non_empty(v, "location")?,
                action: opt_non_empty(v, "action")?,
                resource: opt_non_empty(v, "resource")?,
                who: opt_non_empty(v, "who")?,
            })),
            _ => Ok(None),
        }
    }

    /// Validates that one `ProjectionPage` response item conforms to the documented response shape for `self`.
    pub fn validate_item(&self, item: &Value) -> Result<()> {
        match self {
            TopologyQuery::Location { .. } => TopologyLocation::from_value(item).map(|_| ()),
            TopologyQuery::Connectivity { .. } => TopologyLink::from_value(item).map(|_| ()),
            TopologyQuery::Route { .. } => TopologyRoute::from_value(item).map(|_| ()),
            TopologyQuery::Proximity { .. } => TopologyProximity::from_value(item).map(|_| ()),
            TopologyQuery::Conditions { .. } => TopologyConditions::from_value(item).map(|_| ()),
            TopologyQuery::Opportunities { .. } => TopologyOpportunity::from_value(item).map(|_| ()),
        }
    }
}

/// One semantic location item returned by [`TopologyQuery::Location`] (`topology.locations`; ANIMUS §6.4,
/// §14.3; EDICT §9).
///
/// Wire shape: `{id, name?, type?, within?, capacity?, affordances?, access?, hazards?, tags?, policies?}`.
/// Absent or empty optional fields are omitted on serialization so unknown properties stay distinct from explicit
/// values (NEXUS §4; ANIMUS §14.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopologyLocation {
    pub id: String,
    pub name: Option<String>,
    /// Place type (wire key `"type"`; EDICT §9).
    pub place_type: Option<String>,
    /// Parent/containing location id (wire key `"within"`; ANIMUS §6.4, §14.3; EDICT §9).
    pub within: Option<String>,
    pub capacity: Option<i64>,
    pub affordances: Vec<String>,
    pub access: Vec<String>,
    pub hazards: Vec<String>,
    pub tags: Vec<String>,
    pub policies: BTreeMap<Text, Value>,
}

impl TopologyLocation {
    /// A minimal location carrying only its opaque `id`.
    pub fn new(id: &str) -> Self {
        TopologyLocation {
            id: id.into(),
            name: None,
            place_type: None,
            within: None,
            capacity: None,
            affordances: Vec::new(),
            access: Vec::new(),
            hazards: Vec::new(),
            tags: Vec::new(),
            policies: BTreeMap::new(),
        }
    }

    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::from([("id".into(), self.id.as_str().into())]);
        if let Some(n) = &self.name {
            m.insert("name".into(), n.as_str().into());
        }
        if let Some(t) = &self.place_type {
            m.insert("type".into(), t.as_str().into());
        }
        if let Some(w) = &self.within {
            m.insert("within".into(), w.as_str().into());
        }
        if let Some(c) = self.capacity {
            m.insert("capacity".into(), c.into());
        }
        if !self.affordances.is_empty() {
            m.insert("affordances".into(), str_list_val(&self.affordances));
        }
        if !self.access.is_empty() {
            m.insert("access".into(), str_list_val(&self.access));
        }
        if !self.hazards.is_empty() {
            m.insert("hazards".into(), str_list_val(&self.hazards));
        }
        if !self.tags.is_empty() {
            m.insert("tags".into(), str_list_val(&self.tags));
        }
        if !self.policies.is_empty() {
            m.insert("policies".into(), Value::Map(self.policies.clone().into()));
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(TopologyLocation {
            id: req_non_empty(v, "id")?,
            name: opt_non_empty(v, "name")?,
            place_type: opt_non_empty(v, "type")?,
            within: opt_non_empty(v, "within")?,
            capacity: opt_int(v, "capacity")?,
            affordances: opt_str_list(v, "affordances")?,
            access: opt_str_list(v, "access")?,
            hazards: opt_str_list(v, "hazards")?,
            tags: opt_str_list(v, "tags")?,
            policies: opt_map(v, "policies")?,
        })
    }
}

/// One directed place link returned by [`TopologyQuery::Connectivity`] (`topology.connectivity`; ANIMUS §6.4;
/// EDICT §9).
///
/// Wire shape: `{from, to, cost, available, distance?, duration?, risk?, restriction?}`.
/// Optional quantities and `restriction` are omitted when `None`; `from_value` accepts absent or `Null` as `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopologyLink {
    pub from: String,
    pub to: String,
    pub cost: i64,
    pub available: bool,
    pub distance: Option<i64>,
    pub duration: Option<Tick>,
    pub risk: Option<i64>,
    pub restriction: Option<String>,
}

impl TopologyLink {
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::from([
            ("from".into(), self.from.as_str().into()),
            ("to".into(), self.to.as_str().into()),
            ("cost".into(), self.cost.into()),
            ("available".into(), self.available.into()),
        ]);
        if let Some(d) = self.distance {
            m.insert("distance".into(), d.into());
        }
        if let Some(d) = self.duration {
            m.insert("duration".into(), d.into());
        }
        if let Some(r) = self.risk {
            m.insert("risk".into(), r.into());
        }
        if let Some(r) = &self.restriction {
            m.insert("restriction".into(), r.as_str().into());
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(TopologyLink {
            from: req_non_empty(v, "from")?,
            to: req_non_empty(v, "to")?,
            cost: req_int(v, "cost")?,
            available: req_bool(v, "available")?,
            distance: opt_int(v, "distance")?,
            duration: opt_int(v, "duration")?,
            risk: opt_int(v, "risk")?,
            restriction: opt_non_empty(v, "restriction")?,
        })
    }
}

/// One route estimate returned by [`TopologyQuery::Route`] (`topology.route`; ANIMUS §6.4; EDICT §9).
///
/// Wire shape: `{cost, path, distance?, duration?, risk?, restriction}`.
/// `restriction` is serialized as `Null` when the route is permitted (matching ANIMUS `RouteEstimate`) or a
/// non-empty reason string such as `"closed"` or `"forbidden"`; `from_value` accepts either absent or `Null` as
/// `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopologyRoute {
    pub cost: i64,
    pub path: Vec<String>,
    pub distance: Option<i64>,
    pub duration: Option<Tick>,
    pub risk: Option<i64>,
    pub restriction: Option<String>,
}

impl TopologyRoute {
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::from([
            ("cost".into(), self.cost.into()),
            ("path".into(), str_list_val(&self.path)),
            ("restriction".into(), self.restriction.as_deref().map_or(Value::Null, Value::from)),
        ]);
        if let Some(d) = self.distance {
            m.insert("distance".into(), d.into());
        }
        if let Some(d) = self.duration {
            m.insert("duration".into(), d.into());
        }
        if let Some(r) = self.risk {
            m.insert("risk".into(), r.into());
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(TopologyRoute {
            cost: req_int(v, "cost")?,
            path: req_non_empty_str_list(v, "path")?,
            distance: opt_int(v, "distance")?,
            duration: opt_int(v, "duration")?,
            risk: opt_int(v, "risk")?,
            restriction: opt_non_empty(v, "restriction")?,
        })
    }
}

/// One nearby location entry returned by [`TopologyQuery::Proximity`] (`topology.proximity`; ANIMUS §6.4).
///
/// Wire shape: `{location, distance, unit?, duration?, risk?}`.
/// Identifiers are opaque strings and quantities are scalar; no provider-specific coordinates appear on the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopologyProximity {
    pub location: String,
    pub distance: i64,
    pub unit: Option<String>,
    pub duration: Option<Tick>,
    pub risk: Option<i64>,
}

impl TopologyProximity {
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::from([
            ("location".into(), self.location.as_str().into()),
            ("distance".into(), self.distance.into()),
        ]);
        if let Some(u) = &self.unit {
            m.insert("unit".into(), u.as_str().into());
        }
        if let Some(d) = self.duration {
            m.insert("duration".into(), d.into());
        }
        if let Some(r) = self.risk {
            m.insert("risk".into(), r.into());
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let distance = req_int(v, "distance")?;
        if distance < 0 {
            return Err(NexusError::new(ErrorCode::InvalidSchema, "field \"distance\" must not be negative"));
        }
        Ok(TopologyProximity {
            location: req_non_empty(v, "location")?,
            distance,
            unit: opt_non_empty(v, "unit")?,
            duration: opt_int(v, "duration")?,
            risk: opt_int(v, "risk")?,
        })
    }
}

/// Environmental conditions and applicable place policies returned by [`TopologyQuery::Conditions`]
/// (`topology.conditions`; ANIMUS §6.4, §14.3; EDICT §9).
///
/// Wire shape: `{location, hazards?, policies?, conditions?, permitted?}`.
/// Optional fields are omitted when absent or empty; `permitted` stays `None` when unknown and must never be
/// reported as `true` for an unknown or concealed fact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopologyConditions {
    pub location: String,
    pub hazards: Vec<String>,
    pub policies: BTreeMap<Text, Value>,
    pub conditions: BTreeMap<Text, Value>,
    pub permitted: Option<bool>,
}

impl TopologyConditions {
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::from([("location".into(), self.location.as_str().into())]);
        if !self.hazards.is_empty() {
            m.insert("hazards".into(), str_list_val(&self.hazards));
        }
        if !self.policies.is_empty() {
            m.insert("policies".into(), Value::Map(self.policies.clone().into()));
        }
        if !self.conditions.is_empty() {
            m.insert("conditions".into(), Value::Map(self.conditions.clone().into()));
        }
        if let Some(p) = self.permitted {
            m.insert("permitted".into(), p.into());
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(TopologyConditions {
            location: req_non_empty(v, "location")?,
            hazards: opt_str_list(v, "hazards")?,
            policies: opt_map(v, "policies")?,
            conditions: opt_map(v, "conditions")?,
            permitted: opt_bool(v, "permitted")?,
        })
    }
}

/// One interaction opportunity or resource availability entry returned by [`TopologyQuery::Opportunities`]
/// (`topology.opportunities`; ANIMUS §6.4, §14.3; EDICT §9).
///
/// Wire shape: `{id, location, available, action?, resource?, capacity?, remaining?, quantity?, tags?}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopologyOpportunity {
    pub id: String,
    pub location: String,
    pub available: bool,
    pub action: Option<String>,
    pub resource: Option<String>,
    pub capacity: Option<i64>,
    pub remaining: Option<i64>,
    pub quantity: Option<i64>,
    pub tags: Vec<String>,
}

impl TopologyOpportunity {
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::from([
            ("id".into(), self.id.as_str().into()),
            ("location".into(), self.location.as_str().into()),
            ("available".into(), self.available.into()),
        ]);
        if let Some(a) = &self.action {
            m.insert("action".into(), a.as_str().into());
        }
        if let Some(r) = &self.resource {
            m.insert("resource".into(), r.as_str().into());
        }
        if let Some(c) = self.capacity {
            m.insert("capacity".into(), c.into());
        }
        if let Some(r) = self.remaining {
            m.insert("remaining".into(), r.into());
        }
        if let Some(q) = self.quantity {
            m.insert("quantity".into(), q.into());
        }
        if !self.tags.is_empty() {
            m.insert("tags".into(), str_list_val(&self.tags));
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(TopologyOpportunity {
            id: req_non_empty(v, "id")?,
            location: req_non_empty(v, "location")?,
            available: req_bool(v, "available")?,
            action: opt_non_empty(v, "action")?,
            resource: opt_non_empty(v, "resource")?,
            capacity: opt_int(v, "capacity")?,
            remaining: opt_int(v, "remaining")?,
            quantity: opt_int(v, "quantity")?,
            tags: opt_str_list(v, "tags")?,
        })
    }
}
