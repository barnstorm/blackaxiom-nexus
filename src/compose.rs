//! Contract-only composition over NEXUS traits (NEXUS §7, §9, §11, §12.2, §14, §18, I-01, I-02, I-05, I-07..I-10, I-17, I-18, AUTH-001..AUTH-005).
//!
//! This module links NO engine crate. Any slot (world, agency, narrative, host) can be filled by a
//! BlackAxiom engine or by external/host code implementing `Provider` and the optional contract traits.

use crate::contract::{request_target, ActivityHandoff, Advance, Checkpoint, DecisionCollector, HandoffRequest, InterventionClass, InterventionDecision, NarrativeRequest, NarrativeRunner, PendingRequest};
use crate::contract::INPUT_RECORD_TASK_RESULT;
use crate::record::{DivergenceReport, RecordedIntent, RecordedNarrativeInput, Recording, ReplayCollector, TickRecord};
use crate::coordinator::{event, Barrier, ComponentCheckpoint, Coordinator, CoordinatorLimits, TxDecision, ENGINE_TYPE};
use crate::error::{ErrorCode, NexusError, Result};
use crate::id::{Cursor, Frontier, Revision, Tick};
use crate::json;
use crate::message::{req, req_int, req_str, str_list, Event, Intent, Receipt, Status};
use crate::ownership::{family, Authority, OwnershipMap, Slots};
use crate::provider::{cap, journal, ClockMode, EventFilter, EventPage, Journal, Observer, ProjectionPage, Provider, ServiceDescriptor, INSPECTION};
use crate::value::Value;
use std::collections::{BTreeMap, BTreeSet};

/// The reason the composition gives when it asks the world to cancel an intent it submitted this tick: the tick
/// did not commit (NEXUS §8 `action.cancel`).
const TICK_ABORTED: &str = "tick aborted";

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
    pub world_events: Vec<Event>,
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
            return Err(NexusError::new(ErrorCode::InvalidSchema, "every_n_ticks must be positive"));
        }
        Ok(PartSchedule { every_n_ticks: n, offset })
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
        let first_due = if rem == 0 { start } else { start + (step - rem) };
        first_due <= target_tick
    }

    pub fn to_value(&self) -> Value {
        Value::map([("every_n_ticks", (self.every_n_ticks as i64).into()), ("offset", self.offset.into())])
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let n = u64::try_from(req_int(v, "every_n_ticks")?)
            .map_err(|_| NexusError::new(ErrorCode::InvalidSchema, "every_n_ticks must be positive"))?;
        let offset = v.get("offset").and_then(Value::as_int).unwrap_or(0);
        Self::with_offset(n, offset)
    }
}

/// Drives barriers B0–B7 and enforces state ownership across contract-only providers.
pub struct Composition {
    pub coordinator: Coordinator,
    pub ownership: OwnershipMap,
    world_cursor: Cursor,
    tx_counter: u64,
    /// Narrative requests sent to the world and not yet answered (NEXUS §12.3): (request id, operation id, tick).
    outstanding_requests: Vec<(String, String, Tick)>,
    /// Operation ids submitted at B3 whose receipt was not terminal: the world queued them, and the agency is owed
    /// the final receipt once the world commits it (NEXUS §9, §12.2). Read again at each B4.
    pending_outcomes: Vec<String>,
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
}

