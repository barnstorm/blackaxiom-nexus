//! Contract-only composition over NEXUS traits (NEXUS §7, §9, §11, §12.2, §14, §18, I-01, I-02, I-05, I-07..I-10, I-17, I-18, AUTH-001..AUTH-005).
//!
//! This module links NO engine crate. Any slot (world, agency, narrative, host) can be filled by a
//! BlackAxiom engine or by external/host code implementing `Provider` and the optional contract traits.

use crate::contract::{
    lease_epoch, INPUT_RECORD_REQUEST_ACK, INPUT_RECORD_REQUEST_DISPATCHED,
    INPUT_RECORD_TASK_RESULT, NARRATIVE_CANCEL_REASON, REGISTER_DECISION_PROVIDER_ACTION,
    REVOKE_DECISION_PROVIDER_ACTION, WITHDRAW_REASON,
};
use crate::contract::{
    request_target, ActivityHandoff, Advance, Checkpoint, DecisionCollector, HandoffRequest,
    InterventionClass, InterventionDecision, NarrativeRequest, NarrativeRequestStatus,
    NarrativeRunner, PendingRequest,
};
use crate::coordinator::{
    event, Barrier, ComponentCheckpoint, Coordinator, CoordinatorLimits, TxDecision, ENGINE_TYPE,
};
use crate::error::{ErrorCode, NexusError, Result};
use crate::id::{Cursor, Frontier, Revision, Tick};
use crate::json;
use crate::message::{req, req_int, req_str, str_list, Event, Intent, Receipt, Status};
use crate::ownership::{family, Authority, OwnershipMap, Slots};
use crate::provider::{
    cap, journal, ClockMode, EventFilter, EventPage, Journal, Observer, Profile, ProfileKind,
    ProjectionPage, Provider, Registry, ServiceDescriptor, INSPECTION,
};
use crate::record::ExternalAnswers;
use crate::record::{
    composite_hash, error_from_value, input, result_value, Divergence, DivergenceReport,
    RecordedCollector, RecordedInput, RecordedIntent, RecordedNarrative, RecordedNarrativeInput,
    RecordedStep, Recording, ReplayCollector, ReplayMismatch, ReplayNarrative, ReplayParts,
    RunEntry, RunRecord, RunStart, StepOutcome, TickRecord,
};
use crate::shared::Shared;
use crate::value::Value;
use crate::vocabulary::{Symbol, SymbolKind, Vocabulary};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// The reason the composition gives when it asks the world to cancel an intent it submitted this tick: the tick
/// did not commit, and the operation is withdrawn (NEXUS §8 `action.cancel`; [`WITHDRAW_REASON`]).
const TICK_ABORTED: &str = WITHDRAW_REASON;

/// The key under which a recorded step's scheduling keeps the observer the agency declared for it
/// (`DecisionCollector::observer`), where it declared one.
const AGENCY_OBSERVER: &str = "agency_observer";

/// How many events each of the composition's own journals keeps unless the host sets another retention
/// ([`Composition::set_journal_retention`]; NEXUS §20: "Configure maximum ... retained history").
pub const JOURNAL_RETENTION: usize = 256;

/// Something the audience was shown, as the host records it in the presentation journal
/// ([`Composition::record_presentation`]; NEXUS §10, §14). The journal assigns the event's source, sequence and id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Presentation {
    /// The logical tick it was shown at: a committed one, not before the journal's last.
    pub tick: Tick,
    /// The event's schema: a name of the game's vocabulary.
    pub event_type: String,
    pub payload: Value,
    pub subject_ids: Vec<String>,
    /// What ties it to another authority's record (a disclosure request, an operation): the correlation id.
    pub correlation_id: Option<String>,
    /// Events of the composition's own journals (the coordinator's, the presentation's) that caused it.
    pub cause_event_ids: Vec<String>,
    /// The observer policy under which it is read.
    pub visibility: String,
}

impl Presentation {
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::from([
            ("tick".into(), Value::from(self.tick)),
            ("event_type".into(), self.event_type.as_str().into()),
            ("payload".into(), self.payload.clone()),
            (
                "subject_ids".into(),
                Value::List(self.subject_ids.iter().map(|s| s.as_str().into()).collect()),
            ),
            (
                "cause_event_ids".into(),
                Value::List(
                    self.cause_event_ids
                        .iter()
                        .map(|s| s.as_str().into())
                        .collect(),
                ),
            ),
            ("visibility".into(), self.visibility.as_str().into()),
        ]);
        if let Some(c) = &self.correlation_id {
            m.insert("correlation_id".into(), c.as_str().into());
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(Presentation {
            tick: req_int(v, "tick")?,
            event_type: req_str(v, "event_type")?,
            payload: req(v, "payload")?.clone(),
            subject_ids: str_list(v, "subject_ids")?,
            correlation_id: v
                .get("correlation_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            cause_event_ids: str_list(v, "cause_event_ids")?,
            visibility: req_str(v, "visibility")?,
        })
    }
}

/// What one step went through, kept as it goes so that a step that fails still tells what it did before (a replay
/// compares it with the record, NEXUS §19): the intents the agency answered at B2, the world's frontier once it
/// committed at B3, the page of the world's journal read at B4, whether the agency and the narrative took part, and
/// the inputs given to the narrative.
#[derive(Default)]
struct StepTrace {
    /// Whether anything reads this trace: a recorded or replayed step does (the tick record and the divergence
    /// comparison); an ordinary step does not, and keeps it empty so the tick copies nothing for it.
    enabled: bool,
    collected: Option<Vec<Intent>>,
    world_frontier: Option<Frontier>,
    world_events: Option<Vec<Shared<Event>>>,
    agency_ran: bool,
    narrative_ran: bool,
    narrative_inputs: Vec<RecordedNarrativeInput>,
}

impl StepTrace {
    /// A trace a recorded or replayed step is compared by: what it holds is copied as the step runs.
    fn recording() -> StepTrace {
        StepTrace { enabled: true, ..StepTrace::default() }
    }
}

/// A narrative request the composition sent to the world and the world has not answered with a terminal receipt
/// (NEXUS §12.3; I-12): the request, the operation it became, the tick it was routed at, and the trace that ties its
/// answer back to it (NX-R01.T3): the request's correlation and causes, and the coordinator-journal event that recorded
/// its routing. `reconciling` marks one whose submit failed with an unknown outcome (NEXUS §9; I-13): the world is
/// asked its status before it is failed or sent again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutstandingRequest {
    pub request_id: String,
    pub operation_id: String,
    pub tick: Tick,
    pub correlation_id: Option<String>,
    /// The events the request named as its causes, plus those of the tick it was routed in.
    pub causation_refs: Vec<String>,
    /// The coordinator-journal event that recorded the routing (`coordinator.request_routed`).
    pub routed_event_id: Option<String>,
    /// An operation whose submit failed and whose outcome at the world is unknown (NEXUS §9; I-13).
    pub reconciling: bool,
    /// Outbox lifecycle state (OMEN §16.2; OM-R02.T4): `Dispatched`, `Acknowledged`, or `CancelRequested`.
    pub status: NarrativeRequestStatus,
    /// Whether `INPUT_RECORD_REQUEST_DISPATCHED` has been delivered to the narrative.
    pub dispatch_reported: bool,
    /// Whether `Provider::cancel` has already been dispatched for a `CancelRequested` entry.
    pub cancel_dispatched: bool,
    /// Whether the narrative included a canonical `"status"` field on this request in `pending_requests()` (like
    /// OMEN), enabling withdrawal-triggered cancellation propagation when OMEN filters out `CancelRequested`.
    pub tracks_status: bool,
}

impl OutstandingRequest {
    fn new(
        request_id: &str,
        operation_id: &str,
        tick: Tick,
        correlation_id: Option<String>,
        causation_refs: Vec<String>,
    ) -> Self {
        OutstandingRequest {
            request_id: request_id.into(),
            operation_id: operation_id.into(),
            tick,
            correlation_id,
            causation_refs,
            routed_event_id: None,
            reconciling: false,
            status: NarrativeRequestStatus::Dispatched,
            dispatch_reported: false,
            cancel_dispatched: false,
            tracks_status: false,
        }
    }

    fn to_value(&self) -> Value {
        let mut m = BTreeMap::from([
            ("request_id".into(), self.request_id.as_str().into()),
            (
                "operation_id".into(),
                self.operation_id.as_str().into(),
            ),
            ("tick".into(), self.tick.into()),
            ("status".into(), self.status.as_str().into()),
        ]);
        if let Some(c) = &self.correlation_id {
            m.insert("correlation_id".into(), c.as_str().into());
        }
        if !self.causation_refs.is_empty() {
            m.insert(
                "causation_refs".into(),
                Value::List(
                    self.causation_refs
                        .iter()
                        .map(|s| s.as_str().into())
                        .collect(),
                ),
            );
        }
        if let Some(r) = &self.routed_event_id {
            m.insert("routed_event_id".into(), r.as_str().into());
        }
        if self.reconciling {
            m.insert("reconciling".into(), true.into());
        }
        if !self.dispatch_reported {
            m.insert("dispatch_reported".into(), false.into());
        }
        if self.cancel_dispatched {
            m.insert("cancel_dispatched".into(), true.into());
        }
        if self.tracks_status {
            m.insert("tracks_status".into(), true.into());
        }
        Value::Map(m.into())
    }

    /// Reads an entry; a checkpoint written before the trace or lifecycle fields were kept restores cleanly.
    fn from_value(v: &Value) -> Result<Self> {
        let bad = |what: &str| {
            NexusError::new(
                ErrorCode::InvalidSchema,
                format!("an outstanding request {what}"),
            )
        };
        let optional_text = |key: &str| match v.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Str(s)) if !s.is_empty() => Ok(Some(s.to_string())),
            Some(_) => Err(bad(&format!("{key} is text, or absent"))),
        };
        let optional_bool = |key: &str, default: bool| match v.get(key) {
            None | Some(Value::Null) => Ok(default),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(bad(&format!("{key} is true or false, or absent"))),
        };
        let causation_refs = match v.get("causation_refs") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::List(l)) => l
                .iter()
                .map(|x| {
                    x.as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .ok_or_else(|| bad("causation_refs holds non-empty text"))
                })
                .collect::<Result<Vec<_>>>()?,
            Some(_) => return Err(bad("causation_refs is a list of text, or absent")),
        };
        let status = match v.get("status") {
            None | Some(Value::Null) => NarrativeRequestStatus::Dispatched,
            Some(Value::Str(s)) => NarrativeRequestStatus::parse(s)
                .filter(|st| !st.is_terminal())
                .ok_or_else(|| bad(&format!("has invalid non-terminal status {s:?}")))?,
            Some(_) => return Err(bad("status is text, or absent")),
        };
        Ok(OutstandingRequest {
            request_id: req_str(v, "request_id")?,
            operation_id: req_str(v, "operation_id")?,
            tick: req_int(v, "tick")?,
            correlation_id: optional_text("correlation_id")?,
            causation_refs,
            routed_event_id: optional_text("routed_event_id")?,
            reconciling: optional_bool("reconciling", false)?,
            status,
            dispatch_reported: optional_bool("dispatch_reported", true)?,
            cancel_dispatched: optional_bool("cancel_dispatched", false)?,
            tracks_status: optional_bool("tracks_status", false)?,
        })
    }
}

/// The executors of a replayed hand-over: they give the answer the record holds, and nothing live is asked
/// (NEXUS §19: "Supply simulated or recorded host results").
struct RecordedHandoff<'a> {
    result: &'a Value,
}

impl ActivityHandoff for RecordedHandoff<'_> {
    fn execution_checkpoint(&self, _actor_id: &str) -> Result<Value> {
        Err(NexusError::new(
            ErrorCode::Unsupported,
            "a replay has no executor to ask: the hand-over's answer is the record's",
        ))
    }

    fn hand_off(&mut self, _req: &HandoffRequest) -> Result<Receipt> {
        match (self.result.get("ok"), self.result.get("error")) {
            (Some(r), _) => Receipt::from_value(r),
            (None, Some(e)) => Err(error_from_value(e)?),
            _ => Err(NexusError::new(
                ErrorCode::InvalidSchema,
                "a recorded result is {ok: ..} or {error: ..}",
            )),
        }
    }
}

/// Result of one coordinated tick across whichever slots are present.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TickReport {
    pub tick: Tick,
    pub world_frontier: Option<Frontier>,
    /// The receipts the world gave at B3 for the intents submitted this tick.
    pub submitted_receipts: Vec<Receipt>,
    /// The final receipts delivered to the agency at B4 for intents the world queued at B3 (NEXUS §9, §12.2):
    /// the outcomes the world committed since, this tick's and earlier ones'.
    pub final_receipts: Vec<Receipt>,
    pub world_events: Vec<Shared<Event>>,
    pub narrative_epoch: Option<Value>,
    pub narrative_requests: Vec<Value>,
    /// Narrative requests routed to the world this tick (`request_id`, `operation_id`, outcome), and the outcomes
    /// of earlier requests delivered back to the narrative this tick. A request the world did not take (its submit
    /// failed) is over: its entry says `status: failed` with the code as the outcome, and the narrative was told at
    /// once, as it is told a refusal.
    pub routed_requests: Vec<Value>,
    /// A gap in the world's journal found at B4 (NEXUS §10, §20; I-15), or none: `code` (`HISTORY_GAP` or
    /// `STALE_CURSOR`), `message`, `cursor` (where the composition stood), `frontier_cursor` and `frontier_tick` (the
    /// world's committed frontier), `resynchronized` (whether the agency rebuilt from that frontier and the cursor
    /// moved there) and, when it did not, `error` (the code the agency's `resynchronize` answered; its scope is then
    /// suspended) or `waiting` (the agency took no part in this tick: the gap stands for its next run).
    pub history_gap: Option<Value>,
}

/// Which optional part of a composition a [`PartSchedule`] or host wake targets (NX-02, NEXUS §11).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScheduledPart {
    Agency,
    Narrative,
}

impl ScheduledPart {
    pub fn as_str(self) -> &'static str {
        match self {
            ScheduledPart::Agency => "agency",
            ScheduledPart::Narrative => "narrative",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "agency" => Some(ScheduledPart::Agency),
            "narrative" => Some(ScheduledPart::Narrative),
            _ => None,
        }
    }
}

/// Evaluation interval for an optional part of a composition (NX-02, NEXUS §11).
///
/// The part runs at logical tick `t` when `t >= offset && (t - offset) % (every_n_ticks * tick_unit) == 0`,
/// or whenever a host wake is pending via [`Composition::wake`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartSchedule {
    pub every_n_ticks: u64,
    pub offset: Tick,
}

impl PartSchedule {
    /// Creates a schedule that runs every `n` ticks (with offset 0). Rejects `n == 0`.
    pub fn every(n: u64) -> Result<Self> {
        Self::with_offset(n, 0)
    }

    /// Creates a schedule that runs every `n` ticks starting from `offset`. Rejects `n == 0`.
    pub fn with_offset(n: u64, offset: Tick) -> Result<Self> {
        if n == 0 {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                "every_n_ticks must be positive",
            ));
        }
        Ok(PartSchedule {
            every_n_ticks: n,
            offset,
        })
    }

    /// Whether `tick` hits this schedule under `tick_unit`.
    pub fn is_due(&self, tick: Tick, tick_unit: u64) -> bool {
        let step = (self.every_n_ticks.saturating_mul(tick_unit.max(1))) as i64;
        tick >= self.offset && (tick - self.offset) % step == 0
    }

    /// Whether any tick in `(prev_tick, target_tick]` (or `target_tick` itself if `prev_tick == target_tick`) hits
    /// this schedule under `tick_unit`.
    pub fn is_due_in_range(&self, prev_tick: Tick, target_tick: Tick, tick_unit: u64) -> bool {
        if target_tick <= prev_tick {
            return self.is_due(target_tick, tick_unit);
        }
        let step = (self.every_n_ticks.saturating_mul(tick_unit.max(1))) as i64;
        if target_tick < self.offset {
            return false;
        }
        let start = (prev_tick + 1).max(self.offset);
        let rem = (start - self.offset) % step;
        let first_due = if rem == 0 {
            start
        } else {
            start + (step - rem)
        };
        first_due <= target_tick
    }

    /// The first tick after `tick` that hits this schedule under `tick_unit`.
    pub fn next_due_after(&self, tick: Tick, tick_unit: u64) -> Tick {
        let step = (self.every_n_ticks.saturating_mul(tick_unit.max(1))) as i64;
        let start = (tick + 1).max(self.offset);
        start + (step - (start - self.offset) % step) % step
    }

    pub fn to_value(&self) -> Value {
        Value::map([
            ("every_n_ticks", (self.every_n_ticks as i64).into()),
            ("offset", self.offset.into()),
        ])
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let n = u64::try_from(req_int(v, "every_n_ticks")?).map_err(|_| {
            NexusError::new(ErrorCode::InvalidSchema, "every_n_ticks must be positive")
        })?;
        let offset = v.get("offset").and_then(Value::as_int).unwrap_or(0);
        Self::with_offset(n, offset)
    }
}

/// An active execution-authority partition registered at the world for `(world_actor, action_type)` (ED-A020;
/// NEXUS §7, §9, §14, I-14): remembers which holder (`graph_id` or executor) authorized the partition alongside the
/// world's fencing epoch so releasing or handing off that holder revokes the partition even if another non-agency
/// executor holds `family::DECISIONS` (such as a host `claim`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct PartitionGrant {
    holder: String,
    epoch: u64,
}

/// Where an actor's effective execution authority over an operation type comes from (NEXUS §7, §13, §14, AUTH-001,
/// AUTH-005, AUTH-006, ED-A020). Returned unfiltered by [`Composition::resolve_execution_authority`] (including agency
/// executors when explicitly assigned or holding `family::DECISIONS`), and filtered by
/// [`Composition::resolve_execution_grant`] to exclude agency executors (`agency_scope` or `agency_executors`), which
/// carry out actions under the agency's own lease rather than a `<session>:narrative` direct-execution partition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExecutionGrant<'a> {
    /// An explicit assignment on `action_type` (for the actor by either registered name, or for any actor).
    Operation(&'a str),
    /// Whole-actor execution authority (`family::DECISIONS`, moved by `hand_off`), which governs actions — never
    /// declared decision-state writes (`agent.beliefs` / `agent.goals`) without an explicit operation assignment.
    WholeActor(&'a str),
}

impl<'a> ExecutionGrant<'a> {
    fn holder(self) -> &'a str {
        match self {
            ExecutionGrant::Operation(h) | ExecutionGrant::WholeActor(h) => h,
        }
    }
}

/// Drives barriers B0–B7 and enforces state ownership across contract-only providers.
/// The operations whose final receipt is owed (NEXUS §9, §12.2), in the order they were owed: a list B4 walks
/// in order, with the index that says whether an operation is already owed, kept where the list is written, so a
/// tick tests membership without building a set of the ids it already holds.
#[derive(Default)]
struct OwedOperations {
    order: Vec<String>,
    owed: BTreeSet<String>,
}

impl OwedOperations {
    fn len(&self) -> usize {
        self.order.len()
    }

    fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    fn contains(&self, op: &str) -> bool {
        self.owed.contains(op)
    }

    /// Owes `op`, once: an operation already owed stays where it is in the order.
    fn owe(&mut self, op: String) {
        if self.owed.insert(op.clone()) {
            self.order.push(op);
        }
    }

    /// Keeps the operations `keep` says, in order.
    fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.order.retain(|op| {
            let held = keep(op);
            if !held {
                self.owed.remove(op);
            }
            held
        });
    }

    /// The operations owed, in order.
    fn iter(&self) -> impl Iterator<Item = &str> {
        self.order.iter().map(String::as_str)
    }

    /// The list a checkpoint restores: the order as it was written, the index beside it.
    fn from_order(order: Vec<String>) -> OwedOperations {
        let owed = order.iter().cloned().collect();
        OwedOperations { order, owed }
    }
}

pub struct Composition {
    pub coordinator: Coordinator,
    pub ownership: OwnershipMap,
    wire: crate::Wire,
    world_cursor: Cursor,
    tx_counter: u64,
    /// Narrative requests sent to the world and not yet answered (NEXUS §12.3), with the trace that ties the answer
    /// back to the request: its correlation, its causes and the coordinator-journal event that routed it (NX-R01.T3).
    outstanding_requests: Vec<OutstandingRequest>,
    /// Operation ids submitted at B3 whose receipt was not terminal: the world queued them, and the agency is owed
    /// the final receipt once the world commits it (NEXUS §9, §12.2). Read again at each B4.
    pending_outcomes: OwedOperations,
    /// The receipts the composition made itself for operations owed in `pending_outcomes` (a B3 authority refusal, the
    /// in-flight limit's, an observed world's): the world never saw those intents and cannot answer their status, so the
    /// receipt is kept here and delivered at B4 in its place (NEXUS 20: "Preserve mandatory receipts and committed
    /// outcomes"; NX-03.T4).
    owed_receipts: BTreeMap<String, Receipt>,
    /// The authority map as `new` built it from the slots and the declared scopes. The content hash of the
    /// coordinator's checkpoint (I-22): a checkpoint restores only into a composition configured the same way.
    content_hash: String,
    /// The narrative's scope, named by its instance id in the slots: what the coordinator suspends when the
    /// narrative's epoch reports a gap in the world's event stream (NEXUS §10, §20; I-15). Configuration, like the
    /// slots it comes from, not restored state: a checkpoint restores only into a composition configured the same way.
    narrative_scope: Option<String>,
    /// The agency's scope, named by its instance id in the slots: while the host holds it suspended (NEXUS §20; I-23)
    /// the agency is asked nothing and the events not yet shown to it wait.
    agency_scope: Option<String>,
    agency_schedule: Option<PartSchedule>,
    narrative_schedule: Option<PartSchedule>,
    world_tick_unit: u64,
    agency_tick_unit: u64,
    narrative_tick_unit: u64,
    pending_wakes: BTreeMap<ScheduledPart, Vec<String>>,
    /// The clock mode the world's descriptor declares (NEXUS §6): an observed world is read and never advanced or
    /// written.
    world_clock_mode: ClockMode,
    /// The coordinator's journal (NEXUS §10, `journal::COORDINATOR`): the coordinator's own records, each an event of
    /// [`coordinator::event`](crate::coordinator::event), written as the thing recorded happens. Served through
    /// `Provider` on the composition.
    coordinator_journal: Journal,
    /// The presentation journal (NEXUS §10, `journal::PRESENTATION`): what the audience was shown, written by the
    /// host alone ([`record_presentation`](Self::record_presentation)) and kept here, apart from what agents observe
    /// (NEXUS §14).
    presentation_journal: Journal,
    /// The suspended scopes as the coordinator's journal last recorded them. A scope the host suspended or resumed on
    /// the coordinator directly differs from it, and is journaled when the next tick begins.
    journaled_suspended: BTreeSet<String>,
    /// The executors that carry out the agency's own actions (NEXUS 13): registered by the host
    /// ([`register_agency_executor`](Self::register_agency_executor)), or learnt at the first hand-over of an actor
    /// whose execution authority nobody had taken over (it is handed from the agency's own executor). An actor whose
    /// execution authority is held by any other executor is not the agency's to have carried out (B3).
    agency_executors: BTreeSet<String>,
    /// Transactions the world committed whose commit the agency failed (NEXUS 11, 18): owed, in order, and retried
    /// before anything else at the next step that has the agency, so that no transaction is left neither committed
    /// nor aborted (NX-03.T4).
    owed_commits: Vec<String>,
    /// The observer the agency reads through, as the host registered it (NEXUS 8, 15): never unrestricted. None: the
    /// agency's own id and no policy. Configuration, like the intervals: set again by the host after a restore.
    decision_observer: Option<Observer>,
    /// The state families each operation type writes, as the shared vocabulary's action signatures name them (their
    /// `authority`; NEXUS 7: "Register ownership of each mutable field family and operation type"; NEXUS 15). What B3
    /// judges an intent by: a write of agency's decision state, or an action an executor carries out. Declared by the
    /// host ([`declare_operations`](Self::declare_operations)) and kept in the coordinator's checkpoint with the
    /// hand-overs it fences, so a restored composition fences the same (NX-01.T2).
    operation_scopes: BTreeMap<String, Vec<String>>,
    /// Each actor's world entity, as the host knows its identity map (the symbol file's `bindings`): world entity ->
    /// actor. An intent that names the actor by its world entity is judged as the actor's ([`register_identity`]
    /// (Self::register_identity)). Kept in the coordinator's checkpoint, as the operation scopes are.
    identities: BTreeMap<String, String>,
    /// The same map the other way, actor -> world entity, so that an authority keyed by an actor's world entity is
    /// found for an intent or a request that names the actor by its agent id. Derived from `identities`, never saved.
    entities: BTreeMap<String, String>,
    /// Disjoint execution-authority partitions registered at the world (`core:register_decision_provider` with
    /// `operations`; ED-A020; NEXUS §7, §9, §14): `(world_actor, action_type) -> PartitionGrant { holder, epoch }`.
    /// Direct-execution intents at B6 carry that partition's fencing epoch only for its `holder` so the world validates
    /// them at commit and any release, hand-off or carve-out of that holder revokes the partition (I-14).
    execution_partitions: BTreeMap<(String, String), PartitionGrant>,
    /// Partitions whose execution assignment was released (`release_execution_authority`) or superseded by a hand-over
    /// or carve-out and that must be revoked at the world (`core:revoke_decision_provider`) before the next tick
    /// commits (I-14). Entries stay here until the world confirms revocation or reports that no active lease remains.
    partition_revocations: BTreeSet<(String, String)>,
    /// The trace of each operation whose final receipt is still owed (a receipt the world queued at B3, a request
    /// routed at B6): its correlation and causes, so the delivered receipt can be correlated and caused by them
    /// (NX-R01.T3). Kept in the checkpoint; an entry leaves when its receipt is delivered.
    intent_traces: BTreeMap<String, IntentTrace>,
    /// The deployment profile the composition runs under (NEXUS §3; NX-R01.T2): `InProcess` requiring nothing as
    /// [`new`](Self::new) builds it, else as [`with_profile`](Self::with_profile) activated it. Configuration,
    /// like the slots: part of the content hash and of the step scheduling.
    profile: Profile,
    /// The agency's intents the composition holds back at B3 because the queues are at `max_queue_depth` (NEXUS §20:
    /// "Apply backpressure before hard limits. Preserve mandatory receipts and committed outcomes"; §11: "Bound
    /// immediate reaction queues; retain continuation state when the budget is exhausted"; I-20; INT-03.T5): not
    /// submitted and not refused, in the order collected, each submitted at the first later B3 with room. Each is
    /// held behind a shared handle: nothing copies a message to queue it. Kept in the checkpoint, so a restored
    /// composition holds and drains the same queue.
    deferred_intents: VecDeque<Shared<Intent>>,
    /// Optional hard capacity bound on [`deferred_intents`](Self::deferred_intents) (NEXUS §20: backpressure
    /// before hard limits; INT-03.T5). Defaults to `coordinator.limits.max_queue_depth` when `None`.
    max_deferred_intents: Option<usize>,
    /// Terminal narrative request dispositions (`Completed`, `Failed`, `Cancelled`, `Expired`; NEXUS §11, §14;
    /// OMEN §16.2; OM-R02.T4). Persisted across checkpoint/restore so late results or replayed pending requests
    /// after a cancellation or terminal outcome are refused without repeating effects.
    terminal_requests: BTreeMap<String, NarrativeRequestStatus>,
}

/// The trace an operation carries while its outcome is owed (NX-R01.T3).
#[derive(Clone, Debug, PartialEq, Eq)]
struct IntentTrace {
    correlation: Option<String>,
    causes: Vec<String>,
}

impl IntentTrace {
    fn to_value(&self) -> Value {
        let mut m = BTreeMap::new();
        if let Some(c) = &self.correlation {
            m.insert("correlation_id".into(), c.as_str().into());
        }
        if !self.causes.is_empty() {
            m.insert(
                "causation_refs".into(),
                Value::List(self.causes.iter().map(|s| s.as_str().into()).collect()),
            );
        }
        Value::Map(m.into())
    }

    fn from_value(v: &Value) -> Result<Self> {
        let correlation = match v.get("correlation_id") {
            None | Some(Value::Null) => None,
            Some(Value::Str(s)) if !s.is_empty() => Some(s.to_string()),
            Some(_) => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    "an intent trace's correlation_id is text, or absent",
                ))
            }
        };
        let causes = match v.get("causation_refs") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::List(l)) => l
                .iter()
                .map(|x| {
                    x.as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .ok_or_else(|| {
                            NexusError::new(
                                ErrorCode::InvalidSchema,
                                "an intent trace's causation_refs holds non-empty text",
                            )
                        })
                })
                .collect::<Result<Vec<_>>>()?,
            Some(_) => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    "an intent trace's causation_refs is a list of text, or absent",
                ))
            }
        };
        Ok(IntentTrace {
            correlation,
            causes,
        })
    }
}

impl Composition {
    /// Install the shared vocabulary before the first tick. A standalone composition
    /// without a vocabulary numbers open message fields on first use.
    pub fn join_wire(&mut self, wire: &crate::Wire) {
        self.wire = wire.clone();
    }

    fn send_intent<W: Provider + ?Sized>(&self, world: &mut W, intent: &Intent) -> Result<Receipt> {
        let message = self.wire.intent(intent)?;
        world.submit_typed(&message, &self.wire)
    }

    /// Builds a composition from the filled slots and the participating providers' descriptors.
    /// Registers each provider's declared `authority_scopes` as `Write` grants on top of the
    /// reference profile; overlapping writers without disjoint partitions are refused (I-05).
    ///
    /// Each descriptor's `clock_mode` is read (NEXUS §6, §11): a provider that drives its own clock is the clock the
    /// slots name, and is registered as the clock owner, or it is refused (`NotAuthorised`: "Other services shall not
    /// advance it independently"); a world whose clock is observed is read and never advanced or written.
    pub fn new(session_id: &str, slots: &Slots, providers: &[&dyn Provider]) -> Result<Self> {
        let mut ownership = OwnershipMap::reference(slots)?;
        let mut coordinator = Coordinator::new(session_id, CoordinatorLimits::default());
        let mut world_clock_mode = ClockMode::HostDriven;
        let mut world_tick_unit = 1_u64;
        let mut agency_tick_unit = 1_u64;
        let mut narrative_tick_unit = 1_u64;
        for p in providers {
            let desc = p.describe();
            if desc.clock_mode == ClockMode::OwnClock {
                if desc.instance_id != slots.clock {
                    return Err(NexusError::new(
                        ErrorCode::NotAuthorised,
                        format!("{} drives its own clock, and the composition's clock is {}: one clock authorizes each tick", desc.instance_id, slots.clock),
                    ));
                }
                coordinator.register_clock(desc.instance_id.clone());
            }
            if slots.world.as_deref() == Some(desc.instance_id.as_str()) {
                world_clock_mode = desc.clock_mode;
            }
            if let Some(u) = desc.tick_unit {
                if u == 0 {
                    return Err(NexusError::new(
                        ErrorCode::InvalidSchema,
                        "tick_unit must be positive",
                    ));
                }
                if slots.world.as_deref() == Some(desc.instance_id.as_str()) {
                    world_tick_unit = u;
                }
                if slots.agency.as_deref() == Some(desc.instance_id.as_str()) {
                    agency_tick_unit = u;
                }
                if slots.narrative.as_deref() == Some(desc.instance_id.as_str()) {
                    narrative_tick_unit = u;
                }
            }
            for scope in &desc.authority_scopes {
                // If already owned by the same provider (from the reference profile), idempotent.
                if ownership.owner(scope, Authority::Write, None) == Some(desc.instance_id.as_str())
                {
                    continue;
                }
                ownership.register(scope, Authority::Write, &desc.instance_id, None)?;
            }
        }
        // The reference profile and the declared scopes, before anything is registered at run time (AUTH-005), with
        // the deployment profile (I-22).
        let content_hash = Self::hashed_content(&ownership, &Profile::default());
        let own_journal = |scope: &str| {
            let mut j = Journal::new(session_id, scope);
            j.set_retention(JOURNAL_RETENTION)
                .expect("the default retention is positive");
            j
        };
        Ok(Composition {
            coordinator_journal: own_journal(journal::COORDINATOR),
            presentation_journal: own_journal(journal::PRESENTATION),
            journaled_suspended: BTreeSet::new(),
            coordinator,
            ownership,
            content_hash,
            wire: crate::Wire::open(crate::Labels::default()),
            world_cursor: 0,
            tx_counter: 0,
            outstanding_requests: Vec::new(),
            pending_outcomes: OwedOperations::default(),
            owed_receipts: BTreeMap::new(),
            narrative_scope: slots.narrative.clone(),
            agency_scope: slots.agency.clone(),
            agency_schedule: None,
            narrative_schedule: None,
            world_tick_unit,
            agency_tick_unit,
            narrative_tick_unit,
            pending_wakes: BTreeMap::new(),
            world_clock_mode,
            agency_executors: BTreeSet::new(),
            owed_commits: Vec::new(),
            decision_observer: None,
            operation_scopes: BTreeMap::new(),
            identities: BTreeMap::new(),
            entities: BTreeMap::new(),
            execution_partitions: BTreeMap::new(),
            partition_revocations: BTreeSet::new(),
            intent_traces: BTreeMap::new(),
            deferred_intents: VecDeque::new(),
            max_deferred_intents: None,
            terminal_requests: BTreeMap::new(),
            profile: Profile::default(),
        })
    }

    /// Builds a composition under a deployment profile (NEXUS §3; NX-R01.T2): the profile's kind and its required
    /// capabilities and schemas are activated against the filled slots before anything runs (
    /// [`Registry::activate`](crate::Registry::activate): a required capability or schema no service of that engine
    /// type declares is refused, `MissingCapability` or `IncompatibleVersion`), and an unsupported kind is refused
    /// `Unsupported` ([`ProfileKind::Remote`]; NX-R01.T5). The profile is then enforced at every step: under
    /// `Observation` and `Analysis` the composition issues no world-changing request (an agency's intent is refused
    /// `NOT_AUTHORISED` at B3 without reaching the world, a narrative's request is refused at B6, the world is
    /// neither advanced nor written, and [`submit_as`](Self::submit_as) is refused), so analysis never routes a
    /// request to a live service (I-19); under `SingleLibrary`, `InProcess` and `ExternalWorld` it runs as
    /// [`new`](Self::new) does. The profile is configuration: it is part of the checkpoint's content hash (a
    /// checkpoint of another profile is refused, I-22) and of the step scheduling a record keeps (a replay under
    /// another profile is a divergence, NEXUS §19).
    pub fn with_profile(
        session_id: &str,
        slots: &Slots,
        providers: &[&dyn Provider],
        profile: Profile,
    ) -> Result<Self> {
        profile.kind.check_supported()?;
        let mut registry = Registry::new();
        for p in providers {
            registry.register(p.describe())?;
        }
        registry.activate(&profile)?;
        let mut composition = Self::new(session_id, slots, providers)?;
        composition.profile = profile;
        composition.content_hash =
            Self::hashed_content(&composition.ownership, &composition.profile);
        Ok(composition)
    }

    /// The deployment profile the composition runs under (NEXUS §3; [`with_profile`](Self::with_profile));
    /// `InProcess` with nothing required, as [`new`](Self::new) builds it.
    pub fn profile(&self) -> &Profile {
        &self.profile
    }

    /// The content hash of a composition's configuration (I-22): the authority map and the profile.
    fn hashed_content(ownership: &OwnershipMap, profile: &Profile) -> String {
        json::hash(&Value::map([
            ("ownership", ownership.to_value()),
            ("profile", profile.to_value()),
        ]))
    }

    /// Configures a [`PartSchedule`] for the agency or narrative (NX-02, NEXUS §11).
    /// When not due on a tick, that part skips its barriers and its inputs wait until its next run.
    pub fn set_schedule(&mut self, part: ScheduledPart, schedule: PartSchedule) {
        match part {
            ScheduledPart::Agency => self.agency_schedule = Some(schedule),
            ScheduledPart::Narrative => self.narrative_schedule = Some(schedule),
        }
    }

    /// Requests an early evaluation of `part` on the next tick it takes part in, regardless of its [`PartSchedule`]
    /// (NX-02.T2). The wake is spent, and journaled `coordinator.part_woken`, by the evaluation it asks for: the agency's
    /// decisions at B2 of a tick the world commits, the narrative's epoch at B5 when it succeeds. A tick the host steps
    /// without the part (not passed, or the agency's scope suspended), one that fails before that evaluation, and a
    /// narrative epoch that fails leave it owed. A reason already waiting for the part is not added twice.
    pub fn wake(&mut self, part: ScheduledPart, reason: impl Into<String>) {
        let reason = reason.into();
        let reasons = self.pending_wakes.entry(part).or_default();
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }

    /// Spends the wake owed to `part` (NX-02.T2): the evaluation it asked for happened at `tick`. Journaled
    /// `coordinator.part_woken` with its reasons.
    fn spend_wake(
        &mut self,
        part: ScheduledPart,
        reasons: &[String],
        tick: Tick,
        tx_id: &str,
        cause_event_ids: Vec<String>,
    ) {
        self.pending_wakes.remove(&part);
        let said = Value::map([
            ("part", part.as_str().into()),
            (
                "reasons",
                Value::List(reasons.iter().map(|r| r.as_str().into()).collect()),
            ),
        ]);
        self.journal(tick, event::PART_WOKEN, tx_id, cause_event_ids, said);
    }

