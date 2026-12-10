//! Optional provider contract traits and cross-engine messages (NEXUS §6, §8, §12, §13, §14).
//!
//! Each optional trait corresponds to a capability name in `nexus::cap`. A part that advertises a
//! capability implements its trait; a composition sees only these traits and links no engine crate.

use crate::error::{ErrorCode, NexusError, Result};
use crate::id::{Frontier, Tick};
use crate::message::{req, req_int, req_str, Event, Intent, Receipt};
use crate::provider::{Observer, Provider};
use crate::value::Value;
use std::collections::BTreeMap;

/// Advancing a provider's logical clock to a target tick (NEXUS §11, §12).
pub trait Advance {
    fn advance_to(&mut self, target: Tick, budget: usize) -> Result<Frontier>;
}

/// Exporting and restoring a provider checkpoint with a canonical state hash (`checkpoint.export`, `checkpoint.restore`).
pub trait Checkpoint {
    fn state_hash(&self) -> String;
    fn export_checkpoint(&self) -> Result<Value>;
    fn restore_checkpoint(&mut self, checkpoint: &Value) -> Result<()>;
}

/// Same-tick or committed-frontier decision collection (`decision.collect`, NEXUS §11, I-07, I-08).
pub trait DecisionCollector {
    /// Collects intents at B2 against an immutable read-only world view.
    /// Provisional decision state is keyed by `tx_id` and must not become permanent until `commit_decisions`.
    fn collect_decisions(&mut self, tx_id: &str, tick: Tick, world: &dyn Provider, observer: &Observer, budget: usize) -> Result<Vec<Intent>>;
    /// Commits provisional decision state after the world tick commits (B3).
    fn commit_decisions(&mut self, tx_id: &str) -> Result<()>;
    /// Discards or restores provisional decision state when the world tick fails (I-08).
    fn abort_decisions(&mut self, tx_id: &str) -> Result<()>;
    /// Delivers committed world events at B4.
    fn observe_events(&mut self, events: &[Event]) -> Result<()>;
    /// Delivers a terminal or progress receipt for a submitted intent.
    fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()>;
    /// Rebuilds what the agency projects from the world's journal, after a gap in it (NEXUS §10: "Suspend dependent
    /// processing on an unresolved gap. Recover by replay or compatible snapshot and cursor"; I-15). The composition
    /// calls it at B4 when the world's journal does not continue from the cursor the agency was shown up to
    /// (`HISTORY_GAP`, `STALE_CURSOR`, or a page that breaks the cursor contract): `frontier` is the world's committed
    /// frontier, the agency reads what it needs of the world there through `observer`, and from then on it is shown
    /// the events after `frontier.cursor`. An error leaves the gap unresolved: the composition suspends the agency's
    /// scope and asks again at the agency's next B4 once the host has resumed it. The default does nothing and
    /// succeeds: a collector that keeps no projection of the journal has nothing to rebuild.
    fn resynchronize(&mut self, _world: &dyn Provider, _observer: &Observer, _frontier: &Frontier) -> Result<()> {
        Ok(())
    }
    /// A narrative request addressed to an actor (NEXUS §14: a motivation request; AUTH-003, AUTH-004). The
    /// actor's decision authority accepts, refuses or defers; nothing is sent until it accepts. The default
    /// refuses (rule 3: a fixed default, no handler means nobody takes it up).
    fn narrative_request(&mut self, _req: &NarrativeRequest) -> Result<InterventionDecision> {
        Ok(InterventionDecision::Refuse { reason: "NO_DECISION_HANDLER".into() })
    }
}

/// The input a narrative accepts for how a request ended. It is OMEN's own published name (`omen::InputType::
/// RecordTaskResult`, in its vocabulary under omen:core); the composition sends it, so it is named here once.
pub const INPUT_RECORD_TASK_RESULT: &str = "core:record_task_result";

/// Narrative epoch evaluation and request routing (`narrative.epoch`, NEXUS §11, §12.3).
pub trait NarrativeRunner {
    fn run_epoch(&mut self, world: &dyn Provider, observer: &Observer, budget: usize) -> Result<Value>;
    fn pending_requests(&self) -> Vec<Value>;
    fn submit_narrative_input(&mut self, operation_id: &str, input_type: &str, payload: Value) -> Result<Receipt>;
}

// ------------------------------------------------------------------------------------------- NEXUS §13: Activity hand-over

