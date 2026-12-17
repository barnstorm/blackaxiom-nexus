//! Recording and replay tests (NEXUS §19, I-18, I-19, NX-03).

use nexus::compose::Presentation;
use nexus::ownership::family;
use nexus::provider::ProjectionPage;
use nexus::record::{
    Divergence, RecordedAnswer, ReplayCollector, RunEntry, RunRecord, StepOutcome,
};
use nexus::{
    cap, ActivityHandoff, Advance, Checkpoint, Composition, DecisionCollector, ErrorCode, Event,
    Frontier, HandoffRequest, Intent, InterventionDecision, NarrativeRequest, NarrativeRunner,
    NexusError, Observer, PartSchedule, Provider, Receipt, Result, Revision, ScheduledPart,
    ServiceDescriptor, Slots, Status, Tick, TickReport, Value,
};
use std::collections::{BTreeMap, BTreeSet};

/// A deterministic external world that can be cloned into an isolated branch (`branch.clone`) and hashed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct BranchableWorld {
    id: String,
    version: String,
    tick: Tick,
    rev: u64,
    events: Vec<Event>,
    receipts: BTreeMap<String, Receipt>,
    /// The ticks whose first advance fails, and those that already have: part of the world's state, so a branch
    /// fails where the original did.
    fail_once_at: BTreeSet<Tick>,
    failed: BTreeSet<Tick>,
    /// A simulated divergence: on this tick the world commits an event the original did not.
    diverge_on_tick: Option<Tick>,
}

impl BranchableWorld {
    fn new(id: &str) -> Self {
        BranchableWorld {
            id: id.into(),
            version: "0.1.0".into(),
            tick: 0,
            rev: 0,
            events: Vec::new(),
            receipts: BTreeMap::new(),
            fail_once_at: BTreeSet::new(),
            failed: BTreeSet::new(),
            diverge_on_tick: None,
        }
    }

    /// An isolated copy (NEXUS §19: `branch.clone`).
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

    fn commit(
        &mut self,
        event_type: &str,
        actor: Option<String>,
        payload: Value,
        correlation: Option<String>,
    ) -> String {
        let seq = (self.events.len() + 1) as u64;
        let event_id = format!("{}:ev:{seq}", self.id);
        self.events.push(Event {
            event_id: event_id.clone(),
            source: self.id.clone(),
            sequence: seq,
            tick: self.tick,
            event_type: event_type.into(),
            actor_id: actor,
            subject_ids: Vec::new(),
            payload,
            cause_event_ids: Vec::new(),
            correlation_id: correlation,
            visibility: nexus::provider::PUBLIC_POLICY.into(),
            schema_version: 1,
        });
        event_id
    }
}

impl Provider for BranchableWorld {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new(&self.id, "branchable_world", &self.version);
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
            cap::BRANCH_CLONE.into(),
            cap::CHECKPOINT_EXPORT.into(),
        ]);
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
    ) -> Result<nexus::provider::EventPage> {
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
        Ok(nexus::provider::EventPage {
            frontier: self.frontier(),
            events: events.into_iter().map(Into::into).collect(),
            next_cursor,
        })
    }

    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        if let Some(r) = self.receipts.get(&intent.operation_id) {
            return Ok(r.clone());
        }
        self.rev += 1;
        let event_id = self.commit(
            &intent.action_type,
            intent.actor_ref.clone(),
            intent.parameters.clone(),
            Some(intent.operation_id.clone()),
        );
        let mut r = Receipt::new(&intent.operation_id, Status::Completed);
        r.authority_revision = Some(format!("r{}", self.rev));
        r.event_refs = vec![event_id];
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

impl Advance for BranchableWorld {
    fn advance_to(&mut self, target: Tick, _budget: usize) -> Result<Frontier> {
        if self.fail_once_at.contains(&target) && self.failed.insert(target) {
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                format!("the world could not commit tick {target}"),
            ));
        }
        self.tick = target;
        self.rev += 1;
        if self.diverge_on_tick == Some(target) {
            self.commit(
                "example:unexpected",
                None,
                Value::map([("mutated", true.into())]),
                None,
            );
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
            (
                "events",
                Value::List(self.events.iter().map(Event::to_value).collect()),
            ),
            (
                "failed",
                Value::List(self.failed.iter().map(|t| (*t).into()).collect()),
            ),
        ]))
    }

    fn restore_checkpoint(&mut self, _checkpoint: &Value) -> Result<()> {
        Ok(())
    }
}

/// An agency whose decisions are the host's (a player, a game's own code): nothing derives them from the world, so
/// a replay can only have them from the record. Every call it receives is counted.
struct HostAgency {
    host_choices: BTreeMap<Tick, String>,
    /// The narrative requests the host declines.
    declined: BTreeSet<String>,
    calls: usize,
    observed: Vec<String>,
    outcomes: Vec<String>,
    /// Declare a scoped observer (`DecisionCollector::observer`) reading for these individuals, one more policy for
    /// every call taken so far: an agency whose scope grows as it runs.
    declares_for: Option<Vec<String>>,
}

impl HostAgency {
    fn new(choices: &[(Tick, &str)], declined: &[&str]) -> Self {
        HostAgency {
            host_choices: choices.iter().map(|(t, c)| (*t, c.to_string())).collect(),
            declined: declined.iter().map(|d| d.to_string()).collect(),
            calls: 0,
            observed: Vec::new(),
            outcomes: Vec::new(),
            declares_for: None,
        }
    }
}

