//! Provider contract, service descriptors, registry and in-process bus.

use crate::error::{ErrorCode, NexusError, Result};
use crate::id::{Cursor, Frontier, Tick};
use crate::message::{Event, Intent, ProtocolVersion, Receipt, PROTOCOL};
use crate::shared::Shared;
use crate::value::Value;
use std::collections::{BTreeMap, BTreeSet};

/// The built-in observer policy meaning every observer may read the record.
pub const PUBLIC_POLICY: &str = "public";

/// The observer policy of an event only those present saw (NEXUS §8, §10). Its payload lists them under
/// `witnesses`, as the ids the observer token carries. The provider filters by [`event_readable`] before an
/// event leaves it; a consumer holding several actors' scopes applies the same rule per actor (I-06).
pub const WITNESSED: &str = "witnessed";

/// The observer policy of the privileged inspection channel (NEXUS §17: "Separate privileged inspection channels
/// from player channels"; §20: diagnostics). The coordinator's journal is written under it: an observer reads it
/// only when unrestricted or when it holds this policy.
pub const INSPECTION: &str = "inspection";

/// The journals NEXUS §10 keeps apart: world, decision, narrative, presentation and coordinator. A provider keeps
/// one or more and refuses another with `UnknownReference` (the `scope` of `read_events`).
pub mod journal {
    /// The world's committed events: the world slot's provider (EDICT, the game's own world, an external service).
    pub const WORLD: &str = "world";
    /// What an agency's actors chose and why: the agency's provider.
    pub const DECISION: &str = "decision";
    /// The narrative's own record: the narrative's provider.
    pub const NARRATIVE: &str = "narrative";
    /// What the audience was shown: the host's to write (`Composition::record_presentation`); the composition keeps
    /// it and serves it (`Composition` is its `Provider`).
    pub const PRESENTATION: &str = "presentation";
    /// The coordinator's records (transaction decisions, routing, receipts delivered, suspensions, hand-overs): the
    /// composition keeps it and serves it (`Composition` is its `Provider`).
    pub const COORDINATOR: &str = "coordinator";
}

pub mod cap {
    pub const STATE_QUERY: &str = "state.query";
    pub const HISTORY_READ: &str = "history.read";
    pub const ACTION_SUBMIT: &str = "action.submit";
    pub const ACTION_STATUS: &str = "action.status";
    pub const ACTION_CANCEL: &str = "action.cancel";
    pub const RESERVATION_ACQUIRE: &str = "reservation.acquire";
    pub const CHECKPOINT_EXPORT: &str = "checkpoint.export";
    pub const CHECKPOINT_RESTORE: &str = "checkpoint.restore";
    pub const BRANCH_CLONE: &str = "branch.clone";
    pub const DECISION_COLLECT: &str = "decision.collect";
    pub const EXECUTION_CHECKPOINT: &str = "execution.checkpoint";
    pub const EXECUTION_FENCING: &str = "execution.fencing";
    pub const NARRATIVE_EPOCH: &str = "narrative.epoch";
    pub const PRESENTATION_DISCLOSE: &str = "presentation.disclose";
}

/// How a service's logical time moves (NEXUS §6: a descriptor declares its clock mode; §3: each profile has one time
/// owner; §11: "The clock owner shall authorize each target logical tick. Other services shall not advance it
/// independently"). Read by [`Registry::register`] and by [`Composition::new`](crate::Composition::new).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockMode {
    /// Advanced by whoever owns the clock, through `Advance::advance_to`. The default.
    HostDriven,
    /// The service drives the clock itself (an external world on its own time). It is the clock, or it is refused:
    /// a composition takes it only as the clock its slots name and registers it as the clock owner, and a registry
    /// holds one such service.
    OwnClock,
    /// The service's time is observed, not driven (the observation profile): a composition reads its frontier and
    /// never asks it to advance, to take an intent or to cancel one.
    Observed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceDescriptor {
    pub instance_id: String,
    pub engine_type: String,
    pub engine_version: String,
    pub protocol_min: ProtocolVersion,
    pub protocol_max: ProtocolVersion,
    /// The schemas the service registers: for a world, the action types it takes. Read at activation
    /// (`Registry::activate`, I-04) and by the composition at B6, which sends a narrative's request only under a
    /// schema the world registers (NEXUS §12.3). Empty: the service declares none and nothing is checked against it.
    pub schemas: Vec<String>,
    /// Mutable field families / operation types this service may commit.
    pub authority_scopes: Vec<String>,
    pub clock_mode: ClockMode,
    /// Optional logical ticks per single tick unit of this provider (NEXUS §11).
    /// When `None`, the provider uses 1 logical tick per unit.
    /// A composition maps through it (`nexus::compose`): a world is advanced to its own tick (a logical tick that is
    /// not one of its ticks is refused), is sent a narrative request for its own next tick, and refuses, that request
    /// alone, a deadline that falls between two of its ticks; an agency's or a narrative's interval counts its units.
    pub tick_unit: Option<u64>,
    pub capabilities: BTreeSet<String>,
    pub required_capabilities: BTreeSet<String>,
}

impl ServiceDescriptor {
    pub fn new(instance_id: &str, engine_type: &str, engine_version: &str) -> Self {
        ServiceDescriptor {
            instance_id: instance_id.into(),
            engine_type: engine_type.into(),
            engine_version: engine_version.into(),
            protocol_min: PROTOCOL,
            protocol_max: PROTOCOL,
            schemas: Vec::new(),
            authority_scopes: Vec::new(),
            clock_mode: ClockMode::HostDriven,
            tick_unit: None,
            capabilities: BTreeSet::new(),
            required_capabilities: BTreeSet::new(),
        }
    }

    pub fn has(&self, capability: &str) -> bool {
        self.capabilities.contains(capability)
    }

