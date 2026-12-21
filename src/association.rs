//! Optional semantic discovery over an authorized view. Identity includes kind.
use crate::{RecordRef, Result, SymbolKind};
pub const READ: &str = "association.read";
pub const WRITE: &str = "association.write";
pub const CHANGES: &str = "association.changes";
pub const SNAPSHOT: &str = "association.snapshot";

/// Resolve a host's optional read service once, before starting the client.
pub fn activate(
    provider: Option<&dyn Discovery>,
    required: bool,
) -> Result<Option<&dyn Discovery>> {
    if required && provider.is_none() {
        return Err(crate::NexusError::new(
            crate::ErrorCode::Unsupported,
            "association.read is required",
        ));
    }
    Ok(provider)
}

/// Implementations return sorted, distinct, visible answers. Unknown and
/// inaccessible endpoints must be indistinguishable.
pub trait Discovery {
    fn find(&self, kind: SymbolKind, id: &str) -> Result<Vec<RecordRef>>;
    fn labels(&self, reference: &RecordRef) -> Result<Vec<(SymbolKind, String)>>;
}

pub type SymbolRef = (SymbolKind, String);

/// Any omitted is unrestricted. An explicit empty union matches nothing.
#[derive(Default, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Selection {
    pub all: Vec<SymbolRef>,
    pub any: Option<Vec<SymbolRef>>,
    pub none: Vec<SymbolRef>,
    pub instance: Option<String>,
    pub namespace: Option<String>,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Page {
    pub rows: Vec<RecordRef>,
    pub next: Option<String>,
    pub inspected: usize,
}
pub trait Browse: Discovery {
    fn select(
        &self,
        query: &Selection,
        after: Option<&str>,
        limit: usize,
        budget: usize,
    ) -> Result<Page>;
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Edit {
    Register(RecordRef),
    Retire(RecordRef),
    Reinstate(RecordRef),
    Attach(RecordRef, SymbolRef),
    Detach(RecordRef, SymbolRef),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch {
    pub scope: String,
    pub operation_id: String,
    pub expected_revision: u64,
    pub edits: Vec<Edit>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Applied {
    pub revision: u64,
    pub changed: usize,
}
/// A writer is bound by the host to exactly one scope.
pub trait Writer {
    fn submit(&mut self, batch: &Batch) -> Result<Applied>;
    fn status(&self, operation_id: &str) -> Result<Option<Applied>>;
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalidation {
    pub revision: u64,
    pub reference: RecordRef,
    pub symbol: Option<SymbolRef>,
    pub present: bool,
}
pub trait Changes {
    fn changes(&self, after: u64) -> Result<Vec<Invalidation>>;
}