impl DecisionCollector for HostAgency {
    fn collect_decisions(
        &mut self,
        tx_id: &str,
        tick: Tick,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        self.calls += 1;
        let action = self
            .host_choices
            .get(&tick)
            .cloned()
            .unwrap_or_else(|| format!("example:move:{tick}"));
        Ok(vec![Intent {
            // The id names the transaction: a tick stepped again after a failure is another operation (NEXUS §9).
            operation_id: format!("op:{}", tx_id.rsplit(':').next().unwrap_or(tx_id)),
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
        self.calls += 1;
        Ok(())
    }

    fn abort_decisions(&mut self, _tx_id: &str) -> Result<()> {
        self.calls += 1;
        Ok(())
    }

    fn observe_events(&mut self, events: &[nexus::Shared<Event>]) -> Result<()> {
        self.calls += 1;
        self.observed
            .extend(events.iter().map(|e| e.event_id.clone()));
        Ok(())
    }

    fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
        self.calls += 1;
        self.outcomes.push(receipt.operation_id.clone());
        Ok(())
    }

    fn narrative_request(&mut self, req: &NarrativeRequest) -> Result<InterventionDecision> {
        self.calls += 1;
        if self.declined.contains(&req.request_id) {
            Ok(InterventionDecision::Refuse {
                reason: "HOST_DECLINED".into(),
            })
        } else {
            Ok(InterventionDecision::Accept)
        }
    }

    fn observer(&self) -> Option<Observer> {
        let subjects = self.declares_for.clone()?;
        let policies: Vec<String> = (0..self.calls)
            .map(|n| format!("example:policy:{n}"))
            .collect();
        let held: Vec<&str> = policies.iter().map(String::as_str).collect();
        Some(Observer::scoped("agency:1", &held).reading_for(subjects))
    }
}

/// The executors' side of a hand-over: the host's own code, counted.
struct Executors {
    calls: usize,
}

impl ActivityHandoff for Executors {
    fn execution_checkpoint(&self, _actor_id: &str) -> Result<Value> {
        Ok(Value::map([]))
    }

    fn hand_off(&mut self, req: &HandoffRequest) -> Result<Receipt> {
        self.calls += 1;
        let mut r = Receipt::new(&req.operation_id, Status::Completed);
        r.authority_revision = Some(format!("epoch:{}", req.granted_epoch));
        Ok(r)
    }
}

/// A narrative that opens one request an epoch, asking actor:1 to act, and closes a request when it is told its
/// result. Every call it receives is counted.
#[derive(Default)]
struct StoryNarrative {
    epochs: i64,
    open: Vec<Value>,
    inputs: Vec<(String, String, Value)>,
    calls: usize,
}

impl NarrativeRunner for StoryNarrative {
    fn run_epoch(
        &mut self,
        world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Value> {
        self.calls += 1;
        self.epochs += 1;
        self.open.push(Value::map([
            ("request_id", format!("req:story:{}", self.epochs).into()),
            ("target_adapter", "world".into()),
            ("graph_id", "graph:1".into()),
            ("actor_id", "actor:1".into()),
            ("action_type", "example:react".into()),
            ("parameters", Value::map([("tone", "calm".into())])),
        ]));
        Ok(Value::map([
            ("epoch", self.epochs.into()),
            (
                "epoch_tick",
                world.get_frontier(nexus::journal::WORLD)?.tick.into(),
            ),
        ]))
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
        self.calls += 1;
        let answered = payload.get("request_id").cloned();
        self.open
            .retain(|r| r.get("request_id") != answered.as_ref());
        self.inputs.push((op_id.into(), input_type.into(), payload));
        Ok(Receipt::new(op_id, Status::Completed))
    }
}

fn slots() -> Slots {
    Slots {
        clock: "host:clock".into(),
        world: Some("world:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        host: Some("host:1".into()),
        ..Slots::default()
    }
}

fn versions() -> BTreeMap<String, String> {
    BTreeMap::from([("world:1".to_string(), "content:world:7".to_string())])
}

fn host_intent(id: &str, action: &str) -> Intent {
    Intent {
        operation_id: id.into(),
        issuer_id: "host:1".into(),
        actor_ref: None,
        action_type: action.into(),
        schema_version: 1,
        effective_tick: None,
        expected_revisions: BTreeMap::new(),
        execution_epoch: None,
        parameters: Value::map([("x", 3.into())]),
    }
}

/// What a recorded run left behind: the world, the record, the report of every tick that committed, and how often
/// the live agency, narrative and executors were called.
struct Run {
    world: BranchableWorld,
    start: BranchableWorld,
    record: RunRecord,
    reports: Vec<TickReport>,
    narrative_inputs: Vec<(String, String, Value)>,
    coordinator_hash: String,
    calls: (usize, usize, usize),
}

/// A run of eight ticks with everything a host does to one: its own clock stepping the composition, intervals for
/// the agency and the narrative, a host intent between ticks, a tick the world fails once, the agency's scope
/// suspended for a tick and resumed, a wake, a hand-over, something shown to the audience, a declined request, and
/// one tick on a smaller budget.
fn recorded_run() -> Run {
    let obs = Observer::unrestricted("coord");
    let mut world = BranchableWorld::new("world:1");
    world.fail_once_at.insert(3);
    let start = world.branch();
    let mut comp = Composition::new("sess:run", &slots(), &[&world]).unwrap();
    comp.coordinator.register_clock("host:clock");
    comp.set_schedule(ScheduledPart::Agency, PartSchedule::every(2).unwrap());
    comp.set_schedule(ScheduledPart::Narrative, PartSchedule::every(3).unwrap());
    let mut agency = HostAgency::new(
        &[(2, "example:host_choice_a"), (6, "example:host_choice_b")],
        &["req:story:2"],
    );
    let mut narrative = StoryNarrative::default();
    let mut executors = Executors { calls: 0 };
    let mut record = comp
        .begin_run(&world, versions(), Value::map([("seed", 20240601.into())]))
        .unwrap();
    let mut reports = Vec::new();

    let received = comp
        .submit_recorded(
            "host:1",
            family::POSITION,
            None,
            &mut world,
            &host_intent("host:cmd:1", "example:host_move"),
            &mut record,
        )
        .unwrap();
    assert_eq!(received.status, Status::Completed);
    // A host that names itself the writer of what it does not own is refused, and the refusal is in the record too.
    let refused = comp
        .submit_recorded(
            "host:1",
            family::FACTS,
            None,
            &mut world,
            &host_intent("host:cmd:2", "example:host_fact"),
            &mut record,
        )
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::NotAuthorised);

    for tick in 1..=8 {
        match tick {
            4 => comp.coordinator.suspend_scope("agency:1"),
            5 => {
                comp.coordinator.resume_scope("agency:1");
                comp.wake(ScheduledPart::Agency, "caught up");
            }
            6 => {
                let handed = comp
                    .hand_off_recorded(
                        &mut executors,
                        HandoffRequest {
                            actor_id: "actor:1".into(),
                            operation_id: "host:claim:1".into(),
                            from_executor: "executor:default".into(),
                            to_executor: "host:view".into(),
                            revoked_epoch: 1,
                            granted_epoch: 2,
                            checkpoint_version: 1,
                            checkpoint: Value::map([("progress", 4.into())]),
                            resource_claims: vec!["claim:1".into()],
                        },
                        &mut record,
                    )
                    .unwrap();
                assert_eq!(handed.status, Status::Completed);
                let shown = Presentation {
                    tick: 5,
                    event_type: "example:line_shown".into(),
                    payload: Value::map([("text", "The bell rings.".into())]),
                    subject_ids: vec!["audience:1".into()],
                    correlation_id: Some("host:claim:1".into()),
                    cause_event_ids: Vec::new(),
                    visibility: nexus::provider::PUBLIC_POLICY.into(),
                };
                comp.present_recorded("host:1", shown, &mut record).unwrap();
            }
            _ => {}
        }
        let budget = if tick == 7 { 50 } else { 100 };
        let stepped = comp.step_tick_recorded(
            Some("host:clock"),
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            tick,
            budget,
            &mut record,
        );
        if tick == 3 {
            // The world fails its first advance to tick 3: the failed tick is in the record, and it is stepped again.
            assert_eq!(stepped.unwrap_err().code, ErrorCode::ProviderUnavailable);
            reports.push(
                comp.step_tick_recorded(
                    Some("host:clock"),
                    &mut world,
                    Some(&mut agency),
                    Some(&mut narrative),
                    &obs,
                    tick,
                    budget,
                    &mut record,
                )
                .unwrap(),
            );
        } else {
            reports.push(stepped.unwrap());
        }
    }
    let coordinator_hash = comp
        .checkpoint()
        .get("state_hash")
        .and_then(Value::as_str)
        .unwrap()
        .to_string();
    Run {
        world,
        start,
        record,
        reports,
        narrative_inputs: narrative.inputs,
        coordinator_hash,
        calls: (agency.calls, narrative.calls, executors.calls),
    }
}

fn steps(record: &RunRecord) -> Vec<&nexus::record::RecordedStep> {
    record
        .entries
        .iter()
        .filter_map(|e| {
            if let RunEntry::Step(s) = e {
                Some(s)
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn i18_a_run_record_holds_every_nondeterministic_input_and_replays_with_no_live_dispatch() {
    // NEXUS §19: "Record accepted inputs, provider observations, external outcomes, content versions, random state,
    // work budgets, and scheduling order. Use canonical per-engine hashes and a composite manifest hash. Replay with
    // live dispatch disabled." "Supply simulated or recorded host results." I-18: "Restore and replay: Hashes and
    // subsequent outputs match." BA-CAR-001 NX-03.T1.
    let run = recorded_run();
    let record = &run.record;

    // The record is data: it survives canonical JSON, byte for byte.
    let text = nexus::json::encode(&record.to_value());
    let restored = RunRecord::from_value(&nexus::json::parse(&text).unwrap()).unwrap();
    assert_eq!(&restored, record);
    assert_eq!(restored.hash(), record.hash());

    // What it holds, item by item.
    // Accepted inputs: the host's intent (and the one refused), the hand-over, what was shown, in order between the steps.
    let calls: Vec<String> = record
        .entries
        .iter()
        .map(|e| match e {
            RunEntry::Input(i) => i.call.clone(),
            RunEntry::Step(s) => format!("step:{}", s.target_tick),
        })
        .collect();
    assert_eq!(
        calls,
        vec![
            "submit",
            "submit",
            "step:1",
            "step:2",
            "step:3",
            "step:3",
            "step:4",
            "step:5",
            "hand_off",
            "presentation",
            "step:6",
            "step:7",
            "step:8"
        ]
    );
    let RunEntry::Input(first) = &record.entries[0] else {
        panic!()
    };
    assert_eq!(
        first
            .args
            .get("intent")
            .and_then(|i| i.get("operation_id"))
            .and_then(Value::as_str),
        Some("host:cmd:1")
    );
    assert_eq!(
        first
            .result
            .get("ok")
            .and_then(|r| r.get("status"))
            .and_then(Value::as_str),
        Some("completed")
    );
    let RunEntry::Input(second) = &record.entries[1] else {
        panic!()
    };
    assert_eq!(
        second
            .result
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(Value::as_str),
        Some("NOT_AUTHORISED")
    );
    // The intents the agency submitted, with their payload hashes; provider observations (the world events delivered,
    // by id, and the frontier); external outcomes (the world's receipts).
    assert_eq!(
        record.recording.ticks.len(),
        8,
        "one tick record for every tick that committed"
    );
    let t2 = &record.recording.ticks[1];
    assert_eq!(
        (
            t2.target_tick,
            t2.submitted_intents.len(),
            t2.submitted_intents[0].action_type.as_str()
        ),
        (2, 1, "example:host_choice_a")
    );
    assert_eq!(t2.submitted_receipts[0].status, Status::Completed);
    assert_eq!(
        t2.delivered_event_ids,
        run.reports[1]
            .world_events
            .iter()
            .map(|e| e.event_id.clone())
            .collect::<Vec<_>>()
    );
    assert!(!t2.delivered_event_ids.is_empty());
    assert_eq!(t2.world_frontier, run.reports[1].world_frontier);
    // Content versions, and who the components were.
    assert_eq!(
        record
            .recording
            .content_versions
            .get("world:1")
            .map(String::as_str),
        Some("content:world:7")
    );
    assert!(
        record.recording.content_versions.contains_key("sess:run"),
        "the coordinator's own: {:?}",
        record.recording.content_versions
    );
    assert_eq!(
        record
            .components
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["sess:run", "world:1"]
    );
    assert_eq!(
        (
            record.components["world:1"].engine_type.as_str(),
            record.components["world:1"].engine_version.as_str()
        ),
        ("branchable_world", "0.1.0")
    );
    assert_eq!(
        record.components["sess:run"].engine_type,
        "nexus:coordinator"
    );
    // Random state.
    assert_eq!(record.random_state, Value::map([("seed", 20240601.into())]));
    // Work budgets, the observer and who called for each step.
    let steps = steps(record);
    assert_eq!(
        steps.iter().map(|s| s.budget).collect::<Vec<_>>(),
        vec![100, 100, 100, 100, 100, 100, 100, 50, 100]
    );
    assert!(steps
        .iter()
        .all(|s| s.caller.as_deref() == Some("host:clock")
            && s.observer == Observer::unrestricted("coord")));
    // Scheduling order: what decided who took part in each step (the clock's owner, the intervals, the wakes owed,
    // the scopes suspended, the limits, the authority map), and who did.
    let sched = &steps[0].scheduling;
    assert_eq!(
        sched.get("clock_owner").and_then(Value::as_str),
        Some("host:clock")
    );
    assert_eq!(
        sched
            .get("schedules")
            .and_then(|s| s.get("agency"))
            .and_then(|a| a.get("every_n_ticks"))
            .and_then(Value::as_int),
        Some(2)
    );
    assert_eq!(
        sched
            .get("schedules")
            .and_then(|s| s.get("narrative"))
            .and_then(|a| a.get("every_n_ticks"))
            .and_then(Value::as_int),
        Some(3)
    );
    assert!(sched
        .get("limits")
        .and_then(|l| l.get("max_in_flight"))
        .and_then(Value::as_int)
        .is_some());
    assert!(sched.get("ownership").is_some());
    assert_eq!(
        steps[4].scheduling.get("suspended_scopes"),
        Some(&Value::List(vec!["agency:1".into()])),
        "tick 4 was stepped with the agency suspended"
    );
    assert_eq!(
        steps[5]
            .scheduling
            .get("wakes")
            .and_then(|w| w.get("agency")),
        Some(&Value::List(vec!["caught up".into()])),
        "tick 5 was stepped with a wake owed"
    );
    let took_part: Vec<(Tick, Option<(bool, bool)>)> = steps
        .iter()
        .map(|s| {
            (
                s.target_tick,
                if let StepOutcome::Committed {
                    agency_ran,
                    narrative_ran,
                    ..
                } = &s.outcome
                {
                    Some((*agency_ran, *narrative_ran))
                } else {
                    None
                },
            )
        })
        .collect();
    assert_eq!(
        took_part,
        vec![
            (1, Some((false, false))),
            (2, Some((true, false))),
            (3, None),
            (3, Some((false, true))),
            (4, Some((false, false))),
            (5, Some((true, false))),
            (6, Some((true, true))),
            (7, Some((false, false))),
            (8, Some((true, false))),
        ]
    );
    // The failed tick: its code, and the hashes it left.
    let StepOutcome::Failed { code, .. } = &steps[2].outcome else {
        panic!("the first step to tick 3 failed")
    };
    assert_eq!(*code, ErrorCode::ProviderUnavailable);
    // Canonical per-component hashes and a composite hash, after every step.
    for s in &steps {
        assert_eq!(
            s.component_hashes
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["coordinator", "world"]
        );
        let composite = nexus::json::hash(&Value::Map(
            s.component_hashes
                .iter()
                .map(|(k, v)| (k.into(), v.as_str().into()))
                .collect(),
        ));
        assert_eq!(s.composite_hash, composite);
    }
    assert_eq!(
        steps.last().unwrap().component_hashes["world"],
        run.world.state_hash()
    );
    assert_eq!(
        steps.last().unwrap().component_hashes["coordinator"],
        run.coordinator_hash
    );
    // Host answers: every call the agency answered, in order, each under the hash of what it was asked or told; and
    // the narrative's.
    let agency_calls: BTreeSet<&str> = record
        .recording
        .decisions
        .iter()
        .map(|d| d.call.as_str())
        .collect();
    assert_eq!(
        agency_calls,
        BTreeSet::from([
            "apply_outcome",
            "collect_decisions",
            "commit_decisions",
            "narrative_request",
            "observe_events"
        ])
    );
    assert_eq!(
        record.recording.decisions.len(),
        run.calls.0,
        "every call the live agency received is in the record"
    );
    let declined = record.recording.decisions.iter().filter(|d| matches!(&d.answer, RecordedAnswer::NarrativeRequest(InterventionDecision::Refuse { reason }) if reason == "HOST_DECLINED")).count();
    assert_eq!(declined, 1);
    let narrative_calls: BTreeSet<&str> = record
        .narrative_answers
        .iter()
        .map(|d| d.call.as_str())
        .collect();
    assert_eq!(
        narrative_calls,
        BTreeSet::from(["pending_requests", "run_epoch", "submit_narrative_input"])
    );

    // Replay from the record alone: a branch of the world as it was at the start, and nothing else. The agency's,
    // the narrative's and the executors' answers are the recorded ones: none of them is given to the replay.
    let source = run.start.clone();
    let mut branch = source.branch();
    let reports = Composition::replay(
        &restored,
        &slots(),
        &mut branch,
        None,
        &versions(),
        &Value::map([("seed", 20240601.into())]),
    )
    .unwrap()
    .unwrap_or_else(|d| panic!("the replay matches the record: {d:?}"));
    assert_eq!(reports, run.reports, "every tick's report is the original's: decisions, receipts, events, the narrative's epoch and its requests");
    assert_eq!(branch.state_hash(), run.world.state_hash());
    assert_eq!(branch, run.world);
    assert_eq!(
        source, run.start,
        "the world the branch was taken from is untouched (I-19)"
    );
    assert_eq!(source.tick, 0);

    // A narrative that can be branched is run again instead of simulated, and is told what the original was told.
    let mut branch = run.start.branch();
    let mut narrative_branch = StoryNarrative::default();
    let reports = Composition::replay(
        &restored,
        &slots(),
        &mut branch,
        Some(&mut narrative_branch),
        &versions(),
        &record.random_state,
    )
    .unwrap()
    .unwrap();
    assert_eq!(reports, run.reports);
    assert_eq!(narrative_branch.inputs, run.narrative_inputs);
    assert_eq!(
        narrative_branch.calls, run.calls.1,
        "it was asked and told as often as the original"
    );
    assert_eq!(
        record
            .narrative_answers
            .iter()
            .filter(|d| d.call != "pending_requests")
            .count(),
        run.calls.1,
        "every call the live narrative received is in the record"
    );
    assert_eq!(run.calls.2, 1, "the executors were asked once, in the run");
}

fn replay(
    record: &RunRecord,
    world: &mut BranchableWorld,
) -> Result<std::result::Result<Vec<TickReport>, Divergence>> {
    Composition::replay(
        record,
        &slots(),
        world,
        None,
        &versions(),
        &record.random_state,
    )
}

#[test]
fn i18_the_first_divergence_of_a_replay_names_the_component_the_frontier_the_event_and_the_input() {
    // NEXUS §19: "Report the first divergent component, frontier, event, and input." "Do not reuse a result for a
    // different request or binding." I-22: an incompatible version is rejected.
    let run = recorded_run();
    let record = &run.record;

    // The world commits an event at tick 5 that the original did not.
    let mut world = run.start.branch();
    world.diverge_on_tick = Some(5);
    let d = replay(record, &mut world)
        .unwrap()
        .expect_err("the replay diverges");
    assert_eq!((d.report.tick, d.report.component.as_str()), (5, "world"));
    assert_ne!(d.report.expected, d.report.actual);
    assert_eq!(
        d.report.first_differing_event.as_deref(),
        Some("world:1:ev:4"),
        "the first event of the two journals that differs"
    );
    let (expected, actual) = (
        d.expected_frontier.clone().unwrap(),
        d.actual_frontier.clone().unwrap(),
    );
    assert_eq!((expected.tick, actual.tick), (5, 5));
    assert_eq!(
        actual.cursor,
        expected.cursor + 1,
        "the frontier the replay reached, beside the recorded one"
    );
    assert_eq!(d.input.as_deref(), Some("step_tick 5"));
    assert_eq!(d.entry, Some(7), "the entry of the record it happened at");
    // The report is data.
    assert_eq!(Divergence::from_value(&d.to_value()).unwrap(), d);

    // A host answer that is not the recorded one (the record tampered with): the intent submitted at tick 2 differs.
    let mut tampered = record.clone();
    let collect = tampered
        .recording
        .decisions
        .iter_mut()
        .find(|d| d.call == "collect_decisions")
        .unwrap();
    let RecordedAnswer::CollectDecisions(intents) = &mut collect.answer else {
        panic!()
    };
    intents[0].action_type = "example:forged".into();
    let d = replay(&tampered, &mut run.start.branch())
        .unwrap()
        .expect_err("a forged answer diverges");
    assert_eq!(
        (
            d.report.tick,
            d.report.component.as_str(),
            d.input.as_deref()
        ),
        (2, "agency", Some("collect_decisions"))
    );
    assert_eq!(
        d.report.first_differing_receipt.as_deref(),
        Some("op:2"),
        "the operation whose intent is not the recorded one"
    );

    // An answer is never given to a request it was not recorded for: with one answer missing, the next call finds
    // another call's answer and the replay stops there.
    let mut short = record.clone();
    let at = short
        .recording
        .decisions
        .iter()
        .position(|d| d.call == "observe_events")
        .unwrap();
    let removed = short.recording.decisions.remove(at);
    let d = replay(&short, &mut run.start.branch())
        .unwrap()
        .expect_err("an answer for another request is not reused");
    assert_eq!(
        (d.report.component.as_str(), d.input.as_deref()),
        ("agency", Some("observe_events"))
    );
    assert_eq!(
        d.report.expected,
        short.recording.decisions[at].request_hash
    );
    assert_eq!(
        d.report.actual, removed.request_hash,
        "what the replay asked is what the original was asked"
    );
    let mut collector = ReplayCollector::from_recording(&record.recording);
    let err = collector
        .collect_decisions(
            "sess:run:tx:99",
            99,
            &run.world,
            &Observer::unrestricted("coord"),
            100,
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::PreconditionFailed);
    assert!(collector.last_mismatch().is_some());

    // A recorded host input the world now answers otherwise.
    let mut world = run.start.branch();
    world.receipts.insert(
        "host:cmd:1".into(),
        Receipt::new("host:cmd:1", Status::Rejected),
    );
    let d = replay(record, &mut world)
        .unwrap()
        .expect_err("the host's intent is answered otherwise");
    assert_eq!(
        (
            d.report.tick,
            d.report.component.as_str(),
            d.input.as_deref(),
            d.entry
        ),
        (0, "world", Some("submit host:cmd:1"), Some(0))
    );

    // The state the replay starts from is compared before anything is stepped: the world's, and the random state.
    let mut advanced = run.start.branch();
    advanced.advance_to(1, 100).unwrap();
    let d = replay(record, &mut advanced)
        .unwrap()
        .expect_err("another starting state");
    assert_eq!(
        (d.report.tick, d.report.component.as_str(), d.entry),
        (0, "world", None)
    );
    assert_eq!(
        (
            d.expected_frontier.as_ref().map(|f| f.tick),
            d.actual_frontier.as_ref().map(|f| f.tick)
        ),
        (Some(0), Some(1))
    );
    let d = Composition::replay(
        record,
        &slots(),
        &mut run.start.branch(),
        None,
        &versions(),
        &Value::map([("seed", 7.into())]),
    )
    .unwrap()
    .expect_err("another random state");
    assert_eq!(
        (d.report.component.as_str(), d.input.as_deref()),
        ("random_state", Some("random_state"))
    );

    // Versions are compared on load: another engine version, another content version, another configuration, and a
    // record of another format are refused before anything runs.
    let mut newer = run.start.branch();
    newer.version = "0.2.0".into();
    assert_eq!(
        replay(record, &mut newer).unwrap_err().code,
        ErrorCode::IncompatibleVersion
    );
    assert_eq!(
        newer,
        {
            let mut w = run.start.branch();
            w.version = "0.2.0".into();
            w
        },
        "nothing ran"
    );
    let other_content = BTreeMap::from([("world:1".to_string(), "content:world:8".to_string())]);
    assert_eq!(
        Composition::replay(
            record,
            &slots(),
            &mut run.start.branch(),
            None,
            &other_content,
            &record.random_state
        )
        .unwrap_err()
        .code,
        ErrorCode::IncompatibleVersion
    );
    assert_eq!(
        Composition::replay(
            record,
            &slots(),
            &mut run.start.branch(),
            None,
            &BTreeMap::new(),
            &record.random_state
        )
        .unwrap_err()
        .code,
        ErrorCode::IncompatibleVersion
    );
    let other_slots = Slots {
        host: None,
        ..slots()
    };
    assert_eq!(
        Composition::replay(
            record,
            &other_slots,
            &mut run.start.branch(),
            None,
            &versions(),
            &record.random_state
        )
        .unwrap_err()
        .code,
        ErrorCode::IncompatibleVersion
    );
    let mut other_coordinator = record.clone();
    other_coordinator
        .components
        .get_mut("sess:run")
        .unwrap()
        .engine_version = "0.0.0-other".into();
    assert_eq!(
        replay(&other_coordinator, &mut run.start.branch())
            .unwrap_err()
            .code,
        ErrorCode::IncompatibleVersion
    );
    let mut other_format = record.to_value();
    if let Value::Map(m) = &mut other_format {
        m.insert("format".into(), "something.else".into());
    }
    assert_eq!(
        RunRecord::from_value(&other_format).unwrap_err().code,
        ErrorCode::InvalidSchema
    );

    // And the record itself, replayed untouched, still matches after all of that.
    assert!(replay(record, &mut run.start.branch()).unwrap().is_ok());
}

#[test]
fn i18_a_recording_begun_in_the_middle_of_a_run_replays_from_where_it_began() {
    // NEXUS §18, §19; BA-CAR-001 NX-03.T2: a record need not start at tick 0. It starts from the coordinator's
    // checkpoint and the world's state at that moment, and a replay restores the one and is given a branch of the
    // other.
    let obs = Observer::unrestricted("coord");
    let mut world = BranchableWorld::new("world:1");
    let mut comp = Composition::new("sess:mid", &slots(), &[&world]).unwrap();
    let mut agency = HostAgency::new(&[], &[]);
    let mut narrative = StoryNarrative::default();
    for tick in 1..=3 {
        comp.step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            tick,
            100,
        )
        .unwrap();
    }
    let at_start = world.branch();
    let mut record = comp.begin_run(&world, versions(), Value::Null).unwrap();
    assert_eq!(
        (
            record.start.world_frontier.tick,
            record.start.world_hash.as_str()
        ),
        (3, at_start.state_hash().as_str())
    );
    let mut reports = Vec::new();
    for tick in 4..=6 {
        reports.push(
            comp.step_tick_recorded(
                None,
                &mut world,
                Some(&mut agency),
                Some(&mut narrative),
                &obs,
                tick,
                100,
                &mut record,
            )
            .unwrap(),
        );
    }
    let mut branch = at_start.branch();
    let replayed = Composition::replay(
        &record,
        &slots(),
        &mut branch,
        None,
        &versions(),
        &Value::Null,
    )
    .unwrap()
    .unwrap();
    assert_eq!(replayed, reports);
    assert_eq!(branch, world);
    // From the world's beginning instead, the replay does not start.
    let d = Composition::replay(
        &record,
        &slots(),
        &mut BranchableWorld::new("world:1"),
        None,
        &versions(),
        &Value::Null,
    )
    .unwrap()
    .expect_err("not where the record began");
    assert_eq!((d.report.tick, d.report.component.as_str()), (3, "world"));
}

#[test]
fn sys01_the_observer_an_agency_declares_is_kept_with_each_step_and_a_replay_from_the_record_reads_under_it(
) {
    // NEXUS 8, I-06; NEXUS 19: "Record accepted inputs, provider observations ...". The observer an agency declares
    // (`DecisionCollector::observer`) changes as it runs; it is kept with each recorded step, so a replay whose
    // agency answers from the record reads under the same observer at every step and gives the run again.
    let obs = Observer::unrestricted("coord");
    let mut world = BranchableWorld::new("world:1");
    let start = world.branch();
    let mut comp = Composition::new("sess:decl", &slots(), &[&world]).unwrap();
    let mut agency = HostAgency::new(&[], &[]);
    agency.declares_for = Some(vec!["individual:dee".into()]);
    let mut record = comp.begin_run(&world, versions(), Value::Null).unwrap();
    let mut reports = Vec::new();
    for tick in 1..=4 {
        reports.push(
            comp.step_tick_recorded(
                None,
                &mut world,
                Some(&mut agency),
                None,
                &obs,
                tick,
                100,
                &mut record,
            )
            .unwrap(),
        );
    }
    let kept: Vec<Observer> = steps(&record)
        .iter()
        .map(|s| {
            Observer::from_value(
                s.scheduling
                    .get("agency_observer")
                    .expect("kept with the step"),
            )
            .unwrap()
        })
        .collect();
    assert_eq!(kept.len(), 4);
    assert!(
        kept.iter()
            .all(|o| o.subjects.contains("individual:dee") && !o.unrestricted),
        "{kept:?}"
    );
    assert!(
        kept[0].policies.len() < kept[3].policies.len(),
        "the declared observer follows the agency: {kept:?}"
    );
    let mut branch = start.branch();
    let replayed = Composition::replay(
        &record,
        &slots(),
        &mut branch,
        None,
        &versions(),
        &Value::Null,
    )
    .unwrap();
    assert_eq!(replayed.map_err(|d| d.report), Ok(reports));
    assert_eq!(branch, world);
}

/// An agency that decides by asking a decision provider (ORACLE, a game's planner) through
/// `nexus::record::ExternalAnswers`, so that a replay gives the provider's answers from the record and the agency
/// itself decides again. Its state (what it has chosen and seen) has a canonical hash.
#[derive(Clone)]
struct ProviderAgency {
    answers: nexus::record::ExternalAnswers,
    live_calls: std::rc::Rc<std::cell::Cell<usize>>,
    seen: Vec<String>,
    chosen: Vec<String>,
    provisional: BTreeMap<String, String>,
}

impl ProviderAgency {
    fn new() -> Self {
        ProviderAgency {
            answers: nexus::record::ExternalAnswers::recording(),
            live_calls: Default::default(),
            seen: Vec::new(),
            chosen: Vec::new(),
            provisional: BTreeMap::new(),
        }
    }
}

impl DecisionCollector for ProviderAgency {
    fn collect_decisions(
        &mut self,
        tx_id: &str,
        tick: Tick,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        let request = Value::map([
            ("tick", tick.into()),
            ("seen", (self.seen.len() as i64).into()),
        ]);
        let live = self.live_calls.clone();
        let seen = self.seen.len();
        let answer = self.answers.ask("provider:planner", &request, || {
            live.set(live.get() + 1);
            Ok(Value::from(format!(
                "example:plan:{}",
                (tick as usize * 7 + seen) % 5
            )))
        })?;
        let action = answer.as_str().unwrap_or_default().to_string();
        self.provisional.insert(tx_id.into(), action.clone());
        Ok(vec![Intent {
            operation_id: format!("op:{}", tx_id.rsplit(':').next().unwrap_or(tx_id)),
            issuer_id: "agency:1".into(),
            actor_ref: Some("actor:1".into()),
            action_type: action,
            schema_version: 1,
            effective_tick: Some(tick),
            expected_revisions: BTreeMap::new(),
            execution_epoch: None,
            parameters: Value::map([("seen", (seen as i64).into())]),
        }])
    }
    fn commit_decisions(&mut self, tx_id: &str) -> Result<()> {
        if let Some(a) = self.provisional.remove(tx_id) {
            self.chosen.push(a);
        }
        Ok(())
    }
    fn abort_decisions(&mut self, tx_id: &str) -> Result<()> {
        self.provisional.remove(tx_id);
        Ok(())
    }
    fn observe_events(&mut self, events: &[nexus::Shared<Event>]) -> Result<()> {
        self.seen.extend(events.iter().map(|e| e.event_id.clone()));
        Ok(())
    }
    fn apply_outcome(&mut self, _receipt: &Receipt) -> Result<()> {
        Ok(())
    }
    fn state_hash(&self) -> Option<String> {
        Some(nexus::json::hash(&Value::map([
            (
                "seen",
                Value::List(self.seen.iter().map(|s| s.as_str().into()).collect()),
            ),
            (
                "chosen",
                Value::List(self.chosen.iter().map(|s| s.as_str().into()).collect()),
            ),
        ])))
    }
}

#[test]
fn nx03_a_replay_from_a_mid_run_checkpoint_runs_the_real_agency_again_with_the_providers_answers_from_the_record(
) {
    // NX-03 correction: "Record nondeterministic inputs that affect replay"; NEXUS 19: "Record accepted inputs,
    // provider observations, external outcomes ... Replay with live dispatch disabled. Report the first divergent
    // component, frontier, event, and input"; NEXUS 18: a run restarts from a coordinated checkpoint. One replay serves
    // a host session as well as the settlement composition: it starts from where the record began (the coordinator's
    // checkpoint, the world's and the agency's state), gives the host's inputs between ticks again, and runs the real
    // agency again, whose decision provider is answered from the record (`ExternalAnswers`) and never called live.
    let obs = Observer::unrestricted("coord");
    let mut world = BranchableWorld::new("world:1");
    let mut comp = Composition::new("sess:live", &slots(), &[&world]).unwrap();
    comp.coordinator.register_clock("host:clock");
    let mut agency = ProviderAgency::new();
    let mut narrative = StoryNarrative::default();
    for tick in 1..=3 {
        comp.step_tick_as(
            "host:clock",
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            tick,
            100,
        )
        .unwrap();
    }
    // The coordinated checkpoint the record starts from: the world's branch, the agency's state, the coordinator's.
    agency.answers = nexus::record::ExternalAnswers::recording();
    let (start_world, start_agency) = (world.branch(), agency.clone());
    let mut record = comp
        .begin_run_with(&world, Some(&agency), versions(), Value::Null)
        .unwrap();
    assert_eq!(record.start.world_frontier.tick, 3);
    assert_eq!(
        record.start.agency_hash,
        agency.state_hash(),
        "the agency's state where the record begins"
    );
    let mut reports = Vec::new();
    for tick in 4..=7 {
        if tick == 5 || tick == 6 {
            comp.submit_recorded(
                "host:1",
                family::POSITION,
                None,
                &mut world,
                &host_intent(&format!("host:cmd:{tick}"), "example:host_move"),
                &mut record,
            )
            .unwrap();
        }
        reports.push(
            comp.step_tick_recorded(
                Some("host:clock"),
                &mut world,
                Some(&mut agency),
                Some(&mut narrative),
                &obs,
                tick,
                100,
                &mut record,
            )
            .unwrap(),
        );
    }
    record.external_answers = agency.answers.recorded();
    assert_eq!(
        record.external_answers.len(),
        4,
        "the provider's four answers are in the record"
    );
    assert!(
        steps(&record)
            .iter()
            .all(|s| s.component_hashes.contains_key("agency")),
        "each step records the agency's hash beside the world's and the coordinator's"
    );
    let live_in_run = agency.live_calls.get();
    // The record is data, and reads back as itself.
    assert_eq!(RunRecord::from_value(&record.to_value()).unwrap(), record);

    let replay_live =
        |record: &RunRecord, world: &mut BranchableWorld, agency: &mut ProviderAgency| {
            agency.answers = nexus::record::ExternalAnswers::replaying(&record.external_answers);
            let answers = agency.answers.clone();
            let parts = nexus::record::ReplayParts {
                agency: Some(agency as &mut dyn DecisionCollector),
                narrative: None,
                answers: Some(&answers),
            };
            Composition::replay_with(record, &slots(), world, parts, &versions(), &Value::Null)
        };

    // The replay from the checkpoint: the same reports, the same world, the same agency, nothing live.
    let (mut world_b, mut agency_b) = (start_world.branch(), start_agency.clone());
    let replayed = replay_live(&record, &mut world_b, &mut agency_b)
        .unwrap()
        .unwrap();
    assert_eq!(replayed, reports);
    assert_eq!(world_b, world, "the same world");
    assert_eq!(
        agency_b.state_hash(),
        agency.state_hash(),
        "the agency decided again to the same state"
    );
    assert_eq!(agency_b.chosen, agency.chosen);
    assert_eq!(
        agency.live_calls.get(),
        live_in_run,
        "the decision provider was not called during the replay (live dispatch disabled)"
    );

    // One recorded host input changed: the first divergence is at that input, in the world.
    let mut changed = record.clone();
    let at = changed.entries.iter().position(|e| matches!(e, RunEntry::Input(i) if i.args.get("intent").and_then(|i| i.get("operation_id")).and_then(Value::as_str) == Some("host:cmd:6"))).unwrap();
    if let RunEntry::Input(i) = &mut changed.entries[at] {
        if let Value::Map(args) = &mut i.args {
            let mut intent = Intent::from_value(&args["intent"]).unwrap();
            intent.parameters = Value::map([("x", 4.into())]);
            args.insert("intent".into(), intent.to_value());
        }
    }
    let d = replay_live(
        &changed,
        &mut start_world.branch(),
        &mut start_agency.clone(),
    )
    .unwrap()
    .expect_err("a changed host input diverges");
    assert_eq!(
        (d.entry, d.report.component.as_str(), d.input.as_deref()),
        (Some(at), "world", Some("submit host:cmd:6")),
        "{d:?}"
    );
    assert_eq!(d.report.tick, 5, "where the coordinator stood");

    // One recorded provider answer changed: the agency decides otherwise at that tick, and that is the divergence.
    let mut forged = record.clone();
    forged.external_answers[2].answer =
        nexus::record::RecordedAnswer::Value("example:plan:forged".into());
    let d = replay_live(
        &forged,
        &mut start_world.branch(),
        &mut start_agency.clone(),
    )
    .unwrap()
    .expect_err("a forged provider answer diverges");
    assert_eq!(
        (
            d.report.tick,
            d.report.component.as_str(),
            d.input.as_deref()
        ),
        (6, "agency", Some("collect_decisions")),
        "{d:?}"
    );

    // An agency that does not stand where the record began does not start.
    let mut elsewhere = start_agency.clone();
    elsewhere.seen.push("world:1:ev:999".into());
    let d = replay_live(&record, &mut start_world.branch(), &mut elsewhere)
        .unwrap()
        .expect_err("another agency state");
    assert_eq!((d.entry, d.report.component.as_str()), (None, "agency"));

    // A replay asked differently from the record (a provider question the record does not hold) stops there.
    let mut fewer = record.clone();
    fewer.external_answers.pop();
    let d = replay_live(&fewer, &mut start_world.branch(), &mut start_agency.clone())
        .unwrap()
        .expect_err("an answer missing from the record");
    assert_eq!(
        (d.report.tick, d.report.component.as_str()),
        (7, "provider:planner"),
        "{d:?}"
    );
}

/// An agency that names its actor by the actor's world entity (a host's `performs` route): each tick a write of the
/// actor's belief and an action.
struct EntityAgency;

impl DecisionCollector for EntityAgency {
    fn collect_decisions(
        &mut self,
        tx_id: &str,
        tick: Tick,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        let tx = tx_id.rsplit(':').next().unwrap_or(tx_id).to_string();
        let intent = |n: &str, action: &str| Intent {
            operation_id: format!("op:{tx}:{n}"),
            issuer_id: "agency:1".into(),
            actor_ref: Some("entity:1".into()),
            action_type: action.into(),
            schema_version: 1,
            effective_tick: Some(tick),
            expected_revisions: BTreeMap::new(),
            execution_epoch: Some(1),
            parameters: Value::map([("tick", tick.into())]),
        };
        Ok(vec![
            intent("belief", "example:set_belief"),
            intent("act", "example:act"),
        ])
    }
    fn commit_decisions(&mut self, _tx_id: &str) -> Result<()> {
        Ok(())
    }
    fn abort_decisions(&mut self, _tx_id: &str) -> Result<()> {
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
fn nx01_t2_the_operations_and_identities_b3_fences_by_are_kept_with_each_step_and_a_replay_fences_the_same(
) {
    // NX-01.T2 with NEXUS 19 ("Record ... scheduling order"): what B3 judges an intent by (the state family each
    // operation type writes, the actors' identities) is the host's configuration, kept with each recorded step, so a
    // replay into a fresh composition refuses and commits what the run did. A record without it replays otherwise, and
    // the first divergence says so.
    let obs = Observer::unrestricted("coord");
    let mut world = BranchableWorld::new("world:1");
    let start = world.branch();
    let mut comp = Composition::new("sess:fence", &slots(), &[&world]).unwrap();
    comp.register_decision_controller("actor:1", "agency:1")
        .unwrap();
    let mut vocabulary = nexus::builtin_vocabulary();
    for (action, scope) in [
        ("example:set_belief", family::BELIEFS),
        ("example:act", family::ENTITIES),
    ] {
        vocabulary
            .define(
                nexus::Symbol::new(
                    nexus::SymbolKind::Action,
                    action,
                    "example:world",
                    "1",
                    Value::map([("authority", scope.into())]),
                )
                .unwrap(),
            )
            .unwrap();
    }
    comp.declare_operations(&vocabulary).unwrap();
    comp.register_identity("actor:1", "entity:1").unwrap();
    let mut record = comp.begin_run(&world, versions(), Value::Null).unwrap();
    let claim = HandoffRequest {
        actor_id: "actor:1".into(),
        operation_id: "host:claim:1".into(),
        from_executor: "executor:default".into(),
        to_executor: "host:view".into(),
        revoked_epoch: 1,
        granted_epoch: 2,
        checkpoint_version: 1,
        checkpoint: Value::map([]),
        resource_claims: Vec::new(),
    };
    comp.hand_off_recorded(&mut Executors { calls: 0 }, claim, &mut record)
        .unwrap();
    let mut reports = Vec::new();
    for tick in 1..=2 {
        reports.push(
            comp.step_tick_recorded(
                None,
                &mut world,
                Some(&mut EntityAgency),
                None,
                &obs,
                tick,
                100,
                &mut record,
            )
            .unwrap(),
        );
    }
    for (t, rep) in reports.iter().enumerate() {
        let by_op: BTreeMap<&str, (Status, Option<ErrorCode>)> = rep
            .submitted_receipts
            .iter()
            .map(|r| (r.operation_id.as_str(), (r.status, r.code)))
            .collect();
        assert_eq!(
            by_op[format!("op:{}:belief", t + 1).as_str()],
            (Status::Completed, None),
            "the belief write reaches the world"
        );
        assert_eq!(
            by_op[format!("op:{}:act", t + 1).as_str()],
            (Status::Rejected, Some(ErrorCode::NotAuthorised)),
            "the action is the executor's"
        );
    }
    let scheduling = match &record.entries[1] {
        RunEntry::Step(s) => s.scheduling.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        scheduling
            .get("identities")
            .and_then(|i| i.get("entity:1"))
            .and_then(Value::as_str),
        Some("actor:1")
    );
    assert!(scheduling
        .get("operation_scopes")
        .and_then(|o| o.get("example:set_belief"))
        .is_some());

    let replayed = Composition::replay(
        &record,
        &slots(),
        &mut start.branch(),
        None,
        &versions(),
        &Value::Null,
    )
    .unwrap();
    assert_eq!(
        replayed.map_err(|d| d.report),
        Ok(reports),
        "the replay refuses and commits what the run did"
    );

    // A record whose steps lack what B3 fences by: the replay's B3 takes the belief write for an action, and diverges.
    let mut bare = record.clone();
    for entry in &mut bare.entries {
        if let RunEntry::Step(s) = entry {
            if let Value::Map(m) = &mut s.scheduling {
                m.remove("operation_scopes");
                m.remove("identities");
            }
        }
    }
    let d = Composition::replay(
        &bare,
        &slots(),
        &mut start.branch(),
        None,
        &versions(),
        &Value::Null,
    )
    .unwrap()
    .expect_err("a replay that fences otherwise diverges");
    assert_eq!(
        (d.report.tick, d.report.component.as_str()),
        (1, "world"),
        "{d:?}"
    );
}

/// A host's own input to its agency between steps (an outcome the host reports, as a host session's
/// `report_outcome`): the agency takes it into its state, and its next decision depends on it. Returns the result the
/// host records.
fn report_to(agency: &mut ProviderAgency, args: &Value) -> Value {
    let op = args
        .get("operation_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let status = args
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default();
    agency.seen.push(format!("report:{op}:{status}"));
    Value::map([("ok", Value::map([("accepted", true.into())]))])
}

/// Replays `record` on the host's own composition, step by step, as a host session does: the host gives its own
/// inputs again itself, NEXUS gives its own, and each step is replayed with the real agency answered from the record.
/// Returns the reports, or the first divergence.
fn host_replay(
    record: &RunRecord,
    comp: &mut Composition,
    world: &mut BranchableWorld,
    agency: &mut ProviderAgency,
) -> std::result::Result<Vec<TickReport>, Divergence> {
    agency.answers = nexus::record::ExternalAnswers::replaying(&record.external_answers);
    let answers = agency.answers.clone();
    let mut replay = comp
        .replay_begin(record, world, Some(&*agency), &versions(), &Value::Null)
        .unwrap()?;
    let mut reports = Vec::new();
    while let Some((_, entry)) = replay.peek() {
        match entry {
            RunEntry::Input(i) if i.call == "report_outcome" => {
                let result = report_to(agency, &i.args);
                if let Some(d) = replay
                    .host_input(
                        comp,
                        "report_outcome",
                        &i.args,
                        result,
                        world,
                        Some(&*agency),
                    )
                    .unwrap()
                {
                    return Err(d);
                }
            }
            RunEntry::Input(_) => {
                if let Some(d) = replay.input(comp, world).unwrap() {
                    return Err(d);
                }
            }
            RunEntry::Step(_) => {
                let step = replay
                    .step(comp, world, Some(&mut *agency), None, Some(&answers))
                    .unwrap();
                if let Some(d) = step.divergence {
                    return Err(d);
                }
                reports.push(step.result.expect("a committed step"));
            }
        }
    }
    match replay.finish(comp, Some(&answers)).unwrap() {
        Some(d) => Err(d),
        None => Ok(reports),
    }
}

#[test]
fn nx03_a_host_replays_its_own_record_step_by_step_on_its_composition_giving_its_own_inputs_again()
{
    // NX-03 correction: "Record nondeterministic inputs that affect replay"; NEXUS 19: "Record accepted inputs, provider
    // observations, external outcomes ... Replay with live dispatch disabled. Report the first divergent component,
    // frontier, event, and input". One replay, NEXUS's, serves a host session: the host records its own inputs to its
    // parts between steps (here an outcome it reports to its agency) with `input_recorded`, beside NEXUS's own (a host
    // intent), and replays on its own composition, restored where the record began, step by step: it gives its own
    // inputs again itself (`Replay::host_input`), NEXUS gives its own (`Replay::input`), and each `Replay::step` runs
    // the real agency again and returns the step's report with the first divergence. The replay ends at identical
    // component hashes; a changed host input is the first divergence, named.
    let obs = Observer::unrestricted("coord");
    let mut world = BranchableWorld::new("world:1");
    let mut comp = Composition::new("sess:host", &slots(), &[&world]).unwrap();
    comp.coordinator.register_clock("host:clock");
    let mut agency = ProviderAgency::new();
    let mut narrative = StoryNarrative::default();
    for tick in 1..=3 {
        comp.step_tick_as(
            "host:clock",
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            tick,
            100,
        )
        .unwrap();
    }
    agency.answers = nexus::record::ExternalAnswers::recording();
    let (start_world, start_agency, start_coordinator) =
        (world.branch(), agency.clone(), comp.checkpoint());
    let mut record = comp
        .begin_run_with(&world, Some(&agency), versions(), Value::Null)
        .unwrap();
    let mut reports = Vec::new();
    let (mut after_report, mut world_after_report) = (None, None);
    for tick in 4..=7 {
        if tick == 5 {
            let args = Value::map([
                ("operation_id", "host:task:5".into()),
                ("status", "completed".into()),
            ]);
            let result = report_to(&mut agency, &args);
            comp.input_recorded(
                "report_outcome",
                args,
                result,
                &world,
                Some(&agency),
                &mut record,
            )
            .unwrap();
            after_report = agency.state_hash();
            world_after_report = Some(world.state_hash());
        }
        if tick == 6 {
            comp.submit_recorded(
                "host:1",
                family::POSITION,
                None,
                &mut world,
                &host_intent("host:cmd:6", "example:host_move"),
                &mut record,
            )
            .unwrap();
        }
        reports.push(
            comp.step_tick_recorded(
                Some("host:clock"),
                &mut world,
                Some(&mut agency),
                Some(&mut narrative),
                &obs,
                tick,
                100,
                &mut record,
            )
            .unwrap(),
        );
    }
    record.external_answers = agency.answers.recorded();
    let live_in_run = agency.live_calls.get();
    let host_input = record
        .entries
        .iter()
        .position(|e| matches!(e, RunEntry::Input(i) if i.call == "report_outcome"))
        .expect("the host's input is in the record");
    match &record.entries[host_input] {
        RunEntry::Input(i) => {
            assert!(after_report.is_some());
            assert_eq!(
                i.component_hashes.get("agency"),
                after_report.as_ref(),
                "the agency's state after the input is kept with it"
            );
            assert!(world_after_report.is_some());
            assert_eq!(
                i.world_hash, world_after_report,
                "the world's hash after the input is kept with it"
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        RunRecord::from_value(&record.to_value()).unwrap(),
        record,
        "the record is data and reads back as itself"
    );
    // A host input is named once: NEXUS's own names are refused for it.
    for reserved in ["submit", "hand_off", "presentation", ""] {
        let e = comp
            .input_recorded(
                reserved,
                Value::Null,
                Value::Null,
                &world,
                None,
                &mut record.clone(),
            )
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidSchema, "{reserved:?}");
    }

    // The host's own composition, restored where the record began (as a session load restores it).
    let restored = || {
        let mut c = Composition::new("sess:host", &slots(), &[&start_world]).unwrap();
        c.restore(&start_coordinator).unwrap();
        c
    };
    let (mut comp_b, mut world_b, mut agency_b) =
        (restored(), start_world.branch(), start_agency.clone());
    let replayed = host_replay(&record, &mut comp_b, &mut world_b, &mut agency_b)
        .expect("the replay follows the record");
    assert_eq!(replayed, reports, "each step's report is the run's");
    assert_eq!(world_b, world, "the same world");
    assert_eq!(
        agency_b.state_hash(),
        agency.state_hash(),
        "the same agency"
    );
    assert_eq!(
        comp_b.checkpoint().get("state_hash"),
        comp.checkpoint().get("state_hash"),
        "the same coordinator"
    );
    assert_eq!(
        agency.live_calls.get(),
        live_in_run,
        "no decision provider was called live"
    );

    // The host's input changed in the record: the replay gives it again as recorded now, and the first divergence is
    // at that input, in the agency, named.
    let mut changed = record.clone();
    if let RunEntry::Input(i) = &mut changed.entries[host_input] {
        i.args = Value::map([
            ("operation_id", "host:task:5".into()),
            ("status", "failed".into()),
        ]);
    }
    let d = host_replay(
        &changed,
        &mut restored(),
        &mut start_world.branch(),
        &mut start_agency.clone(),
    )
    .expect_err("a changed host input diverges");
    assert_eq!(
        (d.entry, d.report.component.as_str(), d.input.as_deref()),
        (
            Some(host_input),
            "agency",
            Some("report_outcome host:task:5")
        ),
        "{d:?}"
    );
    assert_eq!(d.report.tick, 4, "where the coordinator stood");

    // A host that gives another input than the record's at that point diverges there too.
    let mut replay = restored();
    let mut agency_c = start_agency.clone();
    agency_c.answers = nexus::record::ExternalAnswers::replaying(&record.external_answers);
    let mut world_c = start_world.branch();
    let mut r = replay
        .replay_begin(
            &record,
            &world_c,
            Some(&agency_c),
            &versions(),
            &Value::Null,
        )
        .unwrap()
        .unwrap();
    let answers = agency_c.answers.clone();
    let step = r
        .step(
            &mut replay,
            &mut world_c,
            Some(&mut agency_c),
            None,
            Some(&answers),
        )
        .unwrap();
    assert!(step.divergence.is_none() && step.result.is_ok());
    let d = r
        .host_input(
            &replay,
            "observation_demand",
            &Value::Null,
            Value::Null,
            &world_c,
            Some(&agency_c),
        )
        .unwrap()
        .expect("another input than the record's");
    assert_eq!(
        (d.entry, d.report.component.as_str(), d.input.as_deref()),
        (Some(host_input), "input", Some("observation_demand")),
        "{d:?}"
    );

    // A composition that does not stand where the record began does not start.
    let mut elsewhere = restored();
    elsewhere.wake(ScheduledPart::Agency, "elsewhere");
    let d = elsewhere
        .replay_begin(
            &record,
            &start_world,
            Some(&start_agency),
            &versions(),
            &Value::Null,
        )
        .unwrap()
        .err()
        .expect("another coordinator");
    assert_eq!(
        (d.entry, d.report.component.as_str()),
        (None, "coordinator")
    );

    // NEXUS's replay of a whole record, with no host to give the host's own inputs, refuses it before running anything.
    let parts = nexus::record::ReplayParts {
        agency: None,
        narrative: None,
        answers: None,
    };
    let e = Composition::replay_with(
        &record,
        &slots(),
        &mut start_world.branch(),
        parts,
        &versions(),
        &Value::Null,
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Unsupported, "{e:?}");
    assert!(e.message.contains("report_outcome"), "{}", e.message);
}

/// Replays `record` on the host's own composition step by step with the record's agency answers, the host giving its
/// own scheduling again before each step (`schedule(comp, target_tick)`), as a host session does. Returns the reports,
/// or the first divergence.
fn host_replay_scheduled(
    record: &RunRecord,
    comp: &mut Composition,
    world: &mut BranchableWorld,
    mut schedule: impl FnMut(&mut Composition, Tick),
) -> std::result::Result<Vec<TickReport>, Divergence> {
    let mut replay = comp
        .replay_begin(record, world, None, &versions(), &Value::Null)
        .unwrap()?;
    let mut reports = Vec::new();
    while let Some((_, entry)) = replay.peek() {
        match entry {
            RunEntry::Step(s) => {
                schedule(comp, s.target_tick);
                let step = replay.step(comp, world, None, None, None).unwrap();
                if let Some(d) = step.divergence {
                    assert!(
                        step.result.is_err(),
                        "a step whose scheduling diverged is not stepped"
                    );
                    return Err(d);
                }
                reports.push(step.result.expect("a committed step"));
            }
            RunEntry::Input(_) => {
                if let Some(d) = replay.input(comp, world).unwrap() {
                    return Err(d);
                }
            }
        }
    }
    match replay.finish(comp, None).unwrap() {
        Some(d) => Err(d),
        None => Ok(reports),
    }
}

#[test]
fn nx03_a_host_replay_reports_a_scheduling_input_the_host_left_out_or_added_as_the_first_divergence(
) {
    // NX-03 correction: "Record nondeterministic inputs that affect replay"; NEXUS 19: "Record accepted inputs ... and
    // scheduling order ... Report the first divergent component, frontier, event, and input". A host that replays its
    // own record on its own composition (`replay_begin`, `Replay::step`) gives its scheduling inputs again itself (its
    // intervals, its wakes): the replay compares what the host set with what the record holds before each step and
    // reports a wake left out, or one the run did not have, as the first divergence at that step, naming the
    // scheduling and the part, without stepping. The record-driven replay (`replay_with`, `replay`) sets the
    // scheduling from the record, as before.
    let obs = Observer::unrestricted("coord");
    let mut world = BranchableWorld::new("world:1");
    let mut comp = Composition::new("sess:sched", &slots(), &[&world]).unwrap();
    comp.coordinator.register_clock("host:clock");
    comp.set_schedule(ScheduledPart::Agency, PartSchedule::every(10).unwrap());
    let mut agency = ProviderAgency::new();
    comp.step_tick_as(
        "host:clock",
        &mut world,
        Some(&mut agency),
        None,
        &obs,
        1,
        100,
    )
    .unwrap();
    let (start_world, start_coordinator) = (world.branch(), comp.checkpoint());
    let mut record = comp.begin_run(&world, versions(), Value::Null).unwrap();
    let mut reports = Vec::new();
    for tick in 2..=4 {
        if tick == 3 {
            comp.wake(ScheduledPart::Agency, "host:look");
        }
        reports.push(
            comp.step_tick_recorded(
                Some("host:clock"),
                &mut world,
                Some(&mut agency),
                None,
                &obs,
                tick,
                100,
                &mut record,
            )
            .unwrap(),
        );
    }
    let agency_runs: Vec<Tick> = record
        .entries
        .iter()
        .filter_map(|e| match e {
            RunEntry::Step(s)
                if matches!(
                    s.outcome,
                    StepOutcome::Committed {
                        agency_ran: true,
                        ..
                    }
                ) =>
            {
                Some(s.target_tick)
            }
            _ => None,
        })
        .collect();
    assert_eq!(agency_runs, vec![3], "the woken agency ran at tick 3 only");

    let restored = || {
        let mut c = Composition::new("sess:sched", &slots(), &[&start_world]).unwrap();
        c.restore(&start_coordinator).unwrap();
        c
    };
    let step_index = |target: Tick| {
        record
            .entries
            .iter()
            .position(|e| matches!(e, RunEntry::Step(s) if s.target_tick == target))
            .unwrap()
    };
    let interval = |c: &mut Composition| {
        c.set_schedule(ScheduledPart::Agency, PartSchedule::every(10).unwrap())
    };

    // The host gives its scheduling as the run had it: the replay follows the record.
    let replayed = host_replay_scheduled(
        &record,
        &mut restored(),
        &mut start_world.branch(),
        |c, t| {
            interval(c);
            if t == 3 {
                c.wake(ScheduledPart::Agency, "host:look");
            }
        },
    );
    assert_eq!(
        replayed.map_err(|d| d.report),
        Ok(reports.clone()),
        "a faithful host replay"
    );

    // The host leaves out the wake it gave before tick 3: the first divergence is at that step, the scheduling's wakes,
    // the agency's.
    let mut world_b = start_world.branch();
    let d = host_replay_scheduled(&record, &mut restored(), &mut world_b, |c, _| interval(c))
        .expect_err("a wake left out diverges");
    assert_eq!(
        (
            d.entry,
            d.report.tick,
            d.report.component.as_str(),
            d.input.as_deref()
        ),
        (Some(step_index(3)), 3, "scheduling", Some("wakes agency")),
        "{d:?}"
    );
    assert_eq!(
        d.report.expected,
        nexus::json::encode(&Value::List(vec!["host:look".into()]))
    );
    assert_eq!(
        d.report.actual,
        nexus::json::encode(&Value::Null),
        "the replaying host owed the agency no wake"
    );
    assert_eq!(world_b.tick, 2, "the diverging step was not stepped");

    // The host gives the wake, and an extra one before tick 4 that the run did not have: the first divergence is there.
    let d = host_replay_scheduled(
        &record,
        &mut restored(),
        &mut start_world.branch(),
        |c, t| {
            interval(c);
            if t == 3 {
                c.wake(ScheduledPart::Agency, "host:look");
            }
            if t == 4 {
                c.wake(ScheduledPart::Agency, "host:extra");
            }
        },
    )
    .expect_err("a wake the run did not have diverges");
    assert_eq!(
        (
            d.entry,
            d.report.tick,
            d.report.component.as_str(),
            d.input.as_deref()
        ),
        (Some(step_index(4)), 4, "scheduling", Some("wakes agency")),
        "{d:?}"
    );
    assert_eq!(
        d.report.actual,
        nexus::json::encode(&Value::List(vec!["host:extra".into()]))
    );

    // A host that does not set its interval again (the host's configuration, not in the coordinator's checkpoint)
    // diverges at the first step, at the agency's interval.
    let d = host_replay_scheduled(
        &record,
        &mut restored(),
        &mut start_world.branch(),
        |_, _| {},
    )
    .expect_err("an interval left out diverges");
    assert_eq!(
        (d.entry, d.report.component.as_str(), d.input.as_deref()),
        (Some(step_index(2)), "scheduling", Some("schedules agency")),
        "{d:?}"
    );

    // The record-driven replay sets the scheduling from the record: no host gives it, and it follows the record.
    let replayed = Composition::replay(
        &record,
        &slots(),
        &mut start_world.branch(),
        None,
        &versions(),
        &Value::Null,
    )
    .unwrap();
    assert_eq!(
        replayed.map_err(|d| d.report),
        Ok(reports),
        "the record-driven replay sets the recorded scheduling"
    );
}

/// Fault-injectable world for NX-03.T4 / SYS-08 post-B3 replay verification: supports pre-B3 advance faults, queued
/// vs immediate intents (exercising both B3 post-commit and B4 final-receipt `apply_outcome`), B4 `read_events`
/// faults, B6 `core:register_decision_provider` faults, and B6 routed `world.submit` faults.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PostB3World {
    id: String,
    tick: Tick,
    rev: u64,
    events: Vec<Event>,
    receipts: BTreeMap<String, Receipt>,
    queued: Vec<Intent>,
    partition_epochs: BTreeMap<(String, String), u64>,
    queue_agency_intents: bool,
    fail_advance_once_at: BTreeSet<Tick>,
    failed_advance: BTreeSet<Tick>,
    fail_read_events_at: Option<Tick>,
    fail_read_events_code: ErrorCode,
    fail_register_partition_at: Option<Tick>,
    fail_narrative_submit_at: Option<Tick>,
}

impl PostB3World {
    fn new(id: &str) -> Self {
        PostB3World {
            id: id.into(),
            tick: 0,
            rev: 0,
            events: Vec::new(),
            receipts: BTreeMap::new(),
            queued: Vec::new(),
            partition_epochs: BTreeMap::new(),
            queue_agency_intents: false,
            fail_advance_once_at: BTreeSet::new(),
            failed_advance: BTreeSet::new(),
            fail_read_events_at: None,
            fail_read_events_code: ErrorCode::ProviderUnavailable,
            fail_register_partition_at: None,
            fail_narrative_submit_at: None,
        }
    }

    fn clear_faults(&mut self) {
        self.fail_advance_once_at.clear();
        self.fail_read_events_at = None;
        self.fail_register_partition_at = None;
        self.fail_narrative_submit_at = None;
    }

    fn frontier(&self) -> Frontier {
        Frontier {
            revision: Revision(format!("r{}", self.rev)),
            cursor: self.events.len() as u64,
            tick: self.tick,
        }
    }

    fn emit(
        &mut self,
        event_type: &str,
        actor: Option<String>,
        payload: Value,
        correlation: Option<String>,
    ) -> String {
        let seq = (self.events.len() + 1) as u64;
        let event_id = format!("{}:ev:{seq}", self.id);
        self.events.push(Event {
            event_id: event_id.clone(),
            source: self.id.clone(),
            sequence: seq,
            tick: self.tick,
            event_type: event_type.into(),
            actor_id: actor,
            subject_ids: Vec::new(),
            payload,
            cause_event_ids: Vec::new(),
            correlation_id: correlation,
            visibility: nexus::provider::PUBLIC_POLICY.into(),
            schema_version: 1,
        });
        event_id
    }
}

impl Provider for PostB3World {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new(&self.id, "post_b3_world", "0.1.0");
        d.authority_scopes = vec![
            family::ENTITIES.into(),
            family::FACTS.into(),
            family::HISTORY.into(),
        ];
        d.schemas = vec![
            "example:act".into(),
            "example:direct".into(),
            "example:motivate".into(),
            "example:opp".into(),
            nexus::contract::REGISTER_DECISION_PROVIDER_ACTION.into(),
            nexus::contract::REVOKE_DECISION_PROVIDER_ACTION.into(),
        ];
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
    ) -> Result<nexus::provider::EventPage> {
        if self.fail_read_events_at == Some(self.tick) {
            return Err(NexusError::new(
                self.fail_read_events_code,
                format!("read_events failed at tick {}", self.tick),
            ));
        }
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
        Ok(nexus::provider::EventPage {
            frontier: self.frontier(),
            events: events.into_iter().map(Into::into).collect(),
            next_cursor,
        })
    }

    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        if let Some(r) = self.receipts.get(&intent.operation_id) {
            return Ok(r.clone());
        }
        if intent.action_type == nexus::contract::REGISTER_DECISION_PROVIDER_ACTION {
            if self.fail_register_partition_at == Some(self.tick) {
                return Err(NexusError::new(
                    ErrorCode::ProviderUnavailable,
                    format!("register_decision_provider failed at tick {}", self.tick),
                ));
            }
            let scope = intent
                .parameters
                .get("scope")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let op = intent
                .parameters
                .get("operations")
                .and_then(Value::as_list)
                .and_then(|l| l.first())
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let entry = self.partition_epochs.entry((scope, op)).or_insert(0);
            *entry += 1;
            let epoch = *entry;
            self.rev += 1;
            let mut r = Receipt::new(&intent.operation_id, Status::Completed);
            r.authority_revision = Some(format!("epoch:{epoch}"));
            self.receipts.insert(intent.operation_id.clone(), r.clone());
            return Ok(r);
        }
        if intent.action_type == "example:opp" && self.fail_narrative_submit_at == Some(self.tick) {
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                format!("b6 world.submit failed at tick {}", self.tick),
            ));
        }
        if self.queue_agency_intents && intent.action_type == "example:act" {
            self.queued.push(intent.clone());
            let r = Receipt::new(&intent.operation_id, Status::Queued);
            self.receipts.insert(intent.operation_id.clone(), r.clone());
            return Ok(r);
        }
        self.rev += 1;
        let event_id = self.emit(
            &intent.action_type,
            intent.actor_ref.clone(),
            intent.parameters.clone(),
            Some(intent.operation_id.clone()),
        );
        let mut r = Receipt::new(&intent.operation_id, Status::Completed);
        r.authority_revision = Some(format!("r{}", self.rev));
        r.event_refs = vec![event_id];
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

impl Advance for PostB3World {
    fn advance_to(&mut self, target: Tick, _budget: usize) -> Result<Frontier> {
        if self.fail_advance_once_at.contains(&target) && self.failed_advance.insert(target) {
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                format!("advance_to failed at tick {target}"),
            ));
        }
        self.tick = target;
        self.rev += 1;
        let queued = std::mem::take(&mut self.queued);
        for intent in queued {
            let event_id = self.emit(
                &intent.action_type,
                intent.actor_ref.clone(),
                intent.parameters.clone(),
                Some(intent.operation_id.clone()),
            );
            let mut r = Receipt::new(&intent.operation_id, Status::Completed);
            r.authority_revision = Some(format!("r{}", self.rev));
            r.event_refs = vec![event_id];
            self.receipts.insert(intent.operation_id, r);
        }
        if self.events.last().map(|e| e.tick) != Some(target) {
            self.emit(
                "world:tick",
                None,
                Value::map([("tick", target.into())]),
                None,
            );
        }
        Ok(self.frontier())
    }
}

impl Checkpoint for PostB3World {
    fn state_hash(&self) -> String {
        nexus::json::hash(&self.export_checkpoint().unwrap())
    }

    fn export_checkpoint(&self) -> Result<Value> {
        let partitions = Value::Map(
            self.partition_epochs
                .iter()
                .map(|((s, o), e)| (format!("{s}#{o}").into(), (*e as i64).into()))
                .collect(),
        );
        Ok(Value::map([
            ("tick", self.tick.into()),
            ("rev", (self.rev as i64).into()),
            (
                "events",
                Value::List(self.events.iter().map(Event::to_value).collect()),
            ),
            (
                "failed_advance",
                Value::List(self.failed_advance.iter().map(|t| (*t).into()).collect()),
            ),
            ("partitions", partitions),
        ]))
    }

    fn restore_checkpoint(&mut self, _checkpoint: &Value) -> Result<()> {
        Ok(())
    }
}

/// Fault-injectable live agency backed by `ExternalAnswers` (verifying live dispatch disabled on replay) that can
/// inject deterministic one-shot failures at `commit_decisions`, `observe_events`, `apply_outcome` (either immediate
/// B3 or terminal B4), and B6 `narrative_request`.
#[derive(Clone)]
struct PostB3Agency {
    answers: nexus::record::ExternalAnswers,
    live_calls: std::rc::Rc<std::cell::Cell<usize>>,
    committed: Vec<String>,
    aborted: Vec<String>,
    observed: Vec<String>,
    outcomes: Vec<(String, String)>,
    narrative_seen: Vec<String>,
    fail_commit_at_tx: Option<String>,
    fail_observe_at_tick: Option<Tick>,
    fail_apply_terminal_at_op: Option<String>,
    fail_narrative_request_at_req: Option<String>,
}

impl PostB3Agency {
    fn new() -> Self {
        PostB3Agency {
            answers: nexus::record::ExternalAnswers::recording(),
            live_calls: std::rc::Rc::new(std::cell::Cell::new(0)),
            committed: Vec::new(),
            aborted: Vec::new(),
            observed: Vec::new(),
            outcomes: Vec::new(),
            narrative_seen: Vec::new(),
            fail_commit_at_tx: None,
            fail_observe_at_tick: None,
            fail_apply_terminal_at_op: None,
            fail_narrative_request_at_req: None,
        }
    }

    fn clear_faults(&mut self) {
        self.fail_commit_at_tx = None;
        self.fail_observe_at_tick = None;
        self.fail_apply_terminal_at_op = None;
        self.fail_narrative_request_at_req = None;
    }
}

impl DecisionCollector for PostB3Agency {
    fn collect_decisions(
        &mut self,
        tx_id: &str,
        tick: Tick,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        let req = Value::map([
            ("tick", tick.into()),
            ("observed", (self.observed.len() as i64).into()),
        ]);
        let action = self.answers.ask("provider:postb3", &req, || {
            self.live_calls.set(self.live_calls.get() + 1);
            Ok("example:act".into())
        })?;
        let tx = tx_id.rsplit(':').next().unwrap_or(tx_id);
        Ok(vec![Intent {
            operation_id: format!("op:{tx}"),
            issuer_id: "agency:1".into(),
            actor_ref: Some("actor:1".into()),
            action_type: action.as_str().unwrap_or("example:act").into(),
            schema_version: 1,
            effective_tick: Some(tick),
            expected_revisions: BTreeMap::new(),
            execution_epoch: None,
            parameters: Value::map([("tick", tick.into())]),
        }])
    }

    fn commit_decisions(&mut self, tx_id: &str) -> Result<()> {
        if self.fail_commit_at_tx.as_deref() == Some(tx_id) {
            self.fail_commit_at_tx = None;
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                format!("commit_decisions failed for {tx_id}"),
            ));
        }
        self.committed.push(tx_id.into());
        Ok(())
    }

    fn abort_decisions(&mut self, tx_id: &str) -> Result<()> {
        self.aborted.push(tx_id.into());
        Ok(())
    }

    fn observe_events(&mut self, events: &[nexus::Shared<Event>]) -> Result<()> {
        if let Some(t) = self.fail_observe_at_tick {
            if events.iter().any(|e| e.tick == t) {
                self.fail_observe_at_tick = None;
                return Err(NexusError::new(
                    ErrorCode::ProviderUnavailable,
                    format!("observe_events failed at tick {t}"),
                ));
            }
        }
        self.observed
            .extend(events.iter().map(|e| e.event_id.clone()));
        Ok(())
    }

    fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
        if receipt.status.is_terminal()
            && self.fail_apply_terminal_at_op.as_deref() == Some(receipt.operation_id.as_str())
        {
            self.fail_apply_terminal_at_op = None;
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                format!("apply_outcome failed for {}", receipt.operation_id),
            ));
        }
        self.outcomes
            .push((receipt.operation_id.clone(), receipt.status.as_str().into()));
        Ok(())
    }

