//! Typed messages: an event or an intent as labels and typed slots.
//!
//! This is the second thing the engines share. A message's header (its type, who sent it, whom it is about) is
//! labels ([`crate::label`]); its payload is a row of cells ([`crate::slot`]) laid out by the message type's declared
//! schema ([`Schema`]); and an event also lists the fields its sender wrote ([`crate::hook::Change`]). An engine
//! reads a message in numbers: it finds its rules by the type's label and reads a field by its slot.
//!
//! The text forms ([`Event`], [`Intent`]) remain what a game's script, a save file, a journal query and a wire
//! carry (NEXUS 5: JSON is the baseline codec). [`TypedEvent::from_event`] and [`TypedEvent::to_event`] cross that
//! edge and lose nothing: an event made into slots and back is the event it was. A part that speaks only text (a
//! game's own world code, a remote provider) is translated at the boundary by whoever composes it, and the engines
//! cannot tell.
//!
//! # Schemas
//!
//! [`Schemas`] is compiled once from the shared vocabulary: an `event` symbol's `fields`, an `action` symbol's
//! `parameters`, a `result_type` symbol's `fields`, and the declared type of every `predicate` and `attribute`.
//! A message type nobody declared gets an *open* schema: its fields are numbered as they are first met, and typed
//! `any`. A declared schema is fixed; a field it does not name is carried beside the slots and read as text.

use crate::error::{ErrorCode, NexusError, Result};
use crate::hook::{Change, CHANGES_KEY};
use crate::id::Tick;
use crate::label::{KeyMap, Label, LabelSpace, Labels};
use crate::message::{Event, Intent};
use crate::slot::Cell;
use crate::text::Text;
use crate::value::Value;
use crate::vocabulary::{FieldType, SymbolKind, Vocabulary};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

/// One declared field of a message: its name and what it holds. Its slot is its place in the schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Field {
    pub name: Label,
    pub ty: FieldType,
}

/// The layout of one message type's payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schema {
    pub name: Label,
    pub fields: Vec<Field>,
    /// Nobody declared this type: a field it has not met yet is given the next slot.
    pub open: bool,
}

impl Schema {
    /// The slot of `field`. A handful of number comparisons: a payload has few fields.
    pub fn slot_of(&self, field: Label) -> Option<usize> {
        self.fields.iter().position(|f| f.name == field)
    }
}

/// What a message is: the three kinds of thing the vocabulary gives a payload layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MessageKind {
    Event,
    Action,
    Result,
}

/// Every message layout and value type the shared vocabulary declares, by label.
#[derive(Clone, Debug, Default)]
pub struct Schemas {
    events: KeyMap<Label, Schema>,
    actions: KeyMap<Label, Schema>,
    results: KeyMap<Label, Schema>,
    /// What a predicate or an attribute is declared to hold.
    types: KeyMap<Label, FieldType>,
    batches: std::collections::HashMap<(MessageKind, Label, Label), Arc<[Field]>>,
}

impl Schemas {
    pub fn new() -> Schemas {
        Schemas::default()
    }

    /// Compiles the layouts `vocabulary` declares. `space` should be the space made from the same vocabulary
    /// ([`LabelSpace::from_vocabulary`]); then every name here is a declared label, and nothing is added to it.
    pub fn from_vocabulary(vocabulary: &Vocabulary, space: &mut LabelSpace) -> Schemas {
        let mut schemas = Schemas::new();
        for symbol in vocabulary.symbols() {
            let name = space.intern(&symbol.id);
            let (kind, list) = match symbol.kind {
                SymbolKind::Event => (MessageKind::Event, "fields"),
                SymbolKind::Action => (MessageKind::Action, "parameters"),
                SymbolKind::ResultType => (MessageKind::Result, "fields"),
                SymbolKind::Predicate | SymbolKind::Attribute => {
                    if let Some(ty) = symbol.definition.get("type").and_then(Value::as_str).and_then(FieldType::parse) {
                        schemas.types.insert(name, ty);
                    }
                    continue;
                }
                _ => continue,
            };
            let fields = symbol
                .definition
                .get(list)
                .and_then(Value::as_list)
                .unwrap_or(&[])
                .iter()
                .filter_map(|entry| {
                    let field = entry.get("name").and_then(Value::as_str)?;
                    let ty = entry.get("type").and_then(Value::as_str).and_then(FieldType::parse).unwrap_or(FieldType::Any);
                    Some(Field { name: space.intern(field), ty })
                })
                .collect();
            schemas.declare(kind, name, fields);
        }
        schemas
    }

