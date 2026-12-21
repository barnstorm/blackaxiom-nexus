//! The shared vocabulary (specification 15; authoring guidance section 6, AA-020 to AA-028).
//!
//! One file format holds every kind of shared symbol. A part checks its references against the vocabulary,
//! not against another part's private records.

use nexus::vocabulary::{builtin_vocabulary, FieldType, Reference, Symbol, SymbolKind, Vocabulary, AUTHORING_KINDS, OWNER, SYMBOLS_FORMAT, SYMBOLS_FORMAT_VERSION};
use nexus::{json, ErrorCode, Value};

fn def(pairs: &[(&str, Value)]) -> Value {
    Value::Map(pairs.iter().map(|(k, v)| (k.into(), v.clone())).collect())
}

fn sym(kind: SymbolKind, id: &str, definition: Value) -> Symbol {
    Symbol::new(kind, id, "example:pack", "1", definition).unwrap()
}

/// One symbol of every kind, each referring only to others in the set.
fn full_set() -> Vec<Symbol> {
    vec![
        sym(SymbolKind::Mark, "example:craft", def(&[])),
        sym(SymbolKind::Unit, "example:crate", def(&[])),
        sym(SymbolKind::TimeType, "example:week", def(&[("ticks", 1.into())])),
        sym(SymbolKind::EntityType, "example:person", def(&[])),
        sym(SymbolKind::EntityType, "example:store", def(&[])),
        sym(SymbolKind::Attribute, "example:store.open", def(&[("of", "example:store".into()), ("type", "bool".into())])),
        sym(SymbolKind::Resource, "example:grain", def(&[("unit", "example:crate".into())])),
        sym(SymbolKind::Relationship, "example:trusts", def(&[("from", "example:person".into()), ("to", "example:person".into())])),
        sym(SymbolKind::Predicate, "example:is_low", def(&[("subject", "example:store".into()), ("type", "bool".into())])),
        sym(SymbolKind::Capability, "example:carry", def(&[])),
        sym(SymbolKind::AuthorityScope, "example:stock", def(&[])),
        sym(SymbolKind::ResultType, "example:stocked", def(&[("codes", Value::List(vec!["OK".into(), "FULL".into()]))])),
        sym(
            SymbolKind::Action,
            "example:stock_shelf",
            def(&[
                ("actor", "example:person".into()),
                ("parameters", Value::List(vec![def(&[("name", "store".into()), ("type", "entity".into()), ("entity_type", "example:store".into())])])),
                ("capabilities", Value::List(vec!["example:carry".into()])),
                ("authority", "example:stock".into()),
                ("result", "example:stocked".into()),
            ]),
        ),
        sym(
            SymbolKind::Event,
            "example:shelf_stocked",
            def(&[("fields", Value::List(vec![def(&[("name", "store".into()), ("type", "entity".into()), ("entity_type", "example:store".into())])]))]),
        ),
        sym(SymbolKind::ObserverPolicy, "example:staff_only", def(&[])),
        sym(SymbolKind::Transition, "example:open_to_closed", def(&[("of", "example:store".into())])),
    ]
}

#[test]
fn the_twelve_authoring_kinds_and_the_two_registry_kinds_have_names() {
    let names: Vec<&str> = AUTHORING_KINDS.iter().map(|k| k.as_str()).collect();
    assert_eq!(
        names,
        ["entity_type", "attribute", "resource", "unit", "relationship", "predicate", "action", "result_type", "event", "capability", "authority_scope", "time_type"]
    );
    for k in SymbolKind::ALL {
        assert_eq!(SymbolKind::parse(k.as_str()), Some(k));
    }
    assert_eq!(SymbolKind::ALL.len(), 15, "authoring kinds plus policies, transitions and marks");
    assert_eq!(SymbolKind::parse("event_type"), None, "the old four-kind file's names are not kinds");
}

#[test]
fn a_file_with_every_kind_round_trips_with_a_stable_hash() {
    let mut v = Vocabulary::new();
    for s in full_set() {
        v.define(s).unwrap();
    }
    assert!(v.unresolved_in_definitions().is_empty(), "{:?}", v.unresolved_in_definitions());
    let file = v.to_file("example:pack", "1");
    assert_eq!(file.get("format").and_then(Value::as_str), Some(SYMBOLS_FORMAT));
    assert_eq!(file.get("format_version").and_then(Value::as_int), Some(3));
    assert_eq!(Vocabulary::new().to_file("example:pack","1").get("format_version").and_then(Value::as_int), Some(SYMBOLS_FORMAT_VERSION));

    // A plain JSON reader can find every kind: this is all a script in a host needs to do.
    let listed: Vec<&str> = file.get("symbols").and_then(Value::as_list).unwrap().iter().map(|s| s.get("kind").and_then(Value::as_str).unwrap()).collect();
    for k in SymbolKind::ALL {
        assert!(listed.contains(&k.as_str()), "{} missing from the file", k.as_str());
    }

    let text = json::encode(&file);
    let mut again = Vocabulary::new();
    again.add_file(&json::parse(&text).unwrap()).unwrap();
    assert_eq!(again.hash(), v.hash());
    assert_eq!(json::encode(&again.to_file("example:pack", "1")), text);

    // The order symbols are defined in does not change the file.
    let mut reversed = Vocabulary::new();
    for s in full_set().into_iter().rev() {
        reversed.define(s).unwrap();
    }
    assert_eq!(json::encode(&reversed.to_file("example:pack", "1")), text);
}