    pub fn to_value(&self) -> Value {
        let clock = match self.clock_mode {
            ClockMode::HostDriven => "host_driven",
            ClockMode::OwnClock => "own_clock",
            ClockMode::Observed => "observed",
        };
        let mut m = BTreeMap::from([
            ("instance_id".into(), self.instance_id.as_str().into()),
            ("engine_type".into(), self.engine_type.as_str().into()),
            ("engine_version".into(), self.engine_version.as_str().into()),
            (
                "protocol_min".into(),
                Value::map([
                    ("major", (self.protocol_min.major as i64).into()),
                    ("minor", (self.protocol_min.minor as i64).into()),
                ]),
            ),
            (
                "protocol_max".into(),
                Value::map([
                    ("major", (self.protocol_max.major as i64).into()),
                    ("minor", (self.protocol_max.minor as i64).into()),
                ]),
            ),
            (
                "schemas".into(),
                Value::List(self.schemas.iter().map(|s| s.as_str().into()).collect()),
            ),
            (
                "authority_scopes".into(),
                Value::List(
                    self.authority_scopes
                        .iter()
                        .map(|s| s.as_str().into())
                        .collect(),
                ),
            ),
            ("clock_mode".into(), clock.into()),
            (
                "capabilities".into(),
                Value::List(
                    self.capabilities
                        .iter()
                        .map(|s| s.as_str().into())
                        .collect(),
                ),
            ),
            (
                "required_capabilities".into(),
                Value::List(
                    self.required_capabilities
                        .iter()
                        .map(|s| s.as_str().into())
                        .collect(),
                ),
            ),
        ]);
        if let Some(u) = self.tick_unit {
            m.insert("tick_unit".into(), (u as i64).into());
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let pver = |k: &str| -> Result<ProtocolVersion> {
            match v.get(k) {
                None => Ok(PROTOCOL),
                Some(o) => Ok(ProtocolVersion {
                    major: u32::try_from(crate::message::req_int(o, "major")?)
                        .map_err(|_| NexusError::new(ErrorCode::InvalidSchema, "bad major"))?,
                    minor: u32::try_from(crate::message::req_int(o, "minor")?)
                        .map_err(|_| NexusError::new(ErrorCode::InvalidSchema, "bad minor"))?,
                }),
            }
        };
        let list = |k: &str| -> Result<Vec<String>> {
            match v.get(k) {
                None => Ok(Vec::new()),
                Some(Value::List(l)) => l
                    .iter()
                    .map(|x| {
                        x.as_str().map(str::to_string).ok_or_else(|| {
                            NexusError::new(
                                ErrorCode::InvalidSchema,
                                format!("{k} must hold strings"),
                            )
                        })
                    })
                    .collect(),
                _ => Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    format!("{k} must be a list"),
                )),
            }
        };
        let clock_mode = match v
            .get("clock_mode")
            .and_then(Value::as_str)
            .unwrap_or("host_driven")
        {
            "host_driven" => ClockMode::HostDriven,
            "own_clock" => ClockMode::OwnClock,
            "observed" => ClockMode::Observed,
            other => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    format!("unknown clock_mode {other:?}"),
                ))
            }
        };
        let tick_unit = match v.get("tick_unit") {
            None | Some(Value::Null) => None,
            Some(Value::Int(i)) if *i > 0 => Some(*i as u64),
            Some(_) => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    "tick_unit must be a positive integer",
                ))
            }
        };
        Ok(ServiceDescriptor {
            instance_id: crate::message::req_str(v, "instance_id")?,
            engine_type: crate::message::req_str(v, "engine_type")?,
            engine_version: crate::message::req_str(v, "engine_version")?,
            protocol_min: pver("protocol_min")?,
            protocol_max: pver("protocol_max")?,
            schemas: list("schemas")?,
            authority_scopes: list("authority_scopes")?,
            clock_mode,
            tick_unit,
            capabilities: list("capabilities")?.into_iter().collect(),
            required_capabilities: list("required_capabilities")?.into_iter().collect(),
        })
    }
}

/// Scoped read capability. Providers must filter payloads, identifiers and diagnostics
/// that would disclose information outside the observer's grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observer {
    pub id: String,
    pub unrestricted: bool,
    /// Visibility policies the observer may read.
    pub policies: BTreeSet<String>,
    /// The subjects the observer reads for, besides its own id: an event witnessed by one of them is readable
    /// ([`event_readable`]). A decision module that decides for several actors reads through one observer for all of
    /// them (NEXUS 8: "Use an observer capability token for all scoped reads"); it holds no policy by being given them.
    pub subjects: BTreeSet<String>,
}

impl Observer {
    pub fn unrestricted(id: &str) -> Observer {
        Observer {
            id: id.into(),
            unrestricted: true,
            policies: BTreeSet::new(),
            subjects: BTreeSet::new(),
        }
    }

    pub fn scoped(id: &str, policies: &[&str]) -> Observer {
        Observer {
            id: id.into(),
            unrestricted: false,
            policies: policies.iter().map(|s| s.to_string()).collect(),
            subjects: BTreeSet::new(),
        }
    }

    /// This observer reading for `subjects` too: what one of them witnessed is readable through it.
    pub fn reading_for<I, S>(mut self, subjects: I) -> Observer
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.subjects.extend(subjects.into_iter().map(Into::into));
        self
    }

    pub fn may_read(&self, policy: &str) -> bool {
        self.unrestricted || policy == PUBLIC_POLICY || self.policies.contains(policy)
    }

    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::from([
            ("id".into(), Value::from(self.id.as_str())),
            ("unrestricted".into(), self.unrestricted.into()),
            (
                "policies".into(),
                Value::List(self.policies.iter().map(|s| s.as_str().into()).collect()),
            ),
        ]);
        // An observer that reads for no one else is written as it was before subjects were kept.
        if !self.subjects.is_empty() {
            m.insert(
                "subjects".into(),
                Value::List(self.subjects.iter().map(|s| s.as_str().into()).collect()),
            );
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let id = crate::message::req_str(v, "id")?;
        let unrestricted = v
            .get("unrestricted")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let policies = match v.get("policies") {
            None => BTreeSet::new(),
            Some(Value::List(l)) => l
                .iter()
                .map(|x| {
                    x.as_str().map(str::to_string).ok_or_else(|| {
                        NexusError::new(
                            ErrorCode::InvalidSchema,
                            "observer policies must hold strings",
                        )
                    })
                })
                .collect::<Result<BTreeSet<_>>>()?,
            Some(_) => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    "observer policies must be a list",
                ))
            }
        };
        let subjects = match v.get("subjects") {
            None => BTreeSet::new(),
            Some(Value::List(l)) => l
                .iter()
                .map(|x| {
                    x.as_str().map(str::to_string).ok_or_else(|| {
                        NexusError::new(
                            ErrorCode::InvalidSchema,
                            "observer subjects must hold strings",
                        )
                    })
                })
                .collect::<Result<BTreeSet<_>>>()?,
            Some(_) => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    "observer subjects must be a list",
                ))
            }
        };
        Ok(Observer {
            id,
            unrestricted,
            policies,
            subjects,
        })
    }
}

