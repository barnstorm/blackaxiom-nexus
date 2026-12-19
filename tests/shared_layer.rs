//! The three things the engines share: the label space, typed messages, and the hook and handle contract.

use nexus::typed::MessageKind;
use nexus::vocabulary::{FieldType, Symbol, SymbolKind, Vocabulary};
use nexus::{Cell, Change, Event, HookKey, HookKind, Intent, KeyMap, Label, LabelSpace, Labels, Schemas, TypedEvent, TypedIntent, Value, CHANGES_KEY};
use std::collections::BTreeMap;

fn vocabulary() -> Vocabulary {
    let mut v = Vocabulary::new();
    let mut define = |kind, id: &str, definition: Value| v.define(Symbol::new(kind, id, "test:pack", "1", definition).unwrap()).unwrap();
    define(SymbolKind::EntityType, "test:place", Value::map([]));
    define(SymbolKind::Predicate, "open", Value::map([("type", "bool".into()), ("subject", "test:place".into())]));
    define(SymbolKind::Predicate, "at", Value::map([("type", "entity".into())]));
    define(
        SymbolKind::Event,
        "place.changed",
        Value::map([(
            "fields",
            Value::List(vec![
                Value::map([("name", "place".into()), ("type", "entity".into()), ("entity_type", "test:place".into())]),
                Value::map([("name", "open".into()), ("type", "bool".into())]),
                Value::map([("name", "note".into()), ("type", "string".into())]),
            ]),
        )]),
    );
    define(
        SymbolKind::Action,
        "test:go",
        Value::map([("parameters", Value::List(vec![Value::map([("name", "to".into()), ("type", "entity".into())]), Value::map([("name", "haste".into()), ("type", "int".into())])]))]),
    );
    v
}

fn event(event_type: &str, payload: Value) -> Event {
    Event {
        event_id: "world:1:event:7".into(),
        source: "world:1".into(),
        sequence: 7,
        tick: 12,
        event_type: event_type.into(),
        actor_id: Some("person:4".into()),
        subject_ids: vec!["bridge".into(), "person:4".into()],
        payload,
        cause_event_ids: vec!["world:1:event:6".into()],
        correlation_id: Some("operation:3".into()),
        visibility: "public".into(),
        schema_version: 1,
    }
}

#[test]
fn every_engine_that_loaded_the_same_vocabulary_has_the_same_numbers() {
    let v = vocabulary();
    let a = LabelSpace::from_vocabulary(&v);
    let b = LabelSpace::from_vocabulary(&v);
    assert_eq!(a.declared_hash(), b.declared_hash());
    assert!(a.declared_len() > 0);
    for name in ["open", "at", "place.changed", "test:go", "test:place", "place", "note", "to", "haste"] {
        let label = a.find(name).unwrap_or_else(|| panic!("{name} is declared"));
        assert_eq!(b.find(name), Some(label), "{name}");
        assert!(a.is_declared(label));
        assert_eq!(a.name(label), name);
    }
    // The order the names are given in does not matter, nor how often one is given.
    let c = LabelSpace::declared(["b", "a", "c", "a"]);
    let d = LabelSpace::declared(["c", "b", "a"]);
    assert_eq!(c.declared_hash(), d.declared_hash());
    assert_eq!((c.find("a"), c.find("b"), c.find("c")), (d.find("a"), d.find("b"), d.find("c")));
    assert_eq!(c.find("a").unwrap().index(), 0);
    // Another vocabulary is another space, and says so.
    assert_ne!(LabelSpace::declared(["a", "b"]).declared_hash(), c.declared_hash());
}

#[test]
fn a_name_met_in_play_is_numbered_after_the_declared_ones_and_looking_adds_nothing() {
    let mut space = LabelSpace::declared(["alpha", "beta"]);
    assert_eq!(space.find("person:9"), None);
    assert_eq!(space.len(), 2, "a lookup added nothing");
    let person = space.intern("person:9");
    assert!(!space.is_declared(person));
    assert_eq!(person.index(), 2);
    assert_eq!(space.intern("person:9"), person, "one name, one label");
    assert_eq!(space.name(person), "person:9");
    assert_eq!(space.name(Label::NONE), "");
    assert_eq!(space.undeclared().collect::<Vec<_>>(), ["person:9"]);
}

#[test]
fn canonical_order_is_the_order_of_the_text_whatever_the_numbers_are() {
    let mut space = LabelSpace::declared(["m", "b"]);
    let z = space.intern("z");
    let a = space.intern("a");
    assert!(z.index() < a.index(), "numbered as met");
    let mut labels = vec![z, a, space.find("m").unwrap(), space.find("b").unwrap()];
    labels.sort_by(|x, y| space.cmp_text(*x, *y));
    assert_eq!(labels.iter().map(|l| space.name(*l)).collect::<Vec<_>>(), ["a", "b", "m", "z"]);
}