    /// Keeps at most the last `events` events in each of the composition's own journals from now on (NEXUS §20:
    /// "Configure maximum ... retained history"). A reader whose cursor is behind what is kept is answered
    /// `HistoryGap`. Refused for 0.
    pub fn set_journal_retention(&mut self, events: usize) -> Result<()> {
        if events == 0 {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                "a journal keeps at least one event",
            ));
        }
        self.coordinator_journal.set_retention(events)?;
        self.presentation_journal.set_retention(events)
    }

    /// Appends one record to the coordinator's journal (NEXUS §10): read on the inspection channel, correlated by
    /// `correlation_id`, its causes events their owner named.
    fn journal(
        &mut self,
        tick: Tick,
        event_type: &str,
        correlation_id: &str,
        cause_event_ids: Vec<String>,
        payload: Value,
    ) {
        self.coordinator_journal.append(Event {
            event_id: String::new(),
            source: String::new(),
            sequence: 0,
            tick,
            event_type: event_type.into(),
            actor_id: None,
            subject_ids: Vec::new(),
            payload,
            cause_event_ids,
            correlation_id: Some(correlation_id.into()),
            visibility: INSPECTION.into(),
            schema_version: 1,
        });
    }

    /// Records that `scope` was suspended or resumed, once: a change the journal already holds is not written again.
    fn journal_scope(
        &mut self,
        tick: Tick,
        correlation_id: &str,
        scope: &str,
        suspended: bool,
        reason: &str,
    ) {
        let changed = if suspended {
            self.journaled_suspended.insert(scope.into())
        } else {
            self.journaled_suspended.remove(scope)
        };
        if changed {
            let event_type = if suspended {
                event::SCOPE_SUSPENDED
            } else {
                event::SCOPE_RESUMED
            };
            self.journal(
                tick,
                event_type,
                correlation_id,
                Vec::new(),
                Value::map([("scope", scope.into()), ("reason", reason.into())]),
            );
        }
    }

    /// Records the scopes the host suspended or resumed on the coordinator since the journal last looked (NEXUS §20:
    /// an administrative intervention leaves an audit record).
    fn journal_host_scopes(&mut self, tick: Tick, correlation_id: &str) {
        let now: BTreeSet<String> = self
            .coordinator
            .suspended_scopes()
            .map(str::to_string)
            .collect();
        let suspended: Vec<String> = now.difference(&self.journaled_suspended).cloned().collect();
        let resumed: Vec<String> = self.journaled_suspended.difference(&now).cloned().collect();
        for scope in suspended {
            self.journal_scope(tick, correlation_id, &scope, true, "host");
        }
        for scope in resumed {
            self.journal_scope(tick, correlation_id, &scope, false, "host");
        }
    }

    /// Records a final receipt delivered to the agency, correlated with the operation or the correlation its intent
    /// carried, and caused by the world's committed events and by whatever caused the intent (NX-R01.T3).
    fn journal_receipt_traced(&mut self, tick: Tick, r: &Receipt, trace: Option<&IntentTrace>) {
        let mut said = BTreeMap::from([
            (
                "operation_id".into(),
                Value::from(r.operation_id.as_str()),
            ),
            ("status".into(), r.status.as_str().into()),
        ]);
        if let Some(code) = r.code {
            said.insert("code".into(), code.as_str().into());
        }
        let correlation = trace
            .and_then(|t| t.correlation.clone())
            .unwrap_or_else(|| r.operation_id.clone());
        let mut causes = r.event_refs.clone();
        if let Some(t) = trace {
            for c in &t.causes {
                if !causes.contains(c) {
                    causes.push(c.clone());
                }
            }
        }
        self.journal(
            tick,
            event::RECEIPT_DELIVERED,
            &correlation,
            causes,
            Value::Map(said.into()),
        );
    }

    /// Adds a routed entry to the tick's report and records it in the coordinator's journal, as it happens: under
    /// the request's correlation (NX-R01.T3; NEXUS §20), caused by the request's causes, and returns the journal
    /// event's id, which the outstanding request keeps so its answer can cite it.
    fn route(
        &mut self,
        tick: Tick,
        routed: &mut Vec<Value>,
        entry: Value,
        correlation: Option<&str>,
        cause_event_ids: &[String],
    ) -> Option<String> {
        let correlation = correlation
            .map(str::to_string)
            .or_else(|| {
                entry
                    .get("operation_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let committed = self.coordinator_journal.append(Event {
            event_id: String::new(),
            source: String::new(),
            sequence: 0,
            tick,
            event_type: event::REQUEST_ROUTED.into(),
            actor_id: None,
            subject_ids: Vec::new(),
            payload: entry.clone(),
            cause_event_ids: cause_event_ids.to_vec(),
            correlation_id: Some(correlation),
            visibility: INSPECTION.into(),
            schema_version: 1,
        });
        routed.push(entry);
        Some(committed.event_id.clone())
    }

    /// Whether an error says nothing about whether the receiver took the operation (NEXUS §9; I-13): a provider that
    /// could not be reached or did not answer in time. A refusal that names the operation (`Rejected`,
    /// `DuplicateConflict`, a schema or precondition error, `Unsupported`) is final.
    fn is_unknown_outcome(e: &NexusError) -> bool {
        matches!(
            e.code,
            ErrorCode::ProviderUnavailable | ErrorCode::WorkLimitReached | ErrorCode::Internal
        )
    }

    /// Asks the world what became of `operation_id` after a submit whose outcome is unknown (NEXUS §9: "Before
    /// retrying an operation with an unknown result, query its status"; I-13). `Ok(Some(receipt))` when the world
    /// knows the operation (taken, queued, resolved or refused: it is outstanding, and its answer returns at a B4);
    /// `Err(e)` when the world cannot say (`UnknownReference`: it never took it; anything else: status unavailable
    /// too, and the operation stays in reconciliation).
    fn reconcile_unknown_outcome<W: Provider + ?Sized>(
        world: &mut W,
        operation_id: &str,
    ) -> Result<Option<Receipt>> {
        match world.status(operation_id) {
            Ok(r) => Ok(Some(r)),
            Err(e) => Err(e),
        }
    }

    /// Records in the presentation journal something the audience was shown (NEXUS §10, §14). Only the part that
    /// holds the presentation acknowledgment writes it (NEXUS §7; AUTH-001): the host slot, and nobody where no host
    /// slot is filled (`NotAuthorised`). A cause is an event the composition can verify, one its own two journals
    /// still keep (NEXUS §10: "Reject unverified cause references and cycles"; an event cites only events committed
    /// before it, so no cycle forms); another authority's event is tied by the correlation id. Refused, with nothing
    /// appended: an empty event type or visibility (`InvalidSchema`), a tick beyond the coordinator's or before the
    /// journal's last (`PreconditionFailed`), a cause that is not such an event (`UnknownReference`). Returns the
    /// event as committed. It is never delivered to an agency: agents observe the world's journal.
    pub fn record_presentation(&mut self, issuer: &str, shown: Presentation) -> Result<Event> {
        self.ownership
            .authorise(family::ACKNOWLEDGMENT, Authority::Write, issuer, None)?;
        if shown.event_type.is_empty() || shown.visibility.is_empty() {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                "a presentation event names its schema and its visibility",
            ));
        }
        let last = self.presentation_journal.frontier().tick;
        if shown.tick > self.coordinator.tick() || shown.tick < last {
            return Err(NexusError::new(
                ErrorCode::PreconditionFailed,
                format!("a presentation is recorded at a committed tick, from {last} (the journal's last) to {} (the coordinator's); {} is not", self.coordinator.tick(), shown.tick),
            ));
        }
        if let Some(unknown) = shown.cause_event_ids.iter().find(|c| {
            !self.coordinator_journal.contains(c) && !self.presentation_journal.contains(c)
        }) {
            return Err(NexusError::new(ErrorCode::UnknownReference, format!("cause {unknown} is not an event of the coordinator's or the presentation journal")));
        }
        Ok(self.presentation_journal.append(Event {
            event_id: String::new(),
            source: String::new(),
            sequence: 0,
            tick: shown.tick,
            event_type: shown.event_type,
            actor_id: None,
            subject_ids: shown.subject_ids,
            payload: shown.payload,
            cause_event_ids: shown.cause_event_ids,
            correlation_id: shown.correlation_id,
            visibility: shown.visibility,
            schema_version: 1,
        }).into_inner())
    }

    /// The journal the composition keeps under `scope`, or `UnknownReference`: the world's, the decision and the
    /// narrative journals are their owners'.
    fn own_journal(&self, scope: &str) -> Result<&Journal> {
        match scope {
            journal::COORDINATOR => Ok(&self.coordinator_journal),
            journal::PRESENTATION => Ok(&self.presentation_journal),
            other => Err(NexusError::new(ErrorCode::UnknownReference, format!("the composition keeps the coordinator and the presentation journals, not {other:?}"))),
        }
    }

    /// Maps an exact logical-tick `deadline` into a provider's `tick_unit` (NEXUS §11).
    /// Rejects lossy mappings (where `deadline` is not an exact multiple of `tick_unit`) with [`ErrorCode::InvalidSchema`].
    pub fn map_deadline(deadline: Tick, tick_unit: u64) -> Result<Tick> {
        if tick_unit == 0 {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                "tick_unit must be positive",
            ));
        }
        let u = tick_unit as i64;
        if deadline % u != 0 {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                format!("lossy tick_unit mapping: deadline {deadline} is not divisible by tick_unit {tick_unit}"),
            ));
        }
        Ok(deadline / u)
    }

    /// The world's own tick for logical tick `tick` under its `tick_unit` (NEXUS 11), or `InvalidSchema` where the
    /// logical tick falls between two of the world's.
    fn world_tick(tick: Tick, tick_unit: u64) -> Result<Tick> {
        let u = tick_unit.max(1) as i64;
        if tick % u != 0 {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                format!("logical tick {tick} is not a tick of the world, whose tick unit is {tick_unit} logical ticks"),
            ));
        }
        Ok(tick / u)
    }

    /// Whether the agency's scope is suspended (I-23): a host suspends it after the agency failed; until the host
    /// resumes it, the agency takes no part in a tick.
    fn agency_suspended(&self) -> bool {
        self.agency_scope
            .as_deref()
            .map_or(false, |s| self.coordinator.is_scope_suspended(s))
    }

    /// Whether the narrative's scope is suspended: by the composition when an epoch reports a gap (I-15), or by the
    /// host after the narrative failed. An epoch without a gap resumes it.
    fn narrative_suspended(&self) -> bool {
        self.narrative_scope
            .as_deref()
            .map_or(false, |s| self.coordinator.is_scope_suspended(s))
    }

    /// Registers who holds decision authority for one actor (AUTH-005). Refuses a second active controller, including
    /// across an actor's registered agent id and world entity.
    ///
    /// The map is changed in place and only the grants that name this actor are read, so that registering one actor
    /// does not cost a pass over every other. What the composition holds agrees across names: every change it makes
    /// passes `check_names_agree` before it is kept. So a registration can only bring a clash that the new grant is
    /// part of, and such a clash is keyed by `actor_id`. Where there is one, the whole check words the refusal and the
    /// registration is undone. A clash written straight into the public `ownership` field, past the composition, is
    /// not looked for here: only a clash about `actor_id` is.
    pub fn register_decision_controller(&mut self, actor_id: &str, controller: &str) -> Result<()> {
        let had = self.ownership.holds(
            family::DECISIONS,
            Authority::Decision,
            Some(actor_id),
            controller,
        );
        self.ownership.register(
            family::DECISIONS,
            Authority::Decision,
            controller,
            Some(actor_id),
        )?;
        if self.names_clash_about(actor_id) {
            let whole = Self::check_names_agree(&self.ownership, &self.identities);
            debug_assert!(whole.is_err(), "a clash about {actor_id} that the whole check does not find");
            if let Err(refusal) = whole {
                if !had {
                    self.ownership.remove_exact(
                        family::DECISIONS,
                        Authority::Decision,
                        Some(actor_id),
                        controller,
                    );
                }
                return Err(refusal);
            }
        }
        debug_assert!(Self::check_names_agree(&self.ownership, &self.identities).is_ok());
        Ok(())
    }

    /// Registers the observer the agency reads the world through at B2 and is shown events by at B4 (NEXUS 8: "Use an
    /// observer capability token for all scoped reads"; NEXUS 15: observer policies): its id and the policies the
    /// agency holds. The actors the agency decides for are added at each tick as the subjects it reads for. Refused,
    /// with nothing changed, for an unrestricted observer (NEXUS 8: "The coordinator shall not pass an unrestricted
    /// provider projection to a decision module"; I-06).
    pub fn set_decision_observer(&mut self, observer: Observer) -> Result<()> {
        if observer.unrestricted {
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                "a decision module reads through a scoped observer: the coordinator does not pass it an unrestricted one (NEXUS 8, I-06)",
            ));
        }
        self.decision_observer = Some(observer);
        Ok(())
    }

    /// The observer the agency reads through this tick (NEXUS 8, I-06): the one the host registered, else the one the
    /// agency declares (`DecisionCollector::observer`, `declared`), else the agency's own id with no policy; reading
    /// for the actors whose decision controller is the agency (AUTH-005), so that what one of them witnessed reaches
    /// it. Never unrestricted, whatever observer the host steps with: an agency that declares an unrestricted one is
    /// refused `NOT_AUTHORISED`.
    fn agency_observer(&self, declared: Option<Observer>) -> Result<Observer> {
        let agency = self.agency_scope.as_deref().unwrap_or("agency");
        let base = match (&self.decision_observer, declared) {
            (Some(registered), _) => registered.clone(),
            (None, Some(d)) if d.unrestricted => {
                return Err(NexusError::new(
                    ErrorCode::NotAuthorised,
                    format!("the agency declared an unrestricted observer ({}): a decision module reads through a scoped one (NEXUS 8, I-06)", d.id),
                ))
            }
            (None, Some(d)) => d,
            (None, None) => Observer::scoped(agency, &[]),
        };
        let actors: Vec<String> = self
            .ownership
            .grants()
            .filter(|g| {
                g.family == family::DECISIONS
                    && g.authority == Authority::Decision
                    && Some(g.owner.as_str()) == self.agency_scope.as_deref()
            })
            .filter_map(|g| g.partition.clone())
            .collect();
        Ok(base.reading_for(actors))
    }

    /// Declares, from the shared vocabulary (NEXUS 15: the registry's action signatures and authority scopes), which
    /// state family each operation type writes: an `action` symbol's `authority` (a family name, or a list of them).
    /// B3 judges an intent by it (NEXUS 7: "Register ownership of each mutable field family and operation type"): an
    /// operation type every one of whose families is persistent decision state the world holds for agency
    /// ([`family::AGENCY_UPDATES`]: beliefs and goals) is a write of the agency's decision state, which needs decision
    /// authority over the actor only; any other operation type naming an actor, one the vocabulary gives no
    /// `authority` included, is an action an executor carries out. Declaring again adds and replaces by name; an
    /// `authority` that is not a family name or a list of them is refused (`InvalidSchema`) with nothing declared.
    ///
    /// It also registers the execution authority content assigns (NEXUS 14: "Direct execution requires assigned
    /// authority and an executor"; NEXUS 7: ownership of each operation type): an `authority_scope` symbol whose
    /// definition names a `holder` is such an assignment, `{"authority": "execution", "holder": <graph or executor>,
    /// "operations": [<action>...], "actors": [<actor>...]}` (`actors` left out: whoever a request names), and each
    /// operation and actor is registered as [`assign_execution_authority`](Self::assign_execution_authority) registers
    /// it, in the one authority map. Refused, with nothing declared: another `authority` than `execution`, a holder or
    /// an operation or actor that is not a name, no operations, or a state family as one (`InvalidSchema`); an
    /// operation the vocabulary does not define as an action (`UnknownReference`); a second holder of one operation
    /// for one actor (`DuplicateConflict`, I-05). The same assignment declared again changes nothing.
    pub fn declare_operations(&mut self, vocabulary: &Vocabulary) -> Result<()> {
        let mut ownership = self.ownership.clone();
        for symbol in vocabulary.of_kind(SymbolKind::AuthorityScope) {
            for (operation, actor, holder) in Self::execution_assignments(symbol, vocabulary)? {
                Self::assign_into(&mut ownership, &operation, actor.as_deref(), &holder)?;
            }
        }
        Self::check_names_agree(&ownership, &self.identities)?;
        let mut declared = Vec::new();
        for symbol in vocabulary.of_kind(SymbolKind::Action) {
            let scopes = match symbol.definition.get("authority") {
                None | Some(Value::Null) => continue,
                Some(Value::Str(s)) if !s.is_empty() => vec![s.to_string()],
                Some(Value::List(l))
                    if !l.is_empty()
                        && l.iter().all(|x| x.as_str().is_some_and(|s| !s.is_empty())) =>
                {
                    l.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                }
                Some(_) => {
                    return Err(NexusError::new(
                        ErrorCode::InvalidSchema,
                        format!(
                            "action {}: `authority` names a state family or a list of them",
                            symbol.id
                        ),
                    ));
                }
            };
            declared.push((symbol.id.clone(), scopes));
        }
        self.operation_scopes.extend(declared);
        self.ownership = ownership;
        self.prune_released_partitions();
        Ok(())
    }

    /// The execution authority an `authority_scope` symbol assigns, as (operation, actor or none, holder) triples:
    /// none where its definition names no `holder` (a scope that assigns nothing). See
    /// [`declare_operations`](Self::declare_operations).
    fn execution_assignments(
        symbol: &Symbol,
        vocabulary: &Vocabulary,
    ) -> Result<Vec<(String, Option<String>, String)>> {
        let d = &symbol.definition;
        let invalid = |m: &str| {
            NexusError::new(
                ErrorCode::InvalidSchema,
                format!("authority_scope {}: {m}", symbol.id),
            )
        };
        let holder = match d.get("holder") {
            None | Some(Value::Null) => return Ok(Vec::new()),
            Some(Value::Str(h)) if !h.is_empty() => h.to_string(),
            Some(_) => {
                return Err(invalid(
                    "`holder` names the graph or executor that holds the authority",
                ))
            }
        };
        if d.get("authority").and_then(Value::as_str) != Some(Authority::Execution.as_str()) {
            return Err(invalid("a scope with a `holder` assigns `authority` `execution` (NEXUS 14: direct execution)"));
        }
        let names = |field: &str| -> Result<Option<Vec<String>>> {
            match d.get(field) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::Str(s)) if !s.is_empty() => Ok(Some(vec![s.to_string()])),
                Some(Value::List(l))
                    if !l.is_empty()
                        && l.iter().all(|x| x.as_str().is_some_and(|s| !s.is_empty())) =>
                {
                    Ok(Some(
                        l.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect(),
                    ))
                }
                Some(_) => Err(invalid(&format!("`{field}` names one or more"))),
            }
        };
        let operations = names("operations")?
            .ok_or_else(|| invalid("`operations` names the operation types it assigns"))?;
        for op in &operations {
            if family::ALL.contains(&op.as_str()) {
                return Err(invalid(&format!("{op} is a state family, not an operation type: an actor's whole execution authority moves by a hand-over (NEXUS 13)")));
            }
            vocabulary.resolve(SymbolKind::Action, op)?;
        }
        let actors: Vec<Option<String>> = match names("actors")? {
            Some(list) => list.into_iter().map(Some).collect(),
            None => vec![None],
        };
        let mut out = Vec::new();
        for op in &operations {
            for a in &actors {
                out.push((op.clone(), a.clone(), holder.clone()));
            }
        }
        Ok(out)
    }

    /// Registers `holder` as the execution authority over `operation` for `actor` in `ownership` (see
    /// [`assign_execution_authority`](Self::assign_execution_authority)).
    fn assign_into(
        ownership: &mut OwnershipMap,
        operation: &str,
        actor: Option<&str>,
        holder: &str,
    ) -> Result<()> {
        if operation.is_empty() || holder.is_empty() || actor == Some("") {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                "an execution assignment names an operation type, a holder and, if any, an actor",
            ));
        }
        if family::ALL.contains(&operation) {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                format!("{operation} is a state family, not an operation type: an actor's whole execution authority moves by a hand-over (NEXUS 13)"),
            ));
        }
        ownership.register(operation, Authority::Execution, holder, actor)
    }

    /// Assigns execution authority over the operation type `operation`, for `actor` or (none) for whichever actor a
    /// request names, to `holder`: a narrative graph (its graph id, as its requests carry it) or an executor (NEXUS 14:
    /// "Direct execution requires assigned authority and an executor"; NEXUS 7: "Register ownership of each mutable field
    /// family and operation type ... Separate ... decision authority, and execution authority"). It is a grant in the
    /// one authority map, kept in the coordinator's checkpoint. While it stands, B6 sends a request of that graph for
    /// that operation naming that actor straight to the world, the executor, instead of putting it to the actor's
    /// decision authority; and B3 refuses the agency's own intent of that operation for that actor (AUTH-001, AUTH-005).
    /// The actor's other actions stay its decision authority's: to take an actor over entirely, hand it over
    /// ([`hand_off`](Self::hand_off)). Content declares the same in the shared vocabulary
    /// ([`declare_operations`](Self::declare_operations)). The same assignment again changes nothing. Refused, with
    /// nothing changed: an empty name or a state family as the operation (`InvalidSchema`), and another holder of an
    /// overlapping assignment (`DuplicateConflict`; for any actor overlaps for each, and an actor's agent id overlaps its
    /// registered world entity). The actor may be named by its agent id or its world entity ([`register_identity`]
    /// (Self::register_identity)): the assignment covers the actor by both names, whichever it is keyed by.
    pub fn assign_execution_authority(
        &mut self,
        operation: &str,
        actor: Option<&str>,
        holder: &str,
    ) -> Result<()> {
        let mut ownership = self.ownership.clone();
        Self::assign_into(&mut ownership, operation, actor, holder)?;
        Self::check_names_agree(&ownership, &self.identities)?;
        self.ownership = ownership;
        self.prune_released_partitions();
        Ok(())
    }

    /// Ends an assignment made by [`assign_execution_authority`](Self::assign_execution_authority) or declared by content,
    /// returning its holder; `UnknownReference` where there is none. When `actor` is named, grants keyed by either its
    /// agent id or its registered world entity (`register_identity`) are released together so no stale alias remains.
    /// Requests naming the actor are put to its decision authority again, and any world execution partition no longer
    /// covered by an assignment is queued for revocation before the next tick commits (I-14).
    ///
    /// Refused (`InvalidSchema`), with nothing changed: an empty operation or actor name, or a state family in
    /// [`family::ALL`] (including [`family::DECISIONS`]): an actor's whole execution authority moves only by a
    /// hand-over ([`hand_off`](Self::hand_off), NEXUS §13, AUTH-006).
    pub fn release_execution_authority(
        &mut self,
        operation: &str,
        actor: Option<&str>,
    ) -> Result<Option<String>> {
        if operation.is_empty() || actor == Some("") {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                "releasing an execution assignment names an operation type and, if any, an actor",
            ));
        }
        if family::ALL.contains(&operation) {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                format!("{operation} is a state family, not an operation type: an actor's whole execution authority moves by a hand-over (NEXUS 13)"),
            ));
        }
        let prev = match actor {
            None => self
                .ownership
                .revoke(operation, Authority::Execution, None)?,
            Some(named) => {
                let names: Vec<String> = self
                    .names_of(named)
                    .1
                    .into_iter()
                    .map(str::to_string)
                    .collect();
                let mut revoked: Option<String> = None;
                for name in &names {
                    if let Ok(Some(holder)) =
                        self.ownership
                            .revoke(operation, Authority::Execution, Some(name))
                    {
                        revoked = Some(holder);
                    }
                }
                match revoked {
                    Some(holder) => Some(holder),
                    None => {
                        return Err(NexusError::new(
                            ErrorCode::UnknownReference,
                            format!(
                                "no {} authority over {operation}[{named}] to revoke",
                                Authority::Execution.as_str()
                            ),
                        ));
                    }
                }
            }
        };
        self.prune_released_partitions();
        Ok(prev)
    }

    /// The world's identifier for `named`: its registered world entity if `named` is an agent id, else `named` itself.
    fn world_entity_of<'a>(&'a self, named: &'a str) -> &'a str {
        self.entities.get(named).map_or(named, String::as_str)
    }

    /// Whether an operation type is a write of the agency's decision state to the world that holds it: the vocabulary
    /// declares that it writes only families of [`family::AGENCY_UPDATES`] ([`declare_operations`]
    /// (Self::declare_operations)). An operation type the vocabulary gives no family is not.
    fn writes_decision_state(
        operation_scopes: &BTreeMap<String, Vec<String>>,
        action_type: &str,
    ) -> bool {
        operation_scopes.get(action_type).is_some_and(|scopes| {
            !scopes.is_empty()
                && scopes
                    .iter()
                    .all(|s| family::AGENCY_UPDATES.contains(&s.as_str()))
        })
    }

    /// Whether `holder` is the composition's agency slot or one of its registered/learnt executors (NEXUS §13).
    fn is_agency_holder(
        agency_scope: Option<&str>,
        agency_executors: &BTreeSet<String>,
        holder: &str,
    ) -> bool {
        agency_scope == Some(holder) || agency_executors.contains(holder)
    }

    /// Who holds an explicit execution assignment over `action_type` in `ownership` (across `names`, falling back to
    /// an any-actor assignment via `OwnershipMap::owner`, or unpartitioned when `names` is `None`). Returns `None` for
    /// empty names or state families in [`family::ALL`] (a state family is never an operation assignment).
    fn operation_execution_owner<'a>(
        ownership: &'a OwnershipMap,
        names: Option<&[&str]>,
        action_type: &str,
    ) -> Option<&'a str> {
        if action_type.is_empty() || family::ALL.contains(&action_type) {
            return None;
        }
        match names {
            Some(ns) => ns
                .iter()
                .find_map(|a| ownership.owner(action_type, Authority::Execution, Some(a))),
            None => ownership.owner(action_type, Authority::Execution, None),
        }
    }

    /// The single disjoint execution-authority rule answering who holds execution authority over `action_type` (for
    /// `names`, or unpartitioned when `names` is `None`), before filtering agency vs external holders (NEXUS §7, §13,
    /// §14, AUTH-001, AUTH-005, AUTH-006, ED-A020):
    /// 1. An explicit operation assignment over `action_type` ([`operation_execution_owner`](Self::operation_execution_owner))
    ///    takes precedence over everything else (whether its holder is a graph, a host executor, or an agency executor).
    /// 2. Without an explicit assignment, a declared decision-state write (`writes_decision_state`: `agent.beliefs` /
    ///    `agent.goals`) is governed by `Authority::Decision` only and has no execution holder (`None`).
    /// 3. Any other operation falls back to whole-actor `family::DECISIONS` execution authority (moved by `hand_off`).
    ///
    /// Every execution-authority query in NEXUS and its hosts routes through this rule:
    /// [`execution_assignment`](Self::execution_assignment), [`authorise_execution`](Self::authorise_execution),
    /// `resolve_execution_grant`, `effective_execution_holder`, `execution_unauthorised`, `executes_directly`,
    /// `prune_released_partitions`, [`handle_narrative_request`](Self::handle_narrative_request), and `hand_off`.
    fn resolve_execution_authority<'a>(
        ownership: &'a OwnershipMap,
        operation_scopes: &BTreeMap<String, Vec<String>>,
        names: Option<&[&str]>,
        action_type: &str,
    ) -> Option<ExecutionGrant<'a>> {
        if let Some(holder) = Self::operation_execution_owner(ownership, names, action_type) {
            return Some(ExecutionGrant::Operation(holder));
        }
        if Self::writes_decision_state(operation_scopes, action_type) {
            return None;
        }
        let whole = match names {
            Some(ns) => ns
                .iter()
                .find_map(|a| ownership.owner(family::DECISIONS, Authority::Execution, Some(a))),
            None => ownership.owner(family::DECISIONS, Authority::Execution, None),
        };
        whole.map(ExecutionGrant::WholeActor)
    }

    /// The external (non-agency) view of [`resolve_execution_authority`](Self::resolve_execution_authority): returns
    /// `None` whenever the governing holder is an agency executor (`agency_scope` or `agency_executors`), without
    /// falling through from an agency operation carve-out to whole-actor `family::DECISIONS`.
    fn resolve_execution_grant<'a>(
        ownership: &'a OwnershipMap,
        operation_scopes: &BTreeMap<String, Vec<String>>,
        agency_scope: Option<&str>,
        agency_executors: &BTreeSet<String>,
        names: Option<&[&str]>,
        action_type: &str,
    ) -> Option<ExecutionGrant<'a>> {
        Self::resolve_execution_authority(ownership, operation_scopes, names, action_type)
            .filter(|grant| !Self::is_agency_holder(agency_scope, agency_executors, grant.holder()))
    }

    /// Whether an explicit operation execution assignment stands for `(actor, action_type)`, returning its holder
    /// (NEXUS §7, §14, AUTH-005). Resolves `actor` across all registered names (agent id, world entity, and the name
    /// given; [`register_identity`](Self::register_identity)) with fallback to an any-actor assignment, or checks an
    /// any-actor assignment when `actor` is `None`. Returns `None` when no explicit operation assignment stands, or
    /// for empty names or state families in [`family::ALL`]. Covers every holder — narrative graphs, host executors,
    /// and agency executors alike — through the same rule as [`authorise_execution`](Self::authorise_execution), B3,
    /// B6, and [`handle_narrative_request`](Self::handle_narrative_request).
    pub fn execution_assignment(&self, actor: Option<&str>, action_type: &str) -> Option<&str> {
        match actor {
            Some("") => None,
            Some(named) => {
                let (_, names) = self.names_of(named);
                Self::operation_execution_owner(&self.ownership, Some(&names), action_type)
            }
            None => Self::operation_execution_owner(&self.ownership, None, action_type),
        }
    }

    /// Checks whether `executor` may carry out `action_type` for `actor` under the single disjoint execution-authority
    /// rule (NEXUS §7, §13, §14, AUTH-001, AUTH-005, AUTH-006, ED-A020):
    /// 1. An explicit operation assignment over `action_type` ([`execution_assignment`](Self::execution_assignment))
    ///    takes precedence over whole-actor `family::DECISIONS`: only its holder (or any agency executor when
    ///    assigned to an agency executor) is authorised.
    /// 2. Without an explicit assignment, a declared decision-state write (`agent.beliefs` / `agent.goals`,
    ///    [`declare_operations`](Self::declare_operations)) has no execution holder and is governed by
    ///    `Authority::Decision` only: external executors are refused `NotAuthorised`, while agency executors are not
    ///    blocked on execution authority.
    /// 3. Any other operation falls back to whole-actor `family::DECISIONS` execution authority (moved by
    ///    [`hand_off`](Self::hand_off)): only its holder (or an agency executor when held by one or unclaimed) is
    ///    authorised.
    ///
    /// Routes through [`resolve_execution_authority`](Self::resolve_execution_authority) so hosts (at dispatch and
    /// commit fencing) and the composition (at B3, B6, and `handle_narrative_request`) enforce one rule.
    pub fn authorise_execution(
        &self,
        executor: &str,
        actor: Option<&str>,
        action_type: &str,
    ) -> Result<()> {
        let refuse = |message: String, holder: Option<&str>| {
            let mut details = BTreeMap::from([
                ("operation".into(), Value::from(action_type)),
                (
                    "authority".into(),
                    Authority::Execution.as_str().into(),
                ),
                ("refused".into(), executor.into()),
            ]);
            if let Some(a) = actor {
                details.insert("actor".into(), a.into());
            }
            if let Some(h) = holder {
                details.insert("holder".into(), h.into());
            }
            Err(NexusError::new(ErrorCode::NotAuthorised, message)
                .with_details(Value::Map(details.into())))
        };
        if executor.is_empty() || action_type.is_empty() || actor == Some("") {
            return refuse(
                "execution authority requires a non-empty executor, operation type, and actor name"
                    .into(),
                None,
            );
        }
        let (label, grant) = match actor {
            Some(named) => {
                let (canonical, names) = self.names_of(named);
                (
                    format!("{action_type} for {canonical}"),
                    Self::resolve_execution_authority(
                        &self.ownership,
                        &self.operation_scopes,
                        Some(&names),
                        action_type,
                    ),
                )
            }
            None => (
                action_type.to_string(),
                Self::resolve_execution_authority(
                    &self.ownership,
                    &self.operation_scopes,
                    None,
                    action_type,
                ),
            ),
        };
        let is_agency = |who: &str| {
            Self::is_agency_holder(self.agency_scope.as_deref(), &self.agency_executors, who)
        };
        match grant {
            Some(ExecutionGrant::Operation(holder)) => {
                if holder == executor || (is_agency(holder) && is_agency(executor)) {
                    Ok(())
                } else {
                    refuse(
                        format!("execution authority over {label} is assigned to {holder}, not {executor} (NEXUS 14, AUTH-005)"),
                        Some(holder),
                    )
                }
            }
            Some(ExecutionGrant::WholeActor(holder)) => {
                if holder == executor || (is_agency(holder) && is_agency(executor)) {
                    Ok(())
                } else {
                    refuse(
                        format!("execution authority over {label} belongs to {holder}, not {executor} (NEXUS 13, AUTH-006)"),
                        Some(holder),
                    )
                }
            }
            None => {
                if is_agency(executor) {
                    Ok(())
                } else {
                    refuse(format!("{executor} does not hold execution authority over {label} (NEXUS 7, AUTH-001)"), None)
                }
            }
        }
    }

    /// Who holds external (non-agency) execution authority over `action_type` for `named`: an explicit assignment over
    /// `action_type` (for that actor by either registered name, or for any actor) takes precedence — returning `None`
    /// when assigned to an agency executor (`agency_scope` or `agency_executors`); without one, a declared
    /// decision-state write (`writes_decision_state`: `agent.beliefs` / `agent.goals`) has no execution holder
    /// (`None`) and stays under `Authority::Decision`; any other operation falls back to non-agency whole-actor
    /// execution authority (`family::DECISIONS`, moved by `hand_off`). Disjoint: at most one external holder governs
    /// any `(actor, op)` (NEXUS §7, §14, AUTH-005, ED-A020).
    fn effective_execution_holder(&self, named: &str, action_type: &str) -> Option<&str> {
        let (_, names) = self.names_of(named);
        Self::resolve_execution_grant(
            &self.ownership,
            &self.operation_scopes,
            self.agency_scope.as_deref(),
            &self.agency_executors,
            Some(&names),
            action_type,
        )
        .map(ExecutionGrant::holder)
    }

    /// Moves any tracked world partition keyed by a non-world-entity actor alias (`world_entity_of(actor) != actor`)
    /// or whose recorded `holder` no longer governs `(actor, op)` into `partition_revocations` so the world revokes
    /// its epoch before the next tick commits (I-14).
    fn prune_released_partitions(&mut self) {
        let released: Vec<(String, String)> = self
            .execution_partitions
            .iter()
            .filter(|((actor, op), grant)| {
                self.world_entity_of(actor) != actor.as_str()
                    || !self.executes_directly(&grant.holder, actor, op)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in released {
            self.execution_partitions.remove(&key);
            self.partition_revocations.insert(key);
        }
    }

    /// Registers a disjoint execution-authority partition for `(scope, operation)` on behalf of `holder` at `world`
    /// through `core:register_decision_provider {scope, provider, operations: [operation]}` (ED-A020; NEXUS §7, §9, §14).
    /// Returns `Ok(Some(epoch))` when the world confirms the lease, `Ok(None)` on an expected domain refusal or
    /// unsupported schema (so the world's fence governs submission, Rule 1), and `Err(e)` on a transient provider
    /// failure so B6 does not submit an unpartitioned intent or mark the request permanently failed.
    fn register_partition<W: Provider + ?Sized>(
        &mut self,
        world: &mut W,
        scope: &str,
        operation: &str,
        holder: &str,
        tick: Tick,
        tag: &str,
    ) -> Result<Option<u64>> {
        let narrative_issuer = format!("{}:narrative", self.coordinator.session_id);
        let intent = Intent {
            operation_id: format!(
                "{}:partition:{tag}:{scope}:{operation}:{tick}:{}",
                self.coordinator.session_id, self.tx_counter
            ),
            issuer_id: narrative_issuer.clone(),
            actor_ref: None,
            action_type: REGISTER_DECISION_PROVIDER_ACTION.into(),
            schema_version: 1,
            effective_tick: None,
            expected_revisions: BTreeMap::new(),
            execution_epoch: None,
            parameters: Value::map([
                ("scope", scope.into()),
                ("provider", narrative_issuer.into()),
                ("operations", Value::List(vec![operation.into()])),
            ]),
        };
        let is_domain_refusal = |code: ErrorCode| {
            matches!(
                code,
                ErrorCode::DuplicateConflict
                    | ErrorCode::NotAuthorised
                    | ErrorCode::UnknownReference
                    | ErrorCode::Unsupported
                    | ErrorCode::MissingCapability
                    | ErrorCode::InvalidSchema
            )
        };
        match world.submit(&intent) {
            Ok(r) => {
                if let Some(epoch) = lease_epoch(&r) {
                    self.execution_partitions.insert(
                        (scope.to_string(), operation.to_string()),
                        PartitionGrant {
                            holder: holder.to_string(),
                            epoch,
                        },
                    );
                    Ok(Some(epoch))
                } else if r.code.is_some_and(is_domain_refusal) || r.status == Status::Completed {
                    Ok(None)
                } else {
                    Err(NexusError::new(
                        r.code.unwrap_or(ErrorCode::Internal),
                        if r.message.is_empty() {
                            format!("registering execution partition {scope}#{operation} returned status {}", r.status.as_str())
                        } else {
                            r.message
                        },
                    ))
                }
            }
            Err(e) if is_domain_refusal(e.code) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Flushes pending world execution-partition revocations before B3 submits intents or commits the world tick
    /// (NEXUS §9, I-14, NX-03.T4, GEN-05). Each entry stays in `partition_revocations` until the world confirms it
    /// (`Completed`) or explicitly reports that no active lease remains (`UnknownReference`, `InvalidTransition`). Any
    /// other error (such as `ProviderUnavailable` or `NotAuthorised`) retains the unrevoked entries and returns `Err`
    /// so B3 aborts before `world.advance_to` commits a stale epoch. Worlds that do not declare
    /// `core:revoke_decision_provider` are left untouched (Rule 1).
    ///
    /// On a coordinated restore (NEXUS §18, NX-03.T2), the restored world already carries its own lease checkpoint
    /// (active or revoked, EDICT E12.3); the composition restores `execution_partitions` and `partition_revocations`
    /// and never blindly re-grants partitions on restore, so a partition revoked directly at the world stays revoked.
    fn flush_partition_revocations<W: Provider + ?Sized>(
        &mut self,
        world: &mut W,
        target_tick: Tick,
    ) -> Result<()> {
        if self.partition_revocations.is_empty() {
            return Ok(());
        }
        let schemas = world.describe().schemas;
        if !schemas.iter().any(|s| s == REVOKE_DECISION_PROVIDER_ACTION) {
            self.partition_revocations.clear();
            return Ok(());
        }
        let narrative_issuer = format!("{}:narrative", self.coordinator.session_id);
        let pending: Vec<(String, String)> = self.partition_revocations.iter().cloned().collect();
        for (scope, operation) in pending {
            let intent = Intent {
                operation_id: format!(
                    "{}:partition:revoke:{scope}:{operation}:{target_tick}:{}",
                    self.coordinator.session_id, self.tx_counter
                ),
                issuer_id: narrative_issuer.clone(),
                actor_ref: None,
                action_type: REVOKE_DECISION_PROVIDER_ACTION.into(),
                schema_version: 1,
                effective_tick: None,
                expected_revisions: BTreeMap::new(),
                execution_epoch: None,
                parameters: Value::map([
                    ("scope", scope.as_str().into()),
                    ("provider", narrative_issuer.as_str().into()),
                    ("operations", Value::List(vec![operation.as_str().into()])),
                ]),
            };
            match world.submit(&intent) {
                Ok(r) if r.status == Status::Completed => {
                    self.partition_revocations.remove(&(scope, operation));
                }
                Ok(r)
                    if matches!(
                        r.code,
                        Some(ErrorCode::UnknownReference | ErrorCode::InvalidTransition)
                    ) =>
                {
                    self.partition_revocations.remove(&(scope, operation));
                }
                Ok(r) => {
                    return Err(NexusError::new(
                        r.code.unwrap_or(ErrorCode::Internal),
                        if r.message.is_empty() {
                            format!("revoking execution partition {scope}#{operation} returned status {}", r.status.as_str())
                        } else {
                            r.message
                        },
                    ));
                }
                Err(e)
                    if matches!(
                        e.code,
                        ErrorCode::UnknownReference | ErrorCode::InvalidTransition
                    ) =>
                {
                    self.partition_revocations.remove(&(scope, operation));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Whether `graph` executes `action_type` directly for the actor a request names (NEXUS 14): it is the external
    /// (non-agency) effective execution holder for `(actor, action_type)` — either by an explicit non-agency operation
    /// assignment over `action_type` (for that actor or for any), or, where no explicit operation assignment stands
    /// and `action_type` is not a declared decision-state write (`writes_decision_state`: `agent.beliefs` /
    /// `agent.goals`), by holding the actor's whole-actor execution authority (`family::DECISIONS`, handed over via
    /// `hand_off`). An agency executor (`agency_scope` or `agency_executors`) never executes directly through a
    /// `<session>:narrative` partition. The actor is the one named, by its agent id or by its world entity
    /// ([`register_identity`](Self::register_identity)).
    fn executes_directly(&self, graph: &str, named: &str, action_type: &str) -> bool {
        !graph.is_empty() && self.effective_execution_holder(named, action_type) == Some(graph)
    }

    /// The actor a name stands for, and every name it goes by: its agent id, its registered world entity, and the name
    /// given (NEXUS 13: "Preserve entity identity"). `named` may be either; an unregistered name is an actor's own and
    /// its only name.
    fn names_of<'a>(&'a self, named: &'a str) -> (&'a str, Vec<&'a str>) {
        let actor = self.identities.get(named).map_or(named, String::as_str);
        let mut names = vec![actor];
        if let Some(entity) = self.entities.get(actor) {
            names.push(entity.as_str());
        }
        if !names.contains(&named) {
            names.push(named);
        }
        (actor, names)
    }

    /// Who holds `authority` over `family` (a state family or an operation type) for the actor that goes by `names`,
    /// whichever of its names the grant is keyed by, or for any actor. Two holders for one actor by its two names are
    /// refused where they would meet ([`check_names_agree`](Self::check_names_agree)), so the first found is the holder.
    fn held_by<'a>(
        &'a self,
        family: &str,
        authority: Authority,
        names: &[&str],
    ) -> Option<&'a str> {
        names
            .iter()
            .find_map(|a| self.ownership.owner(family, authority, Some(a)))
    }

    /// Refuses (`DuplicateConflict`, AUTH-005, I-05) an authority map in which one actor's exclusive authority over one
    /// family or operation type is held by two holders under its two names, given the identities `identities` (world
    /// entity -> actor). Run before an assignment, a declaration or an identity takes effect.
    fn check_names_agree(
        ownership: &OwnershipMap,
        identities: &BTreeMap<String, String>,
    ) -> Result<()> {
        let grants: Vec<_> = ownership
            .grants()
            .filter(|g| g.authority.exclusive() && g.partition.is_some())
            .collect();
        for g in &grants {
            let entity = g.partition.as_deref().unwrap_or_default();
            let Some(actor) = identities.get(entity) else {
                continue;
            };
            if let Some(other) = grants.iter().find(|o| {
                o.family == g.family
                    && o.authority == g.authority
                    && o.partition.as_deref() == Some(actor.as_str())
                    && o.owner != g.owner
            }) {
                return Err(NexusError::new(
                    ErrorCode::DuplicateConflict,
                    format!(
                        "{} authority over {} for {actor} is {}'s by its agent id and {}'s by its world entity {entity}: one holder per actor (AUTH-005)",
                        g.authority.as_str(),
                        g.family,
                        other.owner,
                        g.owner
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Sets the identity map (world entity -> actor) and the map the other way.
    fn set_identities(&mut self, identities: BTreeMap<String, String>) {
        self.entities = identities
            .iter()
            .map(|(entity, actor)| (actor.clone(), entity.clone()))
            .collect();
        self.identities = identities;
    }

    /// Whether `entities` is exactly `identities` the other way: no actor has two world entities, so the two maps are
    /// the same size. [`register_identity`](Self::register_identity) keeps it so; only a restored state could not be.
    fn identities_invert_exactly(&self) -> bool {
        self.entities.len() == self.identities.len()
    }

    /// The world entities registered for `actor`: the one in `entities` or none where that map is exact, otherwise
    /// every one that `identities` gives it, found by reading them all.
    fn entities_of(&self, actor: &str) -> Vec<&str> {
        if self.identities_invert_exactly() {
            self.entities
                .get(actor)
                .map(String::as_str)
                .into_iter()
                .collect()
        } else {
            self.identities
                .iter()
                .filter(|(_, a)| a.as_str() == actor)
                .map(|(e, _)| e.as_str())
                .collect()
        }
    }

    /// Whether two holders meet over a grant keyed by `name`: what [`check_names_agree`](Self::check_names_agree)
    /// refuses, asked only of the grants that name `name` (AUTH-005, I-05). `name` is taken both ways. As a world
    /// entity: an exclusive grant keyed by it, and another holder of the same family and authority keyed by its
    /// actor. As an actor: an exclusive grant keyed by one of its world entities, and another holder keyed by `name`.
    /// It reads the grants that name one partition and the grants at one place, never the whole map.
    fn names_clash_about(&self, name: &str) -> bool {
        let meet = |entity: &str, actor: &str| {
            self.ownership
                .partitioned(entity)
                .filter(|g| g.authority.exclusive())
                .any(|g| {
                    self.ownership
                        .grants_at(&g.family, g.authority, Some(actor))
                        .any(|o| o.owner != g.owner)
                })
        };
        self.identities
            .get(name)
            .is_some_and(|actor| meet(name, actor))
            || self.entities_of(name).into_iter().any(|e| meet(e, name))
    }

    /// Registers that `actor_id` is the world entity `entity` (the host's identity map: the symbol file's `bindings`),
    /// so that B3 judges an intent naming the entity as the actor's (NEXUS 7: one controller per agent, whichever
    /// identifier names it; NEXUS 13: "Preserve entity identity"), and so that an authority keyed by either name (a
    /// hand-over, a decision controller, an execution assignment) is found for an intent or a request naming the other.
    /// After updating the identity map, prunes any non-world-entity alias partition and any tracked world partition
    /// across the actor's names whose recorded holder no longer governs `(actor, op)` into `partition_revocations` so
    /// B3 revokes stale epochs before the next tick commits (I-14).
    /// The same pair again changes nothing; refused (`DuplicateConflict`), with nothing registered: an actor or an
    /// entity already registered with another, and a pair that would join two holders of one exclusive authority (one
    /// keyed by the agent id, the other by the entity; AUTH-005). An empty name is refused (`InvalidSchema`).
    ///
    /// The maps are changed in place and only the grants that name this pair are read, so that registering one actor
    /// does not cost a pass over every other. What the composition holds agrees across names (every change it makes
    /// passes `check_names_agree` before it is kept; see
    /// [`register_decision_controller`](Self::register_decision_controller)), so a new pair can only bring a clash
    /// over a grant keyed by `entity`. Where there is one, the whole check words the refusal and the pair is taken out
    /// again. A state in which some actor has two world entities is registered the whole way
    /// (`register_identity_whole`).
    pub fn register_identity(&mut self, actor_id: &str, entity: &str) -> Result<()> {
        if !self.identities_invert_exactly() {
            return self.register_identity_whole(actor_id, entity);
        }
        if actor_id.is_empty() || entity.is_empty() {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                "an identity names an actor and its world entity",
            ));
        }
        if let Some(held) = self
            .identities
            .get(entity)
            .filter(|a| a.as_str() != actor_id)
        {
            return Err(NexusError::new(
                ErrorCode::DuplicateConflict,
                format!("world entity {entity} is actor {held}'s, not {actor_id}'s"),
            ));
        }
        // No actor has two world entities here, so the one `entities` gives is the only one a scan could find.
        if let Some(held) = self
            .entities
            .get(actor_id)
            .filter(|e| e.as_str() != entity)
        {
            return Err(NexusError::new(
                ErrorCode::DuplicateConflict,
                format!("actor {actor_id} is world entity {held}, not {entity}"),
            ));
        }
        // An entity already registered is this actor's (anyone else's was refused above): the same pair again.
        if !self.identities.contains_key(entity) {
            self.identities
                .insert(entity.to_string(), actor_id.to_string());
            self.entities
                .insert(actor_id.to_string(), entity.to_string());
            if self.names_clash_about(entity) {
                let whole = Self::check_names_agree(&self.ownership, &self.identities);
                debug_assert!(whole.is_err(), "a clash about {entity} that the whole check does not find");
                if let Err(refusal) = whole {
                    self.identities.remove(entity);
                    self.entities.remove(actor_id);
                    return Err(refusal);
                }
            }
        }
        self.prune_released_partitions();
        debug_assert!(Self::check_names_agree(&self.ownership, &self.identities).is_ok());
        Ok(())
    }

    /// [`register_identity`](Self::register_identity) by a copy of the identity map and the whole check: for a state
    /// in which some actor has two world entities, where `entities` cannot be read for the entity of an actor.
    fn register_identity_whole(&mut self, actor_id: &str, entity: &str) -> Result<()> {
        if actor_id.is_empty() || entity.is_empty() {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                "an identity names an actor and its world entity",
            ));
        }
        if let Some(held) = self
            .identities
            .get(entity)
            .filter(|a| a.as_str() != actor_id)
        {
            return Err(NexusError::new(
                ErrorCode::DuplicateConflict,
                format!("world entity {entity} is actor {held}'s, not {actor_id}'s"),
            ));
        }
        if let Some((held, _)) = self
            .identities
            .iter()
            .find(|(e, a)| a.as_str() == actor_id && e.as_str() != entity)
        {
            return Err(NexusError::new(
                ErrorCode::DuplicateConflict,
                format!("actor {actor_id} is world entity {held}, not {entity}"),
            ));
        }
        let mut identities = self.identities.clone();
        identities.insert(entity.to_string(), actor_id.to_string());
        Self::check_names_agree(&self.ownership, &identities)?;
        self.set_identities(identities);
        self.prune_released_partitions();
        Ok(())
    }

    /// Names an executor that carries out the agency's own actions (NEXUS 13: an abstract executor of the agency's),
    /// so that an actor handed to it is the agency's to act for at B3 and never governed by a `<session>:narrative`
    /// direct-execution partition. Any tracked world partition whose holder is now an agency executor is immediately
    /// queued into `partition_revocations` for revocation before the next tick commits (I-14). The first hand-over of
    /// an actor nobody had taken over teaches the composition the executor it was handed from in the same way; this
    /// names one before that.
    pub fn register_agency_executor(&mut self, executor: &str) {
        if !executor.is_empty() {
            self.agency_executors.insert(executor.to_string());
            self.prune_released_partitions();
        }
    }

    /// Why the composition's agency slot does not hold decision authority over `named`, or `None` when the agency
    /// slot is the actor's registered decision controller (or none is registered, leaving the slot as the default
    /// decision handler) (NEXUS §7, §14, AUTH-005).
    fn decision_unauthorised(&self, named: &str) -> Option<NexusError> {
        let (actor, names) = self.names_of(named);
        let agency = self.agency_scope.as_deref();
        if let Some(controller) = self.held_by(family::DECISIONS, Authority::Decision, &names) {
            if Some(controller) != agency {
                return Some(NexusError::new(
                    ErrorCode::NotAuthorised,
                    format!("decision authority over {actor} is {controller}'s, not the agency's: one controller per actor (AUTH-005)"),
                ));
            }
        }
        None
    }

    /// Why the composition's agency slot cannot execute `action_type` for `named`, or `None` when it may (NEXUS §7,
    /// §13, §14, AUTH-001, AUTH-005, AUTH-006, ED-A020). Calls [`resolve_execution_grant`](Self::resolve_execution_grant)
    /// — the same function as [`effective_execution_holder`](Self::effective_execution_holder) — so both agree by
    /// construction: an explicit operation assignment over `action_type` takes precedence over whole-actor
    /// `family::DECISIONS` execution authority (refusing the agency when assigned to a non-agency holder, and
    /// permitting it when carved out to the agency or one of its executors even while another executor holds
    /// `family::DECISIONS`); without an explicit operation assignment, declared decision-state writes
    /// (`writes_decision_state`: `agent.beliefs` / `agent.goals`) return `None` (governed by `Authority::Decision`
    /// only), and any other operation is fenced by a non-agency `family::DECISIONS` holder.
    fn execution_unauthorised(&self, named: &str, action_type: &str) -> Option<NexusError> {
        let (actor, names) = self.names_of(named);
        match Self::resolve_execution_grant(
            &self.ownership,
            &self.operation_scopes,
            self.agency_scope.as_deref(),
            &self.agency_executors,
            Some(&names),
            action_type,
        ) {
            Some(ExecutionGrant::Operation(holder)) => Some(NexusError::new(
                ErrorCode::NotAuthorised,
                format!(
                    "execution authority over {action_type} for {actor} is assigned to {holder}: the agency's intent of it is not carried out (NEXUS 14, AUTH-005)"
                ),
            )),
            Some(ExecutionGrant::WholeActor(executor)) => Some(NexusError::new(
                ErrorCode::NotAuthorised,
                format!(
                    "execution authority over {actor} was handed to {executor}: the agency's action {action_type} for it is not carried out (NEXUS 13, AUTH-006)"
                ),
            )),
            None => None,
        }
    }

    /// Why an intent the agency returned at B2 is not the agency's to submit, or none (NEXUS 7, 9; AUTH-001, AUTH-005,
    /// AUTH-006). The actor is the one the intent names, by its agent id or by its world entity ([`register_identity`]
    /// (Self::register_identity)). The intent is refused when the actor's decision controller is registered and is not
    /// the agency; or when disjoint execution authority over the operation (an explicit assignment on the operation
    /// type, else whole-actor `family::DECISIONS` for any action other than a write of the agency's decision state,
    /// [`writes_decision_state`](Self::writes_decision_state)) belongs to a holder that is not the agency or one of
    /// its executors, whatever execution epoch it carries or none: the epoch is the issuer's lease, not what the
    /// intent is. A write of the actor's beliefs or goals to the world that holds them needs decision authority only
    /// (NEXUS 7: "Persistent beliefs and goals: PWSE, with authorized A-Life updates"). An intent that names no actor
    /// is the world's to judge.
    fn unauthorised(&self, intent: &Intent) -> Option<NexusError> {
        let named = intent.actor_ref.as_deref()?;
        self.decision_unauthorised(named)
            .or_else(|| self.execution_unauthorised(named, &intent.action_type))
    }

    /// How full the composition's queues are (NEXUS §20: "Expose ... queue depth"): the work it owes between ticks,
    /// the final receipts owed to the agency and the narrative requests outstanding at the world. This is what
    /// `max_queue_depth` bounds: at or above it a B3 intent is held back (see
    /// [`deferred_intents`](Self::deferred_intents)), and the held ones go first once room is made, so a full queue
    /// always drains as the world answers.
    pub fn queue_depth(&self) -> usize {
        self.pending_outcomes.len() + self.outstanding_requests.len()
    }

    /// The intents held back at B3 by `max_queue_depth`, in the order they were collected (see
    /// [`queue_depth`](Self::queue_depth)).
    pub fn deferred_intents(&self) -> Vec<Intent> {
        self.deferred_intents.iter().map(|i| (**i).clone()).collect()
    }

    /// The hard capacity bound on [`deferred_intents`](Self::deferred_intents) (NEXUS §20: apply backpressure
    /// before hard limits; INT-03.T5). Defaults to `self.coordinator.limits.max_queue_depth` unless explicitly
    /// configured via [`set_max_deferred_intents`](Self::set_max_deferred_intents).
    pub fn max_deferred_intents(&self) -> usize {
        self.max_deferred_intents
            .unwrap_or(self.coordinator.limits.max_queue_depth)
    }

    /// Sets the hard capacity bound on [`deferred_intents`](Self::deferred_intents) (persisted in checkpoints and
    /// step scheduling).
    pub fn set_max_deferred_intents(&mut self, limit: usize) {
        self.max_deferred_intents = Some(limit);
    }

    /// The current lifecycle state of narrative request `request_id` in this composition's outbox (NEXUS §11, §14;
    /// OMEN §16.2; OM-R02.T4): returns the live state (`Dispatched`, `Acknowledged`, `CancelRequested`) if
    /// outstanding, or the terminal disposition (`Completed`, `Failed`, `Cancelled`, `Expired`) if finalized.
    pub fn narrative_request_status(&self, request_id: &str) -> Option<NarrativeRequestStatus> {
        if let Some(o) = self
            .outstanding_requests
            .iter()
            .find(|o| o.request_id == request_id)
        {
            return Some(o.status);
        }
        self.terminal_requests.get(request_id).copied()
    }

    /// Sends a non-terminal lifecycle transition (`INPUT_RECORD_REQUEST_DISPATCHED` or `INPUT_RECORD_REQUEST_ACK`)
    /// to the narrative. Treats `ErrorCode::Unsupported` as optional so non-OMEN `NarrativeRunner` implementations
    /// that do not implement dispatch/ack inputs continue to operate unchanged (Rule 1).
    fn notify_narrative_lifecycle(
        nar: &mut dyn NarrativeRunner,
        narrative_inputs: &mut Vec<RecordedNarrativeInput>,
        request_id: &str,
        operation_id: &str,
        suffix: &str,
        input_type: &str,
        correlation_id: Option<&str>,
    ) -> Result<()> {
        let mut payload = Value::map([
            ("request_id", request_id.into()),
            ("operation_id", operation_id.into()),
        ]);
        if let (Some(c), Value::Map(m)) = (correlation_id.filter(|s| !s.is_empty()), &mut payload) {
            m.insert("correlation_id".into(), c.into());
        }
        let input_op_id = format!("{operation_id}:{suffix}");
        match nar.submit_narrative_input(&input_op_id, input_type, payload.clone()) {
            Ok(_) => {
                narrative_inputs.push(RecordedNarrativeInput {
                    operation_id: input_op_id,
                    input_type: input_type.into(),
                    payload,
                });
                Ok(())
            }
            Err(e) if e.code == ErrorCode::Unsupported => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Explicitly cancels a narrative request at a barrier (NEXUS §8 `action.cancel`, §14; OMEN §16.2; OM-R02.T4).
    ///
    /// Transitions an outstanding request to [`NarrativeRequestStatus::CancelRequested`], dispatches
    /// `Provider::cancel` to `world`, delivers `"cancelled"` to `narrative` once confirmed, and records terminal
    /// [`NarrativeRequestStatus::Cancelled`] so any late result is refused without repeating effects. Refused with
    /// `NotAuthorised` under `Observation`/`Analysis` profiles and `InvalidTransition` if a tick is in progress or
    /// the request already reached a terminal disposition.
    pub fn cancel_narrative_request<W: Provider + ?Sized>(
        &mut self,
        world: &mut W,
        narrative: Option<&mut dyn NarrativeRunner>,
        request_id: &str,
        reason: &str,
    ) -> Result<Value> {
        if matches!(
            self.profile.kind,
            ProfileKind::Observation | ProfileKind::Analysis
        ) || self.world_clock_mode == ClockMode::Observed
        {
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                format!(
                    "the {} profile forbids live request cancellation (NEXUS §3, I-19)",
                    self.profile.kind.as_str()
                ),
            ));
        }
        if self.coordinator.tick_in_progress() {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                "narrative request cancellation happens between ticks",
            ));
        }
        if let Some(term) = self.terminal_requests.get(request_id) {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                format!(
                    "request {request_id} is already in terminal state {}",
                    term.as_str()
                ),
            ));
        }
        let reason = if reason.is_empty() {
            NARRATIVE_CANCEL_REASON
        } else {
            reason
        };
        let tick = self.coordinator.tick();
        if let Some(pos) = self
            .outstanding_requests
            .iter()
            .position(|o| o.request_id == request_id)
        {
            let op_id = self.outstanding_requests[pos].operation_id.clone();
            let corr = self.outstanding_requests[pos].correlation_id.clone();
            let routed_ev = self.outstanding_requests[pos].routed_event_id.clone();
            self.outstanding_requests[pos].status = NarrativeRequestStatus::CancelRequested;
            match world.cancel(&op_id, reason) {
                Ok(r) if r.status == Status::Cancelled => {
                    let mut payload = Value::map([
                        ("request_id", request_id.into()),
                        ("status", "cancelled".into()),
                        (
                            "result",
                            Value::map([("code", Value::Null), ("message", r.message.as_str().into())]),
                        ),
                    ]);
                    if let (Some(c), Value::Map(m)) = (&corr, &mut payload) {
                        m.insert("correlation_id".into(), c.as_str().into());
                    }
                    if let Some(nar) = narrative {
                        let input_op_id = format!("{op_id}:result");
                        nar.submit_narrative_input(&input_op_id, INPUT_RECORD_TASK_RESULT, payload)?;
                    }
                    self.outstanding_requests.remove(pos);
                    self.coordinator.complete_in_flight(&op_id);
                    self.intent_traces.remove(&op_id);
                    self.terminal_requests
                        .insert(request_id.into(), NarrativeRequestStatus::Cancelled);
                    let answered = Value::map([
                        ("request_id", request_id.into()),
                        ("operation_id", op_id.as_str().into()),
                        ("status", "cancelled".into()),
                    ]);
                    let mut causes = r.event_refs;
                    if let Some(ev) = routed_ev {
                        if !causes.contains(&ev) {
                            causes.insert(0, ev);
                        }
                    }
                    self.journal(
                        tick,
                        event::REQUEST_ANSWERED,
                        corr.as_deref().unwrap_or(&op_id),
                        causes,
                        answered.clone(),
                    );
                    Ok(answered)
                }
                Ok(r) => {
                    self.outstanding_requests[pos].cancel_dispatched = true;
                    Ok(Value::map([
                        ("request_id", request_id.into()),
                        ("operation_id", op_id.as_str().into()),
                        ("status", NarrativeRequestStatus::CancelRequested.as_str().into()),
                        ("world_status", r.status.as_str().into()),
                    ]))
                }
                Err(e) if Self::is_unknown_outcome(&e) => Err(e),
                Err(e) => {
                    self.outstanding_requests[pos].cancel_dispatched = true;
                    match world.status(&op_id) {
                        Ok(r) if r.status.is_terminal() => {
                            let late = r.status != Status::Cancelled;
                            let mut payload = Value::map([
                                ("request_id", request_id.into()),
                                ("status", "cancelled".into()),
                                ("late_result", late.into()),
                                ("world_status", r.status.as_str().into()),
                                (
                                    "result",
                                    Value::map([
                                        (
                                            "code",
                                            if late {
                                                ErrorCode::InvalidTransition.as_str().into()
                                            } else {
                                                Value::Null
                                            },
                                        ),
                                        (
                                            "message",
                                            if late {
                                                "late world result after cancellation refused without repeating effects"
                                                    .into()
                                            } else {
                                                r.message.as_str().into()
                                            },
                                        ),
                                    ]),
                                ),
                            ]);
                            if let (Some(c), Value::Map(m)) = (&corr, &mut payload) {
                                m.insert("correlation_id".into(), c.as_str().into());
                            }
                            if let Some(nar) = narrative {
                                let input_op_id = format!("{op_id}:result");
                                nar.submit_narrative_input(
                                    &input_op_id,
                                    INPUT_RECORD_TASK_RESULT,
                                    payload,
                                )?;
                            }
                            self.outstanding_requests.remove(pos);
                            self.coordinator.complete_in_flight(&op_id);
                            self.intent_traces.remove(&op_id);
                            self.terminal_requests
                                .insert(request_id.into(), NarrativeRequestStatus::Cancelled);
                            let mut answered = Value::map([
                                ("request_id", request_id.into()),
                                ("operation_id", op_id.as_str().into()),
                                ("status", "cancelled".into()),
                            ]);
                            if late {
                                if let Value::Map(m) = &mut answered {
                                    m.insert("late_result_refused".into(), true.into());
                                }
                            }
                            self.journal(
                                tick,
                                event::REQUEST_ANSWERED,
                                corr.as_deref().unwrap_or(&op_id),
                                r.event_refs,
                                answered.clone(),
                            );
                            Ok(answered)
                        }
                        Err(se) if se.code == ErrorCode::UnknownReference => {
                            if let Some(nar) = narrative {
                                let input_op_id = format!("{op_id}:result");
                                nar.submit_narrative_input(
                                    &input_op_id,
                                    INPUT_RECORD_TASK_RESULT,
                                    Value::map([
                                        ("request_id", request_id.into()),
                                        ("status", "cancelled".into()),
                                        (
                                            "result",
                                            Value::map([
                                                ("code", Value::Null),
                                                ("message", "cancelled; unknown at world".into()),
                                            ]),
                                        ),
                                    ]),
                                )?;
                            }
                            self.outstanding_requests.remove(pos);
                            self.coordinator.complete_in_flight(&op_id);
                            self.intent_traces.remove(&op_id);
                            self.terminal_requests
                                .insert(request_id.into(), NarrativeRequestStatus::Cancelled);
                            Ok(Value::map([
                                ("request_id", request_id.into()),
                                ("operation_id", op_id.as_str().into()),
                                ("status", "cancelled".into()),
                            ]))
                        }
                        _ => Ok(Value::map([
                            ("request_id", request_id.into()),
                            ("operation_id", op_id.as_str().into()),
                            ("status", NarrativeRequestStatus::CancelRequested.as_str().into()),
                            ("cancel_code", e.code.as_str().into()),
                        ])),
                    }
                }
            }
        } else {
            let op_id = format!("{}:request:{request_id}", self.coordinator.session_id);
            if let Some(nar) = narrative {
                let input_op_id = format!("{op_id}:result");
                nar.submit_narrative_input(
                    &input_op_id,
                    INPUT_RECORD_TASK_RESULT,
                    Value::map([
                        ("request_id", request_id.into()),
                        ("status", "cancelled".into()),
                        (
                            "result",
                            Value::map([("code", Value::Null), ("message", reason.into())]),
                        ),
                    ]),
                )?;
            }
            self.terminal_requests
                .insert(request_id.into(), NarrativeRequestStatus::Cancelled);
            Ok(Value::map([
                ("request_id", request_id.into()),
                ("operation_id", op_id.as_str().into()),
                ("status", "cancelled".into()),
            ]))
        }
    }

    /// Records a terminal result for narrative request `request_id` directly through the outbox lifecycle guard
    /// (NEXUS §14; OMEN §16.2; OM-R02.T4). Refuses with [`ErrorCode::InvalidTransition`] if `request_id` has
    /// already reached a terminal disposition (including `Cancelled`) or if `status` is not terminal, without
    /// invoking `narrative` or repeating effects.
    pub fn record_narrative_result(
        &mut self,
        narrative: Option<&mut dyn NarrativeRunner>,
        request_id: &str,
        status: NarrativeRequestStatus,
        result: Value,
    ) -> Result<Value> {
        if !status.is_terminal() {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                format!("narrative result status {} is not terminal", status.as_str()),
            ));
        }
        if let Some(existing) = self.terminal_requests.get(request_id) {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                format!(
                    "late result {} for request {request_id} refused: already in terminal state {}",
                    status.as_str(),
                    existing.as_str()
                ),
            ));
        }
        let pos = self
            .outstanding_requests
            .iter()
            .position(|o| o.request_id == request_id);
        let (op_id, corr, was_cancel_req) = match pos {
            Some(i) => (
                self.outstanding_requests[i].operation_id.clone(),
                self.outstanding_requests[i].correlation_id.clone(),
                self.outstanding_requests[i].status == NarrativeRequestStatus::CancelRequested,
            ),
            None => (
                format!("{}:request:{request_id}", self.coordinator.session_id),
                None,
                false,
            ),
        };
        if was_cancel_req && status != NarrativeRequestStatus::Cancelled {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                format!(
                    "late result {} for cancelled request {request_id} refused without repeating effects",
                    status.as_str()
                ),
            ));
        }
        let mut payload = Value::map([
            ("request_id", request_id.into()),
            ("status", status.as_str().into()),
            ("result", result),
        ]);
        if let (Some(c), Value::Map(m)) = (&corr, &mut payload) {
            m.insert("correlation_id".into(), c.as_str().into());
        }
        if let Some(nar) = narrative {
            let input_op_id = format!("{op_id}:result");
            nar.submit_narrative_input(&input_op_id, INPUT_RECORD_TASK_RESULT, payload)?;
        }
        if let Some(i) = pos {
            self.outstanding_requests.remove(i);
        }
        self.coordinator.complete_in_flight(&op_id);
        self.intent_traces.remove(&op_id);
        self.terminal_requests.insert(request_id.into(), status);
        Ok(Value::map([
            ("request_id", request_id.into()),
            ("operation_id", op_id.as_str().into()),
            ("status", status.as_str().into()),
        ]))
    }

    /// Reconciles restored outbox entries (both `self.outstanding_requests` and `narrative.pending_requests()`
    /// targeting `"world"`) against `world.status` / `world.cancel` before enabling live dispatch (NEXUS §18;
    /// OMEN §27.3 step 6; OM-R02.T4).
    ///
    /// Already-committed world receipts are delivered directly to `narrative` without re-submitting; already-queued
    /// world operations are adopted into `outstanding_requests` without duplicate submission; `CancelRequested`
    /// entries dispatch `Provider::cancel` and refuse late completions; already-terminal requests refuse
    /// re-dispatch.
    pub fn reconcile_narrative_outbox<W: Provider + ?Sized>(
        &mut self,
        world: &mut W,
        narrative: &mut dyn NarrativeRunner,
    ) -> Result<Vec<Value>> {
        if self.coordinator.tick_in_progress() {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                "reconcile_narrative_outbox must run between ticks",
            ));
        }
        let tick = self.coordinator.tick();
        let observed = self.world_clock_mode == ClockMode::Observed
            || matches!(
                self.profile.kind,
                ProfileKind::Observation | ProfileKind::Analysis
            );
        let mut reconciled = Vec::new();
        let mut dummy_inputs = Vec::new();

        // 1. Reconcile existing outstanding_requests.
        let mut still_open = Vec::new();
        let mut open = std::mem::take(&mut self.outstanding_requests).into_iter();
        let mut first_err: Option<NexusError> = None;
        while let Some(mut o) = open.next() {
            if o.status == NarrativeRequestStatus::CancelRequested
                && !o.cancel_dispatched
                && !observed
            {
                match world.cancel(&o.operation_id, NARRATIVE_CANCEL_REASON) {
                    Ok(r) if r.status == Status::Cancelled => {
                        let input_op_id = format!("{}:result", o.operation_id);
                        let mut payload = Value::map([
                            ("request_id", o.request_id.as_str().into()),
                            ("status", "cancelled".into()),
                            (
                                "result",
                                Value::map([("code", Value::Null), ("message", r.message.as_str().into())]),
                            ),
                        ]);
                        if let (Some(c), Value::Map(m)) = (&o.correlation_id, &mut payload) {
                            m.insert("correlation_id".into(), c.as_str().into());
                        }
                        if let Err(err) =
                            narrative.submit_narrative_input(&input_op_id, INPUT_RECORD_TASK_RESULT, payload)
                        {
                            o.cancel_dispatched = true;
                            still_open.push(o);
                            still_open.extend(open);
                            first_err = Some(err);
                            break;
                        }
                        self.coordinator.complete_in_flight(&o.operation_id);
                        self.intent_traces.remove(&o.operation_id);
                        self.terminal_requests
                            .insert(o.request_id.clone(), NarrativeRequestStatus::Cancelled);
                        let rec_val = Value::map([
                            ("request_id", o.request_id.as_str().into()),
                            ("operation_id", o.operation_id.as_str().into()),
                            ("status", "cancelled".into()),
                        ]);
                        self.journal(
                            tick,
                            event::REQUEST_ANSWERED,
                            o.correlation_id.as_deref().unwrap_or(&o.operation_id),
                            r.event_refs,
                            rec_val.clone(),
                        );
                        reconciled.push(rec_val);
                        continue;
                    }
                    Err(e) if Self::is_unknown_outcome(&e) => {
                        still_open.push(o);
                        still_open.extend(open);
                        first_err = Some(e);
                        break;
                    }
                    _ => o.cancel_dispatched = true,
                }
            }
            match world.status(&o.operation_id) {
                Ok(r) if r.status.is_terminal() => {
                    let late = o.status == NarrativeRequestStatus::CancelRequested
                        && r.status != Status::Cancelled;
                    let final_status = if late {
                        NarrativeRequestStatus::Cancelled
                    } else {
                        NarrativeRequestStatus::from_receipt_status(r.status)
                    };
                    let input_op_id = format!("{}:result", o.operation_id);
                    let mut payload = Value::map([
                        ("request_id", o.request_id.as_str().into()),
                        ("status", final_status.as_str().into()),
                        (
                            "result",
                            Value::map([
                                (
                                    "code",
                                    if late {
                                        ErrorCode::InvalidTransition.as_str().into()
                                    } else {
                                        r.code.map(|c| c.as_str().into()).unwrap_or(Value::Null)
                                    },
                                ),
                                (
                                    "message",
                                    if late {
                                        "late world result after cancellation refused without repeating effects"
                                            .into()
                                    } else {
                                        r.message.as_str().into()
                                    },
                                ),
                            ]),
                        ),
                    ]);
                    if let (Some(c), Value::Map(m)) = (&o.correlation_id, &mut payload) {
                        m.insert("correlation_id".into(), c.as_str().into());
                    }
                    if let Err(err) =
                        narrative.submit_narrative_input(&input_op_id, INPUT_RECORD_TASK_RESULT, payload)
                    {
                        still_open.push(o);
                        still_open.extend(open);
                        first_err = Some(err);
                        break;
                    }
                    self.coordinator.complete_in_flight(&o.operation_id);
                    self.intent_traces.remove(&o.operation_id);
                    self.terminal_requests
                        .insert(o.request_id.clone(), final_status);
                    let rec_val = Value::map([
                        ("request_id", o.request_id.as_str().into()),
                        ("operation_id", o.operation_id.as_str().into()),
                        ("status", final_status.as_str().into()),
                    ]);
                    self.journal(
                        tick,
                        event::REQUEST_ANSWERED,
                        o.correlation_id.as_deref().unwrap_or(&o.operation_id),
                        r.event_refs,
                        rec_val.clone(),
                    );
                    reconciled.push(rec_val);
                }
                Ok(_) => {
                    o.reconciling = false;
                    if o.status == NarrativeRequestStatus::Dispatched {
                        let _ = Self::notify_narrative_lifecycle(
                            narrative,
                            &mut dummy_inputs,
                            &o.request_id,
                            &o.operation_id,
                            "ack",
                            INPUT_RECORD_REQUEST_ACK,
                            o.correlation_id.as_deref(),
                        );
                        o.status = NarrativeRequestStatus::Acknowledged;
                    }
                    still_open.push(o);
                }
                Err(e) if e.code == ErrorCode::UnknownReference => {
                    still_open.push(o);
                }
                Err(e) => {
                    still_open.push(o);
                    still_open.extend(open);
                    first_err = Some(e);
                    break;
                }
            }
        }
        self.outstanding_requests = still_open;
        if let Some(err) = first_err {
            return Err(err);
        }

        // 2. Reconcile restored narrative outbox entries not present in `outstanding_requests` (OMEN §27.3 step 6).
        for entry in narrative.pending_requests() {
            if entry
                .get("target_adapter")
                .and_then(Value::as_str)
                .is_some_and(|t| t != request_target::WORLD)
            {
                continue;
            }
            let Ok(r) = PendingRequest::from_value(&entry) else {
                continue;
            };
            if self
                .outstanding_requests
                .iter()
                .any(|o| o.request_id == r.request_id)
            {
                continue;
            }
            let op_id = format!("{}:request:{}", self.coordinator.session_id, r.request_id);
            let entry_status = entry
                .get("status")
                .and_then(Value::as_str)
                .and_then(NarrativeRequestStatus::parse);
            if let Some(&term) = self.terminal_requests.get(&r.request_id) {
                reconciled.push(Value::map([
                    ("request_id", r.request_id.as_str().into()),
                    ("operation_id", op_id.as_str().into()),
                    ("status", term.as_str().into()),
                    ("action", "refused_terminal".into()),
                ]));
                continue;
            }
            match world.status(&op_id) {
                Ok(rec) if rec.status.is_terminal() => {
                    let late = entry_status == Some(NarrativeRequestStatus::CancelRequested)
                        && rec.status != Status::Cancelled;
                    let final_status = if late {
                        NarrativeRequestStatus::Cancelled
                    } else {
                        NarrativeRequestStatus::from_receipt_status(rec.status)
                    };
                    let mut payload = Value::map([
                        ("request_id", r.request_id.as_str().into()),
                        ("status", final_status.as_str().into()),
                        (
                            "result",
                            Value::map([
                                (
                                    "code",
                                    if late {
                                        ErrorCode::InvalidTransition.as_str().into()
                                    } else {
                                        rec.code.map(|c| c.as_str().into()).unwrap_or(Value::Null)
                                    },
                                ),
                                (
                                    "message",
                                    if late {
                                        "late world result after cancellation refused without repeating effects"
                                            .into()
                                    } else {
                                        rec.message.as_str().into()
                                    },
                                ),
                            ]),
                        ),
                    ]);
                    if let Value::Map(m) = &mut payload {
                        if let Some(c) = &r.correlation_id {
                            m.insert("correlation_id".into(), c.as_str().into());
                        }
                        if !rec.event_refs.is_empty() {
                            m.insert(
                                "cause_event_ids".into(),
                                Value::List(rec.event_refs.iter().map(|s| s.as_str().into()).collect()),
                            );
                        }
                    }
                    let input_op_id = format!("{op_id}:result");
                    narrative.submit_narrative_input(&input_op_id, INPUT_RECORD_TASK_RESULT, payload)?;
                    self.coordinator.complete_in_flight(&op_id);
                    self.terminal_requests
                        .insert(r.request_id.clone(), final_status);
                    let rec_val = Value::map([
                        ("request_id", r.request_id.as_str().into()),
                        ("operation_id", op_id.as_str().into()),
                        ("status", final_status.as_str().into()),
                    ]);
                    self.journal(
                        tick,
                        event::REQUEST_ANSWERED,
                        r.correlation_id.as_deref().unwrap_or(&op_id),
                        rec.event_refs,
                        rec_val.clone(),
                    );
                    reconciled.push(rec_val);
                }
                Ok(_) => {
                    let _ = self.coordinator.track_in_flight(&op_id);
                    let mut o = OutstandingRequest::new(
                        &r.request_id,
                        &op_id,
                        tick,
                        r.correlation_id.clone(),
                        r.causation_refs.clone(),
                    );
                    o.status = if entry_status == Some(NarrativeRequestStatus::CancelRequested) {
                        NarrativeRequestStatus::CancelRequested
                    } else {
                        NarrativeRequestStatus::Acknowledged
                    };
                    o.dispatch_reported = true;
                    o.tracks_status = entry_status.is_some();
                    self.outstanding_requests.push(o);
                    reconciled.push(Value::map([
                        ("request_id", r.request_id.as_str().into()),
                        ("operation_id", op_id.as_str().into()),
                        (
                            "status",
                            self.outstanding_requests
                                .last()
                                .unwrap()
                                .status
                                .as_str()
                                .into(),
                        ),
                    ]));
                }
                Err(e) if e.code == ErrorCode::UnknownReference => {
                    if entry_status == Some(NarrativeRequestStatus::CancelRequested) {
                        let input_op_id = format!("{op_id}:result");
                        narrative.submit_narrative_input(
                            &input_op_id,
                            INPUT_RECORD_TASK_RESULT,
                            Value::map([
                                ("request_id", r.request_id.as_str().into()),
                                ("status", "cancelled".into()),
                                (
                                    "result",
                                    Value::map([
                                        ("code", Value::Null),
                                        ("message", "cancelled; unknown at world".into()),
                                    ]),
                                ),
                            ]),
                        )?;
                        self.terminal_requests
                            .insert(r.request_id.clone(), NarrativeRequestStatus::Cancelled);
                        reconciled.push(Value::map([
                            ("request_id", r.request_id.as_str().into()),
                            ("operation_id", op_id.as_str().into()),
                            ("status", "cancelled".into()),
                        ]));
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(reconciled)
    }

    /// Where the composition starts reading the world's journal at B4. A composition joining a running world resumes
    /// after the world's frontier (NEXUS §6.3: the stream is resumed strictly after the snapshot's cursor), so its
    /// first tick delivers what that tick commits and not the world's whole past; a host that wants the past perceived
    /// (a fresh export's setup) sets 0 before the first tick. Refused once the composition has stepped.
    pub fn set_world_cursor(&mut self, cursor: Cursor) -> Result<()> {
        if self.tx_counter != 0 || self.coordinator.tick() != 0 {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                "the world cursor is set before the first tick",
            ));
        }
        self.world_cursor = cursor;
        Ok(())
    }

    /// Checks that `issuer` holds write authority over `state_family` (AUTH-001) before submitting an intent.
    pub fn submit_as<W: Provider + ?Sized>(
        &self,
        issuer: &str,
        state_family: &str,
        partition: Option<&str>,
        world: &mut W,
        intent: &Intent,
    ) -> Result<Receipt> {
        self.ownership
            .authorise(state_family, Authority::Write, issuer, partition)?;
        // A read-only profile issues no world-changing request, whoever asks (NEXUS §3; I-19).
        if matches!(
            self.profile.kind,
            ProfileKind::Observation | ProfileKind::Analysis
        ) {
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                format!(
                    "the {} profile issues no world-changing request (NEXUS §3)",
                    self.profile.kind.as_str()
                ),
            ));
        }
        world.submit(intent)
    }

    /// Hands an actor's activity between executors at a barrier (NEXUS §13, AUTH-006): between ticks (B7 after a
    /// completed one, B0 before the next, or after a failed one, which leaves no tick in progress), the granted
    /// epoch is higher than the revoked, the agency revokes the old lease and grants the new one
    /// (`ActivityHandoff::hand_off`), and the execution authority over the actor moves in the ownership map with
    /// it. Any refusal leaves the map, and the agency, as they were.
    pub fn hand_off(
        &mut self,
        agency: &mut dyn ActivityHandoff,
        req: HandoffRequest,
    ) -> Result<Receipt> {
        // NEXUS §3, I-19: Observation and Analysis profiles issue no live state-changing or authority-transfer
        // requests. Refuse before mutating ownership or calling the live ActivityHandoff service.
        if matches!(
            self.profile.kind,
            ProfileKind::Observation | ProfileKind::Analysis
        ) {
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                format!(
                    "the {} profile forbids live authority hand-off (NEXUS §3, I-19)",
                    self.profile.kind.as_str()
                ),
            ));
        }
        if self.coordinator.tick_in_progress() {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                format!(
                    "an activity changes hands between ticks, not at {:?} with a tick in progress",
                    self.coordinator.barrier()
                ),
            ));
        }
        if req.granted_epoch <= req.revoked_epoch {
            return Err(NexusError::new(
                ErrorCode::PreconditionFailed,
                format!(
                    "the granted epoch {} must be higher than the revoked {}",
                    req.granted_epoch, req.revoked_epoch
                ),
            ));
        }
        let actor = req.actor_id.as_str();
        let names: Vec<String> = self
            .names_of(actor)
            .1
            .into_iter()
            .map(str::to_string)
            .collect();
        let prior_ownership = self.ownership.clone();
        let had_owner = names.iter().any(|n| {
            self.ownership
                .owner(family::DECISIONS, Authority::Execution, Some(n))
                .is_some()
        });
        // An actor nobody has taken over is carried out by the agency's own executor: the one it is handed from now.
        let learnt = !had_owner
            && !req.from_executor.is_empty()
            && !self.agency_executors.contains(&req.from_executor);
        let mut next_ownership = self.ownership.clone();
        for n in &names {
            let _ = next_ownership.revoke(family::DECISIONS, Authority::Execution, Some(n));
        }
        next_ownership.register(
            family::DECISIONS,
            Authority::Execution,
            &req.to_executor,
            Some(actor),
        )?;
        Self::check_names_agree(&next_ownership, &self.identities)?;
        self.ownership = next_ownership;
        match agency.hand_off(&req) {
            Ok(r) => {
                let said = Value::map([
                    ("actor_id", req.actor_id.as_str().into()),
                    ("operation_id", req.operation_id.as_str().into()),
                    ("from_executor", req.from_executor.as_str().into()),
                    ("to_executor", req.to_executor.as_str().into()),
                    ("revoked_epoch", (req.revoked_epoch as i64).into()),
                    ("granted_epoch", (req.granted_epoch as i64).into()),
                ]);
                // The hand-over happens at a barrier between ticks: it is caused by the commit record of the tick
                // before it (NX-R01.T3; NEXUS §13: "Transfer authority at a barrier").
                let commit_id = self.last_tick_committed_id();
                self.journal(
                    self.coordinator.tick(),
                    event::AUTHORITY_TRANSFERRED,
                    &req.operation_id,
                    commit_id.into_iter().collect(),
                    said,
                );
                if learnt {
                    self.agency_executors.insert(req.from_executor.clone());
                }
                // AUTH-006 / I-14: a hand-over revokes the old epoch of `from_executor` on this actor even when
                // `to_executor == from_executor` (epoch bump). Any world partition authorized via `family::DECISIONS`
                // (not an explicit operation assignment) for `from_executor` is revoked before the next commit.
                let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
                let handed: Vec<(String, String)> = self
                    .execution_partitions
                    .iter()
                    .filter(|((part_actor, op), grant)| {
                        name_refs.contains(&part_actor.as_str())
                            && grant.holder == req.from_executor
                            && Self::operation_execution_owner(
                                &self.ownership,
                                Some(&name_refs),
                                op,
                            ) != Some(grant.holder.as_str())
                    })
                    .map(|(k, _)| k.clone())
                    .collect();
                for key in handed {
                    self.execution_partitions.remove(&key);
                    self.partition_revocations.insert(key);
                }
                self.prune_released_partitions();
                Ok(r)
            }
            Err(e) => {
                // Put the authority back as it was (NEXUS §13: a failed transfer changes nothing).
                self.ownership = prior_ownership;
                Err(e)
            }
        }
    }

    /// Evaluates a narrative request against registered authority (AUTH-003, AUTH-004) and an optional
    /// decision callback (Rule 3). Without an explicit decision callback or direct-execution authority,
    /// motivation and direct-execution requests are refused by default.
    pub fn handle_narrative_request<F>(
        &self,
        req: &NarrativeRequest,
        decide: Option<&mut F>,
    ) -> InterventionDecision
    where
        F: FnMut(&NarrativeRequest) -> InterventionDecision,
    {
        match req.class {
            InterventionClass::Observe => InterventionDecision::Accept,
            InterventionClass::EstablishOpportunity => InterventionDecision::Accept,
            InterventionClass::RequestMotivation => match decide {
                Some(f) => f(req),
                None => InterventionDecision::Refuse {
                    reason: "NO_DECISION_HANDLER".into(),
                },
            },
            InterventionClass::DirectExecution => {
                let assigned = match req.actor_id.as_deref() {
                    Some(a) => self.executes_directly(&req.graph_id, a, &req.action_type),
                    None => {
                        !req.graph_id.is_empty()
                            && Self::resolve_execution_grant(
                                &self.ownership,
                                &self.operation_scopes,
                                self.agency_scope.as_deref(),
                                &self.agency_executors,
                                None,
                                &req.action_type,
                            )
                            .map(ExecutionGrant::holder)
                                == Some(req.graph_id.as_str())
                    }
                };
                if !assigned {
                    return InterventionDecision::Refuse {
                        reason: "NO_EXECUTION_AUTHORITY".into(),
                    };
                }
                match decide {
                    Some(f) => f(req),
                    None => InterventionDecision::Accept,
                }
            }
        }
    }

    /// The coordinator's own component of a coordinated checkpoint (NEXUS §18, I-17, I-18): a
    /// [`ComponentCheckpoint`] of engine type [`ENGINE_TYPE`], keyed by the session id, whose state hash is the
    /// checksum of its payload and whose content hash is the authority map as [`new`](Self::new) built it (I-22).
    /// The payload is the composition's coordination state: the world cursor (the events delivered at B4 so far),
    /// the narrative requests outstanding at the world with their operation ids, the final receipts owed to the
    /// agency, the transaction counter with the coordinator's record (tick, barrier, transaction decisions), and
    /// the authority map as registered (decision controllers included, AUTH-005), the coordinator's and the
    /// presentation journal as kept (NEXUS §10), the wakes owed (NX-02), and what B3 fences by: the families each
    /// operation type writes and the actors' identities (NX-01.T2). The parts' intervals are the host's
    /// configuration, set again by the host after a restore, as the slots are. Its engine version is this crate's. A host adds it to its
    /// [`CoordinatedCheckpoint`](crate::CoordinatedCheckpoint) beside the engines' components.
    pub fn checkpoint(&self) -> Value {
        let payload = Value::map([
            ("world_cursor", (self.world_cursor as i64).into()),
            ("tx_counter", (self.tx_counter as i64).into()),
            (
                "outstanding_requests",
                Value::List(
                    self.outstanding_requests
                        .iter()
                        .map(OutstandingRequest::to_value)
                        .collect(),
                ),
            ),
            (
                "pending_outcomes",
                Value::List(
                    self.pending_outcomes
                        .iter()
                        .map(|op| op.into())
                        .collect(),
                ),
            ),
            (
                "owed_receipts",
                Value::List(self.owed_receipts.values().map(Receipt::to_value).collect()),
            ),
            ("coordinator", self.coordinator.to_value()),
            ("ownership", self.ownership.to_value()),
            (
                "journals",
                Value::map([
                    (journal::COORDINATOR, self.coordinator_journal.to_value()),
                    (journal::PRESENTATION, self.presentation_journal.to_value()),
                ]),
            ),
            (
                "journaled_suspended",
                Value::List(
                    self.journaled_suspended
                        .iter()
                        .map(|s| s.as_str().into())
                        .collect(),
                ),
            ),
            ("wakes", self.wakes_value()),
            (
                "agency_executors",
                Value::List(
                    self.agency_executors
                        .iter()
                        .map(|s| s.as_str().into())
                        .collect(),
                ),
            ),
            (
                "owed_commits",
                Value::List(
                    self.owed_commits
                        .iter()
                        .map(|s| s.as_str().into())
                        .collect(),
                ),
            ),
            ("operation_scopes", self.operation_scopes_value()),
            ("identities", self.identities_value()),
            (
                "execution_partitions",
                Value::List(
                    self.execution_partitions
                        .iter()
                        .map(|((actor, operation), grant)| {
                            Value::map([
                                ("actor", actor.as_str().into()),
                                ("operation", operation.as_str().into()),
                                ("holder", grant.holder.as_str().into()),
                                ("epoch", (grant.epoch as i64).into()),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("partition_revocations", self.partition_revocations_value()),
            (
                "intent_traces",
                Value::Map(
                    self.intent_traces
                        .iter()
                        .map(|(op, t)| (op.into(), t.to_value()))
                        .collect(),
                ),
            ),
            (
                "deferred_intents",
                Value::List(self.deferred_intents.iter().map(|i| i.to_value()).collect()),
            ),
            (
                "terminal_requests",
                Value::Map(
                    self.terminal_requests
                        .iter()
                        .map(|(id, st)| (id.into(), st.as_str().into()))
                        .collect(),
                ),
            ),
            // The limits the queues are bounded by (NEXUS §20), so a restored composition holds and drains its queues
            // under the same bounds (INT-03.T5). A checkpoint written before they were kept has none: the host's.
            (
                "limits",
                {
                    let mut lm = BTreeMap::from([
                        (
                            "max_in_flight".into(),
                            (self.coordinator.limits.max_in_flight as i64).into(),
                        ),
                        (
                            "max_queue_depth".into(),
                            (self.coordinator.limits.max_queue_depth as i64).into(),
                        ),
                    ]);
                    if let Some(cap) = self.max_deferred_intents {
                        lm.insert("max_deferred_intents".into(), (cap as i64).into());
                    }
                    Value::Map(lm.into())
                },
            ),
        ]);
        ComponentCheckpoint {
            instance_id: self.coordinator.session_id.clone(),
            engine_type: ENGINE_TYPE.into(),
            engine_version: env!("CARGO_PKG_VERSION").into(),
            content_hash: self.content_hash.clone(),
            state_hash: json::hash(&payload),
            frontier: Frontier {
                revision: Revision(format!(
                    "{}:tx:{}",
                    self.coordinator.session_id, self.tx_counter
                )),
                cursor: self.world_cursor,
                tick: self.coordinator.tick(),
            },
            unread_suffix_start: self.world_cursor,
            payload,
        }
        .to_value()
    }

    /// Restores what [`checkpoint`](Self::checkpoint) wrote into this composition, which must be new: a component
    /// is never restored into a live composite session (NEXUS §18). Refused, with nothing changed: a component of
    /// another engine type, another engine version (I-22, `IncompatibleVersion`: the record's shape is that
    /// version's) or another session, one whose payload does not match its state hash (`InvalidSchema`), a
    /// composition whose authority map `new` built is not the saved one's (I-22, `IncompatibleVersion`), and
    /// one that has already stepped (`InvalidTransition`).
    pub fn restore(&mut self, checkpoint: &Value) -> Result<()> {
        let c = ComponentCheckpoint::from_value(checkpoint)?;
        if c.engine_type != ENGINE_TYPE {
            return Err(NexusError::new(
                ErrorCode::IncompatibleVersion,
                format!(
                    "not a coordinator checkpoint: engine type is {}",
                    c.engine_type
                ),
            ));
        }
        if c.engine_version != env!("CARGO_PKG_VERSION") {
            return Err(NexusError::new(
                ErrorCode::IncompatibleVersion,
                format!(
                    "the coordinator checkpoint is of version {}; this composition is {}",
                    c.engine_version,
                    env!("CARGO_PKG_VERSION")
                ),
            ));
        }
        if c.instance_id != self.coordinator.session_id {
            return Err(NexusError::new(
                ErrorCode::IncompatibleVersion,
                format!(
                    "the coordinator checkpoint is of session {}; this composition is {}",
                    c.instance_id, self.coordinator.session_id
                ),
            ));
        }
        if json::hash(&c.payload) != c.state_hash {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                "coordinator checkpoint checksum mismatch",
            ));
        }
        if self.tx_counter != 0 || self.coordinator.tick() != 0 {
            return Err(NexusError::new(ErrorCode::InvalidTransition, "a coordinator checkpoint restores into a new composition, not one that has stepped (NEXUS §18)"));
        }
        if c.content_hash != self.content_hash {
            return Err(NexusError::new(
                ErrorCode::IncompatibleVersion,
                format!("content hash mismatch for {}: the composition is configured otherwise (slots or declared authority scopes)", c.instance_id),
            ));
        }
        let p = &c.payload;
        let count = |key: &str| {
            u64::try_from(req_int(p, key)?).map_err(|_| {
                NexusError::new(
                    ErrorCode::InvalidSchema,
                    format!("{key} must not be negative"),
                )
            })
        };
        let world_cursor = count("world_cursor")?;
        let tx_counter = count("tx_counter")?;
        let mut outstanding_requests = Vec::new();
        for o in req(p, "outstanding_requests")?.as_list().ok_or_else(|| {
            NexusError::new(
                ErrorCode::InvalidSchema,
                "outstanding_requests must be a list",
            )
        })? {
            outstanding_requests.push(OutstandingRequest::from_value(o)?);
        }
        let pending_outcomes = OwedOperations::from_order(str_list(p, "pending_outcomes")?);
        // The receipts the composition made itself and owes (NX-03.T4). A checkpoint written before they were kept has
        // none.
        let mut owed_receipts = BTreeMap::new();
        match p.get("owed_receipts") {
            None | Some(Value::Null) => {}
            Some(Value::List(list)) => {
                for r in list {
                    let r = Receipt::from_value(r)?;
                    owed_receipts.insert(r.operation_id.clone(), r);
                }
            }
            Some(_) => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    "owed_receipts must be a list",
                ))
            }
        }
        let ownership = OwnershipMap::from_value(req(p, "ownership")?)?;
        let mut coordinator = self.coordinator.clone();
        coordinator.restore(req(p, "coordinator")?)?;
        // The journals as kept. A checkpoint written before the composition kept them has none: they start empty.
        let mut coordinator_journal = self.coordinator_journal.clone();
        let mut presentation_journal = self.presentation_journal.clone();
        if let Some(journals) = p.get("journals").filter(|j| **j != Value::Null) {
            coordinator_journal.restore(req(journals, journal::COORDINATOR)?)?;
            presentation_journal.restore(req(journals, journal::PRESENTATION)?)?;
        }
        // The wakes owed (NEXUS 18: the phase continuation). A checkpoint written before they were kept has none. The
        // parts' intervals are not in it: they are the host's configuration (it sets them, and sets them again on a
        // restore, as it fills the slots), not a second copy here.
        let wakes = match p.get("wakes") {
            Some(v) if *v != Value::Null => Some(Self::wakes_from(v)?),
            _ => None,
        };
        // The agency's own executors (NEXUS 13). A checkpoint written before they were kept has none:
        // keep what the host registered before the restore.
        let agency_executors: Option<BTreeSet<String>> = match p.get("agency_executors") {
            None | Some(Value::Null) => None,
            Some(Value::List(_)) => Some(str_list(p, "agency_executors")?.into_iter().collect()),
            Some(_) => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    "agency_executors must be a list",
                ))
            }
        };
        // The agency's commits owed (NX-03.T4). A checkpoint written before they were kept has none.
        let owed_commits = match p.get("owed_commits") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::List(_)) => str_list(p, "owed_commits")?,
            Some(_) => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    "owed_commits must be a list",
                ))
            }
        };
        // What B3 fences by (NX-01.T2): the families each operation type writes and the actors' identities, kept with
        // the hand-overs they fence, so that a restored composition refuses what the saved one refused. A checkpoint
        // written before they were kept has none: the composition keeps what its host declared before the restore.
        let operation_scopes = match p.get("operation_scopes") {
            None | Some(Value::Null) => None,
            Some(o) => Some(Self::operation_scopes_from(o)?),
        };
        let identities = match p.get("identities") {
            None | Some(Value::Null) => None,
            Some(i) => Some(Self::identities_from(i)?),
        };
        // AUTH-005, I-05, NX-03.T3: reject any checkpoint whose restored exclusive authorities conflict across an
        // actor's linked names (whether `identities` came from the checkpoint or were pre-registered before restoring
        // a legacy checkpoint omitting `identities`) atomically before mutating `self`.
        let effective_ids = identities.as_ref().unwrap_or(&self.identities);
        Self::check_names_agree(&ownership, effective_ids)?;
        // World execution-authority partitions and pending revocations (ED-A020; NEXUS §18). A checkpoint written
        // before they were kept has none.
        let mut execution_partitions = BTreeMap::new();
        let mut seen_partitions = BTreeSet::new();
        let effective_agency_executors =
            agency_executors.as_ref().unwrap_or(&self.agency_executors);
        let mut partition_revocations = match p.get("partition_revocations") {
            None | Some(Value::Null) => BTreeSet::new(),
            Some(v) => Self::partition_revocations_from(v)?,
        };
        // The limits (INT-03.T5). A checkpoint written before they were kept has none: the composition keeps its own.
        let (limit_in_flight, limit_depth, limit_deferred) = match p.get("limits") {
            None | Some(Value::Null) => (None, None, None),
            Some(l) => {
                let count = |key: &str| {
                    usize::try_from(req_int(l, key)?).map_err(|_| {
                        NexusError::new(
                            ErrorCode::InvalidSchema,
                            format!("limits.{key} must not be negative"),
                        )
                    })
                };
                let deferred_cap = match l.get("max_deferred_intents") {
                    None | Some(Value::Null) => None,
                    Some(_) => Some(count("max_deferred_intents")?),
                };
                (
                    Some(count("max_in_flight")?),
                    Some(count("max_queue_depth")?),
                    deferred_cap,
                )
            }
        };
        // The intents deferred at B3 by the queue depth (INT-03.T5). A checkpoint written before they were kept has
        // none.
        let deferred_intents: VecDeque<Shared<Intent>> = match p.get("deferred_intents") {
            None | Some(Value::Null) => VecDeque::new(),
            Some(Value::List(l)) => l
                .iter()
                .map(|v| Intent::from_value(v).map(Shared::new))
                .collect::<Result<VecDeque<_>>>()?,
            Some(_) => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    "deferred_intents must be a list",
                ))
            }
        };
        // Terminal narrative request dispositions (OM-R02.T4). Legacy checkpoints without this key restore empty.
        let mut terminal_requests = BTreeMap::new();
        match p.get("terminal_requests") {
            None | Some(Value::Null) => {}
            Some(Value::Map(m)) => {
                for (rid, st_val) in m {
                    if rid.is_empty() {
                        return Err(NexusError::new(
                            ErrorCode::InvalidSchema,
                            "terminal_requests key must not be empty",
                        ));
                    }
                    let st = st_val
                        .as_str()
                        .and_then(NarrativeRequestStatus::parse)
                        .filter(|s| s.is_terminal())
                        .ok_or_else(|| {
                            NexusError::new(
                                ErrorCode::InvalidSchema,
                                format!("terminal_requests.{rid} must be a terminal request status"),
                            )
                        })?;
                    terminal_requests.insert(rid.to_string(), st);
                }
            }
            Some(_) => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    "terminal_requests must be an object",
                ))
            }
        }
        // The traces of the operations whose receipts are owed (NX-R01.T3). A checkpoint written before they were kept
        // has none: the receipts are then correlated by their operation id, as before.
        let mut intent_traces = BTreeMap::new();
        match p.get("intent_traces") {
            None | Some(Value::Null) => {}
            Some(Value::Map(m)) => {
                for (op, t) in m {
                    intent_traces.insert(op.to_string(), IntentTrace::from_value(t)?);
                }
            }
            Some(_) => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    "intent_traces must be an object",
                ))
            }
        }
        match p.get("execution_partitions") {
            None | Some(Value::Null) => {}
            Some(Value::List(list)) => {
                for entry in list {
                    let actor = req_str(entry, "actor")?;
                    let operation = req_str(entry, "operation")?;
                    let epoch = u64::try_from(req_int(entry, "epoch")?)
                        .ok()
                        .filter(|&e| e >= 1)
                        .ok_or_else(|| {
                            NexusError::new(
                                ErrorCode::InvalidSchema,
                                "execution_partitions epoch must be a positive integer",
                            )
                        })?;
                    if actor.is_empty() || operation.is_empty() {
                        return Err(NexusError::new(
                            ErrorCode::InvalidSchema,
                            "execution_partitions entry requires non-empty actor and operation",
                        ));
                    }
                    let key = (actor, operation);
                    if !seen_partitions.insert(key.clone()) {
                        return Err(NexusError::new(
                            ErrorCode::DuplicateConflict,
                            format!(
                                "execution_partitions lists duplicate entry for ({}, {})",
                                key.0, key.1
                            ),
                        ));
                    }
                    match entry.get("holder") {
                        Some(Value::Str(h)) if !h.is_empty() => {
                            // An agency executor is never an external execution holder, and a key already queued in
                            // `partition_revocations` stays queued for revocation (fail-closed, I-14).
                            if partition_revocations.contains(&key)
                                || Self::is_agency_holder(
                                    self.agency_scope.as_deref(),
                                    effective_agency_executors,
                                    h,
                                )
                            {
                                partition_revocations.insert(key);
                            } else {
                                execution_partitions.insert(
                                    key,
                                    PartitionGrant {
                                        holder: h.to_string(),
                                        epoch,
                                    },
                                );
                            }
                        }
                        Some(_) => {
                            return Err(NexusError::new(
                                ErrorCode::InvalidSchema,
                                "execution_partitions holder must be a non-empty string",
                            ))
                        }
                        // Pre-round-7 (`9170fdf`) checkpoints omitted `holder`. Neither restored `ownership` (which
                        // records only the post-change holder) nor the world's coordinated lease checkpoint (which
                        // records only `<session>:narrative`, not which graph or executor authorized it) establishes
                        // who held the legacy partition. Under NEXUS §18 ("reconcile pending operations, restore
                        // cursors and barriers, then enable dispatch") and I-14, fail closed: never fabricate a grant
                        // from post-change `ownership`; queue the partition into `partition_revocations` so B3
                        // revokes the unverified legacy epoch before commit, unblocking host claims and agency
                        // executors and letting any current direct-execution holder obtain a fresh epoch at B6.
                        None => {
                            partition_revocations.insert(key);
                        }
                    }
                }
            }
            Some(_) => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    "execution_partitions must be a list",
                ))
            }
        }
        let journaled_suspended: BTreeSet<String> = match p.get("journaled_suspended") {
            None | Some(Value::Null) => {
                coordinator.suspended_scopes().map(str::to_string).collect()
            }
            Some(Value::List(_)) => str_list(p, "journaled_suspended")?.into_iter().collect(),
            Some(_) => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    "journaled_suspended must be a list",
                ))
            }
        };
        self.coordinator_journal = coordinator_journal;
        self.presentation_journal = presentation_journal;
        self.journaled_suspended = journaled_suspended;
        if let Some(agency_executors) = agency_executors {
            self.agency_executors = agency_executors;
        }
        self.owed_commits = owed_commits;
        if let Some(operation_scopes) = operation_scopes {
            self.operation_scopes = operation_scopes;
        }
        if let Some(identities) = identities {
            self.set_identities(identities);
        }
        if let Some(wakes) = wakes {
            self.pending_wakes = wakes;
        }
        self.world_cursor = world_cursor;
        self.tx_counter = tx_counter;
        self.outstanding_requests = outstanding_requests;
        self.pending_outcomes = pending_outcomes;
        self.owed_receipts = owed_receipts;
        self.ownership = ownership;
        self.coordinator = coordinator;
        self.execution_partitions = execution_partitions;
        self.partition_revocations = partition_revocations;
        self.intent_traces = intent_traces;
        self.deferred_intents = deferred_intents;
        if let Some(n) = limit_in_flight {
            self.coordinator.limits.max_in_flight = n;
        }
        if let Some(n) = limit_depth {
            self.coordinator.limits.max_queue_depth = n;
        }
        self.max_deferred_intents = limit_deferred;
        self.terminal_requests = terminal_requests;
        self.prune_released_partitions();
        Ok(())
    }

    /// Ends the transaction `tx_id` as aborted: the record says so (NEXUS §18, I-08) and the agency is told to
    /// discard that transaction's provisional state (unless its scope is suspended: it is asked nothing, I-23). For a
    /// tick that fails after B0 and before the world commits (NEXUS §11: "Commit the associated A-Life decision state
    /// only when PWSE commits the tick; otherwise discard or restore it"). The abort's own error is not raised over
    /// the tick's.
    fn abort_tx<'a, 'b: 'a>(
        &mut self,
        tx_id: &str,
        agency: Option<&'a mut (dyn DecisionCollector + 'b)>,
    ) {
        self.coordinator
            .record_tx_decision(tx_id, TxDecision::Aborted);
        if let Some(ag) = agency {
            let _ = ag.abort_decisions(tx_id);
        }
    }

    /// Asks the world to cancel the intents it accepted at B3 before the tick failed (NEXUS §8 `action.cancel`),
    /// so that a world which queued them does not resolve them at its next advance as if the tick had stood
    /// (I-08). What came of each is returned for the error's details: the receipt the world gave (`cancelled`), or
    /// the code it answered, `UNSUPPORTED` where it does not cancel and the intent stays for its next advance; one
    /// the world had already completed is not asked and is `final`.
    fn cancel_submitted<W: Provider + ?Sized>(
        world: &mut W,
        receipts: &[Receipt],
        made_here: &BTreeSet<String>,
    ) -> Vec<Value> {
        receipts
            .iter()
            .filter(|r| {
                !made_here.contains(&r.operation_id)
                    && !(r.status == Status::Reconciling
                        && r.code == Some(ErrorCode::WorkLimitReached))
            })
            .map(|r| {
                let cancel = if r.status.is_terminal() {
                    "final".into()
                } else {
                    match world.cancel(&r.operation_id, TICK_ABORTED) {
                        Ok(c) => c.status.as_str().into(),
                        Err(e) => e.code.as_str().into(),
                    }
                };
                Value::map([
                    ("operation_id", r.operation_id.as_str().into()),
                    ("status", r.status.as_str().into()),
                    ("cancel", cancel),
                ])
            })
            .collect()
    }

    /// The id of the last `coordinator.tick_committed` record in the journal, where there is one: what a record
    /// written between ticks (a hand-over, NEXUS §13) cites as its cause.
    fn last_tick_committed_id(&self) -> Option<String> {
        let head = self.coordinator_journal.frontier().cursor;
        let page = self
            .coordinator_journal
            .read(
                0,
                Some(head),
                &EventFilter::of_type(event::TICK_COMMITTED),
                &Observer::unrestricted("coordinator"),
                usize::MAX,
            )
            .ok()?;
        page.events.last().map(|e| e.event_id.clone())
    }

    /// Whether a narrative epoch's result reports a gap in the world's event stream: its `history_gap` flag, or
    /// `code` `HISTORY_GAP` (OMEN 22.2 names it either way).
    fn history_gap(epoch: &Value) -> bool {
        epoch.get("history_gap").and_then(Value::as_bool) == Some(true)
            || epoch.get("code").and_then(Value::as_str) == Some(ErrorCode::HistoryGap.as_str())
    }

    /// Whether a narrative epoch's result says the world could not be read (`code` `PROVIDER_UNAVAILABLE`, OMEN 22.2).
    /// The narrative has not failed and has evaluated nothing: the parts that do not depend on the read complete their
    /// tick (NEXUS §20), the wake that asked for the evaluation stays owed, and a suspended narrative is not resumed.
    fn world_unread(epoch: &Value) -> bool {
        epoch.get("code").and_then(Value::as_str) == Some(ErrorCode::ProviderUnavailable.as_str())
    }

    /// The refusal of a write to a world whose clock is observed.
    fn observed_world() -> NexusError {
        NexusError::new(
            ErrorCode::NotAuthorised,
            "the world's clock is observed: it is read, and takes no intent (NEXUS §3)",
        )
    }

    /// Tells the narrative that its request is over and failed, as a task result (NEXUS §12.3), and gives the routed
    /// entry that says so.
    fn fail_request(
        narrative: Option<&mut (dyn NarrativeRunner + '_)>,
        narrative_inputs: &mut Vec<RecordedNarrativeInput>,
        request_id: &str,
        operation_id: &str,
        e: &NexusError,
        correlation_id: Option<&str>,
        cause_event_ids: &[String],
    ) -> Result<Value> {
        let mut payload = Value::map([
            ("request_id", request_id.into()),
            ("status", "failed".into()),
            (
                "result",
                Value::map([
                    ("code", e.code.as_str().into()),
                    ("message", e.message.as_str().into()),
                ]),
            ),
        ]);
        if let Value::Map(m) = &mut payload {
            if let Some(c) = correlation_id.filter(|s| !s.is_empty()) {
                m.insert("correlation_id".into(), c.into());
            }
            if !cause_event_ids.is_empty() {
                m.insert(
                    "cause_event_ids".into(),
                    Value::List(cause_event_ids.iter().map(|s| s.as_str().into()).collect()),
                );
            }
        }
        if let Some(nar) = narrative {
            let input_op_id = format!("{operation_id}:result");
            nar.submit_narrative_input(&input_op_id, INPUT_RECORD_TASK_RESULT, payload.clone())?;
            narrative_inputs.push(RecordedNarrativeInput {
                operation_id: input_op_id,
                input_type: INPUT_RECORD_TASK_RESULT.into(),
                payload,
            });
        }
        Ok(Value::map([
            ("request_id", request_id.into()),
            ("operation_id", operation_id.into()),
            ("outcome", e.code.as_str().into()),
            ("status", "failed".into()),
            ("message", e.message.as_str().into()),
        ]))
    }

    /// Whether a page read from `after` continues from it (NEXUS §10: the provider cursor contract): `next_cursor` is
    /// not before `after`, and the events are in sequence order, each after `after` and none beyond `next_cursor`.
    /// Sequences may skip (a filtered stream passes events the observer may not read, I-16). A page that does not
    /// continue is `HISTORY_GAP`, with what was wrong in the details.
    fn page_continues(after: Cursor, page: &crate::provider::TypedPage) -> Result<()> {
        let gap = |what: String| {
            Err(NexusError::new(
                ErrorCode::HistoryGap,
                format!("the page read from cursor {after} does not continue from it: {what}"),
            )
            .with_details(Value::map([
                ("after", (after as i64).into()),
                ("next_cursor", (page.next_cursor as i64).into()),
            ])))
        };
        if page.next_cursor < after {
            return gap(format!(
                "its next cursor {} is before the cursor",
                page.next_cursor
            ));
        }
        let mut last = after;
        for e in &page.events {
            if e.sequence <= last {
                return gap(format!(
                    "event {} has sequence {}, not after {last}",
                    e.event_id, e.sequence
                ));
            }
            if e.sequence > page.next_cursor {
                return gap(format!(
                    "event {} has sequence {}, beyond the page's next cursor {}",
                    e.event_id, e.sequence, page.next_cursor
                ));
            }
            last = e.sequence;
        }
        Ok(())
    }

    /// Ends the in-flight tracking of the intents whose cancel made them terminal: the world withdrew them, or had
    /// completed them already (the `cancelled` list of [`cancel_submitted`](Self::cancel_submitted)). An intent the
    /// world withdrew ([`WITHDRAW_REASON`]) was never part of a committed tick: the agency, aborted (I-08), is told
    /// nothing more of it, and owes nothing for it; the world forgot it, so the agency offering it again under the same
    /// id is a new operation (SYS-08, GEN-05). One the world keeps (it does not cancel, or the cancel failed) stays in
    /// flight and is owed: the world commits it at a later advance, and that committed outcome is delivered at the B4
    /// that follows, where the operation leaves the in-flight set (NEXUS §20: "Preserve mandatory receipts and
    /// committed outcomes").
    fn close_in_flight(&mut self, cancelled: &[Value]) {
        for c in cancelled {
            let cancel = c.get("cancel").and_then(Value::as_str);
            if let Some(op) = c.get("operation_id").and_then(Value::as_str) {
                if matches!(cancel, Some("cancelled" | "final")) {
                    self.coordinator.complete_in_flight(op);
                    self.pending_outcomes.retain(|p| p != op);
                } else {
                    self.pending_outcomes.owe(op.to_string());
                }
            }
        }
    }

    /// The error of a tick that did not commit, with what became of the intents submitted before the failure under
    /// `cancelled`, beside the provider's own details (NEXUS §20).
    fn tick_failed(e: NexusError, cancelled: Vec<Value>) -> NexusError {
        let mut details = match e.details {
            Value::Map(m) => m,
            Value::Null => BTreeMap::new().into(),
            native => BTreeMap::from([("native".into(), native)]).into(),
        };
        details.insert("cancelled".into(), Value::List(cancelled));
        NexusError {
            details: Value::Map(details),
            ..e
        }
    }

    /// Drives one coordinated tick through barriers B0–B7 (NEXUS §11, I-07 to I-10).
    ///
    /// A scope the coordinator holds suspended (NEXUS §20; I-23) takes no part: the agency whose scope is suspended is
    /// asked nothing at B2, B3 or B4 and the cursor waits for it; the narrative whose scope is suspended is told
    /// nothing at B4 and routes nothing at B6, but its epoch is still asked at B5, and the first epoch without a gap
    /// resumes it. A suspended narrative's failing epoch does not fail the step: the scope stays suspended and the
    /// others complete their tick. Every submit is subject to the coordinator's in-flight limit (I-20): an agency's
    /// intent beyond it is not sent, and its defined outcome is a receipt rejected with `WorkLimitReached`, given to
    /// the agency with the tick's receipts; a narrative request beyond it is held over for the next permitted
    /// boundary, as a deferred one is.
    ///
    /// - B0: authorize target tick and open a prepared transaction.
    /// - B1: world pre-decision boundary.
    /// - B2: collect decisions from `agency` (if present) against an immutable read-only world view. A failure
    ///   here, like one at B3 before the world commits, records the transaction aborted and aborts the agency.
    /// - B3: refuse each collected intent that is not the agency's to submit (an actor another part decides for, or an
    ///   action for an actor whose execution authority was handed to an executor not the agency's): its receipt is
    ///   `rejected` with `NOT_AUTHORISED`, the world is not asked, and the agency is told with the tick's receipts
    ///   (NX-01.T2; AUTH-001, AUTH-005, AUTH-006). Submit the others and advance the world; if a submit or the advance fails, or the advance
    ///   stops short of the target (a world under its budget answers the frontier it reached: `WorkLimitReached`,
    ///   with the target and the frontier's tick in the details), the world is asked to cancel the intents it
    ///   accepted, provisional agency decisions are aborted (I-08) and the error is returned with what the cancels
    ///   came to; otherwise record the transaction committed, commit them
    ///   (I-07) and apply the receipts; an intent the world only queued is owed its final receipt. An error from
    ///   then on (the commit, B4, B5, B6) returns with the record committed and the agency not aborted: the
    ///   world's tick stands. A commit the agency fails is owed: it is retried first at the next step (which fails,
    ///   beginning nothing, while the retry fails), and the tick's receipts are owed to the agency and applied once,
    ///   after it, at the next B4 (NX-03.T4).
    /// - B4: read committed world events since the last cursor and deliver them to `agency`; deliver the final
    ///   receipt of each intent the world has finished since; return the outcomes of finished narrative requests.
    /// - B5: run `narrative` epoch (if present) against the committed world frontier (I-10: does not advance world time).
    ///   An epoch that reports a gap in the world's event stream suspends the narrative's scope (I-15); the narrative is
    ///   still asked at each B5, and the first epoch without a gap resumes it (NEXUS §10: recover and resynchronize).
    /// - B6: collect outgoing narrative requests. Skipped while the narrative's scope is suspended. A request still
    ///   outstanding at the world is not sent again (I-12).
    /// - B7: publish tick report.
    pub fn step_tick<W>(
        &mut self,
        world: &mut W,
        agency: Option<&mut dyn DecisionCollector>,
        narrative: Option<&mut dyn NarrativeRunner>,
        observer: &Observer,
        target_tick: Tick,
        budget: usize,
    ) -> Result<TickReport>
    where
        W: Provider + Advance,
    {
        self.step_tick_inner(
            None,
            world,
            agency,
            narrative,
            observer,
            target_tick,
            budget,
            &mut StepTrace::default(),
        )
    }

    /// Drives one coordinated tick on behalf of `caller` (NEXUS §11).
    /// When a clock owner is registered on [`Coordinator::register_clock`], only that owner is accepted; any other
    /// caller is refused with [`ErrorCode::NotAuthorised`].
    pub fn step_tick_as<W>(
        &mut self,
        caller: &str,
        world: &mut W,
        agency: Option<&mut dyn DecisionCollector>,
        narrative: Option<&mut dyn NarrativeRunner>,
        observer: &Observer,
        target_tick: Tick,
        budget: usize,
    ) -> Result<TickReport>
    where
        W: Provider + Advance,
    {
        self.step_tick_inner(
            Some(caller),
            world,
            agency,
            narrative,
            observer,
            target_tick,
            budget,
            &mut StepTrace::default(),
        )
    }

    /// Advances the composition to `target_tick` one world tick at a time, so that a host stepping by any interval gets
    /// the run it would get calling [`step_tick`](Self::step_tick) once per tick (NX-02.T3: "Different host frame rates
    /// and equivalent input schedules produce equivalent authoritative results. The scheduler does not permit a
    /// component to read beyond its authorized frontier.").
    ///
    /// Each step is a [`step_tick`](Self::step_tick) (in `caller`'s name when given, as
    /// [`step_tick_as`](Self::step_tick_as)) with the same budget, to the next world tick after where the coordinator
    /// and the world stand (a world with a tick unit is stepped on its own ticks). The world is never asked to cross
    /// several of its ticks in one advance: that sparse advancement is equivalent only for a world that says so, and
    /// no world here says so (NX-02 correction: "Apply sparse advancement only when equivalence is established"). A
    /// part not due at a tick takes no part in it, as in `step_tick`. Returns each step's report, in order. An error
    /// ends it: the steps before it stand, and the coordinator's tick says where. A target that is not after the
    /// coordinator's tick is put to `step_tick`, which refuses it.
    #[allow(clippy::too_many_arguments)]
    pub fn advance_to<W>(
        &mut self,
        caller: Option<&str>,
        world: &mut W,
        mut agency: Option<&mut dyn DecisionCollector>,
        mut narrative: Option<&mut dyn NarrativeRunner>,
        observer: &Observer,
        target_tick: Tick,
        budget: usize,
    ) -> Result<Vec<TickReport>>
    where
        W: Provider + Advance,
    {
        if target_tick <= self.coordinator.tick() {
            return self
                .step_tick_inner(
                    caller,
                    world,
                    agency,
                    narrative,
                    observer,
                    target_tick,
                    budget,
                    &mut StepTrace::default(),
                )
                .map(|r| vec![r]);
        }
        let unit = self.world_tick_unit.max(1) as i64;
        let mut reports = Vec::new();
        while self.coordinator.tick() < target_tick {
            // Where the run stands: the coordinator's tick, or the world's when the composition joined it later.
            let world_at = world
                .get_frontier(journal::WORLD)?
                .tick
                .saturating_mul(unit);
            let from = self.coordinator.tick().max(world_at);
            // The next world tick after `from`, on the world's own grid; never past the target.
            let next_world_tick = (from + 1) + (unit - (from + 1).rem_euclid(unit)) % unit;
            let next = if from >= target_tick {
                target_tick
            } else {
                next_world_tick.min(target_tick)
            };
            let ag: Option<&mut dyn DecisionCollector> = match agency {
                Some(ref mut a) => Some(&mut **a),
                None => None,
            };
            let nar: Option<&mut dyn NarrativeRunner> = match narrative {
                Some(ref mut n) => Some(&mut **n),
                None => None,
            };
            reports.push(self.step_tick_inner(
                caller,
                world,
                ag,
                nar,
                observer,
                next,
                budget,
                &mut StepTrace::default(),
            )?);
        }
        Ok(reports)
    }

    /// The canonical hash of the coordinator's component as [`checkpoint`](Self::checkpoint) writes it.
    fn coordinator_hash(&self) -> String {
        self.checkpoint()
            .get("state_hash")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }

    /// What decides which part takes part in a step, as it stands (NEXUS §19: "scheduling order"): the clock's
    /// owner, the intervals, the wakes owed, the scopes suspended, the coordinator's limits, the authority map with the
    /// families each operation type writes and the actors' identities (what B3 fences by), and the journals'
    /// retention, and the deployment profile (NX-R01.T2). All of it is the host's to set between steps. The
    /// record-driven replay ([`replay_with`](Self::replay_with)) sets it again from the record; a host replaying its
    /// own record gives it again itself, and the replay compares it with the record's ([`Replay::step`]).
    pub fn scheduling(&self) -> Value {
        let count = |n: usize| Value::from(n.min(i64::MAX as usize) as i64);
        Value::map([
            ("profile", self.profile.to_value()),
            (
                "clock_owner",
                self.coordinator
                    .clock_owner()
                    .map(Value::from)
                    .unwrap_or(Value::Null),
            ),
            ("schedules", self.schedules_value()),
            ("wakes", self.wakes_value()),
            (
                "suspended_scopes",
                Value::List(
                    self.coordinator
                        .suspended_scopes()
                        .map(Value::from)
                        .collect(),
                ),
            ),
            (
                "limits",
                {
                    let mut lm = BTreeMap::from([
                        (
                            "max_in_flight".into(),
                            count(self.coordinator.limits.max_in_flight),
                        ),
                        (
                            "max_queue_depth".into(),
                            count(self.coordinator.limits.max_queue_depth),
                        ),
                    ]);
                    if let Some(cap) = self.max_deferred_intents {
                        lm.insert("max_deferred_intents".into(), count(cap));
                    }
                    Value::Map(lm.into())
                },
            ),
            ("ownership", self.ownership.to_value()),
            (
                "journal_retention",
                count(self.coordinator_journal.retention()),
            ),
            (
                "decision_observer",
                self.decision_observer
                    .as_ref()
                    .map(Observer::to_value)
                    .unwrap_or(Value::Null),
            ),
            (
                "agency_executors",
                Value::List(
                    self.agency_executors
                        .iter()
                        .map(|s| s.as_str().into())
                        .collect(),
                ),
            ),
            ("operation_scopes", self.operation_scopes_value()),
            ("identities", self.identities_value()),
            ("partition_revocations", self.partition_revocations_value()),
        ])
    }

    /// Pending world execution-partition revocations queued before the next tick commits (I-14, NEXUS §18, §19).
    fn partition_revocations_value(&self) -> Value {
        Value::List(
            self.partition_revocations
                .iter()
                .map(|(actor, operation)| {
                    Value::map([
                        ("actor", actor.as_str().into()),
                        ("operation", operation.as_str().into()),
                    ])
                })
                .collect(),
        )
    }

    /// Reads what [`partition_revocations_value`](Self::partition_revocations_value) wrote.
    fn partition_revocations_from(v: &Value) -> Result<BTreeSet<(String, String)>> {
        let mut revocations = BTreeSet::new();
        let list = v.as_list().ok_or_else(|| {
            NexusError::new(
                ErrorCode::InvalidSchema,
                "partition_revocations must be a list",
            )
        })?;
        for entry in list {
            let actor = req_str(entry, "actor")?;
            let operation = req_str(entry, "operation")?;
            if actor.is_empty() || operation.is_empty() {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    "partition_revocations entry requires non-empty actor and operation",
                ));
            }
            revocations.insert((actor, operation));
        }
        Ok(revocations)
    }

    /// The state families each operation type writes, by operation type.
    fn operation_scopes_value(&self) -> Value {
        Value::Map(
            self.operation_scopes
                .iter()
                .map(|(op, scopes)| {
                    (
                        op.into(),
                        Value::List(scopes.iter().map(|s| s.as_str().into()).collect()),
                    )
                })
                .collect(),
        )
    }

    /// The actors' identities: world entity -> actor.
    fn identities_value(&self) -> Value {
        Value::Map(
            self.identities
                .iter()
                .map(|(entity, actor)| (entity.into(), actor.as_str().into()))
                .collect(),
        )
    }

    /// Reads what [`operation_scopes_value`](Self::operation_scopes_value) wrote.
    fn operation_scopes_from(v: &Value) -> Result<BTreeMap<String, Vec<String>>> {
        let invalid =
            |m: &str| NexusError::new(ErrorCode::InvalidSchema, format!("operation_scopes: {m}"));
        let mut operation_scopes = BTreeMap::new();
        for (op, scopes) in v
            .as_map()
            .ok_or_else(|| invalid("an object by operation type"))?
        {
            let list = scopes
                .as_list()
                .ok_or_else(|| invalid("an operation's scopes are a list"))?;
            operation_scopes.insert(
                op.to_string(),
                list.iter()
                    .map(|s| {
                        s.as_str()
                            .map(str::to_string)
                            .ok_or_else(|| invalid("a scope is text"))
                    })
                    .collect::<Result<Vec<_>>>()?,
            );
        }
        Ok(operation_scopes)
    }

    /// Reads what [`identities_value`](Self::identities_value) wrote (NEXUS §13, §18, AUTH-005, NX-03.T3).
    /// Rejects non-object values, non-string or empty entity/actor names (`InvalidSchema`), and two world entities
    /// mapped to the same actor id (`DuplicateConflict`), matching [`register_identity`](Self::register_identity).
    fn identities_from(v: &Value) -> Result<BTreeMap<String, String>> {
        let invalid =
            |m: &str| NexusError::new(ErrorCode::InvalidSchema, format!("identities: {m}"));
        let mut identities = BTreeMap::new();
        let mut seen_actors: BTreeMap<String, String> = BTreeMap::new();
        for (entity, actor) in v
            .as_map()
            .ok_or_else(|| invalid("an object by world entity"))?
        {
            if entity.is_empty() {
                return Err(invalid("a world entity name must not be empty"));
            }
            let actor = actor
                .as_str()
                .ok_or_else(|| invalid("an identity's actor is text"))?;
            if actor.is_empty() {
                return Err(invalid("an identity's actor must not be empty"));
            }
            if let Some(other_entity) = seen_actors.insert(actor.to_string(), entity.to_string()) {
                return Err(NexusError::new(
                    ErrorCode::DuplicateConflict,
                    format!("identities: actor {actor} is mapped to both world entity {other_entity} and {entity}"),
                ));
            }
            identities.insert(entity.to_string(), actor.to_string());
        }
        Ok(identities)
    }

    /// The parts' intervals, by part name.
    fn schedules_value(&self) -> Value {
        let mut schedules = BTreeMap::new();
        for (part, schedule) in [
            (ScheduledPart::Agency, &self.agency_schedule),
            (ScheduledPart::Narrative, &self.narrative_schedule),
        ] {
            if let Some(s) = schedule {
                schedules.insert(part.as_str().into(), s.to_value());
            }
        }
        Value::Map(schedules.into())
    }

    /// The wakes owed, by part name, each with its reasons in the order asked.
    fn wakes_value(&self) -> Value {
        Value::Map(
            self.pending_wakes
                .iter()
                .map(|(part, reasons)| {
                    (
                        part.as_str().into(),
                        Value::List(reasons.iter().map(|r| r.as_str().into()).collect()),
                    )
                })
                .collect(),
        )
    }

    /// Reads what [`schedules_value`](Self::schedules_value) wrote: the agency's and the narrative's interval.
    fn schedules_from(v: &Value) -> Result<(Option<PartSchedule>, Option<PartSchedule>)> {
        let schedule = |part: ScheduledPart| {
            v.get(part.as_str())
                .map(PartSchedule::from_value)
                .transpose()
        };
        Ok((
            schedule(ScheduledPart::Agency)?,
            schedule(ScheduledPart::Narrative)?,
        ))
    }

    /// Reads what [`wakes_value`](Self::wakes_value) wrote.
    fn wakes_from(v: &Value) -> Result<BTreeMap<ScheduledPart, Vec<String>>> {
        let invalid = |m: &str| NexusError::new(ErrorCode::InvalidSchema, format!("wakes: {m}"));
        let mut pending_wakes = BTreeMap::new();
        for part in v
            .as_map()
            .ok_or_else(|| invalid("an object by part"))?
            .keys()
        {
            let scheduled = ScheduledPart::parse(part)
                .ok_or_else(|| invalid("a wake is the agency's or the narrative's"))?;
            pending_wakes.insert(scheduled, str_list(v, part)?);
        }
        Ok(pending_wakes)
    }

    /// The first difference between the scheduling a recorded step holds and this composition's (a host's replay, NEXUS
    /// 19: "Report the first divergent component, frontier, event, and input"), as a divergence of component
    /// `scheduling` at `entry`, its input named by the field and, for a field kept by part, actor or operation, by
    /// that key (`wakes agency`, `schedules narrative`, `identities entity:1`): expected the record's value, actual
    /// this composition's, each canonical JSON (`null` where one has none). Only the fields the record holds are
    /// compared (a record made before a field was kept says nothing of it); the observer the agency declares is the
    /// agency's, not the host's, and is not compared.
    fn scheduling_divergence<W>(
        &self,
        recorded: &Value,
        tick: Tick,
        entry: usize,
        world: &W,
    ) -> Result<Option<Divergence>>
    where
        W: Provider + ?Sized,
    {
        let actual = self.scheduling();
        let Some(expected) = recorded.as_map() else {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                "a recorded step's scheduling is an object",
            ));
        };
        for (field, want) in expected
            .iter()
            .filter(|(k, _)| k.as_str() != AGENCY_OBSERVER)
        {
            let have = actual.get(field).cloned().unwrap_or(Value::Null);
            if *want == have {
                continue;
            }
            let (input, want, have) = match (want.as_map(), have.as_map()) {
                (Some(w), Some(h)) => {
                    let keys: BTreeSet<&str> = w.keys().chain(h.keys()).map(|k| k.as_str()).collect();
                    let key = keys
                        .into_iter()
                        .find(|k| w.get(*k) != h.get(*k))
                        .expect("two maps that differ differ at a key");
                    (
                        format!("{field} {key}"),
                        w.get(key).cloned().unwrap_or(Value::Null),
                        h.get(key).cloned().unwrap_or(Value::Null),
                    )
                }
                _ => (field.to_string(), want.clone(), have),
            };
            let report = DivergenceReport {
                tick,
                component: "scheduling".into(),
                expected: json::encode(&want),
                actual: json::encode(&have),
                first_differing_event: None,
                first_differing_receipt: None,
            };
            return Ok(Some(Divergence {
                report,
                entry: Some(entry),
                expected_frontier: None,
                actual_frontier: Some(world.get_frontier(journal::WORLD)?),
                input: Some(input),
            }));
        }
        Ok(None)
    }

    /// Sets what [`scheduling`](Self::scheduling) wrote (the record-driven replay, NEXUS §19).
    fn apply_scheduling(&mut self, v: &Value) -> Result<()> {
        let invalid = |m: &str| {
            NexusError::new(
                ErrorCode::InvalidSchema,
                format!("a recorded step's scheduling: {m}"),
            )
        };
        let clock_owner = match v.get("clock_owner") {
            None | Some(Value::Null) => None,
            Some(o) => Some(
                o.as_str()
                    .ok_or_else(|| invalid("clock_owner is text or null"))?
                    .to_string(),
            ),
        };
        let (agency_schedule, narrative_schedule) = Self::schedules_from(req(v, "schedules")?)?;
        let pending_wakes = Self::wakes_from(req(v, "wakes")?)?;
        let suspended: BTreeSet<String> = str_list(v, "suspended_scopes")?.into_iter().collect();
        let limits = req(v, "limits")?;
        let count = |key: &str| {
            usize::try_from(req_int(limits, key)?).map_err(|_| invalid("a limit is not negative"))
        };
        let (max_in_flight, max_queue_depth) = (count("max_in_flight")?, count("max_queue_depth")?);
        let max_deferred_intents = match limits.get("max_deferred_intents") {
            None | Some(Value::Null) => None,
            Some(_) => Some(count("max_deferred_intents")?),
        };
        let ownership = OwnershipMap::from_value(req(v, "ownership")?)?;
        let retention = usize::try_from(req_int(v, "journal_retention")?)
            .map_err(|_| invalid("journal_retention is positive"))?;
        // A record made before the decision observer was kept has none: the agency's own id, no policy.
        let decision_observer = match v.get("decision_observer") {
            None | Some(Value::Null) => None,
            Some(o) => Some(Observer::from_value(o)?),
        };
        // A record made before the operations and the identities were kept has none.
        let operation_scopes = match v.get("operation_scopes") {
            None | Some(Value::Null) => BTreeMap::new(),
            Some(o) => Self::operation_scopes_from(o)?,
        };
        let identities = match v.get("identities") {
            None | Some(Value::Null) => BTreeMap::new(),
            Some(i) => Self::identities_from(i)?,
        };
        // A record made before agency_executors were kept in scheduling keeps what restore set.
        let agency_executors: Option<BTreeSet<String>> = match v.get("agency_executors") {
            None | Some(Value::Null) => None,
            Some(_) => Some(str_list(v, "agency_executors")?.into_iter().collect()),
        };
        // A record made before pending partition revocations were kept in scheduling has none.
        let recorded_revocations = match v.get("partition_revocations") {
            None | Some(Value::Null) => BTreeSet::new(),
            Some(pr) => Self::partition_revocations_from(pr)?,
        };
        // The deployment profile (NX-R01.T2). A record made before it was kept has none: the default, as it was.
        let profile = match v.get("profile") {
            None | Some(Value::Null) => Profile::default(),
            Some(p) => Profile::from_value(p)?,
        };
        profile.kind.check_supported()?;
        // Validate cross-name authority agreement, observer scope, and journal retention before mutating `self`
        // (AUTH-005, I-05, I-06, NX-03.T3).
        Self::check_names_agree(&ownership, &identities)?;
        if let Some(o) = &decision_observer {
            if o.unrestricted {
                return Err(NexusError::new(
                    ErrorCode::NotAuthorised,
                    "a decision module reads through a scoped observer: the coordinator does not pass it an unrestricted one (NEXUS 8, I-06)",
                ));
            }
        }
        self.set_journal_retention(retention)?;
        self.coordinator.set_clock_owner(clock_owner);
        self.agency_schedule = agency_schedule;
        self.narrative_schedule = narrative_schedule;
        self.pending_wakes = pending_wakes;
        let now: Vec<String> = self
            .coordinator
            .suspended_scopes()
            .map(str::to_string)
            .collect();
        for scope in now.iter().filter(|s| !suspended.contains(*s)) {
            self.coordinator.resume_scope(scope);
        }
        for scope in &suspended {
            self.coordinator.suspend_scope(scope);
        }
        self.coordinator.limits.max_in_flight = max_in_flight;
        self.coordinator.limits.max_queue_depth = max_queue_depth;
        self.max_deferred_intents = max_deferred_intents;
        if let Some(agency_executors) = agency_executors {
            self.agency_executors = agency_executors;
        }
        self.ownership = ownership;
        self.operation_scopes = operation_scopes;
        self.set_identities(identities);
        self.prune_released_partitions();
        // A release followed by a re-assignment before the tick leaves a grant in `ownership` while still requiring
        // revocation of the prior world epoch (NEXUS §19, I-14, I-18): clear any cached partition for each recorded
        // revocation so B3 revokes the old epoch and B6 registers the new epoch identically to the live run.
        for key in recorded_revocations {
            self.execution_partitions.remove(&key);
            self.partition_revocations.insert(key);
        }
        match decision_observer {
            Some(o) => self.set_decision_observer(o)?,
            None => self.decision_observer = None,
        }
        self.profile = profile;
        self.content_hash = Self::hashed_content(&self.ownership, &self.profile);
        Ok(())
    }

    /// Begins the record of a run from here (NEXUS §19; [`RunRecord`]): who takes part (the world's descriptor and the
    /// coordinator's own), the content version of each (`content_versions`, as the host pins them, NEXUS §15, and the
    /// coordinator's own content hash under the session id), the random state the host's parts start from (null where
    /// none draws), and where the run starts: the coordinator's checkpoint and the world's frontier and state hash. A
    /// record may begin at any tick. Its entries are written by the recorded calls:
    /// [`step_tick_recorded`](Self::step_tick_recorded), [`submit_recorded`](Self::submit_recorded),
    /// [`hand_off_recorded`](Self::hand_off_recorded) and [`present_recorded`](Self::present_recorded).
    pub fn begin_run<W>(
        &self,
        world: &W,
        content_versions: BTreeMap<String, String>,
        random_state: Value,
    ) -> Result<RunRecord>
    where
        W: Provider + Checkpoint + ?Sized,
    {
        self.begin_run_with(world, None, content_versions, random_state)
    }

    /// [`begin_run`](Self::begin_run), with the agency's decision state where the record begins
    /// ([`DecisionCollector::state_hash`], kept in [`RunStart::agency_hash`]): a record begun at a coordinated
    /// checkpoint of a running session (NEXUS 18), which a replay runs the real agency again from
    /// ([`replay_with`](Self::replay_with)).
    pub fn begin_run_with<W>(
        &self,
        world: &W,
        agency: Option<&dyn DecisionCollector>,
        content_versions: BTreeMap<String, String>,
        random_state: Value,
    ) -> Result<RunRecord>
    where
        W: Provider + Checkpoint + ?Sized,
    {
        let world_descriptor = world.describe();
        let own = self.describe();
        let mut recording = Recording::new(self.coordinator.session_id.clone());
        recording.content_versions = content_versions;
        recording.content_versions.insert(
            self.coordinator.session_id.clone(),
            self.content_hash.clone(),
        );
        Ok(RunRecord {
            recording,
            components: BTreeMap::from([
                (world_descriptor.instance_id.clone(), world_descriptor),
                (own.instance_id.clone(), own),
            ]),
            random_state,
            start: RunStart {
                coordinator: self.checkpoint(),
                world_frontier: world.get_frontier(journal::WORLD)?,
                world_hash: world.state_hash(),
                agency_hash: agency.and_then(|a| a.state_hash()),
            },
            entries: Vec::new(),
            narrative_answers: Vec::new(),
            external_answers: Vec::new(),
        })
    }

    /// [`submit_as`](Self::submit_as), with the host's intent and what came of it, a refusal included, added to
    /// `record` as an accepted input (NEXUS §19), with the world's state hash after it.
    pub fn submit_recorded<W>(
        &self,
        issuer: &str,
        state_family: &str,
        partition: Option<&str>,
        world: &mut W,
        intent: &Intent,
        record: &mut RunRecord,
    ) -> Result<Receipt>
    where
        W: Provider + Checkpoint + ?Sized,
    {
        let r = self.submit_as(issuer, state_family, partition, world, intent);
        let mut args = BTreeMap::from([
            ("issuer".into(), Value::from(issuer)),
            ("state_family".into(), state_family.into()),
            ("intent".into(), intent.to_value()),
        ]);
        if let Some(p) = partition {
            args.insert("partition".into(), p.into());
        }
        record.entries.push(RunEntry::Input(RecordedInput {
            call: input::SUBMIT.into(),
            args: Value::Map(args.into()),
            result: result_value(&r, Receipt::to_value),
            world_hash: Some(world.state_hash()),
            component_hashes: BTreeMap::new(),
        }));
        r
    }

    /// [`hand_off`](Self::hand_off), with the request and the answer (the executors', or the composition's refusal)
    /// added to `record` (NEXUS §19). A replay gives that answer back for the executors, who are not asked again.
    pub fn hand_off_recorded(
        &mut self,
        executors: &mut dyn ActivityHandoff,
        req: HandoffRequest,
        record: &mut RunRecord,
    ) -> Result<Receipt> {
        let args = req.to_value();
        let r = self.hand_off(executors, req);
        record.entries.push(RunEntry::Input(RecordedInput {
            call: input::HAND_OFF.into(),
            args,
            result: result_value(&r, Receipt::to_value),
            world_hash: None,
            component_hashes: BTreeMap::new(),
        }));
        r
    }

    /// [`record_presentation`](Self::record_presentation), with what was shown and the event committed (or the
    /// refusal) added to `record` (NEXUS §19).
    pub fn present_recorded(
        &mut self,
        issuer: &str,
        shown: Presentation,
        record: &mut RunRecord,
    ) -> Result<Event> {
        let args = Value::map([("issuer", issuer.into()), ("shown", shown.to_value())]);
        let r = self.record_presentation(issuer, shown);
        record.entries.push(RunEntry::Input(RecordedInput {
            call: input::PRESENTATION.into(),
            args,
            result: result_value(&r, Event::to_value),
            world_hash: None,
            component_hashes: BTreeMap::new(),
        }));
        r
    }

    /// Drives one tick as [`step_tick_as`](Self::step_tick_as) does in `caller`'s name (or as
    /// [`step_tick`](Self::step_tick) does with none), and adds it to `record` whether it commits or fails (NEXUS §19):
    /// the caller, the target, the work budget and the observer; the scheduling as it stood
    /// ([`RecordedStep::scheduling`]); every call the agency and the narrative received, with its answer (each is
    /// wrapped in a [`RecordedCollector`] or a [`RecordedNarrative`] for the step); how the step ended, with a
    /// [`TickRecord`] for a tick that committed (or, for a step that failed after the world committed at B3, the
    /// committed world frontier beside the failure); and the canonical hashes of the world and the coordinator after
    /// it, with their composite.
    #[allow(clippy::too_many_arguments)]
    pub fn step_tick_recorded<W>(
        &mut self,
        caller: Option<&str>,
        world: &mut W,
        agency: Option<&mut dyn DecisionCollector>,
        narrative: Option<&mut dyn NarrativeRunner>,
        observer: &Observer,
        target_tick: Tick,
        budget: usize,
        record: &mut RunRecord,
    ) -> Result<TickReport>
    where
        W: Provider + Advance + Checkpoint,
    {
        let mut scheduling = self.scheduling();
        // The observer the agency declares is kept with the step, so that a replay whose agency answers from the record
        // declares the same one (and reads, and is shown, what the run's agency was).
        if let (Some(declared), Value::Map(m)) = (
            agency.as_deref().and_then(|a| a.observer()),
            &mut scheduling,
        ) {
            m.insert(AGENCY_OBSERVER.into(), declared.to_value());
        }
        let (with_agency, with_narrative) = (agency.is_some(), narrative.is_some());
        let mut agency = agency.map(RecordedCollector::new);
        let mut narrative = narrative.map(RecordedNarrative::new);
        let mut trace = StepTrace::recording();
        let result = {
            let ag: Option<&mut dyn DecisionCollector> =
                agency.as_mut().map(|a| a as &mut dyn DecisionCollector);
            let nar: Option<&mut dyn NarrativeRunner> =
                narrative.as_mut().map(|n| n as &mut dyn NarrativeRunner);
            self.step_tick_inner(
                caller,
                world,
                ag,
                nar,
                observer,
                target_tick,
                budget,
                &mut trace,
            )
        };
        let agency_hash = agency.as_ref().and_then(|a| a.state_hash());
        if let Some(a) = agency {
            record.recording.decisions.extend(a.into_decisions());
        }
        if let Some(n) = narrative {
            record.narrative_answers.extend(n.into_answers());
        }
        let mut component_hashes = BTreeMap::from([
            ("world".to_string(), world.state_hash()),
            ("coordinator".to_string(), self.coordinator_hash()),
        ]);
        if let Some(h) = agency_hash {
            component_hashes.insert("agency".into(), h);
        }
        let outcome = match &result {
            Ok(report) => {
                record.recording.ticks.push(TickRecord {
                    target_tick,
                    budget,
                    observer: observer.clone(),
                    submitted_intents: trace
                        .collected
                        .iter()
                        .flatten()
                        .map(RecordedIntent::from_intent)
                        .collect(),
                    submitted_receipts: report.submitted_receipts.clone(),
                    delivered_event_ids: report
                        .world_events
                        .iter()
                        .map(|e| e.event_id.clone())
                        .collect(),
                    final_receipts: report.final_receipts.clone(),
                    routed_requests: report.routed_requests.clone(),
                    narrative_inputs: trace.narrative_inputs.clone(),
                    world_frontier: report.world_frontier.clone(),
                    component_hashes: component_hashes.clone(),
                });
                StepOutcome::Committed {
                    tick: record.recording.ticks.len() - 1,
                    agency_ran: trace.agency_ran,
                    narrative_ran: trace.narrative_ran,
                    narrative_epoch: report.narrative_epoch.clone(),
                    narrative_requests: report.narrative_requests.clone(),
                    history_gap: report.history_gap.clone(),
                }
            }
            Err(e) => StepOutcome::Failed {
                code: e.code,
                message: e.message.clone(),
                world_frontier: trace.world_frontier.clone(),
            },
        };
        record.entries.push(RunEntry::Step(RecordedStep {
            caller: caller.map(str::to_string),
            target_tick,
            budget,
            observer: observer.clone(),
            with_agency,
            with_narrative,
            scheduling,
            outcome,
            composite_hash: composite_hash(&component_hashes),
            component_hashes,
        }));
        result
    }

    /// Replays a [`RunRecord`] with live dispatch disabled (NEXUS §19, I-18, I-19): into `world`, a branch of the world
    /// as it was where the record began (`branch.clone`, or a restored checkpoint), with a fresh composition of
    /// `slots` restored from the record's coordinator checkpoint. The agency's answers are the record's
    /// ([`ReplayCollector`]), the executors' too, and the narrative's ([`ReplayNarrative`]) unless `narrative` is a
    /// branch of the narrative to run again. [`replay_with`](Self::replay_with) runs the agency again instead.
    pub fn replay<W>(
        record: &RunRecord,
        slots: &Slots,
        world: &mut W,
        narrative: Option<&mut dyn NarrativeRunner>,
        content_versions: &BTreeMap<String, String>,
        random_state: &Value,
    ) -> Result<std::result::Result<Vec<TickReport>, Divergence>>
    where
        W: Provider + Advance + Checkpoint,
    {
        Self::replay_with(
            record,
            slots,
            world,
            ReplayParts {
                agency: None,
                narrative,
                answers: None,
            },
            content_versions,
            random_state,
        )
    }

    /// Replays a [`RunRecord`] with live dispatch disabled (NEXUS §19, I-18, I-19), running again the parts `parts`
    /// holds: into `world`, a branch of the world as it was where the record began, with a fresh composition of `slots`
    /// restored from the record's coordinator checkpoint (NEXUS 18: a record may begin at a coordinated checkpoint of a
    /// running session). The agency is `parts.agency`, a branch of the agency as it was where the record began, which
    /// decides again, its decision providers answered from the record through `parts.answers` (an
    /// [`ExternalAnswers`](crate::record::ExternalAnswers) replaying [`RunRecord::external_answers`]); with none, its
    /// answers are the record's ([`ReplayCollector`]). The narrative is `parts.narrative`, or the record's
    /// ([`ReplayNarrative`]). The executors' answers are the record's. Each host input is given again in order, and each
    /// step is taken in the recorded caller's name with the recorded target, budget, observer and scheduling.
    ///
    /// Refused before anything runs (`IncompatibleVersion`, NEXUS §6, §15; I-22): a world or a coordinator of another
    /// engine type or version than the record's, other components, and content versions other than the record's
    /// (`content_versions` as the host pins them now; the coordinator's own is the authority map `slots` give).
    ///
    /// Returns the reports of the steps that committed, or the first [`Divergence`]: at the start, the world's frontier
    /// and state hash, the agency's state hash (when the agency runs again and the record kept one), then the random
    /// state; a host input whose result, or the world's state after it, differs; at each step, a provider question the
    /// record does not answer, then in this order the intents the agency submitted, the world (state hash and, where
    /// the step committed or a failed step recorded a B3-committed frontier in format version 2, the frontier, with the
    /// first differing event; a failed step with no frontier — pre-B3 failure or migrated version 1 record — compares
    /// on failure and component hashes without treating an absent frontier as a divergence when the world hash
    /// matches), a call the record does not answer, how the step ended, which parts took part, the events delivered,
    /// the receipts, the narrative's epoch, requests and inputs, the routed requests, a gap, and the component hashes
    /// (the agency's among them when it runs again); and at the end, a recorded provider answer nobody asked for.
    pub fn replay_with<W>(
        record: &RunRecord,
        slots: &Slots,
        world: &mut W,
        mut parts: ReplayParts<'_>,
        content_versions: &BTreeMap<String, String>,
        random_state: &Value,
    ) -> Result<std::result::Result<Vec<TickReport>, Divergence>>
    where
        W: Provider + Advance + Checkpoint,
    {
        let session_id = record.recording.session_id.clone();
        let mut comp = Composition::new(&session_id, slots, &[&*world])?;
        // An input the host gave one of its own parts is the host's to give again: with no host here, such a record is
        // refused before anything runs. The host replays it on its own composition (`replay_begin`, `Replay::host_input`).
        let host_input = record
            .entries
            .iter()
            .enumerate()
            .find_map(|(n, e)| match e {
                RunEntry::Input(i) if !input::is_composition_input(&i.call) => {
                    Some((n, i.call.clone()))
                }
                _ => None,
            });
        if let Some((index, call)) = host_input {
            return Err(NexusError::new(
                ErrorCode::Unsupported,
                format!("entry {index} is the host's own input {call:?}: only the host gives it again, replaying on its own composition (Composition::replay_begin, Replay::host_input)"),
            ));
        }
        comp.check_record_components(record, &*world, content_versions)?;
        comp.restore(&record.start.coordinator)?;
        let mut replay = match comp.replay_begin(
            record,
            &*world,
            parts.agency.as_deref(),
            content_versions,
            random_state,
        )? {
            Ok(r) => r,
            Err(d) => return Ok(Err(d)),
        };
        // No host gives the scheduling again here: each step takes the record's.
        replay.scheduling_from_record = true;
        let mut reports = Vec::new();
        while let Some((_, entry)) = replay.peek() {
            match entry {
                RunEntry::Input(_) => {
                    if let Some(d) = replay.input(&mut comp, world)? {
                        return Ok(Err(d));
                    }
                }
                RunEntry::Step(_) => {
                    let ag: Option<&mut dyn DecisionCollector> = match parts.agency.as_mut() {
                        Some(a) => Some(&mut **a),
                        None => None,
                    };
                    let nar: Option<&mut dyn NarrativeRunner> = match parts.narrative.as_mut() {
                        Some(n) => Some(&mut **n),
                        None => None,
                    };
                    let step = replay.step(&mut comp, world, ag, nar, parts.answers)?;
                    if let Some(d) = step.divergence {
                        return Ok(Err(d));
                    }
                    if let Ok(report) = step.result {
                        reports.push(report);
                    }
                }
            }
        }
        match replay.finish(&comp, parts.answers)? {
            Some(d) => Ok(Err(d)),
            None => Ok(Ok(reports)),
        }
    }

    /// Refuses a record made with other components than `world` and this composition's coordinator, or of other engine
    /// types or versions, or with other content versions (`IncompatibleVersion`, NEXUS §6, §15; I-22).
    fn check_record_components<W>(
        &self,
        record: &RunRecord,
        world: &W,
        content_versions: &BTreeMap<String, String>,
    ) -> Result<()>
    where
        W: Provider + ?Sized,
    {
        let incompatible = |m: String| NexusError::new(ErrorCode::IncompatibleVersion, m);
        let present = [world.describe(), self.describe()];
        if record.components.len() != present.len() {
            return Err(incompatible(format!(
                "the record was made with the components {:?}",
                record.components.keys().collect::<Vec<_>>()
            )));
        }
        for d in &present {
            let Some(r) = record.components.get(&d.instance_id) else {
                return Err(incompatible(format!(
                    "{} took no part in the recorded run",
                    d.instance_id
                )));
            };
            if (r.engine_type.as_str(), r.engine_version.as_str())
                != (d.engine_type.as_str(), d.engine_version.as_str())
            {
                return Err(incompatible(format!(
                    "{} is {} {} here and was {} {} in the record",
                    d.instance_id, d.engine_type, d.engine_version, r.engine_type, r.engine_version
                )));
            }
        }
        let mut versions = content_versions.clone();
        versions.insert(
            self.coordinator.session_id.clone(),
            self.content_hash.clone(),
        );
        if versions != record.recording.content_versions {
            return Err(incompatible(format!(
                "the content versions are {versions:?}; the record's are {:?}",
                record.recording.content_versions
            )));
        }
        Ok(())
    }

    /// Adds to `record` an input the host gave one of its own parts between steps (NEXUS 19: "Record accepted inputs
    /// ... external outcomes"): an outcome it reports, a narrative input, a cohort change, an observation demand,
    /// post-tick work, anything but the composition's own inputs (`submit`, `hand_off`, `presentation`, which their own
    /// recorded calls add). `call` names it, `args` and `result` are as the host gives them, and the world's state hash
    /// and the agency's ([`DecisionCollector::state_hash`]) after it are kept with it, so that a replay in which the
    /// host gives it again ([`Replay::host_input`]) finds a changed input where it happened. Refused (`InvalidSchema`),
    /// with nothing added: an empty name or one of the composition's own.
    pub fn input_recorded<W>(
        &self,
        call: &str,
        args: Value,
        result: Value,
        world: &W,
        agency: Option<&dyn DecisionCollector>,
        record: &mut RunRecord,
    ) -> Result<()>
    where
        W: Provider + Checkpoint + ?Sized,
    {
        if call.is_empty() || input::is_composition_input(call) {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                format!("a host's own input has a name of its own: {call:?} is empty or one of the composition's inputs, which their own recorded calls add"),
            ));
        }
        let mut component_hashes = BTreeMap::new();
        if let Some(h) = agency.and_then(|a| a.state_hash()) {
            component_hashes.insert("agency".to_string(), h);
        }
        record.entries.push(RunEntry::Input(RecordedInput {
            call: call.into(),
            args,
            result,
            world_hash: Some(world.state_hash()),
            component_hashes,
        }));
        Ok(())
    }

    /// Begins replaying `record` on this composition, which a host restored where the record began (its coordinated
    /// checkpoint, NEXUS 18), with live dispatch disabled (NEXUS 19, I-18): the host drives the replay entry by entry
    /// on its own parts ([`Replay`]), so a host session's record, with the host's own inputs between steps, is
    /// replayed by the one replay NEXUS has ([`replay_with`](Self::replay_with) is this, on a composition of its own).
    /// The host gives its scheduling inputs again too (intervals, wakes, suspensions, hand-overs, identities), and each
    /// step compares them with the record's ([`Replay::step`]).
    ///
    /// Refused (`IncompatibleVersion`) as `replay_with` refuses: other components, engine types or versions, or content
    /// versions than the record's. Returns the [`Replay`], or the first [`Divergence`] where the run does not stand where
    /// the record began, in this order: the coordinator (its checkpoint's state hash), the world (frontier and state
    /// hash), the agency (its state hash, when `agency` is given and the record kept one), the random state.
    pub fn replay_begin<'r, W>(
        &self,
        record: &'r RunRecord,
        world: &W,
        agency: Option<&dyn DecisionCollector>,
        content_versions: &BTreeMap<String, String>,
        random_state: &Value,
    ) -> Result<std::result::Result<Replay<'r>, Divergence>>
    where
        W: Provider + Checkpoint + ?Sized,
    {
        self.check_record_components(record, world, content_versions)?;
        let start_tick = record.start.world_frontier.tick;
        let at_start = |component: &str,
                        expected: String,
                        actual: String,
                        actual_frontier: Option<Frontier>,
                        input: Option<String>| Divergence {
            report: DivergenceReport {
                tick: start_tick,
                component: component.into(),
                expected,
                actual,
                first_differing_event: None,
                first_differing_receipt: None,
            },
            entry: None,
            expected_frontier: if component == "world" {
                Some(record.start.world_frontier.clone())
            } else {
                None
            },
            actual_frontier,
            input,
        };
        let expected = record
            .start
            .coordinator
            .get("state_hash")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let actual = self.coordinator_hash();
        if actual != expected {
            return Ok(Err(at_start("coordinator", expected, actual, None, None)));
        }
        let frontier = world.get_frontier(journal::WORLD)?;
        let hash = world.state_hash();
        if frontier != record.start.world_frontier || hash != record.start.world_hash {
            return Ok(Err(at_start(
                "world",
                record.start.world_hash.clone(),
                hash,
                Some(frontier),
                None,
            )));
        }
        // The agency that decides again starts where the record began (NEXUS 18: restore every component, then replay).
        if let (Some(live), Some(expected)) = (agency, &record.start.agency_hash) {
            let actual = live.state_hash().unwrap_or_default();
            if &actual != expected {
                return Ok(Err(at_start(
                    "agency",
                    expected.clone(),
                    actual,
                    Some(frontier),
                    None,
                )));
            }
        }
        if *random_state != record.random_state {
            return Ok(Err(at_start(
                "random_state",
                json::hash(&record.random_state),
                json::hash(random_state),
                None,
                Some("random_state".into()),
            )));
        }
        Ok(Ok(Replay {
            record,
            next: 0,
            collector: ReplayCollector::from_recording(&record.recording),
            narrative: ReplayNarrative::new(record.narrative_answers.clone()),
            scheduling_from_record: false,
        }))
    }

    /// Gives a recorded host input again and compares its result with the record's (a replay, NEXUS §19).
    fn replay_input<W>(
        &mut self,
        index: usize,
        given: &RecordedInput,
        world: &mut W,
    ) -> Result<Option<Divergence>>
    where
        W: Provider + Checkpoint,
    {
        let (actual, component, label) = match given.call.as_str() {
            input::SUBMIT => {
                let a = &given.args;
                let (issuer, family, intent) = (
                    req_str(a, "issuer")?,
                    req_str(a, "state_family")?,
                    Intent::from_value(req(a, "intent")?)?,
                );
                let partition = a
                    .get("partition")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let authorised = self
                    .ownership
                    .authorise(&family, Authority::Write, &issuer, partition.as_deref())
                    .is_ok();
                let recorded_authorised = given
                    .result
                    .get("error")
                    .and_then(|e| e.get("code"))
                    .and_then(Value::as_str)
                    != Some(ErrorCode::NotAuthorised.as_str());
                let r = self.submit_as(&issuer, &family, partition.as_deref(), world, &intent);
                // The authority map is the coordinator's; what the world answered is the world's.
                let component = if authorised == recorded_authorised {
                    "world"
                } else {
                    "coordinator"
                };
                (
                    result_value(&r, Receipt::to_value),
                    component,
                    format!("{} {}", input::SUBMIT, intent.operation_id),
                )
            }
            input::HAND_OFF => {
                let req = HandoffRequest::from_value(&given.args)?;
                let label = format!("{} {}", input::HAND_OFF, req.operation_id);
                let r = self.hand_off(
                    &mut RecordedHandoff {
                        result: &given.result,
                    },
                    req,
                );
                (result_value(&r, Receipt::to_value), "coordinator", label)
            }
            input::PRESENTATION => {
                let shown = Presentation::from_value(req(&given.args, "shown")?)?;
                let label = format!("{} {}", input::PRESENTATION, shown.event_type);
                let r = self.record_presentation(&req_str(&given.args, "issuer")?, shown);
                (result_value(&r, Event::to_value), "presentation", label)
            }
            other => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    format!("a run record has no input {other:?}"),
                ))
            }
        };
        if actual == given.result {
            // The same answer, and the world as it was after the input (a host intent the world took otherwise, with
            // the same receipt, shows here).
            match &given.world_hash {
                Some(expected) if *expected != world.state_hash() => {
                    let report = DivergenceReport {
                        tick: self.coordinator.tick(),
                        component: "world".into(),
                        expected: expected.clone(),
                        actual: world.state_hash(),
                        first_differing_event: None,
                        first_differing_receipt: None,
                    };
                    return Ok(Some(Divergence {
                        report,
                        entry: Some(index),
                        expected_frontier: None,
                        actual_frontier: Some(world.get_frontier(journal::WORLD)?),
                        input: Some(label),
                    }));
                }
                _ => return Ok(None),
            }
        }
        let report = DivergenceReport {
            tick: self.coordinator.tick(),
            component: component.into(),
            expected: json::encode(&given.result),
            actual: json::encode(&actual),
            first_differing_event: None,
            first_differing_receipt: None,
        };
        Ok(Some(Divergence {
            report,
            entry: Some(index),
            expected_frontier: None,
            actual_frontier: Some(world.get_frontier(journal::WORLD)?),
            input: Some(label),
        }))
    }

    /// Compares a replayed step with the recorded one, in the order [`replay`](Self::replay) gives.
    #[allow(clippy::too_many_arguments)]
    fn compare_step<W>(
        &self,
        record: &RunRecord,
        index: usize,
        step: &RecordedStep,
        result: &Result<TickReport>,
        trace: &StepTrace,
        world: &W,
        agency_mismatch: Option<ReplayMismatch>,
        narrative_mismatch: Option<ReplayMismatch>,
        agency_hash: Option<String>,
    ) -> Result<Option<Divergence>>
    where
        W: Provider + Checkpoint,
    {
        let recorded = match &step.outcome {
            StepOutcome::Committed { tick, .. } => Some(
                record
                    .recording
                    .ticks
                    .get(*tick)
                    .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("a recorded step names tick record {tick}, which the record does not hold")))?,
            ),
            StepOutcome::Failed { .. } => None,
        };
        let label = format!("step_tick {}", step.target_tick);
        let expected_frontier = match &step.outcome {
            StepOutcome::Committed { .. } => recorded.and_then(|t| t.world_frontier.clone()),
            StepOutcome::Failed { world_frontier, .. } => world_frontier.clone(),
        };
        let diverge = |component: &str,
                       expected: String,
                       actual: String,
                       event: Option<String>,
                       receipt: Option<String>,
                       input: String| {
            Some(Divergence {
                report: DivergenceReport {
                    tick: step.target_tick,
                    component: component.into(),
                    expected,
                    actual,
                    first_differing_event: event,
                    first_differing_receipt: receipt,
                },
                entry: Some(index),
                expected_frontier: expected_frontier.clone(),
                actual_frontier: trace.world_frontier.clone(),
                input: Some(input),
            })
        };
        let hash_list = |l: Vec<Value>| json::hash(&Value::List(l));

        // The agency's decisions: what it submitted against what the original submitted.
        if let (Some(t), Some(collected)) = (recorded, &trace.collected) {
            let actual: Vec<RecordedIntent> =
                collected.iter().map(RecordedIntent::from_intent).collect();
            if actual != t.submitted_intents {
                let at = t
                    .submitted_intents
                    .iter()
                    .zip(&actual)
                    .position(|(e, a)| e != a)
                    .unwrap_or(t.submitted_intents.len().min(actual.len()));
                let operation = actual
                    .get(at)
                    .or(t.submitted_intents.get(at))
                    .map(|i| i.operation_id.clone());
                let expected_hash = hash_list(
                    t.submitted_intents
                        .iter()
                        .map(RecordedIntent::to_value)
                        .collect(),
                );
                let actual_hash = hash_list(actual.iter().map(RecordedIntent::to_value).collect());
                return Ok(diverge(
                    "agency",
                    expected_hash,
                    actual_hash,
                    None,
                    operation,
                    crate::record::call::COLLECT_DECISIONS.into(),
                ));
            }
        }
        // The world, where either run committed this tick. A failed step recorded with a committed frontier (format
        // version 2, post-B3 failure) checks both hash and frontier; a failed step with no recorded frontier (a pre-B3
        // failure, or a migrated version 1 record) checks the world hash and failure/component hashes without treating
        // `None != Some(f)` alone as a frontier divergence when the world hash matches.
        let world_hash = world.state_hash();
        let frontier_differs = match &step.outcome {
            StepOutcome::Committed { .. } => expected_frontier != trace.world_frontier,
            StepOutcome::Failed {
                world_frontier: Some(_),
                ..
            } => expected_frontier != trace.world_frontier,
            StepOutcome::Failed {
                world_frontier: None,
                ..
            } => false,
        };
        if step.component_hashes.get("world") != Some(&world_hash) || frontier_differs {
            let expected_events = recorded
                .map(|t| t.delivered_event_ids.clone())
                .unwrap_or_default();
            let actual_events: Vec<String> = trace
                .world_events
                .iter()
                .flatten()
                .map(|e| e.event_id.clone())
                .collect();
            let event = first_difference(&expected_events, &actual_events);
            return Ok(diverge(
                "world",
                step.component_hashes
                    .get("world")
                    .cloned()
                    .unwrap_or_default(),
                world_hash,
                event,
                None,
                label,
            ));
        }
        // A call the record does not answer.
        for (component, mismatch) in [
            ("agency", agency_mismatch),
            ("narrative", narrative_mismatch),
        ] {
            if let Some(m) = mismatch {
                return Ok(diverge(
                    component,
                    m.expected,
                    m.actual,
                    None,
                    None,
                    m.actual_call,
                ));
            }
        }
        // How the step ended.
        let expected_end = match &step.outcome {
            StepOutcome::Committed { .. } => "committed".to_string(),
            StepOutcome::Failed { code, .. } => code.as_str().to_string(),
        };
        let actual_end = match result {
            Ok(_) => "committed".to_string(),
            Err(e) => e.code.as_str().to_string(),
        };
        if expected_end != actual_end {
            return Ok(diverge("step", expected_end, actual_end, None, None, label));
        }
        if let (
            Some(t),
            StepOutcome::Committed {
                agency_ran,
                narrative_ran,
                narrative_epoch,
                narrative_requests,
                history_gap,
                ..
            },
            Ok(report),
        ) = (recorded, &step.outcome, result)
        {
            let took_part = |a: bool, n: bool| format!("agency:{a} narrative:{n}");
            if (*agency_ran, *narrative_ran) != (trace.agency_ran, trace.narrative_ran) {
                return Ok(diverge(
                    "schedule",
                    took_part(*agency_ran, *narrative_ran),
                    took_part(trace.agency_ran, trace.narrative_ran),
                    None,
                    None,
                    label,
                ));
            }
            let actual_events: Vec<String> = report
                .world_events
                .iter()
                .map(|e| e.event_id.clone())
                .collect();
            if let Some(event) = first_difference(&t.delivered_event_ids, &actual_events) {
                let ids = |l: &[String]| {
                    json::encode(&Value::List(l.iter().map(|s| s.as_str().into()).collect()))
                };
                return Ok(diverge(
                    "events",
                    ids(&t.delivered_event_ids),
                    ids(&actual_events),
                    Some(event),
                    None,
                    label,
                ));
            }
            let expected_receipts: Vec<&Receipt> = t
                .submitted_receipts
                .iter()
                .chain(&t.final_receipts)
                .collect();
            let actual_receipts: Vec<&Receipt> = report
                .submitted_receipts
                .iter()
                .chain(&report.final_receipts)
                .collect();
            if expected_receipts != actual_receipts {
                let at = expected_receipts
                    .iter()
                    .zip(&actual_receipts)
                    .position(|(e, a)| e != a)
                    .unwrap_or(expected_receipts.len().min(actual_receipts.len()));
                let operation = actual_receipts
                    .get(at)
                    .or(expected_receipts.get(at))
                    .map(|r| r.operation_id.clone());
                let hashed = |l: &[&Receipt]| hash_list(l.iter().map(|r| r.to_value()).collect());
                return Ok(diverge(
                    "receipts",
                    hashed(&expected_receipts),
                    hashed(&actual_receipts),
                    None,
                    operation,
                    label,
                ));
            }
            let narrative_said =
                |epoch: &Option<Value>, requests: &[Value], inputs: &[RecordedNarrativeInput]| {
                    Value::map([
                        ("epoch", epoch.clone().unwrap_or(Value::Null)),
                        ("epoch_ran", epoch.is_some().into()),
                        ("requests", Value::List(requests.to_vec())),
                        (
                            "inputs",
                            Value::List(
                                inputs
                                    .iter()
                                    .map(RecordedNarrativeInput::to_value)
                                    .collect(),
                            ),
                        ),
                    ])
                };
            let expected_narrative =
                narrative_said(narrative_epoch, narrative_requests, &t.narrative_inputs);
            let actual_narrative = narrative_said(
                &report.narrative_epoch,
                &report.narrative_requests,
                &trace.narrative_inputs,
            );
            if expected_narrative != actual_narrative {
                return Ok(diverge(
                    "narrative",
                    json::hash(&expected_narrative),
                    json::hash(&actual_narrative),
                    None,
                    None,
                    label,
                ));
            }
            if t.routed_requests != report.routed_requests {
                return Ok(diverge(
                    "routing",
                    hash_list(t.routed_requests.clone()),
                    hash_list(report.routed_requests.clone()),
                    None,
                    None,
                    label,
                ));
            }
            if *history_gap != report.history_gap {
                let said = |g: &Option<Value>| {
                    g.as_ref()
                        .map(json::encode)
                        .unwrap_or_else(|| "none".into())
                };
                return Ok(diverge(
                    "history_gap",
                    said(history_gap),
                    said(&report.history_gap),
                    None,
                    None,
                    label,
                ));
            }
        }
        // The canonical hash of each component after the step.
        let mut actual_hashes = BTreeMap::from([
            ("world".to_string(), world_hash),
            ("coordinator".to_string(), self.coordinator_hash()),
        ]);
        // The agency's hash where it decided again; where its answers are the record's, it has none to compare.
        let agency_runs_again = agency_hash.is_some();
        if let Some(h) = agency_hash {
            actual_hashes.insert("agency".into(), h);
        }
        for (component, expected) in &step.component_hashes {
            if component == "agency" && !agency_runs_again {
                continue;
            }
            let actual = actual_hashes.get(component).cloned().unwrap_or_default();
            if &actual != expected {
                return Ok(diverge(
                    component,
                    expected.clone(),
                    actual,
                    None,
                    None,
                    label,
                ));
            }
        }
        Ok(None)
    }

    /// One tick through the barriers, with the failure of a tick that began recorded in the coordinator's journal: a
    /// transaction recorded aborted is `tick_aborted`, one the world committed before the failure is
    /// `tick_interrupted`, each with the code and the barrier it stopped at. A target the clock did not authorize
    /// began no tick and leaves no record.
    #[allow(clippy::too_many_arguments)]
    fn step_tick_inner<W>(
        &mut self,
        clock_caller: Option<&str>,
        world: &mut W,
        agency: Option<&mut dyn DecisionCollector>,
        narrative: Option<&mut dyn NarrativeRunner>,
        observer: &Observer,
        target_tick: Tick,
        budget: usize,
        trace: &mut StepTrace,
    ) -> Result<TickReport>
    where
        W: Provider + Advance,
    {
        let tx_before = self.tx_counter;
        let result = self.run_barriers(
            clock_caller,
            world,
            agency,
            narrative,
            observer,
            target_tick,
            budget,
            trace,
        );
        if let Err(e) = &result {
            if self.tx_counter != tx_before {
                let tx_id = format!("{}:tx:{}", self.coordinator.session_id, self.tx_counter);
                let event_type =
                    if self.coordinator.tx_decision(&tx_id) == Some(TxDecision::Committed) {
                        event::TICK_INTERRUPTED
                    } else {
                        event::TICK_ABORTED
                    };
                let said = Value::map([
                    ("tx_id", tx_id.as_str().into()),
                    ("code", e.code.as_str().into()),
                    ("barrier", (self.coordinator.barrier() as u8 as i64).into()),
                ]);
                self.journal(target_tick, event_type, &tx_id, Vec::new(), said);
            }
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn run_barriers<W>(
        &mut self,
        clock_caller: Option<&str>,
        world: &mut W,
        mut agency: Option<&mut dyn DecisionCollector>,
        mut narrative: Option<&mut dyn NarrativeRunner>,
        observer: &Observer,
        target_tick: Tick,
        budget: usize,
        trace: &mut StepTrace,
    ) -> Result<TickReport>
    where
        W: Provider + Advance,
    {
        let narrative_inputs = &mut trace.narrative_inputs;
        // Before anything else, the agency's commits owed from a tick the world committed (NX-03.T4; NEXUS 11: the
        // decision state is committed when the world commits the tick). A retry that fails fails the step before it
        // begins anything: no transaction, the world not asked; the commit stays owed. A host that wants the others to
        // go on suspends the agency's scope (NEXUS 20), and the commit waits for it with the agency's other inputs.
        if !self.owed_commits.is_empty() && !self.agency_suspended() {
            if let Some(ag) = agency.as_deref_mut() {
                while let Some(tx) = self.owed_commits.first().cloned() {
                    ag.commit_decisions(&tx)?;
                    self.owed_commits.remove(0);
                }
            }
        }
        let prev_tick = self.coordinator.tick();
        let next_tx = self.tx_counter + 1;
        let tx_id = format!("{}:tx:{next_tx}", self.coordinator.session_id);
        // The world is advanced in its own unit (NEXUS 11: "Use an explicit mapping if providers use different tick
        // units"): a world whose descriptor declares a tick unit of `u` is at its tick `t / u` when the clock is at
        // logical tick `t`. A logical tick that is not one of the world's ticks is refused before anything happens.
        let world_target = Self::world_tick(target_tick, self.world_tick_unit)?;

        // B0: advance tx_counter only after the target tick is authorized so a refused target leaves no gap.
        match clock_caller {
            Some(caller) => self
                .coordinator
                .begin_tick_as(caller, target_tick, &tx_id)?,
            None => self.coordinator.begin_tick(target_tick, &tx_id)?,
        }
        self.tx_counter = next_tx;
        // B1
        self.coordinator
            .advance_barrier(Barrier::B1WorldPreDecision)?;

        // What the host did to the scopes since the last tick is recorded before anything is decided by it.
        self.journal_host_scopes(target_tick, &tx_id);

        // Determine whether each optional part is active this tick (suspension, PartSchedule, and host wakes). A wake
        // for an agency whose scope is suspended waits with its inputs: it takes effect at the first tick the agency
        // takes part in.
        let agency_suspended = self.agency_suspended();
        // A wake is taken when the tick commits: one owed to a tick that fails is still owed at the next. It is taken
        // only by a tick its part takes part in (NX-02.T2: the wake asks an evaluation of the part): one the host steps
        // without the part (not passed) evaluates nothing of it, and the wake waits for the first tick that does.
        let agency_wake = if agency_suspended || agency.is_none() {
            None
        } else {
            self.pending_wakes.get(&ScheduledPart::Agency).cloned()
        };
        let agency_woken = agency_wake.is_some();
        let agency_due = agency_woken
            || self.agency_schedule.as_ref().map_or(true, |s| {
                s.is_due_in_range(prev_tick, target_tick, self.agency_tick_unit)
            });
        let agency_active = !agency_suspended && agency_due;

        let narrative_wake = if narrative.is_none() {
            None
        } else {
            self.pending_wakes.get(&ScheduledPart::Narrative).cloned()
        };
        let narrative_woken = narrative_wake.is_some();
        let narrative_due = narrative_woken
            || self.narrative_schedule.as_ref().map_or(true, |s| {
                s.is_due_in_range(prev_tick, target_tick, self.narrative_tick_unit)
            });
        trace.agency_ran = agency.is_some() && agency_active;
        trace.narrative_ran = narrative.is_some() && narrative_due;

        // B2: collect decisions against immutable world view, read through the agency's own scoped observer, never the
        // host's (NEXUS 8: "The coordinator shall not pass an unrestricted provider projection to a decision module").
        self.coordinator
            .advance_barrier(Barrier::B2DecisionCollect)?;
        let declared = agency
            .as_deref()
            .filter(|_| agency_active)
            .and_then(|a| a.observer());
        let agency_observer = match self.agency_observer(declared) {
            Ok(o) => o,
            Err(e) => {
                self.abort_tx(&tx_id, agency.as_deref_mut().filter(|_| agency_active));
                return Err(e);
            }
        };
        let collected = match agency.as_deref_mut().filter(|_| agency_active) {
            Some(ag) => ag.collect_decisions(&tx_id, target_tick, world, &agency_observer, budget),
            None => Ok(Vec::new()),
        };
        let collected = match collected {
            Ok(collected) => {
                if trace.enabled && agency.is_some() && agency_active {
                    trace.collected = Some(collected.clone());
 }
                collected
            }
            Err(e) => {
                self.abort_tx(&tx_id, agency.as_deref_mut().filter(|_| agency_active));
                return Err(e);
            }
        };

        // B3: submit intents and advance world; abort agency provisional state on failure (I-08). Each submit is
        // subject to the in-flight limit (I-20): an intent beyond it is not sent, and its receipt is the
        // coordinator's refusal, which reaches the agency with the others' once the world commits.
        self.coordinator.advance_barrier(Barrier::B3WorldCommit)?;
        // A world whose clock is observed is followed, not driven (NEXUS §3: the observation profile "shall not issue
        // world-changing requests"): it is asked to take no intent and not to advance; the tick is its own frontier.
        // NEXUS §3: "An observation profile shall not issue world-changing requests. An analysis profile shall not
        // route requests to live services." A world whose clock is observed, or a composition under the Observation or
        // Analysis profile, is read and never advanced or written (NX-R01.T2, I-19).
        let observed = self.world_clock_mode == ClockMode::Observed
            || matches!(
                self.profile.kind,
                ProfileKind::Observation | ProfileKind::Analysis
            );
        if !observed {
            self.prune_released_partitions();
            if let Err(e) = self.flush_partition_revocations(world, target_tick) {
                self.abort_tx(&tx_id, agency.as_deref_mut().filter(|_| agency_active));
                return Err(e);
            }
        }
        // The intents held back by the queue depth at an earlier B3 go first, in order (INT-03.T5: no reordering),
        // as the depth allows (NEXUS §20: backpressure before hard limits). A held intent is not refused; the agency
        // was told it is held (a `Reconciling` receipt) and its outcome is owed like any other's.
        //
        // The trace an intent carries (its correlation and causes, NX-R01.T3) is the composition's to keep: it is
        // recorded here with the operation, cited by the receipt delivered and the tick's record, and never sent to
        // the world inside the intent's parameters, which are the domain's (a world commits a content action's
        // parameters into its events). The world correlates the operation by its operation id (NEXUS §9).
        // Stage the next deferred queue and intent traces locally (INT-03.T1): never mutate `self.deferred_intents`
        // or `self.intent_traces` until `world.advance_to` commits, so any pre-commit abort leaves previously
        // deferred intents intact and leaks no aborted provisional B2 intents or traces.
        let prior_deferred_count = self.deferred_intents.len();
        // The queue this tick, in order: the intents held back before, behind their shared handles (no message is
        // copied to be queued; a held intent is the message it came as), then the agency's. The form the world
        // reads of a message is made where it is sent, below, not here.
        let mut queued: Vec<Shared<Intent>> = self.deferred_intents.iter().cloned().collect();
        queued.extend(collected.into_iter().map(Shared::new));
        let mut staged_traces: BTreeMap<String, IntentTrace> = BTreeMap::new();
        for raw in &queued {
            let correlation = match raw.correlation_id() {
                Ok(c) => c.map(str::to_string),
                Err(e) => {
                    self.abort_tx(&tx_id, agency.as_deref_mut().filter(|_| agency_active));
                    return Err(e);
                }
            };
            let causes = match raw.causation_refs() {
                Ok(c) => c,
                Err(e) => {
                    self.abort_tx(&tx_id, agency.as_deref_mut().filter(|_| agency_active));
                    return Err(e);
                }
            };
            let trace = IntentTrace {
                correlation,
                causes,
            };
            if trace.correlation.is_some() || !trace.causes.is_empty() {
                staged_traces.insert(raw.operation_id.clone(), trace);
            }
        }
        let mut next_deferred: VecDeque<Shared<Intent>> = VecDeque::new();
        let hard_deferred_cap = self.max_deferred_intents();
        let mut submitted_receipts = Vec::with_capacity(queued.len());
        // The operations whose receipt is the composition's own: the world never saw them (NX-03.T4).
        let mut made_here: BTreeSet<String> = BTreeSet::new();
        // The depth this B3 adds: the intents taken so far whose receipt is not final are owed from this tick on.
        let depth_before = self.queue_depth();
        let mut taken_now = 0_usize;
        for (idx, intent) in queued.iter().enumerate() {
            if observed {
                submitted_receipts.push(Receipt::rejected(
                    &intent.operation_id,
                    &Self::observed_world(),
                ));
                made_here.insert(intent.operation_id.clone());
                continue;
            }
            // Backpressure before hard limits (NEXUS §20; I-20; INT-03.T5): beyond `max_queue_depth`, previously
            // held intents stay held in order (never silently dropped) and new intents are held while below the
            // hard deferred capacity `max_deferred_intents()`; excess beyond the hard capacity is explicitly
            // refused with `WorkLimitReached`.
            if depth_before + taken_now >= self.coordinator.limits.max_queue_depth {
                if idx < prior_deferred_count || next_deferred.len() < hard_deferred_cap {
                    next_deferred.push_back(Shared::clone(&queued[idx]));
                    staged_traces.remove(&intent.operation_id);
                    let mut r = Receipt::new(&intent.operation_id, Status::Reconciling);
                    r.code = Some(ErrorCode::WorkLimitReached);
                    r.message = format!(
                        "held: the composition's queues are at max_queue_depth {}",
                        self.coordinator.limits.max_queue_depth
                    );
                    submitted_receipts.push(r);
                    made_here.insert(intent.operation_id.clone());
                    continue;
                } else {
                    let e = NexusError::new(
                        ErrorCode::WorkLimitReached,
                        format!(
                            "deferred intent queue at hard capacity {hard_deferred_cap} (NEXUS §20)"
                        ),
                    );
                    submitted_receipts.push(Receipt::rejected(&intent.operation_id, &e));
                    made_here.insert(intent.operation_id.clone());
                    continue;
                }
            }
            // NX-01.T2: an intent that is not the agency's to submit never reaches the world; its receipt is the
            // refusal, given to the agency with the tick's receipts (AUTH-001, AUTH-005; NEXUS 9: "Validate an
            // execution epoch at the actual commit boundary, not only at dispatch").
            if let Some(e) = self.unauthorised(intent) {
                submitted_receipts.push(Receipt::rejected(&intent.operation_id, &e));
                made_here.insert(intent.operation_id.clone());
                continue;
            }
            // The form the world reads of this message: it without the tracing fields (NEXUS §9: the world
            // correlates an operation by its id; the trace is the composition's to keep). The form is made only
            // where the message differs from it: a message with no tracing field is sent as it is, uncopied.
            let domain_form;
            let send: &Intent = if intent.needs_domain_form() {
                domain_form = (**intent).clone().without_tracing();
                &domain_form
            } else {
                &**intent
            };
            let receipt = match self.coordinator.track_in_flight(&intent.operation_id) {
                Ok(()) => match self.send_intent(world, send) {
                    Ok(r) => r,
                    Err(e) => {
                        // The world did not take this one: it is not in flight.
                        self.coordinator.complete_in_flight(&intent.operation_id);
                        let cancelled =
                            Self::cancel_submitted(world, &submitted_receipts, &made_here);
                        self.close_in_flight(&cancelled);
                        self.abort_tx(&tx_id, agency.as_deref_mut().filter(|_| agency_active));
                        return Err(Self::tick_failed(e, cancelled));
                    }
                },
                Err(e) => {
                    made_here.insert(intent.operation_id.clone());
                    Receipt::rejected(&intent.operation_id, &e)
                }
            };
            if receipt.status.is_terminal() {
                self.coordinator.complete_in_flight(&receipt.operation_id);
            } else {
                taken_now += 1;
            }
            submitted_receipts.push(receipt);
        }
        let advanced = if observed {
            world.get_frontier(journal::WORLD)
        } else {
            world.advance_to(world_target, budget)
        };
        // The id the tick's commit record will take in the coordinator's journal (sequences are assigned in order):
        // the wake spent by this tick's evaluation cites it (NX-R01.T3).
        let tick_committed_id = format!(
            "{}:{}:{}",
            self.coordinator.session_id,
            journal::COORDINATOR,
            self.coordinator_journal.frontier().cursor + 1
        );
        let world_frontier = match advanced {
            Ok(f) if f.tick < world_target => {
                // The world stopped short of the authorized tick (its budget): the tick did not happen, and the frontier it
                // reached is not this tick's (NEXUS §11: no partially committed tick is a public frontier).
                let cancelled = Self::cancel_submitted(world, &submitted_receipts, &made_here);
                self.close_in_flight(&cancelled);
                self.abort_tx(&tx_id, agency.as_deref_mut().filter(|_| agency_active));
                let e = NexusError::new(
                    ErrorCode::WorkLimitReached,
                    format!("the world stopped at tick {} short of the target {world_target}: the tick did not commit", f.tick),
                )
                .with_details(Value::map([
                    ("target_tick", target_tick.into()),
                    ("world_target_tick", world_target.into()),
                    ("frontier_tick", f.tick.into()),
                    ("revision", f.revision.0.as_str().into()),
                    ("cursor", (f.cursor as i64).into()),
                ]));
                return Err(Self::tick_failed(e, cancelled));
            }
            Ok(f) if f.tick > world_target => {
                // NEXUS §11: the clock owner authorizes each target logical tick; other services shall not advance
                // it independently. A world that overshoots the target is rejected with a defined error.
                let cancelled = Self::cancel_submitted(world, &submitted_receipts, &made_here);
                self.close_in_flight(&cancelled);
                self.abort_tx(&tx_id, agency.as_deref_mut().filter(|_| agency_active));
                let e = NexusError::new(
                    ErrorCode::InvalidTransition,
                    format!(
                        "the world overshot target tick {world_target} to tick {}",
                        f.tick
                    ),
                )
                .with_details(Value::map([
                    ("target_tick", target_tick.into()),
                    ("world_target_tick", world_target.into()),
                    ("frontier_tick", f.tick.into()),
                    ("revision", f.revision.0.as_str().into()),
                    ("cursor", (f.cursor as i64).into()),
                ]));
                return Err(Self::tick_failed(e, cancelled));
            }
            Ok(f) => {
                self.coordinator
                    .record_tx_decision(&tx_id, TxDecision::Committed);
                // Commit staged deferred_intents and intent_traces ONLY now that the world tick committed (INT-03.T1).
                self.deferred_intents = next_deferred;
                self.intent_traces.extend(staged_traces);
                let said = Value::map([
                    ("tx_id", tx_id.as_str().into()),
                    ("frontier_revision", f.revision.0.as_str().into()),
                    ("frontier_cursor", (f.cursor as i64).into()),
                    ("frontier_tick", f.tick.into()),
                ]);
                // The tick's record is caused by what caused the intents it submitted (NX-R01.T3; NEXUS §10): a tick
                // stands for the decisions it committed.
                let mut tick_causes: Vec<String> = Vec::new();
                let mut cited: BTreeSet<&str> = BTreeSet::new();
                for i in &queued {
                    if let Some(trace) = self.intent_traces.get(&i.operation_id) {
                        for c in &trace.causes {
                            if cited.insert(c) {
                                tick_causes.push(c.clone());
                            }
                        }
                    }
                }
                self.journal(
                    target_tick,
                    event::TICK_COMMITTED,
                    &tx_id,
                    tick_causes.clone(),
                    said,
                );
                trace.world_frontier = Some(f.clone());
                // A wake is spent by the evaluation it asked for (NX-02.T2): the agency's, its decisions at B2, which
                // this commit stands for; the narrative's is spent at B5, by an epoch that succeeds. Each cites the
                // commit it was spent at.
                if let Some(reasons) = &agency_wake {
                    let mut causes = vec![tick_committed_id.clone()];
                    causes.extend(
                        tick_causes
                            .iter()
                            .cloned()
                            .filter(|c| c != &tick_committed_id),
                    );
                    self.spend_wake(ScheduledPart::Agency, reasons, target_tick, &tx_id, causes);
                }
                // A receipt that is not terminal is progress, not the outcome (NEXUS §9): a world that resolves
                // intents inside its tick answers `queued`, and the final receipt is read at the next B4.
                // A receipt the composition made itself is kept with it: the world cannot answer its status (NX-03.T4).
                let owe = |pending: &mut OwedOperations,
                           owed: &mut BTreeMap<String, Receipt>,
                           receipts: &[Receipt]| {
                    for r in receipts {
                        // An intent held back by the queue depth (a `Reconciling` hold receipt) was not submitted: its
                        // outcome is not owed until it is (INT-03.T5).
                        if r.code == Some(ErrorCode::WorkLimitReached)
                            && r.status == Status::Reconciling
                        {
                            continue;
                        }
                        pending.owe(r.operation_id.clone());
                        if made_here.contains(&r.operation_id) {
                            owed.insert(r.operation_id.clone(), r.clone());
                        }
                        // The trace stays with the operation until its final receipt is delivered (NX-R01.T3): it was
                        // recorded in `intent_traces` when the intent was taken at B3, before its parameters were
                        // cleaned for the world, and leaves when the receipt is delivered.
                    }
                };
                // The operations owed from before, and those this tick owes: each is owed once (the list's index
                // answers, no set built for the tick).
                if let Some(ag) = agency.as_deref_mut().filter(|_| agency_active) {
                    // A commit that fails after the world committed is owed, not dropped (NX-03.T4): it is retried at the
                    // next step, and every receipt of this tick is owed to the agency, applied once after the commit.
                    if let Err(e) = ag.commit_decisions(&tx_id) {
                        self.owed_commits.push(tx_id.clone());
                        owe(
                            &mut self.pending_outcomes,
                            &mut self.owed_receipts,
                            &submitted_receipts,
                        );
                        return Err(e);
                    }
                    for (i, r) in submitted_receipts.iter().enumerate() {
                        if let Err(e) = ag.apply_outcome(r) {
                            // The receipts not yet applied, this one included, are owed (NEXUS 20).
                            owe(
                                &mut self.pending_outcomes,
                                &mut self.owed_receipts,
                                &submitted_receipts[i..],
                            );
                            return Err(e);
                        }
                        // A receipt that is already terminal is the intent's final one, delivered here.
                        if r.status.is_terminal()
                            || (r.code == Some(ErrorCode::WorkLimitReached)
                                && r.status == Status::Reconciling)
                        {
                            if r.status.is_terminal() {
                                let trace = self.intent_traces.get(&r.operation_id).cloned();
                                self.journal_receipt_traced(target_tick, r, trace.as_ref());
                                self.intent_traces.remove(&r.operation_id);
                            }
                        } else {
                            self.pending_outcomes.owe(r.operation_id.clone());
                        }
                    }
                } else {
                    for r in submitted_receipts.iter().filter(|r| {
                        !r.status.is_terminal()
                            && !(r.code == Some(ErrorCode::WorkLimitReached)
                                && r.status == Status::Reconciling)
                    }) {
                        self.pending_outcomes.owe(r.operation_id.clone());
                    }
                }
                f
            }
            Err(e) => {
                let cancelled = Self::cancel_submitted(world, &submitted_receipts, &made_here);
                self.close_in_flight(&cancelled);
                self.abort_tx(&tx_id, agency.as_deref_mut().filter(|_| agency_active));
                return Err(Self::tick_failed(e, cancelled));
            }
        };

        // B4: read committed world events and deliver to agency. The cursor is where the agency was shown up to: it
        // moves once the page was delivered (a delivery that fails leaves the events to be read again), waits while
        // the agency's scope is suspended or not due on its schedule, and moves on when there is no agency, as before.
        //
        // A journal that does not continue from the cursor is a gap, not a failed tick (NEXUS §10: "Detect gaps using
        // the provider cursor contract ... Suspend dependent processing on an unresolved gap. Recover by replay or
        // compatible snapshot and cursor"; I-15): the world answers `HISTORY_GAP` (it no longer keeps what follows the
        // cursor) or `STALE_CURSOR` (NEXUS §8: the required frontier is unavailable; the cursor is beyond its head), or
        // its page breaks the cursor contract. Nothing of that page is delivered. The agency is asked to rebuild from
        // the world's committed frontier (`DecisionCollector::resynchronize`) and the cursor moves there; if it cannot,
        // its scope is suspended with the cursor where it was, and the other parts complete the tick (NEXUS §20).
        self.coordinator.advance_barrier(Barrier::B4DeliverEvents)?;
        let read = world
            .read_typed(
                journal::WORLD,
                self.world_cursor,
                None,
                &EventFilter::any(),
                observer,
                budget,
                &self.wire,
            )
            .and_then(|page| Self::page_continues(self.world_cursor, &page).map(|()| page));
        let (world_events, history_gap) = match read {
            Ok(page) => {
                // The report and replay transcript are script-facing. Use this same projection
                // for witnessed visibility, including witnesses named only in the payload.
                let report: Vec<_> = page.events.iter()
                    .map(|event| Shared::new(self.wire.text_event(event))).collect();
                if trace.enabled {
                    trace.world_events = Some(report.clone());
 }
                if let Some(ag) = agency.as_deref_mut().filter(|_| agency_active) {
                    let readable = |e: &Shared<Event>| crate::provider::event_readable(e, &agency_observer);
                    if !report.is_empty() && report.iter().all(readable) {
                        ag.observe_typed(&page.events, &self.wire)?;
                    } else {
                        let shown: Vec<_> = page.events.iter().zip(&report)
                            .filter(|(_, e)| readable(e)).map(|(e, _)| e.clone()).collect();
                        if !shown.is_empty() {
                            ag.observe_typed(&shown, &self.wire)?;
                        }
                    }
                }
                if agency.is_none() || agency_active {
                    self.world_cursor = page.next_cursor;
                }
                (report, None)
            }
            Err(gap) if matches!(gap.code, ErrorCode::HistoryGap | ErrorCode::StaleCursor) => {
                let frontier = world.get_frontier(journal::WORLD)?;
                let mut said = BTreeMap::from([
                    ("code".into(), Value::from(gap.code.as_str())),
                    ("message".into(), gap.message.as_str().into()),
                    ("cursor".into(), (self.world_cursor as i64).into()),
                    (
                        "frontier_cursor".into(),
                        (frontier.cursor as i64).into(),
                    ),
                    ("frontier_tick".into(), frontier.tick.into()),
                ]);
                let resolved = match agency.as_deref_mut() {
                    // No dependent consumer: the cursor follows the world.
                    None => Ok(true),
                    Some(ag) if agency_active => ag
                        .resynchronize(world, &agency_observer, &frontier)
                        .map(|()| true),
                    // The agency takes no part in this tick: the gap stands for its next run.
                    Some(_) => Ok(false),
                };
                let resynchronized = matches!(resolved, Ok(true));
                match resolved {
                    Ok(true) => self.world_cursor = frontier.cursor,
                    Ok(false) => {
                        said.insert("waiting".into(), true.into());
                    }
                    Err(e) => {
                        said.insert("error".into(), e.code.as_str().into());
                    }
                }
                said.insert("resynchronized".into(), resynchronized.into());
                let said = Value::Map(said.into());
                self.journal(
                    target_tick,
                    event::HISTORY_GAP,
                    &tx_id,
                    Vec::new(),
                    said.clone(),
                );
                // An agency that could not rebuild is suspended, its cursor at the gap.
                if let (Some(code), Some(scope)) = (
                    said.get("error").and_then(Value::as_str),
                    self.agency_scope.clone(),
                ) {
                    self.coordinator.suspend_scope(&scope);
                    self.journal_scope(target_tick, &tx_id, &scope, true, code);
                }
                (Vec::new(), Some(said))
            }
            Err(e) => return Err(e),
        };

        // B4 (continued): the final receipt of an intent the world queued at B3 (this tick's or an earlier one)
        // goes to the agency as its outcome (NEXUS §9, §12.2), and so does a receipt of an earlier tick that was owed
        // when the agency's commit or apply failed: the composition's own as it made it, the world's from the world.
        // One still not terminal, or one the world cannot say, stays owed (NEXUS §9: the operation is reconciled, never issued again). Only what the agency
        // accepted leaves the list.
        let mut final_receipts: Vec<Receipt> = Vec::new();
        if let Some(ag) = agency.as_deref_mut().filter(|_| agency_active) {
            let mut pending = std::mem::take(&mut self.pending_outcomes);
            let mut outcome: Result<()> = Ok(());
            for op in pending.iter() {
                // A receipt the composition made itself is delivered as it was made; the world's is read from it. A
                // status the world cannot answer now is not a loss: the operation stays owed and is asked again at the
                // next B4 (INT-03.T3; NEXUS §9: the operation is reconciled, never issued again).
                let r = match self.owed_receipts.get(op) {
                    Some(own) => own.clone(),
                    None => match world.status(op) {
                        Ok(r) if r.status.is_terminal() => r,
                        Ok(_) => continue,
                        Err(_) => continue,
                    },
                };
                match ag.apply_outcome(&r) {
                    Ok(()) => {
                        self.owed_receipts.remove(op);
                        self.coordinator.complete_in_flight(&r.operation_id);
                        let trace = self.intent_traces.get(&r.operation_id).cloned();
                        self.journal_receipt_traced(target_tick, &r, trace.as_ref());
                        self.intent_traces.remove(&r.operation_id);
                        final_receipts.push(r);
                    }
                    Err(e) => {
                        outcome = Err(e);
                        break;
                    }
                }
            }
            let delivered: BTreeSet<&str> = final_receipts
                .iter()
                .map(|r| r.operation_id.as_str())
                .collect();
            pending.retain(|op| !delivered.contains(op));
            self.pending_outcomes = pending;
            outcome?;
        }

        // B4 (continued): outcomes of narrative requests the world has finished go back to the narrative as task
        // results (NEXUS §12.3: terminal outcomes only after the owner commits them; OM-R02.T4: full lifecycle
        // states, cancellation propagation, and late-result refusal). A suspended or non-due narrative is told
        // nothing: what it is owed waits for its next run (I-23, NX-02).
        let mut delivered: Vec<Value> = Vec::new();
        if let Some(nar) = narrative
            .as_deref_mut()
            .filter(|_| narrative_due && !self.narrative_suspended())
        {
            let mut still_open = Vec::new();
            let mut outstanding = std::mem::take(&mut self.outstanding_requests).into_iter();
            let mut outcome: Result<()> = Ok(());
            while let Some(mut o) = outstanding.next() {
                // A request this very tick put to the world, in a step that then failed and is now repeated, is asked
                // about from the next tick on, as in the step that did not fail: the world has not advanced since, and
                // the narrative is told the same either way (GEN-04).
                if o.tick == target_tick
                    && o.status == NarrativeRequestStatus::Dispatched
                    && o.dispatch_reported
                    && !o.reconciling
                {
                    still_open.push(o);
                    continue;
                }
                // If cancellation was requested and not yet sent to the world, dispatch Provider::cancel now.
                if o.status == NarrativeRequestStatus::CancelRequested
                    && !o.cancel_dispatched
                    && !observed
                {
                    match world.cancel(&o.operation_id, NARRATIVE_CANCEL_REASON) {
                        Ok(r) if r.status == Status::Cancelled => {
                            let mut payload = Value::map([
                                ("request_id", o.request_id.as_str().into()),
                                ("status", "cancelled".into()),
                                (
                                    "result",
                                    Value::map([
                                        ("code", Value::Null),
                                        ("message", r.message.as_str().into()),
                                    ]),
                                ),
                            ]);
                            if let (Some(c), Value::Map(m)) = (&o.correlation_id, &mut payload) {
                                m.insert("correlation_id".into(), c.as_str().into());
                            }
                            if !r.event_refs.is_empty() {
                                if let Value::Map(m) = &mut payload {
                                    m.insert(
                                        "cause_event_ids".into(),
                                        Value::List(
                                            r.event_refs.iter().map(|s| s.as_str().into()).collect(),
                                        ),
                                    );
                                }
                            }
                            let input_op_id = format!("{}:result", o.operation_id);
                            match nar.submit_narrative_input(
                                &input_op_id,
                                INPUT_RECORD_TASK_RESULT,
                                payload.clone(),
                            ) {
                                Ok(_) => {
                                    narrative_inputs.push(RecordedNarrativeInput {
                                        operation_id: input_op_id,
                                        input_type: INPUT_RECORD_TASK_RESULT.into(),
                                        payload,
                                    });
                                    self.coordinator.complete_in_flight(&o.operation_id);
                                    self.intent_traces.remove(&o.operation_id);
                                    self.terminal_requests.insert(
                                        o.request_id.clone(),
                                        NarrativeRequestStatus::Cancelled,
                                    );
                                    let answered = Value::map([
                                        ("request_id", o.request_id.as_str().into()),
                                        ("operation_id", o.operation_id.as_str().into()),
                                        ("status", "cancelled".into()),
                                    ]);
                                    let mut journal_causes = r.event_refs.clone();
                                    if let Some(routed_ev) = &o.routed_event_id {
                                        if !journal_causes.contains(routed_ev) {
                                            journal_causes.insert(0, routed_ev.clone());
                                        }
                                    }
                                    self.journal(
                                        target_tick,
                                        event::REQUEST_ANSWERED,
                                        o.correlation_id.as_deref().unwrap_or(&o.operation_id),
                                        journal_causes,
                                        answered.clone(),
                                    );
                                    delivered.push(answered);
                                    continue;
                                }
                                Err(err) => {
                                    o.cancel_dispatched = true;
                                    still_open.push(o);
                                    still_open.extend(outstanding);
                                    outcome = Err(err);
                                    break;
                                }
                            }
                        }
                        Ok(_) => {
                            o.cancel_dispatched = true;
                        }
                        Err(e) if Self::is_unknown_outcome(&e) => {
                            // Transient cancel failure: keep CancelRequested with cancel_dispatched = false to retry.
                            still_open.push(o);
                            continue;
                        }
                        Err(_) => {
                            // World cannot cancel (Unsupported) or op is already terminal / unknown: fall through to world.status.
                            o.cancel_dispatched = true;
                        }
                    }
                }
                match world.status(&o.operation_id) {
                    Ok(r) if r.status.is_terminal() => {
                        let late_after_cancel =
                            o.status == NarrativeRequestStatus::CancelRequested
                                && r.status != Status::Cancelled;
                        let final_status = if late_after_cancel {
                            NarrativeRequestStatus::Cancelled
                        } else {
                            NarrativeRequestStatus::from_receipt_status(r.status)
                        };
                        let mut payload = if late_after_cancel {
                            Value::map([
                                ("request_id", o.request_id.as_str().into()),
                                ("status", "cancelled".into()),
                                ("late_result", true.into()),
                                ("world_status", r.status.as_str().into()),
                                (
                                    "result",
                                    Value::map([
                                        ("code", ErrorCode::InvalidTransition.as_str().into()),
                                        (
                                            "message",
                                            "late world result after cancellation refused without repeating effects"
                                                .into(),
                                        ),
                                        ("world_status", r.status.as_str().into()),
                                    ]),
                                ),
                            ])
                        } else {
                            Value::map([
                                ("request_id", o.request_id.as_str().into()),
                                ("status", final_status.as_str().into()),
                                (
                                    "result",
                                    Value::map([
                                        (
                                            "code",
                                            r.code.map(|c| c.as_str().into()).unwrap_or(Value::Null),
                                        ),
                                        ("message", r.message.as_str().into()),
                                    ]),
                                ),
                            ])
                        };
                        // The result carries the request's correlation and is caused by the committed world events
                        // that answered it (NX-R01.T3; NEXUS §10, §12.3). The coordinator's own routing record is
                        // cited by the coordinator's journal alone (`REQUEST_ANSWERED`), never handed to the
                        // narrative: a part's state must not depend on the coordinator's journal length.
                        let causes = r.event_refs.clone();
                        if let Value::Map(m) = &mut payload {
                            if let Some(c) = &o.correlation_id {
                                m.insert("correlation_id".into(), c.as_str().into());
                            }
                            if !causes.is_empty() {
                                m.insert(
                                    "cause_event_ids".into(),
                                    Value::List(causes.iter().map(|s| s.as_str().into()).collect()),
                                );
                            }
                        }
                        let input_op_id = format!("{}:result", o.operation_id);
                        match nar.submit_narrative_input(
                            &input_op_id,
                            INPUT_RECORD_TASK_RESULT,
                            payload.clone(),
                        ) {
                            Ok(_) => {
                                narrative_inputs.push(RecordedNarrativeInput {
                                    operation_id: input_op_id,
                                    input_type: INPUT_RECORD_TASK_RESULT.into(),
                                    payload,
                                });
                                self.coordinator.complete_in_flight(&o.operation_id);
                                self.intent_traces.remove(&o.operation_id);
                                self.terminal_requests
                                    .insert(o.request_id.clone(), final_status);
                                let mut answered = Value::map([
                                    ("request_id", o.request_id.as_str().into()),
                                    ("operation_id", o.operation_id.as_str().into()),
                                    (
                                        "status",
                                        if late_after_cancel {
                                            "cancelled".into()
                                        } else {
                                            r.status.as_str().into()
                                        },
                                    ),
                                ]);
                                if late_after_cancel {
                                    if let Value::Map(m) = &mut answered {
                                        m.insert("late_result_refused".into(), true.into());
                                    }
                                }
                                let mut journal_causes = causes.clone();
                                if let Some(routed_ev) = &o.routed_event_id {
                                    if !journal_causes.contains(routed_ev) {
                                        journal_causes.insert(0, routed_ev.clone());
                                    }
                                }
                                self.journal(
                                    target_tick,
                                    event::REQUEST_ANSWERED,
                                    o.correlation_id.as_deref().unwrap_or(&o.operation_id),
                                    journal_causes,
                                    answered.clone(),
                                );
                                delivered.push(answered);
                            }
                            Err(e) => {
                                still_open.push(o);
                                still_open.extend(outstanding);
                                outcome = Err(e);
                                break;
                            }
                        }
                    }
                    // The world took it and it is not finished: it stays outstanding, leaves reconciling, retries
                    // dispatch reporting if needed, and transitions Dispatched -> Acknowledged (OM-R02.T4).
                    Ok(_) => {
                        o.reconciling = false;
                        if !o.dispatch_reported {
                            match Self::notify_narrative_lifecycle(
                                nar,
                                narrative_inputs,
                                &o.request_id,
                                &o.operation_id,
                                "dispatched",
                                INPUT_RECORD_REQUEST_DISPATCHED,
                                o.correlation_id.as_deref(),
                            ) {
                                Ok(()) => o.dispatch_reported = true,
                                Err(e) => {
                                    still_open.push(o);
                                    still_open.extend(outstanding);
                                    outcome = Err(e);
                                    break;
                                }
                            }
                        }
                        if o.status == NarrativeRequestStatus::Dispatched {
                            match Self::notify_narrative_lifecycle(
                                nar,
                                narrative_inputs,
                                &o.request_id,
                                &o.operation_id,
                                "ack",
                                INPUT_RECORD_REQUEST_ACK,
                                o.correlation_id.as_deref(),
                            ) {
                                Ok(()) => o.status = NarrativeRequestStatus::Acknowledged,
                                Err(e) => {
                                    still_open.push(o);
                                    still_open.extend(outstanding);
                                    outcome = Err(e);
                                    break;
                                }
                            }
                        }
                        still_open.push(o);
                    }
                    // A request whose submit's outcome was unknown (or cancelled before world received it), and
                    // which the world now says it never took: the request is over, and the narrative is told so
                    // (NEXUS §9; I-13; INT-03.T2; INT-03.T3; NX-R01.T3; OM-R02.T4).
                    Err(e)
                        if e.code == ErrorCode::UnknownReference
                            && (o.reconciling
                                || o.status == NarrativeRequestStatus::CancelRequested) =>
                    {
                        let is_cancel = o.status == NarrativeRequestStatus::CancelRequested;
                        let final_status = if is_cancel {
                            NarrativeRequestStatus::Cancelled
                        } else {
                            NarrativeRequestStatus::Failed
                        };
                        let mut payload = Value::map([
                            ("request_id", o.request_id.as_str().into()),
                            ("status", final_status.as_str().into()),
                            (
                                "result",
                                Value::map([
                                    (
                                        "code",
                                        if is_cancel {
                                            Value::Null
                                        } else {
                                            ErrorCode::ProviderUnavailable.as_str().into()
                                        },
                                    ),
                                    (
                                        "message",
                                        if is_cancel {
                                            "request cancelled: world had no active record of it"
                                                .into()
                                        } else {
                                            "the world did not take the request: its submit failed and the world has no record of it"
                                                .into()
                                        },
                                    ),
                                ]),
                            ),
                        ]);
                        if let (Some(c), Value::Map(m)) = (&o.correlation_id, &mut payload) {
                            m.insert("correlation_id".into(), c.as_str().into());
                        }
                        let input_op_id = format!("{}:result", o.operation_id);
                        match nar.submit_narrative_input(
                            &input_op_id,
                            INPUT_RECORD_TASK_RESULT,
                            payload.clone(),
                        ) {
                            Ok(_) => {
                                narrative_inputs.push(RecordedNarrativeInput {
                                    operation_id: input_op_id,
                                    input_type: INPUT_RECORD_TASK_RESULT.into(),
                                    payload,
                                });
                                self.coordinator.complete_in_flight(&o.operation_id);
                                self.intent_traces.remove(&o.operation_id);
                                self.terminal_requests
                                    .insert(o.request_id.clone(), final_status);
                                let answered = Value::map([
                                    ("request_id", o.request_id.as_str().into()),
                                    ("operation_id", o.operation_id.as_str().into()),
                                    (
                                        "outcome",
                                        if is_cancel {
                                            "cancelled".into()
                                        } else {
                                            ErrorCode::ProviderUnavailable.as_str().into()
                                        },
                                    ),
                                    ("status", final_status.as_str().into()),
                                ]);
                                let mut journal_causes = Vec::new();
                                if let Some(routed_ev) = &o.routed_event_id {
                                    journal_causes.push(routed_ev.clone());
                                }
                                for c in &o.causation_refs {
                                    if !journal_causes.contains(c) {
                                        journal_causes.push(c.clone());
                                    }
                                }
                                self.journal(
                                    target_tick,
                                    event::REQUEST_ANSWERED,
                                    o.correlation_id.as_deref().unwrap_or(&o.operation_id),
                                    journal_causes,
                                    answered.clone(),
                                );
                                delivered.push(answered);
                            }
                            Err(err) => {
                                still_open.push(o);
                                still_open.extend(outstanding);
                                outcome = Err(err);
                                break;
                            }
                        }
                    }
                    // The status of one operation cannot be had now: that request stays outstanding (and reconciling, if
                    // it was) and the others are still asked (INT-03.T3; NEXUS §20: continue independent scopes).
                    Err(_) => still_open.push(o),
                }
            }
            self.outstanding_requests = still_open;
            outcome?;
        }

        // B5: narrative epoch at committed frontier (never advances world time, I-10)
        self.coordinator
            .advance_barrier(Barrier::B5NarrativeEpoch)?;
        let tick_before_narrative = world.get_frontier("world")?.tick;
        let suspended_before_epoch = self.narrative_suspended();
        let narrative_epoch = match narrative.as_deref_mut().filter(|_| narrative_due) {
            Some(nar) => match nar.run_epoch(world, observer, budget) {
                Ok(epoch) => {
                    // The narrative was evaluated: its wake is spent here, and only here (NX-02.T2). An epoch that fails or
                    // could not read the world, or a tick that fails before B5, leaves it owed.
                    if let Some(reasons) = narrative_wake.as_ref().filter(|_| !Self::world_unread(&epoch)) {
                        // The narrative's wake cites the commit of the tick it was spent in and the world events that tick
                        // delivered, the inputs of the epoch it asked for.
                        let mut causes: Vec<String> = vec![tick_committed_id.clone()];
                        for e in &world_events {
                            if !causes.contains(&e.event_id) {
                                causes.push(e.event_id.clone());
                            }
                        }
                        self.spend_wake(
                            ScheduledPart::Narrative,
                            reasons,
                            target_tick,
                            &tx_id,
                            causes,
                        );
                    }
                    Some(epoch)
                }
                // A suspended narrative's failing epoch is contained (I-23): the scope stays suspended, B6 is
                // skipped for it, and the others complete their tick.
                Err(_) if suspended_before_epoch => None,
                Err(e) => return Err(e),
            },
            None => None,
        };
        let tick_after_narrative = world.get_frontier("world")?.tick;
        if tick_after_narrative != tick_before_narrative {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                "narrative epoch must not advance world time (I-10)",
            ));
        }
        // A gap in the world's event stream suspends the narrative (NEXUS §10, §20: "Suspend dependent scopes when
        // providers fail. Continue independent scopes"; I-15). The narrative keeps being asked at B5, since its next
        // epoch is how it resynchronizes when the world supplies the missing event; an epoch without a gap resumes it.
        if let (Some(scope), Some(epoch)) = (self.narrative_scope.clone(), narrative_epoch.as_ref())
        {
            if Self::history_gap(epoch) {
                self.coordinator.suspend_scope(&scope);
                self.journal_scope(
                    target_tick,
                    &tx_id,
                    &scope,
                    true,
                    ErrorCode::HistoryGap.as_str(),
                );
            } else if self.coordinator.is_scope_suspended(&scope) && !Self::world_unread(epoch) {
                self.coordinator.resume_scope(&scope);
                self.journal_scope(target_tick, &tx_id, &scope, false, "epoch without a gap");
            }
        }
        let narrative_suspended = self
            .narrative_scope
            .as_deref()
            .map_or(false, |s| self.coordinator.is_scope_suspended(s));

        // B6: collect outgoing narrative requests. A suspended or non-due narrative takes no part in the routing.
        self.coordinator
            .advance_barrier(Barrier::B6RouteNarrative)?;
        let narrative_requests = if !narrative_due || narrative_suspended {
            Vec::new()
        } else {
            narrative
                .as_deref()
                .map(|n| n.pending_requests())
                .unwrap_or_default()
        };
        // A request that names an actor is put to the agency (NEXUS §14); an agency whose scope is suspended is
        // not asked, and the request waits for its next run as one the actor deferred does (I-23).
        // Requests for the world go to the world through the contract, as intents under the registered action
        // schema (NEXUS §12.3, §14): the narrative never changes world state itself.
        let mut routed: Vec<Value> = Vec::new();
        // B6 cancellation propagation (NEXUS §8 `action.cancel`, §14; OMEN §16.2; OM-R02.T4):
        // Detect any already-dispatched request that the narrative invalidated or cancelled — either explicitly
        // listed with `"status": "cancel_requested"` or omitted by a lifecycle-tracking narrative (OMEN filters
        // `CancelRequested` out of `pending_requests()`). Dispatch `Provider::cancel` to the world; on transient
        // cancel failure keep `CancelRequested` across checkpoint/restore for retry.
        if narrative.is_some() && narrative_due && !narrative_suspended && !self.outstanding_requests.is_empty() {
            let mut listed_world_ids: BTreeSet<String> = BTreeSet::new();
            let mut explicit_cancels: BTreeSet<String> = BTreeSet::new();
            for entry in &narrative_requests {
                if entry
                    .get("target_adapter")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t != request_target::WORLD)
                {
                    continue;
                }
                if let Some(rid) = entry.get("request_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    listed_world_ids.insert(rid.to_string());
                    if entry.get("status").and_then(Value::as_str)
                        == Some(NarrativeRequestStatus::CancelRequested.as_str())
                    {
                        explicit_cancels.insert(rid.to_string());
                    }
                }
            }
            let mut remaining = Vec::new();
            let mut open = std::mem::take(&mut self.outstanding_requests).into_iter();
            let mut cancel_err: Option<NexusError> = None;
            while let Some(mut o) = open.next() {
                let wants_cancel = o.status == NarrativeRequestStatus::CancelRequested
                    || explicit_cancels.contains(&o.request_id)
                    || (o.tracks_status && !listed_world_ids.contains(&o.request_id));
                if !wants_cancel {
                    remaining.push(o);
                    continue;
                }
                o.status = NarrativeRequestStatus::CancelRequested;
                if observed || o.cancel_dispatched {
                    remaining.push(o);
                    continue;
                }
                match world.cancel(&o.operation_id, NARRATIVE_CANCEL_REASON) {
                    Ok(r) if r.status == Status::Cancelled => {
                        let mut payload = Value::map([
                            ("request_id", o.request_id.as_str().into()),
                            ("status", "cancelled".into()),
                            (
                                "result",
                                Value::map([
                                    ("code", Value::Null),
                                    ("message", r.message.as_str().into()),
                                ]),
                            ),
                        ]);
                        if let (Some(c), Value::Map(m)) = (&o.correlation_id, &mut payload) {
                            m.insert("correlation_id".into(), c.as_str().into());
                        }
                        if !r.event_refs.is_empty() {
                            if let Value::Map(m) = &mut payload {
                                m.insert(
                                    "cause_event_ids".into(),
                                    Value::List(
                                        r.event_refs.iter().map(|s| s.as_str().into()).collect(),
                                    ),
                                );
                            }
                        }
                        let input_op_id = format!("{}:result", o.operation_id);
                        let delivered_res = if let Some(nar) = narrative.as_deref_mut() {
                            nar.submit_narrative_input(
                                &input_op_id,
                                INPUT_RECORD_TASK_RESULT,
                                payload.clone(),
                            )
                            .map(|_| {
                                narrative_inputs.push(RecordedNarrativeInput {
                                    operation_id: input_op_id,
                                    input_type: INPUT_RECORD_TASK_RESULT.into(),
                                    payload,
                                });
                            })
                        } else {
                            Ok(())
                        };
                        match delivered_res {
                            Ok(()) => {
                                self.coordinator.complete_in_flight(&o.operation_id);
                                self.intent_traces.remove(&o.operation_id);
                                self.terminal_requests.insert(
                                    o.request_id.clone(),
                                    NarrativeRequestStatus::Cancelled,
                                );
                                let answered = Value::map([
                                    ("request_id", o.request_id.as_str().into()),
                                    ("operation_id", o.operation_id.as_str().into()),
                                    ("outcome", "cancelled".into()),
                                    ("status", "cancelled".into()),
                                ]);
                                let mut journal_causes = r.event_refs.clone();
                                if let Some(routed_ev) = &o.routed_event_id {
                                    if !journal_causes.contains(routed_ev) {
                                        journal_causes.insert(0, routed_ev.clone());
                                    }
                                }
                                self.journal(
                                    target_tick,
                                    event::REQUEST_ANSWERED,
                                    o.correlation_id.as_deref().unwrap_or(&o.operation_id),
                                    journal_causes,
                                    answered.clone(),
                                );
                                routed.push(answered);
                            }
                            Err(err) => {
                                o.cancel_dispatched = true;
                                remaining.push(o);
                                remaining.extend(open);
                                cancel_err = Some(err);
                                break;
                            }
                        }
                    }
                    Ok(_) => {
                        o.cancel_dispatched = true;
                        remaining.push(o);
                    }
                    Err(e) if Self::is_unknown_outcome(&e) => {
                        // Transient cancel failure: keep CancelRequested with cancel_dispatched = false to retry.
                        remaining.push(o);
                    }
                    Err(_) => {
                        o.cancel_dispatched = true;
                        remaining.push(o);
                    }
                }
            }
            self.outstanding_requests = remaining;
            if let Some(err) = cancel_err {
                return Err(err);
            }
        }
        // The action schemas the world registers (NEXUS §6, §12.3): a world that declares some takes a request only
        // under one of them.
        let registered: Vec<String> = if narrative_requests.is_empty() {
            Vec::new()
        } else {
            world.describe().schemas
        };
        for (index, entry) in narrative_requests.iter().enumerate() {
            // A request for another target (the host, a disclosure) is the host's to route.
            if entry
                .get("target_adapter")
                .and_then(Value::as_str)
                .is_some_and(|t| t != request_target::WORLD)
            {
                continue;
            }
            // The contract's shape (`PendingRequest`). One that breaks it is not sent: its outcome is defined
            // (`INVALID_SCHEMA`, failed), the narrative is told when the request can be named, and the tick goes on.
            let r = match PendingRequest::from_value(entry) {
                Ok(r) => r,
                Err(e) => {
                    let request_id = entry
                        .get("request_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let operation_id =
                        format!("{}:request:{}", self.coordinator.session_id, request_id);
                    let request_correlation = entry
                        .get("correlation_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if !request_id.is_empty() {
                        let mut payload = Value::map([
                            ("request_id", request_id.as_str().into()),
                            ("status", "failed".into()),
                            (
                                "result",
                                Value::map([
                                    ("code", e.code.as_str().into()),
                                    ("message", e.message.as_str().into()),
                                ]),
                            ),
                        ]);
                        if let (Some(c), Value::Map(m)) = (&request_correlation, &mut payload) {
                            m.insert("correlation_id".into(), c.as_str().into());
                        }
                        if let Some(nar) = narrative.as_deref_mut() {
                            let input_op_id = format!("{operation_id}:result");
                            nar.submit_narrative_input(
                                &input_op_id,
                                INPUT_RECORD_TASK_RESULT,
                                payload.clone(),
                            )?;
                            narrative_inputs.push(RecordedNarrativeInput {
                                operation_id: input_op_id,
                                input_type: INPUT_RECORD_TASK_RESULT.into(),
                                payload,
                            });
                        }
                    }
                    let routed_entry_val = Value::map([
                        ("request_id", request_id.as_str().into()),
                        ("operation_id", operation_id.as_str().into()),
                        ("index", (index as i64).into()),
                        ("outcome", e.code.as_str().into()),
                        ("status", "failed".into()),
                        ("message", e.message.as_str().into()),
                    ]);
                    let corr = request_correlation
                        .as_deref()
                        .or_else(|| (!request_id.is_empty()).then_some(request_id.as_str()));
                    self.route(target_tick, &mut routed, routed_entry_val, corr, &[]);
                    continue;
                }
            };
            // Read optional lifecycle status (OMEN §16.2; OM-R02.T4): if present, it must name one of the canonical
            // `NarrativeRequestStatus` values.
            let entry_status = match entry.get("status") {
                None | Some(Value::Null) => None,
                Some(Value::Str(s)) => match NarrativeRequestStatus::parse(s) {
                    Some(st) => Some(st),
                    None => {
                        let operation_id =
                            format!("{}:request:{}", self.coordinator.session_id, r.request_id);
                        let e = NexusError::new(
                            ErrorCode::InvalidSchema,
                            format!("unknown narrative request status {s:?}"),
                        );
                        let entry = Self::fail_request(
                            narrative.as_deref_mut(),
                            narrative_inputs,
                            &r.request_id,
                            &operation_id,
                            &e,
                            r.correlation_id.as_deref(),
                            &r.causation_refs,
                        )?;
                        self.terminal_requests
                            .insert(r.request_id.clone(), NarrativeRequestStatus::Failed);
                        self.route(
                            target_tick,
                            &mut routed,
                            entry,
                            r.correlation_id.as_deref(),
                            &r.causation_refs,
                        );
                        continue;
                    }
                },
                Some(_) => {
                    let operation_id =
                        format!("{}:request:{}", self.coordinator.session_id, r.request_id);
                    let e = NexusError::new(
                        ErrorCode::InvalidSchema,
                        "a pending request's status must be a string, or absent",
                    );
                    let entry = Self::fail_request(
                        narrative.as_deref_mut(),
                        narrative_inputs,
                        &r.request_id,
                        &operation_id,
                        &e,
                        r.correlation_id.as_deref(),
                        &r.causation_refs,
                    )?;
                    self.terminal_requests
                        .insert(r.request_id.clone(), NarrativeRequestStatus::Failed);
                    self.route(
                        target_tick,
                        &mut routed,
                        entry,
                        r.correlation_id.as_deref(),
                        &r.causation_refs,
                    );
                    continue;
                }
            };
            let tracks_status = entry_status.is_some();
            let request_id = r.request_id.clone();
            // The request's trace (NX-R01.T3; NEXUS §10, §14, §20): its correlation, and as causes the events it named
            // plus those of the tick it is routed in (the world events this step delivered at B4).
            let request_correlation = r.correlation_id.clone();
            // The routing record is caused by the commit of the tick it is routed in, the world events that tick
            // delivered, and what the request itself named.
            let mut request_causes = vec![tick_committed_id.clone()];
            for e in &world_events {
                if !request_causes.contains(&e.event_id) {
                    request_causes.push(e.event_id.clone());
                }
            }
            for c in &r.causation_refs {
                if !request_causes.contains(c) {
                    request_causes.push(c.clone());
                }
            }
            let operation_id = format!("{}:request:{}", self.coordinator.session_id, request_id);
            // Refuse re-dispatching a cancelled request (always) or any terminal request for a lifecycle-tracking
            // narrative (`tracks_status`, e.g. OMEN; OM-R02.T4): zero repeated world effects. Transport-failure
            // retries without lifecycle status remain permitted per OMEN §16.2.
            if let Some(&term) = self.terminal_requests.get(&request_id) {
                if term == NarrativeRequestStatus::Cancelled || tracks_status {
                    let entry = Value::map([
                        ("request_id", request_id.as_str().into()),
                        ("operation_id", operation_id.as_str().into()),
                        ("outcome", ErrorCode::InvalidTransition.as_str().into()),
                        ("status", term.as_str().into()),
                    ]);
                    self.route(
                        target_tick,
                        &mut routed,
                        entry,
                        request_correlation.as_deref(),
                        &request_causes,
                    );
                    continue;
                }
            }
            // A request already sent and outstanding at the world is not sent again (I-12: "Duplicate messages cannot
            // duplicate effects"). A narrative lists a request until it is told how it ended (NEXUS 12.3), so one the
            // world has not finished is still listed at the narrative's next runs; its result is delivered at the B4
            // after the world commits it.
            if self
                .outstanding_requests
                .iter()
                .any(|o| o.request_id == request_id)
            {
                continue;
            }
            // A request explicitly marked `cancel_requested` that was never in `outstanding_requests`: reconcile
            // against `world.status` if needed, or finalize `Cancelled` without submitting to the world (OM-R02.T4).
            if entry_status == Some(NarrativeRequestStatus::CancelRequested) {
                if !observed {
                    match world.status(&operation_id) {
                        Ok(rec) if !rec.status.is_terminal() => {
                            let _ = self.coordinator.track_in_flight(&operation_id);
                            let mut o = OutstandingRequest::new(
                                &request_id,
                                &operation_id,
                                target_tick,
                                request_correlation.clone(),
                                request_causes.clone(),
                            );
                            o.status = NarrativeRequestStatus::CancelRequested;
                            o.dispatch_reported = true;
                            o.tracks_status = true;
                            match world.cancel(&operation_id, NARRATIVE_CANCEL_REASON) {
                                Ok(cr) if cr.status == Status::Cancelled => {
                                    self.coordinator.complete_in_flight(&operation_id);
                                    let mut payload = Value::map([
                                        ("request_id", request_id.as_str().into()),
                                        ("status", "cancelled".into()),
                                        ("result", Value::map([("code", Value::Null), ("message", cr.message.as_str().into())])),
                                    ]);
                                    if let (Some(c), Value::Map(m)) = (&request_correlation, &mut payload) {
                                        m.insert("correlation_id".into(), c.as_str().into());
                                    }
                                    if let Some(nar) = narrative.as_deref_mut() {
                                        let input_op_id = format!("{operation_id}:result");
                                        nar.submit_narrative_input(&input_op_id, INPUT_RECORD_TASK_RESULT, payload.clone())?;
                                        narrative_inputs.push(RecordedNarrativeInput { operation_id: input_op_id, input_type: INPUT_RECORD_TASK_RESULT.into(), payload });
                                    }
                                    self.terminal_requests.insert(request_id.clone(), NarrativeRequestStatus::Cancelled);
                                    let entry = Value::map([("request_id", request_id.as_str().into()), ("operation_id", operation_id.as_str().into()), ("outcome", "cancelled".into()), ("status", "cancelled".into())]);
                                    self.route(target_tick, &mut routed, entry, request_correlation.as_deref(), &request_causes);
                                }
                                Ok(_) => {
                                    o.cancel_dispatched = true;
                                    self.outstanding_requests.push(o);
                                }
                                Err(e) if Self::is_unknown_outcome(&e) => {
                                    self.outstanding_requests.push(o);
                                }
                                Err(_) => {
                                    o.cancel_dispatched = true;
                                    self.outstanding_requests.push(o);
                                }
                            }
                            continue;
                        }
                        Ok(_) | Err(_) => {}
                    }
                }
                let mut payload = Value::map([
                    ("request_id", request_id.as_str().into()),
                    ("status", "cancelled".into()),
                    ("result", Value::map([("code", Value::Null), ("message", "cancelled before world execution".into())])),
                ]);
                if let (Some(c), Value::Map(m)) = (&request_correlation, &mut payload) {
                    m.insert("correlation_id".into(), c.as_str().into());
                }
                if let Some(nar) = narrative.as_deref_mut() {
                    let input_op_id = format!("{operation_id}:result");
                    nar.submit_narrative_input(&input_op_id, INPUT_RECORD_TASK_RESULT, payload.clone())?;
                    narrative_inputs.push(RecordedNarrativeInput { operation_id: input_op_id, input_type: INPUT_RECORD_TASK_RESULT.into(), payload });
                }
                self.terminal_requests.insert(request_id.clone(), NarrativeRequestStatus::Cancelled);
                let entry = Value::map([("request_id", request_id.as_str().into()), ("operation_id", operation_id.as_str().into()), ("outcome", "cancelled".into()), ("status", "cancelled".into())]);
                self.route(target_tick, &mut routed, entry, request_correlation.as_deref(), &request_causes);
                continue;
            }
            // Post-restore or already-dispatched reconciliation (OMEN §27.3 step 6; OM-R02.T4): check the world's
            // receipt store before dispatching so a crash after `world.submit` never duplicates an operation.
            if matches!(
                entry_status,
                Some(NarrativeRequestStatus::Dispatched | NarrativeRequestStatus::Acknowledged)
            ) {
                match world.status(&operation_id) {
                    Ok(rec) if rec.status.is_terminal() => {
                        let final_status = NarrativeRequestStatus::from_receipt_status(rec.status);
                        let mut payload = Value::map([
                            ("request_id", request_id.as_str().into()),
                            ("status", final_status.as_str().into()),
                            (
                                "result",
                                Value::map([
                                    ("code", rec.code.map(|c| c.as_str().into()).unwrap_or(Value::Null)),
                                    ("message", rec.message.as_str().into()),
                                ]),
                            ),
                        ]);
                        if let Value::Map(m) = &mut payload {
                            if let Some(c) = &request_correlation {
                                m.insert("correlation_id".into(), c.as_str().into());
                            }
                            if !rec.event_refs.is_empty() {
                                m.insert(
                                    "cause_event_ids".into(),
                                    Value::List(rec.event_refs.iter().map(|s| s.as_str().into()).collect()),
                                );
                            }
                        }
                        if let Some(nar) = narrative.as_deref_mut() {
                            let input_op_id = format!("{operation_id}:result");
                            nar.submit_narrative_input(&input_op_id, INPUT_RECORD_TASK_RESULT, payload.clone())?;
                            narrative_inputs.push(RecordedNarrativeInput { operation_id: input_op_id, input_type: INPUT_RECORD_TASK_RESULT.into(), payload });
                        }
                        self.coordinator.complete_in_flight(&operation_id);
                        self.terminal_requests.insert(request_id.clone(), final_status);
                        let answered = Value::map([
                            ("request_id", request_id.as_str().into()),
                            ("operation_id", operation_id.as_str().into()),
                            ("status", rec.status.as_str().into()),
                        ]);
                        self.journal(
                            target_tick,
                            event::REQUEST_ANSWERED,
                            request_correlation.as_deref().unwrap_or(&operation_id),
                            rec.event_refs.clone(),
                            answered.clone(),
                        );
                        routed.push(answered);
                        continue;
                    }
                    Ok(rec) => {
                        let _ = self.coordinator.track_in_flight(&operation_id);
                        let mut o = OutstandingRequest::new(
                            &request_id,
                            &operation_id,
                            target_tick,
                            request_correlation.clone(),
                            request_causes.clone(),
                        );
                        o.status = NarrativeRequestStatus::Acknowledged;
                        o.dispatch_reported = true;
                        o.tracks_status = tracks_status;
                        self.outstanding_requests.push(o);
                        let entry = Value::map([
                            ("request_id", request_id.as_str().into()),
                            ("operation_id", operation_id.as_str().into()),
                            ("outcome", rec.status.as_str().into()),
                        ]);
                        self.route(target_tick, &mut routed, entry, request_correlation.as_deref(), &request_causes);
                        continue;
                    }
                    Err(e) if Self::is_unknown_outcome(&e) => {
                        let _ = self.coordinator.track_in_flight(&operation_id);
                        let mut o = OutstandingRequest::new(
                            &request_id,
                            &operation_id,
                            target_tick,
                            request_correlation.clone(),
                            request_causes.clone(),
                        );
                        o.reconciling = true;
                        o.dispatch_reported = true;
                        o.tracks_status = tracks_status;
                        self.outstanding_requests.push(o);
                        continue;
                    }
                    Err(_) => {}
                }
            }
            let actor = r.actor_id.clone();
            // NEXUS §14: "Apply world constraints before accepting a request." A world that is only observed takes
            // none, and a world takes a request only under an action schema it registers (NEXUS §12.3: "Map graph
            // requests to world operations through registered action schemas"). Such a request is over before any
            // actor is asked: the narrative is told, and nothing is sent.
            let unroutable = if observed {
                Some(Self::observed_world())
            } else if !registered.is_empty() && !registered.iter().any(|s| s == &r.action_type) {
                Some(NexusError::new(
                    ErrorCode::UnknownReference,
                    format!("the world registers no action schema {:?}", r.action_type),
                ))
            } else {
                None
            };
            if let Some(e) = unroutable {
                let entry = Self::fail_request(
                    narrative.as_deref_mut(),
                    narrative_inputs,
                    &request_id,
                    &operation_id,
                    &e,
                    request_correlation.as_deref(),
                    &r.causation_refs,
                )?;
                self.route(
                    target_tick,
                    &mut routed,
                    entry,
                    request_correlation.as_deref(),
                    &request_causes,
                );
                continue;
            }
            // NEXUS §11: reject lossy tick_unit mappings for deadlines that require exact time. The request alone is
            // refused, with a defined outcome (`INVALID_SCHEMA`, failed) told to the narrative; the tick goes on.
            if let Some(Err(e)) = r
                .deadline_tick
                .map(|deadline| Self::map_deadline(deadline, self.world_tick_unit))
            {
                let entry = Self::fail_request(
                    narrative.as_deref_mut(),
                    narrative_inputs,
                    &request_id,
                    &operation_id,
                    &e,
                    request_correlation.as_deref(),
                    &r.causation_refs,
                )?;
                self.route(
                    target_tick,
                    &mut routed,
                    entry,
                    request_correlation.as_deref(),
                    &request_causes,
                );
                continue;
            }
            // Backpressure at B6 (NEXUS §20; I-20; INT-03.T5): `queue_depth()` counts both `pending_outcomes` and
            // `outstanding_requests`. When at or above `max_queue_depth`, hold the narrative request as deferred
            // without submitting to the world or dropping it; the narrative keeps it open for the next permitted B6.
            if self.queue_depth() >= self.coordinator.limits.max_queue_depth {
                let entry = Value::map([
                    ("request_id", request_id.as_str().into()),
                    ("operation_id", operation_id.as_str().into()),
                    ("outcome", "deferred".into()),
                    ("reason", ErrorCode::WorkLimitReached.as_str().into()),
                ]);
                self.route(
                    target_tick,
                    &mut routed,
                    entry,
                    request_correlation.as_deref(),
                    &request_causes,
                );
                continue;
            }
            let graph_id = r.graph_id.clone().unwrap_or_default();
            // NEXUS §14 (AUTH-003, AUTH-004): a request that names an actor is the narrative asking, not deciding.
            // It is a motivation request put to the actor's decision authority, which accepts, refuses or defers
            // (rule 3: a message with a fixed default, refusal); the world sees it only on acceptance. Only a graph
            // that holds the execution authority, over the actor or over the operation for it (assigned by the host or
            // by content, `assign_execution_authority`, `declare_operations`), sends a request straight through to the
            // world, its executor; a request naming no one is an opportunity the world may take up.
            let class = match &actor {
                Some(a) if !self.executes_directly(&graph_id, a, &r.action_type) => {
                    InterventionClass::RequestMotivation
                }
                Some(_) => InterventionClass::DirectExecution,
                None => InterventionClass::EstablishOpportunity,
            };
            let mut motivation_auth: Option<(String, u64)> = None;
            if class == InterventionClass::RequestMotivation {
                // NEXUS §7, §14, AUTH-005: check decision authority BEFORE putting the request to the agency slot.
                // If another controller holds `family::DECISIONS` Decision authority over the actor (under any of its
                // registered names or whole-family), this composition's agency is not the actor's decision authority
                // and must not be asked (no decision point call, no journal write, no non-controller Defer/Refuse).
                if let Some(e) = actor.as_deref().and_then(|a| self.decision_unauthorised(a)) {
                    let entry = Self::fail_request(
                        narrative.as_deref_mut(),
                        narrative_inputs,
                        &request_id,
                        &operation_id,
                        &e,
                        request_correlation.as_deref(),
                        &r.causation_refs,
                    )?;
                    self.route(
                        target_tick,
                        &mut routed,
                        entry,
                        request_correlation.as_deref(),
                        &request_causes,
                    );
                    continue;
                }
                let req = NarrativeRequest {
                    request_id: request_id.clone(),
                    class,
                    graph_id: graph_id.clone(),
                    occurrence_id: r.occurrence_id.clone().unwrap_or_default(),
                    role_id: r.role_id.clone(),
                    actor_id: actor.clone(),
                    action_type: r.action_type.clone(),
                    parameters: r.parameters.clone(),
                    expiry_tick: r.deadline_tick,
                    correlation_id: r.correlation_id.clone().unwrap_or_default(),
                }
                .with_causation(request_causes.clone());
                let agency_present = agency.is_some();
                let decision = match agency.as_deref_mut().filter(|_| agency_active) {
                    Some(ag) => ag.narrative_request(&req)?,
                    None if agency_present => InterventionDecision::Defer,
                    None => InterventionDecision::Refuse {
                        reason: "NO_DECISION_HANDLER".into(),
                    },
                };
                let (outcome, status) = match decision {
                    InterventionDecision::Accept => (None, None),
                    InterventionDecision::Defer => (Some("deferred".to_string()), None),
                    InterventionDecision::Refuse { reason } => {
                        // The narrative is told its request failed, and why, as a task result (NEXUS §12.3; NX-R01.T3).
                        let mut payload = Value::map([
                            ("request_id", request_id.as_str().into()),
                            ("status", "failed".into()),
                            (
                                "result",
                                Value::map([
                                    ("code", reason.as_str().into()),
                                    (
                                        "message",
                                        format!(
                                            "refused by the actor's decision authority: {reason}"
                                        )
                                        .into(),
                                    ),
                                ]),
                            ),
                        ]);
                        if let Value::Map(m) = &mut payload {
                            if let Some(c) = request_correlation.as_deref().filter(|s| !s.is_empty()) {
                                m.insert("correlation_id".into(), c.into());
                            }
                            if !r.causation_refs.is_empty() {
                                m.insert(
                                    "cause_event_ids".into(),
                                    Value::List(
                                        r.causation_refs.iter().map(|s| s.as_str().into()).collect(),
                                    ),
                                );
                            }
                        }
                        if let Some(nar) = narrative.as_deref_mut() {
                            let input_op_id = format!("{operation_id}:result");
                            nar.submit_narrative_input(
                                &input_op_id,
                                INPUT_RECORD_TASK_RESULT,
                                payload.clone(),
                            )?;
                            narrative_inputs.push(RecordedNarrativeInput {
                                operation_id: input_op_id,
                                input_type: INPUT_RECORD_TASK_RESULT.into(),
                                payload,
                            });
                        }
                        self.terminal_requests
                            .insert(request_id.clone(), NarrativeRequestStatus::Failed);
                        (Some(format!("refused:{reason}")), Some("failed"))
                    }
                };
                if let Some(outcome) = outcome {
                    let mut entry = Value::map([
                        ("request_id", request_id.as_str().into()),
                        ("operation_id", operation_id.as_str().into()),
                        ("outcome", outcome.into()),
                    ]);
                    if let (Some(st), Value::Map(m)) = (status, &mut entry) {
                        m.insert("status".into(), st.into());
                    }
                    self.route(
                        target_tick,
                        &mut routed,
                        entry,
                        request_correlation.as_deref(),
                        &request_causes,
                    );
                    continue;
                }
                // NEXUS §7, §14, AUTH-005, AUTH-006: an accepted motivation request acts on behalf of the actor's
                // decision authority and must pass the same execution-authority fence as any B3 agency intent before
                // querying lease authorization or submitting to the world (refusing when another graph owns execution
                // of this operation, or another executor holds `family::DECISIONS` without an agency carve-out).
                if let Some(e) = actor
                    .as_deref()
                    .and_then(|a| self.execution_unauthorised(a, &r.action_type))
                {
                    let entry = Self::fail_request(
                        narrative.as_deref_mut(),
                        narrative_inputs,
                        &request_id,
                        &operation_id,
                        &e,
                        request_correlation.as_deref(),
                        &r.causation_refs,
                    )?;
                    self.route(
                        target_tick,
                        &mut routed,
                        entry,
                        request_correlation.as_deref(),
                        &request_causes,
                    );
                    continue;
                }
                // Accepted by the actor's decision authority (NEXUS §9, §14; ED-A020; OM-04.T2): obtain the accepting
                // decision authority's world decision-lease authorization across the actor's registered names so the
                // world's lease fence validates it at admission and commit (I-14).
                if let (Some(ag), Some(a)) = (
                    agency.as_deref_mut().filter(|_| agency_active),
                    actor.as_deref(),
                ) {
                    let names: Vec<String> =
                        self.names_of(a).1.into_iter().map(str::to_string).collect();
                    for name in &names {
                        if let Some(auth) = ag.decision_authorization(name) {
                            motivation_auth = Some(auth);
                            break;
                        }
                    }
                }
            }
            // NEXUS §13, ED-A020: resolve the actor to its registered world entity so the world's decision-lease
            // fence, entity denials/restrictions, and emitted events all see the world entity consistently with the
            // registered execution partition.
            let world_actor = actor
                .as_deref()
                .map(|a| self.world_entity_of(a).to_string());
            let (issuer_id, execution_epoch) = if class == InterventionClass::DirectExecution {
                let epoch = if let Some(wa) = world_actor.as_deref() {
                    if let Some(grant) = self
                        .execution_partitions
                        .get(&(wa.to_string(), r.action_type.clone()))
                    {
                        if grant.holder == graph_id {
                            Some(grant.epoch)
                        } else {
                            None
                        }
                    } else if !observed
                        && registered
                            .iter()
                            .any(|s| s == REGISTER_DECISION_PROVIDER_ACTION)
                    {
                        self.register_partition(
                            world,
                            wa,
                            &r.action_type,
                            &graph_id,
                            target_tick,
                            "grant",
                        )?
                    } else {
                        None
                    }
                } else {
                    None
                };
                (format!("{}:narrative", self.coordinator.session_id), epoch)
            } else if let Some((issuer, epoch)) = motivation_auth {
                (issuer, Some(epoch))
            } else {
                (format!("{}:narrative", self.coordinator.session_id), None)
            };
            let intent = Intent {
                operation_id: operation_id.clone(),
                issuer_id,
                actor_ref: world_actor,
                action_type: r.action_type.clone(),
                schema_version: 1,
                // The world's next tick, in its own unit (NEXUS 11: the next permitted boundary).
                effective_tick: Some(world_target + 1),
                expected_revisions: BTreeMap::new(),
                execution_epoch,
                parameters: r.parameters.clone(),
            }
            .with_causation(request_causes.clone());
            let intent = match request_correlation.as_deref() {
                Some(c) => intent.with_correlation(c),
                None => intent,
            };
            let routed_entry = |outcome: &str| {
                Value::map([
                    ("request_id", request_id.as_str().into()),
                    ("operation_id", operation_id.as_str().into()),
                    ("outcome", outcome.into()),
                ])
            };
            let submitted = match self.coordinator.track_in_flight(&operation_id) {
                // The in-flight limit (I-20): the request is held over, not failed. The narrative keeps it and it is
                // routed at the next permitted boundary (NEXUS §11).
                Err(e) => {
                    let entry = Value::map([
                        ("request_id", request_id.as_str().into()),
                        ("operation_id", operation_id.as_str().into()),
                        ("outcome", "deferred".into()),
                        ("reason", e.code.as_str().into()),
                    ]);
                    self.route(
                        target_tick,
                        &mut routed,
                        entry,
                        request_correlation.as_deref(),
                        &request_causes,
                    );
                    Ok(None)
                }
                Ok(()) => self.send_intent(world, &intent.without_tracing()).map(Some),
            };
            match submitted {
                // Held over: its entry is already in the report.
                Ok(None) => {}
                Ok(Some(rec)) => {
                    if rec.status.is_terminal() {
                        self.coordinator.complete_in_flight(&operation_id);
                    }
                    let entry = routed_entry(rec.status.as_str());
                    let routed_event_id = self.route(
                        target_tick,
                        &mut routed,
                        entry,
                        request_correlation.as_deref(),
                        &request_causes,
                    );
                    let idx = self.outstanding_requests.len();
                    self.outstanding_requests.push(OutstandingRequest {
                        routed_event_id,
                        status: NarrativeRequestStatus::Dispatched,
                        dispatch_reported: false,
                        cancel_dispatched: false,
                        tracks_status,
                        ..OutstandingRequest::new(
                            &request_id,
                            &operation_id,
                            target_tick,
                            request_correlation.clone(),
                            request_causes.clone(),
                        )
                    });
                    if let Some(nar) = narrative.as_deref_mut() {
                        Self::notify_narrative_lifecycle(
                            nar,
                            narrative_inputs,
                            &request_id,
                            &operation_id,
                            "dispatched",
                            INPUT_RECORD_REQUEST_DISPATCHED,
                            request_correlation.as_deref(),
                        )?;
                    }
                    self.outstanding_requests[idx].dispatch_reported = true;
                }
                Err(e) => {
                    // The world did not answer, or answered with an error that says nothing about whether it took the
                    // operation (a timeout, `PROVIDER_UNAVAILABLE`: NEXUS §9 "Before retrying an operation with an
                    // unknown result, query its status. If the receiver cannot establish status or deduplicate, retain the
                    // operation in reconciliation. Do not issue another irreversible operation."; I-13). A refusal that
                    // names the operation as not taken (`Rejected`, `DuplicateConflict`, a validation error) is final
                    // and MUST NOT consult `world.status` (INT-03.T3).
                    let reconciled = if Self::is_unknown_outcome(&e) {
                        Self::reconcile_unknown_outcome(world, &operation_id)
                    } else {
                        Ok(None)
                    };
                    match reconciled {
                        // The world took it: it is outstanding like any other, and its result returns at a B4.
                        Ok(Some(rec)) => {
                            let entry = routed_entry(rec.status.as_str());
                            let routed_event_id = self.route(
                                target_tick,
                                &mut routed,
                                entry,
                                request_correlation.as_deref(),
                                &request_causes,
                            );
                            let idx = self.outstanding_requests.len();
                            self.outstanding_requests.push(OutstandingRequest {
                                routed_event_id,
                                status: NarrativeRequestStatus::Dispatched,
                                dispatch_reported: false,
                                cancel_dispatched: false,
                                tracks_status,
                                ..OutstandingRequest::new(
                                    &request_id,
                                    &operation_id,
                                    target_tick,
                                    request_correlation.clone(),
                                    request_causes.clone(),
                                )
                            });
                            if let Some(nar) = narrative.as_deref_mut() {
                                Self::notify_narrative_lifecycle(
                                    nar,
                                    narrative_inputs,
                                    &request_id,
                                    &operation_id,
                                    "dispatched",
                                    INPUT_RECORD_REQUEST_DISPATCHED,
                                    request_correlation.as_deref(),
                                )?;
                            }
                            self.outstanding_requests[idx].dispatch_reported = true;
                        }
                        // The world cannot say (its status is unavailable too): the operation is kept in reconciliation, not
                        // failed and not sent again (I-13). The narrative is told it is being reconciled; its entry says so.
                        Err(status_err)
                            if Self::is_unknown_outcome(&e)
                                && Self::is_unknown_outcome(&status_err) =>
                        {
                            let entry = Value::map([
                                ("request_id", request_id.as_str().into()),
                                ("operation_id", operation_id.as_str().into()),
                                ("outcome", "reconciling".into()),
                                ("reason", e.code.as_str().into()),
                            ]);
                            let routed_event_id = self.route(
                                target_tick,
                                &mut routed,
                                entry,
                                request_correlation.as_deref(),
                                &request_causes,
                            );
                            let idx = self.outstanding_requests.len();
                            self.outstanding_requests.push(OutstandingRequest {
                                reconciling: true,
                                routed_event_id,
                                status: NarrativeRequestStatus::Dispatched,
                                dispatch_reported: false,
                                cancel_dispatched: false,
                                tracks_status,
                                ..OutstandingRequest::new(
                                    &request_id,
                                    &operation_id,
                                    target_tick,
                                    request_correlation.clone(),
                                    request_causes.clone(),
                                )
                            });
                            if let Some(nar) = narrative.as_deref_mut() {
                                Self::notify_narrative_lifecycle(
                                    nar,
                                    narrative_inputs,
                                    &request_id,
                                    &operation_id,
                                    "dispatched",
                                    INPUT_RECORD_REQUEST_DISPATCHED,
                                    request_correlation.as_deref(),
                                )?;
                            }
                            self.outstanding_requests[idx].dispatch_reported = true;
                        }
                        // The world did not take it (it says so), or it says so through a status it can answer: the request
                        // is over, the narrative is told now, as it is told a refusal (NEXUS §12.3), and nothing is left
                        // outstanding for a status the world will never have.
                        _ => {
                            self.coordinator.complete_in_flight(&operation_id);
                            let mut payload = Value::map([
                                ("request_id", request_id.as_str().into()),
                                ("status", "failed".into()),
                                (
                                    "result",
                                    Value::map([
                                        ("code", e.code.as_str().into()),
                                        ("message", e.message.as_str().into()),
                                    ]),
                                ),
                            ]);
                            if let Value::Map(m) = &mut payload {
                                if let Some(c) = request_correlation.as_deref().filter(|s| !s.is_empty()) {
                                    m.insert("correlation_id".into(), c.into());
                                }
                                if !r.causation_refs.is_empty() {
                                    m.insert(
                                        "cause_event_ids".into(),
                                        Value::List(
                                            r.causation_refs.iter().map(|s| s.as_str().into()).collect(),
                                        ),
                                    );
                                }
                            }
                            if let Some(nar) = narrative.as_deref_mut() {
                                let input_op_id = format!("{operation_id}:result");
                                nar.submit_narrative_input(
                                    &input_op_id,
                                    INPUT_RECORD_TASK_RESULT,
                                    payload.clone(),
                                )?;
                                narrative_inputs.push(RecordedNarrativeInput {
                                    operation_id: input_op_id,
                                    input_type: INPUT_RECORD_TASK_RESULT.into(),
                                    payload,
                                });
                            }
                            self.terminal_requests
                                .insert(request_id.clone(), NarrativeRequestStatus::Failed);
                            // The entry says the request is over, as a delivered result's does (`status`).
                            let mut entry = routed_entry(e.code.as_str());
                            if let Value::Map(m) = &mut entry {
                                m.insert("status".into(), "failed".into());
                            }
                            self.route(
                                target_tick,
                                &mut routed,
                                entry,
                                request_correlation.as_deref(),
                                &request_causes,
                            );
                        }
                    }
                }
            }
        }
        routed.extend(delivered);

        // B7: publish
        self.coordinator.advance_barrier(Barrier::B7PublishHost)?;

        Ok(TickReport {
            tick: target_tick,
            world_frontier: Some(world_frontier),
            submitted_receipts,
            final_receipts,
            world_events,
            narrative_epoch,
            narrative_requests,
            routed_requests: routed,
            history_gap,
        })
    }
}

