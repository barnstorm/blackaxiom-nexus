//! Phase barrier coordinator, durable transaction decisions, operational backpressure,
//! failure isolation, and coordinated multi-engine persistence manifests (spec 11, 18, 20, I-07..I-23).

use crate::error::{ErrorCode, NexusError, Result};
use crate::id::{Cursor, Frontier, Revision, Tick};
use crate::json;
use crate::message::{req, req_int, req_str, str_list};
use crate::text::Text;
use crate::value::Value;
use std::collections::{BTreeMap, BTreeSet};

/// The `engine_type` of the coordinator's own component in a coordinated checkpoint (spec 18).
pub const ENGINE_TYPE: &str = "nexus:coordinator";

/// The event types of the coordinator's journal (NEXUS §10; `journal::COORDINATOR`): the coordinator's own records,
/// named here once and published as schemas by [`coordinator_vocabulary`](crate::vocabulary::coordinator_vocabulary).
pub mod event {
    /// The world committed the tick and the transaction is recorded committed: `tx_id`, `frontier_revision`,
    /// `frontier_cursor`, `frontier_tick`.
    pub const TICK_COMMITTED: &str = "coordinator.tick_committed";
    /// A tick failed before the world committed and the transaction is recorded aborted: `tx_id`, `code`, `barrier`
    /// (the barrier it failed at, 0 to 7).
    pub const TICK_ABORTED: &str = "coordinator.tick_aborted";
    /// A tick failed after the world committed: the transaction stands committed, and the barriers from `barrier` on
    /// did not complete: `tx_id`, `code`, `barrier`.
    pub const TICK_INTERRUPTED: &str = "coordinator.tick_interrupted";
    /// The final receipt of an intent was delivered to the agency at B4: `operation_id`, `status`, `code`.
    pub const RECEIPT_DELIVERED: &str = "coordinator.receipt_delivered";
    /// A narrative request was routed, refused, deferred or found unroutable at B6: `request_id`, `operation_id`,
    /// `outcome`, and where it is over `status`, with `reason`, `message` or `index` where the report has them.
    pub const REQUEST_ROUTED: &str = "coordinator.request_routed";
    /// The world's outcome of a routed request was returned to the narrative at B4: `request_id`, `operation_id`,
    /// `status`.
    pub const REQUEST_ANSWERED: &str = "coordinator.request_answered";
    /// A scope was suspended: `scope`, `reason` (`host`, or the code that suspended it).
    pub const SCOPE_SUSPENDED: &str = "coordinator.scope_suspended";
    /// A scope was resumed: `scope`, `reason`.
    pub const SCOPE_RESUMED: &str = "coordinator.scope_resumed";
    /// A wake took effect: the part was run at this tick whatever its interval: `part`, `reasons`.
    pub const PART_WOKEN: &str = "coordinator.part_woken";
    /// A gap in the world's journal was found at B4: `code`, `message`, `cursor`, `frontier_cursor`, `frontier_tick`,
    /// `resynchronized`, and `error` or `waiting` when it was not.
    pub const HISTORY_GAP: &str = "coordinator.history_gap";
    /// An actor's activity changed hands between ticks: `actor_id`, `operation_id`, `from_executor`, `to_executor`,
    /// `revoked_epoch`, `granted_epoch`.
    pub const AUTHORITY_TRANSFERRED: &str = "coordinator.authority_transferred";

