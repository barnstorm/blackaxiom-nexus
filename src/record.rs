//! Recording and deterministic replay of coordinated compositions (NEXUS §19, I-18, I-19, NX-03).
//!
//! A [`Recording`] captures per-tick inputs, budgets, observer tokens, submitted intents (with payload hashes),
//! receipts, delivered event ids, final receipts, routed narrative requests, narrative inputs, component state
//! hashes, and recorded [`DecisionCollector`] request/answer pairs keyed by canonical request hash.
//!
//! [`RecordedCollector`] wraps any [`DecisionCollector`] to capture nondeterministic or host-supplied decision
//! answers. [`ReplayCollector`] answers from a [`Recording`] by canonical request hash and refuses any mismatch.
//! [`Composition::replay`](crate::Composition::replay) steps a fresh composition into a caller-supplied world
//! (such as an isolated branch) and reports the first [`DivergenceReport`] if any tick's state hash, events,
//! receipts, or decision request diverges.

use crate::contract::{DecisionCollector, InterventionDecision, NarrativeRequest};
use crate::error::{ErrorCode, NexusError, Result};
use crate::id::{Frontier, Tick};
use crate::json;
use crate::message::{req, req_int, req_str, str_list, Event, Intent, Receipt};
use crate::provider::{journal, Observer, Provider};
use crate::value::Value;
use std::collections::BTreeMap;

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
        Value::Map(m)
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
            Value::Map(self.component_hashes.iter().map(|(k, v)| (k.clone(), v.as_str().into())).collect()),
        );
        Value::Map(m)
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
                component_hashes.insert(k.clone(), s.to_string());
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

/// Answer recorded for one decision request (NEXUS §19).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordedAnswer {
    CollectDecisions(Vec<Intent>),
    NarrativeRequest(InterventionDecision),
}

impl RecordedAnswer {
    pub fn to_value(&self) -> Value {
        match self {
            RecordedAnswer::CollectDecisions(intents) => Value::map([
                ("kind", "collect_decisions".into()),
                ("intents", Value::List(intents.iter().map(Intent::to_value).collect())),
            ]),
            RecordedAnswer::NarrativeRequest(dec) => Value::map([
                ("kind", "narrative_request".into()),
                ("decision", dec.to_value()),
            ]),
        }
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        match req_str(v, "kind")?.as_str() {
            "collect_decisions" => {
                let list = req(v, "intents")?.as_list().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "intents must be a list"))?;
                let intents = list.iter().map(Intent::from_value).collect::<Result<Vec<_>>>()?;
                Ok(RecordedAnswer::CollectDecisions(intents))
            }
            "narrative_request" => Ok(RecordedAnswer::NarrativeRequest(InterventionDecision::from_value(req(v, "decision")?)?)),
            other => Err(NexusError::new(ErrorCode::InvalidSchema, format!("unknown recorded answer kind {other:?}"))),
        }
    }
}

/// One recorded decision request (by canonical hash) and its answer (NEXUS §19).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedDecision {
    pub request_hash: String,
    pub answer: RecordedAnswer,
}

impl RecordedDecision {
    pub fn to_value(&self) -> Value {
        Value::map([("request_hash", self.request_hash.as_str().into()), ("answer", self.answer.to_value())])
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(RecordedDecision {
            request_hash: req_str(v, "request_hash")?,
            answer: RecordedAnswer::from_value(req(v, "answer")?)?,
        })
    }
}

/// Full recording of a coordinated composition run (NEXUS §19, I-18).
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
            ("content_versions", Value::Map(self.content_versions.iter().map(|(k, v)| (k.clone(), v.as_str().into())).collect())),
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
                content_versions.insert(k.clone(), s.to_string());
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
        Value::Map(m)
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

/// Canonical request hash for a `collect_decisions` call (NEXUS §19).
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

/// Wraps any [`DecisionCollector`], recording each decision request (by canonical hash) and its answer (NEXUS §19).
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
}

impl<C: DecisionCollector> DecisionCollector for RecordedCollector<C> {
    fn collect_decisions(&mut self, tx_id: &str, tick: Tick, world: &dyn Provider, observer: &Observer, budget: usize) -> Result<Vec<Intent>> {
        let request_hash = collect_request_hash(tick, world, observer, budget)?;
        let intents = self.inner.collect_decisions(tx_id, tick, world, observer, budget)?;
        self.decisions.push(RecordedDecision {
            request_hash,
            answer: RecordedAnswer::CollectDecisions(intents.clone()),
        });
        Ok(intents)
    }

    fn commit_decisions(&mut self, tx_id: &str) -> Result<()> {
        self.inner.commit_decisions(tx_id)
    }

    fn abort_decisions(&mut self, tx_id: &str) -> Result<()> {
        self.inner.abort_decisions(tx_id)
    }