    fn narrative_request(&mut self, req: &NarrativeRequest) -> Result<InterventionDecision> {
        if self.fail_narrative_request_at_req.as_deref() == Some(req.request_id.as_str()) {
            self.fail_narrative_request_at_req = None;
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                format!("narrative_request failed for {}", req.request_id),
            ));
        }
        self.narrative_seen.push(req.request_id.clone());
        Ok(InterventionDecision::Accept)
    }

    fn state_hash(&self) -> Option<String> {
        Some(nexus::json::hash(&Value::map([
            (
                "committed",
                Value::List(self.committed.iter().map(|s| s.as_str().into()).collect()),
            ),
            (
                "aborted",
                Value::List(self.aborted.iter().map(|s| s.as_str().into()).collect()),
            ),
            (
                "observed",
                Value::List(self.observed.iter().map(|s| s.as_str().into()).collect()),
            ),
            (
                "outcomes",
                Value::List(
                    self.outcomes
                        .iter()
                        .map(|(o, s)| {
                            Value::map([("op", o.as_str().into()), ("status", s.as_str().into())])
                        })
                        .collect(),
                ),
            ),
            (
                "narrative_seen",
                Value::List(
                    self.narrative_seen
                        .iter()
                        .map(|s| s.as_str().into())
                        .collect(),
                ),
            ),
        ])))
    }
}

