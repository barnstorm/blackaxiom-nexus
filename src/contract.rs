//! Optional provider contract traits and cross-engine messages (NEXUS §6, §8, §12, §13, §14).
//!
//! Each optional trait corresponds to a capability name in `nexus::cap`. A part that advertises a
//! capability implements its trait; a composition sees only these traits and links no engine crate.

use crate::error::{ErrorCode, NexusError, Result};
use crate::id::{Frontier, Tick};
use crate::message::{req, req_int, req_str, Event, Intent, Receipt, Status};
use crate::provider::{Observer, Provider};
use crate::shared::Shared;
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
    fn collect_decisions(
        &mut self,
        tx_id: &str,
        tick: Tick,
        world: &dyn Provider,
        observer: &Observer,
        budget: usize,
    ) -> Result<Vec<Intent>>;
    /// Names things in the wire's label space from now on (see [`Provider::join_wire`]). The default does nothing.
    fn join_wire(&mut self, _wire: &crate::typed::Wire) {}
    /// Commits provisional decision state after the world tick commits (B3).
    fn commit_decisions(&mut self, tx_id: &str) -> Result<()>;
    /// Discards or restores provisional decision state when the world tick fails (I-08).
    fn abort_decisions(&mut self, tx_id: &str) -> Result<()>;
    /// Delivers committed world events at B4.
    fn observe_events(&mut self, events: &[Shared<Event>]) -> Result<()>;
    /// B4 delivery over the composition's wire. Script collectors may keep the text contract.
    fn observe_typed(&mut self, events: &[Shared<crate::TypedEvent>], wire: &crate::Wire) -> Result<()> {
        let text: Vec<_> = events.iter().map(|e| Shared::new(wire.text_event(e))).collect();
        self.observe_events(&text)
    }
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
    fn resynchronize(
        &mut self,
        _world: &dyn Provider,
        _observer: &Observer,
        _frontier: &Frontier,
    ) -> Result<()> {
        Ok(())
    }
    /// A narrative request addressed to an actor (NEXUS §14: a motivation request; AUTH-003, AUTH-004). The
    /// actor's decision authority accepts, refuses or defers; nothing is sent until it accepts. The default
    /// refuses (rule 3: a fixed default, no handler means nobody takes it up).
    fn narrative_request(&mut self, _req: &NarrativeRequest) -> Result<InterventionDecision> {
        Ok(InterventionDecision::Refuse {
            reason: "NO_DECISION_HANDLER".into(),
        })
    }
    /// The world decision-lease authorization `(issuer_id, execution_epoch)` that this decision authority holds for
    /// `actor_id` (named by agent id or world entity) when it accepts a narrative motivation request (NEXUS §9, §14;
    /// EDICT Addendum 01 ED-A020; OM-04.T2). When [`narrative_request`](Self::narrative_request) returns
    /// [`InterventionDecision::Accept`], the composition queries this across the actor's registered names and puts
    /// `issuer_id` and `execution_epoch: Some(epoch)` onto the world [`Intent`] so the world's decision-lease fence
    /// validates the accepting authority at admission and commit (I-14). The default returns `None` (unepoch'd under
    /// the session's narrative issuer: works on unleased worlds and fails closed on leased worlds).
    fn decision_authorization(&mut self, _actor_id: &str) -> Option<(String, u64)> {
        None
    }
    /// The canonical hash of the agency's decision state, where it has one (NEXUS 19: "Use canonical per-engine
    /// hashes"). A recorded step keeps it beside the world's and the coordinator's, and a replay that runs the agency
    /// again compares it. The default has none: a collector whose state is its record's is compared by its answers.
    fn state_hash(&self) -> Option<String> {
        None
    }
    /// The scoped observer the agency reads the world under (NEXUS 8: "Use an observer capability token for all scoped
    /// reads"; I-06), where it knows better than the coordinator whom it reads for: the individuals it simulates and may
    /// promote, which no decision grant names yet, and the policies its actors hold. The coordinator adds the actors
    /// whose decision controller the agency is, uses it at B2, B4 and resynchronisation unless the host registered a
    /// decision observer (`Composition::set_decision_observer`), and refuses an unrestricted one: the step fails at B2
    /// with `NOT_AUTHORISED`. It is asked each tick, so it follows promotions and grants. The default declares none,
    /// and the agency reads under its own id with no policy, for its actors.
    fn observer(&self) -> Option<Observer> {
        None
    }
}

