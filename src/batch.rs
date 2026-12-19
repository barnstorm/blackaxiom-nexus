//! Repeated records in one message slot. The schema belongs to the wire.
//! Each message holds one contiguous run of cells, with no map per row.
use crate::{Cell, Field, Label, LabelSpace, Value};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RowBatch {
    fields: Arc<[Field]>,
    cells: Vec<Cell>,
}

impl RowBatch {
    pub(crate) fn from_cells(fields: &Arc<[Field]>, cells: Vec<Cell>) -> Option<Self> {
        if cells.len() % fields.len() != 0 { return None; }
        Some(Self { fields: fields.clone(), cells })
    }

    pub fn fields(&self) -> &[Field] { &self.fields }

    pub fn slot_of(&self, name: Label) -> Option<usize> {
        self.fields.iter().position(|f| f.name == name)
    }

    pub fn len(&self) -> usize { self.cells.len() / self.fields.len() }
    pub fn is_empty(&self) -> bool { self.cells.is_empty() }

    pub fn iter(&self) -> std::slice::ChunksExact<'_, Cell> {
        self.cells.chunks_exact(self.fields.len())
    }

    /// An unrecognized extension or a malformed record stays on the lossless
    /// edge path. Never silently erase an unknown field from the journal.
    pub(crate) fn read(fields: &Arc<[Field]>, rows: &[Value], space: &mut LabelSpace) -> Option<Self> {
        let width = fields.len();
        let mut cells = vec![Cell::Absent; width.checked_mul(rows.len())?];
        for (record, row) in rows.iter().zip(cells.chunks_exact_mut(width)) {
            let Value::Map(map) = record else { return None };
            for (key, value) in map.iter() {
                let label = space.find(key)?;
                let at = fields.iter().position(|f| f.name == label)?;
                row[at] = Cell::typed(value, fields[at].ty, space);
            }
        }
        Some(Self { fields: fields.clone(), cells })
    }

    pub fn to_value(&self, space: &LabelSpace) -> Value {
        Value::List(self.iter().map(|row| {
            let record: std::collections::BTreeMap<_, _> = self.fields.iter().zip(row).filter_map(|(field, cell)| {
                Some((space.name(field.name).into(), cell.to_value(space)?))
            }).collect();
            Value::Map(record.into())
        }).collect())
    }
}