    /// Every event type of the coordinator's journal with its payload fields, as `(type, [(field, field type)])`.
    pub const ALL: [(&str, &[(&str, &str)]); 11] = [
        (TICK_COMMITTED, &[("tx_id", "string"), ("frontier_revision", "string"), ("frontier_cursor", "int"), ("frontier_tick", "int")]),
        (TICK_ABORTED, &[("tx_id", "string"), ("code", "string"), ("barrier", "int")]),
        (TICK_INTERRUPTED, &[("tx_id", "string"), ("code", "string"), ("barrier", "int")]),
        (RECEIPT_DELIVERED, &[("operation_id", "string"), ("status", "string"), ("code", "string")]),
        (REQUEST_ROUTED, &[("request_id", "string"), ("operation_id", "string"), ("outcome", "string"), ("status", "string"), ("reason", "string"), ("message", "string"), ("index", "int")]),
        (REQUEST_ANSWERED, &[("request_id", "string"), ("operation_id", "string"), ("status", "string")]),
        (SCOPE_SUSPENDED, &[("scope", "string"), ("reason", "string")]),
        (SCOPE_RESUMED, &[("scope", "string"), ("reason", "string")]),
        (PART_WOKEN, &[("part", "string"), ("reasons", "list")]),
        (
            HISTORY_GAP,
            &[("code", "string"), ("message", "string"), ("cursor", "int"), ("frontier_cursor", "int"), ("frontier_tick", "int"), ("resynchronized", "bool"), ("error", "string"), ("waiting", "bool")],
        ),
        (
            AUTHORITY_TRANSFERRED,
            &[("actor_id", "entity"), ("operation_id", "string"), ("from_executor", "string"), ("to_executor", "string"), ("revoked_epoch", "int"), ("granted_epoch", "int")],
        ),
    ];
}

fn invalid(message: impl Into<String>) -> NexusError {
    NexusError::new(ErrorCode::InvalidSchema, message)
}

/// Coordinated tick processing barriers B0–B7 (spec 11).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Barrier {
    B0FreezeInputs = 0,
    B1WorldPreDecision = 1,
    B2DecisionCollect = 2,
    B3WorldCommit = 3,
    B4DeliverEvents = 4,
    B5NarrativeEpoch = 5,
    B6RouteNarrative = 6,
    B7PublishHost = 7,
}

impl Barrier {
    /// The eight barriers in order.
    pub const ALL: [Barrier; 8] =
        [Barrier::B0FreezeInputs, Barrier::B1WorldPreDecision, Barrier::B2DecisionCollect, Barrier::B3WorldCommit, Barrier::B4DeliverEvents, Barrier::B5NarrativeEpoch, Barrier::B6RouteNarrative, Barrier::B7PublishHost];
}

/// Durable transaction decision record for same-tick provisional commits (spec 11, I-07, I-08).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxDecision {
    Prepared,
    Committed,
    Aborted,
}

impl TxDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            TxDecision::Prepared => "prepared",
            TxDecision::Committed => "committed",
            TxDecision::Aborted => "aborted",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "prepared" => Some(TxDecision::Prepared),
            "committed" => Some(TxDecision::Committed),
            "aborted" => Some(TxDecision::Aborted),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct CoordinatorLimits {
    pub max_in_flight: usize,
    pub max_queue_depth: usize,
}

impl Default for CoordinatorLimits {
    fn default() -> Self {
        CoordinatorLimits { max_in_flight: 1024, max_queue_depth: 4096 }
    }
}

/// Optional protocol-only coordinator: owns no gameplay rules, agent policies, or narrative rules (ARC-002).
#[derive(Clone, Debug)]
pub struct Coordinator {
    pub session_id: String,
    pub limits: CoordinatorLimits,
    tick: Tick,
    barrier: Barrier,
    tx_decisions: BTreeMap<String, TxDecision>,
    in_flight: BTreeSet<String>,
    suspended_scopes: BTreeSet<String>,
    clock_owner: Option<String>,
}

impl Coordinator {
    pub fn new(session_id: &str, limits: CoordinatorLimits) -> Self {
        Coordinator {
            session_id: session_id.into(),
            limits,
            tick: 0,
            barrier: Barrier::B7PublishHost,
            tx_decisions: BTreeMap::new(),
            in_flight: BTreeSet::new(),
            suspended_scopes: BTreeSet::new(),
            clock_owner: None,
        }
    }

