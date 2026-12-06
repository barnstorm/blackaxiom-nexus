//! Recording and replay tests (NEXUS §19, I-18, NX-03).

use nexus::ownership::family;
use nexus::provider::ProjectionPage;
use nexus::record::{DivergenceReport, RecordedCollector, Recording, ReplayCollector};
use nexus::{
    cap, Advance, Checkpoint, Composition, DecisionCollector, ErrorCode, Event, Frontier, Intent,
    InterventionDecision, NarrativeRequest, NarrativeRunner, NexusError, Observer, Provider,
    Receipt, Result, Revision, ServiceDescriptor, Slots, Status, Tick, Value,
};
use std::collections::{BTreeMap, BTreeSet};

/// Minimal deterministic external world that supports cloning into an isolated branch and `Checkpoint`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct BranchableWorld {
    id: String,
    tick: Tick,
    rev: u64,
    events: Vec<Event>,
    receipts: BTreeMap<String, Receipt>,
    /// Optional simulated divergence: on this tick, inject an extra event or alter payload.
    diverge_on_tick: Option<Tick>,
}

impl BranchableWorld {
    fn new(id: &str) -> Self {
        BranchableWorld {
            id: id.into(),
            tick: 0,
            rev: 0,
            events: Vec::new(),
            receipts: BTreeMap::new(),
            diverge_on_tick: None,
        }
    }

    /// Creates an isolated branch copy (NEXUS §19: `branch.clone`).
    fn branch(&self) -> Self {
        self.clone()
    }

    fn frontier(&self) -> Frontier {
        Frontier {
            revision: Revision(format!("r{}", self.rev)),
            cursor: self.events.len() as u64,
            tick: self.tick,
        }
    }
}

impl Provider for BranchableWorld {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new(&self.id, "branchable_world", "0.1.0");
        d.authority_scopes = vec![family::ENTITIES.into(), family::FACTS.into(), family::HISTORY.into()];
        d.capabilities = BTreeSet::from([
            cap::STATE_QUERY.into(),
            cap::HISTORY_READ.into(),
            cap::ACTION_SUBMIT.into(),
            cap::ACTION_STATUS.into(),
            cap::BRANCH_CLONE.into(),
            cap::CHECKPOINT_EXPORT.into(),
        ]);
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
    ) -> Result<nexus::provider::EventPage> {
        let events: Vec<Event> = self
            .events
            .iter()
            .filter(|e| e.sequence > cursor && filter.matches(e) && nexus::provider::event_readable(e, observer))
            .take(limit)
            .cloned()
            .collect();
        let next_cursor = events.last().map(|e| e.sequence).unwrap_or(cursor);
        Ok(nexus::provider::EventPage { frontier: self.frontier(), events, next_cursor })
    }

    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        self.rev += 1;
        let seq = (self.events.len() + 1) as u64;
        let ev = Event {
            event_id: format!("{}:ev:{seq}", self.id),
            source: self.id.clone(),
            sequence: seq,
            tick: self.tick,
            event_type: intent.action_type.clone(),
            actor_id: intent.actor_ref.clone(),
            subject_ids: Vec::new(),
            payload: intent.parameters.clone(),
            cause_event_ids: Vec::new(),
            correlation_id: Some(intent.operation_id.clone()),
            visibility: nexus::provider::PUBLIC_POLICY.into(),
            schema_version: 1,
        };
        self.events.push(ev);
        let mut r = Receipt::new(&intent.operation_id, Status::Completed);
        r.authority_revision = Some(format!("r{}", self.rev));
        r.event_refs = vec![format!("{}:ev:{seq}", self.id)];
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

impl Advance for BranchableWorld {
    fn advance_to(&mut self, target: Tick, _budget: usize) -> Result<Frontier> {
        self.tick = target;
        self.rev += 1;
        if self.diverge_on_tick == Some(target) {
            let seq = (self.events.len() + 1) as u64;
            self.events.push(Event {
                event_id: format!("{}:ev:diverge:{seq}", self.id),
                source: self.id.clone(),
                sequence: seq,
                tick: self.tick,
                event_type: "example:unexpected".into(),
                actor_id: None,
                subject_ids: Vec::new(),
                payload: Value::map([("mutated", true.into())]),
                cause_event_ids: Vec::new(),
                correlation_id: None,
                visibility: nexus::provider::PUBLIC_POLICY.into(),
                schema_version: 1,
            });
        }
        Ok(self.frontier())
    }
}