/// A collector borrowed mutably is a collector: what wraps one (a recorder, NEXUS §19) can wrap the `&mut dyn
/// DecisionCollector` a composition is handed.
impl<T: DecisionCollector + ?Sized> DecisionCollector for &mut T {
    fn collect_decisions(
        &mut self,
        tx_id: &str,
        tick: Tick,
        world: &dyn Provider,
        observer: &Observer,
        budget: usize,
    ) -> Result<Vec<Intent>> {
        (**self).collect_decisions(tx_id, tick, world, observer, budget)
    }
    fn join_wire(&mut self, wire: &crate::Wire) {
        (**self).join_wire(wire)
    }
    fn observe_typed(&mut self, events: &[Shared<crate::TypedEvent>], wire: &crate::Wire) -> Result<()> {
        (**self).observe_typed(events, wire)
    }
    fn commit_decisions(&mut self, tx_id: &str) -> Result<()> {
        (**self).commit_decisions(tx_id)
    }
    fn abort_decisions(&mut self, tx_id: &str) -> Result<()> {
        (**self).abort_decisions(tx_id)
    }
    fn observe_events(&mut self, events: &[Shared<Event>]) -> Result<()> {
        (**self).observe_events(events)
    }
    fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
        (**self).apply_outcome(receipt)
    }
    fn resynchronize(
        &mut self,
        world: &dyn Provider,
        observer: &Observer,
        frontier: &Frontier,
    ) -> Result<()> {
        (**self).resynchronize(world, observer, frontier)
    }
    fn narrative_request(&mut self, req: &NarrativeRequest) -> Result<InterventionDecision> {
        (**self).narrative_request(req)
    }
    fn decision_authorization(&mut self, actor_id: &str) -> Option<(String, u64)> {
        (**self).decision_authorization(actor_id)
    }
    fn state_hash(&self) -> Option<String> {
        (**self).state_hash()
    }
    fn observer(&self) -> Option<Observer> {
        (**self).observer()
    }
}

/// The reason a coordinator gives when it cancels an operation of a tick that did not commit (NEXUS 8 `action.cancel`;
/// NEXUS 11, I-08: the tick is aborted and the agency's decision state restored). Such an operation is **withdrawn**:
/// it was never part of a committed tick, so a provider asked to cancel it under this reason answers `cancelled` and
/// then forgets it. Its receipt index keeps no record of it (`status` answers `UNKNOWN_REFERENCE`), and a later
/// submission under the same id is taken as a new operation, not answered with the withdrawn one's receipt (NEXUS 9:
/// the index deduplicates operations, and a withdrawn operation is not one). The agency restored by the abort offers
/// the same decisions again under the same ids, and the retried tick is the one that would have run (SYS-08, GEN-05).
/// The agency is told nothing of a withdrawn operation but the abort itself. A provider that cannot withdraw answers
/// the cancel with an error and keeps the operation; the coordinator then owes the agency its committed outcome.
/// [`check_withdrawal`](crate::conformance::check_withdrawal) holds a provider to this.
pub const WITHDRAW_REASON: &str = "tick aborted";

/// The world's atomic transfer of quantities between accounts, the action a host or a coordinator sends for it
/// (SYS-06; NEXUS 13: "Use stable resource order or an atomic bundle ... Do not report compensated partial execution as
/// atomic success"). It is the world's built-in action name (EDICT's `core:transfer`, owner `edict:core` under D6),
/// named here once because the contract's callers send it to whatever fills the world slot, as
/// [`INPUT_RECORD_TASK_RESULT`] is. Its parameters are a [`Transfer`]: every leg is taken, or none is, and a world that
/// cannot meet one leg refuses the whole operation.
pub const TRANSFER_ACTION: &str = "core:transfer";

/// One leg of a [`Transfer`]: `quantity` (positive) of `resource` from account `from` to another account `to`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferLeg {
    pub from: String,
    pub to: String,
    pub resource: String,
    pub quantity: i64,
}