    /// Registers the designated clock owner (NEXUS §11). Once registered, only this owner may authorize
    /// target logical ticks via [`begin_tick_as`](Self::begin_tick_as); any other caller is refused with
    /// [`ErrorCode::NotAuthorised`]. With no owner registered, any caller is accepted (rule 1).
    pub fn register_clock(&mut self, owner: impl Into<String>) {
        self.clock_owner = Some(owner.into());
    }

    /// Returns the registered clock owner, if any.
    pub fn clock_owner(&self) -> Option<&str> {
        self.clock_owner.as_deref()
    }

    /// Sets or clears the clock owner as a recorded run had it (a replay, NEXUS §19).
    pub(crate) fn set_clock_owner(&mut self, owner: Option<String>) {
        self.clock_owner = owner;
    }

    pub fn tick(&self) -> Tick {
        self.tick
    }

    pub fn barrier(&self) -> Barrier {
        self.barrier
    }

    /// Whether a tick is in progress: the barrier is between B1 and B6, and its transaction is still prepared. A tick
    /// that failed is not in progress: its transaction is recorded aborted or committed (NEXUS §18) and nothing
    /// continues from the barrier it failed at, so the next tick begins at B0 and authority changes hands between them.
    pub fn tick_in_progress(&self) -> bool {
        self.barrier >= Barrier::B1WorldPreDecision && self.barrier <= Barrier::B6RouteNarrative && self.tx_decisions.values().any(|d| *d == TxDecision::Prepared)
    }

