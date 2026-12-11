//! Recording and replay tests (NEXUS §19, I-18, I-19, NX-03).

use nexus::compose::Presentation;
use nexus::ownership::family;
use nexus::provider::ProjectionPage;
use nexus::record::{Divergence, RecordedAnswer, ReplayCollector, RunEntry, RunRecord, StepOutcome};
use nexus::{
    cap, ActivityHandoff, Advance, Checkpoint, Composition, DecisionCollector, ErrorCode, Event, Frontier, HandoffRequest, Intent, InterventionDecision, NarrativeRequest, NarrativeRunner,
    NexusError, Observer, PartSchedule, Provider, Receipt, Result, Revision, ScheduledPart, ServiceDescriptor, Slots, Status, Tick, TickReport, Value,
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
        Frontier { revision: Revision(format!("r{}", self.rev)), cursor: self.events.len() as u64, tick: self.tick }
    }

    fn commit(&mut self, event_type: &str, actor: Option<String>, payload: Value, correlation: Option<String>) -> String {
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

    fn read_events(&self, _scope: &str, cursor: u64, _until: Option<u64>, filter: &nexus::EventFilter, observer: &Observer, limit: usize) -> Result<nexus::provider::EventPage> {
        let events: Vec<Event> = self.events.iter().filter(|e| e.sequence > cursor && filter.matches(e) && nexus::provider::event_readable(e, observer)).take(limit).cloned().collect();
        let next_cursor = events.last().map(|e| e.sequence).unwrap_or(cursor);
        Ok(nexus::provider::EventPage { frontier: self.frontier(), events, next_cursor })
    }

    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        if let Some(r) = self.receipts.get(&intent.operation_id) {
            return Ok(r.clone());
        }
        self.rev += 1;
        let event_id = self.commit(&intent.action_type, intent.actor_ref.clone(), intent.parameters.clone(), Some(intent.operation_id.clone()));
        let mut r = Receipt::new(&intent.operation_id, Status::Completed);
        r.authority_revision = Some(format!("r{}", self.rev));
        r.event_refs = vec![event_id];
        self.receipts.insert(intent.operation_id.clone(), r.clone());
        Ok(r)
    }

    fn status(&self, operation_id: &str) -> Result<Receipt> {
        self.receipts.get(operation_id).cloned().ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown op {operation_id}")))
    }
}