/// Fault-injectable narrative runner for B5 `run_epoch` and B6 (`register_decision_provider`, `submit`,
/// `pending_requests`, `narrative_request`) post-B3 replay verification.
#[derive(Clone, Default)]
struct PostB3Narrative {
    pending: Vec<Value>,
    emit_on_tick: Option<(Tick, Value)>,
    inputs: Vec<(String, String, Value)>,
    fail_epoch_at_tick: Option<Tick>,
    fail_submit_input_once: bool,
}

impl PostB3Narrative {
    fn clear_faults(&mut self) {
        self.fail_epoch_at_tick = None;
        self.fail_submit_input_once = false;
    }
}

impl NarrativeRunner for PostB3Narrative {
    fn run_epoch(
        &mut self,
        world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Value> {
        let tick = world.get_frontier(nexus::journal::WORLD)?.tick;
        if self.fail_epoch_at_tick == Some(tick) {
            self.fail_epoch_at_tick = None;
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                format!("run_epoch failed at tick {tick}"),
            ));
        }
        if let Some((at, req)) = &self.emit_on_tick {
            if *at == tick {
                self.pending.push(req.clone());
            }
        }
        Ok(Value::map([
            ("tick", tick.into()),
            ("pending", (self.pending.len() as i64).into()),
        ]))
    }

    fn pending_requests(&self) -> Vec<Value> {
        self.pending.clone()
    }

    fn submit_narrative_input(
        &mut self,
        operation_id: &str,
        input_type: &str,
        payload: Value,
    ) -> Result<Receipt> {
        if input_type == nexus::contract::INPUT_RECORD_TASK_RESULT && self.fail_submit_input_once {
            self.fail_submit_input_once = false;
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                format!("submit_narrative_input failed for {operation_id}"),
            ));
        }
        if input_type == nexus::contract::INPUT_RECORD_TASK_RESULT {
            if let Some(req_id) = payload.get("request_id").and_then(Value::as_str) {
                self.pending
                    .retain(|p| p.get("request_id").and_then(Value::as_str) != Some(req_id));
            }
        }
        self.inputs
            .push((operation_id.into(), input_type.into(), payload));
        Ok(Receipt::new(operation_id, Status::Completed))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PostB3Case {
    B4ReadEvents,
    B3CommitDecisions,
    B4ObserveEvents,
    B3ApplyOutcome,
    B4ApplyOutcome,
    B4SubmitNarrativeInput,
    B5RunEpoch,
    B6RegisterDecisionProvider,
    B6SubmitFailedStep,
    B6PendingRequests,
    B6NarrativeRequest,
}