    fn of_kind(&self, kind: MessageKind) -> &KeyMap<Label, Schema> {
        match kind {
            MessageKind::Event => &self.events,
            MessageKind::Action => &self.actions,
            MessageKind::Result => &self.results,
        }
    }

    fn of_kind_mut(&mut self, kind: MessageKind) -> &mut KeyMap<Label, Schema> {
        match kind {
            MessageKind::Event => &mut self.events,
            MessageKind::Action => &mut self.actions,
            MessageKind::Result => &mut self.results,
        }
    }

    /// Declares the layout of the `kind` named `name`: its fields, in slot order. It replaces an open layout met
    /// before; messages laid out by the open one still read, by field name.
    pub fn declare(&mut self, kind: MessageKind, name: Label, fields: Vec<Field>) {
        self.of_kind_mut(kind).insert(name, Schema { name, fields, open: false });
    }

    pub fn get(&self, kind: MessageKind, name: Label) -> Option<&Schema> {
        self.of_kind(kind).get(&name)
    }

    pub fn event(&self, name: Label) -> Option<&Schema> {
        self.events.get(&name)
    }

    pub fn action(&self, name: Label) -> Option<&Schema> {
        self.actions.get(&name)
    }

    /// The layout of `name`, an open one made now if nobody declared it.
    fn schema_mut(&mut self, kind: MessageKind, name: Label) -> &mut Schema {
        self.of_kind_mut(kind).entry(name).or_insert_with(|| Schema { name, fields: Vec::new(), open: true })
    }

    /// Pack a declared list slot directly from row-major cells. No script
    /// representation is needed on the path between native participants.
    pub fn pack_rows(&self, kind: MessageKind, message: Label, field: Label, cells: Vec<Cell>) -> Result<Cell> {
        self.batches.get(&(kind, message, field))
            .and_then(|layout| crate::RowBatch::from_cells(layout, cells))
            .map(|rows| Cell::Rows(Arc::new(rows)))
            .ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "undeclared or incomplete row batch"))
    }

    /// What the predicate or attribute `name` is declared to hold; `any` when nothing declares it.
    pub fn value_type(&self, name: Label) -> FieldType {
        self.types.get(&name).copied().unwrap_or(FieldType::Any)
    }

    /// The predicates and attributes declared to hold free text (`string`): their text is not a name.
    pub fn text_valued(&self) -> Vec<Label> {
        let mut text: Vec<Label> = self.types.iter().filter(|(_, ty)| matches!(ty, FieldType::String)).map(|(name, _)| *name).collect();
        text.sort_unstable();
        text
    }

    /// Says what `name` holds, for a predicate or attribute the content declares and the vocabulary does not.
    pub fn declare_type(&mut self, name: Label, ty: FieldType) {
        self.types.insert(name, ty);
    }
}

/// A payload laid out in slots, and what of it no slot holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Row {
    /// One cell per field of the schema, in slot order; [`Cell::Absent`] where the message does not say the field.
    /// It may be shorter than an open schema that has grown since: a slot past its end is absent.
    pub slots: Vec<Cell>,
    /// What no slot holds: the fields a declared schema does not name (a map), or the whole payload when it is not a
    /// map. None when every field has its slot.
    pub rest: Option<Value>,
}