/// Handing an actor's activity between executors at a barrier (NEXUS §13; `execution.checkpoint` and
/// `execution.fencing`; AUTH-006, AUTH-007, I-14). The agency that executes an actor's activity implements it.
pub trait ActivityHandoff {
    /// The actor's resumable activity at a safe point: what the destination executor needs to carry it on
    /// (profile, progress, outstanding intents and their reservations), as data.
    fn execution_checkpoint(&self, actor_id: &str) -> Result<Value>;
    /// Transfers the actor: the executor named must hold the actor's current lease at `revoked_epoch` (I-14), the
    /// checkpoint version must be one this agency supports, and the lease is revoked and granted to
    /// `to_executor` at the higher `granted_epoch`. On any refusal nothing changes: the prior executor keeps its
    /// lease. The receipt's `authority_revision` names the new epoch.
    fn hand_off(&mut self, req: &HandoffRequest) -> Result<Receipt>;
}

/// Resource reservation request (NEXUS §13, `reservation.acquire`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reservation {
    pub reservation_id: String,
    pub intent_id: String,
    pub owner: String,
    pub resource: String,
    pub quantity: i64,
    pub expiry_tick: Option<Tick>,
    pub lease_epoch: u64,
}

impl Reservation {
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::new();
        m.insert("reservation_id".into(), self.reservation_id.as_str().into());
        m.insert("intent_id".into(), self.intent_id.as_str().into());
        m.insert("owner".into(), self.owner.as_str().into());
        m.insert("resource".into(), self.resource.as_str().into());
        m.insert("quantity".into(), self.quantity.into());
        if let Some(t) = self.expiry_tick {
            m.insert("expiry_tick".into(), t.into());
        }
        m.insert("lease_epoch".into(), (self.lease_epoch as i64).into());
        Value::Map(m)
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        Ok(Reservation {
            reservation_id: req_str(v, "reservation_id")?,
            intent_id: req_str(v, "intent_id")?,
            owner: req_str(v, "owner")?,
            resource: req_str(v, "resource")?,
            quantity: req_int(v, "quantity")?,
            expiry_tick: v.get("expiry_tick").and_then(Value::as_int),
            lease_epoch: req_int(v, "lease_epoch")? as u64,
        })
    }
}

pub trait ReservationProvider {
    fn acquire_reservation(&mut self, req: Reservation) -> Result<Receipt>;
    fn release_reservation(&mut self, reservation_id: &str, lease_epoch: u64) -> Result<Receipt>;
}

// ------------------------------------------------------------------------------------------- NEXUS §13: Activity hand-over

/// Message for handing an activity between executors at a safe point (NEXUS §13, `execution.checkpoint`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffRequest {
    pub actor_id: String,
    pub operation_id: String,
    pub from_executor: String,
    pub to_executor: String,
    pub revoked_epoch: u64,
    pub granted_epoch: u64,
    pub checkpoint_version: u32,
    pub checkpoint: Value,
    pub resource_claims: Vec<String>,
}

impl HandoffRequest {
    pub fn to_value(&self) -> Value {
        Value::map([
            ("actor_id", self.actor_id.as_str().into()),
            ("operation_id", self.operation_id.as_str().into()),
            ("from_executor", self.from_executor.as_str().into()),
            ("to_executor", self.to_executor.as_str().into()),
            ("revoked_epoch", (self.revoked_epoch as i64).into()),
            ("granted_epoch", (self.granted_epoch as i64).into()),
            ("checkpoint_version", (self.checkpoint_version as i64).into()),
            ("checkpoint", self.checkpoint.clone()),
            ("resource_claims", Value::List(self.resource_claims.iter().map(|s| s.as_str().into()).collect())),
        ])
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let claims = match v.get("resource_claims") {
            None => Vec::new(),
            Some(Value::List(l)) => l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            Some(_) => return Err(NexusError::new(ErrorCode::InvalidSchema, "resource_claims must be a list")),
        };
        Ok(HandoffRequest {
            actor_id: req_str(v, "actor_id")?,
            operation_id: req_str(v, "operation_id")?,
            from_executor: req_str(v, "from_executor")?,
            to_executor: req_str(v, "to_executor")?,
            revoked_epoch: req_int(v, "revoked_epoch")? as u64,
            granted_epoch: req_int(v, "granted_epoch")? as u64,
            checkpoint_version: req_int(v, "checkpoint_version")? as u32,
            checkpoint: req(v, "checkpoint")?.clone(),
            resource_claims: claims,
        })
    }
}