    fn observe_events(&mut self, events: &[Event]) -> Result<()> {
        self.inner.observe_events(events)
    }

    fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
        self.inner.apply_outcome(receipt)
    }

    fn resynchronize(&mut self, world: &dyn Provider, observer: &Observer, frontier: &Frontier) -> Result<()> {
        self.inner.resynchronize(world, observer, frontier)
    }

    fn narrative_request(&mut self, req: &NarrativeRequest) -> Result<InterventionDecision> {
        let request_hash = narrative_request_hash(req);
        let answer = self.inner.narrative_request(req)?;
        self.decisions.push(RecordedDecision {
            request_hash,
            answer: RecordedAnswer::NarrativeRequest(answer.clone()),
        });
        Ok(answer)
    }
}

/// Replays recorded [`DecisionCollector`] answers by canonical request hash and reports any mismatch (NEXUS §19, I-18).
///
/// Never reuses a recorded result for a different request hash (NEXUS §19: "Do not reuse a result for a different
/// request or binding").
pub struct ReplayCollector {
    decisions: Vec<RecordedDecision>,
    cursor: usize,
    last_mismatch: Option<(String, String)>,
}

impl ReplayCollector {
    pub fn new(decisions: Vec<RecordedDecision>) -> Self {
        ReplayCollector { decisions, cursor: 0, last_mismatch: None }
    }

    pub fn from_recording(recording: &Recording) -> Self {
        Self::new(recording.decisions.clone())
    }

    /// If the last call failed due to a request hash mismatch, returns `(expected_hash, actual_hash)`.
    pub fn last_mismatch(&self) -> Option<(&str, &str)> {
        self.last_mismatch.as_ref().map(|(e, a)| (e.as_str(), a.as_str()))
    }
}

impl DecisionCollector for ReplayCollector {
    fn collect_decisions(&mut self, _tx_id: &str, tick: Tick, world: &dyn Provider, observer: &Observer, budget: usize) -> Result<Vec<Intent>> {
        let actual_hash = collect_request_hash(tick, world, observer, budget)?;
        let Some(rec) = self.decisions.get(self.cursor) else {
            self.last_mismatch = Some(("<end-of-recording>".into(), actual_hash.clone()));
            return Err(NexusError::new(
                ErrorCode::PreconditionFailed,
                format!("replay exhausted at tick {tick}: no recorded decision for request {actual_hash}"),
            ));
        };
        if rec.request_hash != actual_hash {
            self.last_mismatch = Some((rec.request_hash.clone(), actual_hash.clone()));
            return Err(
                NexusError::new(
                    ErrorCode::PreconditionFailed,
                    format!("replay decision request mismatch at tick {tick}: expected {}, got {actual_hash}", rec.request_hash),
                )
                .with_details(Value::map([("expected", rec.request_hash.as_str().into()), ("actual", actual_hash.as_str().into())])),
            );
        }
        match &rec.answer {
            RecordedAnswer::CollectDecisions(intents) => {
                self.cursor += 1;
                Ok(intents.clone())
            }
            RecordedAnswer::NarrativeRequest(_) => {
                self.last_mismatch = Some(("narrative_request".into(), "collect_decisions".into()));
                Err(NexusError::new(ErrorCode::PreconditionFailed, "recorded answer kind mismatch: expected collect_decisions"))
            }
        }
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

    fn narrative_request(&mut self, req: &NarrativeRequest) -> Result<InterventionDecision> {
        let actual_hash = narrative_request_hash(req);
        let Some(rec) = self.decisions.get(self.cursor) else {
            self.last_mismatch = Some(("<end-of-recording>".into(), actual_hash.clone()));
            return Err(NexusError::new(
                ErrorCode::PreconditionFailed,
                format!("replay exhausted: no recorded narrative_request for {actual_hash}"),
            ));
        };
        if rec.request_hash != actual_hash {
            self.last_mismatch = Some((rec.request_hash.clone(), actual_hash.clone()));
            return Err(
                NexusError::new(
                    ErrorCode::PreconditionFailed,
                    format!("replay narrative_request mismatch: expected {}, got {actual_hash}", rec.request_hash),
                )
                .with_details(Value::map([("expected", rec.request_hash.as_str().into()), ("actual", actual_hash.as_str().into())])),
            );
        }
        match &rec.answer {
            RecordedAnswer::NarrativeRequest(dec) => {
                self.cursor += 1;
                Ok(dec.clone())
            }
            RecordedAnswer::CollectDecisions(_) => {
                self.last_mismatch = Some(("collect_decisions".into(), "narrative_request".into()));
                Err(NexusError::new(ErrorCode::PreconditionFailed, "recorded answer kind mismatch: expected narrative_request"))
            }
        }
    }
}