impl Row {
    /// Lays `payload` out by the schema of `name`. `skip` names one field left for the caller to read.
    fn lay_out(payload: &Value, kind: MessageKind, name: Label, schemas: &mut Schemas, space: &mut LabelSpace, skip: Option<&str>) -> Row {
        let Value::Map(map) = payload else {
            return Row { slots: Vec::new(), rest: Some(payload.clone()) };
        };
        let layouts = &schemas.batches;
        let table = match kind {
            MessageKind::Event => &mut schemas.events,
            MessageKind::Action => &mut schemas.actions,
            MessageKind::Result => &mut schemas.results,
        };
        let schema = table.entry(name).or_insert_with(|| Schema { name, fields: Vec::new(), open: true });
        let mut slots = vec![Cell::Absent; schema.fields.len()];
        let mut rest: Option<BTreeMap<Text, Value>> = None;
        for (key, value) in map.iter() {
            if skip == Some(key.as_str()) {
                continue;
            }
            // A field name is a name: a schema's are declared, and an open schema's are few.
            let known = if schema.open { Some(space.intern(key)) } else { space.find(key) };
            let slot = known.and_then(|field| match schema.slot_of(field) {
                Some(slot) => Some(slot),
                None if schema.open => {
                    schema.fields.push(Field { name: field, ty: FieldType::Any });
                    slots.push(Cell::Absent);
                    Some(schema.fields.len() - 1)
                }
                None => None,
            });
            match slot {
                Some(slot) => {
                    let field = schema.fields[slot];
                    let batch = match value {
                        Value::List(items) if !layouts.is_empty() => layouts.get(&(kind, name, field.name))
                            .and_then(|fields| crate::RowBatch::read(fields, items, space)),
                        _ => None,
                    };
                    slots[slot] = match batch {
                        Some(rows) => Cell::Rows(Arc::new(rows)),
                        None => Cell::typed(value, field.ty, space),
                    };
                }
                None => {
                    rest.get_or_insert_with(BTreeMap::new).insert(key.clone(), value.clone());
                }
            }
        }
        Row { slots, rest: rest.map(|m| Value::Map(m.into())) }
    }

    /// The payload this row was laid out from, with `extra` fields added.
    fn to_payload(&self, schema: Option<&Schema>, space: &LabelSpace, extra: impl IntoIterator<Item = (Text, Value)>) -> Value {
        let mut map: BTreeMap<Text, Value> = match &self.rest {
            Some(Value::Map(rest)) => rest.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            Some(other) => return other.clone(),
            None => BTreeMap::new(),
        };
        if let Some(schema) = schema {
            for (field, cell) in schema.fields.iter().zip(&self.slots) {
                if let Some(value) = cell.to_value(space) {
                    map.insert(space.name(field.name).into(), value);
                }
            }
        }
        map.extend(extra);
        Value::Map(map.into())
    }

    /// The cell in `slot`; absent past the end.
    pub fn slot(&self, slot: usize) -> &Cell {
        const ABSENT: Cell = Cell::Absent;
        self.slots.get(slot).unwrap_or(&ABSENT)
    }

    /// A field no slot holds, read from what was carried beside the slots.
    pub fn rest_field(&self, name: &str) -> Option<&Value> {
        self.rest.as_ref().and_then(|rest| rest.get(name))
    }
}

/// An event as an engine reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypedEvent {
    pub event_type: Label,
    /// The journal's owner: the provider that committed it.
    pub source: Label,
    pub sequence: u64,
    pub tick: Tick,
    /// [`Label::NONE`] when the event names no actor.
    pub actor: Label,
    pub subjects: Vec<Label>,
    pub visibility: Label,
    pub schema_version: u32,
    /// The payload, by the event type's schema.
    pub row: Row,
    /// The fields the sender wrote, with the value before and after ([`crate::hook`]).
    pub changes: Vec<Change>,
    /// The parts that stay text: read where text is read.
    pub event_id: Text,
    pub cause_event_ids: Vec<Text>,
    pub correlation_id: Option<Text>,
}

impl TypedEvent {
    /// The event in labels and slots. Names it carries that the space did not hold are added to it; a payload field of
    /// an undeclared event type is given a slot in that type's open schema.
    pub fn from_event(event: &Event, schemas: &mut Schemas, space: &mut LabelSpace) -> TypedEvent {
        let event_type = space.intern(&event.event_type);
        let changes = event
            .payload
            .get(CHANGES_KEY)
            .and_then(|list| {
                let types = &*schemas;
                Change::list_from_value(list, space, |field| types.value_type(field))
            })
            // An empty list says nothing was written, and is carried as the payload field it is.
            .filter(|changes| !changes.is_empty());
        // A `changes` field that is not a list of changes is some payload of the sender's own: it keeps its slot.
        let skip = changes.is_some().then_some(CHANGES_KEY);
        let row = Row::lay_out(&event.payload, MessageKind::Event, event_type, schemas, space, skip);
        TypedEvent {
            event_type,
            source: space.intern(&event.source),
            sequence: event.sequence,
            tick: event.tick,
            actor: event.actor_id.as_deref().map_or(Label::NONE, |a| space.intern(a)),
            subjects: event.subject_ids.iter().map(|s| space.intern(s)).collect(),
            visibility: space.intern(&event.visibility),
            schema_version: event.schema_version,
            row,
            changes: changes.unwrap_or_default(),
            event_id: event.event_id.as_str().into(),
            cause_event_ids: event.cause_event_ids.iter().map(|c| c.as_str().into()).collect(),
            correlation_id: event.correlation_id.as_deref().map(Text::from),
        }
    }