impl Advance for BranchableWorld {
    fn advance_to(&mut self, target: Tick, _budget: usize) -> Result<Frontier> {
        if self.fail_once_at.contains(&target) && self.failed.insert(target) {
            return Err(NexusError::new(ErrorCode::ProviderUnavailable, format!("the world could not commit tick {target}")));
        }
        self.tick = target;
        self.rev += 1;
        if self.diverge_on_tick == Some(target) {
            self.commit("example:unexpected", None, Value::map([("mutated", true.into())]), None);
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
            ("failed", Value::List(self.failed.iter().map(|t| (*t).into()).collect())),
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
    fn collect_decisions(&mut self, tx_id: &str, tick: Tick, _world: &dyn Provider, _observer: &Observer, _budget: usize) -> Result<Vec<Intent>> {
        self.calls += 1;
        let action = self.host_choices.get(&tick).cloned().unwrap_or_else(|| format!("example:move:{tick}"));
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

    fn observe_events(&mut self, events: &[Event]) -> Result<()> {
        self.calls += 1;
        self.observed.extend(events.iter().map(|e| e.event_id.clone()));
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
            Ok(InterventionDecision::Refuse { reason: "HOST_DECLINED".into() })
        } else {
            Ok(InterventionDecision::Accept)
        }
    }

    fn observer(&self) -> Option<Observer> {
        let subjects = self.declares_for.clone()?;
        let policies: Vec<String> = (0..self.calls).map(|n| format!("example:policy:{n}")).collect();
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
    fn run_epoch(&mut self, world: &dyn Provider, _observer: &Observer, _budget: usize) -> Result<Value> {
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
        Ok(Value::map([("epoch", self.epochs.into()), ("epoch_tick", world.get_frontier(nexus::journal::WORLD)?.tick.into())]))
    }

    fn pending_requests(&self) -> Vec<Value> {
        self.open.clone()
    }

    fn submit_narrative_input(&mut self, op_id: &str, input_type: &str, payload: Value) -> Result<Receipt> {
        self.calls += 1;
        let answered = payload.get("request_id").cloned();
        self.open.retain(|r| r.get("request_id") != answered.as_ref());
        self.inputs.push((op_id.into(), input_type.into(), payload));
        Ok(Receipt::new(op_id, Status::Completed))
    }
}

fn slots() -> Slots {
    Slots { clock: "host:clock".into(), world: Some("world:1".into()), agency: Some("agency:1".into()), narrative: Some("narrative:1".into()), host: Some("host:1".into()), ..Slots::default() }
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
    let mut agency = HostAgency::new(&[(2, "example:host_choice_a"), (6, "example:host_choice_b")], &["req:story:2"]);
    let mut narrative = StoryNarrative::default();
    let mut executors = Executors { calls: 0 };
    let mut record = comp.begin_run(&world, versions(), Value::map([("seed", 20240601.into())])).unwrap();
    let mut reports = Vec::new();

    let received = comp.submit_recorded("host:1", family::POSITION, None, &mut world, &host_intent("host:cmd:1", "example:host_move"), &mut record).unwrap();
    assert_eq!(received.status, Status::Completed);
    // A host that names itself the writer of what it does not own is refused, and the refusal is in the record too.
    let refused = comp.submit_recorded("host:1", family::FACTS, None, &mut world, &host_intent("host:cmd:2", "example:host_fact"), &mut record).unwrap_err();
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
        let stepped = comp.step_tick_recorded(Some("host:clock"), &mut world, Some(&mut agency), Some(&mut narrative), &obs, tick, budget, &mut record);
        if tick == 3 {
            // The world fails its first advance to tick 3: the failed tick is in the record, and it is stepped again.
            assert_eq!(stepped.unwrap_err().code, ErrorCode::ProviderUnavailable);
            reports.push(comp.step_tick_recorded(Some("host:clock"), &mut world, Some(&mut agency), Some(&mut narrative), &obs, tick, budget, &mut record).unwrap());
        } else {
            reports.push(stepped.unwrap());
        }
    }
    let coordinator_hash = comp.checkpoint().get("state_hash").and_then(Value::as_str).unwrap().to_string();
    Run { world, start, record, reports, narrative_inputs: narrative.inputs, coordinator_hash, calls: (agency.calls, narrative.calls, executors.calls) }
}

fn steps(record: &RunRecord) -> Vec<&nexus::record::RecordedStep> {
    record.entries.iter().filter_map(|e| if let RunEntry::Step(s) = e { Some(s) } else { None }).collect()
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
    let calls: Vec<String> = record.entries.iter().map(|e| match e { RunEntry::Input(i) => i.call.clone(), RunEntry::Step(s) => format!("step:{}", s.target_tick) }).collect();
    assert_eq!(
        calls,
        vec!["submit", "submit", "step:1", "step:2", "step:3", "step:3", "step:4", "step:5", "hand_off", "presentation", "step:6", "step:7", "step:8"]
    );
    let RunEntry::Input(first) = &record.entries[0] else { panic!() };
    assert_eq!(first.args.get("intent").and_then(|i| i.get("operation_id")).and_then(Value::as_str), Some("host:cmd:1"));
    assert_eq!(first.result.get("ok").and_then(|r| r.get("status")).and_then(Value::as_str), Some("completed"));
    let RunEntry::Input(second) = &record.entries[1] else { panic!() };
    assert_eq!(second.result.get("error").and_then(|e| e.get("code")).and_then(Value::as_str), Some("NOT_AUTHORISED"));
    // The intents the agency submitted, with their payload hashes; provider observations (the world events delivered,
    // by id, and the frontier); external outcomes (the world's receipts).
    assert_eq!(record.recording.ticks.len(), 8, "one tick record for every tick that committed");
    let t2 = &record.recording.ticks[1];
    assert_eq!((t2.target_tick, t2.submitted_intents.len(), t2.submitted_intents[0].action_type.as_str()), (2, 1, "example:host_choice_a"));
    assert_eq!(t2.submitted_receipts[0].status, Status::Completed);
    assert_eq!(t2.delivered_event_ids, run.reports[1].world_events.iter().map(|e| e.event_id.clone()).collect::<Vec<_>>());
    assert!(!t2.delivered_event_ids.is_empty());
    assert_eq!(t2.world_frontier, run.reports[1].world_frontier);
    // Content versions, and who the components were.
    assert_eq!(record.recording.content_versions.get("world:1").map(String::as_str), Some("content:world:7"));
    assert!(record.recording.content_versions.contains_key("sess:run"), "the coordinator's own: {:?}", record.recording.content_versions);
    assert_eq!(record.components.keys().map(String::as_str).collect::<Vec<_>>(), vec!["sess:run", "world:1"]);
    assert_eq!((record.components["world:1"].engine_type.as_str(), record.components["world:1"].engine_version.as_str()), ("branchable_world", "0.1.0"));
    assert_eq!(record.components["sess:run"].engine_type, "nexus:coordinator");
    // Random state.
    assert_eq!(record.random_state, Value::map([("seed", 20240601.into())]));
    // Work budgets, the observer and who called for each step.
    let steps = steps(record);
    assert_eq!(steps.iter().map(|s| s.budget).collect::<Vec<_>>(), vec![100, 100, 100, 100, 100, 100, 100, 50, 100]);
    assert!(steps.iter().all(|s| s.caller.as_deref() == Some("host:clock") && s.observer == Observer::unrestricted("coord")));
    // Scheduling order: what decided who took part in each step (the clock's owner, the intervals, the wakes owed,
    // the scopes suspended, the limits, the authority map), and who did.
    let sched = &steps[0].scheduling;
    assert_eq!(sched.get("clock_owner").and_then(Value::as_str), Some("host:clock"));
    assert_eq!(sched.get("schedules").and_then(|s| s.get("agency")).and_then(|a| a.get("every_n_ticks")).and_then(Value::as_int), Some(2));
    assert_eq!(sched.get("schedules").and_then(|s| s.get("narrative")).and_then(|a| a.get("every_n_ticks")).and_then(Value::as_int), Some(3));
    assert!(sched.get("limits").and_then(|l| l.get("max_in_flight")).and_then(Value::as_int).is_some());
    assert!(sched.get("ownership").is_some());
    assert_eq!(steps[4].scheduling.get("suspended_scopes"), Some(&Value::List(vec!["agency:1".into()])), "tick 4 was stepped with the agency suspended");
    assert_eq!(steps[5].scheduling.get("wakes").and_then(|w| w.get("agency")), Some(&Value::List(vec!["caught up".into()])), "tick 5 was stepped with a wake owed");
    let took_part: Vec<(Tick, Option<(bool, bool)>)> = steps
        .iter()
        .map(|s| (s.target_tick, if let StepOutcome::Committed { agency_ran, narrative_ran, .. } = &s.outcome { Some((*agency_ran, *narrative_ran)) } else { None }))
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
    let StepOutcome::Failed { code, .. } = &steps[2].outcome else { panic!("the first step to tick 3 failed") };
    assert_eq!(*code, ErrorCode::ProviderUnavailable);
    // Canonical per-component hashes and a composite hash, after every step.
    for s in &steps {
        assert_eq!(s.component_hashes.keys().map(String::as_str).collect::<Vec<_>>(), vec!["coordinator", "world"]);
        let composite = nexus::json::hash(&Value::Map(s.component_hashes.iter().map(|(k, v)| (k.clone(), v.as_str().into())).collect()));
        assert_eq!(s.composite_hash, composite);
    }
    assert_eq!(steps.last().unwrap().component_hashes["world"], run.world.state_hash());
    assert_eq!(steps.last().unwrap().component_hashes["coordinator"], run.coordinator_hash);
    // Host answers: every call the agency answered, in order, each under the hash of what it was asked or told; and
    // the narrative's.
    let agency_calls: BTreeSet<&str> = record.recording.decisions.iter().map(|d| d.call.as_str()).collect();
    assert_eq!(agency_calls, BTreeSet::from(["apply_outcome", "collect_decisions", "commit_decisions", "narrative_request", "observe_events"]));
    assert_eq!(record.recording.decisions.len(), run.calls.0, "every call the live agency received is in the record");
    let declined = record.recording.decisions.iter().filter(|d| matches!(&d.answer, RecordedAnswer::NarrativeRequest(InterventionDecision::Refuse { reason }) if reason == "HOST_DECLINED")).count();
    assert_eq!(declined, 1);
    let narrative_calls: BTreeSet<&str> = record.narrative_answers.iter().map(|d| d.call.as_str()).collect();
    assert_eq!(narrative_calls, BTreeSet::from(["pending_requests", "run_epoch", "submit_narrative_input"]));

    // Replay from the record alone: a branch of the world as it was at the start, and nothing else. The agency's,
    // the narrative's and the executors' answers are the recorded ones: none of them is given to the replay.
    let source = run.start.clone();
    let mut branch = source.branch();
    let reports = Composition::replay(&restored, &slots(), &mut branch, None, &versions(), &Value::map([("seed", 20240601.into())]))
        .unwrap()
        .unwrap_or_else(|d| panic!("the replay matches the record: {d:?}"));
    assert_eq!(reports, run.reports, "every tick's report is the original's: decisions, receipts, events, the narrative's epoch and its requests");
    assert_eq!(branch.state_hash(), run.world.state_hash());
    assert_eq!(branch, run.world);
    assert_eq!(source, run.start, "the world the branch was taken from is untouched (I-19)");
    assert_eq!(source.tick, 0);

    // A narrative that can be branched is run again instead of simulated, and is told what the original was told.
    let mut branch = run.start.branch();
    let mut narrative_branch = StoryNarrative::default();
    let reports = Composition::replay(&restored, &slots(), &mut branch, Some(&mut narrative_branch), &versions(), &record.random_state).unwrap().unwrap();
    assert_eq!(reports, run.reports);
    assert_eq!(narrative_branch.inputs, run.narrative_inputs);
    assert_eq!(narrative_branch.calls, run.calls.1, "it was asked and told as often as the original");
    assert_eq!(record.narrative_answers.iter().filter(|d| d.call != "pending_requests").count(), run.calls.1, "every call the live narrative received is in the record");
    assert_eq!(run.calls.2, 1, "the executors were asked once, in the run");
}

fn replay(record: &RunRecord, world: &mut BranchableWorld) -> Result<std::result::Result<Vec<TickReport>, Divergence>> {
    Composition::replay(record, &slots(), world, None, &versions(), &record.random_state)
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
    let d = replay(record, &mut world).unwrap().expect_err("the replay diverges");
    assert_eq!((d.report.tick, d.report.component.as_str()), (5, "world"));
    assert_ne!(d.report.expected, d.report.actual);
    assert_eq!(d.report.first_differing_event.as_deref(), Some("world:1:ev:4"), "the first event of the two journals that differs");
    let (expected, actual) = (d.expected_frontier.clone().unwrap(), d.actual_frontier.clone().unwrap());
    assert_eq!((expected.tick, actual.tick), (5, 5));
    assert_eq!(actual.cursor, expected.cursor + 1, "the frontier the replay reached, beside the recorded one");
    assert_eq!(d.input.as_deref(), Some("step_tick 5"));
    assert_eq!(d.entry, Some(7), "the entry of the record it happened at");
    // The report is data.
    assert_eq!(Divergence::from_value(&d.to_value()).unwrap(), d);

    // A host answer that is not the recorded one (the record tampered with): the intent submitted at tick 2 differs.
    let mut tampered = record.clone();
    let collect = tampered.recording.decisions.iter_mut().find(|d| d.call == "collect_decisions").unwrap();
    let RecordedAnswer::CollectDecisions(intents) = &mut collect.answer else { panic!() };
    intents[0].action_type = "example:forged".into();
    let d = replay(&tampered, &mut run.start.branch()).unwrap().expect_err("a forged answer diverges");
    assert_eq!((d.report.tick, d.report.component.as_str(), d.input.as_deref()), (2, "agency", Some("collect_decisions")));
    assert_eq!(d.report.first_differing_receipt.as_deref(), Some("op:2"), "the operation whose intent is not the recorded one");

    // An answer is never given to a request it was not recorded for: with one answer missing, the next call finds
    // another call's answer and the replay stops there.
    let mut short = record.clone();
    let at = short.recording.decisions.iter().position(|d| d.call == "observe_events").unwrap();
    let removed = short.recording.decisions.remove(at);
    let d = replay(&short, &mut run.start.branch()).unwrap().expect_err("an answer for another request is not reused");
    assert_eq!((d.report.component.as_str(), d.input.as_deref()), ("agency", Some("observe_events")));
    assert_eq!(d.report.expected, short.recording.decisions[at].request_hash);
    assert_eq!(d.report.actual, removed.request_hash, "what the replay asked is what the original was asked");
    let mut collector = ReplayCollector::from_recording(&record.recording);
    let err = collector.collect_decisions("sess:run:tx:99", 99, &run.world, &Observer::unrestricted("coord"), 100).unwrap_err();
    assert_eq!(err.code, ErrorCode::PreconditionFailed);
    assert!(collector.last_mismatch().is_some());

    // A recorded host input the world now answers otherwise.
    let mut world = run.start.branch();
    world.receipts.insert("host:cmd:1".into(), Receipt::new("host:cmd:1", Status::Rejected));
    let d = replay(record, &mut world).unwrap().expect_err("the host's intent is answered otherwise");
    assert_eq!((d.report.tick, d.report.component.as_str(), d.input.as_deref(), d.entry), (0, "world", Some("submit host:cmd:1"), Some(0)));

    // The state the replay starts from is compared before anything is stepped: the world's, and the random state.
    let mut advanced = run.start.branch();
    advanced.advance_to(1, 100).unwrap();
    let d = replay(record, &mut advanced).unwrap().expect_err("another starting state");
    assert_eq!((d.report.tick, d.report.component.as_str(), d.entry), (0, "world", None));
    assert_eq!((d.expected_frontier.as_ref().map(|f| f.tick), d.actual_frontier.as_ref().map(|f| f.tick)), (Some(0), Some(1)));
    let d = Composition::replay(record, &slots(), &mut run.start.branch(), None, &versions(), &Value::map([("seed", 7.into())])).unwrap().expect_err("another random state");
    assert_eq!((d.report.component.as_str(), d.input.as_deref()), ("random_state", Some("random_state")));

    // Versions are compared on load: another engine version, another content version, another configuration, and a
    // record of another format are refused before anything runs.
    let mut newer = run.start.branch();
    newer.version = "0.2.0".into();
    assert_eq!(replay(record, &mut newer).unwrap_err().code, ErrorCode::IncompatibleVersion);
    assert_eq!(newer, { let mut w = run.start.branch(); w.version = "0.2.0".into(); w }, "nothing ran");
    let other_content = BTreeMap::from([("world:1".to_string(), "content:world:8".to_string())]);
    assert_eq!(Composition::replay(record, &slots(), &mut run.start.branch(), None, &other_content, &record.random_state).unwrap_err().code, ErrorCode::IncompatibleVersion);
    assert_eq!(Composition::replay(record, &slots(), &mut run.start.branch(), None, &BTreeMap::new(), &record.random_state).unwrap_err().code, ErrorCode::IncompatibleVersion);
    let other_slots = Slots { host: None, ..slots() };
    assert_eq!(Composition::replay(record, &other_slots, &mut run.start.branch(), None, &versions(), &record.random_state).unwrap_err().code, ErrorCode::IncompatibleVersion);
    let mut other_coordinator = record.clone();
    other_coordinator.components.get_mut("sess:run").unwrap().engine_version = "0.0.0-other".into();
    assert_eq!(replay(&other_coordinator, &mut run.start.branch()).unwrap_err().code, ErrorCode::IncompatibleVersion);
    let mut other_format = record.to_value();
    if let Value::Map(m) = &mut other_format {
        m.insert("format".into(), "something.else".into());
    }
    assert_eq!(RunRecord::from_value(&other_format).unwrap_err().code, ErrorCode::InvalidSchema);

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
        comp.step_tick(&mut world, Some(&mut agency), Some(&mut narrative), &obs, tick, 100).unwrap();
    }
    let at_start = world.branch();
    let mut record = comp.begin_run(&world, versions(), Value::Null).unwrap();
    assert_eq!((record.start.world_frontier.tick, record.start.world_hash.as_str()), (3, at_start.state_hash().as_str()));
    let mut reports = Vec::new();
    for tick in 4..=6 {
        reports.push(comp.step_tick_recorded(None, &mut world, Some(&mut agency), Some(&mut narrative), &obs, tick, 100, &mut record).unwrap());
    }
    let mut branch = at_start.branch();
    let replayed = Composition::replay(&record, &slots(), &mut branch, None, &versions(), &Value::Null).unwrap().unwrap();
    assert_eq!(replayed, reports);
    assert_eq!(branch, world);
    // From the world's beginning instead, the replay does not start.
    let d = Composition::replay(&record, &slots(), &mut BranchableWorld::new("world:1"), None, &versions(), &Value::Null).unwrap().expect_err("not where the record began");
    assert_eq!((d.report.tick, d.report.component.as_str()), (3, "world"));
}

#[test]
fn sys01_the_observer_an_agency_declares_is_kept_with_each_step_and_a_replay_from_the_record_reads_under_it() {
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
        reports.push(comp.step_tick_recorded(None, &mut world, Some(&mut agency), None, &obs, tick, 100, &mut record).unwrap());
    }
    let kept: Vec<Observer> = steps(&record).iter().map(|s| Observer::from_value(s.scheduling.get("agency_observer").expect("kept with the step")).unwrap()).collect();
    assert_eq!(kept.len(), 4);
    assert!(kept.iter().all(|o| o.subjects.contains("individual:dee") && !o.unrestricted), "{kept:?}");
    assert!(kept[0].policies.len() < kept[3].policies.len(), "the declared observer follows the agency: {kept:?}");
    let mut branch = start.branch();
    let replayed = Composition::replay(&record, &slots(), &mut branch, None, &versions(), &Value::Null).unwrap();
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
        ProviderAgency { answers: nexus::record::ExternalAnswers::recording(), live_calls: Default::default(), seen: Vec::new(), chosen: Vec::new(), provisional: BTreeMap::new() }
    }
}

