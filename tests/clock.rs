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
    clock_mode: nexus::provider::ClockMode,
    /// How often the composition asked it to advance, to submit and to cancel.
    advance_calls: usize,
    submit_calls: usize,
    /// Every intent it was sent, in order.
    intents: Vec<Intent>,
    /// When set, an intent is queued and committed at the first tick after its effective tick.
    queue: bool,
    queued: Vec<Intent>,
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
            clock_mode: nexus::provider::ClockMode::HostDriven,
            advance_calls: 0,
            submit_calls: 0,
            intents: Vec::new(),
            queue: false,
            queued: Vec::new(),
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
        d.authority_scopes = vec![
            family::ENTITIES.into(),
            family::FACTS.into(),
            family::HISTORY.into(),
        ];
        d.capabilities = BTreeSet::from([
            cap::STATE_QUERY.into(),
            cap::HISTORY_READ.into(),
            cap::ACTION_SUBMIT.into(),
            cap::ACTION_STATUS.into(),
        ]);
        d.tick_unit = self.tick_unit;
        d.clock_mode = self.clock_mode;
        d
    }

    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(self.frontier())
    }

    fn query_at(
        &self,
        _frontier: Option<&Frontier>,
        _query: &Value,
        _observer: &Observer,
    ) -> Result<ProjectionPage> {
        Ok(ProjectionPage {
            frontier: self.frontier(),
            items: Vec::new(),
        })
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
            .filter(|e| {
                e.sequence > cursor
                    && filter.matches(e)
                    && nexus::provider::event_readable(e, observer)
            })
            .take(limit)
            .cloned()
            .collect();
        let next_cursor = events.last().map(|e| e.sequence).unwrap_or(cursor);
        Ok(EventPage {
            frontier: self.frontier(),
            events: events.into_iter().map(Into::into).collect(),
            next_cursor,
        })
    }

    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        self.submit_calls += 1;
        self.intents.push(intent.clone());
        if self.queue {
            let r = Receipt::new(&intent.operation_id, Status::Queued);
            self.receipts.insert(intent.operation_id.clone(), r.clone());
            self.queued.push(intent.clone());
            return Ok(r);
        }
        self.emit(
            self.tick,
            &intent.action_type,
            Some(intent.operation_id.clone()),
        );
        let r = Receipt::new(&intent.operation_id, Status::Completed);
        self.receipts.insert(intent.operation_id.clone(), r.clone());
        Ok(r)
    }

    fn status(&self, operation_id: &str) -> Result<Receipt> {
        self.receipts.get(operation_id).cloned().ok_or_else(|| {
            NexusError::new(
                ErrorCode::UnknownReference,
                format!("unknown op {operation_id}"),
            )
        })
    }
}

impl Advance for ClockWorld {
    fn advance_to(&mut self, target: Tick, _budget: usize) -> Result<Frontier> {
        self.advance_calls += 1;
        while self.tick < target {
            self.tick += 1;
            let t = self.tick;
            self.emit(t, "world:tick", None);
            let (due, later): (Vec<Intent>, Vec<Intent>) = std::mem::take(&mut self.queued)
                .into_iter()
                .partition(|i| t > i.effective_tick.unwrap_or(0));
            self.queued = later;
            for intent in due {
                self.emit(t, &intent.action_type, Some(intent.operation_id.clone()));
                self.receipts.insert(
                    intent.operation_id.clone(),
                    Receipt::new(&intent.operation_id, Status::Completed),
                );
            }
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
            (
                "events",
                Value::List(self.events.iter().map(Event::to_value).collect()),
            ),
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
        TrackingAgency {
            ran_ticks: Vec::new(),
            observed_sequences: Vec::new(),
        }
    }
}

impl DecisionCollector for TrackingAgency {
    fn collect_decisions(
        &mut self,
        _tx_id: &str,
        tick: Tick,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        self.ran_ticks.push(tick);
        Ok(Vec::new())
    }

    fn commit_decisions(&mut self, _tx_id: &str) -> Result<()> {
        Ok(())
    }

    fn abort_decisions(&mut self, _tx_id: &str) -> Result<()> {
        Ok(())
    }

    fn observe_events(&mut self, events: &[nexus::Shared<Event>]) -> Result<()> {
        self.observed_sequences
            .extend(events.iter().map(|e| e.sequence));
        Ok(())
    }

    fn apply_outcome(&mut self, _receipt: &Receipt) -> Result<()> {
        Ok(())
    }
}

/// A narrative that lists its requests until it is told how each ended (as OMEN's outbox does), and keeps what it
/// was told.
struct TrackingNarrative {
    ran_ticks: Vec<Tick>,
    cursor: u64,
    observed_sequences: Vec<u64>,
    requests: Vec<Value>,
    results: Vec<Value>,
}

impl TrackingNarrative {
    fn new() -> Self {
        TrackingNarrative {
            ran_ticks: Vec::new(),
            cursor: 0,
            observed_sequences: Vec::new(),
            requests: Vec::new(),
            results: Vec::new(),
        }
    }
}

impl NarrativeRunner for TrackingNarrative {
    fn run_epoch(
        &mut self,
        world: &dyn Provider,
        observer: &Observer,
        budget: usize,
    ) -> Result<Value> {
        let f = world.get_frontier(nexus::journal::WORLD)?;
        self.ran_ticks.push(f.tick);
        let page = world.read_events(
            nexus::journal::WORLD,
            self.cursor,
            None,
            &nexus::EventFilter::any(),
            observer,
            budget,
        )?;
        self.observed_sequences
            .extend(page.events.iter().map(|e| e.sequence));
        self.cursor = page.next_cursor;
        Ok(Value::map([("tick", f.tick.into())]))
    }

    fn pending_requests(&self) -> Vec<Value> {
        self.requests.clone()
    }

    fn submit_narrative_input(
        &mut self,
        op_id: &str,
        input_type: &str,
        payload: Value,
    ) -> Result<Receipt> {
        if input_type != nexus::contract::INPUT_RECORD_TASK_RESULT {
            return Ok(Receipt::new(op_id, Status::Completed));
        }
        let id = payload
            .get("request_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        self.requests
            .retain(|r| r.get("request_id").and_then(Value::as_str) != Some(id.as_str()));
        self.results.push(payload);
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
        comp.step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            t,
            100,
        )
        .unwrap();
    }

