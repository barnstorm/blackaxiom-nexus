use nexus::{association::*, *};
struct Independent(RecordRef);
impl Discovery for Independent {
    fn find(&self, k: SymbolKind, id: &str) -> Result<Vec<RecordRef>> {
        if (k, id) != (SymbolKind::Mark, "test:oak") {
            return Err(NexusError::new(ErrorCode::UnknownReference, "endpoint"));
        }
        Ok(vec![self.0.clone()])
    }
    fn labels(&self, r: &RecordRef) -> Result<Vec<SymbolRef>> {
        if *r != self.0 {
            return Err(NexusError::new(ErrorCode::UnknownReference, "endpoint"));
        }
        Ok(vec![(SymbolKind::Mark, "test:oak".into())])
    }
}
#[test]
fn independent() {
    let r = RecordRef::new("project", "model", "chair:17").unwrap();
    let c = Independent(r.clone());
    let (k, id) = c.labels(&r).unwrap().pop().unwrap();
    assert_eq!(c.find(k, &id).unwrap(), vec![r]);
    assert!(c.find(SymbolKind::Resource, &id).is_err());
}
#[test]
fn mark_file_versions() {
    let mut v = Vocabulary::new();
    assert!(Symbol::new(
        SymbolKind::Mark,
        "test:bad",
        "test:pack",
        "1",
        Value::map([("action", "a:b".into())])
    )
    .is_err());
    v.define(
        Symbol::new(
            SymbolKind::Mark,
            "test:oak",
            "test:pack",
            "1",
            Value::map([]),
        )
        .unwrap(),
    )
    .unwrap();
    let mut f = v.to_file("test:pack", "1");
    let mut loaded = Vocabulary::new();
    loaded.add_file(&f).unwrap();
    assert_eq!(loaded.hash(), v.hash());
    if let Value::Map(m) = &mut f {
        m.insert("format_version".into(), 2.into());
    }
    assert!(Vocabulary::new().add_file(&f).is_err());
}