    /// The event in text: what a journal keeps, a script reads and a wire carries.
    pub fn to_event(&self, schemas: &Schemas, space: &LabelSpace) -> Event {
        let changes = (!self.changes.is_empty()).then(|| (Text::from(CHANGES_KEY), Value::List(self.changes.iter().map(|c| c.to_value(space)).collect())));
        Event {
            event_id: self.event_id.to_string(),
            source: space.name(self.source).to_string(),
            sequence: self.sequence,
            tick: self.tick,
            event_type: space.name(self.event_type).to_string(),
            actor_id: self.actor.some().map(|a| space.name(a).to_string()),
            subject_ids: self.subjects.iter().map(|s| space.name(*s).to_string()).collect(),
            payload: self.row.to_payload(schemas.event(self.event_type), space, changes),
            cause_event_ids: self.cause_event_ids.iter().map(Text::to_string).collect(),
            correlation_id: self.correlation_id.as_ref().map(Text::to_string),
            visibility: space.name(self.visibility).to_string(),
            schema_version: self.schema_version,
        }
    }

    /// The payload field `field`, from its slot.
    pub fn field(&self, field: Label, schemas: &Schemas) -> &Cell {
        const ABSENT: Cell = Cell::Absent;
        match schemas.event(self.event_type).and_then(|schema| schema.slot_of(field)) {
            Some(slot) => self.row.slot(slot),
            None => &ABSENT,
        }
    }

    /// The first subject, or [`Label::NONE`].
    pub fn subject(&self) -> Label {
        self.subjects.first().copied().unwrap_or(Label::NONE)
    }
}

/// An intent as an engine reads it: the action by label, its parameters by the action's declared slots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypedIntent {
    pub action_type: Label,
    pub issuer: Label,
    /// [`Label::NONE`] when the intent names no actor.
    pub actor: Label,
    pub schema_version: u32,
    pub effective_tick: Option<Tick>,
    pub execution_epoch: Option<u64>,
    /// The parameters, by the action's schema.
    pub row: Row,
    /// The parts that stay text.
    pub operation_id: Text,
    pub expected_revisions: BTreeMap<String, String>,
}

impl TypedIntent {
    /// The intent in labels and slots. `parameters` must be a map, or absent.
    pub fn from_intent(intent: &Intent, schemas: &mut Schemas, space: &mut LabelSpace) -> Result<TypedIntent> {
        if !matches!(intent.parameters, Value::Map(_) | Value::Null) {
            return Err(NexusError::new(ErrorCode::InvalidSchema, "an intent's parameters must be an object"));
        }
        let action_type = space.intern(&intent.action_type);
        let row = Row::lay_out(&intent.parameters, MessageKind::Action, action_type, schemas, space, None);
        Ok(TypedIntent {
            action_type,
            issuer: space.intern(&intent.issuer_id),
            actor: intent.actor_ref.as_deref().map_or(Label::NONE, |a| space.intern(a)),
            schema_version: intent.schema_version,
            effective_tick: intent.effective_tick,
            execution_epoch: intent.execution_epoch,
            row,
            operation_id: intent.operation_id.as_str().into(),
            expected_revisions: intent.expected_revisions.clone(),
        })
    }

    /// The intent in text.
    pub fn to_intent(&self, schemas: &Schemas, space: &LabelSpace) -> Intent {
        Intent {
            operation_id: self.operation_id.to_string(),
            issuer_id: space.name(self.issuer).to_string(),
            actor_ref: self.actor.some().map(|a| space.name(a).to_string()),
            action_type: space.name(self.action_type).to_string(),
            schema_version: self.schema_version,
            effective_tick: self.effective_tick,
            expected_revisions: self.expected_revisions.clone(),
            execution_epoch: self.execution_epoch,
            parameters: self.row.to_payload(schemas.action(self.action_type), space, None),
        }
    }

    /// The parameter `name`, from its slot.
    pub fn parameter(&self, name: Label, schemas: &Schemas) -> &Cell {
        const ABSENT: Cell = Cell::Absent;
        match schemas.action(self.action_type).and_then(|schema| schema.slot_of(name)) {
            Some(slot) => self.row.slot(slot),
            None => &ABSENT,
        }
    }
}