    assert_eq!(world.tick, 6);
    assert_eq!(agency.ran_ticks, vec![3, 6], "agency runs every 3 ticks");
    assert_eq!(
        narrative.ran_ticks,
        vec![2, 4, 6],
        "narrative runs every 2 ticks"
    );
    assert_eq!(
        agency.observed_sequences,
        vec![1, 2, 3, 4, 5, 6],
        "agency missed no committed event"
    );
    assert_eq!(
        narrative.observed_sequences,
        vec![1, 2, 3, 4, 5, 6],
        "narrative missed no committed event"
    );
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
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        1,
        100,
    )
    .unwrap();
    assert!(agency.ran_ticks.is_empty());
    assert!(narrative.ran_ticks.is_empty());

    // Wake agency before tick 2.
    comp.wake(ScheduledPart::Agency, "urgent_threat");
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        2,
        100,
    )
    .unwrap();
    assert_eq!(
        agency.ran_ticks,
        vec![2],
        "wake ran agency before interval 5"
    );
    assert_eq!(
        agency.observed_sequences,
        vec![1, 2],
        "the woken agency is shown what waited for it (tick 1's event) and tick 2's"
    );
    assert!(
        narrative.ran_ticks.is_empty(),
        "unwoken narrative stayed idle"
    );

    // Tick 3: wake was consumed; wake narrative instead.
    comp.wake(ScheduledPart::Narrative, "milestone_triggered");
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        3,
        100,
    )
    .unwrap();
    assert_eq!(
        agency.ran_ticks,
        vec![2],
        "agency did not run again after wake consumed"
    );
    assert_eq!(
        narrative.ran_ticks,
        vec![3],
        "wake ran narrative before interval 5"
    );
    assert_eq!(
        narrative.observed_sequences,
        vec![1, 2, 3],
        "the woken narrative reads every event committed while it waited"
    );
    assert_eq!(
        agency.observed_sequences,
        vec![1, 2],
        "the agency, not woken, is shown nothing more until its next run"
    );

    // Normal cadence resumes: at tick 5 the agency is due and is shown the events that waited since tick 2.
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        4,
        100,
    )
    .unwrap();
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        5,
        100,
    )
    .unwrap();
    assert_eq!(agency.ran_ticks, vec![2, 5]);
    assert_eq!(agency.observed_sequences, vec![1, 2, 3, 4, 5]);
    assert_eq!(narrative.ran_ticks, vec![3, 5]);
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
            comp.step_tick(&mut world, None, None, &obs, t, 100)
                .unwrap();
            t += step;
        }
        assert_eq!(world.tick, 10);
        world.state_hash()
    };

    let h1 = run_with_step(1);
    let h2 = run_with_step(2);
    let h5 = run_with_step(5);
    assert_eq!(
        h1, h2,
        "step-by-1 and step-by-2 must yield identical world state hash"
    );
    assert_eq!(
        h1, h5,
        "step-by-1 and step-by-5 must yield identical world state hash"
    );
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
    comp.step_tick(&mut world, None, None, &obs, 1, 100)
        .unwrap();
    assert_eq!(world.tick, 1);

    // Register clock owner: non-owner and unauthenticated callers are refused with NotAuthorised.
    comp.coordinator.register_clock("host:clock");
    let err = comp
        .step_tick_as("rogue:service", &mut world, None, None, &obs, 2, 100)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotAuthorised);
    assert_eq!(world.tick, 1, "refused caller must not advance world");

    let err_unauth = comp
        .step_tick(&mut world, None, None, &obs, 2, 100)
        .unwrap_err();
    assert_eq!(err_unauth.code, ErrorCode::NotAuthorised);

    // Registered clock owner succeeds.
    let rep = comp
        .step_tick_as("host:clock", &mut world, None, None, &obs, 2, 100)
        .unwrap();
    assert_eq!(rep.tick, 2);
    assert_eq!(world.tick, 2);
}

#[test]
fn a_lossy_tick_unit_mapping_for_a_deadline_is_refused() {
    // NEXUS 11: "Use an explicit mapping if providers use different tick units. Reject lossy mappings for deadlines
    // that require exact time." A world whose descriptor declares a tick unit of 5 (five logical ticks to one of its
    // own) is advanced in its own unit and is sent a narrative request for its own next tick. A request whose deadline
    // falls between two of its ticks is refused, that request alone: it has a defined outcome (INVALID_SCHEMA,
    // failed), the narrative is told, the other request is routed and the tick commits. A logical target that is not
    // one of the world's ticks is refused before anything happens.
    assert_eq!(Composition::map_deadline(10, 5).unwrap(), 2);
    let err = Composition::map_deadline(7, 5).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidSchema);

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
    let request = |id: &str, deadline: i64| {
        Value::map([
            ("request_id", id.into()),
            ("target_adapter", "world".into()),
            ("action_type", "example:act".into()),
            ("deadline_tick", deadline.into()),
            ("parameters", Value::Map(BTreeMap::new().into())),
        ])
    };
    narrative.requests = vec![request("req:lossy", 7), request("req:exact", 10)];

    let rep = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 5, 100)
        .unwrap();
    assert_eq!(
        (rep.tick, world.tick, world.advance_calls),
        (5, 1, 1),
        "logical tick 5 is the world's tick 1"
    );
    assert_eq!(rep.world_frontier.as_ref().map(|f| f.tick), Some(1));
    let lossy = rep
        .routed_requests
        .iter()
        .find(|r| r.get("request_id").and_then(Value::as_str) == Some("req:lossy"))
        .expect("the lossy request has an entry");
    assert_eq!(
        (
            lossy.get("outcome").and_then(Value::as_str),
            lossy.get("status").and_then(Value::as_str)
        ),
        (Some("INVALID_SCHEMA"), Some("failed")),
        "{lossy:?}"
    );
    assert_eq!(
        narrative.results.len(),
        1,
        "the narrative is told about the lossy request: {:?}",
        narrative.results
    );
    let told = &narrative.results[0];
    assert_eq!(
        told.get("request_id").and_then(Value::as_str),
        Some("req:lossy")
    );
    assert_eq!(told.get("status").and_then(Value::as_str), Some("failed"));
    assert_eq!(
        told.get("result")
            .and_then(|r| r.get("code"))
            .and_then(Value::as_str),
        Some("INVALID_SCHEMA")
    );
    assert_eq!(
        world.intents.len(),
        1,
        "only the exact request reached the world"
    );
    assert_eq!(world.intents[0].operation_id, "sess:tu:request:req:exact");
    assert_eq!(
        world.intents[0].effective_tick,
        Some(2),
        "for the world's next tick, in its own unit"
    );

    // A logical tick that is not one of the world's is refused with nothing changed: no tick, no advance.
    let err = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 7, 100)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidSchema);
    assert_eq!(
        (comp.coordinator.tick(), world.tick, world.advance_calls),
        (5, 1, 1)
    );

    // The next tick commits: the refused request is not asked again and fails nothing.
    let rep = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 10, 100)
        .unwrap();
    assert_eq!((rep.tick, world.tick), (10, 2));
    assert!(
        rep.routed_requests
            .iter()
            .all(|r| r.get("request_id").and_then(Value::as_str) != Some("req:lossy")),
        "{:?}",
        rep.routed_requests
    );
    assert_eq!(world.intents.len(), 1);
}