    /// Starts a new coordinated tick at B0 and records a Prepared transaction decision.
    /// Refused with [`ErrorCode::NotAuthorised`] if a clock owner has been registered (use [`begin_tick_as`](Self::begin_tick_as)).
    pub fn begin_tick(&mut self, target_tick: Tick, tx_id: &str) -> Result<()> {
        if let Some(owner) = &self.clock_owner {
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                format!("clock owner {owner} is registered; only the clock owner may authorize ticks"),
            ));
        }
        self.begin_tick_unchecked(target_tick, tx_id)
    }

    /// Starts a new coordinated tick at B0 on behalf of `caller` (NEXUS §11).
    /// When a clock owner is registered, refuses any caller other than that owner with [`ErrorCode::NotAuthorised`].
    pub fn begin_tick_as(&mut self, caller: &str, target_tick: Tick, tx_id: &str) -> Result<()> {
        if let Some(owner) = &self.clock_owner {
            if owner != caller {
                return Err(NexusError::new(
                    ErrorCode::NotAuthorised,
                    format!("only clock owner {owner} may authorize ticks, not {caller}"),
                ));
            }
        }
        self.begin_tick_unchecked(target_tick, tx_id)
    }

    fn begin_tick_unchecked(&mut self, target_tick: Tick, tx_id: &str) -> Result<()> {
        if target_tick < self.tick {
            return Err(NexusError::new(ErrorCode::PreconditionFailed, "target tick is in the past"));
        }
        self.tick = target_tick;
        self.barrier = Barrier::B0FreezeInputs;
        self.tx_decisions.insert(tx_id.into(), TxDecision::Prepared);
        Ok(())
    }

    /// Advances monotonically from the current barrier to `next` (spec 11).
    pub fn advance_barrier(&mut self, next: Barrier) -> Result<()> {
        if (next as u8) <= (self.barrier as u8) {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                format!("cannot move barrier backwards from {:?} to {:?}", self.barrier, next),
            ));
        }
        self.barrier = next;
        Ok(())
    }

    pub fn record_tx_decision(&mut self, tx_id: &str, decision: TxDecision) {
        self.tx_decisions.insert(tx_id.into(), decision);
    }

    pub fn tx_decision(&self, tx_id: &str) -> Option<TxDecision> {
        self.tx_decisions.get(tx_id).copied()
    }

    /// Tracks an in-flight operation with backpressure enforcement (spec 20, I-20).
    pub fn track_in_flight(&mut self, operation_id: &str) -> Result<()> {
        if self.in_flight.len() >= self.limits.max_in_flight && !self.in_flight.contains(operation_id) {
            return Err(NexusError::new(ErrorCode::WorkLimitReached, "coordinator in-flight backpressure limit reached"));
        }
        self.in_flight.insert(operation_id.into());
        Ok(())
    }

    pub fn complete_in_flight(&mut self, operation_id: &str) {
        self.in_flight.remove(operation_id);
    }

    /// Suspends a failed provider scope while allowing independent scopes to continue (spec 20, I-23).
    pub fn suspend_scope(&mut self, scope: &str) {
        self.suspended_scopes.insert(scope.into());
    }

    pub fn resume_scope(&mut self, scope: &str) {
        self.suspended_scopes.remove(scope);
    }

    pub fn is_scope_suspended(&self, scope: &str) -> bool {
        self.suspended_scopes.contains(scope)
    }

    /// Every scope held suspended, in name order.
    pub fn suspended_scopes(&self) -> impl Iterator<Item = &str> {
        self.suspended_scopes.iter().map(String::as_str)
    }

    /// The coordinator's state for a checkpoint (spec 18): the tick, the barrier it stopped at, the durable
    /// transaction decisions, the in-flight operations and the suspended scopes. Its session id and its limits
    /// are its configuration, not its state, and are not in it.
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::from([
            ("tick".into(), self.tick.into()),
            ("barrier".into(), (self.barrier as u8 as i64).into()),
            ("tx_decisions".into(), Value::Map(self.tx_decisions.iter().map(|(tx, d)| (tx.into(), d.as_str().into())).collect())),
            ("in_flight".into(), Value::List(self.in_flight.iter().map(|op| op.as_str().into()).collect())),
            ("suspended_scopes".into(), Value::List(self.suspended_scopes.iter().map(|s| s.as_str().into()).collect())),
        ]);
        if let Some(owner) = &self.clock_owner {
            m.insert("clock_owner".into(), owner.as_str().into());
        }
        Value::Map(m.into())
    }

    /// Restores what [`to_value`](Self::to_value) wrote into this coordinator, whose session id and limits stay.
    /// Everything is read before anything is changed.
    pub fn restore(&mut self, state: &Value) -> Result<()> {
        let tick = req_int(state, "tick")?;
        let barrier = u8::try_from(req_int(state, "barrier")?)
            .ok()
            .and_then(|b| Barrier::ALL.get(b as usize).copied())
            .ok_or_else(|| invalid("barrier must be one of the eight barriers"))?;
        let mut tx_decisions = BTreeMap::new();
        for (tx, d) in req(state, "tx_decisions")?.as_map().ok_or_else(|| invalid("tx_decisions must be an object"))? {
            let decision = d.as_str().and_then(TxDecision::parse).ok_or_else(|| invalid(format!("unknown transaction decision {d:?} for {tx}")))?;
            tx_decisions.insert(tx.to_string(), decision);
        }
        let in_flight: BTreeSet<String> = str_list(state, "in_flight")?.into_iter().collect();
        let suspended_scopes: BTreeSet<String> = str_list(state, "suspended_scopes")?.into_iter().collect();
        let clock_owner = match state.get("clock_owner") {
            None | Some(Value::Null) => None,
            Some(Value::Str(s)) => Some(s.to_string()),
            Some(_) => return Err(invalid("clock_owner must be a string")),
        };
        self.tick = tick;
        self.barrier = barrier;
        self.tx_decisions = tx_decisions;
        self.in_flight = in_flight;
        self.suspended_scopes = suspended_scopes;
        self.clock_owner = clock_owner;
        Ok(())
    }
}

/// One component's entry inside a coordinated persistence manifest (spec 18, I-17, I-22).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentCheckpoint {
    pub instance_id: String,
    pub engine_type: String,
    pub engine_version: String,
    pub content_hash: String,
    pub state_hash: String,
    pub frontier: Frontier,
    /// Cursor identifying unread event suffix for dependent consumers (I-17).
    pub unread_suffix_start: Cursor,
    pub payload: Value,
}

