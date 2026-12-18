//! Who owns which state (specification 7).
//!
//! A kind of state ("family") has one owner: whoever fills that slot in a composition, an engine or the host's
//! own code. Everyone else holds a projection and asks the owner to change it (AUTH-001, AUTH-002). Writing,
//! reading, deciding and carrying out are separate authorities. Two owners of one family are refused unless
//! each names its own partition.
//!
//! The family names are shared: every part uses the same name for the same kind of state, so an overlap can be
//! seen. A part's own instance id is the owner, never part of the family name.
//!
//! Operation types are registered in the same map (NEXUS 7: "Register ownership of each mutable field family and
//! operation type"): a grant whose family is an operation type's name (an `action` symbol) and whose authority is
//! `Execution`, partitioned by actor or not, says who carries that operation out for that actor, a narrative graph
//! that executes it directly among them (NEXUS 14; `Composition::assign_execution_authority`).

use crate::error::{ErrorCode, NexusError, Result};
use crate::message::{req, req_int, req_str};
use crate::value::Value;
use crate::vocabulary::{Symbol, SymbolKind, Vocabulary};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

pub const OWNERSHIP_FORMAT: &str = "blackaxiom.ownership";
pub const OWNERSHIP_FORMAT_VERSION: i64 = 1;

/// The kinds of state the reference profile names. A project may register further families of its own.
pub mod family {
    use super::*;

    pub const ENTITIES: &str = "world.entities";
    pub const RESOURCES: &str = "world.resources";
    pub const INSTITUTIONS: &str = "world.institutions";
    pub const MEMBERSHIPS: &str = "world.memberships";
    pub const OFFICES: &str = "world.offices";
    pub const FACTS: &str = "world.facts";
    pub const HISTORY: &str = "world.history";
    pub const RELATIONSHIPS: &str = "world.relationships";
    pub const CAPABILITIES: &str = "world.capabilities";
    /// Beliefs and goals that persist. The world's in the integrated profile; agency's when it runs alone.
    pub const BELIEFS: &str = "agent.beliefs";
    pub const GOALS: &str = "agent.goals";
    pub const MOTIVATION: &str = "agent.motivation";
    pub const WORKING_MEMORY: &str = "agent.working_memory";
    pub const PLANS: &str = "agent.plans";
    pub const ACTIVITIES: &str = "agent.activities";
    /// Who decides for an actor. Registered per actor, as a partition (AUTH-005).
    pub const DECISIONS: &str = "agent.decisions";
    pub const GRAPH_INSTANCES: &str = "narrative.graph_instances";
    pub const BINDINGS: &str = "narrative.bindings";
    pub const ASSERTIONS: &str = "narrative.assertions";
    pub const OBLIGATIONS: &str = "narrative.obligations";
    pub const DISCLOSURES: &str = "narrative.disclosures";
    pub const POSITION: &str = "physical.position";
    pub const ACKNOWLEDGMENT: &str = "presentation.acknowledgment";
    pub const TIME: &str = "time.logical";
    pub const RECEIPTS: &str = "coordination.receipts";

    /// The families the world holds for agency in the integrated profile, which agency changes by authorized updates
    /// (NEXUS 7: "Persistent beliefs and goals | PWSE, with authorized A-Life updates"): an operation that writes only
    /// these is a write of an actor's decision state, not an action an executor carries out (`compose`, B3).
    pub const AGENCY_UPDATES: [&str; 2] = [BELIEFS, GOALS];

    pub const ALL: [&str; 25] = [
        ENTITIES,
        RESOURCES,
        INSTITUTIONS,
        MEMBERSHIPS,
        OFFICES,
        FACTS,
        HISTORY,
        RELATIONSHIPS,
        CAPABILITIES,
        BELIEFS,
        GOALS,
        MOTIVATION,
        WORKING_MEMORY,
        PLANS,
        ACTIVITIES,
        DECISIONS,
        GRAPH_INSTANCES,
        BINDINGS,
        ASSERTIONS,
        OBLIGATIONS,
        DISCLOSURES,
        POSITION,
        ACKNOWLEDGMENT,
        TIME,
        RECEIPTS,
    ];