/// An agency that asks the world for one action at every tick it is asked, and keeps what it was told.
struct ActingAgency {
    outcomes: Vec<(String, Status, Option<ErrorCode>)>,
    shown: Vec<u64>,
}

impl DecisionCollector for ActingAgency {
    fn collect_decisions(
        &mut self,
        _tx_id: &str,
        tick: Tick,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        Ok(vec![Intent {
            operation_id: format!("op:{tick}"),
            issuer_id: "agency:1".into(),
            actor_ref: None,
            action_type: "example:act".into(),
            schema_version: 1,
            effective_tick: Some(tick),
            expected_revisions: BTreeMap::new(),
            execution_epoch: None,
            parameters: Value::map([]),
        }])
    }
    fn commit_decisions(&mut self, _tx_id: &str) -> Result<()> {
        Ok(())
    }
    fn abort_decisions(&mut self, _tx_id: &str) -> Result<()> {
        Ok(())
    }
    fn observe_events(&mut self, events: &[nexus::Shared<Event>]) -> Result<()> {
        self.shown.extend(events.iter().map(|e| e.sequence));
        Ok(())
    }
    fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
        self.outcomes
            .push((receipt.operation_id.clone(), receipt.status, receipt.code));
        Ok(())
    }
}

#[test]
fn a_provider_that_drives_its_own_clock_is_the_composition_s_clock_owner_or_is_refused() {
    // NEXUS 6: "A service descriptor shall declare its ... clock mode". NEXUS 11: "The clock owner shall authorize
    // each target logical tick. Other services shall not advance it independently. Support ... externally driven
    // clocks." NEXUS 7: logical time has one designated clock authority. A provider whose descriptor says it drives
    // its own clock (`ClockMode::OwnClock`) is a second clock unless it is the one the slots name: a composition
    // whose clock is another's refuses it; one whose clock it is registers it as the clock owner, so a tick is
    // authorized in its name and in no other.
    let obs = Observer::unrestricted("coord");
    let mut world = ClockWorld::new("world:1");
    world.clock_mode = nexus::provider::ClockMode::OwnClock;

    let host_clock = Slots {
        clock: "host:clock".into(),
        world: Some("world:1".into()),
        ..Slots::default()
    };
    let err = Composition::new("sess:own", &host_clock, &[&world])
        .err()
        .expect("a second clock is refused");
    assert_eq!(err.code, ErrorCode::NotAuthorised);
    assert!(
        err.message.contains("world:1") && err.message.contains("host:clock"),
        "{}",
        err.message
    );

    let own_clock = Slots {
        clock: "world:1".into(),
        world: Some("world:1".into()),
        ..Slots::default()
    };
    let mut comp = Composition::new("sess:own", &own_clock, &[&world]).unwrap();
    assert_eq!(
        comp.coordinator.clock_owner(),
        Some("world:1"),
        "the provider that drives the clock is its registered owner"
    );
    assert_eq!(
        comp.step_tick(&mut world, None, None, &obs, 1, 100)
            .unwrap_err()
            .code,
        ErrorCode::NotAuthorised,
        "a tick in no one's name is refused"
    );
    assert_eq!(
        comp.step_tick_as("host:clock", &mut world, None, None, &obs, 1, 100)
            .unwrap_err()
            .code,
        ErrorCode::NotAuthorised
    );
    assert_eq!(world.tick, 0, "nothing advanced it");
    let rep = comp
        .step_tick_as("world:1", &mut world, None, None, &obs, 1, 100)
        .unwrap();
    assert_eq!((rep.tick, world.tick), (1, 1));

    // A host-driven provider (the default) leaves the clock to whoever the host registers, as before.
    let mut world = ClockWorld::new("world:1");
    let mut comp = Composition::new("sess:host", &host_clock, &[&world]).unwrap();
    assert_eq!(comp.coordinator.clock_owner(), None);
    comp.step_tick(&mut world, None, None, &obs, 1, 100)
        .unwrap();

    // The registry holds one clock too: a second service that drives its own is refused.
    let mut registry = nexus::Registry::new();
    let own = |id: &str| {
        let mut d = ServiceDescriptor::new(id, "clock_world", "0.1.0");
        d.clock_mode = nexus::provider::ClockMode::OwnClock;
        d
    };
    registry.register(own("clock:a")).unwrap();
    let err = registry.register(own("clock:b")).unwrap_err();
    assert_eq!(err.code, ErrorCode::DuplicateConflict);
    assert!(err.message.contains("clock:a"), "{}", err.message);
    registry
        .register(ServiceDescriptor::new("world:2", "clock_world", "0.1.0"))
        .unwrap();
}