#[test]
fn ranks_order_labels_as_their_text_does_however_the_names_arrive() {
    // Names arriving in an order that leaves no room between neighbours make the ranks be given again; the order
    // they give is the order of the text before and after.
    let mut space = LabelSpace::declared(["m"]);
    let mut seed = 7u64;
    let mut names: Vec<String> = Vec::new();
    for i in 0..3000u64 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        names.push(match i % 3 {
            0 => format!("n{:05}", 99999 - i),
            1 => format!("a{}", "a".repeat((i / 3) as usize % 60)),
            _ => format!("k{}", seed >> 40),
        });
    }
    for name in &names {
        space.intern(name);
    }
    let mut by_rank: Vec<Label> = (0..space.len()).map(Label::from_index).collect();
    by_rank.sort_by_key(|l| space.rank(*l));
    let by_rank: Vec<&str> = by_rank.iter().map(|l| space.name(*l)).collect();
    let mut by_text = by_rank.clone();
    by_text.sort_unstable();
    assert_eq!(by_rank, by_text);
    assert_eq!(space.in_text_order().map(|(name, _)| name).collect::<Vec<_>>(), by_text);
    for name in &names {
        assert_eq!(space.name(space.find(name).unwrap()), name);
    }
}

#[test]
fn engines_in_one_process_share_one_space() {
    let world = Labels::new(LabelSpace::from_vocabulary(&vocabulary()));
    let actors = world.clone();
    assert!(world.same_space(&actors));
    let made_by_the_world = world.intern("person:77");
    assert_eq!(actors.find("person:77"), Some(made_by_the_world));
    assert_eq!(&*actors.name(made_by_the_world), "person:77");
    assert!(!world.same_space(&Labels::new(LabelSpace::new())));
}

#[test]
fn a_declared_event_is_read_by_slot_and_is_the_same_event_in_text_again() {
    let v = vocabulary();
    let mut space = LabelSpace::from_vocabulary(&v);
    let mut schemas = Schemas::from_vocabulary(&v, &mut space);
    let declared = space.len();
    let text = event("place.changed", Value::map([("place", "bridge".into()), ("open", false.into()), ("note", "washed out".into()), ("extra", Value::List(vec![1.into()]))]));
    let typed = TypedEvent::from_event(&text, &mut schemas, &mut space);

    let field = |name: &str| typed.field(space.find(name).unwrap(), &schemas).clone();
    assert_eq!(field("open"), Cell::Bool(false));
    assert_eq!(field("place"), Cell::Label(space.find("bridge").unwrap()), "an entity field holds a label");
    assert!(matches!(field("note"), Cell::Data(_)), "free text is kept as text");
    assert_eq!(space.find("washed out"), None, "and is not given a label");
    assert_eq!(typed.row.rest_field("extra"), Some(&Value::List(vec![1.into()])), "a field the schema does not name is carried beside the slots");
    assert_eq!(typed.subject(), space.find("bridge").unwrap());
    assert_eq!(typed.actor, space.find("person:4").unwrap());
    assert_eq!(typed.event_type, space.find("place.changed").unwrap());
    assert!(space.is_declared(typed.event_type));
    assert!(space.len() > declared, "the entities it names were added");

    assert_eq!(typed.to_event(&schemas, &space), text);
}

#[test]
fn an_undeclared_event_gets_an_open_schema_and_loses_nothing() {
    let mut space = LabelSpace::new();
    let mut schemas = Schemas::new();
    let payloads = [
        Value::map([("open", true.into()), ("who", "person:1".into())]),
        Value::map([("open", Value::Null), ("where", Value::map([("x", 3.into())])), ("unknown", Value::Unknown)]),
        Value::map([]),
        Value::Null,
        Value::List(vec!["a".into()]),
        7.into(),
    ];
    for payload in payloads {
        let text = event("made.up", payload);
        let typed = TypedEvent::from_event(&text, &mut schemas, &mut space);
        assert_eq!(typed.to_event(&schemas, &space), text);
    }
    let schema = schemas.event(space.find("made.up").unwrap()).unwrap();
    assert!(schema.open);
    assert_eq!(schema.fields.len(), 4, "open, who, where, unknown: each met once");
    assert!(schema.fields.iter().all(|f| f.ty == FieldType::Any));
    // An event with no actor says so.
    let mut nobody = event("made.up", Value::map([]));
    nobody.actor_id = None;
    nobody.correlation_id = None;
    let typed = TypedEvent::from_event(&nobody, &mut schemas, &mut space);
    assert!(typed.actor.is_none());
    assert_eq!(typed.to_event(&schemas, &space), nobody);
}