/// The first entry at which two lists differ: the actual one, or the expected one where the actual list ended.
fn first_difference(expected: &[String], actual: &[String]) -> Option<String> {
    for i in 0..expected.len().max(actual.len()) {
        match (expected.get(i), actual.get(i)) {
            (Some(e), Some(a)) if e == a => continue,
            (_, Some(a)) => return Some(a.clone()),
            (Some(e), None) => return Some(e.clone()),
            (None, None) => break,
        }
    }
    None
}

/// A provider's question the record does not answer, as a divergence of that provider (NEXUS 19).
fn external_divergence(m: ReplayMismatch, tick: Tick, entry: Option<usize>) -> Divergence {
    let report = DivergenceReport {
        tick,
        component: m.actual_call.clone(),
        expected: m.expected,
        actual: m.actual,
        first_differing_event: None,
        first_differing_receipt: None,
    };
    Divergence {
        report,
        entry,
        expected_frontier: None,
        actual_frontier: None,
        input: Some(m.actual_call),
    }
}

/// The name a divergence gives a host's input: its call, and the operation it concerns where its arguments name one.
fn input_label(call: &str, args: &Value) -> String {
    match args.get("operation_id").and_then(Value::as_str) {
        Some(op) => format!("{call} {op}"),
        None => call.to_string(),
    }
}