#[test]
fn an_observed_world_is_read_and_never_advanced_or_written() {
    // NEXUS 3: the observation profile has "read-only providers and observers" on an "observed clock", and "shall not
    // issue world-changing requests". A world whose descriptor says its clock is observed (`ClockMode::Observed`) is
    // followed, not driven: the composition never asks it to advance, to take an intent or to cancel one. A tick is
    // the world's own frontier, read at B3; an agency's intent and a narrative's request for it have a defined
    // outcome (rejected, NOT_AUTHORISED); its committed events are delivered as from any world.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("world:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let mut world = ClockWorld::new("world:1");
    world.clock_mode = nexus::provider::ClockMode::Observed;
    let mut comp = Composition::new("sess:obs", &slots, &[&world]).unwrap();
    let mut agency = ActingAgency {
        outcomes: Vec::new(),
        shown: Vec::new(),
    };
    let mut narrative = TrackingNarrative::new();
    narrative.requests = vec![Value::map([
        ("request_id", "req:1".into()),
        ("target_adapter", "world".into()),
        ("action_type", "example:act".into()),
    ])];

    // The observed world moves by itself to tick 2 (two events); the host steps the composition to where it is.
    world.tick = 2;
    world.emit(1, "world:tick", None);
    world.emit(2, "world:tick", None);
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            2,
            100,
        )
        .unwrap();
    assert_eq!(
        (world.advance_calls, world.submit_calls),
        (0, 0),
        "never advanced, never written"
    );
    assert_eq!(
        (rep.tick, rep.world_frontier.as_ref().map(|f| f.tick)),
        (2, Some(2)),
        "the tick is the world's own frontier"
    );
    assert_eq!(
        agency.outcomes,
        vec![(
            "op:2".to_string(),
            Status::Rejected,
            Some(ErrorCode::NotAuthorised)
        )],
        "the agency's intent has a defined outcome"
    );
    assert_eq!(
        agency.shown,
        vec![1, 2],
        "what the world committed is delivered"
    );
    assert_eq!(narrative.ran_ticks, vec![2]);
    let routed = rep
        .routed_requests
        .iter()
        .find(|r| r.get("request_id").and_then(Value::as_str) == Some("req:1"))
        .expect("the request has an entry");
    assert_eq!(
        (
            routed.get("outcome").and_then(Value::as_str),
            routed.get("status").and_then(Value::as_str)
        ),
        (Some("NOT_AUTHORISED"), Some("failed")),
        "{routed:?}"
    );
    assert_eq!(world.events.len(), 2, "the journal is the world's alone");

    // A target the observed world has not reached did not happen: nobody may advance it there.
    let err = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            5,
            100,
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::WorkLimitReached);
    assert_eq!(
        (
            err.details.get("target_tick").and_then(Value::as_int),
            err.details.get("frontier_tick").and_then(Value::as_int)
        ),
        (Some(5), Some(2))
    );
    assert_eq!(
        (world.advance_calls, world.submit_calls, world.tick),
        (0, 0, 2)
    );
}

#[test]
fn a_wake_owed_survives_the_coordinator_checkpoint() {
    // NEXUS 18: "Record component version, content hash, state hash, frontier, cursors, outbox, receipt index, clock,
    // lease epochs, transaction decisions, and phase continuation." A wake the host asked for and the tick has not yet
    // spent is the composition's phase continuation: a composition restored from the checkpoint runs the woken part at
    // the next tick. The intervals are the host's configuration, set again by the host on the restored composition
    // (as the host session does on a load), so the checkpoint holds no second copy of them.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("world:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let mut world = ClockWorld::new("world:1");
    let mut comp = Composition::new("sess:wcp", &slots, &[&world]).unwrap();
    comp.set_schedule(ScheduledPart::Agency, PartSchedule::every(5).unwrap());
    comp.set_schedule(ScheduledPart::Narrative, PartSchedule::every(2).unwrap());
    let (mut agency, mut narrative) = (TrackingAgency::new(), TrackingNarrative::new());
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        1,
        100,
    )
    .unwrap();
    comp.wake(ScheduledPart::Agency, "threat");
    let saved = comp.checkpoint();

    let mut restored = Composition::new("sess:wcp", &slots, &[&world]).unwrap();
    restored.set_schedule(ScheduledPart::Agency, PartSchedule::every(5).unwrap());
    restored.set_schedule(ScheduledPart::Narrative, PartSchedule::every(2).unwrap());
    restored.restore(&saved).unwrap();
    assert_eq!(
        restored.checkpoint(),
        saved,
        "the restored coordinator is the saved one"
    );
    let (mut agency, mut narrative) = (TrackingAgency::new(), TrackingNarrative::new());
    for t in 2..=5 {
        restored
            .step_tick(
                &mut world,
                Some(&mut agency),
                Some(&mut narrative),
                &obs,
                t,
                100,
            )
            .unwrap();
    }
    assert_eq!(
        agency.ran_ticks,
        vec![2, 5],
        "the wake owed runs the agency at tick 2, then its interval of 5"
    );
    assert_eq!(
        narrative.ran_ticks,
        vec![2, 4],
        "the narrative keeps its interval of 2"
    );
}

/// An agency that acts at every run and keeps, for each run, the tick it ran at and the world's frontier it was
/// shown at B2, every event delivered to it with that event's tick, and every receipt it was told.
#[derive(Default)]
struct RecordingAgency {
    runs: Vec<(Tick, Tick)>,
    /// (sequence, the event's tick, the tick of the run it was delivered at).
    shown: Vec<(u64, Tick, Tick)>,
    outcomes: Vec<(String, Status)>,
}

impl DecisionCollector for RecordingAgency {
    fn collect_decisions(
        &mut self,
        _tx_id: &str,
        tick: Tick,
        world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        self.runs
            .push((tick, world.get_frontier(nexus::journal::WORLD)?.tick));
        Ok(vec![Intent {
            operation_id: format!("op:{tick}"),
            issuer_id: "agency:1".into(),
            actor_ref: None,
            action_type: "agency:act".into(),
            schema_version: 1,
            effective_tick: Some(tick),
            expected_revisions: BTreeMap::new(),
            execution_epoch: None,
            parameters: Value::map([("seen", (self.shown.len() as i64).into())]),
        }])
    }
    fn commit_decisions(&mut self, _tx_id: &str) -> Result<()> {
        Ok(())
    }
    fn abort_decisions(&mut self, _tx_id: &str) -> Result<()> {
        Ok(())
    }
    fn observe_events(&mut self, events: &[nexus::Shared<Event>]) -> Result<()> {
        let run = self.runs.last().map_or(0, |(t, _)| *t);
        self.shown
            .extend(events.iter().map(|e| (e.sequence, e.tick, run)));
        Ok(())
    }
    fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
        self.outcomes
            .push((receipt.operation_id.clone(), receipt.status));
        Ok(())
    }
}

/// A narrative that asks the world for one action at each epoch, keeps each request listed until it is told how it
/// ended, and keeps the frontier it read at each epoch and the events it read.
#[derive(Default)]
struct AskingNarrative {
    epochs: Vec<Tick>,
    cursor: u64,
    /// (sequence, the event's tick, the frontier tick of the epoch that read it).
    read: Vec<(u64, Tick, Tick)>,
    open: Vec<Value>,
    told: Vec<(String, String)>,
}