    /// The families as shared symbols, so content and descriptors name them like any other shared name.
    pub fn vocabulary() -> Vocabulary {
        let mut v = Vocabulary::new();
        for f in ALL {
            let symbol = Symbol::new(SymbolKind::AuthorityScope, f, "nexus:core", env!("CARGO_PKG_VERSION"), Value::Map(Default::default())).expect("a family name is a valid symbol");
            v.define(symbol).expect("family names are distinct");
        }
        v
    }
}

/// What a part may do with a kind of state. Only `Read` can be held by several parts at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Authority {
    Write,
    Read,
    Decision,
    Execution,
}

impl Authority {
    pub const ALL: [Authority; 4] = [Authority::Write, Authority::Read, Authority::Decision, Authority::Execution];

    pub fn as_str(self) -> &'static str {
        match self {
            Authority::Write => "write",
            Authority::Read => "read",
            Authority::Decision => "decision",
            Authority::Execution => "execution",
        }
    }

    pub fn parse(s: &str) -> Option<Authority> {
        Authority::ALL.into_iter().find(|a| a.as_str() == s)
    }

    pub(crate) fn exclusive(self) -> bool {
        self != Authority::Read
    }
}

/// One registration: `owner` holds `authority` over `family`, or over one partition of it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Grant {
    pub family: String,
    pub authority: Authority,
    pub partition: Option<String>,
    pub owner: String,
}

/// Where a grant stands among the others, as it is held or as a lookup names it, so that a lookup copies no name.
trait GrantPlace {
    fn place(&self) -> (&str, Authority, Option<&str>, &str);
}

impl GrantPlace for Grant {
    fn place(&self) -> (&str, Authority, Option<&str>, &str) {
        (&self.family, self.authority, self.partition.as_deref(), &self.owner)
    }
}

impl GrantPlace for (&str, Authority, Option<&str>, &str) {
    fn place(&self) -> (&str, Authority, Option<&str>, &str) {
        *self
    }
}

impl<'a> std::borrow::Borrow<dyn GrantPlace + 'a> for Grant {
    fn borrow(&self) -> &(dyn GrantPlace + 'a) {
        self
    }
}

impl PartialEq for dyn GrantPlace + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.place() == other.place()
    }
}

impl Eq for dyn GrantPlace + '_ {}

impl PartialOrd for dyn GrantPlace + '_ {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for dyn GrantPlace + '_ {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.place().cmp(&other.place())
    }
}

impl Grant {
    pub fn to_value(&self) -> Value {
        let mut m = std::collections::BTreeMap::new();
        m.insert("family".into(), self.family.as_str().into());
        m.insert("authority".into(), self.authority.as_str().into());
        if let Some(p) = &self.partition {
            m.insert("partition".into(), p.as_str().into());
        }
        m.insert("owner".into(), self.owner.as_str().into());
        Value::Map(m.into())
    }
}

/// Which part fills which slot. `None` means the slot is empty in this composition.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Slots {
    pub world: Option<String>,
    pub agency: Option<String>,
    pub narrative: Option<String>,
    pub host: Option<String>,
    /// Position and motion. The host's when no provider is named.
    pub physical: Option<String>,
    /// The one clock (specification 11).
    pub clock: String,
    pub coordinator: Option<String>,
}

fn invalid(message: impl Into<String>) -> NexusError {
    NexusError::new(ErrorCode::InvalidSchema, message)
}

