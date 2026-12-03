//! Contract-only composition over NEXUS traits (NEXUS §7, §9, §11, §12.2, §14, I-01, I-02, I-05, I-07..I-10, AUTH-001..AUTH-005).
//!
//! This module links NO engine crate. Any slot (world, agency, narrative, host) can be filled by a
//! BlackAxiom engine or by external/host code implementing `Provider` and the optional contract traits.

use crate::contract::{Advance, DecisionCollector, InterventionClass, InterventionDecision, NarrativeRequest, NarrativeRunner};
use crate::coordinator::{Barrier, Coordinator, CoordinatorLimits, TxDecision};
use crate::error::{ErrorCode, NexusError, Result};
use crate::id::{Cursor, Frontier, Tick};
use crate::contract::INPUT_RECORD_TASK_RESULT;
use crate::message::{Event, Intent, Receipt, Status};
use crate::ownership::{family, Authority, OwnershipMap, Slots};
use crate::provider::{Observer, Provider};
use crate::value::Value;
use std::collections::BTreeSet;

/// Result of one coordinated tick across whichever slots are present.
#[derive(Clone, Debug)]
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
    /// of earlier requests delivered back to the narrative this tick.
    pub routed_requests: Vec<Value>,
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
}

impl Composition {
    /// Builds a composition from the filled slots and the participating providers' descriptors.
    /// Registers each provider's declared `authority_scopes` as `Write` grants on top of the
    /// reference profile; overlapping writers without disjoint partitions are refused (I-05).
    pub fn new(session_id: &str, slots: &Slots, providers: &[&dyn Provider]) -> Result<Self> {
        let mut ownership = OwnershipMap::reference(slots)?;
        for p in providers {
            let desc = p.describe();
            for scope in &desc.authority_scopes {
                // If already owned by the same provider (from the reference profile), idempotent.
                if ownership.owner(scope, Authority::Write, None) == Some(desc.instance_id.as_str()) {
                    continue;
                }
                ownership.register(scope, Authority::Write, &desc.instance_id, None)?;
            }
        }
        Ok(Composition {
            coordinator: Coordinator::new(session_id, CoordinatorLimits::default()),
            ownership,
            world_cursor: 0,
            tx_counter: 0,
            outstanding_requests: Vec::new(),
            pending_outcomes: Vec::new(),
        })
    }

    /// Registers who holds decision authority for one actor (AUTH-005). Refuses a second active controller.
    pub fn register_decision_controller(&mut self, actor_id: &str, controller: &str) -> Result<()> {
        self.ownership.register(family::DECISIONS, Authority::Decision, controller, Some(actor_id))
    }

