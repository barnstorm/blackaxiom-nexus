//! Shared topology query contract, conformance, and provider substitution tests
//! (ANIMUS §6.4, §14.3; EDICT §9; NEXUS §8; D6 follow-up; BA-CAR-002 ED-R01.T1, ED-R01.T4, ED-R01.T5).
//!
//! The six `topology.*` capability names are owned by `edict:topology` in the shared vocabulary (D6 follow-up).
//! NEXUS defines the canonical wire shapes (`TopologyQuery` and its six response types) beside `SharedQuery` so
//! any world provider — EDICT, a graph world, a spatial grid world, or a non-spatial host world — speaks one
//! contract through `&dyn nexus::Provider`, advertises only what it serves, and refuses unadvertised kinds with
//! `ErrorCode::Unsupported`.

use nexus::conformance::{check_observer_query, check_topology_contract, check_topology_substitution};
use nexus::ownership::family;
use nexus::provider::{EventPage, ProjectionPage};
use nexus::{
    builtin_vocabulary, cap, journal, topology, Advance, BalanceQuery, Composition, Cursor, DecisionCollector,
    ErrorCode, Event, EventFilter, Fact, Frontier, Intent, NexusError, Observer, Provider, Receipt, Result,
    Revision, ServiceDescriptor, SharedQuery, Slots, Status, SymbolKind, Tick, TopologyConditions, TopologyLink,
    TopologyLocation, TopologyOpportunity, TopologyProximity, TopologyQuery, TopologyRoute, Value,
};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

fn s(x: &str) -> Value {
    x.into()
}

fn canonical_probes() -> Vec<TopologyQuery> {
    vec![
        TopologyQuery::Location { location: Some("place:square".into()), within: None },
        TopologyQuery::Connectivity { from: Some("place:square".into()), to: None, who: Some("person:alice".into()) },
        TopologyQuery::Route { from: "place:square".into(), to: "place:forge".into(), who: Some("person:alice".into()) },
        TopologyQuery::Proximity { origin: "place:square".into(), max_distance: Some(10), limit: Some(5), who: Some("person:alice".into()) },
        TopologyQuery::Conditions { location: "place:forge".into(), activity: Some("example:smith".into()), who: Some("person:alice".into()) },
        TopologyQuery::Opportunities { location: Some("place:forge".into()), action: None, resource: None, who: Some("person:alice".into()) },
    ]
}

// ---------------------------------------------------------------------------
// 1. Round-trip serialization, strict schema validation, and vocabulary owner
// ---------------------------------------------------------------------------

