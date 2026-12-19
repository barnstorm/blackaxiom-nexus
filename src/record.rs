//! Recording and deterministic replay of coordinated compositions (NEXUS §19, I-18, I-19, NX-03).
//!
//! NEXUS §19: "Record accepted inputs, provider observations, external outcomes, content versions, random state, work
//! budgets, and scheduling order. Use canonical per-engine hashes and a composite manifest hash. Replay with live
//! dispatch disabled. Report the first divergent component, frontier, event, and input."
//!
//! A [`RunRecord`] is the record of a run, as data. It holds:
//!
//! - who took part: each provider's descriptor and the coordinator's (engine type and version), and the content
//!   version of each ([`Recording::content_versions`]);
//! - where it started: the coordinator's checkpoint, and the world's frontier and state hash ([`RunStart`]);
//! - the random state the run started from, as the host states it;
//! - every entry in the order it happened ([`RunEntry`]): an input the host gave between ticks (an intent of its
//!   own, a hand-over, something shown to the audience), with its result; and every step, committed or failed (format
//!   version [`RUN_RECORD_VERSION`] = 2 keeps the committed `world_frontier` on [`StepOutcome::Failed`] when the world
//!   committed at B3 before a later barrier failed; version 1 records migrate on load with `world_frontier: None` and
//!   compare failed steps without a frontier on their failure and hashes only), with who called for it, its target,
//!   budget and observer, what decided who took part (the clock's owner, the intervals, the wakes owed, the scopes
//!   suspended, the limits, the authority map), who did, and the canonical hash of each component after it with their
//!   composite;
//! - a [`TickRecord`] for every tick that committed: the intents submitted, the world's receipts, the events
//!   delivered, the final receipts, the routed requests, the narrative's inputs and the world's frontier;
//! - every answer the agency gave ([`Recording::decisions`]) and every answer the narrative gave
//!   ([`RunRecord::narrative_answers`]), in order, each under the canonical hash of what it was asked or told.
//!
//! [`Composition::replay`](crate::Composition::replay) runs a record on a branch of the world with nothing live: the
//! agency's answers come from the record ([`ReplayCollector`]), and so do the narrative's ([`ReplayNarrative`]) unless
//! the caller supplies a branch of the narrative to run again. An answer is given only to the request it was
//! recorded for. The first thing that differs is reported as a [`Divergence`].
//!
//! [`Composition::replay_with`](crate::Composition::replay_with) runs the real agency again instead ([`ReplayParts`]),
//! from a record begun at a coordinated checkpoint of a running session
//! ([`Composition::begin_run_with`](crate::Composition::begin_run_with) keeps the agency's state hash where it began):
//! only what came from outside the parts is taken from the record, the host's inputs between ticks (each compared with
//! the world's state after it) and the answers of the agency's decision providers ([`ExternalAnswers`], kept in
//! [`RunRecord::external_answers`]), so one replay serves a host session and a test composition alike.

use crate::contract::{DecisionCollector, InterventionDecision, NarrativeRequest, NarrativeRunner};
use crate::error::{ErrorCode, NexusError, Result};
use crate::id::{Frontier, Tick};
use crate::json;
use crate::message::{req, req_int, req_str, str_list, Event, Intent, Receipt};
use crate::provider::{journal, Observer, Provider, ServiceDescriptor};
use crate::shared::Shared;
use crate::value::Value;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

/// The format of a [`RunRecord`] as data.
pub const RUN_RECORD_FORMAT: &str = "nexus.run_record";

/// The current format version of a [`RunRecord`] as data (NEXUS §19).
///
/// Version 2 carries an optional `world_frontier` on [`StepOutcome::Failed`] when the world committed at B3 before a
/// later barrier failed (B4, B5, or B6). Version 1 records (written before this field existed) are migrated on load by
/// [`RunRecord::from_value`]: each failed step loads with `world_frontier: None` and is compared on its failure and
/// component hashes without treating an absent frontier as a divergence when the world hash matches.
pub const RUN_RECORD_VERSION: i64 = 2;

/// The calls a record keeps the answers of, by name.
pub mod call {
    pub const COLLECT_DECISIONS: &str = "collect_decisions";
    pub const COMMIT_DECISIONS: &str = "commit_decisions";
    pub const ABORT_DECISIONS: &str = "abort_decisions";
    pub const OBSERVE_EVENTS: &str = "observe_events";
    pub const APPLY_OUTCOME: &str = "apply_outcome";
    pub const RESYNCHRONIZE: &str = "resynchronize";
    pub const NARRATIVE_REQUEST: &str = "narrative_request";
    pub const DECISION_AUTHORIZATION: &str = "decision_authorization";
    pub const RUN_EPOCH: &str = "run_epoch";
    pub const PENDING_REQUESTS: &str = "pending_requests";
    pub const SUBMIT_NARRATIVE_INPUT: &str = "submit_narrative_input";
}

fn invalid(message: impl Into<String>) -> NexusError {
    NexusError::new(ErrorCode::InvalidSchema, message)
}

fn list_of<'a>(v: &'a Value, key: &str) -> Result<&'a [Value]> {
    req(v, key)?.as_list().ok_or_else(|| invalid(format!("{key} must be a list")))
}

fn string_map(v: &Value, key: &str) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    if let Some(m) = v.get(key).and_then(Value::as_map) {
        for (k, val) in m {
            out.insert(k.to_string(), val.as_str().ok_or_else(|| invalid(format!("{key} values must be strings")))?.to_string());
        }
    }
    Ok(out)
}

fn strings(m: &BTreeMap<String, String>) -> Value {
    Value::Map(m.iter().map(|(k, v)| (k.into(), v.as_str().into())).collect())
}

fn optional_frontier(v: &Value, key: &str) -> Result<Option<Frontier>> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(f) => Ok(Some(Frontier::from_value(f)?)),
    }
}

/// An error as a record keeps it.
pub fn error_value(e: &NexusError) -> Value {
    Value::map([("code", e.code.as_str().into()), ("message", e.message.as_str().into()), ("details", e.details.clone())])
}

/// The error a record kept.
pub fn error_from_value(v: &Value) -> Result<NexusError> {
    let code = ErrorCode::parse(&req_str(v, "code")?).ok_or_else(|| invalid("unknown error code in a record"))?;
    Ok(NexusError::new(code, req_str(v, "message")?).with_details(v.get("details").cloned().unwrap_or(Value::Null)))
}

/// A result as a record keeps it: `{ok: <value>}` or `{error: {code, message, details}}`.
pub fn result_value<T>(r: &Result<T>, ok: impl Fn(&T) -> Value) -> Value {
    match r {
        Ok(v) => Value::map([("ok", ok(v))]),
        Err(e) => Value::map([("error", error_value(e))]),
    }
}

/// Summary of one intent submitted at B3, carrying the canonical hash of its payload (NEXUS §19).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedIntent {
    pub operation_id: String,
    pub action_type: String,
    pub actor_ref: Option<String>,
    pub payload_hash: String,
    pub intent_hash: String,
}

