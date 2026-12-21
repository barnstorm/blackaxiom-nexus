//! The shared vocabulary: every name the world, the actors, the narrative and the host use for the same thing
//! (specification 15; authoring guidance section 6, AA-020 to AA-028).
//!
//! A symbol is a name with a kind, an owner and a definition. A symbol file is plain JSON that any program can
//! read. A part checks the names it uses against a `Vocabulary`; it does not look in another part's records.
//! This module knows what a symbol is. It does not know what any symbol means to an engine.
//!
//! Field types inside a definition (`parameters[].type`, `fields[].type`, or an attribute/predicate's `type`)
//! must use the fixed list in [`FieldType`] so that two parts describing the same symbol hash identically.
//! Unknown keys inside `definition` (such as `emits`, `correlation`, `sensor`, `role`, `adapter`, `values`)
//! are allowed and preserved verbatim; they are part of the canonical definition hash.

use crate::error::{ErrorCode, NexusError, Result};
use crate::json;
use crate::message::{req, req_int, req_str};
use crate::value::Value;
use std::collections::BTreeMap;

pub const SYMBOLS_FORMAT: &str = "blackaxiom.symbols";
/// Version 1 was SCRIBE's four-kind file, which nothing read.
pub const SYMBOLS_FORMAT_VERSION: i64 = 2;
/// Only files declaring plain marks require the newer reader.
pub const MARKS_FORMAT_VERSION: i64 = 3;
/// Owner of the symbols NEXUS itself defines.
pub const OWNER: &str = "nexus:core";
/// Version of NEXUS's built-in symbols.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The fixed list of type words for fields in a symbol definition (`parameters[].type`, `fields[].type`,
/// and an attribute or predicate's `type`). Using one shared list ensures two parts writing the same symbol
/// produce the same hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FieldType {
    Bool,
    Int,
    Fixed,
    String,
    Entity,
    Symbol,
    List,
    Map,
    Any,
}

impl FieldType {
    pub const ALL: [FieldType; 9] = [
        FieldType::Bool,
        FieldType::Int,
        FieldType::Fixed,
        FieldType::String,
        FieldType::Entity,
        FieldType::Symbol,
        FieldType::List,
        FieldType::Map,
        FieldType::Any,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            FieldType::Bool => "bool",
            FieldType::Int => "int",
            FieldType::Fixed => "fixed",
            FieldType::String => "string",
            FieldType::Entity => "entity",
            FieldType::Symbol => "symbol",
            FieldType::List => "list",
            FieldType::Map => "map",
            FieldType::Any => "any",
        }
    }

    pub fn parse(s: &str) -> Option<FieldType> {
        FieldType::ALL.into_iter().find(|t| t.as_str() == s)
    }
}

/// The kinds of shared symbol. The first twelve are those of the authoring guidance, section 6. The last two
/// are the remaining kinds the registry of specification 15 exposes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SymbolKind {
    EntityType,
    Attribute,
    Resource,
    Unit,
    Relationship,
    Predicate,
    Action,
    ResultType,
    Event,
    Capability,
    AuthorityScope,
    TimeType,
    ObserverPolicy,
    Transition,
    Mark,
}

/// The twelve kinds of the authoring guidance, in its order.
pub const AUTHORING_KINDS: [SymbolKind; 12] = [
    SymbolKind::EntityType,
    SymbolKind::Attribute,
    SymbolKind::Resource,
    SymbolKind::Unit,
    SymbolKind::Relationship,
    SymbolKind::Predicate,
    SymbolKind::Action,
    SymbolKind::ResultType,
    SymbolKind::Event,
    SymbolKind::Capability,
    SymbolKind::AuthorityScope,
    SymbolKind::TimeType,
];