impl NarrativeRunner for AskingNarrative {
    fn run_epoch(
        &mut self,
        world: &dyn Provider,
        observer: &Observer,
        budget: usize,
    ) -> Result<Value> {
        let f = world.get_frontier(nexus::journal::WORLD)?;
        self.epochs.push(f.tick);
        let page = world.read_events(
            nexus::journal::WORLD,
            self.cursor,
            None,
            &nexus::EventFilter::any(),
            observer,
            budget,
        )?;
        self.read
            .extend(page.events.iter().map(|e| (e.sequence, e.tick, f.tick)));
        self.cursor = page.next_cursor;
        self.open.push(Value::map([
            ("request_id", format!("req:{}", f.tick).into()),
            ("target_adapter", "world".into()),
            ("action_type", "narrative:ask".into()),
            (
                "parameters",
                Value::map([("read", (self.read.len() as i64).into())]),
            ),
        ]));
        Ok(Value::map([("tick", f.tick.into())]))
    }
    fn pending_requests(&self) -> Vec<Value> {
        self.open.clone()
    }
    fn submit_narrative_input(
        &mut self,
        op_id: &str,
        input_type: &str,
        payload: Value,
    ) -> Result<Receipt> {
        if input_type != nexus::contract::INPUT_RECORD_TASK_RESULT {
            return Ok(Receipt::new(op_id, Status::Completed));
        }
        let id = payload
            .get("request_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        self.open
            .retain(|r| r.get("request_id").and_then(Value::as_str) != Some(id.as_str()));
        self.told.push((
            id,
            payload
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        ));
        Ok(Receipt::new(op_id, Status::Completed))
    }
}

#[test]
fn different_frame_rates_with_parts_present_give_one_run_and_no_part_reads_beyond_its_frontier() {
    // NX-02.T3: "Different host frame rates and equivalent input schedules produce equivalent authoritative results. The
    // scheduler does not permit a component to read beyond its authorized frontier." NEXUS 11: "The clock owner shall
    // authorize each target logical tick." An agency every 2 ticks and a narrative every 3, both of which change the
    // world, over ten ticks: the host steps by ones (`step_tick`), or by twos or fives (`advance_to`, which stops at
    // every tick a present part needs). Each gives the same world, the same runs, the same deliveries and the same
    // routing. At B2 the agency is shown the world committed at the tick before its own; it is shown no event of a
    // later tick; the narrative's epoch reads the frontier of its own tick.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("world:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let inputs = BTreeMap::from([
        (2, vec!["input:alpha".to_string()]),
        (5, vec!["input:beta".to_string()]),
        (7, vec!["input:gamma".to_string()]),
    ]);
    type Run = (
        String,
        Vec<(Tick, Tick)>,
        Vec<(u64, Tick, Tick)>,
        Vec<(String, Status)>,
        Vec<Tick>,
        Vec<(u64, Tick, Tick)>,
        Vec<(String, String)>,
        Vec<Value>,
        Value,
    );
    let run = |step: Tick| -> Run {
        let mut world = ClockWorld::new("world:1");
        world.scheduled_inputs = inputs.clone();
        let mut comp = Composition::new("sess:rate", &slots, &[&world]).unwrap();
        comp.set_schedule(ScheduledPart::Agency, PartSchedule::every(2).unwrap());
        comp.set_schedule(ScheduledPart::Narrative, PartSchedule::every(3).unwrap());
        let (mut agency, mut narrative) = (RecordingAgency::default(), AskingNarrative::default());
        let mut routed = Vec::new();
        let mut t = 0;
        while t < 10 {
            t += step;
            let reports = if step == 1 {
                vec![comp
                    .step_tick(
                        &mut world,
                        Some(&mut agency),
                        Some(&mut narrative),
                        &obs,
                        t,
                        100,
                    )
                    .unwrap()]
            } else {
                comp.advance_to(
                    None,
                    &mut world,
                    Some(&mut agency),
                    Some(&mut narrative),
                    &obs,
                    t,
                    100,
                )
                .unwrap()
            };
            assert_eq!(
                reports.last().map(|r| r.tick),
                Some(t),
                "advance_to ends at the target the host asked for"
            );
            routed.extend(reports.into_iter().flat_map(|r| r.routed_requests));
        }
        assert_eq!(world.tick, 10);
        let mut coordinator = comp.checkpoint().get("payload").cloned().unwrap();
        // The coordinator's own journal is kept per step, and so differs with the number of steps.
        if let Value::Map(m) = &mut coordinator {
            m.remove("journals");
            m.remove("coordinator");
        }
        (
            world.state_hash(),
            agency.runs,
            agency.shown,
            agency.outcomes,
            narrative.epochs,
            narrative.read,
            narrative.told,
            routed,
            coordinator,
        )
    };
    let ones = run(1);
    assert_eq!(
        ones.1.iter().map(|(t, _)| *t).collect::<Vec<_>>(),
        vec![2, 4, 6, 8, 10],
        "the agency runs every 2"
    );
    assert_eq!(ones.4, vec![3, 6, 9], "the narrative runs every 3");
    assert_eq!(
        ones.6,
        vec![
            ("req:3".to_string(), "completed".to_string()),
            ("req:6".to_string(), "completed".to_string())
        ],
        "each request is answered once, at the narrative's next run (req:9's is at 12)"
    );
    for step in [2, 5] {
        let other = run(step);
        assert_eq!(other.0, ones.0, "the same world, stepped by {step}");
        assert_eq!(
            other.1, ones.1,
            "the agency runs at the same ticks and is shown the same frontier, stepped by {step}"
        );
        assert_eq!(
            other.2, ones.2,
            "the agency is shown the same events, stepped by {step}"
        );
        assert_eq!(
            other.3, ones.3,
            "the agency is told the same receipts, stepped by {step}"
        );
        assert_eq!(
            other.4, ones.4,
            "the narrative runs at the same ticks, stepped by {step}"
        );
        assert_eq!(
            other.5, ones.5,
            "the narrative reads the same events, stepped by {step}"
        );
        assert_eq!(
            other.6, ones.6,
            "the narrative is told the same, stepped by {step}"
        );
        assert_eq!(other.7, ones.7, "the same routing, stepped by {step}");
        assert_eq!(
            other.8, ones.8,
            "the composition holds the same cursor, requests and receipts, stepped by {step}"
        );
    }
    // No read beyond the authorized frontier: at B2 the agency sees the world committed at the tick before its own; at
    // B4 it is shown no event of a later tick than the one it ran at; each epoch reads no event beyond its own frontier.
    for (ran, seen) in &ones.1 {
        assert_eq!(
            *seen,
            ran - 1,
            "the agency running at {ran} is shown the frontier of {}",
            ran - 1
        );
    }
    assert!(
        !ones.2.is_empty() && ones.2.iter().all(|(_, tick, run)| tick <= run),
        "{:?}",
        ones.2
    );
    assert!(
        !ones.5.is_empty() && ones.5.iter().all(|(_, tick, epoch)| tick <= epoch),
        "{:?}",
        ones.5
    );
    // Every committed event reached each part once, in order.
    let all: Vec<u64> = (1..=ones.2.last().unwrap().0).collect();
    assert_eq!(
        ones.2.iter().map(|e| e.0).collect::<Vec<_>>(),
        all,
        "the agency missed no event and saw none twice"
    );
}

