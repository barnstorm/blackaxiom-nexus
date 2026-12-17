//! Contract-only composition tests (NEXUS §7, §8, §9, §11, §13, §14, §18; I-01, I-02, I-05, I-07, I-08, I-10, I-17, I-18; AUTH-001..AUTH-005).
//!
//! Uses a small reference world written in this test — NOT EDICT — proving NEXUS composes
//! any provider implementing `Provider` and the optional contract traits with no engine crates linked.

use nexus::ownership::family;
use nexus::provider::ProjectionPage;
use nexus::{
    cap, ActivityHandoff, Advance, Authority, Barrier, ComponentCheckpoint, Composition,
    CoordinatedCheckpoint, Cursor, DecisionCollector, ErrorCode, Event, Fact, Frontier,
    HandoffRequest, Intent, InterventionClass, InterventionDecision, LeaseManager,
    NarrativeRequest, NarrativeRunner, NexusError, Observer, Provider, Receipt, Result, Revision,
    ServiceDescriptor, SharedQuery, Slots, Status, Tick, TickReport, TxDecision, Value,
};
use std::collections::{BTreeMap, BTreeSet};

/// A minimal external world provider (NOT EDICT) for I-02.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ExternalWorld {
    id: String,
    tick: Tick,
    rev: u64,
    fail_on_tick: Option<Tick>,
    facts: Vec<Fact>,
    attrs: BTreeMap<(String, String), Value>,
    entities: BTreeMap<String, (String, bool)>,
    rels: BTreeMap<(String, String, String), i64>,
    beliefs: BTreeMap<(String, String), bool>,
    /// Goals the mock world keeps: (holder, name) -> status.
    goals: BTreeMap<(String, String), String>,
    events: Vec<Event>,
    receipts: BTreeMap<String, Receipt>,
    scopes: Vec<String>,
    /// Answer `queued` at submit and complete the operation, with its event, after `completes_after` of the
    /// world's advances: how a world that resolves intents inside its tick behaves (EDICT's `submit_command`).
    queue_then_complete: bool,
    completes_after: u32,
    queued: Vec<(Intent, u32)>,
    /// Action types submitted, in order: the agency's intents (B3) and the narrative's requests (B6).
    submitted: Vec<String>,
    /// Every intent submitted, as it came.
    intents: Vec<Intent>,
    /// The submit, counted from 1 over every submit the world is asked, that fails once; none after it is
    /// asked in that tick.
    fail_submit_at: Option<usize>,
    /// Every `cancel` the world was asked, as (operation id, reason).
    cancelled: Vec<(String, String)>,
    /// Whether the world cancels (`action.cancel`). One that does not answers `Unsupported` and keeps the intent.
    supports_cancel: bool,
    /// The most ticks one `advance_to` steps, as a work budget allows: a target further away is not reached, and
    /// the frontier is where the world stopped (EDICT under its work limit).
    max_ticks_per_advance: Option<Tick>,
    /// If non-zero, `advance_to` overshoots the target tick by this many ticks (to test overshoot detection).
    overshoot_by: Tick,
    /// The world keeps its journal only from this cursor on: a read from before it is `HISTORY_GAP` (the events
    /// between are gone; NEXUS 10, 20).
    retained_from: Cursor,
    /// The action schemas the world registers in its descriptor (NEXUS 6). None: it declares none.
    schemas: Vec<String>,
    /// A page that breaks the cursor contract, served once: see [`PageFault`].
    page_fault: std::cell::Cell<Option<PageFault>>,
}

/// How a page of `read_events` breaks the cursor contract (NEXUS 10: "Detect gaps using the provider cursor contract").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageFault {
    /// `next_cursor` is before the cursor the page was read from.
    CursorWentBack,
    /// The page begins again with an event at or before the cursor it was read from.
    EventRepeated,
    /// The page holds an event beyond its own `next_cursor`.
    EventBeyondCursor,
    /// The page's events are not in sequence order.
    OutOfOrder,
}

impl ExternalWorld {
    fn new(id: &str) -> Self {
        ExternalWorld {
            id: id.into(),
            tick: 0,
            rev: 0,
            fail_on_tick: None,
            facts: Vec::new(),
            attrs: BTreeMap::new(),
            entities: BTreeMap::new(),
            rels: BTreeMap::new(),
            beliefs: BTreeMap::new(),
            goals: BTreeMap::new(),
            events: Vec::new(),
            receipts: BTreeMap::new(),
            submitted: Vec::new(),
            queue_then_complete: false,
            completes_after: 1,
            queued: Vec::new(),
            intents: Vec::new(),
            fail_submit_at: None,
            cancelled: Vec::new(),
            supports_cancel: true,
            max_ticks_per_advance: None,
            overshoot_by: 0,
            retained_from: 0,
            schemas: Vec::new(),
            page_fault: std::cell::Cell::new(None),
            scopes: vec![
                family::ENTITIES.into(),
                family::FACTS.into(),
                family::HISTORY.into(),
            ],
        }
    }

    fn frontier(&self) -> Frontier {
        Frontier {
            revision: Revision(format!("r{}", self.rev)),
            cursor: self.events.len() as u64,
            tick: self.tick,
        }
    }

    /// Commits an intent: its event in the journal and its final receipt.
    fn commit(&mut self, intent: &Intent) -> Receipt {
        self.rev += 1;
        let seq = (self.events.len() + 1) as u64;
        self.events.push(Event {
            event_id: format!("{}:ev:{seq}", self.id),
            source: self.id.clone(),
            sequence: seq,
            tick: self.tick,
            event_type: intent.action_type.clone(),
            actor_id: intent.actor_ref.clone(),
            subject_ids: vec![],
            payload: intent.parameters.clone(),
            cause_event_ids: vec![],
            correlation_id: Some(intent.operation_id.clone()),
            visibility: nexus::provider::PUBLIC_POLICY.into(),
            schema_version: 1,
        });
        let mut r = Receipt::new(&intent.operation_id, Status::Completed);
        r.authority_revision = Some(format!("r{}", self.rev));
        r.event_refs = vec![format!("{}:ev:{seq}", self.id)];
        self.receipts.insert(intent.operation_id.clone(), r.clone());
        r
    }
}

impl Provider for ExternalWorld {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new(&self.id, "external_world", "0.1.0");
        d.schemas = self.schemas.clone();
        d.authority_scopes = self.scopes.clone();
        d.capabilities = BTreeSet::from([
            cap::STATE_QUERY.into(),
            cap::HISTORY_READ.into(),
            cap::ACTION_SUBMIT.into(),
            cap::ACTION_STATUS.into(),
        ]);
        if self.supports_cancel {
            d.capabilities.insert(cap::ACTION_CANCEL.into());
        }
        d
    }

    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(self.frontier())
    }

    fn query_at(
        &self,
        _frontier: Option<&Frontier>,
        query: &Value,
        _observer: &Observer,
    ) -> Result<ProjectionPage> {
        let Some(sq) = SharedQuery::try_from_value(query)? else {
            return Err(NexusError::new(ErrorCode::Unsupported, "unsupported query"));
        };
        let items = match sq {
            SharedQuery::Facts { subject, predicate } => self
                .facts
                .iter()
                .filter(|f| {
                    subject.as_deref().map_or(true, |s| f.subject == s)
                        && predicate.as_deref().map_or(true, |p| f.predicate == p)
                })
                .map(Fact::to_value)
                .collect(),
            SharedQuery::EntitiesOfType { entity_type } => self
                .entities
                .iter()
                .filter(|(_, (et, _))| et == &entity_type)
                .map(|(id, (et, avail))| {
                    Value::map([
                        ("id", id.as_str().into()),
                        ("entity_type", et.as_str().into()),
                        ("available", (*avail).into()),
                    ])
                })
                .collect(),
            SharedQuery::EntityAvailable { entity_id } => self
                .entities
                .get(&entity_id)
                .map(|(_, a)| vec![Value::map([("available", (*a).into())])])
                .unwrap_or_default(),
            SharedQuery::EntityAttr { entity_id, key } => self
                .attrs
                .get(&(entity_id, key))
                .map(|v| vec![Value::map([("value", v.clone())])])
                .unwrap_or_default(),
            SharedQuery::Relationship {
                from,
                to,
                dimension,
            } => self
                .rels
                .get(&(from, to, dimension))
                .map(|v| vec![Value::map([("value", (*v).into())])])
                .unwrap_or_default(),
            SharedQuery::ObserverKnows {
                observer_id,
                predicate,
            } => {
                let knows = self
                    .beliefs
                    .get(&(observer_id, predicate))
                    .copied()
                    .unwrap_or(false);
                vec![Value::map([("knows", knows.into())])]
            }
            SharedQuery::WorldFact { predicate, subject } => self
                .facts
                .iter()
                .find(|f| {
                    f.predicate == predicate && subject.as_deref().map_or(true, |s| f.subject == s)
                })
                .map(|f| vec![Value::map([("value", f.value.clone())])])
                .unwrap_or_default(),
            SharedQuery::Goals { holder, name } => self
                .goals
                .iter()
                .filter(|((h, n), _)| {
                    h == &holder && name.as_deref().map_or(true, |want| n == want)
                })
                .map(|((h, n), status)| {
                    Value::map([
                        ("id", format!("goal:{h}:{n}").into()),
                        ("holder", h.as_str().into()),
                        ("name", n.as_str().into()),
                        ("status", status.as_str().into()),
                    ])
                })
                .collect(),
            // The mock keeps only what a holder knows, so a belief reads as known with full confidence.
            SharedQuery::Beliefs { holder, subject: _ } => self
                .beliefs
                .iter()
                .filter(|((o, _), knows)| o == &holder && **knows)
                .map(|((_, p), _)| {
                    Value::map([
                        ("holder", holder.as_str().into()),
                        ("subject", Value::Null),
                        ("predicate", p.as_str().into()),
                        ("value", true.into()),
                        ("confidence", 1000.into()),
                    ])
                })
                .collect(),
        };
        Ok(ProjectionPage {
            frontier: self.frontier(),
            items,
        })
    }

    fn read_events(
        &self,
        scope: &str,
        after: Cursor,
        through: Option<Cursor>,
        filter: &nexus::EventFilter,
        observer: &Observer,
        limit: usize,
    ) -> Result<nexus::provider::EventPage> {
        if scope != nexus::journal::WORLD {
            return Err(NexusError::new(
                ErrorCode::UnknownReference,
                format!("no journal {scope}"),
            ));
        }
        let head = self.events.len() as nexus::Cursor;
        let through = through.unwrap_or(head);
        if after > head || through > head {
            return Err(NexusError::new(
                ErrorCode::StaleCursor,
                format!("cursor beyond the journal head {head}"),
            ));
        }
        if after < self.retained_from {
            return Err(NexusError::new(
                ErrorCode::HistoryGap,
                format!(
                    "the journal is kept from cursor {}; {after} is before it",
                    self.retained_from
                ),
            ));
        }
        let mut events = Vec::new();
        let mut next = after;
        // The range examined is bounded by `through` and by `limit`; the cursor advances past what is not returned.
        for e in self
            .events
            .iter()
            .filter(|e| e.sequence > after && e.sequence <= through)
            .take(limit)
        {
            next = e.sequence;
            // NEXUS's one rule for who reads an event (its policy, or having witnessed it).
            if nexus::provider::event_readable(e, observer) && filter.matches(e) {
                events.push(e.clone());
            }
        }
        match self.page_fault.take() {
            Some(PageFault::CursorWentBack) => next = after.saturating_sub(1),
            Some(PageFault::EventRepeated) => {
                events.insert(0, self.events[(after - 1) as usize].clone())
            }
            Some(PageFault::EventBeyondCursor) => {
                next = events.last().map_or(after, |e| e.sequence - 1)
            }
            Some(PageFault::OutOfOrder) => events.reverse(),
            None => {}
        }
        Ok(nexus::provider::EventPage {
            events: events.into_iter().map(Into::into).collect(),
            next_cursor: next,
            frontier: self.frontier(),
        })
    }

    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        if self.fail_submit_at == Some(self.submitted.len() + 1) {
            self.fail_submit_at = None;
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                "simulated failure at submit",
            ));
        }
        self.submitted.push(intent.action_type.clone());
        self.intents.push(intent.clone());
        if self.queue_then_complete {
            let r = Receipt::new(&intent.operation_id, Status::Queued);
            self.receipts.insert(intent.operation_id.clone(), r.clone());
            self.queued
                .push((intent.clone(), self.completes_after.max(1)));
            return Ok(r);
        }
        Ok(self.commit(intent))
    }

    fn status(&self, operation_id: &str) -> Result<Receipt> {
        self.receipts
            .get(operation_id)
            .cloned()
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, "unknown op"))
    }

    /// As EDICT's `cancel_command`: an intent still queued is cancelled and leaves the queue; one already
    /// resolved is not (`InvalidTransition`).
    fn cancel(&mut self, operation_id: &str, reason: &str) -> Result<Receipt> {
        self.cancelled.push((operation_id.into(), reason.into()));
        if !self.supports_cancel {
            return Err(NexusError::new(ErrorCode::Unsupported, "cancel"));
        }
        match self
            .queued
            .iter()
            .position(|(intent, _)| intent.operation_id == operation_id)
        {
            Some(i) => {
                self.queued.remove(i);
                let r = Receipt::new(operation_id, Status::Cancelled);
                // Withdrawn (the tick it was taken in did not commit): forgotten, its id free (nexus::contract::WITHDRAW_REASON).
                if reason == nexus::contract::WITHDRAW_REASON {
                    self.receipts.remove(operation_id);
                } else {
                    self.receipts.insert(operation_id.into(), r.clone());
                }
                Ok(r)
            }
            None => {
                let r = self.status(operation_id)?;
                Err(NexusError::new(
                    ErrorCode::InvalidTransition,
                    format!("{operation_id} is {}", r.status.as_str()),
                ))
            }
        }
    }
}

impl ExternalWorld {
    /// The intents submitted after the first `skip`, as they came.
    fn asked_since(&self, skip: usize) -> &[Intent] {
        &self.intents[skip.min(self.intents.len())..]
    }
}

impl Advance for ExternalWorld {
    fn advance_to(&mut self, target: Tick, _budget: usize) -> Result<Frontier> {
        if self.fail_on_tick == Some(target) {
            return Err(NexusError::new(
                ErrorCode::PreconditionFailed,
                "simulated world failure",
            ));
        }
        // A world already at the target, asked again by a step that is repeated, has nothing left to resolve there.
        if self.overshoot_by == 0 && target == self.tick {
            return Ok(self.frontier());
        }
        let reach = if self.overshoot_by > 0 {
            target + self.overshoot_by
        } else {
            self.max_ticks_per_advance
                .map_or(target, |most| self.tick.saturating_add(most).min(target))
        };
        let complete = reach == target;
        self.tick = reach;
        self.rev += 1;
        // What was queued is resolved only when the target is reached: a tick that did not happen resolves nothing.
        if complete {
            for (intent, remaining) in std::mem::take(&mut self.queued) {
                if remaining > 1 {
                    self.queued.push((intent, remaining - 1));
                } else {
                    self.commit(&intent);
                }
            }
        }
        Ok(self.frontier())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MockAgency {
    provisional: BTreeMap<String, Vec<String>>,
    committed: Vec<String>,
    aborted: Vec<String>,
    observed_events: Vec<String>,
    /// Every receipt applied as an outcome, in order: (operation id, status).
    outcomes: Vec<(String, Status)>,
}

impl MockAgency {
    fn new() -> Self {
        MockAgency {
            provisional: BTreeMap::new(),
            committed: Vec::new(),
            aborted: Vec::new(),
            observed_events: Vec::new(),
            outcomes: Vec::new(),
        }
    }
}

impl DecisionCollector for MockAgency {
    fn collect_decisions(
        &mut self,
        tx_id: &str,
        tick: Tick,
        world: &dyn Provider,
        observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        // Query the external world purely through SharedQuery!
        let page = world.query_at(
            None,
            &SharedQuery::Facts {
                subject: None,
                predicate: Some("open".into()),
            }
            .to_value(),
            observer,
        )?;
        self.provisional.insert(
            tx_id.into(),
            vec![format!("seen_{}_at_{tick}", page.items.len())],
        );
        let intent = Intent {
            operation_id: format!("op:{tx_id}"),
            issuer_id: "agency:1".into(),
            actor_ref: None,
            action_type: "example:act".into(),
            schema_version: 1,
            effective_tick: Some(tick),
            expected_revisions: Default::default(),
            execution_epoch: None,
            parameters: Value::map([("facts_seen", (page.items.len() as i64).into())]),
        };
        Ok(vec![intent])
    }

    fn commit_decisions(&mut self, tx_id: &str) -> Result<()> {
        if let Some(items) = self.provisional.remove(tx_id) {
            self.committed.extend(items);
        }
        Ok(())
    }

    fn abort_decisions(&mut self, tx_id: &str) -> Result<()> {
        if self.provisional.remove(tx_id).is_some() {
            self.aborted.push(tx_id.into());
        }
        Ok(())
    }

    fn observe_events(&mut self, events: &[nexus::Shared<Event>]) -> Result<()> {
        self.observed_events
            .extend(events.iter().map(|e| e.event_type.clone()));
        Ok(())
    }

    fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
        self.outcomes
            .push((receipt.operation_id.clone(), receipt.status));
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MockNarrative {
    epochs: usize,
    seen_open: bool,
    requests: Vec<Value>,
    /// Inputs received, as (operation id, input type).
    inputs: Vec<(String, String)>,
}

impl NarrativeRunner for MockNarrative {
    fn run_epoch(
        &mut self,
        world: &dyn Provider,
        observer: &Observer,
        _budget: usize,
    ) -> Result<Value> {
        self.epochs += 1;
        let page = world.query_at(
            None,
            &SharedQuery::WorldFact {
                predicate: "open".into(),
                subject: Some("market:1".into()),
            }
            .to_value(),
            observer,
        )?;
        self.seen_open = page
            .items
            .first()
            .and_then(|v| v.get("value"))
            .and_then(Value::as_bool)
            == Some(true);
        // Each epoch asks the world for one action (NEXUS §12.3): the composition routes it, never the narrative.
        self.requests.push(Value::map([
            ("request_id", format!("req:{}", self.epochs).into()),
            ("target_adapter", "world".into()),
            ("action_type", "example:narrow".into()),
            ("parameters", Value::Map(BTreeMap::new().into())),
        ]));
        Ok(Value::map([("epoch", (self.epochs as i64).into())]))
    }

    fn pending_requests(&self) -> Vec<Value> {
        self.requests.clone()
    }

    fn submit_narrative_input(
        &mut self,
        operation_id: &str,
        input_type: &str,
        _payload: Value,
    ) -> Result<Receipt> {
        self.inputs.push((operation_id.into(), input_type.into()));
        Ok(Receipt::new(operation_id, Status::Completed))
    }
}

#[test]
fn i01_i02_i07_i10_composition_runs_with_external_world_not_edict() {
    let mut world = ExternalWorld::new("ext:world");
    world.facts.push(Fact::new(
        "market:1",
        "open",
        true.into(),
        0,
        "r0",
        "ext:world",
    ));
    world
        .entities
        .insert("actor:1".into(), ("individual".into(), true));
    world
        .attrs
        .insert(("market:1".into(), "open".into()), true.into());
    world
        .rels
        .insert(("actor:1".into(), "actor:2".into(), "trust".into()), 5);
    world
        .beliefs
        .insert(("actor:1".into(), "open".into()), true);

    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let mut comp = Composition::new("sess:1", &slots, &[&world]).unwrap();
    let mut agency = MockAgency::new();
    let mut narrative = MockNarrative {
        epochs: 0,
        seen_open: false,
        requests: Vec::new(),
        inputs: Vec::new(),
    };
    let obs = Observer::unrestricted("coord");

    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            1,
            100,
        )
        .unwrap();
    assert_eq!(rep.tick, 1);
    assert_eq!(rep.submitted_receipts.len(), 1);
    assert_eq!(agency.committed, vec!["seen_1_at_1"]);
    assert!(agency.aborted.is_empty());
    assert_eq!(agency.observed_events, vec!["example:act"]);
    assert_eq!(agency.outcomes.len(), 1);
    assert_eq!(narrative.epochs, 1);
    assert!(narrative.seen_open);
    assert_eq!(rep.narrative_requests.len(), 1);
    // B6: the narrative's request went to the world through the contract, after the agency's intents (B3).
    assert_eq!(
        world.submitted,
        vec!["example:act".to_string(), "example:narrow".to_string()]
    );
    // NEXUS 8: the world's journal is read by scope, through a cursor, with a filter (conformance kit).
    nexus::conformance::check_scope_and_through(&world, nexus::journal::WORLD).unwrap();
    let transfers = world
        .read_events(
            nexus::journal::WORLD,
            0,
            None,
            &nexus::EventFilter::of_type("example:act"),
            &obs,
            100,
        )
        .unwrap();
    assert_eq!(
        transfers
            .events
            .iter()
            .map(|e| e.event_type.as_str())
            .collect::<Vec<_>>(),
        vec!["example:act"]
    );
    assert_eq!(
        transfers.next_cursor,
        world.events.len() as nexus::Cursor,
        "the cursor advances past what the filter left out"
    );
    assert_eq!(rep.routed_requests.len(), 1, "{:?}", rep.routed_requests);

    // Next tick (B4): the world's receipt for that request goes back to the narrative as a task result.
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
        narrative
            .inputs
            .iter()
            .filter(|(_, kind)| kind == nexus::contract::INPUT_RECORD_TASK_RESULT)
            .map(|(op, kind)| (op.as_str(), kind.as_str()))
            .collect::<Vec<_>>(),
        vec![(
            "sess:1:request:req:1:result",
            nexus::contract::INPUT_RECORD_TASK_RESULT
        )]
    );
    assert!(narrative.inputs.iter().any(|(op, kind)| {
        op == "sess:1:request:req:1:dispatched"
            && kind == nexus::contract::INPUT_RECORD_REQUEST_DISPATCHED
    }));
    assert!(
        rep.routed_requests
            .iter()
            .any(
                |r| r.get("request_id").and_then(Value::as_str) == Some("req:1")
                    && r.get("status").and_then(Value::as_str) == Some("completed")
            ),
        "{:?}",
        rep.routed_requests
    );
}

#[test]
fn i08_failed_world_tick_aborts_provisional_agency_decisions() {
    let mut world = ExternalWorld::new("ext:world");
    world.fail_on_tick = Some(2);
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let mut comp = Composition::new("sess:2", &slots, &[&world]).unwrap();
    let mut agency = MockAgency::new();
    let obs = Observer::unrestricted("coord");

    assert!(comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .is_ok());
    assert_eq!(agency.committed.len(), 1);

    let err = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::PreconditionFailed);
    assert_eq!(
        agency.committed.len(),
        1,
        "provisional decision must not commit on failed tick"
    );
    assert_eq!(
        agency.aborted.len(),
        1,
        "provisional decision must be aborted on failed tick"
    );
}

#[test]
fn i05_auth001_auth005_ownership_rejects_overlap_and_non_owner_writes() {
    let w1 = ExternalWorld::new("w1");
    let w2 = ExternalWorld::new("w2");
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("w1".into()),
        ..Slots::default()
    };
    // w2 also claims world.entities -> overlap refused (I-05).
    let err = Composition::new("sess:3", &slots, &[&w1, &w2])
        .err()
        .expect("overlapping writers must be refused");
    assert_eq!(err.code, ErrorCode::DuplicateConflict);

    let mut w1 = ExternalWorld::new("w1");
    let mut comp = Composition::new("sess:3", &slots, &[&w1]).unwrap();
    let intent = Intent {
        operation_id: "op:1".into(),
        issuer_id: "intruder".into(),
        actor_ref: None,
        action_type: "example:act".into(),
        schema_version: 1,
        effective_tick: Some(1),
        expected_revisions: Default::default(),
        execution_epoch: None,
        parameters: Value::Map(BTreeMap::new().into()),
    };
    // Non-owner write refused (AUTH-001).
    assert_eq!(
        comp.submit_as("intruder", family::FACTS, None, &mut w1, &intent)
            .unwrap_err()
            .code,
        ErrorCode::NotAuthorised
    );
    // Owner write succeeds.
    assert!(comp
        .submit_as("w1", family::FACTS, None, &mut w1, &intent)
        .is_ok());

    // Per-actor decision authority (AUTH-005): one active controller per actor.
    comp.register_decision_controller("actor:1", "agency:1")
        .unwrap();
    assert_eq!(
        comp.register_decision_controller("actor:1", "host:1")
            .unwrap_err()
            .code,
        ErrorCode::DuplicateConflict
    );
    // Different actor can have a different controller.
    comp.register_decision_controller("actor:2", "host:1")
        .unwrap();
}

#[test]
fn handoff_and_narrative_intervention_messages_and_default_refusal() {
    let handoff = HandoffRequest {
        actor_id: "actor:1".into(),
        operation_id: "op:9".into(),
        from_executor: "abstract:1".into(),
        to_executor: "host:godot".into(),
        revoked_epoch: 1,
        granted_epoch: 2,
        checkpoint_version: 1,
        checkpoint: Value::map([("progress", 50.into())]),
        resource_claims: vec!["res:1".into()],
    };
    assert_eq!(
        HandoffRequest::from_value(&handoff.to_value()).unwrap(),
        handoff
    );

    let req = NarrativeRequest {
        request_id: "req:1".into(),
        class: InterventionClass::RequestMotivation,
        graph_id: "graph:inquiry".into(),
        occurrence_id: "occ:1".into(),
        role_id: Some("role:witness".into()),
        actor_id: Some("actor:1".into()),
        action_type: "example:share_report".into(),
        parameters: Value::map([]),
        expiry_tick: Some(10),
        correlation_id: "corr:1".into(),
    };
    assert_eq!(NarrativeRequest::from_value(&req.to_value()).unwrap(), req);

    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("w1".into()),
        agency: Some("a1".into()),
        narrative: Some("n1".into()),
        ..Slots::default()
    };
    let comp = Composition::new("sess:4", &slots, &[]).unwrap();
    // Without a decision callback, RequestMotivation is refused by default (AUTH-004, Rule 3).
    assert!(matches!(
        comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(&req, None),
        InterventionDecision::Refuse { .. }
    ));
    // With a host/decision callback, the callback decides.
    let mut accept_all = |_r: &NarrativeRequest| InterventionDecision::Accept;
    assert_eq!(
        comp.handle_narrative_request(&req, Some(&mut accept_all)),
        InterventionDecision::Accept
    );

    // DirectExecution without registered execution authority is refused (AUTH-003).
    let mut direct = req.clone();
    direct.class = InterventionClass::DirectExecution;
    assert_eq!(
        comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(
            &direct, None
        ),
        InterventionDecision::Refuse {
            reason: "NO_EXECUTION_AUTHORITY".into()
        }
    );
}

#[test]
fn final_receipt_of_an_intent_the_world_queues_reaches_the_agency_at_the_next_b4() {
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");

    // A world that resolves an intent in the tick it was submitted (EDICT's shape): the B3 receipt is progress,
    // and the B4 that follows it delivers the final receipt with the tick's events (NEXUS §9, §12.2, I-07).
    let mut world = ExternalWorld::new("ext:world");
    world.queue_then_complete = true;
    let mut comp = Composition::new("sess:q", &slots, &[&world]).unwrap();
    let mut agency = MockAgency::new();
    for tick in 1..=2 {
        let rep = comp
            .step_tick(&mut world, Some(&mut agency), None, &obs, tick, 100)
            .unwrap();
        let op = format!("op:sess:q:tx:{tick}");
        assert_eq!(
            rep.submitted_receipts
                .iter()
                .map(|r| r.status)
                .collect::<Vec<_>>(),
            vec![Status::Queued],
            "tick {tick}: queued at B3"
        );
        assert_eq!(
            rep.final_receipts
                .iter()
                .map(|r| (r.operation_id.as_str(), r.status))
                .collect::<Vec<_>>(),
            vec![(op.as_str(), Status::Completed)],
            "tick {tick}: final at B4"
        );
    }
    assert_eq!(
        agency.outcomes,
        vec![
            ("op:sess:q:tx:1".to_string(), Status::Queued),
            ("op:sess:q:tx:1".to_string(), Status::Completed),
            ("op:sess:q:tx:2".to_string(), Status::Queued),
            ("op:sess:q:tx:2".to_string(), Status::Completed),
        ],
        "each receipt is applied exactly once: progress at B3, outcome at the B4 that follows"
    );
    assert_eq!(agency.observed_events, vec!["example:act", "example:act"]);

    // A world that completes an intent one advance later: at the first B4 the receipt is still not terminal, so
    // the operation stays owed (NEXUS §9: reconciled, never issued again) until a later B4 delivers it.
    let mut slow = ExternalWorld::new("ext:world");
    slow.queue_then_complete = true;
    slow.completes_after = 2;
    let mut comp = Composition::new("sess:slow", &slots, &[&slow]).unwrap();
    let mut agency = MockAgency::new();
    let rep = comp
        .step_tick(&mut slow, Some(&mut agency), None, &obs, 1, 100)
        .unwrap();
    assert_eq!(rep.submitted_receipts[0].status, Status::Queued);
    assert!(
        rep.final_receipts.is_empty(),
        "still queued after the world's advance: nothing to deliver yet"
    );
    assert_eq!(
        slow.status("op:sess:slow:tx:1").unwrap().status,
        Status::Queued
    );
    let rep = comp
        .step_tick(&mut slow, Some(&mut agency), None, &obs, 2, 100)
        .unwrap();
    assert_eq!(
        rep.final_receipts
            .iter()
            .map(|r| r.operation_id.as_str())
            .collect::<Vec<_>>(),
        vec!["op:sess:slow:tx:1"],
        "delivered at the next tick's B4"
    );
    let rep = comp
        .step_tick(&mut slow, Some(&mut agency), None, &obs, 3, 100)
        .unwrap();
    assert_eq!(
        rep.final_receipts
            .iter()
            .map(|r| r.operation_id.as_str())
            .collect::<Vec<_>>(),
        vec!["op:sess:slow:tx:2"]
    );
    assert_eq!(
        agency
            .outcomes
            .iter()
            .map(|(op, st)| (op.as_str(), *st))
            .collect::<Vec<_>>(),
        vec![
            ("op:sess:slow:tx:1", Status::Queued),
            ("op:sess:slow:tx:2", Status::Queued),
            ("op:sess:slow:tx:1", Status::Completed),
            ("op:sess:slow:tx:3", Status::Queued),
            ("op:sess:slow:tx:2", Status::Completed),
        ]
    );
}
/// A composition joining a running world reads its journal from the world's frontier (NEXUS §6.3): its first tick
/// delivers what that tick commits, not the world's whole past. A host that wants the past perceived starts at 0.
#[test]
fn a_composition_joining_a_running_world_reads_its_journal_from_the_frontier() {
    let obs = Observer::unrestricted("cursor");
    let history = |n: u64| Event {
        event_id: format!("ext:world:ev:{n}"),
        source: "ext:world".into(),
        sequence: n,
        tick: 1,
        event_type: "example:past".into(),
        actor_id: None,
        subject_ids: vec![format!("thing:{n}")],
        payload: Value::map([("n", (n as i64).into())]),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: nexus::provider::PUBLIC_POLICY.into(),
        schema_version: 1,
    };
    fn slots() -> Slots {
        Slots {
            clock: "host:clock".into(),
            world: Some("ext:world".into()),
            ..Slots::default()
        }
    }
    let mut world = ExternalWorld::new("ext:world");
    world.events = vec![history(1), history(2), history(3)];
    let head = Provider::get_frontier(&world, nexus::journal::WORLD)
        .unwrap()
        .cursor;
    assert_eq!(head, 3, "the world's frontier is after its three events");

    let mut joined = Composition::new("sess:join", &slots(), &[&world]).unwrap();
    joined.set_world_cursor(head).unwrap();
    let rep = joined
        .step_tick(&mut world, None, None, &obs, 2, 100)
        .unwrap();
    assert!(
        rep.world_events.is_empty(),
        "a composition joining a running world does not replay its past: {:?}",
        rep.world_events
    );
    assert_eq!(
        joined.set_world_cursor(0).unwrap_err().code,
        ErrorCode::InvalidTransition,
        "set before the first tick only"
    );

    let mut fresh = Composition::new("sess:fresh", &slots(), &[&world]).unwrap();
    let rep = fresh
        .step_tick(&mut world, None, None, &obs, 2, 100)
        .unwrap();
    assert_eq!(
        rep.world_events.len(),
        3,
        "from the start, the past is delivered"
    );
}

#[test]
fn i17_i18_coordinator_checkpoint_restores_into_a_new_composition_and_the_next_tick_is_the_originals(
) {
    fn slots() -> Slots {
        Slots {
            clock: "host:clock".into(),
            world: Some("ext:world".into()),
            agency: Some("agency:1".into()),
            narrative: Some("narrative:1".into()),
            ..Slots::default()
        }
    }
    fn narrative() -> MockNarrative {
        MockNarrative {
            epochs: 0,
            seen_open: false,
            requests: Vec::new(),
            inputs: Vec::new(),
        }
    }
    let obs = Observer::unrestricted("coord");
    let mut world = ExternalWorld::new("ext:world");
    world.facts.push(Fact::new(
        "market:1",
        "open",
        true.into(),
        0,
        "r0",
        "ext:world",
    ));
    let mut original = Composition::new("sess:cp", &slots(), &[&world]).unwrap();
    original
        .register_decision_controller("actor:1", "agency:1")
        .unwrap();
    let mut agency_a = MockAgency::new();
    let mut narrative_a = narrative();
    original
        .step_tick(
            &mut world,
            Some(&mut agency_a),
            Some(&mut narrative_a),
            &obs,
            1,
            100,
        )
        .unwrap();
    // Tick 1 left the composition with one event delivered at B4 (the agency's act) and one not yet read (the
    // narrative's request, which this world answers at once at B6, after B4): the unread suffix. One narrative
    // request is outstanding and one transaction is recorded.
    //
    // What each part was at the save. Each engine has its own checkpoint (the world's, the agency's, the
    // narrative's); copies of the saved state stand in for those, so that only the composition's own restore
    // differs between the original and the composition restored from `saved`.
    let after_tick_1 = (world.clone(), agency_a.clone(), narrative_a.clone());

    let saved = original.checkpoint();
    let component = ComponentCheckpoint::from_value(&saved).unwrap();
    assert_eq!(component.engine_type, nexus::coordinator::ENGINE_TYPE);
    assert_eq!(
        component.instance_id, "sess:cp",
        "the coordinator of a session is keyed by the session id"
    );
    assert_eq!(component.frontier.tick, 1);
    assert_eq!(
        component.unread_suffix_start, 1,
        "I-17: the cursor the agency was shown up to"
    );
    assert_eq!(component.frontier.cursor, 1);
    assert_eq!(
        component.state_hash,
        nexus::json::hash(&component.payload),
        "the state hash is the payload's checksum"
    );
    let p = &component.payload;
    assert_eq!(p.get("world_cursor").and_then(Value::as_int), Some(1));
    assert_eq!(p.get("tx_counter").and_then(Value::as_int), Some(1));
    assert_eq!(
        p.get("pending_outcomes"),
        Some(&Value::List(Vec::new())),
        "nothing was queued: nothing is owed"
    );
    let outstanding = p
        .get("outstanding_requests")
        .and_then(Value::as_list)
        .unwrap();
    assert_eq!(outstanding.len(), 1);
    assert_eq!(
        outstanding[0].get("request_id").and_then(Value::as_str),
        Some("req:1")
    );
    assert_eq!(
        outstanding[0].get("operation_id").and_then(Value::as_str),
        Some("sess:cp:request:req:1")
    );
    assert_eq!(
        p.get("coordinator")
            .and_then(|c| c.get("tick"))
            .and_then(Value::as_int),
        Some(1)
    );
    // AUTH-005: a decision controller registered before the save is in the authority map.
    let ownership = nexus::OwnershipMap::from_value(p.get("ownership").unwrap()).unwrap();
    assert_eq!(
        ownership.owner(family::DECISIONS, Authority::Decision, Some("actor:1")),
        Some("agency:1")
    );

    // It is one component of a coordinated checkpoint: the manifest's checksum and content lock cover it.
    let mut manifest = CoordinatedCheckpoint::new("sess:cp", 1);
    manifest.add_component(component.clone());
    let decoded =
        CoordinatedCheckpoint::decode_and_verify(&manifest.encode(), &BTreeMap::new()).unwrap();
    assert_eq!(decoded.components["sess:cp"], component);

    // Restored into a new composition, with the world, the agency and the narrative each back at what they were
    // at the save, the next tick is the original's in every part (I-17, I-18): the report, each engine's state
    // afterwards, and the coordinator's component hash.
    let (mut world_b, mut agency_b, mut narrative_b) = after_tick_1.clone();
    let mut restored = Composition::new("sess:cp", &slots(), &[&world_b]).unwrap();
    restored.restore(&saved).unwrap();
    assert_eq!(
        restored.checkpoint(),
        saved,
        "a restored composition's checkpoint is the one it restored"
    );
    assert_eq!(
        restored
            .ownership
            .owner(family::DECISIONS, Authority::Decision, Some("actor:1")),
        Some("agency:1")
    );
    let rep_a = original
        .step_tick(
            &mut world,
            Some(&mut agency_a),
            Some(&mut narrative_a),
            &obs,
            2,
            100,
        )
        .unwrap();
    let rep_b = restored
        .step_tick(
            &mut world_b,
            Some(&mut agency_b),
            Some(&mut narrative_b),
            &obs,
            2,
            100,
        )
        .unwrap();
    assert_eq!(
        rep_a, rep_b,
        "the same events from the saved cursor, the same requests routed, the same receipts"
    );
    assert_eq!(
        agency_a, agency_b,
        "the agency is given the same events and outcomes"
    );
    assert_eq!(narrative_a, narrative_b);
    assert_eq!(
        narrative_b
            .inputs
            .iter()
            .filter(|(_, ty)| ty == nexus::contract::INPUT_RECORD_TASK_RESULT)
            .count(),
        1,
        "the narrative is given the saved request's receipt at the next B4: {:?}",
        narrative_b.inputs
    );
    assert_eq!(world, world_b);
    assert_eq!(
        original.checkpoint(),
        restored.checkpoint(),
        "I-18: the same inputs give matching component hashes"
    );

    // A new composition that was not restored, over the same saved parts, does not route the tick the same way:
    // its cursor is 0, so tick 1's events are delivered again; it does not hold req:1 outstanding, so the
    // narrative never hears its receipt; and its transaction counter restarted.
    let (mut world_c, mut agency_c, mut narrative_c) = after_tick_1.clone();
    let mut fresh = Composition::new("sess:cp", &slots(), &[&world_c]).unwrap();
    fresh
        .step_tick(
            &mut world_c,
            Some(&mut agency_c),
            Some(&mut narrative_c),
            &obs,
            2,
            100,
        )
        .unwrap();
    assert_eq!(
        agency_c.observed_events,
        vec![
            "example:act",
            "example:act",
            "example:narrow",
            "example:act"
        ],
        "tick 1's events (the act it had seen and the request it had not) are delivered again"
    );
    assert_eq!(
        agency_a.observed_events,
        vec!["example:act", "example:narrow", "example:act"],
        "whereas the original read from the saved cursor"
    );
    assert!(
        narrative_c
            .inputs
            .iter()
            .all(|(_, ty)| ty != nexus::contract::INPUT_RECORD_TASK_RESULT),
        "req:1's receipt is never given to the narrative: {:?}",
        narrative_c.inputs
    );
    assert_eq!(
        fresh
            .checkpoint()
            .get("payload")
            .and_then(|p| p.get("tx_counter"))
            .and_then(Value::as_int),
        Some(1)
    );
    assert_eq!(
        original
            .checkpoint()
            .get("payload")
            .and_then(|p| p.get("tx_counter"))
            .and_then(Value::as_int),
        Some(2)
    );

    // Refused, and nothing changed: another session's coordinator; a component of another engine; a payload
    // that does not match its state hash; a composition whose authority map is not the saved one's (I-22); a
    // composition that has already stepped (NEXUS §18).
    let mut other_session =
        Composition::new("sess:other", &slots(), &[&ExternalWorld::new("ext:world")]).unwrap();
    assert_eq!(
        other_session.restore(&saved).unwrap_err().code,
        ErrorCode::IncompatibleVersion
    );
    let mut not_a_coordinator = ComponentCheckpoint::from_value(&saved).unwrap();
    not_a_coordinator.engine_type = "edict".into();
    let mut fresh =
        Composition::new("sess:cp", &slots(), &[&ExternalWorld::new("ext:world")]).unwrap();
    assert_eq!(
        fresh
            .restore(&not_a_coordinator.to_value())
            .unwrap_err()
            .code,
        ErrorCode::IncompatibleVersion
    );
    let mut tampered = ComponentCheckpoint::from_value(&saved).unwrap();
    if let Value::Map(m) = &mut tampered.payload {
        m.insert("world_cursor".into(), 0.into());
    }
    let mut fresh =
        Composition::new("sess:cp", &slots(), &[&ExternalWorld::new("ext:world")]).unwrap();
    assert_eq!(
        fresh.restore(&tampered.to_value()).unwrap_err().code,
        ErrorCode::InvalidSchema
    );
    assert_eq!(
        fresh
            .checkpoint()
            .get("payload")
            .and_then(|p| p.get("tx_counter"))
            .and_then(Value::as_int),
        Some(0),
        "a refused restore changes nothing"
    );
    let without_narrative = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let mut configured_otherwise = Composition::new(
        "sess:cp",
        &without_narrative,
        &[&ExternalWorld::new("ext:world")],
    )
    .unwrap();
    assert_eq!(
        configured_otherwise.restore(&saved).unwrap_err().code,
        ErrorCode::IncompatibleVersion
    );
    assert_eq!(
        restored.restore(&saved).unwrap_err().code,
        ErrorCode::InvalidTransition
    );
}

/// I-22, NEXUS 18: a coordinator checkpoint records the version of the coordinator that wrote it. One written by
/// another version does not restore (the record's shape is that version's), and the refusal changes nothing.
#[test]
fn i22_a_coordinator_checkpoint_of_another_engine_version_is_refused_with_nothing_changed() {
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let mut world = ExternalWorld::new("ext:world");
    let mut stepped = Composition::new("sess:v", &slots, &[&world]).unwrap();
    stepped
        .step_tick(
            &mut world,
            None,
            None,
            &Observer::unrestricted("coord"),
            1,
            100,
        )
        .unwrap();
    let saved = stepped.checkpoint();
    assert_eq!(
        ComponentCheckpoint::from_value(&saved)
            .unwrap()
            .engine_version,
        env!("CARGO_PKG_VERSION"),
        "the checkpoint says which version wrote it"
    );

    let mut other_version = ComponentCheckpoint::from_value(&saved).unwrap();
    other_version.engine_version = "0.0.0-other".into();
    let mut fresh =
        Composition::new("sess:v", &slots, &[&ExternalWorld::new("ext:world")]).unwrap();
    let before = fresh.checkpoint();
    let err = fresh.restore(&other_version.to_value()).unwrap_err();
    assert_eq!(err.code, ErrorCode::IncompatibleVersion);
    assert!(err.message.contains("0.0.0-other"), "{err}");
    assert_eq!(
        fresh.checkpoint(),
        before,
        "a refused restore changes nothing"
    );
    // The same version still restores: the refusal left the composition as it was.
    fresh.restore(&saved).unwrap();
    assert_eq!(fresh.checkpoint(), saved);
}

#[test]
fn i17_a_receipt_owed_to_the_agency_survives_the_coordinator_checkpoint() {
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    // A world that completes an intent one advance after queueing it: at tick 1's B4 the receipt is still not
    // terminal, so tick 1's intent is owed to the agency when the composition is checkpointed.
    let mut world = ExternalWorld::new("ext:world");
    world.queue_then_complete = true;
    world.completes_after = 2;
    let mut original = Composition::new("sess:debt", &slots, &[&world]).unwrap();
    let mut agency_a = MockAgency::new();
    let rep = original
        .step_tick(&mut world, Some(&mut agency_a), None, &obs, 1, 100)
        .unwrap();
    assert!(rep.final_receipts.is_empty());
    // What each part was at the save: the world's and the agency's state (copies stand in for their checkpoints).
    let owed = (world.clone(), agency_a.clone());

    let saved = original.checkpoint();
    let owed_ids = saved
        .get("payload")
        .and_then(|p| p.get("pending_outcomes"))
        .and_then(Value::as_list)
        .unwrap();
    assert_eq!(
        owed_ids
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["op:sess:debt:tx:1"],
        "I-17: the pending operation is in the checkpoint"
    );

    // The restored composition pays the debt at its first B4, as the original does at tick 2's: with the agency
    // back at what it was at the save, the next tick leaves it in the same state as the original's.
    let (mut world_b, mut agency_b) = owed.clone();
    let mut restored = Composition::new("sess:debt", &slots, &[&world_b]).unwrap();
    restored.restore(&saved).unwrap();
    let rep_a = original
        .step_tick(&mut world, Some(&mut agency_a), None, &obs, 2, 100)
        .unwrap();
    let rep_b = restored
        .step_tick(&mut world_b, Some(&mut agency_b), None, &obs, 2, 100)
        .unwrap();
    assert_eq!(rep_a, rep_b);
    assert_eq!(
        rep_a
            .final_receipts
            .iter()
            .map(|r| r.operation_id.as_str())
            .collect::<Vec<_>>(),
        vec!["op:sess:debt:tx:1"]
    );
    assert_eq!(agency_a, agency_b);
    assert_eq!(world, world_b);

    // One that was not restored restarts its transaction ids: its first intent goes out under the owed intent's
    // operation id, and the world's receipts for two different intents cannot be told apart (NEXUS §9).
    let (mut world_c, _agency_c) = owed.clone();
    let mut fresh = Composition::new("sess:debt", &slots, &[&world_c]).unwrap();
    let mut agency_c = MockAgency::new();
    let rep = fresh
        .step_tick(&mut world_c, Some(&mut agency_c), None, &obs, 2, 100)
        .unwrap();
    assert_eq!(
        rep.submitted_receipts[0].operation_id, "op:sess:debt:tx:1",
        "the id of the intent tick 1 queued, reused for another intent"
    );
}

// ------------------------------------------------------------------------------------------------------------- NEXUS 14

/// A narrative that asks the world for an action, once for nobody in particular and once naming an actor.
struct AskingNarrative {
    requests: Vec<Value>,
    inputs: Vec<(String, String, Value)>,
}

impl NarrativeRunner for AskingNarrative {
    fn run_epoch(
        &mut self,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Value> {
        Ok(Value::Null)
    }
    fn pending_requests(&self) -> Vec<Value> {
        self.requests.clone()
    }
    fn submit_narrative_input(
        &mut self,
        operation_id: &str,
        input_type: &str,
        payload: Value,
    ) -> Result<Receipt> {
        self.inputs
            .push((operation_id.into(), input_type.into(), payload));
        Ok(Receipt::new(operation_id, Status::Completed))
    }
}

/// An agency that answers the narrative's requests as told, by request id; anything else is refused.
struct AnsweringAgency {
    answers: BTreeMap<String, InterventionDecision>,
    asked: Vec<String>,
}

impl DecisionCollector for AnsweringAgency {
    fn collect_decisions(
        &mut self,
        _tx_id: &str,
        _tick: Tick,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        Ok(Vec::new())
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
    fn narrative_request(&mut self, req: &NarrativeRequest) -> Result<InterventionDecision> {
        self.asked.push(req.request_id.clone());
        Ok(self
            .answers
            .get(&req.request_id)
            .cloned()
            .unwrap_or(InterventionDecision::Refuse {
                reason: "NO_DECISION_HANDLER".into(),
            }))
    }
}

fn two_requests() -> Vec<Value> {
    vec![
        Value::map([
            ("request_id", "req:open".into()),
            ("target_adapter", "world".into()),
            ("action_type", "example:narrow".into()),
            ("parameters", Value::Map(BTreeMap::new().into())),
        ]),
        Value::map([
            ("request_id", "req:actor".into()),
            ("target_adapter", "world".into()),
            ("action_type", "example:deliver".into()),
            ("actor_id", "actor:1".into()),
            ("parameters", Value::Map(BTreeMap::new().into())),
        ]),
    ]
}

fn routing(report: &TickReport, request_id: &str) -> Value {
    report
        .routed_requests
        .iter()
        .find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id))
        .map(|r| r.get("outcome").cloned().unwrap_or(Value::Null))
        .unwrap_or(Value::Null)
}

#[test]
fn auth003_auth004_a_narrative_request_naming_an_actor_reaches_the_world_only_when_the_actor_accepts(
) {
    // NEXUS 14, AUTH-003, AUTH-004: a narrative request is not an agent's decision. A request that names no one
    // is an opportunity the world may take up; one that names an actor is a motivation request the actor's
    // decision authority accepts or refuses (rule 3: a message with a fixed default, refusal), and the world
    // sees it only on acceptance; on refusal the narrative is told; on defer it is asked again next tick. Only
    // a graph registered as the actor's execution authority sends a request straight to the world.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");

    // Refused: the world gets the open request and not the actor's; the narrative is told why.
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:1", &slots, &[&world]).unwrap();
    let mut agency = AnsweringAgency {
        answers: BTreeMap::new(),
        asked: Vec::new(),
    };
    let mut narrative = AskingNarrative {
        requests: two_requests(),
        inputs: Vec::new(),
    };
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            1,
            100,
        )
        .unwrap();
    assert_eq!(
        agency.asked,
        vec!["req:actor".to_string()],
        "only the request naming an actor is asked"
    );
    assert_eq!(
        world.submitted,
        vec!["example:narrow".to_string()],
        "the refused request never reaches the world"
    );
    assert_eq!(routing(&rep, "req:open"), "completed".into());
    assert_eq!(
        routing(&rep, "req:actor"),
        "refused:NO_DECISION_HANDLER".into()
    );
    let told = narrative
        .inputs
        .iter()
        .find(|(op, _, _)| op == "sess:1:request:req:actor:result")
        .expect("the narrative is told the outcome");
    assert_eq!(told.1, "core:record_task_result");
    assert_eq!(told.2.get("status").and_then(Value::as_str), Some("failed"));
    assert_eq!(
        told.2
            .get("result")
            .and_then(|r| r.get("code"))
            .and_then(Value::as_str),
        Some("NO_DECISION_HANDLER")
    );

    // Accepted: the world gets it under the actor's reference, from the narrative's issuer.
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:2", &slots, &[&world]).unwrap();
    let mut agency = AnsweringAgency {
        answers: BTreeMap::from([("req:actor".to_string(), InterventionDecision::Accept)]),
        asked: Vec::new(),
    };
    let mut narrative = AskingNarrative {
        requests: two_requests(),
        inputs: Vec::new(),
    };
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            1,
            100,
        )
        .unwrap();
    assert_eq!(
        world.submitted,
        vec!["example:narrow".to_string(), "example:deliver".to_string()]
    );
    let deliver = world
        .intents
        .iter()
        .find(|i| i.action_type == "example:deliver")
        .expect("submitted");
    assert_eq!(
        (deliver.actor_ref.as_deref(), deliver.issuer_id.as_str()),
        (Some("actor:1"), "sess:2:narrative")
    );
    assert_eq!(routing(&rep, "req:actor"), "completed".into());
    assert!(
        narrative
            .inputs
            .iter()
            .all(|(_, ty, _)| ty != nexus::contract::INPUT_RECORD_TASK_RESULT),
        "no task result yet: the final receipt comes at a later B4 (only dispatch reported): {:?}",
        narrative.inputs
    );

    // Deferred: asked, not sent, not told; it will be asked again.
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:3", &slots, &[&world]).unwrap();
    let mut agency = AnsweringAgency {
        answers: BTreeMap::from([("req:actor".to_string(), InterventionDecision::Defer)]),
        asked: Vec::new(),
    };
    let mut narrative = AskingNarrative {
        requests: two_requests(),
        inputs: Vec::new(),
    };
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            1,
            100,
        )
        .unwrap();
    assert_eq!(agency.asked, vec!["req:actor".to_string()]);
    assert_eq!(world.submitted, vec!["example:narrow".to_string()]);
    assert_eq!(routing(&rep, "req:actor"), "deferred".into());
    assert!(narrative
        .inputs
        .iter()
        .all(|(_, ty, _)| ty != nexus::contract::INPUT_RECORD_TASK_RESULT));

    // No agency to ask: refused, and the narrative is told.
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:4", &slots, &[&world]).unwrap();
    let mut narrative = AskingNarrative {
        requests: two_requests(),
        inputs: Vec::new(),
    };
    let rep = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 1, 100)
        .unwrap();
    assert_eq!(world.submitted, vec!["example:narrow".to_string()]);
    assert_eq!(
        routing(&rep, "req:actor"),
        "refused:NO_DECISION_HANDLER".into()
    );
    assert_eq!(
        narrative
            .inputs
            .iter()
            .filter(|(_, ty, _)| ty == nexus::contract::INPUT_RECORD_TASK_RESULT)
            .count(),
        1
    );

    // A graph registered as the actor's execution authority sends its request straight through (NEXUS 14: direct
    // execution requires assigned authority).
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:5", &slots, &[&world]).unwrap();
    comp.ownership
        .register(
            family::DECISIONS,
            Authority::Execution,
            "graph:1",
            Some("actor:1"),
        )
        .unwrap();
    let mut agency = AnsweringAgency {
        answers: BTreeMap::new(),
        asked: Vec::new(),
    };
    let mut with_graph = two_requests();
    if let Value::Map(m) = &mut with_graph[1] {
        m.insert("graph_id".into(), "graph:1".into());
    }
    let mut narrative = AskingNarrative {
        requests: with_graph,
        inputs: Vec::new(),
    };
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            1,
            100,
        )
        .unwrap();
    assert!(
        agency.asked.is_empty(),
        "nobody is asked: the graph holds the actor's execution authority"
    );
    assert_eq!(
        world.submitted,
        vec!["example:narrow".to_string(), "example:deliver".to_string()]
    );
    assert_eq!(routing(&rep, "req:actor"), "completed".into());
}

// ------------------------------------------------------------------------------------------------------------- NEXUS 13

/// An agency that hands an actor between executors as the contract asks: the executor named must hold the
/// actor's lease at the revoked epoch (I-14), the checkpoint version must be one it supports, and the lease
/// moves to the new executor at the granted epoch.
struct HandoffAgency {
    leases: LeaseManager,
    #[allow(dead_code)]
    checkpoints: Vec<String>,
    supports: u32,
}

impl ActivityHandoff for HandoffAgency {
    fn execution_checkpoint(&self, actor_id: &str) -> Result<Value> {
        self.leases.current(actor_id).ok_or_else(|| {
            NexusError::new(
                ErrorCode::UnknownReference,
                format!("no lease for {actor_id}"),
            )
        })?;
        Ok(Value::map([
            ("actor", actor_id.into()),
            ("progress", 3.into()),
        ]))
    }

    fn hand_off(&mut self, req: &HandoffRequest) -> Result<Receipt> {
        self.leases
            .validate(&req.actor_id, &req.from_executor, req.revoked_epoch)?;
        if req.checkpoint_version != self.supports {
            return Err(NexusError::new(
                ErrorCode::IncompatibleVersion,
                format!(
                    "checkpoint version {} not supported",
                    req.checkpoint_version
                ),
            ));
        }
        let lease = self.leases.transfer(&req.actor_id, &req.to_executor)?;
        if lease.epoch != req.granted_epoch {
            return Err(NexusError::new(
                ErrorCode::PreconditionFailed,
                format!(
                    "the granted epoch is {}, not {}",
                    lease.epoch, req.granted_epoch
                ),
            ));
        }
        let mut r = Receipt::new(&req.operation_id, Status::Completed);
        r.authority_revision = Some(format!("epoch:{}", lease.epoch));
        Ok(r)
    }
}

fn handoff(
    id: &str,
    from: &str,
    to: &str,
    revoked: u64,
    granted: u64,
    version: u32,
) -> HandoffRequest {
    HandoffRequest {
        actor_id: "actor:1".into(),
        operation_id: id.into(),
        from_executor: from.into(),
        to_executor: to.into(),
        revoked_epoch: revoked,
        granted_epoch: granted,
        checkpoint_version: version,
        checkpoint: Value::map([("progress", 3.into())]),
        resource_claims: vec!["claim:1".into()],
    }
}

#[test]
fn a_hand_over_happens_at_a_barrier_fences_the_old_epoch_and_moves_the_execution_authority() {
    // NEXUS 13, AUTH-006, I-14: at a barrier the agency revokes the old lease and grants a higher epoch; the
    // execution authority over the actor moves in the ownership map with it; a stale request, an unsupported
    // checkpoint or a mid-tick attempt changes nothing.
    let slots = Slots {
        clock: "host:clock".into(),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let mut comp = Composition::new("sess:h", &slots, &[]).unwrap();
    let mut agency = HandoffAgency {
        leases: LeaseManager::new(),
        checkpoints: Vec::new(),
        supports: 1,
    };
    agency.leases.grant("actor:1", "executor:default").unwrap();
    let checkpoint = agency.execution_checkpoint("actor:1").unwrap();
    assert_eq!(checkpoint.get("progress"), Some(&Value::Int(3)));
    let mut req = handoff("host:claim:1", "executor:default", "host:view", 1, 2, 1);
    req.checkpoint = checkpoint;
    let r = comp.hand_off(&mut agency, req).unwrap();
    assert_eq!(
        (r.status.clone(), r.authority_revision.as_deref()),
        (Status::Completed, Some("epoch:2"))
    );
    assert_eq!(
        comp.ownership
            .owner(family::DECISIONS, Authority::Execution, Some("actor:1")),
        Some("host:view"),
        "the new executor holds the actor's execution authority"
    );
    assert!(
        agency
            .leases
            .validate("actor:1", "executor:default", 1)
            .is_err(),
        "the old executor's epoch is fenced (I-14)"
    );
    assert!(agency.leases.validate("actor:1", "host:view", 2).is_ok());
    // A stale request names the old executor and epoch: refused, nothing moves.
    let e = comp
        .hand_off(
            &mut agency,
            handoff("host:claim:2", "executor:default", "host:other", 1, 2, 1),
        )
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotAuthorised);
    assert_eq!(
        comp.ownership
            .owner(family::DECISIONS, Authority::Execution, Some("actor:1")),
        Some("host:view")
    );
    // An unsupported checkpoint version: refused, nothing moves.
    let e = comp
        .hand_off(
            &mut agency,
            handoff("host:claim:3", "host:view", "host:other", 2, 3, 7),
        )
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::IncompatibleVersion);
    assert_eq!(
        comp.ownership
            .owner(family::DECISIONS, Authority::Execution, Some("actor:1")),
        Some("host:view"),
        "a refused hand-over leaves the authority where it was"
    );
    assert_eq!(
        agency.leases.current("actor:1").unwrap().holder,
        "host:view"
    );
    // A granted epoch that is not higher, and a hand-over in the middle of a tick, are refused before anyone is asked.
    assert_eq!(
        comp.hand_off(
            &mut agency,
            handoff("host:claim:4", "host:view", "host:other", 2, 2, 1)
        )
        .unwrap_err()
        .code,
        ErrorCode::PreconditionFailed
    );
    comp.coordinator.begin_tick(1, "sess:h:tx:1").unwrap();
    comp.coordinator
        .advance_barrier(Barrier::B3WorldCommit)
        .unwrap();
    assert_eq!(
        comp.hand_off(
            &mut agency,
            handoff("host:claim:5", "host:view", "host:other", 2, 3, 1)
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidTransition
    );
    assert_eq!(
        agency.leases.current("actor:1").unwrap().holder,
        "host:view"
    );
}

/// NEXUS 13, 18: a hand-over happens between ticks. A tick that fails leaves no tick in progress (its transaction is
/// recorded aborted or committed, NEXUS 18), so the barrier it failed at is not held against `hand_off`: a host that
/// claims or releases an actor after a failed step is answered as it is after a completed one, and the next tick runs.
#[test]
fn after_a_failed_tick_the_barrier_is_not_held_against_a_hand_over() {
    let obs = Observer::unrestricted("coord");
    let handoff_agency = || {
        let mut a = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        a.leases.grant("actor:1", "executor:default").unwrap();
        a
    };
    let slots = full_slots();

    // A failure before the world commits (B3): the record says aborted, and a hand-over is answered.
    let mut world = ExternalWorld::new("ext:world");
    world.fail_on_tick = Some(1);
    let mut comp = Composition::new("sess:hf", &slots, &[&world]).unwrap();
    let mut agency = handoff_agency();
    let err = comp
        .step_tick(&mut world, None, None, &obs, 1, 100)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::PreconditionFailed);
    assert_eq!(
        recorded_decision(&comp, "sess:hf:tx:1").as_deref(),
        Some("aborted")
    );
    assert_eq!(
        comp.coordinator.barrier(),
        Barrier::B3WorldCommit,
        "the record keeps the barrier it failed at"
    );
    assert!(
        !comp.coordinator.tick_in_progress(),
        "no tick is in progress"
    );
    let r = comp
        .hand_off(
            &mut agency,
            handoff("host:claim:1", "executor:default", "host:view", 1, 2, 1),
        )
        .unwrap();
    assert_eq!(
        (r.status.clone(), r.authority_revision.as_deref()),
        (Status::Completed, Some("epoch:2")),
        "a hand-over is possible after a failed tick"
    );
    assert_eq!(
        comp.ownership
            .owner(family::DECISIONS, Authority::Execution, Some("actor:1")),
        Some("host:view")
    );
    // The next tick runs.
    world.fail_on_tick = None;
    let rep = comp
        .step_tick(&mut world, None, None, &obs, 2, 100)
        .unwrap();
    assert_eq!(rep.tick, 2);
    assert_eq!(
        recorded_decision(&comp, "sess:hf:tx:2").as_deref(),
        Some("committed")
    );

    // A failure after the world committed (B5): the record says committed, and a hand-over is answered.
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:hg", &slots, &[&world]).unwrap();
    let mut agency = handoff_agency();
    let mut narrative = FailingNarrative {
        fail: Some(FailAt::Epoch),
        epochs: 0,
    };
    let err = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 1, 100)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ProviderUnavailable);
    assert_eq!(
        recorded_decision(&comp, "sess:hg:tx:1").as_deref(),
        Some("committed")
    );
    assert!(!comp.coordinator.tick_in_progress());
    let r = comp
        .hand_off(
            &mut agency,
            handoff("host:claim:1", "executor:default", "host:view", 1, 2, 1),
        )
        .unwrap();
    assert_eq!(r.authority_revision.as_deref(), Some("epoch:2"));
}

// --------------------------------------------------------------------------------------------- NEXUS 11, 18: a failure at a barrier

/// Where a mock fails, by the barrier and the call that fails there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailAt {
    /// B2: the agency's `collect_decisions`.
    Collect,
    /// B3: the world's second `submit`.
    Submit,
    /// B3: the world's `advance_to`.
    Advance,
    /// B3: the agency's `commit_decisions`, after the world committed.
    Commit,
    /// B4: the agency's `observe_events`.
    Observe,
    /// B4: the narrative's `submit_narrative_input` (the result of a request the world finished).
    Input,
    /// B5: the narrative's `run_epoch`.
    Epoch,
    /// B6: the agency's `narrative_request`.
    NarrativeRequest,
}

/// An agency that returns two intents a tick and fails where told. Every transaction call is recorded as
/// (call, transaction).
#[derive(Clone, Debug, PartialEq, Eq)]
struct FailingAgency {
    fail: Option<FailAt>,
    calls: Vec<(String, String)>,
    /// Every receipt applied as an outcome, in order: (operation id, status).
    outcomes: Vec<(String, Status)>,
}

impl FailingAgency {
    fn new(fail: Option<FailAt>) -> Self {
        FailingAgency {
            fail,
            calls: Vec::new(),
            outcomes: Vec::new(),
        }
    }

    fn called(&self, call: &str, tx_id: &str) -> bool {
        self.calls.iter().any(|(c, tx)| c == call && tx == tx_id)
    }
}

impl DecisionCollector for FailingAgency {
    fn collect_decisions(
        &mut self,
        tx_id: &str,
        tick: Tick,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        self.calls.push(("collect".into(), tx_id.into()));
        if self.fail == Some(FailAt::Collect) {
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                "simulated failure at B2",
            ));
        }
        // Operation ids name the transaction, so that two attempts at one tick never share an id (NEXUS §9).
        let tx = tx_id.rsplit(':').next().unwrap_or(tx_id);
        Ok((0..2)
            .map(|n| Intent {
                operation_id: format!("op:{tx}:{n}"),
                issuer_id: "agency:1".into(),
                actor_ref: None,
                action_type: format!("example:act{n}"),
                schema_version: 1,
                effective_tick: Some(tick),
                expected_revisions: Default::default(),
                execution_epoch: None,
                parameters: Value::map([]),
            })
            .collect())
    }

    fn commit_decisions(&mut self, tx_id: &str) -> Result<()> {
        self.calls.push(("commit".into(), tx_id.into()));
        if self.fail == Some(FailAt::Commit) {
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                "simulated failure at commit",
            ));
        }
        Ok(())
    }

    fn abort_decisions(&mut self, tx_id: &str) -> Result<()> {
        self.calls.push(("abort".into(), tx_id.into()));
        Ok(())
    }

    fn observe_events(&mut self, _events: &[nexus::Shared<Event>]) -> Result<()> {
        self.calls.push(("observe".into(), String::new()));
        if self.fail == Some(FailAt::Observe) {
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                "simulated failure at B4",
            ));
        }
        Ok(())
    }

    fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
        self.outcomes
            .push((receipt.operation_id.clone(), receipt.status));
        Ok(())
    }

    fn narrative_request(&mut self, _req: &NarrativeRequest) -> Result<InterventionDecision> {
        self.calls.push(("narrative_request".into(), String::new()));
        if self.fail == Some(FailAt::NarrativeRequest) {
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                "simulated failure at B6",
            ));
        }
        Ok(InterventionDecision::Accept)
    }
}

/// A narrative that fails where told. Each epoch asks the world for one action naming an actor, which the
/// composition puts to the agency at B6 (NEXUS 14) and, on its acceptance, sends to the world.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FailingNarrative {
    fail: Option<FailAt>,
    epochs: usize,
}

impl NarrativeRunner for FailingNarrative {
    fn run_epoch(
        &mut self,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Value> {
        if self.fail == Some(FailAt::Epoch) {
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                "simulated failure at B5",
            ));
        }
        self.epochs += 1;
        Ok(Value::Null)
    }

    fn pending_requests(&self) -> Vec<Value> {
        if self.epochs == 0 {
            return Vec::new();
        }
        vec![Value::map([
            ("request_id", format!("req:{}", self.epochs).into()),
            ("target_adapter", "world".into()),
            ("action_type", "example:narrow".into()),
            ("actor_id", "actor:1".into()),
            ("parameters", Value::Map(BTreeMap::new().into())),
        ])]
    }

    fn submit_narrative_input(
        &mut self,
        operation_id: &str,
        _input_type: &str,
        _payload: Value,
    ) -> Result<Receipt> {
        if self.fail == Some(FailAt::Input) {
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                "simulated failure at the narrative's input",
            ));
        }
        Ok(Receipt::new(operation_id, Status::Completed))
    }
}

/// The transaction decision the composition's checkpoint records for `tx` (NEXUS 18: the durable record).
fn recorded_decision(comp: &Composition, tx: &str) -> Option<String> {
    comp.checkpoint()
        .get("payload")
        .and_then(|p| p.get("coordinator"))
        .and_then(|c| c.get("tx_decisions"))
        .and_then(Value::as_map)
        .and_then(|d| d.get(tx))
        .and_then(Value::as_str)
        .map(str::to_string)
}

#[test]
fn a_failure_at_b2_b4_b5_or_b6_records_the_transaction_and_aborts_the_agency_before_the_world_commits(
) {
    // NEXUS 11: "Commit the associated A-Life decision state only when PWSE commits the tick; otherwise discard or
    // restore it." NEXUS 18: the transaction decision is part of what a checkpoint records. An error after B0, at
    // B2, at B3 (a submit, the advance, or the commit), at B4, at B5 or at B6 never leaves the transaction prepared
    // with nothing recorded. Before the world commits, the record says aborted and the agency's provisional state
    // is aborted (I-08); after the world has committed, the record says committed and the agency is not aborted.
    // The next tick runs in both cases.
    fn slots() -> Slots {
        Slots {
            clock: "host:clock".into(),
            world: Some("ext:world".into()),
            agency: Some("agency:1".into()),
            narrative: Some("narrative:1".into()),
            ..Slots::default()
        }
    }
    let obs = Observer::unrestricted("coord");
    // (where it fails, how the world is made to fail, the code the failing call answers with, what the record
    // says, whether the agency is aborted)
    // The last column is the barrier the coordinator's journal says the tick stopped at (NEXUS 10).
    let cases: [(
        FailAt,
        fn(&mut ExternalWorld),
        ErrorCode,
        TxDecision,
        bool,
        i64,
    ); 8] = [
        (
            FailAt::Collect,
            |_| {},
            ErrorCode::ProviderUnavailable,
            TxDecision::Aborted,
            true,
            2,
        ),
        (
            FailAt::Submit,
            |w| w.fail_submit_at = Some(2),
            ErrorCode::ProviderUnavailable,
            TxDecision::Aborted,
            true,
            3,
        ),
        (
            FailAt::Advance,
            |w| w.fail_on_tick = Some(1),
            ErrorCode::PreconditionFailed,
            TxDecision::Aborted,
            true,
            3,
        ),
        (
            FailAt::Commit,
            |_| {},
            ErrorCode::ProviderUnavailable,
            TxDecision::Committed,
            false,
            3,
        ),
        (
            FailAt::Observe,
            |_| {},
            ErrorCode::ProviderUnavailable,
            TxDecision::Committed,
            false,
            4,
        ),
        (
            FailAt::Input,
            |_| {},
            ErrorCode::ProviderUnavailable,
            TxDecision::Committed,
            false,
            4,
        ),
        (
            FailAt::Epoch,
            |_| {},
            ErrorCode::ProviderUnavailable,
            TxDecision::Committed,
            false,
            5,
        ),
        (
            FailAt::NarrativeRequest,
            |_| {},
            ErrorCode::ProviderUnavailable,
            TxDecision::Committed,
            false,
            6,
        ),
    ];
    for (fail_at, arm_world, code, decision, aborted, barrier) in cases {
        let mut world = ExternalWorld::new("ext:world");
        arm_world(&mut world);
        let mut comp = Composition::new("sess:f", &slots(), &[&world]).unwrap();
        let mut agency = FailingAgency::new(None);
        let mut narrative = FailingNarrative {
            fail: None,
            epochs: 0,
        };
        // The ticks before the failing one. A request's result is delivered at B4 only after a tick routed one to
        // the world, so the failure at the narrative's input needs a tick before it.
        let warm_up = if fail_at == FailAt::Input { 1 } else { 0 };
        for t in 1..=warm_up {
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
        let failing = warm_up + 1;
        let tx = format!("sess:f:tx:{failing}");
        agency.fail = Some(fail_at);
        narrative.fail = Some(fail_at);
        let err = comp
            .step_tick(
                &mut world,
                Some(&mut agency),
                Some(&mut narrative),
                &obs,
                failing,
                100,
            )
            .unwrap_err();
        assert_eq!(
            err.code, code,
            "{fail_at:?}: the error of the call that failed"
        );
        assert_eq!(
            recorded_decision(&comp, &tx).as_deref(),
            Some(decision.as_str()),
            "{fail_at:?}: the transaction is recorded in the checkpoint, not left prepared"
        );
        assert_eq!(
            agency.called("abort", &tx),
            aborted,
            "{fail_at:?}: the agency is told to abort before the world commits and not after it"
        );
        // The coordinator's journal says how the tick ended: aborted before the world committed, interrupted after
        // it, with the code and the barrier it stopped at; and a committed one says committed before that.
        let journal = journal_page(&comp, nexus::journal::COORDINATOR, 0);
        let of_tx: Vec<&Event> = journal
            .iter()
            .map(|e| &**e)
            .filter(|e| e.correlation_id.as_deref() == Some(tx.as_str()))
            .collect();
        let last = of_tx.last().unwrap_or_else(|| {
            panic!("{fail_at:?}: the failed tick is in the coordinator's journal")
        });
        let ended = if aborted {
            nexus::coordinator::event::TICK_ABORTED
        } else {
            nexus::coordinator::event::TICK_INTERRUPTED
        };
        assert_eq!(
            (
                last.event_type.as_str(),
                last.tick,
                last.payload.get("tx_id"),
                last.payload.get("code"),
                last.payload.get("barrier")
            ),
            (
                ended,
                failing,
                Some(&tx.as_str().into()),
                Some(&code.as_str().into()),
                Some(&barrier.into())
            ),
            "{fail_at:?}"
        );
        assert_eq!(
            of_tx
                .iter()
                .any(|e| e.event_type == nexus::coordinator::event::TICK_COMMITTED),
            !aborted,
            "{fail_at:?}"
        );
        // The next tick runs, and is recorded committed.
        agency.fail = None;
        narrative.fail = None;
        let next = failing + 1;
        let rep = comp
            .step_tick(
                &mut world,
                Some(&mut agency),
                Some(&mut narrative),
                &obs,
                next,
                100,
            )
            .unwrap();
        assert_eq!(rep.tick, next, "{fail_at:?}: the next tick runs");
        assert_eq!(rep.world_frontier.map(|f| f.tick), Some(next));
        assert_eq!(
            recorded_decision(&comp, &format!("sess:f:tx:{next}")).as_deref(),
            Some("committed"),
            "{fail_at:?}: the next tick commits"
        );
        if fail_at == FailAt::Commit {
            // NX-03.T4: the failed commit is retried before the next tick, and succeeds; the failing tick's receipts are
            // applied once, after it, at the next B4.
            let commits: Vec<&str> = agency
                .calls
                .iter()
                .filter(|(c, _)| c == "commit")
                .map(|(_, tx)| tx.as_str())
                .collect();
            assert_eq!(
                commits,
                vec![tx.as_str(), tx.as_str(), "sess:f:tx:2"],
                "{fail_at:?}: tx:1 tried, retried, then tx:2"
            );
            for op in ["op:1:0", "op:1:1"] {
                assert_eq!(
                    agency
                        .outcomes
                        .iter()
                        .filter(|(o, _)| o == op)
                        .map(|(_, s)| *s)
                        .collect::<Vec<_>>(),
                    vec![Status::Completed],
                    "{fail_at:?}: {op} once"
                );
            }
            assert_eq!(
                rep.final_receipts
                    .iter()
                    .map(|r| r.operation_id.as_str())
                    .collect::<Vec<_>>(),
                vec!["op:1:0", "op:1:1"],
                "{fail_at:?}"
            );
        }
    }
}

#[test]
fn intents_submitted_before_a_failing_submit_are_cancelled() {
    // NEXUS 11 (I-08): a tick that fails before the world commits is aborted. An intent the world accepted at B3
    // before the failing submit would otherwise stay with the world, which resolves it at its next advance as if
    // the tick had stood. Before the abort the composition asks the world to cancel each (NEXUS 8 `action.cancel`),
    // and what came of each is in the error's details: `cancelled`; the code the world answered, where it does not
    // cancel and the intent stays for its next advance; or `final` for one the world had already completed. The
    // same before the abort at an advance that fails.
    fn slots() -> Slots {
        Slots {
            clock: "host:clock".into(),
            world: Some("ext:world".into()),
            agency: Some("agency:1".into()),
            ..Slots::default()
        }
    }
    let obs = Observer::unrestricted("coord");
    // (operation id, its B3 receipt's status, what the cancel came to) for each intent submitted before the failure.
    let cancelled = |err: &NexusError| -> Vec<(String, String, String)> {
        err.details
            .get("cancelled")
            .and_then(Value::as_list)
            .expect("the error says what became of the intents submitted before the failure")
            .iter()
            .map(|c| {
                (
                    c.get("operation_id")
                        .and_then(Value::as_str)
                        .unwrap()
                        .to_string(),
                    c.get("status").and_then(Value::as_str).unwrap().to_string(),
                    c.get("cancel").and_then(Value::as_str).unwrap().to_string(),
                )
            })
            .collect()
    };

    // A world that queues what it accepts: the first intent is cancelled before the abort, the second submit
    // fails, and the world does not resolve the first at its next advance.
    let mut world = ExternalWorld::new("ext:world");
    world.queue_then_complete = true;
    world.fail_submit_at = Some(2);
    let mut comp = Composition::new("sess:c", &slots(), &[&world]).unwrap();
    let mut agency = FailingAgency::new(None);
    let err = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ProviderUnavailable);
    assert_eq!(
        world.submitted,
        vec!["example:act0".to_string()],
        "the second submit failed and nothing after it was asked"
    );
    assert_eq!(
        world.cancelled,
        vec![(
            "op:1:0".to_string(),
            nexus::contract::WITHDRAW_REASON.to_string()
        )]
    );
    assert_eq!(
        world.status("op:1:0").unwrap_err().code,
        ErrorCode::UnknownReference,
        "withdrawn: the world keeps no record of it"
    );
    assert!(
        world.queued.is_empty(),
        "nothing of the tick is left with the world"
    );
    assert_eq!(
        cancelled(&err),
        vec![("op:1:0".into(), "queued".into(), "cancelled".into())]
    );
    assert!(
        agency.called("abort", "sess:c:tx:1"),
        "the agency is aborted"
    );
    assert_eq!(
        recorded_decision(&comp, "sess:c:tx:1").as_deref(),
        Some("aborted")
    );
    // The next tick runs, and the cancelled intent never happens.
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
        .unwrap();
    assert_eq!(rep.tick, 2);
    assert!(
        !world
            .events
            .iter()
            .any(|e| e.correlation_id.as_deref() == Some("op:1:0")),
        "the cancelled intent is never resolved"
    );
    assert_eq!(
        world
            .events
            .iter()
            .filter(|e| e.correlation_id.as_deref() == Some("op:2:0"))
            .count(),
        1,
        "the next tick's intent is"
    );

    // A world that does not cancel answers `Unsupported`: the intent stays queued, the error says so, and the
    // world resolves it at its next advance.
    let mut world = ExternalWorld::new("ext:world");
    world.queue_then_complete = true;
    world.supports_cancel = false;
    world.fail_submit_at = Some(2);
    let mut comp = Composition::new("sess:c", &slots(), &[&world]).unwrap();
    let mut agency = FailingAgency::new(None);
    let err = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap_err();
    assert_eq!(
        cancelled(&err),
        vec![("op:1:0".into(), "queued".into(), "UNSUPPORTED".into())]
    );
    assert_eq!(
        world.status("op:1:0").unwrap().status,
        Status::Queued,
        "the world keeps it"
    );
    assert!(agency.called("abort", "sess:c:tx:1"));
    comp.step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
        .unwrap();
    assert!(
        world
            .events
            .iter()
            .any(|e| e.correlation_id.as_deref() == Some("op:1:0")),
        "a world that does not cancel resolves it at its next advance"
    );

    // A world that completes an intent at submit: there is nothing to undo, and the error says `final`.
    let mut world = ExternalWorld::new("ext:world");
    world.fail_submit_at = Some(2);
    let mut comp = Composition::new("sess:c", &slots(), &[&world]).unwrap();
    let mut agency = FailingAgency::new(None);
    let err = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap_err();
    assert!(
        world.cancelled.is_empty(),
        "a completed intent is not asked to be cancelled"
    );
    assert_eq!(
        cancelled(&err),
        vec![("op:1:0".into(), "completed".into(), "final".into())]
    );

    // The same before the abort at an advance that fails: both intents were accepted and both are cancelled.
    let mut world = ExternalWorld::new("ext:world");
    world.queue_then_complete = true;
    world.fail_on_tick = Some(1);
    let mut comp = Composition::new("sess:c", &slots(), &[&world]).unwrap();
    let mut agency = FailingAgency::new(None);
    let err = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::PreconditionFailed);
    assert_eq!(
        cancelled(&err),
        vec![
            ("op:1:0".into(), "queued".into(), "cancelled".into()),
            ("op:1:1".into(), "queued".into(), "cancelled".into())
        ]
    );
    assert!(world.queued.is_empty());
    assert!(agency.called("abort", "sess:c:tx:1"));
}

#[test]
fn an_advance_stopped_by_the_budget_is_not_committed_as_the_target_tick() {
    // NEXUS 11: the clock owner authorizes the target tick, and no partially committed tick is a public frontier.
    // A world whose budget stops it short of the target answers with the frontier it reached (EDICT does, under its
    // work limit); the tick did not happen. The composition does not commit the agency's decisions as if it had:
    // the transaction is aborted, the intents the world queued are cancelled, and the error names the frontier's
    // tick. The next step to the target, with the budget to reach it, commits.
    fn slots() -> Slots {
        Slots {
            clock: "host:clock".into(),
            world: Some("ext:world".into()),
            agency: Some("agency:1".into()),
            ..Slots::default()
        }
    }
    let obs = Observer::unrestricted("coord");
    let mut world = ExternalWorld::new("ext:world");
    world.queue_then_complete = true;
    world.max_ticks_per_advance = Some(1);
    let mut comp = Composition::new("sess:s", &slots(), &[&world]).unwrap();
    let mut agency = FailingAgency::new(None);

    // Tick 1 is one tick away: reached, and committed.
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap();
    assert_eq!(rep.tick, 1);
    assert_eq!(
        recorded_decision(&comp, "sess:s:tx:1").as_deref(),
        Some("committed")
    );

    // Tick 3 is two ticks away: the world reaches 2 and stops. The tick did not commit.
    let err = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 3, 100)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::WorkLimitReached);
    assert_eq!(world.tick, 2, "the world is where its budget stopped it");
    let said = |key: &str| err.details.get(key).and_then(Value::as_int);
    assert_eq!(
        (said("target_tick"), said("frontier_tick")),
        (Some(3), Some(2)),
        "{err}"
    );
    // The intents the world queued for the tick that did not happen are cancelled, and the agency aborted.
    assert_eq!(
        world.cancelled,
        vec![
            ("op:2:0".to_string(), "tick aborted".to_string()),
            ("op:2:1".to_string(), "tick aborted".to_string())
        ]
    );
    assert!(
        world.queued.is_empty(),
        "nothing of the tick is left with the world"
    );
    assert!(
        agency.called("abort", "sess:s:tx:2"),
        "the agency is aborted"
    );
    assert!(!agency.called("commit", "sess:s:tx:2"), "and not committed");
    assert_eq!(
        recorded_decision(&comp, "sess:s:tx:2").as_deref(),
        Some("aborted")
    );
    assert!(!world.events.iter().any(|e| e
        .correlation_id
        .as_deref()
        .is_some_and(|c| c.starts_with("op:2:"))));

    // The next step reaches the target, with the budget for it: committed, under its own transaction.
    world.max_ticks_per_advance = Some(5);
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 3, 100)
        .unwrap();
    assert_eq!(rep.tick, 3);
    assert_eq!(rep.world_frontier.map(|f| f.tick), Some(3));
    assert_eq!(
        recorded_decision(&comp, "sess:s:tx:3").as_deref(),
        Some("committed")
    );
    assert!(agency.called("commit", "sess:s:tx:3"));
    assert_eq!(
        world
            .events
            .iter()
            .filter(|e| e
                .correlation_id
                .as_deref()
                .is_some_and(|c| c.starts_with("op:3:")))
            .count(),
        2,
        "the retry's intents are resolved"
    );
    assert!(
        !world.events.iter().any(|e| e
            .correlation_id
            .as_deref()
            .is_some_and(|c| c.starts_with("op:2:"))),
        "the aborted attempt's never are"
    );
}

#[test]
fn a_request_whose_submit_fails_is_not_left_outstanding_for_ever() {
    // NEXUS 12.3: a narrative request goes to the world as an intent at B6, and its outcome comes back to the
    // narrative as a task result. A world that refuses a request answers Ok(Rejected), and the result returns at a
    // B4. A submit that fails did not take it: the request is over, the narrative is told at once (as it is told a
    // refusal), and nothing is left outstanding for a status the world will never have. The tick goes on (the
    // world's tick committed at B3), the report says what came of the request, and the next tick runs.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let request = Value::map([
        ("request_id", "req:open".into()),
        ("target_adapter", "world".into()),
        ("action_type", "example:narrow".into()),
        ("parameters", Value::Map(BTreeMap::new().into())),
    ]);
    // The narrative's request at B6 is the tick's first submit: there is no agency.
    let mut world = ExternalWorld::new("ext:world");
    world.fail_submit_at = Some(1);
    let mut comp = Composition::new("sess:r", &slots, &[&world]).unwrap();
    let mut narrative = AskingNarrative {
        requests: vec![request],
        inputs: Vec::new(),
    };
    let outstanding = |comp: &Composition| {
        comp.checkpoint()
            .get("payload")
            .and_then(|p| p.get("outstanding_requests"))
            .and_then(Value::as_list)
            .map(|l| l.len())
            .unwrap_or(0)
    };

    let rep = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 1, 100)
        .unwrap();
    let routed = rep
        .routed_requests
        .iter()
        .find(|r| r.get("request_id").and_then(Value::as_str) == Some("req:open"))
        .expect("the report says what came of the request");
    assert_eq!(outstanding(&comp), 0, "the request is not left outstanding");
    assert_eq!(
        routed.get("outcome").and_then(Value::as_str),
        Some("PROVIDER_UNAVAILABLE")
    );
    assert_eq!(
        routed.get("status").and_then(Value::as_str),
        Some("failed"),
        "the request is over"
    );
    assert_eq!(
        recorded_decision(&comp, "sess:r:tx:1").as_deref(),
        Some("committed"),
        "the world's tick stands"
    );
    // The narrative is told, as a failed task result.
    assert_eq!(narrative.inputs.len(), 1, "told once, at B6");
    let (op, kind, payload) = &narrative.inputs[0];
    assert_eq!(
        (op.as_str(), kind.as_str()),
        (
            "sess:r:request:req:open:result",
            nexus::contract::INPUT_RECORD_TASK_RESULT
        )
    );
    assert_eq!(
        payload.get("request_id").and_then(Value::as_str),
        Some("req:open")
    );
    assert_eq!(
        payload.get("status").and_then(Value::as_str),
        Some("failed")
    );
    assert_eq!(
        payload
            .get("result")
            .and_then(|r| r.get("code"))
            .and_then(Value::as_str),
        Some("PROVIDER_UNAVAILABLE")
    );
    assert_eq!(
        payload
            .get("result")
            .and_then(|r| r.get("message"))
            .and_then(Value::as_str),
        Some("simulated failure at submit")
    );

    // The next tick runs. This narrative asks again each tick: the request is taken this time, is outstanding until
    // its result returns at the B4 after, and is told then as completed.
    let rep = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 2, 100)
        .unwrap();
    assert_eq!(rep.tick, 2);
    assert_eq!(
        outstanding(&comp),
        1,
        "the request the world took is outstanding until its result returns"
    );
    fn task_results(n: &AskingNarrative) -> Vec<&(String, String, Value)> {
        n.inputs
            .iter()
            .filter(|(_, ty, _)| ty == nexus::contract::INPUT_RECORD_TASK_RESULT)
            .collect()
    }
    assert_eq!(task_results(&narrative).len(), 1, "no new task result yet");
    comp.step_tick(&mut world, None, Some(&mut narrative), &obs, 3, 100)
        .unwrap();
    let results = task_results(&narrative);
    assert_eq!(
        results.len(),
        2,
        "told the result of the request it took: {results:?}"
    );
    assert_eq!(results[1].0, "sess:r:request:req:open:result");
    assert_eq!(
        results[1].2.get("status").and_then(Value::as_str),
        Some("completed")
    );
    assert_eq!(
        outstanding(&comp),
        1,
        "and tick 3's own ask is what is outstanding now"
    );
}

// ------------------------------------------------------------------------------------------- NEXUS 10, 20: a gap at B5

/// A narrative whose epoch reports a gap in the world's event stream on the epochs named: by the `history_gap`
/// flag on some and by `code: HISTORY_GAP` only on others (OMEN 22.2). An epoch without a gap asks the world for
/// one action, and every request ever made stays pending, as `MockNarrative`'s do.
#[derive(Clone, Debug, PartialEq, Eq)]
struct GapNarrative {
    flagged: BTreeSet<usize>,
    coded: BTreeSet<usize>,
    epochs: usize,
    /// The tick each epoch ran at.
    ran_at: Vec<Tick>,
    requests: Vec<Value>,
    inputs: Vec<(String, String)>,
}

impl NarrativeRunner for GapNarrative {
    fn run_epoch(
        &mut self,
        world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Value> {
        self.epochs += 1;
        self.ran_at
            .push(world.get_frontier(nexus::journal::WORLD)?.tick);
        let gap = self.flagged.contains(&self.epochs) || self.coded.contains(&self.epochs);
        if !gap {
            self.requests.push(Value::map([
                ("request_id", format!("req:{}", self.epochs).into()),
                ("target_adapter", "world".into()),
                ("action_type", "example:narrow".into()),
                ("parameters", Value::Map(BTreeMap::new().into())),
            ]));
        }
        Ok(Value::map([
            ("epoch", (self.epochs as i64).into()),
            ("history_gap", gap.into()),
            (
                "code",
                if self.coded.contains(&self.epochs) {
                    ErrorCode::HistoryGap.as_str().into()
                } else {
                    Value::Null
                },
            ),
        ]))
    }

    fn pending_requests(&self) -> Vec<Value> {
        self.requests.clone()
    }

    fn submit_narrative_input(
        &mut self,
        operation_id: &str,
        input_type: &str,
        _payload: Value,
    ) -> Result<Receipt> {
        self.inputs.push((operation_id.into(), input_type.into()));
        Ok(Receipt::new(operation_id, Status::Completed))
    }
}

#[test]
fn a_history_gap_suspends_the_narrative_scope_and_the_next_epoch_without_a_gap_resumes_it() {
    // OM-03.T2 (the composition half), I-15; NEXUS 10: "Suspend dependent processing on an unresolved gap. Recover by
    // replay or compatible snapshot and cursor." NEXUS 20: "Suspend dependent scopes when providers fail. Continue
    // independent scopes." A narrative epoch that reports a gap in the world's event stream suspends the narrative's
    // scope and nothing is routed for it at B6; the agency and the world complete their tick. The narrative is asked
    // again at each B5 (how it resynchronizes: its cursor stays where the gap is until the world supplies the missing
    // event), and the first epoch without a gap resumes it.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:g", &slots, &[&world]).unwrap();
    let mut agency = MockAgency::new();
    let mut narrative = GapNarrative {
        flagged: BTreeSet::from([2]),
        coded: BTreeSet::from([3]),
        epochs: 0,
        ran_at: Vec::new(),
        requests: Vec::new(),
        inputs: Vec::new(),
    };
    let suspended = |comp: &Composition| comp.coordinator.is_scope_suspended("narrative:1");
    // The requests B6 sent or answered for (entries with an outcome), not the results B4 delivered back.
    let routed = |rep: &TickReport| {
        rep.routed_requests
            .iter()
            .filter(|r| r.get("outcome").is_some())
            .filter_map(|r| {
                r.get("request_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect::<Vec<_>>()
    };
    let gap_of = |rep: &TickReport| {
        rep.narrative_epoch
            .as_ref()
            .and_then(|e| e.get("history_gap"))
            .and_then(Value::as_bool)
    };

    // Tick 1: no gap. The epoch's request goes to the world at B6, and the narrative is not suspended.
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            1,
            100,
        )
        .unwrap();
    assert_eq!(gap_of(&rep), Some(false));
    assert!(!suspended(&comp));
    assert_eq!(routed(&rep), vec!["req:1"]);

    // Tick 2: the epoch reports the gap by its flag. The narrative's scope is suspended, nothing is routed for it at
    // B6, and the other parts complete the tick: the world's tick commits, the agency's decisions commit with it,
    // and the barrier reaches B7.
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
        gap_of(&rep),
        Some(true),
        "the report carries the epoch's gap"
    );
    assert!(
        suspended(&comp),
        "a gap suspends the narrative's scope (I-15)"
    );
    assert!(
        routed(&rep).is_empty(),
        "B6 is skipped for a suspended narrative: {:?}",
        rep.routed_requests
    );
    assert_eq!(rep.tick, 2);
    assert_eq!(
        rep.world_frontier.map(|f| f.tick),
        Some(2),
        "the world's tick stands"
    );
    assert_eq!(
        agency.committed,
        vec!["seen_0_at_1".to_string(), "seen_0_at_2".to_string()],
        "the agency's decisions commit with the world's tick"
    );
    assert_eq!(agency.aborted, Vec::<String>::new());
    assert_eq!(
        recorded_decision(&comp, "sess:g:tx:2").as_deref(),
        Some("committed")
    );
    assert_eq!(
        comp.coordinator.barrier(),
        Barrier::B7PublishHost,
        "the tick completed for the other parts"
    );

    // Tick 3: the epoch names the gap only by its code. Still suspended, B6 skipped again; the epoch is still asked.
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            3,
            100,
        )
        .unwrap();
    assert_eq!(
        rep.narrative_epoch
            .as_ref()
            .and_then(|e| e.get("code"))
            .and_then(Value::as_str),
        Some("HISTORY_GAP")
    );
    assert!(
        suspended(&comp),
        "code HISTORY_GAP suspends as the flag does"
    );
    assert!(routed(&rep).is_empty(), "{:?}", rep.routed_requests);

    // The suspension is the coordinator's own record and comes back with a restore (NEXUS 18).
    let saved = comp.checkpoint();
    let mut restored =
        Composition::new("sess:g", &slots, &[&ExternalWorld::new("ext:world")]).unwrap();
    restored.restore(&saved).unwrap();
    assert!(
        restored.coordinator.is_scope_suspended("narrative:1"),
        "a restored composition resumes the narrative suspended"
    );

    // Tick 4: an epoch without a gap resumes the narrative, and B6 routes its requests again.
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            4,
            100,
        )
        .unwrap();
    assert_eq!(gap_of(&rep), Some(false));
    assert!(!suspended(&comp), "the next epoch without a gap resumes it");
    assert_eq!(
        routed(&rep),
        vec!["req:1".to_string(), "req:4".to_string()],
        "B6 runs again: the standing request and the new one"
    );
    assert_eq!(
        narrative.ran_at,
        vec![1, 2, 3, 4],
        "the epoch is asked at every tick, suspended or not"
    );
}

// ---------------------------------------------------------------------------------------- NEXUS 20: suspended scopes (I-23)

fn full_slots() -> Slots {
    Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    }
}

fn world_cursor(comp: &Composition) -> Cursor {
    comp.checkpoint()
        .get("payload")
        .and_then(|p| p.get("world_cursor"))
        .and_then(Value::as_int)
        .unwrap_or(0) as Cursor
}

fn outstanding(comp: &Composition) -> Vec<String> {
    comp.checkpoint()
        .get("payload")
        .and_then(|p| p.get("outstanding_requests"))
        .and_then(Value::as_list)
        .map(|l| {
            l.iter()
                .filter_map(|o| {
                    o.get("request_id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_suspended_scope_takes_no_part_in_a_tick_and_the_others_complete_it() {
    // NX-01.T3, I-23; NEXUS 20: "Suspend dependent scopes when providers fail. Continue independent scopes." A scope the
    // host suspends (a component that failed) is consulted at every barrier: the agency is asked nothing at B2, B3 or
    // B4, and the composition's cursor waits, so at its next run it is shown everything it missed, in order; the
    // narrative is told nothing at B4 and routes nothing at B6. The other parts complete their ticks: the world's tick
    // commits, the record says so, and the barrier reaches B7.
    let obs = Observer::unrestricted("coord");
    let slots = full_slots();

    // The agency's scope.
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:s", &slots, &[&world]).unwrap();
    let mut agency = MockAgency::new();
    let mut narrative = MockNarrative {
        epochs: 0,
        seen_open: false,
        requests: Vec::new(),
        inputs: Vec::new(),
    };
    comp.coordinator.suspend_scope("agency:1");
    let mut last: Option<TickReport> = None;
    for tick in 1..=2 {
        let rep = comp
            .step_tick(
                &mut world,
                Some(&mut agency),
                Some(&mut narrative),
                &obs,
                tick,
                100,
            )
            .unwrap();
        assert_eq!(rep.tick, tick);
        assert_eq!(
            rep.world_frontier.as_ref().map(|f| f.tick),
            Some(tick),
            "tick {tick}: the world's tick commits without the agency"
        );
        assert!(
            agency.provisional.is_empty()
                && agency.committed.is_empty()
                && agency.aborted.is_empty(),
            "tick {tick}: a suspended agency is asked nothing"
        );
        assert!(
            agency.observed_events.is_empty() && agency.outcomes.is_empty(),
            "tick {tick}: and shown nothing"
        );
        assert!(
            !world.submitted.iter().any(|a| a == "example:act"),
            "tick {tick}: none of its intents reaches the world"
        );
        assert_eq!(
            narrative.epochs, tick as usize,
            "tick {tick}: the narrative's epoch runs"
        );
        assert_eq!(
            recorded_decision(&comp, &format!("sess:s:tx:{tick}")).as_deref(),
            Some("committed"),
            "tick {tick}: the record says committed"
        );
        last = Some(rep);
    }
    assert_eq!(
        world_cursor(&comp),
        0,
        "the cursor waits: nothing was delivered to the agency"
    );
    let page = last.unwrap().world_events;
    assert_eq!(page.iter().map(|e| e.event_type.as_str()).collect::<Vec<_>>(), vec!["example:narrow"], "tick 2's page is what the agency has not been shown so far (tick 1's request, committed at B6 after its B4), and the cursor still waits");
    assert_eq!(
        comp.coordinator.barrier(),
        Barrier::B7PublishHost,
        "the ticks completed for the other parts"
    );

    // The agency resumes: its first run shows it all three events in order and its decisions commit again.
    comp.coordinator.resume_scope("agency:1");
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            3,
            100,
        )
        .unwrap();
    assert_eq!(
        agency.observed_events,
        vec![
            "example:narrow",
            "example:narrow",
            "example:narrow",
            "example:act"
        ],
        "everything it missed, in journal order, and this tick's own act"
    );
    assert_eq!(agency.committed, vec!["seen_0_at_3".to_string()]);
    assert_eq!(
        world_cursor(&comp),
        rep.world_events.len() as Cursor,
        "and the cursor is where it was shown up to"
    );

    // The narrative's scope, suspended by the host after tick 3 while its next epoch still reports a gap: at B4 the
    // results its routed requests are owed are held, not given; its epoch is still asked at B5 (how it resynchronizes);
    // while the gap stands B6 is skipped for it. The agency's tick is complete. When an epoch answers without a gap
    // the narrative is resumed, B6 routes for it again, and the held results reach it at the next B4.
    let mut narrative = GapNarrative {
        flagged: BTreeSet::from([4]),
        coded: BTreeSet::new(),
        epochs: 3,
        ran_at: Vec::new(),
        requests: narrative.requests,
        inputs: Vec::new(),
    };
    comp.coordinator.suspend_scope("narrative:1");
    let before = narrative.inputs.len();
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            4,
            100,
        )
        .unwrap();
    assert_eq!(
        narrative.inputs.len(),
        before,
        "a suspended narrative is told nothing at B4"
    );
    assert_eq!(
        outstanding(&comp),
        vec!["req:1", "req:2", "req:3"],
        "their results are held, not lost"
    );
    assert_eq!(narrative.ran_at, vec![4], "its epoch is still asked");
    assert!(
        comp.coordinator.is_scope_suspended("narrative:1"),
        "the gap stands: still suspended"
    );
    assert!(
        rep.routed_requests
            .iter()
            .all(|r| r.get("outcome").is_none()),
        "B6 is skipped: {:?}",
        rep.routed_requests
    );
    assert_eq!(rep.tick, 4);
    assert_eq!(agency.observed_events, world.events.iter().map(|e| e.event_type.clone()).collect::<Vec<_>>(), "the agency's tick is complete: it has been shown the whole journal in order, its own act of this tick included");
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            5,
            100,
        )
        .unwrap();
    assert!(
        !comp.coordinator.is_scope_suspended("narrative:1"),
        "an epoch without a gap resumes it"
    );
    assert!(
        rep.routed_requests
            .iter()
            .any(
                |r| r.get("request_id").and_then(Value::as_str) == Some("req:5")
                    && r.get("outcome").is_some()
            ),
        "and B6 routes for it again"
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
    let told: Vec<String> = narrative
        .inputs
        .iter()
        .filter(|(op, _)| op.ends_with(":result"))
        .map(|(op, _)| {
            op.split(":request:")
                .nth(1)
                .unwrap()
                .trim_end_matches(":result")
                .to_string()
        })
        .collect();
    assert!(
        told.contains(&"req:1".to_string())
            && told.contains(&"req:2".to_string())
            && told.contains(&"req:3".to_string()),
        "the held results reach it at the next B4: {told:?}"
    );
}

/// A narrative that could not read the world on the epochs named, and says so in its result (OMEN 22.2).
struct UnreadNarrative {
    unread: BTreeSet<usize>,
    epochs: usize,
}

impl NarrativeRunner for UnreadNarrative {
    fn run_epoch(&mut self, _: &dyn Provider, _: &Observer, _: usize) -> Result<Value> {
        self.epochs += 1;
        Ok(Value::map([(
            "code",
            if self.unread.contains(&self.epochs) {
                ErrorCode::ProviderUnavailable.as_str().into()
            } else {
                Value::Null
            },
        )]))
    }
    fn pending_requests(&self) -> Vec<Value> {
        Vec::new()
    }
    fn submit_narrative_input(&mut self, op: &str, _: &str, _: Value) -> Result<Receipt> {
        Ok(Receipt::new(op, Status::Completed))
    }
}

#[test]
fn a_narrative_that_could_not_read_the_world_completes_the_tick_and_is_still_owed_its_evaluation() {
    // NEXUS 20: "Suspend dependent scopes when providers fail. Continue independent scopes. Report ...
    // `PROVIDER_UNAVAILABLE`"; NX-02.T2. The narrative answers that the world could not be read: it has not failed, so the
    // tick completes and the report carries its code; it has evaluated nothing, so the wake stays owed and is spent at the
    // epoch that reads; and a narrative the host has suspended is not resumed by it.
    use nexus::{PartSchedule, ScheduledPart};
    let obs = Observer::unrestricted("coord");
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:un", &full_slots(), &[&world]).unwrap();
    comp.set_schedule(ScheduledPart::Narrative, PartSchedule::every(10).unwrap());
    let mut narrative = UnreadNarrative { unread: BTreeSet::from([1, 3]), epochs: 0 };
    let mut agency = MockAgency::new();
    let owed = |comp: &Composition| nexus::json::encode(&comp.checkpoint()).contains("host:look");

    comp.wake(ScheduledPart::Narrative, "host:look");
    let r = comp.step_tick(&mut world, Some(&mut agency), Some(&mut narrative), &obs, 1, 100).unwrap();
    assert_eq!(r.world_frontier.map(|f| f.tick), Some(1), "the world's tick commits");
    let code = r.narrative_epoch.as_ref().and_then(|e| e.get("code")).and_then(Value::as_str);
    assert_eq!(code, Some("PROVIDER_UNAVAILABLE"), "and the report says the narrative read nothing");
    assert!(owed(&comp), "the evaluation it was woken for is still owed");

    comp.step_tick(&mut world, Some(&mut agency), Some(&mut narrative), &obs, 2, 100).unwrap();
    assert_eq!(narrative.epochs, 2, "so it is asked again at the next tick, though its interval is ten");
    comp.step_tick(&mut world, Some(&mut agency), Some(&mut narrative), &obs, 3, 100).unwrap();
    assert_eq!(narrative.epochs, 2, "and the wake was spent by the epoch that read");

    comp.coordinator.suspend_scope("narrative:1");
    comp.wake(ScheduledPart::Narrative, "host:look");
    comp.step_tick(&mut world, Some(&mut agency), Some(&mut narrative), &obs, 4, 100).unwrap();
    assert_eq!(narrative.epochs, 3);
    assert!(comp.coordinator.is_scope_suspended("narrative:1"), "an epoch that read nothing resumes nothing");
    comp.step_tick(&mut world, Some(&mut agency), Some(&mut narrative), &obs, 5, 100).unwrap();
    assert!(!comp.coordinator.is_scope_suspended("narrative:1"), "the one that reads does");
}

#[test]
fn a_suspended_narrative_whose_epoch_still_fails_does_not_fail_the_tick() {
    // I-23: the failure of a suspended scope is contained. An epoch of a narrative that is not suspended fails the
    // step, as before (the world's tick stands and the record says so); once the host has suspended the scope, the
    // epoch is still asked at each B5 and its failure changes nothing: the scope stays suspended, B6 is skipped, and the
    // agency and the world complete their tick. When the epoch answers again, the narrative is resumed.
    let obs = Observer::unrestricted("coord");
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:cf", &full_slots(), &[&world]).unwrap();
    let mut agency = FailingAgency::new(None);
    let mut narrative = FailingNarrative {
        fail: Some(FailAt::Epoch),
        epochs: 0,
    };
    let err = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            1,
            100,
        )
        .unwrap_err();
    assert_eq!(
        err.code,
        ErrorCode::ProviderUnavailable,
        "not suspended: the failure is the step's"
    );
    assert_eq!(
        recorded_decision(&comp, "sess:cf:tx:1").as_deref(),
        Some("committed")
    );
    comp.coordinator.suspend_scope("narrative:1");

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
        rep.narrative_epoch, None,
        "the suspended narrative's failing epoch is contained"
    );
    assert!(comp.coordinator.is_scope_suspended("narrative:1"));
    assert!(rep.routed_requests.is_empty(), "B6 is skipped");
    assert_eq!(rep.tick, 2);
    assert_eq!(
        rep.world_frontier.map(|f| f.tick),
        Some(2),
        "the world's tick commits"
    );
    assert!(
        agency.called("commit", "sess:cf:tx:2"),
        "and the agency's decisions with it"
    );
    assert_eq!(
        recorded_decision(&comp, "sess:cf:tx:2").as_deref(),
        Some("committed")
    );
    assert_eq!(
        comp.coordinator.barrier(),
        Barrier::B7PublishHost,
        "the tick completed for the other parts"
    );

    // Repaired: the next epoch answers, the narrative is resumed and B6 routes its request.
    narrative.fail = None;
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            3,
            100,
        )
        .unwrap();
    assert_eq!(narrative.epochs, 1);
    assert!(!comp.coordinator.is_scope_suspended("narrative:1"));
    assert_eq!(
        routing(&rep, "req:1"),
        "completed".into(),
        "{:?}",
        rep.routed_requests
    );
}

// --------------------------------------------------------------------------------------------- NEXUS 20: the in-flight limit (I-20)

#[test]
fn the_in_flight_limit_refuses_a_submit_beyond_it_with_a_defined_outcome_and_nothing_is_lost() {
    // I-20; NEXUS 20: "Configure maximum ... in-flight operations ... Apply backpressure before hard limits. Preserve
    // mandatory receipts and committed outcomes." The coordinator's in-flight limit is applied to every submit. An
    // agency's intent beyond it is not sent to the world, and the agency is given its defined outcome at B3 as a world's
    // refusal is given: a receipt rejected with WORK_LIMIT_REACHED. The tick goes on, so the advance and the B4 that
    // follows free the operations that completed: the limit bounds, it never deadlocks. A narrative request beyond it is
    // held, not failed: the narrative keeps it and it is routed at the next permitted boundary (NEXUS 11).
    let obs = Observer::unrestricted("coord");
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };

    // The agency's intents: two a tick, a world that resolves a queued intent at the second advance after it was
    // queued, a limit of two.
    let mut world = ExternalWorld::new("ext:world");
    world.queue_then_complete = true;
    world.completes_after = 2;
    let mut comp = Composition::new("sess:bp", &slots, &[&world]).unwrap();
    comp.coordinator.limits.max_in_flight = 2;
    let mut agency = FailingAgency::new(None);
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap();
    assert_eq!(
        rep.submitted_receipts
            .iter()
            .map(|r| r.status)
            .collect::<Vec<_>>(),
        vec![Status::Queued, Status::Queued]
    );

    // Tick 2: tick 1's two intents are still in flight, so both of this tick's are refused before the world is asked.
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
        .unwrap();
    assert_eq!(
        world.submitted,
        vec!["example:act0".to_string(), "example:act1".to_string()],
        "nothing beyond the limit reaches the world"
    );
    let refused: Vec<&Receipt> = rep
        .submitted_receipts
        .iter()
        .filter(|r| r.status == Status::Rejected)
        .collect();
    assert_eq!(
        refused
            .iter()
            .map(|r| r.operation_id.as_str())
            .collect::<Vec<_>>(),
        vec!["op:2:0", "op:2:1"],
        "{:?}",
        rep.submitted_receipts
    );
    assert!(
        refused
            .iter()
            .all(|r| r.code == Some(ErrorCode::WorkLimitReached)),
        "the defined outcome names the limit"
    );
    assert_eq!(
        recorded_decision(&comp, "sess:bp:tx:2").as_deref(),
        Some("committed"),
        "the tick goes on: the world's advance resolves tick 1's intents"
    );
    assert!(
        !agency.called("abort", "sess:bp:tx:2"),
        "and the agency is not aborted"
    );
    assert_eq!(
        agency.outcomes,
        vec![
            ("op:1:0".into(), Status::Queued),
            ("op:1:1".into(), Status::Queued),
            ("op:2:0".into(), Status::Rejected),
            ("op:2:1".into(), Status::Rejected),
            ("op:1:0".into(), Status::Completed),
            ("op:1:1".into(), Status::Completed)
        ],
        "each refused intent's outcome reaches the agency once, as the world's receipts do"
    );
    // Tick 3: tick 1's intents were delivered at B4 and left the in-flight set; this tick's fit again.
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 3, 100)
        .unwrap();
    assert_eq!(
        rep.submitted_receipts
            .iter()
            .map(|r| r.status)
            .collect::<Vec<_>>(),
        vec![Status::Queued, Status::Queued],
        "the limit bounds, it does not deadlock"
    );
    assert_eq!(world.submitted.len(), 4);

    // A narrative request beyond the limit is held, not failed.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let mut world = ExternalWorld::new("ext:world");
    world.queue_then_complete = true;
    world.completes_after = 2;
    let mut comp = Composition::new("sess:bpn", &slots, &[&world]).unwrap();
    comp.coordinator.limits.max_in_flight = 1;
    let request = |id: &str| {
        Value::map([
            ("request_id", id.into()),
            ("target_adapter", "world".into()),
            ("action_type", "example:narrow".into()),
            ("parameters", Value::Map(BTreeMap::new().into())),
        ])
    };
    let mut narrative = AskingNarrative {
        requests: vec![request("req:a"), request("req:b")],
        inputs: Vec::new(),
    };
    let rep = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 1, 100)
        .unwrap();
    assert_eq!(routing(&rep, "req:a"), "queued".into());
    assert_eq!(
        routing(&rep, "req:b"),
        "deferred".into(),
        "{:?}",
        rep.routed_requests
    );
    let held = rep
        .routed_requests
        .iter()
        .find(|r| r.get("request_id").and_then(Value::as_str) == Some("req:b"))
        .unwrap();
    assert_eq!(
        held.get("reason").and_then(Value::as_str),
        Some("WORK_LIMIT_REACHED")
    );
    assert_eq!(
        world.submitted,
        vec!["example:narrow".to_string()],
        "the request beyond the limit is not sent"
    );
    assert!(
        narrative
            .inputs
            .iter()
            .all(|(_, ty, _)| ty != nexus::contract::INPUT_RECORD_TASK_RESULT),
        "and the narrative is not told it failed: the request stays with it: {:?}",
        narrative.inputs
    );
    // Still in flight at tick 2: held again; delivered at tick 3's B4 (two advances later), and then routed.
    narrative.requests = vec![request("req:b")];
    let rep = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 2, 100)
        .unwrap();
    assert_eq!(routing(&rep, "req:b"), "deferred".into());
    assert_eq!(world.submitted.len(), 1);
    let rep = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 3, 100)
        .unwrap();
    assert_eq!(
        routing(&rep, "req:b"),
        "queued".into(),
        "routed at the next permitted boundary: {:?}",
        rep.routed_requests
    );
    assert_eq!(world.submitted.len(), 2);
    assert_eq!(
        narrative
            .inputs
            .iter()
            .filter(|(_, ty, _)| ty == nexus::contract::INPUT_RECORD_TASK_RESULT)
            .count(),
        1,
        "told tick 1's request's result: {:?}",
        narrative.inputs
    );
}

#[test]
fn b4_a_failing_submit_narrative_input_keeps_outstanding_requests_and_a_failing_observe_keeps_the_cursor(
) {
    // NEXUS 10, 12.3, 20: at B4 the world cursor advances only after the agency receives the event page, and a
    // failing `submit_narrative_input` puts the undelivered and still-open narrative requests back so none is lost.
    let obs = Observer::unrestricted("coord");

    // 1. Failing observe_events does not advance the world cursor; on retry the events are delivered.
    let slots_ag = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:b4c", &slots_ag, &[&world]).unwrap();
    let mut agency = FailingAgency::new(Some(FailAt::Observe));
    let err = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ProviderUnavailable);
    let cursor = comp
        .checkpoint()
        .get("payload")
        .and_then(|p| p.get("world_cursor"))
        .and_then(Value::as_int);
    assert_eq!(
        cursor,
        Some(0),
        "world_cursor must not advance when observe_events fails"
    );
    agency.fail = None;
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
        .unwrap();
    assert_eq!(
        rep.world_events.len(),
        4,
        "both tick 1 and tick 2 events are delivered once observe_events succeeds"
    );
    let cursor = comp
        .checkpoint()
        .get("payload")
        .and_then(|p| p.get("world_cursor"))
        .and_then(Value::as_int);
    assert_eq!(cursor, Some(4), "world_cursor advances after delivery");

    // 2. Failing submit_narrative_input puts the failed and remaining outstanding requests back.
    struct FlakyNarrative {
        requests: Vec<Value>,
        inputs: Vec<(String, String)>,
        fail_input_on: Option<usize>,
        input_calls: usize,
    }
    impl NarrativeRunner for FlakyNarrative {
        fn run_epoch(
            &mut self,
            _world: &dyn Provider,
            _observer: &Observer,
            _budget: usize,
        ) -> Result<Value> {
            Ok(Value::map([("ok", true.into())]))
        }
        fn pending_requests(&self) -> Vec<Value> {
            self.requests.clone()
        }
        fn submit_narrative_input(
            &mut self,
            op_id: &str,
            input_type: &str,
            _payload: Value,
        ) -> Result<Receipt> {
            if input_type != nexus::contract::INPUT_RECORD_TASK_RESULT {
                return Ok(Receipt::new(op_id, Status::Completed));
            }
            self.input_calls += 1;
            if self.fail_input_on == Some(self.input_calls) {
                return Err(NexusError::new(
                    ErrorCode::ProviderUnavailable,
                    "simulated narrative input failure",
                ));
            }
            self.inputs.push((op_id.into(), input_type.into()));
            Ok(Receipt::new(op_id, Status::Completed))
        }
    }
    let slots_nar = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:b4n", &slots_nar, &[&world]).unwrap();
    let req_val = |id: &str| {
        Value::map([
            ("request_id", id.into()),
            ("target_adapter", "world".into()),
            ("action_type", "example:narrow".into()),
            ("parameters", Value::Map(BTreeMap::new().into())),
        ])
    };
    let mut narrative = FlakyNarrative {
        requests: vec![req_val("req:1"), req_val("req:2")],
        inputs: Vec::new(),
        fail_input_on: None,
        input_calls: 0,
    };
    comp.step_tick(&mut world, None, Some(&mut narrative), &obs, 1, 100)
        .unwrap();
    narrative.requests.clear();
    // Fail on the 2nd input at tick 2 B4: req:1 is delivered, req:2 fails and must stay outstanding.
    narrative.fail_input_on = Some(2);
    let err = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 2, 100)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ProviderUnavailable);
    assert_eq!(
        narrative.inputs.len(),
        1,
        "req:1 was delivered before req:2 failed"
    );
    let outstanding = comp
        .checkpoint()
        .get("payload")
        .and_then(|p| p.get("outstanding_requests"))
        .and_then(Value::as_list)
        .map(|l| l.len())
        .unwrap_or(0);
    assert_eq!(
        outstanding, 1,
        "req:2 must be put back into outstanding_requests when submit_narrative_input fails"
    );
    // Tick 3: req:2 is delivered now.
    narrative.fail_input_on = None;
    comp.step_tick(&mut world, None, Some(&mut narrative), &obs, 3, 100)
        .unwrap();
    assert_eq!(
        narrative.inputs.len(),
        2,
        "req:2 is delivered at the next B4"
    );
    assert_eq!(narrative.inputs[1].0, "sess:b4n:request:req:2:result");
    let outstanding = comp
        .checkpoint()
        .get("payload")
        .and_then(|p| p.get("outstanding_requests"))
        .and_then(Value::as_list)
        .map(|l| l.len())
        .unwrap_or(0);
    assert_eq!(outstanding, 0);
}

#[test]
fn an_aborted_tick_s_withdrawn_intents_are_told_to_the_agency_by_the_abort_alone() {
    // NEXUS 9, 11, 12.2, I-08: when a tick aborts at B3, the world is asked to withdraw the intents it had queued
    // (nexus::contract::WITHDRAW_REASON) and the agency is aborted: its decision state for the tick is restored, so the
    // intents are not its any more. Nothing of them is owed or delivered to it at the next B4, and nothing of them is
    // left in flight: the abort is their outcome (SYS-08, GEN-05).
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");

    // Case 1: submit fails on the 2nd intent; the 1st was queued and is withdrawn. Case 2: the advance fails after two
    // intents were queued; both are withdrawn.
    for (name, arm) in [
        (
            "submit",
            (|w: &mut ExternalWorld| w.fail_submit_at = Some(2)) as fn(&mut ExternalWorld),
        ),
        ("advance", |w: &mut ExternalWorld| w.fail_on_tick = Some(1)),
    ] {
        let mut world = ExternalWorld::new("ext:world");
        world.queue_then_complete = true;
        arm(&mut world);
        let mut comp = Composition::new("sess:cr", &slots, &[&world]).unwrap();
        let mut agency = FailingAgency::new(None);
        comp.step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
            .unwrap_err();
        assert!(agency.called("abort", "sess:cr:tx:1"), "{name}");
        assert!(
            world
                .cancelled
                .iter()
                .all(|(_, reason)| reason == nexus::contract::WITHDRAW_REASON)
                && !world.cancelled.is_empty(),
            "{name}: {:?}",
            world.cancelled
        );
        world.fail_on_tick = None;
        let rep = comp
            .step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
            .unwrap();
        assert!(
            !rep.final_receipts
                .iter()
                .any(|r| r.operation_id.starts_with("op:1:")),
            "{name}: {:?}",
            rep.final_receipts
        );
        assert!(
            !agency
                .outcomes
                .iter()
                .any(|(op, _)| op.starts_with("op:1:")),
            "{name}: {:?}",
            agency.outcomes
        );
        assert!(
            !in_flight(&comp).iter().any(|op| op.starts_with("op:1:")),
            "{name}"
        );
        assert!(
            !world.events.iter().any(|e| e
                .correlation_id
                .as_deref()
                .is_some_and(|c| c.starts_with("op:1:"))),
            "{name}: never committed"
        );
    }
}

#[test]
fn a_refused_narrative_request_routed_entry_carries_its_status() {
    // NEXUS 12.3, 14: a narrative request refused by the actor's decision authority (or because no decision handler is
    // present) is over; its routed entry carries `status: "failed"` alongside its `outcome`, just as a failed submit does.
    let obs = Observer::unrestricted("coord");
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:ref", &slots, &[&world]).unwrap();
    let request = Value::map([
        ("request_id", "req:refused".into()),
        ("target_adapter", "world".into()),
        ("graph_id", "graph:story".into()),
        ("actor_id", "actor:1".into()),
        ("action_type", "example:attend".into()),
        ("parameters", Value::Map(BTreeMap::new().into())),
    ]);
    let mut narrative = AskingNarrative {
        requests: vec![request],
        inputs: Vec::new(),
    };
    let rep = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 1, 100)
        .unwrap();
    let entry = rep
        .routed_requests
        .iter()
        .find(|r| r.get("request_id").and_then(Value::as_str) == Some("req:refused"))
        .expect("routed entry present");
    assert_eq!(
        entry.get("outcome").and_then(Value::as_str),
        Some("refused:NO_DECISION_HANDLER")
    );
    assert_eq!(
        entry.get("status").and_then(Value::as_str),
        Some("failed"),
        "a refused narrative request's routed entry must carry status: failed; got {entry:?}"
    );
}

#[test]
fn tx_counter_leaves_no_gap_for_a_refused_target_and_overshoot_is_detected() {
    // NEXUS 11: the clock owner authorizes each target logical tick; other services shall not advance it
    // independently. A target refused at B0 (in the past) leaves no gap in tx_counter, and a world that overshoots
    // the authorized target tick is detected with a defined error, cancelling queued intents and aborting the agency.
    let obs = Observer::unrestricted("coord");
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };

    // 1. Refused target leaves no gap in tx_counter.
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:tx", &slots, &[&world]).unwrap();
    comp.step_tick(&mut world, None, None, &obs, 2, 100)
        .unwrap();
    let tx_after_1 = comp
        .checkpoint()
        .get("payload")
        .and_then(|p| p.get("tx_counter"))
        .and_then(Value::as_int);
    assert_eq!(tx_after_1, Some(1));
    // Target 1 is in the past: refused at B0.
    let err = comp
        .step_tick(&mut world, None, None, &obs, 1, 100)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::PreconditionFailed);
    let tx_after_refusal = comp
        .checkpoint()
        .get("payload")
        .and_then(|p| p.get("tx_counter"))
        .and_then(Value::as_int);
    assert_eq!(
        tx_after_refusal,
        Some(1),
        "a refused target at B0 must not advance tx_counter"
    );
    // Next valid tick gets tx:2, with no gap.
    comp.step_tick(&mut world, None, None, &obs, 3, 100)
        .unwrap();
    assert_eq!(
        recorded_decision(&comp, "sess:tx:tx:2").as_deref(),
        Some("committed")
    );

    // 2. World overshoot is detected as a defined error, cancelling queued intents and aborting the agency.
    let mut world = ExternalWorld::new("ext:world");
    world.queue_then_complete = true;
    world.overshoot_by = 2;
    let mut comp = Composition::new("sess:ov", &slots, &[&world]).unwrap();
    let mut agency = FailingAgency::new(None);
    let err = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap_err();
    assert_eq!(
        err.code,
        ErrorCode::InvalidTransition,
        "overshoot must return a defined InvalidTransition error; got {err}"
    );
    assert_eq!(
        err.details.get("target_tick").and_then(Value::as_int),
        Some(1)
    );
    assert_eq!(
        err.details.get("frontier_tick").and_then(Value::as_int),
        Some(3)
    );
    assert!(
        agency.called("abort", "sess:ov:tx:1"),
        "agency must be aborted on overshoot"
    );
    assert!(!agency.called("commit", "sess:ov:tx:1"));
    assert_eq!(
        recorded_decision(&comp, "sess:ov:tx:1").as_deref(),
        Some("aborted")
    );
    assert_eq!(
        world.cancelled.len(),
        2,
        "queued intents must be cancelled on overshoot"
    );
}

/// The operations the coordinator's record holds in flight (NEXUS 18, 20).
fn in_flight(comp: &Composition) -> Vec<String> {
    comp.checkpoint()
        .get("payload")
        .and_then(|p| p.get("coordinator"))
        .and_then(|c| c.get("in_flight"))
        .and_then(Value::as_list)
        .map(|l| {
            l.iter()
                .filter_map(|o| o.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn an_intent_the_world_keeps_after_a_refused_cancel_is_owed_its_final_receipt() {
    // NEXUS 20: "Preserve mandatory receipts and committed outcomes." NEXUS 12.2: "Translate actual committed outcomes
    // into A-Life outcomes." A tick aborts at B3 and the world does not cancel (`UNSUPPORTED`): it keeps the intent it
    // queued and commits it at its next advance. That committed outcome is owed to the agency like any other: it is
    // delivered at the B4 that follows the commit, once, and the operation then leaves the in-flight set (I-20: an
    // operation that never leaves it would close the limit for good).
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let mut world = ExternalWorld::new("ext:world");
    world.queue_then_complete = true;
    world.supports_cancel = false;
    world.fail_submit_at = Some(2);
    let mut comp = Composition::new("sess:kept", &slots, &[&world]).unwrap();
    let mut agency = FailingAgency::new(None);
    comp.step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap_err();
    assert_eq!(
        world.status("op:1:0").unwrap().status,
        Status::Queued,
        "the world kept the intent"
    );
    assert_eq!(
        in_flight(&comp),
        vec!["op:1:0".to_string()],
        "and it is in flight"
    );

    // Tick 2: the world's advance commits the kept intent; its final receipt reaches the agency at this B4.
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
        .unwrap();
    assert_eq!(world.status("op:1:0").unwrap().status, Status::Completed);
    assert!(
        rep.final_receipts
            .iter()
            .any(|r| r.operation_id == "op:1:0" && r.status == Status::Completed),
        "the committed outcome is delivered: {:?}",
        rep.final_receipts
    );
    assert_eq!(
        agency
            .outcomes
            .iter()
            .filter(|(op, st)| op == "op:1:0" && *st == Status::Completed)
            .count(),
        1,
        "once: {:?}",
        agency.outcomes
    );
    assert!(
        !in_flight(&comp).contains(&"op:1:0".to_string()),
        "and the operation left the in-flight set: {:?}",
        in_flight(&comp)
    );
    // Tick 3: nothing of it is delivered again.
    comp.step_tick(&mut world, Some(&mut agency), None, &obs, 3, 100)
        .unwrap();
    assert_eq!(
        agency
            .outcomes
            .iter()
            .filter(|(op, _)| op == "op:1:0")
            .count(),
        1,
        "{:?}",
        agency.outcomes
    );
}

// ------------------------------------------------------------------------------------- NEXUS 10, 20: a gap in the world's journal at B4 (I-15)

/// An agency that keeps what it was shown and can rebuild it from the world at a frontier.
struct ResyncAgency {
    shown: Vec<u64>,
    /// The frontier of each resynchronization asked of it.
    resyncs: Vec<Frontier>,
    /// Whether it can resynchronize: one that cannot answers `Unsupported`.
    can_resync: bool,
    collected: Vec<Tick>,
}

impl ResyncAgency {
    fn new() -> Self {
        ResyncAgency {
            shown: Vec::new(),
            resyncs: Vec::new(),
            can_resync: true,
            collected: Vec::new(),
        }
    }
}

impl DecisionCollector for ResyncAgency {
    fn collect_decisions(
        &mut self,
        _tx_id: &str,
        tick: Tick,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        self.collected.push(tick);
        Ok(Vec::new())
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
    fn apply_outcome(&mut self, _receipt: &Receipt) -> Result<()> {
        Ok(())
    }
    fn resynchronize(
        &mut self,
        world: &dyn Provider,
        _observer: &Observer,
        frontier: &Frontier,
    ) -> Result<()> {
        if !self.can_resync {
            return Err(NexusError::new(
                ErrorCode::Unsupported,
                "this agency keeps no snapshot path",
            ));
        }
        assert_eq!(
            &world.get_frontier(nexus::journal::WORLD)?,
            frontier,
            "the frontier handed over is the world's committed one"
        );
        self.resyncs.push(frontier.clone());
        Ok(())
    }
}

/// A host command committed by the world outside any tick.
fn host_event(world: &mut ExternalWorld, n: usize) {
    let intent = Intent {
        operation_id: format!("host:{n}"),
        issuer_id: "host:1".into(),
        actor_ref: None,
        action_type: "example:host".into(),
        schema_version: 1,
        effective_tick: None,
        expected_revisions: Default::default(),
        execution_epoch: None,
        parameters: Value::map([]),
    };
    world.commit(&intent);
}

fn gap_of(rep: &TickReport) -> (Option<&str>, Option<bool>) {
    let g = rep.history_gap.as_ref();
    (
        g.and_then(|g| g.get("code")).and_then(Value::as_str),
        g.and_then(|g| g.get("resynchronized"))
            .and_then(Value::as_bool),
    )
}

#[test]
fn a_history_gap_from_the_world_at_b4_resynchronizes_the_agency_and_no_tick_fails_for_it() {
    // I-15 ("Consumer suspends and resynchronizes"); NEXUS 10: "Suspend dependent processing on an unresolved gap.
    // Recover by replay or compatible snapshot and cursor." NEXUS 8: "Return STALE_CURSOR when the required frontier
    // is unavailable." The world answers the composition's read at B4 with HISTORY_GAP (it no longer keeps the events
    // after the composition's cursor) or with STALE_CURSOR (the cursor is beyond its head: it was put back). The tick
    // does not fail, at this tick or any later one: the world's tick stands, the agency is asked to rebuild what it
    // projects from the world at its committed frontier, the cursor moves to that frontier, and the report says so.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:gap", &slots, &[&world]).unwrap();
    let mut agency = ResyncAgency::new();
    host_event(&mut world, 1);
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap();
    assert_eq!(
        (
            agency.shown.clone(),
            world_cursor(&comp),
            rep.history_gap.clone()
        ),
        (vec![1], 1, None),
        "no gap: the page is delivered"
    );

    // The world commits three more events and keeps its journal only from cursor 3 on: events 2 and 3 are gone.
    for n in 2..=4 {
        host_event(&mut world, n);
    }
    world.retained_from = 3;
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
        .unwrap();
    assert_eq!(rep.tick, 2, "the tick does not fail");
    assert_eq!(
        recorded_decision(&comp, "sess:gap:tx:2").as_deref(),
        Some("committed"),
        "the world's tick stands"
    );
    assert_eq!(
        gap_of(&rep),
        (Some("HISTORY_GAP"), Some(true)),
        "{:?}",
        rep.history_gap
    );
    let g = rep.history_gap.as_ref().unwrap();
    assert_eq!(
        (
            g.get("cursor").and_then(Value::as_int),
            g.get("frontier_cursor").and_then(Value::as_int)
        ),
        (Some(1), Some(4)),
        "from where to where: {g:?}"
    );
    assert_eq!(
        agency
            .resyncs
            .iter()
            .map(|f| (f.cursor, f.tick))
            .collect::<Vec<_>>(),
        vec![(4, 2)],
        "asked once, at the world's committed frontier"
    );
    assert_eq!(
        agency.shown,
        vec![1],
        "nothing of the broken range is delivered as if it were whole"
    );
    assert!(rep.world_events.is_empty());
    assert_eq!(
        world_cursor(&comp),
        4,
        "the cursor is the frontier's: a compatible snapshot and cursor"
    );
    assert!(
        !comp.coordinator.is_scope_suspended("agency:1"),
        "resolved in the tick: nothing stays suspended"
    );

    // The next ticks run from the new cursor: each event once, none again.
    host_event(&mut world, 5);
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 3, 100)
        .unwrap();
    assert_eq!(
        (
            agency.shown.clone(),
            rep.history_gap.clone(),
            agency.resyncs.len()
        ),
        (vec![1, 5], None, 1)
    );
    assert_eq!(agency.collected, vec![1, 2, 3]);

    // STALE_CURSOR: the world is put back to an earlier journal (its head is before the composition's cursor).
    world.events.truncate(2);
    world.retained_from = 0;
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 4, 100)
        .unwrap();
    assert_eq!(
        gap_of(&rep),
        (Some("STALE_CURSOR"), Some(true)),
        "{:?}",
        rep.history_gap
    );
    assert_eq!((agency.resyncs.len(), world_cursor(&comp)), (2, 2));
    host_event(&mut world, 6);
    comp.step_tick(&mut world, Some(&mut agency), None, &obs, 5, 100)
        .unwrap();
    assert_eq!(
        agency.shown,
        vec![1, 5, 3],
        "and delivery goes on from the world's journal as it now stands"
    );

    // With no agency there is no dependent consumer: the cursor moves to the frontier and the tick completes.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        ..Slots::default()
    };
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:gap0", &slots, &[&world]).unwrap();
    for n in 1..=3 {
        host_event(&mut world, n);
    }
    world.retained_from = 2;
    let rep = comp
        .step_tick(&mut world, None, None, &obs, 1, 100)
        .unwrap();
    assert_eq!(
        (gap_of(&rep), world_cursor(&comp)),
        ((Some("HISTORY_GAP"), Some(true)), 3)
    );
    assert_eq!(
        comp.step_tick(&mut world, None, None, &obs, 2, 100)
            .unwrap()
            .history_gap,
        None
    );
}

#[test]
fn an_agency_that_cannot_resynchronize_is_suspended_on_the_gap_and_the_others_complete_their_ticks()
{
    // NEXUS 10: "Suspend dependent processing on an unresolved gap." NEXUS 20: "Suspend dependent scopes when providers
    // fail. Continue independent scopes." The agency cannot rebuild from a snapshot: the gap is unresolved, its scope
    // is suspended, its cursor stays at the gap, and the world and the narrative complete this tick and the next. When
    // the host has repaired it and resumes the scope, its next B4 resynchronizes it and delivery goes on.
    let obs = Observer::unrestricted("coord");
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:gapu", &full_slots(), &[&world]).unwrap();
    let mut agency = ResyncAgency::new();
    agency.can_resync = false;
    let mut narrative = MockNarrative {
        epochs: 0,
        seen_open: false,
        requests: Vec::new(),
        inputs: Vec::new(),
    };
    for n in 1..=3 {
        host_event(&mut world, n);
    }
    world.retained_from = 2;

    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            1,
            100,
        )
        .unwrap();
    assert_eq!(
        gap_of(&rep),
        (Some("HISTORY_GAP"), Some(false)),
        "{:?}",
        rep.history_gap
    );
    assert_eq!(
        rep.history_gap
            .as_ref()
            .and_then(|g| g.get("error"))
            .and_then(Value::as_str),
        Some("UNSUPPORTED"),
        "why it was not resolved"
    );
    assert!(
        comp.coordinator.is_scope_suspended("agency:1"),
        "the dependent scope is suspended"
    );
    assert_eq!(world_cursor(&comp), 0, "its cursor stays at the gap");
    assert_eq!(
        (
            rep.tick,
            rep.world_frontier.as_ref().map(|f| f.tick),
            narrative.epochs
        ),
        (1, Some(1), 1),
        "the world and the narrative complete the tick"
    );
    assert_eq!(comp.coordinator.barrier(), Barrier::B7PublishHost);

    // While suspended it is asked nothing, and no tick fails.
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
        (agency.collected.clone(), narrative.epochs, rep.tick),
        (vec![1], 2, 2)
    );
    assert!(agency.shown.is_empty());

    // Repaired and resumed: resynchronized at its next B4, then shown what follows.
    agency.can_resync = true;
    comp.coordinator.resume_scope("agency:1");
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            3,
            100,
        )
        .unwrap();
    assert_eq!(gap_of(&rep), (Some("HISTORY_GAP"), Some(true)));
    assert_eq!(agency.resyncs.len(), 1);
    // The frontier it rebuilt from is the world's at B4 (the narrative's requests of this tick are committed after it).
    let before = rep
        .history_gap
        .as_ref()
        .and_then(|g| g.get("frontier_cursor"))
        .and_then(Value::as_int)
        .unwrap() as u64;
    assert_eq!(
        (agency.resyncs[0].cursor, world_cursor(&comp)),
        (before, before)
    );
    assert!(before > 3 && before <= world.events.len() as u64);
    assert!(!comp.coordinator.is_scope_suspended("agency:1"));
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            4,
            100,
        )
        .unwrap();
    assert_eq!(rep.history_gap, None);
    assert!(
        !agency.shown.is_empty() && agency.shown.iter().all(|s| *s > before),
        "only what followed the resynchronization: {:?}",
        agency.shown
    );
}

#[test]
fn b4_checks_that_a_page_continues_from_the_cursor() {
    // NEXUS 10: "Detect gaps using the provider cursor contract; a filtered stream shall expose a next cursor even when
    // intervening events are not visible." A page continues from the cursor it was read from: its `next_cursor` is not
    // before that cursor, and its events are in sequence order, each after the cursor and none beyond `next_cursor`.
    // A page that does not is a gap: it is not delivered, and the agency is resynchronized at the world's frontier.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    for fault in [
        PageFault::CursorWentBack,
        PageFault::EventRepeated,
        PageFault::EventBeyondCursor,
        PageFault::OutOfOrder,
    ] {
        let mut world = ExternalWorld::new("ext:world");
        let mut comp = Composition::new("sess:page", &slots, &[&world]).unwrap();
        let mut agency = ResyncAgency::new();
        host_event(&mut world, 1);
        host_event(&mut world, 2);
        comp.step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
            .unwrap();
        assert_eq!(
            agency.shown,
            vec![1, 2],
            "{fault:?}: a page that continues is delivered"
        );
        host_event(&mut world, 3);
        host_event(&mut world, 4);
        world.page_fault.set(Some(fault));
        let rep = comp
            .step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
            .unwrap();
        assert_eq!(
            gap_of(&rep),
            (Some("HISTORY_GAP"), Some(true)),
            "{fault:?}: {:?}",
            rep.history_gap
        );
        assert_eq!(
            agency.shown,
            vec![1, 2],
            "{fault:?}: the page is not delivered"
        );
        assert_eq!(
            agency.resyncs.iter().map(|f| f.cursor).collect::<Vec<_>>(),
            vec![4],
            "{fault:?}"
        );
        assert_eq!(world_cursor(&comp), 4, "{fault:?}");
        // The page after it continues, and is delivered.
        host_event(&mut world, 5);
        let rep = comp
            .step_tick(&mut world, Some(&mut agency), None, &obs, 3, 100)
            .unwrap();
        assert_eq!(
            (agency.shown.clone(), rep.history_gap.clone()),
            (vec![1, 2, 5], None),
            "{fault:?}"
        );
    }
    // An invisible event is no gap (I-16): the cursor passes it and nothing is reported.
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:page", &slots, &[&world]).unwrap();
    let mut agency = ResyncAgency::new();
    host_event(&mut world, 1);
    host_event(&mut world, 2);
    world.events[0].visibility = "secret".into();
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            None,
            &Observer::scoped("coord", &[]),
            1,
            100,
        )
        .unwrap();
    assert_eq!(
        (
            agency.shown.clone(),
            world_cursor(&comp),
            rep.history_gap.clone()
        ),
        (vec![2], 2, None)
    );
}

#[test]
fn a_pending_request_that_breaks_the_pinned_shape_has_a_defined_outcome_and_the_others_are_routed()
{
    // NEXUS 12.3, 14: the composition reads each request for the world by the contract's shape
    // (`nexus::contract::PendingRequest`). One that breaks it is not sent and does not fail the tick: its routed entry
    // says `status: failed` with `INVALID_SCHEMA` and what was wrong, the narrative is told when the request can be
    // named, and the requests beside it are routed as usual.
    let obs = Observer::unrestricted("coord");
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:shape", &slots, &[&world]).unwrap();
    let good = |id: &str| {
        Value::map([
            ("request_id", id.into()),
            ("target_adapter", "world".into()),
            ("action_type", "example:narrow".into()),
            ("parameters", Value::Map(BTreeMap::new().into())),
        ])
    };
    let requests = vec![
        good("req:a"),
        // The actor is not a name.
        Value::map([
            ("request_id", "req:bad".into()),
            ("target_adapter", "world".into()),
            ("action_type", "example:narrow".into()),
            ("actor_id", 17.into()),
        ]),
        // It cannot be named: no request id.
        Value::map([
            ("target_adapter", "world".into()),
            ("action_type", "example:narrow".into()),
        ]),
        // No target: nobody could route it.
        Value::map([
            ("request_id", "req:nowhere".into()),
            ("action_type", "example:narrow".into()),
        ]),
        // A request for the host is the host's: the composition leaves it alone.
        Value::map([
            ("request_id", "req:host".into()),
            ("target_adapter", "host".into()),
            ("action_type", "example:show".into()),
        ]),
        good("req:b"),
    ];
    let mut narrative = AskingNarrative {
        requests,
        inputs: Vec::new(),
    };
    let rep = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 1, 100)
        .unwrap();
    assert_eq!(rep.tick, 1, "the tick does not fail");
    assert_eq!(
        world.submitted,
        vec!["example:narrow".to_string(), "example:narrow".to_string()],
        "only the two well-formed requests reach the world"
    );
    assert_eq!(
        (routing(&rep, "req:a"), routing(&rep, "req:b")),
        ("completed".into(), "completed".into())
    );
    let entry = |id: &str| {
        rep.routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(id))
            .unwrap_or_else(|| panic!("an entry for {id}: {:?}", rep.routed_requests))
    };
    for (id, field) in [
        ("req:bad", "actor_id"),
        ("", "request_id"),
        ("req:nowhere", "target_adapter"),
    ] {
        let e = entry(id);
        assert_eq!(
            (
                e.get("outcome").and_then(Value::as_str),
                e.get("status").and_then(Value::as_str)
            ),
            (Some("INVALID_SCHEMA"), Some("failed")),
            "{id:?}: {e:?}"
        );
        assert!(
            e.get("message")
                .and_then(Value::as_str)
                .is_some_and(|m| m.contains(field)),
            "{id:?} names {field}: {e:?}"
        );
    }
    assert_eq!(
        entry("").get("index").and_then(Value::as_int),
        Some(2),
        "one that cannot be named is found by its place in the list"
    );
    assert!(
        !rep.routed_requests
            .iter()
            .any(|r| r.get("request_id").and_then(Value::as_str) == Some("req:host")),
        "the host's request is not the composition's to route"
    );
    // The narrative is told of each it can be told of, as a failed task result.
    let told: Vec<(&str, Option<&str>, Option<&str>)> = narrative
        .inputs
        .iter()
        .filter(|(_, ty, _)| ty == nexus::contract::INPUT_RECORD_TASK_RESULT)
        .map(|(op, _, payload)| {
            (
                op.as_str(),
                payload.get("status").and_then(Value::as_str),
                payload
                    .get("result")
                    .and_then(|r| r.get("code"))
                    .and_then(Value::as_str),
            )
        })
        .collect();
    assert_eq!(
        told,
        vec![
            (
                "sess:shape:request:req:bad:result",
                Some("failed"),
                Some("INVALID_SCHEMA")
            ),
            (
                "sess:shape:request:req:nowhere:result",
                Some("failed"),
                Some("INVALID_SCHEMA")
            )
        ]
    );
    assert_eq!(
        outstanding(&comp),
        vec!["req:a", "req:b"],
        "nothing malformed is left outstanding"
    );
}

#[test]
fn a_narrative_request_for_an_action_the_world_does_not_register_is_refused_before_anyone_is_asked()
{
    // NEXUS 12.3: "Map graph requests to world operations through registered action schemas." NEXUS 14: "Opportunity
    // requests shall use world action schemas ... Apply world constraints before accepting a request." The world's
    // descriptor declares the schemas it registers (NEXUS 6). A request for an action that is not one of them is not
    // put to the actor it names and is not sent: its outcome is defined (UNKNOWN_REFERENCE, failed) and the narrative
    // is told. A world that declares no schemas is not checked (rule 1: as before).
    let obs = Observer::unrestricted("coord");
    let request = |id: &str, action: &str, actor: Option<&str>| {
        let mut m = BTreeMap::from([
            ("request_id".into(), Value::from(id)),
            ("target_adapter".into(), "world".into()),
            ("graph_id".into(), "graph:1".into()),
            ("action_type".into(), action.into()),
        ]);
        if let Some(a) = actor {
            m.insert("actor_id".into(), a.into());
        }
        Value::Map(m.into())
    };
    let requests = vec![
        request("req:known", "example:narrow", None),
        request("req:unknown", "example:unheard_of", None),
        request("req:actor", "example:unheard_of", Some("actor:1")),
    ];
    let mut world = ExternalWorld::new("ext:world");
    world.schemas = vec!["example:narrow".into(), "example:act".into()];
    let mut comp = Composition::new("sess:sch", &full_slots(), &[&world]).unwrap();
    let mut agency = AnsweringAgency {
        answers: BTreeMap::from([("req:actor".to_string(), InterventionDecision::Accept)]),
        asked: Vec::new(),
    };
    let mut narrative = AskingNarrative {
        requests: requests.clone(),
        inputs: Vec::new(),
    };
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            1,
            100,
        )
        .unwrap();
    assert_eq!(
        world.submitted,
        vec!["example:narrow".to_string()],
        "only the registered action reaches the world"
    );
    assert!(
        agency.asked.is_empty(),
        "the actor is not asked about an action the world cannot take: {:?}",
        agency.asked
    );
    assert_eq!(routing(&rep, "req:known"), "completed".into());
    for id in ["req:unknown", "req:actor"] {
        let e = rep
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(id))
            .unwrap();
        assert_eq!(
            (
                e.get("outcome").and_then(Value::as_str),
                e.get("status").and_then(Value::as_str)
            ),
            (Some("UNKNOWN_REFERENCE"), Some("failed")),
            "{e:?}"
        );
    }
    let told: Vec<(&str, Option<&str>)> = narrative
        .inputs
        .iter()
        .filter(|(_, ty, _)| ty == nexus::contract::INPUT_RECORD_TASK_RESULT)
        .map(|(op, _, p)| {
            (
                op.as_str(),
                p.get("result")
                    .and_then(|r| r.get("code"))
                    .and_then(Value::as_str),
            )
        })
        .collect();
    assert_eq!(
        told,
        vec![
            (
                "sess:sch:request:req:unknown:result",
                Some("UNKNOWN_REFERENCE")
            ),
            (
                "sess:sch:request:req:actor:result",
                Some("UNKNOWN_REFERENCE")
            )
        ]
    );
    assert_eq!(outstanding(&comp), vec!["req:known"]);

    // A world that declares no schemas: every request is sent, as before.
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:sch", &full_slots(), &[&world]).unwrap();
    let mut agency = AnsweringAgency {
        answers: BTreeMap::from([("req:actor".to_string(), InterventionDecision::Accept)]),
        asked: Vec::new(),
    };
    let mut narrative = AskingNarrative {
        requests,
        inputs: Vec::new(),
    };
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        1,
        100,
    )
    .unwrap();
    assert_eq!(
        world.submitted,
        vec![
            "example:narrow".to_string(),
            "example:unheard_of".to_string(),
            "example:unheard_of".to_string()
        ]
    );
    assert_eq!(agency.asked, vec!["req:actor".to_string()]);
}

// ------------------------------------------------------------------------- NEXUS 10: the coordinator's and the presentation journal

fn journal_page(comp: &Composition, scope: &str, after: Cursor) -> Vec<nexus::Shared<Event>> {
    Provider::read_events(
        comp,
        scope,
        after,
        None,
        &nexus::EventFilter::any(),
        &Observer::unrestricted("inspector"),
        10_000,
    )
    .unwrap()
    .events
}

#[test]
fn the_coordinator_keeps_a_journal_of_its_own_records_read_through_the_contract() {
    // NEXUS 10: "Maintain independent world, decision, narrative, presentation, and coordinator journals." "Each event
    // shall identify its source journal, sequence, event ID, effective tick, schema, visibility, correlation ID, and
    // causal references. Assign sequences at commitment." NEXUS 7 gives the coordinator "routing receipts and
    // barriers"; NEXUS 18 its transaction decisions; NEXUS 20: administrative interventions produce audit records.
    // The composition keeps the coordinator's journal: one event for each transaction decision, each final receipt
    // and request result it delivered, each request it routed, each scope suspended or resumed (by itself or by the
    // host), each wake that took effect, each gap and each hand-over. It is read as any journal is
    // (`read_events(journal::COORDINATOR, ..)`), on a privileged channel (the `inspection` policy), and comes back
    // with a restore.
    use nexus::coordinator::event as ev;
    let obs = Observer::unrestricted("coord");
    let mut world = ExternalWorld::new("ext:world");
    world.queue_then_complete = true;
    let mut comp = Composition::new("sess:j", &full_slots(), &[&world]).unwrap();
    let mut agency = FailingAgency::new(None);
    let request = Value::map([
        ("request_id", "req:1".into()),
        ("target_adapter", "world".into()),
        ("action_type", "example:narrow".into()),
    ]);
    let mut narrative = AskingNarrative {
        requests: vec![request],
        inputs: Vec::new(),
    };
    assert!(journal_page(&comp, nexus::journal::COORDINATOR, 0).is_empty());

    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        1,
        100,
    )
    .unwrap();
    narrative.requests.clear();
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        2,
        100,
    )
    .unwrap();
    world.fail_on_tick = Some(3);
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        3,
        100,
    )
    .unwrap_err();
    world.fail_on_tick = None;
    comp.coordinator.suspend_scope("agency:1");
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        3,
        100,
    )
    .unwrap();
    comp.coordinator.resume_scope("agency:1");
    comp.wake(nexus::ScheduledPart::Agency, "catch up");
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        4,
        100,
    )
    .unwrap();
    let mut executor = HandoffAgency {
        leases: LeaseManager::new(),
        checkpoints: Vec::new(),
        supports: 1,
    };
    executor
        .leases
        .grant("actor:1", "executor:default")
        .unwrap();
    comp.hand_off(
        &mut executor,
        handoff("host:claim:1", "executor:default", "host:view", 1, 2, 1),
    )
    .unwrap();
    world.retained_from = world.events.len() as Cursor + 1;
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        5,
        100,
    )
    .unwrap();

    let journal = journal_page(&comp, nexus::journal::COORDINATOR, 0);
    let types: Vec<&str> = journal.iter().map(|e| e.event_type.as_str()).collect();
    assert_eq!(
        types,
        vec![
            // Tick 1: committed; the two intents the world resolved in its tick; the request routed at B6.
            ev::TICK_COMMITTED,
            ev::RECEIPT_DELIVERED,
            ev::RECEIPT_DELIVERED,
            ev::REQUEST_ROUTED,
            // Tick 2: committed; two receipts; the request's result returned to the narrative.
            ev::TICK_COMMITTED,
            ev::RECEIPT_DELIVERED,
            ev::RECEIPT_DELIVERED,
            ev::REQUEST_ANSWERED,
            // Tick 3, failed at the world's advance.
            ev::TICK_ABORTED,
            // Tick 3 again, the agency's scope suspended by the host.
            ev::SCOPE_SUSPENDED,
            ev::TICK_COMMITTED,
            // Tick 4: resumed; committed, which is when the wake took effect; this tick's two receipts (the failed
            // tick's two intents were withdrawn: nothing of them is owed or delivered).
            ev::SCOPE_RESUMED,
            ev::TICK_COMMITTED,
            ev::PART_WOKEN,
            ev::RECEIPT_DELIVERED,
            ev::RECEIPT_DELIVERED,
            // The hand-over between ticks.
            ev::AUTHORITY_TRANSFERRED,
            // Tick 5: committed; the gap in the world's journal at B4; two receipts.
            ev::TICK_COMMITTED,
            ev::HISTORY_GAP,
            ev::RECEIPT_DELIVERED,
            ev::RECEIPT_DELIVERED,
        ]
    );
    // Every event identifies its journal, sequence, id, tick, schema, visibility and correlation (NEXUS 10).
    let vocabulary = nexus::vocabulary::coordinator_vocabulary();
    for (i, e) in journal.iter().enumerate() {
        assert_eq!(
            (e.source.as_str(), e.sequence, e.event_id.as_str()),
            (
                "sess:j",
                i as u64 + 1,
                format!("sess:j:coordinator:{}", i + 1).as_str()
            ),
            "sequences are assigned at commitment"
        );
        assert_eq!(e.visibility, nexus::provider::INSPECTION);
        assert!(e.correlation_id.is_some(), "{e:?}");
        let symbol = vocabulary
            .get(nexus::SymbolKind::Event, &e.event_type)
            .unwrap_or_else(|| panic!("{} is a defined event schema", e.event_type));
        assert_eq!(symbol.owner, "nexus:core");
        let declared: Vec<&str> = symbol
            .definition
            .get("fields")
            .and_then(Value::as_list)
            .unwrap()
            .iter()
            .filter_map(|f| f.get("name").and_then(Value::as_str))
            .collect();
        for key in e.payload.as_map().unwrap().keys() {
            assert!(
                declared.contains(&key.as_str()),
                "{}: field {key} is in its schema {declared:?}",
                e.event_type
            );
        }
    }
    assert!(vocabulary
        .get(
            nexus::SymbolKind::ObserverPolicy,
            nexus::provider::INSPECTION
        )
        .is_some());
    assert_eq!(
        nexus::builtin_vocabulary()
            .of_kind(nexus::SymbolKind::Event)
            .count(),
        0,
        "the coordinator's own event names are not content vocabulary"
    );
    assert_eq!(
        journal.iter().map(|e| e.tick).collect::<Vec<_>>(),
        vec![1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 4, 4, 4, 4, 4, 4, 5, 5, 5, 5]
    );
    // What each says.
    let said = |e: &Event, key: &str| e.payload.get(key).cloned().unwrap_or(Value::Null);
    assert_eq!(
        (
            journal[0].correlation_id.as_deref(),
            said(&journal[0], "tx_id"),
            said(&journal[0], "frontier_tick")
        ),
        (Some("sess:j:tx:1"), "sess:j:tx:1".into(), 1.into())
    );
    assert_eq!(
        (
            journal[1].correlation_id.as_deref(),
            said(&journal[1], "operation_id"),
            said(&journal[1], "status")
        ),
        (Some("op:1:0"), "op:1:0".into(), "completed".into())
    );
    assert_eq!(
        journal[1].cause_event_ids,
        world.status("op:1:0").unwrap().event_refs,
        "the cause is the world's committed event, by the world's own receipt"
    );
    assert_eq!(
        (
            said(&journal[3], "request_id"),
            said(&journal[3], "operation_id"),
            said(&journal[3], "outcome")
        ),
        (
            "req:1".into(),
            "sess:j:request:req:1".into(),
            "queued".into()
        )
    );
    assert_eq!(
        (
            journal[7].correlation_id.as_deref(),
            said(&journal[7], "request_id"),
            said(&journal[7], "status")
        ),
        (
            Some("sess:j:request:req:1"),
            "req:1".into(),
            "completed".into()
        )
    );
    assert_eq!(
        (
            said(&journal[8], "tx_id"),
            said(&journal[8], "code"),
            said(&journal[8], "barrier")
        ),
        ("sess:j:tx:3".into(), "PRECONDITION_FAILED".into(), 3.into())
    );
    assert_eq!(
        (said(&journal[9], "scope"), said(&journal[9], "reason")),
        ("agency:1".into(), "host".into())
    );
    assert_eq!(
        (said(&journal[11], "scope"), said(&journal[11], "reason")),
        ("agency:1".into(), "host".into())
    );
    assert_eq!(
        (said(&journal[13], "part"), said(&journal[13], "reasons")),
        ("agency".into(), Value::List(vec!["catch up".into()]))
    );
    assert_eq!(
        (
            said(&journal[14], "operation_id"),
            said(&journal[14], "status")
        ),
        ("op:5:0".into(), "completed".into()),
        "tick 4's own receipts: the failed tick's intents were withdrawn"
    );
    assert_eq!(
        (
            said(&journal[16], "actor_id"),
            said(&journal[16], "from_executor"),
            said(&journal[16], "to_executor"),
            said(&journal[16], "granted_epoch")
        ),
        (
            "actor:1".into(),
            "executor:default".into(),
            "host:view".into(),
            2.into()
        )
    );
    assert_eq!(
        (
            said(&journal[18], "code"),
            said(&journal[18], "resynchronized")
        ),
        ("HISTORY_GAP".into(), true.into())
    );

    // The journal is another journal, not the world's: the agency was shown none of it, and the world's holds none.
    assert!(!world
        .events
        .iter()
        .any(|e| e.event_type.starts_with("coordinator.")));
    // It is read by the cursor contract, like any provider's (the conformance kit), on a privileged channel.
    nexus::conformance::check_scope_and_through(&comp, nexus::journal::COORDINATOR).unwrap();
    nexus::conformance::check_stale_cursor(&comp, nexus::journal::COORDINATOR).unwrap();
    nexus::conformance::check_filtered_cursor(
        &comp,
        nexus::journal::COORDINATOR,
        nexus::provider::INSPECTION,
    )
    .unwrap();
    let head = comp.get_frontier(nexus::journal::COORDINATOR).unwrap();
    assert_eq!((head.cursor, head.tick), (journal.len() as Cursor, 5));
    let unprivileged = Provider::read_events(
        &comp,
        nexus::journal::COORDINATOR,
        0,
        None,
        &nexus::EventFilter::any(),
        &Observer::scoped("player", &[]),
        1000,
    )
    .unwrap();
    assert_eq!(
        (unprivileged.events.len(), unprivileged.next_cursor),
        (0, head.cursor),
        "a player's observer reads none of it, and its cursor still advances (I-16)"
    );
    let inspector = Observer::scoped("ops", &[nexus::provider::INSPECTION]);
    let aborted = Provider::read_events(
        &comp,
        nexus::journal::COORDINATOR,
        0,
        None,
        &nexus::EventFilter::of_type(ev::TICK_ABORTED),
        &inspector,
        1000,
    )
    .unwrap();
    assert_eq!(
        aborted
            .events
            .iter()
            .map(|e| e.sequence)
            .collect::<Vec<_>>(),
        vec![9]
    );
    let one_op = nexus::EventFilter {
        correlation_id: Some("op:1:0".into()),
        ..nexus::EventFilter::any()
    };
    assert_eq!(
        Provider::read_events(
            &comp,
            nexus::journal::COORDINATOR,
            0,
            None,
            &one_op,
            &inspector,
            1000
        )
        .unwrap()
        .events
        .len(),
        1,
        "one correlation id is traced"
    );
    assert_eq!(
        journal_page(&comp, nexus::journal::COORDINATOR, 18).len(),
        3,
        "a consumer resumes after its cursor"
    );
    assert_eq!(comp.describe().instance_id, "sess:j");
    assert_eq!(comp.describe().engine_type, "nexus:coordinator");
    assert!(comp.describe().has(cap::HISTORY_READ));

    // It comes back with a restore (NEXUS 18), and the next tick appends to it as the original's does.
    let saved = comp.checkpoint();
    let mut restored =
        Composition::new("sess:j", &full_slots(), &[&ExternalWorld::new("ext:world")]).unwrap();
    restored.restore(&saved).unwrap();
    assert_eq!(
        journal_page(&restored, nexus::journal::COORDINATOR, 0),
        journal
    );
    assert_eq!(restored.checkpoint(), saved);
    let (mut world_b, mut agency_b) = (world.clone(), agency.clone());
    world.retained_from = 0;
    world_b.retained_from = 0;
    let rep_a = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 6, 100)
        .unwrap();
    let rep_b = restored
        .step_tick(&mut world_b, Some(&mut agency_b), None, &obs, 6, 100)
        .unwrap();
    assert_eq!(rep_a, rep_b);
    let (tail_a, tail_b) = (
        journal_page(&comp, nexus::journal::COORDINATOR, 21),
        journal_page(&restored, nexus::journal::COORDINATOR, 21),
    );
    assert_eq!(tail_a, tail_b);
    assert_eq!(
        tail_a.first().map(|e| (e.sequence, e.event_type.as_str())),
        Some((22, ev::TICK_COMMITTED))
    );
    assert_eq!(comp.checkpoint(), restored.checkpoint());

    // The narrative's scope suspended on a gap at B5 and resumed by the next epoch without one is in it too.
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:jg", &full_slots(), &[&world]).unwrap();
    let mut narrative = GapNarrative {
        flagged: BTreeSet::from([1]),
        coded: BTreeSet::new(),
        epochs: 0,
        ran_at: Vec::new(),
        requests: Vec::new(),
        inputs: Vec::new(),
    };
    comp.step_tick(&mut world, None, Some(&mut narrative), &obs, 1, 100)
        .unwrap();
    comp.step_tick(&mut world, None, Some(&mut narrative), &obs, 2, 100)
        .unwrap();
    let scopes: Vec<(String, Value, Value)> = journal_page(&comp, nexus::journal::COORDINATOR, 0)
        .iter()
        .filter(|e| e.event_type == ev::SCOPE_SUSPENDED || e.event_type == ev::SCOPE_RESUMED)
        .map(|e| {
            (
                e.event_type.clone(),
                e.payload.get("scope").cloned().unwrap(),
                e.payload.get("reason").cloned().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        scopes,
        vec![
            (
                ev::SCOPE_SUSPENDED.to_string(),
                "narrative:1".into(),
                "HISTORY_GAP".into()
            ),
            (
                ev::SCOPE_RESUMED.to_string(),
                "narrative:1".into(),
                "epoch without a gap".into()
            )
        ]
    );
}

#[test]
fn the_presentation_journal_is_the_host_s_to_write_and_is_kept_apart_from_what_agents_observe() {
    // NEXUS 10: the presentation journal is one of the five. NEXUS 7: presentation acknowledgment is the host's.
    // NEXUS 14: "Keep audience disclosures separate from agent observations." AUTH-001: "Only the owner shall commit a
    // mutation." The composition keeps the journal of what the audience was shown; only the part that fills the host
    // slot writes to it; it is read through the contract (`journal::PRESENTATION`) and never delivered to the agency.
    // NEXUS 10: "Reject unverified cause references and cycles": a cause is an event the composition can verify, one of
    // its own two journals; another authority's event is tied by the correlation id.
    use nexus::compose::Presentation;
    let obs = Observer::unrestricted("coord");
    let slots = Slots {
        host: Some("host:1".into()),
        ..full_slots()
    };
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:p", &slots, &[&world]).unwrap();
    let mut agency = MockAgency::new();
    comp.step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap();
    let committed = journal_page(&comp, nexus::journal::COORDINATOR, 0)[0]
        .event_id
        .clone();

    let shown = |what: &str| Presentation {
        tick: 1,
        event_type: "example:line_shown".into(),
        payload: Value::map([("text", what.into())]),
        subject_ids: vec!["audience:1".into()],
        correlation_id: Some("req:disclose:1".into()),
        cause_event_ids: Vec::new(),
        visibility: nexus::provider::PUBLIC_POLICY.into(),
    };
    let first = comp
        .record_presentation("host:1", shown("The bell rings."))
        .unwrap();
    assert_eq!(
        (
            first.event_id.as_str(),
            first.source.as_str(),
            first.sequence,
            first.tick
        ),
        ("sess:p:presentation:1", "sess:p", 1, 1)
    );
    // Only the host writes it.
    for other in ["agency:1", "narrative:1", "ext:world", "sess:p"] {
        assert_eq!(
            comp.record_presentation(other, shown("forged"))
                .unwrap_err()
                .code,
            ErrorCode::NotAuthorised,
            "{other}"
        );
    }
    // A cause the composition can verify is kept; one it cannot is refused, and nothing is appended.
    let second = comp
        .record_presentation(
            "host:1",
            Presentation {
                cause_event_ids: vec![committed.clone(), first.event_id.clone()],
                visibility: "audience:backstage".into(),
                ..shown("A door closes.")
            },
        )
        .unwrap();
    assert_eq!(
        second.cause_event_ids,
        vec![committed, first.event_id.clone()]
    );
    for unknown in [
        "ext:world:ev:1",
        "sess:p:presentation:9",
        "sess:p:presentation:3",
    ] {
        let e = comp
            .record_presentation(
                "host:1",
                Presentation {
                    cause_event_ids: vec![unknown.into()],
                    ..shown("unfounded")
                },
            )
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::UnknownReference, "{unknown}");
    }
    // It is recorded at a committed tick, in order, under a schema and a visibility.
    assert_eq!(
        comp.record_presentation(
            "host:1",
            Presentation {
                tick: 2,
                ..shown("not yet")
            }
        )
        .unwrap_err()
        .code,
        ErrorCode::PreconditionFailed,
        "tick 2 is not committed"
    );
    assert_eq!(
        comp.record_presentation(
            "host:1",
            Presentation {
                tick: 0,
                ..shown("before the last")
            }
        )
        .unwrap_err()
        .code,
        ErrorCode::PreconditionFailed
    );
    assert_eq!(
        comp.record_presentation(
            "host:1",
            Presentation {
                event_type: String::new(),
                ..shown("unnamed")
            }
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidSchema
    );
    assert_eq!(
        comp.record_presentation(
            "host:1",
            Presentation {
                visibility: String::new(),
                ..shown("for nobody")
            }
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidSchema
    );
    let all = journal_page(&comp, nexus::journal::PRESENTATION, 0);
    assert_eq!(
        all.iter()
            .map(|e| (
                e.sequence,
                e.payload.get("text").and_then(Value::as_str).unwrap()
            ))
            .collect::<Vec<_>>(),
        vec![(1, "The bell rings."), (2, "A door closes.")]
    );
    assert_eq!(all[0].correlation_id.as_deref(), Some("req:disclose:1"));
    // An observer reads what its policies allow, and its cursor passes the rest (I-06, I-16).
    let audience = Provider::read_events(
        &comp,
        nexus::journal::PRESENTATION,
        0,
        None,
        &nexus::EventFilter::any(),
        &Observer::scoped("audience:1", &[]),
        100,
    )
    .unwrap();
    assert_eq!(
        (
            audience
                .events
                .iter()
                .map(|e| e.sequence)
                .collect::<Vec<_>>(),
            audience.next_cursor
        ),
        (vec![1], 2)
    );
    nexus::conformance::check_scope_and_through(&comp, nexus::journal::PRESENTATION).unwrap();
    nexus::conformance::check_stale_cursor(&comp, nexus::journal::PRESENTATION).unwrap();
    nexus::conformance::check_filtered_cursor(
        &comp,
        nexus::journal::PRESENTATION,
        "audience:backstage",
    )
    .unwrap();
    assert_eq!(
        Provider::read_events(
            &comp,
            "no:such:journal",
            0,
            None,
            &nexus::EventFilter::any(),
            &obs,
            10
        )
        .unwrap_err()
        .code,
        ErrorCode::UnknownReference
    );
    assert_eq!(
        Provider::read_events(
            &comp,
            nexus::journal::WORLD,
            0,
            None,
            &nexus::EventFilter::any(),
            &obs,
            10
        )
        .unwrap_err()
        .code,
        ErrorCode::UnknownReference,
        "the world's journal is the world's"
    );

    // What the audience was shown is not an agent's observation: the next tick delivers none of it.
    comp.step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
        .unwrap();
    assert!(
        agency.observed_events.iter().all(|t| t == "example:act"),
        "{:?}",
        agency.observed_events
    );
    assert!(!world
        .events
        .iter()
        .any(|e| e.event_type == "example:line_shown"));

    // It is in the checkpoint; and a journal keeps a bounded history (NEXUS 20: "Configure maximum ... retained
    // history"): a reader behind what is kept is told HISTORY_GAP, never handed a page with a hole.
    let saved = comp.checkpoint();
    let mut restored =
        Composition::new("sess:p", &slots, &[&ExternalWorld::new("ext:world")]).unwrap();
    restored.restore(&saved).unwrap();
    assert_eq!(
        journal_page(&restored, nexus::journal::PRESENTATION, 0),
        all
    );
    restored.set_journal_retention(2).unwrap();
    assert_eq!(
        restored.set_journal_retention(0).unwrap_err().code,
        ErrorCode::InvalidSchema
    );
    let third = restored
        .record_presentation("host:1", shown("Curtain."))
        .unwrap();
    assert_eq!(third.sequence, 3, "the sequence goes on after a restore");
    let behind = Provider::read_events(
        &restored,
        nexus::journal::PRESENTATION,
        0,
        None,
        &nexus::EventFilter::any(),
        &obs,
        100,
    )
    .unwrap_err();
    assert_eq!(behind.code, ErrorCode::HistoryGap);
    assert_eq!(
        journal_page(&restored, nexus::journal::PRESENTATION, 1)
            .iter()
            .map(|e| e.sequence)
            .collect::<Vec<_>>(),
        vec![2, 3]
    );
    assert_eq!(
        restored
            .get_frontier(nexus::journal::PRESENTATION)
            .unwrap()
            .cursor,
        3
    );

    // With no host slot filled nobody owns it, and nobody writes it.
    let mut comp = Composition::new("sess:p0", &full_slots(), &[&world]).unwrap();
    assert_eq!(
        comp.record_presentation("host:1", shown("unowned"))
            .unwrap_err()
            .code,
        ErrorCode::NotAuthorised
    );
}

/// A narrative that keeps a request in its outbox until it is told how the request ended, as OMEN's
/// `read_pending_requests` lists every request whose status is not terminal.
struct OutboxNarrative {
    open: Vec<Value>,
    results: Vec<(String, Value)>,
}

impl NarrativeRunner for OutboxNarrative {
    fn run_epoch(
        &mut self,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Value> {
        Ok(Value::Null)
    }
    fn pending_requests(&self) -> Vec<Value> {
        self.open.clone()
    }
    fn submit_narrative_input(
        &mut self,
        operation_id: &str,
        input_type: &str,
        payload: Value,
    ) -> Result<Receipt> {
        if input_type != nexus::contract::INPUT_RECORD_TASK_RESULT {
            return Ok(Receipt::new(operation_id, Status::Completed));
        }
        let id = payload
            .get("request_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        self.open
            .retain(|r| r.get("request_id").and_then(Value::as_str) != Some(id.as_str()));
        self.results.push((operation_id.into(), payload));
        Ok(Receipt::new(operation_id, Status::Completed))
    }
}

#[test]
fn i12_a_request_outstanding_at_the_world_is_not_routed_again_while_the_narrative_still_lists_it() {
    // NEXUS 22, I-12: "Duplicate messages cannot duplicate effects." NEXUS 12.3: "Map `read_pending_requests` to the
    // coordinator outbox ... Deliver terminal outcomes only after the authoritative owner commits them." A narrative
    // lists a request until it is told how it ended; a world that takes three ticks to commit it leaves it listed at
    // the narrative's next runs. The composition sent it once: it is sent once, its effect is committed once, and the
    // narrative is told once.
    let mut world = ExternalWorld::new("ext:world");
    world.queue_then_complete = true;
    world.completes_after = 3;
    let mut comp = Composition::new("sess:dup", &full_slots(), &[&world]).unwrap();
    let mut narrative = OutboxNarrative {
        open: vec![Value::map([
            ("request_id", "req:slow".into()),
            ("target_adapter", "world".into()),
            ("action_type", "example:slow".into()),
            ("parameters", Value::Map(BTreeMap::new().into())),
        ])],
        results: Vec::new(),
    };
    let obs = Observer::unrestricted("coord");
    let mut routed_at = Vec::new();
    for t in 1..=6 {
        let rep = comp
            .step_tick(&mut world, None, Some(&mut narrative), &obs, t, 100)
            .unwrap();
        if rep.routed_requests.iter().any(|r| {
            r.get("request_id").and_then(Value::as_str) == Some("req:slow")
                && r.get("outcome").and_then(Value::as_str) == Some("queued")
        }) {
            routed_at.push(t);
        }
    }
    assert_eq!(
        routed_at,
        vec![1],
        "routed once, at the tick it was first listed"
    );
    assert_eq!(
        world.submitted,
        vec!["example:slow".to_string()],
        "the world was sent it once"
    );
    assert_eq!(
        world
            .events
            .iter()
            .filter(|e| e.event_type == "example:slow")
            .count(),
        1,
        "its effect is committed once"
    );
    assert_eq!(
        narrative.results.len(),
        1,
        "the narrative is told once: {:?}",
        narrative.results
    );
    assert_eq!(
        narrative.results[0].1.get("status").and_then(Value::as_str),
        Some("completed")
    );
    assert!(narrative.open.is_empty() && outstanding(&comp).is_empty());
}

#[test]
fn a_tick_repeated_after_it_failed_while_routing_tells_the_narrative_what_the_tick_would_have() {
    // GEN-04; NEXUS 11; I-13. The world takes the narrative's first request at B6 and fails the registration the second
    // needs. The tick is repeated. The world has not advanced, so the first request is as it was: the narrative is told
    // nothing new about it, and a run that failed and recovered hears what a run that never failed hears.
    struct Told {
        open: Vec<Value>,
        now: Tick,
        heard: Vec<(Tick, String, String)>,
        fail_next_dispatch_of: Option<String>,
    }
    impl NarrativeRunner for Told {
        fn run_epoch(&mut self, _: &dyn Provider, _: &Observer, _: usize) -> Result<Value> {
            Ok(Value::Null)
        }
        fn pending_requests(&self) -> Vec<Value> {
            self.open.clone()
        }
        fn submit_narrative_input(&mut self, op: &str, ty: &str, payload: Value) -> Result<Receipt> {
            let id = payload.get("request_id").and_then(Value::as_str).unwrap_or_default().to_string();
            if self.fail_next_dispatch_of.as_deref() == Some(id.as_str()) {
                self.fail_next_dispatch_of = None;
                return Err(NexusError::new(ErrorCode::ProviderUnavailable, "interrupted"));
            }
            if ty == nexus::contract::INPUT_RECORD_TASK_RESULT {
                self.open.retain(|r| r.get("request_id").and_then(Value::as_str) != Some(id.as_str()));
            }
            self.heard.push((self.now, id, ty.to_string()));
            Ok(Receipt::new(op, Status::Completed))
        }
    }
    let run = |fails: bool| {
        let mut world = ExternalWorld::new("ext:world");
        world.queue_then_complete = true;
        world.completes_after = 2;
        let mut comp = Composition::new("sess:rep", &full_slots(), &[&world]).unwrap();
        let ask = |id: &str| {
            Value::map([
                ("request_id", id.into()),
                ("target_adapter", "world".into()),
                ("action_type", "example:slow".into()),
                ("parameters", Value::Map(BTreeMap::new().into())),
            ])
        };
        let mut narrative = Told {
            open: vec![ask("req:a"), ask("req:b")],
            now: 0,
            heard: Vec::new(),
            fail_next_dispatch_of: fails.then(|| "req:b".to_string()),
        };
        let obs = Observer::unrestricted("coord");
        let mut failed = 0;
        for t in 1..=4 {
            narrative.now = t;
            while comp.step_tick(&mut world, None, Some(&mut narrative), &obs, t, 100).is_err() {
                failed += 1;
                assert!(failed < 3, "the repeated tick completes");
            }
        }
        (failed, narrative.heard.into_iter().filter(|(_, id, _)| id == "req:a").collect::<Vec<_>>())
    };
    let (steady, recovered) = (run(false), run(true));
    assert_eq!((steady.0, recovered.0), (0, 1), "one tick failed, in one of the runs");
    let of = |ticks: &[(Tick, &str)]| ticks.iter().map(|(t, ty)| (*t, "req:a".to_string(), ty.to_string())).collect::<Vec<_>>();
    let expected = of(&[(1, nexus::contract::INPUT_RECORD_REQUEST_DISPATCHED), (2, nexus::contract::INPUT_RECORD_REQUEST_ACK), (3, nexus::contract::INPUT_RECORD_TASK_RESULT)]);
    assert_eq!(steady.1, expected);
    assert_eq!(recovered.1, steady.1, "the narrative hears the same of the first request, at the same ticks");
}

#[test]
fn a_wake_owed_to_a_tick_that_fails_is_still_owed_at_the_next() {
    // NX-02.T2: "A change that requires an earlier evaluation wakes the affected component according to the policy."
    // I-08: a tick that fails before the world commits leaves nothing of itself. A wake is spent by the tick that
    // commits it: the agency woken for a tick the world fails runs again when that tick is stepped again, and its
    // decisions commit then; after that, its interval governs.
    let obs = Observer::unrestricted("coord");
    let mut world = ExternalWorld::new("ext:world");
    world.fail_on_tick = Some(1);
    let mut comp = Composition::new("sess:wf", &full_slots(), &[&world]).unwrap();
    comp.set_schedule(
        nexus::ScheduledPart::Agency,
        nexus::PartSchedule::every(5).unwrap(),
    );
    let mut agency = MockAgency::new();
    comp.wake(nexus::ScheduledPart::Agency, "threat");
    comp.step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap_err();
    assert_eq!(
        agency.aborted,
        vec!["sess:wf:tx:1".to_string()],
        "the woken agency ran, and its decisions were discarded with the tick"
    );
    world.fail_on_tick = None;
    comp.step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap();
    assert_eq!(
        agency.committed,
        vec!["seen_0_at_1".to_string()],
        "the wake was still owed: the agency runs at the tick stepped again"
    );
    comp.step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
        .unwrap();
    assert_eq!(
        agency.committed.len(),
        1,
        "spent once committed: at tick 2 its interval governs"
    );
}

/// An agency that returns the intents it is given at B2, each as it is (an actor named, an execution epoch or none),
/// and keeps every receipt it is told.
#[derive(Default)]
struct ScriptedAgency {
    script: BTreeMap<Tick, Vec<Intent>>,
    committed: Vec<String>,
    aborted: Vec<String>,
    outcomes: Vec<Receipt>,
}

impl DecisionCollector for ScriptedAgency {
    fn collect_decisions(
        &mut self,
        _tx_id: &str,
        tick: Tick,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        Ok(self.script.remove(&tick).unwrap_or_default())
    }
    fn commit_decisions(&mut self, tx_id: &str) -> Result<()> {
        self.committed.push(tx_id.into());
        Ok(())
    }
    fn abort_decisions(&mut self, tx_id: &str) -> Result<()> {
        self.aborted.push(tx_id.into());
        Ok(())
    }
    fn observe_events(&mut self, _events: &[nexus::Shared<Event>]) -> Result<()> {
        Ok(())
    }
    fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
        self.outcomes.push(receipt.clone());
        Ok(())
    }
}

fn act(op: &str, actor: &str, epoch: Option<u64>) -> Intent {
    of_type(op, "example:act", actor, epoch)
}

/// An intent of the agency's of `action_type`, naming `actor`, under `epoch` or none.
fn of_type(op: &str, action_type: &str, actor: &str, epoch: Option<u64>) -> Intent {
    Intent {
        operation_id: op.into(),
        issuer_id: "agency:1".into(),
        actor_ref: Some(actor.into()),
        action_type: action_type.into(),
        schema_version: 1,
        effective_tick: None,
        expected_revisions: Default::default(),
        execution_epoch: epoch,
        parameters: Value::map([("by", actor.into())]),
    }
}

/// The shared vocabulary of the test's world: each action with the authority scope (the state family) it writes, as an
/// action signature names it (NEXUS 15). `example:set_belief` and `example:set_goal` write the persistent beliefs and
/// goals the world holds for agency (NEXUS 7: "PWSE, with authorized A-Life updates"); `example:act` changes the
/// world's entities, an action an executor carries out; `example:wave` declares no scope.
fn operations_vocabulary() -> nexus::Vocabulary {
    let mut v = nexus::builtin_vocabulary();
    for (action, scope) in [
        ("example:set_belief", Some(family::BELIEFS)),
        ("example:set_goal", Some(family::GOALS)),
        ("example:act", Some(family::ENTITIES)),
        ("example:wave", None),
    ] {
        let definition = match scope {
            Some(s) => Value::map([("authority", s.into())]),
            None => Value::map([]),
        };
        v.define(
            nexus::Symbol::new(
                nexus::SymbolKind::Action,
                action,
                "example:world",
                "1",
                definition,
            )
            .unwrap(),
        )
        .unwrap();
    }
    v
}

#[test]
fn nx01_t2_an_intent_for_an_actor_another_controller_holds_is_refused_at_b3_and_never_reaches_the_world(
) {
    // NX-01.T2: "An unauthorized or rejected intent does not mutate the world. The caller receives a defined outcome."
    // AUTH-005: "Decision authority shall have one active controller per agent and scope"; AUTH-001: "Only the owner
    // shall commit a mutation"; NEXUS 9: "Validate an execution epoch at the actual commit boundary, not only at
    // dispatch". A world that keeps no lease of its own (this one) commits whatever it is sent, so the composition
    // is the fence: an agency intent naming an actor whose decision controller is another part, or an action (an
    // intent carried out under an execution epoch) for an actor whose execution authority was handed to an executor
    // that is not the agency's, is rejected NOT_AUTHORISED at B3 without `world.submit`, and the agency is told.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");

    // Case 1: actor:1's decision controller is host:1; actor:2's is the agency.
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:auth", &slots, &[&world]).unwrap();
    comp.register_decision_controller("actor:1", "host:1")
        .unwrap();
    comp.register_decision_controller("actor:2", "agency:1")
        .unwrap();
    let mut agency = ScriptedAgency::default();
    agency.script.insert(
        1,
        vec![act("op:1", "actor:1", None), act("op:2", "actor:2", None)],
    );
    let before = (world.events.clone(), world.receipts.clone(), world.rev);
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap();
    let refused = rep
        .submitted_receipts
        .iter()
        .find(|r| r.operation_id == "op:1")
        .expect("op:1 has a receipt");
    assert_eq!(
        (refused.status, refused.code),
        (Status::Rejected, Some(ErrorCode::NotAuthorised)),
        "{refused:?}"
    );
    assert!(
        refused.message.contains("host:1"),
        "the receipt says who holds the authority: {}",
        refused.message
    );
    assert_eq!(
        world
            .intents
            .iter()
            .map(|i| i.operation_id.as_str())
            .collect::<Vec<_>>(),
        vec!["op:2"],
        "world.submit is never called for op:1"
    );
    assert!(
        world.status("op:1").is_err(),
        "the world holds no record of op:1"
    );
    assert_eq!(
        world.events.len(),
        before.0.len() + 1,
        "only op:2's event is committed"
    );
    assert!(
        world
            .events
            .iter()
            .all(|e| e.correlation_id.as_deref() != Some("op:1")),
        "nothing of op:1 is in the world's journal"
    );
    let told: Vec<(&str, Status)> = agency
        .outcomes
        .iter()
        .map(|r| (r.operation_id.as_str(), r.status))
        .collect();
    assert_eq!(
        told,
        vec![("op:1", Status::Rejected), ("op:2", Status::Completed)],
        "the agency is told of the refusal with the tick's receipts"
    );
    assert_eq!(
        agency.committed,
        vec!["sess:auth:tx:1"],
        "the tick commits; the refusal is a defined outcome, not a failure"
    );
    assert!(
        !in_flight(&comp).iter().any(|op| op == "op:1"),
        "a refused intent is not in flight"
    );

    // Case 2: actor:1 is the agency's, and its activity is handed to an executor, host:view, between ticks.
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:auth2", &slots, &[&world]).unwrap();
    comp.register_decision_controller("actor:1", "agency:1")
        .unwrap();
    comp.declare_operations(&operations_vocabulary()).unwrap();
    let mut executors = HandoffAgency {
        leases: LeaseManager::new(),
        checkpoints: Vec::new(),
        supports: 1,
    };
    executors
        .leases
        .grant("actor:1", "executor:default")
        .unwrap();
    let mut agency = ScriptedAgency::default();
    // Before the hand-over an action of actor:1 under the agency's own executor's epoch commits.
    agency
        .script
        .insert(1, vec![act("op:a", "actor:1", Some(1))]);
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap();
    assert_eq!(rep.submitted_receipts[0].status, Status::Completed);
    comp.hand_off(
        &mut executors,
        handoff("host:claim:1", "executor:default", "host:view", 1, 2, 1),
    )
    .unwrap();
    // After it the agency returns an action for actor:1 (at the old epoch and at the new one): neither is the agency's
    // to have carried out. A write of the agency's own decision state for actor:1 (a belief: carried out by no
    // executor) still goes to the world, as decision authority over actor:1 is still the agency's.
    agency.script.insert(
        2,
        vec![
            act("op:b", "actor:1", Some(1)),
            act("op:c", "actor:1", Some(2)),
            of_type("op:d", "example:set_belief", "actor:1", None),
        ],
    );
    let (events_before, intents_before) = (world.events.len(), world.intents.len());
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
        .unwrap();
    let by_op: BTreeMap<&str, (Status, Option<ErrorCode>)> = rep
        .submitted_receipts
        .iter()
        .map(|r| (r.operation_id.as_str(), (r.status, r.code)))
        .collect();
    assert_eq!(
        by_op["op:b"],
        (Status::Rejected, Some(ErrorCode::NotAuthorised))
    );
    assert_eq!(
        by_op["op:c"],
        (Status::Rejected, Some(ErrorCode::NotAuthorised))
    );
    assert_eq!(by_op["op:d"].0, Status::Completed);
    assert_eq!(
        world.intents[intents_before..]
            .iter()
            .map(|i| i.operation_id.as_str())
            .collect::<Vec<_>>(),
        vec!["op:d"],
        "the actions never reach the world"
    );
    assert_eq!(world.events.len(), events_before + 1);
    assert!(
        agency
            .outcomes
            .iter()
            .any(|r| r.operation_id == "op:b" && r.code == Some(ErrorCode::NotAuthorised)),
        "the agency is told"
    );
    // Handed back to the agency's own executor at epoch 3, actor:1's actions are the agency's again.
    comp.hand_off(
        &mut executors,
        handoff("host:release:1", "host:view", "executor:default", 2, 3, 1),
    )
    .unwrap();
    agency
        .script
        .insert(3, vec![act("op:e", "actor:1", Some(3))]);
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 3, 100)
        .unwrap();
    assert_eq!(
        rep.submitted_receipts[0].status,
        Status::Completed,
        "{:?}",
        rep.submitted_receipts
    );
    // The agency's own executors survive the coordinator's checkpoint: a restored composition fences the same way.
    comp.hand_off(
        &mut executors,
        handoff("host:claim:2", "executor:default", "host:view", 3, 4, 1),
    )
    .unwrap();
    let saved = comp.checkpoint();
    let mut restored = Composition::new("sess:auth2", &slots, &[&world]).unwrap();
    restored.restore(&saved).unwrap();
    restored
        .declare_operations(&operations_vocabulary())
        .unwrap();
    agency
        .script
        .insert(4, vec![act("op:f", "actor:1", Some(4))]);
    let rep = restored
        .step_tick(&mut world, Some(&mut agency), None, &obs, 4, 100)
        .unwrap();
    assert_eq!(
        (
            rep.submitted_receipts[0].status,
            rep.submitted_receipts[0].code
        ),
        (Status::Rejected, Some(ErrorCode::NotAuthorised))
    );
    restored
        .hand_off(
            &mut executors,
            handoff("host:release:2", "host:view", "executor:default", 4, 5, 1),
        )
        .unwrap();
    agency
        .script
        .insert(5, vec![act("op:g", "actor:1", Some(5))]);
    let rep = restored
        .step_tick(&mut world, Some(&mut agency), None, &obs, 5, 100)
        .unwrap();
    assert_eq!(
        rep.submitted_receipts[0].status,
        Status::Completed,
        "the restored composition knows the agency's own executor"
    );
}

/// An agency whose `commit_decisions` fails the next `fails` times it is called, and which counts what it commits.
#[derive(Default)]
struct FlakyCommitAgency {
    fails: usize,
    commits_tried: Vec<String>,
    committed: Vec<String>,
    aborted: Vec<String>,
    outcomes: Vec<(String, Status)>,
}

impl DecisionCollector for FlakyCommitAgency {
    fn collect_decisions(
        &mut self,
        tx_id: &str,
        tick: Tick,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        assert!(
            self.committed.len() + self.aborted.len() + 1
                >= self.commits_tried.iter().collect::<BTreeSet<_>>().len(),
            "no transaction is left open behind a new one"
        );
        let tx = tx_id.rsplit(':').next().unwrap_or(tx_id);
        Ok(vec![Intent {
            operation_id: format!("op:{tx}"),
            issuer_id: "agency:1".into(),
            actor_ref: None,
            action_type: "example:act".into(),
            schema_version: 1,
            effective_tick: Some(tick),
            expected_revisions: Default::default(),
            execution_epoch: None,
            parameters: Value::map([]),
        }])
    }
    fn commit_decisions(&mut self, tx_id: &str) -> Result<()> {
        self.commits_tried.push(tx_id.into());
        if self.fails > 0 {
            self.fails -= 1;
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                "simulated failure at commit",
            ));
        }
        assert!(
            !self.committed.iter().any(|c| c == tx_id),
            "{tx_id} committed twice"
        );
        self.committed.push(tx_id.into());
        Ok(())
    }
    fn abort_decisions(&mut self, tx_id: &str) -> Result<()> {
        self.aborted.push(tx_id.into());
        Ok(())
    }
    fn observe_events(&mut self, _events: &[nexus::Shared<Event>]) -> Result<()> {
        Ok(())
    }
    fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
        self.outcomes
            .push((receipt.operation_id.clone(), receipt.status));
        Ok(())
    }
}

#[test]
fn nx03_t4_a_failure_at_the_b3_commit_is_retried_and_each_outcome_reaches_the_agency_once() {
    // NX-03.T4: "Failure injection at each applicable barrier does not leave conflicting transaction decisions or
    // duplicate committed effects." NEXUS 11: "Commit the associated A-Life decision state only when PWSE commits the
    // tick"; NEXUS 18: the transaction decision is durable; NEXUS 20: "Preserve mandatory receipts and committed
    // outcomes". The world committed tx:1 and the coordinator recorded it committed; the agency's commit failed. The
    // agency's tx:1 is owed a commit, retried before anything else at the next step (and kept in the coordinator's
    // checkpoint), and the tick's receipts are owed to the agency: each is applied once, after the commit, whether the
    // world completed the intent in the tick or queued it (its final receipt at a later B4). Nothing is committed
    // twice, and no tx is left neither committed nor aborted.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    for (queues, commit_fails) in [(false, 1), (true, 1), (false, 2), (true, 2)] {
        let label = format!("queues {queues}, commit fails {commit_fails}");
        let mut world = ExternalWorld::new("ext:world");
        world.queue_then_complete = queues;
        let mut comp = Composition::new("sess:c", &slots, &[&world]).unwrap();
        let mut agency = FlakyCommitAgency {
            fails: commit_fails,
            ..Default::default()
        };
        let err = comp
            .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ProviderUnavailable, "{label}");
        assert_eq!(
            recorded_decision(&comp, "sess:c:tx:1").as_deref(),
            Some("committed"),
            "{label}: the world committed tx:1"
        );
        assert!(
            agency.committed.is_empty() && agency.aborted.is_empty(),
            "{label}"
        );
        assert!(
            agency.outcomes.is_empty(),
            "{label}: no outcome is applied to state that is not committed"
        );
        // The owed commit and outcomes survive the coordinator's checkpoint.
        let saved = comp.checkpoint();
        let mut comp = Composition::new("sess:c", &slots, &[&world]).unwrap();
        comp.restore(&saved).unwrap();
        if commit_fails > 1 {
            // The retry fails again: the step fails before it begins anything (no transaction, the world not moved), and
            // the commit is still owed.
            let rev = world.rev;
            let err = comp
                .step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::ProviderUnavailable, "{label}");
            assert_eq!(
                (world.tick, world.rev),
                (1, rev),
                "{label}: the world is not asked to advance while the agency's commit is owed"
            );
            assert_eq!(
                recorded_decision(&comp, "sess:c:tx:2"),
                None,
                "{label}: no transaction began"
            );
            assert!(
                agency.committed.is_empty() && agency.outcomes.is_empty(),
                "{label}"
            );
        }
        let mut delivered = Vec::new();
        for t in 2..=4 {
            let rep = comp
                .step_tick(&mut world, Some(&mut agency), None, &obs, t, 100)
                .unwrap();
            delivered.extend(
                rep.final_receipts
                    .iter()
                    .map(|r| (r.operation_id.clone(), r.status)),
            );
        }
        assert_eq!(
            agency.committed,
            vec!["sess:c:tx:1", "sess:c:tx:2", "sess:c:tx:3", "sess:c:tx:4"],
            "{label}: tx:1 is committed first, then each tick's, each once"
        );
        assert!(
            agency.aborted.is_empty(),
            "{label}: a transaction the world committed is never aborted"
        );
        for t in 1..=4 {
            assert_eq!(
                recorded_decision(&comp, &format!("sess:c:tx:{t}")).as_deref(),
                Some("committed"),
                "{label}"
            );
        }
        let op1: Vec<&(String, Status)> = agency
            .outcomes
            .iter()
            .filter(|(op, _)| op == "op:1")
            .collect();
        let final_status = op1.iter().filter(|(_, s)| s.is_terminal()).count();
        assert_eq!(
            final_status, 1,
            "{label}: op:1's outcome reaches the agency exactly once: {:?}",
            agency.outcomes
        );
        assert_eq!(
            op1.last().map(|(_, s)| *s),
            Some(Status::Completed),
            "{label}"
        );
        assert!(
            delivered
                .iter()
                .any(|(op, s)| op == "op:1" && *s == Status::Completed),
            "{label}: as a final receipt at a B4: {delivered:?}"
        );
        // The world committed op:1 once.
        assert_eq!(
            world
                .events
                .iter()
                .filter(|e| e.correlation_id.as_deref() == Some("op:1"))
                .count(),
            1,
            "{label}"
        );
        assert_eq!(
            world
                .intents
                .iter()
                .filter(|i| i.operation_id == "op:1")
                .count(),
            1,
            "{label}: op:1 was submitted once"
        );
    }
}

/// An agency that decides the same at a tick whatever happened before (its decisions are restored on an abort,
/// I-08): two intents a tick, named by the tick, so that a tick retried after an abort offers the same operation ids
/// and payloads again, as ANIMUS does when it restores its decision cycle.
#[derive(Default)]
struct TickAgency {
    provisional: BTreeMap<String, Tick>,
    committed: Vec<Tick>,
    aborted: Vec<String>,
    outcomes: Vec<(String, Status)>,
}

impl DecisionCollector for TickAgency {
    fn collect_decisions(
        &mut self,
        tx_id: &str,
        tick: Tick,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        self.provisional.insert(tx_id.into(), tick);
        Ok((0..2)
            .map(|n| Intent {
                operation_id: format!("op:t{tick}:{n}"),
                issuer_id: "agency:1".into(),
                actor_ref: None,
                action_type: format!("example:work{n}"),
                schema_version: 1,
                effective_tick: Some(tick),
                expected_revisions: Default::default(),
                execution_epoch: None,
                parameters: Value::map([("tick", tick.into())]),
            })
            .collect())
    }
    fn commit_decisions(&mut self, tx_id: &str) -> Result<()> {
        let t = self
            .provisional
            .remove(tx_id)
            .expect("a transaction collected before");
        self.committed.push(t);
        Ok(())
    }
    fn abort_decisions(&mut self, tx_id: &str) -> Result<()> {
        self.provisional.remove(tx_id);
        self.aborted.push(tx_id.into());
        Ok(())
    }
    fn observe_events(&mut self, _events: &[nexus::Shared<Event>]) -> Result<()> {
        Ok(())
    }
    fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
        self.outcomes
            .push((receipt.operation_id.clone(), receipt.status));
        Ok(())
    }
}

#[test]
fn sys08_an_aborted_tick_s_operations_are_withdrawn_and_the_retried_tick_is_the_uninterrupted_one()
{
    // SYS-08: "Failure injection does not leave partial commitments"; GEN-05: failure "does not cause unauthorized or
    // duplicate state changes". NEXUS 11 (I-08): a tick that fails before the world commits is aborted and the
    // agency's decision state restored; NEXUS 9: the receipt index answers a resubmitted id with its original receipt.
    // So an operation of a tick that did not commit is withdrawn (`nexus::contract::WITHDRAW_REASON`): the world is
    // asked to cancel it under that reason and forgets it, its id free again, and the agency is told nothing of it but
    // the abort. The agency, restored, offers the same ids at the retried tick, and the world takes them as new: the
    // retried run is the uninterrupted one (reports, journal, receipts, outcomes), each operation committed once.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    for fault in ["advance", "submit"] {
        let run = |inject: bool| {
            let mut world = ExternalWorld::new("ext:world");
            world.queue_then_complete = true;
            let mut comp = Composition::new("sess:w", &slots, &[&world]).unwrap();
            let mut agency = TickAgency::default();
            let mut reports = BTreeMap::new();
            for t in 1..=4 {
                if inject && t == 2 {
                    match fault {
                        "advance" => world.fail_on_tick = Some(2),
                        _ => world.fail_submit_at = Some(world.submitted.len() + 2),
                    }
                    let err = comp
                        .step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
                        .unwrap_err();
                    let cancels: Vec<(String, String)> = world.cancelled.clone();
                    let expected: Vec<(String, String)> = match fault {
                        "advance" => vec![
                            ("op:t2:0".into(), nexus::contract::WITHDRAW_REASON.into()),
                            ("op:t2:1".into(), nexus::contract::WITHDRAW_REASON.into()),
                        ],
                        _ => vec![("op:t2:0".into(), nexus::contract::WITHDRAW_REASON.into())],
                    };
                    assert_eq!(
                        cancels, expected,
                        "{fault}: each operation the world took is withdrawn ({})",
                        err.message
                    );
                    assert!(
                        world.status("op:t2:0").is_err(),
                        "{fault}: the world keeps no record of a withdrawn operation"
                    );
                    assert!(
                        world.queued.is_empty(),
                        "{fault}: nothing of the aborted tick is left with the world"
                    );
                    world.fail_on_tick = None;
                }
                reports.insert(
                    t,
                    comp.step_tick(&mut world, Some(&mut agency), None, &obs, t, 100)
                        .unwrap(),
                );
            }
            // Ticks 5 and 6 deliver what tick 4 queued.
            for t in 5..=6 {
                reports.insert(
                    t,
                    comp.step_tick(&mut world, Some(&mut agency), None, &obs, t, 100)
                        .unwrap(),
                );
            }
            (world, comp, agency, reports)
        };
        let (w1, c1, a1, r1) = run(false);
        let (w2, c2, a2, r2) = run(true);
        assert_eq!(a2.aborted, vec!["sess:w:tx:2"], "{fault}");
        assert_eq!(
            r2, r1,
            "{fault}: every report from the retried tick on is the uninterrupted run's"
        );
        assert_eq!(w2.events, w1.events, "{fault}: the same journal");
        assert_eq!(w2.receipts, w1.receipts, "{fault}: the same receipt index");
        assert_eq!(
            a2.outcomes, a1.outcomes,
            "{fault}: the agency is told the same outcomes, each once"
        );
        assert_eq!(a2.committed, a1.committed, "{fault}");
        for op in ["op:t2:0", "op:t2:1"] {
            assert_eq!(
                w2.events
                    .iter()
                    .filter(|e| e.correlation_id.as_deref() == Some(op))
                    .count(),
                1,
                "{fault}: {op} is committed once"
            );
            assert_eq!(
                a2.outcomes
                    .iter()
                    .filter(|(o, s)| o == op && s.is_terminal())
                    .count(),
                1,
                "{fault}: {op}'s final outcome reaches the agency once"
            );
        }
        let state = |c: &Composition| {
            let p = c.checkpoint().get("payload").cloned().unwrap();
            (
                p.get("pending_outcomes").cloned(),
                p.get("outstanding_requests").cloned(),
                p.get("world_cursor").cloned(),
                p.get("coordinator")
                    .and_then(|c| c.get("in_flight"))
                    .cloned(),
            )
        };
        assert_eq!(
            state(&c2),
            state(&c1),
            "{fault}: nothing is left owed or in flight that the uninterrupted run does not have"
        );
    }
}

#[test]
fn sys08_a_withdrawn_operation_is_not_owed_to_an_agency_that_decides_otherwise_at_the_retry() {
    // The same withdrawal, with an agency that decides otherwise when the tick is retried (its own ids, for instance):
    // the withdrawn operations are owed to no one. Nothing of them is left owed or in flight, the agency is told no
    // outcome of them, and the world never commits them.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let mut world = ExternalWorld::new("ext:world");
    world.queue_then_complete = true;
    let mut comp = Composition::new("sess:w2", &slots, &[&world]).unwrap();
    let mut agency = FailingAgency::new(None);
    comp.step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap();
    world.fail_on_tick = Some(2);
    comp.step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
        .unwrap_err();
    world.fail_on_tick = None;
    // FailingAgency names its operations by transaction: the retried tick offers op:3:*, not op:2:*.
    for t in 2..=4 {
        comp.step_tick(&mut world, Some(&mut agency), None, &obs, t, 100)
            .unwrap();
    }
    let payload = comp.checkpoint().get("payload").cloned().unwrap();
    let owed: Vec<String> = payload
        .get("pending_outcomes")
        .and_then(Value::as_list)
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    assert!(
        !owed.iter().any(|op| op.starts_with("op:2:")),
        "a withdrawn operation is owed to no one: {owed:?}"
    );
    assert!(
        !in_flight(&comp).iter().any(|op| op.starts_with("op:2:")),
        "nor in flight"
    );
    assert!(
        !agency
            .outcomes
            .iter()
            .any(|(op, _)| op.starts_with("op:2:")),
        "the agency is told nothing of it but the abort: {:?}",
        agency.outcomes
    );
    assert!(agency.called("abort", "sess:w2:tx:2"));
    assert!(
        !world.events.iter().any(|e| e
            .correlation_id
            .as_deref()
            .is_some_and(|c| c.starts_with("op:2:"))),
        "the world never commits it"
    );
    for op in ["op:3:0", "op:3:1"] {
        assert_eq!(
            world
                .events
                .iter()
                .filter(|e| e.correlation_id.as_deref() == Some(op))
                .count(),
            1,
            "{op}: the retried tick's decisions commit once"
        );
    }
}

#[test]
fn a_provider_that_withdraws_holds_to_the_contract() {
    // The conformance kit holds a world to the withdrawal contract: an operation it queued and is asked to cancel under
    // WITHDRAW_REASON is answered `cancelled`, it keeps no record of it, and the same id is taken again as new.
    let mut world = ExternalWorld::new("ext:world");
    world.queue_then_complete = true;
    let intent = Intent {
        operation_id: "op:w".into(),
        issuer_id: "agency:1".into(),
        actor_ref: None,
        action_type: "example:act".into(),
        schema_version: 1,
        effective_tick: Some(1),
        expected_revisions: Default::default(),
        execution_epoch: None,
        parameters: Value::map([]),
    };
    nexus::conformance::check_withdrawal(&mut world, &intent).unwrap();
}

/// An agency that keeps the observer it is given at B2 and at B4, what it reads through the B2 observer, and every
/// event it is shown.
#[derive(Default)]
struct WatchingAgency {
    observers: Vec<Observer>,
    read_at_b2: Vec<String>,
    shown: Vec<String>,
    /// The observer the agency says it reads under (`DecisionCollector::observer`), if any.
    declares: Option<Observer>,
}

impl DecisionCollector for WatchingAgency {
    fn collect_decisions(
        &mut self,
        _tx_id: &str,
        _tick: Tick,
        world: &dyn Provider,
        observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        self.observers.push(observer.clone());
        let page = world.read_events(
            nexus::journal::WORLD,
            0,
            None,
            &nexus::EventFilter::any(),
            observer,
            1000,
        )?;
        self.read_at_b2 = page.events.iter().map(|e| e.event_type.clone()).collect();
        Ok(Vec::new())
    }
    fn commit_decisions(&mut self, _tx_id: &str) -> Result<()> {
        Ok(())
    }
    fn abort_decisions(&mut self, _tx_id: &str) -> Result<()> {
        Ok(())
    }
    fn observe_events(&mut self, events: &[nexus::Shared<Event>]) -> Result<()> {
        self.shown
            .extend(events.iter().map(|e| e.event_type.clone()));
        Ok(())
    }
    fn apply_outcome(&mut self, _receipt: &Receipt) -> Result<()> {
        Ok(())
    }
    fn observer(&self) -> Option<Observer> {
        self.declares.clone()
    }
}

/// An event the world committed under a visibility policy, witnessed by `witnesses` when that policy is `witnessed`.
fn seen_by(world: &mut ExternalWorld, event_type: &str, visibility: &str, witnesses: &[&str]) {
    let seq = (world.events.len() + 1) as u64;
    world.events.push(Event {
        event_id: format!("{}:ev:{seq}", world.id),
        source: world.id.clone(),
        sequence: seq,
        tick: world.tick,
        event_type: event_type.into(),
        actor_id: None,
        subject_ids: vec![],
        payload: Value::map([(
            "witnesses",
            Value::List(witnesses.iter().map(|w| Value::from(*w)).collect()),
        )]),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: visibility.into(),
        schema_version: 1,
    });
}

#[test]
fn sys01_the_agency_reads_under_a_scoped_observer_and_an_event_no_agency_actor_may_see_never_reaches_it(
) {
    // SYS-01: "A permitted observation changes a subject's decision. An unauthorized observer does not receive that
    // observation." NEXUS 8: "Use an observer capability token for all scoped reads ... The coordinator shall not pass
    // an unrestricted provider projection to a decision module"; I-06: "Hidden values do not reach unauthorized
    // decision ... clients". The host steps with an unrestricted observer, as a host session does. The agency is given
    // a scoped observer whatever the host steps with: its own id, the policies registered for it, and the actors it
    // decides for as the subjects it reads for (an event one of them witnessed is readable). At B2 it reads the world
    // through that observer; at B4 it is shown only what that observer may read. The host's report still has all.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let host = Observer::unrestricted("host");
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:obs", &slots, &[&world]).unwrap();
    comp.register_decision_controller("actor:1", "agency:1")
        .unwrap();
    comp.register_decision_controller("actor:9", "host:1")
        .unwrap();
    seen_by(
        &mut world,
        "example:market_open",
        nexus::provider::PUBLIC_POLICY,
        &[],
    );
    seen_by(
        &mut world,
        "example:alert",
        nexus::provider::WITNESSED,
        &["actor:1"],
    );
    seen_by(
        &mut world,
        "example:whisper",
        nexus::provider::WITNESSED,
        &["actor:9"],
    );
    seen_by(&mut world, "example:ledger", "example:treasury", &[]);
    comp.set_world_cursor(0).unwrap();
    let mut agency = WatchingAgency::default();
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &host, 1, 100)
        .unwrap();

    let given = &agency.observers[0];
    assert!(
        !given.unrestricted,
        "a decision module is never given an unrestricted observer: {given:?}"
    );
    assert_eq!(given.id, "agency:1");
    assert!(
        given.subjects.contains("actor:1") && !given.subjects.contains("actor:9"),
        "it reads for the actors the agency decides for: {given:?}"
    );
    assert_eq!(
        agency.read_at_b2,
        vec!["example:market_open", "example:alert"],
        "at B2 the world answers the agency's observer: no whisper, no ledger"
    );
    assert_eq!(
        agency.shown,
        vec!["example:market_open", "example:alert"],
        "at B4 the agency is shown what its actors may see, nothing else"
    );
    assert_eq!(
        rep.world_events
            .iter()
            .map(|e| e.event_type.as_str())
            .collect::<Vec<_>>(),
        vec![
            "example:market_open",
            "example:alert",
            "example:whisper",
            "example:ledger"
        ],
        "the host's report is the host's view"
    );
    assert_eq!(
        comp.checkpoint()
            .get("payload")
            .and_then(|p| p.get("world_cursor"))
            .and_then(Value::as_int),
        Some(4),
        "the cursor moves past what the agency may not see (I-16)"
    );

    // An unrestricted observer for the agency is refused, and changes nothing.
    let e = comp
        .set_decision_observer(Observer::unrestricted("agency:1"))
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotAuthorised);
    // The policies registered for the agency (NEXUS 15: observer policies) widen what it may read, and only by them.
    comp.set_decision_observer(Observer::scoped("agency:1", &["example:treasury"]))
        .unwrap();
    seen_by(&mut world, "example:ledger", "example:treasury", &[]);
    seen_by(
        &mut world,
        "example:whisper",
        nexus::provider::WITNESSED,
        &["actor:9"],
    );
    seen_by(&mut world, "example:secret", "example:council", &[]);
    comp.step_tick(&mut world, Some(&mut agency), None, &host, 2, 100)
        .unwrap();
    assert_eq!(
        agency.shown,
        vec!["example:market_open", "example:alert", "example:ledger"],
        "the treasury policy is the agency's; the whisper and the council's secret are not"
    );
    let given = agency.observers.last().unwrap();
    assert!(
        given.policies.contains("example:treasury")
            && given.subjects.contains("actor:1")
            && !given.unrestricted,
        "{given:?}"
    );
    assert!(
        !agency
            .read_at_b2
            .iter()
            .any(|t| t == "example:secret" || t == "example:whisper"),
        "{:?}",
        agency.read_at_b2
    );
    // The subjects travel with the observer as data; an observer reading for no one is written as before.
    assert_eq!(Observer::from_value(&given.to_value()).unwrap(), *given);
    assert!(Observer::scoped("p", &["public"])
        .to_value()
        .get("subjects")
        .is_none());
}

#[test]
fn sys01_an_agency_reads_under_the_scoped_observer_it_declares_and_one_that_declares_an_unrestricted_one_is_refused(
) {
    // NEXUS 8: "The coordinator shall not pass an unrestricted provider projection to a decision module"; I-06. An
    // agency knows whom it reads for better than the coordinator does: the individuals it simulates and may promote,
    // which no decision grant names yet, and the policies its actors were granted. It declares that observer
    // (`DecisionCollector::observer`); the coordinator reads for it under it, adds the actors it decides for, and
    // refuses one that is unrestricted: the step fails at B2 before anything is collected, sent or committed. A host
    // that registers a decision observer (`set_decision_observer`) decides instead of the agency.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let host = Observer::unrestricted("host");
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:decl", &slots, &[&world]).unwrap();
    comp.register_decision_controller("actor:1", "agency:1")
        .unwrap();
    comp.register_decision_controller("actor:9", "host:1")
        .unwrap();
    seen_by(
        &mut world,
        "example:market_open",
        nexus::provider::PUBLIC_POLICY,
        &[],
    );
    seen_by(
        &mut world,
        "example:alert",
        nexus::provider::WITNESSED,
        &["actor:1"],
    );
    seen_by(
        &mut world,
        "example:brawl",
        nexus::provider::WITNESSED,
        &["individual:dee"],
    );
    seen_by(
        &mut world,
        "example:whisper",
        nexus::provider::WITNESSED,
        &["actor:9"],
    );
    seen_by(&mut world, "example:ledger", "example:treasury", &[]);
    seen_by(&mut world, "example:secret", "example:council", &[]);
    comp.set_world_cursor(0).unwrap();
    let mut agency = WatchingAgency {
        declares: Some(
            Observer::scoped("agency:1", &["example:treasury"])
                .reading_for(["individual:dee".to_string()]),
        ),
        ..WatchingAgency::default()
    };
    comp.step_tick(&mut world, Some(&mut agency), None, &host, 1, 100)
        .unwrap();
    let given = &agency.observers[0];
    assert!(
        !given.unrestricted && given.policies.contains("example:treasury"),
        "{given:?}"
    );
    assert!(
        given.subjects.contains("individual:dee")
            && given.subjects.contains("actor:1")
            && !given.subjects.contains("actor:9"),
        "the declared subjects and the agency's actors: {given:?}"
    );
    let seen = vec![
        "example:market_open",
        "example:alert",
        "example:brawl",
        "example:ledger",
    ];
    assert_eq!(
        agency.read_at_b2, seen,
        "at B2 the world answers the declared observer"
    );
    assert_eq!(agency.shown, seen, "at B4 the agency is shown what its declared observer may read: not the whisper, not the council's secret");

    // An agency that declares an unrestricted observer is refused at B2: it is asked for nothing, the world is sent
    // nothing and does not advance, the tick is not committed.
    let tick = world.tick;
    let sent = world.intents.len();
    let asked = agency.observers.len();
    agency.declares = Some(Observer::unrestricted("agency:1"));
    let e = comp
        .step_tick(&mut world, Some(&mut agency), None, &host, 2, 100)
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotAuthorised, "{e:?}");
    assert_eq!(
        (world.tick, world.intents.len(), agency.observers.len()),
        (tick, sent, asked),
        "nothing collected, sent or advanced"
    );
    assert_eq!(
        comp.coordinator.tx_decision("sess:decl:tx:2"),
        Some(TxDecision::Aborted),
        "the tick is not committed"
    );
    assert!(!comp.coordinator.tick_in_progress());

    // The host's registration decides instead of the agency's declaration.
    comp.set_decision_observer(Observer::scoped("agency:1", &["example:council"]))
        .unwrap();
    seen_by(&mut world, "example:secret", "example:council", &[]);
    seen_by(&mut world, "example:ledger", "example:treasury", &[]);
    comp.step_tick(&mut world, Some(&mut agency), None, &host, 2, 100)
        .unwrap();
    let given = agency.observers.last().unwrap();
    assert!(
        given.policies.contains("example:council")
            && !given.policies.contains("example:treasury")
            && !given.unrestricted,
        "{given:?}"
    );
    assert_eq!(
        &agency.shown[4..],
        ["example:secret"],
        "the host's policies, not the agency's declared ones"
    );
}

/// An agency that returns a scripted list of intents at a tick, whose `commit_decisions` fails the next
/// `commit_fails` times, whose `apply_outcome` fails once for each operation listed in `apply_fails_once`, and which
/// keeps every outcome it accepted.
#[derive(Default)]
struct OwedAgency {
    script: BTreeMap<Tick, Vec<Intent>>,
    commit_fails: usize,
    apply_fails_once: BTreeSet<String>,
    committed: Vec<String>,
    aborted: Vec<String>,
    outcomes: Vec<Receipt>,
}

impl DecisionCollector for OwedAgency {
    fn collect_decisions(
        &mut self,
        _tx_id: &str,
        tick: Tick,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        Ok(self.script.remove(&tick).unwrap_or_default())
    }
    fn commit_decisions(&mut self, tx_id: &str) -> Result<()> {
        if self.commit_fails > 0 {
            self.commit_fails -= 1;
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                "simulated failure at commit",
            ));
        }
        self.committed.push(tx_id.into());
        Ok(())
    }
    fn abort_decisions(&mut self, tx_id: &str) -> Result<()> {
        self.aborted.push(tx_id.into());
        Ok(())
    }
    fn observe_events(&mut self, _events: &[nexus::Shared<Event>]) -> Result<()> {
        Ok(())
    }
    fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
        if self.apply_fails_once.remove(&receipt.operation_id) {
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                format!("simulated failure applying {}", receipt.operation_id),
            ));
        }
        self.outcomes.push(receipt.clone());
        Ok(())
    }
}

/// The operations the coordinator's checkpoint says are owed to the agency.
fn pending_outcomes(comp: &Composition) -> Vec<String> {
    comp.checkpoint()
        .get("payload")
        .and_then(|p| p.get("pending_outcomes"))
        .and_then(Value::as_list)
        .map(|l| {
            l.iter()
                .filter_map(|o| o.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn nx03_t4_receipts_the_composition_made_itself_reach_the_agency_once_after_a_failed_commit_or_a_failed_apply(
) {
    // NX-03.T4: "Failure injection at each applicable barrier does not leave conflicting transaction decisions or
    // duplicate committed effects." NEXUS 20: "Preserve mandatory receipts and committed outcomes"; NX-01.T2: "The
    // caller receives a defined outcome." Some receipts of a tick are the composition's own, the world never saw the
    // intent: the B3 authority refusal (NOT_AUTHORISED) and the in-flight limit's (WORK_LIMIT_REACHED). When the
    // agency's commit fails after the world committed, or its apply_outcome fails part-way at B3, those receipts are
    // owed like the world's: kept (in the coordinator's checkpoint too) and each delivered to the agency exactly once,
    // after the retried commit, with nothing left owed.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let once = |agency: &OwedAgency, op: &str| {
        agency
            .outcomes
            .iter()
            .filter(|r| r.operation_id == op)
            .count()
    };

    // (a) The commit fails at B3. The tick holds an intent the world queues (op:ok), one refused at B3 for an actor
    // host:1 decides for (op:refused), and one beyond the in-flight limit of 1 (op:over).
    for restore in [false, true] {
        let label = format!("commit fails, restored from the checkpoint {restore}");
        let mut world = ExternalWorld::new("ext:world");
        world.queue_then_complete = true;
        let mut comp = Composition::new("sess:own", &slots, &[&world]).unwrap();
        comp.coordinator.limits.max_in_flight = 1;
        comp.register_decision_controller("actor:1", "host:1")
            .unwrap();
        let mut agency = OwedAgency {
            commit_fails: 1,
            ..Default::default()
        };
        agency.script.insert(
            1,
            vec![
                act("op:ok", "actor:2", None),
                act("op:refused", "actor:1", None),
                act("op:over", "actor:2", None),
            ],
        );
        let err = comp
            .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ProviderUnavailable, "{label}");
        assert_eq!(
            world
                .intents
                .iter()
                .map(|i| i.operation_id.as_str())
                .collect::<Vec<_>>(),
            vec!["op:ok"],
            "{label}: only op:ok reached the world"
        );
        assert!(
            agency.outcomes.is_empty(),
            "{label}: nothing is applied to state that is not committed"
        );
        assert_eq!(
            pending_outcomes(&comp),
            vec!["op:ok", "op:refused", "op:over"],
            "{label}: every receipt of the tick is owed"
        );
        if restore {
            let saved = comp.checkpoint();
            comp = Composition::new("sess:own", &slots, &[&world]).unwrap();
            comp.coordinator.limits.max_in_flight = 1;
            comp.restore(&saved).unwrap();
        }
        let mut final_receipts = Vec::new();
        for t in 2..=4 {
            let rep = comp
                .step_tick(&mut world, Some(&mut agency), None, &obs, t, 100)
                .unwrap();
            final_receipts.extend(
                rep.final_receipts
                    .iter()
                    .map(|r| (r.operation_id.clone(), r.status, r.code)),
            );
        }
        assert_eq!(
            agency.committed,
            vec![
                "sess:own:tx:1",
                "sess:own:tx:2",
                "sess:own:tx:3",
                "sess:own:tx:4"
            ],
            "{label}"
        );
        for op in ["op:ok", "op:refused", "op:over"] {
            assert_eq!(
                once(&agency, op),
                1,
                "{label}: {op} reaches the agency exactly once: {:?}",
                agency.outcomes
            );
        }
        let told = |op: &str| {
            agency
                .outcomes
                .iter()
                .find(|r| r.operation_id == op)
                .map(|r| (r.status, r.code))
                .unwrap()
        };
        assert_eq!(
            told("op:refused"),
            (Status::Rejected, Some(ErrorCode::NotAuthorised)),
            "{label}"
        );
        assert_eq!(
            told("op:over"),
            (Status::Rejected, Some(ErrorCode::WorkLimitReached)),
            "{label}"
        );
        assert_eq!(told("op:ok").0, Status::Completed, "{label}");
        assert!(
            final_receipts.contains(&(
                "op:refused".into(),
                Status::Rejected,
                Some(ErrorCode::NotAuthorised)
            )),
            "{label}: delivered as a final receipt at a B4: {final_receipts:?}"
        );
        assert!(
            final_receipts.contains(&(
                "op:over".into(),
                Status::Rejected,
                Some(ErrorCode::WorkLimitReached)
            )),
            "{label}: {final_receipts:?}"
        );
        assert!(
            pending_outcomes(&comp).is_empty(),
            "{label}: nothing is left owed: {:?}",
            pending_outcomes(&comp)
        );
        assert_eq!(
            world
                .intents
                .iter()
                .filter(|i| i.operation_id == "op:refused" || i.operation_id == "op:over")
                .count(),
            0,
            "{label}: the refused intents never reach the world"
        );
        assert_eq!(
            world
                .events
                .iter()
                .filter(|e| e.correlation_id.as_deref() == Some("op:ok"))
                .count(),
            1,
            "{label}: op:ok committed once"
        );
    }

    // (b) apply_outcome fails on the second of three receipts at B3: the second is the composition's own refusal, or
    // a receipt of the world's. The first is applied at B3, the other two are owed and applied at the next tick.
    for refused_second in [true, false] {
        let label = format!(
            "apply fails on the second receipt, which is the composition's own {refused_second}"
        );
        let mut world = ExternalWorld::new("ext:world");
        let mut comp = Composition::new("sess:apply", &slots, &[&world]).unwrap();
        comp.register_decision_controller("actor:1", "host:1")
            .unwrap();
        let second = if refused_second {
            act("op:2", "actor:1", None)
        } else {
            act("op:2", "actor:2", None)
        };
        let mut agency = OwedAgency {
            apply_fails_once: BTreeSet::from(["op:2".to_string()]),
            ..Default::default()
        };
        agency.script.insert(
            1,
            vec![
                act("op:1", "actor:2", None),
                second,
                act("op:3", "actor:2", None),
            ],
        );
        let err = comp
            .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ProviderUnavailable, "{label}");
        assert_eq!(
            agency.committed,
            vec!["sess:apply:tx:1"],
            "{label}: the commit stood"
        );
        assert_eq!(
            agency
                .outcomes
                .iter()
                .map(|r| r.operation_id.as_str())
                .collect::<Vec<_>>(),
            vec!["op:1"],
            "{label}"
        );
        assert_eq!(
            pending_outcomes(&comp),
            vec!["op:2", "op:3"],
            "{label}: the receipts not applied are owed"
        );
        let rep = comp
            .step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
            .unwrap();
        assert_eq!(
            rep.final_receipts
                .iter()
                .map(|r| r.operation_id.as_str())
                .collect::<Vec<_>>(),
            vec!["op:2", "op:3"],
            "{label}"
        );
        for op in ["op:1", "op:2", "op:3"] {
            assert_eq!(
                once(&agency, op),
                1,
                "{label}: {op} applied exactly once by the next tick: {:?}",
                agency.outcomes
            );
        }
        let op2 = agency
            .outcomes
            .iter()
            .find(|r| r.operation_id == "op:2")
            .unwrap();
        let expected = if refused_second {
            (Status::Rejected, Some(ErrorCode::NotAuthorised))
        } else {
            (Status::Completed, None)
        };
        assert_eq!((op2.status, op2.code), expected, "{label}");
        assert!(pending_outcomes(&comp).is_empty(), "{label}");
        comp.step_tick(&mut world, Some(&mut agency), None, &obs, 3, 100)
            .unwrap();
        assert_eq!(
            agency.outcomes.len(),
            3,
            "{label}: nothing is applied twice"
        );
    }
}

#[test]
fn nx01_t2_execution_authority_is_judged_by_what_the_intent_writes_and_by_the_actor_whichever_identifier_names_it(
) {
    // NX-01.T2: "An unauthorized or rejected intent does not mutate the world. The caller receives a defined outcome."
    // NEXUS 7: "Register ownership of each mutable field family and operation type ... Separate write authority, read
    // authority, decision authority, and execution authority"; "Persistent beliefs and goals: PWSE, with authorized
    // A-Life updates"; AUTH-006. The execution epoch on an intent says nothing of what it is (a world may carry its own
    // decision lease in that field): the composition judges an intent by the state family its operation type writes,
    // as the shared vocabulary's action signature names it (NEXUS 15). A write of the persistent beliefs or goals the
    // world holds for agency needs decision authority only; any other intent naming an actor, an operation type that
    // declares no scope included, is an action an executor carries out and needs execution authority, epoch or none.
    // The actor is the same whether the intent names it by its agent id or by its world entity, as the host registers
    // the identity.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    for by_entity in [false, true] {
        let label = format!("named by its world entity {by_entity}");
        let name = if by_entity { "entity:1" } else { "actor:1" };
        let mut world = ExternalWorld::new("ext:world");
        let mut comp = Composition::new("sess:kind", &slots, &[&world]).unwrap();
        comp.register_decision_controller("actor:1", "agency:1")
            .unwrap();
        comp.register_decision_controller("actor:2", "host:1")
            .unwrap();
        comp.declare_operations(&operations_vocabulary()).unwrap();
        comp.register_identity("actor:1", "entity:1").unwrap();
        comp.register_identity("actor:2", "entity:2").unwrap();
        let mut executors = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        executors
            .leases
            .grant("actor:1", "executor:default")
            .unwrap();
        // Tick 1: actor:1 is carried out by the agency's own executor; its actions, under an epoch or none, commit.
        let mut agency = ScriptedAgency::default();
        agency.script.insert(
            1,
            vec![
                of_type("op:1a", "example:act", name, None),
                of_type("op:1b", "example:wave", name, Some(1)),
            ],
        );
        let rep = comp
            .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
            .unwrap();
        assert!(
            rep.submitted_receipts
                .iter()
                .all(|r| r.status == Status::Completed),
            "{label}: {:?}",
            rep.submitted_receipts
        );
        // The host takes actor:1's activity over.
        comp.hand_off(
            &mut executors,
            handoff("host:claim:1", "executor:default", "host:view", 1, 2, 1),
        )
        .unwrap();
        // Tick 2: the agency's actions for actor:1 are refused whatever epoch they carry, a declared world action and one
        // whose type declares no scope alike; its belief and goal writes, under the decision lease's epoch or none, go to
        // the world. An intent for actor:2, whose decision controller is host:1, is refused by either name.
        agency.script.insert(
            2,
            vec![
                of_type("op:act", "example:act", name, None),
                of_type("op:act_epoch", "example:act", name, Some(7)),
                of_type("op:wave", "example:wave", name, None),
                of_type("op:belief", "example:set_belief", name, Some(1)),
                of_type("op:goal", "example:set_goal", name, Some(1)),
                of_type("op:belief_bare", "example:set_belief", name, None),
                of_type(
                    "op:other",
                    "example:set_belief",
                    if by_entity { "entity:2" } else { "actor:2" },
                    None,
                ),
            ],
        );
        let (intents_before, events_before) = (world.intents.len(), world.events.len());
        let rep = comp
            .step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
            .unwrap();
        let by_op: BTreeMap<&str, (Status, Option<ErrorCode>)> = rep
            .submitted_receipts
            .iter()
            .map(|r| (r.operation_id.as_str(), (r.status, r.code)))
            .collect();
        for op in ["op:act", "op:act_epoch", "op:wave", "op:other"] {
            assert_eq!(
                by_op[op],
                (Status::Rejected, Some(ErrorCode::NotAuthorised)),
                "{label}: {op} is refused"
            );
        }
        for op in ["op:belief", "op:goal", "op:belief_bare"] {
            assert_eq!(
                by_op[op],
                (Status::Completed, None),
                "{label}: {op} is the agency's decision state, written to the world"
            );
        }
        let reached: Vec<&str> = world.intents[intents_before..]
            .iter()
            .map(|i| i.operation_id.as_str())
            .collect();
        assert_eq!(
            reached,
            vec!["op:belief", "op:goal", "op:belief_bare"],
            "{label}: world.submit is never called for a refused intent"
        );
        assert_eq!(
            world.events.len(),
            events_before + 3,
            "{label}: only the three writes are committed"
        );
        let told: Vec<&str> = agency
            .outcomes
            .iter()
            .filter(|r| r.code == Some(ErrorCode::NotAuthorised))
            .map(|r| r.operation_id.as_str())
            .collect();
        assert_eq!(
            told,
            vec!["op:act", "op:act_epoch", "op:wave", "op:other"],
            "{label}: the agency is told of each refusal once"
        );
        let refused = rep
            .submitted_receipts
            .iter()
            .find(|r| r.operation_id == "op:act")
            .unwrap();
        assert!(
            refused.message.contains("actor:1") && refused.message.contains("host:view"),
            "{label}: the receipt names the actor and who carries it out: {}",
            refused.message
        );
        // Handed back to the agency's own executor, actor:1's actions are the agency's again, by either name.
        comp.hand_off(
            &mut executors,
            handoff("host:release:1", "host:view", "executor:default", 2, 3, 1),
        )
        .unwrap();
        agency
            .script
            .insert(3, vec![of_type("op:3", "example:act", name, None)]);
        let rep = comp
            .step_tick(&mut world, Some(&mut agency), None, &obs, 3, 100)
            .unwrap();
        assert_eq!(
            rep.submitted_receipts[0].status,
            Status::Completed,
            "{label}"
        );
    }

    // Without the operations declared, the composition cannot tell a write from an action: every intent naming an actor
    // handed to another executor is taken as an action and refused (it fails closed).
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:undeclared", &slots, &[&world]).unwrap();
    comp.register_decision_controller("actor:1", "agency:1")
        .unwrap();
    let mut executors = HandoffAgency {
        leases: LeaseManager::new(),
        checkpoints: Vec::new(),
        supports: 1,
    };
    executors
        .leases
        .grant("actor:1", "executor:default")
        .unwrap();
    comp.hand_off(
        &mut executors,
        handoff("host:claim:1", "executor:default", "host:view", 1, 2, 1),
    )
    .unwrap();
    let mut agency = ScriptedAgency::default();
    agency.script.insert(
        1,
        vec![of_type("op:b", "example:set_belief", "actor:1", None)],
    );
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap();
    assert_eq!(
        (
            rep.submitted_receipts[0].status,
            rep.submitted_receipts[0].code
        ),
        (Status::Rejected, Some(ErrorCode::NotAuthorised))
    );
    assert!(world.intents.is_empty());

    // One identity per actor and per entity.
    let mut comp = Composition::new("sess:ids", &slots, &[&world]).unwrap();
    comp.register_identity("actor:1", "entity:1").unwrap();
    comp.register_identity("actor:1", "entity:1").unwrap();
    assert_eq!(
        comp.register_identity("actor:1", "entity:9")
            .unwrap_err()
            .code,
        ErrorCode::DuplicateConflict
    );
    assert_eq!(
        comp.register_identity("actor:9", "entity:1")
            .unwrap_err()
            .code,
        ErrorCode::DuplicateConflict
    );
    assert_eq!(
        comp.register_identity("", "entity:3").unwrap_err().code,
        ErrorCode::InvalidSchema
    );
}

#[test]
fn nx01_t2_the_identities_and_operation_scopes_b3_fences_by_survive_the_coordinator_checkpoint() {
    // NX-01.T2: "An unauthorized or rejected intent does not mutate the world. The caller receives a defined outcome";
    // GEN-05: restoration causes no unauthorized change; NEXUS 18: "On restore ... restore cursors and barriers, then
    // enable dispatch". What B3 judges an intent by (the actor whichever identifier names it, and the families each
    // operation type writes) is kept in the coordinator's checkpoint with the hand-over it fences, so a restored
    // composition, whose host registers and declares nothing again, refuses the same action and lets the same write
    // through.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:ids", &slots, &[&world]).unwrap();
    comp.register_decision_controller("actor:1", "agency:1")
        .unwrap();
    comp.declare_operations(&operations_vocabulary()).unwrap();
    comp.register_identity("actor:1", "entity:1").unwrap();
    let mut executors = HandoffAgency {
        leases: LeaseManager::new(),
        checkpoints: Vec::new(),
        supports: 1,
    };
    executors
        .leases
        .grant("actor:1", "executor:default")
        .unwrap();
    comp.hand_off(
        &mut executors,
        handoff("host:claim:1", "executor:default", "host:view", 1, 2, 1),
    )
    .unwrap();
    let mut agency = ScriptedAgency::default();
    agency.script.insert(
        1,
        vec![of_type("op:before", "example:act", "entity:1", None)],
    );
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap();
    assert_eq!(
        (
            rep.submitted_receipts[0].status,
            rep.submitted_receipts[0].code
        ),
        (Status::Rejected, Some(ErrorCode::NotAuthorised)),
        "refused before the checkpoint"
    );

    let saved = comp.checkpoint();
    let payload = saved.get("payload").expect("a component's payload");
    assert_eq!(
        payload
            .get("identities")
            .and_then(|i| i.get("entity:1"))
            .and_then(Value::as_str),
        Some("actor:1"),
        "the identity map is in the checkpoint"
    );
    assert_eq!(
        payload
            .get("operation_scopes")
            .and_then(|o| o.get("example:set_belief")),
        Some(&Value::List(vec![family::BELIEFS.into()])),
        "the operation scopes are in the checkpoint"
    );

    // Restored into a new composition: nothing is registered or declared again.
    let mut restored = Composition::new("sess:ids", &slots, &[&world]).unwrap();
    restored.restore(&saved).unwrap();
    agency.script.insert(
        2,
        vec![
            of_type("op:after_entity", "example:act", "entity:1", None),
            of_type("op:after_id", "example:act", "actor:1", Some(2)),
            of_type("op:belief", "example:set_belief", "entity:1", None),
        ],
    );
    let intents_before = world.intents.len();
    let rep = restored
        .step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
        .unwrap();
    let by_op: BTreeMap<&str, (Status, Option<ErrorCode>)> = rep
        .submitted_receipts
        .iter()
        .map(|r| (r.operation_id.as_str(), (r.status, r.code)))
        .collect();
    assert_eq!(
        by_op["op:after_entity"],
        (Status::Rejected, Some(ErrorCode::NotAuthorised)),
        "the action naming the world entity is refused after the restore"
    );
    assert_eq!(
        by_op["op:after_id"],
        (Status::Rejected, Some(ErrorCode::NotAuthorised))
    );
    assert_eq!(
        by_op["op:belief"],
        (Status::Completed, None),
        "the belief write, a declared write of decision state, still reaches the world"
    );
    assert_eq!(
        world.intents[intents_before..]
            .iter()
            .map(|i| i.operation_id.as_str())
            .collect::<Vec<_>>(),
        vec!["op:belief"],
        "world.submit is never called for the actions"
    );
    assert!(
        world.status("op:after_entity").is_err(),
        "the world holds no record of the refused action"
    );
    assert!(
        agency.outcomes.iter().any(
            |r| r.operation_id == "op:after_entity" && r.code == Some(ErrorCode::NotAuthorised)
        ),
        "the agency is told"
    );

    // Registering the same again after a restore changes nothing; another pair is refused as before.
    restored.register_identity("actor:1", "entity:1").unwrap();
    assert_eq!(
        restored
            .register_identity("actor:2", "entity:1")
            .unwrap_err()
            .code,
        ErrorCode::DuplicateConflict,
        "the restored identity map holds entity:1"
    );
}

// ------------------------------------------------------------------------------------------- NEXUS 14: direct execution

/// A request of `graph` asking for `action` and naming `actor`, as a narrative lists it at B6.
fn graph_request(request_id: &str, graph: &str, action: &str, actor: &str) -> Value {
    Value::map([
        ("request_id", request_id.into()),
        ("target_adapter", "world".into()),
        ("action_type", action.into()),
        ("actor_id", actor.into()),
        ("graph_id", graph.into()),
        ("parameters", Value::map([("actor_id", actor.into())])),
    ])
}

/// The shared vocabulary of a project whose narrative graph `graph:gallows` carries out `example:hang` for `actor:1`
/// itself: an `authority_scope` the content owns that assigns that execution authority (NEXUS 14: "Direct execution
/// requires assigned authority and an executor"), beside the world's action signatures.
fn direct_execution_vocabulary(definition: Value) -> nexus::Vocabulary {
    let mut v = operations_vocabulary();
    for action in ["example:hang", "example:deliver"] {
        v.define(
            nexus::Symbol::new(
                nexus::SymbolKind::Action,
                action,
                "example:world",
                "1",
                Value::map([("authority", family::ENTITIES.into())]),
            )
            .unwrap(),
        )
        .unwrap();
    }
    v.define(
        nexus::Symbol::new(
            nexus::SymbolKind::AuthorityScope,
            "example:gallows_hanging",
            "example:story",
            "1",
            definition,
        )
        .unwrap(),
    )
    .unwrap();
    v
}

fn gallows_grant() -> Value {
    Value::map([
        ("authority", "execution".into()),
        ("holder", "graph:gallows".into()),
        ("operations", Value::List(vec!["example:hang".into()])),
        ("actors", Value::List(vec!["actor:1".into()])),
    ])
}

/// One tick of a composition whose narrative lists `requests`; returns the report, who the agency was asked about, and
/// the intents the world was sent.
fn route_once(
    comp: &mut Composition,
    requests: Vec<Value>,
) -> (TickReport, Vec<String>, Vec<Intent>) {
    let mut world = ExternalWorld::new("ext:world");
    let mut agency = AnsweringAgency {
        answers: BTreeMap::new(),
        asked: Vec::new(),
    };
    let mut narrative = AskingNarrative {
        requests,
        inputs: Vec::new(),
    };
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &Observer::unrestricted("coord"),
            1,
            100,
        )
        .unwrap();
    (rep, agency.asked, world.intents)
}

#[test]
fn nexus14_a_graph_assigned_execution_authority_by_content_or_by_the_host_executes_directly_and_nothing_else_does(
) {
    // NEXUS 14: "Register four intervention classes: observe, establish opportunity, request motivation, and direct
    // execution ... Direct execution requires assigned authority and an executor. A CNG request shall not override agent
    // decisions implicitly." NEXUS 7: "Register ownership of each mutable field family and operation type ... Separate
    // write authority, read authority, decision authority, and execution authority." The assignment is a grant in the
    // one authority map: execution authority over an operation type, for an actor (or for any actor), held by a graph.
    // Content declares it in the shared vocabulary (an `authority_scope` with `authority`, `holder`, `operations`,
    // `actors`, read by `declare_operations`); a host declares it with `assign_execution_authority`. A request of that
    // graph for that operation naming that actor goes straight to the world, the executor; every other request naming
    // an actor is still put to the actor's decision authority.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let requests = || {
        vec![
            graph_request("req:hang", "graph:gallows", "example:hang", "actor:1"),
            graph_request("req:other_graph", "graph:other", "example:hang", "actor:1"),
            graph_request(
                "req:other_action",
                "graph:gallows",
                "example:deliver",
                "actor:1",
            ),
            graph_request(
                "req:other_actor",
                "graph:gallows",
                "example:hang",
                "actor:2",
            ),
        ]
    };
    let sent = |intents: &[Intent]| {
        intents
            .iter()
            .map(|i| i.operation_id.clone())
            .collect::<Vec<_>>()
    };

    // Nothing assigned: every request is a motivation request, refused by an agency that takes none up, and nothing
    // reaches the world (the behaviour Corvasse's weekly request met).
    let mut comp =
        Composition::new("sess:none", &slots, &[&ExternalWorld::new("ext:world")]).unwrap();
    comp.declare_operations(&direct_execution_vocabulary(Value::map([])))
        .unwrap();
    let (rep, asked, intents) = route_once(&mut comp, requests());
    assert_eq!(
        asked.len(),
        4,
        "every request naming an actor is asked: {asked:?}"
    );
    assert!(intents.is_empty());
    assert_eq!(
        routing(&rep, "req:hang"),
        "refused:NO_DECISION_HANDLER".into()
    );

    // Content assigns it: the graph's request for that operation and actor goes to the world; the others are asked.
    let content = |session: &str| {
        let mut comp =
            Composition::new(session, &slots, &[&ExternalWorld::new("ext:world")]).unwrap();
        comp.declare_operations(&direct_execution_vocabulary(gallows_grant()))
            .unwrap();
        comp
    };
    let mut comp = content("sess:content");
    assert_eq!(
        comp.ownership
            .owner("example:hang", Authority::Execution, Some("actor:1")),
        Some("graph:gallows"),
        "a grant in the one authority map"
    );
    let (rep, asked, intents) = route_once(&mut comp, requests());
    assert_eq!(
        asked,
        vec![
            "req:other_graph".to_string(),
            "req:other_action".to_string(),
            "req:other_actor".to_string()
        ],
        "only the assigned graph's operation for that actor is not asked"
    );
    assert_eq!(
        sent(&intents),
        vec!["sess:content:request:req:hang".to_string()],
        "and only it reaches the world"
    );
    let hang = &intents[0];
    assert_eq!(
        (
            hang.action_type.as_str(),
            hang.actor_ref.as_deref(),
            hang.issuer_id.as_str()
        ),
        ("example:hang", Some("actor:1"), "sess:content:narrative")
    );
    assert_eq!(routing(&rep, "req:hang"), "completed".into());
    assert_eq!(
        routing(&rep, "req:other_graph"),
        "refused:NO_DECISION_HANDLER".into()
    );

    // The assignment is in the coordinator's checkpoint, as the authority map is: a restored composition that declares
    // nothing again routes the same.
    let saved = comp.checkpoint();
    let mut restored =
        Composition::new("sess:content", &slots, &[&ExternalWorld::new("ext:world")]).unwrap();
    restored.restore(&saved).unwrap();
    let (_, asked, intents) = route_once(
        &mut restored,
        vec![graph_request(
            "req:hang:2",
            "graph:gallows",
            "example:hang",
            "actor:1",
        )],
    );
    assert!(asked.is_empty(), "{asked:?}");
    assert_eq!(
        sent(&intents),
        vec!["sess:content:request:req:hang:2".to_string()]
    );

    // Content that names no actors assigns the operation for whoever the request names.
    let mut any_actor = gallows_grant();
    if let Value::Map(m) = &mut any_actor {
        m.remove("actors");
    }
    let mut comp =
        Composition::new("sess:any", &slots, &[&ExternalWorld::new("ext:world")]).unwrap();
    comp.declare_operations(&direct_execution_vocabulary(any_actor))
        .unwrap();
    let (_, asked, intents) = route_once(&mut comp, requests());
    assert_eq!(
        asked,
        vec![
            "req:other_graph".to_string(),
            "req:other_action".to_string()
        ]
    );
    assert_eq!(
        sent(&intents),
        vec![
            "sess:any:request:req:hang".to_string(),
            "sess:any:request:req:other_actor".to_string()
        ]
    );

    // The host assigns it, and releases it.
    let mut comp =
        Composition::new("sess:host", &slots, &[&ExternalWorld::new("ext:world")]).unwrap();
    comp.assign_execution_authority("example:hang", Some("actor:1"), "graph:gallows")
        .unwrap();
    comp.assign_execution_authority("example:hang", Some("actor:1"), "graph:gallows")
        .unwrap();
    let (_, asked, intents) = route_once(&mut comp, requests());
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert_eq!(
        sent(&intents),
        vec!["sess:host:request:req:hang".to_string()]
    );
    assert_eq!(
        comp.release_execution_authority("example:hang", Some("actor:1"))
            .unwrap(),
        Some("graph:gallows".to_string())
    );
    let (_, asked, intents) = route_once(
        &mut comp,
        vec![graph_request(
            "req:hang:3",
            "graph:gallows",
            "example:hang",
            "actor:1",
        )],
    );
    assert_eq!(
        (asked.len(), intents.len()),
        (1, 0),
        "released: the request is asked again and sent nowhere"
    );
    assert_eq!(
        comp.release_execution_authority("example:hang", Some("actor:1"))
            .unwrap_err()
            .code,
        ErrorCode::UnknownReference
    );

    // One holder per operation and actor (AUTH-005, I-05); a state family is not an operation type (an actor's whole
    // execution authority moves by a hand-over, NEXUS 13); every name is given.
    let mut comp = content("sess:refusals");
    assert_eq!(
        comp.assign_execution_authority("example:hang", Some("actor:1"), "graph:other")
            .unwrap_err()
            .code,
        ErrorCode::DuplicateConflict
    );
    assert_eq!(
        comp.assign_execution_authority("example:hang", None, "graph:other")
            .unwrap_err()
            .code,
        ErrorCode::DuplicateConflict,
        "any actor overlaps actor:1"
    );
    assert_eq!(
        comp.assign_execution_authority(family::DECISIONS, Some("actor:1"), "graph:other")
            .unwrap_err()
            .code,
        ErrorCode::InvalidSchema
    );
    assert_eq!(
        comp.assign_execution_authority("", Some("actor:1"), "graph:other")
            .unwrap_err()
            .code,
        ErrorCode::InvalidSchema
    );
    assert_eq!(
        comp.assign_execution_authority("example:hang", Some("actor:1"), "")
            .unwrap_err()
            .code,
        ErrorCode::InvalidSchema
    );
    assert_eq!(
        comp.ownership
            .owner("example:hang", Authority::Execution, Some("actor:1")),
        Some("graph:gallows"),
        "a refusal changes nothing"
    );

    // Content that declares it wrongly is refused with nothing declared: an operation the vocabulary does not define,
    // another authority than execution, no operations, a holder that is not a name.
    for (field, bad, code) in [
        (
            "operations",
            Value::List(vec!["example:unknown".into()]),
            ErrorCode::UnknownReference,
        ),
        ("authority", "decision".into(), ErrorCode::InvalidSchema),
        ("operations", Value::List(vec![]), ErrorCode::InvalidSchema),
        ("holder", 3.into(), ErrorCode::InvalidSchema),
    ] {
        let mut def = gallows_grant();
        if let Value::Map(m) = &mut def {
            m.insert(field.into(), bad.clone());
        }
        let mut comp =
            Composition::new("sess:bad", &slots, &[&ExternalWorld::new("ext:world")]).unwrap();
        let e = comp
            .declare_operations(&direct_execution_vocabulary(def))
            .unwrap_err();
        assert_eq!(e.code, code, "{field} = {bad:?}: {e:?}");
        assert!(
            comp.ownership
                .grants()
                .all(|g| g.authority != Authority::Execution),
            "nothing declared for {field}"
        );
        let (_, asked, _) = route_once(
            &mut comp,
            vec![graph_request(
                "req:hang",
                "graph:gallows",
                "example:hang",
                "actor:1",
            )],
        );
        assert_eq!(asked.len(), 1);
    }
    // Two pieces of content that assign one operation for one actor to two graphs are refused.
    let mut v = direct_execution_vocabulary(gallows_grant());
    let mut rival = gallows_grant();
    if let Value::Map(m) = &mut rival {
        m.insert("holder".into(), "graph:rival".into());
    }
    v.define(
        nexus::Symbol::new(
            nexus::SymbolKind::AuthorityScope,
            "example:rival_hanging",
            "example:story",
            "1",
            rival,
        )
        .unwrap(),
    )
    .unwrap();
    let mut comp =
        Composition::new("sess:rival", &slots, &[&ExternalWorld::new("ext:world")]).unwrap();
    assert_eq!(
        comp.declare_operations(&v).unwrap_err().code,
        ErrorCode::DuplicateConflict
    );
    assert!(
        comp.ownership
            .grants()
            .all(|g| g.authority != Authority::Execution),
        "nothing declared"
    );
}

#[test]
fn nexus14_while_a_graph_holds_an_operation_for_an_actor_the_agency_s_own_intent_of_it_is_refused_and_its_others_are_not(
) {
    // AUTH-001 ("Only the owner shall commit a mutation"), AUTH-005 (one controller per agent and scope), NEXUS 7
    // (execution authority registered per operation type): the execution authority a graph holds over an operation for an
    // actor is its own; the agency's intent of that operation for that actor is refused NOT_AUTHORISED at B3 without
    // `world.submit`, by agent id or world entity, while the actor's other actions and its belief writes are the
    // agency's as before (the graph has not taken the actor over).
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let mut world = ExternalWorld::new("ext:world");
    let mut comp = Composition::new("sess:fence", &slots, &[&world]).unwrap();
    comp.register_decision_controller("actor:1", "agency:1")
        .unwrap();
    comp.declare_operations(&direct_execution_vocabulary(gallows_grant()))
        .unwrap();
    comp.register_identity("actor:1", "entity:1").unwrap();
    let mut agency = ScriptedAgency::default();
    agency.script.insert(
        1,
        vec![
            of_type("op:hang", "example:hang", "actor:1", Some(1)),
            of_type("op:hang_entity", "example:hang", "entity:1", None),
            of_type("op:act", "example:act", "actor:1", Some(1)),
            of_type("op:belief", "example:set_belief", "actor:1", None),
            of_type("op:hang_other", "example:hang", "actor:2", None),
        ],
    );
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap();
    let by_op: BTreeMap<&str, (Status, Option<ErrorCode>)> = rep
        .submitted_receipts
        .iter()
        .map(|r| (r.operation_id.as_str(), (r.status, r.code)))
        .collect();
    assert_eq!(
        by_op["op:hang"],
        (Status::Rejected, Some(ErrorCode::NotAuthorised))
    );
    assert_eq!(
        by_op["op:hang_entity"],
        (Status::Rejected, Some(ErrorCode::NotAuthorised))
    );
    assert!(
        rep.submitted_receipts
            .iter()
            .find(|r| r.operation_id == "op:hang")
            .unwrap()
            .message
            .contains("graph:gallows"),
        "the receipt names the holder"
    );
    assert_eq!(by_op["op:act"], (Status::Completed, None));
    assert_eq!(by_op["op:belief"], (Status::Completed, None));
    assert_eq!(
        by_op["op:hang_other"],
        (Status::Completed, None),
        "actor:2's is not the graph's"
    );
    assert_eq!(
        world
            .intents
            .iter()
            .map(|i| i.operation_id.as_str())
            .collect::<Vec<_>>(),
        vec!["op:act", "op:belief", "op:hang_other"]
    );
}

#[test]
fn nexus14_an_assignment_for_either_of_an_actor_s_names_fences_and_routes_by_both() {
    // NX-01.T2: "An unauthorized or rejected intent does not mutate the world. The caller receives a defined outcome."
    // AUTH-005: one controller per agent and scope; NEXUS 7 ("Register ownership of each mutable field family and
    // operation type ... Separate ... decision authority, and execution authority"); NEXUS 13 ("Preserve entity
    // identity"); NEXUS 14 ("Direct execution requires assigned authority and an executor"). An actor goes by two names,
    // its agent id and its world entity (`register_identity`). Content names an actor in an assignment by its world
    // entity (`individual:jessen`), the agency names it by its agent id. Whichever name the assignment is keyed by, and
    // whether it was made by the host or by content, before or after the identity was registered, or before a checkpoint
    // the composition was restored from: the agency's intent of the operation is refused NOT_AUTHORISED by either name
    // and never reaches the world, and the holder graph's request naming the actor by either name is executed directly.
    #[derive(Clone, Copy, Debug)]
    enum By {
        Host,
        Content,
    }
    let b3_slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        agency: Some("agency:1".into()),
        ..Slots::default()
    };
    let b6_slots = Slots {
        narrative: Some("narrative:1".into()),
        ..b3_slots.clone()
    };
    let build = |session: &str, slots: &Slots, key: &str, by: By, identity_first: bool| {
        let mut comp =
            Composition::new(session, slots, &[&ExternalWorld::new("ext:world")]).unwrap();
        comp.register_decision_controller("actor:1", "agency:1")
            .unwrap();
        if identity_first {
            comp.register_identity("actor:1", "entity:1").unwrap();
        }
        match by {
            By::Content => {
                let mut grant = gallows_grant();
                if let Value::Map(m) = &mut grant {
                    m.insert("actors".into(), Value::List(vec![key.into()]));
                }
                comp.declare_operations(&direct_execution_vocabulary(grant))
                    .unwrap();
            }
            By::Host => {
                comp.declare_operations(&direct_execution_vocabulary(Value::map([])))
                    .unwrap();
                comp.assign_execution_authority("example:hang", Some(key), "graph:gallows")
                    .unwrap();
            }
        }
        if !identity_first {
            comp.register_identity("actor:1", "entity:1").unwrap();
        }
        comp
    };
    let restored = |comp: &Composition, session: &str, slots: &Slots| {
        let saved = comp.checkpoint();
        let mut fresh =
            Composition::new(session, slots, &[&ExternalWorld::new("ext:world")]).unwrap();
        fresh.restore(&saved).unwrap();
        fresh
    };
    // B3: the agency's intents of the assigned operation, by either name, are refused; its other action is not.
    let fence = |mut comp: Composition, case: &str| {
        let mut world = ExternalWorld::new("ext:world");
        let mut agency = ScriptedAgency::default();
        agency.script.insert(
            1,
            vec![
                of_type("op:hang_by_id", "example:hang", "actor:1", None),
                of_type("op:hang_by_entity", "example:hang", "entity:1", None),
                of_type("op:other", "example:act", "actor:1", None),
            ],
        );
        let rep = comp
            .step_tick(
                &mut world,
                Some(&mut agency),
                None,
                &Observer::unrestricted("coord"),
                1,
                100,
            )
            .unwrap();
        let by_op: BTreeMap<&str, (Status, Option<ErrorCode>)> = rep
            .submitted_receipts
            .iter()
            .map(|r| (r.operation_id.as_str(), (r.status, r.code)))
            .collect();
        assert_eq!(
            by_op["op:hang_by_id"],
            (Status::Rejected, Some(ErrorCode::NotAuthorised)),
            "{case}: the intent naming the agent id"
        );
        assert_eq!(
            by_op["op:hang_by_entity"],
            (Status::Rejected, Some(ErrorCode::NotAuthorised)),
            "{case}: the intent naming the world entity"
        );
        assert!(
            rep.submitted_receipts
                .iter()
                .filter(|r| r.operation_id.starts_with("op:hang"))
                .all(|r| r.message.contains("graph:gallows")),
            "{case}: each refusal names the holder"
        );
        assert_eq!(
            by_op["op:other"],
            (Status::Completed, None),
            "{case}: the actor's other action stays the agency's"
        );
        assert_eq!(
            world
                .intents
                .iter()
                .map(|i| i.operation_id.as_str())
                .collect::<Vec<_>>(),
            vec!["op:other"],
            "{case}: world.submit is never called for the refused"
        );
        assert!(
            world.status("op:hang_by_id").is_err() && world.status("op:hang_by_entity").is_err(),
            "{case}: the world holds no record of them"
        );
        assert!(
            agency
                .outcomes
                .iter()
                .filter(|r| r.code == Some(ErrorCode::NotAuthorised))
                .map(|r| r.operation_id.as_str())
                .collect::<BTreeSet<_>>()
                == BTreeSet::from(["op:hang_by_id", "op:hang_by_entity"]),
            "{case}: the agency is told of both refusals"
        );
    };
    // B6: the holder graph's requests naming the actor by either name go to the world; another graph's is asked.
    let route = |mut comp: Composition, session: &str, case: &str| {
        let (rep, asked, intents) = route_once(
            &mut comp,
            vec![
                graph_request("req:by_id", "graph:gallows", "example:hang", "actor:1"),
                graph_request("req:by_entity", "graph:gallows", "example:hang", "entity:1"),
                graph_request("req:other_graph", "graph:other", "example:hang", "actor:1"),
            ],
        );
        assert_eq!(
            asked,
            vec!["req:other_graph".to_string()],
            "{case}: only another graph's request is put to the decision authority"
        );
        assert_eq!(
            intents
                .iter()
                .map(|i| i.operation_id.clone())
                .collect::<Vec<_>>(),
            vec![
                format!("{session}:request:req:by_id"),
                format!("{session}:request:req:by_entity")
            ],
            "{case}: both of the holder's requests are executed directly"
        );
        assert_eq!(
            (routing(&rep, "req:by_id"), routing(&rep, "req:by_entity")),
            ("completed".into(), "completed".into()),
            "{case}"
        );
        assert_eq!(
            routing(&rep, "req:other_graph"),
            "refused:NO_DECISION_HANDLER".into(),
            "{case}"
        );
    };
    for key in ["entity:1", "actor:1"] {
        for by in [By::Host, By::Content] {
            for identity_first in [true, false] {
                let case = format!(
                    "assignment for {key} by {by:?}, identity registered {}",
                    if identity_first { "first" } else { "after" }
                );
                fence(build("sess:b3", &b3_slots, key, by, identity_first), &case);
                route(
                    build("sess:b6", &b6_slots, key, by, identity_first),
                    "sess:b6",
                    &case,
                );
                let restored_case = format!("{case}, after a checkpoint restore");
                fence(
                    restored(
                        &build("sess:b3", &b3_slots, key, by, identity_first),
                        "sess:b3",
                        &b3_slots,
                    ),
                    &restored_case,
                );
                route(
                    restored(
                        &build("sess:b6", &b6_slots, key, by, identity_first),
                        "sess:b6",
                        &b6_slots,
                    ),
                    "sess:b6",
                    &restored_case,
                );
            }
        }
    }

    // One holder per operation and actor, whichever name each assignment uses (AUTH-005, I-05): two holders of one
    // operation for one actor by its two names are refused, by the host, by content, and by an identity that would join
    // them; a refusal changes nothing.
    let mut comp = build("sess:clash", &b3_slots, "entity:1", By::Host, true);
    assert_eq!(
        comp.assign_execution_authority("example:hang", Some("actor:1"), "graph:rival")
            .unwrap_err()
            .code,
        ErrorCode::DuplicateConflict,
        "the host, by the other name"
    );
    assert_eq!(
        comp.ownership
            .owner("example:hang", Authority::Execution, Some("actor:1")),
        None,
        "nothing registered for actor:1"
    );
    let mut rival = gallows_grant();
    if let Value::Map(m) = &mut rival {
        m.insert("holder".into(), "graph:rival".into());
    }
    assert_eq!(
        comp.declare_operations(&direct_execution_vocabulary(rival))
            .unwrap_err()
            .code,
        ErrorCode::DuplicateConflict,
        "content, by the other name"
    );
    assert_eq!(
        comp.ownership
            .owner("example:hang", Authority::Execution, Some("actor:1")),
        None,
        "nothing declared"
    );
    comp.assign_execution_authority("example:hang", Some("actor:1"), "graph:gallows")
        .unwrap();
    let mut comp =
        Composition::new("sess:join", &b3_slots, &[&ExternalWorld::new("ext:world")]).unwrap();
    comp.assign_execution_authority("example:hang", Some("entity:1"), "graph:gallows")
        .unwrap();
    comp.assign_execution_authority("example:hang", Some("actor:1"), "graph:rival")
        .unwrap();
    assert_eq!(
        comp.register_identity("actor:1", "entity:1")
            .unwrap_err()
            .code,
        ErrorCode::DuplicateConflict,
        "an identity that joins two holders of one operation"
    );
    assert!(
        comp.register_identity("actor:2", "entity:2").is_ok(),
        "another identity is not refused"
    );
    fence_refusal_left_nothing(&comp);
}

/// After `register_identity` refused to join two holders, `entity:1` is no actor's: the map holds only `entity:2`.
fn fence_refusal_left_nothing(comp: &Composition) {
    let saved = comp.checkpoint();
    let ids = saved
        .get("payload")
        .and_then(|p| p.get("identities"))
        .cloned()
        .unwrap_or(Value::Null);
    assert_eq!(
        ids,
        Value::map([("entity:2", "actor:2".into())]),
        "the refused identity is not registered"
    );
}

/// A contract-only stand-in world that fences commands by decision lease exactly as EDICT does (ED-A020; NEXUS §7,
/// §9, I-14): one active lease per actor (whole-actor) plus explicit disjoint operation partitions registered through
/// `core:register_decision_provider {scope, provider, operations?}` and revoked through
/// `core:revoke_decision_provider {scope, provider, operations?}`. Commands are fenced both on admission (`submit`) and
/// again at commit (`advance_to`), refusing any unepoch'd command from a non-holder and any stale or revoked epoch.
#[derive(Clone, Debug)]
struct FencedWorld {
    id: String,
    tick: Tick,
    rev: u64,
    individuals: BTreeSet<String>,
    schemas: Vec<String>,
    decision_leases: LeaseManager,
    events: Vec<Event>,
    receipts: BTreeMap<String, Receipt>,
    queued: Vec<Intent>,
    registrations: Vec<Intent>,
    revocations: Vec<Intent>,
    admitted: Vec<Intent>,
    committed: Vec<Intent>,
    /// Optional fault injection: fail `core:revoke_decision_provider` for matching scope (or any scope when `""`) with
    /// this error code (`Some((scope_filter, ErrorCode))`).
    fail_revoke: Option<(String, ErrorCode)>,
    /// Optional fault injection: fail `core:register_decision_provider` with this error code.
    fail_register: Option<ErrorCode>,
    /// Optional fault injection: fail `submit` of ordinary intents with this error code.
    fail_submit: Option<ErrorCode>,
    /// Optional fault injection: fail `advance_to` with this error code.
    fail_advance: Option<ErrorCode>,
}

impl FencedWorld {
    fn new(id: &str, individuals: &[&str], schemas: &[&str]) -> Self {
        let mut all_schemas: Vec<String> = vec![
            nexus::contract::REGISTER_DECISION_PROVIDER_ACTION.into(),
            nexus::contract::REVOKE_DECISION_PROVIDER_ACTION.into(),
        ];
        for s in schemas {
            if !all_schemas.iter().any(|x| x == s) {
                all_schemas.push((*s).into());
            }
        }
        FencedWorld {
            id: id.into(),
            tick: 0,
            rev: 0,
            individuals: individuals.iter().map(|s| (*s).into()).collect(),
            schemas: all_schemas,
            decision_leases: LeaseManager::new(),
            events: Vec::new(),
            receipts: BTreeMap::new(),
            queued: Vec::new(),
            registrations: Vec::new(),
            revocations: Vec::new(),
            admitted: Vec::new(),
            committed: Vec::new(),
            fail_revoke: None,
            fail_register: None,
            fail_submit: None,
            fail_advance: None,
        }
    }

    fn frontier(&self) -> Frontier {
        Frontier {
            revision: Revision(format!("r{}", self.rev)),
            cursor: self.events.len() as u64,
            tick: self.tick,
        }
    }

    fn lease_fence(&self, intent: &Intent) -> Result<()> {
        let Some(actor) = intent.actor_ref.as_deref() else {
            return Ok(());
        };
        let Some(lease) = self.decision_leases.effective(actor, &intent.action_type) else {
            return Ok(());
        };
        match intent.execution_epoch {
            Some(epoch) => self.decision_leases.validate(&lease.scope, &intent.issuer_id, epoch),
            None if lease.active && lease.holder != intent.issuer_id => Err(NexusError::new(
                ErrorCode::NotAuthorised,
                format!("{} is decided by {} at epoch {}; a command for it from {} carries no execution epoch", lease.scope, lease.holder, lease.epoch, intent.issuer_id),
            )),
            None => Ok(()),
        }
    }

    fn parse_ops(params: &Value) -> Result<Option<Vec<String>>> {
        match params.get("operations") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::List(l))
                if !l.is_empty() && l.iter().all(|v| v.as_str().is_some_and(|s| !s.is_empty())) =>
            {
                Ok(Some(
                    l.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect(),
                ))
            }
            Some(_) => Err(NexusError::new(
                ErrorCode::InvalidSchema,
                "operations must be a non-empty list of operation names",
            )),
        }
    }

    fn register_decision_provider_cmd(&mut self, intent: &Intent) -> Result<Receipt> {
        let scope = intent
            .parameters
            .get("scope")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "missing scope"))?
            .to_string();
        let provider = intent
            .parameters
            .get("provider")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "missing provider"))?
            .to_string();
        let ops = Self::parse_ops(&intent.parameters)?;
        if !self.individuals.contains(&scope) {
            return Err(NexusError::new(
                ErrorCode::UnknownReference,
                format!("{scope} is not an individual of this world"),
            ));
        }
        self.registrations.push(intent.clone());
        match ops {
            None => match self.decision_leases.current(&scope).cloned() {
                Some(l) if l.active && l.holder == provider => {
                    let mut r = Receipt::new(&intent.operation_id, Status::Completed);
                    r.authority_revision = Some(format!("epoch:{}", l.epoch));
                    Ok(r)
                }
                Some(l) if l.active => Err(NexusError::new(
                    ErrorCode::DuplicateConflict,
                    format!("{scope} is decided by {} at epoch {}", l.holder, l.epoch),
                )),
                _ => {
                    let lease = self.decision_leases.grant(&scope, &provider)?;
                    let mut r = Receipt::new(&intent.operation_id, Status::Completed);
                    r.authority_revision = Some(format!("epoch:{}", lease.epoch));
                    Ok(r)
                }
            },
            Some(operations) => {
                for op in &operations {
                    LeaseManager::scoped_key(&scope, op)?;
                    if let Some(l) = self.decision_leases.current_scoped(&scope, op) {
                        if l.active && l.holder != provider {
                            return Err(NexusError::new(
                                ErrorCode::DuplicateConflict,
                                format!(
                                    "{} is decided by {} at epoch {}",
                                    l.scope, l.holder, l.epoch
                                ),
                            ));
                        }
                    }
                }
                let mut epochs = BTreeMap::new();
                for op in &operations {
                    let epoch = match self.decision_leases.current_scoped(&scope, op).cloned() {
                        Some(l) if l.active && l.holder == provider => l.epoch,
                        _ => {
                            self.decision_leases
                                .grant_scoped(&scope, op, &provider)?
                                .epoch
                        }
                    };
                    epochs.insert(op.into(), Value::from(epoch as i64));
                }
                let mut r = Receipt::new(&intent.operation_id, Status::Completed);
                let distinct: BTreeSet<i64> = epochs.values().filter_map(Value::as_int).collect();
                if distinct.len() == 1 {
                    r.authority_revision =
                        Some(format!("epoch:{}", distinct.into_iter().next().unwrap()));
                }
                r.details = Value::map([("epochs", Value::Map(epochs.into()))]);
                Ok(r)
            }
        }
    }

    fn revoke_decision_provider_cmd(&mut self, intent: &Intent) -> Result<Receipt> {
        let scope = intent
            .parameters
            .get("scope")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "missing scope"))?
            .to_string();
        let provider = intent
            .parameters
            .get("provider")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "missing provider"))?
            .to_string();
        let ops = Self::parse_ops(&intent.parameters)?;
        self.revocations.push(intent.clone());
        match ops {
            None => {
                match self.decision_leases.current(&scope) {
                    Some(l) if l.active && l.holder == provider => {}
                    Some(l) if l.active => {
                        return Err(NexusError::new(
                            ErrorCode::NotAuthorised,
                            format!("{scope} is held by {}, not {provider}", l.holder),
                        ))
                    }
                    _ => {
                        return Err(NexusError::new(
                            ErrorCode::UnknownReference,
                            format!("no active lease for {scope}"),
                        ))
                    }
                }
                self.decision_leases.revoke(&scope)?;
            }
            Some(operations) => {
                for op in &operations {
                    LeaseManager::scoped_key(&scope, op)?;
                    match self.decision_leases.current_scoped(&scope, op) {
                        Some(l) if l.active && l.holder == provider => {}
                        Some(l) if l.active => {
                            return Err(NexusError::new(
                                ErrorCode::NotAuthorised,
                                format!("{} is held by {}, not {provider}", l.scope, l.holder),
                            ))
                        }
                        _ => {
                            return Err(NexusError::new(
                                ErrorCode::UnknownReference,
                                format!("no active lease for {scope}#{op}"),
                            ))
                        }
                    }
                }
                for op in &operations {
                    self.decision_leases.revoke_scoped(&scope, op)?;
                }
            }
        }
        Ok(Receipt::new(&intent.operation_id, Status::Completed))
    }

    fn register_actor_lease(&mut self, actor: &str, provider: &str) -> u64 {
        let intent = Intent {
            operation_id: format!("host:decides:{actor}:{provider}"),
            issuer_id: "host:session".into(),
            actor_ref: None,
            action_type: nexus::contract::REGISTER_DECISION_PROVIDER_ACTION.into(),
            schema_version: 1,
            effective_tick: None,
            expected_revisions: BTreeMap::new(),
            execution_epoch: None,
            parameters: Value::map([("scope", actor.into()), ("provider", provider.into())]),
        };
        let r = self.submit(&intent).unwrap();
        nexus::contract::lease_epoch(&r).unwrap()
    }
}

impl Provider for FencedWorld {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new(&self.id, "fenced_world", "0.1.0");
        d.schemas = self.schemas.clone();
        d.authority_scopes = vec![
            family::ENTITIES.into(),
            family::FACTS.into(),
            family::HISTORY.into(),
            family::BELIEFS.into(),
            family::GOALS.into(),
        ];
        d.capabilities = BTreeSet::from([
            cap::STATE_QUERY.into(),
            cap::HISTORY_READ.into(),
            cap::ACTION_SUBMIT.into(),
            cap::ACTION_STATUS.into(),
            cap::ACTION_CANCEL.into(),
            cap::CHECKPOINT_EXPORT.into(),
            cap::CHECKPOINT_RESTORE.into(),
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
        scope: &str,
        after: Cursor,
        through: Option<Cursor>,
        filter: &nexus::EventFilter,
        observer: &Observer,
        limit: usize,
    ) -> Result<nexus::provider::EventPage> {
        if scope != nexus::journal::WORLD {
            return Err(NexusError::new(
                ErrorCode::UnknownReference,
                format!("no journal {scope}"),
            ));
        }
        let head = self.events.len() as Cursor;
        let through = through.unwrap_or(head);
        let mut events = Vec::new();
        let mut next = after;
        for e in self
            .events
            .iter()
            .filter(|e| e.sequence > after && e.sequence <= through)
            .take(limit)
        {
            next = e.sequence;
            if nexus::provider::event_readable(e, observer) && filter.matches(e) {
                events.push(e.clone());
            }
        }
        Ok(nexus::provider::EventPage {
            events: events.into_iter().map(Into::into).collect(),
            next_cursor: next,
            frontier: self.frontier(),
        })
    }

    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        if intent.action_type == "core:register_decision_provider" {
            if let Some(code) = self.fail_register {
                return Err(NexusError::new(
                    code,
                    "injected fault on register_decision_provider",
                ));
            }
            return self.register_decision_provider_cmd(intent);
        }
        if intent.action_type == "core:revoke_decision_provider" {
            if let Some((ref filter, code)) = self.fail_revoke {
                let scope = intent
                    .parameters
                    .get("scope")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if filter.is_empty() || filter == scope {
                    return Err(NexusError::new(
                        code,
                        format!("injected fault on revoke_decision_provider for {scope}"),
                    ));
                }
            }
            return self.revoke_decision_provider_cmd(intent);
        }
        if let Some(code) = self.fail_submit {
            return Err(NexusError::new(code, "injected fault on submit"));
        }
        if let Err(e) = self.lease_fence(intent) {
            let r = Receipt::rejected(&intent.operation_id, &e);
            self.receipts.insert(intent.operation_id.clone(), r.clone());
            return Ok(r);
        }
        self.admitted.push(intent.clone());
        let r = Receipt::new(&intent.operation_id, Status::Queued);
        self.receipts.insert(intent.operation_id.clone(), r.clone());
        self.queued.push(intent.clone());
        Ok(r)
    }

    fn status(&self, operation_id: &str) -> Result<Receipt> {
        self.receipts
            .get(operation_id)
            .cloned()
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, "unknown op"))
    }

    fn cancel(&mut self, operation_id: &str, reason: &str) -> Result<Receipt> {
        let pos = self
            .queued
            .iter()
            .position(|i| i.operation_id == operation_id);
        if let Some(idx) = pos {
            self.queued.remove(idx);
            if reason == nexus::contract::WITHDRAW_REASON {
                self.receipts.remove(operation_id);
            } else {
                self.receipts.insert(
                    operation_id.into(),
                    Receipt::new(operation_id, Status::Cancelled),
                );
            }
            Ok(Receipt::new(operation_id, Status::Cancelled))
        } else {
            Err(NexusError::new(
                ErrorCode::UnknownReference,
                "unknown queued op",
            ))
        }
    }
}

impl Advance for FencedWorld {
    fn advance_to(&mut self, target: Tick, _budget: usize) -> Result<Frontier> {
        if let Some(code) = self.fail_advance {
            return Err(NexusError::new(code, "injected fault on advance_to"));
        }
        self.tick = target;
        let mut remaining = Vec::new();
        let due = std::mem::take(&mut self.queued);
        for intent in due {
            if intent.effective_tick.unwrap_or(target) > target {
                remaining.push(intent);
                continue;
            }
            // NEXUS §9: validate execution epoch again at the actual commit boundary (I-14).
            if let Err(e) = self.lease_fence(&intent) {
                self.receipts.insert(
                    intent.operation_id.clone(),
                    Receipt::rejected(&intent.operation_id, &e),
                );
                continue;
            }
            self.rev += 1;
            let seq = (self.events.len() + 1) as u64;
            self.events.push(Event {
                event_id: format!("{}:ev:{seq}", self.id),
                source: self.id.clone(),
                sequence: seq,
                tick: self.tick,
                event_type: intent.action_type.clone(),
                actor_id: intent.actor_ref.clone(),
                subject_ids: intent.actor_ref.iter().cloned().collect(),
                payload: intent.parameters.clone(),
                cause_event_ids: vec![],
                correlation_id: Some(intent.operation_id.clone()),
                visibility: nexus::provider::PUBLIC_POLICY.into(),
                schema_version: 1,
            });
            let mut r = Receipt::new(&intent.operation_id, Status::Completed);
            r.authority_revision = Some(format!("r{}", self.rev));
            r.event_refs = vec![format!("{}:ev:{seq}", self.id)];
            self.receipts.insert(intent.operation_id.clone(), r);
            self.committed.push(intent);
        }
        self.queued = remaining;
        Ok(self.frontier())
    }
}

impl nexus::Checkpoint for FencedWorld {
    fn state_hash(&self) -> String {
        let leases: Vec<Value> = self
            .decision_leases
            .iter()
            .map(|l| {
                Value::map([
                    ("scope", l.scope.as_str().into()),
                    ("holder", l.holder.as_str().into()),
                    ("epoch", (l.epoch as i64).into()),
                    ("active", l.active.into()),
                ])
            })
            .collect();
        nexus::json::hash(&Value::map([
            ("tick", self.tick.into()),
            ("rev", (self.rev as i64).into()),
            (
                "events",
                Value::List(self.events.iter().map(Event::to_value).collect()),
            ),
            ("leases", Value::List(leases)),
        ]))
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
                "leases",
                Value::List(
                    self.decision_leases
                        .iter()
                        .map(|l| {
                            Value::map([
                                ("scope", l.scope.as_str().into()),
                                ("holder", l.holder.as_str().into()),
                                ("epoch", (l.epoch as i64).into()),
                                ("active", l.active.into()),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "receipts",
                Value::List(self.receipts.values().map(Receipt::to_value).collect()),
            ),
            (
                "queued",
                Value::List(self.queued.iter().map(Intent::to_value).collect()),
            ),
        ]))
    }

    fn restore_checkpoint(&mut self, v: &Value) -> Result<()> {
        self.tick = v.get("tick").and_then(Value::as_int).unwrap_or(0);
        self.rev = v.get("rev").and_then(Value::as_int).unwrap_or(0) as u64;
        self.events = v
            .get("events")
            .and_then(Value::as_list)
            .unwrap_or(&[])
            .iter()
            .map(Event::from_value)
            .collect::<Result<Vec<_>>>()?;
        let leases: Vec<nexus::Lease> = v
            .get("leases")
            .and_then(Value::as_list)
            .unwrap_or(&[])
            .iter()
            .map(|l| nexus::Lease {
                scope: l.get("scope").and_then(Value::as_str).unwrap().into(),
                holder: l.get("holder").and_then(Value::as_str).unwrap().into(),
                epoch: l.get("epoch").and_then(Value::as_int).unwrap() as u64,
                active: l.get("active").and_then(Value::as_bool).unwrap(),
            })
            .collect();
        self.decision_leases.restore(leases);
        self.receipts = v
            .get("receipts")
            .and_then(Value::as_list)
            .unwrap_or(&[])
            .iter()
            .map(|r| Receipt::from_value(r).map(|x| (x.operation_id.clone(), x)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        self.queued = v
            .get("queued")
            .and_then(Value::as_list)
            .unwrap_or(&[])
            .iter()
            .map(Intent::from_value)
            .collect::<Result<Vec<_>>>()?;
        Ok(())
    }
}

/// An agency for fenced-world tests: returns scripted intents at B2, records outcomes, tracks commits/aborts,
/// optionally injects barrier faults, and records which narrative requests were put to it.
#[derive(Clone, Default)]
struct ScriptedFencedAgency {
    script: BTreeMap<Tick, Vec<Intent>>,
    outcomes: Vec<Receipt>,
    asked: Vec<String>,
    committed_txs: Vec<String>,
    aborted_txs: Vec<String>,
    fail_collect: Option<ErrorCode>,
    fail_commit: Option<ErrorCode>,
    fail_observe: Option<ErrorCode>,
    fail_narrative_request: Option<ErrorCode>,
    /// Optional per-request or default answer for `narrative_request`.
    narrative_answers: BTreeMap<String, InterventionDecision>,
    default_narrative_answer: Option<InterventionDecision>,
    /// Optional world decision-lease authorizations keyed by actor id or world entity: `actor -> (issuer_id, epoch)`.
    decision_auth: BTreeMap<String, (String, u64)>,
    /// Actors for which `decision_authorization` was queried at B6.
    auth_queried: Vec<String>,
}

impl DecisionCollector for ScriptedFencedAgency {
    fn collect_decisions(
        &mut self,
        _tx_id: &str,
        tick: Tick,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        if let Some(code) = self.fail_collect {
            return Err(NexusError::new(
                code,
                "injected fault at B2 collect_decisions",
            ));
        }
        Ok(self.script.get(&tick).cloned().unwrap_or_default())
    }
    fn commit_decisions(&mut self, tx_id: &str) -> Result<()> {
        if let Some(code) = self.fail_commit {
            return Err(NexusError::new(
                code,
                "injected fault at B3 commit_decisions",
            ));
        }
        self.committed_txs.push(tx_id.into());
        Ok(())
    }
    fn abort_decisions(&mut self, tx_id: &str) -> Result<()> {
        self.aborted_txs.push(tx_id.into());
        Ok(())
    }
    fn observe_events(&mut self, _events: &[nexus::Shared<Event>]) -> Result<()> {
        if let Some(code) = self.fail_observe {
            return Err(NexusError::new(code, "injected fault at B4 observe_events"));
        }
        Ok(())
    }
    fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
        self.outcomes.push(receipt.clone());
        Ok(())
    }
    fn narrative_request(&mut self, req: &NarrativeRequest) -> Result<InterventionDecision> {
        self.asked.push(req.request_id.clone());
        if let Some(code) = self.fail_narrative_request {
            return Err(NexusError::new(
                code,
                "injected fault at B6 narrative_request",
            ));
        }
        if let Some(ans) = self.narrative_answers.get(&req.request_id) {
            return Ok(ans.clone());
        }
        Ok(self
            .default_narrative_answer
            .clone()
            .unwrap_or_else(|| InterventionDecision::Refuse {
                reason: "NO_DECISION_HANDLER".into(),
            }))
    }
    fn decision_authorization(&mut self, actor_id: &str) -> Option<(String, u64)> {
        self.auth_queried.push(actor_id.to_string());
        self.decision_auth.get(actor_id).cloned()
    }
}

#[test]
fn nexus14_ed_a020_direct_execution_over_a_leased_actor_commits_under_a_partition_fences_revocation_and_survives_restore(
) {
    // NEXUS 14: "Direct execution requires assigned authority and an executor. A CNG request shall not override agent
    // decisions implicitly." NEXUS 7: "Separate write authority, read authority, decision authority, and execution
    // authority." NEXUS 9: "Validate an execution epoch at the actual commit boundary, not only at dispatch."
    // ED-A020: "Register one active decision authority per entity or collective and declared decision scope ... Reject
    // overlapping scopes unless an explicit partition establishes disjoint authority." I-14: a revoked epoch cannot
    // commit effects. NEXUS 18: restored coordinator re-registers its partitions from the checkpoint.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &[
        "example:hang",
        "example:deliver",
        "example:act",
        "example:set_belief",
    ];
    let mut world = FencedWorld::new(
        "fenced:1",
        &["individual:jessen", "individual:thole"],
        schemas,
    );
    // The host registers the agency as the actor's whole-actor decision authority at the world (ED-A020).
    let agency_epoch = world.register_actor_lease("individual:jessen", "agency:1");
    assert_eq!(agency_epoch, 1);

    let mut comp = Composition::new("sess:gallows", &slots, &[&world]).unwrap();
    comp.register_decision_controller("agent:jessen", "agency:1")
        .unwrap();
    comp.register_identity("agent:jessen", "individual:jessen")
        .unwrap();
    let mut grant = gallows_grant();
    if let Value::Map(m) = &mut grant {
        m.insert(
            "actors".into(),
            Value::List(vec!["individual:jessen".into()]),
        );
    }
    comp.declare_operations(&direct_execution_vocabulary(grant))
        .unwrap();

    // Tick 1: B3 still refuses the agency's own intent of `example:hang` for jessen (by entity or agent id) while its
    // other action and belief write commit under the agency's whole-actor lease. At B6, `graph:gallows`'s request for
    // `example:hang` registers a disjoint partition at the world and queues under that partition's epoch, while an
    // unassigned graph's request and an unassigned action for jessen are still put to her decision authority.
    let mut agency = ScriptedFencedAgency::default();
    agency.script.insert(
        1,
        vec![
            of_type(
                "op:ag_hang_ent",
                "example:hang",
                "individual:jessen",
                Some(agency_epoch),
            ),
            of_type(
                "op:ag_hang_id",
                "example:hang",
                "agent:jessen",
                Some(agency_epoch),
            ),
            of_type(
                "op:ag_act",
                "example:act",
                "individual:jessen",
                Some(agency_epoch),
            ),
            of_type(
                "op:ag_belief",
                "example:set_belief",
                "individual:jessen",
                Some(agency_epoch),
            ),
        ],
    );
    let mut narrative = AskingNarrative {
        requests: vec![
            graph_request(
                "req:hang:1",
                "graph:gallows",
                "example:hang",
                "individual:jessen",
            ),
            graph_request(
                "req:other_graph",
                "graph:other",
                "example:hang",
                "individual:jessen",
            ),
            graph_request(
                "req:other_action",
                "graph:gallows",
                "example:deliver",
                "individual:jessen",
            ),
        ],
        inputs: Vec::new(),
    };
    let rep1 = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            1,
            100,
        )
        .unwrap();
    // B3 fenced the agency's `example:hang` without touching the world; its other intents committed under agency epoch 1.
    let b3: BTreeMap<&str, (Status, Option<ErrorCode>)> = rep1
        .submitted_receipts
        .iter()
        .map(|r| (r.operation_id.as_str(), (r.status, r.code)))
        .collect();
    assert_eq!(
        b3["op:ag_hang_ent"],
        (Status::Rejected, Some(ErrorCode::NotAuthorised)),
        "B3 refuses agency hang by entity"
    );
    assert_eq!(
        b3["op:ag_hang_id"],
        (Status::Rejected, Some(ErrorCode::NotAuthorised)),
        "B3 refuses agency hang by agent id"
    );
    assert_eq!(b3["op:ag_act"], (Status::Queued, None));
    assert_eq!(b3["op:ag_belief"], (Status::Queued, None));
    assert!(
        world
            .committed
            .iter()
            .any(|i| i.operation_id == "op:ag_act"),
        "agency's other action committed under whole-actor lease"
    );
    assert!(
        world
            .committed
            .iter()
            .any(|i| i.operation_id == "op:ag_belief"),
        "agency's belief write committed"
    );
    assert!(
        !world
            .admitted
            .iter()
            .any(|i| i.operation_id.starts_with("op:ag_hang")),
        "refused agency hang never reached the world"
    );
    // B6 routed the unassigned requests to the agency and sent the assigned graph's request with the partition's epoch.
    assert_eq!(
        agency.asked,
        vec![
            "req:other_graph".to_string(),
            "req:other_action".to_string()
        ],
        "unassigned requests stay with decision authority"
    );
    assert_eq!(
        routing(&rep1, "req:hang:1"),
        "queued".into(),
        "direct execution over leased actor must pass the fence: {:?}",
        rep1.routed_requests
    );
    let hang1 = world
        .admitted
        .iter()
        .find(|i| i.operation_id == "sess:gallows:request:req:hang:1")
        .expect("hang request admitted by world");
    assert_eq!(
        hang1.execution_epoch,
        Some(1),
        "direct-execution intent must carry the partition's granted epoch"
    );
    assert_eq!(hang1.issuer_id, "sess:gallows:narrative");
    // Tick 2 commits the queued hang under the partition's epoch and delivers `completed` to the narrative at B4.
    let delivered_status = |report: &TickReport, request_id: &str| {
        report
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id))
            .and_then(|r| r.get("status").cloned())
            .unwrap_or(Value::Null)
    };
    narrative.requests.clear();
    let rep2 = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            2,
            100,
        )
        .unwrap();
    assert!(
        world
            .committed
            .iter()
            .any(|i| i.operation_id == "sess:gallows:request:req:hang:1"),
        "direct execution committed at next tick"
    );
    assert_eq!(
        delivered_status(&rep2, "req:hang:1"),
        "completed".into(),
        "narrative received completion"
    );
    assert!(
        narrative
            .inputs
            .iter()
            .any(|(_, ty, p)| ty == nexus::contract::INPUT_RECORD_TASK_RESULT
                && p.get("request_id") == Some(&"req:hang:1".into())
                && p.get("status") == Some(&"completed".into())),
        "narrative input recorded completed"
    );

    // Checkpoint & restore (NEXUS 18): both onto a restored world (keeping the same epoch idempotently) and onto a
    // fresh world holding only the agency's whole-actor lease (re-registering the partition from the checkpoint).
    let saved_comp = comp.checkpoint();
    let saved_world = nexus::Checkpoint::export_checkpoint(&world).unwrap();

    // (a) Restored onto a restored world.
    let mut world_r = FencedWorld::new(
        "fenced:1",
        &["individual:jessen", "individual:thole"],
        schemas,
    );
    nexus::Checkpoint::restore_checkpoint(&mut world_r, &saved_world).unwrap();
    let mut comp_r = Composition::new("sess:gallows", &slots, &[&world_r]).unwrap();
    comp_r.restore(&saved_comp).unwrap();
    assert_eq!(
        comp_r.checkpoint(),
        saved_comp,
        "restored coordinator checkpoint equals saved"
    );
    let mut ag_r = ScriptedFencedAgency::default();
    ag_r.script.insert(
        3,
        vec![of_type(
            "op:ag_hang_restored",
            "example:hang",
            "individual:jessen",
            Some(agency_epoch),
        )],
    );
    let mut nar_r = AskingNarrative {
        requests: vec![graph_request(
            "req:hang:restored",
            "graph:gallows",
            "example:hang",
            "individual:jessen",
        )],
        inputs: Vec::new(),
    };
    let rep3_r = comp_r
        .step_tick(
            &mut world_r,
            Some(&mut ag_r),
            Some(&mut nar_r),
            &obs,
            3,
            100,
        )
        .unwrap();
    assert_eq!(
        rep3_r.submitted_receipts[0].code,
        Some(ErrorCode::NotAuthorised),
        "B3 still refuses agency hang after restore"
    );
    assert_eq!(routing(&rep3_r, "req:hang:restored"), "queued".into());
    nar_r.requests.clear();
    let rep4_r = comp_r
        .step_tick(
            &mut world_r,
            Some(&mut ag_r),
            Some(&mut nar_r),
            &obs,
            4,
            100,
        )
        .unwrap();
    assert_eq!(
        delivered_status(&rep4_r, "req:hang:restored"),
        "completed".into()
    );
    assert_eq!(
        world_r
            .decision_leases
            .current_scoped("individual:jessen", "example:hang")
            .map(|l| l.epoch),
        Some(1),
        "re-registration on a restored world is idempotent and keeps epoch 1"
    );

    // (b) Restored onto an uncheckpointed world that lacks the saved partition lease (only holds agency's whole-actor
    //     lease): by NEXUS §18 and I-14, the coordinator does NOT silently forge a new lease on restore — it fails safe
    //     at the world's fence with nothing committed.
    let mut world_fresh = FencedWorld::new(
        "fenced:1",
        &["individual:jessen", "individual:thole"],
        schemas,
    );
    world_fresh.register_actor_lease("individual:jessen", "agency:1");
    let mut comp_f = Composition::new("sess:gallows", &slots, &[&world_fresh]).unwrap();
    comp_f.restore(&saved_comp).unwrap();
    let mut ag_f = ScriptedFencedAgency::default();
    let mut nar_f = AskingNarrative {
        requests: vec![graph_request(
            "req:hang:fresh",
            "graph:gallows",
            "example:hang",
            "individual:jessen",
        )],
        inputs: Vec::new(),
    };
    let rep3_f = comp_f
        .step_tick(
            &mut world_fresh,
            Some(&mut ag_f),
            Some(&mut nar_f),
            &obs,
            3,
            100,
        )
        .unwrap();
    assert_eq!(
        routing(&rep3_f, "req:hang:fresh"),
        "rejected".into(),
        "uncoordinated half-restore must fail safe rather than silently forge a partition"
    );
    assert!(world_fresh.committed.is_empty());

    // Revocation (I-14, NEXUS §9):
    // (a) A partition revoked directly at the world refuses the stale cached epoch without re-granting itself one.
    world
        .decision_leases
        .revoke_scoped("individual:jessen", "example:hang")
        .unwrap();
    narrative.requests = vec![graph_request(
        "req:hang:revoked_at_world",
        "graph:gallows",
        "example:hang",
        "individual:jessen",
    )];
    let rep3 = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            3,
            100,
        )
        .unwrap();
    assert_eq!(
        routing(&rep3, "req:hang:revoked_at_world"),
        "rejected".into(),
        "world refuses stale epoch of revoked partition"
    );
    assert!(
        !world
            .committed
            .iter()
            .any(|i| i.operation_id == "sess:gallows:request:req:hang:revoked_at_world"),
        "revoked partition commits nothing"
    );
    narrative.requests.clear();
    let rep4 = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            4,
            100,
        )
        .unwrap();
    assert_eq!(
        delivered_status(&rep4, "req:hang:revoked_at_world"),
        "rejected".into()
    );

    // (b) Releasing the execution authority in NEXUS revokes the partition at the world BEFORE the next tick commits,
    // so an already-queued intent from the released partition cannot commit at the commit boundary (I-14), and the
    // agency's own intent of `example:hang` under its whole-actor lease can commit again.
    let mut world2 = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
    let e_ag = world2.register_actor_lease("individual:jessen", "agency:1");
    let mut comp2 = Composition::new("sess:rel", &slots, &[&world2]).unwrap();
    comp2
        .register_decision_controller("agent:jessen", "agency:1")
        .unwrap();
    comp2
        .register_identity("agent:jessen", "individual:jessen")
        .unwrap();
    comp2
        .assign_execution_authority("example:hang", Some("individual:jessen"), "graph:gallows")
        .unwrap();
    let mut ag2 = ScriptedFencedAgency::default();
    let mut nar2 = AskingNarrative {
        requests: vec![graph_request(
            "req:queued_then_released",
            "graph:gallows",
            "example:hang",
            "individual:jessen",
        )],
        inputs: Vec::new(),
    };
    let r1 = comp2
        .step_tick(&mut world2, Some(&mut ag2), Some(&mut nar2), &obs, 1, 100)
        .unwrap();
    assert_eq!(routing(&r1, "req:queued_then_released"), "queued".into());
    // Release BEFORE tick 2 commits the queued intent!
    comp2
        .release_execution_authority("example:hang", Some("individual:jessen"))
        .unwrap();
    nar2.requests = vec![graph_request(
        "req:after_release",
        "graph:gallows",
        "example:hang",
        "individual:jessen",
    )];
    ag2.script.insert(
        2,
        vec![of_type(
            "op:ag_hang_reclaimed",
            "example:hang",
            "individual:jessen",
            Some(e_ag),
        )],
    );
    let r2 = comp2
        .step_tick(&mut world2, Some(&mut ag2), Some(&mut nar2), &obs, 2, 100)
        .unwrap();
    assert!(
        !world2
            .committed
            .iter()
            .any(|i| i.operation_id == "sess:rel:request:req:queued_then_released"),
        "queued intent from released partition must not commit (I-14)"
    );
    assert_eq!(
        delivered_status(&r2, "req:queued_then_released"),
        "rejected".into(),
        "commit-boundary fence refused the revoked epoch"
    );
    assert!(
        world2
            .committed
            .iter()
            .any(|i| i.operation_id == "op:ag_hang_reclaimed"),
        "agency's intent commits again once partition is revoked"
    );
    assert_eq!(
        routing(&r2, "req:after_release"),
        "refused:NO_DECISION_HANDLER".into(),
        "after release, narrative request goes back to decision authority"
    );

    // Re-assigning after release grants strictly higher epoch 2; old epoch 1 cannot commit.
    comp2
        .assign_execution_authority("example:hang", Some("individual:jessen"), "graph:gallows")
        .unwrap();
    nar2.requests = vec![graph_request(
        "req:regranted",
        "graph:gallows",
        "example:hang",
        "individual:jessen",
    )];
    let r3 = comp2
        .step_tick(&mut world2, Some(&mut ag2), Some(&mut nar2), &obs, 3, 100)
        .unwrap();
    assert_eq!(routing(&r3, "req:regranted"), "queued".into());
    let regranted = world2
        .admitted
        .iter()
        .find(|i| i.operation_id == "sess:rel:request:req:regranted")
        .unwrap();
    assert_eq!(
        regranted.execution_epoch,
        Some(2),
        "re-granted partition receives strictly higher epoch 2"
    );
    nar2.requests.clear();
    let r4 = comp2
        .step_tick(&mut world2, Some(&mut ag2), Some(&mut nar2), &obs, 4, 100)
        .unwrap();
    assert_eq!(delivered_status(&r4, "req:regranted"), "completed".into());
}

#[test]
fn nexus14_ed_a020_any_actor_partition_pre_request_restore_and_recorded_replay() {
    // Any-actor (`actors: None`) execution assignment registers a separate partition per leased actor on demand,
    // releasing it revokes every actor's partition, a checkpoint saved before the first request still partitions
    // after restore, and recording + replay over a fenced world completes with zero divergence (NEXUS §18, §19, I-18).
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &["example:hang", "example:act"];

    let mut world = FencedWorld::new(
        "fenced:1",
        &["individual:jessen", "individual:thole"],
        schemas,
    );
    world.register_actor_lease("individual:jessen", "agency:1");
    world.register_actor_lease("individual:thole", "agency:1");
    let mut comp = Composition::new("sess:any_part", &slots, &[&world]).unwrap();
    comp.assign_execution_authority("example:hang", None, "graph:gallows")
        .unwrap();

    // Checkpoint BEFORE any direct-execution request fired: restored composition holds the assignment and registers
    // partitions for both leased actors when requests arrive.
    let saved_before = comp.checkpoint();
    let mut restored_before = Composition::new("sess:any_part", &slots, &[&world]).unwrap();
    restored_before.restore(&saved_before).unwrap();
    let mut world_for_replay = world.clone();

    let mut record = restored_before
        .begin_run(&world, BTreeMap::new(), Value::Null)
        .unwrap();
    let mut ag = ScriptedFencedAgency::default();
    let mut nar = AskingNarrative {
        requests: vec![
            graph_request(
                "req:j",
                "graph:gallows",
                "example:hang",
                "individual:jessen",
            ),
            graph_request("req:t", "graph:gallows", "example:hang", "individual:thole"),
        ],
        inputs: Vec::new(),
    };
    let r1 = restored_before
        .step_tick_recorded(
            None,
            &mut world,
            Some(&mut ag),
            Some(&mut nar),
            &obs,
            1,
            100,
            &mut record,
        )
        .unwrap();
    assert_eq!(routing(&r1, "req:j"), "queued".into());
    assert_eq!(routing(&r1, "req:t"), "queued".into());
    assert_eq!(
        world
            .decision_leases
            .current_scoped("individual:jessen", "example:hang")
            .map(|l| (l.active, l.epoch)),
        Some((true, 1))
    );
    assert_eq!(
        world
            .decision_leases
            .current_scoped("individual:thole", "example:hang")
            .map(|l| (l.active, l.epoch)),
        Some((true, 1))
    );

    nar.requests.clear();
    restored_before
        .step_tick_recorded(
            None,
            &mut world,
            Some(&mut ag),
            Some(&mut nar),
            &obs,
            2,
            100,
            &mut record,
        )
        .unwrap();
    assert!(world
        .committed
        .iter()
        .any(|i| i.operation_id == "sess:any_part:request:req:j"));
    assert!(world
        .committed
        .iter()
        .any(|i| i.operation_id == "sess:any_part:request:req:t"));

    // Release the any-actor assignment: next tick revokes BOTH actors' partitions at the world.
    restored_before
        .release_execution_authority("example:hang", None)
        .unwrap();
    restored_before
        .step_tick_recorded(
            None,
            &mut world,
            Some(&mut ag),
            Some(&mut nar),
            &obs,
            3,
            100,
            &mut record,
        )
        .unwrap();
    assert_eq!(
        world
            .decision_leases
            .current_scoped("individual:jessen", "example:hang")
            .map(|l| l.active),
        Some(false)
    );
    assert_eq!(
        world
            .decision_leases
            .current_scoped("individual:thole", "example:hang")
            .map(|l| l.active),
        Some(false)
    );

    // Replay from the record on the cloned start world: zero divergence (I-18).
    let replayed = Composition::replay_with(
        &record,
        &slots,
        &mut world_for_replay,
        nexus::record::ReplayParts::default(),
        &BTreeMap::new(),
        &Value::Null,
    )
    .unwrap();
    assert!(replayed.is_ok(), "recorded run with partitioned execution authority and release must replay identically: {replayed:?}");
    assert_eq!(replayed.unwrap().len(), 3);
    assert_eq!(
        nexus::Checkpoint::state_hash(&world_for_replay),
        nexus::Checkpoint::state_hash(&world),
        "replayed world hash matches live run"
    );

    // A world partition already held by another active executor cannot be overridden by the narrative, and a malformed
    // `execution_partitions` entry in a checkpoint is refused with nothing restored (NX-03.T3, ED-A020).
    let mut world_rival = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
    world_rival
        .decision_leases
        .grant_scoped("individual:jessen", "example:hang", "rival:executor")
        .unwrap();
    let mut comp_rival = Composition::new("sess:rival_part", &slots, &[&world_rival]).unwrap();
    comp_rival
        .assign_execution_authority("example:hang", Some("individual:jessen"), "graph:gallows")
        .unwrap();
    let mut nar_rival = AskingNarrative {
        requests: vec![graph_request(
            "req:rival",
            "graph:gallows",
            "example:hang",
            "individual:jessen",
        )],
        inputs: Vec::new(),
    };
    let r_rival = comp_rival
        .step_tick(
            &mut world_rival,
            Some(&mut ag),
            Some(&mut nar_rival),
            &obs,
            1,
            100,
        )
        .unwrap();
    assert_eq!(
        routing(&r_rival, "req:rival"),
        "rejected".into(),
        "rival holder's partition fences the narrative"
    );
    assert!(world_rival.committed.is_empty());

    let mut bad_ck = saved_before.clone();
    if let Value::Map(top) = &mut bad_ck {
        if let Some(Value::Map(payload)) = top.get_mut("payload") {
            payload.insert(
                "execution_partitions".into(),
                Value::List(vec![Value::map([
                    ("actor", "individual:jessen".into()),
                    ("operation", "example:hang".into()),
                    ("epoch", 0.into()),
                ])]),
            );
        }
        let h = nexus::json::hash(top.get("payload").unwrap());
        top.insert("state_hash".into(), h.into());
    }
    let mut comp_bad = Composition::new("sess:any_part", &slots, &[&world]).unwrap();
    let before_bad = comp_bad.checkpoint();
    assert_eq!(
        comp_bad.restore(&bad_ck).unwrap_err().code,
        ErrorCode::InvalidSchema
    );
    assert_eq!(
        comp_bad.checkpoint(),
        before_bad,
        "a malformed partition checkpoint restores nothing"
    );
}

#[test]
fn nx01_t2_om04_t1_b6_translates_actor_ref_to_world_entity_across_every_actor_name_rival_lease_and_midflight_release(
) {
    // NX-01.T2: "An unauthorized or rejected intent does not mutate the world. The caller receives a defined outcome."
    // OM-04.T1: "A committed outcome of one development changes the eligibility or resolution of another through shared
    // state." NEXUS §9: "Validate an execution epoch at the actual commit boundary, not only at dispatch."
    // NEXUS §13: "Preserve entity identity." NEXUS §14: "Direct execution requires assigned authority and an executor."
    // ED-A020, I-14, GEN-04, GEN-05.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &["example:hang", "example:act"];
    let delivered_status = |report: &TickReport, request_id: &str| {
        report
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id))
            .and_then(|r| r.get("status").cloned())
            .unwrap_or(Value::Null)
    };

    // 1. Every way a request names the actor (registered agent id, registered world entity, unregistered leased name)
    //    and every way an assignment can be keyed (by entity, by agent id, or any-actor None):
    //    - submits `actor_ref == Some(expected_world_actor)` and commits event with `actor_id == Some(expected_world_actor)`;
    //    - checkpoint before + restore after matches the uninterrupted run (GEN-04);
    //    - recorded run replays with zero divergence and identical final world hash (NEXUS 19).
    let commit_cases: [(&str, Option<&str>, &str, &str); 5] = [
        (
            "agent-id-assigned-entity",
            Some("individual:jessen"),
            "agent:jessen",
            "individual:jessen",
        ),
        (
            "agent-id-assigned-agent",
            Some("agent:jessen"),
            "agent:jessen",
            "individual:jessen",
        ),
        (
            "agent-id-assigned-any",
            None,
            "agent:jessen",
            "individual:jessen",
        ),
        (
            "world-entity-assigned-agent",
            Some("agent:jessen"),
            "individual:jessen",
            "individual:jessen",
        ),
        (
            "unregistered-name",
            Some("stranger:1"),
            "stranger:1",
            "stranger:1",
        ),
    ];
    for (label, assign_actor, request_actor, expected_world_actor) in commit_cases {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen", "stranger:1"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        world.register_actor_lease("stranger:1", "agency:1");
        let mut comp = Composition::new("sess:trans", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.assign_execution_authority("example:hang", assign_actor, "graph:gallows")
            .unwrap();

        let saved_world = nexus::Checkpoint::export_checkpoint(&world).unwrap();
        let saved_comp = comp.checkpoint();
        let mut replay_world = world.clone();
        let mut record = comp
            .begin_run(&world, BTreeMap::new(), Value::Null)
            .unwrap();

        let mut ag = ScriptedFencedAgency::default();
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:1",
                "graph:gallows",
                "example:hang",
                request_actor,
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                1,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(routing(&r1, "req:1"), "queued".into(), "{label}");
        let queued = world
            .admitted
            .iter()
            .find(|i| i.operation_id == "sess:trans:request:req:1")
            .unwrap();
        assert_eq!(
            queued.actor_ref.as_deref(),
            Some(expected_world_actor),
            "{label}: submitted Intent actor_ref must be world entity"
        );
        assert_eq!(
            queued.execution_epoch,
            Some(1),
            "{label}: partition epoch attached"
        );

        nar.requests.clear();
        let r2 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                2,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(
            delivered_status(&r2, "req:1"),
            "completed".into(),
            "{label}"
        );
        let committed_ev = world
            .events
            .iter()
            .find(|e| e.event_type == "example:hang")
            .expect("committed event");
        assert_eq!(
            committed_ev.actor_id.as_deref(),
            Some(expected_world_actor),
            "{label}: committed event actor_id must be world entity"
        );

        // Restored run equals uninterrupted run (GEN-04).
        let mut world_r =
            FencedWorld::new("fenced:1", &["individual:jessen", "stranger:1"], schemas);
        nexus::Checkpoint::restore_checkpoint(&mut world_r, &saved_world).unwrap();
        let mut comp_r = Composition::new("sess:trans", &slots, &[&world_r]).unwrap();
        comp_r.restore(&saved_comp).unwrap();
        let mut ag_r = ScriptedFencedAgency::default();
        let mut nar_r = AskingNarrative {
            requests: vec![graph_request(
                "req:1",
                "graph:gallows",
                "example:hang",
                request_actor,
            )],
            inputs: Vec::new(),
        };
        comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                1,
                100,
            )
            .unwrap();
        nar_r.requests.clear();
        comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                2,
                100,
            )
            .unwrap();
        assert_eq!(
            nexus::Checkpoint::state_hash(&world_r),
            nexus::Checkpoint::state_hash(&world),
            "{label}: restored world hash matches uninterrupted"
        );

        // Replay of recorded run matches live run (NEXUS 19).
        let replayed = Composition::replay_with(
            &record,
            &slots,
            &mut replay_world,
            nexus::record::ReplayParts::default(),
            &BTreeMap::new(),
            &Value::Null,
        )
        .unwrap();
        assert!(
            replayed.is_ok(),
            "{label}: replay must succeed: {replayed:?}"
        );
        assert_eq!(
            nexus::Checkpoint::state_hash(&replay_world),
            nexus::Checkpoint::state_hash(&world),
            "{label}: replayed world hash matches live"
        );
    }

    // 2. Rival active partition on `individual:jessen#example:hang` fences a direct-execution request naming
    //    `agent:jessen` (ED-A020, AUTH-005): nothing admitted or committed.
    for (label, request_actor, assign_actor) in [
        (
            "rival-agent-id-entity-assign",
            "agent:jessen",
            Some("individual:jessen"),
        ),
        ("rival-agent-id-any-assign", "agent:jessen", None),
        (
            "rival-entity-name",
            "individual:jessen",
            Some("individual:jessen"),
        ),
    ] {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        world
            .decision_leases
            .grant_scoped("individual:jessen", "example:hang", "rival:executor")
            .unwrap();
        let mut comp = Composition::new("sess:rival_id", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.assign_execution_authority("example:hang", assign_actor, "graph:gallows")
            .unwrap();
        let mut ag = ScriptedFencedAgency::default();
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:rival",
                "graph:gallows",
                "example:hang",
                request_actor,
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(
            routing(&r1, "req:rival"),
            "rejected".into(),
            "{label}: rival partition must fence request naming {request_actor}"
        );
        assert!(
            world.admitted.is_empty(),
            "{label}: rival-fenced intent must not be admitted"
        );
        nar.requests.clear();
        comp.step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
            .unwrap();
        assert!(
            world.committed.is_empty(),
            "{label}: rival-fenced intent must commit nothing"
        );
    }

    // 3. Mid-flight release after tick 1 queued a direct-execution intent naming `agent:jessen` revokes
    //    `individual:jessen#example:hang` before tick 2 commits and refuses the queued intent `NOT_AUTHORISED`
    //    (I-14, NEXUS §9, GEN-05), whether assigned & released by entity, by agent id, or any-actor `None`.
    for (label, assign_actor, release_actor, request_actor) in [
        (
            "release-entity-queued-agent",
            Some("individual:jessen"),
            Some("individual:jessen"),
            "agent:jessen",
        ),
        (
            "release-agent-queued-agent",
            Some("individual:jessen"),
            Some("agent:jessen"),
            "agent:jessen",
        ),
        ("release-any-queued-agent", None, None, "agent:jessen"),
        (
            "release-unregistered",
            Some("stranger:1"),
            Some("stranger:1"),
            "stranger:1",
        ),
    ] {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen", "stranger:1"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        world.register_actor_lease("stranger:1", "agency:1");
        let mut comp = Composition::new("sess:midrel", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.assign_execution_authority("example:hang", assign_actor, "graph:gallows")
            .unwrap();

        let mut ag = ScriptedFencedAgency::default();
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:mid",
                "graph:gallows",
                "example:hang",
                request_actor,
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(routing(&r1, "req:mid"), "queued".into(), "{label}");

        // Release mid-flight before tick 2 commits!
        let prev = comp
            .release_execution_authority("example:hang", release_actor)
            .unwrap();
        assert_eq!(
            prev.as_deref(),
            Some("graph:gallows"),
            "{label}: release returns prior holder"
        );

        nar.requests.clear();
        let r2 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
            .unwrap();
        assert!(
            world.committed.is_empty(),
            "{label}: released partition's queued intent must NOT commit (I-14)"
        );
        assert_eq!(
            delivered_status(&r2, "req:mid"),
            "rejected".into(),
            "{label}: commit-boundary fence must reject revoked epoch"
        );
        let rec = world.status("sess:midrel:request:req:mid").unwrap();
        assert_eq!(
            rec.code,
            Some(ErrorCode::NotAuthorised),
            "{label}: refusal code is NOT_AUTHORISED"
        );
    }

    // 4. An unregistered name unknown to the world fails registration cleanly (UnknownReference -> no partition cached)
    //    and reaches the world with its own name (no spurious identity corruption).
    let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
    let mut comp = Composition::new("sess:unk", &slots, &[&world]).unwrap();
    comp.assign_execution_authority("example:hang", Some("ghost:1"), "graph:gallows")
        .unwrap();
    let mut ag = ScriptedFencedAgency::default();
    let mut nar = AskingNarrative {
        requests: vec![graph_request(
            "req:ghost",
            "graph:gallows",
            "example:hang",
            "ghost:1",
        )],
        inputs: Vec::new(),
    };
    let r1 = comp
        .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
        .unwrap();
    assert_eq!(routing(&r1, "req:ghost"), "queued".into());
    let q = world
        .admitted
        .iter()
        .find(|i| i.operation_id == "sess:unk:request:req:ghost")
        .unwrap();
    assert_eq!(
        (q.actor_ref.as_deref(), q.execution_epoch),
        (Some("ghost:1"), None)
    );
}

#[test]
fn nx03_t3_holder_aware_partitions_revoke_on_release_under_host_claim_handoff_carveout_and_whole_actor_transfer(
) {
    // NX-03.T3: "An incompatible or incomplete checkpoint is rejected without a partial session restore. A stale
    // execution lease cannot commit an outcome." NEXUS §7, §9, §13, §14; AUTH-005, AUTH-006, I-14, GEN-04, GEN-05.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &["example:hang", "example:act"];
    let delivered_status = |report: &TickReport, request_id: &str| {
        report
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id))
            .and_then(|r| r.get("status").cloned())
            .unwrap_or(Value::Null)
    };
    let make_handoff =
        |actor: &str, op: &str, from: &str, to: &str, revoked: u64, granted: u64| HandoffRequest {
            actor_id: actor.into(),
            operation_id: op.into(),
            from_executor: from.into(),
            to_executor: to.into(),
            revoked_epoch: revoked,
            granted_epoch: granted,
            checkpoint_version: 1,
            checkpoint: Value::map([]),
            resource_claims: Vec::new(),
        };

    // 1. Actor claimed by `"host:view"` (`hand_off` on `family::DECISIONS`) + `graph:gallows` assigned `example:hang`:
    //    releasing `example:hang` mid-flight MUST revoke `individual:jessen#example:hang` and refuse the queued
    //    epoch-1 intent `NOT_AUTHORISED` even though `"host:view"` still holds `family::DECISIONS` (both when the
    //    request named `individual:jessen` and when it named `agent:jessen`).
    for (label, request_actor) in [
        ("claimed-entity", "individual:jessen"),
        ("claimed-agent", "agent:jessen"),
    ] {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:claim_rel", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        let mut ho = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        ho.leases.grant("agent:jessen", "executor:default").unwrap();
        comp.hand_off(
            &mut ho,
            make_handoff(
                "agent:jessen",
                "ho:claim",
                "executor:default",
                "host:view",
                1,
                2,
            ),
        )
        .unwrap();
        comp.assign_execution_authority("example:hang", Some("individual:jessen"), "graph:gallows")
            .unwrap();

        let saved_world = nexus::Checkpoint::export_checkpoint(&world).unwrap();
        let saved_comp = comp.checkpoint();
        let mut replay_world = world.clone();
        let mut record = comp
            .begin_run(&world, BTreeMap::new(), Value::Null)
            .unwrap();

        let mut ag = ScriptedFencedAgency::default();
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:c1",
                "graph:gallows",
                "example:hang",
                request_actor,
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                1,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(routing(&r1, "req:c1"), "queued".into(), "{label}");
        assert_eq!(
            world
                .decision_leases
                .current_scoped("individual:jessen", "example:hang")
                .map(|l| (l.active, l.epoch)),
            Some((true, 1)),
            "{label}"
        );

        // Release mid-flight before tick 2 commits while "host:view" STILL holds family::DECISIONS!
        comp.release_execution_authority("example:hang", Some("individual:jessen"))
            .unwrap();
        nar.requests.clear();
        let r2 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                2,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(
            world.decision_leases.current_scoped("individual:jessen", "example:hang").map(|l| (l.active, l.epoch)),
            Some((false, 1)),
            "{label}: released graph partition must be revoked even while host:view holds family::DECISIONS"
        );
        assert!(
            world.committed.is_empty(),
            "{label}: revoked epoch-1 intent must commit nothing (I-14)"
        );
        assert_eq!(
            delivered_status(&r2, "req:c1"),
            "rejected".into(),
            "{label}: commit fence rejects revoked epoch"
        );
        assert_eq!(
            world.status("sess:claim_rel:request:req:c1").unwrap().code,
            Some(ErrorCode::NotAuthorised),
            "{label}"
        );
        assert_eq!(
            comp.ownership.owner(
                family::DECISIONS,
                Authority::Execution,
                Some("agent:jessen")
            ),
            Some("host:view"),
            "{label}: host claim stays intact"
        );

        // Checkpoint before + restore after matches uninterrupted run (GEN-04).
        let mut world_r = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        nexus::Checkpoint::restore_checkpoint(&mut world_r, &saved_world).unwrap();
        let mut comp_r = Composition::new("sess:claim_rel", &slots, &[&world_r]).unwrap();
        comp_r.restore(&saved_comp).unwrap();
        let mut ag_r = ScriptedFencedAgency::default();
        let mut nar_r = AskingNarrative {
            requests: vec![graph_request(
                "req:c1",
                "graph:gallows",
                "example:hang",
                request_actor,
            )],
            inputs: Vec::new(),
        };
        comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                1,
                100,
            )
            .unwrap();
        comp_r
            .release_execution_authority("example:hang", Some("individual:jessen"))
            .unwrap();
        nar_r.requests.clear();
        comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                2,
                100,
            )
            .unwrap();
        assert_eq!(
            nexus::Checkpoint::state_hash(&world_r),
            nexus::Checkpoint::state_hash(&world),
            "{label}: restored == uninterrupted"
        );

        // Replay of recorded run matches live run (NEXUS 19).
        let replayed = Composition::replay_with(
            &record,
            &slots,
            &mut replay_world,
            nexus::record::ReplayParts::default(),
            &BTreeMap::new(),
            &Value::Null,
        )
        .unwrap();
        assert!(
            replayed.is_ok(),
            "{label}: replay must succeed: {replayed:?}"
        );
        assert_eq!(
            nexus::Checkpoint::state_hash(&replay_world),
            nexus::Checkpoint::state_hash(&world),
            "{label}: replay world hash matches live"
        );
    }

    // 2. `graph:a` holds `family::DECISIONS` execution authority, queues epoch-1 intent, then `hand_off` moves
    //    `family::DECISIONS` to (a) `"host:view"`, (b) `"graph:b"`, or (c) `"graph:a"` itself at a higher epoch
    //    (AUTH-006): in every case `graph:a`'s epoch-1 partition is revoked and the queued intent fails `NOT_AUTHORISED`.
    for (label, to_exec, follow_graph) in [
        ("handoff-graph-to-host", "host:view", None),
        ("handoff-graph-to-graph-b", "graph:b", Some("graph:b")),
        ("handoff-graph-epoch-bump", "graph:a", Some("graph:a")),
    ] {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:ho_part", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        let mut ho = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        ho.leases.grant("agent:jessen", "executor:default").unwrap();
        comp.hand_off(
            &mut ho,
            make_handoff(
                "agent:jessen",
                "ho:to_a",
                "executor:default",
                "graph:a",
                1,
                2,
            ),
        )
        .unwrap();

        let mut ag = ScriptedFencedAgency::default();
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:a1",
                "graph:a",
                "example:hang",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(routing(&r1, "req:a1"), "queued".into(), "{label}");
        assert_eq!(
            world
                .decision_leases
                .current_scoped("individual:jessen", "example:hang")
                .map(|l| (l.active, l.epoch)),
            Some((true, 1)),
            "{label}"
        );

        // Hand off family::DECISIONS before tick 2 commits!
        comp.hand_off(
            &mut ho,
            make_handoff("agent:jessen", "ho:move", "graph:a", to_exec, 2, 3),
        )
        .unwrap();
        nar.requests = follow_graph
            .map(|g| vec![graph_request("req:next", g, "example:hang", "agent:jessen")])
            .unwrap_or_default();
        let r2 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
            .unwrap();
        assert!(
            !world
                .committed
                .iter()
                .any(|i| i.operation_id == "sess:ho_part:request:req:a1"),
            "{label}: graph:a's pre-handoff epoch-1 intent must NOT commit (I-14, AUTH-006)"
        );
        assert_eq!(
            delivered_status(&r2, "req:a1"),
            "rejected".into(),
            "{label}: pre-handoff intent rejected at commit"
        );
        assert_eq!(
            world.status("sess:ho_part:request:req:a1").unwrap().code,
            Some(ErrorCode::NotAuthorised),
            "{label}"
        );
        if let Some(g) = follow_graph {
            assert_eq!(
                routing(&r2, "req:next"),
                "queued".into(),
                "{label}: {g} gets fresh epoch 2"
            );
            let next_intent = world
                .admitted
                .iter()
                .find(|i| i.operation_id == "sess:ho_part:request:req:next")
                .unwrap();
            assert_eq!(
                next_intent.execution_epoch,
                Some(2),
                "{label}: new partition epoch must be 2"
            );
            nar.requests.clear();
            let r3 = comp
                .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 3, 100)
                .unwrap();
            assert_eq!(
                delivered_status(&r3, "req:next"),
                "completed".into(),
                "{label}: epoch-2 intent commits"
            );
        } else {
            assert_eq!(
                world
                    .decision_leases
                    .current_scoped("individual:jessen", "example:hang")
                    .map(|l| l.active),
                Some(false),
                "{label}: partition stays revoked"
            );
        }
    }

    // 3. Carve-out: `graph:a` holds `family::DECISIONS`, queues epoch-1 intent for `example:hang`, then
    //    `assign_execution_authority("example:hang", Some("individual:jessen"), "graph:b")` carves out `example:hang`
    //    to `graph:b`: `graph:a`'s queued epoch-1 intent is revoked and fails `NOT_AUTHORISED`, and subsequent requests
    //    from `graph:a` for `example:hang` are no longer direct execution (disjoint ED-A020).
    {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:carve", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        let mut ho = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        ho.leases.grant("agent:jessen", "executor:default").unwrap();
        comp.hand_off(
            &mut ho,
            make_handoff("agent:jessen", "ho:a", "executor:default", "graph:a", 1, 2),
        )
        .unwrap();
        let mut ag = ScriptedFencedAgency::default();
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:a_carve",
                "graph:a",
                "example:hang",
                "individual:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(routing(&r1, "req:a_carve"), "queued".into());

        comp.assign_execution_authority("example:hang", Some("individual:jessen"), "graph:b")
            .unwrap();
        nar.requests = vec![
            graph_request(
                "req:a_after",
                "graph:a",
                "example:hang",
                "individual:jessen",
            ),
            graph_request(
                "req:b_takes",
                "graph:b",
                "example:hang",
                "individual:jessen",
            ),
        ];
        let r2 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
            .unwrap();
        assert!(
            !world
                .committed
                .iter()
                .any(|i| i.operation_id == "sess:carve:request:req:a_carve"),
            "carved-out graph:a intent must not commit"
        );
        assert_eq!(delivered_status(&r2, "req:a_carve"), "rejected".into());
        assert_eq!(
            routing(&r2, "req:a_after"),
            "refused:NO_DECISION_HANDLER".into(),
            "graph:a no longer executes example:hang directly once carved out to graph:b"
        );
        assert_eq!(routing(&r2, "req:b_takes"), "queued".into());
        let b_intent = world
            .admitted
            .iter()
            .find(|i| i.operation_id == "sess:carve:request:req:b_takes")
            .unwrap();
        assert_eq!(b_intent.execution_epoch, Some(2));
    }

    // 4. Actor's whole-actor world lease transferred (`agency:1` epoch 1 -> `agency:2` epoch 2):
    //    disjoint partition on `individual:jessen#example:hang` stays active for `graph:gallows` while `agency:1`'s
    //    stale epoch-1 intent for `example:act` fails `NOT_AUTHORISED`; after partition release, `example:hang` falls
    //    back to `agency:2` (epoch 2), still refusing `agency:1` (epoch 1).
    {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        let e1 = world.register_actor_lease("individual:jessen", "agency:1");
        assert_eq!(e1, 1);
        let mut comp = Composition::new("sess:xfer", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.assign_execution_authority("example:hang", Some("individual:jessen"), "graph:gallows")
            .unwrap();
        let mut ag = ScriptedFencedAgency::default();
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:h1",
                "graph:gallows",
                "example:hang",
                "individual:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(routing(&r1, "req:h1"), "queued".into());

        // Transfer whole-actor lease at the world to agency:2 (epoch 2).
        let xfer = world
            .decision_leases
            .transfer("individual:jessen", "agency:2")
            .unwrap();
        assert_eq!(
            (xfer.holder.as_str(), xfer.epoch, xfer.active),
            ("agency:2", 2, true)
        );
        ag.script.insert(
            2,
            vec![of_type(
                "op:stale_ag1",
                "example:act",
                "individual:jessen",
                Some(1),
            )],
        );
        nar.requests.clear();
        let r2 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
            .unwrap();
        assert_eq!(
            delivered_status(&r2, "req:h1"),
            "completed".into(),
            "disjoint partition survives whole-actor transfer"
        );
        assert_eq!(
            world.status("op:stale_ag1").unwrap().code,
            Some(ErrorCode::NotAuthorised),
            "transferred whole-actor epoch 1 is fenced"
        );
        assert!(!world
            .committed
            .iter()
            .any(|i| i.operation_id == "op:stale_ag1"));

        // Release partition: example:hang falls back to agency:2@e2 and refuses agency:1@e1.
        comp.release_execution_authority("example:hang", Some("individual:jessen"))
            .unwrap();
        ag.script.insert(
            3,
            vec![of_type(
                "op:stale_ag1_hang",
                "example:hang",
                "individual:jessen",
                Some(1),
            )],
        );
        comp.step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 3, 100)
            .unwrap();
        assert_eq!(
            world.status("op:stale_ag1_hang").unwrap().code,
            Some(ErrorCode::NotAuthorised)
        );
        let ag2_hang = Intent {
            operation_id: "op:ag2_hang".into(),
            issuer_id: "agency:2".into(),
            actor_ref: Some("individual:jessen".into()),
            action_type: "example:hang".into(),
            schema_version: 1,
            effective_tick: Some(4),
            expected_revisions: BTreeMap::new(),
            execution_epoch: Some(2),
            parameters: Value::map([]),
        };
        assert_eq!(world.submit(&ag2_hang).unwrap().status, Status::Queued);
        comp.step_tick(&mut world, None, None, &obs, 4, 100)
            .unwrap();
        assert!(
            world
                .committed
                .iter()
                .any(|i| i.operation_id == "op:ag2_hang"),
            "agency:2@e2 commits once partition is revoked"
        );
    }

    // 5. Malformed `holder` in checkpoint `execution_partitions` is refused `InvalidSchema` with nothing restored (NX-03.T3).
    {
        let world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        let comp = Composition::new("sess:bad_h", &slots, &[&world]).unwrap();
        for bad_holder in [Value::from(""), Value::from(7)] {
            let mut ck = comp.checkpoint();
            if let Value::Map(top) = &mut ck {
                if let Some(Value::Map(payload)) = top.get_mut("payload") {
                    payload.insert(
                        "execution_partitions".into(),
                        Value::List(vec![Value::map([
                            ("actor", "individual:jessen".into()),
                            ("operation", "example:hang".into()),
                            ("holder", bad_holder.clone()),
                            ("epoch", 1.into()),
                        ])]),
                    );
                }
                let h = nexus::json::hash(top.get("payload").unwrap());
                top.insert("state_hash".into(), h.into());
            }
            let mut comp_bad = Composition::new("sess:bad_h", &slots, &[&world]).unwrap();
            let before = comp_bad.checkpoint();
            assert_eq!(
                comp_bad.restore(&ck).unwrap_err().code,
                ErrorCode::InvalidSchema,
                "bad holder {bad_holder:?} refused"
            );
            assert_eq!(
                comp_bad.checkpoint(),
                before,
                "failed restore changes nothing"
            );
        }
    }
}

#[test]
fn nx03_t2_coordinated_restore_after_direct_world_revocation_matches_uninterrupted_without_reviving_partition(
) {
    // NX-03.T2: "A restored session and an uninterrupted session produce equivalent subsequent committed outcomes and
    // decisions for identical inputs." NEXUS §9: "Validate an execution epoch at the actual commit boundary, not only
    // at dispatch." NEXUS §18: "Export committed component checkpoints. Record ... lease epochs ... On restore,
    // validate the complete manifest, restore all components without executing decisions, reconcile pending operations,
    // restore cursors and barriers, then enable dispatch." I-14: "Revoked epoch cannot commit effects." GEN-04, GEN-05.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &["example:hang", "example:act"];
    let delivered_status = |report: &TickReport, request_id: &str| {
        report
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id))
            .and_then(|r| r.get("status").cloned())
            .unwrap_or(Value::Null)
    };

    let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
    world.register_actor_lease("individual:jessen", "agency:1");
    let mut comp = Composition::new("sess:direct_rev", &slots, &[&world]).unwrap();
    comp.register_decision_controller("agent:jessen", "agency:1")
        .unwrap();
    comp.register_identity("agent:jessen", "individual:jessen")
        .unwrap();
    comp.assign_execution_authority("example:hang", Some("individual:jessen"), "graph:gallows")
        .unwrap();

    let mut ag = ScriptedFencedAgency::default();
    let mut nar = AskingNarrative {
        requests: vec![graph_request(
            "req:1",
            "graph:gallows",
            "example:hang",
            "agent:jessen",
        )],
        inputs: Vec::new(),
    };
    let r1 = comp
        .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
        .unwrap();
    assert_eq!(routing(&r1, "req:1"), "queued".into());
    nar.requests.clear();
    let r2 = comp
        .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
        .unwrap();
    assert_eq!(delivered_status(&r2, "req:1"), "completed".into());
    assert_eq!(
        world
            .decision_leases
            .current_scoped("individual:jessen", "example:hang")
            .map(|l| (l.active, l.epoch)),
        Some((true, 1))
    );

    // World revokes `individual:jessen#example:hang` directly (active: false, epoch: 1) without calling
    // `Composition::release_execution_authority`, then BOTH world and composition are checkpointed.
    world
        .decision_leases
        .revoke_scoped("individual:jessen", "example:hang")
        .unwrap();
    let saved_world = nexus::Checkpoint::export_checkpoint(&world).unwrap();
    let saved_comp = comp.checkpoint();

    // Restore a second session from the coordinated checkpoint.
    let mut world_r = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
    nexus::Checkpoint::restore_checkpoint(&mut world_r, &saved_world).unwrap();
    let mut comp_r = Composition::new("sess:direct_rev", &slots, &[&world_r]).unwrap();
    comp_r.restore(&saved_comp).unwrap();
    assert_eq!(comp_r.checkpoint(), saved_comp);

    // Record the uninterrupted branch from tick 2 onwards too so we verify replay (NEXUS 19).
    let mut replay_world = world.clone();
    let mut record = comp
        .begin_run(&world, BTreeMap::new(), Value::Null)
        .unwrap();

    // Step ticks 3 and 4 on BOTH uninterrupted and restored sessions with identical inputs (naming by entity AND agent id).
    let mut ag_r = ScriptedFencedAgency::default();
    let reqs_t3 = vec![
        graph_request(
            "req:after_rev_ent",
            "graph:gallows",
            "example:hang",
            "individual:jessen",
        ),
        graph_request(
            "req:after_rev_id",
            "graph:gallows",
            "example:hang",
            "agent:jessen",
        ),
    ];
    nar.requests = reqs_t3.clone();
    let mut nar_r = AskingNarrative {
        requests: reqs_t3,
        inputs: Vec::new(),
    };
    let regs_before = world_r.registrations.len();
    let u3 = comp
        .step_tick_recorded(
            None,
            &mut world,
            Some(&mut ag),
            Some(&mut nar),
            &obs,
            3,
            100,
            &mut record,
        )
        .unwrap();
    let r3 = comp_r
        .step_tick(
            &mut world_r,
            Some(&mut ag_r),
            Some(&mut nar_r),
            &obs,
            3,
            100,
        )
        .unwrap();

    assert_eq!(
        world_r.registrations.len(),
        regs_before,
        "coordinated restore must NOT re-register partitions and revive revoked leases"
    );
    assert_eq!(
        world_r
            .decision_leases
            .current_scoped("individual:jessen", "example:hang")
            .map(|l| (l.active, l.epoch)),
        Some((false, 1)),
        "revoked partition must stay (active: false, epoch: 1) after restore — no epoch 2 granted"
    );
    assert_eq!(
        world
            .decision_leases
            .current_scoped("individual:jessen", "example:hang")
            .map(|l| (l.active, l.epoch)),
        Some((false, 1))
    );
    assert_eq!(routing(&u3, "req:after_rev_ent"), "rejected".into());
    assert_eq!(routing(&u3, "req:after_rev_id"), "rejected".into());
    assert_eq!(
        routing(&r3, "req:after_rev_ent"),
        "rejected".into(),
        "restored session refuses revoked partition just like uninterrupted"
    );
    assert_eq!(routing(&r3, "req:after_rev_id"), "rejected".into());
    assert_eq!(
        u3, r3,
        "tick 3 report on restored session equals uninterrupted"
    );
    assert_eq!(
        world.committed.len(),
        1,
        "nothing committed after direct revocation"
    );
    assert_eq!(
        world_r.committed.len(),
        0,
        "nothing committed on restored world after direct revocation"
    );
    assert_eq!(
        nexus::Checkpoint::state_hash(&world_r),
        nexus::Checkpoint::state_hash(&world),
        "restored world hash equals uninterrupted"
    );
    assert_eq!(
        comp_r.checkpoint().get("state_hash"),
        comp.checkpoint().get("state_hash"),
        "restored coordinator hash equals uninterrupted"
    );

    nar.requests.clear();
    nar_r.requests.clear();
    let u4 = comp
        .step_tick_recorded(
            None,
            &mut world,
            Some(&mut ag),
            Some(&mut nar),
            &obs,
            4,
            100,
            &mut record,
        )
        .unwrap();
    let r4 = comp_r
        .step_tick(
            &mut world_r,
            Some(&mut ag_r),
            Some(&mut nar_r),
            &obs,
            4,
            100,
        )
        .unwrap();
    assert_eq!(
        delivered_status(&u4, "req:after_rev_ent"),
        "rejected".into()
    );
    assert_eq!(
        delivered_status(&r4, "req:after_rev_ent"),
        "rejected".into()
    );
    assert_eq!(u4, r4, "tick 4 report matches uninterrupted");
    assert_eq!(
        nexus::Checkpoint::state_hash(&world_r),
        nexus::Checkpoint::state_hash(&world)
    );

    // Replay of recorded direct-revocation path (ticks 3..=4) matches live world hash (NEXUS 19).
    let replayed = Composition::replay_with(
        &record,
        &slots,
        &mut replay_world,
        nexus::record::ReplayParts::default(),
        &BTreeMap::new(),
        &Value::Null,
    )
    .unwrap();
    assert!(
        replayed.is_ok(),
        "direct-revocation recording must replay cleanly: {replayed:?}"
    );
    assert_eq!(
        nexus::Checkpoint::state_hash(&replay_world),
        nexus::Checkpoint::state_hash(&world)
    );

    // Re-establishing authority explicitly by the authorized route (release + assign) clears the already-revoked
    // partition (`InvalidTransition`) cleanly and grants epoch 2 identically on BOTH uninterrupted and restored sessions!
    comp.release_execution_authority("example:hang", Some("individual:jessen"))
        .unwrap();
    comp.assign_execution_authority("example:hang", Some("individual:jessen"), "graph:gallows")
        .unwrap();
    comp_r
        .release_execution_authority("example:hang", Some("individual:jessen"))
        .unwrap();
    comp_r
        .assign_execution_authority("example:hang", Some("individual:jessen"), "graph:gallows")
        .unwrap();
    nar.requests = vec![graph_request(
        "req:reest",
        "graph:gallows",
        "example:hang",
        "agent:jessen",
    )];
    nar_r.requests = nar.requests.clone();
    let u5 = comp
        .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 5, 100)
        .unwrap();
    let r5 = comp_r
        .step_tick(
            &mut world_r,
            Some(&mut ag_r),
            Some(&mut nar_r),
            &obs,
            5,
            100,
        )
        .unwrap();
    assert_eq!(routing(&u5, "req:reest"), "queued".into());
    assert_eq!(routing(&r5, "req:reest"), "queued".into());
    assert_eq!(
        world
            .decision_leases
            .current_scoped("individual:jessen", "example:hang")
            .map(|l| (l.active, l.epoch)),
        Some((true, 2))
    );
    assert_eq!(
        world_r
            .decision_leases
            .current_scoped("individual:jessen", "example:hang")
            .map(|l| (l.active, l.epoch)),
        Some((true, 2))
    );
    nar.requests.clear();
    nar_r.requests.clear();
    let u6 = comp
        .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 6, 100)
        .unwrap();
    let r6 = comp_r
        .step_tick(
            &mut world_r,
            Some(&mut ag_r),
            Some(&mut nar_r),
            &obs,
            6,
            100,
        )
        .unwrap();
    assert_eq!(delivered_status(&u6, "req:reest"), "completed".into());
    assert_eq!(delivered_status(&r6, "req:reest"), "completed".into());
    assert_eq!(
        nexus::Checkpoint::state_hash(&world_r),
        nexus::Checkpoint::state_hash(&world)
    );
}

#[test]
fn nx03_t4_barrier_fault_injection_after_partition_change_preserves_revocation_and_commits_nothing_unauthorized_or_duplicate(
) {
    // NX-03.T4: "Failure injection at each applicable barrier does not leave conflicting transaction decisions or
    // duplicate committed effects." NEXUS §9, §11, §18; I-08, I-14, GEN-04, GEN-05.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &["example:hang", "example:act"];
    let delivered_status = |report: &TickReport, request_id: &str| {
        report
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id))
            .and_then(|r| r.get("status").cloned())
            .unwrap_or(Value::Null)
    };
    let pending_revocations = |c: &Composition| -> Vec<(String, String)> {
        c.checkpoint()
            .get("payload")
            .and_then(|p| p.get("partition_revocations"))
            .and_then(Value::as_list)
            .unwrap_or(&[])
            .iter()
            .map(|e| {
                (
                    e.get("actor").and_then(Value::as_str).unwrap().into(),
                    e.get("operation").and_then(Value::as_str).unwrap().into(),
                )
            })
            .collect()
    };

    // 1. B3 fault on `core:revoke_decision_provider` (`ProviderUnavailable`):
    //    tick 2 MUST fail before `world.advance_to`, abort provisional agency state, commit NOTHING, preserve
    //    `partition_revocations` in `checkpoint()`, and on retry after fault clears (both live and after restore!)
    //    revoke the partition and refuse the queued epoch-1 intent `NOT_AUTHORISED` with nothing unauthorized committed.
    {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        let e_ag = world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:b3rev", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.assign_execution_authority("example:hang", Some("individual:jessen"), "graph:gallows")
            .unwrap();

        let mut ag = ScriptedFencedAgency::default();
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:e1",
                "graph:gallows",
                "example:hang",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(routing(&r1, "req:e1"), "queued".into());

        // Release execution authority, arm fault on `core:revoke_decision_provider`, and record from here!
        comp.release_execution_authority("example:hang", Some("individual:jessen"))
            .unwrap();
        let replay_world = world.clone();
        let mut record = comp
            .begin_run(&world, BTreeMap::new(), Value::Null)
            .unwrap();

        world.fail_revoke = Some(("".into(), ErrorCode::ProviderUnavailable));
        ag.script.insert(
            2,
            vec![of_type(
                "op:ag_hang",
                "example:hang",
                "individual:jessen",
                Some(e_ag),
            )],
        );
        nar.requests.clear();
        let err = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                2,
                100,
                &mut record,
            )
            .unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::ProviderUnavailable,
            "B3 must surface revoke_decision_provider fault"
        );
        assert_eq!(
            world.tick, 1,
            "world.advance_to must NOT run when revocation failed"
        );
        assert!(
            world.committed.is_empty(),
            "queued epoch-1 intent must NOT commit when revocation failed"
        );
        assert_eq!(
            recorded_decision(&comp, "sess:b3rev:tx:2").as_deref(),
            Some("aborted"),
            "tx aborted on B3 revoke fault"
        );
        assert!(
            ag.aborted_txs.contains(&"sess:b3rev:tx:2".to_string()),
            "agency provisional state aborted (I-08)"
        );
        assert_eq!(
            pending_revocations(&comp),
            vec![("individual:jessen".into(), "example:hang".into())],
            "failed revocation must stay in partition_revocations and checkpoint()"
        );

        // Also verify NotAuthorised fails closed and retains the pending revocation!
        world.fail_revoke = Some(("".into(), ErrorCode::NotAuthorised));
        let err_na = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                2,
                100,
                &mut record,
            )
            .unwrap_err();
        assert_eq!(err_na.code, ErrorCode::NotAuthorised);
        assert_eq!(world.tick, 1);
        assert_eq!(
            pending_revocations(&comp),
            vec![("individual:jessen".into(), "example:hang".into())]
        );

        // Checkpoint right after the failed ticks, restore into a second session, clear fault on both, and retry tick 2!
        let saved_world = nexus::Checkpoint::export_checkpoint(&world).unwrap();
        let saved_comp = comp.checkpoint();
        let mut world_r = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        nexus::Checkpoint::restore_checkpoint(&mut world_r, &saved_world).unwrap();
        let mut comp_r = Composition::new("sess:b3rev", &slots, &[&world_r]).unwrap();
        comp_r.restore(&saved_comp).unwrap();
        let mut ag_r = ag.clone();
        let mut nar_r = AskingNarrative {
            requests: Vec::new(),
            inputs: Vec::new(),
        };

        world.fail_revoke = None;
        world_r.fail_revoke = None;
        let r2 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                2,
                100,
                &mut record,
            )
            .unwrap();
        let r2_r = comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                2,
                100,
            )
            .unwrap();
        assert_eq!(
            world
                .decision_leases
                .current_scoped("individual:jessen", "example:hang")
                .map(|l| (l.active, l.epoch)),
            Some((false, 1))
        );
        assert!(
            !world
                .committed
                .iter()
                .any(|i| i.operation_id == "sess:b3rev:request:req:e1"),
            "revoked epoch-1 intent never commits"
        );
        assert_eq!(delivered_status(&r2, "req:e1"), "rejected".into());
        assert_eq!(
            world.status("sess:b3rev:request:req:e1").unwrap().code,
            Some(ErrorCode::NotAuthorised)
        );
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:ag_hang")
                .count(),
            1,
            "agency intent commits once"
        );
        assert!(
            pending_revocations(&comp).is_empty(),
            "revocation cleared only after world confirmed"
        );
        assert_eq!(r2_r, r2, "restored retry matches uninterrupted retry");
        assert_eq!(
            nexus::Checkpoint::state_hash(&world_r),
            nexus::Checkpoint::state_hash(&world),
            "GEN-04: restored world matches uninterrupted"
        );

        // Replay of the fault-and-retry path: replay_world has no faults injected on ticks 1/2 except matching live
        // world behavior — arm the same fault sequence on a replayable wrapper or replay after fault clears.
        let mut world_clean_rec = replay_world.clone();
        let mut comp_clean = Composition::new("sess:b3rev", &slots, &[&world_clean_rec]).unwrap();
        comp_clean.restore(&record.start.coordinator).unwrap();
        let mut ag_c = ScriptedFencedAgency::default();
        ag_c.script.insert(
            2,
            vec![of_type(
                "op:ag_hang",
                "example:hang",
                "individual:jessen",
                Some(e_ag),
            )],
        );
        let mut nar_c = AskingNarrative {
            requests: Vec::new(),
            inputs: Vec::new(),
        };
        let mut rec_clean = comp_clean
            .begin_run(&world_clean_rec, BTreeMap::new(), Value::Null)
            .unwrap();
        let mut start_clean = world_clean_rec.clone();
        comp_clean
            .step_tick_recorded(
                None,
                &mut world_clean_rec,
                Some(&mut ag_c),
                Some(&mut nar_c),
                &obs,
                2,
                100,
                &mut rec_clean,
            )
            .unwrap();
        let rep = Composition::replay_with(
            &rec_clean,
            &slots,
            &mut start_clean,
            nexus::record::ReplayParts::default(),
            &BTreeMap::new(),
            &Value::Null,
        )
        .unwrap();
        assert!(
            rep.is_ok(),
            "replay of pending revocation at tick 2 succeeds: {rep:?}"
        );
        assert_eq!(
            nexus::Checkpoint::state_hash(&start_clean),
            nexus::Checkpoint::state_hash(&world_clean_rec)
        );
    }

    // 2. Partial B3 revocation failure (two pending revocations: 1st succeeds, 2nd fails `ProviderUnavailable`):
    //    1st is cleared, 2nd stays pending; retry revokes 2nd and refuses BOTH queued stale intents.
    {
        let mut world = FencedWorld::new(
            "fenced:1",
            &["individual:jessen", "individual:thole"],
            schemas,
        );
        world.register_actor_lease("individual:jessen", "agency:1");
        world.register_actor_lease("individual:thole", "agency:1");
        let mut comp = Composition::new("sess:part2", &slots, &[&world]).unwrap();
        comp.assign_execution_authority("example:hang", None, "graph:gallows")
            .unwrap();
        let mut ag = ScriptedFencedAgency::default();
        let mut nar = AskingNarrative {
            requests: vec![
                graph_request(
                    "req:j",
                    "graph:gallows",
                    "example:hang",
                    "individual:jessen",
                ),
                graph_request("req:t", "graph:gallows", "example:hang", "individual:thole"),
            ],
            inputs: Vec::new(),
        };
        comp.step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        comp.release_execution_authority("example:hang", None)
            .unwrap();
        world.fail_revoke = Some(("individual:thole".into(), ErrorCode::ProviderUnavailable));
        nar.requests.clear();
        let err = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ProviderUnavailable);
        assert_eq!(world.tick, 1);
        assert_eq!(
            world
                .decision_leases
                .current_scoped("individual:jessen", "example:hang")
                .map(|l| l.active),
            Some(false),
            "first succeeded"
        );
        assert_eq!(
            pending_revocations(&comp),
            vec![("individual:thole".into(), "example:hang".into())],
            "only failed second remains pending"
        );

        world.fail_revoke = None;
        let r2 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
            .unwrap();
        assert!(world.committed.is_empty(), "neither stale intent committed");
        assert_eq!(delivered_status(&r2, "req:j"), "rejected".into());
        assert_eq!(delivered_status(&r2, "req:t"), "rejected".into());
        assert!(pending_revocations(&comp).is_empty());
    }

    // 3. Fault injection at EVERY remaining barrier after a partition change (B2 collect, B3 submit, B3 advance,
    //    B3 commit, B4 observe, B4 narrative input, B5 epoch, B6 register_partition, B6 narrative_request):
    //    nothing unauthorized or duplicate is ever committed (GEN-05), and checkpoint before + restore after equals
    //    the uninterrupted run (GEN-04).
    struct FaultyNar {
        requests: Vec<Value>,
        inputs: Vec<(String, String, Value)>,
        fail_epoch: Option<ErrorCode>,
        fail_input: Option<ErrorCode>,
    }
    impl NarrativeRunner for FaultyNar {
        fn run_epoch(
            &mut self,
            _world: &dyn Provider,
            _observer: &Observer,
            _budget: usize,
        ) -> Result<Value> {
            if let Some(c) = self.fail_epoch {
                return Err(NexusError::new(c, "injected B5 epoch fault"));
            }
            Ok(Value::Null)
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
            if let Some(c) = self.fail_input {
                return Err(NexusError::new(c, "injected B4 narrative input fault"));
            }
            self.inputs.push((op_id.into(), input_type.into(), payload));
            Ok(Receipt::new(op_id, Status::Completed))
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum BarrierFault {
        B2Collect,
        B3Submit,
        B3Advance,
        B3Commit,
        B4Observe,
        B4Input,
        B5Epoch,
        B6Register,
        B6NarrativeRequest,
    }
    for fault in [
        BarrierFault::B2Collect,
        BarrierFault::B3Submit,
        BarrierFault::B3Advance,
        BarrierFault::B3Commit,
        BarrierFault::B4Observe,
        BarrierFault::B4Input,
        BarrierFault::B5Epoch,
        BarrierFault::B6Register,
        BarrierFault::B6NarrativeRequest,
    ] {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        let e_ag = world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:bf", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.assign_execution_authority("example:hang", Some("individual:jessen"), "graph:gallows")
            .unwrap();

        let mut ag = ScriptedFencedAgency::default();
        let mut nar = FaultyNar {
            requests: vec![graph_request(
                "req:q1",
                "graph:gallows",
                "example:hang",
                "agent:jessen",
            )],
            inputs: Vec::new(),
            fail_epoch: None,
            fail_input: None,
        };
        comp.step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();

        // Release execution authority (and for B6Register re-assign so tick 2 tries to register a fresh epoch 2!).
        comp.release_execution_authority("example:hang", Some("individual:jessen"))
            .unwrap();
        if matches!(fault, BarrierFault::B6Register) {
            comp.assign_execution_authority(
                "example:hang",
                Some("individual:jessen"),
                "graph:gallows",
            )
            .unwrap();
            nar.requests = vec![graph_request(
                "req:q2",
                "graph:gallows",
                "example:hang",
                "agent:jessen",
            )];
        } else if matches!(fault, BarrierFault::B6NarrativeRequest) {
            nar.requests = vec![graph_request(
                "req:q2",
                "graph:gallows",
                "example:hang",
                "agent:jessen",
            )];
        } else {
            nar.requests.clear();
        }
        ag.script.insert(
            2,
            vec![of_type(
                "op:ag_act2",
                "example:act",
                "individual:jessen",
                Some(e_ag),
            )],
        );

        // Checkpoint BEFORE faulted tick 2.
        let saved_w = nexus::Checkpoint::export_checkpoint(&world).unwrap();
        let saved_c = comp.checkpoint();

        match fault {
            BarrierFault::B2Collect => ag.fail_collect = Some(ErrorCode::ProviderUnavailable),
            BarrierFault::B3Submit => world.fail_submit = Some(ErrorCode::ProviderUnavailable),
            BarrierFault::B3Advance => world.fail_advance = Some(ErrorCode::ProviderUnavailable),
            BarrierFault::B3Commit => ag.fail_commit = Some(ErrorCode::ProviderUnavailable),
            BarrierFault::B4Observe => ag.fail_observe = Some(ErrorCode::ProviderUnavailable),
            BarrierFault::B4Input => nar.fail_input = Some(ErrorCode::ProviderUnavailable),
            BarrierFault::B5Epoch => nar.fail_epoch = Some(ErrorCode::ProviderUnavailable),
            BarrierFault::B6Register => world.fail_register = Some(ErrorCode::ProviderUnavailable),
            BarrierFault::B6NarrativeRequest => {
                ag.fail_narrative_request = Some(ErrorCode::ProviderUnavailable)
            }
        }

        let err = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ProviderUnavailable, "{fault:?}");

        let pre_commit = matches!(
            fault,
            BarrierFault::B2Collect | BarrierFault::B3Submit | BarrierFault::B3Advance
        );
        let expected_tx = if pre_commit { "aborted" } else { "committed" };
        assert_eq!(
            recorded_decision(&comp, "sess:bf:tx:2").as_deref(),
            Some(expected_tx),
            "{fault:?}"
        );
        assert!(
            !world
                .committed
                .iter()
                .any(|i| i.operation_id == "sess:bf:request:req:q1"),
            "{fault:?}: revoked epoch-1 intent NEVER commits"
        );
        if matches!(fault, BarrierFault::B6Register) {
            assert!(
                !world
                    .admitted
                    .iter()
                    .any(|i| i.operation_id == "sess:bf:request:req:q2"),
                "B6Register fault must not submit unpartitioned intent"
            );
            assert!(
                nar.inputs
                    .iter()
                    .all(|(_, _, p)| p.get("request_id") != Some(&"req:q2".into())),
                "B6Register fault must not fail req:q2 permanently"
            );
        }

        // Clear fault and recover to tick 3.
        ag.fail_collect = None;
        world.fail_submit = None;
        world.fail_advance = None;
        ag.fail_commit = None;
        ag.fail_observe = None;
        nar.fail_input = None;
        nar.fail_epoch = None;
        world.fail_register = None;
        ag.fail_narrative_request = None;

        if pre_commit {
            comp.step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
                .unwrap();
        }
        nar.requests.clear();
        comp.step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 3, 100)
            .unwrap();

        // Check GEN-05: revoked req:q1 NEVER committed, agency's op:ag_act2 committed ONCE (no duplicates!).
        assert!(
            !world
                .committed
                .iter()
                .any(|i| i.operation_id == "sess:bf:request:req:q1"),
            "{fault:?}: stale epoch never committed after recovery"
        );
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:ag_act2")
                .count(),
            1,
            "{fault:?}: no duplicate commit of op:ag_act2"
        );

        // Check GEN-04: restoring checkpoint taken before tick 2 and running cleanly to tick 3 (with same post-recovery
        // inputs on non-B6 cases) commits the exact same authorized set with zero unauthorized/duplicate effects.
        let mut world_r = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        nexus::Checkpoint::restore_checkpoint(&mut world_r, &saved_w).unwrap();
        let mut comp_r = Composition::new("sess:bf", &slots, &[&world_r]).unwrap();
        comp_r.restore(&saved_c).unwrap();
        let mut ag_r = ScriptedFencedAgency::default();
        ag_r.script.insert(
            2,
            vec![of_type(
                "op:ag_act2",
                "example:act",
                "individual:jessen",
                Some(e_ag),
            )],
        );
        let mut nar_r = FaultyNar {
            requests: Vec::new(),
            inputs: Vec::new(),
            fail_epoch: None,
            fail_input: None,
        };
        if matches!(
            fault,
            BarrierFault::B6Register | BarrierFault::B6NarrativeRequest
        ) {
            nar_r.requests = vec![graph_request(
                "req:q2",
                "graph:gallows",
                "example:hang",
                "agent:jessen",
            )];
        }
        comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                2,
                100,
            )
            .unwrap();
        nar_r.requests.clear();
        comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                3,
                100,
            )
            .unwrap();
        if !matches!(
            fault,
            BarrierFault::B6Register | BarrierFault::B6NarrativeRequest
        ) {
            assert_eq!(
                nexus::Checkpoint::state_hash(&world_r),
                nexus::Checkpoint::state_hash(&world),
                "{fault:?}: restored world hash equals recovered run"
            );
        } else {
            assert!(
                !world_r
                    .committed
                    .iter()
                    .any(|i| i.operation_id == "sess:bf:request:req:q1"),
                "{fault:?}"
            );
            assert_eq!(
                world_r
                    .committed
                    .iter()
                    .filter(|i| i.operation_id == "op:ag_act2")
                    .count(),
                1,
                "{fault:?}"
            );
        }
    }
}

#[test]
fn nx03_replay_and_host_scheduling_keep_partition_revocations_across_release_and_reassign() {
    // NX-03 correction: "Record nondeterministic inputs that affect replay." NEXUS §19: "Record accepted inputs,
    // provider observations, external outcomes, content versions, random state, work budgets, and scheduling order.
    // Use canonical per-engine hashes and a composite manifest hash. Replay with live dispatch disabled. Report the
    // first divergent component, frontier, event, and input." I-14, I-18, GEN-04, GEN-05.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &["example:hang", "example:act"];
    let delivered_status = |report: &TickReport, request_id: &str| {
        report
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id))
            .and_then(|r| r.get("status").cloned())
            .unwrap_or(Value::Null)
    };

    for (label, req_actor, assign_actor, second_graph) in [
        (
            "same-graph-agent-id",
            "agent:jessen",
            "individual:jessen",
            "graph:gallows",
        ),
        (
            "other-graph-entity",
            "individual:jessen",
            "individual:jessen",
            "graph:other",
        ),
        (
            "same-graph-unregistered",
            "stranger:1",
            "stranger:1",
            "graph:gallows",
        ),
    ] {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen", "stranger:1"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        world.register_actor_lease("stranger:1", "agency:1");
        let mut comp = Composition::new("sess:rec_rev", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.assign_execution_authority("example:hang", Some(assign_actor), "graph:gallows")
            .unwrap();

        let start_world = world.clone();
        let start_comp = comp.checkpoint();
        let mut record = comp
            .begin_run(&world, BTreeMap::new(), Value::Null)
            .unwrap();
        let mut ag = ScriptedFencedAgency::default();
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:e1",
                "graph:gallows",
                "example:hang",
                req_actor,
            )],
            inputs: Vec::new(),
        };

        // Tick 1: queues req:e1 under epoch 1.
        let r1 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                1,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(routing(&r1, "req:e1"), "queued".into(), "{label}");

        // Between tick 1 and tick 2: release AND immediately re-assign!
        // `ownership` holds a grant again, while `partition_revocations` carries the pending revocation of epoch 1.
        comp.release_execution_authority("example:hang", Some(assign_actor))
            .unwrap();
        comp.assign_execution_authority("example:hang", Some(assign_actor), second_graph)
            .unwrap();

        // Checkpoint before tick 2 for GEN-04 verification.
        let ck_w = nexus::Checkpoint::export_checkpoint(&world).unwrap();
        let ck_c = comp.checkpoint();

        // Tick 2: revokes epoch 1 (refusing req:e1 NOT_AUTHORISED), then B6 grants epoch 2 to req:e2.
        nar.requests = vec![graph_request(
            "req:e2",
            second_graph,
            "example:hang",
            req_actor,
        )];
        let r2 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                2,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(
            delivered_status(&r2, "req:e1"),
            "rejected".into(),
            "{label}: epoch-1 intent must be rejected at commit"
        );
        assert!(
            !world
                .committed
                .iter()
                .any(|i| i.operation_id == "sess:rec_rev:request:req:e1"),
            "{label}"
        );
        assert_eq!(routing(&r2, "req:e2"), "queued".into(), "{label}");
        let e2_intent = world
            .admitted
            .iter()
            .find(|i| i.operation_id == "sess:rec_rev:request:req:e2")
            .unwrap();
        assert_eq!(
            e2_intent.execution_epoch,
            Some(2),
            "{label}: new grant must receive epoch 2"
        );

        // Tick 3: commits req:e2 at epoch 2.
        nar.requests.clear();
        let r3 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                3,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(
            delivered_status(&r3, "req:e2"),
            "completed".into(),
            "{label}"
        );
        assert!(
            world
                .committed
                .iter()
                .any(|i| i.operation_id == "sess:rec_rev:request:req:e2"),
            "{label}"
        );

        // GEN-04: checkpoint before tick 2 + restore matches uninterrupted ticks 2..=3.
        let mut world_r =
            FencedWorld::new("fenced:1", &["individual:jessen", "stranger:1"], schemas);
        nexus::Checkpoint::restore_checkpoint(&mut world_r, &ck_w).unwrap();
        let mut comp_r = Composition::new("sess:rec_rev", &slots, &[&world_r]).unwrap();
        comp_r.restore(&ck_c).unwrap();
        let mut ag_r = ScriptedFencedAgency::default();
        let mut nar_r = AskingNarrative {
            requests: vec![graph_request(
                "req:e2",
                second_graph,
                "example:hang",
                req_actor,
            )],
            inputs: Vec::new(),
        };
        comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                2,
                100,
            )
            .unwrap();
        nar_r.requests.clear();
        comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                3,
                100,
            )
            .unwrap();
        assert_eq!(
            nexus::Checkpoint::state_hash(&world_r),
            nexus::Checkpoint::state_hash(&world),
            "{label}: restored == uninterrupted"
        );

        // 1. Record-driven replay (`Composition::replay_with`) MUST succeed with matching final world hash!
        let mut replay_world = start_world.clone();
        let replayed = Composition::replay_with(
            &record,
            &slots,
            &mut replay_world,
            nexus::record::ReplayParts::default(),
            &BTreeMap::new(),
            &Value::Null,
        )
        .unwrap();
        assert!(replayed.is_ok(), "{label}: Composition::replay_with must replay release+reassign cleanly without divergence: {replayed:?}");
        assert_eq!(replayed.unwrap().len(), 3, "{label}");
        assert_eq!(
            nexus::Checkpoint::state_hash(&replay_world),
            nexus::Checkpoint::state_hash(&world),
            "{label}: replayed world hash matches live"
        );
        assert!(
            !replay_world
                .committed
                .iter()
                .any(|i| i.operation_id == "sess:rec_rev:request:req:e1"),
            "{label}: replay must not commit revoked epoch-1 intent"
        );
        assert!(
            replay_world
                .committed
                .iter()
                .any(|i| i.operation_id == "sess:rec_rev:request:req:e2"),
            "{label}: replay commits epoch-2 intent"
        );

        // 2. Host-driven replay (`replay_begin` + `Replay::step`):
        //    (a) Faithful scheduling (calling release + assign before tick 2) succeeds with identical hashes.
        let mut host_world = start_world.clone();
        let mut host_comp = Composition::new("sess:rec_rev", &slots, &[&host_world]).unwrap();
        host_comp.restore(&start_comp).unwrap();
        let mut host_replay = host_comp
            .replay_begin(&record, &host_world, None, &BTreeMap::new(), &Value::Null)
            .unwrap()
            .unwrap();
        for t in 1..=3 {
            if t == 2 {
                host_comp
                    .release_execution_authority("example:hang", Some(assign_actor))
                    .unwrap();
                host_comp
                    .assign_execution_authority("example:hang", Some(assign_actor), second_graph)
                    .unwrap();
            }
            let step = host_replay
                .step(&mut host_comp, &mut host_world, None, None, None)
                .unwrap();
            assert!(
                step.divergence.is_none(),
                "{label}: faithful host replay tick {t}: {:?}",
                step.divergence
            );
            assert!(step.result.is_ok(), "{label}: tick {t}: {:?}", step.result);
        }
        assert!(
            host_replay.finish(&host_comp, None).unwrap().is_none(),
            "{label}"
        );
        assert_eq!(
            nexus::Checkpoint::state_hash(&host_world),
            nexus::Checkpoint::state_hash(&world),
            "{label}: faithful host replay matches live"
        );

        //    (b) Omitting `release_execution_authority` before tick 2 (when ownership matches for same-graph, or
        //        always leaving `partition_revocations` empty) MUST report a `scheduling` divergence on
        //        `partition_revocations` WITHOUT stepping the world!
        if second_graph == "graph:gallows" {
            let mut div_world = start_world.clone();
            let mut div_comp = Composition::new("sess:rec_rev", &slots, &[&div_world]).unwrap();
            div_comp.restore(&start_comp).unwrap();
            let mut div_replay = div_comp
                .replay_begin(&record, &div_world, None, &BTreeMap::new(), &Value::Null)
                .unwrap()
                .unwrap();
            let s1 = div_replay
                .step(&mut div_comp, &mut div_world, None, None, None)
                .unwrap();
            assert!(
                s1.divergence.is_none() && s1.result.is_ok(),
                "{label}: tick 1 matches"
            );
            // Omit release + assign before tick 2: ownership is identical, ONLY partition_revocations differs!
            let s2 = div_replay
                .step(&mut div_comp, &mut div_world, None, None, None)
                .unwrap();
            let d = s2
                .divergence
                .expect("omitted pending partition revocation must report scheduling divergence");
            assert_eq!(d.report.component, "scheduling", "{label}: {d:?}");
            assert_eq!(
                d.input.as_deref(),
                Some("partition_revocations"),
                "{label}: {d:?}"
            );
            assert_eq!(d.report.tick, 2, "{label}: {d:?}");
            assert_eq!(
                div_world.tick, 1,
                "{label}: diverging tick must not be stepped"
            );
        }
    }
}

#[test]
fn om04_t2_accepted_motivation_request_for_leased_actor_commits_under_decision_authority_lease_and_fences_stale_or_unauthorised(
) {
    // OM-04.T2: "Conflicting obligations and outcomes use the configured arbitration policy. OMEN does not bypass
    // authoritative validation." NEXUS §9: "Validate an execution epoch at the actual commit boundary, not only at
    // dispatch." NEXUS §14: "Motivation requests shall use an authorized goal or commitment interface with explicit
    // acceptance/refusal rules. A CNG request shall not override agent decisions implicitly." ED-A020, I-14, GEN-04,
    // GEN-05, NEXUS §19.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &["example:act", "example:hang"];
    let delivered_status = |report: &TickReport, request_id: &str| {
        report
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id))
            .and_then(|r| r.get("status").cloned())
            .unwrap_or(Value::Null)
    };

    // 1. Accepted motivation request across EVERY actor naming and authorization key:
    //    - request names registered agent id, auth keyed by agent id
    //    - request names registered agent id, auth keyed by world entity
    //    - request names registered world entity, auth keyed by agent id
    //    - request names unregistered leased actor
    //    All commit with `actor_id == Some(world_actor)`, `issuer_id == "agency:1"`, `execution_epoch == Some(1)`,
    //    match checkpoint/restore (GEN-04), and replay cleanly under `Composition::replay_with` (NEXUS 19)!
    for (label, req_actor, auth_key, expected_world_actor) in [
        (
            "agent-req-agent-key",
            "agent:jessen",
            "agent:jessen",
            "individual:jessen",
        ),
        (
            "agent-req-entity-key",
            "agent:jessen",
            "individual:jessen",
            "individual:jessen",
        ),
        (
            "entity-req-agent-key",
            "individual:jessen",
            "agent:jessen",
            "individual:jessen",
        ),
        (
            "unregistered-leased",
            "stranger:1",
            "stranger:1",
            "stranger:1",
        ),
    ] {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen", "stranger:1"], schemas);
        let e_j = world.register_actor_lease("individual:jessen", "agency:1");
        let e_s = world.register_actor_lease("stranger:1", "agency:1");
        assert_eq!((e_j, e_s), (1, 1));
        let mut comp = Composition::new("sess:mot", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();

        let saved_w = nexus::Checkpoint::export_checkpoint(&world).unwrap();
        let saved_c = comp.checkpoint();
        let mut replay_world = world.clone();
        let mut record = comp
            .begin_run(&world, BTreeMap::new(), Value::Null)
            .unwrap();

        let mut ag = ScriptedFencedAgency::default();
        ag.default_narrative_answer = Some(InterventionDecision::Accept);
        ag.decision_auth
            .insert(auth_key.into(), ("agency:1".into(), 1));
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:m1",
                "graph:story",
                "example:act",
                req_actor,
            )],
            inputs: Vec::new(),
        };

        let r1 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                1,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(
            routing(&r1, "req:m1"),
            "queued".into(),
            "{label}: accepted motivation request must pass lease fence: {:?}",
            r1.routed_requests
        );
        assert_eq!(
            ag.asked,
            vec!["req:m1".to_string()],
            "{label}: decision authority was asked"
        );
        let queued = world
            .admitted
            .iter()
            .find(|i| i.operation_id == "sess:mot:request:req:m1")
            .unwrap();
        assert_eq!(
            queued.actor_ref.as_deref(),
            Some(expected_world_actor),
            "{label}: actor_ref translated to world entity"
        );
        assert_eq!(
            queued.issuer_id, "agency:1",
            "{label}: issuer is accepting decision authority"
        );
        assert_eq!(
            queued.execution_epoch,
            Some(1),
            "{label}: carries decision authority's fencing epoch"
        );

        nar.requests.clear();
        let r2 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                2,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(
            delivered_status(&r2, "req:m1"),
            "completed".into(),
            "{label}: committed and delivered to narrative"
        );
        let ev = world
            .events
            .iter()
            .find(|e| e.event_type == "example:act")
            .expect("committed event");
        assert_eq!(
            ev.actor_id.as_deref(),
            Some(expected_world_actor),
            "{label}: event actor_id is world entity"
        );

        // GEN-04: checkpoint before + restore matches uninterrupted run.
        let mut world_r =
            FencedWorld::new("fenced:1", &["individual:jessen", "stranger:1"], schemas);
        nexus::Checkpoint::restore_checkpoint(&mut world_r, &saved_w).unwrap();
        let mut comp_r = Composition::new("sess:mot", &slots, &[&world_r]).unwrap();
        comp_r.restore(&saved_c).unwrap();
        let mut ag_r = ScriptedFencedAgency::default();
        ag_r.default_narrative_answer = Some(InterventionDecision::Accept);
        ag_r.decision_auth
            .insert(auth_key.into(), ("agency:1".into(), 1));
        let mut nar_r = AskingNarrative {
            requests: vec![graph_request(
                "req:m1",
                "graph:story",
                "example:act",
                req_actor,
            )],
            inputs: Vec::new(),
        };
        comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                1,
                100,
            )
            .unwrap();
        nar_r.requests.clear();
        comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                2,
                100,
            )
            .unwrap();
        assert_eq!(
            nexus::Checkpoint::state_hash(&world_r),
            nexus::Checkpoint::state_hash(&world),
            "{label}: restored == uninterrupted"
        );

        // NEXUS 19: recorded run replays identically through ReplayCollector with zero live dispatch!
        let replayed = Composition::replay_with(
            &record,
            &slots,
            &mut replay_world,
            nexus::record::ReplayParts::default(),
            &BTreeMap::new(),
            &Value::Null,
        )
        .unwrap();
        assert!(
            replayed.is_ok(),
            "{label}: replay must succeed: {replayed:?}"
        );
        assert_eq!(
            nexus::Checkpoint::state_hash(&replay_world),
            nexus::Checkpoint::state_hash(&world),
            "{label}: replay world hash matches live"
        );
    }

    // 2. Refused (`DECLINED`), default (`NO_DECISION_HANDLER`), and `Defer`: nothing reaches world or commits.
    for (label, answer, expected_outcome) in [
        (
            "declined",
            Some(InterventionDecision::Refuse {
                reason: "DECLINED".into(),
            }),
            "refused:DECLINED",
        ),
        ("default-refuse", None, "refused:NO_DECISION_HANDLER"),
        ("deferred", Some(InterventionDecision::Defer), "deferred"),
    ] {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:mot_ref", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        let mut ag = ScriptedFencedAgency::default();
        ag.default_narrative_answer = answer;
        ag.decision_auth
            .insert("agent:jessen".into(), ("agency:1".into(), 1));
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:ref",
                "graph:story",
                "example:act",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(routing(&r1, "req:ref"), expected_outcome.into(), "{label}");
        assert!(
            world.admitted.is_empty() && world.committed.is_empty(),
            "{label}: nothing sent or committed"
        );
    }

    // 3. Stale epoch, wrong issuer, or missing authorization against leased actor: rejected `NOT_AUTHORISED`, nothing committed.
    for (label, auth) in [
        ("stale-epoch", Some(("agency:1".to_string(), 1))),
        ("wrong-issuer", Some(("rogue:1".to_string(), 2))),
        ("missing-auth", None),
    ] {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        world
            .decision_leases
            .transfer("individual:jessen", "agency:2")
            .unwrap(); // now agency:2 @ epoch 2!
        let mut comp = Composition::new("sess:mot_bad", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        let mut ag = ScriptedFencedAgency::default();
        ag.default_narrative_answer = Some(InterventionDecision::Accept);
        if let Some(a) = auth {
            ag.decision_auth.insert("agent:jessen".into(), a);
        }
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:bad",
                "graph:story",
                "example:act",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(
            routing(&r1, "req:bad"),
            "rejected".into(),
            "{label}: world fence rejects stale/wrong/missing auth"
        );
        assert!(
            world.admitted.is_empty() && world.committed.is_empty(),
            "{label}: nothing committed"
        );
        assert_eq!(
            world.status("sess:mot_bad:request:req:bad").unwrap().code,
            Some(ErrorCode::NotAuthorised),
            "{label}"
        );
    }

    // 4. Mid-flight whole-actor lease transfer OR direct revocation between tick 1 queuing and tick 2 commit (I-14):
    //    queued motivation intent carrying old epoch 1 fails `NOT_AUTHORISED` at the commit boundary!
    for (label, revoke_directly) in [
        ("midflight-transfer", false),
        ("midflight-direct-revoke", true),
    ] {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:mot_mid", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        let mut ag = ScriptedFencedAgency::default();
        ag.default_narrative_answer = Some(InterventionDecision::Accept);
        ag.decision_auth
            .insert("agent:jessen".into(), ("agency:1".into(), 1));
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:mid",
                "graph:story",
                "example:act",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(routing(&r1, "req:mid"), "queued".into(), "{label}");

        if revoke_directly {
            world.decision_leases.revoke("individual:jessen").unwrap();
        } else {
            world
                .decision_leases
                .transfer("individual:jessen", "agency:2")
                .unwrap();
        }
        nar.requests.clear();
        let r2 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
            .unwrap();
        assert!(
            world.committed.is_empty(),
            "{label}: stale whole-actor epoch must NOT commit (I-14)"
        );
        assert_eq!(
            delivered_status(&r2, "req:mid"),
            "rejected".into(),
            "{label}"
        );
        assert_eq!(
            world.status("sess:mot_mid:request:req:mid").unwrap().code,
            Some(ErrorCode::NotAuthorised),
            "{label}"
        );
    }

    // 5. B6 authority fence (`unauthorised`) on accepted motivation requests:
    //    even if agency returns Accept with valid world lease, B6 refuses BEFORE touching the world when:
    //    (a) actor is claimed by "host:view" via `hand_off`,
    //    (b) another graph holds execution authority over the requested operation, or
    //    (c) another controller holds `family::DECISIONS` Decision authority.
    for case in [
        "claimed-by-host",
        "rival-operation-grant",
        "rival-decision-controller",
    ] {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:mot_fence", &slots, &[&world]).unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        match case {
            "claimed-by-host" => {
                comp.register_decision_controller("agent:jessen", "agency:1")
                    .unwrap();
                let mut ho = HandoffAgency {
                    leases: LeaseManager::new(),
                    checkpoints: Vec::new(),
                    supports: 1,
                };
                ho.leases.grant("agent:jessen", "executor:default").unwrap();
                comp.hand_off(
                    &mut ho,
                    HandoffRequest {
                        actor_id: "agent:jessen".into(),
                        operation_id: "ho:1".into(),
                        from_executor: "executor:default".into(),
                        to_executor: "host:view".into(),
                        revoked_epoch: 1,
                        granted_epoch: 2,
                        checkpoint_version: 1,
                        checkpoint: Value::map([]),
                        resource_claims: Vec::new(),
                    },
                )
                .unwrap();
            }
            "rival-operation-grant" => {
                comp.register_decision_controller("agent:jessen", "agency:1")
                    .unwrap();
                comp.assign_execution_authority(
                    "example:act",
                    Some("individual:jessen"),
                    "graph:rival",
                )
                .unwrap();
            }
            "rival-decision-controller" => {
                comp.register_decision_controller("agent:jessen", "controller:other")
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let mut ag = ScriptedFencedAgency::default();
        ag.default_narrative_answer = Some(InterventionDecision::Accept);
        ag.decision_auth
            .insert("agent:jessen".into(), ("agency:1".into(), 1));
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:fenced",
                "graph:story",
                "example:act",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(
            routing(&r1, "req:fenced"),
            "NOT_AUTHORISED".into(),
            "{case}: B6 authority fence refuses accepted motivation request"
        );
        assert!(
            ag.auth_queried.is_empty(),
            "{case}: decision_authorization not queried when B6 fences request"
        );
        if case == "rival-decision-controller" {
            assert!(
                ag.asked.is_empty(),
                "{case}: non-controller agency must not be asked narrative_request"
            );
        }
        assert!(
            world.admitted.is_empty() && world.committed.is_empty(),
            "{case}: world never saw the fenced request"
        );
        assert!(
            nar.inputs
                .iter()
                .any(|(_, ty, p)| ty == nexus::contract::INPUT_RECORD_TASK_RESULT
                    && p.get("request_id") == Some(&"req:fenced".into())
                    && p.get("status") == Some(&"failed".into())),
            "{case}: narrative told failed"
        );
    }

    // 6. Coexistence: while `graph:gallows` holds a disjoint execution partition over `example:hang` for
    //    `individual:jessen`, an accepted motivation request from `graph:story` for a different action `example:act`
    //    naming `agent:jessen` commits under `agency:1`'s whole-actor lease epoch 1 while `example:hang` commits under
    //    `graph:gallows`'s partition epoch 1.
    {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:coex", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.assign_execution_authority("example:hang", Some("individual:jessen"), "graph:gallows")
            .unwrap();
        let mut ag = ScriptedFencedAgency::default();
        ag.default_narrative_answer = Some(InterventionDecision::Accept);
        ag.decision_auth
            .insert("agent:jessen".into(), ("agency:1".into(), 1));
        let mut nar = AskingNarrative {
            requests: vec![
                graph_request(
                    "req:direct_hang",
                    "graph:gallows",
                    "example:hang",
                    "agent:jessen",
                ),
                graph_request("req:mot_act", "graph:story", "example:act", "agent:jessen"),
            ],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(routing(&r1, "req:direct_hang"), "queued".into());
        assert_eq!(routing(&r1, "req:mot_act"), "queued".into());
        assert_eq!(
            ag.asked,
            vec!["req:mot_act".to_string()],
            "only unassigned request was put to decision authority"
        );
        nar.requests.clear();
        let r2 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
            .unwrap();
        assert_eq!(delivered_status(&r2, "req:direct_hang"), "completed".into());
        assert_eq!(delivered_status(&r2, "req:mot_act"), "completed".into());
        assert_eq!(world.committed.len(), 2);
    }
}

#[test]
fn nx01_t2_b6_motivation_request_checks_decision_controller_before_asking_agency_across_all_answers_and_names(
) {
    // NX-01.T2: "An unauthorized or rejected intent does not mutate the world. The caller receives a defined outcome."
    // NEXUS §7 / AUTH-005: "Decision authority shall have one active controller per agent and scope."
    // NEXUS §14: "Motivation requests shall use an authorized goal or commitment interface with explicit
    // acceptance/refusal rules. A CNG request shall not override agent decisions implicitly." GEN-04, GEN-05, NEXUS §19.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &["example:act", "example:hang"];
    let routed_entry = |report: &TickReport, request_id: &str| {
        report
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id))
            .cloned()
            .expect("routed entry present")
    };
    let task_result_code = |nar: &AskingNarrative, request_id: &str| -> (String, String) {
        let (_, _, payload) = nar
            .inputs
            .iter()
            .find(|(_, ty, p)| {
                ty == nexus::contract::INPUT_RECORD_TASK_RESULT
                    && p.get("request_id").and_then(Value::as_str) == Some(request_id)
            })
            .expect("narrative received task result");
        (
            payload
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            payload
                .get("result")
                .and_then(|r| r.get("code"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        )
    };

    #[derive(Clone, Copy)]
    enum ControllerReg {
        ByAgentId,
        ByWorldEntity,
        WholeFamilyNone,
    }
    #[derive(Clone, Copy)]
    enum AgencyMode {
        Accept,
        Defer,
        RefuseDeclined,
        DefaultNone,
        FaultOnAsk,
        Suspended,
        Omitted,
        EmptySlot,
    }

    // 1. Every combination of controller registration, actor naming (agent id, world entity, and unregistered under
    //    whole-family controller), and agency response/state: `agency:1` is NEVER asked (`ag.asked.is_empty()`),
    //    `decision_authorization` is NEVER queried (`ag.auth_queried.is_empty()`), B6 refuses `NOT_AUTHORISED` with
    //    `status: "failed"`, tells narrative `failed / NOT_AUTHORISED`, and leaves the world completely untouched.
    for (reg_label, reg) in [
        ("ctrl-by-agent", ControllerReg::ByAgentId),
        ("ctrl-by-entity", ControllerReg::ByWorldEntity),
        ("ctrl-whole-family", ControllerReg::WholeFamilyNone),
    ] {
        let actor_names: &[&str] = match reg {
            ControllerReg::WholeFamilyNone => &["agent:jessen", "individual:jessen", "stranger:1"],
            _ => &["agent:jessen", "individual:jessen"],
        };
        for &req_actor in actor_names {
            for (mode_label, mode) in [
                ("accept", AgencyMode::Accept),
                ("defer", AgencyMode::Defer),
                ("refuse-declined", AgencyMode::RefuseDeclined),
                ("default-none", AgencyMode::DefaultNone),
                ("fault-on-ask", AgencyMode::FaultOnAsk),
                ("suspended", AgencyMode::Suspended),
                ("omitted", AgencyMode::Omitted),
                ("empty-slot", AgencyMode::EmptySlot),
            ] {
                let case = format!("{reg_label}/{req_actor}/{mode_label}");
                let mut world = FencedWorld::new(
                    "fenced:1",
                    &["individual:jessen", "individual:kessler", "stranger:1"],
                    schemas,
                );
                world.register_actor_lease("individual:jessen", "agency:1");
                world.register_actor_lease("individual:kessler", "agency:1");
                world.register_actor_lease("stranger:1", "agency:1");

                let use_slots = if matches!(mode, AgencyMode::EmptySlot) {
                    Slots {
                        agency: None,
                        ..slots.clone()
                    }
                } else {
                    slots.clone()
                };
                let mut comp = Composition::new("sess:ctrl", &use_slots, &[&world]).unwrap();
                comp.register_identity("agent:jessen", "individual:jessen")
                    .unwrap();
                comp.register_identity("agent:kessler", "individual:kessler")
                    .unwrap();
                match reg {
                    ControllerReg::ByAgentId => comp
                        .register_decision_controller("agent:jessen", "controller:other")
                        .unwrap(),
                    ControllerReg::ByWorldEntity => comp
                        .register_decision_controller("individual:jessen", "controller:other")
                        .unwrap(),
                    ControllerReg::WholeFamilyNone => {
                        comp.ownership
                            .register(
                                family::DECISIONS,
                                Authority::Decision,
                                "controller:other",
                                None,
                            )
                            .unwrap();
                    }
                }
                if !matches!(reg, ControllerReg::WholeFamilyNone)
                    && !matches!(mode, AgencyMode::EmptySlot)
                {
                    comp.register_decision_controller("agent:kessler", "agency:1")
                        .unwrap();
                }
                if matches!(mode, AgencyMode::Suspended) {
                    comp.coordinator.suspend_scope("agency:1");
                }

                let mut ag = ScriptedFencedAgency::default();
                ag.decision_auth
                    .insert("agent:jessen".into(), ("agency:1".into(), 1));
                ag.decision_auth
                    .insert("individual:jessen".into(), ("agency:1".into(), 1));
                ag.decision_auth
                    .insert("stranger:1".into(), ("agency:1".into(), 1));
                ag.decision_auth
                    .insert("agent:kessler".into(), ("agency:1".into(), 1));
                match mode {
                    AgencyMode::Accept => {
                        ag.default_narrative_answer = Some(InterventionDecision::Accept)
                    }
                    AgencyMode::Defer => {
                        ag.default_narrative_answer = Some(InterventionDecision::Defer)
                    }
                    AgencyMode::RefuseDeclined => {
                        ag.default_narrative_answer = Some(InterventionDecision::Refuse {
                            reason: "DECLINED".into(),
                        })
                    }
                    AgencyMode::DefaultNone => ag.default_narrative_answer = None,
                    AgencyMode::FaultOnAsk => {
                        ag.fail_narrative_request = Some(ErrorCode::ProviderUnavailable)
                    }
                    AgencyMode::Suspended | AgencyMode::Omitted | AgencyMode::EmptySlot => {
                        ag.default_narrative_answer = Some(InterventionDecision::Accept);
                    }
                }

                let mut nar = AskingNarrative {
                    requests: vec![graph_request(
                        "req:other",
                        "graph:story",
                        "example:act",
                        req_actor,
                    )],
                    inputs: Vec::new(),
                };
                let world_hash_before = nexus::Checkpoint::state_hash(&world);
                let rep = match mode {
                    AgencyMode::Omitted | AgencyMode::EmptySlot => comp
                        .step_tick(&mut world, None, Some(&mut nar), &obs, 1, 100)
                        .unwrap(),
                    _ => comp
                        .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
                        .unwrap(),
                };

                assert!(ag.asked.is_empty(), "{case}: non-controller agency must NEVER be asked narrative_request; asked={:?}", ag.asked);
                assert!(
                    ag.auth_queried.is_empty(),
                    "{case}: decision_authorization must NEVER be queried; queried={:?}",
                    ag.auth_queried
                );
                let entry = routed_entry(&rep, "req:other");
                assert_eq!(
                    entry.get("outcome").and_then(Value::as_str),
                    Some("NOT_AUTHORISED"),
                    "{case}: {entry:?}"
                );
                assert_eq!(
                    entry.get("status").and_then(Value::as_str),
                    Some("failed"),
                    "{case}: {entry:?}"
                );
                assert_eq!(
                    task_result_code(&nar, "req:other"),
                    ("failed".into(), "NOT_AUTHORISED".into()),
                    "{case}"
                );
                assert!(
                    world.admitted.is_empty() && world.committed.is_empty(),
                    "{case}: nothing unauthorized reaches or mutates world (GEN-05)"
                );
                assert_eq!(world.events.len(), 0, "{case}: zero world events committed");
                let _ = world_hash_before;
            }
        }
    }

    // 2. Control actor (`agent:kessler`, controller `"agency:1"`) on the SAME tick as `agent:jessen` (`controller:other`),
    //    plus GEN-04 checkpoint/restore parity AND NEXUS §19 replay:
    //    `agency:1` is asked ONLY for `agent:kessler` (never `agent:jessen`), `agent:kessler` commits once,
    //    `agent:jessen` is refused `NOT_AUTHORISED` without asking `agency:1`, and restored & replayed runs match bit-for-bit.
    for (label, jessen_name) in [
        ("same-tick-agent-id", "agent:jessen"),
        ("same-tick-world-entity", "individual:jessen"),
    ] {
        let mut world = FencedWorld::new(
            "fenced:1",
            &["individual:jessen", "individual:kessler"],
            schemas,
        );
        world.register_actor_lease("individual:jessen", "agency:1");
        world.register_actor_lease("individual:kessler", "agency:1");
        let mut comp = Composition::new("sess:ctrl_mix", &slots, &[&world]).unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.register_identity("agent:kessler", "individual:kessler")
            .unwrap();
        comp.register_decision_controller("agent:jessen", "controller:other")
            .unwrap();
        comp.register_decision_controller("agent:kessler", "agency:1")
            .unwrap();

        let saved_w = nexus::Checkpoint::export_checkpoint(&world).unwrap();
        let saved_c = comp.checkpoint();
        let mut replay_world = world.clone();
        let mut record = comp
            .begin_run(&world, BTreeMap::new(), Value::Null)
            .unwrap();

        let mut ag = ScriptedFencedAgency::default();
        ag.default_narrative_answer = Some(InterventionDecision::Accept);
        ag.decision_auth
            .insert("agent:jessen".into(), ("agency:1".into(), 1));
        ag.decision_auth
            .insert("agent:kessler".into(), ("agency:1".into(), 1));
        let mut nar = AskingNarrative {
            requests: vec![
                graph_request("req:jessen", "graph:story", "example:act", jessen_name),
                graph_request("req:kessler", "graph:story", "example:act", "agent:kessler"),
            ],
            inputs: Vec::new(),
        };

        let r1 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                1,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(
            ag.asked,
            vec!["req:kessler".to_string()],
            "{label}: ONLY kessler was asked, NEVER jessen"
        );
        assert_eq!(
            routed_entry(&r1, "req:jessen")
                .get("outcome")
                .and_then(Value::as_str),
            Some("NOT_AUTHORISED"),
            "{label}"
        );
        assert_eq!(
            routed_entry(&r1, "req:jessen")
                .get("status")
                .and_then(Value::as_str),
            Some("failed"),
            "{label}"
        );
        assert_eq!(
            task_result_code(&nar, "req:jessen"),
            ("failed".into(), "NOT_AUTHORISED".into()),
            "{label}"
        );
        assert_eq!(routing(&r1, "req:kessler"), "queued".into(), "{label}");
        assert_eq!(world.admitted.len(), 1, "{label}: only kessler admitted");
        assert_eq!(
            world.admitted[0].actor_ref.as_deref(),
            Some("individual:kessler"),
            "{label}"
        );

        nar.requests.clear();
        let r2 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                2,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(
            world.committed.len(),
            1,
            "{label}: only kessler committed once"
        );
        assert_eq!(
            world.committed[0].actor_ref.as_deref(),
            Some("individual:kessler"),
            "{label}"
        );
        assert_eq!(
            r2.routed_requests
                .iter()
                .find(|r| r.get("request_id") == Some(&"req:kessler".into()))
                .and_then(|r| r.get("status").and_then(Value::as_str)),
            Some("completed"),
            "{label}"
        );

        // GEN-04: checkpoint before + restore after equals uninterrupted run.
        let mut world_r = FencedWorld::new(
            "fenced:1",
            &["individual:jessen", "individual:kessler"],
            schemas,
        );
        nexus::Checkpoint::restore_checkpoint(&mut world_r, &saved_w).unwrap();
        let mut comp_r = Composition::new("sess:ctrl_mix", &slots, &[&world_r]).unwrap();
        comp_r.restore(&saved_c).unwrap();
        let mut ag_r = ScriptedFencedAgency::default();
        ag_r.default_narrative_answer = Some(InterventionDecision::Accept);
        ag_r.decision_auth
            .insert("agent:jessen".into(), ("agency:1".into(), 1));
        ag_r.decision_auth
            .insert("agent:kessler".into(), ("agency:1".into(), 1));
        let mut nar_r = AskingNarrative {
            requests: vec![
                graph_request("req:jessen", "graph:story", "example:act", jessen_name),
                graph_request("req:kessler", "graph:story", "example:act", "agent:kessler"),
            ],
            inputs: Vec::new(),
        };
        let rr1 = comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                1,
                100,
            )
            .unwrap();
        nar_r.requests.clear();
        let rr2 = comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                2,
                100,
            )
            .unwrap();
        assert_eq!(
            ag_r.asked, ag.asked,
            "{label}: restored asked matches uninterrupted"
        );
        assert_eq!(
            rr1.routed_requests, r1.routed_requests,
            "{label}: restored tick 1 routing matches"
        );
        assert_eq!(
            rr2.routed_requests, r2.routed_requests,
            "{label}: restored tick 2 routing matches"
        );
        assert_eq!(
            nexus::Checkpoint::state_hash(&world_r),
            nexus::Checkpoint::state_hash(&world),
            "{label}: restored world hash matches"
        );
        assert_eq!(
            comp_r.checkpoint().get("state_hash"),
            comp.checkpoint().get("state_hash"),
            "{label}: restored coordinator hash matches"
        );

        // NEXUS §19: replay matches with zero live dispatch.
        let replayed = Composition::replay_with(
            &record,
            &slots,
            &mut replay_world,
            nexus::record::ReplayParts::default(),
            &BTreeMap::new(),
            &Value::Null,
        )
        .unwrap();
        assert!(
            replayed.is_ok(),
            "{label}: replay must succeed: {replayed:?}"
        );
        assert_eq!(
            nexus::Checkpoint::state_hash(&replay_world),
            nexus::Checkpoint::state_hash(&world),
            "{label}: replay world hash matches live"
        );
    }
}

#[test]
fn nx01_t2_unauthorised_agrees_with_disjoint_effective_execution_holder_on_agency_carveout() {
    // NX-01.T2: "An unauthorized or rejected intent does not mutate the world. The caller receives a defined outcome."
    // NEXUS §7: "Separate write authority, read authority, decision authority, and execution authority."
    // NEXUS §13, §14, AUTH-005, AUTH-006, ED-A020, I-14, GEN-04, GEN-05, NEXUS §19.
    // When whole-actor `family::DECISIONS` execution authority was handed to another executor ("graph:a" or "host:view")
    // and an explicit execution assignment carves `example:act` out to the agency ("agency:1") or one of its executors
    // ("executor:default") — by world entity, by agent id, for any actor (`None`), or via content `declare_operations` —
    // `effective_execution_holder` and `unauthorised` agree:
    //   1. the displaced `family::DECISIONS` holder's partition on `example:act` is revoked before commit (I-14);
    //   2. `agency:1`'s B2 intents and accepted B6 motivation requests for `example:act` (by agent id or world entity)
    //      pass `unauthorised` and commit once;
    //   3. unassigned `example:hang` remains fenced by `family::DECISIONS` (`NOT_AUTHORISED` for agency, direct for `graph:a`);
    //   4. releasing the carve-out restores `family::DECISIONS` fencing on `example:act`;
    //   5. checkpoint/restore (GEN-04) and recorded replay (NEXUS §19) match bit-for-bit.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &["example:act", "example:hang"];
    let make_handoff =
        |actor: &str, op: &str, from: &str, to: &str, revoked: u64, granted: u64| HandoffRequest {
            actor_id: actor.into(),
            operation_id: op.into(),
            from_executor: from.into(),
            to_executor: to.into(),
            revoked_epoch: revoked,
            granted_epoch: granted,
            checkpoint_version: 1,
            checkpoint: Value::map([]),
            resource_claims: Vec::new(),
        };
    let make_agency_intent = |op_id: &str, action: &str, actor: &str, tick: Tick| Intent {
        operation_id: op_id.into(),
        issuer_id: "agency:1".into(),
        actor_ref: Some(actor.into()),
        action_type: action.into(),
        schema_version: 1,
        effective_tick: Some(tick),
        expected_revisions: BTreeMap::new(),
        execution_epoch: Some(1),
        parameters: Value::map([("by", actor.into())]),
    };
    let delivered_status = |report: &TickReport, request_id: &str| {
        report
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id))
            .and_then(|r| r.get("status").cloned())
            .unwrap_or(Value::Null)
    };

    #[derive(Clone, Copy)]
    enum CarveKind {
        EntityKeyed,
        AgentKeyed,
        AnyActorNone,
        ContentDeclared,
    }

    for (whole_label, whole_holder) in [
        ("whole-graph-a", "graph:a"),
        ("whole-host-view", "host:view"),
    ] {
        for (carve_holder_label, carve_holder) in [
            ("to-agency", "agency:1"),
            ("to-agency-executor", "executor:default"),
        ] {
            for (kind_label, kind) in [
                ("entity", CarveKind::EntityKeyed),
                ("agent", CarveKind::AgentKeyed),
                ("any-none", CarveKind::AnyActorNone),
                ("content", CarveKind::ContentDeclared),
            ] {
                let case = format!("{whole_label}/{carve_holder_label}/{kind_label}");
                let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
                world.register_actor_lease("individual:jessen", "agency:1");
                let mut comp = Composition::new("sess:carve_ag", &slots, &[&world]).unwrap();
                comp.register_decision_controller("agent:jessen", "agency:1")
                    .unwrap();
                comp.register_identity("agent:jessen", "individual:jessen")
                    .unwrap();
                let mut ho = HandoffAgency {
                    leases: LeaseManager::new(),
                    checkpoints: Vec::new(),
                    supports: 1,
                };
                ho.leases.grant("agent:jessen", "executor:default").unwrap();
                // Hand family::DECISIONS execution authority to `whole_holder`; also learns "executor:default" in `agency_executors`.
                comp.hand_off(
                    &mut ho,
                    make_handoff(
                        "agent:jessen",
                        "ho:1",
                        "executor:default",
                        whole_holder,
                        1,
                        2,
                    ),
                )
                .unwrap();

                let mut replay_world = world.clone();
                let mut record = comp
                    .begin_run(&world, BTreeMap::new(), Value::Null)
                    .unwrap();
                let saved_w_pre = nexus::Checkpoint::export_checkpoint(&world).unwrap();
                let saved_c_pre = comp.checkpoint();

                let apply_carve = |c: &mut Composition| match kind {
                    CarveKind::EntityKeyed => c
                        .assign_execution_authority(
                            "example:act",
                            Some("individual:jessen"),
                            carve_holder,
                        )
                        .unwrap(),
                    CarveKind::AgentKeyed => c
                        .assign_execution_authority(
                            "example:act",
                            Some("agent:jessen"),
                            carve_holder,
                        )
                        .unwrap(),
                    CarveKind::AnyActorNone => c
                        .assign_execution_authority("example:act", None, carve_holder)
                        .unwrap(),
                    CarveKind::ContentDeclared => {
                        let def = Value::map([
                            ("authority", "execution".into()),
                            ("holder", carve_holder.into()),
                            ("operations", Value::List(vec!["example:act".into()])),
                            ("actors", Value::List(vec!["individual:jessen".into()])),
                        ]);
                        c.declare_operations(&direct_execution_vocabulary(def))
                            .unwrap();
                    }
                };
                let release_carve = |c: &mut Composition| match kind {
                    CarveKind::EntityKeyed | CarveKind::ContentDeclared => c
                        .release_execution_authority("example:act", Some("individual:jessen"))
                        .unwrap(),
                    CarveKind::AgentKeyed => c
                        .release_execution_authority("example:act", Some("agent:jessen"))
                        .unwrap(),
                    CarveKind::AnyActorNone => {
                        c.release_execution_authority("example:act", None).unwrap()
                    }
                };

                // Tick 1 (before carve-out): if whole_holder is "graph:a", it queues direct execution of `example:act`
                // (epoch 1 partition) and `example:hang` (epoch 1 partition).
                let mut ag = ScriptedFencedAgency::default();
                ag.default_narrative_answer = Some(InterventionDecision::Accept);
                ag.decision_auth
                    .insert("agent:jessen".into(), ("agency:1".into(), 1));
                let mut nar = AskingNarrative {
                    requests: if whole_holder == "graph:a" {
                        vec![graph_request(
                            "req:ga_act_pre",
                            "graph:a",
                            "example:act",
                            "agent:jessen",
                        )]
                    } else {
                        Vec::new()
                    },
                    inputs: Vec::new(),
                };
                let r1 = comp
                    .step_tick_recorded(
                        None,
                        &mut world,
                        Some(&mut ag),
                        Some(&mut nar),
                        &obs,
                        1,
                        100,
                        &mut record,
                    )
                    .unwrap();
                if whole_holder == "graph:a" {
                    assert_eq!(routing(&r1, "req:ga_act_pre"), "queued".into(), "{case}");
                    assert_eq!(
                        world
                            .decision_leases
                            .current_scoped("individual:jessen", "example:act")
                            .map(|l| (l.active, l.epoch)),
                        Some((true, 1)),
                        "{case}: graph:a holds epoch-1 partition before carve-out"
                    );
                }

                // Carve out `example:act` to `carve_holder` ("agency:1" or "executor:default")!
                apply_carve(&mut comp);
                let saved_w_mid = nexus::Checkpoint::export_checkpoint(&world).unwrap();
                let saved_c_mid = comp.checkpoint();

                // Tick 2 (with carve-out active):
                // - B3 revokes graph:a's epoch-1 partition on `example:act` (so `req:ga_act_pre` fails NOT_AUTHORISED at commit).
                // - Agency's B2 intent for `example:act` (naming world entity) PASSES `unauthorised` and COMMITS ONCE!
                // - Agency's B2 intent for `example:hang` (NOT carved out) is REFUSED `NOT_AUTHORISED` at B3!
                // - B6: `graph:story` RequestMotivation for `example:act` (naming agent id) is accepted by `agency:1`,
                //   PASSES `unauthorised`, and is QUEUED under `agency:1`'s lease!
                // - B6: `graph:story` RequestMotivation for `example:hang` (NOT carved out) is accepted by `agency:1` and
                //   REFUSED `NOT_AUTHORISED` by `unauthorised` before touching world!
                // - B6: if `whole_holder == "graph:a"`, `graph:a`'s request for `example:hang` is STILL direct execution (queued).
                ag.script.insert(
                    2,
                    vec![
                        make_agency_intent("op:b2_act", "example:act", "individual:jessen", 2),
                        make_agency_intent("op:b2_hang", "example:hang", "individual:jessen", 2),
                    ],
                );
                nar.requests = vec![
                    graph_request("req:mot_act", "graph:story", "example:act", "agent:jessen"),
                    graph_request(
                        "req:mot_hang",
                        "graph:story",
                        "example:hang",
                        "agent:jessen",
                    ),
                ];
                if whole_holder == "graph:a" {
                    nar.requests.push(graph_request(
                        "req:ga_hang",
                        "graph:a",
                        "example:hang",
                        "agent:jessen",
                    ));
                }
                let r2 = comp
                    .step_tick_recorded(
                        None,
                        &mut world,
                        Some(&mut ag),
                        Some(&mut nar),
                        &obs,
                        2,
                        100,
                        &mut record,
                    )
                    .unwrap();

                if whole_holder == "graph:a" {
                    assert_eq!(
                        world.decision_leases.current_scoped("individual:jessen", "example:act").map(|l| (l.active, l.epoch)),
                        Some((false, 1)),
                        "{case}: graph:a's partition on example:act must be revoked by carve-out (I-14)"
                    );
                    assert_eq!(
                        delivered_status(&r2, "req:ga_act_pre"),
                        "rejected".into(),
                        "{case}: pre-carveout epoch-1 intent rejected"
                    );
                    assert!(
                        !world
                            .committed
                            .iter()
                            .any(|i| i.operation_id == "sess:carve_ag:request:req:ga_act_pre"),
                        "{case}: stale epoch-1 must not commit"
                    );
                    assert_eq!(
                        routing(&r2, "req:ga_hang"),
                        "queued".into(),
                        "{case}: graph:a still executes example:hang directly"
                    );
                }
                assert_eq!(
                    world
                        .committed
                        .iter()
                        .filter(|i| i.operation_id == "op:b2_act")
                        .count(),
                    1,
                    "{case}: agency B2 carved-out example:act must commit once; submitted={:?}",
                    r2.submitted_receipts
                );
                assert!(
                    !world
                        .admitted
                        .iter()
                        .any(|i| i.operation_id == "op:b2_hang"),
                    "{case}: unassigned example:hang must be fenced at B3 and never reach world"
                );
                assert_eq!(
                    r2.submitted_receipts
                        .iter()
                        .find(|r| r.operation_id == "op:b2_hang")
                        .and_then(|r| r.code),
                    Some(ErrorCode::NotAuthorised),
                    "{case}: B3 refuses unassigned example:hang NOT_AUTHORISED"
                );
                assert_eq!(routing(&r2, "req:mot_act"), "queued".into(), "{case}: accepted motivation request for carved-out example:act passes unauthorised");
                assert_eq!(routing(&r2, "req:mot_hang"), "NOT_AUTHORISED".into(), "{case}: accepted motivation request for unassigned example:hang stays fenced by family::DECISIONS");

                // Tick 3: tick-2 motivation request `req:mot_act` commits once (and `req:ga_hang` if graph:a).
                // Also test an agency B2 intent for `example:act` naming `agent:jessen` (wait: FencedWorld leases by
                // world entity, so also verify `unauthorised` allows agent-id B2 intent before world submission!).
                ag.script.clear();
                nar.requests.clear();
                let r3 = comp
                    .step_tick_recorded(
                        None,
                        &mut world,
                        Some(&mut ag),
                        Some(&mut nar),
                        &obs,
                        3,
                        100,
                        &mut record,
                    )
                    .unwrap();
                assert_eq!(
                    delivered_status(&r3, "req:mot_act"),
                    "completed".into(),
                    "{case}: carved-out motivation request commits once"
                );
                assert_eq!(
                    world
                        .committed
                        .iter()
                        .filter(|i| i.operation_id == "sess:carve_ag:request:req:mot_act")
                        .count(),
                    1,
                    "{case}: committed once"
                );
                if whole_holder == "graph:a" {
                    assert_eq!(
                        delivered_status(&r3, "req:ga_hang"),
                        "completed".into(),
                        "{case}: graph:a's example:hang commits once"
                    );
                }

                // Tick 4 (after releasing the carve-out): `example:act` reverts to `whole_holder` via `family::DECISIONS`.
                // Agency's B2 intent AND accepted motivation request for `example:act` are refused `NOT_AUTHORISED` again!
                release_carve(&mut comp);
                ag.script.insert(
                    4,
                    vec![make_agency_intent(
                        "op:b2_act_post_rel",
                        "example:act",
                        "individual:jessen",
                        4,
                    )],
                );
                nar.requests = vec![graph_request(
                    "req:mot_act_post_rel",
                    "graph:story",
                    "example:act",
                    "agent:jessen",
                )];
                if whole_holder == "graph:a" {
                    nar.requests.push(graph_request(
                        "req:ga_act_reclaimed",
                        "graph:a",
                        "example:act",
                        "agent:jessen",
                    ));
                }
                let r4 = comp
                    .step_tick_recorded(
                        None,
                        &mut world,
                        Some(&mut ag),
                        Some(&mut nar),
                        &obs,
                        4,
                        100,
                        &mut record,
                    )
                    .unwrap();
                assert!(
                    !world
                        .admitted
                        .iter()
                        .any(|i| i.operation_id == "op:b2_act_post_rel"),
                    "{case}: after release, B3 fences example:act again"
                );
                assert_eq!(
                    r4.submitted_receipts
                        .iter()
                        .find(|r| r.operation_id == "op:b2_act_post_rel")
                        .and_then(|r| r.code),
                    Some(ErrorCode::NotAuthorised),
                    "{case}"
                );
                assert_eq!(
                    routing(&r4, "req:mot_act_post_rel"),
                    "NOT_AUTHORISED".into(),
                    "{case}: after release, B6 fences example:act again"
                );
                if whole_holder == "graph:a" {
                    assert_eq!(
                        routing(&r4, "req:ga_act_reclaimed"),
                        "queued".into(),
                        "{case}: graph:a reclaims direct execution at epoch 2"
                    );
                    let reclaimed = world
                        .admitted
                        .iter()
                        .find(|i| i.operation_id == "sess:carve_ag:request:req:ga_act_reclaimed")
                        .unwrap();
                    assert_eq!(
                        reclaimed.execution_epoch,
                        Some(2),
                        "{case}: fresh epoch 2 after epoch 1 revocation"
                    );
                }

                // GEN-04 (a): checkpoint taken BEFORE carve-out + restore matches uninterrupted run.
                {
                    let mut world_r = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
                    nexus::Checkpoint::restore_checkpoint(&mut world_r, &saved_w_pre).unwrap();
                    let mut comp_r =
                        Composition::new("sess:carve_ag", &slots, &[&world_r]).unwrap();
                    comp_r.restore(&saved_c_pre).unwrap();
                    let mut ag_r = ScriptedFencedAgency::default();
                    ag_r.default_narrative_answer = Some(InterventionDecision::Accept);
                    ag_r.decision_auth
                        .insert("agent:jessen".into(), ("agency:1".into(), 1));
                    let mut nar_r = AskingNarrative {
                        requests: if whole_holder == "graph:a" {
                            vec![graph_request(
                                "req:ga_act_pre",
                                "graph:a",
                                "example:act",
                                "agent:jessen",
                            )]
                        } else {
                            Vec::new()
                        },
                        inputs: Vec::new(),
                    };
                    comp_r
                        .step_tick(
                            &mut world_r,
                            Some(&mut ag_r),
                            Some(&mut nar_r),
                            &obs,
                            1,
                            100,
                        )
                        .unwrap();
                    apply_carve(&mut comp_r);
                    ag_r.script.insert(
                        2,
                        vec![
                            make_agency_intent("op:b2_act", "example:act", "individual:jessen", 2),
                            make_agency_intent(
                                "op:b2_hang",
                                "example:hang",
                                "individual:jessen",
                                2,
                            ),
                        ],
                    );
                    nar_r.requests = vec![
                        graph_request("req:mot_act", "graph:story", "example:act", "agent:jessen"),
                        graph_request(
                            "req:mot_hang",
                            "graph:story",
                            "example:hang",
                            "agent:jessen",
                        ),
                    ];
                    if whole_holder == "graph:a" {
                        nar_r.requests.push(graph_request(
                            "req:ga_hang",
                            "graph:a",
                            "example:hang",
                            "agent:jessen",
                        ));
                    }
                    comp_r
                        .step_tick(
                            &mut world_r,
                            Some(&mut ag_r),
                            Some(&mut nar_r),
                            &obs,
                            2,
                            100,
                        )
                        .unwrap();
                    ag_r.script.clear();
                    nar_r.requests.clear();
                    comp_r
                        .step_tick(
                            &mut world_r,
                            Some(&mut ag_r),
                            Some(&mut nar_r),
                            &obs,
                            3,
                            100,
                        )
                        .unwrap();
                    release_carve(&mut comp_r);
                    ag_r.script.insert(
                        4,
                        vec![make_agency_intent(
                            "op:b2_act_post_rel",
                            "example:act",
                            "individual:jessen",
                            4,
                        )],
                    );
                    nar_r.requests = vec![graph_request(
                        "req:mot_act_post_rel",
                        "graph:story",
                        "example:act",
                        "agent:jessen",
                    )];
                    if whole_holder == "graph:a" {
                        nar_r.requests.push(graph_request(
                            "req:ga_act_reclaimed",
                            "graph:a",
                            "example:act",
                            "agent:jessen",
                        ));
                    }
                    comp_r
                        .step_tick(
                            &mut world_r,
                            Some(&mut ag_r),
                            Some(&mut nar_r),
                            &obs,
                            4,
                            100,
                        )
                        .unwrap();
                    assert_eq!(
                        nexus::Checkpoint::state_hash(&world_r),
                        nexus::Checkpoint::state_hash(&world),
                        "{case}: pre-restore world hash matches"
                    );
                    assert_eq!(
                        comp_r.checkpoint().get("state_hash"),
                        comp.checkpoint().get("state_hash"),
                        "{case}: pre-restore coordinator hash matches"
                    );
                }

                // GEN-04 (b): checkpoint taken WITH carve-out active + restore matches uninterrupted run.
                {
                    let mut world_r = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
                    nexus::Checkpoint::restore_checkpoint(&mut world_r, &saved_w_mid).unwrap();
                    let mut comp_r =
                        Composition::new("sess:carve_ag", &slots, &[&world_r]).unwrap();
                    comp_r.restore(&saved_c_mid).unwrap();
                    let mut ag_r = ScriptedFencedAgency::default();
                    ag_r.default_narrative_answer = Some(InterventionDecision::Accept);
                    ag_r.decision_auth
                        .insert("agent:jessen".into(), ("agency:1".into(), 1));
                    ag_r.script.insert(
                        2,
                        vec![
                            make_agency_intent("op:b2_act", "example:act", "individual:jessen", 2),
                            make_agency_intent(
                                "op:b2_hang",
                                "example:hang",
                                "individual:jessen",
                                2,
                            ),
                        ],
                    );
                    let mut nar_r = AskingNarrative {
                        requests: vec![
                            graph_request(
                                "req:mot_act",
                                "graph:story",
                                "example:act",
                                "agent:jessen",
                            ),
                            graph_request(
                                "req:mot_hang",
                                "graph:story",
                                "example:hang",
                                "agent:jessen",
                            ),
                        ],
                        inputs: Vec::new(),
                    };
                    if whole_holder == "graph:a" {
                        nar_r.requests.push(graph_request(
                            "req:ga_hang",
                            "graph:a",
                            "example:hang",
                            "agent:jessen",
                        ));
                    }
                    comp_r
                        .step_tick(
                            &mut world_r,
                            Some(&mut ag_r),
                            Some(&mut nar_r),
                            &obs,
                            2,
                            100,
                        )
                        .unwrap();
                    ag_r.script.clear();
                    nar_r.requests.clear();
                    comp_r
                        .step_tick(
                            &mut world_r,
                            Some(&mut ag_r),
                            Some(&mut nar_r),
                            &obs,
                            3,
                            100,
                        )
                        .unwrap();
                    release_carve(&mut comp_r);
                    ag_r.script.insert(
                        4,
                        vec![make_agency_intent(
                            "op:b2_act_post_rel",
                            "example:act",
                            "individual:jessen",
                            4,
                        )],
                    );
                    nar_r.requests = vec![graph_request(
                        "req:mot_act_post_rel",
                        "graph:story",
                        "example:act",
                        "agent:jessen",
                    )];
                    if whole_holder == "graph:a" {
                        nar_r.requests.push(graph_request(
                            "req:ga_act_reclaimed",
                            "graph:a",
                            "example:act",
                            "agent:jessen",
                        ));
                    }
                    comp_r
                        .step_tick(
                            &mut world_r,
                            Some(&mut ag_r),
                            Some(&mut nar_r),
                            &obs,
                            4,
                            100,
                        )
                        .unwrap();
                    assert_eq!(
                        nexus::Checkpoint::state_hash(&world_r),
                        nexus::Checkpoint::state_hash(&world),
                        "{case}: mid-restore world hash matches"
                    );
                    assert_eq!(
                        comp_r.checkpoint().get("state_hash"),
                        comp.checkpoint().get("state_hash"),
                        "{case}: mid-restore coordinator hash matches"
                    );
                }

                // NEXUS §19: recorded run replays identically with no live dispatch.
                let replayed = Composition::replay_with(
                    &record,
                    &slots,
                    &mut replay_world,
                    nexus::record::ReplayParts::default(),
                    &BTreeMap::new(),
                    &Value::Null,
                )
                .unwrap();
                assert!(
                    replayed.is_ok(),
                    "{case}: replay must succeed: {replayed:?}"
                );
                assert_eq!(
                    nexus::Checkpoint::state_hash(&replay_world),
                    nexus::Checkpoint::state_hash(&world),
                    "{case}: replay world hash matches live"
                );
            }
        }
    }

    // Negative control: even with `example:act` carved out to `agency:1`, if another controller holds `Authority::Decision`
    // (`AUTH-005`), both B3 agency intents and B6 motivation requests are refused `NOT_AUTHORISED` without asking `agency:1`.
    {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:carve_neg", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "controller:other")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.assign_execution_authority("example:act", Some("individual:jessen"), "agency:1")
            .unwrap();
        let mut ag = ScriptedFencedAgency::default();
        ag.default_narrative_answer = Some(InterventionDecision::Accept);
        ag.decision_auth
            .insert("agent:jessen".into(), ("agency:1".into(), 1));
        ag.script.insert(
            1,
            vec![make_agency_intent(
                "op:neg_b2",
                "example:act",
                "individual:jessen",
                1,
            )],
        );
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:neg_b6",
                "graph:story",
                "example:act",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert!(
            ag.asked.is_empty(),
            "non-controller agency must not be asked even with operation carve-out"
        );
        assert!(
            world.admitted.is_empty() && world.committed.is_empty(),
            "nothing unauthorized reaches world"
        );
        assert_eq!(
            r1.submitted_receipts
                .iter()
                .find(|r| r.operation_id == "op:neg_b2")
                .and_then(|r| r.code),
            Some(ErrorCode::NotAuthorised)
        );
        assert_eq!(routing(&r1, "req:neg_b6"), "NOT_AUTHORISED".into());
    }

    // Cross-name B2 symmetry & `register_agency_executor` scheduling/replay + `writes_decision_state` interaction:
    // On an unleased FencedWorld, an entity-keyed carve-out allows an agent-id B2 intent (and vice versa);
    // `register_agency_executor("executor:custom")` added after `begin_run` replays identically via `replay_with`
    // and reports a `scheduling` divergence on `agency_executors` when omitted in host-driven `Replay::step`.
    {
        let mut world = FencedWorld::new(
            "fenced:1",
            &["individual:jessen"],
            &["example:act", "example:hang", "example:set_belief"],
        );
        let mut comp = Composition::new("sess:carve_ext", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.declare_operations(&operations_vocabulary()).unwrap();
        let mut ho = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        ho.leases.grant("agent:jessen", "executor:default").unwrap();
        comp.hand_off(
            &mut ho,
            make_handoff(
                "agent:jessen",
                "ho:ext",
                "executor:default",
                "host:view",
                1,
                2,
            ),
        )
        .unwrap();

        let start_world = world.clone();
        let start_comp = comp.checkpoint();
        let mut record = comp
            .begin_run(&world, BTreeMap::new(), Value::Null)
            .unwrap();

        // Register a new agency executor AFTER begin_run and carve `example:act` out to it by world entity.
        comp.register_agency_executor("executor:custom");
        comp.assign_execution_authority(
            "example:act",
            Some("individual:jessen"),
            "executor:custom",
        )
        .unwrap();

        let mut ag = ScriptedFencedAgency::default();
        ag.default_narrative_answer = Some(InterventionDecision::Accept);
        ag.script.insert(
            1,
            vec![
                make_agency_intent("op:agent_id_act", "example:act", "agent:jessen", 1),
                make_agency_intent("op:entity_id_act", "example:act", "individual:jessen", 1),
                make_agency_intent("op:belief_ok", "example:set_belief", "agent:jessen", 1),
                make_agency_intent("op:hang_fenced", "example:hang", "agent:jessen", 1),
            ],
        );
        let mut nar = AskingNarrative {
            requests: vec![
                graph_request(
                    "req:bel",
                    "graph:story",
                    "example:set_belief",
                    "agent:jessen",
                ),
                graph_request(
                    "req:act_custom",
                    "graph:story",
                    "example:act",
                    "individual:jessen",
                ),
                graph_request(
                    "req:hang_blocked",
                    "graph:story",
                    "example:hang",
                    "agent:jessen",
                ),
            ],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                1,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:agent_id_act")
                .count(),
            1,
            "entity-keyed carve-out permits agent-id B2 intent"
        );
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:entity_id_act")
                .count(),
            1,
            "entity-keyed carve-out permits entity-id B2 intent"
        );
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:belief_ok")
                .count(),
            1,
            "writes_decision_state still allowed under host:view claim"
        );
        assert!(
            !world
                .admitted
                .iter()
                .any(|i| i.operation_id == "op:hang_fenced"),
            "unassigned action fenced"
        );
        assert_eq!(
            routing(&r1, "req:bel"),
            "queued".into(),
            "accepted belief write passes B6 fence under host:view claim"
        );
        assert_eq!(
            routing(&r1, "req:act_custom"),
            "queued".into(),
            "carved-out act for registered agency executor passes B6 fence"
        );
        assert_eq!(
            routing(&r1, "req:hang_blocked"),
            "NOT_AUTHORISED".into(),
            "unassigned action stays fenced at B6"
        );

        // Record-driven replay applies `agency_executors` from scheduling and reproduces identical world hash.
        let mut replay_world = start_world.clone();
        let replayed = Composition::replay_with(
            &record,
            &slots,
            &mut replay_world,
            nexus::record::ReplayParts::default(),
            &BTreeMap::new(),
            &Value::Null,
        )
        .unwrap();
        assert!(
            replayed.is_ok(),
            "replay_with must apply recorded agency_executors: {replayed:?}"
        );
        assert_eq!(
            nexus::Checkpoint::state_hash(&replay_world),
            nexus::Checkpoint::state_hash(&world)
        );

        // Host-driven Replay::step that omits `register_agency_executor("executor:custom")` reports a scheduling
        // divergence on `agency_executors` without stepping the world.
        let mut div_world = start_world.clone();
        let mut div_comp = Composition::new("sess:carve_ext", &slots, &[&div_world]).unwrap();
        div_comp.restore(&start_comp).unwrap();
        let mut div_replay = div_comp
            .replay_begin(&record, &div_world, None, &BTreeMap::new(), &Value::Null)
            .unwrap()
            .unwrap();
        div_comp
            .assign_execution_authority("example:act", Some("individual:jessen"), "executor:custom")
            .unwrap();
        let s1 = div_replay
            .step(&mut div_comp, &mut div_world, None, None, None)
            .unwrap();
        let d = s1
            .divergence
            .expect("omitted register_agency_executor must report scheduling divergence");
        assert_eq!(d.report.component, "scheduling", "{d:?}");
        assert_eq!(d.input.as_deref(), Some("agency_executors"), "{d:?}");
        assert!(
            div_world.admitted.is_empty() && div_world.committed.is_empty(),
            "world must not step on scheduling divergence"
        );
    }
}

#[test]
fn nx03_t3_release_execution_authority_rejects_state_families_and_empty_names_preserving_handoff_fence(
) {
    // NX-03.T3: "An incompatible or incomplete checkpoint is rejected without a partial session restore. A stale
    // execution lease cannot commit an outcome."
    // NEXUS §7: "Separate write authority, read authority, decision authority, and execution authority."
    // NEXUS §13 / AUTH-006: "Transfer authority at a barrier, revoke the old lease, reconcile outstanding work, and
    // grant a new epoch." I-14, GEN-04, GEN-05, NEXUS §19.
    // `release_execution_authority` must reject every state family in `family::ALL` (especially `family::DECISIONS`)
    // and any empty operation/actor name with `ErrorCode::InvalidSchema`, leaving `ownership`, active partitions,
    // checkpoint hashes, and B3/B6 fencing completely unchanged.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &["example:act", "example:hang", "example:set_belief"];
    let make_handoff =
        |actor: &str, op: &str, from: &str, to: &str, revoked: u64, granted: u64| HandoffRequest {
            actor_id: actor.into(),
            operation_id: op.into(),
            from_executor: from.into(),
            to_executor: to.into(),
            revoked_epoch: revoked,
            granted_epoch: granted,
            checkpoint_version: 1,
            checkpoint: Value::map([]),
            resource_claims: Vec::new(),
        };
    let make_agency_intent = |op_id: &str, action: &str, actor: &str, tick: Tick| Intent {
        operation_id: op_id.into(),
        issuer_id: "agency:1".into(),
        actor_ref: Some(actor.into()),
        action_type: action.into(),
        schema_version: 1,
        effective_tick: Some(tick),
        expected_revisions: BTreeMap::new(),
        execution_epoch: Some(1),
        parameters: Value::map([("by", actor.into())]),
    };
    let delivered_status = |report: &TickReport, request_id: &str| {
        report
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id))
            .and_then(|r| r.get("status").cloned())
            .unwrap_or(Value::Null)
    };

    // 1. Actor claimed by `"host:view"` (`hand_off`) with an active operation carve-out for `"graph:gallows"`:
    //    every state family in `family::ALL` and every empty operation/actor name fails `InvalidSchema` with zero
    //    state mutation; `"host:view"` continues fencing B3 agency intents and B6 accepted motivation requests
    //    `NOT_AUTHORISED` across both actor names, while legitimate `example:hang` release still works and keeps
    //    `"host:view"`'s claim intact.
    {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:rel_guard", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.declare_operations(&operations_vocabulary()).unwrap();
        let mut ho = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        ho.leases.grant("agent:jessen", "executor:default").unwrap();
        comp.hand_off(
            &mut ho,
            make_handoff(
                "agent:jessen",
                "ho:claim",
                "executor:default",
                "host:view",
                1,
                2,
            ),
        )
        .unwrap();
        comp.assign_execution_authority("example:hang", Some("individual:jessen"), "graph:gallows")
            .unwrap();

        let saved_w = nexus::Checkpoint::export_checkpoint(&world).unwrap();
        let saved_c = comp.checkpoint();
        let mut replay_world = world.clone();
        let mut record = comp
            .begin_run(&world, BTreeMap::new(), Value::Null)
            .unwrap();

        // Tick 1: graph:gallows queues direct execution of example:hang (epoch 1 partition).
        let mut ag = ScriptedFencedAgency::default();
        ag.default_narrative_answer = Some(InterventionDecision::Accept);
        ag.decision_auth
            .insert("agent:jessen".into(), ("agency:1".into(), 1));
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:hang1",
                "graph:gallows",
                "example:hang",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                1,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(routing(&r1, "req:hang1"), "queued".into());

        let ownership_before = comp.ownership.clone();
        let cp_hash_before = comp.checkpoint().get("state_hash").cloned();

        // Every state family in family::ALL (starting with family::DECISIONS, which holds host:view's hand-off)
        // must be rejected InvalidSchema across every actor naming and None.
        for fam in std::iter::once(family::DECISIONS).chain(family::ALL) {
            for actor in [
                Some("agent:jessen"),
                Some("individual:jessen"),
                Some("stranger:1"),
                Some(""),
                None,
            ] {
                let err = comp
                    .release_execution_authority(fam, actor)
                    .expect_err(&format!(
                        "release_execution_authority({fam:?}, {actor:?}) must fail InvalidSchema"
                    ));
                assert_eq!(
                    err.code,
                    ErrorCode::InvalidSchema,
                    "fam={fam:?} actor={actor:?}: {err:?}"
                );
            }
        }
        // Empty operation name and empty actor name must be rejected InvalidSchema.
        for actor in [
            None,
            Some("agent:jessen"),
            Some("individual:jessen"),
            Some(""),
        ] {
            let err = comp
                .release_execution_authority("", actor)
                .expect_err("empty operation must fail InvalidSchema");
            assert_eq!(
                err.code,
                ErrorCode::InvalidSchema,
                "empty op actor={actor:?}: {err:?}"
            );
        }
        for op in ["example:hang", "example:act", "example:unknown"] {
            let err = comp
                .release_execution_authority(op, Some(""))
                .expect_err("empty actor must fail InvalidSchema");
            assert_eq!(
                err.code,
                ErrorCode::InvalidSchema,
                "op={op:?} empty actor: {err:?}"
            );
        }

        // GEN-05: ownership, checkpoint hash, and active leases are completely unchanged.
        assert_eq!(
            comp.ownership, ownership_before,
            "rejected release_execution_authority calls must not mutate ownership"
        );
        assert_eq!(
            comp.checkpoint().get("state_hash"),
            cp_hash_before.as_ref(),
            "rejected calls must not mutate coordinator state"
        );
        assert_eq!(
            comp.ownership.owner(
                family::DECISIONS,
                Authority::Execution,
                Some("agent:jessen")
            ),
            Some("host:view")
        );
        assert_eq!(
            comp.ownership.owner(
                "example:hang",
                Authority::Execution,
                Some("individual:jessen")
            ),
            Some("graph:gallows")
        );

        // Tick 2: host:view STILL fences B3 agency intents and B6 accepted motivation requests for BOTH actor names;
        // writes_decision_state (example:set_belief) still passes B3; graph:gallows's queued example:hang still commits.
        ag.script.insert(
            2,
            vec![
                make_agency_intent("op:b3_act_agent", "example:act", "agent:jessen", 2),
                make_agency_intent("op:b3_act_entity", "example:act", "individual:jessen", 2),
                make_agency_intent("op:b3_belief", "example:set_belief", "individual:jessen", 2),
            ],
        );
        nar.requests = vec![
            graph_request(
                "req:mot_agent",
                "graph:story",
                "example:act",
                "agent:jessen",
            ),
            graph_request(
                "req:mot_entity",
                "graph:story",
                "example:act",
                "individual:jessen",
            ),
        ];
        let r2 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                2,
                100,
                &mut record,
            )
            .unwrap();
        for op_id in ["op:b3_act_agent", "op:b3_act_entity"] {
            assert!(
                !world.admitted.iter().any(|i| i.operation_id == op_id),
                "{op_id}: claimed actor must stay fenced at B3"
            );
            assert_eq!(
                r2.submitted_receipts
                    .iter()
                    .find(|r| r.operation_id == op_id)
                    .and_then(|r| r.code),
                Some(ErrorCode::NotAuthorised),
                "{op_id}"
            );
        }
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:b3_belief")
                .count(),
            1,
            "belief write stays allowed (decision authority intact)"
        );
        assert_eq!(
            delivered_status(&r2, "req:hang1"),
            "completed".into(),
            "graph:gallows partition untouched by rejected releases"
        );
        assert_eq!(
            routing(&r2, "req:mot_agent"),
            "NOT_AUTHORISED".into(),
            "claimed actor still fences B6 motivation by agent id"
        );
        assert_eq!(
            routing(&r2, "req:mot_entity"),
            "NOT_AUTHORISED".into(),
            "claimed actor still fences B6 motivation by world entity"
        );

        // Tick 3: legitimate operation release (`example:hang` by agent id alias) succeeds, revokes `graph:gallows`'s
        // partition at B3, and STILL leaves `"host:view"`'s `family::DECISIONS` claim intact!
        let released = comp
            .release_execution_authority("example:hang", Some("agent:jessen"))
            .unwrap();
        assert_eq!(released.as_deref(), Some("graph:gallows"));
        assert_eq!(
            comp.ownership.owner(
                family::DECISIONS,
                Authority::Execution,
                Some("agent:jessen")
            ),
            Some("host:view")
        );
        ag.script.insert(
            3,
            vec![make_agency_intent(
                "op:b3_hang_after",
                "example:hang",
                "individual:jessen",
                3,
            )],
        );
        nar.requests = vec![graph_request(
            "req:mot_hang_after",
            "graph:story",
            "example:hang",
            "agent:jessen",
        )];
        let r3 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                3,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(
            world
                .decision_leases
                .current_scoped("individual:jessen", "example:hang")
                .map(|l| (l.active, l.epoch)),
            Some((false, 1))
        );
        assert!(
            !world
                .admitted
                .iter()
                .any(|i| i.operation_id == "op:b3_hang_after"),
            "host:view still fences example:hang after carve-out release"
        );
        assert_eq!(
            routing(&r3, "req:mot_hang_after"),
            "NOT_AUTHORISED".into(),
            "host:view still fences B6 example:hang"
        );

        // GEN-04: checkpoint before rejected release attempts + restore matches uninterrupted run bit-for-bit.
        let mut world_r = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        nexus::Checkpoint::restore_checkpoint(&mut world_r, &saved_w).unwrap();
        let mut comp_r = Composition::new("sess:rel_guard", &slots, &[&world_r]).unwrap();
        comp_r.restore(&saved_c).unwrap();
        let mut ag_r = ScriptedFencedAgency::default();
        ag_r.default_narrative_answer = Some(InterventionDecision::Accept);
        ag_r.decision_auth
            .insert("agent:jessen".into(), ("agency:1".into(), 1));
        let mut nar_r = AskingNarrative {
            requests: vec![graph_request(
                "req:hang1",
                "graph:gallows",
                "example:hang",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                1,
                100,
            )
            .unwrap();
        // Omit the rejected calls in the control restored run — must equal the run that called them!
        ag_r.script.insert(
            2,
            vec![
                make_agency_intent("op:b3_act_agent", "example:act", "agent:jessen", 2),
                make_agency_intent("op:b3_act_entity", "example:act", "individual:jessen", 2),
                make_agency_intent("op:b3_belief", "example:set_belief", "individual:jessen", 2),
            ],
        );
        nar_r.requests = vec![
            graph_request(
                "req:mot_agent",
                "graph:story",
                "example:act",
                "agent:jessen",
            ),
            graph_request(
                "req:mot_entity",
                "graph:story",
                "example:act",
                "individual:jessen",
            ),
        ];
        comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                2,
                100,
            )
            .unwrap();
        comp_r
            .release_execution_authority("example:hang", Some("agent:jessen"))
            .unwrap();
        ag_r.script.insert(
            3,
            vec![make_agency_intent(
                "op:b3_hang_after",
                "example:hang",
                "individual:jessen",
                3,
            )],
        );
        nar_r.requests = vec![graph_request(
            "req:mot_hang_after",
            "graph:story",
            "example:hang",
            "agent:jessen",
        )];
        comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                3,
                100,
            )
            .unwrap();
        assert_eq!(
            nexus::Checkpoint::state_hash(&world_r),
            nexus::Checkpoint::state_hash(&world),
            "restored == uninterrupted"
        );
        assert_eq!(
            comp_r.checkpoint().get("state_hash"),
            comp.checkpoint().get("state_hash"),
            "coordinator hash == uninterrupted"
        );

        // NEXUS §19: replay matches live run with zero live dispatch.
        let replayed = Composition::replay_with(
            &record,
            &slots,
            &mut replay_world,
            nexus::record::ReplayParts::default(),
            &BTreeMap::new(),
            &Value::Null,
        )
        .unwrap();
        assert!(replayed.is_ok(), "replay must succeed: {replayed:?}");
        assert_eq!(
            nexus::Checkpoint::state_hash(&replay_world),
            nexus::Checkpoint::state_hash(&world)
        );
    }

    // 2. Unpartitioned `family::DECISIONS` execution grant (actor = None) cannot be stripped by
    //    `release_execution_authority(family::DECISIONS, None)` either; AND a whole-actor `graph:a` hand-over
    //    only ends via `hand_off` at a barrier (which revokes epoch 1 and grants epoch 3 to `"executor:default"`).
    {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:rel_none", &slots, &[&world]).unwrap();
        comp.ownership
            .register(family::DECISIONS, Authority::Execution, "host:all", None)
            .unwrap();
        assert_eq!(
            comp.release_execution_authority(family::DECISIONS, None)
                .unwrap_err()
                .code,
            ErrorCode::InvalidSchema
        );
        assert_eq!(
            comp.ownership
                .owner(family::DECISIONS, Authority::Execution, None),
            Some("host:all")
        );

        let mut comp2 = Composition::new("sess:rel_ho", &slots, &[&world]).unwrap();
        comp2
            .register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp2
            .register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        let mut ho = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        ho.leases.grant("agent:jessen", "executor:default").unwrap();
        comp2
            .hand_off(
                &mut ho,
                make_handoff(
                    "agent:jessen",
                    "ho:to_ga",
                    "executor:default",
                    "graph:a",
                    1,
                    2,
                ),
            )
            .unwrap();
        let mut ag = ScriptedFencedAgency::default();
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:ga1",
                "graph:a",
                "example:act",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp2
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(routing(&r1, "req:ga1"), "queued".into());

        // Rejected release_execution_authority leaves graph:a's partition and ownership intact.
        assert_eq!(
            comp2
                .release_execution_authority(family::DECISIONS, Some("agent:jessen"))
                .unwrap_err()
                .code,
            ErrorCode::InvalidSchema
        );
        assert_eq!(
            comp2
                .release_execution_authority(family::DECISIONS, Some("individual:jessen"))
                .unwrap_err()
                .code,
            ErrorCode::InvalidSchema
        );

        // Ending whole-actor authority via `hand_off` back to `"executor:default"` (epoch 2 -> 3) revokes graph:a's
        // epoch-1 partition, rejects its queued intent NOT_AUTHORISED, and restores agency execution authority!
        comp2
            .hand_off(
                &mut ho,
                make_handoff(
                    "agent:jessen",
                    "ho:back",
                    "graph:a",
                    "executor:default",
                    2,
                    3,
                ),
            )
            .unwrap();
        ag.script.insert(
            2,
            vec![make_agency_intent(
                "op:ag_back",
                "example:act",
                "individual:jessen",
                2,
            )],
        );
        nar.requests.clear();
        let r2 = comp2
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
            .unwrap();
        assert_eq!(
            delivered_status(&r2, "req:ga1"),
            "rejected".into(),
            "hand_off revokes graph:a's queued epoch-1 intent (I-14)"
        );
        assert!(!world
            .committed
            .iter()
            .any(|i| i.operation_id == "sess:rel_ho:request:req:ga1"));
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:ag_back")
                .count(),
            1,
            "agency commits again after hand_off back"
        );
    }
}

#[test]
fn nx01_t2_effective_execution_holder_agrees_with_execution_unauthorised_on_decision_state_writes()
{
    // NX-01.T2: "An unauthorized or rejected intent does not mutate the world. The caller receives a defined outcome."
    // NEXUS §7: "Separate write authority, read authority, decision authority, and execution authority."
    // NEXUS §7: "Persistent beliefs and goals | PWSE, with authorized A-Life updates."
    // NEXUS §13 / AUTH-006: "Transfer authority at a barrier, revoke the old lease, reconcile outstanding work, and
    // grant a new epoch."
    // NEXUS §14 / AUTH-004 / AUTH-005: "Motivation requests shall use an authorized goal or commitment interface with
    // explicit acceptance/refusal rules. Direct execution requires assigned authority and an executor. A CNG request
    // shall not override agent decisions implicitly."
    // EDICT Addendum 01 ED-A020; NEXUS §18, §19; I-14, GEN-04, GEN-05.
    //
    // One effective-execution rule governs `effective_execution_holder`, `execution_unauthorised`, `executes_directly`,
    // `prune_released_partitions`, `handle_narrative_request` (`Some(actor)` and `None`), and legacy checkpoint
    // restore: an explicit operation assignment over `action_type` governs first; otherwise a declared decision-state
    // write (`writes_decision_state`: `agent.beliefs` / `agent.goals`) has NO execution holder (it is governed by
    // `Authority::Decision` only and is NOT captured by whole-actor `family::DECISIONS` execution authority); only a
    // non-decision-state action falls through to whole-actor `family::DECISIONS`.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &[
        "example:set_belief",
        "example:set_goal",
        "example:act",
        "example:belief_and_entity",
    ];

    let extended_vocab = || {
        let mut v = operations_vocabulary();
        v.define(
            nexus::Symbol::new(
                nexus::SymbolKind::Action,
                "example:belief_and_entity",
                "example:world",
                "1",
                Value::map([(
                    "authority",
                    Value::List(vec![family::BELIEFS.into(), family::ENTITIES.into()]),
                )]),
            )
            .unwrap(),
        )
        .unwrap();
        v
    };
    let make_handoff =
        |actor: &str, op: &str, from: &str, to: &str, revoked: u64, granted: u64| HandoffRequest {
            actor_id: actor.into(),
            operation_id: op.into(),
            from_executor: from.into(),
            to_executor: to.into(),
            revoked_epoch: revoked,
            granted_epoch: granted,
            checkpoint_version: 1,
            checkpoint: Value::map([]),
            resource_claims: Vec::new(),
        };
    let make_agency_intent = |op_id: &str, action: &str, actor: &str, tick: Tick| Intent {
        operation_id: op_id.into(),
        issuer_id: "agency:1".into(),
        actor_ref: Some(actor.into()),
        action_type: action.into(),
        schema_version: 1,
        effective_tick: Some(tick),
        expected_revisions: BTreeMap::new(),
        execution_epoch: Some(1),
        parameters: Value::map([("by", actor.into())]),
    };
    let make_direct_req =
        |id: &str, graph: &str, actor: Option<&str>, action: &str| NarrativeRequest {
            request_id: id.into(),
            class: InterventionClass::DirectExecution,
            graph_id: graph.into(),
            occurrence_id: "occ:1".into(),
            role_id: Some("role:target".into()),
            actor_id: actor.map(str::to_string),
            action_type: action.into(),
            parameters: Value::map([]),
            expiry_tick: Some(20),
            correlation_id: format!("corr:{id}"),
        };
    let delivered_status = |report: &TickReport, request_id: &str| {
        report
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id))
            .and_then(|r| r.get("status").cloned())
            .unwrap_or(Value::Null)
    };
    let routed_status = |report: &TickReport, request_id: &str| {
        report
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id))
            .and_then(|r| r.get("status").and_then(Value::as_str).map(str::to_string))
    };

    // (a) Under whole-actor `hand_off` to `"graph:a"` (`family::DECISIONS` Execution, no explicit op assignment) with
    //     `agency:1` as decision controller, across BOTH actor namings (`"agent:jessen"` and `"individual:jessen"`)
    //     and BOTH decision-state writes (`example:set_belief` and `example:set_goal`) plus actions (`example:act`
    //     and mixed-scope `example:belief_and_entity`):
    //     - `"graph:a"`'s belief/goal write requests are `RequestMotivation` (asked of `agency:1`; refused on Refuse,
    //       deferred on Defer, submitted under `agency:1`'s lease with no `<session>:narrative` partition on Accept);
    //     - `agency:1`'s own B2 belief/goal writes commit before AND after without being locked out;
    //     - `"graph:a"`'s `example:act` and mixed-scope `example:belief_and_entity` execute directly (`DirectExecution`,
    //       never asked of `agency:1`), while `agency:1`'s B2 `example:act` is fenced `NOT_AUTHORISED`;
    //     - `handle_narrative_request(DirectExecution)` agrees for belief write, goal write, and action.
    for actor_name in ["agent:jessen", "individual:jessen"] {
        for ds_op in ["example:set_belief", "example:set_goal"] {
            let case = format!("a/{actor_name}/{ds_op}");
            let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
            world.register_actor_lease("individual:jessen", "agency:1");
            let mut comp = Composition::new("sess:ds_a", &slots, &[&world]).unwrap();
            comp.register_decision_controller("agent:jessen", "agency:1")
                .unwrap();
            comp.register_identity("agent:jessen", "individual:jessen")
                .unwrap();
            comp.declare_operations(&extended_vocab()).unwrap();
            let mut ho = HandoffAgency {
                leases: LeaseManager::new(),
                checkpoints: Vec::new(),
                supports: 1,
            };
            ho.leases.grant("agent:jessen", "executor:default").unwrap();
            comp.hand_off(
                &mut ho,
                make_handoff(
                    "agent:jessen",
                    "ho:to_ga",
                    "executor:default",
                    "graph:a",
                    1,
                    2,
                ),
            )
            .unwrap();

            // `handle_narrative_request(DirectExecution)` must refuse decision-state writes and accept actions.
            assert_eq!(
                comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(&make_direct_req("d:ds", "graph:a", Some(actor_name), ds_op), None),
                InterventionDecision::Refuse { reason: "NO_EXECUTION_AUTHORITY".into() },
                "{case}: handle_narrative_request must refuse DirectExecution on {ds_op} under whole-actor hand-off"
            );
            assert_eq!(
                comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(&make_direct_req("d:act", "graph:a", Some(actor_name), "example:act"), None),
                InterventionDecision::Accept,
                "{case}: handle_narrative_request accepts DirectExecution on example:act under whole-actor hand-off"
            );
            assert_eq!(
                comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(
                    &make_direct_req("d:mix", "graph:a", Some(actor_name), "example:belief_and_entity"),
                    None
                ),
                InterventionDecision::Accept,
                "{case}: mixed-scope belief+entity action is not decision-state-only and stays graph:a's DirectExecution"
            );

            let mut ag = ScriptedFencedAgency::default();
            ag.decision_auth
                .insert("agent:jessen".into(), ("agency:1".into(), 1));

            // Tick 1: agency refuses `ds_op`; graph:a requests `ds_op`, `example:act`, and `example:belief_and_entity`;
            // agency submits B2 `ds_op` (commits) and B2 `example:act` (fenced NOT_AUTHORISED).
            ag.narrative_answers.insert(
                "req:ds_refuse".into(),
                InterventionDecision::Refuse {
                    reason: "NO_THANKS".into(),
                },
            );
            ag.script.insert(
                1,
                vec![
                    make_agency_intent("op:b2_ds_1", ds_op, "individual:jessen", 1),
                    make_agency_intent("op:b2_act_1", "example:act", "individual:jessen", 1),
                ],
            );
            let mut nar = AskingNarrative {
                requests: vec![
                    graph_request("req:ds_refuse", "graph:a", ds_op, actor_name),
                    graph_request("req:act_1", "graph:a", "example:act", actor_name),
                    graph_request(
                        "req:mix_1",
                        "graph:a",
                        "example:belief_and_entity",
                        actor_name,
                    ),
                ],
                inputs: Vec::new(),
            };
            let r1 = comp
                .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
                .unwrap();
            assert_eq!(
                ag.asked,
                vec!["req:ds_refuse"],
                "{case}: ds_op must be asked of agency (RequestMotivation); actions must not"
            );
            assert_eq!(
                routing(&r1, "req:ds_refuse"),
                "refused:NO_THANKS".into(),
                "{case}"
            );
            assert_eq!(
                routed_status(&r1, "req:ds_refuse").as_deref(),
                Some("failed"),
                "{case}"
            );
            assert!(
                nar.inputs
                    .iter()
                    .any(|(_, ty, p)| ty == nexus::contract::INPUT_RECORD_TASK_RESULT
                        && p.get("request_id").and_then(Value::as_str) == Some("req:ds_refuse")
                        && p.get("status").and_then(Value::as_str) == Some("failed")
                        && p.get("result")
                            .and_then(|r| r.get("code"))
                            .and_then(Value::as_str)
                            == Some("NO_THANKS")),
                "{case}: narrative told refusal as failed task result"
            );
            assert!(
                !world
                    .admitted
                    .iter()
                    .any(|i| i.operation_id == "sess:ds_a:request:req:ds_refuse"),
                "{case}: refused ds_op must never reach world"
            );
            assert!(
                world
                    .decision_leases
                    .current_scoped("individual:jessen", ds_op)
                    .is_none(),
                "{case}: no <session>:narrative partition may be registered for {ds_op}"
            );
            assert_eq!(
                routing(&r1, "req:act_1"),
                "queued".into(),
                "{case}: graph:a executes example:act directly"
            );
            assert_eq!(
                routing(&r1, "req:mix_1"),
                "queued".into(),
                "{case}: graph:a executes mixed-scope action directly"
            );
            assert_eq!(
                world
                    .decision_leases
                    .current_scoped("individual:jessen", "example:act")
                    .map(|l| (l.active, l.epoch)),
                Some((true, 1)),
                "{case}: example:act gets narrative partition epoch 1"
            );
            assert_eq!(
                world
                    .committed
                    .iter()
                    .filter(|i| i.operation_id == "op:b2_ds_1")
                    .count(),
                1,
                "{case}: agency B2 {ds_op} commits once"
            );
            assert!(
                !world
                    .admitted
                    .iter()
                    .any(|i| i.operation_id == "op:b2_act_1"),
                "{case}: agency B2 example:act fenced at B3"
            );
            assert_eq!(
                r1.submitted_receipts
                    .iter()
                    .find(|r| r.operation_id == "op:b2_act_1")
                    .and_then(|r| r.code),
                Some(ErrorCode::NotAuthorised),
                "{case}"
            );

            // Tick 2: agency defers `ds_op`; tick-1 direct actions commit once.
            ag.asked.clear();
            ag.script.clear();
            ag.narrative_answers
                .insert("req:ds_defer".into(), InterventionDecision::Defer);
            nar.requests = vec![graph_request("req:ds_defer", "graph:a", ds_op, actor_name)];
            let r2 = comp
                .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
                .unwrap();
            assert_eq!(
                ag.asked,
                vec!["req:ds_defer"],
                "{case}: deferred ds_op asked of agency"
            );
            assert_eq!(routing(&r2, "req:ds_defer"), "deferred".into(), "{case}");
            assert!(
                !world
                    .admitted
                    .iter()
                    .any(|i| i.operation_id == "sess:ds_a:request:req:ds_defer"),
                "{case}: deferred ds_op not admitted"
            );
            assert!(
                world
                    .decision_leases
                    .current_scoped("individual:jessen", ds_op)
                    .is_none(),
                "{case}: still no narrative partition"
            );
            assert_eq!(
                delivered_status(&r2, "req:act_1"),
                "completed".into(),
                "{case}: graph:a example:act committed"
            );
            assert_eq!(
                delivered_status(&r2, "req:mix_1"),
                "completed".into(),
                "{case}: graph:a mixed-scope action committed"
            );

            // Tick 3: agency accepts `ds_op` -> submitted under `agency:1`'s lease with NO `<session>:narrative` partition!
            ag.asked.clear();
            ag.auth_queried.clear();
            ag.narrative_answers
                .insert("req:ds_accept".into(), InterventionDecision::Accept);
            nar.requests = vec![graph_request("req:ds_accept", "graph:a", ds_op, actor_name)];
            let r3 = comp
                .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 3, 100)
                .unwrap();
            assert_eq!(
                ag.asked,
                vec!["req:ds_accept"],
                "{case}: accepted ds_op asked of agency"
            );
            assert!(
                !ag.auth_queried.is_empty(),
                "{case}: agency decision_authorization consulted on acceptance"
            );
            assert_eq!(routing(&r3, "req:ds_accept"), "queued".into(), "{case}");
            assert!(
                world.decision_leases.current_scoped("individual:jessen", ds_op).is_none(),
                "{case}: accepted RequestMotivation must NOT register a <session>:narrative partition"
            );
            let admitted = world
                .admitted
                .iter()
                .find(|i| i.operation_id == "sess:ds_a:request:req:ds_accept")
                .expect("admitted");
            assert_eq!(
                admitted.issuer_id, "agency:1",
                "{case}: accepted ds_op submitted under agency:1's lease"
            );
            assert_eq!(
                admitted.execution_epoch,
                Some(1),
                "{case}: carries agency:1's lease epoch"
            );
            assert_eq!(
                admitted.actor_ref.as_deref(),
                Some("individual:jessen"),
                "{case}: resolved to world entity"
            );

            // Tick 4: tick-3 accepted `ds_op` commits AND `agency:1`'s own B2 `ds_op` commits without lockout!
            ag.asked.clear();
            ag.script.insert(
                4,
                vec![make_agency_intent(
                    "op:b2_ds_4",
                    ds_op,
                    "individual:jessen",
                    4,
                )],
            );
            nar.requests.clear();
            let r4 = comp
                .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 4, 100)
                .unwrap();
            assert_eq!(
                delivered_status(&r4, "req:ds_accept"),
                "completed".into(),
                "{case}: accepted ds_op committed once"
            );
            assert_eq!(
                world
                    .committed
                    .iter()
                    .filter(|i| i.operation_id == "sess:ds_a:request:req:ds_accept")
                    .count(),
                1,
                "{case}"
            );
            assert_eq!(
                world.committed.iter().filter(|i| i.operation_id == "op:b2_ds_4").count(),
                1,
                "{case}: agency B2 {ds_op} commits on next tick without being locked out; submitted={:?}",
                r4.submitted_receipts
            );
        }
    }

    // (b) With `"controller:other"` as decision controller (registered by agent id, world entity, and whole-family
    //     `None`) while `"graph:a"` holds whole-actor `family::DECISIONS` Execution via `hand_off`:
    //     `"graph:a"`'s `example:set_belief` and `example:set_goal` requests fail `NOT_AUTHORISED` WITHOUT asking
    //     `agency:1` (`ag.asked.is_empty()`, `ag.auth_queried.is_empty()`), leaving zero world admissions and zero
    //     narrative partitions; meanwhile `"graph:a"`'s `example:act` STILL executes directly and commits once.
    for (ctrl_label, ctrl_mode) in [("by-agent", 0u8), ("by-entity", 1), ("whole-family", 2)] {
        for actor_name in ["agent:jessen", "individual:jessen"] {
            for ds_op in ["example:set_belief", "example:set_goal"] {
                let case = format!("b/{ctrl_label}/{actor_name}/{ds_op}");
                let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
                world.register_actor_lease("individual:jessen", "controller:other");
                let mut comp = Composition::new("sess:ds_b", &slots, &[&world]).unwrap();
                comp.register_identity("agent:jessen", "individual:jessen")
                    .unwrap();
                match ctrl_mode {
                    0 => comp
                        .register_decision_controller("agent:jessen", "controller:other")
                        .unwrap(),
                    1 => comp
                        .register_decision_controller("individual:jessen", "controller:other")
                        .unwrap(),
                    _ => comp
                        .ownership
                        .register(
                            family::DECISIONS,
                            Authority::Decision,
                            "controller:other",
                            None,
                        )
                        .unwrap(),
                }
                comp.declare_operations(&extended_vocab()).unwrap();
                let mut ho = HandoffAgency {
                    leases: LeaseManager::new(),
                    checkpoints: Vec::new(),
                    supports: 1,
                };
                ho.leases.grant("agent:jessen", "executor:default").unwrap();
                comp.hand_off(
                    &mut ho,
                    make_handoff(
                        "agent:jessen",
                        "ho:to_ga",
                        "executor:default",
                        "graph:a",
                        1,
                        2,
                    ),
                )
                .unwrap();

                let mut ag = ScriptedFencedAgency::default();
                ag.default_narrative_answer = Some(InterventionDecision::Accept);
                ag.decision_auth
                    .insert("agent:jessen".into(), ("agency:1".into(), 1));
                ag.script.insert(
                    1,
                    vec![make_agency_intent(
                        "op:b2_ds_unauth",
                        ds_op,
                        "individual:jessen",
                        1,
                    )],
                );
                let mut nar = AskingNarrative {
                    requests: vec![
                        graph_request("req:ds_other", "graph:a", ds_op, actor_name),
                        graph_request("req:act_ok", "graph:a", "example:act", actor_name),
                    ],
                    inputs: Vec::new(),
                };
                let r1 = comp
                    .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
                    .unwrap();
                assert!(ag.asked.is_empty(), "{case}: agency must NEVER be asked when controller:other holds Decision; asked={:?}", ag.asked);
                assert!(
                    ag.auth_queried.is_empty(),
                    "{case}: decision_authorization must NEVER be queried; queried={:?}",
                    ag.auth_queried
                );
                assert_eq!(
                    routing(&r1, "req:ds_other"),
                    "NOT_AUTHORISED".into(),
                    "{case}"
                );
                assert_eq!(
                    routed_status(&r1, "req:ds_other").as_deref(),
                    Some("failed"),
                    "{case}"
                );
                assert!(
                    nar.inputs.iter().any(|(_, ty, p)| ty
                        == nexus::contract::INPUT_RECORD_TASK_RESULT
                        && p.get("request_id").and_then(Value::as_str) == Some("req:ds_other")
                        && p.get("status").and_then(Value::as_str) == Some("failed")
                        && p.get("result")
                            .and_then(|r| r.get("code"))
                            .and_then(Value::as_str)
                            == Some("NOT_AUTHORISED")),
                    "{case}: narrative told NOT_AUTHORISED as failed task result"
                );
                assert!(
                    !world.admitted.iter().any(|i| i.operation_id == "sess:ds_b:request:req:ds_other" || i.operation_id == "op:b2_ds_unauth"),
                    "{case}: neither graph:a nor agency:1 may admit {ds_op} when controller:other holds Decision"
                );
                assert!(
                    world
                        .decision_leases
                        .current_scoped("individual:jessen", ds_op)
                        .is_none(),
                    "{case}: no narrative partition for {ds_op}"
                );
                assert_eq!(
                    r1.submitted_receipts
                        .iter()
                        .find(|r| r.operation_id == "op:b2_ds_unauth")
                        .and_then(|r| r.code),
                    Some(ErrorCode::NotAuthorised),
                    "{case}: B3 refuses agency B2 {ds_op} NOT_AUTHORISED"
                );
                // Non-decision-state action still executes directly under graph:a's hand-over.
                assert_eq!(
                    routing(&r1, "req:act_ok"),
                    "queued".into(),
                    "{case}: example:act still direct"
                );
                ag.script.clear();
                nar.requests.clear();
                let r2 = comp
                    .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
                    .unwrap();
                assert_eq!(
                    delivered_status(&r2, "req:act_ok"),
                    "completed".into(),
                    "{case}: example:act commits once"
                );
            }
        }
    }

    // (c) Under an explicit operation assignment (`assign_execution_authority`) for EACH of belief write
    //     (`example:set_belief`), goal write (`example:set_goal`), and action (`example:act`), both WITH and WITHOUT
    //     a whole-actor `hand_off` to `"graph:a"`, across entity-keyed, agent-keyed, and any-actor (`None`) scopes:
    //     - `effective_execution_holder` and `execution_unauthorised` agree: `"graph:a"` executes directly (never asks
    //       `agency:1`, registers `<session>:narrative` partition, commits once), `agency:1`'s B2 intent is refused
    //       `NOT_AUTHORISED` at B3, and `handle_narrative_request(DirectExecution)` returns `Accept`.
    //     - On `release_execution_authority`, while `"graph:a"` still holds whole-actor `family::DECISIONS`:
    //       * for `example:set_belief` and `example:set_goal`, `prune_released_partitions` queues revocation of the
    //         narrative partition, B3 revokes epoch 1 (rejecting a stale queued epoch-1 intent `NOT_AUTHORISED`, I-14),
    //         `agency:1`'s B2 belief/goal write commits again, and `"graph:a"`'s next request is `RequestMotivation`!
    //       * for `example:act`, `"graph:a"` keeps whole-actor execution via `family::DECISIONS`, so `agency:1`'s B2
    //         `example:act` stays fenced `NOT_AUTHORISED` and `"graph:a"`'s `example:act` stays `DirectExecution`.
    for op in ["example:set_belief", "example:set_goal", "example:act"] {
        let is_ds = op != "example:act";
        for with_handoff in [true, false] {
            for assign_actor in [Some("individual:jessen"), Some("agent:jessen"), None] {
                let case = format!("c/{op}/ho={with_handoff}/assign={assign_actor:?}");
                let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
                world.register_actor_lease("individual:jessen", "agency:1");
                let mut comp = Composition::new("sess:ds_c", &slots, &[&world]).unwrap();
                comp.register_decision_controller("agent:jessen", "agency:1")
                    .unwrap();
                comp.register_identity("agent:jessen", "individual:jessen")
                    .unwrap();
                comp.declare_operations(&extended_vocab()).unwrap();
                if with_handoff {
                    let mut ho = HandoffAgency {
                        leases: LeaseManager::new(),
                        checkpoints: Vec::new(),
                        supports: 1,
                    };
                    ho.leases.grant("agent:jessen", "executor:default").unwrap();
                    comp.hand_off(
                        &mut ho,
                        make_handoff(
                            "agent:jessen",
                            "ho:to_ga",
                            "executor:default",
                            "graph:a",
                            1,
                            2,
                        ),
                    )
                    .unwrap();
                }
                comp.assign_execution_authority(op, assign_actor, "graph:a")
                    .unwrap();

                assert_eq!(
                    comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(&make_direct_req("d:op", "graph:a", Some("agent:jessen"), op), None),
                    InterventionDecision::Accept,
                    "{case}: explicit op assignment grants DirectExecution in handle_narrative_request"
                );

                // Tick 1: graph:a executes directly (epoch 1 partition); agency B2 intent refused NOT_AUTHORISED.
                let mut ag = ScriptedFencedAgency::default();
                ag.default_narrative_answer = Some(InterventionDecision::Refuse {
                    reason: "DECLINED".into(),
                });
                ag.decision_auth
                    .insert("agent:jessen".into(), ("agency:1".into(), 1));
                ag.script.insert(
                    1,
                    vec![make_agency_intent(
                        "op:b2_fenced",
                        op,
                        "individual:jessen",
                        1,
                    )],
                );
                let mut nar = AskingNarrative {
                    requests: vec![graph_request(
                        "req:ga_assigned_1",
                        "graph:a",
                        op,
                        "agent:jessen",
                    )],
                    inputs: Vec::new(),
                };
                let r1 = comp
                    .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
                    .unwrap();
                assert!(
                    ag.asked.is_empty(),
                    "{case}: assigned op must NOT ask agency"
                );
                assert_eq!(routing(&r1, "req:ga_assigned_1"), "queued".into(), "{case}");
                assert_eq!(
                    world
                        .decision_leases
                        .current_scoped("individual:jessen", op)
                        .map(|l| (l.active, l.epoch)),
                    Some((true, 1)),
                    "{case}: narrative partition epoch 1 registered"
                );
                assert!(
                    !world
                        .admitted
                        .iter()
                        .any(|i| i.operation_id == "op:b2_fenced"),
                    "{case}: agency B2 {op} fenced at B3"
                );
                assert_eq!(
                    r1.submitted_receipts
                        .iter()
                        .find(|r| r.operation_id == "op:b2_fenced")
                        .and_then(|r| r.code),
                    Some(ErrorCode::NotAuthorised),
                    "{case}"
                );

                // Tick 2: tick-1 direct intent commits once; queue a second epoch-1 direct intent before release!
                ag.script.clear();
                nar.requests = vec![graph_request(
                    "req:ga_assigned_2",
                    "graph:a",
                    op,
                    "individual:jessen",
                )];
                let r2 = comp
                    .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
                    .unwrap();
                assert_eq!(
                    delivered_status(&r2, "req:ga_assigned_1"),
                    "completed".into(),
                    "{case}: first direct intent commits once"
                );
                assert_eq!(routing(&r2, "req:ga_assigned_2"), "queued".into(), "{case}");

                // Release the explicit operation assignment!
                let prev = comp.release_execution_authority(op, assign_actor).unwrap();
                assert_eq!(prev.as_deref(), Some("graph:a"), "{case}");

                // Tick 3: observe post-release behaviour!
                ag.asked.clear();
                ag.script.insert(
                    3,
                    vec![make_agency_intent(
                        "op:b2_after_rel",
                        op,
                        "individual:jessen",
                        3,
                    )],
                );
                nar.requests = vec![graph_request(
                    "req:ga_after_rel",
                    "graph:a",
                    op,
                    "agent:jessen",
                )];
                let r3 = comp
                    .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 3, 100)
                    .unwrap();
                if is_ds || !with_handoff {
                    // Decision-state writes (even under whole-actor hand-off!) OR actions without hand-off:
                    // partition epoch 1 is revoked at B3 (stale queued intent rejected NOT_AUTHORISED, I-14),
                    // agency B2 commits once again, and graph:a's next request is RequestMotivation (asked & refused)!
                    assert_eq!(
                        world
                            .decision_leases
                            .current_scoped("individual:jessen", op)
                            .map(|l| (l.active, l.epoch)),
                        Some((false, 1)),
                        "{case}: releasing {op} must revoke narrative partition epoch 1 (I-14)"
                    );
                    assert_eq!(
                        delivered_status(&r3, "req:ga_assigned_2"),
                        "rejected".into(),
                        "{case}: stale epoch-1 intent rejected"
                    );
                    assert!(
                        !world
                            .committed
                            .iter()
                            .any(|i| i.operation_id == "sess:ds_c:request:req:ga_assigned_2"),
                        "{case}"
                    );
                    assert_eq!(
                        world
                            .committed
                            .iter()
                            .filter(|i| i.operation_id == "op:b2_after_rel")
                            .count(),
                        1,
                        "{case}: agency B2 {op} commits again after release"
                    );
                    assert_eq!(
                        ag.asked,
                        vec!["req:ga_after_rel"],
                        "{case}: graph:a request returns to RequestMotivation"
                    );
                    assert_eq!(
                        routing(&r3, "req:ga_after_rel"),
                        "refused:DECLINED".into(),
                        "{case}"
                    );
                } else {
                    // `example:act` with whole-actor `hand_off` still active: `graph:a` stays effective execution holder.
                    assert_eq!(
                        world
                            .decision_leases
                            .current_scoped("individual:jessen", op)
                            .map(|l| (l.active, l.epoch)),
                        Some((true, 1)),
                        "{case}: example:act partition stays active under whole-actor hand-off"
                    );
                    assert_eq!(
                        delivered_status(&r3, "req:ga_assigned_2"),
                        "completed".into(),
                        "{case}"
                    );
                    assert!(
                        !world
                            .admitted
                            .iter()
                            .any(|i| i.operation_id == "op:b2_after_rel"),
                        "{case}: agency B2 example:act stays fenced"
                    );
                    assert!(
                        ag.asked.is_empty(),
                        "{case}: example:act stays DirectExecution under hand-off"
                    );
                    assert_eq!(routing(&r3, "req:ga_after_rel"), "queued".into(), "{case}");
                }
            }
        }
    }

    // (d) Other places the exact same rule lives:
    //     1. `handle_narrative_request` with `actor_id: None` under unpartitioned `family::DECISIONS` Execution.
    {
        let world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        let mut comp = Composition::new("sess:ds_none", &slots, &[&world]).unwrap();
        comp.declare_operations(&extended_vocab()).unwrap();
        comp.ownership
            .register(family::DECISIONS, Authority::Execution, "graph:a", None)
            .unwrap();
        for ds_op in ["example:set_belief", "example:set_goal"] {
            assert_eq!(
                comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(&make_direct_req("n:ds", "graph:a", None, ds_op), None),
                InterventionDecision::Refuse { reason: "NO_EXECUTION_AUTHORITY".into() },
                "actor_id=None: unpartitioned family::DECISIONS must not grant DirectExecution for {ds_op}"
            );
        }
        assert_eq!(
            comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(
                &make_direct_req("n:act", "graph:a", None, "example:act"),
                None
            ),
            InterventionDecision::Accept,
            "actor_id=None: unpartitioned family::DECISIONS grants DirectExecution for example:act"
        );
        comp.assign_execution_authority("example:set_belief", None, "graph:a")
            .unwrap();
        assert_eq!(
            comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(&make_direct_req("n:ds_ok", "graph:a", None, "example:set_belief"), None),
            InterventionDecision::Accept,
            "actor_id=None: explicit assignment for None grants DirectExecution for example:set_belief"
        );
        comp.release_execution_authority("example:set_belief", None)
            .unwrap();
        assert_eq!(
            comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(
                &make_direct_req("n:ds_rel", "graph:a", None, "example:set_belief"),
                None
            ),
            InterventionDecision::Refuse {
                reason: "NO_EXECUTION_AUTHORITY".into()
            },
            "actor_id=None: release returns example:set_belief to NO_EXECUTION_AUTHORITY"
        );
    }

    //     2. Retroactive `declare_operations`: if `"graph:a"` (whole-actor hand-off) registered a partition on
    //        `example:set_belief` BEFORE `declare_operations` classified it as `agent.beliefs`, calling
    //        `declare_operations` immediately queues revocation so B3 revokes epoch 1 and rejects the stale queued
    //        intent `NOT_AUTHORISED` (I-14), unblocking `agency:1`'s B2 belief write.
    {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:ds_retro", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        let mut ho = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        ho.leases.grant("agent:jessen", "executor:default").unwrap();
        comp.hand_off(
            &mut ho,
            make_handoff(
                "agent:jessen",
                "ho:retro",
                "executor:default",
                "graph:a",
                1,
                2,
            ),
        )
        .unwrap();

        let mut ag = ScriptedFencedAgency::default();
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:pre_decl",
                "graph:a",
                "example:set_belief",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(
            routing(&r1, "req:pre_decl"),
            "queued".into(),
            "before declare_operations, undeclared action is treated as executor action"
        );
        assert_eq!(
            world
                .decision_leases
                .current_scoped("individual:jessen", "example:set_belief")
                .map(|l| (l.active, l.epoch)),
            Some((true, 1))
        );

        // Retroactively declare `example:set_belief` as `agent.beliefs`: partition must be queued for revocation!
        comp.declare_operations(&extended_vocab()).unwrap();
        ag.script.insert(
            2,
            vec![make_agency_intent(
                "op:b2_after_decl",
                "example:set_belief",
                "individual:jessen",
                2,
            )],
        );
        nar.requests.clear();
        let r2 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
            .unwrap();
        assert_eq!(
            world
                .decision_leases
                .current_scoped("individual:jessen", "example:set_belief")
                .map(|l| (l.active, l.epoch)),
            Some((false, 1))
        );
        assert_eq!(
            delivered_status(&r2, "req:pre_decl"),
            "rejected".into(),
            "retroactive declare_operations revokes stale epoch-1 partition (I-14)"
        );
        assert!(!world
            .committed
            .iter()
            .any(|i| i.operation_id == "sess:ds_retro:request:req:pre_decl"));
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:b2_after_decl")
                .count(),
            1,
            "agency B2 belief write commits after retroactive declare_operations"
        );
    }

    //     3. Legacy pre-round-7 checkpoint `restore` (omitting `holder` on `execution_partitions`):
    //        reconciles fail-closed (NEXUS §18, I-14, NX-03.T3) by queueing EVERY holder-less legacy partition into
    //        `partition_revocations` (never fabricating a holder from post-change `ownership`), so B3 revokes unverified
    //        epoch 1 before commit, agency B2 commits unassigned `example:set_belief` without lockout, and `"graph:a"`
    //        registers fresh holder-tracked epoch 2 at B6 for `example:act` (and explicitly assigned `example:set_belief`).
    for explicit_belief in [false, true] {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:ds_legacy", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.declare_operations(&extended_vocab()).unwrap();
        let mut ho = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        ho.leases.grant("agent:jessen", "executor:default").unwrap();
        comp.hand_off(
            &mut ho,
            make_handoff(
                "agent:jessen",
                "ho:leg",
                "executor:default",
                "graph:a",
                1,
                2,
            ),
        )
        .unwrap();
        if explicit_belief {
            comp.assign_execution_authority(
                "example:set_belief",
                Some("individual:jessen"),
                "graph:a",
            )
            .unwrap();
        }
        // Synthesize a legacy pre-round-7 checkpoint whose `execution_partitions` omit `holder`.
        let mut cp = comp.checkpoint();
        let legacy_parts = Value::List(vec![
            Value::map([
                ("actor", "individual:jessen".into()),
                ("operation", "example:set_belief".into()),
                ("epoch", 1.into()),
            ]),
            Value::map([
                ("actor", "individual:jessen".into()),
                ("operation", "example:act".into()),
                ("epoch", 1.into()),
            ]),
        ]);
        if let Value::Map(ref mut top) = cp {
            if let Some(Value::Map(ref mut payload)) = top.get_mut("payload") {
                payload.insert("execution_partitions".into(), legacy_parts);
            }
            let new_hash = nexus::json::hash(top.get("payload").unwrap());
            top.insert("state_hash".into(), new_hash.into());
        }
        // Register matching world partitions (even a stale one for example:set_belief when explicit_belief == false)
        // so we prove legacy restore revokes an ownerless decision-state partition and unblocks agency B2!
        world
            .decision_leases
            .grant_scoped(
                "individual:jessen",
                "example:act",
                "sess:ds_legacy:narrative",
            )
            .unwrap();
        world
            .decision_leases
            .grant_scoped(
                "individual:jessen",
                "example:set_belief",
                "sess:ds_legacy:narrative",
            )
            .unwrap();
        let mut comp_r = Composition::new("sess:ds_legacy", &slots, &[&world]).unwrap();
        comp_r.restore(&cp).unwrap();
        let restored_cp = comp_r.checkpoint();
        // Restored checkpoint must round-trip cleanly through a second restore (no empty-string holder emitted!).
        let mut comp_r2 = Composition::new("sess:ds_legacy", &slots, &[&world]).unwrap();
        comp_r2.restore(&restored_cp).unwrap();
        assert_eq!(
            comp_r2.checkpoint().get("state_hash"),
            restored_cp.get("state_hash"),
            "explicit_belief={explicit_belief}: re-restored checkpoint round-trips"
        );
        let restored_parts = restored_cp
            .get("payload")
            .and_then(|p| p.get("execution_partitions"))
            .and_then(Value::as_list)
            .expect("execution_partitions list");
        let restored_revs = restored_cp
            .get("payload")
            .and_then(|p| p.get("partition_revocations"))
            .and_then(Value::as_list)
            .expect("partition_revocations list");
        // Fail-closed legacy reconciliation (NEXUS §18, I-14, NX-03.T3): NEITHER holder-less entry fabricates a grant
        // in execution_partitions; BOTH are queued in partition_revocations so B3 revokes unverified epoch 1 first.
        assert!(restored_parts.is_empty(), "explicit_belief={explicit_belief}: holder-less legacy entries are never inferred into execution_partitions: {restored_parts:?}");
        for op_name in ["example:act", "example:set_belief"] {
            assert!(
                restored_revs
                    .iter()
                    .any(|e| e.get("actor").and_then(Value::as_str) == Some("individual:jessen") && e.get("operation").and_then(Value::as_str) == Some(op_name)),
                "explicit_belief={explicit_belief}: legacy restore queues {op_name} for B3 revocation"
            );
        }
        let mut ag = ScriptedFencedAgency::default();
        ag.default_narrative_answer = Some(InterventionDecision::Refuse {
            reason: "NO".into(),
        });
        ag.script.insert(
            1,
            vec![make_agency_intent(
                "op:leg_b2_bel",
                "example:set_belief",
                "individual:jessen",
                1,
            )],
        );
        let mut nar = AskingNarrative {
            requests: vec![
                graph_request(
                    "req:leg_bel",
                    "graph:a",
                    "example:set_belief",
                    "agent:jessen",
                ),
                graph_request("req:leg_act", "graph:a", "example:act", "agent:jessen"),
            ],
            inputs: Vec::new(),
        };
        let r1 = comp_r
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(
            routing(&r1, "req:leg_act"),
            "queued".into(),
            "explicit_belief={explicit_belief}: example:act obtains fresh epoch-2 partition at B6"
        );
        assert_eq!(
            world.decision_leases.current_scoped("individual:jessen", "example:act").map(|l| (l.active, l.epoch)),
            Some((true, 2)),
            "explicit_belief={explicit_belief}: B3 revoked unverified epoch 1 and B6 granted fresh holder-tracked epoch 2 for example:act"
        );
        if explicit_belief {
            assert!(ag.asked.is_empty());
            assert_eq!(routing(&r1, "req:leg_bel"), "queued".into());
            assert_eq!(
                world
                    .decision_leases
                    .current_scoped("individual:jessen", "example:set_belief")
                    .map(|l| (l.active, l.epoch)),
                Some((true, 2))
            );
            assert!(!world
                .admitted
                .iter()
                .any(|i| i.operation_id == "op:leg_b2_bel"));
        } else {
            assert_eq!(
                world
                    .decision_leases
                    .current_scoped("individual:jessen", "example:set_belief")
                    .map(|l| (l.active, l.epoch)),
                Some((false, 1)),
                "stale legacy belief partition revoked at B3 before commit"
            );
            assert_eq!(
                world
                    .committed
                    .iter()
                    .filter(|i| i.operation_id == "op:leg_b2_bel")
                    .count(),
                1,
                "agency B2 belief write commits after legacy partition revocation"
            );
            assert_eq!(ag.asked, vec!["req:leg_bel"]);
            assert_eq!(routing(&r1, "req:leg_bel"), "refused:NO".into());
        }
    }

    // (e) GEN-04 checkpoint/restore parity AND NEXUS §19 `Composition::replay_with` (including `hand_off_recorded`
    //     ending `"graph:a"`'s whole-actor authority back to `"executor:default"`):
    //     exercises belief write, goal write, action, explicit op assignment & release, and `hand_off_recorded`
    //     revoking `"graph:a"`'s whole-actor authority and restoring `agency:1`'s execution of `example:act`.
    {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:ds_e", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.declare_operations(&extended_vocab()).unwrap();
        let mut ho = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        ho.leases.grant("agent:jessen", "executor:default").unwrap();

        let mut replay_world = world.clone();
        let mut record = comp
            .begin_run(&world, BTreeMap::new(), Value::Null)
            .unwrap();

        // Hand whole-actor execution authority to `"graph:a"` via `hand_off_recorded` (epoch 1 -> 2).
        comp.hand_off_recorded(
            &mut ho,
            make_handoff(
                "agent:jessen",
                "ho:e_to_ga",
                "executor:default",
                "graph:a",
                1,
                2,
            ),
            &mut record,
        )
        .unwrap();

        // Tick 1: belief write (refused), goal write (accepted under agency lease), action (direct epoch 1);
        // agency B2 belief + goal commit, B2 action fenced NOT_AUTHORISED.
        let mut ag = ScriptedFencedAgency::default();
        ag.decision_auth
            .insert("agent:jessen".into(), ("agency:1".into(), 1));
        ag.narrative_answers.insert(
            "req:e1_bel".into(),
            InterventionDecision::Refuse {
                reason: "NO_BELIEF".into(),
            },
        );
        ag.narrative_answers
            .insert("req:e1_goal".into(), InterventionDecision::Accept);
        ag.script.insert(
            1,
            vec![
                make_agency_intent("op:e1_b2_bel", "example:set_belief", "individual:jessen", 1),
                make_agency_intent("op:e1_b2_goal", "example:set_goal", "individual:jessen", 1),
                make_agency_intent("op:e1_b2_act", "example:act", "individual:jessen", 1),
            ],
        );
        let mut nar = AskingNarrative {
            requests: vec![
                graph_request(
                    "req:e1_bel",
                    "graph:a",
                    "example:set_belief",
                    "agent:jessen",
                ),
                graph_request(
                    "req:e1_goal",
                    "graph:a",
                    "example:set_goal",
                    "individual:jessen",
                ),
                graph_request("req:e1_act", "graph:a", "example:act", "agent:jessen"),
            ],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                1,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(ag.asked, vec!["req:e1_bel", "req:e1_goal"]);
        assert_eq!(routing(&r1, "req:e1_bel"), "refused:NO_BELIEF".into());
        assert_eq!(routing(&r1, "req:e1_goal"), "queued".into());
        assert_eq!(routing(&r1, "req:e1_act"), "queued".into());
        assert!(world
            .decision_leases
            .current_scoped("individual:jessen", "example:set_belief")
            .is_none());
        assert!(world
            .decision_leases
            .current_scoped("individual:jessen", "example:set_goal")
            .is_none());
        assert_eq!(
            world
                .decision_leases
                .current_scoped("individual:jessen", "example:act")
                .map(|l| (l.active, l.epoch)),
            Some((true, 1))
        );
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:e1_b2_bel")
                .count(),
            1
        );
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:e1_b2_goal")
                .count(),
            1
        );
        assert!(!world
            .admitted
            .iter()
            .any(|i| i.operation_id == "op:e1_b2_act"));

        // Save mid-run coordinated checkpoint after tick 1!
        let saved_w_mid = nexus::Checkpoint::export_checkpoint(&world).unwrap();
        let saved_c_mid = comp.checkpoint();

        // Explicitly assign `example:set_belief` to `"graph:a"` -> tick 2 executes directly & fences agency B2 belief.
        comp.assign_execution_authority("example:set_belief", Some("individual:jessen"), "graph:a")
            .unwrap();
        ag.asked.clear();
        ag.script.insert(
            2,
            vec![
                make_agency_intent("op:e2_b2_bel", "example:set_belief", "individual:jessen", 2),
                make_agency_intent("op:e2_b2_goal", "example:set_goal", "individual:jessen", 2),
            ],
        );
        nar.requests = vec![graph_request(
            "req:e2_bel_direct",
            "graph:a",
            "example:set_belief",
            "agent:jessen",
        )];
        let r2 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                2,
                100,
                &mut record,
            )
            .unwrap();
        assert!(
            ag.asked.is_empty(),
            "assigned example:set_belief executes directly"
        );
        assert_eq!(routing(&r2, "req:e2_bel_direct"), "queued".into());
        assert_eq!(delivered_status(&r2, "req:e1_goal"), "completed".into());
        assert_eq!(delivered_status(&r2, "req:e1_act"), "completed".into());
        assert!(
            !world
                .admitted
                .iter()
                .any(|i| i.operation_id == "op:e2_b2_bel"),
            "assigned example:set_belief fenced at B3"
        );
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:e2_b2_goal")
                .count(),
            1,
            "unassigned example:set_goal still commits"
        );

        // Release `example:set_belief` -> tick 3 revokes epoch 1 (rejecting `req:e2_bel_direct` I-14), agency B2 belief
        // commits again, graph:a queues `example:act` (direct) and `example:set_belief` (back to RequestMotivation, accepted).
        comp.release_execution_authority("example:set_belief", Some("individual:jessen"))
            .unwrap();
        ag.asked.clear();
        ag.narrative_answers
            .insert("req:e3_bel_mot".into(), InterventionDecision::Accept);
        ag.script.insert(
            3,
            vec![make_agency_intent(
                "op:e3_b2_bel",
                "example:set_belief",
                "individual:jessen",
                3,
            )],
        );
        nar.requests = vec![
            graph_request(
                "req:e3_act_pre_ho",
                "graph:a",
                "example:act",
                "agent:jessen",
            ),
            graph_request(
                "req:e3_bel_mot",
                "graph:a",
                "example:set_belief",
                "agent:jessen",
            ),
        ];
        let r3 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                3,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(
            delivered_status(&r3, "req:e2_bel_direct"),
            "rejected".into(),
            "released example:set_belief rejects stale epoch-1 intent"
        );
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:e3_b2_bel")
                .count(),
            1
        );
        assert_eq!(ag.asked, vec!["req:e3_bel_mot"]);
        assert_eq!(routing(&r3, "req:e3_bel_mot"), "queued".into());
        assert_eq!(routing(&r3, "req:e3_act_pre_ho"), "queued".into());

        // End `"graph:a"`'s whole-actor authority via `hand_off_recorded` back to `"executor:default"` (epoch 2 -> 3)!
        comp.hand_off_recorded(
            &mut ho,
            make_handoff(
                "agent:jessen",
                "ho:e_back",
                "graph:a",
                "executor:default",
                2,
                3,
            ),
            &mut record,
        )
        .unwrap();

        // Tick 4: B3 revokes `"graph:a"`'s `example:act` partition (rejecting `req:e3_act_pre_ho` I-14); tick-3
        // accepted `req:e3_bel_mot` commits under `agency:1`'s lease; agency B2 act/belief/goal ALL commit once!
        ag.asked.clear();
        ag.script.insert(
            4,
            vec![
                make_agency_intent("op:e4_b2_act", "example:act", "individual:jessen", 4),
                make_agency_intent("op:e4_b2_bel", "example:set_belief", "individual:jessen", 4),
                make_agency_intent("op:e4_b2_goal", "example:set_goal", "individual:jessen", 4),
            ],
        );
        nar.requests.clear();
        let r4 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                4,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(
            delivered_status(&r4, "req:e3_act_pre_ho"),
            "rejected".into(),
            "hand_off_recorded revokes graph:a's example:act partition"
        );
        assert_eq!(
            delivered_status(&r4, "req:e3_bel_mot"),
            "completed".into(),
            "accepted belief request commits under agency lease"
        );
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:e4_b2_act")
                .count(),
            1
        );
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:e4_b2_bel")
                .count(),
            1
        );
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:e4_b2_goal")
                .count(),
            1
        );

        // GEN-04: restore mid-run checkpoint and run ticks 2..=4 with identical inputs -> bit-for-bit parity!
        let mut world_r = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        nexus::Checkpoint::restore_checkpoint(&mut world_r, &saved_w_mid).unwrap();
        let mut comp_r = Composition::new("sess:ds_e", &slots, &[&world_r]).unwrap();
        comp_r.restore(&saved_c_mid).unwrap();
        let mut ho_r = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        ho_r.leases
            .grant("agent:jessen", "executor:default")
            .unwrap();
        ho_r.leases.transfer("agent:jessen", "graph:a").unwrap();
        let mut ag_r = ScriptedFencedAgency::default();
        ag_r.decision_auth
            .insert("agent:jessen".into(), ("agency:1".into(), 1));
        ag_r.narrative_answers
            .insert("req:e3_bel_mot".into(), InterventionDecision::Accept);

        comp_r
            .assign_execution_authority("example:set_belief", Some("individual:jessen"), "graph:a")
            .unwrap();
        ag_r.script.insert(
            2,
            vec![
                make_agency_intent("op:e2_b2_bel", "example:set_belief", "individual:jessen", 2),
                make_agency_intent("op:e2_b2_goal", "example:set_goal", "individual:jessen", 2),
            ],
        );
        let mut nar_r = AskingNarrative {
            requests: vec![graph_request(
                "req:e2_bel_direct",
                "graph:a",
                "example:set_belief",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        let r2_r = comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                2,
                100,
            )
            .unwrap();
        assert_eq!(
            r2_r.routed_requests, r2.routed_requests,
            "restored tick 2 routed requests match"
        );

        comp_r
            .release_execution_authority("example:set_belief", Some("individual:jessen"))
            .unwrap();
        ag_r.script.insert(
            3,
            vec![make_agency_intent(
                "op:e3_b2_bel",
                "example:set_belief",
                "individual:jessen",
                3,
            )],
        );
        nar_r.requests = vec![
            graph_request(
                "req:e3_act_pre_ho",
                "graph:a",
                "example:act",
                "agent:jessen",
            ),
            graph_request(
                "req:e3_bel_mot",
                "graph:a",
                "example:set_belief",
                "agent:jessen",
            ),
        ];
        let r3_r = comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                3,
                100,
            )
            .unwrap();
        assert_eq!(
            r3_r.routed_requests, r3.routed_requests,
            "restored tick 3 routed requests match"
        );

        comp_r
            .hand_off(
                &mut ho_r,
                make_handoff(
                    "agent:jessen",
                    "ho:e_back",
                    "graph:a",
                    "executor:default",
                    2,
                    3,
                ),
            )
            .unwrap();
        ag_r.script.insert(
            4,
            vec![
                make_agency_intent("op:e4_b2_act", "example:act", "individual:jessen", 4),
                make_agency_intent("op:e4_b2_bel", "example:set_belief", "individual:jessen", 4),
                make_agency_intent("op:e4_b2_goal", "example:set_goal", "individual:jessen", 4),
            ],
        );
        nar_r.requests.clear();
        let r4_r = comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                4,
                100,
            )
            .unwrap();
        assert_eq!(
            r4_r.routed_requests, r4.routed_requests,
            "restored tick 4 routed requests match"
        );
        assert_eq!(
            nexus::Checkpoint::state_hash(&world_r),
            nexus::Checkpoint::state_hash(&world),
            "GEN-04: restored world hash == uninterrupted"
        );
        assert_eq!(
            comp_r.checkpoint().get("state_hash"),
            comp.checkpoint().get("state_hash"),
            "GEN-04: restored coordinator hash == uninterrupted"
        );

        // NEXUS §19: `Composition::replay_with` (including `hand_off_recorded`) matches bit-for-bit with zero live dispatch!
        let replayed = Composition::replay_with(
            &record,
            &slots,
            &mut replay_world,
            nexus::record::ReplayParts::default(),
            &BTreeMap::new(),
            &Value::Null,
        )
        .unwrap();
        assert!(
            replayed.is_ok(),
            "NEXUS §19 replay_with must succeed: {replayed:?}"
        );
        assert_eq!(
            nexus::Checkpoint::state_hash(&replay_world),
            nexus::Checkpoint::state_hash(&world),
            "NEXUS §19: replay world hash == live"
        );
    }
}

#[test]
fn nx01_t2_agency_executors_excluded_from_direct_execution_and_legacy_checkpoint_restore() {
    // NX-01.T2: "An unauthorized or rejected intent does not mutate the world. The caller receives a defined outcome."
    // NEXUS §7: "Separate write authority, read authority, decision authority, and execution authority."
    // NEXUS §13 / AUTH-006: "Transfer authority at a barrier, revoke the old lease, reconcile outstanding work, and
    // grant a new epoch."
    // NEXUS §14 / AUTH-004 / AUTH-005: "Motivation requests shall use an authorized goal or commitment interface with
    // explicit acceptance/refusal rules. Direct execution requires assigned authority and an executor. A CNG request
    // shall not override agent decisions implicitly."
    // EDICT Addendum 01 ED-A020; NEXUS §18, §19; I-14, GEN-04, GEN-05, GEN-06.
    //
    // One rule governs who may hold external execution authority over an actor's operation across B3
    // (`execution_unauthorised`), B6 (`effective_execution_holder` / `executes_directly`), `handle_narrative_request`
    // (`Some(actor)` and `None`), `prune_released_partitions`, `register_agency_executor`, and checkpoint `restore`
    // (both legacy pre-round-7 checkpoints omitting `holder` and current checkpoints): an agency executor
    // (`agency_scope` or a member of `agency_executors`) is NEVER an external direct-execution holder; any stale
    // `<session>:narrative` partition governed by one is queued into `partition_revocations` for B3 revocation and
    // never recorded in `execution_partitions`.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &["example:act", "example:other"];
    let make_handoff =
        |actor: &str, op: &str, from: &str, to: &str, revoked: u64, granted: u64| HandoffRequest {
            actor_id: actor.into(),
            operation_id: op.into(),
            from_executor: from.into(),
            to_executor: to.into(),
            revoked_epoch: revoked,
            granted_epoch: granted,
            checkpoint_version: 1,
            checkpoint: Value::map([]),
            resource_claims: Vec::new(),
        };
    let make_agency_intent = |op_id: &str, action: &str, actor: &str, tick: Tick| Intent {
        operation_id: op_id.into(),
        issuer_id: "agency:1".into(),
        actor_ref: Some(actor.into()),
        action_type: action.into(),
        schema_version: 1,
        effective_tick: Some(tick),
        expected_revisions: BTreeMap::new(),
        execution_epoch: Some(1),
        parameters: Value::map([("by", actor.into())]),
    };
    let make_direct_req =
        |id: &str, graph: &str, actor: Option<&str>, action: &str| NarrativeRequest {
            request_id: id.into(),
            class: InterventionClass::DirectExecution,
            graph_id: graph.into(),
            occurrence_id: "occ:1".into(),
            role_id: Some("role:target".into()),
            actor_id: actor.map(str::to_string),
            action_type: action.into(),
            parameters: Value::map([]),
            expiry_tick: Some(20),
            correlation_id: format!("corr:{id}"),
        };
    let delivered_status = |report: &TickReport, request_id: &str| {
        report
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id))
            .and_then(|r| r.get("status").cloned())
            .unwrap_or(Value::Null)
    };
    let rehash_cp = |cp: &mut Value| {
        if let Value::Map(top) = cp {
            let h = nexus::json::hash(top.get("payload").unwrap());
            top.insert("state_hash".into(), h.into());
        }
    };

    // (a) Pre-round-7 legacy checkpoint (omitting `holder` on `execution_partitions`, matching `9170fdf`) under:
    //     1. Explicit carve-out of `example:act` to `"agency:1"` (keyed by entity, agent id, and `None`) under
    //        whole-actor `hand_off` to `"graph:a"` (with `"example:other"` still held by `"graph:a"` as control);
    //     2. Explicit carve-out of `example:act` to `"executor:default"` (learnt in `agency_executors`) under
    //        whole-actor `hand_off` to `"graph:a"` — BOTH when checkpoint carries `agency_executors` AND when a
    //        pre-`agency_executors` legacy checkpoint omits it and host pre-registers `register_agency_executor`;
    //     3. Returned whole-actor `hand_off` (`family::DECISIONS` -> `"executor:default"` and `"agency:1"`);
    //     4. A checkpoint carrying explicit `holder: "agency:1"` / `"executor:default"` (must also be pruned to
    //        `partition_revocations` and never recorded in `execution_partitions`).
    enum LegacyCase {
        CarveOut {
            holder: &'static str,
            assign_actor: Option<&'static str>,
            omit_agency_executors: bool,
        },
        ReturnedHandoff {
            holder: &'static str,
        },
        ExplicitAgencyHolder {
            holder: &'static str,
        },
    }
    let legacy_cases = [
        (
            "carve-agency-entity",
            LegacyCase::CarveOut {
                holder: "agency:1",
                assign_actor: Some("individual:jessen"),
                omit_agency_executors: false,
            },
        ),
        (
            "carve-agency-agent",
            LegacyCase::CarveOut {
                holder: "agency:1",
                assign_actor: Some("agent:jessen"),
                omit_agency_executors: false,
            },
        ),
        (
            "carve-agency-any",
            LegacyCase::CarveOut {
                holder: "agency:1",
                assign_actor: None,
                omit_agency_executors: false,
            },
        ),
        (
            "carve-exec-entity",
            LegacyCase::CarveOut {
                holder: "executor:default",
                assign_actor: Some("individual:jessen"),
                omit_agency_executors: false,
            },
        ),
        (
            "carve-exec-omit-list",
            LegacyCase::CarveOut {
                holder: "executor:default",
                assign_actor: Some("individual:jessen"),
                omit_agency_executors: true,
            },
        ),
        (
            "returned-exec",
            LegacyCase::ReturnedHandoff {
                holder: "executor:default",
            },
        ),
        (
            "returned-agency",
            LegacyCase::ReturnedHandoff { holder: "agency:1" },
        ),
        (
            "explicit-holder-agency",
            LegacyCase::ExplicitAgencyHolder { holder: "agency:1" },
        ),
        (
            "explicit-holder-exec",
            LegacyCase::ExplicitAgencyHolder {
                holder: "executor:default",
            },
        ),
    ];

    for (label, mode) in legacy_cases {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:leg_ag", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        let mut ho = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        ho.leases.grant("agent:jessen", "executor:default").unwrap();
        comp.hand_off(
            &mut ho,
            make_handoff(
                "agent:jessen",
                "ho:to_ga",
                "executor:default",
                "graph:a",
                1,
                2,
            ),
        )
        .unwrap();

        let (expect_other_kept, holder_name, omit_execs, explicit_holder) = match mode {
            LegacyCase::CarveOut {
                holder,
                assign_actor,
                omit_agency_executors,
            } => {
                comp.assign_execution_authority("example:act", assign_actor, holder)
                    .unwrap();
                // Pre-round-7 checkpoints omit `holder` on every partition: fail closed and revoke both!
                (false, holder, omit_agency_executors, false)
            }
            LegacyCase::ReturnedHandoff { holder } => {
                comp.hand_off(
                    &mut ho,
                    make_handoff("agent:jessen", "ho:back", "graph:a", holder, 2, 3),
                )
                .unwrap();
                (false, holder, false, false)
            }
            LegacyCase::ExplicitAgencyHolder { holder } => {
                comp.assign_execution_authority("example:act", Some("individual:jessen"), holder)
                    .unwrap();
                // Current checkpoint with explicit holders: agency-held `example:act` is revoked while explicit
                // verified `holder: "graph:a"` control `example:other` stays active!
                (true, holder, false, true)
            }
        };

        // Synthesize checkpoint with a `<session>:narrative` partition on `("individual:jessen", "example:act")`
        // (and control `("individual:jessen", "example:other")`).
        let mut cp = comp.checkpoint();
        let (act_entry, other_entry) = if explicit_holder {
            (
                Value::map([
                    ("actor", "individual:jessen".into()),
                    ("operation", "example:act".into()),
                    ("holder", holder_name.into()),
                    ("epoch", 1.into()),
                ]),
                Value::map([
                    ("actor", "individual:jessen".into()),
                    ("operation", "example:other".into()),
                    ("holder", "graph:a".into()),
                    ("epoch", 1.into()),
                ]),
            )
        } else {
            (
                Value::map([
                    ("actor", "individual:jessen".into()),
                    ("operation", "example:act".into()),
                    ("epoch", 1.into()),
                ]),
                Value::map([
                    ("actor", "individual:jessen".into()),
                    ("operation", "example:other".into()),
                    ("epoch", 1.into()),
                ]),
            )
        };
        if let Value::Map(ref mut top) = cp {
            if let Some(Value::Map(ref mut payload)) = top.get_mut("payload") {
                payload.insert(
                    "execution_partitions".into(),
                    Value::List(vec![act_entry, other_entry]),
                );
                payload.insert("partition_revocations".into(), Value::List(Vec::new()));
                if omit_execs {
                    payload.remove("agency_executors");
                }
            }
        }
        rehash_cp(&mut cp);

        // World holds the live `<session>:narrative` epoch-1 partitions matching the saved checkpoint.
        world
            .decision_leases
            .grant_scoped("individual:jessen", "example:act", "sess:leg_ag:narrative")
            .unwrap();
        world
            .decision_leases
            .grant_scoped(
                "individual:jessen",
                "example:other",
                "sess:leg_ag:narrative",
            )
            .unwrap();

        let mut comp_r = Composition::new("sess:leg_ag", &slots, &[&world]).unwrap();
        if omit_execs {
            comp_r.register_agency_executor("executor:default");
        }
        comp_r.restore(&cp).unwrap();

        // Check restored checkpoint: `example:act` MUST be in `partition_revocations` and NEVER in `execution_partitions`!
        let restored_cp = comp_r.checkpoint();
        let restored_parts = restored_cp
            .get("payload")
            .and_then(|p| p.get("execution_partitions"))
            .and_then(Value::as_list)
            .expect("execution_partitions");
        let restored_revs = restored_cp
            .get("payload")
            .and_then(|p| p.get("partition_revocations"))
            .and_then(Value::as_list)
            .expect("partition_revocations");
        assert!(
            !restored_parts.iter().any(|e| e.get("operation").and_then(Value::as_str) == Some("example:act")),
            "{label}: restore must NOT keep an agency-governed <session>:narrative partition in execution_partitions: {restored_parts:?}"
        );
        assert!(
            restored_revs
                .iter()
                .any(
                    |e| e.get("actor").and_then(Value::as_str) == Some("individual:jessen")
                        && e.get("operation").and_then(Value::as_str) == Some("example:act")
                ),
            "{label}: restore must queue example:act into partition_revocations: {restored_revs:?}"
        );
        if expect_other_kept {
            assert_eq!(
                restored_parts
                    .iter()
                    .find(|e| e.get("operation").and_then(Value::as_str) == Some("example:other"))
                    .and_then(|e| e.get("holder"))
                    .and_then(Value::as_str),
                Some("graph:a"),
                "{label}: non-agency control example:other stays graph:a"
            );
        } else {
            assert!(
                restored_parts.is_empty(),
                "{label}: returned hand_off leaves no narrative execution_partitions"
            );
            assert!(
                restored_revs
                    .iter()
                    .any(
                        |e| e.get("actor").and_then(Value::as_str) == Some("individual:jessen")
                            && e.get("operation").and_then(Value::as_str) == Some("example:other")
                    ),
                "{label}: returned hand_off also queues example:other for revocation"
            );
        }

        // Round-trip `checkpoint()` -> `restore()` matches bit-for-bit!
        let mut comp_r2 = Composition::new("sess:leg_ag", &slots, &[&world]).unwrap();
        comp_r2.restore(&restored_cp).unwrap();
        assert_eq!(
            comp_r2.checkpoint().get("state_hash"),
            restored_cp.get("state_hash"),
            "{label}: round-trip checkpoint/restore matches"
        );

        // Tick 1: B3 revokes world partition epoch 1, `agency:1`'s B2 `example:act` commits ONCE without lockout,
        // AND an accepted B6 `RequestMotivation` carrying `graph_id == holder_name` (not DirectExecution!) submits
        // under `agency:1`'s lease with ZERO `<session>:narrative` partition!
        let mut ag = ScriptedFencedAgency::default();
        ag.decision_auth
            .insert("agent:jessen".into(), ("agency:1".into(), 1));
        ag.narrative_answers
            .insert("req:mot_ok".into(), InterventionDecision::Accept);
        ag.script.insert(
            1,
            vec![make_agency_intent(
                "op:b2_act",
                "example:act",
                "individual:jessen",
                1,
            )],
        );
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:mot_ok",
                holder_name,
                "example:act",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp_r
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(
            world
                .decision_leases
                .current_scoped("individual:jessen", "example:act")
                .map(|l| (l.active, l.epoch)),
            Some((false, 1)),
            "{label}: B3 revokes stale epoch-1 narrative partition and B6 does NOT revive it"
        );
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:b2_act")
                .count(),
            1,
            "{label}: agency B2 example:act commits once without lockout; receipts={:?}",
            r1.submitted_receipts
        );
        assert_eq!(
            ag.asked,
            vec!["req:mot_ok"],
            "{label}: request with graph_id={holder_name} must route as RequestMotivation"
        );
        assert_eq!(routing(&r1, "req:mot_ok"), "queued".into(), "{label}");
        let admitted_mot = world
            .admitted
            .iter()
            .find(|i| i.operation_id == "sess:leg_ag:request:req:mot_ok")
            .expect("admitted mot");
        assert_eq!(
            admitted_mot.issuer_id, "agency:1",
            "{label}: accepted RequestMotivation submits under agency:1 lease"
        );
        assert_eq!(admitted_mot.execution_epoch, Some(1), "{label}");

        // Tick 2: accepted B6 `RequestMotivation` commits ONCE!
        ag.script.clear();
        nar.requests.clear();
        let r2 = comp_r
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
            .unwrap();
        assert_eq!(
            delivered_status(&r2, "req:mot_ok"),
            "completed".into(),
            "{label}: accepted RequestMotivation commits once"
        );
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "sess:leg_ag:request:req:mot_ok")
                .count(),
            1,
            "{label}"
        );
    }

    // Also verify malformed non-list `agency_executors` or `owed_commits` in a checkpoint is refused `InvalidSchema` atomically.
    {
        let world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        let comp = Composition::new("sess:bad_opt", &slots, &[&world]).unwrap();
        for bad_field in ["agency_executors", "owed_commits"] {
            let mut cp = comp.checkpoint();
            if let Value::Map(ref mut top) = cp {
                if let Some(Value::Map(ref mut payload)) = top.get_mut("payload") {
                    payload.insert(bad_field.into(), 42.into());
                }
            }
            rehash_cp(&mut cp);
            let mut comp_bad = Composition::new("sess:bad_opt", &slots, &[&world]).unwrap();
            let before = comp_bad.checkpoint();
            assert_eq!(
                comp_bad.restore(&cp).unwrap_err().code,
                ErrorCode::InvalidSchema,
                "{bad_field} non-list refused"
            );
            assert_eq!(
                comp_bad.checkpoint(),
                before,
                "{bad_field} failed restore changes nothing"
            );
        }
    }

    // (b) Live B6 and `handle_narrative_request` (`Some(actor)` across both names AND `None`):
    //     1. Agency carve-out (`"agency:1"` and `"executor:default"`, keyed by entity/agent/`None`) AND returned
    //        `hand_off` (`family::DECISIONS` -> `"agency:1"` / `"executor:default"`, plus unpartitioned `None`):
    //        `handle_narrative_request(DirectExecution)` refuses `NO_EXECUTION_AUTHORITY`; live B6 with
    //        `graph_id == holder` routes as `RequestMotivation` — refusing `NOT_AUTHORISED` with `ag.asked.is_empty()`
    //        and ZERO `<session>:narrative` partition when `"controller:other"` holds `Authority::Decision`, and
    //        asking `agency:1` (never registering `<session>:narrative` or locking out `agency:1` B2) when `agency:1` decides.
    for holder in ["agency:1", "executor:default"] {
        for is_returned_handoff in [false, true] {
            for other_controller in [false, true] {
                for actor_name in ["agent:jessen", "individual:jessen"] {
                    let case = format!("live/{holder}/returned={is_returned_handoff}/other_ctrl={other_controller}/{actor_name}");
                    let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
                    world.register_actor_lease(
                        "individual:jessen",
                        if other_controller {
                            "controller:other"
                        } else {
                            "agency:1"
                        },
                    );
                    let mut comp = Composition::new("sess:live_ag", &slots, &[&world]).unwrap();
                    comp.register_decision_controller(
                        "agent:jessen",
                        if other_controller {
                            "controller:other"
                        } else {
                            "agency:1"
                        },
                    )
                    .unwrap();
                    comp.register_identity("agent:jessen", "individual:jessen")
                        .unwrap();
                    let mut ho = HandoffAgency {
                        leases: LeaseManager::new(),
                        checkpoints: Vec::new(),
                        supports: 1,
                    };
                    ho.leases.grant("agent:jessen", "executor:default").unwrap();
                    comp.hand_off(
                        &mut ho,
                        make_handoff("agent:jessen", "ho:1", "executor:default", "graph:a", 1, 2),
                    )
                    .unwrap();
                    if is_returned_handoff {
                        comp.hand_off(
                            &mut ho,
                            make_handoff("agent:jessen", "ho:2", "graph:a", holder, 2, 3),
                        )
                        .unwrap();
                    } else {
                        comp.assign_execution_authority(
                            "example:act",
                            Some("individual:jessen"),
                            holder,
                        )
                        .unwrap();
                    }

                    // `handle_narrative_request(DirectExecution)` with `Some(actor_name)` MUST refuse!
                    assert_eq!(
                        comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(
                            &make_direct_req("d:some", holder, Some(actor_name), "example:act"),
                            None
                        ),
                        InterventionDecision::Refuse { reason: "NO_EXECUTION_AUTHORITY".into() },
                        "{case}: handle_narrative_request(Some) must refuse DirectExecution for agency executor {holder}"
                    );

                    let mut ag = ScriptedFencedAgency::default();
                    ag.decision_auth
                        .insert("agent:jessen".into(), ("agency:1".into(), 1));
                    ag.narrative_answers
                        .insert("req:ag_graph".into(), InterventionDecision::Accept);
                    if !other_controller {
                        ag.script.insert(
                            1,
                            vec![make_agency_intent(
                                "op:b2_live",
                                "example:act",
                                "individual:jessen",
                                1,
                            )],
                        );
                    }
                    let mut nar = AskingNarrative {
                        requests: vec![graph_request(
                            "req:ag_graph",
                            holder,
                            "example:act",
                            actor_name,
                        )],
                        inputs: Vec::new(),
                    };
                    let r1 = comp
                        .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
                        .unwrap();
                    assert!(
                        world.decision_leases.current_scoped("individual:jessen", "example:act").is_none(),
                        "{case}: agency executor {holder} must NEVER register a <session>:narrative partition"
                    );
                    if other_controller {
                        assert!(
                            ag.asked.is_empty(),
                            "{case}: controller:other must refuse before asking agency (AUTH-005)"
                        );
                        assert!(ag.auth_queried.is_empty(), "{case}");
                        assert_eq!(
                            routing(&r1, "req:ag_graph"),
                            "NOT_AUTHORISED".into(),
                            "{case}"
                        );
                        assert!(world.admitted.is_empty(), "{case}: zero world admissions");
                    } else {
                        assert_eq!(
                            ag.asked,
                            vec!["req:ag_graph"],
                            "{case}: routed as RequestMotivation to agency (AUTH-004)"
                        );
                        assert_eq!(routing(&r1, "req:ag_graph"), "queued".into(), "{case}");
                        let adm = world
                            .admitted
                            .iter()
                            .find(|i| i.operation_id == "sess:live_ag:request:req:ag_graph")
                            .expect("admitted");
                        assert_eq!(
                            adm.issuer_id, "agency:1",
                            "{case}: submitted under agency:1 lease, not narrative"
                        );
                        assert_eq!(
                            world
                                .committed
                                .iter()
                                .filter(|i| i.operation_id == "op:b2_live")
                                .count(),
                            1,
                            "{case}: agency B2 commits once"
                        );
                    }
                }
            }
        }

        // `handle_narrative_request(DirectExecution)` with `actor_id: None`: BOTH unpartitioned op assignment AND
        // unpartitioned `family::DECISIONS` held by `holder` (`"agency:1"` / `"executor:default"`) must refuse!
        let world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        let mut comp_none = Composition::new("sess:none_ag", &slots, &[&world]).unwrap();
        comp_none.register_agency_executor("executor:default");
        comp_none
            .assign_execution_authority("example:act", None, holder)
            .unwrap();
        assert_eq!(
            comp_none.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(
                &make_direct_req("d:none_op", holder, None, "example:act"),
                None
            ),
            InterventionDecision::Refuse {
                reason: "NO_EXECUTION_AUTHORITY".into()
            },
            "actor_id=None op assignment to {holder} must refuse DirectExecution"
        );
        let mut comp_none_whole =
            Composition::new("sess:none_whole_ag", &slots, &[&world]).unwrap();
        comp_none_whole.register_agency_executor("executor:default");
        comp_none_whole
            .ownership
            .register(family::DECISIONS, Authority::Execution, holder, None)
            .unwrap();
        assert_eq!(
            comp_none_whole
                .handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(
                    &make_direct_req("d:none_whole", holder, None, "example:act"),
                    None
                ),
            InterventionDecision::Refuse {
                reason: "NO_EXECUTION_AUTHORITY".into()
            },
            "actor_id=None whole-actor family::DECISIONS to {holder} must refuse DirectExecution"
        );
    }

    //     2. Retroactive `register_agency_executor("executor:custom")` revokes an existing partition (both explicit op
    //        assignment AND whole-actor hand-off) BEFORE the next tick commits, rejecting queued stale epoch-1 intents
    //        `NOT_AUTHORISED` (I-14) and unblocking `agency:1`'s B2 commits!
    for via_handoff in [false, true] {
        let label = if via_handoff {
            "retro-handoff"
        } else {
            "retro-op"
        };
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:retro_ex", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        if via_handoff {
            let mut ho = HandoffAgency {
                leases: LeaseManager::new(),
                checkpoints: Vec::new(),
                supports: 1,
            };
            ho.leases.grant("agent:jessen", "executor:default").unwrap();
            comp.hand_off(
                &mut ho,
                make_handoff(
                    "agent:jessen",
                    "ho:to_cust",
                    "executor:default",
                    "executor:custom",
                    1,
                    2,
                ),
            )
            .unwrap();
        } else {
            comp.assign_execution_authority(
                "example:act",
                Some("individual:jessen"),
                "executor:custom",
            )
            .unwrap();
        }

        // Tick 1: before `register_agency_executor("executor:custom")`, `"executor:custom"` registers epoch 1 and queues an intent.
        let mut ag = ScriptedFencedAgency::default();
        ag.default_narrative_answer = Some(InterventionDecision::Refuse {
            reason: "DECLINED".into(),
        });
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:cust_stale",
                "executor:custom",
                "example:act",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(routing(&r1, "req:cust_stale"), "queued".into(), "{label}");
        assert_eq!(
            world
                .decision_leases
                .current_scoped("individual:jessen", "example:act")
                .map(|l| (l.active, l.epoch)),
            Some((true, 1)),
            "{label}"
        );

        // Retroactively register `"executor:custom"` as an agency executor!
        comp.register_agency_executor("executor:custom");
        assert_eq!(
            comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(
                &make_direct_req(
                    "d:after_reg",
                    "executor:custom",
                    Some("agent:jessen"),
                    "example:act"
                ),
                None
            ),
            InterventionDecision::Refuse {
                reason: "NO_EXECUTION_AUTHORITY".into()
            },
            "{label}: handle_narrative_request refuses immediately after register_agency_executor"
        );
        let cp_after = comp.checkpoint();
        let parts_after = cp_after
            .get("payload")
            .and_then(|p| p.get("execution_partitions"))
            .and_then(Value::as_list)
            .unwrap();
        let revs_after = cp_after
            .get("payload")
            .and_then(|p| p.get("partition_revocations"))
            .and_then(Value::as_list)
            .unwrap();
        assert!(parts_after.is_empty(), "{label}: register_agency_executor immediately removes partition from execution_partitions");
        assert!(
            revs_after
                .iter()
                .any(
                    |e| e.get("actor").and_then(Value::as_str) == Some("individual:jessen")
                        && e.get("operation").and_then(Value::as_str) == Some("example:act")
                ),
            "{label}: register_agency_executor immediately queues partition_revocations"
        );

        // Tick 2: B3 revokes epoch 1 -> `req:cust_stale` is rejected NOT_AUTHORISED (zero unauthorized commit, I-14),
        // `agency:1`'s B2 `example:act` commits ONCE, and a new request from `"executor:custom"` is RequestMotivation!
        ag.asked.clear();
        ag.script.insert(
            2,
            vec![make_agency_intent(
                "op:b2_after_reg",
                "example:act",
                "individual:jessen",
                2,
            )],
        );
        nar.requests = vec![graph_request(
            "req:cust_after",
            "executor:custom",
            "example:act",
            "agent:jessen",
        )];
        let r2 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
            .unwrap();
        assert_eq!(
            world
                .decision_leases
                .current_scoped("individual:jessen", "example:act")
                .map(|l| (l.active, l.epoch)),
            Some((false, 1)),
            "{label}"
        );
        assert_eq!(
            delivered_status(&r2, "req:cust_stale"),
            "rejected".into(),
            "{label}: stale epoch-1 intent rejected (I-14)"
        );
        assert!(
            !world
                .committed
                .iter()
                .any(|i| i.operation_id == "sess:retro_ex:request:req:cust_stale"),
            "{label}"
        );
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:b2_after_reg")
                .count(),
            1,
            "{label}: agency B2 commits once"
        );
        assert_eq!(
            ag.asked,
            vec!["req:cust_after"],
            "{label}: request routed as RequestMotivation"
        );
        assert_eq!(
            routing(&r2, "req:cust_after"),
            "refused:DECLINED".into(),
            "{label}"
        );
    }

    //     3. Direct mutation on `pub comp.ownership` (sibling entry path) is also pruned at B3 before commit (I-14).
    {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:direct_own", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.assign_execution_authority("example:act", Some("individual:jessen"), "graph:a")
            .unwrap();
        let mut ag = ScriptedFencedAgency::default();
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:own_stale",
                "graph:a",
                "example:act",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert_eq!(routing(&r1, "req:own_stale"), "queued".into());
        // Caller directly mutates `comp.ownership` to transfer execution authority to `"agency:1"`.
        comp.ownership
            .transfer(
                "example:act",
                Authority::Execution,
                Some("individual:jessen"),
                "agency:1",
            )
            .unwrap();
        ag.script.insert(
            2,
            vec![make_agency_intent(
                "op:b2_own",
                "example:act",
                "individual:jessen",
                2,
            )],
        );
        nar.requests.clear();
        let r2 = comp
            .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
            .unwrap();
        assert_eq!(
            delivered_status(&r2, "req:own_stale"),
            "rejected".into(),
            "direct ownership mutation revokes stale partition at B3"
        );
        assert!(!world
            .committed
            .iter()
            .any(|i| i.operation_id == "sess:direct_own:request:req:own_stale"));
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:b2_own")
                .count(),
            1
        );
    }

    // (c) GEN-04 checkpoint/restore AND NEXUS §19 `Composition::replay_with` match bit-for-bit across agency carve-out,
    //     returned `hand_off_recorded`, and retroactive `register_agency_executor`.
    {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:ag_rep", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        let mut ho = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        ho.leases.grant("agent:jessen", "executor:default").unwrap();

        let mut replay_world = world.clone();
        let mut record = comp
            .begin_run(&world, BTreeMap::new(), Value::Null)
            .unwrap();

        // Tick 1: `"executor:custom"` holds explicit `example:act` (before register_agency_executor), registers epoch 1.
        comp.assign_execution_authority(
            "example:act",
            Some("individual:jessen"),
            "executor:custom",
        )
        .unwrap();
        let mut ag = ScriptedFencedAgency::default();
        ag.decision_auth
            .insert("agent:jessen".into(), ("agency:1".into(), 1));
        ag.narrative_answers
            .insert("req:rep_mot".into(), InterventionDecision::Accept);
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:rep_stale",
                "executor:custom",
                "example:act",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                1,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(routing(&r1, "req:rep_stale"), "queued".into());

        // Retroactively register `"executor:custom"` as agency executor, then checkpoint mid-run!
        comp.register_agency_executor("executor:custom");
        let saved_w = nexus::Checkpoint::export_checkpoint(&world).unwrap();
        let saved_c = comp.checkpoint();

        // Tick 2: B3 revokes epoch 1 (`req:rep_stale` rejected I-14), `agency:1` B2 commits, `"executor:custom"` request routes as RequestMotivation (accepted under `agency:1` lease).
        ag.script.insert(
            2,
            vec![make_agency_intent(
                "op:rep_b2_2",
                "example:act",
                "individual:jessen",
                2,
            )],
        );
        nar.requests = vec![graph_request(
            "req:rep_mot",
            "executor:custom",
            "example:act",
            "agent:jessen",
        )];
        let r2 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                2,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(delivered_status(&r2, "req:rep_stale"), "rejected".into());
        assert_eq!(routing(&r2, "req:rep_mot"), "queued".into());

        // Hand off to `"graph:a"` then back to `"executor:default"` via `hand_off_recorded` and step tick 3.
        comp.hand_off_recorded(
            &mut ho,
            make_handoff("agent:jessen", "ho:r1", "executor:default", "graph:a", 1, 2),
            &mut record,
        )
        .unwrap();
        comp.hand_off_recorded(
            &mut ho,
            make_handoff("agent:jessen", "ho:r2", "graph:a", "executor:default", 2, 3),
            &mut record,
        )
        .unwrap();
        ag.script.insert(
            3,
            vec![make_agency_intent(
                "op:rep_b2_3",
                "example:other",
                "individual:jessen",
                3,
            )],
        );
        nar.requests.clear();
        let r3 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                3,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(delivered_status(&r3, "req:rep_mot"), "completed".into());
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == "op:rep_b2_3")
                .count(),
            1
        );

        // GEN-04: restore mid-run checkpoint and run ticks 2..=3 with identical inputs.
        let mut world_r = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        nexus::Checkpoint::restore_checkpoint(&mut world_r, &saved_w).unwrap();
        let mut comp_r = Composition::new("sess:ag_rep", &slots, &[&world_r]).unwrap();
        comp_r.restore(&saved_c).unwrap();
        let mut ho_r = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        ho_r.leases
            .grant("agent:jessen", "executor:default")
            .unwrap();
        let mut ag_r = ScriptedFencedAgency::default();
        ag_r.decision_auth
            .insert("agent:jessen".into(), ("agency:1".into(), 1));
        ag_r.narrative_answers
            .insert("req:rep_mot".into(), InterventionDecision::Accept);
        ag_r.script.insert(
            2,
            vec![make_agency_intent(
                "op:rep_b2_2",
                "example:act",
                "individual:jessen",
                2,
            )],
        );
        let mut nar_r = AskingNarrative {
            requests: vec![graph_request(
                "req:rep_mot",
                "executor:custom",
                "example:act",
                "agent:jessen",
            )],
            inputs: Vec::new(),
        };
        let r2_r = comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                2,
                100,
            )
            .unwrap();
        assert_eq!(r2_r.routed_requests, r2.routed_requests);
        comp_r
            .hand_off(
                &mut ho_r,
                make_handoff("agent:jessen", "ho:r1", "executor:default", "graph:a", 1, 2),
            )
            .unwrap();
        comp_r
            .hand_off(
                &mut ho_r,
                make_handoff("agent:jessen", "ho:r2", "graph:a", "executor:default", 2, 3),
            )
            .unwrap();
        ag_r.script.insert(
            3,
            vec![make_agency_intent(
                "op:rep_b2_3",
                "example:other",
                "individual:jessen",
                3,
            )],
        );
        nar_r.requests.clear();
        let r3_r = comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                3,
                100,
            )
            .unwrap();
        assert_eq!(r3_r.routed_requests, r3.routed_requests);
        assert_eq!(
            nexus::Checkpoint::state_hash(&world_r),
            nexus::Checkpoint::state_hash(&world),
            "GEN-04: restored world hash == uninterrupted"
        );
        assert_eq!(
            comp_r.checkpoint().get("state_hash"),
            comp.checkpoint().get("state_hash"),
            "GEN-04: restored coordinator hash == uninterrupted"
        );

        // NEXUS §19: `Composition::replay_with` matches bit-for-bit with zero live dispatch!
        let replayed = Composition::replay_with(
            &record,
            &slots,
            &mut replay_world,
            nexus::record::ReplayParts::default(),
            &BTreeMap::new(),
            &Value::Null,
        )
        .unwrap();
        assert!(
            replayed.is_ok(),
            "NEXUS §19 replay_with must succeed: {replayed:?}"
        );
        assert_eq!(
            nexus::Checkpoint::state_hash(&replay_world),
            nexus::Checkpoint::state_hash(&world),
            "NEXUS §19: replay world hash == live"
        );
    }
}

#[test]
fn nx03_t3_register_identity_prunes_displaced_partitions_across_actor_names() {
    // NX-03.T3: "An incompatible or incomplete checkpoint is rejected without a partial session restore. A stale
    // execution lease cannot commit an outcome."
    // NEXUS §9: "Validate an execution epoch at the actual commit boundary, not only at dispatch."
    // NEXUS §13: "Preserve entity identity."
    // NEXUS §7, §14, §18, §19; AUTH-005, AUTH-006, ED-A020, I-14, GEN-04, GEN-05.
    //
    // `Composition::register_identity(actor_id, entity)` links an actor's two names; after updating the identity map,
    // it must run `prune_released_partitions()` so BOTH non-world-entity `actor_id`-keyed partitions AND any
    // entity-keyed partition displaced by a pre-existing authority grant on `actor_id` (explicit operation assignment
    // via host or content `declare_operations`, whether to another graph `"graph:b"` or an agency executor
    // `"agency:1"` / `"executor:default"`) are immediately moved out of `execution_partitions` into
    // `partition_revocations` before the next tick commits (I-14).
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &["example:act", "example:other"];
    let make_handoff =
        |actor: &str, op: &str, from: &str, to: &str, revoked: u64, granted: u64| HandoffRequest {
            actor_id: actor.into(),
            operation_id: op.into(),
            from_executor: from.into(),
            to_executor: to.into(),
            revoked_epoch: revoked,
            granted_epoch: granted,
            checkpoint_version: 1,
            checkpoint: Value::map([]),
            resource_claims: Vec::new(),
        };
    let make_agency_intent = |op_id: &str, action: &str, actor: &str, tick: Tick| Intent {
        operation_id: op_id.into(),
        issuer_id: "agency:1".into(),
        actor_ref: Some(actor.into()),
        action_type: action.into(),
        schema_version: 1,
        effective_tick: Some(tick),
        expected_revisions: BTreeMap::new(),
        execution_epoch: Some(1),
        parameters: Value::map([("by", actor.into())]),
    };
    let delivered_status = |report: &TickReport, request_id: &str| {
        report
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id))
            .and_then(|r| r.get("status").cloned())
            .unwrap_or(Value::Null)
    };
    let has_partition = |cp: &Value, actor: &str, op: &str| {
        cp.get("payload")
            .and_then(|p| p.get("execution_partitions"))
            .and_then(Value::as_list)
            .is_some_and(|l| {
                l.iter().any(|e| {
                    e.get("actor").and_then(Value::as_str) == Some(actor)
                        && e.get("operation").and_then(Value::as_str) == Some(op)
                })
            })
    };
    let has_revocation = |cp: &Value, actor: &str, op: &str| {
        cp.get("payload")
            .and_then(|p| p.get("partition_revocations"))
            .and_then(Value::as_list)
            .is_some_and(|l| {
                l.iter().any(|e| {
                    e.get("actor").and_then(Value::as_str) == Some(actor)
                        && e.get("operation").and_then(Value::as_str) == Some(op)
                })
            })
    };

    // (a) Before `register_identity("agent:jessen", "individual:jessen")`, hand `"individual:jessen"` to `"graph:a"`
    //     (`hand_off`), step tick 1 so `"graph:a"` registers world partition `("individual:jessen", "example:act")`
    //     epoch 1 and queues a second epoch-1 intent (`req:ga_stale`); then assign `example:act` on
    //     `Some("agent:jessen")` to `"graph:b"` (host API AND content `declare_operations`), `"agency:1"`, or
    //     `"executor:default"`, and call `register_identity("agent:jessen", "individual:jessen")`.
    //     Also exercises GEN-04 checkpoint/restore right after `register_identity` and NEXUS §19 `replay_with`!
    enum Displacer {
        GraphBHost,
        GraphBContent,
        AgencyScope,
        AgencyExecutor,
    }
    for (label, displacer) in [
        ("graph-b-host", Displacer::GraphBHost),
        ("graph-b-content", Displacer::GraphBContent),
        ("agency-scope", Displacer::AgencyScope),
        ("agency-executor", Displacer::AgencyExecutor),
    ] {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:id_prune", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        let mut ho = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        ho.leases
            .grant("individual:jessen", "executor:default")
            .unwrap();

        let mut replay_world = world.clone();
        let mut record = comp
            .begin_run(&world, BTreeMap::new(), Value::Null)
            .unwrap();

        // Hand `"individual:jessen"` to `"graph:a"` (epoch 1 -> 2; learns `"executor:default"` in `agency_executors`).
        comp.hand_off_recorded(
            &mut ho,
            make_handoff(
                "individual:jessen",
                "ho:ent_ga",
                "executor:default",
                "graph:a",
                1,
                2,
            ),
            &mut record,
        )
        .unwrap();

        // Tick 1: `"graph:a"` registers world partition `("individual:jessen", "example:act")` epoch 1 and queues
        // `req:ga_stale` at epoch 1 for tick 2.
        let mut ag = ScriptedFencedAgency::default();
        ag.decision_auth
            .insert("agent:jessen".into(), ("agency:1".into(), 1));
        ag.narrative_answers
            .insert("req:ag_mot".into(), InterventionDecision::Accept);
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:ga_stale",
                "graph:a",
                "example:act",
                "individual:jessen",
            )],
            inputs: Vec::new(),
        };
        let r1 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                1,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(routing(&r1, "req:ga_stale"), "queued".into(), "{label}");
        assert_eq!(
            world
                .decision_leases
                .current_scoped("individual:jessen", "example:act")
                .map(|l| (l.active, l.epoch)),
            Some((true, 1)),
            "{label}"
        );
        assert!(
            has_partition(&comp.checkpoint(), "individual:jessen", "example:act"),
            "{label}"
        );

        // Assign `example:act` on `Some("agent:jessen")` BEFORE `register_identity`.
        match displacer {
            Displacer::GraphBHost => comp
                .assign_execution_authority("example:act", Some("agent:jessen"), "graph:b")
                .unwrap(),
            Displacer::GraphBContent => {
                let mut v = nexus::Vocabulary::new();
                v.define(
                    nexus::Symbol::new(
                        nexus::SymbolKind::Action,
                        "example:act",
                        "example:world",
                        "1",
                        Value::map([]),
                    )
                    .unwrap(),
                )
                .unwrap();
                v.define(
                    nexus::Symbol::new(
                        nexus::SymbolKind::AuthorityScope,
                        "scope:gb",
                        "example:nar",
                        "1",
                        Value::map([
                            ("authority", "execution".into()),
                            ("holder", "graph:b".into()),
                            ("operations", Value::List(vec!["example:act".into()])),
                            ("actors", Value::List(vec!["agent:jessen".into()])),
                        ]),
                    )
                    .unwrap(),
                )
                .unwrap();
                comp.declare_operations(&v).unwrap();
            }
            Displacer::AgencyScope => comp
                .assign_execution_authority("example:act", Some("agent:jessen"), "agency:1")
                .unwrap(),
            Displacer::AgencyExecutor => comp
                .assign_execution_authority("example:act", Some("agent:jessen"), "executor:default")
                .unwrap(),
        }
        // Names are not linked yet: `"graph:a"`'s partition still stands until `register_identity`.
        assert!(
            has_partition(&comp.checkpoint(), "individual:jessen", "example:act"),
            "{label}: before register_identity"
        );
        assert!(
            !has_revocation(&comp.checkpoint(), "individual:jessen", "example:act"),
            "{label}: before register_identity"
        );

        // Link `"agent:jessen"` <-> `"individual:jessen"`: displaced entity partition MUST be queued for revocation IMMEDIATELY!
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        let cp_after_id = comp.checkpoint();
        assert!(
            !has_partition(&cp_after_id, "individual:jessen", "example:act"),
            "{label}: register_identity must remove displaced entity partition from execution_partitions immediately"
        );
        assert!(
            has_revocation(&cp_after_id, "individual:jessen", "example:act"),
            "{label}: register_identity must queue displaced entity partition into partition_revocations immediately"
        );

        // Save mid-run coordinated checkpoint RIGHT AFTER `register_identity` (before tick 2)!
        let saved_w_mid = nexus::Checkpoint::export_checkpoint(&world).unwrap();
        let saved_c_mid = cp_after_id.clone();

        // Tick 2: B3 revokes epoch 1 -> `req:ga_stale` is rejected `NOT_AUTHORISED` (zero unauthorized commit, I-14)!
        let is_graph_b = matches!(displacer, Displacer::GraphBHost | Displacer::GraphBContent);
        ag.asked.clear();
        ag.script.insert(
            2,
            vec![make_agency_intent(
                "op:b2_t2",
                "example:act",
                "individual:jessen",
                2,
            )],
        );
        nar.requests = if is_graph_b {
            vec![graph_request(
                "req:gb_exec",
                "graph:b",
                "example:act",
                "agent:jessen",
            )]
        } else {
            let g_name = if matches!(displacer, Displacer::AgencyScope) {
                "agency:1"
            } else {
                "executor:default"
            };
            vec![graph_request(
                "req:ag_mot",
                g_name,
                "example:act",
                "agent:jessen",
            )]
        };
        let r2 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                2,
                100,
                &mut record,
            )
            .unwrap();
        assert_eq!(
            delivered_status(&r2, "req:ga_stale"),
            "rejected".into(),
            "{label}: graph:a stale epoch-1 intent must be rejected NOT_AUTHORISED (I-14)"
        );
        assert!(
            !world
                .committed
                .iter()
                .any(|i| i.operation_id == "sess:id_prune:request:req:ga_stale"),
            "{label}: zero unauthorized commit from graph:a"
        );

        if is_graph_b {
            // B3 fenced agency B2 `example:act`; B6 registered FRESH epoch 2 for `"graph:b"` and attached `Some(2)` (NOT `None`!).
            assert!(
                !world.admitted.iter().any(|i| i.operation_id == "op:b2_t2"),
                "{label}: agency B2 fenced under graph:b"
            );
            assert!(ag.asked.is_empty(), "{label}: graph:b executes directly");
            assert_eq!(routing(&r2, "req:gb_exec"), "queued".into(), "{label}");
            assert_eq!(
                world
                    .decision_leases
                    .current_scoped("individual:jessen", "example:act")
                    .map(|l| (l.active, l.epoch)),
                Some((true, 2)),
                "{label}: graph:b must register fresh epoch 2 partition (not keep stale epoch 1)"
            );
            let adm_gb = world
                .admitted
                .iter()
                .find(|i| i.operation_id == "sess:id_prune:request:req:gb_exec")
                .expect("admitted gb");
            assert_eq!(
                adm_gb.execution_epoch,
                Some(2),
                "{label}: graph:b intent carries fresh epoch 2, not None"
            );
            assert_eq!(
                adm_gb.actor_ref.as_deref(),
                Some("individual:jessen"),
                "{label}"
            );
        } else {
            // Agency carve-out: world partition revoked (active: false, epoch: 1), agency B2 commits once without lockout,
            // and narrative request routes as RequestMotivation under `agency:1`'s lease with ZERO narrative partition!
            assert_eq!(
                world
                    .decision_leases
                    .current_scoped("individual:jessen", "example:act")
                    .map(|l| (l.active, l.epoch)),
                Some((false, 1)),
                "{label}: partition revoked and not revived"
            );
            assert_eq!(
                world
                    .committed
                    .iter()
                    .filter(|i| i.operation_id == "op:b2_t2")
                    .count(),
                1,
                "{label}: agency B2 commits once without lockout"
            );
            assert_eq!(
                ag.asked,
                vec!["req:ag_mot"],
                "{label}: agency-carve-out request routed as RequestMotivation"
            );
            assert_eq!(routing(&r2, "req:ag_mot"), "queued".into(), "{label}");
            let adm_mot = world
                .admitted
                .iter()
                .find(|i| i.operation_id == "sess:id_prune:request:req:ag_mot")
                .expect("admitted mot");
            assert_eq!(adm_mot.issuer_id, "agency:1", "{label}");
            assert_eq!(adm_mot.execution_epoch, Some(1), "{label}");
        }

        // Tick 3: tick-2 queued intent (`req:gb_exec` or `req:ag_mot`) commits ONCE!
        ag.script.clear();
        nar.requests.clear();
        let r3 = comp
            .step_tick_recorded(
                None,
                &mut world,
                Some(&mut ag),
                Some(&mut nar),
                &obs,
                3,
                100,
                &mut record,
            )
            .unwrap();
        let expected_req = if is_graph_b {
            "req:gb_exec"
        } else {
            "req:ag_mot"
        };
        assert_eq!(
            delivered_status(&r3, expected_req),
            "completed".into(),
            "{label}: tick-2 intent commits once on tick 3"
        );
        assert_eq!(
            world
                .committed
                .iter()
                .filter(|i| i.operation_id == format!("sess:id_prune:request:{expected_req}"))
                .count(),
            1,
            "{label}"
        );

        // GEN-04: restore mid-run checkpoint (saved right after `register_identity`) and run ticks 2..=3 -> bit-for-bit parity!
        let mut world_r = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        nexus::Checkpoint::restore_checkpoint(&mut world_r, &saved_w_mid).unwrap();
        let mut comp_r = Composition::new("sess:id_prune", &slots, &[&world_r]).unwrap();
        comp_r.restore(&saved_c_mid).unwrap();
        assert_eq!(
            comp_r.checkpoint().get("state_hash"),
            saved_c_mid.get("state_hash"),
            "{label}: restored checkpoint matches saved"
        );
        let mut ag_r = ScriptedFencedAgency::default();
        ag_r.decision_auth
            .insert("agent:jessen".into(), ("agency:1".into(), 1));
        ag_r.narrative_answers
            .insert("req:ag_mot".into(), InterventionDecision::Accept);
        ag_r.script.insert(
            2,
            vec![make_agency_intent(
                "op:b2_t2",
                "example:act",
                "individual:jessen",
                2,
            )],
        );
        let mut nar_r = AskingNarrative {
            requests: if is_graph_b {
                vec![graph_request(
                    "req:gb_exec",
                    "graph:b",
                    "example:act",
                    "agent:jessen",
                )]
            } else {
                let g_name = if matches!(displacer, Displacer::AgencyScope) {
                    "agency:1"
                } else {
                    "executor:default"
                };
                vec![graph_request(
                    "req:ag_mot",
                    g_name,
                    "example:act",
                    "agent:jessen",
                )]
            },
            inputs: Vec::new(),
        };
        let r2_r = comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                2,
                100,
            )
            .unwrap();
        assert_eq!(
            r2_r.routed_requests, r2.routed_requests,
            "{label}: restored tick 2 matches"
        );
        ag_r.script.clear();
        nar_r.requests.clear();
        let r3_r = comp_r
            .step_tick(
                &mut world_r,
                Some(&mut ag_r),
                Some(&mut nar_r),
                &obs,
                3,
                100,
            )
            .unwrap();
        assert_eq!(
            r3_r.routed_requests, r3.routed_requests,
            "{label}: restored tick 3 matches"
        );
        assert_eq!(
            nexus::Checkpoint::state_hash(&world_r),
            nexus::Checkpoint::state_hash(&world),
            "{label}: GEN-04 world hash == uninterrupted"
        );
        assert_eq!(
            comp_r.checkpoint().get("state_hash"),
            comp.checkpoint().get("state_hash"),
            "{label}: GEN-04 coordinator hash == uninterrupted"
        );

        // NEXUS §19: `Composition::replay_with` (zero live dispatch) matches bit-for-bit!
        let replayed = Composition::replay_with(
            &record,
            &slots,
            &mut replay_world,
            nexus::record::ReplayParts::default(),
            &BTreeMap::new(),
            &Value::Null,
        )
        .unwrap();
        assert!(
            replayed.is_ok(),
            "{label}: NEXUS §19 replay_with must succeed: {replayed:?}"
        );
        assert_eq!(
            nexus::Checkpoint::state_hash(&replay_world),
            nexus::Checkpoint::state_hash(&world),
            "{label}: NEXUS §19 replay world hash == live"
        );
    }

    // (b) Sibling cases of `register_identity` + checkpoint restore of bare `actor_id` / displaced partitions:
    //     1. Both names hold active partitions before linking: `("agent:jessen", "example:other")` (non-world-entity alias)
    //        AND `("individual:jessen", "example:act")` (displaced by `agent:jessen` -> `"graph:b"`) are BOTH pruned,
    //        while an explicit entity-keyed `("individual:jessen", "example:other")` held by `"graph:c"` survives.
    //     2. Idempotent repeat `register_identity` keeps valid entity-keyed partitions untouched.
    //     3. Conflicting same-family assignment (`DuplicateConflict`) leaves partitions and identities untouched.
    //     4. Restoring a legacy/pre-fix checkpoint whose `execution_partitions` still holds a bare `actor_id` partition
    //        or a displaced entity partition moves both into `partition_revocations` on restore.
    {
        let mut world =
            FencedWorld::new("fenced:1", &["individual:jessen", "agent:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        world.register_actor_lease("agent:jessen", "agency:1");
        let mut comp = Composition::new("sess:id_sib", &slots, &[&world]).unwrap();
        let mut ho = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        ho.leases
            .grant("individual:jessen", "executor:default")
            .unwrap();
        comp.hand_off(
            &mut ho,
            make_handoff(
                "individual:jessen",
                "ho:sib",
                "executor:default",
                "graph:a",
                1,
                2,
            ),
        )
        .unwrap();
        comp.assign_execution_authority("example:other", Some("agent:jessen"), "graph:c")
            .unwrap();
        comp.assign_execution_authority("example:other", Some("individual:jessen"), "graph:c")
            .unwrap();

        let mut ag = ScriptedFencedAgency::default();
        let mut nar = AskingNarrative {
            requests: vec![
                graph_request(
                    "req:s_ent_act",
                    "graph:a",
                    "example:act",
                    "individual:jessen",
                ),
                graph_request("req:s_ag_oth", "graph:c", "example:other", "agent:jessen"),
                graph_request(
                    "req:s_ent_oth",
                    "graph:c",
                    "example:other",
                    "individual:jessen",
                ),
            ],
            inputs: Vec::new(),
        };
        comp.step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        assert!(has_partition(
            &comp.checkpoint(),
            "individual:jessen",
            "example:act"
        ));
        assert!(has_partition(
            &comp.checkpoint(),
            "agent:jessen",
            "example:other"
        ));
        assert!(has_partition(
            &comp.checkpoint(),
            "individual:jessen",
            "example:other"
        ));

        // Add conflicting `example:act` on `agent:jessen` -> `"graph:b"` (displaces `individual:jessen`'s whole-actor `"graph:a"`).
        comp.assign_execution_authority("example:act", Some("agent:jessen"), "graph:b")
            .unwrap();

        // Snapshot a synthetic pre-fix checkpoint BEFORE linking (with identities injected) to test restore pruning too.
        let mut stale_cp = comp.checkpoint();
        if let Value::Map(ref mut top) = stale_cp {
            if let Some(Value::Map(ref mut payload)) = top.get_mut("payload") {
                payload.insert(
                    "identities".into(),
                    Value::map([("individual:jessen", "agent:jessen".into())]),
                );
            }
            let h = nexus::json::hash(top.get("payload").unwrap());
            top.insert("state_hash".into(), h.into());
        }
        let mut comp_from_stale = Composition::new("sess:id_sib", &slots, &[&world]).unwrap();
        comp_from_stale.restore(&stale_cp).unwrap();
        let restored_stale_cp = comp_from_stale.checkpoint();
        assert!(
            !has_partition(&restored_stale_cp, "agent:jessen", "example:other"),
            "restore prunes non-world-entity alias partition"
        );
        assert!(
            has_revocation(&restored_stale_cp, "agent:jessen", "example:other"),
            "restore queues alias partition for revocation"
        );
        assert!(
            !has_partition(&restored_stale_cp, "individual:jessen", "example:act"),
            "restore prunes displaced entity partition"
        );
        assert!(
            has_revocation(&restored_stale_cp, "individual:jessen", "example:act"),
            "restore queues displaced entity partition for revocation"
        );
        assert!(
            has_partition(&restored_stale_cp, "individual:jessen", "example:other"),
            "restore keeps valid entity partition"
        );

        // Live `register_identity("agent:jessen", "individual:jessen")`: matches restored pruning!
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        let cp_live = comp.checkpoint();
        assert!(!has_partition(&cp_live, "agent:jessen", "example:other"));
        assert!(has_revocation(&cp_live, "agent:jessen", "example:other"));
        assert!(!has_partition(&cp_live, "individual:jessen", "example:act"));
        assert!(has_revocation(&cp_live, "individual:jessen", "example:act"));
        assert!(
            has_partition(&cp_live, "individual:jessen", "example:other"),
            "valid non-displaced entity partition stays active"
        );

        // Idempotent second call leaves partitions and revocations identical!
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        assert_eq!(
            comp.checkpoint().get("state_hash"),
            cp_live.get("state_hash"),
            "idempotent register_identity changes nothing"
        );
    }

    // Conflicting same-family assignment (`DuplicateConflict`) rejects `register_identity` atomically with zero partition change.
    {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        let mut comp = Composition::new("sess:id_conf", &slots, &[&world]).unwrap();
        comp.assign_execution_authority("example:act", Some("individual:jessen"), "graph:a")
            .unwrap();
        comp.assign_execution_authority("example:act", Some("agent:jessen"), "graph:b")
            .unwrap();
        let mut ag = ScriptedFencedAgency::default();
        let mut nar = AskingNarrative {
            requests: vec![graph_request(
                "req:c1",
                "graph:a",
                "example:act",
                "individual:jessen",
            )],
            inputs: Vec::new(),
        };
        comp.step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
            .unwrap();
        let before = comp.checkpoint();
        assert_eq!(
            comp.register_identity("agent:jessen", "individual:jessen")
                .unwrap_err()
                .code,
            ErrorCode::DuplicateConflict
        );
        assert_eq!(
            comp.checkpoint().get("state_hash"),
            before.get("state_hash"),
            "failed register_identity changes nothing"
        );
    }
}

#[test]
fn nx03_t3_legacy_holderless_partition_reconciles_fail_closed_across_every_carve_out_and_actor_name(
) {
    // NX-03.T3: "An incompatible or incomplete checkpoint is rejected without a partial session restore. A stale
    // execution lease cannot commit an outcome."
    // NEXUS §18: "On restore, validate the complete manifest, restore all components without executing decisions,
    // reconcile pending operations, restore cursors and barriers, then enable dispatch."
    // NEXUS §9: "Validate an execution epoch at the actual commit boundary, not only at dispatch."
    // I-14, GEN-04, GEN-05, NEXUS §19.
    //
    // A real pre-round-7 (`9170fdf`) coordinator checkpoint omitted `holder` on `execution_partitions`. Because the
    // world's coordinated lease checkpoint records only `<session>:narrative` as the partition provider and restored
    // `ownership` records only the post-change holder, a `holder`-less entry is NOT evidence of who obtained epoch 1.
    // Reconciling by failing closed queues every `holder`-less legacy entry into `partition_revocations` so B3 revokes
    // the unverified epoch 1 before commit across EVERY carve-out and EVERY actor name:
    //   1. Carve-out to host claim (`"host"`, `"host:view"`) via `assign_execution_authority` (by entity, agent id, None)
    //   2. `hand_off` to `"host"` / `"host:view"` (naming agent id and world entity)
    //   3. `release_execution_authority("example:act", ...)` under an active `"host"` / `"host:view"` claim (by entity, agent id, None)
    //   4. Carve-out (`assign_execution_authority` by entity, agent id, None) and `hand_off` (by agent id, entity) to `"graph:b"`
    //   5. Epoch-bumped same graph `"graph:a"` (`hand_off` `"graph:a"` -> `"graph:a"`, naming agent id and entity)
    //   6. Legacy partition keyed by bare `actor_id` (`"agent:jessen"`)
    //   7. Already-revoked world lease checkpoint + B3 transient fault on `core:revoke_decision_provider`
    //   8. GEN-04 checkpoint/restore parity AND NEXUS §19 `Composition::replay_with` parity.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &["example:act", "example:other"];
    let make_handoff =
        |actor: &str, op: &str, from: &str, to: &str, revoked: u64, granted: u64| HandoffRequest {
            actor_id: actor.into(),
            operation_id: op.into(),
            from_executor: from.into(),
            to_executor: to.into(),
            revoked_epoch: revoked,
            granted_epoch: granted,
            checkpoint_version: 1,
            checkpoint: Value::map([]),
            resource_claims: Vec::new(),
        };
    let make_agency_intent = |op_id: &str, action: &str, actor: &str, tick: Tick| Intent {
        operation_id: op_id.into(),
        issuer_id: "agency:1".into(),
        actor_ref: Some(actor.into()),
        action_type: action.into(),
        schema_version: 1,
        effective_tick: Some(tick),
        expected_revisions: BTreeMap::new(),
        execution_epoch: Some(1),
        parameters: Value::map([("by", actor.into())]),
    };
    let delivered_status = |report: &TickReport, request_id: &str| {
        report
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(request_id))
            .and_then(|r| r.get("status").cloned())
            .unwrap_or(Value::Null)
    };
    let rehash_cp = |cp: &mut Value| {
        if let Value::Map(top) = cp {
            let h = nexus::json::hash(top.get("payload").unwrap());
            top.insert("state_hash".into(), h.into());
        }
    };
    let parts_of = |cp: &Value| -> Vec<Value> {
        cp.get("payload")
            .and_then(|p| p.get("execution_partitions"))
            .and_then(Value::as_list)
            .map(<[Value]>::to_vec)
            .unwrap_or_default()
    };
    let has_rev = |cp: &Value, actor: &str, op: &str| {
        cp.get("payload")
            .and_then(|p| p.get("partition_revocations"))
            .and_then(Value::as_list)
            .is_some_and(|l| {
                l.iter().any(|e| {
                    e.get("actor").and_then(Value::as_str) == Some(actor)
                        && e.get("operation").and_then(Value::as_str) == Some(op)
                })
            })
    };

    #[derive(Clone, Copy)]
    enum OutcomeExpect {
        HostClaim,
        GraphDirect(&'static str, &'static str), // (graph_id, request_actor_name)
    }
    #[derive(Clone, Copy)]
    enum CarveKind {
        AssignOp {
            holder: &'static str,
            assign_actor: Option<&'static str>,
        },
        Handoff {
            to: &'static str,
            handoff_actor: &'static str,
        },
        ReleaseUnderClaim {
            claim_holder: &'static str,
            assign_actor: Option<&'static str>,
            release_actor: Option<&'static str>,
        },
        EpochBumpSameGraph {
            handoff_actor: &'static str,
        },
    }

    let matrix: Vec<(&str, &str, CarveKind, OutcomeExpect)> = vec![
        // 1. Carve-out to host claim ("host" and "host:view"), by entity, agent id, and None.
        (
            "carve-host-entity",
            "individual:jessen",
            CarveKind::AssignOp {
                holder: "host",
                assign_actor: Some("individual:jessen"),
            },
            OutcomeExpect::HostClaim,
        ),
        (
            "carve-host-agent",
            "individual:jessen",
            CarveKind::AssignOp {
                holder: "host",
                assign_actor: Some("agent:jessen"),
            },
            OutcomeExpect::HostClaim,
        ),
        (
            "carve-host-any",
            "individual:jessen",
            CarveKind::AssignOp {
                holder: "host",
                assign_actor: None,
            },
            OutcomeExpect::HostClaim,
        ),
        (
            "carve-hostview-entity",
            "individual:jessen",
            CarveKind::AssignOp {
                holder: "host:view",
                assign_actor: Some("individual:jessen"),
            },
            OutcomeExpect::HostClaim,
        ),
        (
            "carve-hostview-agent",
            "individual:jessen",
            CarveKind::AssignOp {
                holder: "host:view",
                assign_actor: Some("agent:jessen"),
            },
            OutcomeExpect::HostClaim,
        ),
        (
            "carve-hostview-any",
            "individual:jessen",
            CarveKind::AssignOp {
                holder: "host:view",
                assign_actor: None,
            },
            OutcomeExpect::HostClaim,
        ),
        // 2. hand_off to "host" and "host:view", naming agent id and world entity.
        (
            "handoff-host-agent",
            "individual:jessen",
            CarveKind::Handoff {
                to: "host",
                handoff_actor: "agent:jessen",
            },
            OutcomeExpect::HostClaim,
        ),
        (
            "handoff-host-entity",
            "individual:jessen",
            CarveKind::Handoff {
                to: "host",
                handoff_actor: "individual:jessen",
            },
            OutcomeExpect::HostClaim,
        ),
        (
            "handoff-hostview-agent",
            "individual:jessen",
            CarveKind::Handoff {
                to: "host:view",
                handoff_actor: "agent:jessen",
            },
            OutcomeExpect::HostClaim,
        ),
        (
            "handoff-hostview-entity",
            "individual:jessen",
            CarveKind::Handoff {
                to: "host:view",
                handoff_actor: "individual:jessen",
            },
            OutcomeExpect::HostClaim,
        ),
        // 3. release_execution_authority under an active "host" / "host:view" claim, by entity, agent id, and None.
        (
            "release-under-host-entity",
            "individual:jessen",
            CarveKind::ReleaseUnderClaim {
                claim_holder: "host",
                assign_actor: Some("individual:jessen"),
                release_actor: Some("individual:jessen"),
            },
            OutcomeExpect::HostClaim,
        ),
        (
            "release-under-host-agent",
            "individual:jessen",
            CarveKind::ReleaseUnderClaim {
                claim_holder: "host",
                assign_actor: Some("agent:jessen"),
                release_actor: Some("agent:jessen"),
            },
            OutcomeExpect::HostClaim,
        ),
        (
            "release-under-host-any",
            "individual:jessen",
            CarveKind::ReleaseUnderClaim {
                claim_holder: "host",
                assign_actor: None,
                release_actor: None,
            },
            OutcomeExpect::HostClaim,
        ),
        (
            "release-under-hostview-entity",
            "individual:jessen",
            CarveKind::ReleaseUnderClaim {
                claim_holder: "host:view",
                assign_actor: Some("individual:jessen"),
                release_actor: Some("agent:jessen"),
            },
            OutcomeExpect::HostClaim,
        ),
        (
            "release-under-hostview-agent",
            "individual:jessen",
            CarveKind::ReleaseUnderClaim {
                claim_holder: "host:view",
                assign_actor: Some("agent:jessen"),
                release_actor: Some("individual:jessen"),
            },
            OutcomeExpect::HostClaim,
        ),
        (
            "release-under-hostview-any",
            "individual:jessen",
            CarveKind::ReleaseUnderClaim {
                claim_holder: "host:view",
                assign_actor: None,
                release_actor: None,
            },
            OutcomeExpect::HostClaim,
        ),
        // 4. Carve-out & hand_off to another graph "graph:b", by entity, agent id, and None.
        (
            "carve-graphb-entity",
            "individual:jessen",
            CarveKind::AssignOp {
                holder: "graph:b",
                assign_actor: Some("individual:jessen"),
            },
            OutcomeExpect::GraphDirect("graph:b", "individual:jessen"),
        ),
        (
            "carve-graphb-agent",
            "individual:jessen",
            CarveKind::AssignOp {
                holder: "graph:b",
                assign_actor: Some("agent:jessen"),
            },
            OutcomeExpect::GraphDirect("graph:b", "agent:jessen"),
        ),
        (
            "carve-graphb-any",
            "individual:jessen",
            CarveKind::AssignOp {
                holder: "graph:b",
                assign_actor: None,
            },
            OutcomeExpect::GraphDirect("graph:b", "agent:jessen"),
        ),
        (
            "handoff-graphb-agent",
            "individual:jessen",
            CarveKind::Handoff {
                to: "graph:b",
                handoff_actor: "agent:jessen",
            },
            OutcomeExpect::GraphDirect("graph:b", "agent:jessen"),
        ),
        (
            "handoff-graphb-entity",
            "individual:jessen",
            CarveKind::Handoff {
                to: "graph:b",
                handoff_actor: "individual:jessen",
            },
            OutcomeExpect::GraphDirect("graph:b", "individual:jessen"),
        ),
        // 5. Epoch-bumped same graph "graph:a", naming agent id and world entity.
        (
            "bump-grapha-agent",
            "individual:jessen",
            CarveKind::EpochBumpSameGraph {
                handoff_actor: "agent:jessen",
            },
            OutcomeExpect::GraphDirect("graph:a", "agent:jessen"),
        ),
        (
            "bump-grapha-entity",
            "individual:jessen",
            CarveKind::EpochBumpSameGraph {
                handoff_actor: "individual:jessen",
            },
            OutcomeExpect::GraphDirect("graph:a", "individual:jessen"),
        ),
        // 6. Legacy partition keyed by bare actor_id ("agent:jessen").
        (
            "legacy-alias-key-host",
            "agent:jessen",
            CarveKind::AssignOp {
                holder: "host:view",
                assign_actor: Some("agent:jessen"),
            },
            OutcomeExpect::HostClaim,
        ),
        (
            "legacy-alias-key-graphb",
            "agent:jessen",
            CarveKind::AssignOp {
                holder: "graph:b",
                assign_actor: Some("individual:jessen"),
            },
            OutcomeExpect::GraphDirect("graph:b", "agent:jessen"),
        ),
    ];

    for (label, part_actor, kind, expect) in matrix {
        let mut world =
            FencedWorld::new("fenced:1", &["individual:jessen", "agent:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        if part_actor == "agent:jessen" {
            world.register_actor_lease("agent:jessen", "agency:1");
        }
        let mut comp = Composition::new("sess:leg9170", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        let mut ho = HandoffAgency {
            leases: LeaseManager::new(),
            checkpoints: Vec::new(),
            supports: 1,
        };
        ho.leases.grant("agent:jessen", "executor:default").unwrap();
        ho.leases
            .grant("individual:jessen", "executor:default")
            .unwrap();

        match kind {
            CarveKind::AssignOp {
                holder,
                assign_actor,
            } => {
                comp.hand_off(
                    &mut ho,
                    make_handoff(
                        "agent:jessen",
                        "ho:to_ga",
                        "executor:default",
                        "graph:a",
                        1,
                        2,
                    ),
                )
                .unwrap();
                comp.assign_execution_authority("example:act", assign_actor, holder)
                    .unwrap();
            }
            CarveKind::Handoff { to, handoff_actor } => {
                comp.hand_off(
                    &mut ho,
                    make_handoff(
                        handoff_actor,
                        "ho:to_ga",
                        "executor:default",
                        "graph:a",
                        1,
                        2,
                    ),
                )
                .unwrap();
                comp.hand_off(
                    &mut ho,
                    make_handoff(handoff_actor, "ho:to_new", "graph:a", to, 2, 3),
                )
                .unwrap();
            }
            CarveKind::ReleaseUnderClaim {
                claim_holder,
                assign_actor,
                release_actor,
            } => {
                comp.hand_off(
                    &mut ho,
                    make_handoff(
                        "agent:jessen",
                        "ho:claim",
                        "executor:default",
                        claim_holder,
                        1,
                        2,
                    ),
                )
                .unwrap();
                comp.assign_execution_authority("example:act", assign_actor, "graph:a")
                    .unwrap();
                comp.release_execution_authority("example:act", release_actor)
                    .unwrap();
            }
            CarveKind::EpochBumpSameGraph { handoff_actor } => {
                comp.hand_off(
                    &mut ho,
                    make_handoff(
                        handoff_actor,
                        "ho:to_ga",
                        "executor:default",
                        "graph:a",
                        1,
                        2,
                    ),
                )
                .unwrap();
                comp.hand_off(
                    &mut ho,
                    make_handoff(handoff_actor, "ho:bump_ga", "graph:a", "graph:a", 2, 3),
                )
                .unwrap();
            }
        }

        // Synthesize the real `9170fdf` checkpoint: `execution_partitions` carries `{actor, operation, epoch: 1}`
        // omitting `holder`, and `partition_revocations` is empty.
        let mut legacy_cp = comp.checkpoint();
        if let Value::Map(ref mut top) = legacy_cp {
            if let Some(Value::Map(ref mut payload)) = top.get_mut("payload") {
                payload.insert(
                    "execution_partitions".into(),
                    Value::List(vec![Value::map([
                        ("actor", part_actor.into()),
                        ("operation", "example:act".into()),
                        ("epoch", 1.into()),
                    ])]),
                );
                payload.insert("partition_revocations".into(), Value::List(Vec::new()));
            }
        }
        rehash_cp(&mut legacy_cp);

        // World holds the matching `<session>:narrative` epoch-1 partition AND `"graph:a"`'s stale epoch-1 intent queued!
        world
            .decision_leases
            .grant_scoped(part_actor, "example:act", "sess:leg9170:narrative")
            .unwrap();
        let stale_ga = Intent {
            operation_id: "req:ga_stale".into(),
            issuer_id: "sess:leg9170:narrative".into(),
            actor_ref: Some(part_actor.into()),
            action_type: "example:act".into(),
            schema_version: 1,
            effective_tick: Some(1),
            expected_revisions: BTreeMap::new(),
            execution_epoch: Some(1),
            parameters: Value::map([("by", "graph:a".into())]),
        };
        assert_eq!(
            world.submit(&stale_ga).unwrap().status,
            Status::Queued,
            "{label}: stale epoch-1 intent queued before restore"
        );

        let mut comp_r = Composition::new("sess:leg9170", &slots, &[&world]).unwrap();
        comp_r.restore(&legacy_cp).unwrap();
        let restored_cp = comp_r.checkpoint();

        // Fail-closed reconciliation (NEXUS §18, I-14, NX-03.T3): NO fabricated grant in `execution_partitions`,
        // and `(part_actor, "example:act")` MUST be queued in `partition_revocations`!
        assert!(
            parts_of(&restored_cp).is_empty(),
            "{label}: restore MUST NOT fabricate a holder grant from post-change ownership for a holder-less legacy partition: {:?}",
            parts_of(&restored_cp)
        );
        assert!(
            has_rev(&restored_cp, part_actor, "example:act"),
            "{label}: restore MUST queue holder-less legacy partition into partition_revocations"
        );
        // Round-trip `checkpoint()` -> `restore()` matches bit-for-bit (GEN-04).
        let mut comp_r2 = Composition::new("sess:leg9170", &slots, &[&world]).unwrap();
        comp_r2.restore(&restored_cp).unwrap();
        assert_eq!(
            comp_r2.checkpoint().get("state_hash"),
            restored_cp.get("state_hash"),
            "{label}: round-trip checkpoint/restore matches"
        );

        // Record & replay parity on representative host-claim and graph:b cases.
        let check_replay = matches!(
            label,
            "carve-hostview-entity"
                | "release-under-host-agent"
                | "carve-graphb-entity"
                | "bump-grapha-agent"
        );
        let replay_world = if check_replay {
            Some(world.clone())
        } else {
            None
        };
        let mut record = if check_replay {
            Some(
                comp_r
                    .begin_run(&world, BTreeMap::new(), Value::Null)
                    .unwrap(),
            )
        } else {
            None
        };

        match expect {
            OutcomeExpect::HostClaim => {
                // Host claim submits its own authorized action under `agency:1`'s whole-actor decision lease (as
                // `blackaxiom-host` does in `fence_actor_command`/`submit_held_intent`); agency's B2 is still fenced!
                let host_act =
                    make_agency_intent("op:host_claim_ok", "example:act", "individual:jessen", 1);
                let mut ag = ScriptedFencedAgency::default();
                ag.script.insert(
                    1,
                    vec![make_agency_intent(
                        "op:ag_b2_refused",
                        "example:act",
                        "individual:jessen",
                        1,
                    )],
                );
                // Step tick 1: B3 revokes stale epoch 1 -> `req:ga_stale` rejected NOT_AUTHORISED (zero commit),
                // agency B2 `op:ag_b2_refused` refused NOT_AUTHORISED at B3.
                let r1 = if let Some(ref mut rec) = record {
                    comp_r
                        .step_tick_recorded(
                            None,
                            &mut world,
                            Some(&mut ag),
                            None,
                            &obs,
                            1,
                            100,
                            rec,
                        )
                        .unwrap()
                } else {
                    comp_r
                        .step_tick(&mut world, Some(&mut ag), None, &obs, 1, 100)
                        .unwrap()
                };
                assert_eq!(
                    world
                        .decision_leases
                        .current_scoped(part_actor, "example:act")
                        .map(|l| (l.active, l.epoch)),
                    Some((false, 1)),
                    "{label}: B3 revokes unverified legacy epoch 1"
                );
                assert_eq!(
                    world.receipts.get("req:ga_stale").map(|r| (r.status, r.code)),
                    Some((Status::Rejected, Some(ErrorCode::NotAuthorised))),
                    "{label}: stale epoch-1 intent rejected NOT_AUTHORISED at commit boundary (I-14)"
                );
                assert!(
                    !world
                        .committed
                        .iter()
                        .any(|i| i.operation_id == "req:ga_stale"),
                    "{label}: zero unauthorized commit for stale epoch-1 intent"
                );
                assert_eq!(
                    r1.submitted_receipts
                        .iter()
                        .find(|r| r.operation_id == "op:ag_b2_refused")
                        .map(|r| (r.status, r.code)),
                    Some((Status::Rejected, Some(ErrorCode::NotAuthorised))),
                    "{label}: agency B2 still fenced under host claim"
                );

                // Now host claim submits its action at tick 2 under `agency:1`'s whole-actor decision lease: commits
                // ONCE without permanent partition lockout!
                let host_act_t2 = Intent {
                    effective_tick: Some(2),
                    ..host_act
                };
                let host_rc = if let Some(ref mut rec) = record {
                    comp_r
                        .submit_recorded(
                            "fenced:1",
                            family::ENTITIES,
                            None,
                            &mut world,
                            &host_act_t2,
                            rec,
                        )
                        .unwrap()
                } else {
                    world.submit(&host_act_t2).unwrap()
                };
                assert_eq!(
                    host_rc.status,
                    Status::Queued,
                    "{label}: host claim action admitted without partition lockout: {host_rc:?}"
                );
                ag.script.clear();
                // Mid-run GEN-04 checkpoint/restore before tick 2.
                let mid_cp = comp_r.checkpoint();
                let mut mid_world = world.clone();
                let mut mid_comp = Composition::new("sess:leg9170", &slots, &[&mid_world]).unwrap();
                mid_comp.restore(&mid_cp).unwrap();

                if let Some(ref mut rec) = record {
                    comp_r
                        .step_tick_recorded(
                            None,
                            &mut world,
                            Some(&mut ag),
                            None,
                            &obs,
                            2,
                            100,
                            rec,
                        )
                        .unwrap();
                } else {
                    comp_r
                        .step_tick(&mut world, Some(&mut ag), None, &obs, 2, 100)
                        .unwrap();
                }
                mid_comp
                    .step_tick(&mut mid_world, Some(&mut ag), None, &obs, 2, 100)
                    .unwrap();
                assert_eq!(
                    world
                        .committed
                        .iter()
                        .filter(|i| i.operation_id == "op:host_claim_ok")
                        .count(),
                    1,
                    "{label}: host claim action commits once under agency whole-actor lease"
                );
                assert_eq!(
                    nexus::Checkpoint::state_hash(&mid_world),
                    nexus::Checkpoint::state_hash(&world),
                    "{label}: GEN-04 restore matches uninterrupted"
                );
                assert_eq!(
                    mid_comp.checkpoint().get("state_hash"),
                    comp_r.checkpoint().get("state_hash"),
                    "{label}: GEN-04 coordinator hash matches"
                );
            }
            OutcomeExpect::GraphDirect(target_graph, req_actor) => {
                let mut ag = ScriptedFencedAgency::default();
                let mut nar = AskingNarrative {
                    requests: vec![graph_request(
                        "req:new_direct",
                        target_graph,
                        "example:act",
                        req_actor,
                    )],
                    inputs: Vec::new(),
                };
                let r1 = if let Some(ref mut rec) = record {
                    comp_r
                        .step_tick_recorded(
                            None,
                            &mut world,
                            Some(&mut ag),
                            Some(&mut nar),
                            &obs,
                            1,
                            100,
                            rec,
                        )
                        .unwrap()
                } else {
                    comp_r
                        .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
                        .unwrap()
                };
                // Stale epoch-1 intent rejected NOT_AUTHORISED (zero commit).
                assert_eq!(
                    world.receipts.get("req:ga_stale").map(|r| (r.status, r.code)),
                    Some((Status::Rejected, Some(ErrorCode::NotAuthorised))),
                    "{label}: stale epoch-1 intent rejected NOT_AUTHORISED at B3 commit boundary (I-14)"
                );
                assert!(
                    !world
                        .committed
                        .iter()
                        .any(|i| i.operation_id == "req:ga_stale"),
                    "{label}: zero unauthorized commit"
                );
                // B6 registers a FRESH epoch 2 (or epoch 1 on `individual:jessen` when legacy partition was on `agent:jessen`)
                // tracked under `target_graph` — NEVER reusing stale epoch 1 on `part_actor`!
                let expected_new_epoch = if part_actor == "individual:jessen" {
                    2
                } else {
                    1
                };
                assert_eq!(
                    routing(&r1, "req:new_direct"),
                    "queued".into(),
                    "{label}: new graph request queued"
                );
                let admitted_new = world
                    .admitted
                    .iter()
                    .find(|i| i.operation_id == "sess:leg9170:request:req:new_direct")
                    .expect("admitted new graph intent");
                assert_eq!(
                    admitted_new.execution_epoch,
                    Some(expected_new_epoch),
                    "{label}: {target_graph} must obtain fresh epoch {expected_new_epoch}, never stale epoch 1"
                );
                let cp_t1 = comp_r.checkpoint();
                let t1_parts = parts_of(&cp_t1);
                assert_eq!(
                    t1_parts,
                    vec![Value::map([
                        ("actor", "individual:jessen".into()),
                        ("operation", "example:act".into()),
                        ("holder", target_graph.into()),
                        ("epoch", (expected_new_epoch as i64).into()),
                    ])],
                    "{label}: checkpoint now records verified holder {target_graph} at fresh epoch {expected_new_epoch}"
                );
                if part_actor == "agent:jessen" {
                    assert_eq!(
                        world
                            .decision_leases
                            .current_scoped("agent:jessen", "example:act")
                            .map(|l| (l.active, l.epoch)),
                        Some((false, 1)),
                        "{label}: legacy alias partition on agent:jessen revoked"
                    );
                }

                // Mid-run GEN-04 checkpoint/restore after tick 1 before tick 2 commit.
                let mut mid_world = world.clone();
                let mut mid_comp = Composition::new("sess:leg9170", &slots, &[&mid_world]).unwrap();
                mid_comp.restore(&cp_t1).unwrap();

                nar.requests.clear();
                let mut mid_nar = AskingNarrative {
                    requests: Vec::new(),
                    inputs: Vec::new(),
                };
                let r2 = if let Some(ref mut rec) = record {
                    comp_r
                        .step_tick_recorded(
                            None,
                            &mut world,
                            Some(&mut ag),
                            Some(&mut nar),
                            &obs,
                            2,
                            100,
                            rec,
                        )
                        .unwrap()
                } else {
                    comp_r
                        .step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 2, 100)
                        .unwrap()
                };
                let r2_mid = mid_comp
                    .step_tick(
                        &mut mid_world,
                        Some(&mut ag),
                        Some(&mut mid_nar),
                        &obs,
                        2,
                        100,
                    )
                    .unwrap();
                assert_eq!(
                    delivered_status(&r2, "req:new_direct"),
                    "completed".into(),
                    "{label}: fresh epoch intent commits once"
                );
                assert_eq!(
                    delivered_status(&r2_mid, "req:new_direct"),
                    "completed".into(),
                    "{label}: restored tick 2 commits once"
                );
                assert_eq!(
                    world
                        .committed
                        .iter()
                        .filter(|i| i.operation_id == "sess:leg9170:request:req:new_direct")
                        .count(),
                    1,
                    "{label}"
                );
                assert_eq!(
                    nexus::Checkpoint::state_hash(&mid_world),
                    nexus::Checkpoint::state_hash(&world),
                    "{label}: GEN-04 world hash matches"
                );
                assert_eq!(
                    mid_comp.checkpoint().get("state_hash"),
                    comp_r.checkpoint().get("state_hash"),
                    "{label}: GEN-04 coordinator hash matches"
                );
            }
        }

        if let (Some(rec), Some(mut rw)) = (record, replay_world) {
            let replayed = Composition::replay_with(
                &rec,
                &slots,
                &mut rw,
                nexus::record::ReplayParts::default(),
                &BTreeMap::new(),
                &Value::Null,
            )
            .unwrap();
            assert!(
                replayed.is_ok(),
                "{label}: NEXUS §19 replay_with must succeed without divergence: {replayed:?}"
            );
            assert_eq!(
                nexus::Checkpoint::state_hash(&rw),
                nexus::Checkpoint::state_hash(&world),
                "{label}: replayed world hash matches live"
            );
        }
    }

    // 7a. Already-revoked world lease checkpoint + holder-less legacy coordinator checkpoint: B3 handles
    //     `UnknownReference`/`InvalidTransition` cleanly without reviving any partition, stale intent still rejected.
    {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        world
            .decision_leases
            .grant_scoped(
                "individual:jessen",
                "example:act",
                "sess:already_rev:narrative",
            )
            .unwrap();
        let stale = Intent {
            operation_id: "req:stale_already_rev".into(),
            issuer_id: "sess:already_rev:narrative".into(),
            actor_ref: Some("individual:jessen".into()),
            action_type: "example:act".into(),
            schema_version: 1,
            effective_tick: Some(1),
            expected_revisions: BTreeMap::new(),
            execution_epoch: Some(1),
            parameters: Value::map([]),
        };
        assert_eq!(world.submit(&stale).unwrap().status, Status::Queued);
        // World's own coordinated lease checkpoint already revoked epoch 1 before restore.
        world
            .decision_leases
            .revoke_scoped("individual:jessen", "example:act")
            .unwrap();

        let mut comp = Composition::new("sess:already_rev", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.assign_execution_authority("example:act", Some("individual:jessen"), "host:view")
            .unwrap();
        let mut cp = comp.checkpoint();
        if let Value::Map(ref mut top) = cp {
            if let Some(Value::Map(ref mut payload)) = top.get_mut("payload") {
                payload.insert(
                    "execution_partitions".into(),
                    Value::List(vec![Value::map([
                        ("actor", "individual:jessen".into()),
                        ("operation", "example:act".into()),
                        ("epoch", 1.into()),
                    ])]),
                );
                payload.insert("partition_revocations".into(), Value::List(Vec::new()));
            }
        }
        rehash_cp(&mut cp);

        let mut comp_r = Composition::new("sess:already_rev", &slots, &[&world]).unwrap();
        comp_r.restore(&cp).unwrap();
        assert!(parts_of(&comp_r.checkpoint()).is_empty());
        assert!(has_rev(
            &comp_r.checkpoint(),
            "individual:jessen",
            "example:act"
        ));
        let mut ag = ScriptedFencedAgency::default();
        comp_r
            .step_tick(&mut world, Some(&mut ag), None, &obs, 1, 100)
            .unwrap();
        assert!(
            !has_rev(&comp_r.checkpoint(), "individual:jessen", "example:act"),
            "already-revoked world lease clears pending revocation cleanly"
        );
        assert_eq!(
            world
                .receipts
                .get("req:stale_already_rev")
                .map(|r| (r.status, r.code)),
            Some((Status::Rejected, Some(ErrorCode::NotAuthorised)))
        );
        assert!(world.committed.is_empty());
    }

    // 7b. B3 transient fault (`ProviderUnavailable`) on `core:revoke_decision_provider` after restoring a holder-less
    //     legacy checkpoint: tick aborts before commit (zero stale commit), pending revocation stays durable in
    //     `checkpoint()`, and retry after recovery revokes epoch 1 and rejects the stale intent (I-14, NX-03.T4).
    {
        let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        world.register_actor_lease("individual:jessen", "agency:1");
        world
            .decision_leases
            .grant_scoped(
                "individual:jessen",
                "example:act",
                "sess:fault_leg:narrative",
            )
            .unwrap();
        let stale = Intent {
            operation_id: "req:stale_fault".into(),
            issuer_id: "sess:fault_leg:narrative".into(),
            actor_ref: Some("individual:jessen".into()),
            action_type: "example:act".into(),
            schema_version: 1,
            effective_tick: Some(1),
            expected_revisions: BTreeMap::new(),
            execution_epoch: Some(1),
            parameters: Value::map([]),
        };
        assert_eq!(world.submit(&stale).unwrap().status, Status::Queued);

        let mut comp = Composition::new("sess:fault_leg", &slots, &[&world]).unwrap();
        comp.register_decision_controller("agent:jessen", "agency:1")
            .unwrap();
        comp.register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        comp.assign_execution_authority("example:act", Some("individual:jessen"), "host:view")
            .unwrap();
        let mut cp = comp.checkpoint();
        if let Value::Map(ref mut top) = cp {
            if let Some(Value::Map(ref mut payload)) = top.get_mut("payload") {
                payload.insert(
                    "execution_partitions".into(),
                    Value::List(vec![Value::map([
                        ("actor", "individual:jessen".into()),
                        ("operation", "example:act".into()),
                        ("epoch", 1.into()),
                    ])]),
                );
                payload.insert("partition_revocations".into(), Value::List(Vec::new()));
            }
        }
        rehash_cp(&mut cp);

        let mut comp_r = Composition::new("sess:fault_leg", &slots, &[&world]).unwrap();
        comp_r.restore(&cp).unwrap();
        world.fail_revoke = Some(("individual:jessen".into(), ErrorCode::ProviderUnavailable));
        let mut ag = ScriptedFencedAgency::default();
        assert_eq!(
            comp_r
                .step_tick(&mut world, Some(&mut ag), None, &obs, 1, 100)
                .unwrap_err()
                .code,
            ErrorCode::ProviderUnavailable
        );
        assert!(
            world.committed.is_empty(),
            "B3 revoke fault aborts before commit: stale intent did not commit"
        );
        assert!(
            has_rev(&comp_r.checkpoint(), "individual:jessen", "example:act"),
            "pending revocation preserved across fault"
        );
        world.fail_revoke = None;
        comp_r
            .step_tick(&mut world, Some(&mut ag), None, &obs, 1, 100)
            .unwrap();
        assert_eq!(
            world
                .receipts
                .get("req:stale_fault")
                .map(|r| (r.status, r.code)),
            Some((Status::Rejected, Some(ErrorCode::NotAuthorised)))
        );
        assert!(
            world.committed.is_empty(),
            "stale epoch-1 intent rejected on retry"
        );
    }
}

#[test]
fn nx01_t2_unified_execution_authority_rule_and_host_queries_agree_across_every_site() {
    // NX-01.T2: "An unauthorized or rejected intent does not mutate the world. The caller receives a defined outcome."
    // NEXUS §7: "Register ownership of each mutable field family and operation type ... Separate write authority,
    // read authority, decision authority, and execution authority."
    // NEXUS §13, §14, AUTH-001, AUTH-005, AUTH-006, ED-A020, I-14, GEN-04.
    //
    // Proves that EVERY site answering "who may carry out an operation for an actor" — public
    // `Composition::execution_assignment`, public `Composition::authorise_execution`, live B3 (`unauthorised`),
    // live B6 (`effective_execution_holder` / `executes_directly`), `handle_narrative_request` (`Some` and `None`),
    // `prune_released_partitions`, and `hand_off` epoch-bump revocation — routes through the one shared rule and
    // agrees across every actor name (`agent:jessen`, `individual:jessen`, `None`), before and after `register_identity`,
    // and across `checkpoint()` / `restore()`.
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &[
        "example:work",
        "example:respond",
        "example:set_belief",
        "example:set_goal",
        "example:other",
    ];
    let vocab = || {
        let mut v = nexus::Vocabulary::new();
        for (id, fam) in [
            ("example:set_belief", family::BELIEFS),
            ("example:set_goal", family::GOALS),
        ] {
            v.define(
                nexus::Symbol::new(
                    nexus::SymbolKind::Action,
                    id,
                    "test:pkg",
                    "1.0.0",
                    Value::map([("authority", fam.into())]),
                )
                .unwrap(),
            )
            .unwrap();
        }
        for id in ["example:work", "example:respond", "example:other"] {
            v.define(
                nexus::Symbol::new(
                    nexus::SymbolKind::Action,
                    id,
                    "test:pkg",
                    "1.0.0",
                    Value::map([("authority", family::FACTS.into())]),
                )
                .unwrap(),
            )
            .unwrap();
        }
        v
    };
    let make_handoff =
        |actor: &str, op: &str, from: &str, to: &str, revoked: u64, granted: u64| HandoffRequest {
            actor_id: actor.into(),
            operation_id: op.into(),
            from_executor: from.into(),
            to_executor: to.into(),
            revoked_epoch: revoked,
            granted_epoch: granted,
            checkpoint_version: 1,
            checkpoint: Value::map([]),
            resource_claims: Vec::new(),
        };
    let make_direct_req =
        |id: &str, graph: &str, actor: Option<&str>, action: &str| NarrativeRequest {
            request_id: id.into(),
            class: InterventionClass::DirectExecution,
            graph_id: graph.into(),
            occurrence_id: "occ:1".into(),
            role_id: Some("role:target".into()),
            actor_id: actor.map(str::to_string),
            action_type: action.into(),
            parameters: Value::map([]),
            expiry_tick: Some(20),
            correlation_id: format!("corr:{id}"),
        };

    let mut world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
    world.register_actor_lease("individual:jessen", "agency:1");
    let mut comp = Composition::new("sess:unified", &slots, &[&world]).unwrap();
    comp.register_decision_controller("agent:jessen", "agency:1")
        .unwrap();
    comp.register_agency_executor("executor:default");
    comp.declare_operations(&vocab()).unwrap();
    comp.register_identity("agent:jessen", "individual:jessen")
        .unwrap();

    // 1. Unclaimed actor, no operation assignment: agency executors are authorised, external executors refused.
    for actor in ["agent:jessen", "individual:jessen"] {
        assert_eq!(comp.execution_assignment(Some(actor), "example:work"), None);
        assert_eq!(
            comp.execution_assignment(Some(actor), "example:respond"),
            None
        );
        assert!(comp
            .authorise_execution("agency:1", Some(actor), "example:work")
            .is_ok());
        assert!(comp
            .authorise_execution("executor:default", Some(actor), "example:work")
            .is_ok());
        assert_eq!(
            comp.authorise_execution("host", Some(actor), "example:work")
                .unwrap_err()
                .code,
            ErrorCode::NotAuthorised
        );
        assert_eq!(
            comp.authorise_execution("graph:a", Some(actor), "example:work")
                .unwrap_err()
                .code,
            ErrorCode::NotAuthorised
        );
        assert_eq!(
            comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(
                &make_direct_req("r0", "graph:a", Some(actor), "example:work"),
                None
            ),
            InterventionDecision::Refuse {
                reason: "NO_EXECUTION_AUTHORITY".into()
            }
        );
    }

    // Edge inputs: state families in family::ALL and empty names.
    assert_eq!(
        comp.execution_assignment(Some("agent:jessen"), family::DECISIONS),
        None
    );
    assert_eq!(comp.execution_assignment(Some("agent:jessen"), ""), None);
    assert_eq!(comp.execution_assignment(Some(""), "example:work"), None);
    assert_eq!(
        comp.authorise_execution("", Some("agent:jessen"), "example:work")
            .unwrap_err()
            .code,
        ErrorCode::NotAuthorised
    );
    assert_eq!(
        comp.authorise_execution("host", Some("agent:jessen"), "")
            .unwrap_err()
            .code,
        ErrorCode::NotAuthorised
    );
    assert_eq!(
        comp.authorise_execution("host", Some(""), "example:work")
            .unwrap_err()
            .code,
        ErrorCode::NotAuthorised
    );

    // 2. Host claims actor (`family::DECISIONS` -> `"host"`), while `"example:rework_assigned"` owns `example:work`
    //    for `individual:jessen` (the exact host-lane scenario of FINDING NX-01.T2 | host).
    let mut ho = HandoffAgency {
        leases: LeaseManager::new(),
        checkpoints: Vec::new(),
        supports: 1,
    };
    ho.leases.grant("agent:jessen", "executor:default").unwrap();
    comp.hand_off(
        &mut ho,
        make_handoff(
            "agent:jessen",
            "ho:claim_host",
            "executor:default",
            "host",
            1,
            2,
        ),
    )
    .unwrap();

    for (tag, assign_actor) in [
        ("entity", Some("individual:jessen")),
        ("agent", Some("agent:jessen")),
        ("any", None),
    ] {
        comp.assign_execution_authority("example:work", assign_actor, "example:rework_assigned")
            .unwrap();
        for actor in ["agent:jessen", "individual:jessen"] {
            // Explicit operation assignment stands across both actor names!
            assert_eq!(
                comp.execution_assignment(Some(actor), "example:work"),
                Some("example:rework_assigned"),
                "{tag}/{actor}"
            );
            assert_eq!(
                comp.execution_assignment(Some(actor), "example:respond"),
                None,
                "{tag}/{actor}"
            );
            // Host claim is REFUSED for `example:work` (explicitly assigned to `example:rework_assigned`),
            // while still AUTHORISED for unassigned `example:respond`, and REFUSED for declared decision-state writes!
            let e_host = comp
                .authorise_execution("host", Some(actor), "example:work")
                .unwrap_err();
            assert_eq!(e_host.code, ErrorCode::NotAuthorised, "{tag}/{actor}");
            assert_eq!(
                e_host.details.get("holder").and_then(Value::as_str),
                Some("example:rework_assigned"),
                "{tag}/{actor}"
            );
            assert_eq!(
                comp.authorise_execution("host:view", Some(actor), "example:work")
                    .unwrap_err()
                    .code,
                ErrorCode::NotAuthorised,
                "{tag}/{actor}"
            );
            assert_eq!(
                comp.authorise_execution("agency:1", Some(actor), "example:work")
                    .unwrap_err()
                    .code,
                ErrorCode::NotAuthorised,
                "{tag}/{actor}"
            );
            assert!(
                comp.authorise_execution("example:rework_assigned", Some(actor), "example:work")
                    .is_ok(),
                "{tag}/{actor}"
            );
            assert!(
                comp.authorise_execution("host", Some(actor), "example:respond")
                    .is_ok(),
                "{tag}/{actor}"
            );
            assert_eq!(
                comp.authorise_execution("host:view", Some(actor), "example:respond")
                    .unwrap_err()
                    .code,
                ErrorCode::NotAuthorised,
                "{tag}/{actor}"
            );
            assert_eq!(
                comp.authorise_execution("agency:1", Some(actor), "example:respond")
                    .unwrap_err()
                    .code,
                ErrorCode::NotAuthorised,
                "{tag}/{actor}"
            );
            // Decision-state writes (`example:set_belief`, `example:set_goal`) stay under Authority::Decision (agency),
            // never captured by `"host"`'s whole-actor `family::DECISIONS` claim!
            for ds in ["example:set_belief", "example:set_goal"] {
                assert_eq!(
                    comp.execution_assignment(Some(actor), ds),
                    None,
                    "{tag}/{actor}/{ds}"
                );
                assert_eq!(
                    comp.authorise_execution("host", Some(actor), ds)
                        .unwrap_err()
                        .code,
                    ErrorCode::NotAuthorised,
                    "{tag}/{actor}/{ds}"
                );
                assert!(
                    comp.authorise_execution("agency:1", Some(actor), ds)
                        .is_ok(),
                    "{tag}/{actor}/{ds}"
                );
                assert!(
                    comp.authorise_execution("executor:default", Some(actor), ds)
                        .is_ok(),
                    "{tag}/{actor}/{ds}"
                );
                assert_eq!(
                    comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(
                        &make_direct_req("r_ds", "host", Some(actor), ds),
                        None
                    ),
                    InterventionDecision::Refuse {
                        reason: "NO_EXECUTION_AUTHORITY".into()
                    },
                    "{tag}/{actor}/{ds}"
                );
            }
            // `handle_narrative_request` agrees with `authorise_execution` for external holders.
            assert_eq!(
                comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(
                    &make_direct_req(
                        "r_rw",
                        "example:rework_assigned",
                        Some(actor),
                        "example:work"
                    ),
                    None
                ),
                InterventionDecision::Accept,
                "{tag}/{actor}"
            );
            assert_eq!(
                comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(
                    &make_direct_req("r_hw", "host", Some(actor), "example:work"),
                    None
                ),
                InterventionDecision::Refuse {
                    reason: "NO_EXECUTION_AUTHORITY".into()
                },
                "{tag}/{actor}"
            );
        }
        // Unpartitioned (`actor: None`) query matches `assign_actor == None`.
        if assign_actor.is_none() {
            assert_eq!(
                comp.execution_assignment(None, "example:work"),
                Some("example:rework_assigned")
            );
            assert!(comp
                .authorise_execution("example:rework_assigned", None, "example:work")
                .is_ok());
            assert_eq!(
                comp.authorise_execution("host", None, "example:work")
                    .unwrap_err()
                    .code,
                ErrorCode::NotAuthorised
            );
            assert_eq!(
                comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(
                    &make_direct_req("r_none", "example:rework_assigned", None, "example:work"),
                    None
                ),
                InterventionDecision::Accept
            );
        } else {
            assert_eq!(comp.execution_assignment(None, "example:work"), None);
            assert_eq!(
                comp.authorise_execution("example:rework_assigned", None, "example:work")
                    .unwrap_err()
                    .code,
                ErrorCode::NotAuthorised
            );
        }
        // Checkpoint/restore preserves exact `execution_assignment` and `authorise_execution` answers (GEN-04).
        let cp = comp.checkpoint();
        let mut comp_r = Composition::new("sess:unified", &slots, &[&world]).unwrap();
        comp_r.restore(&cp).unwrap();
        assert_eq!(
            comp_r.execution_assignment(Some("agent:jessen"), "example:work"),
            Some("example:rework_assigned"),
            "{tag}: restored assignment"
        );
        assert_eq!(
            comp_r
                .authorise_execution("host", Some("agent:jessen"), "example:work")
                .unwrap_err()
                .code,
            ErrorCode::NotAuthorised,
            "{tag}: restored host refusal"
        );
        assert!(
            comp_r
                .authorise_execution("host", Some("agent:jessen"), "example:respond")
                .is_ok(),
            "{tag}: restored host respond ok"
        );

        // Releasing `example:work` restores `"host"`'s execution authority over `example:work`!
        comp.release_execution_authority("example:work", assign_actor)
            .unwrap();
        for actor in ["agent:jessen", "individual:jessen"] {
            assert_eq!(
                comp.execution_assignment(Some(actor), "example:work"),
                None,
                "{tag}/{actor}: released"
            );
            assert!(
                comp.authorise_execution("host", Some(actor), "example:work")
                    .is_ok(),
                "{tag}/{actor}: host unblocked after release"
            );
        }
    }

    // 3. Explicit operation carve-out to an agency executor (`"agency:1"` or `"executor:default"`) while `"host"` holds
    //    whole-actor `family::DECISIONS`: host is REFUSED, agency is AUTHORISED, and `handle_narrative_request` still
    //    refuses `DirectExecution` (agency never executes via `<session>:narrative` partition).
    for ag_holder in ["agency:1", "executor:default"] {
        comp.assign_execution_authority("example:work", Some("individual:jessen"), ag_holder)
            .unwrap();
        for actor in ["agent:jessen", "individual:jessen"] {
            assert_eq!(
                comp.execution_assignment(Some(actor), "example:work"),
                Some(ag_holder)
            );
            assert_eq!(
                comp.authorise_execution("host", Some(actor), "example:work")
                    .unwrap_err()
                    .code,
                ErrorCode::NotAuthorised
            );
            assert!(comp
                .authorise_execution("agency:1", Some(actor), "example:work")
                .is_ok());
            assert!(comp
                .authorise_execution("executor:default", Some(actor), "example:work")
                .is_ok());
            assert_eq!(
                comp.handle_narrative_request::<fn(&NarrativeRequest) -> InterventionDecision>(
                    &make_direct_req("r_ag", ag_holder, Some(actor), "example:work"),
                    None
                ),
                InterventionDecision::Refuse {
                    reason: "NO_EXECUTION_AUTHORITY".into()
                }
            );
        }
        comp.release_execution_authority("example:work", Some("individual:jessen"))
            .unwrap();
    }

    // 4. Explicit operation assignment to `"host:view"` while `"host"` holds whole-actor `family::DECISIONS`:
    //    `"host:view"` is authorised for `example:work`, `"host"` is refused for `example:work` and authorised for `example:respond`.
    comp.assign_execution_authority("example:work", Some("individual:jessen"), "host:view")
        .unwrap();
    for actor in ["agent:jessen", "individual:jessen"] {
        assert_eq!(
            comp.execution_assignment(Some(actor), "example:work"),
            Some("host:view")
        );
        assert!(comp
            .authorise_execution("host:view", Some(actor), "example:work")
            .is_ok());
        assert_eq!(
            comp.authorise_execution("host", Some(actor), "example:work")
                .unwrap_err()
                .code,
            ErrorCode::NotAuthorised
        );
        assert!(comp
            .authorise_execution("host", Some(actor), "example:respond")
            .is_ok());
    }
    comp.release_execution_authority("example:work", Some("individual:jessen"))
        .unwrap();

    // 5. `hand_off` epoch-bump (`"graph:a"` -> `"graph:a"`) revokes whole-actor `family::DECISIONS` partition
    //    (`example:respond`) while preserving explicit operation assignment partition (`example:other` -> `"graph:a"`),
    //    routing through `operation_execution_owner` across both actor names.
    comp.hand_off(
        &mut ho,
        make_handoff("agent:jessen", "ho:to_ga", "host", "graph:a", 2, 3),
    )
    .unwrap();
    comp.assign_execution_authority("example:other", Some("individual:jessen"), "graph:a")
        .unwrap();
    let mut ag = ScriptedFencedAgency::default();
    let mut nar = AskingNarrative {
        requests: vec![
            graph_request("req:ga_resp", "graph:a", "example:respond", "agent:jessen"),
            graph_request("req:ga_oth", "graph:a", "example:other", "agent:jessen"),
        ],
        inputs: Vec::new(),
    };
    comp.step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
        .unwrap();
    comp.hand_off(
        &mut ho,
        make_handoff("agent:jessen", "ho:bump_ga", "graph:a", "graph:a", 3, 4),
    )
    .unwrap();
    let cp_after_bump = comp.checkpoint();
    let active_ops: Vec<String> = cp_after_bump
        .get("payload")
        .and_then(|p| p.get("execution_partitions"))
        .and_then(Value::as_list)
        .unwrap()
        .iter()
        .filter_map(|e| {
            e.get("operation")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    let rev_ops: Vec<String> = cp_after_bump
        .get("payload")
        .and_then(|p| p.get("partition_revocations"))
        .and_then(Value::as_list)
        .unwrap()
        .iter()
        .filter_map(|e| {
            e.get("operation")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    assert_eq!(
        active_ops,
        vec!["example:other".to_string()],
        "explicit op assignment survives whole-actor epoch bump"
    );
    assert_eq!(
        rev_ops,
        vec!["example:respond".to_string()],
        "whole-actor partition revoked on epoch bump"
    );
}

#[test]
fn nx03_t3_restore_and_replay_reject_malformed_identities_and_cross_name_authority_conflicts_atomically(
) {
    // NX-03.T3: "An incompatible or incomplete checkpoint is rejected without a partial session restore. A stale
    // execution lease cannot commit an outcome."
    // NEXUS §7, §13, §18, §19; AUTH-005: "Decision authority shall have one active controller per agent and scope";
    // I-05: "Overlapping ownership is rejected"; I-14, GEN-05.
    //
    // Proves that BOTH `Composition::restore` AND `Composition::replay_with` (`apply_scheduling`) reject atomically
    // (leaving `Composition` and world state completely untouched):
    //   1. `identities` with empty world entity (`InvalidSchema`), empty actor id (`InvalidSchema`), non-string actor
    //      (`InvalidSchema`), non-object `identities` (`InvalidSchema`), and two world entities mapped to the same
    //      actor id (`DuplicateConflict`);
    //   2. Conflicting exclusive `ownership` across an actor's linked names (`example:act` Execution, `family::DECISIONS`
    //      Decision, `family::DECISIONS` Execution) — BOTH when `identities` is inside the checkpoint AND when a
    //      legacy checkpoint omitting `identities` is restored after the host called `register_identity`;
    //   3. Duplicate `(actor, operation)` entries in `execution_partitions` (`DuplicateConflict`), non-list
    //      `owed_receipts` / `journaled_suspended` (`InvalidSchema`), and non-string `partition` in
    //      `OwnershipMap::from_value` (`InvalidSchema`);
    //   4. A checkpoint carrying the same `(actor, operation)` in BOTH explicit-holder `execution_partitions` and
    //      `partition_revocations` fails closed (pending revocation wins; B3 revokes epoch 1 before commit, I-14).
    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("fenced:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");
    let schemas = &["example:act"];
    let rehash_cp = |cp: &mut Value| {
        if let Value::Map(top) = cp {
            let h = nexus::json::hash(top.get("payload").unwrap());
            top.insert("state_hash".into(), h.into());
        }
    };
    let world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
    let base_comp = Composition::new("sess:val_id", &slots, &[&world]).unwrap();

    // 1. Malformed `identities` in `Composition::restore`: rejected atomically with zero state change.
    let bad_identities: [(&str, Value, ErrorCode); 5] = [
        (
            "empty-entity",
            Value::map([("", "agent:jessen".into())]),
            ErrorCode::InvalidSchema,
        ),
        (
            "empty-actor",
            Value::map([("individual:jessen", "".into())]),
            ErrorCode::InvalidSchema,
        ),
        (
            "non-string-actor",
            Value::map([("individual:jessen", 7.into())]),
            ErrorCode::InvalidSchema,
        ),
        (
            "non-map",
            Value::List(vec!["individual:jessen".into()]),
            ErrorCode::InvalidSchema,
        ),
        (
            "duplicate-actor-two-entities",
            Value::map([
                ("individual:jessen", "agent:jessen".into()),
                ("individual:decoy", "agent:jessen".into()),
            ]),
            ErrorCode::DuplicateConflict,
        ),
    ];
    for (label, ids_val, expected_code) in &bad_identities {
        let mut cp = base_comp.checkpoint();
        if let Value::Map(ref mut top) = cp {
            if let Some(Value::Map(ref mut payload)) = top.get_mut("payload") {
                payload.insert("identities".into(), ids_val.clone());
            }
        }
        rehash_cp(&mut cp);
        let mut target = Composition::new("sess:val_id", &slots, &[&world]).unwrap();
        target
            .register_identity("agent:pre", "individual:pre")
            .unwrap();
        let before = target.checkpoint();
        let err = target
            .restore(&cp)
            .expect_err(&format!("restore/{label} must be rejected"));
        assert_eq!(err.code, *expected_code, "restore/{label}: {err}");
        assert_eq!(
            target.checkpoint(),
            before,
            "restore/{label}: failed restore must change nothing"
        );
    }

    // 2. Conflicting exclusive authorities across linked actor names in `Composition::restore`:
    //    (a) `identities` inside checkpoint, AND (b) legacy checkpoint omitting `identities` after host `register_identity`.
    let make_conflict_ownership =
        |family_name: &str, auth: Authority, owner_agent: &str, owner_entity: &str| {
            let mut ow = base_comp.ownership.clone();
            ow.register(family_name, auth, owner_agent, Some("agent:jessen"))
                .unwrap();
            ow.register(family_name, auth, owner_entity, Some("individual:jessen"))
                .unwrap();
            ow.to_value()
        };
    let conflict_cases = [
        (
            "op-execution",
            make_conflict_ownership("example:act", Authority::Execution, "graph:a", "graph:b"),
        ),
        (
            "decisions-controller",
            make_conflict_ownership(
                family::DECISIONS,
                Authority::Decision,
                "agency:1",
                "controller:other",
            ),
        ),
        (
            "decisions-execution",
            make_conflict_ownership(family::DECISIONS, Authority::Execution, "host:a", "host:b"),
        ),
    ];
    for (label, conflict_ow) in &conflict_cases {
        // (a) `identities` inside checkpoint.
        let mut cp_inline = base_comp.checkpoint();
        if let Value::Map(ref mut top) = cp_inline {
            if let Some(Value::Map(ref mut payload)) = top.get_mut("payload") {
                payload.insert("ownership".into(), conflict_ow.clone());
                payload.insert(
                    "identities".into(),
                    Value::map([("individual:jessen", "agent:jessen".into())]),
                );
            }
        }
        rehash_cp(&mut cp_inline);
        let mut target = Composition::new("sess:val_id", &slots, &[&world]).unwrap();
        let before = target.checkpoint();
        let err = target.restore(&cp_inline).expect_err(&format!(
            "restore/inline/{label} must reject cross-name conflict"
        ));
        assert_eq!(
            err.code,
            ErrorCode::DuplicateConflict,
            "restore/inline/{label}: {err}"
        );
        assert_eq!(
            target.checkpoint(),
            before,
            "restore/inline/{label}: atomic failure changes nothing"
        );

        // (b) Legacy checkpoint omitting `identities` restored after host called `register_identity`.
        let mut cp_legacy = base_comp.checkpoint();
        if let Value::Map(ref mut top) = cp_legacy {
            if let Some(Value::Map(ref mut payload)) = top.get_mut("payload") {
                payload.insert("ownership".into(), conflict_ow.clone());
                payload.remove("identities");
            }
        }
        rehash_cp(&mut cp_legacy);
        let mut pre_reg = Composition::new("sess:val_id", &slots, &[&world]).unwrap();
        pre_reg
            .register_identity("agent:jessen", "individual:jessen")
            .unwrap();
        let before_pre = pre_reg.checkpoint();
        let err = pre_reg.restore(&cp_legacy).expect_err(&format!(
            "restore/legacy-pre-reg/{label} must reject cross-name conflict"
        ));
        assert_eq!(
            err.code,
            ErrorCode::DuplicateConflict,
            "restore/legacy-pre-reg/{label}: {err}"
        );
        assert_eq!(
            pre_reg.checkpoint(),
            before_pre,
            "restore/legacy-pre-reg/{label}: atomic failure changes nothing"
        );
    }

    // 3. `Composition::replay_with` (`apply_scheduling`) rejects the exact same malformed `identities` and cross-name
    //    `ownership` conflicts atomically with zero world state mutation!
    {
        let mut live_world = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        live_world.register_actor_lease("individual:jessen", "agency:1");
        let mut live_comp = Composition::new("sess:val_rep", &slots, &[&live_world]).unwrap();
        let start_world = live_world.clone();
        let mut record = live_comp
            .begin_run(&live_world, BTreeMap::new(), Value::Null)
            .unwrap();
        let mut ag = ScriptedFencedAgency::default();
        live_comp
            .step_tick_recorded(
                None,
                &mut live_world,
                Some(&mut ag),
                None,
                &obs,
                1,
                100,
                &mut record,
            )
            .unwrap();

        let mutate_step_scheduling = |rec: &nexus::record::RunRecord,
                                      f: &dyn Fn(&mut BTreeMap<nexus::Text, Value>)|
         -> nexus::record::RunRecord {
            let mut copy = rec.clone();
            if let nexus::record::RunEntry::Step(step) = &mut copy.entries[0] {
                if let Value::Map(m) = &mut step.scheduling {
                    f(m);
                }
            }
            copy
        };

        for (label, ids_val, expected_code) in &bad_identities {
            let bad_rec = mutate_step_scheduling(&record, &|m| {
                m.insert("identities".into(), ids_val.clone());
            });
            let mut rw = start_world.clone();
            let before_hash = nexus::Checkpoint::state_hash(&rw);
            let err = Composition::replay_with(
                &bad_rec,
                &slots,
                &mut rw,
                nexus::record::ReplayParts::default(),
                &BTreeMap::new(),
                &Value::Null,
            )
            .expect_err(&format!("replay/{label} must fail"));
            assert_eq!(err.code, *expected_code, "replay/{label}: {err}");
            assert_eq!(
                nexus::Checkpoint::state_hash(&rw),
                before_hash,
                "replay/{label}: world untouched"
            );
        }
        for (label, conflict_ow) in &conflict_cases {
            let bad_rec = mutate_step_scheduling(&record, &|m| {
                m.insert("ownership".into(), conflict_ow.clone());
                m.insert(
                    "identities".into(),
                    Value::map([("individual:jessen", "agent:jessen".into())]),
                );
            });
            let mut rw = start_world.clone();
            let before_hash = nexus::Checkpoint::state_hash(&rw);
            let err = Composition::replay_with(
                &bad_rec,
                &slots,
                &mut rw,
                nexus::record::ReplayParts::default(),
                &BTreeMap::new(),
                &Value::Null,
            )
            .expect_err(&format!("replay/conflict/{label} must fail"));
            assert_eq!(
                err.code,
                ErrorCode::DuplicateConflict,
                "replay/conflict/{label}: {err}"
            );
            assert_eq!(
                nexus::Checkpoint::state_hash(&rw),
                before_hash,
                "replay/conflict/{label}: world untouched"
            );
        }
    }

    // 4. Atomic schema checks in `restore` and `OwnershipMap::from_value`:
    //    - non-list `owed_receipts` and `journaled_suspended` -> `InvalidSchema`
    //    - duplicate `(actor, operation)` in `execution_partitions` -> `DuplicateConflict`
    //    - non-string `partition` in `OwnershipMap::from_value` -> `InvalidSchema`
    for field in ["owed_receipts", "journaled_suspended"] {
        let mut cp = base_comp.checkpoint();
        if let Value::Map(ref mut top) = cp {
            if let Some(Value::Map(ref mut payload)) = top.get_mut("payload") {
                payload.insert(field.into(), 42.into());
            }
        }
        rehash_cp(&mut cp);
        let mut target = Composition::new("sess:val_id", &slots, &[&world]).unwrap();
        let before = target.checkpoint();
        assert_eq!(
            target.restore(&cp).unwrap_err().code,
            ErrorCode::InvalidSchema,
            "{field} non-list rejected"
        );
        assert_eq!(
            target.checkpoint(),
            before,
            "{field} failed restore changes nothing"
        );
    }
    {
        let mut cp = base_comp.checkpoint();
        if let Value::Map(ref mut top) = cp {
            if let Some(Value::Map(ref mut payload)) = top.get_mut("payload") {
                payload.insert(
                    "execution_partitions".into(),
                    Value::List(vec![
                        Value::map([
                            ("actor", "individual:jessen".into()),
                            ("operation", "example:act".into()),
                            ("holder", "graph:a".into()),
                            ("epoch", 1.into()),
                        ]),
                        Value::map([
                            ("actor", "individual:jessen".into()),
                            ("operation", "example:act".into()),
                            ("holder", "graph:b".into()),
                            ("epoch", 2.into()),
                        ]),
                    ]),
                );
            }
        }
        rehash_cp(&mut cp);
        let mut target = Composition::new("sess:val_id", &slots, &[&world]).unwrap();
        let before = target.checkpoint();
        assert_eq!(
            target.restore(&cp).unwrap_err().code,
            ErrorCode::DuplicateConflict,
            "duplicate execution_partitions key rejected"
        );
        assert_eq!(
            target.checkpoint(),
            before,
            "duplicate execution_partitions restore changes nothing"
        );
    }
    {
        let bad_ow = Value::map([
            ("format", nexus::ownership::OWNERSHIP_FORMAT.into()),
            (
                "format_version",
                nexus::ownership::OWNERSHIP_FORMAT_VERSION.into(),
            ),
            (
                "grants",
                Value::List(vec![Value::map([
                    ("family", "example:act".into()),
                    ("authority", "execution".into()),
                    ("owner", "graph:a".into()),
                    ("partition", 42.into()),
                ])]),
            ),
        ]);
        assert_eq!(
            nexus::OwnershipMap::from_value(&bad_ow).unwrap_err().code,
            ErrorCode::InvalidSchema,
            "non-string partition rejected"
        );
    }

    // 5. Same `(actor, operation)` present in BOTH explicit-holder `execution_partitions` and `partition_revocations`:
    //    pending revocation wins (fail-closed, I-14), B3 revokes epoch 1 before commit, and stale intent is rejected.
    {
        let mut w = FencedWorld::new("fenced:1", &["individual:jessen"], schemas);
        w.register_actor_lease("individual:jessen", "agency:1");
        w.decision_leases
            .grant_scoped("individual:jessen", "example:act", "sess:both:narrative")
            .unwrap();
        let stale = Intent {
            operation_id: "req:stale_both".into(),
            issuer_id: "sess:both:narrative".into(),
            actor_ref: Some("individual:jessen".into()),
            action_type: "example:act".into(),
            schema_version: 1,
            effective_tick: Some(1),
            expected_revisions: BTreeMap::new(),
            execution_epoch: Some(1),
            parameters: Value::map([]),
        };
        assert_eq!(w.submit(&stale).unwrap().status, Status::Queued);
        let mut c = Composition::new("sess:both", &slots, &[&w]).unwrap();
        c.assign_execution_authority("example:act", Some("individual:jessen"), "graph:a")
            .unwrap();
        let mut cp = c.checkpoint();
        if let Value::Map(ref mut top) = cp {
            if let Some(Value::Map(ref mut payload)) = top.get_mut("payload") {
                payload.insert(
                    "execution_partitions".into(),
                    Value::List(vec![Value::map([
                        ("actor", "individual:jessen".into()),
                        ("operation", "example:act".into()),
                        ("holder", "graph:a".into()),
                        ("epoch", 1.into()),
                    ])]),
                );
                payload.insert(
                    "partition_revocations".into(),
                    Value::List(vec![Value::map([
                        ("actor", "individual:jessen".into()),
                        ("operation", "example:act".into()),
                    ])]),
                );
            }
        }
        rehash_cp(&mut cp);
        let mut cr = Composition::new("sess:both", &slots, &[&w]).unwrap();
        cr.restore(&cp).unwrap();
        let rcp = cr.checkpoint();
        assert!(
            rcp.get("payload")
                .and_then(|p| p.get("execution_partitions"))
                .and_then(Value::as_list)
                .unwrap()
                .is_empty(),
            "pending revocation wins over cached grant"
        );
        let mut ag = ScriptedFencedAgency::default();
        cr.step_tick(&mut w, Some(&mut ag), None, &obs, 1, 100)
            .unwrap();
        assert_eq!(
            w.receipts.get("req:stale_both").map(|r| (r.status, r.code)),
            Some((Status::Rejected, Some(ErrorCode::NotAuthorised)))
        );
        assert!(w.committed.is_empty());
    }
}

// -------------------------------------------------------------------------- NX-R01.T3: correlation and causal references across parts

/// A world that records every intent as the event it commits, preserving the intent's correlation and causal
/// references (`Intent::correlation_id`, `Intent::causation_refs`) without polluting domain payloads (NEXUS §9, §10).
#[derive(Clone, Debug, PartialEq, Eq)]
struct TracingWorld {
    id: String,
    tick: Tick,
    rev: u64,
    events: Vec<Event>,
    receipts: BTreeMap<String, Receipt>,
    queued: Vec<Intent>,
    asked: Vec<Intent>,
}

impl TracingWorld {
    fn new(id: &str) -> Self {
        TracingWorld {
            id: id.into(),
            tick: 0,
            rev: 0,
            events: Vec::new(),
            receipts: BTreeMap::new(),
            queued: Vec::new(),
            asked: Vec::new(),
        }
    }

    fn frontier(&self) -> Frontier {
        Frontier {
            revision: Revision(format!("r{}", self.rev)),
            cursor: self.events.len() as u64,
            tick: self.tick,
        }
    }

    fn commit(&mut self, intent: &Intent) -> Event {
        self.rev += 1;
        let seq = (self.events.len() + 1) as u64;
        let event = Event {
            event_id: format!("{}:ev:{seq}", self.id),
            source: self.id.clone(),
            sequence: seq,
            tick: self.tick,
            event_type: intent.action_type.clone(),
            actor_id: intent.actor_ref.clone(),
            subject_ids: vec![],
            payload: intent.domain_parameters(),
            cause_event_ids: intent.causation_refs().unwrap_or_default(),
            correlation_id: Some(
                intent
                    .correlation_id()
                    .unwrap_or(None)
                    .unwrap_or(&intent.operation_id)
                    .to_string(),
            ),
            visibility: nexus::provider::PUBLIC_POLICY.into(),
            schema_version: 1,
        };
        self.events.push(event.clone());
        let mut r = Receipt::new(&intent.operation_id, Status::Completed);
        r.authority_revision = Some(format!("r{}", self.rev));
        r.event_refs = vec![event.event_id.clone()];
        self.receipts.insert(intent.operation_id.clone(), r);
        event
    }

    fn event_of(&self, event_id: &str) -> Option<&Event> {
        self.events.iter().find(|e| e.event_id == event_id)
    }
}

impl Provider for TracingWorld {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new(&self.id, "tracing_world", "0.1.0");
        d.schemas = vec!["example:act".into(), "example:note".into()];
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
        scope: &str,
        after: Cursor,
        through: Option<Cursor>,
        filter: &nexus::EventFilter,
        observer: &Observer,
        limit: usize,
    ) -> Result<nexus::provider::EventPage> {
        if scope != nexus::journal::WORLD {
            return Err(NexusError::new(
                ErrorCode::UnknownReference,
                format!("no journal {scope}"),
            ));
        }
        let head = self.events.len() as Cursor;
        let through = through.unwrap_or(head);
        if after > head || through > head {
            return Err(NexusError::new(
                ErrorCode::StaleCursor,
                format!("cursor beyond the journal head {head}"),
            ));
        }
        let mut events = Vec::new();
        let mut next = after;
        for e in self
            .events
            .iter()
            .filter(|e| e.sequence > after && e.sequence <= through)
            .take(limit)
        {
            next = e.sequence;
            if nexus::provider::event_readable(e, observer) && filter.matches(e) {
                events.push(e.clone());
            }
        }
        Ok(nexus::provider::EventPage {
            events: events.into_iter().map(Into::into).collect(),
            next_cursor: next,
            frontier: self.frontier(),
        })
    }

    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        self.asked.push(intent.clone());
        self.queued.push(intent.clone());
        let r = Receipt::new(&intent.operation_id, Status::Queued);
        self.receipts.insert(intent.operation_id.clone(), r.clone());
        Ok(r)
    }

    fn status(&self, operation_id: &str) -> Result<Receipt> {
        self.receipts
            .get(operation_id)
            .cloned()
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, "unknown op"))
    }
}

impl Advance for TracingWorld {
    fn advance_to(&mut self, target: Tick, _budget: usize) -> Result<Frontier> {
        self.tick = target;
        for intent in std::mem::take(&mut self.queued) {
            self.commit(&intent);
        }
        Ok(self.frontier())
    }
}

struct TracingAgency {
    observed: Vec<Event>,
    asked_requests: Vec<NarrativeRequest>,
}

impl TracingAgency {
    fn new() -> Self {
        TracingAgency {
            observed: Vec::new(),
            asked_requests: Vec::new(),
        }
    }
}

impl DecisionCollector for TracingAgency {
    fn collect_decisions(
        &mut self,
        tx_id: &str,
        tick: Tick,
        _world: &dyn Provider,
        _observer: &Observer,
        _budget: usize,
    ) -> Result<Vec<Intent>> {
        let causes: Vec<String> = self.observed.iter().map(|e| e.event_id.clone()).collect();
        let mut intent = Intent {
            operation_id: format!("op:{tx_id}"),
            issuer_id: "agency:1".into(),
            actor_ref: None,
            action_type: "example:act".into(),
            schema_version: 1,
            effective_tick: Some(tick),
            expected_revisions: Default::default(),
            execution_epoch: None,
            parameters: Value::map([("n", (self.observed.len() as i64).into())]),
        };
        intent = intent.with_correlation(format!("corr:agency:{tick}"));
        if !causes.is_empty() {
            intent = intent.with_causation(causes);
        }
        Ok(vec![intent])
    }

    fn commit_decisions(&mut self, _tx_id: &str) -> Result<()> {
        Ok(())
    }

    fn abort_decisions(&mut self, _tx_id: &str) -> Result<()> {
        Ok(())
    }

    fn observe_events(&mut self, events: &[nexus::Shared<Event>]) -> Result<()> {
        self.observed.extend(events.iter().map(|e| (**e).clone()));
        Ok(())
    }

    fn apply_outcome(&mut self, _receipt: &Receipt) -> Result<()> {
        Ok(())
    }

    fn narrative_request(&mut self, req: &NarrativeRequest) -> Result<InterventionDecision> {
        self.asked_requests.push(req.clone());
        Ok(InterventionDecision::Accept)
    }
}

#[derive(Clone, Debug, Default)]
struct TracingNarrative {
    requests: Vec<Value>,
    told: Vec<(String, Value)>,
}

impl NarrativeRunner for TracingNarrative {
    fn run_epoch(
        &mut self,
        world: &dyn Provider,
        observer: &Observer,
        _budget: usize,
    ) -> Result<Value> {
        let page = world.read_events(
            nexus::journal::WORLD,
            0,
            None,
            &nexus::EventFilter::any(),
            observer,
            10_000,
        )?;
        Ok(Value::map([(
            "events_processed",
            (page.events.len() as i64).into(),
        )]))
    }

    fn pending_requests(&self) -> Vec<Value> {
        self.requests.clone()
    }

    fn submit_narrative_input(
        &mut self,
        operation_id: &str,
        input_type: &str,
        payload: Value,
    ) -> Result<Receipt> {
        if input_type != nexus::contract::INPUT_RECORD_TASK_RESULT {
            return Ok(Receipt::new(operation_id, Status::Completed));
        }
        self.told.push((operation_id.to_string(), payload.clone()));
        // As a narrative does (NEXUS §12.3: it lists a request until it is told how it ended): told the result, it
        // stops listing the request.
        if let Some(id) = payload.get("request_id").and_then(Value::as_str) {
            self.requests
                .retain(|r| r.get("request_id").and_then(Value::as_str) != Some(id));
        }
        Ok(Receipt::new(operation_id, Status::Completed))
    }
}

#[test]
fn nx_r01_t3_correlation_and_causal_references_propagate_b2_to_b6_and_coordinator_journal() {
    // NX-R01.T3: "Each committed event and result retains required causal and correlation references across parts."
    // NEXUS §5, §9, §10, §14, §20: correlation and causal references are carried by `nexus::Intent`, preserved across
    // B2–B6 routing and coordinator journal events (`TICK_COMMITTED`, `RECEIPT_DELIVERED`, `REQUEST_ROUTED`,
    // `REQUEST_ANSWERED`, `PART_WOKEN`, `AUTHORITY_TRANSFERRED`, `HISTORY_GAP`, `SCOPE_SUSPENDED`), and survive
    // checkpoint save/restore with legacy migration and malformed-checkpoint refusal.
    use nexus::coordinator::event as ev;
    let slots = full_slots();
    let obs = Observer::unrestricted("coord");
    let mut world = TracingWorld::new("ext:world");
    let mut comp = Composition::new("sess:c", &slots, &[&world]).unwrap();
    let mut agency = TracingAgency::new();
    let mut narrative = TracingNarrative::default();

    // Tick 1: host submits a correlated intent; agency submits a correlated intent; both commit at B3.
    let host = Intent {
        operation_id: "host:note:1".into(),
        issuer_id: "host:1".into(),
        actor_ref: None,
        action_type: "example:note".into(),
        schema_version: 1,
        effective_tick: Some(1),
        expected_revisions: Default::default(),
        execution_epoch: None,
        parameters: Value::map([("tag", "seed".into())]),
    }
    .with_correlation("corr:host:1");
    world.submit(&host).unwrap();
    comp.wake(nexus::ScheduledPart::Agency, "start");
    comp.step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap();
    assert_eq!(world.events.len(), 2);
    // The host's own intent went to the world directly, as the host wrote it (its own business); the agency's went
    // through the composition, which kept its trace and passed clean parameters.
    assert_eq!(
        world.events[0].correlation_id.as_deref(),
        Some("corr:host:1")
    );
    assert_eq!(
        world.events[1].correlation_id.as_deref(),
        Some("op:sess:c:tx:1")
    );
    assert_eq!(
        world.events[1].payload,
        Value::map([("n", 0.into())]),
        "domain parameters stay clean: {:?}",
        world.events[1].payload
    );

    // Tick 2: agency reacts to tick 1's events (carrying them as causation_refs on its B2 intent); narrative emits a
    // correlated request carrying explicit causation_refs.
    narrative.requests.push(Value::map([
        ("request_id", "req:1".into()),
        ("target_adapter", "world".into()),
        ("action_type", "example:note".into()),
        ("parameters", Value::map([("note", "from-omen".into())])),
        ("correlation_id", "corr:req:1".into()),
        ("causation_refs", Value::List(vec!["ext:world:ev:1".into()])),
    ]));
    comp.wake(nexus::ScheduledPart::Narrative, "alert");
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        2,
        100,
    )
    .unwrap();

    // B2 -> B3: agency's tick-2 intent carried correlation + tick-1 world event causes to the world.
    let act_t2 = world
        .asked
        .iter()
        .find(|i| i.operation_id == "op:sess:c:tx:2")
        .expect("agency tick-2 intent submitted");
    // B2 -> B3: the agency tagged its intent with its correlation and causes; the composition keeps the trace for
    // the receipt it will deliver and asks the world with the intent's own parameters.
    assert_eq!(
        act_t2.correlation_id().unwrap(),
        None,
        "no tracing key reaches the world's parameters"
    );
    assert!(act_t2.causation_refs().unwrap().is_empty());
    // The trace is kept with the owed receipt and leaves when it is delivered: the receipt's record cites it.
    let receipt = journal_page(&comp, nexus::journal::COORDINATOR, 0)
        .into_iter()
        .find(|e| {
            e.event_type == nexus::coordinator::event::RECEIPT_DELIVERED
                && e.payload.get("operation_id").and_then(Value::as_str) == Some("op:sess:c:tx:2")
        })
        .expect("delivered at tick 2's B4");
    assert_eq!(
        receipt.correlation_id.as_deref(),
        Some("corr:agency:2"),
        "correlated with the agency's correlation, not the operation id"
    );
    let ev_t2 = world.event_of("ext:world:ev:3").unwrap();
    assert_eq!(
        ev_t2.correlation_id.as_deref(),
        Some("op:sess:c:tx:2"),
        "the world correlates the operation by its operation id"
    );
    assert!(
        ev_t2.cause_event_ids.is_empty() && ev_t2.payload == Value::map([("n", 2.into())]),
        "and its event holds the domain's parameters only: {:?}",
        ev_t2
    );

    // B6: the request's correlation and causes are kept by the composition (on the outstanding record and the
    // coordinator journal) and the world is asked with the request's own parameters, clean: a world commits a
    // content action's parameters into its events, so tracing keys must never ride in them (NX-R01.T3; the
    // world's own correlation of the operation is its operation id, NEXUS §9).
    let routed_intent = world
        .asked
        .iter()
        .find(|i| i.operation_id == "sess:c:request:req:1")
        .expect("B6 submitted req:1");
    assert_eq!(
        routed_intent.correlation_id().unwrap(),
        None,
        "no tracing key reaches the world's parameters"
    );
    assert!(
        routed_intent.causation_refs().unwrap().is_empty(),
        "{:?}",
        routed_intent.parameters
    );
    assert_eq!(
        routed_intent.parameters,
        Value::map([("note", "from-omen".into())]),
        "the domain's parameters, and nothing else"
    );
    let cp_after_b6 = comp.checkpoint();
    let outstanding = cp_after_b6
        .get("payload")
        .and_then(|p| p.get("outstanding_requests"))
        .and_then(Value::as_list)
        .unwrap()
        .to_vec();
    let o = outstanding
        .iter()
        .find(|o| o.get("request_id").and_then(Value::as_str) == Some("req:1"))
        .unwrap();
    assert_eq!(
        o.get("correlation_id").and_then(Value::as_str),
        Some("corr:req:1"),
        "the request's correlation is kept for its answer"
    );
    assert!(
        o.get("causation_refs")
            .and_then(Value::as_list)
            .unwrap()
            .iter()
            .any(|c| c.as_str() == Some("ext:world:ev:1")),
        "{o:?}"
    );

    // Save/restore between B6 submission and tick 3 B4 delivery: correlation & routed_event_id survive restore!
    let cp_mid = comp.checkpoint();
    let mut comp_restored = Composition::new("sess:c", &slots, &[&world]).unwrap();
    comp_restored.restore(&cp_mid).unwrap();
    let mut world_r = world.clone();
    let mut agency_r = TracingAgency {
        observed: agency.observed.clone(),
        asked_requests: Vec::new(),
    };
    let mut narrative_r = narrative.clone();

    // Tick 3: world commits req:1 and B4 delivers REQUEST_ANSWERED + RECEIPT_DELIVERED on both live and restored.
    narrative.requests.clear();
    narrative_r.requests.clear();
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        3,
        100,
    )
    .unwrap();
    comp_restored
        .step_tick(
            &mut world_r,
            Some(&mut agency_r),
            Some(&mut narrative_r),
            &obs,
            3,
            100,
        )
        .unwrap();
    assert_eq!(
        journal_page(&comp_restored, nexus::journal::COORDINATOR, 0),
        journal_page(&comp, nexus::journal::COORDINATOR, 0)
    );

    let committed_req = world.event_of("ext:world:ev:4").unwrap();
    assert_eq!(
        committed_req.correlation_id.as_deref(),
        Some("sess:c:request:req:1"),
        "the world correlates by the operation id"
    );
    assert!(
        committed_req.payload == Value::map([("note", "from-omen".into())]),
        "the committed event holds the domain's parameters only: {:?}",
        committed_req.payload
    );

    // Verify coordinator journal causal & correlation linkage across ALL emitted coordinator event types.
    let journal = journal_page(&comp, nexus::journal::COORDINATOR, 0);
    let tick1_committed = journal
        .iter()
        .find(|e| e.event_type == ev::TICK_COMMITTED && e.tick == 1)
        .unwrap();
    let tick2_committed = journal
        .iter()
        .find(|e| e.event_type == ev::TICK_COMMITTED && e.tick == 2)
        .unwrap();
    assert!(
        tick2_committed
            .cause_event_ids
            .contains(&"ext:world:ev:1".to_string()),
        "TICK_COMMITTED cites B2 intent causes: {:?}",
        tick2_committed.cause_event_ids
    );

    let ag_wake = journal
        .iter()
        .find(|e| {
            e.event_type == ev::PART_WOKEN
                && e.payload.get("part").and_then(Value::as_str) == Some("agency")
        })
        .unwrap();
    assert_eq!(
        ag_wake.cause_event_ids,
        vec![tick1_committed.event_id.clone()],
        "agency PART_WOKEN cites TICK_COMMITTED"
    );

    let nar_wake = journal
        .iter()
        .find(|e| {
            e.event_type == ev::PART_WOKEN
                && e.payload.get("part").and_then(Value::as_str) == Some("narrative")
        })
        .unwrap();
    assert!(
        nar_wake.cause_event_ids.contains(&tick2_committed.event_id),
        "narrative PART_WOKEN cites TICK_COMMITTED: {:?}",
        nar_wake.cause_event_ids
    );
    assert!(
        nar_wake
            .cause_event_ids
            .contains(&"ext:world:ev:3".to_string()),
        "narrative PART_WOKEN cites B4 world events: {:?}",
        nar_wake.cause_event_ids
    );

    let rcpt_t2 = journal
        .iter()
        .find(|e| {
            e.event_type == ev::RECEIPT_DELIVERED
                && e.payload.get("operation_id").and_then(Value::as_str) == Some("op:sess:c:tx:2")
        })
        .unwrap();
    assert_eq!(
        rcpt_t2.correlation_id.as_deref(),
        Some("corr:agency:2"),
        "RECEIPT_DELIVERED keeps intent correlation_id"
    );
    assert!(
        rcpt_t2
            .cause_event_ids
            .contains(&"ext:world:ev:3".to_string()),
        "RECEIPT_DELIVERED keeps receipt event_refs"
    );
    assert!(
        rcpt_t2
            .cause_event_ids
            .contains(&"ext:world:ev:1".to_string()),
        "RECEIPT_DELIVERED keeps intent causation_refs"
    );

    let routed_ev = journal
        .iter()
        .find(|e| {
            e.event_type == ev::REQUEST_ROUTED
                && e.payload.get("request_id").and_then(Value::as_str) == Some("req:1")
        })
        .unwrap();
    assert_eq!(
        routed_ev.correlation_id.as_deref(),
        Some("corr:req:1"),
        "REQUEST_ROUTED keeps PendingRequest::correlation_id"
    );
    assert!(
        routed_ev
            .cause_event_ids
            .contains(&"ext:world:ev:1".to_string()),
        "REQUEST_ROUTED cites explicit request cause"
    );
    assert!(
        routed_ev
            .cause_event_ids
            .contains(&"ext:world:ev:3".to_string()),
        "REQUEST_ROUTED cites B4 world event"
    );
    assert!(
        routed_ev
            .cause_event_ids
            .contains(&tick2_committed.event_id),
        "REQUEST_ROUTED cites TICK_COMMITTED"
    );

    let answered_ev = journal
        .iter()
        .find(|e| {
            e.event_type == ev::REQUEST_ANSWERED
                && e.payload.get("request_id").and_then(Value::as_str) == Some("req:1")
        })
        .unwrap();
    assert_eq!(
        answered_ev.correlation_id.as_deref(),
        Some("corr:req:1"),
        "REQUEST_ANSWERED keeps PendingRequest::correlation_id"
    );
    assert!(
        answered_ev
            .cause_event_ids
            .contains(&"ext:world:ev:4".to_string()),
        "REQUEST_ANSWERED cites committed world event"
    );
    assert!(
        answered_ev.cause_event_ids.contains(&routed_ev.event_id),
        "REQUEST_ANSWERED cites REQUEST_ROUTED event"
    );

    // Motivation request naming an actor preserves correlation_id onto NarrativeRequest and accepted world Intent.
    narrative.requests.push(Value::map([
        ("request_id", "req:mot".into()),
        ("target_adapter", "world".into()),
        ("action_type", "example:note".into()),
        ("actor_id", "agent:a".into()),
        ("graph_id", "graph:g".into()),
        ("correlation_id", "corr:mot:1".into()),
        ("causation_refs", Value::List(vec!["ext:world:ev:4".into()])),
    ]));
    comp.step_tick(
        &mut world,
        Some(&mut agency),
        Some(&mut narrative),
        &obs,
        4,
        100,
    )
    .unwrap();
    assert_eq!(agency.asked_requests.len(), 1);
    assert_eq!(agency.asked_requests[0].correlation_id, "corr:mot:1");
    let mot_intent = world
        .asked
        .iter()
        .find(|i| i.operation_id == "sess:c:request:req:mot")
        .unwrap();
    assert_eq!(
        mot_intent.correlation_id().unwrap(),
        None,
        "clean at the world"
    );
    assert!(mot_intent.causation_refs().unwrap().is_empty());

    // Hand-off between ticks links AUTHORITY_TRANSFERRED to the committed tick boundary.
    let mut exec = HandoffAgency {
        leases: LeaseManager::new(),
        checkpoints: Vec::new(),
        supports: 1,
    };
    exec.leases.grant("actor:1", "executor:default").unwrap();
    comp.hand_off(
        &mut exec,
        handoff("ho:1", "executor:default", "host:view", 1, 2, 1),
    )
    .unwrap();
    let j_after = journal_page(&comp, nexus::journal::COORDINATOR, 0);
    let tick4_committed = j_after
        .iter()
        .find(|e| e.event_type == ev::TICK_COMMITTED && e.tick == 4)
        .unwrap();
    let xfer = j_after
        .iter()
        .find(|e| e.event_type == ev::AUTHORITY_TRANSFERRED)
        .unwrap();
    assert_eq!(xfer.cause_event_ids, vec![tick4_committed.event_id.clone()]);

    // The checkpoint keeps the trace: the outstanding request's correlation, causes and routed record, and the
    // traces of the receipts owed, so a restored composition answers and journals with the same references.
    let cp_now = comp.checkpoint();
    let payload = cp_now.get("payload").unwrap();
    let outstanding = payload
        .get("outstanding_requests")
        .and_then(Value::as_list)
        .unwrap();
    assert!(
        outstanding.iter().any(
            |o| o.get("request_id").and_then(Value::as_str) == Some("req:mot")
                && o.get("correlation_id").and_then(Value::as_str) == Some("corr:mot:1")
                && o.get("routed_event_id")
                    .and_then(Value::as_str)
                    .is_some_and(|r| r.starts_with("sess:c:coordinator:"))
        ),
        "{outstanding:?}"
    );
    // The routed request's causes are kept on the outstanding record itself (it needs no separate receipt trace).
    assert!(
        outstanding.iter().any(
            |o| o.get("request_id").and_then(Value::as_str) == Some("req:mot")
                && o.get("causation_refs")
                    .and_then(Value::as_list)
                    .is_some_and(|l| l.iter().any(|c| c.as_str() == Some("ext:world:ev:4")))
        ),
        "{outstanding:?}"
    );

    // Legacy checkpoint migration: an outstanding request written before the trace was kept (request_id,
    // operation_id, tick only) and no intent_traces at all restores cleanly and answers by operation id, as before.
    let rehash_cp = |cp: &mut Value| {
        if let Value::Map(top) = cp {
            let h = nexus::json::hash(top.get("payload").unwrap());
            top.insert("state_hash".into(), h.into());
        }
    };
    let mut legacy_cp = cp_now.clone();
    if let Value::Map(ref mut top) = legacy_cp {
        if let Some(Value::Map(ref mut payload)) = top.get_mut("payload") {
            payload.remove("intent_traces");
            if let Some(Value::List(ref mut reqs)) = payload.get_mut("outstanding_requests") {
                for r in reqs {
                    if let Value::Map(ref mut rm) = r {
                        rm.remove("correlation_id");
                        rm.remove("causation_refs");
                        rm.remove("routed_event_id");
                        rm.remove("reconciling");
                    }
                }
            }
        }
    }
    rehash_cp(&mut legacy_cp);
    let mut from_legacy = Composition::new("sess:c", &slots, &[&world]).unwrap();
    from_legacy.restore(&legacy_cp).unwrap();
    let legacy_checkpoint = from_legacy.checkpoint();
    let legacy_outstanding = legacy_checkpoint
        .get("payload")
        .and_then(|p| p.get("outstanding_requests"))
        .and_then(Value::as_list)
        .unwrap()
        .to_vec();
    assert!(
        legacy_outstanding
            .iter()
            .all(|o| o.get("correlation_id").is_none() && o.get("routed_event_id").is_none()),
        "{legacy_outstanding:?}"
    );
    assert!(from_legacy
        .checkpoint()
        .get("payload")
        .and_then(|p| p.get("intent_traces"))
        .and_then(Value::as_map)
        .unwrap()
        .is_empty());

    // Malformed metadata is rejected atomically with InvalidSchema (NX-03.T3: no partial restore).
    let bad = |edit: &dyn Fn(&mut BTreeMap<nexus::Text, Value>)| {
        let mut cp = cp_now.clone();
        if let Value::Map(ref mut top) = cp {
            if let Some(Value::Map(ref mut payload)) = top.get_mut("payload") {
                edit(payload);
            }
        }
        rehash_cp(&mut cp);
        cp
    };
    let mut target = Composition::new("sess:c", &slots, &[&world]).unwrap();
    let untouched = target.checkpoint();
    assert_eq!(
        target
            .restore(&bad(&|p| {
                p.insert("intent_traces".into(), Value::Int(99));
            }))
            .unwrap_err()
            .code,
        ErrorCode::InvalidSchema
    );
    assert_eq!(
        target
            .restore(&bad(&|p| {
                p.insert(
                    "intent_traces".into(),
                    Value::map([(
                        "op",
                        Value::map([("causation_refs", Value::from("not-a-list"))]),
                    )]),
                );
            }))
            .unwrap_err()
            .code,
        ErrorCode::InvalidSchema
    );
    assert_eq!(
        target
            .restore(&bad(&|p| {
                if let Some(Value::List(reqs)) = p.get_mut("outstanding_requests") {
                    if let Some(Value::Map(o)) = reqs.first_mut() {
                        o.insert("reconciling".into(), Value::from("yes"));
                    }
                }
            }))
            .unwrap_err()
            .code,
        ErrorCode::InvalidSchema
    );
    assert_eq!(
        target
            .restore(&bad(&|p| {
                if let Some(Value::List(reqs)) = p.get_mut("outstanding_requests") {
                    if let Some(Value::Map(o)) = reqs.first_mut() {
                        o.insert("correlation_id".into(), Value::Int(1));
                    }
                }
            }))
            .unwrap_err()
            .code,
        ErrorCode::InvalidSchema
    );
    assert_eq!(
        target.checkpoint(),
        untouched,
        "a refused checkpoint changes nothing"
    );
}
// -------------------------------------------------------------------------- INT-03.T3: unknown outcomes at B6 and B4

/// A world whose `submit` can lose the answer after taking the operation, and whose `status` can fail, so the
/// composition's reconciliation is driven through the public path (NEXUS §9; I-13).
#[derive(Clone, Debug, PartialEq, Eq)]
struct FaultyWorld {
    id: String,
    tick: Tick,
    rev: u64,
    events: Vec<Event>,
    receipts: BTreeMap<String, Receipt>,
    queued: Vec<Intent>,
    /// Submit calls that fail with `PROVIDER_UNAVAILABLE` *after* the operation is queued, by action type, counted down.
    submit_faults: BTreeMap<String, u32>,
    /// Status calls that fail with `PROVIDER_UNAVAILABLE`, by operation id, counted down per call.
    status_faults: BTreeMap<String, std::cell::Cell<u32>>,
    /// Submit calls that fail with `PROVIDER_UNAVAILABLE` *before* the operation is taken (the world never saw
    /// it), by action type, counted down.
    submit_drops: BTreeMap<String, u32>,
    /// Every submit the world was asked, by operation id (taken or not).
    submits: Vec<String>,
}

impl FaultyWorld {
    fn new(id: &str) -> Self {
        FaultyWorld {
            id: id.into(),
            tick: 0,
            rev: 0,
            events: Vec::new(),
            receipts: BTreeMap::new(),
            queued: Vec::new(),
            submit_faults: BTreeMap::new(),
            status_faults: BTreeMap::new(),
            submit_drops: BTreeMap::new(),
            submits: Vec::new(),
        }
    }
    fn frontier(&self) -> Frontier {
        Frontier {
            revision: Revision(format!("r{}", self.rev)),
            cursor: self.events.len() as u64,
            tick: self.tick,
        }
    }
    fn commit(&mut self, intent: &Intent) {
        self.rev += 1;
        let seq = (self.events.len() + 1) as u64;
        self.events.push(Event {
            event_id: format!("{}:ev:{seq}", self.id),
            source: self.id.clone(),
            sequence: seq,
            tick: self.tick,
            event_type: intent.action_type.clone(),
            actor_id: intent.actor_ref.clone(),
            subject_ids: vec![],
            payload: intent.parameters.clone(),
            cause_event_ids: intent.causation_refs().unwrap_or_default(),
            correlation_id: Some(
                intent
                    .correlation_id()
                    .ok()
                    .flatten()
                    .unwrap_or(&intent.operation_id)
                    .to_string(),
            ),
            visibility: nexus::provider::PUBLIC_POLICY.into(),
            schema_version: 1,
        });
        let mut r = Receipt::new(&intent.operation_id, Status::Completed);
        r.authority_revision = Some(format!("r{}", self.rev));
        r.event_refs = vec![format!("{}:ev:{seq}", self.id)];
        self.receipts.insert(intent.operation_id.clone(), r);
    }
}

impl Provider for FaultyWorld {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new(&self.id, "faulty_world", "0.1.0");
        d.schemas = vec!["example:a".into(), "example:b".into(), "example:c".into()];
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
        scope: &str,
        after: Cursor,
        through: Option<Cursor>,
        filter: &nexus::EventFilter,
        observer: &Observer,
        limit: usize,
    ) -> Result<nexus::provider::EventPage> {
        if scope != nexus::journal::WORLD {
            return Err(NexusError::new(
                ErrorCode::UnknownReference,
                format!("no journal {scope}"),
            ));
        }
        let head = self.events.len() as Cursor;
        let through = through.unwrap_or(head);
        if after > head || through > head {
            return Err(NexusError::new(
                ErrorCode::StaleCursor,
                "cursor beyond the head",
            ));
        }
        let mut events = Vec::new();
        let mut next = after;
        for e in self
            .events
            .iter()
            .filter(|e| e.sequence > after && e.sequence <= through)
            .take(limit)
        {
            next = e.sequence;
            if nexus::provider::event_readable(e, observer) && filter.matches(e) {
                events.push(e.clone());
            }
        }
        Ok(nexus::provider::EventPage {
            events: events.into_iter().map(Into::into).collect(),
            next_cursor: next,
            frontier: self.frontier(),
        })
    }
    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        self.submits.push(intent.operation_id.clone());
        if self
            .submit_drops
            .get(&intent.action_type)
            .is_some_and(|l| *l > 0)
        {
            *self.submit_drops.get_mut(&intent.action_type).unwrap() -= 1;
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                "the world was not reached",
            ));
        }
        self.queued.push(intent.clone());
        let r = Receipt::new(&intent.operation_id, Status::Queued);
        self.receipts.insert(intent.operation_id.clone(), r.clone());
        // The operation was taken; the answer is lost (a timeout after the receiver queued it).
        if self
            .submit_faults
            .get(&intent.action_type)
            .is_some_and(|l| *l > 0)
        {
            *self.submit_faults.get_mut(&intent.action_type).unwrap() -= 1;
            return Err(NexusError::new(
                ErrorCode::ProviderUnavailable,
                "answer lost after the operation was taken",
            ));
        }
        Ok(r)
    }
    fn status(&self, operation_id: &str) -> Result<Receipt> {
        if let Some(left) = self.status_faults.get(operation_id) {
            if left.get() > 0 {
                left.set(left.get() - 1);
                return Err(NexusError::new(
                    ErrorCode::ProviderUnavailable,
                    "status unavailable",
                ));
            }
        }
        self.receipts
            .get(operation_id)
            .cloned()
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, "unknown op"))
    }
}

impl Advance for FaultyWorld {
    fn advance_to(&mut self, target: Tick, _budget: usize) -> Result<Frontier> {
        self.tick = target;
        for intent in std::mem::take(&mut self.queued) {
            self.commit(&intent);
        }
        Ok(self.frontier())
    }
}

fn narrative_request(request_id: &str, action: &str) -> Value {
    Value::map([
        ("request_id", request_id.into()),
        ("target_adapter", "world".into()),
        ("action_type", action.into()),
        ("parameters", Value::Map(BTreeMap::new().into())),
        ("correlation_id", format!("corr:{request_id}").into()),
    ])
}

fn outstanding_of(comp: &Composition) -> Vec<(String, bool)> {
    comp.checkpoint()
        .get("payload")
        .and_then(|p| p.get("outstanding_requests"))
        .and_then(Value::as_list)
        .unwrap()
        .iter()
        .map(|o| {
            (
                o.get("request_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                o.get("reconciling")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            )
        })
        .collect()
}

#[test]
fn int_03_t3_a_b6_submit_with_an_unknown_outcome_is_reconciled_through_status_before_it_fails_or_is_retried(
) {
    // INT-03.T3: "Fault injection at each applicable barrier and outbox transition shows no unauthorized state or
    // duplicate committed effect." NEXUS §9: "Before retrying an operation with an unknown result, query its status.
    // If the receiver cannot establish status or deduplicate, retain the operation in reconciliation. Do not issue
    // another irreversible operation." I-13: "Timeout after commit reconciles without re-execution."
    use nexus::coordinator::event as ev;
    let slots = full_slots();
    let obs = Observer::unrestricted("coord");
    let mut world = FaultyWorld::new("ext:world");
    let mut comp = Composition::new("sess:i3", &slots, &[&world]).unwrap();
    let mut narrative = TracingNarrative::default();

    // Case A: the world took the request and the answer was lost. `status` says it is queued: the request is
    // outstanding like any other, nothing is failed, nothing is sent twice, and its result returns at the next B4.
    narrative
        .requests
        .push(narrative_request("req:a", "example:a"));
    world.submit_faults.insert("example:a".into(), 1);
    let rep = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 1, 100)
        .unwrap();
    assert_eq!(
        world
            .submits
            .iter()
            .filter(|o| *o == "sess:i3:request:req:a")
            .count(),
        1,
        "sent once"
    );
    let routed_a = rep
        .routed_requests
        .iter()
        .find(|r| r.get("request_id").and_then(Value::as_str) == Some("req:a"))
        .unwrap();
    assert_eq!(
        routed_a.get("outcome").and_then(Value::as_str),
        Some("queued"),
        "reconciled through status: {routed_a:?}"
    );
    assert_eq!(outstanding_of(&comp), vec![("req:a".to_string(), false)]);
    assert!(narrative.told.is_empty(), "nothing was told failed");
    let journal = journal_page(&comp, nexus::journal::COORDINATOR, 0);
    assert!(
        journal.iter().any(|e| e.event_type == ev::REQUEST_ROUTED
            && e.correlation_id.as_deref() == Some("corr:req:a")),
        "correlated with the request"
    );

    // Case B: the world took the request, the answer was lost, and status is unavailable too: the request is kept
    // in reconciliation (not failed, not re-sent), and the tick completes (NEXUS §20: continue independent scopes).
    narrative.requests.clear();
    narrative
        .requests
        .push(narrative_request("req:b", "example:b"));
    world.submit_faults.insert("example:b".into(), 1);
    world
        .status_faults
        .insert("sess:i3:request:req:b".into(), std::cell::Cell::new(1));
    let rep = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 2, 100)
        .unwrap();
    assert_eq!(
        world
            .submits
            .iter()
            .filter(|o| *o == "sess:i3:request:req:b")
            .count(),
        1,
        "not issued again"
    );
    let routed_b = rep
        .routed_requests
        .iter()
        .find(|r| r.get("request_id").and_then(Value::as_str) == Some("req:b"))
        .unwrap();
    assert_eq!(
        (
            routed_b.get("outcome").and_then(Value::as_str),
            routed_b.get("reason").and_then(Value::as_str)
        ),
        (Some("reconciling"), Some("PROVIDER_UNAVAILABLE")),
        "{routed_b:?}"
    );
    assert!(
        outstanding_of(&comp).contains(&("req:b".to_string(), true)),
        "{:?}",
        outstanding_of(&comp)
    );
    assert!(
        narrative.told.iter().all(|(op, _)| !op.contains("req:b")),
        "req:b was not told failed: {:?}",
        narrative.told
    );
    // The narrative still lists req:b at the next tick (it lists a request until it is told how it ended, NEXUS
    // 12.3). Its answer returns at that tick's B4; at that same tick's B6 the composition does not route the listed
    // id again, since the narrative was just told its end and routing it would commit the effect twice (I-12).
    world.status_faults.clear();
    let rep3 = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 3, 100)
        .unwrap();
    assert_eq!(
        world
            .submits
            .iter()
            .filter(|o| *o == "sess:i3:request:req:b")
            .count(),
        1,
        "sent once: {:?}",
        rep3.routed_requests
    );
    assert!(
        rep3.routed_requests
            .iter()
            .any(
                |r| r.get("request_id").and_then(Value::as_str) == Some("req:b")
                    && r.get("status").and_then(Value::as_str) == Some("completed")
            ),
        "{:?}",
        rep3.routed_requests
    );
    // The world, asked again, says it took it: it leaves reconciliation, and its result returns at that B4.
    assert!(
        !outstanding_of(&comp).contains(&("req:b".to_string(), true)),
        "{:?}",
        outstanding_of(&comp)
    );
    assert!(
        narrative
            .told
            .iter()
            .any(|(op, p)| op == "sess:i3:request:req:b:result"
                && p.get("status").and_then(Value::as_str) == Some("completed")),
        "{:?}",
        narrative.told
    );
    assert!(
        narrative
            .told
            .iter()
            .any(|(op, _)| op == "sess:i3:request:req:a:result"),
        "req:a's result returned too"
    );

    // Case C: the answer was lost and the world says it never took the request: it is over, the narrative is told,
    // and nothing is left outstanding (NEXUS §9; the operation was never issued again).
    narrative.requests.clear();
    narrative
        .requests
        .push(narrative_request("req:c", "example:c"));
    world.submit_drops.insert("example:c".into(), 1);
    let rep = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 4, 100)
        .unwrap();
    assert_eq!(
        world
            .submits
            .iter()
            .filter(|o| *o == "sess:i3:request:req:c")
            .count(),
        1
    );
    let routed_c = rep
        .routed_requests
        .iter()
        .find(|r| r.get("request_id").and_then(Value::as_str) == Some("req:c"))
        .unwrap();
    assert_eq!(
        (
            routed_c.get("outcome").and_then(Value::as_str),
            routed_c.get("status").and_then(Value::as_str)
        ),
        (Some("PROVIDER_UNAVAILABLE"), Some("failed")),
        "{routed_c:?}"
    );
    assert!(
        narrative
            .told
            .iter()
            .any(|(op, p)| op == "sess:i3:request:req:c:result"
                && p.get("status").and_then(Value::as_str) == Some("failed")),
        "{:?}",
        narrative.told
    );
    assert!(!outstanding_of(&comp).iter().any(|(id, _)| id == "req:c"));
    // No duplicate committed effect: every operation committed at most once.
    // The world correlates each operation by its operation id (the composition keeps the request's own correlation).
    for op in ["sess:i3:request:req:a", "sess:i3:request:req:b"] {
        assert_eq!(
            world
                .events
                .iter()
                .filter(|e| e.correlation_id.as_deref() == Some(op))
                .count(),
            1,
            "{op} committed once"
        );
    }
    assert!(
        world
            .events
            .iter()
            .all(|e| e.correlation_id.as_deref() != Some("sess:i3:request:req:c")),
        "req:c never committed"
    );
}

#[test]
fn int_03_t3_a_partial_multi_request_b6_outbox_is_retried_without_duplicating_the_taken_request() {
    // INT-03.T3; NEXUS §9, §11 ("Work submitted after a phase closes shall execute at the next permitted boundary"),
    // §12.3. Two requests leave the outbox at B6: the first is taken and queued, the second's submit fails with an
    // unknown outcome and status cannot be had. The narrative lists both again at the next tick: the first is not
    // sent again (I-12) and its result returns at B4; the second is reconciled, never duplicated.
    let slots = full_slots();
    let obs = Observer::unrestricted("coord");
    let mut world = FaultyWorld::new("ext:world");
    let mut comp = Composition::new("sess:i3b", &slots, &[&world]).unwrap();
    let mut narrative = TracingNarrative::default();
    narrative.requests = vec![
        narrative_request("req:1", "example:a"),
        narrative_request("req:2", "example:b"),
    ];
    world.submit_faults.insert("example:b".into(), 1);
    world
        .status_faults
        .insert("sess:i3b:request:req:2".into(), std::cell::Cell::new(2)); // tick 1 B6 reconcile, tick 2 B4
    let rep = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 1, 100)
        .unwrap();
    let out = |r: &Value| {
        r.get("request_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    assert_eq!(
        rep.routed_requests.iter().map(out).collect::<Vec<_>>(),
        vec!["req:1", "req:2"],
        "both were routed, in order"
    );
    assert_eq!(
        rep.routed_requests[0]
            .get("outcome")
            .and_then(Value::as_str),
        Some("queued")
    );
    assert_eq!(
        rep.routed_requests[1]
            .get("outcome")
            .and_then(Value::as_str),
        Some("reconciling")
    );
    assert_eq!(
        outstanding_of(&comp),
        vec![("req:1".to_string(), false), ("req:2".to_string(), true)]
    );
    // Tick 2: the narrative lists both again (it lists a request until it is told how it ended). Neither is
    // re-sent: req:1 is outstanding, req:2 is outstanding and reconciling (I-12). req:1's result returns at B4, and
    // told it, the narrative stops listing req:1 (as OMEN does), so it is not at the outbox of this tick's B6.
    let rep = comp
        .step_tick(&mut world, None, Some(&mut narrative), &obs, 2, 100)
        .unwrap();
    let answered: Vec<String> = rep
        .routed_requests
        .iter()
        .filter(|r| {
            r.get("status")
                .and_then(Value::as_str)
                .is_some_and(|s| s != "refused")
        })
        .map(out)
        .collect();
    assert_eq!(
        answered,
        vec!["req:1"],
        "only req:1's answer is a delivered result: {:?}",
        rep.routed_requests
    );
    assert!(
        rep.routed_requests
            .iter()
            .any(
                |r| r.get("request_id").and_then(Value::as_str) == Some("req:1")
                    && r.get("status").and_then(Value::as_str) == Some("completed")
            ),
        "{:?}",
        rep.routed_requests
    );
    assert_eq!(
        world
            .submits
            .iter()
            .filter(|o| o.starts_with("sess:i3b:request:req:1"))
            .count(),
        1,
        "req:1 sent once"
    );
    assert_eq!(
        world
            .submits
            .iter()
            .filter(|o| o.starts_with("sess:i3b:request:req:2"))
            .count(),
        1,
        "req:2 sent once"
    );
    assert_eq!(
        world
            .events
            .iter()
            .filter(|e| e.correlation_id.as_deref() == Some("sess:i3b:request:req:1"))
            .count(),
        1,
        "req:1 committed once"
    );
    // Tick 3: status can be had again: req:2 leaves reconciliation and is answered, and the narrative stops
    // listing it.
    comp.step_tick(&mut world, None, Some(&mut narrative), &obs, 3, 100)
        .unwrap();
    assert_eq!(outstanding_of(&comp), Vec::new());
    assert!(
        narrative
            .told
            .iter()
            .any(|(op, p)| op == "sess:i3b:request:req:2:result"
                && p.get("status").and_then(Value::as_str) == Some("completed")),
        "{:?}",
        narrative.told
    );
    assert_eq!(
        world
            .submits
            .iter()
            .filter(|o| o.starts_with("sess:i3b:request:req:2"))
            .count(),
        1,
        "req:2 was never issued again"
    );
    assert_eq!(
        world
            .events
            .iter()
            .filter(|e| e.correlation_id.as_deref() == Some("sess:i3b:request:req:2"))
            .count(),
        1,
        "req:2 committed once"
    );
}

#[test]
fn int_03_t3_a_b4_status_fault_on_one_operation_loses_nothing_and_the_others_are_delivered() {
    // INT-03.T3: "Fault injection at each applicable barrier and outbox transition shows no unauthorized state or
    // duplicate committed effect." NEXUS §9: "One still not terminal, or one the world cannot say, stays owed";
    // §20: "Continue independent scopes." At B4 the world's `status` fails for one queued intent and one routed
    // request: those stay owed (not failed, not dropped), the others' final receipts and answers are delivered, and at
    // the next B4, with status back, the held ones are delivered exactly once.
    //
    // Before the change a status error at B4 failed the whole tick (the agency's receipts loop and the narrative's
    // answers loop both propagated it), so one unavailable operation held back every other part's owed work.
    let slots = full_slots();
    let obs = Observer::unrestricted("coord");
    let mut world = ExternalWorld::new("ext:world");
    world.queue_then_complete = true;
    world.completes_after = 1; // queued at B3, completed by that tick's advance, final at that tick's B4
    let mut comp = Composition::new("sess:i3c", &slots, &[&world]).unwrap();
    let mut agency = FailingAgency::new(None);
    let mut narrative = TracingNarrative::default();
    narrative.requests = vec![
        narrative_request("req:x", "example:narrow"),
        narrative_request("req:y", "example:narrow"),
    ];

    // A wrapper that delegates to the world and fails `status` for the chosen operation ids.
    struct Flaky<'a> {
        inner: &'a mut ExternalWorld,
        fail: BTreeMap<String, u32>,
        asked: std::cell::RefCell<Vec<String>>,
    }
    impl Provider for Flaky<'_> {
        fn describe(&self) -> ServiceDescriptor {
            self.inner.describe()
        }
        fn get_frontier(&self, scope: &str) -> Result<Frontier> {
            self.inner.get_frontier(scope)
        }
        fn query_at(
            &self,
            f: Option<&Frontier>,
            q: &Value,
            o: &Observer,
        ) -> Result<ProjectionPage> {
            self.inner.query_at(f, q, o)
        }
        fn read_events(
            &self,
            scope: &str,
            after: Cursor,
            through: Option<Cursor>,
            filter: &nexus::EventFilter,
            observer: &Observer,
            limit: usize,
        ) -> Result<nexus::provider::EventPage> {
            self.inner
                .read_events(scope, after, through, filter, observer, limit)
        }
        fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
            self.inner.submit(intent)
        }
        fn status(&self, operation_id: &str) -> Result<Receipt> {
            self.asked.borrow_mut().push(operation_id.to_string());
            if self.fail.get(operation_id).is_some_and(|l| *l > 0) {
                return Err(NexusError::new(
                    ErrorCode::ProviderUnavailable,
                    "status unavailable",
                ));
            }
            self.inner.status(operation_id)
        }
    }
    impl Advance for Flaky<'_> {
        fn advance_to(&mut self, target: Tick, budget: usize) -> Result<Frontier> {
            self.inner.advance_to(target, budget)
        }
    }

    // Tick 1: B3 queues the agency's two intents; the advance completes them; at B4 status is unavailable for
    // op:1:0, which stays owed, while op:1:1's final receipt is delivered. B6 then routes the two requests, whose
    // results are due at the next tick's B4 (NEXUS §11, §12.3).
    let held_op = "op:1:0".to_string();
    let delivered_op = "op:1:1".to_string();
    let held_req = "sess:i3c:request:req:x".to_string();
    let mut flaky = Flaky {
        inner: &mut world,
        fail: BTreeMap::from([(held_op.clone(), 1)]),
        asked: std::cell::RefCell::new(Vec::new()),
    };
    let rep = comp
        .step_tick(
            &mut flaky,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            1,
            100,
        )
        .unwrap();
    let owed = |comp: &Composition| {
        comp.checkpoint()
            .get("payload")
            .and_then(|p| p.get("pending_outcomes"))
            .and_then(Value::as_list)
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    assert!(
        rep.final_receipts
            .iter()
            .any(|r| r.operation_id == delivered_op),
        "final={:?} asked={:?}",
        rep.final_receipts,
        flaky.asked.borrow()
    );
    assert!(
        flaky.asked.borrow().iter().any(|o| o == &held_op),
        "the held one was asked"
    );
    assert_eq!(
        owed(&comp),
        vec![held_op.clone()],
        "the held receipt stays owed, the delivered one does not"
    );
    assert_eq!(
        outstanding_of(&comp),
        vec![("req:x".to_string(), false), ("req:y".to_string(), false)]
    );
    assert_eq!(
        rep.narrative_epoch
            .as_ref()
            .and_then(|e| e.get("events_processed"))
            .and_then(Value::as_int),
        Some(2),
        "the narrative ran its epoch"
    );
    drop(flaky);

    // Tick 2: status is unavailable for the held receipt and for req:x; req:y's answer is delivered; both held
    // ones stay owed and the tick completes.
    narrative.requests.clear();
    let mut flaky = Flaky {
        inner: &mut world,
        fail: BTreeMap::from([(held_op.clone(), 1), (held_req.clone(), 1)]),
        asked: std::cell::RefCell::new(Vec::new()),
    };
    let rep = comp
        .step_tick(
            &mut flaky,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            2,
            100,
        )
        .unwrap();
    assert!(
        !rep.final_receipts.iter().any(|r| r.operation_id == held_op),
        "{:?}",
        rep.final_receipts
    );
    assert!(
        rep.routed_requests
            .iter()
            .any(
                |r| r.get("request_id").and_then(Value::as_str) == Some("req:y")
                    && r.get("status").and_then(Value::as_str) == Some("completed")
            ),
        "{:?}",
        rep.routed_requests
    );
    assert!(
        flaky.asked.borrow().iter().any(|o| o == &held_op)
            && flaky.asked.borrow().iter().any(|o| o == &held_req),
        "{:?}",
        flaky.asked.borrow()
    );
    assert_eq!(owed(&comp), vec![held_op.clone()], "{:?}", owed(&comp));
    assert_eq!(outstanding_of(&comp), vec![("req:x".to_string(), false)]);
    drop(flaky);

    // Tick 3: status is back (the plain world): the held receipt and the held answer are delivered exactly once,
    // and nothing else is delivered twice.
    narrative.requests.clear();
    let rep = comp
        .step_tick(
            &mut world,
            Some(&mut agency),
            Some(&mut narrative),
            &obs,
            3,
            100,
        )
        .unwrap();
    assert_eq!(
        rep.final_receipts
            .iter()
            .filter(|r| r.operation_id == held_op)
            .count(),
        1,
        "{:?}",
        rep.final_receipts
    );
    assert!(
        !rep.final_receipts
            .iter()
            .any(|r| r.operation_id == delivered_op),
        "not twice: {:?}",
        rep.final_receipts
    );
    assert!(
        rep.routed_requests
            .iter()
            .any(
                |r| r.get("request_id").and_then(Value::as_str) == Some("req:x")
                    && r.get("status").and_then(Value::as_str) == Some("completed")
            ),
        "{:?}",
        rep.routed_requests
    );
    assert!(owed(&comp).is_empty(), "{:?}", owed(&comp));
    assert!(
        outstanding_of(&comp).is_empty(),
        "{:?}",
        outstanding_of(&comp)
    );
    let journal = journal_page(&comp, nexus::journal::COORDINATOR, 0);
    use nexus::coordinator::event as ev;
    assert_eq!(
        journal
            .iter()
            .filter(|e| e.event_type == ev::RECEIPT_DELIVERED
                && e.payload.get("operation_id").and_then(Value::as_str) == Some(held_op.as_str()))
            .count(),
        1,
        "delivered once"
    );
    assert_eq!(
        journal
            .iter()
            .filter(|e| e.event_type == ev::RECEIPT_DELIVERED
                && e.payload.get("operation_id").and_then(Value::as_str)
                    == Some(delivered_op.as_str()))
            .count(),
        1,
        "delivered once (tick 1)"
    );
    assert_eq!(
        journal
            .iter()
            .filter(|e| e.event_type == ev::REQUEST_ANSWERED
                && e.payload.get("request_id").and_then(Value::as_str) == Some("req:x"))
            .count(),
        1,
        "answered once"
    );
    assert_eq!(
        journal
            .iter()
            .filter(|e| e.event_type == ev::REQUEST_ANSWERED
                && e.payload.get("request_id").and_then(Value::as_str) == Some("req:y"))
            .count(),
        1,
        "answered once (tick 2)"
    );
    // Applied as progress once at B3 (queued) and as the outcome once at B4 (completed): never twice as the outcome.
    assert_eq!(
        agency
            .outcomes
            .iter()
            .filter(|(op, st)| op == &held_op && *st == Status::Completed)
            .count(),
        1,
        "the final outcome applied once: {:?}",
        agency.outcomes
    );
    assert_eq!(
        agency
            .outcomes
            .iter()
            .filter(|(op, st)| op == &held_op && *st == Status::Queued)
            .count(),
        1,
        "{:?}",
        agency.outcomes
    );
    // Every committed effect happened once.
    for corr in [
        "op:1:0",
        "op:1:1",
        "sess:i3c:request:req:x",
        "sess:i3c:request:req:y",
    ] {
        assert_eq!(
            world
                .events
                .iter()
                .filter(|e| e.correlation_id.as_deref() == Some(corr))
                .count(),
            1,
            "{corr} committed once"
        );
    }
}
// -------------------------------------------------------------------------- INT-03.T5: bounded queues

#[test]
fn int_03_t5_max_queue_depth_applies_backpressure_without_loss_or_reordering_across_a_checkpoint_restore(
) {
    // INT-03.T5: "Bounded queues carry deferred events and observations without silent loss, reordering or
    // unauthorized disclosure. Restored queues have the same delivery semantics." NEXUS §20: "Configure maximum
    // queue size ... Apply backpressure before hard limits. Preserve mandatory receipts and committed outcomes.";
    // §11: "Bound immediate reaction queues; retain continuation state when the budget is exhausted." I-20:
    // "Backpressure preserves mandatory outcomes."
    //
    // The composition's queues are the work it holds between barriers: the intents deferred at B3 (queue depth
    // reached), the final receipts owed to the agency, and the narrative requests outstanding at the world. Beyond
    // `max_queue_depth` an intent is deferred, not submitted and not refused: it waits in order and is submitted at
    // the first later B3 with room. Nothing is dropped, nothing is reordered, the agency is told nothing false, and a
    // checkpoint taken with a full queue restores to the same queue.
    let slots = full_slots();
    let obs = Observer::unrestricted("coord");
    let mut world = ExternalWorld::new("ext:world");
    // The world queues every intent and completes them only two advances later, so receipts pile up as owed.
    world.queue_then_complete = true;
    world.completes_after = 3;
    let mut comp = Composition::new("sess:q", &slots, &[&world]).unwrap();
    comp.coordinator.limits.max_queue_depth = 2;
    comp.coordinator.limits.max_in_flight = 64;
    // Hard capacity bound for the deferred buffer is configured to 12 to exercise multi-tick backpressure
    // drain without hitting the hard refusal threshold (tested separately in `int_03_t5_deferred_intents_hard_bound_*`).
    comp.set_max_deferred_intents(12);
    assert_eq!(comp.queue_depth(), 0);

    // Tick 1: the agency offers three intents; the world takes two (depth 2), the third is deferred in order.
    struct ThreeAgency {
        per_tick: usize,
        deferred_outcomes: Vec<(String, Status)>,
    }
    impl DecisionCollector for ThreeAgency {
        fn collect_decisions(
            &mut self,
            tx_id: &str,
            tick: Tick,
            _world: &dyn Provider,
            _observer: &Observer,
            _budget: usize,
        ) -> Result<Vec<Intent>> {
            Ok((0..self.per_tick)
                .map(|n| act(&format!("op:{tx_id}:{n}"), "actor:1", None).with_effective_tick(tick))
                .collect())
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
        fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
            self.deferred_outcomes
                .push((receipt.operation_id.clone(), receipt.status));
            Ok(())
        }
    }
    // `act` has no effective tick; give it one.
    trait WithTick {
        fn with_effective_tick(self, tick: Tick) -> Intent;
    }
    impl WithTick for Intent {
        fn with_effective_tick(mut self, tick: Tick) -> Intent {
            self.effective_tick = Some(tick);
            self
        }
    }
    let mut agency = ThreeAgency {
        per_tick: 3,
        deferred_outcomes: Vec::new(),
    };
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap();
    assert_eq!(
        rep.submitted_receipts.len(),
        3,
        "every intent has a receipt: two queued by the world, one the composition holds"
    );
    assert_eq!(
        rep.submitted_receipts
            .iter()
            .filter(|r| r.status == Status::Queued)
            .count(),
        2,
        "{:?}",
        rep.submitted_receipts
    );
    let held = rep
        .submitted_receipts
        .iter()
        .find(|r| r.status != Status::Queued)
        .unwrap();
    assert_eq!(
        (held.status, held.code),
        (Status::Reconciling, Some(ErrorCode::WorkLimitReached)),
        "the third is held over, not refused: {held:?}"
    );
    assert_eq!(world.submitted.len(), 2, "the world saw two");
    assert_eq!(
        comp.deferred_intents()
            .iter()
            .map(|i| i.operation_id.as_str())
            .collect::<Vec<_>>(),
        vec!["op:sess:q:tx:1:2"],
        "in order"
    );
    assert_eq!(
        comp.queue_depth(),
        2,
        "two owed receipts bound the queue; the held intent waits behind them"
    );
    // The agency is told the held one is held (a Reconciling receipt: progress, not an outcome), never that it failed.
    assert_eq!(
        agency
            .deferred_outcomes
            .iter()
            .filter(|(op, st)| op == "op:sess:q:tx:1:2" && *st == Status::Reconciling)
            .count(),
        1,
        "{:?}",
        agency.deferred_outcomes
    );
    assert!(
        agency
            .deferred_outcomes
            .iter()
            .all(|(op, st)| op != "op:sess:q:tx:1:2" || *st == Status::Reconciling),
        "{:?}",
        agency.deferred_outcomes
    );

    // Tick 2: nothing completed (completes_after = 3), so the depth is still 2: the held intent stays held and the
    // new three are held behind it, in order. Nothing is lost.
    comp.step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
        .unwrap();
    assert_eq!(world.submitted.len(), 2, "the world saw nothing new");
    assert_eq!(
        comp.deferred_intents().len(),
        4,
        "{:?}",
        comp.deferred_intents()
    );
    assert_eq!(
        comp.deferred_intents()[0].operation_id,
        "op:sess:q:tx:1:2",
        "first in, first out"
    );

    // A checkpoint with a full queue restores to the same queue, and the restored composition delivers identically.
    let cp = comp.checkpoint();
    assert_eq!(
        cp.get("payload")
            .and_then(|p| p.get("deferred_intents"))
            .and_then(Value::as_list)
            .unwrap()
            .len(),
        4
    );
    let mut world_r = world.clone();
    let mut comp_r = Composition::new("sess:q", &slots, &[&world_r]).unwrap();
    comp_r.restore(&cp).unwrap();
    assert_eq!(
        comp_r.coordinator.limits.max_queue_depth, 2,
        "the limit is configuration, kept"
    );
    assert_eq!(
        comp_r.deferred_intents(),
        comp.deferred_intents(),
        "the queue comes back whole and in order"
    );
    assert_eq!(comp_r.queue_depth(), 2, "as the live one");
    assert_eq!(comp.queue_depth(), 2);

    // Tick 3: the world completes tick 1's two at its advance and B4 delivers their final receipts, freeing depth
    // only after this tick's B3 (B3 precedes B4), so at this tick's B3 the queue is still at its bound and the three
    // new intents wait behind the four held. The same on the restored composition.
    let mut agency_r = ThreeAgency {
        per_tick: 3,
        deferred_outcomes: Vec::new(),
    };
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 3, 100)
        .unwrap();
    let rep_r = comp_r
        .step_tick(&mut world_r, Some(&mut agency_r), None, &obs, 3, 100)
        .unwrap();
    assert_eq!(
        rep.final_receipts.len(),
        2,
        "tick 1's two are final now: {:?}",
        rep.final_receipts
    );
    assert_eq!(
        rep.submitted_receipts
            .iter()
            .filter(|r| r.status == Status::Queued)
            .count(),
        0,
        "nothing taken at this B3: {:?}",
        rep.submitted_receipts
    );
    assert_eq!(
        rep_r.submitted_receipts, rep.submitted_receipts,
        "restored: the same"
    );
    assert_eq!(comp_r.deferred_intents(), comp.deferred_intents());
    assert_eq!(
        comp.deferred_intents().len(),
        7,
        "{:?}",
        comp.deferred_intents()
    );
    assert_eq!(
        comp.deferred_intents()[0].operation_id,
        "op:sess:q:tx:1:2",
        "still first in, first out"
    );
    assert_eq!(
        comp.queue_depth(),
        0,
        "the two finals freed; tick 3's three are held behind the four"
    );
    assert_eq!(
        world
            .submitted
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>(),
        world_r
            .submitted
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
    );
    // Tick 4: the two finals freed room at B4, so at B3 the queue takes two, the oldest held first, in order; the
    // other five held and tick 4's three wait behind them. The same on the restored composition.
    let rep = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 4, 100)
        .unwrap();
    let rep_r = comp_r
        .step_tick(&mut world_r, Some(&mut agency_r), None, &obs, 4, 100)
        .unwrap();
    assert_eq!(
        rep.submitted_receipts
            .iter()
            .filter(|r| r.status == Status::Queued)
            .count(),
        2,
        "{:?}",
        rep.submitted_receipts
    );
    let taken: Vec<String> = world
        .asked_since(2)
        .iter()
        .map(|i| i.operation_id.clone())
        .collect();
    assert_eq!(
        taken,
        vec!["op:sess:q:tx:1:2", "op:sess:q:tx:2:0"],
        "the oldest held first: {taken:?}"
    );
    assert_eq!(
        rep_r.submitted_receipts, rep.submitted_receipts,
        "restored: the same"
    );
    assert_eq!(
        comp.deferred_intents()
            .iter()
            .map(|i| i.operation_id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "op:sess:q:tx:2:1",
            "op:sess:q:tx:2:2",
            "op:sess:q:tx:3:0",
            "op:sess:q:tx:3:1",
            "op:sess:q:tx:3:2",
            "op:sess:q:tx:4:0",
            "op:sess:q:tx:4:1",
            "op:sess:q:tx:4:2"
        ],
        "{:?}",
        comp.deferred_intents()
    );
    // The queue is bounded, not a sink: under three intents a tick against two owed, it grows without loss. From
    // tick 5 the agency offers one a tick and the world answers within its tick (completes_after 1), input the bound
    // can carry: as the world answers, the queue drains, and every intent of every tick is committed exactly once,
    // in order (no loss, no reordering).
    agency.per_tick = 1;
    agency_r.per_tick = 1;
    world.completes_after = 1;
    world_r.completes_after = 1;
    for tick in 5..=40 {
        let _ = comp
            .step_tick(&mut world, Some(&mut agency), None, &obs, tick, 100)
            .unwrap();
        let _ = comp_r
            .step_tick(&mut world_r, Some(&mut agency_r), None, &obs, tick, 100)
            .unwrap();
    }
    assert!(comp.deferred_intents().is_empty() && comp_r.deferred_intents().is_empty());
    assert_eq!(comp.queue_depth(), 0);
    let ids = |w: &ExternalWorld| {
        w.events
            .iter()
            .filter(|e| {
                e.correlation_id
                    .as_deref()
                    .is_some_and(|c| c.starts_with("op:"))
            })
            .map(|e| e.correlation_id.clone().unwrap())
            .collect::<Vec<_>>()
    };
    let (a, b) = (ids(&world), ids(&world_r));
    assert_eq!(a, b, "the same committed sequence on both");
    let expected: Vec<String> = (1..=4)
        .flat_map(|t| (0..3).map(move |n| format!("op:sess:q:tx:{t}:{n}")))
        .chain((5..=40).map(|t| format!("op:sess:q:tx:{t}:0")))
        .collect();
    assert_eq!(
        a.len(),
        expected.len(),
        "every intent, once each: {}",
        a.len()
    );
    assert_eq!(
        a.iter().collect::<std::collections::BTreeSet<_>>().len(),
        expected.len()
    );
    // In order: every intent of tick 1 before every intent of tick 2, and so on, each in its collection order.
    assert_eq!(a, expected);
    // A malformed deferred queue in a checkpoint is refused atomically.
    let mut bad = comp.checkpoint();
    if let Value::Map(top) = &mut bad {
        if let Some(Value::Map(payload)) = top.get_mut("payload") {
            payload.insert("deferred_intents".into(), Value::from("not-a-list"));
        }
    }
    if let Value::Map(top) = &mut bad {
        let h = nexus::json::hash(top.get("payload").unwrap());
        top.insert("state_hash".into(), h.into());
    }
    let mut fresh =
        Composition::new("sess:q", &slots, &[&ExternalWorld::new("ext:world")]).unwrap();
    assert_eq!(
        fresh.restore(&bad).unwrap_err().code,
        ErrorCode::InvalidSchema
    );
}

#[test]
fn int_03_t1_b3_pre_commit_abort_rolls_back_deferred_intents_and_intent_traces_without_cancelling_held_receipts(
) {
    // INT-03.T1 / INT-03.T5: "A failure before world commit aborts provisional agency effects, preserves the old
    // authoritative frontier and permits a safe retry." NEXUS §11, I-08.
    // Every pre-commit B3 abort (world.submit error, world.advance_to short-stop, overshoot, and provider error)
    // must preserve previously deferred intents intact, drop aborted provisional B2 intents from deferred_intents
    // and intent_traces, and never call world.cancel for synthetic Reconciling hold receipts.
    struct BurstAgency {
        per_tick: usize,
        aborted: Vec<String>,
    }
    impl DecisionCollector for BurstAgency {
        fn collect_decisions(
            &mut self,
            tx_id: &str,
            tick: Tick,
            _world: &dyn Provider,
            _observer: &Observer,
            _budget: usize,
        ) -> Result<Vec<Intent>> {
            Ok((0..self.per_tick)
                .map(|n| {
                    Intent {
                        operation_id: format!("op:{tx_id}:{n}"),
                        issuer_id: "agency:1".into(),
                        actor_ref: None,
                        action_type: "example:act".into(),
                        schema_version: 1,
                        effective_tick: Some(tick),
                        expected_revisions: BTreeMap::new(),
                        execution_epoch: None,
                        parameters: Value::map([("n", (n as i64).into())]),
                    }
                    .with_correlation(format!("corr:{tx_id}:{n}"))
                    .with_causation(vec![format!("ev:{tx_id}:{n}")])
                })
                .collect())
        }
        fn commit_decisions(&mut self, _tx_id: &str) -> Result<()> {
            Ok(())
        }
        fn abort_decisions(&mut self, tx_id: &str) -> Result<()> {
            self.aborted.push(tx_id.into());
            Ok(())
        }
        fn observe_events(&mut self, _events: &[nexus::Shared<Event>]) -> Result<()> {
            Ok(())
        }
        fn apply_outcome(&mut self, _receipt: &Receipt) -> Result<()> {
            Ok(())
        }
    }

    let slots = full_slots();
    let obs = Observer::unrestricted("coord");
    let trace_keys = |comp: &Composition| -> Vec<String> {
        comp.checkpoint()
            .get("payload")
            .and_then(|p| p.get("intent_traces"))
            .and_then(Value::as_map)
            .map(|m| m.keys().map(|k| k.to_string()).collect())
            .unwrap_or_default()
    };

    // Baseline: Tick 1 saturates max_queue_depth = 2 (2 queued in world, 1 held in deferred_intents).
    let setup_saturated = |completes_after: u32| {
        let mut world = ExternalWorld::new("ext:world");
        world.queue_then_complete = true;
        world.completes_after = completes_after;
        let mut comp = Composition::new("sess:t1", &slots, &[&world]).unwrap();
        comp.coordinator.limits.max_queue_depth = 2;
        comp.coordinator.limits.max_in_flight = 64;
        let mut agency = BurstAgency {
            per_tick: 3,
            aborted: Vec::new(),
        };
        comp.step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
            .unwrap();
        assert_eq!(comp.queue_depth(), 2);
        assert_eq!(
            comp.deferred_intents()
                .iter()
                .map(|i| i.operation_id.as_str())
                .collect::<Vec<_>>(),
            vec!["op:sess:t1:tx:1:2"]
        );
        (world, comp, agency)
    };

    // Case 1: world.advance_to failure / short-stop / overshoot while max_queue_depth is saturated.
    for (label, target, expected_code, arm) in [
        (
            "advance_err",
            2_i64,
            ErrorCode::PreconditionFailed,
            Box::new(|w: &mut ExternalWorld| w.fail_on_tick = Some(2))
                as Box<dyn FnOnce(&mut ExternalWorld)>,
        ),
        (
            "advance_short_stop",
            3_i64,
            ErrorCode::WorkLimitReached,
            Box::new(|w: &mut ExternalWorld| w.max_ticks_per_advance = Some(1)),
        ),
        (
            "advance_overshoot",
            2_i64,
            ErrorCode::InvalidTransition,
            Box::new(|w: &mut ExternalWorld| w.overshoot_by = 2),
        ),
    ] {
        let (mut world, mut comp, mut agency) = setup_saturated(3);
        let traces_before = trace_keys(&comp);
        let deferred_before = comp.deferred_intents();
        arm(&mut world);
        let err = comp
            .step_tick(&mut world, Some(&mut agency), None, &obs, target, 100)
            .expect_err(&format!("{label}: tick must fail pre-commit"));
        assert_eq!(err.code, expected_code, "{label}: {err:?}");
        assert_eq!(
            comp.deferred_intents(),
            deferred_before,
            "{label}: previously deferred intents must survive and aborted provisional intents must be absent"
        );
        assert_eq!(
            trace_keys(&comp),
            traces_before,
            "{label}: aborted provisional intent_traces must not leak"
        );
        assert!(
            world.cancelled.is_empty(),
            "{label}: world.cancel must never be called for synthetic Reconciling hold receipts: {:?}",
            world.cancelled
        );
        assert_eq!(
            agency.aborted,
            vec!["sess:t1:tx:2"],
            "{label}: provisional agency decisions aborted"
        );
    }

    // Case 2: world.submit failure after taking the previously deferred intent while a new provisional intent
    // would be held (max_queue_depth = 2, depth_before = 1 so 1st submitted ok, 2nd fails submit).
    let (mut world, mut comp, mut agency) = setup_saturated(2);
    // Tick 2 completes tick 1's 2 queued ops at B4 ONLY AFTER B3; instead use depth 1 with 1 deferred:
    // Setup a clean depth=1 + 1 deferred scenario where submit #2 fails while intent #3 would be held.
    let mut world2 = ExternalWorld::new("ext:world");
    world2.queue_then_complete = true;
    world2.completes_after = 3;
    let mut comp2 = Composition::new("sess:t1sub", &slots, &[&world2]).unwrap();
    comp2.coordinator.limits.max_queue_depth = 2;
    let mut ag2 = BurstAgency {
        per_tick: 3,
        aborted: Vec::new(),
    };
    comp2
        .step_tick(&mut world2, Some(&mut ag2), None, &obs, 1, 100)
        .unwrap();
    // Now raise max_queue_depth to 3 so at tick 2: deferred op:tx:1:2 is submitted (ok, taken_now=1 -> depth=3),
    // wait: instead set max_queue_depth = 4, fail_submit_at = 4 (tick 1 did 2 submits -> tick 2 submits op:tx:1:2 (#3)
    // and op:tx:2:0 (#4 -> FAILS!)).
    comp2.coordinator.limits.max_queue_depth = 4;
    let deferred_before = comp2.deferred_intents();
    let traces_before = trace_keys(&comp2);
    world2.fail_submit_at = Some(4);
    let err = comp2
        .step_tick(&mut world2, Some(&mut ag2), None, &obs, 2, 100)
        .expect_err("submit #4 must fail pre-commit");
    assert_eq!(err.code, ErrorCode::ProviderUnavailable);
    assert_eq!(
        comp2.deferred_intents(),
        deferred_before,
        "world.submit pre-commit abort must restore previously deferred intent op:sess:t1sub:tx:1:2"
    );
    assert_eq!(
        trace_keys(&comp2),
        traces_before,
        "world.submit pre-commit abort must not leak provisional intent traces"
    );
    assert_eq!(
        world2.cancelled.len(),
        1,
        "only the actually submitted intent op:sess:t1sub:tx:1:2 is cancelled: {:?}",
        world2.cancelled
    );
    assert_eq!(world2.cancelled[0].0, "op:sess:t1sub:tx:1:2");

    // Safe retry after clearing fault succeeds and commits the deferred intent cleanly.
    world2.fail_submit_at = None;
    world2.completes_after = 1;
    ag2.per_tick = 1;
    comp2
        .step_tick(&mut world2, Some(&mut ag2), None, &obs, 2, 100)
        .unwrap();
    assert!(comp2.deferred_intents().is_empty());
    assert!(world2
        .events
        .iter()
        .any(|e| e.correlation_id.as_deref() == Some("op:sess:t1sub:tx:1:2")));
    let _ = (&mut world, &mut comp, &mut agency);
}

#[test]
fn int_03_t5_deferred_intents_hard_bound_and_b6_backpressure_survive_restore() {
    // INT-03.T5 (NEXUS §20, I-20):
    // 1. `deferred_intents` has a hard capacity bound (defaulting to `max_queue_depth`): excess intents beyond the
    //    hard bound are refused with `WorkLimitReached` without dropping already-accepted or already-held entries,
    //    and both bound and queue survive checkpoint/restore.
    // 2. B6 narrative routing enforces `max_queue_depth` backpressure: when `queue_depth() >= max_queue_depth`,
    //    narrative requests are held as deferred (`outcome: "deferred"`, `reason: "WORK_LIMIT_REACHED"`) without
    //    calling `world.submit` or dropping them, and route in order once room opens (also across restore).
    struct CountingBurstAgency {
        per_tick: usize,
        outcomes: Vec<(String, Status, Option<ErrorCode>)>,
    }
    impl DecisionCollector for CountingBurstAgency {
        fn collect_decisions(
            &mut self,
            tx_id: &str,
            tick: Tick,
            _world: &dyn Provider,
            _observer: &Observer,
            _budget: usize,
        ) -> Result<Vec<Intent>> {
            Ok((0..self.per_tick)
                .map(|n| Intent {
                    operation_id: format!("op:{tx_id}:{n}"),
                    issuer_id: "agency:1".into(),
                    actor_ref: None,
                    action_type: "example:act".into(),
                    schema_version: 1,
                    effective_tick: Some(tick),
                    expected_revisions: BTreeMap::new(),
                    execution_epoch: None,
                    parameters: Value::map([("n", (n as i64).into())]),
                })
                .collect())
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
        fn apply_outcome(&mut self, receipt: &Receipt) -> Result<()> {
            self.outcomes
                .push((receipt.operation_id.clone(), receipt.status, receipt.code));
            Ok(())
        }
    }

    let slots = full_slots();
    let obs = Observer::unrestricted("coord");

    // Part 1: Hard capacity bound on deferred_intents (default = max_queue_depth = 2).
    let mut world = ExternalWorld::new("ext:world");
    world.queue_then_complete = true;
    world.completes_after = 3;
    let mut comp = Composition::new("sess:hb", &slots, &[&world]).unwrap();
    comp.coordinator.limits.max_queue_depth = 2;
    comp.coordinator.limits.max_in_flight = 64;
    let mut agency = CountingBurstAgency {
        per_tick: 4,
        outcomes: Vec::new(),
    };
    // Tick 1: 4 intents arrive; 2 submitted (queue_depth=2), 2 held (deferred_intents reaches hard bound 2).
    let rep1 = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 1, 100)
        .unwrap();
    assert_eq!(comp.queue_depth(), 2);
    assert_eq!(comp.deferred_intents().len(), 2);
    assert_eq!(
        rep1.submitted_receipts
            .iter()
            .filter(|r| r.status == Status::Reconciling && r.code == Some(ErrorCode::WorkLimitReached))
            .count(),
        2
    );

    // Tick 2: queue_depth is still 2 and deferred_intents is ALREADY at hard bound 2.
    // All 4 new intents MUST be refused Rejected(WorkLimitReached), and the 2 held intents MUST stay intact!
    let rep2 = comp
        .step_tick(&mut world, Some(&mut agency), None, &obs, 2, 100)
        .unwrap();
    assert_eq!(
        comp.deferred_intents()
            .iter()
            .map(|i| i.operation_id.as_str())
            .collect::<Vec<_>>(),
        vec!["op:sess:hb:tx:1:2", "op:sess:hb:tx:1:3"],
        "already-held intents must never be dropped or overwritten when hard bound is reached"
    );
    let refused_t2: Vec<&str> = rep2
        .submitted_receipts
        .iter()
        .filter(|r| r.status == Status::Rejected && r.code == Some(ErrorCode::WorkLimitReached))
        .map(|r| r.operation_id.as_str())
        .collect();
    assert_eq!(
        refused_t2,
        vec![
            "op:sess:hb:tx:2:0",
            "op:sess:hb:tx:2:1",
            "op:sess:hb:tx:2:2",
            "op:sess:hb:tx:2:3"
        ],
        "excess beyond hard bound must be explicitly refused with WorkLimitReached: {:?}",
        rep2.submitted_receipts
    );

    // Checkpoint & restore preserve bounded queue and drain identically.
    let cp = comp.checkpoint();
    let mut world_r = world.clone();
    let mut comp_r = Composition::new("sess:hb", &slots, &[&world_r]).unwrap();
    comp_r.restore(&cp).unwrap();
    assert_eq!(comp_r.deferred_intents(), comp.deferred_intents());
    agency.per_tick = 0;
    let mut agency_r = CountingBurstAgency {
        per_tick: 0,
        outcomes: Vec::new(),
    };
    world.completes_after = 1;
    world_r.completes_after = 1;
    for t in 3..=6 {
        comp.step_tick(&mut world, Some(&mut agency), None, &obs, t, 100)
            .unwrap();
        comp_r
            .step_tick(&mut world_r, Some(&mut agency_r), None, &obs, t, 100)
            .unwrap();
    }
    assert!(comp.deferred_intents().is_empty() && comp_r.deferred_intents().is_empty());
    assert_eq!(world.events, world_r.events);
    let committed_ops: Vec<&str> = world
        .events
        .iter()
        .filter_map(|e| e.correlation_id.as_deref())
        .collect();
    assert_eq!(
        committed_ops,
        vec![
            "op:sess:hb:tx:1:0",
            "op:sess:hb:tx:1:1",
            "op:sess:hb:tx:1:2",
            "op:sess:hb:tx:1:3"
        ],
        "all 4 accepted/held intents committed once in FIFO order; none of the 4 refused intents committed"
    );

    // Part 2: B6 enforces max_queue_depth backpressure (without exceeding max_queue_depth or losing requests).
    struct SimpleOutboxNar {
        open: Vec<Value>,
        results: Vec<(String, Value)>,
    }
    impl NarrativeRunner for SimpleOutboxNar {
        fn run_epoch(&mut self, _: &dyn Provider, _: &Observer, _: usize) -> Result<Value> {
            Ok(Value::Null)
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
            if input_type == nexus::contract::INPUT_RECORD_TASK_RESULT {
                if let Some(rid) = payload.get("request_id").and_then(Value::as_str) {
                    self.open.retain(|r| {
                        r.get("request_id").and_then(Value::as_str) != Some(rid)
                    });
                }
                self.results.push((op_id.into(), payload));
            }
            Ok(Receipt::new(op_id, Status::Completed))
        }
    }

    let mut b6_world = ExternalWorld::new("ext:world");
    b6_world.queue_then_complete = true;
    b6_world.completes_after = 2;
    let mut b6_comp = Composition::new("sess:b6q", &slots, &[&b6_world]).unwrap();
    b6_comp.coordinator.limits.max_queue_depth = 1;
    b6_comp.coordinator.limits.max_in_flight = 64;
    let mk_req = |id: &str| {
        Value::map([
            ("request_id", id.into()),
            ("target_adapter", "world".into()),
            ("action_type", "example:narrow".into()),
            ("parameters", Value::Map(BTreeMap::new().into())),
        ])
    };
    let mut nar = SimpleOutboxNar {
        open: vec![mk_req("req:n1"), mk_req("req:n2"), mk_req("req:n3")],
        results: Vec::new(),
    };

    // Tick 1: max_queue_depth = 1 -> only req:n1 is submitted to world; req:n2 and req:n3 are held deferred.
    let r1 = b6_comp
        .step_tick(&mut b6_world, None, Some(&mut nar), &obs, 1, 100)
        .unwrap();
    assert_eq!(
        b6_comp.queue_depth(),
        1,
        "B6 must never exceed max_queue_depth=1"
    );
    assert_eq!(
        b6_world.submitted.len(),
        1,
        "only req:n1 submitted at tick 1"
    );
    for id in ["req:n2", "req:n3"] {
        let entry = r1
            .routed_requests
            .iter()
            .find(|r| r.get("request_id").and_then(Value::as_str) == Some(id))
            .expect("deferred entry present");
        assert_eq!(
            (
                entry.get("outcome").and_then(Value::as_str),
                entry.get("reason").and_then(Value::as_str)
            ),
            (Some("deferred"), Some("WORK_LIMIT_REACHED")),
            "{id}: {entry:?}"
        );
    }

    // Save/restore mid-backpressure: restored composition keeps max_queue_depth=1 and drains identically.
    let cp_b6 = b6_comp.checkpoint();
    let mut b6_world_r = b6_world.clone();
    let mut b6_comp_r = Composition::new("sess:b6q", &slots, &[&b6_world_r]).unwrap();
    b6_comp_r.restore(&cp_b6).unwrap();
    let mut nar_r = SimpleOutboxNar {
        open: nar.open.clone(),
        results: nar.results.clone(),
    };
    for t in 2..=8 {
        b6_comp
            .step_tick(&mut b6_world, None, Some(&mut nar), &obs, t, 100)
            .unwrap();
        b6_comp_r
            .step_tick(&mut b6_world_r, None, Some(&mut nar_r), &obs, t, 100)
            .unwrap();
        assert!(b6_comp.queue_depth() <= 1 && b6_comp_r.queue_depth() <= 1);
    }
    assert!(nar.open.is_empty() && nar_r.open.is_empty());
    assert_eq!(b6_world.submitted.len(), 3);
    assert_eq!(b6_world_r.submitted.len(), 3);
    assert_eq!(
        nar.results
            .iter()
            .map(|(op, _)| op.as_str())
            .collect::<Vec<_>>(),
        vec![
            "sess:b6q:request:req:n1:result",
            "sess:b6q:request:req:n2:result",
            "sess:b6q:request:req:n3:result"
        ]
    );
    assert_eq!(nar.results, nar_r.results);
}

#[test]
fn int_03_t2_t3_b4_reconciling_unknown_reference_preserves_outstanding_requests_and_b6_duplicate_conflict_refuses_without_reconciling(
) {
    // INT-03.T2 & INT-03.T3:
    // 1. In B4 `Err(UnknownReference) && reconciling`, a `submit_narrative_input` fault must NOT drop the failed
    //    request or remaining outstanding requests and must NOT clear `in_flight` prematurely; retry delivers each
    //    outcome once with zero duplicate commits and emits `event::REQUEST_ANSWERED`.
    // 2. In B6 `world.submit` `Err(DuplicateConflict)` (a definite permanent refusal), NEXUS must NOT call
    //    `world.status` to reconcile it into an accepted/outstanding request even when `operation_id` already exists
    //    in the world's receipt store.
    use nexus::coordinator::event as ev;

    struct ReconcileFaultWorld {
        tick: Tick,
        rev: u64,
        receipts: BTreeMap<String, Receipt>,
        queued: Vec<(Intent, Tick)>,
        submits: Vec<String>,
        status_calls: std::cell::RefCell<Vec<String>>,
        drop_submit_ops: BTreeSet<String>,
        fail_status_ops: std::cell::RefCell<BTreeSet<String>>,
        dup_conflict_ops: BTreeSet<String>,
    }
    impl ReconcileFaultWorld {
        fn new() -> Self {
            ReconcileFaultWorld {
                tick: 0,
                rev: 0,
                receipts: BTreeMap::new(),
                queued: Vec::new(),
                submits: Vec::new(),
                status_calls: std::cell::RefCell::new(Vec::new()),
                drop_submit_ops: BTreeSet::new(),
                fail_status_ops: std::cell::RefCell::new(BTreeSet::new()),
                dup_conflict_ops: BTreeSet::new(),
            }
        }
    }
    impl Provider for ReconcileFaultWorld {
        fn describe(&self) -> ServiceDescriptor {
            let mut d = ServiceDescriptor::new("ext:world", "mock_world", "0.1.0");
            d.authority_scopes = vec![family::ENTITIES.into(), family::FACTS.into(), family::HISTORY.into()];
            d.capabilities = BTreeSet::from([
                cap::STATE_QUERY.into(),
                cap::HISTORY_READ.into(),
                cap::ACTION_SUBMIT.into(),
                cap::ACTION_STATUS.into(),
            ]);
            d
        }
        fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
            Ok(Frontier {
                revision: Revision(format!("r{}", self.rev)),
                cursor: 0,
                tick: self.tick,
            })
        }
        fn query_at(&self, _: Option<&Frontier>, _: &Value, _: &Observer) -> Result<ProjectionPage> {
            Ok(ProjectionPage {
                frontier: self.get_frontier("world")?,
                items: Vec::new(),
            })
        }
        fn read_events(
            &self,
            _: &str,
            after: Cursor,
            _: Option<Cursor>,
            _: &nexus::EventFilter,
            _: &Observer,
            _: usize,
        ) -> Result<nexus::provider::EventPage> {
            Ok(nexus::provider::EventPage {
                events: Vec::new(),
                next_cursor: after,
                frontier: self.get_frontier("world")?,
            })
        }
        fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
            self.submits.push(intent.operation_id.clone());
            if self.dup_conflict_ops.contains(&intent.operation_id) {
                return Err(NexusError::new(
                    ErrorCode::DuplicateConflict,
                    "different payload for existing operation_id",
                ));
            }
            if self.drop_submit_ops.contains(&intent.operation_id) {
                return Err(NexusError::new(
                    ErrorCode::ProviderUnavailable,
                    "dropped before world received it",
                ));
            }
            let r = Receipt::new(&intent.operation_id, Status::Queued);
            self.receipts.insert(intent.operation_id.clone(), r.clone());
            self.queued.push((intent.clone(), self.tick + 2));
            Ok(r)
        }
        fn status(&self, operation_id: &str) -> Result<Receipt> {
            self.status_calls.borrow_mut().push(operation_id.into());
            if self.fail_status_ops.borrow().contains(operation_id) {
                return Err(NexusError::new(
                    ErrorCode::ProviderUnavailable,
                    "status temporarily unavailable",
                ));
            }
            self.receipts.get(operation_id).cloned().ok_or_else(|| {
                NexusError::new(ErrorCode::UnknownReference, format!("unknown {operation_id}"))
            })
        }
    }
    impl Advance for ReconcileFaultWorld {
        fn advance_to(&mut self, target: Tick, _budget: usize) -> Result<Frontier> {
            self.tick = target;
            self.rev += 1;
            let mut still = Vec::new();
            for (intent, due) in std::mem::take(&mut self.queued) {
                if self.tick >= due {
                    self.receipts.insert(
                        intent.operation_id.clone(),
                        Receipt::new(&intent.operation_id, Status::Completed),
                    );
                } else {
                    still.push((intent, due));
                }
            }
            self.queued = still;
            self.get_frontier("world")
        }
    }

    struct FaultyResultNar {
        open: Vec<Value>,
        fail_result_once: bool,
        results: Vec<(String, Value)>,
    }
    impl NarrativeRunner for FaultyResultNar {
        fn run_epoch(&mut self, _: &dyn Provider, _: &Observer, _: usize) -> Result<Value> {
            Ok(Value::Null)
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
            if input_type == nexus::contract::INPUT_RECORD_TASK_RESULT {
                if self.fail_result_once {
                    self.fail_result_once = false;
                    return Err(NexusError::new(
                        ErrorCode::ProviderUnavailable,
                        "injected B4 narrative input failure",
                    ));
                }
                if let Some(rid) = payload.get("request_id").and_then(Value::as_str) {
                    self.open
                        .retain(|r| r.get("request_id").and_then(Value::as_str) != Some(rid));
                }
                self.results.push((op_id.into(), payload));
            }
            Ok(Receipt::new(op_id, Status::Completed))
        }
    }

    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");

    // Part 1: B4 UnknownReference && reconciling fault preserves BOTH requests and in_flight.
    let mut world = ReconcileFaultWorld::new();
    world
        .drop_submit_ops
        .insert("sess:recb4:request:req:lost".into());
    world
        .fail_status_ops
        .borrow_mut()
        .insert("sess:recb4:request:req:lost".into());
    let mut comp = Composition::new("sess:recb4", &slots, &[&world]).unwrap();
    let req = |id: &str, corr: &str| {
        Value::map([
            ("request_id", id.into()),
            ("target_adapter", "world".into()),
            ("action_type", "example:act".into()),
            ("correlation_id", corr.into()),
            ("parameters", Value::Map(BTreeMap::new().into())),
        ])
    };
    let mut nar = FaultyResultNar {
        open: vec![req("req:lost", "corr:lost"), req("req:keep", "corr:keep")],
        fail_result_once: false,
        results: Vec::new(),
    };
    // Tick 1: req:lost enters reconciling=true; req:keep is queued (completes at tick 3).
    comp.step_tick(&mut world, None, Some(&mut nar), &obs, 1, 100)
        .unwrap();
    assert_eq!(
        comp.checkpoint()
            .get("payload")
            .and_then(|p| p.get("outstanding_requests"))
            .and_then(Value::as_list)
            .unwrap()
            .len(),
        2
    );

    // Tick 2: world status is now available -> returns UnknownReference for req:lost; B4 narrative input fails ONCE!
    world.fail_status_ops.borrow_mut().clear();
    nar.fail_result_once = true;
    let err = comp
        .step_tick(&mut world, None, Some(&mut nar), &obs, 2, 100)
        .expect_err("B4 submit_narrative_input fault must fail tick 2");
    assert_eq!(err.code, ErrorCode::ProviderUnavailable);
    let out_after_fault: Vec<String> = comp
        .checkpoint()
        .get("payload")
        .and_then(|p| p.get("outstanding_requests"))
        .and_then(Value::as_list)
        .unwrap()
        .iter()
        .filter_map(|o| o.get("request_id").and_then(Value::as_str).map(str::to_string))
        .collect();
    assert_eq!(
        out_after_fault,
        vec!["req:lost".to_string(), "req:keep".to_string()],
        "B4 reconciling fault must preserve BOTH req:lost and req:keep in outstanding_requests"
    );
    let in_flight_len = |c: &Composition| {
        c.coordinator
            .to_value()
            .get("in_flight")
            .and_then(Value::as_list)
            .map_or(0, |l| l.len())
    };
    assert_eq!(
        in_flight_len(&comp),
        2,
        "in_flight must NOT be cleared before submit_narrative_input succeeds"
    );

    // Tick 3: retry succeeds; req:lost fails cleanly with correlation_id + REQUEST_ANSWERED, req:keep completes ONCE.
    comp.step_tick(&mut world, None, Some(&mut nar), &obs, 3, 100)
        .unwrap();
    assert_eq!(
        world
            .submits
            .iter()
            .filter(|op| *op == "sess:recb4:request:req:keep")
            .count(),
        1,
        "req:keep must never be re-submitted (zero duplicate commits)"
    );
    assert_eq!(
        world
            .submits
            .iter()
            .filter(|op| *op == "sess:recb4:request:req:lost")
            .count(),
        1,
        "req:lost must never be re-submitted"
    );
    assert_eq!(nar.results.len(), 2, "{:?}", nar.results);
    let lost_res = nar
        .results
        .iter()
        .find(|(_, p)| p.get("request_id").and_then(Value::as_str) == Some("req:lost"))
        .expect("req:lost result delivered");
    assert_eq!(
        lost_res.1.get("correlation_id").and_then(Value::as_str),
        Some("corr:lost"),
        "B4 reconciling UnknownReference failure must preserve correlation_id"
    );
    let coord_events = comp
        .read_events(
            nexus::journal::COORDINATOR,
            0,
            None,
            &nexus::EventFilter::any(),
            &obs,
            1000,
        )
        .unwrap()
        .events;
    assert!(
        coord_events.iter().any(|e| {
            e.event_type == ev::REQUEST_ANSWERED
                && e.payload.get("request_id").and_then(Value::as_str) == Some("req:lost")
                && e.correlation_id.as_deref() == Some("corr:lost")
        }),
        "B4 reconciling failure must emit REQUEST_ANSWERED (not REQUEST_ROUTED): {coord_events:?}"
    );
    assert_eq!(in_flight_len(&comp), 0);

    // Part 2: B6 DuplicateConflict refusal on a pre-existing operation id must NOT call world.status or treat it as accepted.
    let mut world2 = ReconcileFaultWorld::new();
    let existing_op = "sess:dupconf:request:req:conflict";
    world2.receipts.insert(
        existing_op.into(),
        Receipt::new(existing_op, Status::Completed),
    );
    world2.dup_conflict_ops.insert(existing_op.into());
    let mut comp2 = Composition::new("sess:dupconf", &slots, &[&world2]).unwrap();
    let mut nar2 = FaultyResultNar {
        open: vec![req("req:conflict", "corr:conflict")],
        fail_result_once: false,
        results: Vec::new(),
    };
    let rep = comp2
        .step_tick(&mut world2, None, Some(&mut nar2), &obs, 1, 100)
        .unwrap();
    assert!(
        world2.status_calls.borrow().is_empty(),
        "definite refusal DuplicateConflict must NOT consult world.status: {:?}",
        world2.status_calls.borrow()
    );
    assert_eq!(
        comp2
            .checkpoint()
            .get("payload")
            .and_then(|p| p.get("outstanding_requests"))
            .and_then(Value::as_list)
            .unwrap()
            .len(),
        0,
        "DuplicateConflict must NOT be added to outstanding_requests"
    );
    assert_eq!(in_flight_len(&comp2), 0);
    let routed = rep
        .routed_requests
        .iter()
        .find(|r| r.get("request_id").and_then(Value::as_str) == Some("req:conflict"))
        .expect("routed entry present");
    assert_eq!(
        (
            routed.get("outcome").and_then(Value::as_str),
            routed.get("status").and_then(Value::as_str)
        ),
        (Some("DUPLICATE_CONFLICT"), Some("failed"))
    );
    assert_eq!(nar2.results.len(), 1);
    assert_eq!(
        (
            nar2.results[0].1.get("status").and_then(Value::as_str),
            nar2.results[0]
                .1
                .get("result")
                .and_then(|r| r.get("code"))
                .and_then(Value::as_str),
            nar2.results[0]
                .1
                .get("correlation_id")
                .and_then(Value::as_str),
        ),
        (Some("failed"), Some("DUPLICATE_CONFLICT"), Some("corr:conflict"))
    );
}

#[test]
fn nx_r01_t3_failed_refused_and_reconciled_narrative_results_preserve_correlation_and_b3_rejects_malformed_intent_tracing(
) {
    // NX-R01.T3:
    // 1. Every failed/refused INPUT_RECORD_TASK_RESULT path (`fail_request` for unregistered schema, lossy deadline,
    //    `decision_unauthorised`, `execution_unauthorised`; B6 `InterventionDecision::Refuse`; B6 permanent
    //    `world.submit` error) threads `correlation_id` and non-coordinator `cause_event_ids` into the task result.
    // 2. B3 validates B2 agency intent `correlation_id` and `causation_refs` fail-closed (`InvalidSchema`), aborting
    //    provisional agency decisions without mutating the world or deferred_intents.
    struct RefusingAgency {
        accept_ids: BTreeSet<String>,
        malformed_intent: Option<Intent>,
        aborted: Vec<String>,
    }
    impl DecisionCollector for RefusingAgency {
        fn collect_decisions(
            &mut self,
            _: &str,
            _: Tick,
            _: &dyn Provider,
            _: &Observer,
            _: usize,
        ) -> Result<Vec<Intent>> {
            Ok(self.malformed_intent.clone().into_iter().collect())
        }
        fn commit_decisions(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn abort_decisions(&mut self, tx_id: &str) -> Result<()> {
            self.aborted.push(tx_id.into());
            Ok(())
        }
        fn observe_events(&mut self, _: &[nexus::Shared<Event>]) -> Result<()> {
            Ok(())
        }
        fn apply_outcome(&mut self, _: &Receipt) -> Result<()> {
            Ok(())
        }
        fn narrative_request(&mut self, req: &NarrativeRequest) -> Result<InterventionDecision> {
            if self.accept_ids.contains(&req.request_id) {
                Ok(InterventionDecision::Accept)
            } else {
                Ok(InterventionDecision::Refuse {
                    reason: "ACTOR_DECLINED".into(),
                })
            }
        }
    }
    struct ResultCaptureNar {
        open: Vec<Value>,
        results: Vec<Value>,
    }
    impl NarrativeRunner for ResultCaptureNar {
        fn run_epoch(&mut self, _: &dyn Provider, _: &Observer, _: usize) -> Result<Value> {
            Ok(Value::Null)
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
            if input_type == nexus::contract::INPUT_RECORD_TASK_RESULT {
                self.results.push(payload);
            }
            Ok(Receipt::new(op_id, Status::Completed))
        }
    }

    let obs = Observer::unrestricted("coord");
    let slots = full_slots();
    let mut world = ExternalWorld::new("ext:world");
    world.schemas = vec![
        "example:allowed".into(),
        "example:exec_fenced".into(),
        "example:perm_fail".into(),
    ];
    let mut comp = Composition::new("sess:trfail", &slots, &[&world]).unwrap();
    // Verify lossy deadline_tick (`fail_request`) with a tick_unit=2 world preserves correlation_id and cause_event_ids.
    {
        struct UnitTwoWorld(ExternalWorld);
        impl Provider for UnitTwoWorld {
            fn describe(&self) -> ServiceDescriptor {
                let mut d = self.0.describe();
                d.tick_unit = Some(2);
                d
            }
            fn get_frontier(&self, s: &str) -> Result<Frontier> { self.0.get_frontier(s) }
            fn query_at(&self, f: Option<&Frontier>, q: &Value, o: &Observer) -> Result<ProjectionPage> { self.0.query_at(f, q, o) }
            fn read_events(&self, s: &str, a: Cursor, t: Option<Cursor>, f: &nexus::EventFilter, o: &Observer, l: usize) -> Result<nexus::provider::EventPage> { self.0.read_events(s, a, t, f, o, l) }
            fn submit(&mut self, i: &Intent) -> Result<Receipt> { self.0.submit(i) }
            fn status(&self, op: &str) -> Result<Receipt> { self.0.status(op) }
        }
        impl Advance for UnitTwoWorld {
            fn advance_to(&mut self, t: Tick, b: usize) -> Result<Frontier> { self.0.advance_to(t, b) }
        }
        let mut w2 = UnitTwoWorld(ExternalWorld::new("ext:world"));
        let mut c2 = Composition::new("sess:trdl", &slots, &[&w2]).unwrap();
        let mut nar2 = ResultCaptureNar {
            open: vec![Value::map([
                ("request_id", "req:lossy".into()),
                ("target_adapter", "world".into()),
                ("action_type", "example:act".into()),
                ("deadline_tick", 5.into()),
                ("correlation_id", "corr:lossy".into()),
                ("causation_refs", Value::List(vec!["ext:world:world:9".into()])),
                ("parameters", Value::Map(BTreeMap::new().into())),
            ])],
            results: Vec::new(),
        };
        c2.step_tick(&mut w2, None, Some(&mut nar2), &obs, 2, 100).unwrap();
        assert_eq!(nar2.results.len(), 1);
        assert_eq!(nar2.results[0].get("correlation_id").and_then(Value::as_str), Some("corr:lossy"));
        assert_eq!(nar2.results[0].get("cause_event_ids"), Some(&Value::List(vec!["ext:world:world:9".into()])));
    }
    // Register a foreign decision controller on actor:foreign (decision_unauthorised via fail_request),
    // and assign execution of example:exec_fenced on actor:1 to graph:other (execution_unauthorised via fail_request).
    comp.register_decision_controller("actor:foreign", "foreign:decider")
        .unwrap();
    comp.register_decision_controller("actor:1", "agency:1")
        .unwrap();
    comp.assign_execution_authority("example:exec_fenced", Some("actor:1"), "graph:other")
        .unwrap();

    // Inject permanent PreconditionFailed on example:perm_fail by failing submit #1 (only example:perm_fail reaches submit).
    world.fail_submit_at = Some(1);

    let mk = |id: &str, action: &str, actor: Option<&str>, corr: &str, cause: &str| {
        let mut m = BTreeMap::from([
            ("request_id".into(), Value::from(id)),
            ("target_adapter".into(), "world".into()),
            ("action_type".into(), action.into()),
            ("graph_id".into(), "graph:story".into()),
            ("correlation_id".into(), corr.into()),
            ("causation_refs".into(), Value::List(vec![cause.into()])),
            ("parameters".into(), Value::Map(BTreeMap::new().into())),
        ]);
        if let Some(a) = actor {
            m.insert("actor_id".into(), a.into());
        }
        Value::Map(m.into())
    };
    let mut nar = ResultCaptureNar {
        open: vec![
            mk("req:unreg", "example:unknown_schema", None, "corr:unreg", "ext:world:world:1"),
            mk("req:dec_unauth", "example:allowed", Some("actor:foreign"), "corr:dec_unauth", "ext:world:world:2"),
            mk("req:refused", "example:allowed", Some("actor:1"), "corr:refused", "ext:world:world:3"),
            mk("req:exec_unauth", "example:exec_fenced", Some("actor:1"), "corr:exec_unauth", "ext:world:world:4"),
            mk("req:perm_err", "example:perm_fail", None, "corr:perm_err", "ext:world:world:5"),
        ],
        results: Vec::new(),
    };
    let mut ag = RefusingAgency {
        accept_ids: BTreeSet::from(["req:exec_unauth".to_string()]),
        malformed_intent: None,
        aborted: Vec::new(),
    };

    comp.step_tick(&mut world, Some(&mut ag), Some(&mut nar), &obs, 1, 100)
        .unwrap();
    for (rid, corr, cause) in [
        ("req:unreg", "corr:unreg", "ext:world:world:1"),
        ("req:dec_unauth", "corr:dec_unauth", "ext:world:world:2"),
        ("req:refused", "corr:refused", "ext:world:world:3"),
        ("req:exec_unauth", "corr:exec_unauth", "ext:world:world:4"),
        ("req:perm_err", "corr:perm_err", "ext:world:world:5"),
    ] {
        let res = nar
            .results
            .iter()
            .find(|p| p.get("request_id").and_then(Value::as_str) == Some(rid))
            .unwrap_or_else(|| panic!("missing task result for {rid}: {:?}", nar.results));
        assert_eq!(res.get("status").and_then(Value::as_str), Some("failed"), "{rid}: {res:?}");
        assert_eq!(
            res.get("correlation_id").and_then(Value::as_str),
            Some(corr),
            "{rid}: failed/refused task result must preserve correlation_id: {res:?}"
        );
        assert_eq!(
            res.get("cause_event_ids"),
            Some(&Value::List(vec![cause.into()])),
            "{rid}: failed/refused task result must preserve request cause_event_ids without coordinator ids: {res:?}"
        );
    }

    // Part 2: B3 rejects malformed correlation_id / causation_refs on B2 agency intents fail-closed with InvalidSchema.
    let bad_params = [
        ("non-string correlation_id", Value::map([("correlation_id", 99.into())])),
        ("empty correlation_id", Value::map([("correlation_id", "".into())])),
        ("non-list causation_refs", Value::map([("causation_refs", "not-a-list".into())])),
        ("empty element in causation_refs", Value::map([("causation_refs", Value::List(vec!["".into()]))])),
        ("non-string element in causation_refs", Value::map([("causation_refs", Value::List(vec![42.into()]))])),
    ];
    for (idx, (label, params)) in bad_params.into_iter().enumerate() {
        let mut w = ExternalWorld::new("ext:world");
        let mut c = Composition::new(&format!("sess:badtr:{idx}"), &slots, &[&w]).unwrap();
        let mut bad_ag = RefusingAgency {
            accept_ids: BTreeSet::new(),
            malformed_intent: Some(Intent {
                operation_id: format!("op:bad:{idx}"),
                issuer_id: "agency:1".into(),
                actor_ref: None,
                action_type: "example:act".into(),
                schema_version: 1,
                effective_tick: Some(1),
                expected_revisions: BTreeMap::new(),
                execution_epoch: None,
                parameters: params,
            }),
            aborted: Vec::new(),
        };
        let err = c
            .step_tick(&mut w, Some(&mut bad_ag), None, &obs, 1, 100)
            .expect_err(&format!("{label}: must fail closed with InvalidSchema"));
        assert_eq!(err.code, ErrorCode::InvalidSchema, "{label}: {err:?}");
        assert!(w.submitted.is_empty(), "{label}: world must receive zero submits");
        assert_eq!(w.tick, 0, "{label}: world must not advance");
        assert_eq!(bad_ag.aborted.len(), 1, "{label}: provisional agency decisions must be aborted");
    }
}

#[test]
fn om_r02_t4_narrative_outbox_lifecycle_dispatch_cancel_late_result_retry_and_reconcile_survive_restore(
) {
    // OM-R02.T4 (NEXUS §11, §12.3, §14, §18; OMEN §16.2, §27.3 step 6):
    // "Replacement, retry, cancellation and terminal disposition survive restore."
    // Proves through the public contract:
    // 1. Outbox lifecycle states (`Pending`, `Dispatched`, `Acknowledged`, `CancelRequested`, `Completed`, `Failed`,
    //    `Cancelled`, `Expired`) use one canonical name per state (`NarrativeRequestStatus`) and survive restore.
    // 2. B6 transitions dispatched requests to `Dispatched` and reports `INPUT_RECORD_REQUEST_DISPATCHED` to the
    //    narrative; B4 transitions still-queued requests to `Acknowledged` and reports `INPUT_RECORD_REQUEST_ACK`.
    // 3. Cancellation reaches the world via `Provider::cancel` when (a) the narrative emits `status: cancel_requested`,
    //    (b) a lifecycle-tracking narrative (OMEN's shape) drops the request from `pending_requests()`, or (c) the host
    //    calls `Composition::cancel_narrative_request`; transient cancel faults persist `CancelRequested` across
    //    checkpoint/restore and retry `world.cancel` after restore.
    // 4. A late result after cancellation is refused without repeating effects (both when world cannot cancel and
    //    finishes later, and after terminal `Cancelled` across checkpoint/restore via late result / duplicate request).
    // 5. Retry (new request_id after `Failed`) and terminal dispositions (`Completed`, `Failed`, `Cancelled`, `Expired`)
    //    survive checkpoint/restore.
    // 6. Restore-boundary reconciliation (`reconcile_narrative_outbox` and post-restore B6 reconciliation) reconciles
    //    restored narrative outbox entries against `world.status` without duplicating `world.submit`.
    use nexus::contract::{
        NarrativeRequestStatus, INPUT_RECORD_REQUEST_ACK, INPUT_RECORD_REQUEST_DISPATCHED,
        INPUT_RECORD_TASK_RESULT, NARRATIVE_CANCEL_REASON,
    };

    // Pin canonical state names (Rule 2: exact OMEN §16.2 names).
    for (st, name, term) in [
        (NarrativeRequestStatus::Pending, "pending", false),
        (NarrativeRequestStatus::Dispatched, "dispatched", false),
        (NarrativeRequestStatus::Acknowledged, "acknowledged", false),
        (NarrativeRequestStatus::CancelRequested, "cancel_requested", false),
        (NarrativeRequestStatus::Completed, "completed", true),
        (NarrativeRequestStatus::Failed, "failed", true),
        (NarrativeRequestStatus::Cancelled, "cancelled", true),
        (NarrativeRequestStatus::Expired, "expired", true),
    ] {
        assert_eq!(st.as_str(), name);
        assert_eq!(NarrativeRequestStatus::parse(name), Some(st));
        assert_eq!(st.is_terminal(), term);
    }

    #[derive(Clone)]
    struct LifecycleWorld {
        tick: Tick,
        rev: u64,
        /// op_id -> (due_tick, terminal_status)
        queued: BTreeMap<String, (Tick, Status)>,
        receipts: BTreeMap<String, Receipt>,
        submits: Vec<String>,
        cancels: Vec<(String, String)>,
        supports_cancel: bool,
        fail_cancel_once: bool,
        next_terminal: Status,
    }
    impl LifecycleWorld {
        fn new() -> Self {
            LifecycleWorld {
                tick: 0,
                rev: 0,
                queued: BTreeMap::new(),
                receipts: BTreeMap::new(),
                submits: Vec::new(),
                cancels: Vec::new(),
                supports_cancel: true,
                fail_cancel_once: false,
                next_terminal: Status::Completed,
            }
        }
    }
    impl Provider for LifecycleWorld {
        fn describe(&self) -> ServiceDescriptor {
            let mut d = ServiceDescriptor::new("ext:world", "lifecycle_world", "0.1.0");
            d.authority_scopes = vec![family::ENTITIES.into(), family::FACTS.into(), family::HISTORY.into()];
            d.capabilities = BTreeSet::from([
                cap::STATE_QUERY.into(),
                cap::HISTORY_READ.into(),
                cap::ACTION_SUBMIT.into(),
                cap::ACTION_STATUS.into(),
                cap::ACTION_CANCEL.into(),
            ]);
            d
        }
        fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
            Ok(Frontier {
                revision: Revision(format!("r{}", self.rev)),
                cursor: 0,
                tick: self.tick,
            })
        }
        fn query_at(&self, _: Option<&Frontier>, _: &Value, _: &Observer) -> Result<ProjectionPage> {
            Ok(ProjectionPage {
                frontier: self.get_frontier("world")?,
                items: Vec::new(),
            })
        }
        fn read_events(
            &self,
            _: &str,
            after: Cursor,
            _: Option<Cursor>,
            _: &nexus::EventFilter,
            _: &Observer,
            _: usize,
        ) -> Result<nexus::provider::EventPage> {
            Ok(nexus::provider::EventPage {
                events: Vec::new(),
                next_cursor: after,
                frontier: self.get_frontier("world")?,
            })
        }
        fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
            self.submits.push(intent.operation_id.clone());
            let r = Receipt::new(&intent.operation_id, Status::Queued);
            self.receipts.insert(intent.operation_id.clone(), r.clone());
            self.queued
                .insert(intent.operation_id.clone(), (self.tick + 3, self.next_terminal));
            Ok(r)
        }
        fn status(&self, operation_id: &str) -> Result<Receipt> {
            self.receipts.get(operation_id).cloned().ok_or_else(|| {
                NexusError::new(ErrorCode::UnknownReference, format!("unknown {operation_id}"))
            })
        }
        fn cancel(&mut self, operation_id: &str, reason: &str) -> Result<Receipt> {
            self.cancels.push((operation_id.into(), reason.into()));
            if self.fail_cancel_once {
                self.fail_cancel_once = false;
                return Err(NexusError::new(
                    ErrorCode::ProviderUnavailable,
                    "transient cancel fault",
                ));
            }
            if !self.supports_cancel {
                return Err(NexusError::new(ErrorCode::Unsupported, "cancel unsupported"));
            }
            let Some(cur) = self.receipts.get(operation_id) else {
                return Err(NexusError::new(ErrorCode::UnknownReference, operation_id));
            };
            if cur.status.is_terminal() {
                return Err(NexusError::new(ErrorCode::InvalidTransition, "already terminal"));
            }
            self.queued.remove(operation_id);
            let r = Receipt::new(operation_id, Status::Cancelled);
            self.receipts.insert(operation_id.into(), r.clone());
            Ok(r)
        }
    }
    impl Advance for LifecycleWorld {
        fn advance_to(&mut self, target: Tick, _budget: usize) -> Result<Frontier> {
            self.tick = target;
            self.rev += 1;
            let done: Vec<(String, Status)> = self
                .queued
                .iter()
                .filter(|(_, (due, _))| self.tick >= *due)
                .map(|(op, (_, st))| (op.clone(), *st))
                .collect();
            for (op, st) in done {
                self.queued.remove(&op);
                self.receipts.insert(op.clone(), Receipt::new(&op, st));
            }
            self.get_frontier("world")
        }
    }

    #[derive(Clone, Default)]
    struct LifecycleNarrative {
        /// request_id -> (status, correlation_id, include_in_pending_when_cancel_requested)
        outbox: BTreeMap<String, (NarrativeRequestStatus, String, bool)>,
        inputs: Vec<(String, String, Value)>,
        applied_completions: usize,
    }
    impl LifecycleNarrative {
        fn add(&mut self, id: &str, corr: &str, emit_cancel_status: bool) {
            self.outbox.insert(
                id.into(),
                (NarrativeRequestStatus::Pending, corr.into(), emit_cancel_status),
            );
        }
        fn request_cancel(&mut self, id: &str) {
            if let Some(entry) = self.outbox.get_mut(id) {
                entry.0 = NarrativeRequestStatus::CancelRequested;
            }
        }
    }
    impl NarrativeRunner for LifecycleNarrative {
        fn run_epoch(&mut self, _: &dyn Provider, _: &Observer, _: usize) -> Result<Value> {
            Ok(Value::map([("ok", true.into())]))
        }
        fn pending_requests(&self) -> Vec<Value> {
            self.outbox
                .iter()
                .filter(|(_, (st, _, emit_cr))| {
                    !st.is_terminal()
                        && (*st != NarrativeRequestStatus::CancelRequested || *emit_cr)
                })
                .map(|(id, (st, corr, _))| {
                    Value::map([
                        ("request_id", id.as_str().into()),
                        ("target_adapter", "world".into()),
                        ("action_type", "example:work".into()),
                        ("correlation_id", corr.as_str().into()),
                        ("status", st.as_str().into()),
                        ("parameters", Value::Map(BTreeMap::new().into())),
                    ])
                })
                .collect()
        }
        fn submit_narrative_input(
            &mut self,
            op_id: &str,
            input_type: &str,
            payload: Value,
        ) -> Result<Receipt> {
            self.inputs
                .push((op_id.into(), input_type.into(), payload.clone()));
            let rid = payload
                .get("request_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if input_type == INPUT_RECORD_REQUEST_DISPATCHED {
                if let Some(e) = self.outbox.get_mut(rid) {
                    if e.0 == NarrativeRequestStatus::Pending {
                        e.0 = NarrativeRequestStatus::Dispatched;
                    }
                }
            } else if input_type == INPUT_RECORD_REQUEST_ACK {
                if let Some(e) = self.outbox.get_mut(rid) {
                    if !e.0.is_terminal() && e.0 != NarrativeRequestStatus::CancelRequested {
                        e.0 = NarrativeRequestStatus::Acknowledged;
                    }
                }
            } else if input_type == INPUT_RECORD_TASK_RESULT {
                let st_str = payload
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("failed");
                if let Some(next) = NarrativeRequestStatus::parse(st_str) {
                    if let Some(e) = self.outbox.get_mut(rid) {
                        if !e.0.is_terminal() {
                            e.0 = next;
                            if next == NarrativeRequestStatus::Completed {
                                self.applied_completions += 1;
                            }
                        }
                    }
                }
            }
            Ok(Receipt::new(op_id, Status::Completed))
        }
    }

    let slots = Slots {
        clock: "host:clock".into(),
        world: Some("ext:world".into()),
        narrative: Some("narrative:1".into()),
        ..Slots::default()
    };
    let obs = Observer::unrestricted("coord");

    // Scenario A: Pending -> Dispatched -> (save/restore) -> Acknowledged -> (save/restore) -> Completed.
    let mut w = LifecycleWorld::new();
    let mut comp = Composition::new("sess:lc", &slots, &[&w]).unwrap();
    let mut nar = LifecycleNarrative::default();
    nar.add("req:ok", "corr:ok", false);

    // Tick 1: B6 submits to world and reports Dispatched to narrative.
    comp.step_tick(&mut w, None, Some(&mut nar), &obs, 1, 100)
        .unwrap();
    assert_eq!(
        comp.narrative_request_status("req:ok"),
        Some(NarrativeRequestStatus::Dispatched)
    );
    assert_eq!(nar.outbox["req:ok"].0, NarrativeRequestStatus::Dispatched);
    assert!(nar
        .inputs
        .iter()
        .any(|(_, ty, p)| ty == INPUT_RECORD_REQUEST_DISPATCHED
            && p.get("request_id").and_then(Value::as_str) == Some("req:ok")));

    // Save/restore while Dispatched.
    let cp_disp = comp.checkpoint();
    let mut comp_r = Composition::new("sess:lc", &slots, &[&w]).unwrap();
    comp_r.restore(&cp_disp).unwrap();
    assert_eq!(
        comp_r.narrative_request_status("req:ok"),
        Some(NarrativeRequestStatus::Dispatched)
    );

    // Tick 2: still queued (due at tick 4) -> B4 transitions Dispatched -> Acknowledged and reports Ack.
    let mut w_r = w.clone();
    let mut nar_r = nar.clone();
    comp.step_tick(&mut w, None, Some(&mut nar), &obs, 2, 100)
        .unwrap();
    comp_r
        .step_tick(&mut w_r, None, Some(&mut nar_r), &obs, 2, 100)
        .unwrap();
    assert_eq!(
        comp.narrative_request_status("req:ok"),
        Some(NarrativeRequestStatus::Acknowledged)
    );
    assert_eq!(
        comp_r.narrative_request_status("req:ok"),
        Some(NarrativeRequestStatus::Acknowledged)
    );
    assert_eq!(nar.outbox["req:ok"].0, NarrativeRequestStatus::Acknowledged);
    assert!(nar
        .inputs
        .iter()
        .any(|(_, ty, p)| ty == INPUT_RECORD_REQUEST_ACK
            && p.get("request_id").and_then(Value::as_str) == Some("req:ok")));

    // Tick 3 & 4: completes at tick 4 B4; terminal Completed survives checkpoint/restore.
    for t in 3..=4 {
        comp.step_tick(&mut w, None, Some(&mut nar), &obs, t, 100)
            .unwrap();
        comp_r
            .step_tick(&mut w_r, None, Some(&mut nar_r), &obs, t, 100)
            .unwrap();
    }
    assert_eq!(
        comp.narrative_request_status("req:ok"),
        Some(NarrativeRequestStatus::Completed)
    );
    assert_eq!(
        comp_r.narrative_request_status("req:ok"),
        Some(NarrativeRequestStatus::Completed)
    );
    assert_eq!(nar.applied_completions, 1);
    assert_eq!(w.submits.len(), 1);

    // Scenario B: OMEN-style withdrawal (narrative drops CancelRequested from pending_requests) AND explicit
    // `status: cancel_requested`, with transient cancel fault surviving checkpoint/restore, then late result refused!
    let mut w2 = LifecycleWorld::new();
    let mut comp2 = Composition::new("sess:cancel", &slots, &[&w2]).unwrap();
    let mut nar2 = LifecycleNarrative::default();
    // req:drop omits cancel_requested from pending_requests (OMEN's shape); req:explicit emits cancel_requested.
    nar2.add("req:drop", "corr:drop", false);
    nar2.add("req:explicit", "corr:explicit", true);
    comp2
        .step_tick(&mut w2, None, Some(&mut nar2), &obs, 1, 100)
        .unwrap();
    assert_eq!(
        comp2.narrative_request_status("req:drop"),
        Some(NarrativeRequestStatus::Dispatched)
    );
    assert_eq!(
        comp2.narrative_request_status("req:explicit"),
        Some(NarrativeRequestStatus::Dispatched)
    );

    // Narrative invalidates/cancels both requests; first cancel hits transient fault so CancelRequested must persist!
    nar2.request_cancel("req:drop");
    nar2.request_cancel("req:explicit");
    w2.fail_cancel_once = true;
    comp2
        .step_tick(&mut w2, None, Some(&mut nar2), &obs, 2, 100)
        .unwrap();
    assert!(
        w2.cancels
            .iter()
            .any(|(op, r)| op == "sess:cancel:request:req:drop" && r == NARRATIVE_CANCEL_REASON),
        "OMEN-style withdrawal must dispatch Provider::cancel to the world: {:?}",
        w2.cancels
    );
    assert!(
        w2.cancels.iter().any(|(op, r)| op == "sess:cancel:request:req:explicit"
            && r == NARRATIVE_CANCEL_REASON),
        "explicit cancel_requested must dispatch Provider::cancel to the world: {:?}",
        w2.cancels
    );
    assert_eq!(
        comp2.narrative_request_status("req:drop"),
        Some(NarrativeRequestStatus::CancelRequested),
        "transient cancel fault keeps CancelRequested for retry"
    );
    assert_eq!(
        comp2.narrative_request_status("req:explicit"),
        Some(NarrativeRequestStatus::Cancelled),
        "second cancel succeeded immediately"
    );

    // Save/restore while req:drop is CancelRequested and req:explicit is terminal Cancelled!
    let cp2 = comp2.checkpoint();
    let mut w2_r = w2.clone();
    let mut comp2_r = Composition::new("sess:cancel", &slots, &[&w2_r]).unwrap();
    comp2_r.restore(&cp2).unwrap();
    assert_eq!(
        comp2_r.narrative_request_status("req:drop"),
        Some(NarrativeRequestStatus::CancelRequested),
        "CancelRequested must survive checkpoint/restore"
    );
    assert_eq!(
        comp2_r.narrative_request_status("req:explicit"),
        Some(NarrativeRequestStatus::Cancelled),
        "terminal Cancelled must survive checkpoint/restore"
    );

    // Tick 3 after restore: req:drop retries Provider::cancel and reaches Cancelled!
    let mut nar2_r = nar2.clone();
    comp2_r
        .step_tick(&mut w2_r, None, Some(&mut nar2_r), &obs, 3, 100)
        .unwrap();
    assert_eq!(
        comp2_r.narrative_request_status("req:drop"),
        Some(NarrativeRequestStatus::Cancelled)
    );
    assert_eq!(nar2_r.outbox["req:drop"].0, NarrativeRequestStatus::Cancelled);
    assert_eq!(nar2_r.applied_completions, 0);

    // Late result after terminal Cancelled (via direct API AND re-listed request) is refused without repeating effects!
    let late_err = comp2_r
        .record_narrative_result(
            Some(&mut nar2_r),
            "req:drop",
            NarrativeRequestStatus::Completed,
            Value::map([("late", true.into())]),
        )
        .expect_err("late result after cancellation must be refused");
    assert_eq!(late_err.code, ErrorCode::InvalidTransition);
    assert_eq!(nar2_r.applied_completions, 0, "no repeated completion effect");
    // Re-presenting a cancelled request_id in pending_requests does NOT re-submit to world.
    let submits_before = w2_r.submits.len();
    nar2_r.outbox.insert(
        "req:drop".into(),
        (NarrativeRequestStatus::Pending, "corr:drop".into(), false),
    );
    let rep_late = comp2_r
        .step_tick(&mut w2_r, None, Some(&mut nar2_r), &obs, 4, 100)
        .unwrap();
    assert_eq!(w2_r.submits.len(), submits_before, "cancelled request must never re-submit");
    assert!(rep_late.routed_requests.iter().any(|r| {
        r.get("request_id").and_then(Value::as_str) == Some("req:drop")
            && r.get("outcome").and_then(Value::as_str) == Some("INVALID_TRANSITION")
            && r.get("status").and_then(Value::as_str) == Some("cancelled")
    }));

    // Scenario C: World does NOT support cancel -> CancelRequested stays pending until world completes late ->
    // late world completion is refused (narrative receives `cancelled`, NEVER `completed`, zero completion effects!).
    let mut w3 = LifecycleWorld::new();
    w3.supports_cancel = false;
    let mut comp3 = Composition::new("sess:late", &slots, &[&w3]).unwrap();
    let mut nar3 = LifecycleNarrative::default();
    nar3.add("req:nocancel", "corr:nc", true);
    comp3
        .step_tick(&mut w3, None, Some(&mut nar3), &obs, 1, 100)
        .unwrap();
    // Host cancels via public API while world cannot cancel; request stays CancelRequested across save/restore.
    let c_val = comp3
        .cancel_narrative_request(&mut w3, Some(&mut nar3), "req:nocancel", "host_cancelled")
        .unwrap();
    assert_eq!(c_val.get("status").and_then(Value::as_str), Some("cancel_requested"));
    let cp3 = comp3.checkpoint();
    let mut w3_r = w3.clone();
    let mut comp3_r = Composition::new("sess:late", &slots, &[&w3_r]).unwrap();
    comp3_r.restore(&cp3).unwrap();
    let mut nar3_r = nar3.clone();
    for t in 2..=4 {
        comp3_r
            .step_tick(&mut w3_r, None, Some(&mut nar3_r), &obs, t, 100)
            .unwrap();
    }
    assert_eq!(
        comp3_r.narrative_request_status("req:nocancel"),
        Some(NarrativeRequestStatus::Cancelled),
        "late world completion after CancelRequested must resolve as Cancelled, not Completed"
    );
    assert_eq!(nar3_r.applied_completions, 0, "late completion must not trigger completion effect");

    // Scenario D: Failed -> Retry (new request_id), Expired terminal disposition, and restore-boundary reconciliation
    // (`reconcile_narrative_outbox` for a narrative outbox entry already committed at the world but absent from
    // `Composition::outstanding_requests`, OMEN §27.3 step 6).
    let mut w4 = LifecycleWorld::new();
    w4.next_terminal = Status::Failed;
    let mut comp4 = Composition::new("sess:retry", &slots, &[&w4]).unwrap();
    let mut nar4 = LifecycleNarrative::default();
    nar4.add("req:try1", "corr:retry", false);
    for t in 1..=4 {
        comp4
            .step_tick(&mut w4, None, Some(&mut nar4), &obs, t, 100)
            .unwrap();
    }
    assert_eq!(
        comp4.narrative_request_status("req:try1"),
        Some(NarrativeRequestStatus::Failed)
    );
    // Retry under a new request_id (OMEN §16.2) plus an expired request: both survive checkpoint/restore.
    w4.next_terminal = Status::Completed;
    nar4.add("req:try2", "corr:retry", false);
    comp4
        .step_tick(&mut w4, None, Some(&mut nar4), &obs, 5, 100)
        .unwrap();
    w4.next_terminal = Status::Expired;
    nar4.add("req:exp", "corr:exp", false);
    comp4
        .step_tick(&mut w4, None, Some(&mut nar4), &obs, 6, 100)
        .unwrap();
    let cp4 = comp4.checkpoint();
    let mut w4_r = w4.clone();
    let mut comp4_r = Composition::new("sess:retry", &slots, &[&w4_r]).unwrap();
    comp4_r.restore(&cp4).unwrap();
    let mut nar4_r = nar4.clone();
    for t in 7..=9 {
        comp4_r
            .step_tick(&mut w4_r, None, Some(&mut nar4_r), &obs, t, 100)
            .unwrap();
    }
    assert_eq!(
        comp4_r.narrative_request_status("req:try1"),
        Some(NarrativeRequestStatus::Failed)
    );
    assert_eq!(
        comp4_r.narrative_request_status("req:try2"),
        Some(NarrativeRequestStatus::Completed)
    );
    assert_eq!(
        comp4_r.narrative_request_status("req:exp"),
        Some(NarrativeRequestStatus::Expired)
    );

    // Restore-boundary receipt-store reconciliation (OMEN §27.3 step 6):
    // Crash occurred after world committed `sess:rec27:request:req:orphan`, while restored Composition has empty
    // outstanding_requests and restored narrative still lists `req:orphan` as Dispatched!
    let mut w5 = LifecycleWorld::new();
    let orphan_op = "sess:rec27:request:req:orphan";
    w5.receipts
        .insert(orphan_op.into(), Receipt::new(orphan_op, Status::Completed));
    let mut comp5 = Composition::new("sess:rec27", &slots, &[&w5]).unwrap();
    let mut nar5 = LifecycleNarrative::default();
    nar5.outbox.insert(
        "req:orphan".into(),
        (NarrativeRequestStatus::Dispatched, "corr:orphan".into(), false),
    );
    let reconciled = comp5
        .reconcile_narrative_outbox(&mut w5, &mut nar5)
        .unwrap();
    assert_eq!(reconciled.len(), 1, "{reconciled:?}");
    assert_eq!(
        comp5.narrative_request_status("req:orphan"),
        Some(NarrativeRequestStatus::Completed)
    );
    assert_eq!(nar5.outbox["req:orphan"].0, NarrativeRequestStatus::Completed);
    assert_eq!(nar5.applied_completions, 1);
    assert!(w5.submits.is_empty(), "reconciliation must NEVER duplicate world.submit");

    // Also prove automatic B6 reconciliation when a restored narrative still lists a `dispatched` outbox entry
    // that the world already finished (without even calling `reconcile_narrative_outbox` explicitly), AND prove
    // that a non-OMEN narrative returning `Unsupported` for `core:record_request_dispatched` still runs (Rule 1).
    let mut w6 = LifecycleWorld::new();
    let op6 = "sess:recb6:request:req:auto";
    w6.receipts.insert(op6.into(), Receipt::new(op6, Status::Completed));
    let mut comp6 = Composition::new("sess:recb6", &slots, &[&w6]).unwrap();
    let mut nar6 = LifecycleNarrative::default();
    nar6.outbox.insert(
        "req:auto".into(),
        (NarrativeRequestStatus::Dispatched, "corr:auto".into(), false),
    );
    comp6
        .step_tick(&mut w6, None, Some(&mut nar6), &obs, 1, 100)
        .unwrap();
    assert!(w6.submits.is_empty(), "B6 must reconcile Dispatched entry without re-submitting");
    assert_eq!(comp6.narrative_request_status("req:auto"), Some(NarrativeRequestStatus::Completed));
    assert_eq!(nar6.applied_completions, 1);

    struct NoDispatchSupportNar {
        open: Vec<Value>,
        completed: usize,
    }
    impl NarrativeRunner for NoDispatchSupportNar {
        fn run_epoch(&mut self, _: &dyn Provider, _: &Observer, _: usize) -> Result<Value> {
            Ok(Value::Null)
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
            if input_type == INPUT_RECORD_REQUEST_DISPATCHED || input_type == INPUT_RECORD_REQUEST_ACK {
                return Err(NexusError::new(ErrorCode::Unsupported, "lifecycle inputs optional"));
            }
            if input_type == INPUT_RECORD_TASK_RESULT {
                if let Some(rid) = payload.get("request_id").and_then(Value::as_str) {
                    self.open.retain(|r| r.get("request_id").and_then(Value::as_str) != Some(rid));
                }
                self.completed += 1;
            }
            Ok(Receipt::new(op_id, Status::Completed))
        }
    }
    let mut w7 = LifecycleWorld::new();
    let mut comp7 = Composition::new("sess:opt", &slots, &[&w7]).unwrap();
    let mut nar7 = NoDispatchSupportNar {
        open: vec![Value::map([
            ("request_id", "req:opt".into()),
            ("target_adapter", "world".into()),
            ("action_type", "example:work".into()),
            ("parameters", Value::Map(BTreeMap::new().into())),
        ])],
        completed: 0,
    };
    for t in 1..=4 {
        comp7.step_tick(&mut w7, None, Some(&mut nar7), &obs, t, 100).unwrap();
    }
    assert_eq!(nar7.completed, 1, "Rule 1: non-OMEN narrative returning Unsupported for dispatch/ack runs unchanged");
}