impl SymbolKind {
    pub const ALL: [SymbolKind; 15] = [
        SymbolKind::EntityType,
        SymbolKind::Attribute,
        SymbolKind::Resource,
        SymbolKind::Unit,
        SymbolKind::Relationship,
        SymbolKind::Predicate,
        SymbolKind::Action,
        SymbolKind::ResultType,
        SymbolKind::Event,
        SymbolKind::Capability,
        SymbolKind::AuthorityScope,
        SymbolKind::TimeType,
        SymbolKind::ObserverPolicy,
        SymbolKind::Transition,
        SymbolKind::Mark,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SymbolKind::EntityType => "entity_type",
            SymbolKind::Attribute => "attribute",
            SymbolKind::Resource => "resource",
            SymbolKind::Unit => "unit",
            SymbolKind::Relationship => "relationship",
            SymbolKind::Predicate => "predicate",
            SymbolKind::Action => "action",
            SymbolKind::ResultType => "result_type",
            SymbolKind::Event => "event",
            SymbolKind::Capability => "capability",
            SymbolKind::AuthorityScope => "authority_scope",
            SymbolKind::TimeType => "time_type",
            SymbolKind::ObserverPolicy => "observer_policy",
            SymbolKind::Transition => "transition",
            SymbolKind::Mark => "mark",
        }
    }

    pub fn parse(s: &str) -> Option<SymbolKind> {
        SymbolKind::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// One shared definition. Its identity is its kind and its name; its label is for people and is not part of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symbol {
    pub kind: SymbolKind,
    pub id: String,
    /// The package that owns the definition. Using a symbol does not transfer ownership (AA-021).
    pub owner: String,
    /// The owner's version this definition was taken from.
    pub version: String,
    /// Hash of kind, name and definition. A user of the symbol is pinned to it (AA-027).
    pub hash: String,
    pub label: Option<String>,
    pub definition: Value,
}

fn invalid(message: impl Into<String>) -> NexusError {
    NexusError::new(ErrorCode::InvalidSchema, message)
}

fn symbol_hash(kind: SymbolKind, id: &str, definition: &Value) -> String {
    json::hash(&Value::map([("kind", kind.as_str().into()), ("id", id.into()), ("definition", definition.clone())]))
}

/// A name inside a definition that must itself be a symbol: `(field, kind it names)`.
const DEFINITION_REFS: &[(SymbolKind, &str, SymbolKind)] = &[
    (SymbolKind::Attribute, "of", SymbolKind::EntityType),
    (SymbolKind::Attribute, "unit", SymbolKind::Unit),
    (SymbolKind::Resource, "unit", SymbolKind::Unit),
    (SymbolKind::Relationship, "from", SymbolKind::EntityType),
    (SymbolKind::Relationship, "to", SymbolKind::EntityType),
    (SymbolKind::Predicate, "subject", SymbolKind::EntityType),
    (SymbolKind::Predicate, "unit", SymbolKind::Unit),
    (SymbolKind::Action, "actor", SymbolKind::EntityType),
    (SymbolKind::Action, "result", SymbolKind::ResultType),
    (SymbolKind::Action, "authority", SymbolKind::AuthorityScope),
    (SymbolKind::Action, "capabilities", SymbolKind::Capability),
    // An authority scope that assigns execution authority names the operation types it assigns (NEXUS 14).
    (SymbolKind::AuthorityScope, "operations", SymbolKind::Action),
    (SymbolKind::TimeType, "unit", SymbolKind::Unit),
    (SymbolKind::Transition, "of", SymbolKind::EntityType),
];

/// Lists of typed fields inside a definition: `(kind, list field)`. Each entry may name an `entity_type`
/// and a `unit`.
const DEFINITION_FIELD_LISTS: &[(SymbolKind, &str)] = &[(SymbolKind::Action, "parameters"), (SymbolKind::Event, "fields"), (SymbolKind::ResultType, "fields")];