impl PostB3Case {
    const ALL: [PostB3Case; 11] = [
        PostB3Case::B4ReadEvents,
        PostB3Case::B3CommitDecisions,
        PostB3Case::B4ObserveEvents,
        PostB3Case::B3ApplyOutcome,
        PostB3Case::B4ApplyOutcome,
        PostB3Case::B4SubmitNarrativeInput,
        PostB3Case::B5RunEpoch,
        PostB3Case::B6RegisterDecisionProvider,
        PostB3Case::B6SubmitFailedStep,
        PostB3Case::B6PendingRequests,
        PostB3Case::B6NarrativeRequest,
    ];
}

struct PostB3Fixture {
    record: RunRecord,
    reports: Vec<TickReport>,
    start_world: PostB3World,
    start_agency: PostB3Agency,
    start_narrative: PostB3Narrative,
    start_coord: Value,
    end_world: PostB3World,
    end_agency: PostB3Agency,
    end_coord: Value,
    live_in_run: usize,
    tick2_frontier: Frontier,
}

fn run_post_b3_fixture(case: PostB3Case) -> PostB3Fixture {
    let obs = Observer::unrestricted("coord");
    let direct_req = Value::map([
        ("request_id", "req:direct".into()),
        ("target_adapter", "world".into()),
        ("action_type", "example:direct".into()),
        ("actor_id", "actor:1".into()),
        ("graph_id", "graph:direct".into()),
        ("parameters", Value::map([("k", 1.into())])),
    ]);
    let opp_req = Value::map([
        ("request_id", "req:opp".into()),
        ("target_adapter", "world".into()),
        ("action_type", "example:opp".into()),
        ("parameters", Value::map([("k", 2.into())])),
    ]);
    let bad_req = Value::map([
        ("request_id", "req:bad".into()),
        ("target_adapter", "world".into()),
        ("action_type", 123.into()),
    ]);
    let mot_req = Value::map([
        ("request_id", "req:mot".into()),
        ("target_adapter", "world".into()),
        ("action_type", "example:motivate".into()),
        ("actor_id", "actor:1".into()),
        ("graph_id", "graph:story".into()),
        ("parameters", Value::map([("k", 3.into())])),
    ]);

    let mut world = PostB3World::new("world:1");
    let mut comp = Composition::new("sess:postb3", &slots(), &[&world]).unwrap();
    comp.coordinator.register_clock("host:clock");
    let mut agency = PostB3Agency::new();
    let mut narrative = PostB3Narrative::default();

    match case {
        PostB3Case::B4ReadEvents => world.fail_read_events_at = Some(2),
        PostB3Case::B3CommitDecisions => agency.fail_commit_at_tx = Some("sess:postb3:tx:2".into()),
        PostB3Case::B4ObserveEvents => agency.fail_observe_at_tick = Some(2),
        PostB3Case::B3ApplyOutcome => agency.fail_apply_terminal_at_op = Some("op:2".into()),
        PostB3Case::B4ApplyOutcome => {
            world.queue_agency_intents = true;
            agency.fail_apply_terminal_at_op = Some("op:2".into());
        }
        PostB3Case::B4SubmitNarrativeInput => {
            // Tick 1 B6 submits `req:opp` to the world (which stays in outstanding_requests); tick 2 B4 delivers
            // its terminal receipt via `submit_narrative_input`, which fails once after B3 commits.
            narrative.emit_on_tick = Some((1, opp_req.clone()));
            narrative.fail_submit_input_once = true;
        }
        PostB3Case::B5RunEpoch => narrative.fail_epoch_at_tick = Some(2),
        PostB3Case::B6RegisterDecisionProvider => {
            comp.assign_execution_authority("example:direct", Some("actor:1"), "graph:direct")
                .unwrap();
            world.fail_register_partition_at = Some(2);
            narrative.emit_on_tick = Some((2, direct_req.clone()));
        }
        PostB3Case::B6SubmitFailedStep => {
            world.fail_narrative_submit_at = Some(2);
            narrative.emit_on_tick = Some((2, opp_req.clone()));
            narrative.fail_submit_input_once = true;
        }
        PostB3Case::B6PendingRequests => {
            narrative.emit_on_tick = Some((2, bad_req.clone()));
            narrative.fail_submit_input_once = true;
        }
        PostB3Case::B6NarrativeRequest => {
            narrative.emit_on_tick = Some((2, mot_req.clone()));
            agency.fail_narrative_request_at_req = Some("req:mot".into());
        }
    }

    let (start_world, start_agency, start_narrative, start_coord) = (
        world.clone(),
        agency.clone(),
        narrative.clone(),
        comp.checkpoint(),
    );
    let mut record = comp
        .begin_run_with(&world, Some(&agency), versions(), Value::Null)
        .unwrap();
    let mut reports = Vec::new();
    // Tick 1: clean successful tick before the fault.
    reports.push(
        comp.step_tick_recorded(
            Some("host:clock"),
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            1,
            100,
            &mut record,
        )
        .unwrap(),
    );
    // Tick 2: world commits at B3, then the designated post-B3 barrier fails.
    let err = comp
        .step_tick_recorded(
            Some("host:clock"),
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            2,
            100,
            &mut record,
        )
        .expect_err(&format!("{case:?}: tick 2 must fail post-B3"));
    assert_eq!(
        err.code,
        ErrorCode::ProviderUnavailable,
        "{case:?}: {err:?}"
    );
    assert_eq!(
        world.tick, 2,
        "{case:?}: world committed B3 before the post-B3 failure"
    );
    let tick2_frontier = world.frontier();
    // Tick 3: recovery tick; Tick 4: subsequent clean successful tick.
    reports.push(
        comp.step_tick_recorded(
            Some("host:clock"),
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            3,
            100,
            &mut record,
        )
        .unwrap(),
    );
    reports.push(
        comp.step_tick_recorded(
            Some("host:clock"),
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            4,
            100,
            &mut record,
        )
        .unwrap(),
    );
    record.external_answers = agency.answers.recorded();
    let live_in_run = agency.live_calls.get();
    let end_coord = comp.checkpoint();
    PostB3Fixture {
        record,
        reports,
        start_world,
        start_agency,
        start_narrative,
        start_coord,
        end_world: world,
        end_agency: agency,
        end_coord,
        live_in_run,
        tick2_frontier,
    }
}