#[test]
fn a_receipt_and_a_request_result_owed_to_a_part_not_due_reach_it_at_its_next_run_once() {
    // NX-02.T1: "Three components with different configured intervals advance in one session without missing a
    // committed event or required boundary." NEXUS 9 and 12.3: the agency is owed the final receipt of an intent the
    // world queued, the narrative the result of a request the world committed, and neither may be lost or repeated. A
    // world that commits an intent at the tick after its effective tick, an agency every 3 and a narrative every 2: the
    // agency's intent of tick 3 is queued, committed at tick 4, and its final receipt reaches the agency at tick 6, its
    // next run, once; the narrative's request of tick 2 (for tick 3) is committed at tick 4 and its result reaches it at
    // tick 4, once; every event reaches each part.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("world:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let mut world = ClockWorld::new("world:1");
    world.queue = true;
    let mut comp = Composition::new("sess:owed", &slots, &[&world]).unwrap();
    comp.set_schedule(ScheduledPart::Agency, PartSchedule::every(3).unwrap());
    comp.set_schedule(ScheduledPart::Narrative, PartSchedule::every(2).unwrap());
    let (mut agency, mut narrative) = (RecordingAgency::default(), AskingNarrative::default());
    let mut finals = Vec::new();
    for t in 1..=6 {
        let rep = comp
            .step_tick(
                &mut world,
                Some(&mut agency),
                Some(&mut narrative),
                &obs,
                t,
                100,
            )
            .unwrap();
        finals.extend(
            rep.final_receipts
                .iter()
                .map(|r| (t, r.operation_id.clone(), r.status)),
        );
    }
    assert_eq!(
        agency.runs.iter().map(|(t, _)| *t).collect::<Vec<_>>(),
        vec![3, 6]
    );
    assert_eq!(
        agency.outcomes,
        vec![("op:3".to_string(), Status::Queued), ("op:6".to_string(), Status::Queued), ("op:3".to_string(), Status::Completed)],
        "progress at 3; at 6 the new intent's receipt (B3), then the final receipt owed since 4, once (B4)"
    );
    assert_eq!(
        finals,
        vec![(6, "op:3".to_string(), Status::Completed)],
        "delivered at the agency's next run, not before"
    );
    assert_eq!(narrative.epochs, vec![2, 4, 6]);
    assert_eq!(
        narrative.told,
        vec![
            ("req:2".to_string(), "completed".to_string()),
            ("req:4".to_string(), "completed".to_string())
        ],
        "each result once, at the next run"
    );
    assert_eq!(
        world
            .intents
            .iter()
            .filter(|i| i.operation_id.ends_with("req:2"))
            .count(),
        1,
        "req:2 was sent to the world once"
    );
    let committed = world.events.len() as u64;
    let shown: Vec<u64> = agency.shown.iter().map(|e| e.0).collect();
    assert_eq!(
        shown,
        (1..=committed).collect::<Vec<_>>(),
        "the agency missed no committed event"
    );
    let read: Vec<u64> = narrative.read.iter().map(|e| e.0).collect();
    assert_eq!(
        read,
        (1..=committed).collect::<Vec<_>>(),
        "the narrative missed no committed event"
    );
}

#[test]
fn advance_to_steps_the_world_one_of_its_ticks_at_a_time_and_equals_stepping_by_ones() {
    // NX-02 correction: "Apply sparse advancement only when equivalence is established." It is not established for a
    // world in general (a world rule that fires each tick, a command due inside the span), so `advance_to` takes one
    // step per world tick, each one a whole tick through the barriers, whatever parts are present: the same run as
    // `step_tick` called once per tick, and one meaning for `advance_to` wherever a host calls it (rule 2).
    let obs = Observer::unrestricted("coord");
    for (unit, slots) in [
        (
            None,
            Slots {
                clock: "host:clock".into(),
                world: Some("world:1".into()),
                ..Slots::default()
            },
        ),
        (
            Some(2),
            Slots {
                clock: "host:clock".into(),
                world: Some("world:1".into()),
                ..Slots::default()
            },
        ),
        (
            None,
            Slots {
                clock: "host:clock".into(),
                world: Some("world:1".into()),
                agency: Some("agency:1".into()),
                ..Slots::default()
            },
        ),
    ] {
        let with_agency = slots.agency.is_some();
        let step = unit.unwrap_or(1) as Tick;
        let inputs = BTreeMap::from([
            (2, vec!["input:alpha".to_string()]),
            (6, vec!["input:beta".to_string()]),
        ]);
        let new_world = || {
            let mut w = ClockWorld::new("world:1");
            w.tick_unit = unit;
            w.scheduled_inputs = inputs.clone();
            w
        };
        // Stepped by the host one world tick at a time.
        let mut by_ones = new_world();
        let mut comp1 = Composition::new("sess:sparse", &slots, &[&by_ones]).unwrap();
        let mut agency1 = RecordingAgency::default();
        comp1.set_schedule(ScheduledPart::Agency, PartSchedule::every(5).unwrap());
        let mut reports1 = Vec::new();
        let mut t = 0;
        while t < 10 {
            t += step;
            let ag: Option<&mut dyn DecisionCollector> = if with_agency {
                Some(&mut agency1)
            } else {
                None
            };
            reports1.push(
                comp1
                    .step_tick(&mut by_ones, ag, None, &obs, t, 100)
                    .unwrap(),
            );
        }
        // One call to advance_to for the whole span.
        let mut sparse = new_world();
        let mut comp2 = Composition::new("sess:sparse", &slots, &[&sparse]).unwrap();
        let mut agency2 = RecordingAgency::default();
        comp2.set_schedule(ScheduledPart::Agency, PartSchedule::every(5).unwrap());
        let ag: Option<&mut dyn DecisionCollector> = if with_agency {
            Some(&mut agency2)
        } else {
            None
        };
        let reports2 = comp2
            .advance_to(None, &mut sparse, ag, None, &obs, 10, 100)
            .unwrap();

        let world_ticks = (10 / step) as usize;
        assert_eq!(
            sparse.advance_calls, world_ticks,
            "one world advance per world tick (unit {unit:?}, agency {with_agency})"
        );
        assert_eq!(
            reports2.iter().map(|r| r.tick).collect::<Vec<_>>(),
            (1..=world_ticks as Tick)
                .map(|i| i * step)
                .collect::<Vec<_>>(),
            "a report for every world tick"
        );
        assert_eq!(
            reports2, reports1,
            "the same reports as stepping one tick at a time"
        );
        assert_eq!(sparse.state_hash(), by_ones.state_hash(), "the same world");
        assert_eq!(sparse.events, by_ones.events, "the same journal");
        assert_eq!(
            agency2.runs, agency1.runs,
            "the agency runs at the same ticks"
        );
        assert_eq!(
            agency2.shown, agency1.shown,
            "the agency is shown the same events"
        );
        let strip = |c: &Composition| {
            let mut p = c.checkpoint().get("payload").cloned().unwrap();
            if let Value::Map(m) = &mut p {
                m.remove("journals");
            }
            p
        };
        assert_eq!(
            strip(&comp2),
            strip(&comp1),
            "the composition stands where stepping by ones leaves it"
        );
    }
}

