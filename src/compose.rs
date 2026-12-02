//! Contract-only composition over NEXUS traits (NEXUS §7, §11, §14, I-01, I-02, I-05, I-07..I-10, AUTH-001..AUTH-005).
//!
//! This module links NO engine crate. Any slot (world, agency, narrative, host) can be filled by a
//! BlackAxiom engine or by external/host code implementing `Provider` and the optional contract traits.

use crate::contract::{Advance, DecisionCollector, InterventionClass, InterventionDecision, NarrativeRequest, NarrativeRunner};
use crate::coordinator::{Barrier, Coordinator, CoordinatorLimits, TxDecision};
use crate::error::{ErrorCode, NexusError, Result};
use crate::id::{Cursor, Frontier, Tick};
use crate::message::{Event, Intent, Receipt};
use crate::ownership::{family, Authority, OwnershipMap, Slots};
use crate::provider::{Observer, Provider};
use crate::value::Value;

/// Result of one coordinated tick across whichever slots are present.
#[derive(Clone, Debug)]
pub struct TickReport {
    pub tick: Tick,
    pub world_frontier: Option<Frontier>,
    pub submitted_receipts: Vec<Receipt>,
    pub world_events: Vec<Event>,
    pub narrative_epoch: Option<Value>,
    pub narrative_requests: Vec<Value>,
}

/// Drives barriers B0–B7 and enforces state ownership across contract-only providers.
pub struct Composition {
    pub coordinator: Coordinator,
    pub ownership: OwnershipMap,
    world_cursor: Cursor,
    tx_counter: u64,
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
    ///   agency decisions (I-08) and return the error; otherwise commit them (I-07).
    /// - B4: read committed world events since the last cursor and deliver them to `agency`.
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

        // B7: publish
        self.coordinator.advance_barrier(Barrier::B7PublishHost)?;

        Ok(TickReport {
            tick: target_tick,
            world_frontier: Some(world_frontier),
            submitted_receipts,
            world_events: event_page.events,
            narrative_epoch,
            narrative_requests,
        })
    }
}