/// Whether `observer` may read `event`: by its visibility policy, or, for a witnessed event, by having been
/// there, itself or one of the subjects it reads for ([`Observer::subjects`]). The one rule every provider and
/// consumer applies (NEXUS §8: scoped reads through the observer token).
pub fn event_readable(event: &Event, observer: &Observer) -> bool {
    observer.may_read(&event.visibility)
        || (event.visibility == WITNESSED
            && event.witnessed_by().any(|w| w == observer.id || observer.subjects.contains(w)))
}

/// Which events a read returns (NEXUS §8 `filter`): a tick range, one entity the event is about (its actor or
/// one of its subjects), one event type, one correlation id. A field left out matches everything. One shape for
/// every journal (EDICT's filtered journal query of spec 20 is this).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventFilter {
    pub min_tick: Option<Tick>,
    pub max_tick: Option<Tick>,
    pub entity_id: Option<String>,
    pub event_type: Option<String>,
    pub correlation_id: Option<String>,
}

impl EventFilter {
    /// Every event.
    pub fn any() -> Self {
        EventFilter::default()
    }

    /// One event type.
    pub fn of_type(event_type: &str) -> Self {
        EventFilter {
            event_type: Some(event_type.into()),
            ..EventFilter::default()
        }
    }

    /// Whether `event` passes the filter: each set field must match.
    pub fn matches(&self, event: &Event) -> bool {
        if self.min_tick.map_or(false, |t| event.tick < t)
            || self.max_tick.map_or(false, |t| event.tick > t)
        {
            return false;
        }
        if let Some(et) = &self.event_type {
            if &event.event_type != et {
                return false;
            }
        }
        if let Some(corr) = &self.correlation_id {
            if event.correlation_id.as_deref() != Some(corr.as_str()) {
                return false;
            }
        }
        if let Some(ent) = &self.entity_id {
            let about = event.actor_id.as_deref() == Some(ent.as_str())
                || event.subject_ids.iter().any(|s| s == ent);
            if !about {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionPage {
    pub frontier: Frontier,
    pub items: Vec<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventPage {
    /// The events themselves, shared with whoever else holds them: a page copies none.
    pub events: Vec<Shared<Event>>,
    /// Cursor to resume from; advances past invisible events too.
    pub next_cursor: Cursor,
    pub frontier: Frontier,
}

/// A page of events in labels and typed slots ([`Provider::read_typed`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypedPage {
    pub events: Vec<Shared<crate::typed::TypedEvent>>,
    /// Cursor to resume from; advances past invisible events too.
    pub next_cursor: Cursor,
    pub frontier: Frontier,
}

/// An append-only journal kept by one authority (NEXUS §10): sequences are assigned at commitment, an event is never
/// rewritten, and reads follow the cursor contract of [`Provider::read_events`]. It keeps a bounded history (NEXUS
/// §20: "Configure maximum ... retained history"): the oldest events beyond the retention are dropped, and a reader
/// whose cursor is behind what is kept is answered `HistoryGap`, never a page with a hole in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    source: String,
    scope: String,
    /// The sequence of the last event committed: the journal's head cursor.
    head: Cursor,
    /// The tick of the last event committed.
    tick: Tick,
    events: std::collections::VecDeque<Shared<Event>>,
    retention: usize,
}

impl Journal {
    /// The journal `scope` ([`journal`]) of the authority `source`, keeping every event until a retention is set.
    pub fn new(source: &str, scope: &str) -> Self {
        Journal {
            source: source.into(),
            scope: scope.into(),
            head: 0,
            tick: 0,
            events: Default::default(),
            retention: usize::MAX,
        }
    }

    /// How many events the journal keeps at most ([`set_retention`](Self::set_retention)).
    pub fn retention(&self) -> usize {
        self.retention
    }

    /// Keeps at most the last `events` events from now on. At least one is kept.
    pub fn set_retention(&mut self, events: usize) -> Result<()> {
        if events == 0 {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                "a journal keeps at least one event",
            ));
        }
        self.retention = events;
        self.trim();
        Ok(())
    }

    fn trim(&mut self) {
        while self.events.len() > self.retention {
            self.events.pop_front();
        }
    }

    /// The cursor before the oldest event kept: a read from before it is `HistoryGap`.
    pub fn retained_from(&self) -> Cursor {
        self.head - self.events.len() as Cursor
    }

    /// Whether the journal still keeps the event `event_id`.
    pub fn contains(&self, event_id: &str) -> bool {
        self.events.iter().any(|e| e.event_id == event_id)
    }

    /// Commits `event`: its `source`, `sequence` and `event_id` (`<source>:<scope>:<sequence>`) are the journal's to
    /// assign, whatever it came with. Returns the event as committed, which the journal and the caller share.
    pub fn append(&mut self, mut event: Event) -> Shared<Event> {
        self.head += 1;
        self.tick = event.tick;
        event.source = self.source.clone();
        event.sequence = self.head;
        event.event_id = format!("{}:{}:{}", self.source, self.scope, self.head);
        let event = Shared::new(event);
        self.events.push_back(event.clone());
        self.trim();
        event
    }

    pub fn frontier(&self) -> Frontier {
        Frontier {
            revision: crate::id::Revision(format!("{}:{}:{}", self.source, self.scope, self.head)),
            cursor: self.head,
            tick: self.tick,
        }
    }

    /// A page of the journal, as [`Provider::read_events`] defines it: `StaleCursor` beyond the head, `HistoryGap`
    /// from before what is kept; the range examined is bounded by `through` and `limit`, and `next_cursor` passes what
    /// the filter and the observer leave out (I-16).
    pub fn read(
        &self,
        after: Cursor,
        through: Option<Cursor>,
        filter: &EventFilter,
        observer: &Observer,
        limit: usize,
    ) -> Result<EventPage> {
        let through = through.unwrap_or(self.head);
        if after > self.head || through > self.head {
            return Err(NexusError::new(
                ErrorCode::StaleCursor,
                format!(
                    "cursor beyond the head {} of the {} journal",
                    self.head, self.scope
                ),
            ));
        }
        if after < self.retained_from() && after < through {
            return Err(NexusError::new(
                ErrorCode::HistoryGap,
                format!(
                    "the {} journal is kept from cursor {}; {after} is before it",
                    self.scope,
                    self.retained_from()
                ),
            )
            .with_details(Value::map([
                ("retained_from", (self.retained_from() as i64).into()),
                ("head", (self.head as i64).into()),
            ])));
        }
        let mut events = Vec::new();
        let mut next_cursor = after;
        // The sequences have no gaps, so what follows the cursor is found, not looked for.
        let first = self.events.partition_point(|e| e.sequence <= after);
        for e in self.events.range(first..).take_while(|e| e.sequence <= through).take(limit) {
            next_cursor = e.sequence;
            if event_readable(e, observer) && filter.matches(e) {
                events.push(e.clone());
            }
        }
        Ok(EventPage {
            events,
            next_cursor,
            frontier: self.frontier(),
        })
    }

    /// The journal's state for a checkpoint (NEXUS §18): its head, its tick and the events it keeps.
    pub fn to_value(&self) -> Value {
        Value::map([
            ("head", (self.head as i64).into()),
            ("tick", self.tick.into()),
            (
                "events",
                Value::List(self.events.iter().map(|e| e.to_value()).collect()),
            ),
        ])
    }

    /// Restores what [`to_value`](Self::to_value) wrote into this journal, whose source, scope and retention stay.
    /// Everything is read before anything is changed; events that are not this journal's own consecutive tail are
    /// refused.
    pub fn restore(&mut self, state: &Value) -> Result<()> {
        let bad = |m: &str| {
            NexusError::new(
                ErrorCode::InvalidSchema,
                format!("{} journal checkpoint: {m}", self.scope),
            )
        };
        let head = u64::try_from(crate::message::req_int(state, "head")?)
            .map_err(|_| bad("head must not be negative"))?;
        let tick = crate::message::req_int(state, "tick")?;
        let list = crate::message::req(state, "events")?
            .as_list()
            .ok_or_else(|| bad("events must be a list"))?;
        let events = list
            .iter()
            .map(|e| Event::from_value(e).map(Shared::new))
            .collect::<Result<std::collections::VecDeque<_>>>()?;
        if events.len() as u64 > head {
            return Err(bad("more events than its head"));
        }
        let first = head - events.len() as u64;
        for (i, e) in events.iter().enumerate() {
            let sequence = first + i as u64 + 1;
            if e.sequence != sequence
                || e.source != self.source
                || e.event_id != format!("{}:{}:{sequence}", self.source, self.scope)
            {
                return Err(bad(&format!(
                    "event {} is not this journal's event {sequence}",
                    e.event_id
                )));
            }
        }
        self.head = head;
        self.tick = tick;
        self.events = events;
        self.trim();
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationResult {
    pub ok: bool,
    pub code: Option<ErrorCode>,
    pub message: String,
}

impl ValidationResult {
    pub fn ok() -> Self {
        ValidationResult {
            ok: true,
            code: None,
            message: String::new(),
        }
    }
    pub fn fail(e: &NexusError) -> Self {
        ValidationResult {
            ok: false,
            code: Some(e.code),
            message: e.message.clone(),
        }
    }
}

pub trait Provider {
    /// Optional complete change feed for EntityAvailable and entity type
    /// answers at this frontier. Return None on uncertainty, lost history,
    /// access changes or a different label space. Only publish permitted keys.
    fn entity_hooks(&self, _after: Option<crate::HookCursor>, _at: Option<&Frontier>, _observer: &Observer, _labels: &crate::Labels) -> Option<crate::EntityHooks> {
        None
    }

    /// Optional complete change feed for the answers to [`SharedQuery::Relationship`] at this frontier, under the
    /// same terms as [`Self::entity_hooks`].
    fn relation_hooks(&self, _after: Option<crate::HookCursor>, _at: Option<&Frontier>, _observer: &Observer, _labels: &crate::Labels) -> Option<crate::RelationHooks> {
        None
    }

    /// Optional: whether [`SharedQuery::EntitiesOfType`] would list the entity under `entity_type` at this frontier,
    /// for a reader that asks about one entity. `None` is no answer, and the reader asks for the list instead.
    fn entity_is(&self, _entity_id: &str, _entity_type: &str, _at: Option<&Frontier>, _observer: &Observer) -> Option<bool> {
        None
    }

    fn describe(&self) -> ServiceDescriptor;
    fn get_frontier(&self, scope: &str) -> Result<Frontier>;
    fn query_at(
        &self,
        frontier: Option<&Frontier>,
        query: &Value,
        observer: &Observer,
    ) -> Result<ProjectionPage>;
    /// The events of the journal `scope` ([`journal`]) after `after` through `through` (none: through the current
    /// frontier) that pass `filter` and that `observer` may read (NEXUS §8, §10). `limit` bounds the range of the
    /// journal examined, so `next_cursor` is at most `after + limit`; the page may hold fewer events once
    /// visibility and the filter apply, and `next_cursor` still advances past them (I-16). `StaleCursor` when
    /// `after` or `through` is beyond the journal's head; `UnknownReference` for a journal the provider does not
    /// keep. A read changes nothing.
    fn read_events(
        &self,
        scope: &str,
        after: Cursor,
        through: Option<Cursor>,
        filter: &EventFilter,
        observer: &Observer,
        limit: usize,
    ) -> Result<EventPage>;

    /// Names things in the wire's label space from now on, and reads and writes typed messages by its schemas: what a
    /// composition tells each of its parts once, at load, so that a label is the same number in all of them. The
    /// default does nothing: a part that keeps no labels speaks text, and every typed call is made from it.
    fn join_wire(&mut self, _wire: &crate::typed::Wire) {}

    /// As [`read_events`](Self::read_events), each event in labels and typed slots over `wire`
    /// ([`crate::typed`]): what an engine reads without parsing text. A provider that keeps its journal in that form
    /// answers from it; this makes the typed form from the text one, so every provider speaks both.
    #[allow(clippy::too_many_arguments)]
    fn read_typed(
        &self,
        scope: &str,
        after: Cursor,
        through: Option<Cursor>,
        filter: &EventFilter,
        observer: &Observer,
        limit: usize,
        wire: &crate::typed::Wire,
    ) -> Result<TypedPage> {
        let page = self.read_events(scope, after, through, filter, observer, limit)?;
        Ok(TypedPage { events: page.events.iter().map(|event| Shared::new(wire.event(event))).collect(), next_cursor: page.next_cursor, frontier: page.frontier })
    }

    fn validate(&self, _intent: &Intent) -> Result<ValidationResult> {
        Err(NexusError::new(ErrorCode::Unsupported, "validate"))
    }
    fn submit(&mut self, _intent: &Intent) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::Unsupported, "submit"))
    }
    /// As [`submit`](Self::submit), of an intent in labels and typed slots over `wire`. A provider that reads the
    /// typed form takes it as it is; this hands it on in text.
    fn submit_typed(&mut self, intent: &crate::typed::TypedIntent, wire: &crate::typed::Wire) -> Result<Receipt> {
        self.submit(&wire.text_intent(intent))
    }
    fn status(&self, _operation_id: &str) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::Unsupported, "status"))
    }
    /// Cancels an operation not yet resolved (NEXUS 8 `action.cancel`). Under
    /// [`WITHDRAW_REASON`](crate::contract::WITHDRAW_REASON) the operation is withdrawn: answered `cancelled`, then
    /// forgotten, its id free for a new submission.
    fn cancel(&mut self, _operation_id: &str, _reason: &str) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::Unsupported, "cancel"))
    }
}