/// The wakes the coordinator's checkpoint holds, by part name.
fn wakes_owed(comp: &Composition) -> BTreeMap<nexus::Text, Value> {
    comp.checkpoint()
        .get("payload")
        .and_then(|p| p.get("wakes"))
        .and_then(Value::as_map)
        .cloned()
        .unwrap_or_default()
}

/// The parts the coordinator's journal says were woken, each with the tick it says.
fn woken_in_journal(comp: &Composition) -> Vec<(String, Tick)> {
    Provider::read_events(
        comp,
        nexus::journal::COORDINATOR,
        0,
        None,
        &nexus::EventFilter::any(),
        &Observer::unrestricted("inspector"),
        10_000,
    )
    .unwrap()
    .events
    .iter()
    .filter(|e| e.event_type == nexus::coordinator::event::PART_WOKEN)
    .map(|e| {
        (
            e.payload
                .get("part")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            e.tick,
        )
    })
    .collect()
}

#[test]
fn a_wake_waits_for_a_tick_its_part_takes_part_in_and_is_spent_there() {
    // NX-02.T2: "A change that requires an earlier evaluation wakes the affected component according to the policy."
    // `Composition::wake` asks an early evaluation of the part. A tick the host steps without that part (it holds the
    // part out: not passed to `step_tick`) evaluates nothing of it, so the wake is not spent there: it stays owed, in
    // the coordinator's checkpoint, the journal says no part was woken, and the wake is spent at the first tick the
    // part takes part in, which runs it before its interval.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("world:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let mut world = ClockWorld::new("world:1");
    let mut comp = Composition::new("sess:wait", &slots, &[&world]).unwrap();
    comp.set_schedule(ScheduledPart::Agency, PartSchedule::every(10).unwrap());
    comp.set_schedule(ScheduledPart::Narrative, PartSchedule::every(10).unwrap());
    let (mut agency, mut narrative) = (TrackingAgency::new(), TrackingNarrative::new());
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        1,
        100,
    )
    .unwrap();
    assert!(
        agency.ran_ticks.is_empty() && narrative.ran_ticks.is_empty(),
        "neither part is due before tick 10"
    );

    comp.wake(ScheduledPart::Agency, "host:look");
    comp.wake(ScheduledPart::Narrative, "host:story");
    // Tick 2: the host holds both parts out.
    comp.step_tick(&mut world, None, None, &obs, 2, 100)
        .unwrap();
    let owed = wakes_owed(&comp);
    assert_eq!(
        owed.get("agency"),
        Some(&Value::List(vec!["host:look".into()])),
        "the agency's wake is still owed: {owed:?}"
    );
    assert_eq!(
        owed.get("narrative"),
        Some(&Value::List(vec!["host:story".into()])),
        "the narrative's wake is still owed: {owed:?}"
    );
    assert!(
        woken_in_journal(&comp).is_empty(),
        "no part was woken, and the journal says none was: {:?}",
        woken_in_journal(&comp)
    );

    // Tick 3: the narrative takes part, the agency is still held out: only the narrative's wake is spent.
    comp.step_tick(&mut world, None, Some(&mut narrative), &obs, 3, 100)
        .unwrap();
    assert_eq!(
        narrative.ran_ticks,
        vec![3],
        "the woken narrative runs at the first tick it takes part in"
    );
    assert_eq!(
        wakes_owed(&comp).keys().cloned().collect::<Vec<_>>(),
        vec!["agency".to_string()],
        "the narrative's wake is spent, the agency's still owed"
    );
    assert_eq!(woken_in_journal(&comp), vec![("narrative".to_string(), 3)]);

    // The wake still owed survives the coordinator's checkpoint.
    let saved = comp.checkpoint();
    let mut comp = Composition::new("sess:wait", &slots, &[&world]).unwrap();
    comp.set_schedule(ScheduledPart::Agency, PartSchedule::every(10).unwrap());
    comp.set_schedule(ScheduledPart::Narrative, PartSchedule::every(10).unwrap());
    comp.restore(&saved).unwrap();

    // Tick 4: the agency takes part and runs, woken; tick 5: its interval governs again.
    for t in 4..=5 {
        comp.step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            t,
            100,
        )
        .unwrap();
    }
    assert_eq!(
        agency.ran_ticks,
        vec![4],
        "the agency runs at tick 4, the first tick it takes part in, and not at 5"
    );
    assert_eq!(
        narrative.ran_ticks,
        vec![3],
        "the narrative's wake was spent once"
    );
    assert!(wakes_owed(&comp).is_empty(), "nothing is owed");
    assert_eq!(
        woken_in_journal(&comp),
        vec![("narrative".to_string(), 3), ("agency".to_string(), 4)],
        "each wake journaled once, at the tick it took effect"
    );
}

/// A narrative whose epoch fails at the ticks in `fail_at` (a provider failure at B5), and which records the ticks its
/// epoch ran at.
struct FailingEpochNarrative {
    fail_at: BTreeSet<Tick>,
    epochs: Vec<Tick>,
}