#[test]
fn ed_r01_t1_topology_queries_and_response_shapes_round_trip_and_validate_strictly() {
    // D6 follow-up: the six names are unchanged and remain owned by `edict:topology`, not `nexus:core`.
    assert_eq!(
        topology::ALL,
        [
            "topology.locations",
            "topology.connectivity",
            "topology.route",
            "topology.proximity",
            "topology.conditions",
            "topology.opportunities",
        ]
    );
    let nx_vocab = builtin_vocabulary();
    for cap_name in topology::ALL {
        assert!(
            nx_vocab.get(SymbolKind::Capability, cap_name).is_none(),
            "D6 follow-up: NEXUS must not claim vocabulary ownership of {cap_name}"
        );
    }

    // Rule 2: wire `kind` names match ANIMUS (`location`, `route`) and EDICT (`route`) with zero second names.
    let animus_loc = TopologyQuery::Location { location: Some("mine".into()), within: None };
    assert_eq!(animus_loc.to_value(), Value::map([("kind", s("location")), ("location", s("mine"))]));
    assert_eq!(animus_loc.capability(), topology::LOCATIONS);
    assert_eq!(animus_loc.kind(), TopologyQuery::KIND_LOCATION);

    let edict_route = TopologyQuery::Route { from: "place:a".into(), to: "place:d".into(), who: None };
    assert_eq!(edict_route.to_value(), Value::map([("kind", s("route")), ("from", s("place:a")), ("to", s("place:d"))]));
    let animus_route = TopologyQuery::Route { from: "camp".into(), to: "mine".into(), who: Some("person:a".into()) };
    assert_eq!(
        animus_route.to_value(),
        Value::map([("kind", s("route")), ("from", s("camp")), ("to", s("mine")), ("who", s("person:a"))])
    );

    let all_queries = [
        TopologyQuery::Location { location: None, within: None },
        TopologyQuery::Location { location: Some("place:forge".into()), within: Some("region:town".into()) },
        TopologyQuery::Connectivity { from: None, to: None, who: None },
        TopologyQuery::Connectivity { from: Some("place:square".into()), to: Some("place:forge".into()), who: Some("person:alice".into()) },
        edict_route.clone(),
        animus_route.clone(),
        TopologyQuery::Proximity { origin: "place:square".into(), max_distance: None, limit: None, who: None },
        TopologyQuery::Proximity { origin: "place:square".into(), max_distance: Some(25), limit: Some(3), who: Some("person:alice".into()) },
        TopologyQuery::Conditions { location: "place:forge".into(), activity: None, who: None },
        TopologyQuery::Conditions { location: "place:forge".into(), activity: Some("example:smith".into()), who: Some("person:alice".into()) },
        TopologyQuery::Opportunities { location: None, action: None, resource: None, who: None },
        TopologyQuery::Opportunities {
            location: Some("place:forge".into()),
            action: Some("example:smith".into()),
            resource: Some("example:iron".into()),
            who: Some("person:alice".into()),
        },
    ];
    for q in &all_queries {
        let encoded = q.to_value();
        assert_eq!(TopologyQuery::try_from_value(&encoded).unwrap(), Some(q.clone()), "round-trip failed for {q:?}");
        assert_eq!(TopologyQuery::capability_for_kind(q.kind()), Some(q.capability()));
        // Zero clash with SharedQuery or BalanceQuery.
        assert_eq!(SharedQuery::try_from_value(&encoded).unwrap(), None, "must not clash with SharedQuery: {encoded:?}");
        assert_eq!(BalanceQuery::try_from_value(&encoded).unwrap(), None, "must not clash with BalanceQuery: {encoded:?}");
    }

    // Explicit `null` for optional query fields parses as `None`.
    let with_nulls = Value::map([("kind", s("route")), ("from", s("a")), ("to", s("b")), ("who", Value::Null)]);
    assert_eq!(
        TopologyQuery::try_from_value(&with_nulls).unwrap(),
        Some(TopologyQuery::Route { from: "a".into(), to: "b".into(), who: None })
    );

    // Non-topology queries return Ok(None).
    for other in [
        Value::Null,
        Value::map([]),
        SharedQuery::Facts { subject: None, predicate: None }.to_value(),
        BalanceQuery { account: "acct:1".into(), resource: "grain".into() }.to_value(),
        Value::map([("kind", s("custom:other"))]),
    ] {
        assert_eq!(TopologyQuery::try_from_value(&other).unwrap(), None, "expected None for {other:?}");
    }

    // Malformed topology queries fail with InvalidSchema.
    for bad in [
        Value::map([("kind", s("location")), ("location", s(""))]),
        Value::map([("kind", s("location")), ("location", 42.into())]),
        Value::map([("kind", s("location")), ("within", true.into())]),
        Value::map([("kind", s("connectivity")), ("from", 1.into())]),
        Value::map([("kind", s("connectivity")), ("to", s(""))]),
        Value::map([("kind", s("connectivity")), ("who", Value::List(vec![]))]),
        Value::map([("kind", s("route")), ("from", s("a"))]),
        Value::map([("kind", s("route")), ("from", s("")), ("to", s("b"))]),
        Value::map([("kind", s("route")), ("from", s("a")), ("to", s("b")), ("who", 7.into())]),
        Value::map([("kind", s("proximity"))]),
        Value::map([("kind", s("proximity")), ("origin", s(""))]),
        Value::map([("kind", s("proximity")), ("origin", s("a")), ("max_distance", (-1).into())]),
        Value::map([("kind", s("proximity")), ("origin", s("a")), ("max_distance", s("near"))]),
        Value::map([("kind", s("proximity")), ("origin", s("a")), ("limit", (-1).into())]),
        Value::map([("kind", s("proximity")), ("origin", s("a")), ("limit", s("five"))]),
        Value::map([("kind", s("conditions"))]),
        Value::map([("kind", s("conditions")), ("location", s(""))]),
        Value::map([("kind", s("conditions")), ("location", s("a")), ("activity", 9.into())]),
        Value::map([("kind", s("opportunities")), ("location", 5.into())]),
        Value::map([("kind", s("opportunities")), ("action", s(""))]),
        Value::map([("kind", s("opportunities")), ("resource", false.into())]),
    ] {
        assert_eq!(
            TopologyQuery::try_from_value(&bad).unwrap_err().code,
            ErrorCode::InvalidSchema,
            "expected InvalidSchema for {bad:?}"
        );
    }

    // Response shape round-trips and validation for all six capabilities.
    let loc = TopologyLocation {
        id: "place:forge".into(),
        name: Some("Town Forge".into()),
        place_type: Some("workshop".into()),
        within: Some("region:town".into()),
        capacity: Some(3),
        affordances: vec!["example:smith".into()],
        access: vec!["person:alice".into()],
        hazards: vec!["sparks".into()],
        tags: vec!["indoor".into()],
        policies: BTreeMap::from([("noise".into(), s("day_only"))]),
    };
    let loc_v = loc.to_value();
    assert_eq!(TopologyLocation::from_value(&loc_v).unwrap(), loc);
    assert_eq!(loc_v.get("type"), Some(&s("workshop")));
    assert_eq!(loc_v.get("within"), Some(&s("region:town")));
    let bare_loc = TopologyLocation::new("place:yard");
    assert_eq!(bare_loc.to_value(), Value::map([("id", s("place:yard"))]));
    assert_eq!(TopologyLocation::from_value(&bare_loc.to_value()).unwrap(), bare_loc);

    let link = TopologyLink {
        from: "place:square".into(),
        to: "place:forge".into(),
        cost: 2,
        available: true,
        distance: Some(4),
        duration: Some(3),
        risk: Some(10),
        restriction: None,
    };
    assert_eq!(TopologyLink::from_value(&link.to_value()).unwrap(), link);
    let blocked_link = TopologyLink { available: false, restriction: Some("closed".into()), ..link.clone() };
    assert_eq!(TopologyLink::from_value(&blocked_link.to_value()).unwrap(), blocked_link);

    let route = TopologyRoute {
        cost: 4,
        path: vec!["place:a".into(), "place:c".into(), "place:d".into()],
        distance: Some(12),
        duration: Some(6),
        risk: Some(50),
        restriction: None,
    };
    let route_v = route.to_value();
    assert_eq!(route_v.get("restriction"), Some(&Value::Null), "unrestricted route emits null restriction (ANIMUS RouteEstimate)");
    assert_eq!(TopologyRoute::from_value(&route_v).unwrap(), route);
    // Minimal EDICT-style {cost, path} without restriction also parses cleanly.
    let minimal_route = Value::map([("cost", 4.into()), ("path", Value::List(vec![s("place:a"), s("place:c"), s("place:d")]))]);
    assert_eq!(
        TopologyRoute::from_value(&minimal_route).unwrap(),
        TopologyRoute { cost: 4, path: vec!["place:a".into(), "place:c".into(), "place:d".into()], distance: None, duration: None, risk: None, restriction: None }
    );

    let prox = TopologyProximity {
        location: "place:forge".into(),
        distance: 5,
        unit: Some("tile".into()),
        duration: Some(2),
        risk: Some(0),
    };
    assert_eq!(TopologyProximity::from_value(&prox.to_value()).unwrap(), prox);

    let cond = TopologyConditions {
        location: "place:forge".into(),
        hazards: vec!["heat".into()],
        policies: BTreeMap::from([("smithing".into(), s("guild_only"))]),
        conditions: BTreeMap::from([("visibility".into(), 800.into())]),
        permitted: Some(false),
    };
    assert_eq!(TopologyConditions::from_value(&cond.to_value()).unwrap(), cond);
    let unknown_cond = TopologyConditions {
        location: "place:yard".into(),
        hazards: vec![],
        policies: BTreeMap::new(),
        conditions: BTreeMap::new(),
        permitted: None,
    };
    assert_eq!(unknown_cond.to_value(), Value::map([("location", s("place:yard"))]));
    assert_eq!(TopologyConditions::from_value(&unknown_cond.to_value()).unwrap(), unknown_cond);

    let opp = TopologyOpportunity {
        id: "offer:anvil".into(),
        location: "place:forge".into(),
        available: true,
        action: Some("example:smith".into()),
        resource: None,
        capacity: Some(2),
        remaining: Some(1),
        quantity: None,
        tags: vec!["craft".into()],
    };
    assert_eq!(TopologyOpportunity::from_value(&opp.to_value()).unwrap(), opp);
    let res_opp = TopologyOpportunity {
        id: "stock:forge:iron".into(),
        location: "place:forge".into(),
        available: true,
        action: None,
        resource: Some("example:iron".into()),
        capacity: None,
        remaining: None,
        quantity: Some(15),
        tags: vec![],
    };
    assert_eq!(TopologyOpportunity::from_value(&res_opp.to_value()).unwrap(), res_opp);

    // Malformed response items fail validation with InvalidSchema.
    assert_eq!(TopologyLocation::from_value(&Value::map([("id", s(""))])).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(TopologyLocation::from_value(&Value::map([("id", s("p")), ("policies", 3.into())])).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(TopologyLocation::from_value(&Value::map([("id", s("p")), ("hazards", Value::List(vec![s("")]))])).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(TopologyLink::from_value(&Value::map([("from", s("a")), ("to", s("b")), ("cost", 1.into())])).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(TopologyRoute::from_value(&Value::map([("cost", 1.into()), ("path", Value::List(vec![]))])).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(TopologyProximity::from_value(&Value::map([("location", s("a")), ("distance", (-2).into())])).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(TopologyConditions::from_value(&Value::map([("location", s("a")), ("permitted", s("yes"))])).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(TopologyOpportunity::from_value(&Value::map([("id", s("o")), ("location", s("a"))])).unwrap_err().code, ErrorCode::InvalidSchema);
}

// ---------------------------------------------------------------------------
// Non-EDICT test worlds implementing `&dyn nexus::Provider`
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct PlaceRecord {
    info: TopologyLocation,
    visibility: Option<String>,
    conditions: BTreeMap<nexus::Text, Value>,
    /// `(activity, who) -> permitted`; absent means unknown (`None`, never `true`).
    permissions: BTreeMap<(String, String), bool>,
}

#[derive(Clone)]
struct EdgeRecord {
    from: String,
    to: String,
    cost: i64,
    duration: Option<Tick>,
    risk: Option<i64>,
    open: bool,
    allowed: Vec<String>,
    visibility: Option<String>,
}

#[derive(Clone)]
struct OppRecord {
    info: TopologyOpportunity,
    allowed: Vec<String>,
    visibility: Option<String>,
}

/// Non-EDICT graph world: serves 5 of 6 topology capabilities (omits `topology.proximity`).
struct GraphWorld {
    id: String,
    rev: u64,
    tick: Tick,
    places: BTreeMap<String, PlaceRecord>,
    edges: Vec<EdgeRecord>,
    opps: Vec<OppRecord>,
}

impl GraphWorld {
    fn sample() -> Self {
        let mut places = BTreeMap::new();
        places.insert(
            "place:square".into(),
            PlaceRecord {
                info: TopologyLocation {
                    id: "place:square".into(),
                    name: Some("Square".into()),
                    place_type: Some("plaza".into()),
                    within: Some("region:town".into()),
                    capacity: Some(20),
                    affordances: vec![],
                    access: vec![],
                    hazards: vec![],
                    tags: vec!["public".into()],
                    policies: BTreeMap::new(),
                },
                visibility: None,
                conditions: BTreeMap::from([("weather".into(), s("clear"))]),
                permissions: BTreeMap::new(),
            },
        );
        places.insert(
            "place:forge".into(),
            PlaceRecord {
                info: TopologyLocation {
                    id: "place:forge".into(),
                    name: Some("Forge".into()),
                    place_type: Some("workshop".into()),
                    within: Some("region:town".into()),
                    capacity: Some(2),
                    affordances: vec!["example:smith".into()],
                    access: vec!["person:alice".into()],
                    hazards: vec!["heat".into()],
                    tags: vec!["craft".into()],
                    policies: BTreeMap::from([("example:smith".into(), s("guild_member"))]),
                },
                visibility: None,
                conditions: BTreeMap::from([("temperature".into(), 900.into())]),
                permissions: BTreeMap::from([
                    (("example:smith".into(), "person:alice".into()), true),
                    (("example:smith".into(), "person:bob".into()), false),
                ]),
            },
        );
        places.insert(
            "place:vault".into(),
            PlaceRecord {
                info: TopologyLocation {
                    id: "place:vault".into(),
                    name: Some("Hidden Vault".into()),
                    place_type: Some("vault".into()),
                    within: Some("region:town".into()),
                    capacity: Some(1),
                    affordances: vec!["example:unlock".into()],
                    access: vec!["person:warden".into()],
                    hazards: vec!["ward".into()],
                    tags: vec!["secret".into()],
                    policies: BTreeMap::from([("entry".into(), s("warden_only"))]),
                },
                visibility: Some("secret:vault".into()),
                conditions: BTreeMap::from([("seal".into(), s("armed"))]),
                permissions: BTreeMap::new(),
            },
        );
        let edges = vec![
            EdgeRecord {
                from: "place:square".into(),
                to: "place:forge".into(),
                cost: 3,
                duration: Some(3),
                risk: Some(10),
                open: true,
                allowed: vec!["person:alice".into()],
                visibility: None,
            },
            EdgeRecord {
                from: "place:square".into(),
                to: "place:vault".into(),
                cost: 1,
                duration: Some(1),
                risk: Some(50),
                open: true,
                allowed: vec![],
                visibility: Some("secret:vault".into()),
            },
        ];
        let opps = vec![
            OppRecord {
                info: TopologyOpportunity {
                    id: "offer:anvil".into(),
                    location: "place:forge".into(),
                    available: true,
                    action: Some("example:smith".into()),
                    resource: None,
                    capacity: Some(2),
                    remaining: Some(1),
                    quantity: None,
                    tags: vec!["craft".into()],
                },
                allowed: vec!["person:alice".into()],
                visibility: None,
            },
            OppRecord {
                info: TopologyOpportunity {
                    id: "stock:forge:iron".into(),
                    location: "place:forge".into(),
                    available: true,
                    action: None,
                    resource: Some("example:iron".into()),
                    capacity: None,
                    remaining: None,
                    quantity: Some(12),
                    tags: vec![],
                },
                allowed: vec![],
                visibility: None,
            },
            OppRecord {
                info: TopologyOpportunity {
                    id: "offer:vault_key".into(),
                    location: "place:vault".into(),
                    available: true,
                    action: Some("example:unlock".into()),
                    resource: None,
                    capacity: Some(1),
                    remaining: Some(1),
                    quantity: None,
                    tags: vec![],
                },
                allowed: vec![],
                visibility: Some("secret:vault".into()),
            },
        ];
        GraphWorld { id: "graph:world".into(), rev: 1, tick: 0, places, edges, opps }
    }

    fn visible(policy: &Option<String>, observer: &Observer) -> bool {
        policy.as_deref().map_or(true, |p| observer.may_read(p))
    }

    fn frontier(&self) -> Frontier {
        Frontier { revision: Revision(format!("r{}", self.rev)), cursor: self.rev, tick: self.tick }
    }

    fn close_edge(&mut self, from: &str, to: &str) {
        for e in &mut self.edges {
            if e.from == from && e.to == to {
                e.open = false;
            }
        }
        self.rev += 1;
    }

    fn close_opportunity(&mut self, id: &str) {
        for o in &mut self.opps {
            if o.info.id == id {
                o.info.available = false;
                o.info.remaining = Some(0);
            }
        }
        self.rev += 1;
    }

    fn answer_topology(&self, q: TopologyQuery, observer: &Observer) -> Result<Vec<Value>> {
        match q {
            TopologyQuery::Location { location, within } => Ok(self
                .places
                .values()
                .filter(|p| {
                    Self::visible(&p.visibility, observer)
                        && location.as_deref().map_or(true, |id| p.info.id == id)
                        && within.as_deref().map_or(true, |w| p.info.within.as_deref() == Some(w))
                })
                .map(|p| p.info.to_value())
                .collect()),
            TopologyQuery::Connectivity { from, to, who } => Ok(self
                .edges
                .iter()
                .filter(|e| {
                    Self::visible(&e.visibility, observer)
                        && self.places.get(&e.from).map_or(false, |p| Self::visible(&p.visibility, observer))
                        && self.places.get(&e.to).map_or(false, |p| Self::visible(&p.visibility, observer))
                        && from.as_deref().map_or(true, |f| e.from == f)
                        && to.as_deref().map_or(true, |t| e.to == t)
                })
                .map(|e| {
                    let restricted = if !e.open {
                        Some("closed".to_string())
                    } else if let Some(w) = &who {
                        if !e.allowed.is_empty() && !e.allowed.iter().any(|a| a == w) {
                            Some("forbidden".to_string())
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    TopologyLink {
                        from: e.from.clone(),
                        to: e.to.clone(),
                        cost: e.cost,
                        available: restricted.is_none(),
                        distance: None,
                        duration: e.duration,
                        risk: e.risk,
                        restriction: restricted,
                    }
                    .to_value()
                })
                .collect()),
            TopologyQuery::Route { from, to, who } => {
                // Only visible endpoints and visible edges participate.
                if !self.places.get(&from).map_or(false, |p| Self::visible(&p.visibility, observer))
                    || !self.places.get(&to).map_or(false, |p| Self::visible(&p.visibility, observer))
                {
                    return Ok(vec![]);
                }
                if from == to {
                    return Ok(vec![TopologyRoute {
                        cost: 0,
                        path: vec![from],
                        distance: None,
                        duration: Some(0),
                        risk: Some(0),
                        restriction: None,
                    }
                    .to_value()]);
                }
                let found = self.edges.iter().find(|e| {
                    e.from == from
                        && e.to == to
                        && Self::visible(&e.visibility, observer)
                });
                let Some(e) = found else { return Ok(vec![]) };
                let restriction = if !e.open {
                    Some("closed".to_string())
                } else if let Some(w) = &who {
                    let place_ok = self.places.get(&to).map_or(true, |p| p.info.access.is_empty() || p.info.access.iter().any(|a| a == w));
                    let edge_ok = e.allowed.is_empty() || e.allowed.iter().any(|a| a == w);
                    if !(place_ok && edge_ok) { Some("forbidden".to_string()) } else { None }
                } else {
                    None
                };
                Ok(vec![TopologyRoute {
                    cost: e.cost,
                    path: vec![from, to],
                    distance: None,
                    duration: e.duration,
                    risk: e.risk,
                    restriction,
                }
                .to_value()])
            }
            TopologyQuery::Proximity { .. } => {
                Err(NexusError::new(ErrorCode::Unsupported, "graph world has no spatial geometry (topology.proximity not supported)"))
            }
            TopologyQuery::Conditions { location, activity, who } => {
                let Some(p) = self.places.get(&location).filter(|p| Self::visible(&p.visibility, observer)) else {
                    return Ok(vec![]);
                };
                let policies = match &activity {
                    Some(act) => p.info.policies.iter().filter(|(k, _)| *k == act).map(|(k, v)| (k.clone(), v.clone())).collect(),
                    None => p.info.policies.clone(),
                };
                let permitted = match (&activity, &who) {
                    (Some(act), Some(w)) => p.permissions.get(&(act.clone(), w.clone())).copied(),
                    _ => None,
                };
                Ok(vec![TopologyConditions {
                    location: p.info.id.clone(),
                    hazards: p.info.hazards.clone(),
                    policies,
                    conditions: p.conditions.clone(),
                    permitted,
                }
                .to_value()])
            }
            TopologyQuery::Opportunities { location, action, resource, who } => Ok(self
                .opps
                .iter()
                .filter(|o| {
                    Self::visible(&o.visibility, observer)
                        && self.places.get(&o.info.location).map_or(false, |p| Self::visible(&p.visibility, observer))
                        && location.as_deref().map_or(true, |l| o.info.location == l)
                        && action.as_deref().map_or(true, |a| o.info.action.as_deref() == Some(a))
                        && resource.as_deref().map_or(true, |r| o.info.resource.as_deref() == Some(r))
                })
                .map(|o| {
                    let mut info = o.info.clone();
                    if let Some(w) = &who {
                        if !o.allowed.is_empty() && !o.allowed.iter().any(|a| a == w) {
                            info.available = false;
                        }
                    }
                    info.to_value()
                })
                .collect()),
        }
    }
}

impl Provider for GraphWorld {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new(&self.id, "graph_world", "0.1.0");
        d.authority_scopes = vec![family::ENTITIES.into(), family::FACTS.into()];
        d.capabilities = BTreeSet::from([
            cap::STATE_QUERY.into(),
            cap::HISTORY_READ.into(),
            topology::LOCATIONS.into(),
            topology::CONNECTIVITY.into(),
            topology::ROUTE.into(),
            topology::CONDITIONS.into(),
            topology::OPPORTUNITIES.into(),
        ]);
        d
    }

    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(self.frontier())
    }

    fn query_at(&self, frontier: Option<&Frontier>, query: &Value, observer: &Observer) -> Result<ProjectionPage> {
        let cur = self.frontier();
        if let Some(f) = frontier {
            if *f != cur {
                return Err(NexusError::new(ErrorCode::StaleCursor, format!("frontier {} is stale (current {})", f.revision.0, cur.revision.0)));
            }
        }
        if let Some(tq) = TopologyQuery::try_from_value(query)? {
            return Ok(ProjectionPage { frontier: cur, items: self.answer_topology(tq, observer)? });
        }
        if let Some(SharedQuery::Facts { .. }) = SharedQuery::try_from_value(query)? {
            return Ok(ProjectionPage { frontier: cur, items: vec![] });
        }
        let kind = query.get("kind").and_then(Value::as_str).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "missing query kind"))?;
        Err(NexusError::new(ErrorCode::Unsupported, format!("unsupported query kind {kind:?}")))
    }

    fn read_events(&self, _scope: &str, after: Cursor, _through: Option<Cursor>, _filter: &EventFilter, _observer: &Observer, _limit: usize) -> Result<EventPage> {
        Ok(EventPage { events: vec![], next_cursor: after, frontier: self.frontier() })
    }
}

/// A second independent non-EDICT world backed by 2D tile coordinates, advertising all 6 capabilities
/// including `topology.proximity` while exposing only opaque location IDs and quantities on the wire.
struct SpatialWorld {
    inner: GraphWorld,
    coords: BTreeMap<String, (i64, i64)>,
}

impl SpatialWorld {
    fn sample() -> Self {
        let mut inner = GraphWorld::sample();
        inner.id = "spatial:world".into();
        let coords = BTreeMap::from([
            ("place:square".into(), (0, 0)),
            ("place:forge".into(), (3, 4)), // Manhattan distance 7
            ("place:vault".into(), (1, 1)), // Manhattan distance 2 (concealed unless secret:vault)
        ]);
        SpatialWorld { inner, coords }
    }
}

impl Provider for SpatialWorld {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = self.inner.describe();
        d.engine_type = "spatial_world".into();
        d.capabilities.insert(topology::PROXIMITY.into());
        d
    }

    fn get_frontier(&self, scope: &str) -> Result<Frontier> {
        self.inner.get_frontier(scope)
    }

    fn query_at(&self, frontier: Option<&Frontier>, query: &Value, observer: &Observer) -> Result<ProjectionPage> {
        let cur = self.inner.frontier();
        if let Some(f) = frontier {
            if *f != cur {
                return Err(NexusError::new(ErrorCode::StaleCursor, "stale frontier"));
            }
        }
        if let Some(TopologyQuery::Proximity { origin, max_distance, limit, .. }) = TopologyQuery::try_from_value(query)? {
            let Some(&(ox, oy)) = self
                .coords
                .get(&origin)
                .filter(|_| self.inner.places.get(&origin).map_or(false, |p| GraphWorld::visible(&p.visibility, observer)))
            else {
                return Ok(ProjectionPage { frontier: cur, items: vec![] });
            };
            let mut entries: Vec<(i64, String)> = self
                .coords
                .iter()
                .filter(|(id, _)| {
                    id.as_str() != origin
                        && self.inner.places.get(id.as_str()).map_or(false, |p| GraphWorld::visible(&p.visibility, observer))
                })
                .map(|(id, (x, y))| ((x - ox).abs() + (y - oy).abs(), id.clone()))
                .filter(|(d, _)| max_distance.map_or(true, |cap| *d <= cap))
                .collect();
            entries.sort();
            if let Some(n) = limit {
                entries.truncate(n);
            }
            let items = entries
                .into_iter()
                .map(|(distance, location)| {
                    TopologyProximity { location, distance, unit: Some("tile".into()), duration: Some(distance), risk: Some(0) }.to_value()
                })
                .collect();
            return Ok(ProjectionPage { frontier: cur, items });
        }
        self.inner.query_at(frontier, query, observer)
    }

    fn read_events(&self, scope: &str, after: Cursor, through: Option<Cursor>, filter: &EventFilter, observer: &Observer, limit: usize) -> Result<EventPage> {
        self.inner.read_events(scope, after, through, filter, observer, limit)
    }
}

/// A non-spatial world (e.g. abstract card game, NEXUS §21) advertising zero `topology.*` capabilities.
struct CardWorld;

impl Provider for CardWorld {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new("cards:world", "card_world", "0.1.0");
        d.authority_scopes = vec![family::FACTS.into()];
        d.capabilities = BTreeSet::from([cap::STATE_QUERY.into(), cap::HISTORY_READ.into()]);
        d
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(Frontier { revision: Revision("r0".into()), cursor: 0, tick: 0 })
    }
    fn query_at(&self, frontier: Option<&Frontier>, query: &Value, _observer: &Observer) -> Result<ProjectionPage> {
        let cur = self.get_frontier(journal::WORLD)?;
        if let Some(f) = frontier {
            if *f != cur {
                return Err(NexusError::new(ErrorCode::StaleCursor, "stale frontier"));
            }
        }
        if let Some(SharedQuery::Facts { .. }) = SharedQuery::try_from_value(query)? {
            return Ok(ProjectionPage {
                frontier: cur,
                items: vec![Fact::new("deck:1", "cards_left", 52.into(), 0, "r0", "cards:world").to_value()],
            });
        }
        if let Some(tq) = TopologyQuery::try_from_value(query)? {
            return Err(NexusError::new(ErrorCode::Unsupported, format!("{} not supported by non-spatial world", tq.capability())));
        }
        Err(NexusError::new(ErrorCode::Unsupported, "unsupported query"))
    }
    fn read_events(&self, _scope: &str, after: Cursor, _through: Option<Cursor>, _filter: &EventFilter, _observer: &Observer, _limit: usize) -> Result<EventPage> {
        Ok(EventPage { events: vec![], next_cursor: after, frontier: self.get_frontier(journal::WORLD)? })
    }
}

// ---------------------------------------------------------------------------
// 2. Contract-level serving, refusal, observer scoping, and invalidation
// ---------------------------------------------------------------------------

#[test]
fn ed_r01_t1_t4_non_edict_providers_serve_refuse_and_conform_to_topology_contract() {
    let mut graph = GraphWorld::sample();
    let spatial = SpatialWorld::sample();
    let cards = CardWorld;
    let probes = canonical_probes();
    let priv_obs = Observer::unrestricted("host");
    let pub_obs = Observer::scoped("person:alice", &[]);

    // All three non-EDICT providers pass the reusable topology conformance check.
    check_topology_contract(&graph, journal::WORLD, &probes, &priv_obs).unwrap();
    check_topology_contract(&spatial, journal::WORLD, &probes, &priv_obs).unwrap();
    check_topology_contract(&cards, journal::WORLD, &probes, &priv_obs).unwrap();

    // Non-spatial world still serves SharedQuery::Facts while refusing all 6 topology kinds.
    let card_facts = cards.query_at(None, &SharedQuery::Facts { subject: None, predicate: None }.to_value(), &pub_obs).unwrap();
    assert_eq!(card_facts.items.len(), 1);
    for q in &probes {
        assert_eq!(cards.query_at(None, &q.to_value(), &pub_obs).unwrap_err().code, ErrorCode::Unsupported);
    }

    // GraphWorld advertises 5 capabilities and refuses unadvertised topology.proximity with Unsupported.
    assert!(!graph.describe().has(topology::PROXIMITY));
    assert_eq!(
        graph
            .query_at(None, &TopologyQuery::Proximity { origin: "place:square".into(), max_distance: Some(10), limit: None, who: None }.to_value(), &priv_obs)
            .unwrap_err()
            .code,
        ErrorCode::Unsupported
    );

    // Observer scoping: concealed place:vault, its link, route, conditions, and opportunity are hidden from pub_obs.
    check_observer_query(
        &graph,
        journal::WORLD,
        &TopologyQuery::Location { location: None, within: Some("region:town".into()) }.to_value(),
        &pub_obs,
        &priv_obs,
        "place:vault",
    )
    .unwrap();
    check_observer_query(
        &graph,
        journal::WORLD,
        &TopologyQuery::Connectivity { from: Some("place:square".into()), to: None, who: None }.to_value(),
        &pub_obs,
        &priv_obs,
        "place:vault",
    )
    .unwrap();
    check_observer_query(
        &graph,
        journal::WORLD,
        &TopologyQuery::Route { from: "place:square".into(), to: "place:vault".into(), who: None }.to_value(),
        &pub_obs,
        &priv_obs,
        "place:vault",
    )
    .unwrap();
    check_observer_query(
        &graph,
        journal::WORLD,
        &TopologyQuery::Conditions { location: "place:vault".into(), activity: None, who: None }.to_value(),
        &pub_obs,
        &priv_obs,
        "ward",
    )
    .unwrap();
    check_observer_query(
        &graph,
        journal::WORLD,
        &TopologyQuery::Opportunities { location: None, action: None, resource: None, who: None }.to_value(),
        &pub_obs,
        &priv_obs,
        "offer:vault_key",
    )
    .unwrap();
    // SpatialWorld also hides place:vault from proximity queries for restricted observers.
    check_observer_query(
        &spatial,
        journal::WORLD,
        &TopologyQuery::Proximity { origin: "place:square".into(), max_distance: Some(10), limit: Some(5), who: None }.to_value(),
        &pub_obs,
        &priv_obs,
        "place:vault",
    )
    .unwrap();

    // Unknown permission stays None (never interpreted as permitted = true).
    let cond_unknown = graph
        .query_at(
            None,
            &TopologyQuery::Conditions { location: "place:forge".into(), activity: Some("example:unknown_act".into()), who: Some("person:alice".into()) }.to_value(),
            &pub_obs,
        )
        .unwrap();
    let parsed_cond = TopologyConditions::from_value(&cond_unknown.items[0]).unwrap();
    assert_eq!(parsed_cond.permitted, None, "unknown activity permission must stay None, not true");

    // Known permission for alice vs bob.
    let cond_bob = graph
        .query_at(
            None,
            &TopologyQuery::Conditions { location: "place:forge".into(), activity: Some("example:smith".into()), who: Some("person:bob".into()) }.to_value(),
            &pub_obs,
        )
        .unwrap();
    assert_eq!(TopologyConditions::from_value(&cond_bob.items[0]).unwrap().permitted, Some(false));

    // Mutation immediately updates query results and invalidates prior frontier with StaleCursor.
    let before = graph.get_frontier(journal::WORLD).unwrap();
    let route_q = TopologyQuery::Route { from: "place:square".into(), to: "place:forge".into(), who: Some("person:alice".into()) }.to_value();
    let opp_q = TopologyQuery::Opportunities { location: Some("place:forge".into()), action: Some("example:smith".into()), resource: None, who: Some("person:alice".into()) }.to_value();
    assert_eq!(TopologyRoute::from_value(&graph.query_at(Some(&before), &route_q, &pub_obs).unwrap().items[0]).unwrap().restriction, None);
    assert!(TopologyOpportunity::from_value(&graph.query_at(Some(&before), &opp_q, &pub_obs).unwrap().items[0]).unwrap().available);

    graph.close_edge("place:square", "place:forge");
    graph.close_opportunity("offer:anvil");
    assert_eq!(graph.query_at(Some(&before), &route_q, &pub_obs).unwrap_err().code, ErrorCode::StaleCursor);
    assert_eq!(
        TopologyRoute::from_value(&graph.query_at(None, &route_q, &pub_obs).unwrap().items[0]).unwrap().restriction.as_deref(),
        Some("closed")
    );
    assert!(!TopologyOpportunity::from_value(&graph.query_at(None, &opp_q, &pub_obs).unwrap().items[0]).unwrap().available);
}

// ---------------------------------------------------------------------------
// 3. Provider substitution through `&dyn nexus::Provider` + negative checks
// ---------------------------------------------------------------------------

/// Provider-agnostic consumer reading topology purely through `&dyn Provider`.
fn query_shared_topology(world: &dyn Provider, observer: &Observer) -> (TopologyLocation, Vec<TopologyLink>, TopologyRoute, TopologyConditions, Vec<TopologyOpportunity>, Option<Vec<TopologyProximity>>) {
    let loc_page = world.query_at(None, &TopologyQuery::Location { location: Some("place:forge".into()), within: None }.to_value(), observer).unwrap();
    let loc = TopologyLocation::from_value(&loc_page.items[0]).unwrap();

    let conn_page = world
        .query_at(None, &TopologyQuery::Connectivity { from: Some("place:square".into()), to: None, who: Some("person:alice".into()) }.to_value(), observer)
        .unwrap();
    let links: Vec<TopologyLink> = conn_page.items.iter().map(|v| TopologyLink::from_value(v).unwrap()).collect();

    let route_page = world
        .query_at(None, &TopologyQuery::Route { from: "place:square".into(), to: "place:forge".into(), who: Some("person:alice".into()) }.to_value(), observer)
        .unwrap();
    let route = TopologyRoute::from_value(&route_page.items[0]).unwrap();

    let cond_page = world
        .query_at(None, &TopologyQuery::Conditions { location: "place:forge".into(), activity: Some("example:smith".into()), who: Some("person:alice".into()) }.to_value(), observer)
        .unwrap();
    let cond = TopologyConditions::from_value(&cond_page.items[0]).unwrap();

    let opp_page = world
        .query_at(None, &TopologyQuery::Opportunities { location: Some("place:forge".into()), action: None, resource: None, who: Some("person:alice".into()) }.to_value(), observer)
        .unwrap();
    let opps: Vec<TopologyOpportunity> = opp_page.items.iter().map(|v| TopologyOpportunity::from_value(v).unwrap()).collect();

    let prox_q = TopologyQuery::Proximity { origin: "place:square".into(), max_distance: Some(10), limit: Some(5), who: Some("person:alice".into()) }.to_value();
    let prox = if world.describe().has(topology::PROXIMITY) {
        let p = world.query_at(None, &prox_q, observer).unwrap();
        Some(p.items.iter().map(|v| TopologyProximity::from_value(v).unwrap()).collect())
    } else {
        assert_eq!(world.query_at(None, &prox_q, observer).unwrap_err().code, ErrorCode::Unsupported);
        None
    };
    (loc, links, route, cond, opps, prox)
}

#[test]
fn ed_r01_t4_provider_substitution_and_conformance_negative_cases() {
    let graph = GraphWorld::sample();
    let spatial = SpatialWorld::sample();
    let cards = CardWorld;
    let probes = canonical_probes();
    let obs = Observer::scoped("person:alice", &[]);

    // Reusable substitution check confirms identical answers on all 5 shared advertised capabilities.
    check_topology_substitution(&graph, &spatial, journal::WORLD, &probes, &obs).unwrap();

    // One provider-agnostic client drives both implementations through `&dyn Provider`.
    let (g_loc, g_links, g_route, g_cond, g_opps, g_prox) = query_shared_topology(&graph, &obs);
    let (s_loc, s_links, s_route, s_cond, s_opps, s_prox) = query_shared_topology(&spatial, &obs);
    assert_eq!(g_loc, s_loc);
    assert_eq!(g_links, s_links);
    assert_eq!(g_route, s_route);
    assert_eq!(g_cond, s_cond);
    assert_eq!(g_opps, s_opps);
    assert_eq!(g_prox, None);
    let near = s_prox.expect("spatial world advertises and answers proximity");
    assert_eq!(near, vec![TopologyProximity { location: "place:forge".into(), distance: 7, unit: Some("tile".into()), duration: Some(7), risk: Some(0) }]);

    // Negative cases: the conformance helpers catch every contract violation.
    // 1. Incomplete probe set (fewer than all 6 capabilities) is rejected as vacuous.
    assert!(check_topology_contract(&graph, journal::WORLD, &probes[..3], &obs).is_err());
    // 2. Zero shared topology capabilities between two providers is rejected as vacuous.
    assert!(check_topology_substitution(&graph, &cards, journal::WORLD, &probes, &obs).is_err());
    // 3. Disagreement on a shared advertised capability fails substitution.
    let mut mutated_graph = GraphWorld::sample();
    mutated_graph.close_edge("place:square", "place:forge");
    assert!(check_topology_substitution(&mutated_graph, &spatial, journal::WORLD, &probes, &obs).is_err());

    // 4. Broken provider returning Ok([]) instead of Unsupported for unadvertised proximity fails conformance.
    struct BadUnadvertised(GraphWorld);
    impl Provider for BadUnadvertised {
        fn describe(&self) -> ServiceDescriptor { self.0.describe() }
        fn get_frontier(&self, scope: &str) -> Result<Frontier> { self.0.get_frontier(scope) }
        fn query_at(&self, f: Option<&Frontier>, q: &Value, o: &Observer) -> Result<ProjectionPage> {
            if let Some(TopologyQuery::Proximity { .. }) = TopologyQuery::try_from_value(q)? {
                return Ok(ProjectionPage { frontier: self.0.frontier(), items: vec![] });
            }
            self.0.query_at(f, q, o)
        }
        fn read_events(&self, s: &str, a: Cursor, t: Option<Cursor>, fl: &EventFilter, o: &Observer, l: usize) -> Result<EventPage> {
            self.0.read_events(s, a, t, fl, o, l)
        }
    }
    assert!(check_topology_contract(&BadUnadvertised(GraphWorld::sample()), journal::WORLD, &probes, &obs).is_err());

    // 5. Broken provider returning malformed response items fails conformance.
    struct BadShape(GraphWorld);
    impl Provider for BadShape {
        fn describe(&self) -> ServiceDescriptor { self.0.describe() }
        fn get_frontier(&self, scope: &str) -> Result<Frontier> { self.0.get_frontier(scope) }
        fn query_at(&self, f: Option<&Frontier>, q: &Value, o: &Observer) -> Result<ProjectionPage> {
            if let Some(TopologyQuery::Route { .. }) = TopologyQuery::try_from_value(q)? {
                return Ok(ProjectionPage { frontier: self.0.frontier(), items: vec![Value::map([("cost", 3.into())])] });
            }
            self.0.query_at(f, q, o)
        }
        fn read_events(&self, s: &str, a: Cursor, t: Option<Cursor>, fl: &EventFilter, o: &Observer, l: usize) -> Result<EventPage> {
            self.0.read_events(s, a, t, fl, o, l)
        }
    }
    assert!(check_topology_contract(&BadShape(GraphWorld::sample()), journal::WORLD, &probes, &obs).is_err());

    // 6. Broken provider advertising topology.* without state.query fails conformance.
    struct MissingStateQuery(GraphWorld);
    impl Provider for MissingStateQuery {
        fn describe(&self) -> ServiceDescriptor {
            let mut d = self.0.describe();
            d.capabilities.remove(cap::STATE_QUERY);
            d
        }
        fn get_frontier(&self, scope: &str) -> Result<Frontier> { self.0.get_frontier(scope) }
        fn query_at(&self, f: Option<&Frontier>, q: &Value, o: &Observer) -> Result<ProjectionPage> { self.0.query_at(f, q, o) }
        fn read_events(&self, s: &str, a: Cursor, t: Option<Cursor>, fl: &EventFilter, o: &Observer, l: usize) -> Result<EventPage> {
            self.0.read_events(s, a, t, fl, o, l)
        }
    }
    assert!(check_topology_contract(&MissingStateQuery(GraphWorld::sample()), journal::WORLD, &probes, &obs).is_err());

    // 7. Broken provider returning InvalidSchema (instead of Unsupported) for unadvertised proximity fails conformance (ED-R01.T5).
    struct InvalidSchemaForUnadvertised(GraphWorld);
    impl Provider for InvalidSchemaForUnadvertised {
        fn describe(&self) -> ServiceDescriptor { self.0.describe() }
        fn get_frontier(&self, scope: &str) -> Result<Frontier> { self.0.get_frontier(scope) }
        fn query_at(&self, f: Option<&Frontier>, q: &Value, o: &Observer) -> Result<ProjectionPage> {
            if let Some(TopologyQuery::Proximity { .. }) = TopologyQuery::try_from_value(q)? {
                return Err(NexusError::new(ErrorCode::InvalidSchema, "wrong code"));
            }
            self.0.query_at(f, q, o)
        }
        fn read_events(&self, s: &str, a: Cursor, t: Option<Cursor>, fl: &EventFilter, o: &Observer, l: usize) -> Result<EventPage> {
            self.0.read_events(s, a, t, fl, o, l)
        }
    }
    assert!(check_topology_contract(&InvalidSchemaForUnadvertised(GraphWorld::sample()), journal::WORLD, &probes, &obs).is_err());

    // 8. Broken provider ignoring stale frontiers fails conformance.
    struct IgnoresStaleFrontier(GraphWorld);
    impl Provider for IgnoresStaleFrontier {
        fn describe(&self) -> ServiceDescriptor { self.0.describe() }
        fn get_frontier(&self, scope: &str) -> Result<Frontier> { self.0.get_frontier(scope) }
        fn query_at(&self, _f: Option<&Frontier>, q: &Value, o: &Observer) -> Result<ProjectionPage> {
            self.0.query_at(None, q, o)
        }
        fn read_events(&self, s: &str, a: Cursor, t: Option<Cursor>, fl: &EventFilter, o: &Observer, l: usize) -> Result<EventPage> {
            self.0.read_events(s, a, t, fl, o, l)
        }
    }
    assert!(check_topology_contract(&IgnoresStaleFrontier(GraphWorld::sample()), journal::WORLD, &probes, &obs).is_err());

    // 9. Broken provider mutating its frontier during a query fails conformance.
    struct MutatesOnQuery {
        inner: GraphWorld,
        extra_rev: Cell<u64>,
    }
    impl Provider for MutatesOnQuery {
        fn describe(&self) -> ServiceDescriptor { self.inner.describe() }
        fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
            let r = self.inner.rev + self.extra_rev.get();
            Ok(Frontier { revision: Revision(format!("r{r}")), cursor: r, tick: self.inner.tick })
        }
        fn query_at(&self, f: Option<&Frontier>, q: &Value, o: &Observer) -> Result<ProjectionPage> {
            let page = self.inner.query_at(f, q, o)?;
            self.extra_rev.set(self.extra_rev.get() + 1);
            Ok(page)
        }
        fn read_events(&self, s: &str, a: Cursor, t: Option<Cursor>, fl: &EventFilter, o: &Observer, l: usize) -> Result<EventPage> {
            self.inner.read_events(s, a, t, fl, o, l)
        }
    }
    assert!(check_topology_contract(&MutatesOnQuery { inner: GraphWorld::sample(), extra_rev: Cell::new(0) }, journal::WORLD, &probes, &obs).is_err());

    // SpatialWorld proximity filtering: max_distance, limit, deterministic ordering, and observer scoping.
    let priv_obs = Observer::unrestricted("host");
    let near_all = spatial
        .query_at(None, &TopologyQuery::Proximity { origin: "place:square".into(), max_distance: Some(10), limit: None, who: None }.to_value(), &priv_obs)
        .unwrap();
    let near_ids: Vec<(String, i64)> = near_all
        .items
        .iter()
        .map(|v| {
            let p = TopologyProximity::from_value(v).unwrap();
            (p.location, p.distance)
        })
        .collect();
    assert_eq!(near_ids, vec![("place:vault".into(), 2), ("place:forge".into(), 7)], "ordered by increasing distance");

    let near_one = spatial
        .query_at(None, &TopologyQuery::Proximity { origin: "place:square".into(), max_distance: Some(10), limit: Some(1), who: None }.to_value(), &priv_obs)
        .unwrap();
    assert_eq!(near_one.items.len(), 1);
    assert_eq!(TopologyProximity::from_value(&near_one.items[0]).unwrap().location, "place:vault");

    let near_close_pub = spatial
        .query_at(None, &TopologyQuery::Proximity { origin: "place:square".into(), max_distance: Some(5), limit: None, who: None }.to_value(), &obs)
        .unwrap();
    assert!(near_close_pub.items.is_empty(), "vault at distance 2 is concealed from pub_obs and forge at 7 exceeds max_distance 5");

    // Substitution also holds under the unrestricted observer (including concealed place:vault on all 5 shared kinds).
    check_topology_substitution(&graph, &spatial, journal::WORLD, &probes, &priv_obs).unwrap();
}

// ---------------------------------------------------------------------------
// 4. End-to-end substitution inside `Composition::step_tick` (B2 -> B3 path)
// ---------------------------------------------------------------------------

impl Advance for GraphWorld {
    fn advance_to(&mut self, target: Tick, _budget: usize) -> Result<Frontier> {
        self.tick = target;
        Ok(self.frontier())
    }
}

impl Advance for SpatialWorld {
    fn advance_to(&mut self, target: Tick, budget: usize) -> Result<Frontier> {
        self.inner.advance_to(target, budget)
    }
}

struct WritableWorld<W> {
    world: W,
    submitted: Vec<Intent>,
}

impl<W: Provider> Provider for WritableWorld<W> {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = self.world.describe();
        d.capabilities.insert(cap::ACTION_SUBMIT.into());
        d.capabilities.insert(cap::ACTION_STATUS.into());
        d.schemas.push("example:smith".into());
        d
    }
    fn get_frontier(&self, scope: &str) -> Result<Frontier> { self.world.get_frontier(scope) }
    fn query_at(&self, f: Option<&Frontier>, q: &Value, o: &Observer) -> Result<ProjectionPage> { self.world.query_at(f, q, o) }
    fn read_events(&self, s: &str, a: Cursor, t: Option<Cursor>, fl: &EventFilter, o: &Observer, l: usize) -> Result<EventPage> {
        self.world.read_events(s, a, t, fl, o, l)
    }
    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        self.submitted.push(intent.clone());
        Ok(Receipt::new(&intent.operation_id, Status::Completed))
    }
}

