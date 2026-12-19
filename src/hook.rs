//! Hooks and handles: how one part says what it wrote, and how another reacts without scanning.
//!
//! - A **handle** is a label ([`Handle`]). It is how every part refers to the same entity, fact kind, action or
//!   story: by one number, with no pointer into another part's storage.
//! - A **hook** is a key a consumer watches ([`HookKey`]): an event type, a field of one entity, a field of any
//!   entity, or everything about one entity.
//! - The owner of some state says what it wrote as a list of [`Change`]s on the event it commits: the entity, the
//!   field, the value before and the value after. The text form of that list is the reserved payload field
//!   [`CHANGES_KEY`], which a game's own world code can write as easily as an engine can.
//! - Each consumer keeps its own table from key to what must react ([`crate::label::KeyMap`] is made for it).
//!   Reacting to a change is then a lookup of the keys the change fires ([`Change::keys`]), never a scan of
//!   everything that might care.
//!
//! NEXUS holds the key and the record. It holds no watcher table: what reacts, and how, is each engine's own.

use crate::label::{Label, LabelSpace};
use crate::slot::Cell;
use crate::value::Value;
use crate::vocabulary::FieldType;

/// How every part names one thing.
pub type Handle = Label;

/// The reserved payload field under which an event lists the fields it wrote, in text form:
/// `[{"subject": name, "field": name, "old": value, "new": value}, ...]`. `old` or `new` is left out where the
/// field did not exist before, or no longer does.
pub const CHANGES_KEY: &str = "changes";

/// What a consumer watches. A number: comparing and hashing one costs what a number costs.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct HookKey(u64);

/// Opaque, process-local position in a provider's change stream. A branch
/// shares the position only until its first write. Never persisted or hashed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HookCursor(u64);

impl HookCursor {
    pub fn fresh() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// All subjects whose availability or entity type might have changed since
/// the requested position, under the same observer and label space. A missing
/// list invalidates every dependent row. An empty list invalidates none.
pub struct EntityHooks {
    pub through: HookCursor,
    pub changed: Option<Vec<HookKey>>,
}

/// One directed relationship value: what `from` holds toward `to` in `dimension`. Three labels do not fit a
/// [`HookKey`], and a key on fewer would wake every reader of a much-connected entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelationKey {
    pub dimension: Label,
    pub from: Handle,
    pub to: Handle,
}

/// Every relationship value whose answer might have changed since the requested position, under the same observer
/// and label space: written, decayed or removed, whether or not an event told of it. A missing list invalidates
/// every dependent row. An empty list invalidates none.
pub struct RelationHooks {
    pub through: HookCursor,
    pub changed: Option<Vec<RelationKey>>,
}

const KIND_SHIFT: u32 = 62;
const HALF: u64 = (1 << 31) - 1;

/// The four kinds of thing a hook can be on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HookKind {
    /// An event of one type was committed.
    Event,
    /// One field of one entity was written.
    Field,
    /// One field was written, of whatever entity.
    AnySubject,
    /// Something of one entity was written.
    Subject,
}

impl HookKey {
    fn pack(kind: u64, a: Label, b: Label) -> HookKey {
        HookKey((kind << KIND_SHIFT) | ((u64::from(a.raw()) & HALF) << 31) | (u64::from(b.raw()) & HALF))
    }

    pub fn event(event_type: Label) -> HookKey {
        HookKey::pack(0, event_type, Label::from_raw(0))
    }

    pub fn field(subject: Handle, field: Label) -> HookKey {
        HookKey::pack(1, subject, field)
    }

    pub fn any_subject(field: Label) -> HookKey {
        HookKey::pack(2, Label::from_raw(0), field)
    }

    pub fn subject(subject: Handle) -> HookKey {
        HookKey::pack(3, subject, Label::from_raw(0))
    }

    pub fn kind(self) -> HookKind {
        match self.0 >> KIND_SHIFT {
            0 => HookKind::Event,
            1 => HookKind::Field,
            2 => HookKind::AnySubject,
            _ => HookKind::Subject,
        }
    }

    /// The two labels the key was made of; the one a kind does not use reads as label 0.
    pub fn labels(self) -> (Label, Label) {
        (Label::from_raw(((self.0 >> 31) & HALF) as u32), Label::from_raw((self.0 & HALF) as u32))
    }

    pub fn raw(self) -> u64 {
        self.0
    }
}

/// One field an owner wrote: which entity, which field, what it was and what it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub subject: Handle,
    pub field: Label,
    /// [`Cell::Absent`] where the field did not exist.
    pub old: Cell,
    /// [`Cell::Absent`] where the field no longer exists.
    pub new: Cell,
}

impl Change {
    /// The keys this change fires, most specific first: the field of the entity, the field of any entity, the
    /// entity.
    pub fn keys(&self) -> [HookKey; 3] {
        [HookKey::field(self.subject, self.field), HookKey::any_subject(self.field), HookKey::subject(self.subject)]
    }

    /// The change as the text form of an event carries it.
    pub fn to_value(&self, space: &LabelSpace) -> Value {
        let mut m = std::collections::BTreeMap::new();
        m.insert("subject".into(), Value::Str(space.name(self.subject).into()));
        m.insert("field".into(), Value::Str(space.name(self.field).into()));
        if let Some(old) = self.old.to_value(space) {
            m.insert("old".into(), old);
        }
        if let Some(new) = self.new.to_value(space) {
            m.insert("new".into(), new);
        }
        Value::Map(m.into())
    }

    /// Reads one change from its text form; none when it does not name a subject and a field, or says anything else
    /// besides `old` and `new`. `type_of` says what a field is declared to hold, so that a name in `old` or `new` is
    /// read as a label where it is one.
    pub fn from_value(v: &Value, space: &mut LabelSpace, type_of: impl Fn(Label) -> FieldType) -> Option<Change> {
        if !v.as_map()?.keys().all(|k| matches!(k.as_str(), "subject" | "field" | "old" | "new")) {
            return None;
        }
        let subject = space.intern(v.get("subject")?.as_str()?);
        let field = space.intern(v.get("field")?.as_str()?);
        let ty = type_of(field);
        let mut cell = |key: &str| v.get(key).map_or(Cell::Absent, |value| Cell::typed(value, ty, space));
        let old = cell("old");
        let new = cell("new");
        Some(Change { subject, field, old, new })
    }

    /// Reads a payload's [`CHANGES_KEY`] list; none unless every entry is a change.
    pub fn list_from_value(v: &Value, space: &mut LabelSpace, type_of: impl Fn(Label) -> FieldType) -> Option<Vec<Change>> {
        v.as_list()?.iter().map(|entry| Change::from_value(entry, space, &type_of)).collect()
    }
}