fn replay_via_step(
    record: &RunRecord,
    start_coord: &Value,
    world: &mut PostB3World,
    agency: &mut PostB3Agency,
    narrative: &mut PostB3Narrative,
) -> std::result::Result<(Vec<TickReport>, usize, Value), Divergence> {
    let mut comp = Composition::new("sess:postb3", &slots(), &[&*world]).unwrap();
    comp.restore(start_coord).unwrap();
    agency.answers = nexus::record::ExternalAnswers::replaying(&record.external_answers);
    let ext = agency.answers.clone();
    let mut replay = comp
        .replay_begin(record, world, Some(&*agency), &versions(), &Value::Null)
        .unwrap()?;
    let mut reports = Vec::new();
    let mut failed = 0usize;
    while let Some((_, _)) = replay.peek() {
        let stepped = replay
            .step(
                &mut comp,
                world,
                Some(&mut *agency),
                Some(&mut *narrative),
                Some(&ext),
            )
            .unwrap();
        if let Some(d) = stepped.divergence {
            return Err(d);
        }
        match stepped.result {
            Ok(rep) => reports.push(rep),
            Err(_) => failed += 1,
        }
    }
    if let Some(d) = replay.finish(&comp, Some(&ext)).unwrap() {
        return Err(d);
    }
    Ok((reports, failed, comp.checkpoint()))
}