impl<W: Provider + Advance> Advance for WritableWorld<W> {
    fn advance_to(&mut self, target: Tick, budget: usize) -> Result<Frontier> {
        self.world.advance_to(target, budget)
    }
}

#[derive(Default)]
struct TopologyAwareAgency {
    saw_route_cost: Option<i64>,
    saw_proximity: Option<usize>,
    proximity_unsupported: bool,
}

impl DecisionCollector for TopologyAwareAgency {
    fn observer(&self) -> Option<Observer> {
        Some(Observer::scoped("person:alice", &[]))
    }
    fn collect_decisions(&mut self, tx_id: &str, tick: Tick, world: &dyn Provider, observer: &Observer, _budget: usize) -> Result<Vec<Intent>> {
        let route_page = world.query_at(
            None,
            &TopologyQuery::Route { from: "place:square".into(), to: "place:forge".into(), who: Some("person:alice".into()) }.to_value(),
            observer,
        )?;
        let route = TopologyRoute::from_value(&route_page.items[0])?;
        self.saw_route_cost = Some(route.cost);

        let prox_q = TopologyQuery::Proximity { origin: "place:square".into(), max_distance: Some(10), limit: Some(5), who: Some("person:alice".into()) }.to_value();
        if world.describe().has(topology::PROXIMITY) {
            let p = world.query_at(None, &prox_q, observer)?;
            self.saw_proximity = Some(p.items.len());
        } else {
            let err = world.query_at(None, &prox_q, observer).unwrap_err();
            self.proximity_unsupported = err.code == ErrorCode::Unsupported;
        }

        let opps = world.query_at(
            None,
            &TopologyQuery::Opportunities { location: Some("place:forge".into()), action: Some("example:smith".into()), resource: None, who: Some("person:alice".into()) }.to_value(),
            observer,
        )?;
        let opp = TopologyOpportunity::from_value(&opps.items[0])?;
        if route.restriction.is_none() && opp.available {
            Ok(vec![Intent {
                operation_id: format!("op:{tx_id}"),
                issuer_id: "agency:1".into(),
                actor_ref: None,
                action_type: opp.action.unwrap(),
                schema_version: 1,
                effective_tick: Some(tick),
                expected_revisions: BTreeMap::new(),
                execution_epoch: None,
                parameters: Value::map([("location", s(&opp.location)), ("route_cost", route.cost.into())]),
            }])
        } else {
            Ok(vec![])
        }
    }
    fn commit_decisions(&mut self, _tx_id: &str) -> Result<()> { Ok(()) }
    fn abort_decisions(&mut self, _tx_id: &str) -> Result<()> { Ok(()) }
    fn observe_events(&mut self, _events: &[nexus::Shared<Event>]) -> Result<()> { Ok(()) }
    fn apply_outcome(&mut self, _receipt: &Receipt) -> Result<()> { Ok(()) }
}

