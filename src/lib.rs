//! NEXUS: shared protocol and integration conventions for the BlackAxiom packages.
//! Depends on no engine.

pub mod abi;
pub mod conformance;
pub mod error;
pub mod id;
pub mod json;
pub mod message;
pub mod provider;
pub mod value;

pub use error::{ErrorCode, NexusError, Result};
pub use id::{Cursor, Frontier, QualifiedId, Revision, Tick};
pub use message::{Envelope, Event, Intent, ProtocolVersion, Receipt, Status, PROTOCOL};
pub use provider::{cap, LocalBus, Observer, Profile, Provider, Registry, ServiceDescriptor};
pub use value::{Value, FIXED_SCALE};