// ------------------------------------------------------------------------------------------- NEXUS §14: Narrative interventions

/// The four narrative intervention classes (NEXUS §14, AUTH-003, AUTH-004).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum InterventionClass {
    Observe,
    EstablishOpportunity,
    RequestMotivation,
    DirectExecution,
}

impl InterventionClass {
    pub fn as_str(self) -> &'static str {
        match self {
            InterventionClass::Observe => "observe",
            InterventionClass::EstablishOpportunity => "establish_opportunity",
            InterventionClass::RequestMotivation => "request_motivation",
            InterventionClass::DirectExecution => "direct_execution",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "observe" => Some(InterventionClass::Observe),
            "establish_opportunity" => Some(InterventionClass::EstablishOpportunity),
            "request_motivation" => Some(InterventionClass::RequestMotivation),
            "direct_execution" => Some(InterventionClass::DirectExecution),
            _ => None,
        }
    }
}

/// A narrative request addressed to the world, an actor, or an executor (NEXUS §14).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NarrativeRequest {
    pub request_id: String,
    pub class: InterventionClass,
    pub graph_id: String,
    pub occurrence_id: String,
    pub role_id: Option<String>,
    pub actor_id: Option<String>,
    pub action_type: String,
    pub parameters: Value,
    pub expiry_tick: Option<Tick>,
    pub correlation_id: String,
}

impl NarrativeRequest {
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::new();
        m.insert("request_id".into(), self.request_id.as_str().into());
        m.insert("class".into(), self.class.as_str().into());
        m.insert("graph_id".into(), self.graph_id.as_str().into());
        m.insert("occurrence_id".into(), self.occurrence_id.as_str().into());
        if let Some(r) = &self.role_id {
            m.insert("role_id".into(), r.as_str().into());
        }
        if let Some(a) = &self.actor_id {
            m.insert("actor_id".into(), a.as_str().into());
        }
        m.insert("action_type".into(), self.action_type.as_str().into());
        m.insert("parameters".into(), self.parameters.clone());
        if let Some(t) = self.expiry_tick {
            m.insert("expiry_tick".into(), t.into());
        }
        m.insert("correlation_id".into(), self.correlation_id.as_str().into());
        Value::Map(m)
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let cls_str = req_str(v, "class")?;
        let class = InterventionClass::parse(&cls_str).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, format!("unknown intervention class {cls_str:?}")))?;
        Ok(NarrativeRequest {
            request_id: req_str(v, "request_id")?,
            class,
            graph_id: req_str(v, "graph_id")?,
            occurrence_id: req_str(v, "occurrence_id")?,
            role_id: v.get("role_id").and_then(Value::as_str).map(str::to_string),
            actor_id: v.get("actor_id").and_then(Value::as_str).map(str::to_string),
            action_type: req_str(v, "action_type")?,
            parameters: v.get("parameters").cloned().unwrap_or_else(|| Value::Map(BTreeMap::new())),
            expiry_tick: v.get("expiry_tick").and_then(Value::as_int),
            correlation_id: req_str(v, "correlation_id")?,
        })
    }
}

/// Decision point for whether an actor takes up a narrative request (NEXUS §14, AUTH-003, AUTH-004, Rule 3).
/// The default policy refuses unless a decision provider or host explicitly accepts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InterventionDecision {
    Accept,
    Refuse { reason: String },
    Defer,
}

impl InterventionDecision {
    pub fn to_value(&self) -> Value {
        match self {
            InterventionDecision::Accept => Value::map([("decision", "accept".into())]),
            InterventionDecision::Defer => Value::map([("decision", "defer".into())]),
            InterventionDecision::Refuse { reason } => Value::map([("decision", "refuse".into()), ("reason", reason.as_str().into())]),
        }
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        match req_str(v, "decision")?.as_str() {
            "accept" => Ok(InterventionDecision::Accept),
            "defer" => Ok(InterventionDecision::Defer),
            "refuse" => Ok(InterventionDecision::Refuse { reason: req_str(v, "reason")? }),
            other => Err(NexusError::new(ErrorCode::InvalidSchema, format!("unknown intervention decision {other:?}"))),
        }
    }
}