/// What the two ends of a typed message share: the label space and the schemas. A composition makes one from the
/// vocabulary and hands it to each part; a slot number means the same field at both ends because both read it here.
/// A message type nobody declared gets its schema here the first time either end meets it.
#[derive(Clone)]
pub struct Wire {
    labels: Labels,
    schemas: Arc<RwLock<Schemas>>,
}

impl Wire {
    /// A row of an open schema can be read by slot only on the wire that
    /// assigned its field positions. Equal label spaces alone do not suffice.
    pub fn same_wire(&self, other: &Wire) -> bool {
        Arc::ptr_eq(&self.schemas, &other.schemas)
    }

    /// The wire every part that loaded `vocabulary` shares.
    pub fn from_vocabulary(vocabulary: &Vocabulary) -> Wire {
        let mut space = LabelSpace::from_vocabulary(vocabulary);
        let schemas = Schemas::from_vocabulary(vocabulary, &mut space);
        Wire { labels: Labels::new(space), schemas: Arc::new(RwLock::new(schemas)) }
    }

    /// A wire over a label space the parts already share, with no schema declared.
    pub fn open(labels: Labels) -> Wire {
        Wire { labels, schemas: Arc::new(RwLock::new(Schemas::new())) }
    }

    pub fn labels(&self) -> &Labels {
        &self.labels
    }

    /// Declare one repeated field at load. Two parts joining the same wire
    /// must agree on column order and types. Rejoining is idempotent.
    pub fn declare_rows(&self, kind: MessageKind, message: &str, field: &str, fields: &[(&str, FieldType)]) -> Result<()> {
        let invalid = || NexusError::new(ErrorCode::InvalidSchema, format!("invalid or conflicting row layout for {message}.{field}"));
        if message.is_empty() || field.is_empty() || fields.is_empty()
            || fields.iter().enumerate().any(|(i, (name, _))| name.is_empty() || fields[..i].iter().any(|f| f.0 == *name)) {
            return Err(invalid());
        }
        let mut schemas = self.schemas.write().unwrap_or_else(|e| e.into_inner());
        self.labels.write(|space| {
            let name = space.intern(message);
            let column = space.intern(field);
            let key = (kind, name, column);
            if let Some(previous) = schemas.batches.get(&key) {
                let same = previous.len() == fields.len() && previous.iter().zip(fields).all(|(f, (id, ty))| {
                    f.ty == *ty && space.name(f.name) == *id
                });
                return if same { Ok(()) } else { Err(invalid()) };
            }
            let schema = schemas.schema_mut(kind, name);
            match schema.slot_of(column) {
                Some(at) if !matches!(schema.fields[at].ty, FieldType::List | FieldType::Any) => return Err(invalid()),
                None if !schema.open => return Err(invalid()),
                None => schema.fields.push(Field { name: column, ty: FieldType::List }),
                _ => {}
            }
            let layout: Arc<[Field]> = fields.iter().map(|(id, ty)| Field { name: space.intern(id), ty: *ty }).collect();
            schemas.batches.insert(key, layout);
            Ok(())
        })
    }

    /// Reads the schemas.
    pub fn schemas<R>(&self, with: impl FnOnce(&Schemas) -> R) -> R {
        with(&self.schemas.read().unwrap_or_else(|e| e.into_inner()))
    }

    /// The event in labels and slots.
    pub fn event(&self, event: &Event) -> TypedEvent {
        let mut schemas = self.schemas.write().unwrap_or_else(|e| e.into_inner());
        self.labels.write(|space| TypedEvent::from_event(event, &mut schemas, space))
    }

    /// The event in text, as a script or a journal reads it.
    pub fn text_event(&self, event: &TypedEvent) -> Event {
        let schemas = self.schemas.read().unwrap_or_else(|e| e.into_inner());
        event.to_event(&schemas, &self.labels.read())
    }

    /// The intent in labels and slots.
    pub fn intent(&self, intent: &Intent) -> Result<TypedIntent> {
        let mut schemas = self.schemas.write().unwrap_or_else(|e| e.into_inner());
        self.labels.write(|space| TypedIntent::from_intent(intent, &mut schemas, space))
    }

    /// The intent in text.
    pub fn text_intent(&self, intent: &TypedIntent) -> Intent {
        let schemas = self.schemas.read().unwrap_or_else(|e| e.into_inner());
        intent.to_intent(&schemas, &self.labels.read())
    }
}
