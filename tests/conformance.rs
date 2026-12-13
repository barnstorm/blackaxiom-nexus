//! NEXUS common protocol conformance tests (spec 22, I-04..I-24).

use nexus::{
    cap, json, Barrier, ComponentCheckpoint, CoordinatedCheckpoint, Coordinator, CoordinatorLimits,
    ErrorCode, Frontier, Intent, LocalBus, Profile, ProfileKind, Revision, ServiceDescriptor,
    TxDecision, Value,
};
use std::collections::BTreeMap;

/// I-24: Canonical encoding cross-language test vectors.
#[test]
fn i24_canonical_encoding_test_vectors() {
    let vectors = [
        ("{}", "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"),
        ("[]", "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945"),
        (r#"{"b":2,"a":1}"#, &json::hash(&json::parse(r#"{"a":1,"b":2}"#).unwrap())),
    ];
    for (input, expected_hash) in vectors {
        let parsed = json::parse(input).unwrap();
        assert_eq!(json::hash(&parsed), expected_hash);
    }
    // Escaping stability
    let esc = json::parse(r#"{"s":"line1\nline2\t\"quoted\"\\"}"#).unwrap();
    assert_eq!(json::parse(&json::encode(&esc)).unwrap(), esc);
}

/// I-07, I-08, I-10, I-20, I-23: Barrier progression B0..B7, durable commit/abort decisions,
/// backpressure enforcement, and provider failure isolation.
#[test]
fn i07_i08_i20_i23_coordinator_barriers_tx_backpressure_and_isolation() {
    let mut limits = CoordinatorLimits::default();
    limits.max_in_flight = 2;
    let mut coord = Coordinator::new("session:1", limits);

    // B0..B7 progression for tick 1
    coord.begin_tick(1, "tx:1").unwrap();
    assert_eq!(coord.barrier(), Barrier::B0FreezeInputs);
    coord.advance_barrier(Barrier::B1WorldPreDecision).unwrap();
    coord.advance_barrier(Barrier::B2DecisionCollect).unwrap();
    // Out-of-order barrier rejected
    assert_eq!(coord.advance_barrier(Barrier::B1WorldPreDecision).unwrap_err().code, ErrorCode::InvalidTransition);
    coord.advance_barrier(Barrier::B3WorldCommit).unwrap();
    coord.record_tx_decision("tx:1", TxDecision::Committed);
    assert_eq!(coord.tx_decision("tx:1"), Some(TxDecision::Committed));
    coord.advance_barrier(Barrier::B4DeliverEvents).unwrap();
    coord.advance_barrier(Barrier::B5NarrativeEpoch).unwrap();
    coord.advance_barrier(Barrier::B6RouteNarrative).unwrap();
    coord.advance_barrier(Barrier::B7PublishHost).unwrap();

    // I-08: Failed world tick records Aborted decision
    coord.begin_tick(2, "tx:2").unwrap();
    coord.record_tx_decision("tx:2", TxDecision::Aborted);
    assert_eq!(coord.tx_decision("tx:2"), Some(TxDecision::Aborted));

    // I-20: Backpressure rejects excess in-flight operations cleanly
    coord.track_in_flight("op:1").unwrap();
    coord.track_in_flight("op:2").unwrap();
    assert_eq!(coord.track_in_flight("op:3").unwrap_err().code, ErrorCode::WorkLimitReached);
    coord.complete_in_flight("op:1");
    coord.track_in_flight("op:3").unwrap();

    // I-23: Failure isolation suspends only affected scope
    coord.suspend_scope("provider:remote");
    assert!(coord.is_scope_suspended("provider:remote"));
    assert!(!coord.is_scope_suspended("edict:world"));
}

/// NEXUS 11, I-08: a target tick is not refused for having been begun already. A failed tick is stepped again
/// under a new transaction (a host retries the same target after a failed step), each attempt keeps its own record,
/// and a target in the past is still refused.
#[test]
fn a_failed_tick_is_stepped_again_under_a_new_transaction_and_the_past_is_still_refused() {
    let mut coord = Coordinator::new("session:1", CoordinatorLimits::default());
    coord.begin_tick(7, "tx:1").unwrap();
    coord.advance_barrier(Barrier::B3WorldCommit).unwrap();
    coord.record_tx_decision("tx:1", TxDecision::Aborted);
    // The same tick again: accepted, at B0, under its own transaction; the first attempt's record stands.
    coord.begin_tick(7, "tx:2").unwrap();
    assert_eq!(coord.barrier(), Barrier::B0FreezeInputs);
    assert_eq!(coord.tx_decision("tx:2"), Some(TxDecision::Prepared));
    assert_eq!(coord.tx_decision("tx:1"), Some(TxDecision::Aborted));
    coord.record_tx_decision("tx:2", TxDecision::Committed);
    // The past is refused.
    assert_eq!(coord.begin_tick(6, "tx:3").unwrap_err().code, ErrorCode::PreconditionFailed);
    assert_eq!(coord.tick(), 7);
}

/// I-17, I-22: Coordinated persistence manifest verifies component checksums, unread suffixes,
/// and rejects content-hash mismatch on restore.
#[test]
fn i17_i22_coordinated_checkpoint_and_content_lock() {
    let mut cp = CoordinatedCheckpoint::new("session:1", 15);
    cp.add_component(ComponentCheckpoint {
        instance_id: "edict:1".into(),
        engine_type: "edict".into(),
        engine_version: "0.1.0".into(),
        content_hash: "hash_edict_v1".into(),
        state_hash: "st_edict".into(),
        frontier: Frontier { revision: Revision("r42".into()), cursor: 100, tick: 15 },
        unread_suffix_start: 100,
        payload: Value::map([("tick", 15.into())]),
    });
    cp.add_component(ComponentCheckpoint {
        instance_id: "omen:1".into(),
        engine_type: "omen".into(),
        engine_version: "0.1.0".into(),
        content_hash: "hash_omen_v1".into(),
        state_hash: "st_omen".into(),
        frontier: Frontier { revision: Revision("r12".into()), cursor: 95, tick: 15 },
        unread_suffix_start: 95,
        payload: Value::map([("pending", 1.into())]),
    });

    let encoded = cp.encode();
    let expected = BTreeMap::from([
        ("edict:1".into(), "hash_edict_v1".into()),
        ("omen:1".into(), "hash_omen_v1".into()),
    ]);
    let decoded = CoordinatedCheckpoint::decode_and_verify(&encoded, &expected).unwrap();
    assert_eq!(decoded.tick, 15);
    assert_eq!(decoded.components["omen:1"].unread_suffix_start, 95);

    // I-22: Mismatched content hash prevents incompatible restore
    let wrong = BTreeMap::from([("edict:1".into(), "hash_edict_v2".into())]);
    assert_eq!(CoordinatedCheckpoint::decode_and_verify(&encoded, &wrong).unwrap_err().code, ErrorCode::IncompatibleVersion);

    // Tampered manifest checksum rejected
    let tampered = encoded.replace("\"tick\":15", "\"tick\":99");
    assert_eq!(CoordinatedCheckpoint::decode_and_verify(&tampered, &expected).unwrap_err().code, ErrorCode::InvalidSchema);
}

/// I-05, I-06, I-19: Authority overlap, profile capability checks, and observation/analysis isolation on LocalBus.
#[test]
fn i05_i19_bus_profiles_and_capabilities() {
    let mut bus = LocalBus::with_profile(ProfileKind::InProcess);
    let mut d = ServiceDescriptor::new("world:1", "edict", "0.1.0");
    d.authority_scopes = vec!["world.entities".into()];
    d.capabilities.insert(cap::STATE_QUERY.into());
    bus.registry.register(d).unwrap();

    // Missing capability returns MissingCapability
    let prof = Profile::of(ProfileKind::InProcess).require("edict", &[cap::STATE_QUERY, cap::BRANCH_CLONE]);
    assert_eq!(bus.registry.activate(&prof).unwrap_err().code, ErrorCode::MissingCapability);

    let intent = Intent {
        operation_id: "op:1".into(),
        issuer_id: "host:1".into(),
        actor_ref: None,
        action_type: "core:emit".into(),
        schema_version: 1,
        effective_tick: None,
        expected_revisions: Default::default(),
        execution_epoch: None,
        parameters: Value::map([]),
    };
    // Provider registered without ACTION_SUBMIT rejected with MissingCapability
    assert_eq!(bus.submit("world:1", &intent).unwrap_err().code, ErrorCode::MissingCapability);
}

/// A narrative whose outbox is the list given, for the kit's check of the pinned shape.
struct Outbox(Vec<Value>);

impl nexus::NarrativeRunner for Outbox {
    fn run_epoch(&mut self, _world: &dyn nexus::Provider, _observer: &nexus::Observer, _budget: usize) -> nexus::Result<Value> {
        Ok(Value::Null)
    }
    fn pending_requests(&self) -> Vec<Value> {
        self.0.clone()
    }
    fn submit_narrative_input(&mut self, operation_id: &str, _input_type: &str, _payload: Value) -> nexus::Result<nexus::Receipt> {
        Ok(nexus::Receipt::new(operation_id, nexus::Status::Completed))
    }
}

/// NEXUS 12.3, 14; OM-04.T2: the shape of an entry of `NarrativeRunner::pending_requests` is the contract's
/// (`nexus::contract::PendingRequest`), and the conformance kit holds a narrative to it. `actor_id` and `graph_id` are
/// at the top level: the composition reads them there to put a request that names an actor to that actor's decision
/// authority (AUTH-003, AUTH-004); a request that names its actor only inside its parameters would go to the world
/// unasked.
#[test]
fn the_shape_of_pending_requests_is_pinned_in_the_contract_and_the_conformance_kit() {
    use nexus::conformance::check_pending_requests;
    use nexus::contract::{request_target, PendingRequest};
    let params = || Value::map([("actor_id", "actor:1".into()), ("place", "market:1".into())]);
    // An entry as a narrative with an outbox gives it: its own extra fields are allowed, and an optional field is
    // absent or null.
    let full = Value::map([
        ("request_id", "req:1".into()),
        ("instance_id", "inst:1".into()),
        ("graph_id", "graph:feud".into()),
        ("occurrence_id", "occ:7".into()),
        ("role_id", "role:rival".into()),
        ("actor_id", "actor:1".into()),
        ("target_adapter", "world".into()),
        ("action_type", "example:attend".into()),
        ("parameters", params()),
        ("created_tick", 4.into()),
        ("deadline_tick", 9.into()),
        ("correlation_id", "corr:1".into()),
        ("status", "pending".into()),
    ]);
    let r = PendingRequest::from_value(&full).unwrap();
    assert_eq!(
        r,
        PendingRequest {
            request_id: "req:1".into(),
            target_adapter: request_target::WORLD.into(),
            action_type: "example:attend".into(),
            parameters: params(),
            actor_id: Some("actor:1".into()),
            graph_id: Some("graph:feud".into()),
            occurrence_id: Some("occ:7".into()),
            role_id: Some("role:rival".into()),
            deadline_tick: Some(9),
            correlation_id: Some("corr:1".into()),
            causation_refs: Vec::new(),
        }
    );
    assert_eq!(PendingRequest::from_value(&r.to_value()).unwrap(), r, "the pinned fields round-trip");
    let with = |changes: &[(&str, Option<Value>)]| {
        let mut m = full.as_map().unwrap().clone();
        for (k, v) in changes {
            match v {
                Some(v) => m.insert(k.to_string(), v.clone()),
                None => m.remove(*k),
            };
        }
        Value::Map(m)
    };
    // No actor: the optional fields absent or null, parameters absent.
    let plain = with(&[("actor_id", Some(Value::Null)), ("graph_id", None), ("deadline_tick", Some(Value::Null)), ("role_id", None), ("parameters", None), ("request_id", Some("req:2".into()))]);
    let p = PendingRequest::from_value(&plain).unwrap();
    assert_eq!((p.actor_id, p.graph_id, p.deadline_tick, p.role_id, p.parameters), (None, None, None, None, Value::map([])));
    // A request for the host, not the world: the same shape.
    let host = with(&[("target_adapter", Some("host".into())), ("request_id", Some("req:3".into()))]);
    assert_eq!(PendingRequest::from_value(&host).unwrap().target_adapter, "host");

    check_pending_requests(&Outbox(vec![full.clone(), plain.clone(), host.clone()])).unwrap();
    check_pending_requests(&Outbox(Vec::new())).unwrap();

    // What the contract refuses, each with INVALID_SCHEMA from `from_value` and named by the kit.
    let broken: [(&str, Value); 9] = [
        ("request_id", with(&[("request_id", None)])),
        ("request_id", with(&[("request_id", Some("".into()))])),
        ("target_adapter", with(&[("target_adapter", None)])),
        ("action_type", with(&[("action_type", Some(7.into()))])),
        ("parameters", with(&[("parameters", Some("actor:1".into()))])),
        ("actor_id", with(&[("actor_id", Some(Value::map([("id", "actor:1".into())])))])),
        ("graph_id", with(&[("graph_id", Some(3.into()))])),
        ("deadline_tick", with(&[("deadline_tick", Some("soon".into()))])),
        ("correlation_id", with(&[("correlation_id", Some(Value::List(Vec::new())))])),
    ];
    for (field, entry) in broken {
        let e = PendingRequest::from_value(&entry).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidSchema, "{field}");
        assert!(e.message.contains(field), "{field}: {}", e.message);
        let said = check_pending_requests(&Outbox(vec![entry])).unwrap_err();
        assert!(said.contains(field), "the kit names {field}: {said}");
    }
    // What only the kit refuses: the list as a whole, and the two ways an actor goes unnamed.
    let said = check_pending_requests(&Outbox(vec![full.clone(), full.clone()])).unwrap_err();
    assert!(said.contains("req:1") && said.contains("more than once"), "{said}");
    let said = check_pending_requests(&Outbox(vec![with(&[("actor_id", None)])])).unwrap_err();
    assert!(said.contains("actor_id") && said.contains("top level"), "an actor named only inside the parameters: {said}");
    let said = check_pending_requests(&Outbox(vec![with(&[("actor_id", Some("actor:2".into()))])])).unwrap_err();
    assert!(said.contains("actor:1") && said.contains("actor:2"), "two different actors: {said}");
    let said = check_pending_requests(&Outbox(vec![with(&[("graph_id", None)])])).unwrap_err();
    assert!(said.contains("graph_id"), "an actor is asked in a graph's name: {said}");
}

/// I-04: "Activation rejects incompatible required schemas." NEXUS 6: "A service descriptor shall declare its ...
/// schemas"; NEXUS 3: "A profile shall declare required and optional capabilities. Reject activation when a required
/// capability is absent." A profile names the schemas it requires of an engine type; activation is refused, naming
/// the schema, unless a registered service of that type declares it.
#[test]
fn i04_activation_rejects_a_required_schema_that_no_service_declares() {
    let mut registry = nexus::Registry::new();
    let mut world = ServiceDescriptor::new("world:1", "edict", "0.1.0");
    world.schemas = vec!["core:emit".into(), "core:transfer".into()];
    registry.register(world).unwrap();
    registry.register(ServiceDescriptor::new("agency:1", "animus", "0.1.0")).unwrap();

    registry.activate(&Profile::of(ProfileKind::InProcess).require_schemas("edict", &["core:emit", "core:transfer"])).unwrap();
    let err = registry.activate(&Profile::of(ProfileKind::InProcess).require_schemas("edict", &["core:emit", "core:appoint"])).unwrap_err();
    assert_eq!(err.code, ErrorCode::IncompatibleVersion);
    assert!(err.message.contains("core:appoint") && err.message.contains("edict"), "{}", err.message);
    // Another engine type's schemas do not count, and a type with no service has none.
    assert_eq!(registry.activate(&Profile::of(ProfileKind::InProcess).require_schemas("animus", &["core:emit"])).unwrap_err().code, ErrorCode::IncompatibleVersion);
    assert_eq!(registry.activate(&Profile::of(ProfileKind::InProcess).require_schemas("omen", &["core:emit"])).unwrap_err().code, ErrorCode::IncompatibleVersion);
    // Capabilities are still checked beside them.
    assert_eq!(registry.activate(&Profile::of(ProfileKind::InProcess).require("edict", &[cap::STATE_QUERY]).require_schemas("edict", &["core:emit"])).unwrap_err().code, ErrorCode::MissingCapability);
}

/// NX-R01.T1 / NEXUS §8, §18, I-06, I-17, I-22: reusable conformance helpers for observer-scoped `query_at`
/// isolation and `Checkpoint` export/restore round-trip and tamper rejection work on any `Provider` / `Checkpoint`
/// and fail closed on broken or leaky implementations.
#[test]
fn nx_r01_t1_observer_query_and_checkpoint_conformance_helpers() {
    use nexus::conformance::{check_checkpoint_contract, check_checkpoint_restore_after, check_observer_query};
    use nexus::provider::{EventFilter, EventPage, ProjectionPage};
    use nexus::{Checkpoint, Cursor, NexusError, Observer, Provider};

    #[derive(Clone)]
    struct ConfProvider {
        revision: u64,
        public_val: i64,
        secret: String,
        deny_restricted: bool,
        leak_secret: bool,
        accept_stale_frontier: bool,
        mutate_on_query: bool,
        accept_tampered_checkpoint: bool,
        corrupt_on_failed_restore: bool,
        skip_restore_mutation: bool,
        advertise_query: bool,
        advertise_checkpoint: bool,
    }

    impl ConfProvider {
        fn good() -> Self {
            ConfProvider {
                revision: 1,
                public_val: 10,
                secret: "confidential:ledger:99".into(),
                deny_restricted: false,
                leak_secret: false,
                accept_stale_frontier: false,
                mutate_on_query: false,
                accept_tampered_checkpoint: false,
                corrupt_on_failed_restore: false,
                skip_restore_mutation: false,
                advertise_query: true,
                advertise_checkpoint: true,
            }
        }

        fn body(&self) -> Value {
            Value::map([
                ("revision", (self.revision as i64).into()),
                ("public_val", self.public_val.into()),
                ("secret", self.secret.as_str().into()),
            ])
        }
    }

    impl Provider for ConfProvider {
        fn describe(&self) -> ServiceDescriptor {
            let mut d = ServiceDescriptor::new("conf:provider:1", "custom", "0.1.0");
            if self.advertise_query {
                d.capabilities.insert(cap::STATE_QUERY.into());
            }
            if self.advertise_checkpoint {
                d.capabilities.insert(cap::CHECKPOINT_EXPORT.into());
                d.capabilities.insert(cap::CHECKPOINT_RESTORE.into());
            }
            d
        }

        fn get_frontier(&self, _scope: &str) -> nexus::Result<Frontier> {
            Ok(Frontier { revision: Revision(format!("r{}", self.revision)), cursor: self.revision, tick: self.revision as i64 })
        }

        fn query_at(&self, frontier: Option<&Frontier>, _query: &Value, observer: &Observer) -> nexus::Result<ProjectionPage> {
            let mut f = self.get_frontier("world")?;
            if let Some(req_f) = frontier {
                if *req_f != f && !self.accept_stale_frontier {
                    return Err(NexusError::new(ErrorCode::StaleCursor, "historical frontier unavailable"));
                }
            }
            if self.mutate_on_query {
                f.cursor += 1;
            }
            let privileged = observer.unrestricted || observer.policies.contains("secret:read");
            if !privileged && self.deny_restricted {
                return Err(NexusError::new(ErrorCode::NotAuthorised, "observer lacks secret:read"));
            }
            let item = if privileged || self.leak_secret {
                Value::map([("public_val", self.public_val.into()), ("secret", self.secret.as_str().into())])
            } else {
                Value::map([("public_val", self.public_val.into())])
            };
            Ok(ProjectionPage { frontier: f, items: vec![item] })
        }

        fn read_events(&self, _scope: &str, after: Cursor, _through: Option<Cursor>, _filter: &EventFilter, _observer: &Observer, _limit: usize) -> nexus::Result<EventPage> {
            Ok(EventPage { events: Vec::new(), next_cursor: after, frontier: self.get_frontier("world")? })
        }
    }

    impl Checkpoint for ConfProvider {
        fn state_hash(&self) -> String {
            json::hash(&self.body())
        }

        fn export_checkpoint(&self) -> nexus::Result<Value> {
            let body = self.body();
            let checksum = json::hash(&body);
            Ok(Value::map([("body", body), ("checksum", checksum.as_str().into())]))
        }

        fn restore_checkpoint(&mut self, checkpoint: &Value) -> nexus::Result<()> {
            let Some(body) = checkpoint.get("body") else {
                if self.corrupt_on_failed_restore {
                    self.public_val = -999;
                }
                return Err(NexusError::new(ErrorCode::InvalidSchema, "missing body"));
            };
            let Some(checksum) = checkpoint.get("checksum").and_then(Value::as_str) else {
                if self.corrupt_on_failed_restore {
                    self.public_val = -999;
                }
                return Err(NexusError::new(ErrorCode::InvalidSchema, "missing checksum"));
            };
            if json::hash(body) != checksum && !self.accept_tampered_checkpoint {
                if self.corrupt_on_failed_restore {
                    self.public_val = -999;
                }
                return Err(NexusError::new(ErrorCode::InvalidSchema, "checkpoint checksum mismatch"));
            }
            let rev = body.get("revision").and_then(Value::as_int).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "revision"))?;
            let pub_val = body.get("public_val").and_then(Value::as_int).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "public_val"))?;
            let secret = body.get("secret").and_then(Value::as_str).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "secret"))?;
            if !self.skip_restore_mutation {
                self.revision = rev as u64;
                self.public_val = pub_val;
                self.secret = secret.to_string();
            }
            Ok(())
        }
    }

    let query = Value::map([("kind", "facts".into())]);
    let restricted = Observer::scoped("observer:public", &[]);
    let privileged = Observer::scoped("observer:privileged", &["secret:read"]);
    let unrestricted = Observer::unrestricted("observer:admin");

    // Positive: filtered projection isolation passes for both scoped privileged and unrestricted observers.
    let mut good = ConfProvider::good();
    check_observer_query(&good, "world", &query, &restricted, &privileged, "confidential:ledger:99").unwrap();
    check_observer_query(&good, "world", &query, &restricted, &unrestricted, "confidential:ledger:99").unwrap();

    // Positive: NotAuthorised denial isolation also passes.
    let mut denying = ConfProvider::good();
    denying.deny_restricted = true;
    check_observer_query(&denying, "world", &query, &restricted, &privileged, "confidential:ledger:99").unwrap();

    // Negative: leaky provider, stale-frontier acceptance, frontier mismatch, missing capability, or vacuous marker all fail.
    let mut leaky = ConfProvider::good();
    leaky.leak_secret = true;
    assert!(check_observer_query(&leaky, "world", &query, &restricted, &privileged, "confidential:ledger:99").unwrap_err().contains("leaked"));

    let mut stale_ok = ConfProvider::good();
    stale_ok.accept_stale_frontier = true;
    assert!(check_observer_query(&stale_ok, "world", &query, &restricted, &privileged, "confidential:ledger:99").unwrap_err().contains("STALE_CURSOR"));

    let mut bad_frontier = ConfProvider::good();
    bad_frontier.mutate_on_query = true;
    assert!(check_observer_query(&bad_frontier, "world", &query, &restricted, &privileged, "confidential:ledger:99").is_err());

    let mut no_cap = ConfProvider::good();
    no_cap.advertise_query = false;
    assert!(check_observer_query(&no_cap, "world", &query, &restricted, &privileged, "confidential:ledger:99").unwrap_err().contains(cap::STATE_QUERY));

    // Vacuous marker not present even for privileged observer is rejected.
    assert!(check_observer_query(&good, "world", &query, &restricted, &privileged, "marker:absent").is_err());
    // Unrestricted passed as restricted observer is rejected.
    assert!(check_observer_query(&good, "world", &query, &unrestricted, &privileged, "confidential:ledger:99").is_err());

    // Positive: checkpoint round-trip + tamper rejection + rollback after state mutation.
    check_checkpoint_contract(&mut good, "world").unwrap();
    check_checkpoint_restore_after(&mut good, "world", |p| {
        p.revision += 3;
        p.public_val = 42;
        p.secret = "changed:secret".into();
        Ok(())
    })
    .unwrap();
    assert_eq!((good.revision, good.public_val, good.secret.as_str()), (1, 10, "confidential:ledger:99"));

    // Negative: checkpoint accepting tampered checksum/body is caught.
    let mut accepts_tamper = ConfProvider::good();
    accepts_tamper.accept_tampered_checkpoint = true;
    assert!(check_checkpoint_contract(&mut accepts_tamper, "world").unwrap_err().contains("tamper"));

    // Negative: failed restore mutating live state is caught.
    let mut corrupts = ConfProvider::good();
    corrupts.corrupt_on_failed_restore = true;
    assert!(check_checkpoint_contract(&mut corrupts, "world").unwrap_err().contains("mutated"));

    // Negative: restore that fails to recover earlier state after mutation is caught.
    let mut no_restore = ConfProvider::good();
    no_restore.skip_restore_mutation = true;
    assert!(check_checkpoint_restore_after(&mut no_restore, "world", |p| {
        p.public_val = 77;
        Ok(())
    })
    .is_err());

    // Negative: missing checkpoint capability advertisement is caught.
    let mut no_cp_cap = ConfProvider::good();
    no_cp_cap.advertise_checkpoint = false;
    assert!(check_checkpoint_contract(&mut no_cp_cap, "world").unwrap_err().contains(cap::CHECKPOINT_EXPORT));
}