impl RecordedIntent {
    /// Builds a recorded intent summary from a submitted [`Intent`].
    pub fn from_intent(intent: &Intent) -> Self {
        RecordedIntent {
            operation_id: intent.operation_id.clone(),
            action_type: intent.action_type.clone(),
            actor_ref: intent.actor_ref.clone(),
            payload_hash: json::hash(&intent.parameters),
            intent_hash: intent.payload_hash(),
        }
    }

    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::new();
        m.insert("operation_id".into(), self.operation_id.as_str().into());
        m.insert("action_type".into(), self.action_type.as_str().into());
        if let Some(a) = &self.actor_ref {
            m.insert("actor_ref".into(), a.as_str().into());
        }
        m.insert("payload_hash".into(), self.payload_hash.as_str().into());
        m.insert("intent_hash".into(), self.intent_hash.as_str().into());
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(RecordedIntent {
            operation_id: req_str(v, "operation_id")?,
            action_type: req_str(v, "action_type")?,
            actor_ref: v.get("actor_ref").and_then(Value::as_str).map(str::to_string),
            payload_hash: req_str(v, "payload_hash")?,
            intent_hash: req_str(v, "intent_hash")?,
        })
    }
}

/// One narrative input delivered to the narrative runner at B4 or B6 (NEXUS §12.3, §19).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedNarrativeInput {
    pub operation_id: String,
    pub input_type: String,
    pub payload: Value,
}

impl RecordedNarrativeInput {
    pub fn to_value(&self) -> Value {
        Value::map([
            ("operation_id", self.operation_id.as_str().into()),
            ("input_type", self.input_type.as_str().into()),
            ("payload", self.payload.clone()),
        ])
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(RecordedNarrativeInput {
            operation_id: req_str(v, "operation_id")?,
            input_type: req_str(v, "input_type")?,
            payload: req(v, "payload")?.clone(),
        })
    }
}

/// Complete record of one coordinated tick (NEXUS §19).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TickRecord {
    pub target_tick: Tick,
    pub budget: usize,
    pub observer: Observer,
    pub submitted_intents: Vec<RecordedIntent>,
    pub submitted_receipts: Vec<Receipt>,
    pub delivered_event_ids: Vec<String>,
    pub final_receipts: Vec<Receipt>,
    pub routed_requests: Vec<Value>,
    pub narrative_inputs: Vec<RecordedNarrativeInput>,
    pub world_frontier: Option<Frontier>,
    /// Canonical state hashes per component at the end of this tick (e.g. `"world"`, `"coordinator"`).
    pub component_hashes: BTreeMap<String, String>,
}

impl TickRecord {
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::new();
        m.insert("target_tick".into(), self.target_tick.into());
        m.insert("budget".into(), (self.budget as i64).into());
        m.insert("observer".into(), self.observer.to_value());
        m.insert("submitted_intents".into(), Value::List(self.submitted_intents.iter().map(RecordedIntent::to_value).collect()));
        m.insert("submitted_receipts".into(), Value::List(self.submitted_receipts.iter().map(Receipt::to_value).collect()));
        m.insert("delivered_event_ids".into(), Value::List(self.delivered_event_ids.iter().map(|s| s.as_str().into()).collect()));
        m.insert("final_receipts".into(), Value::List(self.final_receipts.iter().map(Receipt::to_value).collect()));
        m.insert("routed_requests".into(), Value::List(self.routed_requests.clone()));
        m.insert("narrative_inputs".into(), Value::List(self.narrative_inputs.iter().map(RecordedNarrativeInput::to_value).collect()));
        if let Some(f) = &self.world_frontier {
            m.insert("world_frontier".into(), f.to_value());
        }
        m.insert(
            "component_hashes".into(),
            Value::Map(self.component_hashes.iter().map(|(k, v)| (k.into(), v.as_str().into())).collect()),
        );
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let target_tick = req_int(v, "target_tick")?;
        let budget = usize::try_from(req_int(v, "budget")?)
            .map_err(|_| NexusError::new(ErrorCode::InvalidSchema, "budget must not be negative"))?;
        let observer = Observer::from_value(req(v, "observer")?)?;
        let list_of = |key: &str| -> Result<&[Value]> {
            req(v, key)?.as_list().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("{key} must be a list")))
        };
        let submitted_intents = list_of("submitted_intents")?.iter().map(RecordedIntent::from_value).collect::<Result<Vec<_>>>()?;
        let submitted_receipts = list_of("submitted_receipts")?.iter().map(Receipt::from_value).collect::<Result<Vec<_>>>()?;
        let delivered_event_ids = str_list(v, "delivered_event_ids")?;
        let final_receipts = list_of("final_receipts")?.iter().map(Receipt::from_value).collect::<Result<Vec<_>>>()?;
        let routed_requests = list_of("routed_requests")?.to_vec();
        let narrative_inputs = list_of("narrative_inputs")?.iter().map(RecordedNarrativeInput::from_value).collect::<Result<Vec<_>>>()?;
        let world_frontier = match v.get("world_frontier") {
            None | Some(Value::Null) => None,
            Some(f) => Some(Frontier::from_value(f)?),
        };
        let mut component_hashes = BTreeMap::new();
        if let Some(ch) = v.get("component_hashes").and_then(Value::as_map) {
            for (k, val) in ch {
                let s = val.as_str().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "component_hashes values must be strings"))?;
                component_hashes.insert(k.to_string(), s.to_string());
            }
        }
        Ok(TickRecord {
            target_tick,
            budget,
            observer,
            submitted_intents,
            submitted_receipts,
            delivered_event_ids,
            final_receipts,
            routed_requests,
            narrative_inputs,
            world_frontier,
            component_hashes,
        })
    }
}

/// The answer recorded for one call (NEXUS §19): what the agency or the narrative answered, or the error it failed
/// with. A replay gives it back to the same call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordedAnswer {
    /// `collect_decisions`: the intents.
    CollectDecisions(Vec<Intent>),
    /// `narrative_request`: the decision.
    NarrativeRequest(InterventionDecision),
    /// A call that answers nothing (`commit_decisions`, `abort_decisions`, `observe_events`, `apply_outcome`,
    /// `resynchronize`) and succeeded.
    Done,
    /// A narrative's answer: the epoch's result, the pending requests (a list), or the receipt of an input.
    Value(Value),
    /// The call failed.
    Failed(NexusError),
}

impl RecordedAnswer {
    fn of<T>(r: &Result<T>, ok: impl Fn(&T) -> RecordedAnswer) -> RecordedAnswer {
        match r {
            Ok(v) => ok(v),
            Err(e) => RecordedAnswer::Failed(e.clone()),
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            RecordedAnswer::CollectDecisions(intents) => Value::map([("kind", "collect_decisions".into()), ("intents", Value::List(intents.iter().map(Intent::to_value).collect()))]),
            RecordedAnswer::NarrativeRequest(dec) => Value::map([("kind", "narrative_request".into()), ("decision", dec.to_value())]),
            RecordedAnswer::Done => Value::map([("kind", "done".into())]),
            RecordedAnswer::Value(v) => Value::map([("kind", "value".into()), ("value", v.clone())]),
            RecordedAnswer::Failed(e) => Value::map([("kind", "failed".into()), ("error", error_value(e))]),
        }
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        match req_str(v, "kind")?.as_str() {
            "collect_decisions" => Ok(RecordedAnswer::CollectDecisions(list_of(v, "intents")?.iter().map(Intent::from_value).collect::<Result<Vec<_>>>()?)),
            "narrative_request" => Ok(RecordedAnswer::NarrativeRequest(InterventionDecision::from_value(req(v, "decision")?)?)),
            "done" => Ok(RecordedAnswer::Done),
            "value" => Ok(RecordedAnswer::Value(req(v, "value")?.clone())),
            "failed" => Ok(RecordedAnswer::Failed(error_from_value(req(v, "error")?)?)),
            other => Err(invalid(format!("unknown recorded answer kind {other:?}"))),
        }
    }
}