impl Symbol {
    pub fn new(kind: SymbolKind, id: &str, owner: &str, version: &str, definition: Value) -> Result<Symbol> {
        if id.is_empty() || id.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(invalid(format!("a symbol's name must not be empty or hold spaces: {id:?}")));
        }
        if owner.is_empty() {
            return Err(invalid(format!("{} {id} has no owner", kind.as_str())));
        }
        if definition.as_map().is_none() {
            return Err(invalid(format!("the definition of {} {id} must be an object", kind.as_str())));
        }
        if kind == SymbolKind::Mark {
            crate::QualifiedId::parse(id)?;
            if !definition.as_map().unwrap().is_empty() || version.is_empty() {
                return Err(invalid("a mark needs a version and an empty definition"));
            }
        }
        if matches!(kind, SymbolKind::Attribute | SymbolKind::Predicate) {
            if let Some(ty) = definition.get("type") {
                if ty.as_str().and_then(FieldType::parse).is_none() {
                    return Err(invalid(format!("{} {id}: unknown field type {ty:?}", kind.as_str())));
                }
            }
        }
        for (k, list) in DEFINITION_FIELD_LISTS {
            if *k != kind {
                continue;
            }
            if let Some(entries) = definition.get(list).and_then(Value::as_list) {
                for entry in entries {
                    if let Some(ty) = entry.get("type") {
                        if ty.as_str().and_then(FieldType::parse).is_none() {
                            return Err(invalid(format!("{} {id}: unknown field type {ty:?} in `{list}`", kind.as_str())));
                        }
                    }
                }
            }
        }
        for (k, field, _) in DEFINITION_REFS {
            if *k != kind {
                continue;
            }
            match definition.get(field) {
                None | Some(Value::Null) | Some(Value::Str(_)) => {}
                Some(Value::List(l)) if l.iter().all(|x| x.as_str().is_some()) => {}
                Some(_) => return Err(invalid(format!("{} {id}: `{field}` must be a name or a list of names", kind.as_str()))),
            }
        }
        let hash = symbol_hash(kind, id, &definition);
        Ok(Symbol { kind, id: id.into(), owner: owner.into(), version: version.into(), hash, label: None, definition })
    }

    pub fn with_label(mut self, label: &str) -> Symbol {
        self.label = if label.is_empty() { None } else { Some(label.into()) };
        self
    }

    /// The other symbols this definition names.
    pub fn references(&self) -> Vec<Reference> {
        let at = format!("{}/{}", self.kind.as_str(), self.id);
        let mut out = Vec::new();
        let mut push = |kind: SymbolKind, name: &str| {
            if !name.is_empty() && name != "any" {
                out.push(Reference::new(kind, name, &at));
            }
        };
        for (k, field, target) in DEFINITION_REFS {
            if *k != self.kind {
                continue;
            }
            match self.definition.get(field) {
                Some(Value::Str(name)) => push(*target, name),
                Some(Value::List(l)) => l.iter().filter_map(Value::as_str).for_each(|name| push(*target, name)),
                _ => {}
            }
        }
        for (k, list) in DEFINITION_FIELD_LISTS {
            if *k != self.kind {
                continue;
            }
            for entry in self.definition.get(list).and_then(Value::as_list).unwrap_or(&[]) {
                if let Some(name) = entry.get("entity_type").and_then(Value::as_str) {
                    push(SymbolKind::EntityType, name);
                }
                if let Some(name) = entry.get("unit").and_then(Value::as_str) {
                    push(SymbolKind::Unit, name);
                }
            }
        }
        out
    }

    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::new();
        m.insert("id".into(), self.id.as_str().into());
        m.insert("kind".into(), self.kind.as_str().into());
        m.insert("owner".into(), self.owner.as_str().into());
        m.insert("version".into(), self.version.as_str().into());
        m.insert("hash".into(), self.hash.as_str().into());
        if let Some(label) = &self.label {
            m.insert("label".into(), label.as_str().into());
        }
        m.insert("definition".into(), self.definition.clone());
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Result<Symbol> {
        let kind_name = req_str(v, "kind")?;
        let kind = SymbolKind::parse(&kind_name).ok_or_else(|| invalid(format!("unknown kind of symbol {kind_name:?}")))?;
        let s = Symbol::new(kind, &req_str(v, "id")?, &req_str(v, "owner")?, &req_str(v, "version")?, req(v, "definition")?.clone())?;
        let written = req_str(v, "hash")?;
        if written != s.hash {
            return Err(invalid(format!("{} {}: the definition does not match its hash", kind.as_str(), s.id)));
        }
        Ok(match v.get("label").and_then(Value::as_str) {
            Some(label) => s.with_label(label),
            None => s,
        })
    }
}

/// A use of a symbol: what kind of thing is named, its name, and where the use is.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Reference {
    pub kind: SymbolKind,
    pub id: String,
    /// The place of use, as a path the author can find (AA-026: report at the point of use).
    pub at: String,
}

impl Reference {
    pub fn new(kind: SymbolKind, id: &str, at: &str) -> Reference {
        Reference { kind, id: id.into(), at: at.into() }
    }

    pub fn to_value(&self) -> Value {
        Value::map([("kind", self.kind.as_str().into()), ("id", self.id.as_str().into()), ("at", self.at.as_str().into())])
    }
}

#[derive(Clone, Debug)]
struct Entry {
    symbol: Symbol,
    /// Whether this definition came from its owner's own file, or from a user's pinned copy.
    from_owner: bool,
}

/// Every symbol known to one composition or one project.
#[derive(Clone, Debug, Default)]
pub struct Vocabulary {
    symbols: BTreeMap<(SymbolKind, String), Entry>,
}

impl Vocabulary {
    pub fn new() -> Vocabulary {
        Vocabulary::default()
    }

    /// Adds one definition. The same definition again is the same symbol. A different definition under the same
    /// kind and name is refused: one name has one definition.
    pub fn define(&mut self, symbol: Symbol) -> Result<()> {
        self.insert(symbol, true, None)
    }