/// What one replayed step came to ([`Replay::step`]): the step's own result, as `step_tick` gives it (a step the
/// record holds as failed fails again), and the first divergence from the record, if the step left it.
#[derive(Debug)]
pub struct ReplayedStep {
    pub result: Result<TickReport>,
    pub divergence: Option<Divergence>,
}

/// A replay of a [`RunRecord`] on a host's own composition, entry by entry (NEXUS 19, I-18), begun with
/// [`Composition::replay_begin`]. The host looks at the next entry ([`peek`](Self::peek)) and gives it again: one of
/// the composition's own inputs with [`input`](Self::input), an input the host gave one of its own parts by doing it
/// again itself and saying what came of it with [`host_input`](Self::host_input), a step with [`step`](Self::step),
/// which runs the parts the host passes (a live agency answered by its providers from the record) and answers the rest
/// from the record, and returns the step's report with the first divergence. [`finish`](Self::finish) checks that the
/// whole record was replayed and every recorded provider answer asked. A host passes its agency at every step or at
/// none, and the same for the narrative: the record's answers are given in order.
pub struct Replay<'r> {
    record: &'r RunRecord,
    next: usize,
    collector: ReplayCollector,
    narrative: ReplayNarrative,
    /// Whether each step takes the recorded scheduling (the record-driven replay, with no host to give it), or the
    /// host gives its own and the step compares it with the record's (a host's replay).
    scheduling_from_record: bool,
}