/// Deployment profile kind (spec 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ProfileKind {
    /// One engine and its required providers; the host is the clock.
    SingleLibrary,
    #[default]
    InProcess,
    /// An external world provider and the selected behaviour and progression engines.
    ExternalWorld,
    /// Specified (NEXUS §3: "Selected engines behind transport adapters") and not built: transports and remote
    /// deployment are deferred by owner ruling D3 (a). The kind is nameable (a host reads it from data) but no
    /// registry, bus or composition activates it: each answers `Unsupported` (NX-R01.T5: "Unsupported deployment
    /// modes are explicitly documented and not advertised").
    Remote,
    /// Read-only profile: world-changing requests are rejected.
    Observation,
    /// Isolated analysis profile: live dispatch is forbidden (I-19).
    Analysis,
}

impl ProfileKind {
    /// The name of the kind as data and as the README lists it.
    pub fn as_str(self) -> &'static str {
        match self {
            ProfileKind::SingleLibrary => "single_library",
            ProfileKind::InProcess => "in_process",
            ProfileKind::ExternalWorld => "external_world",
            ProfileKind::Remote => "remote",
            ProfileKind::Observation => "observation",
            ProfileKind::Analysis => "analysis",
        }
    }

    /// The kinds a registry, a bus and a composition activate.
    pub const SUPPORTED: [ProfileKind; 5] = [
        ProfileKind::SingleLibrary,
        ProfileKind::InProcess,
        ProfileKind::ExternalWorld,
        ProfileKind::Observation,
        ProfileKind::Analysis,
    ];

    /// Whether this kind can be activated; `Remote` cannot (D3 (a)).
    pub fn supported(self) -> bool {
        self != ProfileKind::Remote
    }

    /// `Unsupported` for `Remote`, naming the ruling; `Ok` for the rest.
    pub fn check_supported(self) -> Result<()> {
        if self.supported() {
            Ok(())
        } else {
            Err(NexusError::new(ErrorCode::Unsupported, format!("the Remote deployment profile is specified (NEXUS §3) and not built: transports and remote deployment are deferred by owner ruling D3 (a); the supported profiles are {:?}", ProfileKind::SUPPORTED.iter().map(|k| k.as_str()).collect::<Vec<_>>())))
        }
    }
}