fn scope(family: &str, partition: Option<&str>) -> String {
    match partition {
        Some(p) => format!("{family} [{p}]"),
        None => family.to_string(),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnershipMap {
    grants: BTreeSet<Grant>,
    /// The grants that name each partition, by its name, so that everything held over one actor is found without
    /// reading the rest. Kept by `put` and `take` with `grants`, never written out, and with no empty set left in
    /// it: equal grants give equal maps.
    by_partition: BTreeMap<String, BTreeSet<Grant>>,
}

impl OwnershipMap {
    pub fn new() -> OwnershipMap {
        OwnershipMap::default()
    }

    /// The reference profile of specification 7, for the slots that are filled. An empty slot's families have
    /// no owner. Who decides for each actor is not part of it: register that per actor.
    pub fn reference(slots: &Slots) -> Result<OwnershipMap> {
        if slots.clock.is_empty() {
            return Err(invalid("a composition names one clock"));
        }
        let mut map = OwnershipMap::new();
        let mut give = |families: &[&str], owner: &Option<String>| -> Result<()> {
            if let Some(owner) = owner {
                for f in families {
                    map.register(f, Authority::Write, owner, None)?;
                }
            }
            Ok(())
        };
        use family::*;
        give(&[ENTITIES, RESOURCES, INSTITUTIONS, MEMBERSHIPS, OFFICES, FACTS, HISTORY, RELATIONSHIPS, CAPABILITIES], &slots.world)?;
        // Persistent beliefs and goals: the world's when there is one, otherwise agency keeps its own.
        give(&[BELIEFS, GOALS], if slots.world.is_some() { &slots.world } else { &slots.agency })?;
        give(&[MOTIVATION, WORKING_MEMORY, PLANS, ACTIVITIES], &slots.agency)?;
        give(&[GRAPH_INSTANCES, BINDINGS, ASSERTIONS, OBLIGATIONS, DISCLOSURES], &slots.narrative)?;
        give(&[POSITION], if slots.physical.is_some() { &slots.physical } else { &slots.host })?;
        give(&[ACKNOWLEDGMENT], &slots.host)?;
        give(&[TIME], &Some(slots.clock.clone()))?;
        give(&[RECEIPTS], &slots.coordinator)?;
        Ok(map)
    }

    /// Adds a grant. Every grant enters the map here, so that `by_partition` is kept with `grants`.
    fn put(&mut self, grant: Grant) {
        if let Some(p) = &grant.partition {
            match self.by_partition.get_mut(p) {
                Some(named) => {
                    named.insert(grant.clone());
                }
                None => {
                    self.by_partition.insert(p.clone(), BTreeSet::from([grant.clone()]));
                }
            }
        }
        self.grants.insert(grant);
    }

    /// Removes a grant and says whether it was held. Every grant leaves the map here.
    fn take(&mut self, grant: &Grant) -> bool {
        if let Some(p) = &grant.partition {
            if let Some(named) = self.by_partition.get_mut(p) {
                named.remove(grant);
                if named.is_empty() {
                    self.by_partition.remove(p);
                }
            }
        }
        self.grants.remove(grant)
    }

    /// The grants at exactly this place: this family, this authority and this partition (`None`: the grants over the
    /// whole family), in the order they are held. The grants stand in the order family, authority, partition, owner,
    /// so they are read from the first at that place on.
    pub(crate) fn grants_at<'a>(&'a self, family: &'a str, authority: Authority, partition: Option<&'a str>) -> impl Iterator<Item = &'a Grant> {
        let from = (family, authority, partition, "");
        self.grants
            .range::<dyn GrantPlace, _>((Bound::Included(&from as &dyn GrantPlace), Bound::Unbounded))
            .take_while(move |g| g.family == family && g.authority == authority && g.partition.as_deref() == partition)
    }

    /// Every grant of this family and authority, whatever its partition, in the order they are held (those over the
    /// whole family first).
    fn exclusive_grants<'a>(&'a self, family: &'a str, authority: Authority) -> impl Iterator<Item = &'a Grant> {
        let from = (family, authority, None::<&str>, "");
        self.grants
            .range::<dyn GrantPlace, _>((Bound::Included(&from as &dyn GrantPlace), Bound::Unbounded))
            .take_while(move |g| g.family == family && g.authority == authority)
    }

    /// The grants that name this partition, of any family and authority.
    pub(crate) fn partitioned<'a>(&'a self, partition: &str) -> impl Iterator<Item = &'a Grant> {
        self.by_partition.get(partition).into_iter().flatten()
    }

    /// Whether exactly this grant is held.
    pub(crate) fn holds(&self, family: &str, authority: Authority, partition: Option<&str>, owner: &str) -> bool {
        let place = (family, authority, partition, owner);
        self.grants.contains::<dyn GrantPlace>(&place as &dyn GrantPlace)
    }

    /// Removes exactly this grant and says whether it was held: how a registration that is then refused is undone.
    pub(crate) fn remove_exact(&mut self, family: &str, authority: Authority, partition: Option<&str>, owner: &str) -> bool {
        self.take(&Grant { family: family.into(), authority, partition: partition.map(str::to_string), owner: owner.into() })
    }

    /// Registers `owner` for a family, or for one partition of it. A second, different owner of the same
    /// state is refused (I-05). Any number of parts may register to read.
    pub fn register(&mut self, family: &str, authority: Authority, owner: &str, partition: Option<&str>) -> Result<()> {
        if family.is_empty() || owner.is_empty() || partition == Some("") {
            return Err(invalid("a registration names a family and an owner; a partition, if given, has a name"));
        }
        if authority.exclusive() {
            // Another owner clashes when it holds the whole family, when this registration asks for the whole family,
            // or when both name the same partition. For a partition, those are the grants over the whole family and
            // then the grants at that partition: the order they are held in, so the first found is the same one.
            let another = |g: &&Grant| g.owner != owner;
            let clash = match partition {
                Some(_) => self.grants_at(family, authority, None).chain(self.grants_at(family, authority, partition)).find(another),
                None => self.exclusive_grants(family, authority).find(another),
            };
            if let Some(g) = clash {
                return Err(NexusError::new(
                    ErrorCode::DuplicateConflict,
                    format!("{} authority over {} is already held by {}; {} cannot also hold {}", authority.as_str(), scope(&g.family, g.partition.as_deref()), g.owner, owner, scope(family, partition)),
                )
                .with_details(Value::map([
                    ("family", family.into()),
                    ("authority", authority.as_str().into()),
                    ("owner", g.owner.as_str().into()),
                    ("refused", owner.into()),
                ])));
            }
        }
        self.put(Grant { family: family.into(), authority, partition: partition.map(str::to_string), owner: owner.into() });
        Ok(())
    }

    /// The one holder of an exclusive authority over a family, or over the named partition of it. Asking for
    /// a family that is split into partitions without naming one picks none.
    pub fn owner(&self, family: &str, authority: Authority, partition: Option<&str>) -> Option<&str> {
        if !authority.exclusive() {
            return None;
        }
        // The grants stand in the order family, authority, partition, owner: the first from here on is the one, or none is.
        let held = |want: Option<&str>| {
            let from = (family, authority, want, "");
            self.grants.range::<dyn GrantPlace, _>((Bound::Included(&from as &dyn GrantPlace), Bound::Unbounded)).next().filter(|g| g.family == family && g.authority == authority && g.partition.as_deref() == want)
        };
        held(partition).or_else(|| held(None)).map(|g| g.owner.as_str())
    }

    /// Everyone registered to read a family (or the named partition), not counting its owner.
    pub fn readers(&self, family: &str, partition: Option<&str>) -> Vec<&str> {
        self.grants
            .iter()
            .filter(|g| g.family == family && g.authority == Authority::Read && (g.partition.is_none() || g.partition.as_deref() == partition))
            .map(|g| g.owner.as_str())
            .collect()
    }

    /// Whether `who` holds the authority. Only the owner commits a change (AUTH-001); being able to read, or
    /// holding a copy, grants nothing (AUTH-002). With no owner registered, nobody is authorised.
    pub fn authorise(&self, family: &str, authority: Authority, who: &str, partition: Option<&str>) -> Result<()> {
        let refuse = |message: String| {
            Err(NexusError::new(ErrorCode::NotAuthorised, message).with_details(Value::map([("family", family.into()), ("authority", authority.as_str().into()), ("refused", who.into())])))
        };
        if authority == Authority::Read {
            if self.owner(family, Authority::Write, partition) == Some(who) || self.readers(family, partition).contains(&who) {
                return Ok(());
            }
            return refuse(format!("{who} is not registered to read {}", scope(family, partition)));
        }
        match self.owner(family, authority, partition) {
            Some(owner) if owner == who => Ok(()),
            Some(owner) => refuse(format!("{who} does not hold {} authority over {}: ask {owner}", authority.as_str(), scope(family, partition))),
            None => refuse(format!("nobody holds {} authority over {}", authority.as_str(), scope(family, partition))),
        }
    }

    /// Hands an exclusive authority to another part and says who held it. The caller does this at a barrier,
    /// revokes the old lease and grants a new epoch (AUTH-006); this records only who holds it now.
    pub fn transfer(&mut self, family: &str, authority: Authority, partition: Option<&str>, to: &str) -> Result<Option<String>> {
        if !authority.exclusive() {
            return Err(NexusError::new(ErrorCode::InvalidTransition, "read access is registered, not transferred"));
        }
        let held = self.exclusive_grants(family, authority).find(|g| g.partition.as_deref() == partition).cloned();
        if let Some(g) = &held {
            self.take(g);
        }
        match self.register(family, authority, to, partition) {
            Ok(()) => Ok(held.map(|g| g.owner)),
            Err(e) => {
                if let Some(g) = held {
                    self.put(g);
                }
                Err(e)
            }
        }
    }

    /// Removes the grant held over `family`/`authority` for `partition`, returning its holder; `UnknownReference`
    /// when none is held. Used to put a map back as it was after a failed transfer.
    pub fn revoke(&mut self, family: &str, authority: Authority, partition: Option<&str>) -> Result<Option<String>> {
        let held = self.exclusive_grants(family, authority).find(|g| g.partition.as_deref() == partition).cloned();
        match held {
            Some(g) => {
                self.take(&g);
                Ok(Some(g.owner))
            }
            None => Err(NexusError::new(ErrorCode::UnknownReference, format!("no {} authority over {} to revoke", authority.as_str(), scope(family, partition)))),
        }
    }

    pub fn grants(&self) -> impl Iterator<Item = &Grant> {
        self.grants.iter()
    }

    pub fn to_value(&self) -> Value {
        Value::map([
            ("format", OWNERSHIP_FORMAT.into()),
            ("format_version", OWNERSHIP_FORMAT_VERSION.into()),
            ("grants", Value::List(self.grants.iter().map(Grant::to_value).collect())),
        ])
    }

    /// Reads a map back. Each grant is registered as if new, so a file with two owners of one family is refused.
    pub fn from_value(v: &Value) -> Result<OwnershipMap> {
        if req_str(v, "format")? != OWNERSHIP_FORMAT {
            return Err(invalid(format!("not an ownership map: format is not {OWNERSHIP_FORMAT:?}")));
        }
        let version = req_int(v, "format_version")?;
        if version != OWNERSHIP_FORMAT_VERSION {
            return Err(NexusError::new(ErrorCode::IncompatibleVersion, format!("ownership map format version {version}; this reads version {OWNERSHIP_FORMAT_VERSION}")));
        }
        let mut map = OwnershipMap::new();
        for g in req(v, "grants")?.as_list().ok_or_else(|| invalid("grants must be a list"))? {
            let name = req_str(g, "authority")?;
            let authority = Authority::parse(&name).ok_or_else(|| invalid(format!("unknown authority {name:?}")))?;
            let partition = match g.get("partition") {
                None | Some(Value::Null) => None,
                Some(Value::Str(p)) => Some(p.as_str()),
                Some(_) => return Err(invalid("a grant's partition is text or null")),
            };
            map.register(&req_str(g, "family")?, authority, &req_str(g, "owner")?, partition)?;
        }
        Ok(map)
    }
}