#[test]
fn an_event_says_which_fields_it_wrote_and_a_watcher_finds_them_by_key() {
    let v = vocabulary();
    let mut space = LabelSpace::from_vocabulary(&v);
    let mut schemas = Schemas::from_vocabulary(&v, &mut space);
    let changes = Value::List(vec![
        Value::map([("subject", "bridge".into()), ("field", "open".into()), ("old", true.into()), ("new", false.into())]),
        Value::map([("subject", "person:4".into()), ("field", "at".into()), ("new", "bridge".into())]),
    ]);
    let text = event("place.changed", Value::map([("place", "bridge".into()), (CHANGES_KEY, changes)]));
    let typed = TypedEvent::from_event(&text, &mut schemas, &mut space);
    let (bridge, open, person, at) = (space.find("bridge").unwrap(), space.find("open").unwrap(), space.find("person:4").unwrap(), space.find("at").unwrap());
    assert_eq!(
        typed.changes,
        vec![
            Change { subject: bridge, field: open, old: Cell::Bool(true), new: Cell::Bool(false) },
            Change { subject: person, field: at, old: Cell::Absent, new: Cell::Label(bridge) },
        ]
    );
    assert_eq!(typed.to_event(&schemas, &space), text, "the changes are written back as they were given");

    // A consumer's own table from key to what must react: here, to a row number.
    let mut watchers: KeyMap<HookKey, Vec<u32>> = KeyMap::default();
    watchers.entry(HookKey::field(bridge, open)).or_default().push(10);
    watchers.entry(HookKey::any_subject(at)).or_default().push(20);
    watchers.entry(HookKey::subject(person)).or_default().push(30);
    watchers.entry(HookKey::event(typed.event_type)).or_default().push(40);
    watchers.entry(HookKey::field(person, open)).or_default().push(99);
    let mut woken: Vec<u32> = typed.changes.iter().flat_map(|c| c.keys()).chain([HookKey::event(typed.event_type)]).filter_map(|key| watchers.get(&key)).flatten().copied().collect();
    woken.sort_unstable();
    assert_eq!(woken, [10, 20, 30, 40], "each watcher of a written key, and no other");

    // A key says what it is on.
    assert_eq!(HookKey::field(bridge, open).kind(), HookKind::Field);
    assert_eq!(HookKey::field(bridge, open).labels(), (bridge, open));
    assert_eq!(HookKey::event(open).kind(), HookKind::Event);
    assert_eq!(HookKey::any_subject(open).kind(), HookKind::AnySubject);
    assert_eq!(HookKey::subject(bridge).kind(), HookKind::Subject);
    assert_ne!(HookKey::field(bridge, open), HookKey::field(open, bridge));
    assert_ne!(HookKey::subject(bridge), HookKey::event(bridge));
}

#[test]
fn a_changes_field_that_is_not_a_list_of_changes_stays_the_senders_own_payload() {
    let mut space = LabelSpace::new();
    let mut schemas = Schemas::new();
    for own in [Value::Int(3), Value::List(vec![]), Value::List(vec![Value::map([("subject", "a".into())])]), Value::List(vec![Value::map([("subject", "a".into()), ("field", "f".into()), ("why", "x".into())])])] {
        let text = event("ledger.posted", Value::map([(CHANGES_KEY, own)]));
        let typed = TypedEvent::from_event(&text, &mut schemas, &mut space);
        assert!(typed.changes.is_empty());
        assert_eq!(typed.to_event(&schemas, &space), text);
    }
}

