//! NEXUS: shared protocol and integration conventions for the BlackAxiom packages.
//! Depends on no engine.

pub mod abi;
pub mod compose;
pub mod conformance;
pub mod content;
pub mod contract;
pub mod coordinator;
pub mod error;
pub mod association;
pub mod hook;
pub mod id;
pub mod json;
pub mod label;
pub mod message;
pub mod ownership;
pub mod provider;
pub mod query;
pub mod record;
pub mod shared;
pub mod slot;
pub mod text;
mod batch;
pub use batch::RowBatch;
pub mod typed;
pub mod value;
pub mod vocabulary;

pub use compose::{
    Composition, PartSchedule, Presentation, Replay, ReplayedStep, ScheduledPart, TickReport,
};
pub use content::{bundle_hash, ContentManifest, ContentRegistry, BUNDLE_FORMAT};
pub use contract::{
    ActivityHandoff, Advance, Checkpoint, DecisionCollector, HandoffRequest, InterventionClass,
    InterventionDecision, NarrativeRequest, NarrativeRequestStatus, NarrativeRunner, PendingRequest,
    Reservation,
    ReservationProvider, Transfer, TransferLeg,
};
pub use coordinator::{
    Barrier, ComponentCheckpoint, CoordinatedCheckpoint, Coordinator, CoordinatorLimits, TxDecision,
};
pub use error::{ErrorCode, NexusError, Result};
pub use hook::{Change, EntityHooks, HookCursor, Handle, HookKey, HookKind, RelationHooks, RelationKey, CHANGES_KEY};
pub use id::{Cursor, Frontier, QualifiedId, RecordRef, Revision, Tick};
pub use label::{KeyMap, KeySet, Label, LabelSpace, Labels};
pub use message::{
    Envelope, Event, Intent, ProtocolVersion, Receipt, Status, INTENT_CAUSATION_KEY,
    INTENT_CORRELATION_KEY, PROTOCOL,
};
pub use ownership::{Authority, Grant, OwnershipMap, Slots};
pub use provider::{
    cap, journal, ClockMode, EventFilter, Journal, Lease, LeaseManager, LocalBus, Observer,
    Profile, ProfileKind, Provider, Registry, ServiceDescriptor,
};
pub use query::{
    topology, Balance, BalanceQuery, Fact, SharedQuery, TopologyConditions, TopologyLink,
    TopologyLocation, TopologyOpportunity, TopologyProximity, TopologyQuery, TopologyRoute,
};
pub use shared::{Lead, Shared, SharedMap};
pub use slot::Cell;
pub use text::Text;
pub use typed::{Field, MessageKind, Row, Schema, Schemas, TypedEvent, TypedIntent, Wire};
pub use value::{Value, FIXED_SCALE};
pub use vocabulary::{builtin_vocabulary, FieldType, Reference, Symbol, SymbolKind, Vocabulary};