impl NarrativeRunner for FailingEpochNarrative {
    fn run_epoch(
        &mut self,
        world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Value> {
        let tick = world.get_frontier(nexus::journal::WORLD)?.tick;
        if self.fail_at.contains(&tick) {
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                format!("the narrative is unavailable at tick {tick}"),
            ));
        }
        self.epochs.push(tick);
        Ok(Value::map([("tick", tick.into())]))
    }
    fn pending_requests(&self) -> Vec<Value> {
        Vec::new()
    }
    fn submit_narrative_input(
        &mut self,
        op_id: &str,
        _input_type: &str,
        _payload: Value,
    ) -> Result<Receipt> {
        Ok(Receipt::new(op_id, Status::Completed))
    }
}

/// An agency that decides at every tick it runs and whose commit fails at the ticks in `fail_commit_at`.
struct CommitFailingAgency {
    fail_commit_at: BTreeSet<Tick>,
    ran_ticks: Vec<Tick>,
    deciding: Option<Tick>,
}

impl DecisionCollector for CommitFailingAgency {
    fn collect_decisions(
        &mut self,
        _tx_id: &str,
        tick: Tick,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        self.ran_ticks.push(tick);
        self.deciding = Some(tick);
        Ok(Vec::new())
    }
    fn commit_decisions(&mut self, _tx_id: &str) -> Result<()> {
        match self.deciding.take() {
            Some(t) if self.fail_commit_at.remove(&t) => Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                format!("the agency's commit fails at tick {t}"),
            )),
            _ => Ok(()),
        }
    }
    fn abort_decisions(&mut self, _tx_id: &str) -> Result<()> {
        self.deciding = None;
        Ok(())
    }
    fn observe_events(&mut self, _events: &[nexus::Shared<Event>]) -> Result<()> {
        Ok(())
    }
    fn apply_outcome(&mut self, _receipt: &Receipt) -> Result<()> {
        Ok(())
    }
}

#[test]
fn a_wake_is_spent_only_by_the_evaluation_it_asked_for_and_one_that_fails_leaves_it_owed() {
    // NX-02.T2: "A change that requires an earlier evaluation wakes the affected component according to the policy";
    // GEN-05; NEXUS 18 (the phase continuation). The wake asks for an evaluation of its part: the narrative's is its epoch
    // at B5, the agency's its decisions at B2. A tick that commits the world but whose narrative epoch fails, or that
    // fails before the narrative's B5 is reached, has not evaluated the narrative: its wake stays owed (in the
    // coordinator's checkpoint, with no `part_woken` journaled) and is spent, once, at the first tick its epoch
    // succeeds.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("world:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let mut world = ClockWorld::new("world:1");
    let mut comp = Composition::new("sess:b5", &slots, &[&world]).unwrap();
    comp.set_schedule(ScheduledPart::Narrative, PartSchedule::every(10).unwrap());
    let mut narrative = FailingEpochNarrative {
        fail_at: BTreeSet::from([2]),
        epochs: Vec::new(),
    };
    comp.step_tick(&mut world, None, Some(&mut narrative), &obs, 1, 100)
        .unwrap();
    assert!(
        narrative.epochs.is_empty(),
        "the narrative is not due before tick 10"
    );

    // Tick 2: the narrative is woken and passed; the world commits tick 2, and the narrative's epoch fails at B5.
    comp.wake(ScheduledPart::Narrative, "host:look");
    let e = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 2, 100)
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::ProviderUnavailable);
    assert_eq!(
        world.get_frontier(nexus::journal::WORLD).unwrap().tick,
        2,
        "the world committed tick 2"
    );
    assert_eq!(
        wakes_owed(&comp).get("narrative"),
        Some(&Value::List(vec!["host:look".into()])),
        "the wake is still owed: {:?}",
        wakes_owed(&comp)
    );
    assert!(
        woken_in_journal(&comp).is_empty(),
        "the journal does not say the narrative was woken: {:?}",
        woken_in_journal(&comp)
    );

    // It is still owed across the coordinator's checkpoint.
    let saved = comp.checkpoint();
    let mut comp = Composition::new("sess:b5", &slots, &[&world]).unwrap();
    comp.set_schedule(ScheduledPart::Narrative, PartSchedule::every(10).unwrap());
    comp.restore(&saved).unwrap();

    // Tick 3: the epoch succeeds, the wake is spent there, once; tick 4: the interval governs again.
    for t in 3..=4 {
        comp.step_tick(&mut world, None, Some(&mut narrative), &obs, t, 100)
            .unwrap();
    }
    assert_eq!(
        narrative.epochs,
        vec![3],
        "the woken narrative is evaluated at tick 3 and not at 4"
    );
    assert!(wakes_owed(&comp).is_empty(), "nothing is owed");
    assert_eq!(
        woken_in_journal(&comp),
        vec![("narrative".to_string(), 3)],
        "journaled once, at the tick its evaluation happened"
    );

    // A tick that fails after the world committed and before the narrative's B5 (the agency's commit fails at B3): the
    // agency was evaluated at B2, so its wake is spent; the narrative was not, so its wake stays owed until tick 6.
    let mut agency = CommitFailingAgency {
        fail_commit_at: BTreeSet::from([5]),
        ran_ticks: Vec::new(),
        deciding: None,
    };
    comp.set_schedule(ScheduledPart::Agency, PartSchedule::every(10).unwrap());
    comp.wake(ScheduledPart::Agency, "host:agency");
    comp.wake(ScheduledPart::Narrative, "host:again");
    let e = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            5,
            100,
        )
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::ProviderUnavailable);
    assert_eq!(agency.ran_ticks, vec![5], "the agency was evaluated at B2");
    assert_eq!(
        narrative.epochs,
        vec![3],
        "the narrative was not evaluated at tick 5"
    );
    let owed = wakes_owed(&comp);
    assert_eq!(
        owed.keys().cloned().collect::<Vec<_>>(),
        vec!["narrative".to_string()],
        "only the narrative's wake is owed: {owed:?}"
    );
    assert_eq!(
        woken_in_journal(&comp),
        vec![("narrative".to_string(), 3), ("agency".to_string(), 5)]
    );
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        6,
        100,
    )
    .unwrap();
    assert_eq!(
        narrative.epochs,
        vec![3, 6],
        "the narrative's wake is spent at tick 6, its first evaluation since"
    );
    assert_eq!(
        agency.ran_ticks,
        vec![5],
        "the agency's wake was spent at tick 5, once"
    );
    assert!(wakes_owed(&comp).is_empty());
    assert_eq!(
        woken_in_journal(&comp),
        vec![
            ("narrative".to_string(), 3),
            ("agency".to_string(), 5),
            ("narrative".to_string(), 6)
        ]
    );
}