/// The parameters of a [`TRANSFER_ACTION`]: `{legs: [{from, to, resource, quantity}, ..]}`, one or more legs, taken
/// together or not at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transfer {
    pub legs: Vec<TransferLeg>,
}

impl Transfer {
    pub fn parameters(&self) -> Value {
        let leg = |l: &TransferLeg| {
            Value::map([
                ("from", l.from.as_str().into()),
                ("to", l.to.as_str().into()),
                ("resource", l.resource.as_str().into()),
                ("quantity", l.quantity.into()),
            ])
        };
        Value::map([("legs", Value::List(self.legs.iter().map(leg).collect()))])
    }

    /// Reads the parameters. Refused (`InvalidSchema`): no `legs` list, an empty one, a leg without its fields, a
    /// quantity that is not positive, a leg from an account to itself.
    pub fn from_parameters(v: &Value) -> Result<Self> {
        let invalid = |m: String| NexusError::new(ErrorCode::InvalidSchema, m);
        let list = req(v, "legs")?
            .as_list()
            .ok_or_else(|| invalid("a transfer's legs are a list".into()))?;
        if list.is_empty() {
            return Err(invalid("a transfer has at least one leg".into()));
        }
        let mut legs = Vec::with_capacity(list.len());
        for l in list {
            let leg = TransferLeg {
                from: req_str(l, "from")?,
                to: req_str(l, "to")?,
                resource: req_str(l, "resource")?,
                quantity: req_int(l, "quantity")?,
            };
            if leg.quantity <= 0 {
                return Err(invalid(format!(
                    "a leg moves a positive quantity, not {}",
                    leg.quantity
                )));
            }
            if leg.from == leg.to {
                return Err(invalid(format!(
                    "a leg moves between two accounts, not from {} to itself",
                    leg.from
                )));
            }
            legs.push(leg);
        }
        Ok(Transfer { legs })
    }

    /// The intent that asks the world for it, in `issuer`'s name.
    pub fn intent(&self, operation_id: &str, issuer: &str) -> Intent {
        Intent {
            operation_id: operation_id.into(),
            issuer_id: issuer.into(),
            actor_ref: None,
            action_type: TRANSFER_ACTION.into(),
            schema_version: 1,
            effective_tick: None,
            expected_revisions: BTreeMap::new(),
            execution_epoch: None,
            parameters: self.parameters(),
        }
    }
}

/// The input a narrative accepts when an outbox request is dispatched to its target (OMEN §16.2, §22.1;
/// `omen::InputType::RecordRequestDispatched`, owned by `omen:core`). Named here once so NEXUS uses OMEN's exact
/// vocabulary name (Rule 2).
pub const INPUT_RECORD_REQUEST_DISPATCHED: &str = "core:record_request_dispatched";

/// The input a narrative accepts when a dispatched request is acknowledged as queued/running by its target without
/// reaching a terminal disposition (OMEN §16.2, §22.1; `omen::InputType::RecordRequestAck`, owned by `omen:core`).
pub const INPUT_RECORD_REQUEST_ACK: &str = "core:record_request_ack";

/// The input a narrative accepts for how a request ended. It is OMEN's own published name (`omen::InputType::
/// RecordTaskResult`, in its vocabulary under omen:core); the composition sends it, so it is named here once.
pub const INPUT_RECORD_TASK_RESULT: &str = "core:record_task_result";

/// The cancellation reason supplied to `Provider::cancel` when the narrative invalidates or requests cancellation of
/// an already-dispatched request (NEXUS §8 `action.cancel`, §14; OMEN §16.2; OM-R02.T4).
pub const NARRATIVE_CANCEL_REASON: &str = "narrative_cancel_requested";