/// One recorded call and its answer (NEXUS §19): which call ([`call`]), the canonical hash of what was asked or
/// told, and what was answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedDecision {
    pub call: String,
    pub request_hash: String,
    pub answer: RecordedAnswer,
}

impl RecordedDecision {
    pub fn to_value(&self) -> Value {
        Value::map([("call", self.call.as_str().into()), ("request_hash", self.request_hash.as_str().into()), ("answer", self.answer.to_value())])
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(RecordedDecision { call: req_str(v, "call")?, request_hash: req_str(v, "request_hash")?, answer: RecordedAnswer::from_value(req(v, "answer")?)? })
    }
}

/// The ticks of a run that committed and the answers its agency gave (NEXUS §19, I-18): the part of a [`RunRecord`]
/// a host that keeps its own session record shares with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recording {
    pub session_id: String,
    pub content_versions: BTreeMap<String, String>,
    pub ticks: Vec<TickRecord>,
    pub decisions: Vec<RecordedDecision>,
}

impl Recording {
    pub fn new(session_id: impl Into<String>) -> Self {
        Recording {
            session_id: session_id.into(),
            content_versions: BTreeMap::new(),
            ticks: Vec::new(),
            decisions: Vec::new(),
        }
    }

    pub fn to_value(&self) -> Value {
        Value::map([
            ("session_id", self.session_id.as_str().into()),
            ("content_versions", Value::Map(self.content_versions.iter().map(|(k, v)| (k.into(), v.as_str().into())).collect())),
            ("ticks", Value::List(self.ticks.iter().map(TickRecord::to_value).collect())),
            ("decisions", Value::List(self.decisions.iter().map(RecordedDecision::to_value).collect())),
        ])
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let session_id = req_str(v, "session_id")?;
        let mut content_versions = BTreeMap::new();
        if let Some(cv) = v.get("content_versions").and_then(Value::as_map) {
            for (k, val) in cv {
                let s = val.as_str().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "content_versions values must be strings"))?;
                content_versions.insert(k.to_string(), s.to_string());
            }
        }
        let ticks_list = req(v, "ticks")?.as_list().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "ticks must be a list"))?;
        let ticks = ticks_list.iter().map(TickRecord::from_value).collect::<Result<Vec<_>>>()?;
        let dec_list = req(v, "decisions")?.as_list().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "decisions must be a list"))?;
        let decisions = dec_list.iter().map(RecordedDecision::from_value).collect::<Result<Vec<_>>>()?;
        Ok(Recording { session_id, content_versions, ticks, decisions })
    }

    /// Canonical hash of the entire recording.
    pub fn hash(&self) -> String {
        json::hash(&self.to_value())
    }
}

/// First divergence detected when replaying a [`Recording`] (NEXUS §19, I-18).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DivergenceReport {
    pub tick: Tick,
    pub component: String,
    pub expected: String,
    pub actual: String,
    pub first_differing_event: Option<String>,
    pub first_differing_receipt: Option<String>,
}

impl DivergenceReport {
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::new();
        m.insert("tick".into(), self.tick.into());
        m.insert("component".into(), self.component.as_str().into());
        m.insert("expected".into(), self.expected.as_str().into());
        m.insert("actual".into(), self.actual.as_str().into());
        if let Some(ev) = &self.first_differing_event {
            m.insert("first_differing_event".into(), ev.as_str().into());
        }
        if let Some(rc) = &self.first_differing_receipt {
            m.insert("first_differing_receipt".into(), rc.as_str().into());
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(DivergenceReport {
            tick: req_int(v, "tick")?,
            component: req_str(v, "component")?,
            expected: req_str(v, "expected")?,
            actual: req_str(v, "actual")?,
            first_differing_event: v.get("first_differing_event").and_then(Value::as_str).map(str::to_string),
            first_differing_receipt: v.get("first_differing_receipt").and_then(Value::as_str).map(str::to_string),
        })
    }
}

/// The canonical hash of what a call asked or told (NEXUS §19): the call's name and its request, as data.
pub fn call_hash(call: &str, request: Value) -> String {
    json::hash(&Value::map([("kind", call.into()), ("request", request)]))
}

/// Canonical request hash for a `collect_decisions` call (NEXUS §19): the tick, the world and its frontier, the
/// observer and the budget.
pub fn collect_request_hash(tick: Tick, world: &dyn Provider, observer: &Observer, budget: usize) -> Result<String> {
    let frontier = world.get_frontier(journal::WORLD)?;
    let req_val = Value::map([
        ("kind", "collect_decisions".into()),
        ("tick", tick.into()),
        ("world_id", world.describe().instance_id.as_str().into()),
        ("frontier", frontier.to_value()),
        ("observer", observer.to_value()),
        ("budget", (budget as i64).into()),
    ]);
    Ok(json::hash(&req_val))
}

/// Canonical request hash for a `narrative_request` call (NEXUS §19).
pub fn narrative_request_hash(req: &NarrativeRequest) -> String {
    let req_val = Value::map([("kind", "narrative_request".into()), ("request", req.to_value())]);
    json::hash(&req_val)
}

fn tx_hash(call: &str, tx_id: &str) -> String {
    call_hash(call, Value::map([("tx_id", tx_id.into())]))
}

fn events_hash(events: &[Shared<Event>]) -> String {
    call_hash(call::OBSERVE_EVENTS, Value::List(events.iter().map(|e| e.to_value()).collect()))
}

fn outcome_hash(receipt: &Receipt) -> String {
    call_hash(call::APPLY_OUTCOME, receipt.to_value())
}

fn resynchronize_hash(observer: &Observer, frontier: &Frontier) -> String {
    call_hash(call::RESYNCHRONIZE, Value::map([("observer", observer.to_value()), ("frontier", frontier.to_value())]))
}

fn epoch_hash(world: &dyn Provider, observer: &Observer, budget: usize) -> Result<String> {
    let frontier = world.get_frontier(journal::WORLD)?;
    Ok(call_hash(
        call::RUN_EPOCH,
        Value::map([("world_id", world.describe().instance_id.as_str().into()), ("frontier", frontier.to_value()), ("observer", observer.to_value()), ("budget", (budget as i64).into())]),
    ))
}

fn pending_hash() -> String {
    call_hash(call::PENDING_REQUESTS, Value::Null)
}

fn input_hash(operation_id: &str, input_type: &str, payload: &Value) -> String {
    call_hash(call::SUBMIT_NARRATIVE_INPUT, Value::map([("operation_id", operation_id.into()), ("input_type", input_type.into()), ("payload", payload.clone())]))
}