impl Checkpoint for BranchableWorld {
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

/// Host-driven agency with simulated host results (nondeterministic choices recorded by `RecordedCollector`).
struct HostAgency {
    host_choices: BTreeMap<Tick, String>,
    accept_narrative: bool,
}

impl DecisionCollector for HostAgency {
    fn collect_decisions(&mut self, _tx_id: &str, tick: Tick, _world: &dyn Provider, _observer: &Observer, _budget: usize) -> Result<Vec<Intent>> {
        let action = self.host_choices.get(&tick).cloned().unwrap_or_else(|| format!("example:move:{tick}"));
        Ok(vec![Intent {
            operation_id: format!("op:{tick}:0"),
            issuer_id: "agency:1".into(),
            actor_ref: Some("actor:1".into()),
            action_type: action,
            schema_version: 1,
            effective_tick: Some(tick),
            expected_revisions: BTreeMap::new(),
            execution_epoch: None,
            parameters: Value::map([("step", tick.into())]),
        }])
    }

    fn commit_decisions(&mut self, _tx_id: &str) -> Result<()> {
        Ok(())
    }

    fn abort_decisions(&mut self, _tx_id: &str) -> Result<()> {
        Ok(())
    }

    fn observe_events(&mut self, _events: &[Event]) -> Result<()> {
        Ok(())
    }

    fn apply_outcome(&mut self, _receipt: &Receipt) -> Result<()> {
        Ok(())
    }

    fn narrative_request(&mut self, _req: &NarrativeRequest) -> Result<InterventionDecision> {
        if self.accept_narrative {
            Ok(InterventionDecision::Accept)
        } else {
            Ok(InterventionDecision::Refuse { reason: "HOST_DECLINED".into() })
        }
    }
}

/// Simple deterministic narrative runner for replay tests.
struct SimpleNarrative {
    inputs: Vec<(String, String, Value)>,
}

impl NarrativeRunner for SimpleNarrative {
    fn run_epoch(&mut self, world: &dyn Provider, _observer: &Observer, _budget: usize) -> Result<Value> {
        let tick = world.get_frontier(nexus::journal::WORLD)?.tick;
        Ok(Value::map([("epoch_tick", tick.into())]))
    }

    fn pending_requests(&self) -> Vec<Value> {
        vec![Value::map([
            ("request_id", "req:story:1".into()),
            ("target_adapter", "world".into()),
            ("graph_id", "graph:1".into()),
            ("actor_id", "actor:1".into()),
            ("action_type", "example:react".into()),
            ("parameters", Value::map([("tone", "calm".into())])),
        ])]
    }