#[test]
fn an_intent_is_read_by_the_actions_declared_slots_and_is_the_same_intent_in_text_again() {
    let v = vocabulary();
    let mut space = LabelSpace::from_vocabulary(&v);
    let mut schemas = Schemas::from_vocabulary(&v, &mut space);
    let text = Intent {
        operation_id: "operation:32".into(),
        issuer_id: "alife:agent:17".into(),
        actor_ref: Some("person:4".into()),
        action_type: "test:go".into(),
        schema_version: 1,
        effective_tick: Some(25),
        expected_revisions: BTreeMap::from([("world:1".to_string(), "r108".to_string())]),
        execution_epoch: Some(4),
        parameters: Value::map([("to", "bridge".into()), ("haste", 5.into()), ("correlation_id", "operation:32".into())]),
    };
    let typed = TypedIntent::from_intent(&text, &mut schemas, &mut space).unwrap();
    assert_eq!(typed.parameter(space.find("to").unwrap(), &schemas), &Cell::Label(space.find("bridge").unwrap()));
    assert_eq!(typed.parameter(space.find("haste").unwrap(), &schemas), &Cell::Int(5));
    assert_eq!(typed.action_type, space.find("test:go").unwrap());
    let back = typed.to_intent(&schemas, &space);
    assert_eq!(back, text);
    assert_eq!(back.payload_hash(), text.payload_hash());

    // No parameters, and an action nobody declared.
    for parameters in [Value::Null, Value::map([]), Value::map([("x", 1.into())])] {
        let text = Intent { action_type: "made:up".into(), actor_ref: None, effective_tick: None, execution_epoch: None, parameters, ..text.clone() };
        let typed = TypedIntent::from_intent(&text, &mut schemas, &mut space).unwrap();
        assert!(typed.actor.is_none());
        assert_eq!(typed.to_intent(&schemas, &space), text);
    }
    assert!(schemas.get(MessageKind::Action, space.find("made:up").unwrap()).unwrap().open);
    let bad = Intent { parameters: 3.into(), ..text };
    assert!(TypedIntent::from_intent(&bad, &mut schemas, &mut space).is_err());
}

#[test]
fn a_cell_tells_absent_null_unknown_and_false_apart_and_reads_back_as_the_value_it_was() {
    let mut space = LabelSpace::new();
    let values = [Value::Null, Value::Unknown, Value::Bool(false), Value::Int(0), Value::Int(-7), "market".into(), Value::List(vec![1.into(), "a".into()]), Value::map([("k", Value::Null)])];
    let mut cells: Vec<Cell> = values.iter().map(|v| Cell::named(v, &mut space)).collect();
    for (value, cell) in values.iter().zip(&cells) {
        assert_eq!(cell.to_value(&space).as_ref(), Some(value));
        assert_eq!(Cell::find_named(value, &space).as_ref(), Some(cell));
    }
    cells.push(Cell::Absent);
    for (i, a) in cells.iter().enumerate() {
        for (j, b) in cells.iter().enumerate() {
            assert_eq!(a == b, i == j, "{a:?} and {b:?}");
        }
    }
    assert_eq!(Cell::Absent.to_value(&space), None);
    assert_eq!(Cell::Absent.value_or_unknown(&space), Value::Unknown);
    assert!(!Cell::Unknown.is_known() && !Cell::Absent.is_known() && Cell::Null.is_known() && Cell::Bool(false).is_known());
    assert_eq!(Cell::find_named(&"never seen".into(), &space), None, "a lookup adds no name");
    assert_eq!(std::mem::size_of::<Cell>(), 16);
    // Where a slot is declared to hold text, the text is not a name.
    let text = Cell::typed(&"a long story".into(), FieldType::String, &mut space);
    assert!(text.as_label().is_none());
    assert_eq!(text.text_in(&space), Some("a long story"));
    assert_eq!(space.find("a long story"), None);
    let place = Cell::typed(&"market".into(), FieldType::Entity, &mut space);
    assert_eq!(place.as_label(), space.find("market"));
    assert_eq!(Cell::Data(std::sync::Arc::new("market".into())).label_in(&space), space.find("market"));
}

#[test]
fn two_parts_on_one_wire_read_a_slot_as_the_same_field_even_of_a_type_nobody_declared() {
    let wire = nexus::Wire::from_vocabulary(&vocabulary());
    let (world, actors) = (wire.clone(), wire.clone());
    assert!(world.labels().same_space(actors.labels()));
    // One part writes an event of a type the vocabulary does not declare; the other reads it by slot.
    let text = event("made:up", Value::map([("who", "person:4".into()), ("count", 3.into())]));
    let typed = world.event(&text);
    let slot = actors.schemas(|s| s.event(typed.event_type).and_then(|schema| schema.slot_of(actors.labels().find("count").unwrap()))).expect("the reader has the writer's schema");
    assert_eq!(typed.row.slot(slot).as_int(), Some(3));
    assert_eq!(actors.text_event(&typed), text, "and it is the same event in text again");
    // An intent goes the other way.
    let intent = Intent::from_value(&Value::map([
        ("operation_id", "operation:1".into()),
        ("issuer_id", "actors:1".into()),
        ("action_type", "test:go".into()),
        ("schema_version", 1.into()),
        ("parameters", Value::map([("to", "bridge".into()), ("haste", 2.into())])),
    ]))
    .unwrap();
    let typed = actors.intent(&intent).unwrap();
    assert_eq!(world.text_intent(&typed), intent);
}