/// A profile declares deployment mode and, per engine type, the capabilities and the schemas it requires.
#[derive(Clone, Debug, Default)]
pub struct Profile {
    pub kind: ProfileKind,
    pub required: BTreeMap<String, BTreeSet<String>>,
    /// The schemas a service of each engine type must declare in its descriptor (`ServiceDescriptor::schemas`) for
    /// the profile to activate (I-04).
    pub required_schemas: BTreeMap<String, BTreeSet<String>>,
}

impl Profile {
    /// The profile as data: its kind (by [`ProfileKind::as_str`]), the capabilities and schemas it requires of each
    /// engine type. Read back with [`from_value`](Self::from_value).
    pub fn to_value(&self) -> Value {
        let sets = |m: &BTreeMap<String, BTreeSet<String>>| {
            Value::Map(
                m.iter()
                    .map(|(k, v)| {
                        (
                            k.into(),
                            Value::List(v.iter().map(|s| s.as_str().into()).collect()),
                        )
                    })
                    .collect(),
            )
        };
        Value::map([
            ("kind", self.kind.as_str().into()),
            ("required", sets(&self.required)),
            ("required_schemas", sets(&self.required_schemas)),
        ])
    }

    /// The profile [`to_value`](Self::to_value) wrote; an unknown kind is `InvalidSchema`.
    pub fn from_value(v: &Value) -> Result<Self> {
        let kind = match v.get("kind").and_then(Value::as_str) {
            Some("single_library") => ProfileKind::SingleLibrary,
            Some("in_process") => ProfileKind::InProcess,
            Some("external_world") => ProfileKind::ExternalWorld,
            Some("remote") => ProfileKind::Remote,
            Some("observation") => ProfileKind::Observation,
            Some("analysis") => ProfileKind::Analysis,
            other => {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    format!("unknown profile kind {other:?}"),
                ))
            }
        };
        let sets = |key: &str| -> Result<BTreeMap<String, BTreeSet<String>>> {
            let mut out = BTreeMap::new();
            match v.get(key) {
                None | Some(Value::Null) => {}
                Some(Value::Map(m)) => {
                    for (engine, list) in m {
                        let list = list.as_list().ok_or_else(|| {
                            NexusError::new(
                                ErrorCode::InvalidSchema,
                                format!("{key}.{engine} must be a list"),
                            )
                        })?;
                        let mut entries = BTreeSet::new();
                        for x in list {
                            let s = x.as_str().filter(|s| !s.is_empty()).ok_or_else(|| {
                                NexusError::new(
                                    ErrorCode::InvalidSchema,
                                    format!("{key}.{engine} entries must be non-empty strings"),
                                )
                            })?;
                            entries.insert(s.to_string());
                        }
                        out.insert(engine.to_string(), entries);
                    }
                }
                Some(_) => {
                    return Err(NexusError::new(
                        ErrorCode::InvalidSchema,
                        format!("{key} must be an object"),
                    ))
                }
            }
            Ok(out)
        };
        Ok(Profile {
            kind,
            required: sets("required")?,
            required_schemas: sets("required_schemas")?,
        })
    }

    pub fn of(kind: ProfileKind) -> Self {
        Profile {
            kind,
            required: BTreeMap::new(),
            required_schemas: BTreeMap::new(),
        }
    }

    pub fn require(mut self, engine_type: &str, caps: &[&str]) -> Self {
        self.required
            .entry(engine_type.into())
            .or_default()
            .extend(caps.iter().map(|c| c.to_string()));
        self
    }

    /// Requires that a service of `engine_type` declares each of `schemas` (I-04).
    pub fn require_schemas(mut self, engine_type: &str, schemas: &[&str]) -> Self {
        self.required_schemas
            .entry(engine_type.into())
            .or_default()
            .extend(schemas.iter().map(|s| s.to_string()));
        self
    }
}