/// Lifecycle state of an outgoing narrative request across the composition outbox (NEXUS §11, §12.3, §14; OMEN
/// §16.2; OM-R02.T4).
///
/// Uses the single canonical state name for each state from OMEN §16.2 (Rule 2):
/// - [`Pending`](Self::Pending) (`"pending"`): persisted by the narrative, not yet dispatched to its target.
/// - [`Dispatched`](Self::Dispatched) (`"dispatched"`): submitted to the target (or held in unknown-outcome
///   reconciliation); dispatch is reported to the narrative via [`INPUT_RECORD_REQUEST_DISPATCHED`].
/// - [`Acknowledged`](Self::Acknowledged) (`"acknowledged"`): target confirmed the operation is queued, accepted,
///   or running; reported via [`INPUT_RECORD_REQUEST_ACK`].
/// - [`CancelRequested`](Self::CancelRequested) (`"cancel_requested"`): narrative invalidated or cancelled the
///   request after dispatch; `Provider::cancel` is dispatched to the world, and any late world completion is refused
///   without repeating effects.
/// - Terminal dispositions: [`Completed`](Self::Completed) (`"completed"`), [`Failed`](Self::Failed) (`"failed"`),
///   [`Cancelled`](Self::Cancelled) (`"cancelled"`), [`Expired`](Self::Expired) (`"expired"`).
///
/// Permitted transitions:
/// - `Pending` -> `Dispatched | Acknowledged | CancelRequested | Completed | Failed | Cancelled | Expired`
/// - `Dispatched` -> `Acknowledged | CancelRequested | Completed | Failed | Cancelled | Expired`
/// - `Acknowledged` -> `CancelRequested | Completed | Failed | Cancelled | Expired`
/// - `CancelRequested` -> `Cancelled | Completed | Failed | Expired`
/// - Terminal states (`Completed`, `Failed`, `Cancelled`, `Expired`) never transition; late results arriving after
///   cancellation or terminal disposition are refused without repeating effects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NarrativeRequestStatus {
    Pending,
    Dispatched,
    Acknowledged,
    CancelRequested,
    Completed,
    Failed,
    Cancelled,
    Expired,
}

impl NarrativeRequestStatus {
    /// The canonical wire name for this lifecycle state (OMEN §16.2; Rule 2).
    pub fn as_str(self) -> &'static str {
        match self {
            NarrativeRequestStatus::Pending => "pending",
            NarrativeRequestStatus::Dispatched => "dispatched",
            NarrativeRequestStatus::Acknowledged => "acknowledged",
            NarrativeRequestStatus::CancelRequested => "cancel_requested",
            NarrativeRequestStatus::Completed => "completed",
            NarrativeRequestStatus::Failed => "failed",
            NarrativeRequestStatus::Cancelled => "cancelled",
            NarrativeRequestStatus::Expired => "expired",
        }
    }

    /// Parses the canonical wire name for a lifecycle state.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "pending" => NarrativeRequestStatus::Pending,
            "dispatched" => NarrativeRequestStatus::Dispatched,
            "acknowledged" => NarrativeRequestStatus::Acknowledged,
            "cancel_requested" => NarrativeRequestStatus::CancelRequested,
            "completed" => NarrativeRequestStatus::Completed,
            "failed" => NarrativeRequestStatus::Failed,
            "cancelled" => NarrativeRequestStatus::Cancelled,
            "expired" => NarrativeRequestStatus::Expired,
            _ => return None,
        })
    }

    /// Whether this state is a final disposition (`completed`, `failed`, `cancelled`, `expired`).
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            NarrativeRequestStatus::Completed
                | NarrativeRequestStatus::Failed
                | NarrativeRequestStatus::Cancelled
                | NarrativeRequestStatus::Expired
        )
    }

    /// Whether transitioning from `self` to `next` is legal under the outbox lifecycle.
    pub fn can_transition_to(self, next: Self) -> bool {
        use NarrativeRequestStatus::*;
        match self {
            Pending => matches!(
                next,
                Dispatched | Acknowledged | CancelRequested | Completed | Failed | Cancelled | Expired
            ),
            Dispatched => matches!(
                next,
                Acknowledged | CancelRequested | Completed | Failed | Cancelled | Expired
            ),
            Acknowledged => matches!(
                next,
                CancelRequested | Completed | Failed | Cancelled | Expired
            ),
            CancelRequested => matches!(next, Cancelled | Completed | Failed | Expired),
            Completed | Failed | Cancelled | Expired => false,
        }
    }

    /// Maps a NEXUS provider receipt [`Status`] to the corresponding narrative request lifecycle state.
    pub fn from_receipt_status(status: Status) -> Self {
        match status {
            Status::Completed => NarrativeRequestStatus::Completed,
            Status::Failed | Status::Rejected => NarrativeRequestStatus::Failed,
            Status::Cancelled => NarrativeRequestStatus::Cancelled,
            Status::Expired => NarrativeRequestStatus::Expired,
            Status::Queued | Status::Accepted | Status::Running => {
                NarrativeRequestStatus::Acknowledged
            }
            Status::Reconciling => NarrativeRequestStatus::Dispatched,
        }
    }
}