/// Wraps any [`DecisionCollector`] and records every call it receives with its answer (NEXUS §19): what it decided,
/// what it was told (the events observed, the outcomes applied, the transactions committed and aborted) and what
/// it failed at. A collector's answers are the host's own where the host's code decides, so nothing but the record
/// can give them again.
pub struct RecordedCollector<C> {
    inner: C,
    decisions: Vec<RecordedDecision>,
}

impl<C: DecisionCollector> RecordedCollector<C> {
    pub fn new(inner: C) -> Self {
        RecordedCollector { inner, decisions: Vec::new() }
    }

    pub fn inner(&self) -> &C {
        &self.inner
    }

    pub fn inner_mut(&mut self) -> &mut C {
        &mut self.inner
    }

    pub fn decisions(&self) -> &[RecordedDecision] {
        &self.decisions
    }

    pub fn into_decisions(self) -> Vec<RecordedDecision> {
        self.decisions
    }

    fn record<T>(&mut self, call: &str, request_hash: String, r: &Result<T>, ok: impl Fn(&T) -> RecordedAnswer) {
        self.decisions.push(RecordedDecision { call: call.into(), request_hash, answer: RecordedAnswer::of(r, ok) });
    }
}

impl<C: DecisionCollector> DecisionCollector for RecordedCollector<C> {
    fn collect_decisions(&mut self, tx_id: &str, tick: Tick, world: &dyn Provider, observer: &Observer, budget: usize) -> Result<Vec<Intent>> {
        let request_hash = collect_request_hash(tick, world, observer, budget)?;
        let r = self.inner.collect_decisions(tx_id, tick, world, observer, budget);
        self.record(call::COLLECT_DECISIONS, request_hash, &r, |intents| RecordedAnswer::CollectDecisions(intents.clone()));
        r
    }

    fn commit_decisions(&mut self, tx_id: &str) -> Result<()> {
        let r = self.inner.commit_decisions(tx_id);
        self.record(call::COMMIT_DECISIONS, tx_hash(call::COMMIT_DECISIONS, tx_id), &r, |_| RecordedAnswer::Done);
        r
    }

    fn abort_decisions(&mut self, tx_id: &str) -> Result<()> {
        let r = self.inner.abort_decisions(tx_id);
        self.record(call::ABORT_DECISIONS, tx_hash(call::ABORT_DECISIONS, tx_id), &r, |_| RecordedAnswer::Done);
        r
    }

    fn join_wire(&mut self, wire: &crate::Wire) {
        self.inner.join_wire(wire);
    }

    fn observe_typed(&mut self, events: &[Shared<crate::TypedEvent>], wire: &crate::Wire) -> Result<()> {
        let r = self.inner.observe_typed(events, wire);
        let text: Vec<_> = events.iter().map(|e| Shared::new(wire.text_event(e))).collect();
        self.record(call::OBSERVE_EVENTS, events_hash(&text), &r, |_| RecordedAnswer::Done);
        r
    }

    fn observe_events(&mut self, events: &[Shared<Event>]) -> Result<()> {
        let r = self.inner.observe_events(events);
        self.record(call::OBSERVE_EVENTS, events_hash(events), &r, |_| RecordedAnswer::Done);
        r
    }

    fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
        let r = self.inner.apply_outcome(receipt);
        self.record(call::APPLY_OUTCOME, outcome_hash(receipt), &r, |_| RecordedAnswer::Done);
        r
    }

    fn resynchronize(&mut self, world: &dyn Provider, observer: &Observer, frontier: &Frontier) -> Result<()> {
        let r = self.inner.resynchronize(world, observer, frontier);
        self.record(call::RESYNCHRONIZE, resynchronize_hash(observer, frontier), &r, |_| RecordedAnswer::Done);
        r
    }

    fn narrative_request(&mut self, req: &NarrativeRequest) -> Result<InterventionDecision> {
        let r = self.inner.narrative_request(req);
        self.record(call::NARRATIVE_REQUEST, narrative_request_hash(req), &r, |d| RecordedAnswer::NarrativeRequest(d.clone()));
        r
    }

    fn decision_authorization(&mut self, actor_id: &str) -> Option<(String, u64)> {
        let auth = self.inner.decision_authorization(actor_id);
        if let Some((issuer, epoch)) = &auth {
            let request_hash = call_hash(call::DECISION_AUTHORIZATION, Value::from(actor_id));
            let val = Value::map([("issuer_id", issuer.as_str().into()), ("epoch", (*epoch as i64).into())]);
            self.decisions.push(RecordedDecision { call: call::DECISION_AUTHORIZATION.into(), request_hash, answer: RecordedAnswer::Value(val) });
        }
        auth
    }

    fn state_hash(&self) -> Option<String> {
        self.inner.state_hash()
    }

    fn observer(&self) -> Option<Observer> {
        self.inner.observer()
    }
}

/// Answers from outside the composition's parts that a part's decision depends on (NEXUS 19: "Record ... external
/// outcomes"): a decision provider's answer to an agency (ORACLE, a game's planner), a host's answer to a question it
/// is put. A part asks through it with [`ask`](Self::ask). Recording, the live answer is taken and kept under the
/// source's name and the canonical hash of the question; replaying, the recorded answer is given back, in order and
/// only to the question it was recorded for, and nothing live is called (live dispatch disabled). The recorded answers
/// go in [`RunRecord::external_answers`], so that a replay runs the real agency again with only these answers taken
/// from the record ([`ReplayParts`]). A clone is the same log: the part and the caller each hold one.
#[derive(Clone)]
pub struct ExternalAnswers {
    state: std::rc::Rc<RefCell<ExternalState>>,
}

enum ExternalState {
    Recording(Vec<RecordedDecision>),
    Replaying(AnswerLog),
}

impl ExternalAnswers {
    /// A log that takes each answer live and keeps it.
    pub fn recording() -> Self {
        ExternalAnswers { state: std::rc::Rc::new(RefCell::new(ExternalState::Recording(Vec::new()))) }
    }

    /// A log that gives `answers` back and calls nothing live.
    pub fn replaying(answers: &[RecordedDecision]) -> Self {
        ExternalAnswers { state: std::rc::Rc::new(RefCell::new(ExternalState::Replaying(AnswerLog::new(answers.to_vec())))) }
    }

    /// Asks `source` the question `request`. Recording: `live` answers, and the answer (or its failure) is kept.
    /// Replaying: the recorded answer for this source and question, or `PreconditionFailed` where the record holds
    /// another question or none (the replay has left the record: [`last_mismatch`](Self::last_mismatch)); `live` is not
    /// called.
    pub fn ask(&self, source: &str, request: &Value, live: impl FnOnce() -> Result<Value>) -> Result<Value> {
        let request_hash = call_hash(source, request.clone());
        let recording = matches!(*self.state.borrow(), ExternalState::Recording(_));
        if recording {
            let r = live();
            if let ExternalState::Recording(list) = &mut *self.state.borrow_mut() {
                list.push(RecordedDecision { call: source.into(), request_hash, answer: RecordedAnswer::of(&r, |v| RecordedAnswer::Value(v.clone())) });
            }
            return r;
        }
        let state = self.state.borrow();
        let ExternalState::Replaying(log) = &*state else { unreachable!("not recording") };
        match log.next(source, request_hash)? {
            RecordedAnswer::Value(v) => Ok(v),
            RecordedAnswer::Failed(e) => Err(e),
            _ => Err(wrong_kind(source)),
        }
    }