impl DecisionCollector for ProviderAgency {
    fn collect_decisions(&mut self, tx_id: &str, tick: Tick, _world: &dyn Provider, _observer: &Observer, _budget: usize) -> Result<Vec<Intent>> {
        let request = Value::map([("tick", tick.into()), ("seen", (self.seen.len() as i64).into())]);
        let live = self.live_calls.clone();
        let seen = self.seen.len();
        let answer = self.answers.ask("provider:planner", &request, || {
            live.set(live.get() + 1);
            Ok(Value::from(format!("example:plan:{}", (tick as usize * 7 + seen) % 5)))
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
    fn observe_events(&mut self, events: &[Event]) -> Result<()> {
        self.seen.extend(events.iter().map(|e| e.event_id.clone()));
        Ok(())
    }
    fn apply_outcome(&mut self, _receipt: &Receipt) -> Result<()> {
        Ok(())
    }
    fn state_hash(&self) -> Option<String> {
        Some(nexus::json::hash(&Value::map([
            ("seen", Value::List(self.seen.iter().map(|s| s.as_str().into()).collect())),
            ("chosen", Value::List(self.chosen.iter().map(|s| s.as_str().into()).collect())),
        ])))
    }
}

#[test]
fn nx03_a_replay_from_a_mid_run_checkpoint_runs_the_real_agency_again_with_the_providers_answers_from_the_record() {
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
        comp.step_tick_as("host:clock", &mut world, Some(&mut agency), Some(&mut narrative), &obs, tick, 100).unwrap();
    }
    // The coordinated checkpoint the record starts from: the world's branch, the agency's state, the coordinator's.
    agency.answers = nexus::record::ExternalAnswers::recording();
    let (start_world, start_agency) = (world.branch(), agency.clone());
    let mut record = comp.begin_run_with(&world, Some(&agency), versions(), Value::Null).unwrap();
    assert_eq!(record.start.world_frontier.tick, 3);
    assert_eq!(record.start.agency_hash, agency.state_hash(), "the agency's state where the record begins");
    let mut reports = Vec::new();
    for tick in 4..=7 {
        if tick == 5 || tick == 6 {
            comp.submit_recorded("host:1", family::POSITION, None, &mut world, &host_intent(&format!("host:cmd:{tick}"), "example:host_move"), &mut record).unwrap();
        }
        reports.push(comp.step_tick_recorded(Some("host:clock"), &mut world, Some(&mut agency), Some(&mut narrative), &obs, tick, 100, &mut record).unwrap());
    }
    record.external_answers = agency.answers.recorded();
    assert_eq!(record.external_answers.len(), 4, "the provider's four answers are in the record");
    assert!(steps(&record).iter().all(|s| s.component_hashes.contains_key("agency")), "each step records the agency's hash beside the world's and the coordinator's");
    let live_in_run = agency.live_calls.get();
    // The record is data, and reads back as itself.
    assert_eq!(RunRecord::from_value(&record.to_value()).unwrap(), record);

    let replay_live = |record: &RunRecord, world: &mut BranchableWorld, agency: &mut ProviderAgency| {
        agency.answers = nexus::record::ExternalAnswers::replaying(&record.external_answers);
        let answers = agency.answers.clone();
        let parts = nexus::record::ReplayParts { agency: Some(agency as &mut dyn DecisionCollector), narrative: None, answers: Some(&answers) };
        Composition::replay_with(record, &slots(), world, parts, &versions(), &Value::Null)
    };

    // The replay from the checkpoint: the same reports, the same world, the same agency, nothing live.
    let (mut world_b, mut agency_b) = (start_world.branch(), start_agency.clone());
    let replayed = replay_live(&record, &mut world_b, &mut agency_b).unwrap().unwrap();
    assert_eq!(replayed, reports);
    assert_eq!(world_b, world, "the same world");
    assert_eq!(agency_b.state_hash(), agency.state_hash(), "the agency decided again to the same state");
    assert_eq!(agency_b.chosen, agency.chosen);
    assert_eq!(agency.live_calls.get(), live_in_run, "the decision provider was not called during the replay (live dispatch disabled)");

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
    let d = replay_live(&changed, &mut start_world.branch(), &mut start_agency.clone()).unwrap().expect_err("a changed host input diverges");
    assert_eq!((d.entry, d.report.component.as_str(), d.input.as_deref()), (Some(at), "world", Some("submit host:cmd:6")), "{d:?}");
    assert_eq!(d.report.tick, 5, "where the coordinator stood");

    // One recorded provider answer changed: the agency decides otherwise at that tick, and that is the divergence.
    let mut forged = record.clone();
    forged.external_answers[2].answer = nexus::record::RecordedAnswer::Value("example:plan:forged".into());
    let d = replay_live(&forged, &mut start_world.branch(), &mut start_agency.clone()).unwrap().expect_err("a forged provider answer diverges");
    assert_eq!((d.report.tick, d.report.component.as_str(), d.input.as_deref()), (6, "agency", Some("collect_decisions")), "{d:?}");

    // An agency that does not stand where the record began does not start.
    let mut elsewhere = start_agency.clone();
    elsewhere.seen.push("world:1:ev:999".into());
    let d = replay_live(&record, &mut start_world.branch(), &mut elsewhere).unwrap().expect_err("another agency state");
    assert_eq!((d.entry, d.report.component.as_str()), (None, "agency"));

    // A replay asked differently from the record (a provider question the record does not hold) stops there.
    let mut fewer = record.clone();
    fewer.external_answers.pop();
    let d = replay_live(&fewer, &mut start_world.branch(), &mut start_agency.clone()).unwrap().expect_err("an answer missing from the record");
    assert_eq!((d.report.tick, d.report.component.as_str()), (7, "provider:planner"), "{d:?}");
}

/// An agency that names its actor by the actor's world entity (a host's `performs` route): each tick a write of the
/// actor's belief and an action.
struct EntityAgency;

impl DecisionCollector for EntityAgency {
    fn collect_decisions(&mut self, tx_id: &str, tick: Tick, _world: &dyn Provider, _observer: &Observer, _budget: usize) -> Result<Vec<Intent>> {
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
        Ok(vec![intent("belief", "example:set_belief"), intent("act", "example:act")])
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
}

#[test]
fn nx01_t2_the_operations_and_identities_b3_fences_by_are_kept_with_each_step_and_a_replay_fences_the_same() {
    // NX-01.T2 with NEXUS 19 ("Record ... scheduling order"): what B3 judges an intent by (the state family each
    // operation type writes, the actors' identities) is the host's configuration, kept with each recorded step, so a
    // replay into a fresh composition refuses and commits what the run did. A record without it replays otherwise, and
    // the first divergence says so.
    let obs = Observer::unrestricted("coord");
    let mut world = BranchableWorld::new("world:1");
    let start = world.branch();
    let mut comp = Composition::new("sess:fence", &slots(), &[&world]).unwrap();
    comp.register_decision_controller("actor:1", "agency:1").unwrap();
    let mut vocabulary = nexus::builtin_vocabulary();
    for (action, scope) in [("example:set_belief", family::BELIEFS), ("example:act", family::ENTITIES)] {
        vocabulary.define(nexus::Symbol::new(nexus::SymbolKind::Action, action, "example:world", "1", Value::map([("authority", scope.into())])).unwrap()).unwrap();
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
    comp.hand_off_recorded(&mut Executors { calls: 0 }, claim, &mut record).unwrap();
    let mut reports = Vec::new();
    for tick in 1..=2 {
        reports.push(comp.step_tick_recorded(None, &mut world, Some(&mut EntityAgency), None, &obs, tick, 100, &mut record).unwrap());
    }
    for (t, rep) in reports.iter().enumerate() {
        let by_op: BTreeMap<&str, (Status, Option<ErrorCode>)> = rep.submitted_receipts.iter().map(|r| (r.operation_id.as_str(), (r.status, r.code))).collect();
        assert_eq!(by_op[format!("op:{}:belief", t + 1).as_str()], (Status::Completed, None), "the belief write reaches the world");
        assert_eq!(by_op[format!("op:{}:act", t + 1).as_str()], (Status::Rejected, Some(ErrorCode::NotAuthorised)), "the action is the executor's");
    }
    let scheduling = match &record.entries[1] {
        RunEntry::Step(s) => s.scheduling.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(scheduling.get("identities").and_then(|i| i.get("entity:1")).and_then(Value::as_str), Some("actor:1"));
    assert!(scheduling.get("operation_scopes").and_then(|o| o.get("example:set_belief")).is_some());

    let replayed = Composition::replay(&record, &slots(), &mut start.branch(), None, &versions(), &Value::Null).unwrap();
    assert_eq!(replayed.map_err(|d| d.report), Ok(reports), "the replay refuses and commits what the run did");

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
    let d = Composition::replay(&bare, &slots(), &mut start.branch(), None, &versions(), &Value::Null).unwrap().expect_err("a replay that fences otherwise diverges");
    assert_eq!((d.report.tick, d.report.component.as_str()), (1, "world"), "{d:?}");
}

/// A host's own input to its agency between steps (an outcome the host reports, as a host session's
/// `report_outcome`): the agency takes it into its state, and its next decision depends on it. Returns the result the
/// host records.
fn report_to(agency: &mut ProviderAgency, args: &Value) -> Value {
    let op = args.get("operation_id").and_then(Value::as_str).unwrap_or_default();
    let status = args.get("status").and_then(Value::as_str).unwrap_or_default();
    agency.seen.push(format!("report:{op}:{status}"));
    Value::map([("ok", Value::map([("accepted", true.into())]))])
}

/// Replays `record` on the host's own composition, step by step, as a host session does: the host gives its own
/// inputs again itself, NEXUS gives its own, and each step is replayed with the real agency answered from the record.
/// Returns the reports, or the first divergence.
fn host_replay(record: &RunRecord, comp: &mut Composition, world: &mut BranchableWorld, agency: &mut ProviderAgency) -> std::result::Result<Vec<TickReport>, Divergence> {
    agency.answers = nexus::record::ExternalAnswers::replaying(&record.external_answers);
    let answers = agency.answers.clone();
    let mut replay = comp.replay_begin(record, world, Some(&*agency), &versions(), &Value::Null).unwrap()?;
    let mut reports = Vec::new();
    while let Some((_, entry)) = replay.peek() {
        match entry {
            RunEntry::Input(i) if i.call == "report_outcome" => {
                let result = report_to(agency, &i.args);
                if let Some(d) = replay.host_input(comp, "report_outcome", &i.args, result, world, Some(&*agency)).unwrap() {
                    return Err(d);
                }
            }
            RunEntry::Input(_) => {
                if let Some(d) = replay.input(comp, world).unwrap() {
                    return Err(d);
                }
            }
            RunEntry::Step(_) => {
                let step = replay.step(comp, world, Some(&mut *agency), None, Some(&answers)).unwrap();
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
fn nx03_a_host_replays_its_own_record_step_by_step_on_its_composition_giving_its_own_inputs_again() {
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
        comp.step_tick_as("host:clock", &mut world, Some(&mut agency), Some(&mut narrative), &obs, tick, 100).unwrap();
    }
    agency.answers = nexus::record::ExternalAnswers::recording();
    let (start_world, start_agency, start_coordinator) = (world.branch(), agency.clone(), comp.checkpoint());
    let mut record = comp.begin_run_with(&world, Some(&agency), versions(), Value::Null).unwrap();
    let mut reports = Vec::new();
    let (mut after_report, mut world_after_report) = (None, None);
    for tick in 4..=7 {
        if tick == 5 {
            let args = Value::map([("operation_id", "host:task:5".into()), ("status", "completed".into())]);
            let result = report_to(&mut agency, &args);
            comp.input_recorded("report_outcome", args, result, &world, Some(&agency), &mut record).unwrap();
            after_report = agency.state_hash();
            world_after_report = Some(world.state_hash());
        }
        if tick == 6 {
            comp.submit_recorded("host:1", family::POSITION, None, &mut world, &host_intent("host:cmd:6", "example:host_move"), &mut record).unwrap();
        }
        reports.push(comp.step_tick_recorded(Some("host:clock"), &mut world, Some(&mut agency), Some(&mut narrative), &obs, tick, 100, &mut record).unwrap());
    }
    record.external_answers = agency.answers.recorded();
    let live_in_run = agency.live_calls.get();
    let host_input = record.entries.iter().position(|e| matches!(e, RunEntry::Input(i) if i.call == "report_outcome")).expect("the host's input is in the record");
    match &record.entries[host_input] {
        RunEntry::Input(i) => {
            assert!(after_report.is_some());
            assert_eq!(i.component_hashes.get("agency"), after_report.as_ref(), "the agency's state after the input is kept with it");
            assert!(world_after_report.is_some());
            assert_eq!(i.world_hash, world_after_report, "the world's hash after the input is kept with it");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(RunRecord::from_value(&record.to_value()).unwrap(), record, "the record is data and reads back as itself");
    // A host input is named once: NEXUS's own names are refused for it.
    for reserved in ["submit", "hand_off", "presentation", ""] {
        let e = comp.input_recorded(reserved, Value::Null, Value::Null, &world, None, &mut record.clone()).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidSchema, "{reserved:?}");
    }

    // The host's own composition, restored where the record began (as a session load restores it).
    let restored = || {
        let mut c = Composition::new("sess:host", &slots(), &[&start_world]).unwrap();
        c.restore(&start_coordinator).unwrap();
        c
    };
    let (mut comp_b, mut world_b, mut agency_b) = (restored(), start_world.branch(), start_agency.clone());
    let replayed = host_replay(&record, &mut comp_b, &mut world_b, &mut agency_b).expect("the replay follows the record");
    assert_eq!(replayed, reports, "each step's report is the run's");
    assert_eq!(world_b, world, "the same world");
    assert_eq!(agency_b.state_hash(), agency.state_hash(), "the same agency");
    assert_eq!(comp_b.checkpoint().get("state_hash"), comp.checkpoint().get("state_hash"), "the same coordinator");
    assert_eq!(agency.live_calls.get(), live_in_run, "no decision provider was called live");

    // The host's input changed in the record: the replay gives it again as recorded now, and the first divergence is
    // at that input, in the agency, named.
    let mut changed = record.clone();
    if let RunEntry::Input(i) = &mut changed.entries[host_input] {
        i.args = Value::map([("operation_id", "host:task:5".into()), ("status", "failed".into())]);
    }
    let d = host_replay(&changed, &mut restored(), &mut start_world.branch(), &mut start_agency.clone()).expect_err("a changed host input diverges");
    assert_eq!((d.entry, d.report.component.as_str(), d.input.as_deref()), (Some(host_input), "agency", Some("report_outcome host:task:5")), "{d:?}");
    assert_eq!(d.report.tick, 4, "where the coordinator stood");

    // A host that gives another input than the record's at that point diverges there too.
    let mut replay = restored();
    let mut agency_c = start_agency.clone();
    agency_c.answers = nexus::record::ExternalAnswers::replaying(&record.external_answers);
    let mut world_c = start_world.branch();
    let mut r = replay.replay_begin(&record, &world_c, Some(&agency_c), &versions(), &Value::Null).unwrap().unwrap();
    let answers = agency_c.answers.clone();
    let step = r.step(&mut replay, &mut world_c, Some(&mut agency_c), None, Some(&answers)).unwrap();
    assert!(step.divergence.is_none() && step.result.is_ok());
    let d = r.host_input(&replay, "observation_demand", &Value::Null, Value::Null, &world_c, Some(&agency_c)).unwrap().expect("another input than the record's");
    assert_eq!((d.entry, d.report.component.as_str(), d.input.as_deref()), (Some(host_input), "input", Some("observation_demand")), "{d:?}");

    // A composition that does not stand where the record began does not start.
    let mut elsewhere = restored();
    elsewhere.wake(ScheduledPart::Agency, "elsewhere");
    let d = elsewhere.replay_begin(&record, &start_world, Some(&start_agency), &versions(), &Value::Null).unwrap().err().expect("another coordinator");
    assert_eq!((d.entry, d.report.component.as_str()), (None, "coordinator"));

    // NEXUS's replay of a whole record, with no host to give the host's own inputs, refuses it before running anything.
    let parts = nexus::record::ReplayParts { agency: None, narrative: None, answers: None };
    let e = Composition::replay_with(&record, &slots(), &mut start_world.branch(), parts, &versions(), &Value::Null).unwrap_err();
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
    let mut replay = comp.replay_begin(record, world, None, &versions(), &Value::Null).unwrap()?;
    let mut reports = Vec::new();
    while let Some((_, entry)) = replay.peek() {
        match entry {
            RunEntry::Step(s) => {
                schedule(comp, s.target_tick);
                let step = replay.step(comp, world, None, None, None).unwrap();
                if let Some(d) = step.divergence {
                    assert!(step.result.is_err(), "a step whose scheduling diverged is not stepped");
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
fn nx03_a_host_replay_reports_a_scheduling_input_the_host_left_out_or_added_as_the_first_divergence() {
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
    comp.step_tick_as("host:clock", &mut world, Some(&mut agency), None, &obs, 1, 100).unwrap();
    let (start_world, start_coordinator) = (world.branch(), comp.checkpoint());
    let mut record = comp.begin_run(&world, versions(), Value::Null).unwrap();
    let mut reports = Vec::new();
    for tick in 2..=4 {
        if tick == 3 {
            comp.wake(ScheduledPart::Agency, "host:look");
        }
        reports.push(comp.step_tick_recorded(Some("host:clock"), &mut world, Some(&mut agency), None, &obs, tick, 100, &mut record).unwrap());
    }
    let agency_runs: Vec<Tick> = record
        .entries
        .iter()
        .filter_map(|e| match e {
            RunEntry::Step(s) if matches!(s.outcome, StepOutcome::Committed { agency_ran: true, .. }) => Some(s.target_tick),
            _ => None,
        })
        .collect();
    assert_eq!(agency_runs, vec![3], "the woken agency ran at tick 3 only");

    let restored = || {
        let mut c = Composition::new("sess:sched", &slots(), &[&start_world]).unwrap();
        c.restore(&start_coordinator).unwrap();
        c
    };
    let step_index = |target: Tick| record.entries.iter().position(|e| matches!(e, RunEntry::Step(s) if s.target_tick == target)).unwrap();
    let interval = |c: &mut Composition| c.set_schedule(ScheduledPart::Agency, PartSchedule::every(10).unwrap());

    // The host gives its scheduling as the run had it: the replay follows the record.
    let replayed = host_replay_scheduled(&record, &mut restored(), &mut start_world.branch(), |c, t| {
        interval(c);
        if t == 3 {
            c.wake(ScheduledPart::Agency, "host:look");
        }
    });
    assert_eq!(replayed.map_err(|d| d.report), Ok(reports.clone()), "a faithful host replay");

    // The host leaves out the wake it gave before tick 3: the first divergence is at that step, the scheduling's wakes,
    // the agency's.
    let mut world_b = start_world.branch();
    let d = host_replay_scheduled(&record, &mut restored(), &mut world_b, |c, _| interval(c)).expect_err("a wake left out diverges");
    assert_eq!((d.entry, d.report.tick, d.report.component.as_str(), d.input.as_deref()), (Some(step_index(3)), 3, "scheduling", Some("wakes agency")), "{d:?}");
    assert_eq!(d.report.expected, nexus::json::encode(&Value::List(vec!["host:look".into()])));
    assert_eq!(d.report.actual, nexus::json::encode(&Value::Null), "the replaying host owed the agency no wake");
    assert_eq!(world_b.tick, 2, "the diverging step was not stepped");

    // The host gives the wake, and an extra one before tick 4 that the run did not have: the first divergence is there.
    let d = host_replay_scheduled(&record, &mut restored(), &mut start_world.branch(), |c, t| {
        interval(c);
        if t == 3 {
            c.wake(ScheduledPart::Agency, "host:look");
        }
        if t == 4 {
            c.wake(ScheduledPart::Agency, "host:extra");
        }
    })
    .expect_err("a wake the run did not have diverges");
    assert_eq!((d.entry, d.report.tick, d.report.component.as_str(), d.input.as_deref()), (Some(step_index(4)), 4, "scheduling", Some("wakes agency")), "{d:?}");
    assert_eq!(d.report.actual, nexus::json::encode(&Value::List(vec!["host:extra".into()])));

    // A host that does not set its interval again (the host's configuration, not in the coordinator's checkpoint)
    // diverges at the first step, at the agency's interval.
    let d = host_replay_scheduled(&record, &mut restored(), &mut start_world.branch(), |_, _| {}).expect_err("an interval left out diverges");
    assert_eq!((d.entry, d.report.component.as_str(), d.input.as_deref()), (Some(step_index(2)), "scheduling", Some("schedules agency")), "{d:?}");

    // The record-driven replay sets the scheduling from the record: no host gives it, and it follows the record.
    let replayed = Composition::replay(&record, &slots(), &mut start_world.branch(), None, &versions(), &Value::Null).unwrap();
    assert_eq!(replayed.map_err(|d| d.report), Ok(reports), "the record-driven replay sets the recorded scheduling");
}