impl<'r> Replay<'r> {
    /// The next entry to give again, with its position in the record, or none at the end.
    pub fn peek(&self) -> Option<(usize, &'r RunEntry)> {
        self.record.entries.get(self.next).map(|e| (self.next, e))
    }

    fn not_next(&self, wanted: &str) -> NexusError {
        let found = match self.record.entries.get(self.next) {
            Some(RunEntry::Input(i)) => format!("the input {:?}", i.call),
            Some(RunEntry::Step(s)) => format!("the step to tick {}", s.target_tick),
            None => "the end of the record".to_string(),
        };
        NexusError::new(
            ErrorCode::PreconditionFailed,
            format!("entry {} is {found}, not {wanted}", self.next),
        )
    }

    /// Gives the next entry, one of the composition's own inputs (a host intent, a hand-over, a presentation), again on
    /// `comp` and compares its result, and the world's state after it, with the record's. `PreconditionFailed` where the
    /// next entry is not one.
    pub fn input<W>(&mut self, comp: &mut Composition, world: &mut W) -> Result<Option<Divergence>>
    where
        W: Provider + Checkpoint,
    {
        match self.record.entries.get(self.next) {
            Some(RunEntry::Input(given)) if input::is_composition_input(&given.call) => {
                let index = self.next;
                self.next += 1;
                comp.replay_input(index, given, world)
            }
            _ => Err(self.not_next("one of the composition's own inputs")),
        }
    }