/// The world command that registers who holds decision or partitioned execution authority over an actor (EDICT
/// Addendum 01 ED-A020; NEXUS §7, §14). Parameters: `scope` (the actor's world identifier), `provider` (the holder's
/// issuer id), and optionally `operations` (a non-empty list of operation types the authority is partitioned over;
/// absent or null means the whole actor). Answered synchronously (`Completed`) with the granted (or current active,
/// when idempotent) fencing epoch in `authority_revision` as `"epoch:<n>"`. Refused (`DuplicateConflict`) when another
/// active holder already holds that scope or partition.
pub const REGISTER_DECISION_PROVIDER_ACTION: &str = "core:register_decision_provider";

/// The world command that revokes an active decision or partitioned execution authority lease held by `provider`
/// (EDICT Addendum 01 ED-A020; NEXUS §7, §9, I-14: a revoked epoch cannot commit effects). Parameters: `scope`,
/// `provider`, and optionally `operations` (absent or null revokes the whole-actor lease). Answered synchronously
/// (`Completed`). Once revoked, commands carrying the old epoch are refused at the world's fence, and a revoked
/// operation partition returns to the actor's whole-actor authority if one stands.
pub const REVOKE_DECISION_PROVIDER_ACTION: &str = "core:revoke_decision_provider";

/// Extracts the positive fencing epoch from a `Completed` decision-provider registration receipt
/// (`authority_revision: "epoch:<n>"`, ED-A020; NEXUS §9).
pub fn lease_epoch(receipt: &Receipt) -> Option<u64> {
    if receipt.status != Status::Completed {
        return None;
    }
    receipt
        .authority_revision
        .as_deref()
        .and_then(|s| s.strip_prefix("epoch:"))
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&e| e >= 1)
}

/// Narrative epoch evaluation and request routing (`narrative.epoch`, NEXUS §11, §12.3).
pub trait NarrativeRunner {
    /// Names things in the wire's label space from now on (see [`Provider::join_wire`]). The default does nothing.
    fn join_wire(&mut self, _wire: &crate::typed::Wire) {}
    fn run_epoch(
        &mut self,
        world: &dyn Provider,
        observer: &Observer,
        budget: usize,
    ) -> Result<Value>;
    /// The narrative's open requests (NEXUS §12.3: "Map `read_pending_requests` to the coordinator outbox"), each in
    /// the shape of [`PendingRequest`]: `request_id` and `target_adapter` always; `action_type` and `parameters`; and
    /// at the top level `actor_id` (the actor the request asks to act, if any) and `graph_id` (the graph that asks).
    /// A narrative may add fields of its own. The composition routes the entries whose target is
    /// [`request_target::WORLD`] at B6 and leaves the others to the host; one that breaks the shape is not sent and
    /// is answered as failed with `INVALID_SCHEMA`. [`check_pending_requests`](crate::conformance::check_pending_requests)
    /// holds a narrative to the shape.
    fn pending_requests(&self) -> Vec<Value>;
    fn submit_narrative_input(
        &mut self,
        operation_id: &str,
        input_type: &str,
        payload: Value,
    ) -> Result<Receipt>;
}

