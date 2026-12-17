use nexus::abi::*;
use nexus::json;
use nexus::message::{negotiate, ProtocolVersion};
use nexus::provider::{event_readable, journal, Observer, PUBLIC_POLICY, WITNESSED};
use nexus::*;
use std::collections::BTreeMap;

#[test]
fn canonical_encoding_sorts_keys_and_hashes_stably() {
    let a = json::parse(r#"{"b": 1, "a": [true, null, "x\u00e9\n"]}"#).unwrap();
    let b = json::parse(r#"{"a":[true,null,"xé\n"],"b":1}"#).unwrap();
    assert_eq!(json::encode(&a), r#"{"a":[true,null,"xé\n"],"b":1}"#);
    assert_eq!(json::hash(&a), json::hash(&b));
    // Cross-language test vector: SHA-256 of the canonical bytes `{}`.
    assert_eq!(
        json::hash(&json::parse("{}").unwrap()),
        "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
    );
}

#[test]
fn strict_parsing_rejects_bad_input() {
    for bad in [
        r#"{"a":1,"a":2}"#,
        "1.5",
        "1e3",
        "99999999999999999999",
        "-0",
        "01",
        r#""\ud800""#,
        "[1,]",
        "1 2",
        "\"a\u{1}\"",
    ] {
        assert!(json::parse(bad).is_err(), "should reject {bad:?}");
    }
    assert!(json::parse_bytes(&[b'"', 0xff, b'"']).is_err());
}

#[test]
fn absent_null_unknown_false_are_distinct() {
    let vs = [Value::Null, Value::Unknown, Value::Bool(false)];
    for (i, a) in vs.iter().enumerate() {
        for (j, b) in vs.iter().enumerate() {
            assert_eq!(i == j, json::encode(a) == json::encode(b));
        }
        assert_eq!(&json::parse(&json::encode(a)).unwrap(), a);
    }
    assert!(Value::map([]).get("k").is_none());
}

#[test]
fn identifiers_validate() {
    assert!(QualifiedId::parse("example:food").is_ok());
    assert!(QualifiedId::parse("alife:agent:17").is_ok());
    for bad in ["food", ":x", "x:", "Ex:a", "a:b c", "a:b::c"] {
        assert!(QualifiedId::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn envelope_round_trip_and_validation() {
    let env = Envelope {
        protocol: PROTOCOL,
        schema_id: "sim:action.submit".into(),
        schema_version: 1,
        message_id: "session:message:81".into(),
        session_id: "session:1".into(),
        source: "alife:1".into(),
        destination: "pwse:1".into(),
        sequence: 81,
        logical_tick: 25,
        correlation_id: "operation:32".into(),
        causation_refs: vec!["pwse:world:1:event:102".into()],
        payload: Value::map([("k", 1.into())]),
    };
    assert_eq!(Envelope::decode(&env.encode()).unwrap(), env);
    let mut v = env.to_value();
    if let Value::Map(m) = &mut v {
        m.remove("source");
    }
    assert_eq!(
        Envelope::from_value(&v).unwrap_err().code,
        ErrorCode::InvalidSchema
    );
    let bad = env.encode().replace(r#""major":1"#, r#""major":2"#);
    assert_eq!(
        Envelope::decode(&bad).unwrap_err().code,
        ErrorCode::IncompatibleVersion
    );
}

#[test]
fn version_negotiation() {
    let v = |major, minor| ProtocolVersion { major, minor };
    assert_eq!(
        negotiate((v(1, 0), v(1, 3)), (v(1, 1), v(1, 5))).unwrap(),
        v(1, 3)
    );
    assert!(negotiate((v(1, 0), v(1, 1)), (v(1, 2), v(1, 3))).is_err());
    assert!(negotiate((v(1, 0), v(1, 1)), (v(2, 0), v(2, 1))).is_err());
}

#[test]
fn intent_hash_ignores_the_operation_id_the_tick_and_the_expected_revisions() {
    let mut i = Intent {
        operation_id: "operation:1".into(),
        issuer_id: "host:a".into(),
        actor_ref: None,
        action_type: "x:y".into(),
        schema_version: 1,
        effective_tick: Some(3),
        expected_revisions: Default::default(),
        execution_epoch: Some(4),
        parameters: Value::map([("q", 5.into())]),
    };
    let h = i.payload_hash();
    i.operation_id = "operation:2".into();
    i.effective_tick = Some(9);
    i.expected_revisions.insert("edict:w1".into(), "r7".into());
    assert_eq!(
        h,
        i.payload_hash(),
        "the id, the tick and the expected revisions are not what the operation does"
    );
    i.execution_epoch = Some(5);
    assert_ne!(h, i.payload_hash(), "the execution epoch is");
    i.parameters = Value::map([("q", 6.into())]);
    assert_ne!(h, i.payload_hash());
    assert_eq!(Intent::from_value(&i.to_value()).unwrap(), i);
}

#[test]
fn registry_rejects_overlapping_authority_and_missing_capabilities() {
    let mut r = Registry::new();
    let mut a = ServiceDescriptor::new("edict:1", "edict", "0.1");
    a.authority_scopes = vec!["world.entities".into()];
    a.capabilities.insert(cap::STATE_QUERY.into());
    r.register(a).unwrap();
    let mut b = ServiceDescriptor::new("other:1", "world", "1");
    b.authority_scopes = vec!["world.entities".into()];
    assert_eq!(
        r.register(b).unwrap_err().code,
        ErrorCode::DuplicateConflict
    );
    assert!(r
        .activate(&Profile::default().require("edict", &[cap::STATE_QUERY]))
        .is_ok());
    assert!(r
        .activate(&Profile::default().require("edict", &[cap::BRANCH_CLONE]))
        .is_err());
}

#[test]
fn abi_round_trip() {
    unsafe {
        let src = br#"{"b":1,"a":2}"#;
        let mut out = NxBuffer {
            ptr: std::ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        assert_eq!(nx_canonicalize(src.as_ptr(), src.len(), &mut out), NX_OK);
        assert_eq!(
            std::slice::from_raw_parts(out.ptr, out.len),
            br#"{"a":2,"b":1}"#
        );
        nx_buffer_free(&mut out);
        assert!(out.ptr.is_null());

        let bad = b"{";
        assert_eq!(
            nx_hash(bad.as_ptr(), bad.len(), &mut out),
            ErrorCode::InvalidSchema.abi_status()
        );
        assert!(out.ptr.is_null());
        assert_eq!(nx_hash(std::ptr::null(), 3, &mut out), NX_NULL_ARGUMENT);
        assert_eq!(
            nx_hash(src.as_ptr(), 1, std::ptr::null_mut()),
            NX_NULL_ARGUMENT
        );
    }
}

#[test]
fn record_ref_and_error_details() {
    let r = RecordRef::new("edict:1", "example", "person:7").unwrap();
    assert_eq!(RecordRef::from_value(&r.to_value()).unwrap(), r);
    assert!(RecordRef::new("", "example", "x").is_err());

    let e = NexusError::new(ErrorCode::HistoryGap, "gap at cursor 12")
        .with_details(Value::map([("cursor", 12.into())]));
    assert_eq!(ErrorCode::parse("HISTORY_GAP"), Some(ErrorCode::HistoryGap));
    assert_eq!(
        ErrorCode::parse("PROVIDER_UNAVAILABLE"),
        Some(ErrorCode::ProviderUnavailable)
    );
    assert_eq!(
        ErrorCode::parse("MISSING_CAPABILITY"),
        Some(ErrorCode::MissingCapability)
    );
    let rec = Receipt::rejected("op:1", &e);
    assert_eq!(rec.details.get("cursor"), Some(&Value::Int(12)));
    let mut rec2 = Receipt::new("op:2", Status::Running);
    rec2.external_task_id = Some("task:9".into());
    assert_eq!(
        Receipt::from_value(&rec2.to_value())
            .unwrap()
            .external_task_id
            .as_deref(),
        Some("task:9")
    );
}

#[test]
fn lease_fencing_and_profile_isolation() {
    let mut lm = LeaseManager::new();
    let l1 = lm.grant("agent:1", "alife:1").unwrap();
    assert_eq!(l1.epoch, 1);
    assert!(lm.validate("agent:1", "alife:1", 1).is_ok());
    assert!(lm.grant("agent:1", "alife:2").is_err());
    // Transfer revokes old epoch and grants epoch 2 (AUTH-006, I-14)
    let l2 = lm.transfer("agent:1", "alife:2").unwrap();
    assert_eq!(l2.epoch, 2);
    assert_eq!(
        lm.validate("agent:1", "alife:1", 1).unwrap_err().code,
        ErrorCode::NotAuthorised
    );
    assert!(lm.validate("agent:1", "alife:2", 2).is_ok());

    // Observation & Analysis profiles reject live mutations (spec 3, I-19)
    let intent = Intent {
        operation_id: "op:live".into(),
        issuer_id: "host:1".into(),
        actor_ref: None,
        action_type: "core:emit".into(),
        schema_version: 1,
        effective_tick: None,
        expected_revisions: Default::default(),
        execution_epoch: None,
        parameters: Value::map([]),
    };
    let mut obs_bus = LocalBus::with_profile(ProfileKind::Observation);
    assert_eq!(
        obs_bus.submit("edict:1", &intent).unwrap_err().code,
        ErrorCode::NotAuthorised
    );
    let mut ana_bus = LocalBus::with_profile(ProfileKind::Analysis);
    assert_eq!(
        ana_bus.submit("edict:1", &intent).unwrap_err().code,
        ErrorCode::NotAuthorised
    );
}

#[test]
fn content_manifest_dependency_resolution_and_lockfile() {
    let mut reg = ContentRegistry::new();
    let base = ContentManifest::new("core:base", "1.0.0", "hash_base").unwrap();
    let mut ext = ContentManifest::new("example:settlement", "1.0.0", "hash_ext").unwrap();
    ext.dependencies.insert("core:base".into(), "1.0.0".into());
    ext.required_capabilities.insert(cap::STATE_QUERY.into());
    assert_eq!(ContentManifest::from_value(&ext.to_value()).unwrap(), ext);

    reg.add(ext).unwrap();
    // Missing dependency rejected
    assert_eq!(reg.resolve().unwrap_err().code, ErrorCode::UnknownReference);
    reg.add(base).unwrap();
    let order: Vec<&str> = reg
        .resolve()
        .unwrap()
        .into_iter()
        .map(|m| m.pack_id.as_str())
        .collect();
    assert_eq!(order, vec!["core:base", "example:settlement"]);
    assert_eq!(reg.lockfile_hash().unwrap().len(), 64);

    // Cycle rejected
    let mut cyc = ContentRegistry::new();
    let mut a = ContentManifest::new("pack:a", "1", "ha").unwrap();
    a.dependencies.insert("pack:b".into(), "1".into());
    let mut b = ContentManifest::new("pack:b", "1", "hb").unwrap();
    b.dependencies.insert("pack:a".into(), "1".into());
    cyc.add(a).unwrap();
    cyc.add(b).unwrap();
    assert_eq!(cyc.resolve().unwrap_err().code, ErrorCode::InvalidSchema);
}

#[test]
fn session_c_abi_lifecycle_and_checkpoint() {
    unsafe {
        assert_eq!(sim_abi_version(), NX_ABI_VERSION);
        let cfg = br#"{"session_id":"session:abi"}"#;
        let mut sess: *mut SimSession = std::ptr::null_mut();
        assert_eq!(
            sim_create(
                SimView {
                    data: cfg.as_ptr(),
                    len: cfg.len()
                },
                &mut sess
            ),
            NX_OK
        );
        assert!(!sess.is_null());

        let mut d = ServiceDescriptor::new("edict:1", "edict", "0.1.0");
        d.authority_scopes = vec!["edict:1.entities".into()];
        d.capabilities.insert(cap::STATE_QUERY.into());
        let d_json = json::encode(&d.to_value());
        assert_eq!(
            sim_register(
                sess,
                SimView {
                    data: d_json.as_ptr(),
                    len: d_json.len()
                }
            ),
            NX_OK
        );
        // Overlapping authority rejected via ABI
        assert_eq!(
            sim_register(
                sess,
                SimView {
                    data: d_json.as_ptr(),
                    len: d_json.len()
                }
            ),
            ErrorCode::DuplicateConflict.abi_status()
        );

        let env = Envelope {
            protocol: PROTOCOL,
            schema_id: "sim:action.submit".into(),
            schema_version: 1,
            message_id: "m:1".into(),
            session_id: "session:abi".into(),
            source: "host:1".into(),
            destination: "edict:1".into(),
            sequence: 1,
            logical_tick: 0,
            correlation_id: "op:1".into(),
            causation_refs: vec![],
            payload: Value::map([("k", 1.into())]),
        };
        let env_json = env.encode();
        // Receiving before start fails with InvalidTransition
        assert_eq!(
            sim_receive(
                sess,
                SimView {
                    data: env_json.as_ptr(),
                    len: env_json.len()
                }
            ),
            ErrorCode::InvalidTransition.abi_status()
        );

        assert_eq!(sim_start(sess), NX_OK);
        assert_eq!(sim_advance(sess, 10, 4), NX_OK);
        assert_eq!((*sess).tick, 4);
        assert_eq!(sim_advance(sess, 10, 0), NX_OK);
        assert_eq!((*sess).tick, 10);

        assert_eq!(
            sim_receive(
                sess,
                SimView {
                    data: env_json.as_ptr(),
                    len: env_json.len()
                }
            ),
            NX_OK
        );
        let mut polled = SimBuffer {
            data: std::ptr::null_mut(),
            len: 0,
        };
        assert_eq!(sim_poll(sess, &mut polled), NX_OK);
        assert!(!polled.data.is_null());
        let ack_str =
            std::str::from_utf8(std::slice::from_raw_parts(polled.data, polled.len)).unwrap();
        let ack = Envelope::decode(ack_str).unwrap();
        assert_eq!(ack.schema_id, "sim:message.ack");
        sim_buffer_free(polled);

        // Checkpoint & restore
        let mut cp = SimBuffer {
            data: std::ptr::null_mut(),
            len: 0,
        };
        assert_eq!(sim_checkpoint(sess, &mut cp), NX_OK);
        let mut restored: *mut SimSession = std::ptr::null_mut();
        assert_eq!(
            sim_restore(
                SimView {
                    data: cp.data,
                    len: cp.len
                },
                &mut restored
            ),
            NX_OK
        );
        assert_eq!((*restored).tick, 10);
        assert_eq!((*restored).session_id, "session:abi");
        assert_eq!((*restored).received.len(), 1);
        sim_buffer_free(cp);
        sim_destroy(restored);
        sim_destroy(sess);
    }
}

#[test]
fn an_intent_carries_the_revision_each_authority_is_expected_at() {
    // NEXUS 9: expected_revisions is one revision per authority (by provider instance id), not one string.
    let mut i = Intent {
        operation_id: "operation:32".into(),
        issuer_id: "alife:agent:17".into(),
        actor_ref: Some("individual:17".into()),
        action_type: "example:transfer_resource".into(),
        schema_version: 1,
        effective_tick: Some(25),
        expected_revisions: BTreeMap::from([("edict:w1".to_string(), "r108".to_string())]),
        execution_epoch: Some(4),
        parameters: Value::map([("quantity", 5.into())]),
    };
    let v = i.to_value();
    assert_eq!(
        v.get("expected_revisions"),
        Some(&Value::map([("edict:w1", "r108".into())]))
    );
    assert!(
        v.get("expected_revision").is_none(),
        "one name for the thing"
    );
    assert_eq!(Intent::from_value(&v).unwrap(), i);
    // The semantic payload is what the operation does: a retry with new expected revisions or a new tick is the
    // same operation; different parameters are not (NEXUS 9).
    let h1 = i.payload_hash();
    i.expected_revisions
        .insert("edict:w1".into(), "r109".into());
    i.effective_tick = Some(26);
    assert_eq!(i.payload_hash(), h1);
    i.parameters = Value::map([("quantity", 6.into())]);
    assert_ne!(i.payload_hash(), h1);
    i.expected_revisions.clear();
    let bare = i.to_value();
    assert!(
        bare.get("expected_revisions").is_none(),
        "none expected: nothing written, and nothing read"
    );
    assert!(Intent::from_value(&bare)
        .unwrap()
        .expected_revisions
        .is_empty());
}

#[test]
fn shared_query_asks_what_a_holder_wants() {
    // NEXUS 7 / ANIMUS A11: an agency reads a world-owned goal record through the contract, beside the events.
    let q = SharedQuery::Goals {
        holder: "individual:1".into(),
        name: Some("example:find_report".into()),
    };
    let v = q.to_value();
    assert_eq!(v.get("kind").and_then(Value::as_str), Some("goals"));
    assert_eq!(SharedQuery::try_from_value(&v).unwrap(), Some(q));
    assert_eq!(
        SharedQuery::try_from_value(
            &SharedQuery::Goals {
                holder: "individual:1".into(),
                name: None
            }
            .to_value()
        )
        .unwrap(),
        Some(SharedQuery::Goals {
            holder: "individual:1".into(),
            name: None
        })
    );
}

#[test]
fn an_event_filter_matches_each_of_its_fields_and_the_journal_scope_is_checked() {
    let ev = |tick: Tick, ty: &str, actor: Option<&str>, corr: Option<&str>| Event {
        event_id: format!("w:ev:{ty}"),
        source: "w".into(),
        sequence: 1,
        tick,
        event_type: ty.into(),
        actor_id: actor.map(str::to_string),
        subject_ids: vec!["market:2".into()],
        payload: Value::Null,
        cause_event_ids: vec![],
        correlation_id: corr.map(str::to_string),
        visibility: PUBLIC_POLICY.into(),
        schema_version: 1,
    };
    let transferred = ev(
        25,
        "resource.transferred",
        Some("individual:1"),
        Some("operation:32"),
    );
    assert!(EventFilter::any().matches(&transferred));
    assert!(EventFilter::of_type("resource.transferred").matches(&transferred));
    assert!(!EventFilter::of_type("fact.asserted").matches(&transferred));
    assert!(
        EventFilter {
            entity_id: Some("individual:1".into()),
            ..EventFilter::any()
        }
        .matches(&transferred),
        "the actor"
    );
    assert!(
        EventFilter {
            entity_id: Some("market:2".into()),
            ..EventFilter::any()
        }
        .matches(&transferred),
        "a subject"
    );
    assert!(!EventFilter {
        entity_id: Some("market:9".into()),
        ..EventFilter::any()
    }
    .matches(&transferred));
    assert!(EventFilter {
        correlation_id: Some("operation:32".into()),
        ..EventFilter::any()
    }
    .matches(&transferred));
    assert!(!EventFilter {
        min_tick: Some(26),
        ..EventFilter::any()
    }
    .matches(&transferred));
    assert!(!EventFilter {
        max_tick: Some(24),
        ..EventFilter::any()
    }
    .matches(&transferred));
    assert!(EventFilter {
        min_tick: Some(25),
        max_tick: Some(25),
        ..EventFilter::any()
    }
    .matches(&transferred));
    assert_eq!(
        (
            journal::WORLD,
            journal::DECISION,
            journal::NARRATIVE,
            journal::PRESENTATION,
            journal::COORDINATOR
        ),
        (
            "world",
            "decision",
            "narrative",
            "presentation",
            "coordinator"
        )
    );
}

#[test]
fn witnessed_events_reach_their_witnesses_and_public_events_reach_everyone() {
    // NEXUS §8, §10: one visibility rule for every provider and consumer. A public event reaches every
    // observer; a witnessed event reaches those its payload names under `witnesses`; any other policy reaches
    // only an observer that holds it. The provider filters by this before an event leaves it.
    let event = |visibility: &str, witnesses: Value| Event {
        event_id: "pwse:world:1:event:1".into(),
        source: "pwse:world:1".into(),
        sequence: 1,
        tick: 4,
        event_type: "example:brawl".into(),
        actor_id: Some("individual:1".into()),
        subject_ids: vec!["individual:2".into()],
        payload: Value::map([("witnesses", witnesses)]),
        cause_event_ids: vec![],
        correlation_id: None,
        visibility: visibility.into(),
        schema_version: 1,
    };
    let brawl = event(WITNESSED, Value::List(vec!["individual:3".into()]));
    assert!(
        event_readable(&brawl, &Observer::scoped("individual:3", &[])),
        "a witness reads it"
    );
    assert!(
        !event_readable(&brawl, &Observer::scoped("individual:9", &[])),
        "one who was not there does not"
    );
    assert!(
        !event_readable(
            &brawl,
            &Observer::scoped("individual:9", &["private:individual:9"])
        ),
        "no other policy lets it through"
    );
    assert!(
        event_readable(&brawl, &Observer::unrestricted("host")),
        "an unrestricted observer reads everything"
    );
    let open = event(PUBLIC_POLICY, Value::Null);
    assert!(event_readable(&open, &Observer::scoped("anyone", &[])));
    let own = event("private:individual:1", Value::Null);
    assert!(event_readable(
        &own,
        &Observer::scoped("individual:1", &["private:individual:1"])
    ));
    assert!(!event_readable(
        &own,
        &Observer::scoped("individual:2", &["private:individual:2"])
    ));
}

#[test]
fn nexus_owns_the_witnessed_observer_policy_as_one_name() {
    // Rule 2: EDICT, ANIMUS's reference world and OMEN read the same policy name; NEXUS defines it once.
    let v = builtin_vocabulary();
    let w = v
        .get(SymbolKind::ObserverPolicy, WITNESSED)
        .expect("witnessed policy present");
    assert_eq!(w.owner, "nexus:core");
}

#[test]
fn lease_manager_lists_and_restores_its_leases_for_a_checkpoint() {
    // NEXUS 18: a coordinated checkpoint records lease epochs. The manager can be read whole and set whole.
    let mut m = LeaseManager::new();
    let a = m.grant("agent:1", "executor:default").unwrap();
    let _b = m.grant("agent:2", "executor:embodied").unwrap();
    let listed: Vec<_> = m
        .iter()
        .map(|l| (l.scope.as_str(), l.holder.as_str(), l.epoch))
        .collect();
    assert_eq!(
        listed,
        vec![
            ("agent:1", "executor:default", 1),
            ("agent:2", "executor:embodied", 1)
        ]
    );
    let mut again = LeaseManager::new();
    again.restore(m.iter().cloned().collect());
    assert!(again
        .validate("agent:1", "executor:default", a.epoch)
        .is_ok());
    assert_eq!(
        again.transfer("agent:1", "executor:host").unwrap().epoch,
        2,
        "the restored epoch fences the next grant"
    );
    assert!(again.iter().count() == 2);
}

#[test]
fn shared_query_asks_what_a_holder_believes() {
    // NEXUS 7 / ANIMUS 6.3: an agency reads a world-owned belief store through the contract, beside the events.
    let q = SharedQuery::Beliefs {
        holder: "individual:1".into(),
        subject: Some("shelf:1".into()),
    };
    let v = q.to_value();
    assert_eq!(v.get("kind").and_then(Value::as_str), Some("beliefs"));
    assert_eq!(SharedQuery::try_from_value(&v).unwrap(), Some(q));
    assert_eq!(
        SharedQuery::try_from_value(
            &SharedQuery::Beliefs {
                holder: "individual:1".into(),
                subject: None
            }
            .to_value()
        )
        .unwrap(),
        Some(SharedQuery::Beliefs {
            holder: "individual:1".into(),
            subject: None
        })
    );
}

#[test]
fn lease_manager_scoped_partitions_coexist_with_whole_actor_fence_revocation_and_round_trip() {
    // ED-A020 ("Register one active decision authority per entity or collective and declared decision scope ... Reject
    // overlapping scopes unless an explicit partition establishes disjoint authority"), NEXUS §7, §9, I-14, NEXUS §18.
    let mut lm = LeaseManager::new();
    let whole = lm.grant("individual:jessen", "agency:1").unwrap();
    assert_eq!(
        (whole.base_scope(), whole.partition(), whole.epoch),
        ("individual:jessen", None, 1)
    );

    // Disjoint operation partition coexists with whole-actor lease; duplicate active holder is refused.
    let part = lm
        .grant_scoped(
            "individual:jessen",
            "corvasse:hang_stranger",
            "sess:narrative",
        )
        .unwrap();
    assert_eq!(
        (part.base_scope(), part.partition(), part.epoch),
        ("individual:jessen", Some("corvasse:hang_stranger"), 1)
    );
    assert_eq!(
        lm.grant_scoped(
            "individual:jessen",
            "corvasse:hang_stranger",
            "other:holder"
        )
        .unwrap_err()
        .code,
        ErrorCode::DuplicateConflict
    );
    // Invalid empty or separator-bearing keys are refused.
    assert_eq!(
        lm.grant_scoped("", "op:1", "h").unwrap_err().code,
        ErrorCode::InvalidSchema
    );
    assert_eq!(
        lm.grant_scoped("actor:1", "", "h").unwrap_err().code,
        ErrorCode::InvalidSchema
    );
    assert_eq!(
        lm.grant_scoped("actor#1", "op:1", "h").unwrap_err().code,
        ErrorCode::InvalidSchema
    );
    assert_eq!(
        lm.grant_scoped("actor:1", "op#1", "h").unwrap_err().code,
        ErrorCode::InvalidSchema
    );

    // Effective resolution: partition first for `corvasse:hang_stranger`, whole-actor second for other operations.
    assert_eq!(
        lm.effective("individual:jessen", "corvasse:hang_stranger")
            .map(|l| l.holder.as_str()),
        Some("sess:narrative")
    );
    assert_eq!(
        lm.effective("individual:jessen", "corvasse:other")
            .map(|l| l.holder.as_str()),
        Some("agency:1")
    );
    assert!(lm
        .validate_scoped(
            "individual:jessen",
            "corvasse:hang_stranger",
            "sess:narrative",
            1
        )
        .is_ok());
    assert!(lm
        .validate_effective(
            "individual:jessen",
            "corvasse:hang_stranger",
            "sess:narrative",
            1
        )
        .is_ok());
    assert_eq!(
        lm.validate_effective("individual:jessen", "corvasse:hang_stranger", "agency:1", 1)
            .unwrap_err()
            .code,
        ErrorCode::NotAuthorised
    );
    assert!(lm
        .validate_effective("individual:jessen", "corvasse:other", "agency:1", 1)
        .is_ok());
    assert_eq!(
        lm.validate_effective("individual:jessen", "corvasse:other", "sess:narrative", 1)
            .unwrap_err()
            .code,
        ErrorCode::NotAuthorised
    );
    assert_eq!(lm.partitions_of("individual:jessen").count(), 1);

    // Checkpoint round-trip preserves both whole-actor and partitioned leases without changing Lease's fields.
    let mut restored = LeaseManager::new();
    restored.restore(lm.iter().cloned().collect());
    assert_eq!(
        restored.current_scoped("individual:jessen", "corvasse:hang_stranger"),
        Some(&part)
    );
    assert!(restored
        .validate_effective(
            "individual:jessen",
            "corvasse:hang_stranger",
            "sess:narrative",
            1
        )
        .is_ok());

    // Revoking the partition returns the operation to the active whole-actor lease while refusing the revoked holder.
    let rev = lm
        .revoke_scoped("individual:jessen", "corvasse:hang_stranger")
        .unwrap();
    assert!(!rev.active);
    assert_eq!(
        lm.validate_scoped(
            "individual:jessen",
            "corvasse:hang_stranger",
            "sess:narrative",
            1
        )
        .unwrap_err()
        .code,
        ErrorCode::NotAuthorised
    );
    assert_eq!(
        lm.validate_effective(
            "individual:jessen",
            "corvasse:hang_stranger",
            "sess:narrative",
            1
        )
        .unwrap_err()
        .code,
        ErrorCode::NotAuthorised
    );
    assert!(lm
        .validate_effective("individual:jessen", "corvasse:hang_stranger", "agency:1", 1)
        .is_ok());

    // Re-grant / transfer bumps the partition epoch strictly; old epoch stays invalid (I-14).
    let re = lm
        .grant_scoped(
            "individual:jessen",
            "corvasse:hang_stranger",
            "sess:narrative",
        )
        .unwrap();
    assert_eq!(re.epoch, 2);
    assert_eq!(
        lm.validate_scoped(
            "individual:jessen",
            "corvasse:hang_stranger",
            "sess:narrative",
            1
        )
        .unwrap_err()
        .code,
        ErrorCode::NotAuthorised
    );
    assert!(lm
        .validate_scoped(
            "individual:jessen",
            "corvasse:hang_stranger",
            "sess:narrative",
            2
        )
        .is_ok());
    let moved = lm
        .transfer_scoped("individual:jessen", "corvasse:hang_stranger", "exec:host")
        .unwrap();
    assert_eq!((moved.holder.as_str(), moved.epoch), ("exec:host", 3));
    assert_eq!(
        lm.validate_effective(
            "individual:jessen",
            "corvasse:hang_stranger",
            "sess:narrative",
            2
        )
        .unwrap_err()
        .code,
        ErrorCode::NotAuthorised
    );
    assert!(lm
        .validate_effective(
            "individual:jessen",
            "corvasse:hang_stranger",
            "exec:host",
            3
        )
        .is_ok());

    // Without a whole-actor lease, a revoked partition still fences its stale epoch (I-14).
    let solo = lm
        .grant_scoped("individual:solo", "op:x", "sess:narrative")
        .unwrap();
    assert_eq!(solo.epoch, 1);
    lm.revoke_scoped("individual:solo", "op:x").unwrap();
    assert_eq!(
        lm.validate_effective("individual:solo", "op:x", "sess:narrative", 1)
            .unwrap_err()
            .code,
        ErrorCode::NotAuthorised
    );
}

#[test]
fn nx_r01_t3_intent_carries_correlation_and_causation_refs() {
    // NX-R01.T3 / NEXUS §5, §9, §10: `Intent` carries `correlation_id` and `causation_refs` without breaking existing
    // 9-field struct initializers, round-trips them under reserved keys in `parameters` without polluting `domain_parameters`,
    // keeps `payload_hash` invariant across tracing-only changes (and across legacy intents), migrates legacy JSON
    // without those fields, and rejects malformed values with `InvalidSchema`.
    let base = Intent {
        operation_id: "op:trace:1".into(),
        issuer_id: "agency:1".into(),
        actor_ref: Some("actor:1".into()),
        action_type: "example:act".into(),
        schema_version: 1,
        effective_tick: Some(5),
        expected_revisions: BTreeMap::from([("world:1".into(), "r10".into())]),
        execution_epoch: Some(2),
        parameters: Value::map([("amount", 7.into())]),
    };
    assert_eq!(base.correlation_id().unwrap(), None);
    assert!(base.causation_refs().unwrap().is_empty());
    let base_hash = base.payload_hash();
    let base_val = base.to_value();
    assert!(base_val.get("correlation_id").is_none());
    assert!(base_val.get("causation_refs").is_none());

    let traced = base
        .clone()
        .with_correlation("corr:trace:1")
        .with_causation(vec![
            "world:1:world:3".into(),
            "world:1:world:4".into(),
            "world:1:world:3".into(),
        ]);
    assert_eq!(traced.correlation_id().unwrap(), Some("corr:trace:1"));
    assert_eq!(
        traced.causation_refs().unwrap(),
        vec!["world:1:world:3".to_string(), "world:1:world:4".to_string()]
    );
    assert_eq!(
        traced.domain_parameters(),
        Value::map([("amount", 7.into())])
    );
    assert_eq!(
        traced.payload_hash(),
        base_hash,
        "tracing metadata does not alter semantic payload_hash on retries"
    );

    // Wire JSON stores `correlation_id` and `causation_refs` under reserved keys inside `parameters`, while `domain_parameters()` / `without_tracing()` expose purely domain fields.
    let wire = traced.to_value();
    let params = wire.get("parameters").unwrap();
    assert_eq!(
        params.get("correlation_id"),
        Some(&Value::from("corr:trace:1"))
    );
    assert_eq!(
        params.get("causation_refs"),
        Some(&Value::List(vec![
            "world:1:world:3".into(),
            "world:1:world:4".into()
        ]))
    );
    assert_eq!(params.get("amount"), Some(&Value::from(7)));
    assert_eq!(Intent::from_value(&wire).unwrap(), traced);

    // Legacy JSON without correlation_id / causation_refs migrates cleanly.
    let legacy = Intent::from_value(&base_val).unwrap();
    assert_eq!(legacy, base);

    // Malformed correlation_id or causation_refs are refused with InvalidSchema.
    let tamper = |key: &str, v: Value| {
        let mut w = wire.clone();
        let Value::Map(m) = &mut w else {
            unreachable!()
        };
        let Value::Map(p) = m.get_mut("parameters").unwrap() else {
            unreachable!()
        };
        p.insert(key.into(), v);
        w
    };
    assert_eq!(
        Intent::from_value(&tamper("correlation_id", Value::Int(123)))
            .unwrap_err()
            .code,
        ErrorCode::InvalidSchema
    );
    assert_eq!(
        Intent::from_value(&tamper("correlation_id", Value::from("")))
            .unwrap_err()
            .code,
        ErrorCode::InvalidSchema
    );
    assert_eq!(
        Intent::from_value(&tamper("causation_refs", Value::List(vec![Value::Int(7)])))
            .unwrap_err()
            .code,
        ErrorCode::InvalidSchema
    );
    assert_eq!(
        Intent::from_value(&tamper("causation_refs", Value::from("not-a-list")))
            .unwrap_err()
            .code,
        ErrorCode::InvalidSchema
    );
}

/// The hash is written straight from the intent. It is that of the canonical encoding of what the operation does.
#[test]
fn a_payload_hash_is_the_hash_of_the_intent_less_its_id_tick_revisions_and_trace() {
    let mut intents = Vec::new();
    for actor in [None, Some("actor:\"a\"\\\n\u{1}é".to_string())] {
        for execution_epoch in [None, Some(0), Some(7), Some(u64::MAX)] {
            for parameters in [
                Value::map([]),
                Value::Null,
                Value::map([("a", 1.into()), ("correlation_id", "c".into()), ("z", Value::List(vec![Value::Unknown, (-5i64).into()])), ("causation_refs", Value::List(vec!["e".into()]))]),
                Value::map([("correlation_id", "c".into()), ("say \"so\"", Value::map([("correlation_id", "kept".into())]))]),
            ] {
                let mut i = Intent { operation_id: "op".into(), issuer_id: "issuer\t".into(), actor_ref: actor.clone(), action_type: "go".into(), schema_version: 3, effective_tick: None, expected_revisions: BTreeMap::new(), execution_epoch, parameters };
                intents.push(i.clone());
                i.effective_tick = Some(4);
                i.expected_revisions.insert("world".into(), "r1".into());
                intents.push(i);
            }
        }
    }
    for i in intents {
        let mut v = i.to_value().as_map().unwrap().clone();
        for traced in ["operation_id", "effective_tick", "expected_revisions"] {
            v.remove(traced);
        }
        v.insert("parameters".into(), i.domain_parameters());
        assert_eq!(i.payload_hash(), json::hash(&Value::Map(v.into())), "{i:?}");
    }
}