    /// Takes the host's word for an input it gave one of its own parts again (the next entry, recorded with
    /// [`Composition::input_recorded`]): its name `call`, its `args` and what came of it, `result`. The first
    /// divergence, named by the input, where the host gave another input than the record's here (component `input`:
    /// another name, or other arguments), where its result differs (`host`), or where the world's or the agency's state
    /// after it differs from the record's (`world`, `agency`; `agency` is the one the host's input reached, when the
    /// record kept its hash).
    pub fn host_input<W>(
        &mut self,
        comp: &Composition,
        call: &str,
        args: &Value,
        result: Value,
        world: &W,
        agency: Option<&dyn DecisionCollector>,
    ) -> Result<Option<Divergence>>
    where
        W: Provider + Checkpoint + ?Sized,
    {
        let index = self.next;
        let label = input_label(call, args);
        let diverge =
            |component: &str, expected: String, actual: String| -> Result<Option<Divergence>> {
                let report = DivergenceReport {
                    tick: comp.coordinator.tick(),
                    component: component.into(),
                    expected,
                    actual,
                    first_differing_event: None,
                    first_differing_receipt: None,
                };
                Ok(Some(Divergence {
                    report,
                    entry: Some(index),
                    expected_frontier: None,
                    actual_frontier: Some(world.get_frontier(journal::WORLD)?),
                    input: Some(label.clone()),
                }))
            };
        let given = match self.record.entries.get(index) {
            Some(RunEntry::Input(given))
                if given.call == call && !input::is_composition_input(call) =>
            {
                given
            }
            other => {
                let expected = match other {
                    Some(RunEntry::Input(i)) => i.call.clone(),
                    Some(RunEntry::Step(s)) => format!("step_tick {}", s.target_tick),
                    None => "<the end of the record>".to_string(),
                };
                return diverge("input", expected, call.to_string());
            }
        };
        self.next += 1;
        if *args != given.args {
            return diverge("input", json::hash(&given.args), json::hash(args));
        }
        if result != given.result {
            return diverge("host", json::encode(&given.result), json::encode(&result));
        }
        if let Some(expected) = &given.world_hash {
            let actual = world.state_hash();
            if &actual != expected {
                return diverge("world", expected.clone(), actual);
            }
        }
        for (component, expected) in &given.component_hashes {
            let actual = match component.as_str() {
                "agency" => agency.and_then(|a| a.state_hash()).unwrap_or_default(),
                _ => String::new(),
            };
            if &actual != expected {
                return diverge(component, expected.clone(), actual);
            }
        }
        Ok(None)
    }