#[test]
fn one_name_has_one_definition() {
    let mut v = Vocabulary::new();
    v.define(sym(SymbolKind::Resource, "example:grain", def(&[("unit", "example:crate".into())]))).unwrap();
    // The same definition again is the same symbol.
    v.define(sym(SymbolKind::Resource, "example:grain", def(&[("unit", "example:crate".into())]))).unwrap();
    assert_eq!(v.of_kind(SymbolKind::Resource).count(), 1);
    // A second, different definition under the same name is refused.
    let e = v.define(sym(SymbolKind::Resource, "example:grain", def(&[("unit", "example:sack".into())]))).unwrap_err();
    assert_eq!(e.code, ErrorCode::DuplicateConflict);
    assert_eq!(v.get(SymbolKind::Resource, "example:grain").unwrap().definition.get("unit").and_then(Value::as_str), Some("example:crate"));
    // The same name under another kind is another symbol (an event and the action that causes it, say).
    v.define(sym(SymbolKind::Event, "example:grain", def(&[]))).unwrap();
    assert!(v.get(SymbolKind::Event, "example:grain").is_some());
}

#[test]
fn a_label_is_not_part_of_a_symbols_identity() {
    let plain = sym(SymbolKind::Capability, "example:carry", def(&[]));
    let labelled = sym(SymbolKind::Capability, "example:carry", def(&[])).with_label("Carry heavy things");
    assert_eq!(plain.hash, labelled.hash);
    let mut v = Vocabulary::new();
    v.define(plain).unwrap();
    v.define(labelled).unwrap();
    assert_eq!(v.of_kind(SymbolKind::Capability).count(), 1);
}