    fn conflict(&self, incoming: &Symbol, incoming_from_owner: bool) -> Option<NexusError> {
        let existing = self.symbols.get(&(incoming.kind, incoming.id.clone()))?;
        if existing.symbol.hash == incoming.hash {
            return None;
        }
        let details = Value::map([
            ("kind", incoming.kind.as_str().into()),
            ("id", incoming.id.as_str().into()),
            ("known_owner", existing.symbol.owner.as_str().into()),
            ("known_version", existing.symbol.version.as_str().into()),
            ("known_hash", existing.symbol.hash.as_str().into()),
            ("offered_owner", incoming.owner.as_str().into()),
            ("offered_version", incoming.version.as_str().into()),
            ("offered_hash", incoming.hash.as_str().into()),
        ]);
        let what = format!("{} {}", incoming.kind.as_str(), incoming.id);
        Some(if incoming_from_owner && existing.from_owner {
            NexusError::new(ErrorCode::DuplicateConflict, format!("{what} already has a different definition (owner {})", existing.symbol.owner)).with_details(details)
        } else {
            NexusError::new(
                ErrorCode::IncompatibleVersion,
                format!(
                    "{what} was written against {} version {} and does not match version {} now offered",
                    existing.symbol.owner, existing.symbol.version, incoming.version
                ),
            )
            .with_details(details)
        })
    }

    fn insert(&mut self, symbol: Symbol, from_owner: bool, _file: Option<&str>) -> Result<()> {
        if let Some(e) = self.conflict(&symbol, from_owner) {
            return Err(e);
        }
        let key = (symbol.kind, symbol.id.clone());
        match self.symbols.get_mut(&key) {
            Some(existing) => {
                // Same definition. Keep what the owner said about it, and a label if one is now known.
                if from_owner && !existing.from_owner {
                    existing.from_owner = true;
                    existing.symbol.owner = symbol.owner;
                    existing.symbol.version = symbol.version;
                }
                if existing.symbol.label.is_none() {
                    existing.symbol.label = symbol.label;
                }
            }
            None => {
                self.symbols.insert(key, Entry { symbol, from_owner });
            }
        }
        Ok(())
    }

    /// Loads a symbol file. It loads whole or not at all.
    pub fn add_file(&mut self, file: &Value) -> Result<()> {
        if req_str(file, "format")? != SYMBOLS_FORMAT {
            return Err(invalid(format!("not a symbol file: format is not {SYMBOLS_FORMAT:?}")));
        }
        let version = req_int(file, "format_version")?;
        if !matches!(version, SYMBOLS_FORMAT_VERSION | MARKS_FORMAT_VERSION) {
            return Err(NexusError::new(ErrorCode::IncompatibleVersion, format!("symbol file format version {version}; this reads version {SYMBOLS_FORMAT_VERSION}")));
        }
        let package = req_str(file, "package_id")?;
        let list = req(file, "symbols")?.as_list().ok_or_else(|| invalid("symbols must be a list"))?;
        let mut staged = self.clone();
        for v in list {
            let symbol = Symbol::from_value(v)?;
            if symbol.kind == SymbolKind::Mark && version < MARKS_FORMAT_VERSION {
                return Err(invalid("marks require symbols format 3"));
            }
            let from_owner = symbol.owner == package;
            staged.insert(symbol, from_owner, Some(&package))?;
        }
        *self = staged;
        Ok(())
    }

    pub fn get(&self, kind: SymbolKind, id: &str) -> Option<&Symbol> {
        self.symbols.get(&(kind, id.to_string())).map(|e| &e.symbol)
    }

    /// The symbol a reference names, with its owner and version (AA-020), or `UNKNOWN_REFERENCE`.
    pub fn resolve(&self, kind: SymbolKind, id: &str) -> Result<&Symbol> {
        self.get(kind, id).ok_or_else(|| {
            NexusError::new(ErrorCode::UnknownReference, format!("no {} named {id}", kind.as_str())).with_details(Value::map([("kind", kind.as_str().into()), ("id", id.into())]))
        })
    }

    pub fn contains(&self, kind: SymbolKind, id: &str) -> bool {
        self.get(kind, id).is_some()
    }

    /// The references that name nothing, in the order given.
    pub fn check(&self, references: &[Reference]) -> Vec<Reference> {
        references.iter().filter(|r| !self.contains(r.kind, &r.id)).cloned().collect()
    }