/// A narrative borrowed mutably is a narrative, as a collector is ([`DecisionCollector`]).
impl<T: NarrativeRunner + ?Sized> NarrativeRunner for &mut T {
    fn run_epoch(
        &mut self,
        world: &dyn Provider,
        observer: &Observer,
        budget: usize,
    ) -> Result<Value> {
        (**self).run_epoch(world, observer, budget)
    }
    fn pending_requests(&self) -> Vec<Value> {
        (**self).pending_requests()
    }
    fn submit_narrative_input(
        &mut self,
        operation_id: &str,
        input_type: &str,
        payload: Value,
    ) -> Result<Receipt> {
        (**self).submit_narrative_input(operation_id, input_type, payload)
    }
}

/// Where a pending request is to go (`target_adapter`).
pub mod request_target {
    /// The world: the composition routes it at B6 as an intent under the registered action schema (NEXUS §12.3).
    pub const WORLD: &str = "world";
}

/// One entry of [`NarrativeRunner::pending_requests`]: the shape the contract pins (NEXUS §12.3, §14; OM-04.T2).
///
/// As data: `request_id` (text, not empty) and `target_adapter` (text, not empty) are required. `action_type` is
/// text and `parameters` an object; either may be absent (empty). `actor_id`, `graph_id`, `occurrence_id`, `role_id`
/// and `correlation_id` are text, and `deadline_tick` an integer, each absent or null when there is none;
/// `causation_refs` is a list of non-empty text (the events that caused the request, NEXUS §10), absent or null
/// when there is none.
/// `actor_id` and `graph_id` are read at the top level and nowhere else: a request that names an actor is the
/// narrative asking that actor (NEXUS §14: "A CNG request shall not override agent decisions implicitly"; AUTH-003,
/// AUTH-004), and the composition puts it to the actor's decision authority in the graph's name before the world
/// sees it. Fields beyond these are the narrative's own and are ignored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingRequest {
    pub request_id: String,
    pub target_adapter: String,
    pub action_type: String,
    pub parameters: Value,
    pub actor_id: Option<String>,
    pub graph_id: Option<String>,
    pub occurrence_id: Option<String>,
    pub role_id: Option<String>,
    pub deadline_tick: Option<Tick>,
    pub correlation_id: Option<String>,
    /// The events the request names as its causes (NEXUS §10; NX-R01.T3), the envelope's `causation_refs`.
    pub causation_refs: Vec<String>,
}

impl PendingRequest {
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::new();
        m.insert("request_id".into(), self.request_id.as_str().into());
        m.insert("target_adapter".into(), self.target_adapter.as_str().into());
        m.insert("action_type".into(), self.action_type.as_str().into());
        m.insert("parameters".into(), self.parameters.clone());
        for (key, text) in [
            ("actor_id", &self.actor_id),
            ("graph_id", &self.graph_id),
            ("occurrence_id", &self.occurrence_id),
            ("role_id", &self.role_id),
            ("correlation_id", &self.correlation_id),
        ] {
            if let Some(t) = text {
                m.insert(key.into(), t.as_str().into());
            }
        }
        if let Some(t) = self.deadline_tick {
            m.insert("deadline_tick".into(), t.into());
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
        Value::Map(m.into())
    }

