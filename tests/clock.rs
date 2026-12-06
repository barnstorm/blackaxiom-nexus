//! Clock authority, tick_unit mapping, multi-rate PartSchedule, and wakes (NEXUS §11, NX-02).

use nexus::compose::{PartSchedule, ScheduledPart};
use nexus::ownership::family;
use nexus::provider::{EventPage, ProjectionPage};
use nexus::{
    cap, Advance, Checkpoint, Composition, DecisionCollector, ErrorCode, Event, Frontier, Intent,
    NarrativeRunner, NexusError, Observer, Provider, Receipt, Result, Revision, ServiceDescriptor,
    Slots, Status, Tick, Value,
};
use std::collections::{BTreeMap, BTreeSet};

/// Deterministic world that emits one event per logical tick it steps through (so stepping by 1s, 2s, or 5s
/// produces the exact same event stream and state hash for equivalent inputs).
#[derive(Clone, Debug)]
struct ClockWorld {
    id: String,
    tick: Tick,
    rev: u64,
    tick_unit: Option<u64>,
    scheduled_inputs: BTreeMap<Tick, Vec<String>>,
    events: Vec<Event>,
    receipts: BTreeMap<String, Receipt>,
}

impl ClockWorld {
    fn new(id: &str) -> Self {
        ClockWorld {
            id: id.into(),
            tick: 0,
            rev: 0,
            tick_unit: None,
            scheduled_inputs: BTreeMap::new(),
            events: Vec::new(),
            receipts: BTreeMap::new(),
        }
    }

    fn frontier(&self) -> Frontier {
        Frontier {
            revision: Revision(format!("r{}", self.rev)),
            cursor: self.events.len() as u64,
            tick: self.tick,
        }
    }

    fn emit(&mut self, tick: Tick, event_type: &str, corr: Option<String>) {
        self.rev += 1;
        let seq = (self.events.len() + 1) as u64;
        self.events.push(Event {
            event_id: format!("{}:ev:{seq}", self.id),
            source: self.id.clone(),
            sequence: seq,
            tick,
            event_type: event_type.into(),
            actor_id: None,
            subject_ids: Vec::new(),
            payload: Value::map([("tick", tick.into())]),
            cause_event_ids: Vec::new(),
            correlation_id: corr,
            visibility: nexus::provider::PUBLIC_POLICY.into(),
            schema_version: 1,
        });
    }
}

impl Provider for ClockWorld {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new(&self.id, "clock_world", "0.1.0");
        d.authority_scopes = vec![family::ENTITIES.into(), family::FACTS.into(), family::HISTORY.into()];
        d.capabilities = BTreeSet::from([
            cap::STATE_QUERY.into(),
            cap::HISTORY_READ.into(),
            cap::ACTION_SUBMIT.into(),
            cap::ACTION_STATUS.into(),
        ]);
        d.tick_unit = self.tick_unit;
        d
    }

    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(self.frontier())
    }

    fn query_at(&self, _frontier: Option<&Frontier>, _query: &Value, _observer: &Observer) -> Result<ProjectionPage> {
        Ok(ProjectionPage { frontier: self.frontier(), items: Vec::new() })
    }

    fn read_events(
        &self,
        _scope: &str,
        cursor: u64,
        _until: Option<u64>,
        filter: &nexus::EventFilter,
        observer: &Observer,
        limit: usize,
    ) -> Result<EventPage> {
        let events: Vec<Event> = self
            .events
            .iter()
            .filter(|e| e.sequence > cursor && filter.matches(e) && nexus::provider::event_readable(e, observer))
            .take(limit)
            .cloned()
            .collect();
        let next_cursor = events.last().map(|e| e.sequence).unwrap_or(cursor);
        Ok(EventPage { frontier: self.frontier(), events, next_cursor })
    }

    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        self.emit(self.tick, &intent.action_type, Some(intent.operation_id.clone()));
        let r = Receipt::new(&intent.operation_id, Status::Completed);
        self.receipts.insert(intent.operation_id.clone(), r.clone());
        Ok(r)
    }

    fn status(&self, operation_id: &str) -> Result<Receipt> {
        self.receipts
            .get(operation_id)
            .cloned()
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown op {operation_id}")))
    }
}

impl Advance for ClockWorld {
    fn advance_to(&mut self, target: Tick, _budget: usize) -> Result<Frontier> {
        while self.tick < target {
            self.tick += 1;
            let t = self.tick;
            self.emit(t, "world:tick", None);
            if let Some(inputs) = self.scheduled_inputs.get(&t).cloned() {
                for ev in inputs {
                    self.emit(t, &ev, None);
                }
            }
        }
        Ok(self.frontier())
    }
}

impl Checkpoint for ClockWorld {
    fn state_hash(&self) -> String {
        nexus::json::hash(&self.export_checkpoint().unwrap())
    }

    fn export_checkpoint(&self) -> Result<Value> {
        Ok(Value::map([
            ("tick", self.tick.into()),
            ("rev", (self.rev as i64).into()),
            ("events", Value::List(self.events.iter().map(Event::to_value).collect())),
        ]))
    }

