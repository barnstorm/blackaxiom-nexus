use nexus::{Cell, FieldType, Labels, MessageKind, Value, Wire};
use nexus::message::Event;

fn event(items: Vec<Value>) -> Event {
    Event {
        event_id: "event:1".into(), source: "provider".into(), sequence: 1,
        tick: 1, event_type: "batch".into(), actor_id: None, subject_ids: vec![],
        payload: Value::map([("items", Value::List(items))]),
        cause_event_ids: vec![], correlation_id: None, visibility: "public".into(), schema_version: 1,
    }
}

#[test]
fn independent_participants_share_one_layout_and_lossless_slots() {
    let wire = Wire::open(Labels::default());
    let fields = [("who", FieldType::Entity), ("flag", FieldType::Bool), ("value", FieldType::Any)];
    let declare = |fields: &[(&str, FieldType)]| wire.declare_rows(MessageKind::Event, "batch", "items", fields);
    declare(&fields).unwrap();
    declare(&fields).unwrap();
    assert!(declare(&fields[..2]).is_err());
    assert!(declare(&[fields[0], fields[0]]).is_err());
    assert!(declare(&[]).is_err());
    let msg = event(vec![
        Value::map([("flag", false.into()), ("who", "p".into()), ("value", Value::Unknown)]),
        Value::map([("value", Value::Null)]),
    ]);
    let typed = wire.event(&msg);
    let items = wire.labels().find("items").unwrap();
    let p = wire.labels().find("p").unwrap();
    wire.schemas(|s| {
        let batch = typed.field(items, s).rows().unwrap();
        assert_eq!(batch.len(), 2);
        let cells = batch.iter().flatten().cloned().collect();
        let packed = s.pack_rows(MessageKind::Event, typed.event_type, items, cells).unwrap();
        assert_eq!(&packed, typed.field(items, s));
        assert!(s.pack_rows(MessageKind::Event, typed.event_type, items, vec![Cell::Null]).is_err());
        let mut rows = batch.iter();
        assert_eq!(rows.next().unwrap(), &[Cell::Label(p), Cell::Bool(false), Cell::Unknown]);
        assert_eq!(rows.next().unwrap(), &[Cell::Absent, Cell::Absent, Cell::Null]);
    });
    assert_eq!(wire.text_event(&typed), msg);
}

#[test]
fn empty_batches_and_unexpected_records_round_trip() {
    let wire = Wire::open(Labels::default());
    wire.declare_rows(MessageKind::Event, "batch", "items", &[("id", FieldType::String)]).unwrap();
    for items in [vec![], vec![Value::Null], vec![Value::map([("extra", true.into())])]] {
        let empty = items.is_empty();
        let msg = event(items);
        let typed = wire.event(&msg);
        let field = wire.labels().find("items").unwrap();
        wire.schemas(|s| assert_eq!(typed.field(field, s).rows().is_some(), empty));
        assert_eq!(wire.text_event(&typed), msg);
    }
}