impl Composition {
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
                    return Err(NexusError::new(ErrorCode::InvalidSchema, "tick_unit must be positive"));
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
                if ownership.owner(scope, Authority::Write, None) == Some(desc.instance_id.as_str()) {
                    continue;
                }
                ownership.register(scope, Authority::Write, &desc.instance_id, None)?;
            }
        }
        // The reference profile and the declared scopes, before anything is registered at run time (AUTH-005).
        let content_hash = json::hash(&ownership.to_value());
        let own_journal = |scope: &str| {
            let mut j = Journal::new(session_id, scope);
            j.set_retention(JOURNAL_RETENTION).expect("the default retention is positive");
            j
        };
        Ok(Composition {
            coordinator_journal: own_journal(journal::COORDINATOR),
            presentation_journal: own_journal(journal::PRESENTATION),
            journaled_suspended: BTreeSet::new(),
            coordinator,
            ownership,
            content_hash,
            world_cursor: 0,
            tx_counter: 0,
            outstanding_requests: Vec::new(),
            pending_outcomes: Vec::new(),
            narrative_scope: slots.narrative.clone(),
            agency_scope: slots.agency.clone(),
            agency_schedule: None,
            narrative_schedule: None,
            world_tick_unit,
            agency_tick_unit,
            narrative_tick_unit,
            pending_wakes: BTreeMap::new(),
            world_clock_mode,
        })
    }

    /// Configures a [`PartSchedule`] for the agency or narrative (NX-02, NEXUS §11).
    /// When not due on a tick, that part skips its barriers and its inputs wait until its next run.
    pub fn set_schedule(&mut self, part: ScheduledPart, schedule: PartSchedule) {
        match part {
            ScheduledPart::Agency => self.agency_schedule = Some(schedule),
            ScheduledPart::Narrative => self.narrative_schedule = Some(schedule),
        }
    }

    /// Requests an early evaluation of `part` on the next tick regardless of its [`PartSchedule`] (NX-02.T2). A reason
    /// already waiting for the part is not added twice.
    pub fn wake(&mut self, part: ScheduledPart, reason: impl Into<String>) {
        let reason = reason.into();
        let reasons = self.pending_wakes.entry(part).or_default();
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }

    /// Keeps at most the last `events` events in each of the composition's own journals from now on (NEXUS §20:
    /// "Configure maximum ... retained history"). A reader whose cursor is behind what is kept is answered
    /// `HistoryGap`. Refused for 0.
    pub fn set_journal_retention(&mut self, events: usize) -> Result<()> {
        if events == 0 {
            return Err(NexusError::new(ErrorCode::InvalidSchema, "a journal keeps at least one event"));
        }
        self.coordinator_journal.set_retention(events)?;
        self.presentation_journal.set_retention(events)
    }

    /// Appends one record to the coordinator's journal (NEXUS §10): read on the inspection channel, correlated by
    /// `correlation_id`, its causes events their owner named.
    fn journal(&mut self, tick: Tick, event_type: &str, correlation_id: &str, cause_event_ids: Vec<String>, payload: Value) {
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
    fn journal_scope(&mut self, tick: Tick, correlation_id: &str, scope: &str, suspended: bool, reason: &str) {
        let changed = if suspended { self.journaled_suspended.insert(scope.into()) } else { self.journaled_suspended.remove(scope) };
        if changed {
            let event_type = if suspended { event::SCOPE_SUSPENDED } else { event::SCOPE_RESUMED };
            self.journal(tick, event_type, correlation_id, Vec::new(), Value::map([("scope", scope.into()), ("reason", reason.into())]));
        }
    }

    /// Records the scopes the host suspended or resumed on the coordinator since the journal last looked (NEXUS §20:
    /// an administrative intervention leaves an audit record).
    fn journal_host_scopes(&mut self, tick: Tick, correlation_id: &str) {
        let now: BTreeSet<String> = self.coordinator.suspended_scopes().map(str::to_string).collect();
        let suspended: Vec<String> = now.difference(&self.journaled_suspended).cloned().collect();
        let resumed: Vec<String> = self.journaled_suspended.difference(&now).cloned().collect();
        for scope in suspended {
            self.journal_scope(tick, correlation_id, &scope, true, "host");
        }
        for scope in resumed {
            self.journal_scope(tick, correlation_id, &scope, false, "host");
        }
    }

    /// Records a final receipt delivered to the agency. Its causes are the events the owner's receipt names.
    fn journal_receipt(&mut self, tick: Tick, r: &Receipt) {
        let mut said = BTreeMap::from([("operation_id".to_string(), Value::from(r.operation_id.as_str())), ("status".to_string(), r.status.as_str().into())]);
        if let Some(code) = r.code {
            said.insert("code".into(), code.as_str().into());
        }
        self.journal(tick, event::RECEIPT_DELIVERED, &r.operation_id, r.event_refs.clone(), Value::Map(said));
    }

    /// Adds a routed entry to the tick's report and records it in the coordinator's journal, as it happens.
    fn route(&mut self, tick: Tick, routed: &mut Vec<Value>, entry: Value) {
        let correlation = entry.get("operation_id").and_then(Value::as_str).unwrap_or_default().to_string();
        self.journal(tick, event::REQUEST_ROUTED, &correlation, Vec::new(), entry.clone());
        routed.push(entry);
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
        self.ownership.authorise(family::ACKNOWLEDGMENT, Authority::Write, issuer, None)?;
        if shown.event_type.is_empty() || shown.visibility.is_empty() {
            return Err(NexusError::new(ErrorCode::InvalidSchema, "a presentation event names its schema and its visibility"));
        }
        let last = self.presentation_journal.frontier().tick;
        if shown.tick > self.coordinator.tick() || shown.tick < last {
            return Err(NexusError::new(
                ErrorCode::PreconditionFailed,
                format!("a presentation is recorded at a committed tick, from {last} (the journal's last) to {} (the coordinator's); {} is not", self.coordinator.tick(), shown.tick),
            ));
        }
        if let Some(unknown) = shown.cause_event_ids.iter().find(|c| !self.coordinator_journal.contains(c) && !self.presentation_journal.contains(c)) {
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
        }))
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
            return Err(NexusError::new(ErrorCode::InvalidSchema, "tick_unit must be positive"));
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

    /// Whether the agency's scope is suspended (I-23): a host suspends it after the agency failed; until the host
    /// resumes it, the agency takes no part in a tick.
    fn agency_suspended(&self) -> bool {
        self.agency_scope.as_deref().map_or(false, |s| self.coordinator.is_scope_suspended(s))
    }

    /// Whether the narrative's scope is suspended: by the composition when an epoch reports a gap (I-15), or by the
    /// host after the narrative failed. An epoch without a gap resumes it.
    fn narrative_suspended(&self) -> bool {
        self.narrative_scope.as_deref().map_or(false, |s| self.coordinator.is_scope_suspended(s))
    }

    /// Registers who holds decision authority for one actor (AUTH-005). Refuses a second active controller.
    pub fn register_decision_controller(&mut self, actor_id: &str, controller: &str) -> Result<()> {
        self.ownership.register(family::DECISIONS, Authority::Decision, controller, Some(actor_id))
    }

    /// Where the composition starts reading the world's journal at B4. A composition joining a running world resumes
    /// after the world's frontier (NEXUS §6.3: the stream is resumed strictly after the snapshot's cursor), so its
    /// first tick delivers what that tick commits and not the world's whole past; a host that wants the past perceived
    /// (a fresh export's setup) sets 0 before the first tick. Refused once the composition has stepped.
    pub fn set_world_cursor(&mut self, cursor: Cursor) -> Result<()> {
        if self.tx_counter != 0 || self.coordinator.tick() != 0 {
            return Err(NexusError::new(ErrorCode::InvalidTransition, "the world cursor is set before the first tick"));
        }
        self.world_cursor = cursor;
        Ok(())
    }

    /// Checks that `issuer` holds write authority over `state_family` (AUTH-001) before submitting an intent.
    pub fn submit_as<W: Provider + ?Sized>(&self, issuer: &str, state_family: &str, partition: Option<&str>, world: &mut W, intent: &Intent) -> Result<Receipt> {
        self.ownership.authorise(state_family, Authority::Write, issuer, partition)?;
        world.submit(intent)
    }

    /// Hands an actor's activity between executors at a barrier (NEXUS §13, AUTH-006): between ticks (B7 after a
    /// completed one, B0 before the next, or after a failed one, which leaves no tick in progress), the granted
    /// epoch is higher than the revoked, the agency revokes the old lease and grants the new one
    /// (`ActivityHandoff::hand_off`), and the execution authority over the actor moves in the ownership map with
    /// it. Any refusal leaves the map, and the agency, as they were.
    pub fn hand_off(&mut self, agency: &mut dyn ActivityHandoff, req: HandoffRequest) -> Result<Receipt> {
        if self.coordinator.tick_in_progress() {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                format!("an activity changes hands between ticks, not at {:?} with a tick in progress", self.coordinator.barrier()),
            ));
        }
        if req.granted_epoch <= req.revoked_epoch {
            return Err(NexusError::new(ErrorCode::PreconditionFailed, format!("the granted epoch {} must be higher than the revoked {}", req.granted_epoch, req.revoked_epoch)));
        }
        let actor = req.actor_id.as_str();
        let before = self.ownership.owner(family::DECISIONS, Authority::Execution, Some(actor)).map(str::to_string);
        self.ownership.transfer(family::DECISIONS, Authority::Execution, Some(actor), &req.to_executor)?;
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
                self.journal(self.coordinator.tick(), event::AUTHORITY_TRANSFERRED, &req.operation_id, Vec::new(), said);
                Ok(r)
            }
            Err(e) => {
                // Put the authority back as it was (NEXUS §13: a failed transfer changes nothing).
                match before {
                    Some(prev) => {
                        self.ownership.transfer(family::DECISIONS, Authority::Execution, Some(actor), &prev)?;
                    }
                    None => {
                        self.ownership.revoke(family::DECISIONS, Authority::Execution, Some(actor))?;
                    }
                }
                Err(e)
            }
        }
    }

    /// Evaluates a narrative request against registered authority (AUTH-003, AUTH-004) and an optional
    /// decision callback (Rule 3). Without an explicit decision callback or direct-execution authority,
    /// motivation and direct-execution requests are refused by default.
    pub fn handle_narrative_request<F>(&self, req: &NarrativeRequest, decide: Option<&mut F>) -> InterventionDecision
    where
        F: FnMut(&NarrativeRequest) -> InterventionDecision,
    {
        match req.class {
            InterventionClass::Observe => InterventionDecision::Accept,
            InterventionClass::EstablishOpportunity => InterventionDecision::Accept,
            InterventionClass::RequestMotivation => match decide {
                Some(f) => f(req),
                None => InterventionDecision::Refuse { reason: "NO_DECISION_HANDLER".into() },
            },
            InterventionClass::DirectExecution => {
                let actor = req.actor_id.as_deref();
                if self.ownership.authorise(family::DECISIONS, Authority::Execution, &req.graph_id, actor).is_err() {
                    return InterventionDecision::Refuse { reason: "NO_EXECUTION_AUTHORITY".into() };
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
    /// the authority map as registered (decision controllers included, AUTH-005), and the coordinator's and the
    /// presentation journal as kept (NEXUS §10). Its engine version is this crate's. A host adds it to its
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
                        .map(|(request_id, operation_id, tick)| {
                            Value::map([("request_id", request_id.as_str().into()), ("operation_id", operation_id.as_str().into()), ("tick", (*tick).into())])
                        })
                        .collect(),
                ),
            ),
            ("pending_outcomes", Value::List(self.pending_outcomes.iter().map(|op| op.as_str().into()).collect())),
            ("coordinator", self.coordinator.to_value()),
            ("ownership", self.ownership.to_value()),
            (
                "journals",
                Value::map([(journal::COORDINATOR, self.coordinator_journal.to_value()), (journal::PRESENTATION, self.presentation_journal.to_value())]),
            ),
            ("journaled_suspended", Value::List(self.journaled_suspended.iter().map(|s| s.as_str().into()).collect())),
        ]);
        ComponentCheckpoint {
            instance_id: self.coordinator.session_id.clone(),
            engine_type: ENGINE_TYPE.into(),
            engine_version: env!("CARGO_PKG_VERSION").into(),
            content_hash: self.content_hash.clone(),
            state_hash: json::hash(&payload),
            frontier: Frontier {
                revision: Revision(format!("{}:tx:{}", self.coordinator.session_id, self.tx_counter)),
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
            return Err(NexusError::new(ErrorCode::IncompatibleVersion, format!("not a coordinator checkpoint: engine type is {}", c.engine_type)));
        }
        if c.engine_version != env!("CARGO_PKG_VERSION") {
            return Err(NexusError::new(
                ErrorCode::IncompatibleVersion,
                format!("the coordinator checkpoint is of version {}; this composition is {}", c.engine_version, env!("CARGO_PKG_VERSION")),
            ));
        }
        if c.instance_id != self.coordinator.session_id {
            return Err(NexusError::new(
                ErrorCode::IncompatibleVersion,
                format!("the coordinator checkpoint is of session {}; this composition is {}", c.instance_id, self.coordinator.session_id),
            ));
        }
        if json::hash(&c.payload) != c.state_hash {
            return Err(NexusError::new(ErrorCode::InvalidSchema, "coordinator checkpoint checksum mismatch"));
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
        let count = |key: &str| u64::try_from(req_int(p, key)?).map_err(|_| NexusError::new(ErrorCode::InvalidSchema, format!("{key} must not be negative")));
        let world_cursor = count("world_cursor")?;
        let tx_counter = count("tx_counter")?;
        let mut outstanding_requests = Vec::new();
        for o in req(p, "outstanding_requests")?.as_list().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "outstanding_requests must be a list"))? {
            outstanding_requests.push((req_str(o, "request_id")?, req_str(o, "operation_id")?, req_int(o, "tick")?));
        }
        let pending_outcomes = str_list(p, "pending_outcomes")?;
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
        let journaled_suspended: BTreeSet<String> = match p.get("journaled_suspended") {
            Some(Value::List(_)) => str_list(p, "journaled_suspended")?.into_iter().collect(),
            _ => coordinator.suspended_scopes().map(str::to_string).collect(),
        };
        self.coordinator_journal = coordinator_journal;
        self.presentation_journal = presentation_journal;
        self.journaled_suspended = journaled_suspended;
        self.world_cursor = world_cursor;
        self.tx_counter = tx_counter;
        self.outstanding_requests = outstanding_requests;
        self.pending_outcomes = pending_outcomes;
        self.ownership = ownership;
        self.coordinator = coordinator;
        Ok(())
    }

    /// Ends the transaction `tx_id` as aborted: the record says so (NEXUS §18, I-08) and the agency is told to
    /// discard that transaction's provisional state (unless its scope is suspended: it is asked nothing, I-23). For a
    /// tick that fails after B0 and before the world commits (NEXUS §11: "Commit the associated A-Life decision state
    /// only when PWSE commits the tick; otherwise discard or restore it"). The abort's own error is not raised over
    /// the tick's.
    fn abort_tx<'a, 'b: 'a>(&mut self, tx_id: &str, agency: Option<&'a mut (dyn DecisionCollector + 'b)>) {
        self.coordinator.record_tx_decision(tx_id, TxDecision::Aborted);
        if let Some(ag) = agency {
            let _ = ag.abort_decisions(tx_id);
        }
    }

    /// Asks the world to cancel the intents it accepted at B3 before the tick failed (NEXUS §8 `action.cancel`),
    /// so that a world which queued them does not resolve them at its next advance as if the tick had stood
    /// (I-08). What came of each is returned for the error's details: the receipt the world gave (`cancelled`), or
    /// the code it answered, `UNSUPPORTED` where it does not cancel and the intent stays for its next advance; one
    /// the world had already completed is not asked and is `final`.
    fn cancel_submitted<W: Provider + ?Sized>(world: &mut W, receipts: &[Receipt]) -> Vec<Value> {
        receipts
            .iter()
            .map(|r| {
                let cancel = if r.status.is_terminal() {
                    "final".into()
                } else {
                    match world.cancel(&r.operation_id, TICK_ABORTED) {
                        Ok(c) => c.status.as_str().into(),
                        Err(e) => e.code.as_str().into(),
                    }
                };
                Value::map([("operation_id", r.operation_id.as_str().into()), ("status", r.status.as_str().into()), ("cancel", cancel)])
            })
            .collect()
    }

    /// Whether a narrative epoch's result reports a gap in the world's event stream: its `history_gap` flag, or
    /// `code` `HISTORY_GAP` (OMEN 22.2 names it either way).
    fn history_gap(epoch: &Value) -> bool {
        epoch.get("history_gap").and_then(Value::as_bool) == Some(true) || epoch.get("code").and_then(Value::as_str) == Some(ErrorCode::HistoryGap.as_str())
    }

    /// The refusal of a write to a world whose clock is observed.
    fn observed_world() -> NexusError {
        NexusError::new(ErrorCode::NotAuthorised, "the world's clock is observed: it is read, and takes no intent (NEXUS §3)")
    }

    /// Tells the narrative that its request is over and failed, as a task result (NEXUS §12.3), and gives the routed
    /// entry that says so.
    fn fail_request(
        narrative: Option<&mut (dyn NarrativeRunner + '_)>,
        narrative_inputs: &mut Vec<RecordedNarrativeInput>,
        request_id: &str,
        operation_id: &str,
        e: &NexusError,
    ) -> Result<Value> {
        let payload = Value::map([
            ("request_id", request_id.into()),
            ("status", "failed".into()),
            ("result", Value::map([("code", e.code.as_str().into()), ("message", e.message.as_str().into())])),
        ]);
        if let Some(nar) = narrative {
            let input_op_id = format!("{operation_id}:result");
            nar.submit_narrative_input(&input_op_id, INPUT_RECORD_TASK_RESULT, payload.clone())?;
            narrative_inputs.push(RecordedNarrativeInput { operation_id: input_op_id, input_type: INPUT_RECORD_TASK_RESULT.into(), payload });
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
    fn page_continues(after: Cursor, page: &crate::provider::EventPage) -> Result<()> {
        let gap = |what: String| {
            Err(NexusError::new(ErrorCode::HistoryGap, format!("the page read from cursor {after} does not continue from it: {what}"))
                .with_details(Value::map([("after", (after as i64).into()), ("next_cursor", (page.next_cursor as i64).into())])))
        };
        if page.next_cursor < after {
            return gap(format!("its next cursor {} is before the cursor", page.next_cursor));
        }
        let mut last = after;
        for e in &page.events {
            if e.sequence <= last {
                return gap(format!("event {} has sequence {}, not after {last}", e.event_id, e.sequence));
            }
            if e.sequence > page.next_cursor {
                return gap(format!("event {} has sequence {}, beyond the page's next cursor {}", e.event_id, e.sequence, page.next_cursor));
            }
            last = e.sequence;
        }
        Ok(())
    }

    /// Ends the in-flight tracking of the intents whose cancel made them terminal: the world cancelled them, or had
    /// completed them already (the `cancelled` list of [`cancel_submitted`](Self::cancel_submitted)). Intents the world
    /// cancelled are added to `pending_outcomes` so their `Cancelled` receipts reach the agency at the next B4
    /// (NEXUS §9, §12.2). One the world keeps (it does not cancel, or the cancel failed) stays in flight and is owed
    /// too: the world commits it at a later advance, and that committed outcome is delivered at the B4 that follows,
    /// where the operation leaves the in-flight set (NEXUS §20: "Preserve mandatory receipts and committed outcomes").
    fn close_in_flight(&mut self, cancelled: &[Value]) {
        for c in cancelled {
            let cancel = c.get("cancel").and_then(Value::as_str);
            if let Some(op) = c.get("operation_id").and_then(Value::as_str) {
                if matches!(cancel, Some("cancelled" | "final")) {
                    self.coordinator.complete_in_flight(op);
                }
                if cancel != Some("final") && !self.pending_outcomes.iter().any(|p| p == op) {
                    self.pending_outcomes.push(op.to_string());
                }
            }
        }
    }

    /// The error of a tick that did not commit, with what became of the intents submitted before the failure under
    /// `cancelled`, beside the provider's own details (NEXUS §20).
    fn tick_failed(e: NexusError, cancelled: Vec<Value>) -> NexusError {
        let mut details = match e.details {
            Value::Map(m) => m,
            Value::Null => BTreeMap::new(),
            native => BTreeMap::from([("native".to_string(), native)]),
        };
        details.insert("cancelled".into(), Value::List(cancelled));
        NexusError { details: Value::Map(details), ..e }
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
    /// - B3: submit collected intents and advance the world; if a submit or the advance fails, or the advance
    ///   stops short of the target (a world under its budget answers the frontier it reached: `WorkLimitReached`,
    ///   with the target and the frontier's tick in the details), the world is asked to cancel the intents it
    ///   accepted, provisional agency decisions are aborted (I-08) and the error is returned with what the cancels
    ///   came to; otherwise record the transaction committed, commit them
    ///   (I-07) and apply the receipts; an intent the world only queued is owed its final receipt. An error from
    ///   then on (the commit, B4, B5, B6) returns with the record committed and the agency not aborted: the
    ///   world's tick stands.
    /// - B4: read committed world events since the last cursor and deliver them to `agency`; deliver the final
    ///   receipt of each intent the world has finished since; return the outcomes of finished narrative requests.
    /// - B5: run `narrative` epoch (if present) against the committed world frontier (I-10: does not advance world time).
    ///   An epoch that reports a gap in the world's event stream suspends the narrative's scope (I-15); the narrative is
    ///   still asked at each B5, and the first epoch without a gap resumes it (NEXUS §10: recover and resynchronize).
    /// - B6: collect outgoing narrative requests. Skipped while the narrative's scope is suspended.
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
        self.step_tick_inner(None, world, agency, narrative, observer, target_tick, budget).map(|(rep, _, _)| rep)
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
        self.step_tick_inner(Some(caller), world, agency, narrative, observer, target_tick, budget).map(|(rep, _, _)| rep)
    }

    /// Drives one coordinated tick like [`step_tick`](Self::step_tick) and appends a [`TickRecord`] (with component
    /// state hashes for `"world"` and `"coordinator"`) to `recording` (NEXUS §19, I-18).
    pub fn step_tick_recorded<W>(
        &mut self,
        world: &mut W,
        agency: Option<&mut dyn DecisionCollector>,
        narrative: Option<&mut dyn NarrativeRunner>,
        observer: &Observer,
        target_tick: Tick,
        budget: usize,
        recording: &mut Recording,
    ) -> Result<TickReport>
    where
        W: Provider + Advance + Checkpoint,
    {
        let (report, submitted_intents, narrative_inputs) =
            self.step_tick_inner(None, world, agency, narrative, observer, target_tick, budget)?;
        let mut component_hashes = BTreeMap::new();
        component_hashes.insert("world".into(), world.state_hash());
        if let Some(ch) = self.checkpoint().get("state_hash").and_then(Value::as_str) {
            component_hashes.insert("coordinator".into(), ch.to_string());
        }
        recording.ticks.push(TickRecord {
            target_tick,
            budget,
            observer: observer.clone(),
            submitted_intents: submitted_intents.iter().map(RecordedIntent::from_intent).collect(),
            submitted_receipts: report.submitted_receipts.clone(),
            delivered_event_ids: report.world_events.iter().map(|e| e.event_id.clone()).collect(),
            final_receipts: report.final_receipts.clone(),
            routed_requests: report.routed_requests.clone(),
            narrative_inputs,
            world_frontier: report.world_frontier.clone(),
            component_hashes,
        });
        Ok(report)
    }

    /// Replays a [`Recording`] into a fresh composition over a caller-supplied `world` (such as an isolated branch)
    /// using [`ReplayCollector`] as the agency (NEXUS §19, I-18, I-19).
    ///
    /// Returns `Ok(Ok(reports))` if every tick matches its recorded component state hashes, events, and receipts;
    /// returns `Ok(Err(DivergenceReport))` on the first divergent tick.
    pub fn replay<W>(
        recording: &Recording,
        slots: &Slots,
        world: &mut W,
        mut narrative: Option<&mut dyn NarrativeRunner>,
    ) -> Result<std::result::Result<Vec<TickReport>, DivergenceReport>>
    where
        W: Provider + Advance + Checkpoint,
    {
        let mut comp = Composition::new(&recording.session_id, slots, &[world])?;
        let mut replay_agency = slots.agency.as_ref().map(|_| ReplayCollector::from_recording(recording));
        let mut reports = Vec::with_capacity(recording.ticks.len());
        for tick_rec in &recording.ticks {
            let step_res = {
                let ag: Option<&mut dyn DecisionCollector> = replay_agency.as_mut().map(|a| a as &mut dyn DecisionCollector);
                let nar: Option<&mut dyn NarrativeRunner> = match narrative.as_mut() {
                    Some(n) => Some(&mut **n),
                    None => None,
                };
                comp.step_tick_inner(None, world, ag, nar, &tick_rec.observer, tick_rec.target_tick, tick_rec.budget)
            };
            let (report, _, _) = match step_res {
                Ok(v) => v,
                Err(e) => {
                    if let Some((expected, actual)) = replay_agency.as_ref().and_then(ReplayCollector::last_mismatch) {
                        return Ok(Err(DivergenceReport {
                            tick: tick_rec.target_tick,
                            component: "agency".into(),
                            expected: expected.into(),
                            actual: actual.into(),
                            first_differing_event: None,
                            first_differing_receipt: None,
                        }));
                    }
                    return Err(e);
                }
            };

            let actual_events: Vec<String> = report.world_events.iter().map(|e| e.event_id.clone()).collect();
            let first_diff_event = first_diff_str(&tick_rec.delivered_event_ids, &actual_events);
            let first_diff_receipt = first_diff_receipt(&tick_rec.submitted_receipts, &report.submitted_receipts)
                .or_else(|| first_diff_receipt(&tick_rec.final_receipts, &report.final_receipts));

            let mut actual_hashes = BTreeMap::new();
            actual_hashes.insert("world".to_string(), world.state_hash());
            if let Some(ch) = comp.checkpoint().get("state_hash").and_then(Value::as_str) {
                actual_hashes.insert("coordinator".to_string(), ch.to_string());
            }

            // Check "world" first so a world divergence is reported at its source rather than via the downstream
            // coordinator cursor hash.
            let check_order = std::iter::once("world")
                .chain(tick_rec.component_hashes.keys().map(String::as_str).filter(|k| *k != "world"));
            for component in check_order {
                if let (Some(expected), Some(actual)) = (tick_rec.component_hashes.get(component), actual_hashes.get(component)) {
                    if actual != expected {
                        return Ok(Err(DivergenceReport {
                            tick: tick_rec.target_tick,
                            component: component.to_string(),
                            expected: expected.clone(),
                            actual: actual.clone(),
                            first_differing_event: first_diff_event,
                            first_differing_receipt: first_diff_receipt,
                        }));
                    }
                }
            }

            if let Some(ev) = first_diff_event {
                return Ok(Err(DivergenceReport {
                    tick: tick_rec.target_tick,
                    component: "events".into(),
                    expected: format!("{:?}", tick_rec.delivered_event_ids),
                    actual: format!("{actual_events:?}"),
                    first_differing_event: Some(ev),
                    first_differing_receipt: first_diff_receipt,
                }));
            }
            if let Some(rc) = first_diff_receipt {
                return Ok(Err(DivergenceReport {
                    tick: tick_rec.target_tick,
                    component: "receipts".into(),
                    expected: format!("{:?}", tick_rec.submitted_receipts),
                    actual: format!("{:?}", report.submitted_receipts),
                    first_differing_event: None,
                    first_differing_receipt: Some(rc),
                }));
            }

            reports.push(report);
        }
        Ok(Ok(reports))
    }

    /// One tick through the barriers, with the failure of a tick that began recorded in the coordinator's journal: a
    /// transaction recorded aborted is `tick_aborted`, one the world committed before the failure is
    /// `tick_interrupted`, each with the code and the barrier it stopped at. A target the clock did not authorize
    /// began no tick and leaves no record.
    fn step_tick_inner<W>(
        &mut self,
        clock_caller: Option<&str>,
        world: &mut W,
        agency: Option<&mut dyn DecisionCollector>,
        narrative: Option<&mut dyn NarrativeRunner>,
        observer: &Observer,
        target_tick: Tick,
        budget: usize,
    ) -> Result<(TickReport, Vec<Intent>, Vec<RecordedNarrativeInput>)>
    where
        W: Provider + Advance,
    {
        let tx_before = self.tx_counter;
        let result = self.run_barriers(clock_caller, world, agency, narrative, observer, target_tick, budget);
        if let Err(e) = &result {
            if self.tx_counter != tx_before {
                let tx_id = format!("{}:tx:{}", self.coordinator.session_id, self.tx_counter);
                let event_type = if self.coordinator.tx_decision(&tx_id) == Some(TxDecision::Committed) { event::TICK_INTERRUPTED } else { event::TICK_ABORTED };
                let said = Value::map([("tx_id", tx_id.as_str().into()), ("code", e.code.as_str().into()), ("barrier", (self.coordinator.barrier() as u8 as i64).into())]);
                self.journal(target_tick, event_type, &tx_id, Vec::new(), said);
            }
        }
        result
    }

    fn run_barriers<W>(
        &mut self,
        clock_caller: Option<&str>,
        world: &mut W,
        mut agency: Option<&mut dyn DecisionCollector>,
        mut narrative: Option<&mut dyn NarrativeRunner>,
        observer: &Observer,
        target_tick: Tick,
        budget: usize,
    ) -> Result<(TickReport, Vec<Intent>, Vec<RecordedNarrativeInput>)>
    where
        W: Provider + Advance,
    {
        let mut narrative_inputs: Vec<RecordedNarrativeInput> = Vec::new();
        let prev_tick = self.coordinator.tick();
        let next_tx = self.tx_counter + 1;
        let tx_id = format!("{}:tx:{next_tx}", self.coordinator.session_id);

        // B0: advance tx_counter only after the target tick is authorized so a refused target leaves no gap.
        match clock_caller {
            Some(caller) => self.coordinator.begin_tick_as(caller, target_tick, &tx_id)?,
            None => self.coordinator.begin_tick(target_tick, &tx_id)?,
        }
        self.tx_counter = next_tx;
        // B1
        self.coordinator.advance_barrier(Barrier::B1WorldPreDecision)?;

        // What the host did to the scopes since the last tick is recorded before anything is decided by it.
        self.journal_host_scopes(target_tick, &tx_id);

        // Determine whether each optional part is active this tick (suspension, PartSchedule, and host wakes). A wake
        // for an agency whose scope is suspended waits with its inputs: it takes effect at the first tick the agency
        // takes part in.
        let agency_suspended = self.agency_suspended();
        let agency_wake = if agency_suspended { None } else { self.pending_wakes.remove(&ScheduledPart::Agency) };
        let agency_woken = agency_wake.is_some();
        let agency_due = agency_woken
            || self.agency_schedule.as_ref().map_or(true, |s| s.is_due_in_range(prev_tick, target_tick, self.agency_tick_unit));
        let agency_active = !agency_suspended && agency_due;

        let narrative_wake = self.pending_wakes.remove(&ScheduledPart::Narrative);
        let narrative_woken = narrative_wake.is_some();
        let narrative_due = narrative_woken
            || self.narrative_schedule.as_ref().map_or(true, |s| s.is_due_in_range(prev_tick, target_tick, self.narrative_tick_unit));
        for (part, reasons) in [(ScheduledPart::Agency, agency_wake), (ScheduledPart::Narrative, narrative_wake)] {
            if let Some(reasons) = reasons {
                let said = Value::map([("part", part.as_str().into()), ("reasons", Value::List(reasons.iter().map(|r| r.as_str().into()).collect()))]);
                self.journal(target_tick, event::PART_WOKEN, &tx_id, Vec::new(), said);
            }
        }

        // B2: collect decisions against immutable world view
        self.coordinator.advance_barrier(Barrier::B2DecisionCollect)?;
        let collected = match agency.as_deref_mut().filter(|_| agency_active) {
            Some(ag) => ag.collect_decisions(&tx_id, target_tick, world, observer, budget),
            None => Ok(Vec::new()),
        };
        let collected = match collected {
            Ok(collected) => collected,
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
        let observed = self.world_clock_mode == ClockMode::Observed;
        let mut submitted_receipts = Vec::with_capacity(collected.len());
        for intent in &collected {
            if observed {
                submitted_receipts.push(Receipt::rejected(&intent.operation_id, &Self::observed_world()));
                continue;
            }
            let receipt = match self.coordinator.track_in_flight(&intent.operation_id) {
                Ok(()) => match world.submit(intent) {
                    Ok(r) => r,
                    Err(e) => {
                        // The world did not take this one: it is not in flight.
                        self.coordinator.complete_in_flight(&intent.operation_id);
                        let cancelled = Self::cancel_submitted(world, &submitted_receipts);
                        self.close_in_flight(&cancelled);
                        self.abort_tx(&tx_id, agency.as_deref_mut().filter(|_| agency_active));
                        return Err(Self::tick_failed(e, cancelled));
                    }
                },
                Err(e) => Receipt::rejected(&intent.operation_id, &e),
            };
            if receipt.status.is_terminal() {
                self.coordinator.complete_in_flight(&receipt.operation_id);
            }
            submitted_receipts.push(receipt);
        }
        let advanced = if observed { world.get_frontier(journal::WORLD) } else { world.advance_to(target_tick, budget) };
        let world_frontier = match advanced {
            Ok(f) if f.tick < target_tick => {
                // The world stopped short of the authorized tick (its budget): the tick did not happen, and the frontier it
                // reached is not this tick's (NEXUS §11: no partially committed tick is a public frontier).
                let cancelled = Self::cancel_submitted(world, &submitted_receipts);
                self.close_in_flight(&cancelled);
                self.abort_tx(&tx_id, agency.as_deref_mut().filter(|_| agency_active));
                let e = NexusError::new(
                    ErrorCode::WorkLimitReached,
                    format!("the world stopped at tick {} short of the target {target_tick}: the tick did not commit", f.tick),
                )
                .with_details(Value::map([
                    ("target_tick", target_tick.into()),
                    ("frontier_tick", f.tick.into()),
                    ("revision", f.revision.0.as_str().into()),
                    ("cursor", (f.cursor as i64).into()),
                ]));
                return Err(Self::tick_failed(e, cancelled));
            }
            Ok(f) if f.tick > target_tick => {
                // NEXUS §11: the clock owner authorizes each target logical tick; other services shall not advance
                // it independently. A world that overshoots the target is rejected with a defined error.
                let cancelled = Self::cancel_submitted(world, &submitted_receipts);
                self.close_in_flight(&cancelled);
                self.abort_tx(&tx_id, agency.as_deref_mut().filter(|_| agency_active));
                let e = NexusError::new(
                    ErrorCode::InvalidTransition,
                    format!("the world overshot target tick {target_tick} to tick {}", f.tick),
                )
                .with_details(Value::map([
                    ("target_tick", target_tick.into()),
                    ("frontier_tick", f.tick.into()),
                    ("revision", f.revision.0.as_str().into()),
                    ("cursor", (f.cursor as i64).into()),
                ]));
                return Err(Self::tick_failed(e, cancelled));
            }
            Ok(f) => {
                self.coordinator.record_tx_decision(&tx_id, TxDecision::Committed);
                let said = Value::map([
                    ("tx_id", tx_id.as_str().into()),
                    ("frontier_revision", f.revision.0.as_str().into()),
                    ("frontier_cursor", (f.cursor as i64).into()),
                    ("frontier_tick", f.tick.into()),
                ]);
                self.journal(target_tick, event::TICK_COMMITTED, &tx_id, Vec::new(), said);
                if let Some(ag) = agency.as_deref_mut().filter(|_| agency_active) {
                    ag.commit_decisions(&tx_id)?;
                    for r in &submitted_receipts {
                        ag.apply_outcome(r)?;
                        // A receipt that is already terminal is the intent's final one, delivered here.
                        if r.status.is_terminal() {
                            self.journal_receipt(target_tick, r);
                        }
                    }
                }
                // A receipt that is not terminal is progress, not the outcome (NEXUS §9): a world that resolves
                // intents inside its tick answers `queued`, and the final receipt is read at the next B4.
                self.pending_outcomes.extend(submitted_receipts.iter().filter(|r| !r.status.is_terminal()).map(|r| r.operation_id.clone()));
                f
            }
            Err(e) => {
                let cancelled = Self::cancel_submitted(world, &submitted_receipts);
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
            .read_events(journal::WORLD, self.world_cursor, None, &EventFilter::any(), observer, budget)
            .and_then(|page| Self::page_continues(self.world_cursor, &page).map(|()| page));
        let (world_events, history_gap) = match read {
            Ok(page) => {
                if let Some(ag) = agency.as_deref_mut().filter(|_| agency_active) {
                    if !page.events.is_empty() {
                        ag.observe_events(&page.events)?;
                    }
                }
                if agency.is_none() || agency_active {
                    self.world_cursor = page.next_cursor;
                }
                (page.events, None)
            }
            Err(gap) if matches!(gap.code, ErrorCode::HistoryGap | ErrorCode::StaleCursor) => {
                let frontier = world.get_frontier(journal::WORLD)?;
                let mut said = BTreeMap::from([
                    ("code".to_string(), Value::from(gap.code.as_str())),
                    ("message".to_string(), gap.message.as_str().into()),
                    ("cursor".to_string(), (self.world_cursor as i64).into()),
                    ("frontier_cursor".to_string(), (frontier.cursor as i64).into()),
                    ("frontier_tick".to_string(), frontier.tick.into()),
                ]);
                let resolved = match agency.as_deref_mut() {
                    // No dependent consumer: the cursor follows the world.
                    None => Ok(true),
                    Some(ag) if agency_active => ag.resynchronize(world, observer, &frontier).map(|()| true),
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
                let said = Value::Map(said);
                self.journal(target_tick, event::HISTORY_GAP, &tx_id, Vec::new(), said.clone());
                // An agency that could not rebuild is suspended, its cursor at the gap.
                if let (Some(code), Some(scope)) = (said.get("error").and_then(Value::as_str), self.agency_scope.clone()) {
                    self.coordinator.suspend_scope(&scope);
                    self.journal_scope(target_tick, &tx_id, &scope, true, code);
                }
                (Vec::new(), Some(said))
            }
            Err(e) => return Err(e),
        };

        // B4 (continued): the final receipt of an intent the world queued at B3 (this tick's or an earlier one)
        // goes to the agency as its outcome (NEXUS §9, §12.2). One still not terminal, or one the world cannot
        // say, stays owed (NEXUS §9: the operation is reconciled, never issued again). Only what the agency
        // accepted leaves the list.
        let mut final_receipts: Vec<Receipt> = Vec::new();
        if let Some(ag) = agency.as_deref_mut().filter(|_| agency_active) {
            let pending = std::mem::take(&mut self.pending_outcomes);
            let mut outcome: Result<()> = Ok(());
            for op in &pending {
                let r = match world.status(op) {
                    Ok(r) if r.status.is_terminal() => r,
                    _ => continue,
                };
                match ag.apply_outcome(&r) {
                    Ok(()) => {
                        self.coordinator.complete_in_flight(&r.operation_id);
                        self.journal_receipt(target_tick, &r);
                        final_receipts.push(r);
                    }
                    Err(e) => {
                        outcome = Err(e);
                        break;
                    }
                }
            }
            let delivered: BTreeSet<&str> = final_receipts.iter().map(|r| r.operation_id.as_str()).collect();
            self.pending_outcomes = pending.into_iter().filter(|op| !delivered.contains(op.as_str())).collect();
            outcome?;
        }

        // B4 (continued): outcomes of narrative requests the world has finished go back to the narrative as task
        // results (NEXUS §12.3: terminal outcomes only after the owner commits them). A suspended or non-due narrative
        // is told nothing: what it is owed waits for its next run (I-23, NX-02).
        let mut delivered: Vec<Value> = Vec::new();
        if let Some(nar) = narrative.as_deref_mut().filter(|_| narrative_due && !self.narrative_suspended()) {
            let mut still_open = Vec::new();
            let mut outstanding = std::mem::take(&mut self.outstanding_requests).into_iter();
            let mut outcome: Result<()> = Ok(());
            while let Some((request_id, operation_id, tick)) = outstanding.next() {
                match world.status(&operation_id) {
                    Ok(r) if r.status.is_terminal() => {
                        let status = if r.status == Status::Completed { "completed" } else { "failed" };
                        let payload = Value::map([
                            ("request_id", request_id.as_str().into()),
                            ("status", status.into()),
                            ("result", Value::map([("code", r.code.map(|c| c.as_str().into()).unwrap_or(Value::Null)), ("message", r.message.as_str().into())])),
                        ]);
                        let input_op_id = format!("{operation_id}:result");
                        match nar.submit_narrative_input(&input_op_id, INPUT_RECORD_TASK_RESULT, payload.clone()) {
                            Ok(_) => {
                                narrative_inputs.push(RecordedNarrativeInput { operation_id: input_op_id, input_type: INPUT_RECORD_TASK_RESULT.into(), payload });
                                self.coordinator.complete_in_flight(&operation_id);
                                let answered = Value::map([("request_id", request_id.as_str().into()), ("operation_id", operation_id.as_str().into()), ("status", r.status.as_str().into())]);
                                self.journal(target_tick, event::REQUEST_ANSWERED, &operation_id, r.event_refs.clone(), answered.clone());
                                delivered.push(answered);
                            }
                            Err(e) => {
                                still_open.push((request_id, operation_id, tick));
                                still_open.extend(outstanding);
                                outcome = Err(e);
                                break;
                            }
                        }
                    }
                    _ => still_open.push((request_id, operation_id, tick)),
                }
            }
            self.outstanding_requests = still_open;
            outcome?;
        }

        // B5: narrative epoch at committed frontier (never advances world time, I-10)
        self.coordinator.advance_barrier(Barrier::B5NarrativeEpoch)?;
        let tick_before_narrative = world.get_frontier("world")?.tick;
        let suspended_before_epoch = self.narrative_suspended();
        let narrative_epoch = match narrative.as_deref_mut().filter(|_| narrative_due) {
            Some(nar) => match nar.run_epoch(world, observer, budget) {
                Ok(epoch) => Some(epoch),
                // A suspended narrative's failing epoch is contained (I-23): the scope stays suspended, B6 is
                // skipped for it, and the others complete their tick.
                Err(_) if suspended_before_epoch => None,
                Err(e) => return Err(e),
            },
            None => None,
        };
        let tick_after_narrative = world.get_frontier("world")?.tick;
        if tick_after_narrative != tick_before_narrative {
            return Err(NexusError::new(ErrorCode::InvalidTransition, "narrative epoch must not advance world time (I-10)"));
        }
        // A gap in the world's event stream suspends the narrative (NEXUS §10, §20: "Suspend dependent scopes when
        // providers fail. Continue independent scopes"; I-15). The narrative keeps being asked at B5, since its next
        // epoch is how it resynchronizes when the world supplies the missing event; an epoch without a gap resumes it.
        if let (Some(scope), Some(epoch)) = (self.narrative_scope.clone(), narrative_epoch.as_ref()) {
            if Self::history_gap(epoch) {
                self.coordinator.suspend_scope(&scope);
                self.journal_scope(target_tick, &tx_id, &scope, true, ErrorCode::HistoryGap.as_str());
            } else if self.coordinator.is_scope_suspended(&scope) {
                self.coordinator.resume_scope(&scope);
                self.journal_scope(target_tick, &tx_id, &scope, false, "epoch without a gap");
            }
        }
        let narrative_suspended = self.narrative_scope.as_deref().map_or(false, |s| self.coordinator.is_scope_suspended(s));

        // B6: collect outgoing narrative requests. A suspended or non-due narrative takes no part in the routing.
        self.coordinator.advance_barrier(Barrier::B6RouteNarrative)?;
        let narrative_requests = if !narrative_due || narrative_suspended {
            Vec::new()
        } else {
            narrative.as_deref().map(|n| n.pending_requests()).unwrap_or_default()
        };
        // A request that names an actor is put to the agency (NEXUS §14); an agency whose scope is suspended is
        // not asked, and the request waits for its next run as one the actor deferred does (I-23).
        // Requests for the world go to the world through the contract, as intents under the registered action
        // schema (NEXUS §12.3, §14): the narrative never changes world state itself.
        let mut routed: Vec<Value> = Vec::new();
        // The action schemas the world registers (NEXUS §6, §12.3): a world that declares some takes a request only
        // under one of them.
        let registered: Vec<String> = if narrative_requests.is_empty() { Vec::new() } else { world.describe().schemas };
        for (index, entry) in narrative_requests.iter().enumerate() {
            // A request for another target (the host, a disclosure) is the host's to route.
            if entry.get("target_adapter").and_then(Value::as_str).is_some_and(|t| t != request_target::WORLD) {
                continue;
            }
            // The contract's shape (`PendingRequest`). One that breaks it is not sent: its outcome is defined
            // (`INVALID_SCHEMA`, failed), the narrative is told when the request can be named, and the tick goes on.
            let r = match PendingRequest::from_value(entry) {
                Ok(r) => r,
                Err(e) => {
                    let request_id = entry.get("request_id").and_then(Value::as_str).unwrap_or_default().to_string();
                    let operation_id = format!("{}:request:{}", self.coordinator.session_id, request_id);
                    if !request_id.is_empty() {
                        let payload = Value::map([
                            ("request_id", request_id.as_str().into()),
                            ("status", "failed".into()),
                            ("result", Value::map([("code", e.code.as_str().into()), ("message", e.message.as_str().into())])),
                        ]);
                        if let Some(nar) = narrative.as_deref_mut() {
                            let input_op_id = format!("{operation_id}:result");
                            nar.submit_narrative_input(&input_op_id, INPUT_RECORD_TASK_RESULT, payload.clone())?;
                            narrative_inputs.push(RecordedNarrativeInput { operation_id: input_op_id, input_type: INPUT_RECORD_TASK_RESULT.into(), payload });
                        }
                    }
                    let entry = Value::map([
                        ("request_id", request_id.as_str().into()),
                        ("operation_id", operation_id.as_str().into()),
                        ("index", (index as i64).into()),
                        ("outcome", e.code.as_str().into()),
                        ("status", "failed".into()),
                        ("message", e.message.as_str().into()),
                    ]);
                    self.route(target_tick, &mut routed, entry);
                    continue;
                }
            };
            let request_id = r.request_id.clone();
            let operation_id = format!("{}:request:{}", self.coordinator.session_id, request_id);
            let actor = r.actor_id.clone();
            // NEXUS §14: "Apply world constraints before accepting a request." A world that is only observed takes
            // none, and a world takes a request only under an action schema it registers (NEXUS §12.3: "Map graph
            // requests to world operations through registered action schemas"). Such a request is over before any
            // actor is asked: the narrative is told, and nothing is sent.
            let unroutable = if observed {
                Some(Self::observed_world())
            } else if !registered.is_empty() && !registered.iter().any(|s| s == &r.action_type) {
                Some(NexusError::new(ErrorCode::UnknownReference, format!("the world registers no action schema {:?}", r.action_type)))
            } else {
                None
            };
            if let Some(e) = unroutable {
                let entry = Self::fail_request(narrative.as_deref_mut(), &mut narrative_inputs, &request_id, &operation_id, &e)?;
                self.route(target_tick, &mut routed, entry);
                continue;
            }
            // NEXUS §11: reject lossy tick_unit mappings for deadlines that require exact time.
            if let Some(deadline) = r.deadline_tick {
                Self::map_deadline(deadline, self.world_tick_unit)?;
            }
            let graph_id = r.graph_id.clone().unwrap_or_default();
            // NEXUS §14 (AUTH-003, AUTH-004): a request that names an actor is the narrative asking, not deciding.
            // It is a motivation request put to the actor's decision authority, which accepts, refuses or defers
            // (rule 3: a message with a fixed default, refusal); the world sees it only on acceptance. Only a graph
            // registered as that actor's execution authority sends a request straight through; a request naming
            // no one is an opportunity the world may take up.
            let class = match &actor {
                Some(a) if self.ownership.authorise(family::DECISIONS, Authority::Execution, &graph_id, Some(a)).is_err() => InterventionClass::RequestMotivation,
                Some(_) => InterventionClass::DirectExecution,
                None => InterventionClass::EstablishOpportunity,
            };
            if class == InterventionClass::RequestMotivation {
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
                };
                let agency_present = agency.is_some();
                let decision = match agency.as_deref_mut().filter(|_| agency_active) {
                    Some(ag) => ag.narrative_request(&req)?,
                    None if agency_present => InterventionDecision::Defer,
                    None => InterventionDecision::Refuse { reason: "NO_DECISION_HANDLER".into() },
                };
                let (outcome, status) = match decision {
                    InterventionDecision::Accept => (None, None),
                    InterventionDecision::Defer => (Some("deferred".to_string()), None),
                    InterventionDecision::Refuse { reason } => {
                        // The narrative is told its request failed, and why, as a task result (NEXUS §12.3).
                        let payload = Value::map([
                            ("request_id", request_id.as_str().into()),
                            ("status", "failed".into()),
                            ("result", Value::map([("code", reason.as_str().into()), ("message", format!("refused by the actor's decision authority: {reason}").into())])),
                        ]);
                        if let Some(nar) = narrative.as_deref_mut() {
                            let input_op_id = format!("{operation_id}:result");
                            nar.submit_narrative_input(&input_op_id, INPUT_RECORD_TASK_RESULT, payload.clone())?;
                            narrative_inputs.push(RecordedNarrativeInput { operation_id: input_op_id, input_type: INPUT_RECORD_TASK_RESULT.into(), payload });
                        }
                        (Some(format!("refused:{reason}")), Some("failed"))
                    }
                };
                if let Some(outcome) = outcome {
                    let mut entry = Value::map([("request_id", request_id.as_str().into()), ("operation_id", operation_id.as_str().into()), ("outcome", outcome.into())]);
                    if let (Some(st), Value::Map(m)) = (status, &mut entry) {
                        m.insert("status".into(), st.into());
                    }
                    self.route(target_tick, &mut routed, entry);
                    continue;
                }
            }
            let intent = Intent {
                operation_id: operation_id.clone(),
                issuer_id: format!("{}:narrative", self.coordinator.session_id),
                actor_ref: actor.clone(),
                action_type: r.action_type.clone(),
                schema_version: 1,
                effective_tick: Some(target_tick + 1),
                expected_revisions: BTreeMap::new(),
                execution_epoch: None,
                parameters: r.parameters.clone(),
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
                    self.route(target_tick, &mut routed, entry);
                    Ok(None)
                }
                Ok(()) => world.submit(&intent).map(Some),
            };
            match submitted {
                // Held over: its entry is already in the report.
                Ok(None) => {}
                Ok(Some(rec)) => {
                    if rec.status.is_terminal() {
                        self.coordinator.complete_in_flight(&operation_id);
                    }
                    self.outstanding_requests.push((request_id.clone(), operation_id.clone(), target_tick));
                    let entry = routed_entry(rec.status.as_str());
                    self.route(target_tick, &mut routed, entry);
                }
                Err(e) => {
                    self.coordinator.complete_in_flight(&operation_id);
                    // The world did not take the request (one that refuses it answers `Rejected`, whose result returns at a
                    // B4). The request is over: the narrative is told now, as it is told a refusal (NEXUS §12.3), and
                    // nothing is left outstanding for a status the world will never have.
                    let payload = Value::map([
                        ("request_id", request_id.as_str().into()),
                        ("status", "failed".into()),
                        ("result", Value::map([("code", e.code.as_str().into()), ("message", e.message.as_str().into())])),
                    ]);
                    if let Some(nar) = narrative.as_deref_mut() {
                        let input_op_id = format!("{operation_id}:result");
                        nar.submit_narrative_input(&input_op_id, INPUT_RECORD_TASK_RESULT, payload.clone())?;
                        narrative_inputs.push(RecordedNarrativeInput { operation_id: input_op_id, input_type: INPUT_RECORD_TASK_RESULT.into(), payload });
                    }
                    // The entry says the request is over, as a delivered result's does (`status`).
                    let mut entry = routed_entry(e.code.as_str());
                    if let Value::Map(m) = &mut entry {
                        m.insert("status".into(), "failed".into());
                    }
                    self.route(target_tick, &mut routed, entry);
                }
            }
        }
        routed.extend(delivered);

        // B7: publish
        self.coordinator.advance_barrier(Barrier::B7PublishHost)?;

        Ok((
            TickReport {
                tick: target_tick,
                world_frontier: Some(world_frontier),
                submitted_receipts,
                final_receipts,
                world_events,
                narrative_epoch,
                narrative_requests,
                routed_requests: routed,
                history_gap,
            },
            collected,
            narrative_inputs,
        ))
    }
}

fn first_diff_str(expected: &[String], actual: &[String]) -> Option<String> {
    let max = expected.len().max(actual.len());
    for i in 0..max {
        match (expected.get(i), actual.get(i)) {
            (Some(e), Some(a)) if e == a => continue,
            (_, Some(a)) => return Some(a.clone()),
            (Some(e), None) => return Some(e.clone()),
            (None, None) => break,
        }
    }
    None
}

fn first_diff_receipt(expected: &[Receipt], actual: &[Receipt]) -> Option<String> {
    let max = expected.len().max(actual.len());
    for i in 0..max {
        match (expected.get(i), actual.get(i)) {
            (Some(e), Some(a)) if e == a => continue,
            (_, Some(a)) => return Some(a.operation_id.clone()),
            (Some(e), None) => return Some(e.operation_id.clone()),
            (None, None) => break,
        }
    }
    None
}

/// The composition is the provider of the two journals it keeps (NEXUS §10): the coordinator's and the presentation
/// journal are read through the contract like any other, by the cursor contract and under the observer's policies.
/// It answers for no other journal, takes no intent and has no projection.
impl Provider for Composition {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new(&self.coordinator.session_id, ENGINE_TYPE, env!("CARGO_PKG_VERSION"));
        d.schemas = event::ALL.iter().map(|(event_type, _)| event_type.to_string()).collect();
        d.capabilities.insert(cap::HISTORY_READ.into());
        d
    }

    fn get_frontier(&self, scope: &str) -> Result<Frontier> {
        self.own_journal(scope).map(Journal::frontier)
    }

    fn query_at(&self, _frontier: Option<&Frontier>, _query: &Value, _observer: &Observer) -> Result<ProjectionPage> {
        Err(NexusError::new(ErrorCode::Unsupported, "the coordinator has no projection: its records are its journal"))
    }

    fn read_events(&self, scope: &str, after: Cursor, through: Option<Cursor>, filter: &EventFilter, observer: &Observer, limit: usize) -> Result<EventPage> {
        self.own_journal(scope)?.read(after, through, filter, observer, limit)
    }
}