/// Separator between a lease's base scope (e.g. an actor) and a declared partition (e.g. an operation type) in
/// [`Lease::scope`] (EDICT Addendum 01 ED-A020: disjoint authority scopes; NEXUS §7, §9, I-14).
pub const LEASE_SCOPE_SEP: char = '#';

/// Revocable execution lease with monotonic fencing epoch (spec 4, 7, 13, I-14).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    pub scope: String,
    pub holder: String,
    pub epoch: u64,
    pub active: bool,
}

impl Lease {
    /// The base scope (actor/entity) of this lease, stripped of any partition suffix.
    pub fn base_scope(&self) -> &str {
        LeaseManager::split_scope(&self.scope).0
    }

    /// The declared partition (e.g. operation type) of this lease, or `None` for a whole-scope lease.
    pub fn partition(&self) -> Option<&str> {
        LeaseManager::split_scope(&self.scope).1
    }
}

#[derive(Clone, Debug, Default)]
pub struct LeaseManager {
    leases: BTreeMap<String, Lease>,
}

impl LeaseManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds the canonical composite lease key for `(scope, partition)` (ED-A020: explicit disjoint partition of a
    /// base scope, such as `(actor, operation_type)`). Refuses empty segments or segments containing
    /// [`LEASE_SCOPE_SEP`] (`InvalidSchema`).
    pub fn scoped_key(scope: &str, partition: &str) -> Result<String> {
        if scope.is_empty() || partition.is_empty() {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                "a scoped lease names both a scope and a partition",
            ));
        }
        if scope.contains(LEASE_SCOPE_SEP) || partition.contains(LEASE_SCOPE_SEP) {
            return Err(NexusError::new(
                ErrorCode::InvalidSchema,
                format!(
                    "a scoped lease's scope and partition must not contain '{LEASE_SCOPE_SEP}'"
                ),
            ));
        }
        Ok(format!("{scope}{LEASE_SCOPE_SEP}{partition}"))
    }

    /// Splits a lease key into `(base_scope, Some(partition))` for a partitioned lease, or `(key, None)` for a
    /// whole-scope lease.
    pub fn split_scope(key: &str) -> (&str, Option<&str>) {
        match key.split_once(LEASE_SCOPE_SEP) {
            Some((s, p)) => (s, Some(p)),
            None => (key, None),
        }
    }

    /// Grants a new lease for `scope` if no active lease exists, incrementing the fencing epoch.
    pub fn grant(&mut self, scope: &str, holder: &str) -> Result<Lease> {
        let next_epoch = match self.leases.get(scope) {
            Some(l) if l.active => {
                return Err(NexusError::new(
                    ErrorCode::DuplicateConflict,
                    format!(
                        "scope {scope} already leased to {} at epoch {}",
                        l.holder, l.epoch
                    ),
                ));
            }
            Some(l) => l.epoch + 1,
            None => 1,
        };
        let lease = Lease {
            scope: scope.into(),
            holder: holder.into(),
            epoch: next_epoch,
            active: true,
        };
        self.leases.insert(scope.into(), lease.clone());
        Ok(lease)
    }

    /// Grants a new lease for the disjoint partition `(scope, partition)` (ED-A020; NEXUS §7, §9). Coexists with a
    /// whole-`scope` lease and with other partitions of `scope`; refuses an already-active lease on the same
    /// `(scope, partition)` (`DuplicateConflict`), and increments the epoch on re-grant after revocation (I-14).
    pub fn grant_scoped(&mut self, scope: &str, partition: &str, holder: &str) -> Result<Lease> {
        let key = Self::scoped_key(scope, partition)?;
        self.grant(&key, holder)
    }

    /// Revokes the active lease for `scope`.
    pub fn revoke(&mut self, scope: &str) -> Result<Lease> {
        let l = self.leases.get_mut(scope).ok_or_else(|| {
            NexusError::new(ErrorCode::UnknownReference, format!("no lease for {scope}"))
        })?;
        if !l.active {
            return Err(NexusError::new(
                ErrorCode::InvalidTransition,
                format!("lease for {scope} is already revoked"),
            ));
        }
        l.active = false;
        Ok(l.clone())
    }

    /// Revokes the active lease for `(scope, partition)` (I-14).
    pub fn revoke_scoped(&mut self, scope: &str, partition: &str) -> Result<Lease> {
        let key = Self::scoped_key(scope, partition)?;
        self.revoke(&key)
    }

    /// Transfers authority at a barrier: revokes the old lease and grants a higher epoch (AUTH-006).
    pub fn transfer(&mut self, scope: &str, new_holder: &str) -> Result<Lease> {
        if self.leases.get(scope).map_or(false, |l| l.active) {
            self.revoke(scope)?;
        }
        self.grant(scope, new_holder)
    }

    /// Transfers the partition `(scope, partition)` at a barrier: revokes the old lease and grants a higher epoch
    /// (AUTH-006, I-14).
    pub fn transfer_scoped(
        &mut self,
        scope: &str,
        partition: &str,
        new_holder: &str,
    ) -> Result<Lease> {
        let key = Self::scoped_key(scope, partition)?;
        self.transfer(&key, new_holder)
    }

    /// Validates that `holder` holds the current active lease for `scope` at `epoch` (I-14).
    pub fn validate(&self, scope: &str, holder: &str, epoch: u64) -> Result<()> {
        let l = self.leases.get(scope).ok_or_else(|| {
            NexusError::new(ErrorCode::NotAuthorised, format!("no lease for {scope}"))
        })?;
        if !l.active || l.holder != holder || l.epoch != epoch {
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                format!("stale or revoked lease for {scope}: expected {}@e{} active={}, got {holder}@e{epoch}", l.holder, l.epoch, l.active),
            ));
        }
        Ok(())
    }

    /// Validates that `holder` holds the current active lease for the partition `(scope, partition)` at `epoch` (I-14).
    pub fn validate_scoped(
        &self,
        scope: &str,
        partition: &str,
        holder: &str,
        epoch: u64,
    ) -> Result<()> {
        let key = Self::scoped_key(scope, partition)?;
        self.validate(&key, holder, epoch)
    }

    pub fn current(&self, scope: &str) -> Option<&Lease> {
        self.leases.get(scope)
    }

    /// The lease for the partition `(scope, partition)`, if any (active or revoked).
    pub fn current_scoped(&self, scope: &str, partition: &str) -> Option<&Lease> {
        Self::scoped_key(scope, partition)
            .ok()
            .and_then(|k| self.leases.get(&k))
    }

    /// The lease governing `(scope, partition)` at a command fence (ED-A020; NEXUS §7, §9, I-14): an active lease on
    /// `(scope, partition)` first, then an active whole-`scope` lease second, and if neither is active any revoked
    /// lease on `(scope, partition)` or `scope` so that stale epochs remain fenced.
    pub fn effective(&self, scope: &str, partition: &str) -> Option<&Lease> {
        let scoped = self.current_scoped(scope, partition);
        if let Some(l) = scoped.filter(|l| l.active) {
            return Some(l);
        }
        let whole = self.current(scope);
        if let Some(l) = whole.filter(|l| l.active) {
            return Some(l);
        }
        scoped.or(whole)
    }

    /// Validates `(holder, epoch)` against the [`effective`](Self::effective) lease governing `(scope, partition)`.
    pub fn validate_effective(
        &self,
        scope: &str,
        partition: &str,
        holder: &str,
        epoch: u64,
    ) -> Result<()> {
        let Some(lease) = self.effective(scope, partition) else {
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                format!("no lease for {scope} ({partition})"),
            ));
        };
        self.validate(&lease.scope, holder, epoch)
    }

    /// Every partitioned lease belonging to `scope`, in key order.
    pub fn partitions_of<'a>(&'a self, scope: &'a str) -> impl Iterator<Item = &'a Lease> + 'a {
        self.leases
            .values()
            .filter(move |l| l.base_scope() == scope && l.partition().is_some())
    }

    /// Every lease, in scope order, as a checkpoint records them (NEXUS §18: lease epochs).
    pub fn iter(&self) -> impl Iterator<Item = &Lease> {
        self.leases.values()
    }

    /// Replaces every lease with those of a checkpoint. Nothing is validated against the live state: a
    /// restore reconciles at the owner (NEXUS §18).
    pub fn restore(&mut self, leases: Vec<Lease>) {
        self.leases = leases.into_iter().map(|l| (l.scope.clone(), l)).collect();
    }
}

