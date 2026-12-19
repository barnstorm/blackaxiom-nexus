//! What a slot holds: a typed value in sixteen bytes.
//!
//! An engine's table is columns of cells, and a typed message's payload is a row of them ([`crate::typed`]). A cell
//! is a number, a truth value, a label, or one of the three non-values NEXUS 4 tells apart (`Absent` is the fourth:
//! nothing was written). Anything else (free text, a list, a map) is kept whole behind a pointer, and is read only
//! where text is read: at an edge.
//!
//! A [`Value`] is the edge form of the same thing. [`Cell::typed`] and [`Cell::named`] make a cell of a value, and
//! [`Cell::to_value`] gives the value back. A cell compares to another without the label space: two cells made by
//! the same rule in the same space are equal exactly when their values were.

use crate::label::{Label, LabelSpace};
use crate::value::Value;
use crate::vocabulary::FieldType;
use std::sync::Arc;

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Cell {
    /// Nothing is written here: the field is not there (NEXUS 4: "Distinguish absent, null, unknown, and false").
    #[default]
    Absent,
    Null,
    Unknown,
    Bool(bool),
    /// An integer, or a fixed-point quantity (NEXUS 4).
    Int(i64),
    /// A name: an entity, a symbol, an enumerated value.
    Label(Label),
    /// Free text, a list or a map, as it was given.
    Data(Arc<Value>),
    /// A list whose item layout was declared when the sender or receiver joined.
    Rows(Arc<crate::RowBatch>),
}

impl Cell {
    /// The cell for `value` in a slot declared to hold `ty`. Text becomes a label only where the slot is declared to
    /// hold a name (`entity` or `symbol`); elsewhere text is kept as text, so that text nobody declared (a message, an
    /// id made in play) never grows the label space.
    pub fn typed(value: &Value, ty: FieldType, space: &mut LabelSpace) -> Cell {
        match value {
            Value::Str(name) if matches!(ty, FieldType::Entity | FieldType::Symbol) => Cell::Label(space.intern(name)),
            other => Cell::plain(other),
        }
    }

    /// The cell for `value` where every text is a name. For a column an engine knows to hold names.
    pub fn named(value: &Value, space: &mut LabelSpace) -> Cell {
        match value {
            Value::Str(name) => Cell::Label(space.intern(name)),
            other => Cell::plain(other),
        }
    }

    /// As [`named`](Self::named), adding no name: `None` when `value` is a text the space has no label for, which is
    /// then equal to nothing stored. For a lookup, which must leave the space as it was.
    pub fn find_named(value: &Value, space: &LabelSpace) -> Option<Cell> {
        match value {
            Value::Str(name) => space.find(name).map(Cell::Label),
            other => Some(Cell::plain(other)),
        }
    }

    /// The cell for a value that holds no name.
    pub fn plain(value: &Value) -> Cell {
        match value {
            Value::Null => Cell::Null,
            Value::Unknown => Cell::Unknown,
            Value::Bool(b) => Cell::Bool(*b),
            Value::Int(i) => Cell::Int(*i),
            other => Cell::Data(Arc::new(other.clone())),
        }
    }

    /// The value this cell holds; none for [`Cell::Absent`].
    pub fn to_value(&self, space: &LabelSpace) -> Option<Value> {
        Some(match self {
            Cell::Absent => return None,
            Cell::Null => Value::Null,
            Cell::Unknown => Value::Unknown,
            Cell::Bool(b) => Value::Bool(*b),
            Cell::Int(i) => Value::Int(*i),
            Cell::Label(label) => Value::Str(space.name(*label).into()),
            Cell::Data(value) => (**value).clone(),
            Cell::Rows(batch) => batch.to_value(space),
        })
    }

    /// As [`to_value`](Self::to_value), an absent cell reading as unknown: what a query of a fact nobody holds
    /// answers (ANIMUS 8: "Preserve unknown facts as unknown").
    pub fn value_or_unknown(&self, space: &LabelSpace) -> Value {
        self.to_value(space).unwrap_or(Value::Unknown)
    }

    pub fn is_absent(&self) -> bool {
        matches!(self, Cell::Absent)
    }

    /// Whether the cell says something: it is neither absent nor unknown.
    pub fn is_known(&self) -> bool {
        !matches!(self, Cell::Absent | Cell::Unknown)
    }

    pub fn as_int(&self) -> Option<i64> {
        if let Cell::Int(i) = self { Some(*i) } else { None }
    }

    pub fn as_bool(&self) -> Option<bool> {
        if let Cell::Bool(b) = self { Some(*b) } else { None }
    }

    pub fn as_label(&self) -> Option<Label> {
        if let Cell::Label(l) = self { Some(*l) } else { None }
    }

    /// The label this cell names: its own, or that of the text it holds, when the space has one. Adds nothing.
    pub fn label_in(&self, space: &LabelSpace) -> Option<Label> {
        match self {
            Cell::Label(l) => Some(*l),
            Cell::Data(value) => value.as_str().and_then(|name| space.find(name)),
            _ => None,
        }
    }

    /// The text this cell holds or names.
    pub fn text_in<'a>(&'a self, space: &'a LabelSpace) -> Option<&'a str> {
        match self {
            Cell::Label(l) => Some(space.name(*l)),
            Cell::Data(value) => value.as_str(),
            _ => None,
        }
    }

    pub fn rows(&self) -> Option<&crate::RowBatch> {
        if let Cell::Rows(rows) = self { Some(rows) } else { None }
    }

    pub fn as_data(&self) -> Option<&Value> {
        if let Cell::Data(v) = self { Some(v) } else { None }
    }
}

impl From<i64> for Cell {
    fn from(i: i64) -> Self {
        Cell::Int(i)
    }
}

impl From<bool> for Cell {
    fn from(b: bool) -> Self {
        Cell::Bool(b)
    }
}

impl From<Label> for Cell {
    fn from(label: Label) -> Self {
        Cell::Label(label)
    }
}