    fn restore_checkpoint(&mut self, _checkpoint: &Value) -> Result<()> {
        Ok(())
    }
}

struct TrackingAgency {
    ran_ticks: Vec<Tick>,
    observed_sequences: Vec<u64>,
}

impl TrackingAgency {
    fn new() -> Self {
        TrackingAgency { ran_ticks: Vec::new(), observed_sequences: Vec::new() }
    }
}

impl DecisionCollector for TrackingAgency {
    fn collect_decisions(&mut self, _tx_id: &str, tick: Tick, _world: &dyn Provider, _observer: &Observer, _budget: usize) -> Result<Vec<Intent>> {
        self.ran_ticks.push(tick);
        Ok(Vec::new())
    }

    fn commit_decisions(&mut self, _tx_id: &str) -> Result<()> {
        Ok(())
    }

    fn abort_decisions(&mut self, _tx_id: &str) -> Result<()> {
        Ok(())
    }

    fn observe_events(&mut self, events: &[Event]) -> Result<()> {
        self.observed_sequences.extend(events.iter().map(|e| e.sequence));
        Ok(())
    }

    fn apply_outcome(&mut self, _receipt: &Receipt) -> Result<()> {
        Ok(())
    }
}

struct TrackingNarrative {
    ran_ticks: Vec<Tick>,
    cursor: u64,
    observed_sequences: Vec<u64>,
    requests: Vec<Value>,
}

impl TrackingNarrative {
    fn new() -> Self {
        TrackingNarrative { ran_ticks: Vec::new(), cursor: 0, observed_sequences: Vec::new(), requests: Vec::new() }
    }
}

impl NarrativeRunner for TrackingNarrative {
    fn run_epoch(&mut self, world: &dyn Provider, observer: &Observer, budget: usize) -> Result<Value> {
        let f = world.get_frontier(nexus::journal::WORLD)?;
        self.ran_ticks.push(f.tick);
        let page = world.read_events(nexus::journal::WORLD, self.cursor, None, &nexus::EventFilter::any(), observer, budget)?;
        self.observed_sequences.extend(page.events.iter().map(|e| e.sequence));
        self.cursor = page.next_cursor;
        Ok(Value::map([("tick", f.tick.into())]))
    }

    fn pending_requests(&self) -> Vec<Value> {
        self.requests.clone()
    }

    fn submit_narrative_input(&mut self, op_id: &str, _input_type: &str, _payload: Value) -> Result<Receipt> {
        Ok(Receipt::new(op_id, Status::Completed))
    }
}

#[test]
fn three_parts_with_intervals_one_three_and_two_miss_no_committed_event() {
    // NX-02.T1: three components with intervals 1 (world), 3 (agency), and 2 (narrative) advance in one session
    // without missing a committed event or required boundary.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("world:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let mut world = ClockWorld::new("world:1");
    let mut comp = Composition::new("sess:mr", &slots, &[&world]).unwrap();
    comp.set_schedule(ScheduledPart::Agency, PartSchedule::every(3).unwrap());
    comp.set_schedule(ScheduledPart::Narrative, PartSchedule::every(2).unwrap());

    let mut agency = TrackingAgency::new();
    let mut narrative = TrackingNarrative::new();

    for t in 1..=6 {
        comp.step_tick(&mut world, Some(&mut agency), Some(&mut narrative), &obs, t, 100).unwrap();
    }

    assert_eq!(world.tick, 6);
    assert_eq!(agency.ran_ticks, vec![3, 6], "agency runs every 3 ticks");
    assert_eq!(narrative.ran_ticks, vec![2, 4, 6], "narrative runs every 2 ticks");
    assert_eq!(agency.observed_sequences, vec![1, 2, 3, 4, 5, 6], "agency missed no committed event");
    assert_eq!(narrative.observed_sequences, vec![1, 2, 3, 4, 5, 6], "narrative missed no committed event");
}

#[test]
fn a_wake_runs_a_part_before_its_interval() {
    // NX-02.T2: a host wake runs the affected part before its configured interval, then normal cadence resumes.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("world:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let mut world = ClockWorld::new("world:1");
    let mut comp = Composition::new("sess:wake", &slots, &[&world]).unwrap();
    comp.set_schedule(ScheduledPart::Agency, PartSchedule::every(5).unwrap());
    comp.set_schedule(ScheduledPart::Narrative, PartSchedule::every(5).unwrap());

    let mut agency = TrackingAgency::new();
    let mut narrative = TrackingNarrative::new();

    // Tick 1: neither due.
    comp.step_tick(&mut world, Some(&mut agency), Some(&mut narrative), &obs, 1, 100).unwrap();
    assert!(agency.ran_ticks.is_empty());
    assert!(narrative.ran_ticks.is_empty());

    // Wake agency before tick 2.
    comp.wake(ScheduledPart::Agency, "urgent_threat");
    comp.step_tick(&mut world, Some(&mut agency), Some(&mut narrative), &obs, 2, 100).unwrap();
    assert_eq!(agency.ran_ticks, vec![2], "wake ran agency before interval 5");
    assert!(narrative.ran_ticks.is_empty(), "unwoken narrative stayed idle");

    // Tick 3: wake was consumed; wake narrative instead.
    comp.wake(ScheduledPart::Narrative, "milestone_triggered");
    comp.step_tick(&mut world, Some(&mut agency), Some(&mut narrative), &obs, 3, 100).unwrap();
    assert_eq!(agency.ran_ticks, vec![2], "agency did not run again after wake consumed");
    assert_eq!(narrative.ran_ticks, vec![3], "wake ran narrative before interval 5");
}