#[derive(Default)]
pub struct Registry {
    services: BTreeMap<String, ServiceDescriptor>,
    scope_owner: BTreeMap<String, String>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a service, rejecting overlapping authority and incompatible protocol ranges.
    pub fn register(&mut self, d: ServiceDescriptor) -> Result<()> {
        if self.services.contains_key(&d.instance_id) {
            return Err(NexusError::new(
                ErrorCode::DuplicateConflict,
                format!("instance {} already registered", d.instance_id),
            ));
        }
        crate::message::negotiate((PROTOCOL, PROTOCOL), (d.protocol_min, d.protocol_max))?;
        // One clock (NEXUS §7, §11): a second service that drives its own is a second clock.
        if d.clock_mode == ClockMode::OwnClock {
            if let Some(other) = self
                .services
                .values()
                .find(|o| o.clock_mode == ClockMode::OwnClock)
            {
                return Err(NexusError::new(
                    ErrorCode::DuplicateConflict,
                    format!(
                        "{} drives its own clock and so does {}: a session has one clock",
                        d.instance_id, other.instance_id
                    ),
                ));
            }
        }
        for s in &d.authority_scopes {
            if let Some(o) = self.scope_owner.get(s) {
                return Err(NexusError::new(
                    ErrorCode::DuplicateConflict,
                    format!("scope {s} already owned by {o}"),
                ));
            }
        }
        for s in &d.authority_scopes {
            self.scope_owner.insert(s.clone(), d.instance_id.clone());
        }
        self.services.insert(d.instance_id.clone(), d);
        Ok(())
    }

    pub fn get(&self, instance_id: &str) -> Option<&ServiceDescriptor> {
        self.services.get(instance_id)
    }

    /// All registered service descriptors in canonical `instance_id` order.
    pub fn services(&self) -> impl Iterator<Item = &ServiceDescriptor> {
        self.services.values()
    }

    /// Serializes registered service descriptors in canonical `instance_id` order (NEXUS §16, §18; tw 266).
    pub fn to_value(&self) -> Value {
        Value::List(
            self.services
                .values()
                .map(ServiceDescriptor::to_value)
                .collect(),
        )
    }