    /// The answers kept, in order (none while replaying).
    pub fn recorded(&self) -> Vec<RecordedDecision> {
        match &*self.state.borrow() {
            ExternalState::Recording(list) => list.clone(),
            ExternalState::Replaying(_) => Vec::new(),
        }
    }

    /// Where a replay left the record, if it has.
    pub fn last_mismatch(&self) -> Option<ReplayMismatch> {
        match &*self.state.borrow() {
            ExternalState::Replaying(log) => log.mismatch(),
            ExternalState::Recording(_) => None,
        }
    }

    /// The first recorded answer a replay has not asked for, if any is left.
    pub fn unasked(&self) -> Option<RecordedDecision> {
        match &*self.state.borrow() {
            ExternalState::Replaying(log) => log.unasked().cloned(),
            ExternalState::Recording(_) => None,
        }
    }
}

/// What a replay runs again and what it answers from the record ([`Composition::replay_with`](crate::Composition::replay_with)):
/// a branch of the agency to decide again (none: its answers are the record's, [`ReplayCollector`]), a branch of the
/// narrative (none: [`ReplayNarrative`]), and the [`ExternalAnswers`] that agency asks its providers through, set to
/// replay [`RunRecord::external_answers`], so that the replay checks every answer was asked as recorded.
#[derive(Default)]
pub struct ReplayParts<'a> {
    pub agency: Option<&'a mut dyn DecisionCollector>,
    pub narrative: Option<&'a mut dyn NarrativeRunner>,
    pub answers: Option<&'a ExternalAnswers>,
}

/// Wraps any [`NarrativeRunner`] and records every call it receives with its answer (NEXUS §19): each epoch's
/// result, the requests it had pending when asked, and the receipt of each input it was given.
pub struct RecordedNarrative<N> {
    inner: N,
    answers: RefCell<Vec<RecordedDecision>>,
}

impl<N: NarrativeRunner> RecordedNarrative<N> {
    pub fn new(inner: N) -> Self {
        RecordedNarrative { inner, answers: RefCell::new(Vec::new()) }
    }

    pub fn inner(&self) -> &N {
        &self.inner
    }

    pub fn into_answers(self) -> Vec<RecordedDecision> {
        self.answers.into_inner()
    }
}

impl<N: NarrativeRunner> NarrativeRunner for RecordedNarrative<N> {
    fn run_epoch(&mut self, world: &dyn Provider, observer: &Observer, budget: usize) -> Result<Value> {
        let request_hash = epoch_hash(world, observer, budget)?;
        let r = self.inner.run_epoch(world, observer, budget);
        self.answers.get_mut().push(RecordedDecision { call: call::RUN_EPOCH.into(), request_hash, answer: RecordedAnswer::of(&r, |v| RecordedAnswer::Value(v.clone())) });
        r
    }

    fn pending_requests(&self) -> Vec<Value> {
        let requests = self.inner.pending_requests();
        self.answers.borrow_mut().push(RecordedDecision { call: call::PENDING_REQUESTS.into(), request_hash: pending_hash(), answer: RecordedAnswer::Value(Value::List(requests.clone())) });
        requests
    }

    fn submit_narrative_input(&mut self, operation_id: &str, input_type: &str, payload: Value) -> Result<Receipt> {
        let request_hash = input_hash(operation_id, input_type, &payload);
        let r = self.inner.submit_narrative_input(operation_id, input_type, payload);
        self.answers.get_mut().push(RecordedDecision { call: call::SUBMIT_NARRATIVE_INPUT.into(), request_hash, answer: RecordedAnswer::of(&r, |receipt| RecordedAnswer::Value(receipt.to_value())) });
        r
    }
}

/// Where a replay asked something the record does not answer next: the position in the record, the call recorded
/// there and its request hash, and the call the replay made with its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayMismatch {
    pub index: usize,
    pub expected_call: String,
    pub actual_call: String,
    pub expected: String,
    pub actual: String,
}

const END_OF_RECORD: &str = "<end of record>";

/// Recorded answers, given back in order and only to the request each was recorded for (NEXUS §19: "Do not reuse a
/// result for a different request or binding").
struct AnswerLog {
    answers: Vec<RecordedDecision>,
    cursor: Cell<usize>,
    mismatch: RefCell<Option<ReplayMismatch>>,
}

impl AnswerLog {
    fn new(answers: Vec<RecordedDecision>) -> Self {
        AnswerLog { answers, cursor: Cell::new(0), mismatch: RefCell::new(None) }
    }

    /// The answer recorded next, if it was recorded for this call and this request. Otherwise the mismatch is kept
    /// and the call fails `PreconditionFailed`: from then on every call fails, since the replay has left the record.
    fn next(&self, call: &str, request_hash: String) -> Result<RecordedAnswer> {
        let index = self.cursor.get();
        if self.mismatch.borrow().is_none() {
            match self.answers.get(index) {
                Some(rec) if rec.call == call && rec.request_hash == request_hash => {
                    self.cursor.set(index + 1);
                    return Ok(rec.answer.clone());
                }
                Some(rec) => {
                    *self.mismatch.borrow_mut() =
                        Some(ReplayMismatch { index, expected_call: rec.call.clone(), actual_call: call.into(), expected: rec.request_hash.clone(), actual: request_hash.clone() });
                }
                None => {
                    *self.mismatch.borrow_mut() =
                        Some(ReplayMismatch { index, expected_call: END_OF_RECORD.into(), actual_call: call.into(), expected: END_OF_RECORD.into(), actual: request_hash.clone() });
                }
            }
        }
        let m = self.mismatch.borrow().clone().expect("a mismatch was just kept");
        Err(NexusError::new(
            ErrorCode::PreconditionFailed,
            format!("the replay asked {call} ({request_hash}) where the record answers {} ({}) at position {}", m.expected_call, m.expected, m.index),
        )
        .with_details(Value::map([("expected", m.expected.as_str().into()), ("actual", m.actual.as_str().into())])))
    }

    fn mismatch(&self) -> Option<ReplayMismatch> {
        self.mismatch.borrow().clone()
    }

    /// The first recorded answer the replay has not asked for, if any is left.
    fn unasked(&self) -> Option<&RecordedDecision> {
        self.answers.get(self.cursor.get())
    }
}

fn wrong_kind(call: &str) -> NexusError {
    NexusError::new(ErrorCode::InvalidSchema, format!("the record answers {call} with an answer of another kind"))
}

/// Answers a [`DecisionCollector`]'s calls from a record: the simulated host results of a replay (NEXUS §19, I-18).
/// Every call is checked against the record by its canonical request hash, what the agency is told as well as what
/// it is asked, and is given the recorded answer or the recorded failure. Nothing live is called.
pub struct ReplayCollector {
    log: AnswerLog,
    /// The observer the run's agency declared for the step being replayed (`DecisionCollector::observer`), which the
    /// replay sets from the recorded step's scheduling, so the agency reads under the same one.
    pub declared: Option<Observer>,
}