    fn submit_narrative_input(&mut self, op_id: &str, input_type: &str, payload: Value) -> Result<Receipt> {
        self.inputs.push((op_id.into(), input_type.into(), payload));
        Ok(Receipt::new(op_id, Status::Completed))
    }
}

#[test]
fn i18_a_recorded_composition_replays_to_the_same_hashes_with_simulated_host_results() {
    // NEXUS §19, I-18, NX-03: record accepted inputs, host decisions, receipts, events, narrative requests and
    // inputs; serialize Recording to Value and back; replay against a fresh world with ReplayCollector and verify
    // every tick matches its recorded component state hashes.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("world:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");

    let mut world = BranchableWorld::new("world:1");
    let mut comp = Composition::new("sess:rec", &slots, &[&world]).unwrap();
    let agency = HostAgency {
        host_choices: BTreeMap::from([(1, "example:host_choice_a".into()), (2, "example:host_choice_b".into())]),
        accept_narrative: true,
    };
    let mut recorded_agency = RecordedCollector::new(agency);
    let mut narrative = SimpleNarrative { inputs: Vec::new() };
    let mut recording = Recording::new("sess:rec");

    for tick in 1..=3 {
        comp.step_tick_recorded(&mut world, Some(&mut recorded_agency), Some(&mut narrative), &obs, tick, 100, &mut recording).unwrap();
    }
    recording.decisions = recorded_agency.into_decisions();

    // Round-trip Recording through Value (NEXUS §19: canonical data).
    let val = recording.to_value();
    let restored = Recording::from_value(&val).unwrap();
    assert_eq!(recording, restored);
    assert_eq!(restored.ticks.len(), 3);
    assert!(!restored.decisions.is_empty());

    // Replay into a fresh world using ReplayCollector (no HostAgency needed — simulated host results come from recording).
    let mut replay_world = BranchableWorld::new("world:1");
    let mut replay_narrative = SimpleNarrative { inputs: Vec::new() };
    let reports = Composition::replay(&restored, &slots, &mut replay_world, Some(&mut replay_narrative))
        .unwrap()
        .expect("replay must match all recorded component hashes");
    assert_eq!(reports.len(), 3);
    assert_eq!(replay_world.state_hash(), world.state_hash());
    assert_eq!(replay_narrative.inputs, narrative.inputs);
}

#[test]
fn i18_the_first_divergence_of_a_replay_is_reported() {
    // NEXUS §19, I-18: when a replay diverges at tick 2, Composition::replay stops and returns a DivergenceReport
    // naming the tick, component, expected hash, actual hash, and first differing event or receipt.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("world:1".into()),
        agency: Some("agency:1".into()),
        narrative: None,
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");

    let mut world = BranchableWorld::new("world:1");
    let mut comp = Composition::new("sess:div", &slots, &[&world]).unwrap();
    let mut recorded_agency = RecordedCollector::new(HostAgency { host_choices: BTreeMap::new(), accept_narrative: false });
    let mut recording = Recording::new("sess:div");

    for tick in 1..=3 {
        comp.step_tick_recorded(&mut world, Some(&mut recorded_agency), None, &obs, tick, 100, &mut recording).unwrap();
    }
    recording.decisions = recorded_agency.into_decisions();

    // Inject a divergence at tick 2 in the replay world.
    let mut replay_world = BranchableWorld::new("world:1");
    replay_world.diverge_on_tick = Some(2);
    let divergence: DivergenceReport = Composition::replay(&recording, &slots, &mut replay_world, None)
        .unwrap()
        .expect_err("replay must report the first divergence");
    assert_eq!(divergence.tick, 2);
    assert_eq!(divergence.component, "world");
    assert_ne!(divergence.expected, divergence.actual);
    assert_eq!(divergence.first_differing_event.as_deref(), Some("world:1:ev:diverge:3"));

    // Also verify ReplayCollector reports a mismatch when asked a different request hash.
    let mut bad_collector = ReplayCollector::from_recording(&recording);
    let err = bad_collector.collect_decisions("tx:bad", 99, &replay_world, &obs, 100).unwrap_err();
    assert_eq!(err.code, ErrorCode::PreconditionFailed);
}

#[test]
fn i18_a_replay_into_a_branch_leaves_the_source_unchanged() {
    // NEXUS §19, I-18, I-19: replaying a recording into a cloned branch of a world advances the branch to the
    // recorded hashes and leaves the source world completely unchanged.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("world:1".into()),
        agency: Some("agency:1".into()),
        narrative: None,
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");

    let source_world = BranchableWorld::new("world:1");
    let source_hash_before = source_world.state_hash();

    // Record a run on a branch.
    let mut run_branch = source_world.branch();
    let mut comp = Composition::new("sess:br", &slots, &[&run_branch]).unwrap();
    let mut recorded_agency = RecordedCollector::new(HostAgency { host_choices: BTreeMap::new(), accept_narrative: false });
    let mut recording = Recording::new("sess:br");
    for tick in 1..=2 {
        comp.step_tick_recorded(&mut run_branch, Some(&mut recorded_agency), None, &obs, tick, 100, &mut recording).unwrap();
    }
    recording.decisions = recorded_agency.into_decisions();

    // Replay into a second isolated branch cloned from source_world.
    let mut replay_branch = source_world.branch();
    let reports = Composition::replay(&recording, &slots, &mut replay_branch, None)
        .unwrap()
        .expect("branch replay must match recorded hashes");
    assert_eq!(reports.len(), 2);
    assert_eq!(replay_branch.state_hash(), run_branch.state_hash());

    // Source world is untouched.
    assert_eq!(source_world.state_hash(), source_hash_before);
    assert_eq!(source_world.tick, 0);
    assert!(source_world.events.is_empty());
}