    /// Reconstructs a `Registry` from its serialized descriptor list, re-validating every protocol range,
    /// clock ownership, and disjoint authority scope atomically (NEXUS §6, §7, §18; tw 266).
    pub fn from_value(v: &Value) -> Result<Self> {
        let list = v.as_list().ok_or_else(|| {
            NexusError::new(
                ErrorCode::InvalidSchema,
                "registry must be a list of service descriptors",
            )
        })?;
        let mut reg = Registry::new();
        for item in list {
            reg.register(ServiceDescriptor::from_value(item)?)?;
        }
        Ok(reg)
    }

    pub fn owner_of(&self, scope: &str) -> Option<&str> {
        self.scope_owner.get(scope).map(String::as_str)
    }

    pub fn find_with(&self, capability: &str) -> Vec<&ServiceDescriptor> {
        self.services
            .values()
            .filter(|d| d.has(capability))
            .collect()
    }

    /// Rejects activation when a required capability is absent, or a required schema is one no service of that
    /// engine type declares (`IncompatibleVersion`, I-04); never substitutes a local result.
    pub fn activate(&self, profile: &Profile) -> Result<()> {
        profile.kind.check_supported()?;
        for (engine, caps) in &profile.required {
            for cap in caps {
                if !self
                    .services
                    .values()
                    .any(|d| &d.engine_type == engine && d.has(cap))
                {
                    return Err(NexusError::new(
                        ErrorCode::MissingCapability,
                        format!("profile requires {engine} capability {cap}"),
                    ));
                }
            }
        }
        for (engine, schemas) in &profile.required_schemas {
            for schema in schemas {
                if !self
                    .services
                    .values()
                    .any(|d| &d.engine_type == engine && d.schemas.iter().any(|s| s == schema))
                {
                    return Err(NexusError::new(
                        ErrorCode::IncompatibleVersion,
                        format!("profile requires schema {schema} of {engine}, which no registered {engine} service declares"),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// In-process composition: providers addressed by instance id.
#[derive(Default)]
pub struct LocalBus {
    pub registry: Registry,
    pub leases: LeaseManager,
    profile_kind: ProfileKind,
    providers: BTreeMap<String, Box<dyn Provider>>,
}

impl LocalBus {
    pub fn new() -> Self {
        Self::default()
    }

    /// A bus under `kind`. The kind is checked when the profile is activated
    /// ([`activate_profile`](Self::activate_profile)) and enforced on every write: a bus under the unsupported
    /// `Remote` kind refuses `submit` and `cancel` with `Unsupported` (NX-R01.T5).
    pub fn with_profile(kind: ProfileKind) -> Self {
        LocalBus {
            profile_kind: kind,
            ..Self::default()
        }
    }

    pub fn profile_kind(&self) -> ProfileKind {
        self.profile_kind
    }

    /// Activates the bus's profile: `Unsupported` for `Remote`, else the profile's required capabilities and schemas
    /// against the attached services (NEXUS §3: "Reject activation when a required capability is absent").
    pub fn activate_profile(&self) -> Result<()> {
        self.profile_kind.check_supported()?;
        self.registry.activate(&Profile::of(self.profile_kind))
    }

    pub fn attach(&mut self, p: Box<dyn Provider>) -> Result<()> {
        let d = p.describe();
        self.registry.register(d.clone())?;
        self.providers.insert(d.instance_id, p);
        Ok(())
    }

    pub fn provider(&self, id: &str) -> Result<&dyn Provider> {
        self.providers.get(id).map(|b| b.as_ref()).ok_or_else(|| {
            NexusError::new(ErrorCode::UnknownReference, format!("no provider {id}"))
        })
    }

    pub fn provider_mut(&mut self, id: &str) -> Result<&mut (dyn Provider + 'static)> {
        self.providers
            .get_mut(id)
            .map(|b| b.as_mut())
            .ok_or_else(|| {
                NexusError::new(ErrorCode::UnknownReference, format!("no provider {id}"))
            })
    }

    pub fn submit(&mut self, destination: &str, intent: &Intent) -> Result<Receipt> {
        match self.profile_kind {
            ProfileKind::Remote => {
                return Err(NexusError::new(
                    ErrorCode::Unsupported,
                    "the Remote deployment profile is not built (D3 (a))",
                ))
            }
            ProfileKind::Observation => {
                return Err(NexusError::new(
                    ErrorCode::NotAuthorised,
                    "observation profile cannot issue world-changing requests",
                ));
            }
            ProfileKind::Analysis => {
                return Err(NexusError::new(
                    ErrorCode::NotAuthorised,
                    "analysis profile cannot dispatch to live services",
                ));
            }
            _ => {}
        }
        if let Some(epoch) = intent.execution_epoch {
            if let Some(scope) = intent.actor_ref.as_deref() {
                if self.leases.current(scope).is_some() {
                    self.leases.validate(scope, &intent.issuer_id, epoch)?;
                }
            }
        }
        if !self
            .registry
            .get(destination)
            .map_or(false, |d| d.has(cap::ACTION_SUBMIT))
        {
            return Err(NexusError::new(
                ErrorCode::MissingCapability,
                format!("{destination} does not advertise action.submit"),
            ));
        }
        self.provider_mut(destination)?.submit(intent)
    }

    pub fn cancel(
        &mut self,
        destination: &str,
        operation_id: &str,
        reason: &str,
    ) -> Result<Receipt> {
        if self.profile_kind == ProfileKind::Remote {
            return Err(NexusError::new(
                ErrorCode::Unsupported,
                "the Remote deployment profile is not built (D3 (a))",
            ));
        }
        if matches!(
            self.profile_kind,
            ProfileKind::Observation | ProfileKind::Analysis
        ) {
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                "profile forbids live mutation",
            ));
        }
        if !self
            .registry
            .get(destination)
            .map_or(false, |d| d.has(cap::ACTION_CANCEL))
        {
            return Err(NexusError::new(
                ErrorCode::MissingCapability,
                format!("{destination} does not advertise action.cancel"),
            ));
        }
        self.provider_mut(destination)?.cancel(operation_id, reason)
    }
}