impl ReplayCollector {
    pub fn new(decisions: Vec<RecordedDecision>) -> Self {
        ReplayCollector { log: AnswerLog::new(decisions), declared: None }
    }

    pub fn from_recording(recording: &Recording) -> Self {
        Self::new(recording.decisions.clone())
    }

    /// Where the replay left the record, if it has.
    pub fn last_mismatch(&self) -> Option<ReplayMismatch> {
        self.log.mismatch()
    }

    /// The first recorded answer the replay has not asked for, if any is left.
    pub fn unasked(&self) -> Option<&RecordedDecision> {
        self.log.unasked()
    }

    fn done(&self, call: &str, request_hash: String) -> Result<()> {
        match self.log.next(call, request_hash)? {
            RecordedAnswer::Done => Ok(()),
            RecordedAnswer::Failed(e) => Err(e),
            _ => Err(wrong_kind(call)),
        }
    }
}

impl DecisionCollector for ReplayCollector {
    fn observer(&self) -> Option<Observer> {
        self.declared.clone()
    }

    fn collect_decisions(&mut self, _tx_id: &str, tick: Tick, world: &dyn Provider, observer: &Observer, budget: usize) -> Result<Vec<Intent>> {
        match self.log.next(call::COLLECT_DECISIONS, collect_request_hash(tick, world, observer, budget)?)? {
            RecordedAnswer::CollectDecisions(intents) => Ok(intents),
            RecordedAnswer::Failed(e) => Err(e),
            _ => Err(wrong_kind(call::COLLECT_DECISIONS)),
        }
    }

    fn commit_decisions(&mut self, tx_id: &str) -> Result<()> {
        self.done(call::COMMIT_DECISIONS, tx_hash(call::COMMIT_DECISIONS, tx_id))
    }

    fn abort_decisions(&mut self, tx_id: &str) -> Result<()> {
        self.done(call::ABORT_DECISIONS, tx_hash(call::ABORT_DECISIONS, tx_id))
    }

    fn observe_events(&mut self, events: &[Shared<Event>]) -> Result<()> {
        self.done(call::OBSERVE_EVENTS, events_hash(events))
    }

    fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
        self.done(call::APPLY_OUTCOME, outcome_hash(receipt))
    }

    fn resynchronize(&mut self, _world: &dyn Provider, observer: &Observer, frontier: &Frontier) -> Result<()> {
        self.done(call::RESYNCHRONIZE, resynchronize_hash(observer, frontier))
    }

    fn narrative_request(&mut self, req: &NarrativeRequest) -> Result<InterventionDecision> {
        match self.log.next(call::NARRATIVE_REQUEST, narrative_request_hash(req))? {
            RecordedAnswer::NarrativeRequest(decision) => Ok(decision),
            RecordedAnswer::Failed(e) => Err(e),
            _ => Err(wrong_kind(call::NARRATIVE_REQUEST)),
        }
    }

    fn decision_authorization(&mut self, actor_id: &str) -> Option<(String, u64)> {
        let request_hash = call_hash(call::DECISION_AUTHORIZATION, Value::from(actor_id));
        if !self.log.unasked().is_some_and(|r| r.call == call::DECISION_AUTHORIZATION && r.request_hash == request_hash) {
            return None;
        }
        match self.log.next(call::DECISION_AUTHORIZATION, request_hash) {
            Ok(RecordedAnswer::Value(v)) => {
                let issuer = v.get("issuer_id").and_then(Value::as_str)?.to_string();
                let epoch = u64::try_from(v.get("epoch").and_then(Value::as_int)?).ok()?;
                Some((issuer, epoch))
            }
            _ => None,
        }
    }
}

/// Answers a [`NarrativeRunner`]'s calls from a record (NEXUS §19): the narrative of a replay where there is no
/// branch of the narrative to run again. Each epoch gives the recorded result, the pending requests are the recorded
/// ones, and an input is given the recorded receipt, each only where the replay asks what the original was asked.
pub struct ReplayNarrative {
    log: AnswerLog,
}

impl ReplayNarrative {
    pub fn new(answers: Vec<RecordedDecision>) -> Self {
        ReplayNarrative { log: AnswerLog::new(answers) }
    }

    /// Where the replay left the record, if it has.
    pub fn last_mismatch(&self) -> Option<ReplayMismatch> {
        self.log.mismatch()
    }

    /// The first recorded answer the replay has not asked for, if any is left.
    pub fn unasked(&self) -> Option<&RecordedDecision> {
        self.log.unasked()
    }
}

impl NarrativeRunner for ReplayNarrative {
    fn run_epoch(&mut self, world: &dyn Provider, observer: &Observer, budget: usize) -> Result<Value> {
        match self.log.next(call::RUN_EPOCH, epoch_hash(world, observer, budget)?)? {
            RecordedAnswer::Value(v) => Ok(v),
            RecordedAnswer::Failed(e) => Err(e),
            _ => Err(wrong_kind(call::RUN_EPOCH)),
        }
    }

    /// The recorded requests. Where the record does not answer this call next, there are none, and the mismatch is
    /// kept for the replay to report.
    fn pending_requests(&self) -> Vec<Value> {
        match self.log.next(call::PENDING_REQUESTS, pending_hash()) {
            Ok(RecordedAnswer::Value(Value::List(requests))) => requests,
            _ => Vec::new(),
        }
    }

    fn submit_narrative_input(&mut self, operation_id: &str, input_type: &str, payload: Value) -> Result<Receipt> {
        match self.log.next(call::SUBMIT_NARRATIVE_INPUT, input_hash(operation_id, input_type, &payload))? {
            RecordedAnswer::Value(receipt) => Receipt::from_value(&receipt),
            RecordedAnswer::Failed(e) => Err(e),
            _ => Err(wrong_kind(call::SUBMIT_NARRATIVE_INPUT)),
        }
    }
}

/// Where a recorded run started (NEXUS §18, §19): the coordinator's checkpoint, and the world's frontier and
/// canonical state hash. A replay restores the one and is given a branch of the world as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunStart {
    pub coordinator: Value,
    pub world_frontier: Frontier,
    pub world_hash: String,
    /// The canonical hash of the agency's decision state where the record began, where the agency has one
    /// ([`DecisionCollector::state_hash`]): a replay that runs the agency again starts only from that state.
    pub agency_hash: Option<String>,
}

/// An input the host gave between ticks (NEXUS §19: accepted inputs), with its result. `call` is one of the
/// composition's own inputs, `submit` (an intent of the host's own: `issuer`, `state_family`, `partition`, `intent`),
/// `hand_off` (the hand-over request) or `presentation` (`issuer`, `shown`), whose `result` is `{ok: ..}` (the receipt,
/// or the event committed) or `{error: ..}`; or any other name, an input the host gave one of its own parts (an
/// outcome it reports, a narrative input, a cohort change, an observation demand, post-tick work: recorded with
/// [`Composition::input_recorded`](crate::Composition::input_recorded)), with the arguments and the result as the host
/// gives them, which the host gives again in a replay ([`Replay::host_input`](crate::compose::Replay::host_input)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedInput {
    pub call: String,
    pub args: Value,
    pub result: Value,
    /// The world's canonical state hash after the input, where it was taken (a host's intent, a host's own input): a
    /// replay that gives the input again compares it, so a changed input is the divergence where it happened.
    pub world_hash: Option<String>,
    /// The canonical hash of each other component the input reached, after it, by name (`agency`: its
    /// [`DecisionCollector::state_hash`](crate::DecisionCollector::state_hash)), compared the same way.
    pub component_hashes: BTreeMap<String, String>,
}