    /// Replays the next entry, a step, on `comp`: in the recorded caller's name, with the recorded target, budget and
    /// observer. The scheduling (the intervals, the wakes owed, the suspended scopes, the limits, the authority map, the
    /// operation scopes, the identities, the decision observer, the retention) is the host's to give again before the
    /// step, as it gave it in the run: the step first compares it with the record's and, where it differs, steps
    /// nothing and returns the first difference as the divergence (component `scheduling`, the input naming the field
    /// and the part: a wake left out or one the run did not have is `wakes agency`), with an error result. (The
    /// record-driven replay, [`Composition::replay_with`], sets the record's scheduling instead.) The agency is `agency` (a branch of the run's, deciding again, its providers answered
    /// through `answers` from [`RunRecord::external_answers`]) or, with none, the record's answers; the narrative is
    /// `narrative` or the record's; the executors' answers are the record's. Returns the step's result and the first
    /// divergence, in the order [`Composition::replay_with`] gives. `PreconditionFailed` where the next entry is not a
    /// step.
    pub fn step<W>(
        &mut self,
        comp: &mut Composition,
        world: &mut W,
        mut agency: Option<&mut dyn DecisionCollector>,
        mut narrative: Option<&mut dyn NarrativeRunner>,
        answers: Option<&ExternalAnswers>,
    ) -> Result<ReplayedStep>
    where
        W: Provider + Advance + Checkpoint,
    {
        let index = self.next;
        let step = match self.record.entries.get(index) {
            Some(RunEntry::Step(step)) => step,
            _ => return Err(self.not_next("a step")),
        };
        self.next += 1;
        if self.scheduling_from_record {
            comp.apply_scheduling(&step.scheduling)?;
        } else if let Some(d) =
            comp.scheduling_divergence(&step.scheduling, step.target_tick, index, &*world)?
        {
            let not_stepped = NexusError::new(
                ErrorCode::PreconditionFailed,
                format!("the step to tick {} is not replayed: the host's scheduling differs from the record's at {}", step.target_tick, d.input.as_deref().unwrap_or("scheduling")),
            );
            return Ok(ReplayedStep {
                result: Err(not_stepped),
                divergence: Some(d),
            });
        }
        self.collector.declared = step
            .scheduling
            .get(AGENCY_OBSERVER)
            .map(Observer::from_value)
            .transpose()?;
        let (live_agency, live_narrative) = (agency.is_some(), narrative.is_some());
        let mut trace = StepTrace::recording();
        let result = {
            let ag: Option<&mut dyn DecisionCollector> = match (step.with_agency, agency.as_mut()) {
                (false, _) => None,
                (true, Some(a)) => Some(&mut **a),
                (true, None) => Some(&mut self.collector),
            };
            let nar: Option<&mut dyn NarrativeRunner> =
                match (step.with_narrative, narrative.as_mut()) {
                    (false, _) => None,
                    (true, Some(n)) => Some(&mut **n),
                    (true, None) => Some(&mut self.narrative),
                };
            comp.step_tick_inner(
                step.caller.as_deref(),
                world,
                ag,
                nar,
                &step.observer,
                step.target_tick,
                step.budget,
                &mut trace,
            )
        };
        // A provider asked a question the record does not answer: the replay has left the record there.
        if let Some(m) = answers.and_then(|a| a.last_mismatch()) {
            return Ok(ReplayedStep {
                result,
                divergence: Some(external_divergence(m, step.target_tick, Some(index))),
            });
        }
        let narrative_mismatch = if live_narrative {
            None
        } else {
            self.narrative.last_mismatch()
        };
        let agency_mismatch = if live_agency {
            None
        } else {
            self.collector.last_mismatch()
        };
        let agency_hash = agency.as_deref().and_then(|a| a.state_hash());
        let divergence = comp.compare_step(
            self.record,
            index,
            step,
            &result,
            &trace,
            world,
            agency_mismatch,
            narrative_mismatch,
            agency_hash,
        )?;
        Ok(ReplayedStep { result, divergence })
    }