#[test]
fn ed_r01_t4_composition_step_tick_runs_identical_topology_agency_over_substituted_worlds() {
    let obs = Observer::unrestricted("host");

    // 1. Run with GraphWorld (no proximity).
    let mut gw = WritableWorld { world: GraphWorld::sample(), submitted: vec![] };
    let slots_g = Slots { clock: "host".into(), world: Some("graph:world".into()), agency: Some("agency:1".into()), ..Default::default() };
    let mut comp_g = Composition::new("sess:graph", &slots_g, &[&gw]).unwrap();
    let mut ag_g = TopologyAwareAgency::default();
    let rep_g = comp_g.step_tick(&mut gw, Some(&mut ag_g), None, &obs, 1, 100).unwrap();
    assert_eq!(rep_g.tick, 1);
    assert_eq!(ag_g.saw_route_cost, Some(3));
    assert!(ag_g.proximity_unsupported, "unadvertised proximity must return Unsupported inside B2");
    assert_eq!(ag_g.saw_proximity, None);
    assert_eq!(gw.submitted.len(), 1);
    assert_eq!(gw.submitted[0].action_type, "example:smith");
    assert_eq!(gw.submitted[0].parameters.get("route_cost"), Some(&Value::Int(3)));

    // 2. Substitute SpatialWorld (adds proximity) without changing a single line of agency or composition code.
    let mut sw = WritableWorld { world: SpatialWorld::sample(), submitted: vec![] };
    let slots_s = Slots { clock: "host".into(), world: Some("spatial:world".into()), agency: Some("agency:1".into()), ..Default::default() };
    let mut comp_s = Composition::new("sess:spatial", &slots_s, &[&sw]).unwrap();
    let mut ag_s = TopologyAwareAgency::default();
    let rep_s = comp_s.step_tick(&mut sw, Some(&mut ag_s), None, &obs, 1, 100).unwrap();
    assert_eq!(rep_s.tick, 1);
    assert_eq!(ag_s.saw_route_cost, Some(3));
    assert_eq!(ag_s.saw_proximity, Some(1), "spatial world advertises and serves proximity at B2");
    assert!(!ag_s.proximity_unsupported);
    assert_eq!(sw.submitted.len(), 1);
    assert_eq!(sw.submitted[0].action_type, gw.submitted[0].action_type);
    assert_eq!(sw.submitted[0].parameters, gw.submitted[0].parameters);
}
