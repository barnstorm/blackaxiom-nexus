use nexus::abi::*;
use nexus::json;
use nexus::message::{negotiate, ProtocolVersion};
use nexus::*;

#[test]
fn canonical_encoding_sorts_keys_and_hashes_stably() {
    let a = json::parse(r#"{"b": 1, "a": [true, null, "x\u00e9\n"]}"#).unwrap();
    let b = json::parse(r#"{"a":[true,null,"xé\n"],"b":1}"#).unwrap();
    assert_eq!(json::encode(&a), r#"{"a":[true,null,"xé\n"],"b":1}"#);
    assert_eq!(json::hash(&a), json::hash(&b));
    // Cross-language test vector: SHA-256 of the canonical bytes `{}`.
    assert_eq!(json::hash(&json::parse("{}").unwrap()), "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a");
}

#[test]
fn strict_parsing_rejects_bad_input() {
    for bad in [r#"{"a":1,"a":2}"#, "1.5", "1e3", "99999999999999999999", "-0", "01", r#""\ud800""#, "[1,]", "1 2", "\"a\u{1}\""] {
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
    assert_eq!(Envelope::from_value(&v).unwrap_err().code, ErrorCode::InvalidSchema);
    let bad = env.encode().replace(r#""major":1"#, r#""major":2"#);
    assert_eq!(Envelope::decode(&bad).unwrap_err().code, ErrorCode::IncompatibleVersion);
}

#[test]
fn version_negotiation() {
    let v = |major, minor| ProtocolVersion { major, minor };
    assert_eq!(negotiate((v(1, 0), v(1, 3)), (v(1, 1), v(1, 5))).unwrap(), v(1, 3));
    assert!(negotiate((v(1, 0), v(1, 1)), (v(1, 2), v(1, 3))).is_err());
    assert!(negotiate((v(1, 0), v(1, 1)), (v(2, 0), v(2, 1))).is_err());
}

#[test]
fn intent_hash_ignores_operation_id_only() {
    let mut i = Intent {
        operation_id: "operation:1".into(),
        issuer_id: "host:a".into(),
        actor_ref: None,
        action_type: "x:y".into(),
        schema_version: 1,
        effective_tick: Some(3),
        expected_revision: None,
        parameters: Value::map([("q", 5.into())]),
    };
    let h = i.payload_hash();
    i.operation_id = "operation:2".into();
    assert_eq!(h, i.payload_hash());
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
    assert_eq!(r.register(b).unwrap_err().code, ErrorCode::DuplicateConflict);
    assert!(r.activate(&Profile::default().require("edict", &[cap::STATE_QUERY])).is_ok());
    assert!(r.activate(&Profile::default().require("edict", &[cap::BRANCH_CLONE])).is_err());
}

#[test]
fn abi_round_trip() {
    unsafe {
        let src = br#"{"b":1,"a":2}"#;
        let mut out = NxBuffer { ptr: std::ptr::null_mut(), len: 0, cap: 0 };
        assert_eq!(nx_canonicalize(src.as_ptr(), src.len(), &mut out), NX_OK);
        assert_eq!(std::slice::from_raw_parts(out.ptr, out.len), br#"{"a":2,"b":1}"#);
        nx_buffer_free(&mut out);
        assert!(out.ptr.is_null());

        let bad = b"{";
        assert_eq!(nx_hash(bad.as_ptr(), bad.len(), &mut out), ErrorCode::InvalidSchema.abi_status());
        assert!(out.ptr.is_null());
        assert_eq!(nx_hash(std::ptr::null(), 3, &mut out), NX_NULL_ARGUMENT);
        assert_eq!(nx_hash(src.as_ptr(), 1, std::ptr::null_mut()), NX_NULL_ARGUMENT);
    }
}