impl ComponentCheckpoint {
    pub fn to_value(&self) -> Value {
        Value::map([
            ("instance_id", self.instance_id.as_str().into()),
            ("engine_type", self.engine_type.as_str().into()),
            ("engine_version", self.engine_version.as_str().into()),
            ("content_hash", self.content_hash.as_str().into()),
            ("state_hash", self.state_hash.as_str().into()),
            ("revision", self.frontier.revision.0.as_str().into()),
            ("cursor", (self.frontier.cursor as i64).into()),
            ("tick", self.frontier.tick.into()),
            ("unread_suffix_start", (self.unread_suffix_start as i64).into()),
            ("payload", self.payload.clone()),
        ])
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(ComponentCheckpoint {
            instance_id: req_str(v, "instance_id")?,
            engine_type: req_str(v, "engine_type")?,
            engine_version: req_str(v, "engine_version")?,
            content_hash: req_str(v, "content_hash")?,
            state_hash: req_str(v, "state_hash")?,
            frontier: Frontier {
                revision: Revision(req_str(v, "revision")?),
                cursor: req_int(v, "cursor")? as u64,
                tick: req_int(v, "tick")?,
            },
            unread_suffix_start: req_int(v, "unread_suffix_start")? as u64,
            payload: req(v, "payload")?.clone(),
        })
    }
}

/// Atomic composite manifest across all participating engines (spec 18, I-17, I-22).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoordinatedCheckpoint {
    pub session_id: String,
    pub tick: Tick,
    pub components: BTreeMap<String, ComponentCheckpoint>,
}

impl CoordinatedCheckpoint {
    pub fn new(session_id: &str, tick: Tick) -> Self {
        CoordinatedCheckpoint { session_id: session_id.into(), tick, components: BTreeMap::new() }
    }

    pub fn add_component(&mut self, c: ComponentCheckpoint) {
        self.components.insert(c.instance_id.clone(), c);
    }

    pub fn encode(&self) -> String {
        let comps: BTreeMap<Text, Value> = self.components.iter().map(|(k, v)| (k.into(), v.to_value())).collect();
        let body = Value::map([
            ("manifest_version", 1.into()),
            ("session_id", self.session_id.as_str().into()),
            ("tick", self.tick.into()),
            ("components", Value::Map(comps.into())),
        ]);
        let checksum = json::hash(&body);
        json::encode(&Value::map([("body", body), ("checksum", checksum.as_str().into())]))
    }

    /// Validates manifest checksum and content-hash lock across all expected components (I-22).
    pub fn decode_and_verify(encoded: &str, expected_content_hashes: &BTreeMap<String, String>) -> Result<Self> {
        let v = json::parse(encoded)?;
        let body = req(&v, "body")?;
        let checksum = req_str(&v, "checksum")?;
        if json::hash(body) != checksum {
            return Err(NexusError::new(ErrorCode::InvalidSchema, "coordinated checkpoint checksum mismatch"));
        }
        let session_id = req_str(body, "session_id")?;
        let tick = req_int(body, "tick")?;
        let comps_map = req(body, "components")?
            .as_map()
            .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "components must be an object"))?;
        let mut components = BTreeMap::new();
        for (id, cv) in comps_map {
            let cc = ComponentCheckpoint::from_value(cv)?;
            if let Some(exp_hash) = expected_content_hashes.get(id.as_str()) {
                if &cc.content_hash != exp_hash {
                    return Err(NexusError::new(
                        ErrorCode::IncompatibleVersion,
                        format!("content hash mismatch for {id}: expected {exp_hash}, got {}", cc.content_hash),
                    ));
                }
            }
            components.insert(id.to_string(), cc);
        }
        Ok(CoordinatedCheckpoint { session_id, tick, components })
    }
}