    /// Names used inside definitions that are not themselves defined. A draft may hold them (AA-026).
    pub fn unresolved_in_definitions(&self) -> Vec<Reference> {
        let mut out: Vec<Reference> = self.symbols.values().flat_map(|e| e.symbol.references()).filter(|r| !self.contains(r.kind, &r.id)).collect();
        out.sort_by(|a, b| (a.kind.as_str(), &a.id, &a.at).cmp(&(b.kind.as_str(), &b.id, &b.at)));
        out.dedup();
        out
    }

    pub fn symbols(&self) -> impl Iterator<Item = &Symbol> {
        self.symbols.values().map(|e| &e.symbol)
    }

    pub fn of_kind(&self, kind: SymbolKind) -> impl Iterator<Item = &Symbol> {
        self.symbols().filter(move |s| s.kind == kind)
    }

    /// The symbols `package` owns.
    pub fn local<'a>(&'a self, package: &'a str) -> impl Iterator<Item = &'a Symbol> {
        self.symbols().filter(move |s| s.owner == package)
    }

    /// The symbols `package` uses and does not own (AA-022).
    pub fn imported<'a>(&'a self, package: &'a str) -> impl Iterator<Item = &'a Symbol> {
        self.symbols().filter(move |s| s.owner != package)
    }

    pub fn len(&self) -> usize {
        self.symbols.len()
    }

    pub fn is_empty(&self) -> bool {
        self.symbols.is_empty()
    }

    /// One hash for the whole vocabulary: the kinds, names and definition hashes, in a fixed order.
    pub fn hash(&self) -> String {
        json::hash(&Value::List(self.symbols().map(|s| Value::List(vec![s.kind.as_str().into(), s.id.as_str().into(), s.hash.as_str().into()])).collect()))
    }

    /// The symbol file for `package`: what it owns and, pinned, what it uses.
    pub fn to_file(&self, package: &str, version: &str) -> Value {
        Value::map([
            ("format", SYMBOLS_FORMAT.into()),
            ("format_version", if self.of_kind(SymbolKind::Mark).next().is_some() {
                MARKS_FORMAT_VERSION
            } else { SYMBOLS_FORMAT_VERSION }.into()),
            ("package_id", package.into()),
            ("version", version.into()),
            ("hash", self.hash().into()),
            ("symbols", Value::List(self.symbols().map(Symbol::to_value).collect())),
        ])
    }
}

/// Every name NEXUS itself defines: the 25 shared state-family `authority_scope` symbols and the `public`
/// and `witnessed` observer policies of the provider contract. Owned by `nexus:core` at the crate's version.
pub fn builtin_vocabulary() -> Vocabulary {
    let mut v = crate::ownership::family::vocabulary();
    let public = Symbol::new(SymbolKind::ObserverPolicy, crate::provider::PUBLIC_POLICY, OWNER, VERSION, Value::Map(BTreeMap::new().into()))
        .expect("public is a valid observer_policy symbol")
        .with_label("Every observer may read it");
    v.define(public).expect("public does not collide with family names");
    let witnessed = Symbol::new(SymbolKind::ObserverPolicy, crate::provider::WITNESSED, OWNER, VERSION, Value::Map(BTreeMap::new().into()))
        .expect("witnessed is a valid observer_policy symbol")
        .with_label("Only those present may read it: the event lists them under witnesses");
    v.define(witnessed).expect("witnessed does not collide with family names");
    v
}

/// The names of the coordinator's own records: the event schemas of the coordinator's journal
/// ([`coordinator::event`](crate::coordinator::event)) and the `inspection` observer policy it is written under.
/// Owned by `nexus:core` at the crate's version. They are kept apart from [`builtin_vocabulary`]: that one is the
/// shared vocabulary content is written against, and no content names a coordinator record; a consumer of the
/// coordinator's journal reads its schemas here.
pub fn coordinator_vocabulary() -> Vocabulary {
    let mut v = Vocabulary::new();
    for (event_type, fields) in crate::coordinator::event::ALL {
        let fields = fields.iter().map(|(name, ty)| Value::map([("name", (*name).into()), ("type", (*ty).into())])).collect();
        let symbol = Symbol::new(SymbolKind::Event, event_type, OWNER, VERSION, Value::map([("fields", Value::List(fields))])).expect("a coordinator event is a valid event symbol");
        v.define(symbol).expect("coordinator event names are distinct");
    }
    let inspection = Symbol::new(SymbolKind::ObserverPolicy, crate::provider::INSPECTION, OWNER, VERSION, Value::Map(BTreeMap::new().into()))
        .expect("inspection is a valid observer_policy symbol")
        .with_label("The privileged inspection channel: the coordinator's own records");
    v.define(inspection).expect("inspection is one name");
    v
}