#[test]
fn nx03_t4_sys08_post_b3_barrier_failures_replay_identically_across_every_barrier_and_api() {
    // NX-03.T4 + SYS-08 + NEXUS §19 / I-18: a tick in which the world commits at B3 and then fails at a post-B3
    // barrier (B3/B4 commit_decisions, apply_outcome, B4 read_events, observe_events, final-receipt apply_outcome,
    // submit_narrative_input, B5 run_epoch, B6 register_decision_provider, submit, pending_requests,
    // narrative_request) records `world_frontier: Some(f)` on `StepOutcome::Failed` (RunRecord format version 2),
    // replays identically through `Composition::replay`, `Composition::replay_with`, and `Composition::replay_begin` +
    // `Replay::step` when the same fault recurs at the same frontier, and reports the first divergence at that step
    // when the fault does not recur. Unchanged successful ticks (and B6 `world.submit` failures handled as committed
    // task failures) stay identical.
    for case in PostB3Case::ALL {
        let fx = run_post_b3_fixture(case);

        // Serialized RunRecord uses RUN_RECORD_VERSION (2), persists `world_frontier` on the post-B3 failed step, and
        // round-trips identically through canonical JSON.
        let encoded_val = fx.record.to_value();
        assert_eq!(
            encoded_val.get("version").and_then(Value::as_int),
            Some(nexus::record::RUN_RECORD_VERSION),
            "{case:?}: format version 2"
        );
        let step2_val = &encoded_val.get("entries").and_then(Value::as_list).unwrap()[1];
        assert_eq!(
            step2_val
                .get("outcome")
                .and_then(|o| o.get("world_frontier")),
            Some(&fx.tick2_frontier.to_value()),
            "{case:?}: serialized failed step carries the B3 committed world_frontier"
        );
        let restored =
            RunRecord::from_value(&nexus::json::parse(&nexus::json::encode(&encoded_val)).unwrap())
                .unwrap();
        assert_eq!(
            restored, fx.record,
            "{case:?}: RunRecord round-trips losslessly"
        );
        match &restored.entries[1] {
            RunEntry::Step(s) => match &s.outcome {
                StepOutcome::Failed {
                    code,
                    world_frontier,
                    ..
                } => {
                    assert_eq!(*code, ErrorCode::ProviderUnavailable, "{case:?}");
                    assert_eq!(
                        world_frontier.as_ref(),
                        Some(&fx.tick2_frontier),
                        "{case:?}: in-memory frontier matches B3 commit"
                    );
                }
                other => panic!("{case:?}: expected Failed at entry 1, got {other:?}"),
            },
            other => panic!("{case:?}: expected Step at entry 1, got {other:?}"),
        }

        // 1. Composition::replay (recorded collector + recorded narrative, live dispatch disabled).
        let mut world_r1 = fx.start_world.clone();
        let replayed = Composition::replay(
            &restored,
            &slots(),
            &mut world_r1,
            None,
            &versions(),
            &Value::Null,
        )
        .unwrap()
        .unwrap_or_else(|d| {
            panic!("{case:?}: Composition::replay reported spurious divergence: {d:?}")
        });
        assert_eq!(
            replayed, fx.reports,
            "{case:?}: Composition::replay reports"
        );
        assert_eq!(
            world_r1.state_hash(),
            fx.end_world.state_hash(),
            "{case:?}: Composition::replay final world hash"
        );

        // 2. Composition::replay_with (live agency with ExternalAnswers + live narrative branch).
        let mut world_r2 = fx.start_world.clone();
        let mut agency_r2 = fx.start_agency.clone();
        agency_r2.answers = nexus::record::ExternalAnswers::replaying(&restored.external_answers);
        let ext_r2 = agency_r2.answers.clone();
        let mut nar_r2 = fx.start_narrative.clone();
        let parts = nexus::record::ReplayParts {
            agency: Some(&mut agency_r2),
            narrative: Some(&mut nar_r2),
            answers: Some(&ext_r2),
        };
        let replayed_live = Composition::replay_with(
            &restored,
            &slots(),
            &mut world_r2,
            parts,
            &versions(),
            &Value::Null,
        )
        .unwrap()
        .unwrap_or_else(|d| {
            panic!("{case:?}: Composition::replay_with reported spurious divergence: {d:?}")
        });
        assert_eq!(
            replayed_live, fx.reports,
            "{case:?}: Composition::replay_with reports"
        );
        assert_eq!(
            world_r2.state_hash(),
            fx.end_world.state_hash(),
            "{case:?}: replay_with world hash"
        );
        assert_eq!(
            agency_r2.state_hash(),
            fx.end_agency.state_hash(),
            "{case:?}: replay_with agency hash"
        );
        assert_eq!(
            fx.end_agency.live_calls.get(),
            fx.live_in_run,
            "{case:?}: live dispatch disabled on replay_with"
        );

        // 3. Composition::replay_begin + Replay::step + Replay::finish (host-driven replay).
        let mut world_r3 = fx.start_world.clone();
        let mut agency_r3 = fx.start_agency.clone();
        let mut nar_r3 = fx.start_narrative.clone();
        let (host_reports, failed_replayed, coord_r3) = replay_via_step(
            &restored,
            &fx.start_coord,
            &mut world_r3,
            &mut agency_r3,
            &mut nar_r3,
        )
        .unwrap_or_else(|d| panic!("{case:?}: Replay::step reported spurious divergence: {d:?}"));
        assert_eq!(
            failed_replayed, 1,
            "{case:?}: exactly one failed step replayed"
        );
        assert_eq!(host_reports, fx.reports, "{case:?}: Replay::step reports");
        assert_eq!(
            world_r3.state_hash(),
            fx.end_world.state_hash(),
            "{case:?}: Replay::step world hash"
        );
        assert_eq!(
            agency_r3.state_hash(),
            fx.end_agency.state_hash(),
            "{case:?}: Replay::step agency hash"
        );
        assert_eq!(
            coord_r3.get("state_hash"),
            fx.end_coord.get("state_hash"),
            "{case:?}: Replay::step coordinator hash"
        );

        // 4. Negative case (replay_with): when the fault does not recur on replay, first divergence is at tick 2 (entry 1).
        let mut world_nf = fx.start_world.clone();
        world_nf.clear_faults();
        let mut agency_nf = fx.start_agency.clone();
        agency_nf.clear_faults();
        agency_nf.answers = nexus::record::ExternalAnswers::replaying(&restored.external_answers);
        let ext_nf = agency_nf.answers.clone();
        let mut nar_nf = fx.start_narrative.clone();
        nar_nf.clear_faults();
        let parts_nf = nexus::record::ReplayParts {
            agency: Some(&mut agency_nf),
            narrative: Some(&mut nar_nf),
            answers: Some(&ext_nf),
        };
        let d = Composition::replay_with(
            &restored,
            &slots(),
            &mut world_nf,
            parts_nf,
            &versions(),
            &Value::Null,
        )
        .unwrap()
        .expect_err(&format!(
            "{case:?}: replay_with with suppressed fault must diverge at tick 2"
        ));
        assert_eq!(
            (d.entry, d.report.tick),
            (Some(1), 2),
            "{case:?}: replay_with divergence at tick 2 entry 1: {d:?}"
        );
        assert_eq!(
            d.expected_frontier.as_ref(),
            Some(&fx.tick2_frontier),
            "{case:?}: expected_frontier reported"
        );
        assert_eq!(
            d.actual_frontier.as_ref(),
            Some(&fx.tick2_frontier),
            "{case:?}: actual_frontier reported"
        );

        // 5. Negative case (Replay::step): host-driven replay with fault suppressed also diverges at tick 2 (entry 1).
        let mut world_nf2 = fx.start_world.clone();
        world_nf2.clear_faults();
        let mut agency_nf2 = fx.start_agency.clone();
        agency_nf2.clear_faults();
        let mut nar_nf2 = fx.start_narrative.clone();
        nar_nf2.clear_faults();
        let d_step = replay_via_step(
            &restored,
            &fx.start_coord,
            &mut world_nf2,
            &mut agency_nf2,
            &mut nar_nf2,
        )
        .expect_err(&format!(
            "{case:?}: Replay::step with suppressed fault must diverge at tick 2"
        ));
        assert_eq!(
            (d_step.entry, d_step.report.tick),
            (Some(1), 2),
            "{case:?}: Replay::step divergence at tick 2 entry 1: {d_step:?}"
        );

        // 6. Negative case (Composition::replay): world-originated faults suppressed on the world branch (and B5
        //    fault suppressed on a live narrative branch) diverge at tick 2 (entry 1) via Composition::replay too.
        if matches!(
            case,
            PostB3Case::B4ReadEvents
                | PostB3Case::B6RegisterDecisionProvider
                | PostB3Case::B6SubmitFailedStep
        ) {
            let mut world_nf3 = fx.start_world.clone();
            world_nf3.clear_faults();
            let d_rep = Composition::replay(
                &restored,
                &slots(),
                &mut world_nf3,
                None,
                &versions(),
                &Value::Null,
            )
            .unwrap()
            .expect_err(&format!(
                "{case:?}: Composition::replay with suppressed world fault must diverge at tick 2"
            ));
            assert_eq!(
                (d_rep.entry, d_rep.report.tick),
                (Some(1), 2),
                "{case:?}: Composition::replay divergence: {d_rep:?}"
            );
        } else if case == PostB3Case::B5RunEpoch {
            let mut world_nf3 = fx.start_world.clone();
            let mut nar_nf3 = fx.start_narrative.clone();
            nar_nf3.clear_faults();
            let d_rep = Composition::replay(&restored, &slots(), &mut world_nf3, Some(&mut nar_nf3), &versions(), &Value::Null)
                .unwrap()
                .expect_err("B5RunEpoch: Composition::replay with suppressed narrative fault must diverge at tick 2");
            assert_eq!(
                (
                    d_rep.entry,
                    d_rep.report.tick,
                    d_rep.report.component.as_str()
                ),
                (Some(1), 2, "step"),
                "{d_rep:?}"
            );
        }
    }

    // Also verify B6 `world.submit` failing when `submit_narrative_input` succeeds (committed step with routed failure)
    // and a clean run with zero faults: both replay identically across all 3 APIs, and suppressing the B6 submit fault
    // diverges at tick 2.
    let obs = Observer::unrestricted("coord");
    let opp_req = Value::map([
        ("request_id", "req:opp_handled".into()),
        ("target_adapter", "world".into()),
        ("action_type", "example:opp".into()),
        ("parameters", Value::map([("k", 9.into())])),
    ]);
    let mut world = PostB3World::new("world:1");
    world.fail_narrative_submit_at = Some(2);
    let mut comp = Composition::new("sess:postb3", &slots(), &[&world]).unwrap();
    comp.coordinator.register_clock("host:clock");
    let mut agency = PostB3Agency::new();
    let mut narrative = PostB3Narrative {
        emit_on_tick: Some((2, opp_req)),
        ..PostB3Narrative::default()
    };
    let (sw, sa, sn, sc) = (
        world.clone(),
        agency.clone(),
        narrative.clone(),
        comp.checkpoint(),
    );
    let mut record = comp
        .begin_run_with(&world, Some(&agency), versions(), Value::Null)
        .unwrap();
    let mut reports = Vec::new();
    for tick in 1..=3 {
        reports.push(
            comp.step_tick_recorded(
                Some("host:clock"),
                &mut world,
                Some(&mut agency),
                Some(&mut narrative),
                &obs,
                tick,
                100,
                &mut record,
            )
            .unwrap(),
        );
    }
    record.external_answers = agency.answers.recorded();
    assert_eq!(
        reports[1].routed_requests[0]
            .get("outcome")
            .and_then(Value::as_str),
        Some("PROVIDER_UNAVAILABLE")
    );
    assert_eq!(
        reports[1].routed_requests[0]
            .get("status")
            .and_then(Value::as_str),
        Some("failed")
    );
    assert_eq!(
        Composition::replay(
            &record,
            &slots(),
            &mut sw.clone(),
            None,
            &versions(),
            &Value::Null
        )
        .unwrap()
        .unwrap(),
        reports
    );
    let (step_reps, failed, _) = replay_via_step(
        &record,
        &sc,
        &mut sw.clone(),
        &mut sa.clone(),
        &mut sn.clone(),
    )
    .unwrap();
    assert_eq!((failed, step_reps), (0, reports));
    let mut sw_nf = sw.clone();
    sw_nf.clear_faults();
    let d = Composition::replay(
        &record,
        &slots(),
        &mut sw_nf,
        None,
        &versions(),
        &Value::Null,
    )
    .unwrap()
    .expect_err("suppressed B6 submit fault diverges");
    assert_eq!(
        (d.entry, d.report.tick, d.report.component.as_str()),
        (Some(1), 2, "world"),
        "{d:?}"
    );

    // Unchanged clean successful ticks (no faults at all): version 2, replays identically across all 3 APIs.
    let mut clean_w = PostB3World::new("world:1");
    let mut clean_c = Composition::new("sess:postb3", &slots(), &[&clean_w]).unwrap();
    clean_c.coordinator.register_clock("host:clock");
    let mut clean_a = PostB3Agency::new();
    let mut clean_n = PostB3Narrative::default();
    let (cw0, ca0, cn0, cc0) = (
        clean_w.clone(),
        clean_a.clone(),
        clean_n.clone(),
        clean_c.checkpoint(),
    );
    let mut clean_rec = clean_c
        .begin_run_with(&clean_w, Some(&clean_a), versions(), Value::Null)
        .unwrap();
    let mut clean_reps = Vec::new();
    for tick in 1..=3 {
        clean_reps.push(
            clean_c
                .step_tick_recorded(
                    Some("host:clock"),
                    &mut clean_w,
                    Some(&mut clean_a),
                    Some(&mut clean_n),
                    &obs,
                    tick,
                    100,
                    &mut clean_rec,
                )
                .unwrap(),
        );
    }
    clean_rec.external_answers = clean_a.answers.recorded();
    assert_eq!(
        clean_rec.to_value().get("version").and_then(Value::as_int),
        Some(nexus::record::RUN_RECORD_VERSION)
    );
    assert_eq!(
        Composition::replay(
            &clean_rec,
            &slots(),
            &mut cw0.clone(),
            None,
            &versions(),
            &Value::Null
        )
        .unwrap()
        .unwrap(),
        clean_reps
    );
    let (clean_step_reps, clean_failed, _) = replay_via_step(
        &clean_rec,
        &cc0,
        &mut cw0.clone(),
        &mut ca0.clone(),
        &mut cn0.clone(),
    )
    .unwrap();
    assert_eq!((clean_failed, clean_step_reps), (0, clean_reps));
}

/// Converts a version 2 `RunRecord` value into the version 1 shape written before `StepOutcome::Failed::world_frontier`
/// existed: sets `"version": 1` and strips `"world_frontier"` from every failed step's `outcome`.
fn downgrade_record_to_v1(record: &RunRecord) -> Value {
    let mut v = record.to_value();
    if let Value::Map(m) = &mut v {
        m.insert("version".into(), 1.into());
        if let Some(Value::List(entries)) = m.get_mut("entries") {
            for e in entries {
                if let Value::Map(em) = e {
                    if let Some(Value::Map(om)) = em.get_mut("outcome") {
                        if om.get("committed").and_then(Value::as_bool) == Some(false) {
                            om.remove("world_frontier");
                        }
                    }
                }
            }
        }
    }
    v
}