/// The inputs a record keeps, by name.
pub mod input {
    pub const SUBMIT: &str = "submit";
    pub const HAND_OFF: &str = "hand_off";
    pub const PRESENTATION: &str = "presentation";

    /// Whether `call` is one of the composition's own inputs, which it gives again itself in a replay; any other is the
    /// host's.
    pub fn is_composition_input(call: &str) -> bool {
        matches!(call, SUBMIT | HAND_OFF | PRESENTATION)
    }
}

/// How a recorded step ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    /// The tick committed. `tick` is the position of its [`TickRecord`] in [`Recording::ticks`]; the rest is what the
    /// tick record does not hold: whether the agency and the narrative took part (the scheduling order as it fell
    /// out), the narrative's epoch result and the requests it had pending, and a gap found in the world's journal.
    Committed { tick: usize, agency_ran: bool, narrative_ran: bool, narrative_epoch: Option<Value>, narrative_requests: Vec<Value>, history_gap: Option<Value> },
    /// The step failed with this error. A failed step is part of the run: it used a transaction id, and what it left
    /// (the transaction's decision, the receipts owed) is in the hashes that follow. When the world committed at B3
    /// before a later barrier failed (B4, B5, or B6), `world_frontier` carries the frontier the world reached; when
    /// the step failed before the world committed (or in a migrated version 1 record written before this field
    /// existed), it is `None`.
    Failed { code: ErrorCode, message: String, world_frontier: Option<Frontier> },
}

/// One step of a recorded run (NEXUS §19): who called for it and with what (work budget, observer), which parts were
/// handed to it, what decided who took part (`scheduling`: the clock's owner, the intervals, the wakes owed, the
/// scopes suspended, the limits, the authority map and the journals' retention, as they stood when it began), how it
/// ended, and the canonical hash of each component after it with the composite of those hashes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedStep {
    pub caller: Option<String>,
    pub target_tick: Tick,
    pub budget: usize,
    pub observer: Observer,
    pub with_agency: bool,
    pub with_narrative: bool,
    pub scheduling: Value,
    pub outcome: StepOutcome,
    pub component_hashes: BTreeMap<String, String>,
    pub composite_hash: String,
}

/// The composite of a set of component hashes (NEXUS §19: "a composite manifest hash"): the canonical hash of the
/// components' hashes by name.
pub fn composite_hash(component_hashes: &BTreeMap<String, String>) -> String {
    json::hash(&strings(component_hashes))
}

/// One entry of a recorded run, in the order it happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunEntry {
    Input(RecordedInput),
    Step(RecordedStep),
}

impl RunEntry {
    pub fn to_value(&self) -> Value {
        match self {
            RunEntry::Input(i) => {
                let mut m = BTreeMap::from([
                    ("kind".into(), Value::from("input")),
                    ("call".into(), i.call.as_str().into()),
                    ("args".into(), i.args.clone()),
                    ("result".into(), i.result.clone()),
                ]);
                if let Some(h) = &i.world_hash {
                    m.insert("world_hash".into(), h.as_str().into());
                }
                if !i.component_hashes.is_empty() {
                    m.insert("component_hashes".into(), strings(&i.component_hashes));
                }
                Value::Map(m.into())
            }
            RunEntry::Step(s) => {
                let mut m = BTreeMap::from([
                    ("kind".into(), Value::from("step")),
                    ("target_tick".into(), s.target_tick.into()),
                    ("budget".into(), (s.budget as i64).into()),
                    ("observer".into(), s.observer.to_value()),
                    ("with_agency".into(), s.with_agency.into()),
                    ("with_narrative".into(), s.with_narrative.into()),
                    ("scheduling".into(), s.scheduling.clone()),
                    ("component_hashes".into(), strings(&s.component_hashes)),
                    ("composite_hash".into(), s.composite_hash.as_str().into()),
                ]);
                if let Some(caller) = &s.caller {
                    m.insert("caller".into(), caller.as_str().into());
                }
                let outcome = match &s.outcome {
                    StepOutcome::Committed { tick, agency_ran, narrative_ran, narrative_epoch, narrative_requests, history_gap } => {
                        let mut o = BTreeMap::from([
                            ("committed".into(), Value::from(true)),
                            ("tick".into(), (*tick as i64).into()),
                            ("agency_ran".into(), (*agency_ran).into()),
                            ("narrative_ran".into(), (*narrative_ran).into()),
                            ("narrative_requests".into(), Value::List(narrative_requests.clone())),
                        ]);
                        // An epoch that answered null is told from no epoch by the key being there.
                        if let Some(epoch) = narrative_epoch {
                            o.insert("narrative_epoch".into(), epoch.clone());
                        }
                        if let Some(gap) = history_gap {
                            o.insert("history_gap".into(), gap.clone());
                        }
                        Value::Map(o.into())
                    }
                    StepOutcome::Failed { code, message, world_frontier } => {
                        let mut o = BTreeMap::from([
                            ("committed".into(), Value::from(false)),
                            ("code".into(), code.as_str().into()),
                            ("message".into(), message.as_str().into()),
                        ]);
                        if let Some(f) = world_frontier {
                            o.insert("world_frontier".into(), f.to_value());
                        }
                        Value::Map(o.into())
                    }
                };
                m.insert("outcome".into(), outcome);
                Value::Map(m.into())
            }
        }
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        match req_str(v, "kind")?.as_str() {
            "input" => Ok(RunEntry::Input(RecordedInput {
                call: req_str(v, "call")?,
                args: req(v, "args")?.clone(),
                result: req(v, "result")?.clone(),
                world_hash: v.get("world_hash").and_then(Value::as_str).map(str::to_string),
                component_hashes: if v.get("component_hashes").is_some() { string_map(v, "component_hashes")? } else { BTreeMap::new() },
            })),
            "step" => {
                let flag = |v: &Value, key: &str| v.get(key).and_then(Value::as_bool).ok_or_else(|| invalid(format!("{key} must be true or false")));
                let o = req(v, "outcome")?;
                let outcome = if flag(o, "committed")? {
                    StepOutcome::Committed {
                        tick: usize::try_from(req_int(o, "tick")?).map_err(|_| invalid("a step's tick record position must not be negative"))?,
                        agency_ran: flag(o, "agency_ran")?,
                        narrative_ran: flag(o, "narrative_ran")?,
                        narrative_epoch: o.get("narrative_epoch").cloned(),
                        narrative_requests: list_of(o, "narrative_requests")?.to_vec(),
                        history_gap: o.get("history_gap").cloned(),
                    }
                } else {
                    StepOutcome::Failed {
                        code: ErrorCode::parse(&req_str(o, "code")?).ok_or_else(|| invalid("unknown error code in a step's outcome"))?,
                        message: req_str(o, "message")?,
                        world_frontier: optional_frontier(o, "world_frontier")?,
                    }
                };
                Ok(RunEntry::Step(RecordedStep {
                    caller: v.get("caller").and_then(Value::as_str).map(str::to_string),
                    target_tick: req_int(v, "target_tick")?,
                    budget: usize::try_from(req_int(v, "budget")?).map_err(|_| invalid("budget must not be negative"))?,
                    observer: Observer::from_value(req(v, "observer")?)?,
                    with_agency: flag(v, "with_agency")?,
                    with_narrative: flag(v, "with_narrative")?,
                    scheduling: req(v, "scheduling")?.clone(),
                    outcome,
                    component_hashes: string_map(v, "component_hashes")?,
                    composite_hash: req_str(v, "composite_hash")?,
                }))
            }
            other => Err(invalid(format!("unknown run entry kind {other:?}"))),
        }
    }
}