    /// Reads an entry, refusing with `InvalidSchema` (naming the field) one that breaks the shape.
    pub fn from_value(v: &Value) -> Result<Self> {
        let bad = |field: &str, what: &str| {
            NexusError::new(
                ErrorCode::InvalidSchema,
                format!("a pending request's {field} {what}"),
            )
        };
        if v.as_map().is_none() {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                "a pending request is an object with a request_id",
            ));
        }
        let required = |field: &str| match v.get(field) {
            Some(Value::Str(s)) if !s.is_empty() => Ok(s.to_string()),
            _ => Err(bad(field, "is required and is text")),
        };
        let optional = |field: &str| match v.get(field) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Str(s)) => Ok(Some(s.to_string())),
            Some(_) => Err(bad(field, "is text, or absent")),
        };
        Ok(PendingRequest {
            request_id: required("request_id")?,
            target_adapter: required("target_adapter")?,
            action_type: optional("action_type")?.unwrap_or_default(),
            parameters: match v.get("parameters") {
                None | Some(Value::Null) => Value::Map(BTreeMap::new().into()),
                Some(p @ Value::Map(_)) => p.clone(),
                Some(_) => return Err(bad("parameters", "is an object, or absent")),
            },
            actor_id: optional("actor_id")?,
            graph_id: optional("graph_id")?,
            occurrence_id: optional("occurrence_id")?,
            role_id: optional("role_id")?,
            deadline_tick: match v.get("deadline_tick") {
                None | Some(Value::Null) => None,
                Some(Value::Int(t)) => Some(*t),
                Some(_) => return Err(bad("deadline_tick", "is an integer tick, or absent")),
            },
            correlation_id: optional("correlation_id")?,
            causation_refs: match v.get("causation_refs") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::List(l)) => l
                    .iter()
                    .map(|x| {
                        x.as_str()
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .ok_or_else(|| {
                                bad("causation_refs", "is a list of non-empty text, or absent")
                            })
                    })
                    .collect::<Result<Vec<_>>>()?,
                Some(_) => {
                    return Err(bad(
                        "causation_refs",
                        "is a list of non-empty text, or absent",
                    ))
                }
            },
        })
    }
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
        Value::Map(m.into())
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
            (
                "checkpoint_version",
                (self.checkpoint_version as i64).into(),
            ),
            ("checkpoint", self.checkpoint.clone()),
            (
                "resource_claims",
                Value::List(
                    self.resource_claims
                        .iter()
                        .map(|s| s.as_str().into())
                        .collect(),
                ),
            ),
        ])
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let claims = match v.get("resource_claims") {
            None => Vec::new(),
            Some(Value::List(l)) => l
                .iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect(),
            Some(_) => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    "resource_claims must be a list",
                ))
            }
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
    /// The events that caused the request (NEXUS §10; NX-R01.T3), as the narrative named them: kept under the
    /// reserved `causation_refs` key of `parameters`, as an [`Intent`](crate::Intent) keeps its own, so the struct's
    /// shape is unchanged for every constructor.
    pub fn causation_refs(&self) -> Vec<String> {
        self.parameters
            .get(crate::message::INTENT_CAUSATION_KEY)
            .and_then(Value::as_list)
            .map(|l| {
                l.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// This request, caused by `causes` (duplicates dropped, order kept).
    pub fn with_causation(mut self, causes: Vec<String>) -> Self {
        let mut seen = std::collections::BTreeSet::new();
        let causes: Vec<String> = causes
            .into_iter()
            .filter(|c| !c.is_empty() && seen.insert(c.clone()))
            .collect();
        if let Value::Map(m) = &mut self.parameters {
            if causes.is_empty() {
                m.remove(crate::message::INTENT_CAUSATION_KEY);
            } else {
                m.insert(
                    crate::message::INTENT_CAUSATION_KEY.into(),
                    Value::List(causes.iter().map(|c| Value::Str(c.into())).collect()),
                );
            }
        }
        self
    }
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
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let cls_str = req_str(v, "class")?;
        let class = InterventionClass::parse(&cls_str).ok_or_else(|| {
            NexusError::new(
                ErrorCode::InvalidSchema,
                format!("unknown intervention class {cls_str:?}"),
            )
        })?;
        Ok(NarrativeRequest {
            request_id: req_str(v, "request_id")?,
            class,
            graph_id: req_str(v, "graph_id")?,
            occurrence_id: req_str(v, "occurrence_id")?,
            role_id: v.get("role_id").and_then(Value::as_str).map(str::to_string),
            actor_id: v
                .get("actor_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            action_type: req_str(v, "action_type")?,
            parameters: v
                .get("parameters")
                .cloned()
                .unwrap_or_else(|| Value::Map(BTreeMap::new().into())),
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
            InterventionDecision::Refuse { reason } => Value::map([
                ("decision", "refuse".into()),
                ("reason", reason.as_str().into()),
            ]),
        }
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        match req_str(v, "decision")?.as_str() {
            "accept" => Ok(InterventionDecision::Accept),
            "defer" => Ok(InterventionDecision::Defer),
            "refuse" => Ok(InterventionDecision::Refuse {
                reason: req_str(v, "reason")?,
            }),
            other => Err(NexusError::new(
                ErrorCode::InvalidSchema,
                format!("unknown intervention decision {other:?}"),
            )),
        }
    }
}
