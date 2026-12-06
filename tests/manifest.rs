//! Shared content package manifest validation tests (NEXUS §15, SC-05).

use nexus::{ContentManifest, ContentRegistry, ErrorCode, Value};
use std::collections::BTreeMap;

#[test]
fn a_manifest_names_its_definitions_their_hashes_and_its_engine_sections() {
    // NEXUS §15: a manifest carries definition paths, the canonical hash of each definition, and per-engine
    // sections; it round-trips as Value and the registry validates the definitions against their hashes.
    let entities_def = Value::map([
        ("kind", "entity_type".into()),
        ("id", "example:worker".into()),
        ("attributes", Value::List(vec!["energy".into(), "skill".into()])),
    ]);
    let actions_def = Value::map([
        ("kind", "action".into()),
        ("id", "example:haul".into()),
        ("cost", 2_i64.into()),
    ]);

    let mut manifest = ContentManifest::new("example:pack", "1.0.0", "pack_hash_v1").unwrap();
    manifest.add_definition("defs/entities.json", &entities_def);
    manifest.add_definition("defs/actions.json", &actions_def);
    manifest.add_engine_section("world", Value::map([("entry", "world/rules.json".into()), ("schema", 1_i64.into())]));
    manifest.add_engine_section("agency", Value::map([("entry", "agency/profiles.json".into())]));
    manifest.add_engine_section("narrative", Value::map([("entry", "narrative/graphs.cngpack.json".into())]));

    // Round-trip through Value preserves definitions, hashes, and engine_sections.
    let as_val = manifest.to_value();
    let restored = ContentManifest::from_value(&as_val).unwrap();
    assert_eq!(restored, manifest);
    assert_eq!(restored.definitions.len(), 2);
    assert_eq!(restored.definitions.get("defs/entities.json").map(String::as_str), Some(nexus::json::hash(&entities_def).as_str()));
    assert_eq!(restored.definitions.get("defs/actions.json").map(String::as_str), Some(nexus::json::hash(&actions_def).as_str()));
    assert_eq!(restored.engine_sections.keys().cloned().collect::<Vec<_>>(), vec!["agency", "narrative", "world"]);

    // Registry validates matching definitions cleanly.
    let mut reg = ContentRegistry::new();
    reg.add(restored).unwrap();
    let loaded = BTreeMap::from([
        ("defs/entities.json".to_string(), entities_def),
        ("defs/actions.json".to_string(), actions_def),
    ]);
    reg.validate_definitions("example:pack", &loaded).unwrap();
}

#[test]
fn a_definition_that_does_not_match_its_hash_is_refused() {
    // NEXUS §15: the registry validates each definition against the hash pinned in the manifest and refuses
    // a tampered or missing definition.
    let original_def = Value::map([("kind", "action".into()), ("id", "example:haul".into()), ("cost", 2_i64.into())]);
    let tampered_def = Value::map([("kind", "action".into()), ("id", "example:haul".into()), ("cost", 99_i64.into())]);

    let mut manifest = ContentManifest::new("example:pack", "1.0.0", "pack_hash_v1").unwrap();
    manifest.add_definition("defs/actions.json", &original_def);

    let mut reg = ContentRegistry::new();
    reg.add(manifest).unwrap();

    // Tampered definition is refused with InvalidSchema.
    let bad = BTreeMap::from([("defs/actions.json".to_string(), tampered_def)]);
    let err = reg.validate_definitions("example:pack", &bad).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidSchema);

    // Missing definition is refused with UnknownReference.
    let empty: BTreeMap<String, Value> = BTreeMap::new();
    let err_missing = reg.validate_definitions("example:pack", &empty).unwrap_err();
    assert_eq!(err_missing.code, ErrorCode::UnknownReference);
}