    /// Ends the replay: `PreconditionFailed` where entries are left to give again; otherwise the divergence of a
    /// recorded provider answer nobody asked for (the replay decided with fewer questions than the run), or none.
    pub fn finish(
        self,
        comp: &Composition,
        answers: Option<&ExternalAnswers>,
    ) -> Result<Option<Divergence>> {
        if self.next < self.record.entries.len() {
            return Err(self.not_next("the end of the record"));
        }
        if let Some(left) = answers.and_then(|a| a.unasked()) {
            let m = ReplayMismatch {
                index: 0,
                expected_call: left.call.clone(),
                actual_call: left.call.clone(),
                expected: left.request_hash.clone(),
                actual: "<not asked>".into(),
            };
            return Ok(Some(external_divergence(m, comp.coordinator.tick(), None)));
        }
        Ok(None)
    }
}

/// The composition is the provider of the two journals it keeps (NEXUS §10): the coordinator's and the presentation
/// journal are read through the contract like any other, by the cursor contract and under the observer's policies.
/// It answers for no other journal, takes no intent and has no projection.
impl Provider for Composition {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new(
            &self.coordinator.session_id,
            ENGINE_TYPE,
            env!("CARGO_PKG_VERSION"),
        );
        d.schemas = event::ALL
            .iter()
            .map(|(event_type, _)| event_type.to_string())
            .collect();
        d.capabilities.insert(cap::HISTORY_READ.into());
        d
    }

    fn get_frontier(&self, scope: &str) -> Result<Frontier> {
        self.own_journal(scope).map(Journal::frontier)
    }

    fn query_at(
        &self,
        _frontier: Option<&Frontier>,
        _query: &Value,
        _observer: &Observer,
    ) -> Result<ProjectionPage> {
        Err(NexusError::new(
            ErrorCode::Unsupported,
            "the coordinator has no projection: its records are its journal",
        ))
    }

    fn read_events(
        &self,
        scope: &str,
        after: Cursor,
        through: Option<Cursor>,
        filter: &EventFilter,
        observer: &Observer,
        limit: usize,
    ) -> Result<EventPage> {
        self.own_journal(scope)?
            .read(after, through, filter, observer, limit)
    }
}