/// The record of a run (NEXUS §19; the module comment lists what it holds). Begun with
/// [`Composition::begin_run`](crate::Composition::begin_run), written by the composition's recorded calls
/// (`step_tick_recorded`, `submit_recorded`, `hand_off_recorded`, `present_recorded`), and replayed by
/// [`Composition::replay`](crate::Composition::replay).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRecord {
    /// The session, the content version of each component, the tick record of every tick that committed, and every
    /// answer the agency gave.
    pub recording: Recording,
    /// Who took part, by instance id: the descriptor of each provider the composition was built from, and the
    /// coordinator's own under the session id.
    pub components: BTreeMap<String, ServiceDescriptor>,
    /// The random state the run started from, as the host states it; null where no part draws.
    pub random_state: Value,
    pub start: RunStart,
    pub entries: Vec<RunEntry>,
    /// Every answer the narrative gave, in order.
    pub narrative_answers: Vec<RecordedDecision>,
    /// Every answer from outside the parts that a part asked for, in order ([`ExternalAnswers`]): a decision
    /// provider's, a host's. Filled by the caller from the log its parts asked through.
    pub external_answers: Vec<RecordedDecision>,
}

impl RunRecord {
    pub fn to_value(&self) -> Value {
        let mut start = BTreeMap::from([
            ("coordinator".into(), self.start.coordinator.clone()),
            ("world_frontier".into(), self.start.world_frontier.to_value()),
            ("world_hash".into(), self.start.world_hash.as_str().into()),
        ]);
        if let Some(h) = &self.start.agency_hash {
            start.insert("agency_hash".into(), h.as_str().into());
        }
        let mut m = BTreeMap::from([
            ("format".into(), Value::from(RUN_RECORD_FORMAT)),
            ("version".into(), RUN_RECORD_VERSION.into()),
            ("recording".into(), self.recording.to_value()),
            ("components".into(), Value::Map(self.components.iter().map(|(id, d)| (id.into(), d.to_value())).collect())),
            ("random_state".into(), self.random_state.clone()),
            ("start".into(), Value::Map(start.into())),
            ("entries".into(), Value::List(self.entries.iter().map(RunEntry::to_value).collect())),
            ("narrative_answers".into(), Value::List(self.narrative_answers.iter().map(RecordedDecision::to_value).collect())),
        ]);
        // A record with no external answer is written as it was before they were kept.
        if !self.external_answers.is_empty() {
            m.insert("external_answers".into(), Value::List(self.external_answers.iter().map(RecordedDecision::to_value).collect()));
        }
        Value::Map(m.into())
    }

    /// Reads a record of format [`RUN_RECORD_FORMAT`] at version 1 (migrated on load: [`StepOutcome::Failed`] has
    /// `world_frontier: None`, compared on failure and component hashes only) or version [`RUN_RECORD_VERSION`] (2).
    /// Any other format or version is refused (`InvalidSchema`).
    pub fn from_value(v: &Value) -> Result<Self> {
        if v.get("format").and_then(Value::as_str) != Some(RUN_RECORD_FORMAT) {
            return Err(invalid(format!("not a run record: its format is not {RUN_RECORD_FORMAT}")));
        }
        match v.get("version").and_then(Value::as_int) {
            Some(1) | Some(RUN_RECORD_VERSION) => {}
            _ => return Err(invalid("a run record of another version")),
        }
        let mut components = BTreeMap::new();
        for (id, d) in req(v, "components")?.as_map().ok_or_else(|| invalid("components must be an object"))? {
            components.insert(id.to_string(), ServiceDescriptor::from_value(d)?);
        }
        let start = req(v, "start")?;
        Ok(RunRecord {
            recording: Recording::from_value(req(v, "recording")?)?,
            components,
            random_state: req(v, "random_state")?.clone(),
            start: RunStart {
                coordinator: req(start, "coordinator")?.clone(),
                world_frontier: Frontier::from_value(req(start, "world_frontier")?)?,
                world_hash: req_str(start, "world_hash")?,
                agency_hash: start.get("agency_hash").and_then(Value::as_str).map(str::to_string),
            },
            entries: list_of(v, "entries")?.iter().map(RunEntry::from_value).collect::<Result<Vec<_>>>()?,
            narrative_answers: list_of(v, "narrative_answers")?.iter().map(RecordedDecision::from_value).collect::<Result<Vec<_>>>()?,
            external_answers: match v.get("external_answers") {
                None => Vec::new(),
                Some(_) => list_of(v, "external_answers")?.iter().map(RecordedDecision::from_value).collect::<Result<Vec<_>>>()?,
            },
        })
    }

    /// Canonical hash of the entire record.
    pub fn hash(&self) -> String {
        json::hash(&self.to_value())
    }
}

/// The first divergence of a replay (NEXUS §19: "Report the first divergent component, frontier, event, and
/// input"): NEXUS's [`DivergenceReport`] (the tick, the component, what was recorded and what the replay had, the
/// first event and the first receipt that differ), the frontier the record holds beside the one the replay
/// reached, the input at which it happened (a step, a recorded call, a host input) and the entry of the record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Divergence {
    pub report: DivergenceReport,
    /// The position in [`RunRecord::entries`], or none where the replay could not start from the recorded state.
    pub entry: Option<usize>,
    pub expected_frontier: Option<Frontier>,
    pub actual_frontier: Option<Frontier>,
    pub input: Option<String>,
}

impl Divergence {
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::from([("report".into(), self.report.to_value())]);
        if let Some(entry) = self.entry {
            m.insert("entry".into(), (entry as i64).into());
        }
        if let Some(f) = &self.expected_frontier {
            m.insert("expected_frontier".into(), f.to_value());
        }
        if let Some(f) = &self.actual_frontier {
            m.insert("actual_frontier".into(), f.to_value());
        }
        if let Some(input) = &self.input {
            m.insert("input".into(), input.as_str().into());
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(Divergence {
            report: DivergenceReport::from_value(req(v, "report")?)?,
            entry: match v.get("entry") {
                None | Some(Value::Null) => None,
                Some(_) => Some(usize::try_from(req_int(v, "entry")?).map_err(|_| invalid("entry must not be negative"))?),
            },
            expected_frontier: optional_frontier(v, "expected_frontier")?,
            actual_frontier: optional_frontier(v, "actual_frontier")?,
            input: v.get("input").and_then(Value::as_str).map(str::to_string),
        })
    }
}