#[test]
fn nx03_t4_sys08_run_record_v1_migration_and_version_validation() {
    // GEN-06 + NEXUS §19: RunRecord format version 1 records (written before `StepOutcome::Failed` carried
    // `world_frontier`) are migrated on load by `RunRecord::from_value`: each failed step loads with
    // `world_frontier: None`, and replay compares such a failed step on its failure code and component hashes only
    // without treating `None != Some(f)` as a spurious frontier divergence — while still catching real world-hash,
    // failure-code, pre-B3/post-B3, and suppressed-fault divergences. Re-serializing writes version 2 and remains
    // replayable; unknown versions and malformed `world_frontier` values are rejected with `InvalidSchema`.
    for case in [
        PostB3Case::B4ReadEvents,
        PostB3Case::B6RegisterDecisionProvider,
    ] {
        let fx = run_post_b3_fixture(case);
        let v1_val = downgrade_record_to_v1(&fx.record);
        assert_eq!(v1_val.get("version").and_then(Value::as_int), Some(1));
        let migrated = RunRecord::from_value(&v1_val).expect("version 1 record migrates on load");
        match &migrated.entries[1] {
            RunEntry::Step(s) => match &s.outcome {
                StepOutcome::Failed {
                    code,
                    world_frontier,
                    ..
                } => {
                    assert_eq!(*code, ErrorCode::ProviderUnavailable);
                    assert_eq!(
                        *world_frontier, None,
                        "{case:?}: v1 migrated failed step carries no frontier"
                    );
                }
                other => panic!("{case:?}: expected Failed, got {other:?}"),
            },
            other => panic!("{case:?}: expected Step, got {other:?}"),
        }

        // Faithful replay of the migrated v1 record matches across all 3 NEXUS replay APIs.
        let mut w1 = fx.start_world.clone();
        assert_eq!(
            Composition::replay(
                &migrated,
                &slots(),
                &mut w1,
                None,
                &versions(),
                &Value::Null
            )
            .unwrap()
            .unwrap(),
            fx.reports
        );
        assert_eq!(w1.state_hash(), fx.end_world.state_hash());

        let mut w2 = fx.start_world.clone();
        let mut a2 = fx.start_agency.clone();
        a2.answers = nexus::record::ExternalAnswers::replaying(&migrated.external_answers);
        let ext2 = a2.answers.clone();
        let mut n2 = fx.start_narrative.clone();
        let parts2 = nexus::record::ReplayParts {
            agency: Some(&mut a2),
            narrative: Some(&mut n2),
            answers: Some(&ext2),
        };
        assert_eq!(
            Composition::replay_with(
                &migrated,
                &slots(),
                &mut w2,
                parts2,
                &versions(),
                &Value::Null
            )
            .unwrap()
            .unwrap(),
            fx.reports
        );

        let (reps3, failed3, _) = replay_via_step(
            &migrated,
            &fx.start_coord,
            &mut fx.start_world.clone(),
            &mut fx.start_agency.clone(),
            &mut fx.start_narrative.clone(),
        )
        .unwrap();
        assert_eq!(failed3, 1);
        assert_eq!(reps3, fx.reports);

        // Re-serializing the migrated record writes version 2 (still omitting `world_frontier` on the migrated step)
        // and reloads/replays identically.
        let reserialized = migrated.to_value();
        assert_eq!(
            reserialized.get("version").and_then(Value::as_int),
            Some(nexus::record::RUN_RECORD_VERSION)
        );
        let reloaded = RunRecord::from_value(&reserialized).unwrap();
        assert_eq!(reloaded, migrated);
        assert_eq!(
            Composition::replay(
                &reloaded,
                &slots(),
                &mut fx.start_world.clone(),
                None,
                &versions(),
                &Value::Null
            )
            .unwrap()
            .unwrap(),
            fx.reports
        );

        // Divergent replay of the migrated v1 record: suppressed fault still caught at tick 2.
        let mut w_nf = fx.start_world.clone();
        w_nf.clear_faults();
        let d_nf = Composition::replay(
            &migrated,
            &slots(),
            &mut w_nf,
            None,
            &versions(),
            &Value::Null,
        )
        .unwrap()
        .expect_err("v1 suppressed fault diverges");
        assert_eq!(
            (d_nf.entry, d_nf.report.tick),
            (Some(1), 2),
            "{case:?}: {d_nf:?}"
        );

        // Divergent replay of the migrated v1 record: failing BEFORE B3 instead of after B3 still caught by world hash!
        let mut w_pre = fx.start_world.clone();
        w_pre.clear_faults();
        w_pre.fail_advance_once_at.insert(2);
        let d_pre = Composition::replay(
            &migrated,
            &slots(),
            &mut w_pre,
            None,
            &versions(),
            &Value::Null,
        )
        .unwrap()
        .expect_err("v1 pre-B3 failure instead of post-B3 diverges on world hash");
        assert_eq!(
            (
                d_pre.entry,
                d_pre.report.tick,
                d_pre.report.component.as_str()
            ),
            (Some(1), 2, "world"),
            "{case:?}: {d_pre:?}"
        );
    }

    // Legacy v1 pre-B3 failure record also migrates and replays cleanly, and diverges when B3 spuriously commits.
    let obs = Observer::unrestricted("coord");
    let mut world = PostB3World::new("world:1");
    world.fail_advance_once_at.insert(2);
    let mut comp = Composition::new("sess:postb3", &slots(), &[&world]).unwrap();
    comp.coordinator.register_clock("host:clock");
    let mut agency = PostB3Agency::new();
    let (sw, sa, sc) = (world.clone(), agency.clone(), comp.checkpoint());
    let mut rec = comp
        .begin_run_with(&world, Some(&agency), versions(), Value::Null)
        .unwrap();
    let mut reps = Vec::new();
    reps.push(
        comp.step_tick_recorded(
            Some("host:clock"),
            &mut world,
            Some(&mut agency),
            None,
            &obs,
            1,
            100,
            &mut rec,
        )
        .unwrap(),
    );
    assert_eq!(
        comp.step_tick_recorded(
            Some("host:clock"),
            &mut world,
            Some(&mut agency),
            None,
            &obs,
            2,
            100,
            &mut rec
        )
        .unwrap_err()
        .code,
        ErrorCode::ProviderUnavailable
    );
    reps.push(
        comp.step_tick_recorded(
            Some("host:clock"),
            &mut world,
            Some(&mut agency),
            None,
            &obs,
            2,
            100,
            &mut rec,
        )
        .unwrap(),
    );
    rec.external_answers = agency.answers.recorded();
    let v1_pre = RunRecord::from_value(&downgrade_record_to_v1(&rec)).unwrap();
    assert_eq!(
        Composition::replay(
            &v1_pre,
            &slots(),
            &mut sw.clone(),
            None,
            &versions(),
            &Value::Null
        )
        .unwrap()
        .unwrap(),
        reps
    );
    let mut sw_nf = sw.clone();
    sw_nf.clear_faults();
    let d = Composition::replay(
        &v1_pre,
        &slots(),
        &mut sw_nf,
        None,
        &versions(),
        &Value::Null,
    )
    .unwrap()
    .expect_err("v1 pre-B3 suppressed fault diverges");
    assert_eq!(
        (d.entry, d.report.tick, d.report.component.as_str()),
        (Some(1), 2, "world"),
        "{d:?}"
    );
    let _ = (sa, sc);

    // Unsupported format versions and malformed `world_frontier` on a failed step are refused with InvalidSchema.
    let base = rec.to_value();
    for bad_ver in [
        Value::from(0),
        Value::from(3),
        Value::from("2"),
        Value::Null,
    ] {
        let mut bad = base.clone();
        if let Value::Map(m) = &mut bad {
            m.insert("version".into(), bad_ver);
        }
        assert_eq!(
            RunRecord::from_value(&bad).unwrap_err().code,
            ErrorCode::InvalidSchema
        );
    }
    let mut bad_frontier = base.clone();
    if let Value::Map(m) = &mut bad_frontier {
        if let Some(Value::List(entries)) = m.get_mut("entries") {
            if let Value::Map(em) = &mut entries[1] {
                if let Some(Value::Map(om)) = em.get_mut("outcome") {
                    om.insert("world_frontier".into(), "not-a-frontier".into());
                }
            }
        }
    }
    assert_eq!(
        RunRecord::from_value(&bad_frontier).unwrap_err().code,
        ErrorCode::InvalidSchema
    );
}

#[test]
fn nx03_t4_sys08_v2_failed_step_frontier_and_boundary_divergences() {
    // NEXUS §19, I-18, NX-03.T4, SYS-08: proves `StepOutcome::Failed::world_frontier` is actively enforced in v2
    // records — not ignored — and catches every boundary and frontier divergence accurately:
    // (1) tampered `world_frontier` with identical `world` hash reports `"world"` divergence with both frontiers;
    // (2) post-B3 failure recorded (`world_frontier: Some(f)`) replayed as pre-B3 failure (`trace: None`) reports
    //     `"world"` divergence with `expected_frontier: Some(f), actual_frontier: None`;
    // (3) pre-B3 failure recorded (`world_frontier: None`, omitted in JSON) replayed as B3 commit reports `"world"`
    //     divergence with `expected_frontier: None, actual_frontier: Some(f)`;
    // (4) post-B3 failure replayed at a DIFFERENT barrier with the SAME error code (`B4` -> `B5`) reports divergence
    //     at tick 2 (caught by `"agency"` mismatch in `replay` and `"coordinator"` hash in live replay);
    // (5) post-B3 failure replayed at the SAME barrier with a DIFFERENT error code (`ProviderUnavailable` -> `Internal`)
    //     reports `"step"` divergence with `expected_frontier == actual_frontier == Some(f)`.
    let fx = run_post_b3_fixture(PostB3Case::B4ReadEvents);

    // (1) Tamper ONLY `world_frontier` on the v2 failed step (keep component_hashes["world"] untouched!):
    //     `compare_step` must report a `"world"` divergence with the expected and actual frontiers.
    let mut tampered = fx.record.clone();
    let fake_frontier = Frontier {
        revision: Revision("r999".into()),
        cursor: fx.tick2_frontier.cursor,
        tick: fx.tick2_frontier.tick,
    };
    if let RunEntry::Step(s) = &mut tampered.entries[1] {
        if let StepOutcome::Failed { world_frontier, .. } = &mut s.outcome {
            *world_frontier = Some(fake_frontier.clone());
        }
    }
    let d1 = Composition::replay(
        &tampered,
        &slots(),
        &mut fx.start_world.clone(),
        None,
        &versions(),
        &Value::Null,
    )
    .unwrap()
    .expect_err(
        "tampered world_frontier on v2 failed step must diverge even when world hash matches",
    );
    assert_eq!(
        (d1.entry, d1.report.tick, d1.report.component.as_str()),
        (Some(1), 2, "world"),
        "{d1:?}"
    );
    assert_eq!(d1.expected_frontier.as_ref(), Some(&fake_frontier));
    assert_eq!(d1.actual_frontier.as_ref(), Some(&fx.tick2_frontier));
    let d1_step = replay_via_step(
        &tampered,
        &fx.start_coord,
        &mut fx.start_world.clone(),
        &mut fx.start_agency.clone(),
        &mut fx.start_narrative.clone(),
    )
    .expect_err("Replay::step also catches tampered world_frontier");
    assert_eq!(
        (
            d1_step.entry,
            d1_step.report.component.as_str(),
            d1_step.expected_frontier.as_ref(),
            d1_step.actual_frontier.as_ref()
        ),
        (
            Some(1),
            "world",
            Some(&fake_frontier),
            Some(&fx.tick2_frontier)
        )
    );

    // (2) Post-B3 failure recorded (`Some(f2)`), replay fails BEFORE B3 (`None`) with the SAME error code.
    let mut w_pre = fx.start_world.clone();
    w_pre.clear_faults();
    w_pre.fail_advance_once_at.insert(2);
    let d2 = Composition::replay(
        &fx.record,
        &slots(),
        &mut w_pre,
        None,
        &versions(),
        &Value::Null,
    )
    .unwrap()
    .expect_err("failing before B3 when record committed at B3 must diverge");
    assert_eq!(
        (d2.entry, d2.report.tick, d2.report.component.as_str()),
        (Some(1), 2, "world"),
        "{d2:?}"
    );
    assert_eq!(d2.expected_frontier.as_ref(), Some(&fx.tick2_frontier));
    assert_eq!(d2.actual_frontier, None);

    // (3) Pre-B3 failure recorded (`world_frontier: None`, omitted in JSON), replay spuriously commits at B3.
    let obs = Observer::unrestricted("coord");
    let mut w = PostB3World::new("world:1");
    w.fail_advance_once_at.insert(2);
    let mut comp = Composition::new("sess:postb3", &slots(), &[&w]).unwrap();
    comp.coordinator.register_clock("host:clock");
    let mut ag = PostB3Agency::new();
    let sw = w.clone();
    let mut pre_rec = comp
        .begin_run_with(&w, Some(&ag), versions(), Value::Null)
        .unwrap();
    comp.step_tick_recorded(
        Some("host:clock"),
        &mut w,
        Some(&mut ag),
        None,
        &obs,
        1,
        100,
        &mut pre_rec,
    )
    .unwrap();
    assert_eq!(
        comp.step_tick_recorded(
            Some("host:clock"),
            &mut w,
            Some(&mut ag),
            None,
            &obs,
            2,
            100,
            &mut pre_rec
        )
        .unwrap_err()
        .code,
        ErrorCode::ProviderUnavailable
    );
    comp.step_tick_recorded(
        Some("host:clock"),
        &mut w,
        Some(&mut ag),
        None,
        &obs,
        2,
        100,
        &mut pre_rec,
    )
    .unwrap();
    let pre_val = pre_rec.to_value();
    let pre_step2 = &pre_val.get("entries").and_then(Value::as_list).unwrap()[1];
    assert_eq!(
        pre_step2
            .get("outcome")
            .and_then(|o| o.get("world_frontier")),
        None,
        "pre-B3 failed step omits world_frontier in JSON"
    );
    assert!(Composition::replay(
        &pre_rec,
        &slots(),
        &mut sw.clone(),
        None,
        &versions(),
        &Value::Null
    )
    .unwrap()
    .is_ok());
    let mut sw_commit = sw.clone();
    sw_commit.clear_faults();
    let d3 = Composition::replay(
        &pre_rec,
        &slots(),
        &mut sw_commit,
        None,
        &versions(),
        &Value::Null,
    )
    .unwrap()
    .expect_err("pre-B3 failure that spuriously commits at B3 on replay must diverge");
    assert_eq!(
        (d3.entry, d3.report.tick, d3.report.component.as_str()),
        (Some(1), 2, "world"),
        "{d3:?}"
    );
    assert_eq!(d3.expected_frontier, None);
    assert_eq!(d3.actual_frontier.as_ref().map(|f| f.tick), Some(2));

    // (4) Same frontier, same world hash, same ErrorCode::ProviderUnavailable, DIFFERENT barrier (B4 -> B5):
    //     (a) with live agency, passing B4 delivers events the original never delivered -> caught at `"agency"`;
    //     (b) with no agency, coordinator still catches it at `"coordinator"` (barrier 5 vs 4 + moved world_cursor).
    let mut w_b5 = fx.start_world.clone();
    w_b5.clear_faults();
    let mut a_b5 = fx.start_agency.clone();
    let mut n_b5 = fx.start_narrative.clone();
    n_b5.fail_epoch_at_tick = Some(2);
    let d4a = replay_via_step(&fx.record, &fx.start_coord, &mut w_b5, &mut a_b5, &mut n_b5)
        .expect_err("same error code at B5 instead of B4 with live agency must diverge");
    assert_eq!(
        (d4a.entry, d4a.report.tick, d4a.report.component.as_str()),
        (Some(1), 2, "agency"),
        "{d4a:?}"
    );
    assert_eq!(d4a.expected_frontier.as_ref(), Some(&fx.tick2_frontier));
    assert_eq!(d4a.actual_frontier.as_ref(), Some(&fx.tick2_frontier));

    let mut w_no_ag = PostB3World::new("world:1");
    w_no_ag.fail_read_events_at = Some(2);
    let mut comp_no_ag = Composition::new("sess:postb3", &slots(), &[&w_no_ag]).unwrap();
    comp_no_ag.coordinator.register_clock("host:clock");
    let mut nar_no_ag = PostB3Narrative::default();
    let sw_no_ag = w_no_ag.clone();
    let sn_no_ag = nar_no_ag.clone();
    let mut rec_no_ag = comp_no_ag
        .begin_run(&w_no_ag, versions(), Value::Null)
        .unwrap();
    comp_no_ag
        .step_tick_recorded(
            Some("host:clock"),
            &mut w_no_ag,
            None,
            Some(&mut nar_no_ag),
            &obs,
            1,
            100,
            &mut rec_no_ag,
        )
        .unwrap();
    assert_eq!(
        comp_no_ag
            .step_tick_recorded(
                Some("host:clock"),
                &mut w_no_ag,
                None,
                Some(&mut nar_no_ag),
                &obs,
                2,
                100,
                &mut rec_no_ag
            )
            .unwrap_err()
            .code,
        ErrorCode::ProviderUnavailable
    );
    let f2_no_ag = w_no_ag.frontier();
    let mut w_b5_no_ag = sw_no_ag.clone();
    w_b5_no_ag.clear_faults();
    let mut n_b5_no_ag = sn_no_ag.clone();
    n_b5_no_ag.fail_epoch_at_tick = Some(2);
    let d4b = Composition::replay(
        &rec_no_ag,
        &slots(),
        &mut w_b5_no_ag,
        Some(&mut n_b5_no_ag),
        &versions(),
        &Value::Null,
    )
    .unwrap()
    .expect_err("same error code at B5 instead of B4 with no agency must diverge at coordinator");
    assert_eq!(
        (d4b.entry, d4b.report.tick, d4b.report.component.as_str()),
        (Some(1), 2, "coordinator"),
        "{d4b:?}"
    );
    assert_eq!(d4b.expected_frontier.as_ref(), Some(&f2_no_ag));
    assert_eq!(d4b.actual_frontier.as_ref(), Some(&f2_no_ag));

    // (5) Same frontier, same world hash, same barrier (B4 read_events), DIFFERENT ErrorCode (`Internal`):
    //     reports `"step"` divergence with expected/actual error codes and matching frontiers.
    let mut w_code = fx.start_world.clone();
    w_code.fail_read_events_code = ErrorCode::Internal;
    let d5 = Composition::replay(
        &fx.record,
        &slots(),
        &mut w_code,
        None,
        &versions(),
        &Value::Null,
    )
    .unwrap()
    .expect_err("different error code at same post-B3 barrier must diverge");
    assert_eq!(
        (d5.entry, d5.report.tick, d5.report.component.as_str()),
        (Some(1), 2, "step"),
        "{d5:?}"
    );
    assert_eq!(
        (d5.report.expected.as_str(), d5.report.actual.as_str()),
        ("PROVIDER_UNAVAILABLE", "INTERNAL")
    );
    assert_eq!(d5.expected_frontier.as_ref(), Some(&fx.tick2_frontier));
    assert_eq!(d5.actual_frontier.as_ref(), Some(&fx.tick2_frontier));
}