#[test]
fn malformed_symbols_and_files_are_refused() {
    assert_eq!(Symbol::new(SymbolKind::Unit, "", "p", "1", def(&[])).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(Symbol::new(SymbolKind::Unit, "two words", "p", "1", def(&[])).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(Symbol::new(SymbolKind::Unit, "example:crate", "p", "1", Value::Int(3)).unwrap_err().code, ErrorCode::InvalidSchema);
    // An attribute uses a bare key and `of` is optional (absent, one entity type, or a list of entity types).
    assert!(Symbol::new(SymbolKind::Attribute, "open", "p", "1", def(&[])).is_ok());
    assert!(Symbol::new(SymbolKind::Attribute, "open", "p", "1", def(&[("of", Value::List(vec!["example:store".into(), "example:person".into()]))])).is_ok());
    // Unknown field type words are refused so two parts describing the same symbol hash identically.
    assert_eq!(Symbol::new(SymbolKind::Attribute, "open", "p", "1", def(&[("type", "text".into())])).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(
        Symbol::new(SymbolKind::Action, "example:do", "p", "1", def(&[("parameters", Value::List(vec![def(&[("name", "n".into()), ("type", "integer".into())])]))])).unwrap_err().code,
        ErrorCode::InvalidSchema
    );

    let mut v = Vocabulary::new();
    v.define(sym(SymbolKind::Unit, "example:crate", def(&[]))).unwrap();
    let good = v.to_file("example:pack", "1");

    let with = |f: &dyn Fn(&mut std::collections::BTreeMap<nexus::Text, Value>)| {
        let Value::Map(mut m) = good.clone() else { unreachable!() };
        f(&mut m);
        Value::Map(m)
    };
    let wrong_format = with(&|m| {
        m.insert("format".into(), "something.else".into());
    });
    assert_eq!(Vocabulary::new().add_file(&wrong_format).unwrap_err().code, ErrorCode::InvalidSchema);
    let old_version = with(&|m| {
        m.insert("format_version".into(), 1.into());
    });
    assert_eq!(Vocabulary::new().add_file(&old_version).unwrap_err().code, ErrorCode::IncompatibleVersion);
    let unknown_kind = with(&|m| {
        let Some(Value::List(l)) = m.get_mut("symbols") else { unreachable!() };
        let Value::Map(s) = &mut l[0] else { unreachable!() };
        s.insert("kind".into(), "event_type".into());
    });
    assert_eq!(Vocabulary::new().add_file(&unknown_kind).unwrap_err().code, ErrorCode::InvalidSchema);
    // A definition changed after its hash was written does not load.
    let tampered = with(&|m| {
        let Some(Value::List(l)) = m.get_mut("symbols") else { unreachable!() };
        let Value::Map(s) = &mut l[0] else { unreachable!() };
        s.insert("definition".into(), def(&[("scale", 12.into())]));
    });
    assert_eq!(Vocabulary::new().add_file(&tampered).unwrap_err().code, ErrorCode::InvalidSchema);
    // Nothing was half-loaded.
    let mut clean = Vocabulary::new();
    let two = {
        let mut w = Vocabulary::new();
        w.define(sym(SymbolKind::Unit, "example:crate", def(&[]))).unwrap();
        w.define(sym(SymbolKind::Unit, "example:sack", def(&[]))).unwrap();
        let Value::Map(mut m) = w.to_file("example:pack", "1") else { unreachable!() };
        let Some(Value::List(l)) = m.get_mut("symbols") else { unreachable!() };
        let Value::Map(s) = &mut l[1] else { unreachable!() };
        s.insert("hash".into(), "0000".into());
        Value::Map(m)
    };
    assert!(clean.add_file(&two).is_err());
    assert_eq!(clean.of_kind(SymbolKind::Unit).count(), 0, "a file loads whole or not at all");
}

#[test]
fn references_are_checked_and_reported_where_they_are_used() {
    let mut v = Vocabulary::new();
    for s in full_set() {
        v.define(s).unwrap();
    }
    let refs = [
        Reference::new(SymbolKind::Event, "example:shelf_stocked", "rules/example:notice"),
        Reference::new(SymbolKind::Event, "example:shelf_emptied", "graphs/example:shortage/nodes/example:open"),
        Reference::new(SymbolKind::Action, "example:stock_shelf", "archetypes/example:worker"),
        Reference::new(SymbolKind::Predicate, "example:is_empty", "goals/example:keep_stocked"),
        // The right name under the wrong kind does not resolve.
        Reference::new(SymbolKind::Action, "example:shelf_stocked", "actions/example:x"),
    ];
    let missing = v.check(&refs);
    let got: Vec<(&str, &str, &str)> = missing.iter().map(|r| (r.kind.as_str(), r.id.as_str(), r.at.as_str())).collect();
    assert_eq!(
        got,
        [
            ("event", "example:shelf_emptied", "graphs/example:shortage/nodes/example:open"),
            ("predicate", "example:is_empty", "goals/example:keep_stocked"),
            ("action", "example:shelf_stocked", "actions/example:x"),
        ]
    );
    assert_eq!(v.resolve(SymbolKind::Predicate, "example:is_empty").unwrap_err().code, ErrorCode::UnknownReference);
    let found = v.resolve(SymbolKind::Action, "example:stock_shelf").unwrap();
    assert_eq!((found.owner.as_str(), found.version.as_str()), ("example:pack", "1"));
}

#[test]
fn a_definition_that_refers_to_a_missing_symbol_is_reported() {
    let mut v = Vocabulary::new();
    v.define(sym(SymbolKind::Attribute, "example:store.open", def(&[("of", "example:store".into()), ("type", "bool".into())]))).unwrap();
    v.define(sym(SymbolKind::Action, "example:stock_shelf", def(&[("capabilities", Value::List(vec!["example:carry".into()]))]))).unwrap();
    let got: Vec<(String, String, String)> = v.unresolved_in_definitions().into_iter().map(|r| (r.kind.as_str().to_string(), r.id, r.at)).collect();
    assert_eq!(
        got,
        [
            ("capability".to_string(), "example:carry".to_string(), "action/example:stock_shelf".to_string()),
            ("entity_type".to_string(), "example:store".to_string(), "attribute/example:store.open".to_string()),
        ]
    );
    // A draft may hold them; the vocabulary still loads and answers.
    assert!(v.get(SymbolKind::Attribute, "example:store.open").is_some());
}

#[test]
fn an_imported_symbol_is_told_from_a_local_one_and_is_pinned() {
    // The world's package owns the event.
    let mut world = Vocabulary::new();
    world.define(Symbol::new(SymbolKind::Event, "example:shelf_stocked", "example:world", "3", def(&[])).unwrap()).unwrap();
    let world_file = world.to_file("example:world", "3");

    // The narrative's package uses it, and says whose it is and which version it was written against.
    let mut story = Vocabulary::new();
    story.define(Symbol::new(SymbolKind::Event, "example:shelf_stocked", "example:world", "3", def(&[])).unwrap()).unwrap();
    story.define(Symbol::new(SymbolKind::Predicate, "example:told", "example:story", "1", def(&[])).unwrap()).unwrap();
    let story_file = story.to_file("example:story", "1");
    let imported: Vec<&str> = story.imported("example:story").map(|s| s.id.as_str()).collect();
    assert_eq!(imported, ["example:shelf_stocked"]);
    let local: Vec<&str> = story.local("example:story").map(|s| s.id.as_str()).collect();
    assert_eq!(local, ["example:told"]);

    // Together they are one vocabulary with one definition of the event.
    let mut both = Vocabulary::new();
    both.add_file(&world_file).unwrap();
    both.add_file(&story_file).unwrap();
    assert_eq!(both.of_kind(SymbolKind::Event).count(), 1);
    assert_eq!(both.get(SymbolKind::Event, "example:shelf_stocked").unwrap().owner, "example:world");

    // The world changes the event. The narrative's pin no longer matches, and loading says so.
    let mut changed = Vocabulary::new();
    changed
        .define(Symbol::new(SymbolKind::Event, "example:shelf_stocked", "example:world", "4", def(&[("fields", Value::List(vec![def(&[("name", "by".into()), ("type", "entity".into())])]))])).unwrap())
        .unwrap();
    let mut both = Vocabulary::new();
    both.add_file(&changed.to_file("example:world", "4")).unwrap();
    let e = both.add_file(&story_file).unwrap_err();
    assert_eq!(e.code, ErrorCode::IncompatibleVersion);
    assert_eq!(e.details.get("id").and_then(Value::as_str), Some("example:shelf_stocked"));
    assert_eq!(e.details.get("kind").and_then(Value::as_str), Some("event"));
}

#[test]
fn nexus_builtin_vocabulary_owns_the_25_families_and_public_policy() {
    let v = builtin_vocabulary();
    assert_eq!(v.of_kind(SymbolKind::AuthorityScope).count(), nexus::ownership::family::ALL.len());
    for f in nexus::ownership::family::ALL {
        let s = v.get(SymbolKind::AuthorityScope, f).expect("family present");
        assert_eq!(s.owner, OWNER);
    }
    let pub_pol = v.get(SymbolKind::ObserverPolicy, nexus::provider::PUBLIC_POLICY).expect("public policy present");
    assert_eq!(pub_pol.owner, OWNER);
    assert_eq!(v.len(), nexus::ownership::family::ALL.len() + 2, "the families, public and witnessed");

    let file = v.to_file(OWNER, nexus::vocabulary::VERSION);
    let mut again = Vocabulary::new();
    again.add_file(&file).unwrap();
    assert_eq!(again.hash(), v.hash());
}

#[test]
fn field_types_are_fixed_and_unknown_definition_keys_are_allowed() {
    for ft in FieldType::ALL {
        assert_eq!(FieldType::parse(ft.as_str()), Some(ft));
        let s = sym(SymbolKind::Attribute, "k", def(&[("type", ft.as_str().into())]));
        assert_eq!(s.definition.get("type").and_then(Value::as_str), Some(ft.as_str()));
    }
    // Unknown keys such as correlation or sensor are allowed and participate in the hash.
    let a = sym(SymbolKind::Event, "example:e", def(&[("fields", Value::List(vec![])), ("correlation", "activity".into())]));
    let b = sym(SymbolKind::Event, "example:e", def(&[("fields", Value::List(vec![])), ("correlation", "goal".into())]));
    assert_ne!(a.hash, b.hash);
}

#[test]
fn an_authority_scope_that_assigns_execution_names_its_operations_as_actions() {
    // NEXUS 14 ("Direct execution requires assigned authority") and NEXUS 15 ("Cross-reference validation shall use
    // exported schemas"): an `authority_scope` that assigns execution authority names the operation types it assigns in
    // `operations`, and those are references to `action` symbols, so a validator finds one the vocabulary lacks.
    let mut v = nexus::builtin_vocabulary();
    let grant = Value::map([
        ("authority", "execution".into()),
        ("holder", "graph:gallows".into()),
        ("operations", Value::List(vec!["example:hang".into(), "example:missing".into()])),
        ("actors", Value::List(vec!["actor:1".into()])),
    ]);
    v.define(Symbol::new(SymbolKind::Action, "example:hang", "example:world", "1", Value::map([])).unwrap()).unwrap();
    v.define(Symbol::new(SymbolKind::AuthorityScope, "example:gallows_hanging", "example:story", "1", grant).unwrap()).unwrap();
    let unresolved: Vec<(SymbolKind, String)> = v.unresolved_in_definitions().into_iter().map(|r| (r.kind, r.id)).collect();
    assert_eq!(unresolved, vec![(SymbolKind::Action, "example:missing".to_string())]);
    let bad = Symbol::new(SymbolKind::AuthorityScope, "example:bad", "example:story", "1", Value::map([("operations", 3.into())])).unwrap_err();
    assert_eq!(bad.code, nexus::ErrorCode::InvalidSchema);
}