#[test]
fn the_same_inputs_stepped_by_ones_by_twos_and_by_fives_give_one_world_hash() {
    // NX-02.T3: different host frame rates (stepping by 1s, 2s, and 5s) with equivalent input schedules produce
    // the exact same authoritative world state hash.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("world:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let inputs = BTreeMap::from([
        (2, vec!["input:alpha".to_string()]),
        (5, vec!["input:beta".to_string()]),
        (7, vec!["input:gamma".to_string()]),
        (10, vec!["input:delta".to_string()]),
    ]);

    let run_with_step = |step: Tick| -> String {
        let mut world = ClockWorld::new("world:1");
        world.scheduled_inputs = inputs.clone();
        let mut comp = Composition::new("sess:rate", &slots, &[&world]).unwrap();
        let mut t = step;
        while t <= 10 {
            comp.step_tick(&mut world, None, None, &obs, t, 100).unwrap();
            t += step;
        }
        assert_eq!(world.tick, 10);
        world.state_hash()
    };

    let h1 = run_with_step(1);
    let h2 = run_with_step(2);
    let h5 = run_with_step(5);
    assert_eq!(h1, h2, "step-by-1 and step-by-2 must yield identical world state hash");
    assert_eq!(h1, h5, "step-by-1 and step-by-5 must yield identical world state hash");
}

#[test]
fn a_caller_that_is_not_the_clock_owner_is_refused() {
    // NEXUS §11: "The clock owner shall authorize each target logical tick. Other services shall not advance it
    // independently." With a clock owner registered, any other caller is refused with NotAuthorised; with none,
    // any caller succeeds (rule 1).
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("world:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let mut world = ClockWorld::new("world:1");
    let mut comp = Composition::new("sess:clk", &slots, &[&world]).unwrap();

    // No clock owner registered yet: step_tick works as before (rule 1).
    comp.step_tick(&mut world, None, None, &obs, 1, 100).unwrap();
    assert_eq!(world.tick, 1);

    // Register clock owner: non-owner and unauthenticated callers are refused with NotAuthorised.
    comp.coordinator.register_clock("host:clock");
    let err = comp.step_tick_as("rogue:service", &mut world, None, None, &obs, 2, 100).unwrap_err();
    assert_eq!(err.code, ErrorCode::NotAuthorised);
    assert_eq!(world.tick, 1, "refused caller must not advance world");

    let err_unauth = comp.step_tick(&mut world, None, None, &obs, 2, 100).unwrap_err();
    assert_eq!(err_unauth.code, ErrorCode::NotAuthorised);

    // Registered clock owner succeeds.
    let rep = comp.step_tick_as("host:clock", &mut world, None, None, &obs, 2, 100).unwrap();
    assert_eq!(rep.tick, 2);
    assert_eq!(world.tick, 2);
}

#[test]
fn a_lossy_tick_unit_mapping_for_a_deadline_is_refused() {
    // NEXUS §11: "Use an explicit mapping if providers use different tick units. Reject lossy mappings for
    // deadlines that require exact time."
    assert_eq!(Composition::map_deadline(10, 5).unwrap(), 2);
    let err = Composition::map_deadline(7, 5).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidSchema);

    // Through ServiceDescriptor::tick_unit and Composition::step_tick: a narrative request with a lossy deadline
    // against a world with tick_unit = 5 is refused.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("world:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let mut world = ClockWorld::new("world:1");
    world.tick_unit = Some(5);
    let mut comp = Composition::new("sess:tu", &slots, &[&world]).unwrap();
    let mut narrative = TrackingNarrative::new();
    narrative.requests = vec![Value::map([
        ("request_id", "req:lossy".into()),
        ("target_adapter", "world".into()),
        ("action_type", "example:act".into()),
        ("deadline_tick", 7_i64.into()),
        ("parameters", Value::Map(BTreeMap::new())),
    ])];

    let err = comp.step_tick(&mut world, None, Some(&mut narrative), &obs, 5, 100).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidSchema, "lossy deadline_tick 7 for tick_unit 5 must be refused");

    // Exact deadline_tick 10 succeeds.
    narrative.requests = vec![Value::map([
        ("request_id", "req:exact".into()),
        ("target_adapter", "world".into()),
        ("action_type", "example:act".into()),
        ("deadline_tick", 10_i64.into()),
        ("parameters", Value::Map(BTreeMap::new())),
    ])];
    let rep = comp.step_tick(&mut world, None, Some(&mut narrative), &obs, 10, 100).unwrap();
    assert_eq!(rep.tick, 10);
}
