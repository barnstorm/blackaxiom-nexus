//! The bundle a host loads: its format name and its hash (NEXUS §15), moved from blackaxiom-link on 2026-12-04.

use nexus::{bundle_hash, json, BUNDLE_FORMAT, Value};

#[test]
fn a_bundle_hashes_without_its_hash_field_and_stably() {
    assert_eq!(BUNDLE_FORMAT, "blackaxiom.bundle");
    let body = json::parse(r#"{"format":"blackaxiom.bundle","version":1,"project":"demo","world":{"a":1}}"#).unwrap();
    let h = bundle_hash(&body);
    let Value::Map(mut with_hash) = body.clone() else { unreachable!() };
    with_hash.insert("hash".into(), h.as_str().into());
    assert_eq!(bundle_hash(&Value::Map(with_hash)), h, "the hash field is not part of what is hashed");
    let other = json::parse(r#"{"format":"blackaxiom.bundle","version":1,"project":"demo","world":{"a":2}}"#).unwrap();
    assert_ne!(bundle_hash(&other), h);
    assert_eq!(bundle_hash(&Value::Null), json::hash(&Value::Null), "anything else hashes as it is");
}

/// The bundle SCRIBE wrote for the Corvasse project on 2026-12-04 (blackaxiom-vision/baseline/ingame-phase9d)
/// hashed to this under link's function; under the protocol's it must be the same. Skipped where that file is absent.
#[test]
fn the_corvasse_bundle_of_2026_12_04_hashes_as_it_did_under_link() {
    let Ok(text) = std::fs::read_to_string("../baseline/ingame-phase9d/commission.bundle.json") else { return };
    let bundle = json::parse(&text).unwrap();
    assert_eq!(bundle_hash(&bundle), "3856fa6ef12097577a02e4f30d68764bb44de33d57f84c6ddf47d6fe0ce29515");
    assert_eq!(bundle.get("hash").and_then(Value::as_str), Some("3856fa6ef12097577a02e4f30d68764bb44de33d57f84c6ddf47d6fe0ce29515"));
}