    /// Checks that `issuer` holds write authority over `state_family` (AUTH-001) before submitting an intent.
    pub fn submit_as<W: Provider + ?Sized>(&self, issuer: &str, state_family: &str, partition: Option<&str>, world: &mut W, intent: &Intent) -> Result<Receipt> {
        self.ownership.authorise(state_family, Authority::Write, issuer, partition)?;
        world.submit(intent)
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

    /// Drives one coordinated tick through barriers B0–B7 (NEXUS §11, I-07 to I-10).
    ///
    /// - B0: authorize target tick and open a prepared transaction.
    /// - B1: world pre-decision boundary.
    /// - B2: collect decisions from `agency` (if present) against an immutable read-only world view.
    /// - B3: submit collected intents and advance the world; if advancing fails, abort provisional
    ///   agency decisions (I-08) and return the error; otherwise commit them (I-07) and apply the receipts;
    ///   an intent the world only queued is owed its final receipt.
    /// - B4: read committed world events since the last cursor and deliver them to `agency`; deliver the final
    ///   receipt of each intent the world has finished since; return the outcomes of finished narrative requests.
    /// - B5: run `narrative` epoch (if present) against the committed world frontier (I-10: does not advance world time).
    /// - B6: collect outgoing narrative requests.
    /// - B7: publish tick report.
    pub fn step_tick<W>(
        &mut self,
        world: &mut W,
        mut agency: Option<&mut dyn DecisionCollector>,
        mut narrative: Option<&mut dyn NarrativeRunner>,
        observer: &Observer,
        target_tick: Tick,
        budget: usize,
    ) -> Result<TickReport>
    where
        W: Provider + Advance,
    {
        self.tx_counter += 1;
        let tx_id = format!("{}:tx:{}", self.coordinator.session_id, self.tx_counter);

        // B0
        self.coordinator.begin_tick(target_tick, &tx_id)?;
        // B1
        self.coordinator.advance_barrier(Barrier::B1WorldPreDecision)?;

        // B2: collect decisions against immutable world view
        self.coordinator.advance_barrier(Barrier::B2DecisionCollect)?;
        let collected = if let Some(ag) = agency.as_deref_mut() {
            ag.collect_decisions(&tx_id, target_tick, world, observer, budget)?
        } else {
            Vec::new()
        };

        // B3: submit intents and advance world; abort agency provisional state on failure (I-08)
        self.coordinator.advance_barrier(Barrier::B3WorldCommit)?;
        let mut submitted_receipts = Vec::with_capacity(collected.len());
        for intent in &collected {
            match world.submit(intent) {
                Ok(r) => submitted_receipts.push(r),
                Err(e) => {
                    self.coordinator.record_tx_decision(&tx_id, TxDecision::Aborted);
                    if let Some(ag) = agency.as_deref_mut() {
                        let _ = ag.abort_decisions(&tx_id);
                    }
                    return Err(e);
                }
            }
        }
        let world_frontier = match world.advance_to(target_tick, budget) {
            Ok(f) => {
                self.coordinator.record_tx_decision(&tx_id, TxDecision::Committed);
                if let Some(ag) = agency.as_deref_mut() {
                    ag.commit_decisions(&tx_id)?;
                    for r in &submitted_receipts {
                        ag.apply_outcome(r)?;
                    }
                }
                // A receipt that is not terminal is progress, not the outcome (NEXUS §9): a world that resolves
                // intents inside its tick answers `queued`, and the final receipt is read at the next B4.
                self.pending_outcomes.extend(submitted_receipts.iter().filter(|r| !r.status.is_terminal()).map(|r| r.operation_id.clone()));
                f
            }
            Err(e) => {
                self.coordinator.record_tx_decision(&tx_id, TxDecision::Aborted);
                if let Some(ag) = agency.as_deref_mut() {
                    let _ = ag.abort_decisions(&tx_id);
                }
                return Err(e);
            }
        };

        // B4: read committed world events and deliver to agency
        self.coordinator.advance_barrier(Barrier::B4DeliverEvents)?;
        let event_page = world.read_events(self.world_cursor, budget, observer)?;
        self.world_cursor = event_page.next_cursor;
        if let Some(ag) = agency.as_deref_mut() {
            if !event_page.events.is_empty() {
                ag.observe_events(&event_page.events)?;
            }
        }

        // B4 (continued): the final receipt of an intent the world queued at B3 (this tick's or an earlier one)
        // goes to the agency as its outcome (NEXUS §9, §12.2). One still not terminal, or one the world cannot
        // say, stays owed (NEXUS §9: the operation is reconciled, never issued again). Only what the agency
        // accepted leaves the list.
        let mut final_receipts: Vec<Receipt> = Vec::new();
        if let Some(ag) = agency.as_deref_mut() {
            let pending = std::mem::take(&mut self.pending_outcomes);
            let mut outcome: Result<()> = Ok(());
            for op in &pending {
                let r = match world.status(op) {
                    Ok(r) if r.status.is_terminal() => r,
                    _ => continue,
                };
                match ag.apply_outcome(&r) {
                    Ok(()) => final_receipts.push(r),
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
        // results (NEXUS §12.3: terminal outcomes only after the owner commits them).
        let mut delivered: Vec<Value> = Vec::new();
        if narrative.is_some() {
            let mut still_open = Vec::new();
            let outstanding = std::mem::take(&mut self.outstanding_requests);
            for (request_id, operation_id, _tick) in outstanding {
                match world.status(&operation_id) {
                    Ok(r) if r.status.is_terminal() => {
                        let status = if r.status == Status::Completed { "completed" } else { "failed" };
                        let payload = Value::map([
                            ("request_id", request_id.as_str().into()),
                            ("status", status.into()),
                            ("result", Value::map([("code", r.code.map(|c| c.as_str().into()).unwrap_or(Value::Null)), ("message", r.message.as_str().into())])),
                        ]);
                        if let Some(nar) = narrative.as_deref_mut() {
                            nar.submit_narrative_input(&format!("{operation_id}:result"), INPUT_RECORD_TASK_RESULT, payload)?;
                        }
                        delivered.push(Value::map([("request_id", request_id.as_str().into()), ("operation_id", operation_id.as_str().into()), ("status", r.status.as_str().into())]));
                    }
                    _ => still_open.push((request_id, operation_id, _tick)),
                }
            }
            self.outstanding_requests = still_open;
        }

        // B5: narrative epoch at committed frontier (never advances world time, I-10)
        self.coordinator.advance_barrier(Barrier::B5NarrativeEpoch)?;
        let tick_before_narrative = world.get_frontier("world")?.tick;
        let narrative_epoch = if let Some(nar) = narrative.as_deref_mut() {
            Some(nar.run_epoch(world, observer, budget)?)
        } else {
            None
        };
        let tick_after_narrative = world.get_frontier("world")?.tick;
        if tick_after_narrative != tick_before_narrative {
            return Err(NexusError::new(ErrorCode::InvalidTransition, "narrative epoch must not advance world time (I-10)"));
        }

        // B6: collect outgoing narrative requests
        self.coordinator.advance_barrier(Barrier::B6RouteNarrative)?;
        let narrative_requests = narrative.map(|n| n.pending_requests()).unwrap_or_default();
        // Requests for the world go to the world through the contract, as intents under the registered action
        // schema (NEXUS §12.3, §14): the narrative never changes world state itself.
        let mut routed: Vec<Value> = Vec::new();
        for r in &narrative_requests {
            if r.get("target_adapter").and_then(Value::as_str) != Some("world") {
                continue;
            }
            let request_id = r.get("request_id").and_then(Value::as_str).unwrap_or_default().to_string();
            let operation_id = format!("{}:request:{}", self.coordinator.session_id, request_id);
            let intent = Intent {
                operation_id: operation_id.clone(),
                issuer_id: format!("{}:narrative", self.coordinator.session_id),
                actor_ref: r.get("actor_id").and_then(Value::as_str).map(str::to_string),
                action_type: r.get("action_type").and_then(Value::as_str).unwrap_or_default().to_string(),
                schema_version: 1,
                effective_tick: Some(target_tick + 1),
                expected_revision: None,
                execution_epoch: None,
                parameters: r.get("parameters").cloned().unwrap_or_else(|| Value::Map(std::collections::BTreeMap::new())),
            };
            let outcome = world.submit(&intent);
            self.outstanding_requests.push((request_id.clone(), operation_id.clone(), target_tick));
            routed.push(Value::map([
                ("request_id", request_id.as_str().into()),
                ("operation_id", operation_id.as_str().into()),
                ("outcome", match &outcome { Ok(rec) => rec.status.as_str().into(), Err(e) => e.code.as_str().into() }),
            ]));
        }
        routed.extend(delivered);

        // B7: publish
        self.coordinator.advance_barrier(Barrier::B7PublishHost)?;

        Ok(TickReport {
            tick: target_tick,
            world_frontier: Some(world_frontier),
            submitted_receipts,
            final_receipts,
            world_events: event_page.events,
            narrative_epoch,
            narrative_requests,
            routed_requests: routed,
        })
    }
}
