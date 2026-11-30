//! Provider contract, service descriptors, registry and in-process bus.

use crate::error::{ErrorCode, NexusError, Result};
use crate::id::{Cursor, Frontier};
use crate::message::{Event, Intent, ProtocolVersion, Receipt, PROTOCOL};
use crate::value::Value;
use std::collections::{BTreeMap, BTreeSet};

pub mod cap {
    pub const STATE_QUERY: &str = "state.query";
    pub const HISTORY_READ: &str = "history.read";
    pub const ACTION_SUBMIT: &str = "action.submit";
    pub const ACTION_STATUS: &str = "action.status";
    pub const ACTION_CANCEL: &str = "action.cancel";
    pub const RESERVATION_ACQUIRE: &str = "reservation.acquire";
    pub const CHECKPOINT_EXPORT: &str = "checkpoint.export";
    pub const CHECKPOINT_RESTORE: &str = "checkpoint.restore";
    pub const BRANCH_CLONE: &str = "branch.clone";
    pub const DECISION_COLLECT: &str = "decision.collect";
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockMode {
    HostDriven,
    OwnClock,
    Observed,
}

#[derive(Clone, Debug)]
pub struct ServiceDescriptor {
    pub instance_id: String,
    pub engine_type: String,
    pub engine_version: String,
    pub protocol_min: ProtocolVersion,
    pub protocol_max: ProtocolVersion,
    pub schemas: Vec<String>,
    /// Mutable field families / operation types this service may commit.
    pub authority_scopes: Vec<String>,
    pub clock_mode: ClockMode,
    pub capabilities: BTreeSet<String>,
    pub required_capabilities: BTreeSet<String>,
}

impl ServiceDescriptor {
    pub fn new(instance_id: &str, engine_type: &str, engine_version: &str) -> Self {
        ServiceDescriptor {
            instance_id: instance_id.into(),
            engine_type: engine_type.into(),
            engine_version: engine_version.into(),
            protocol_min: PROTOCOL,
            protocol_max: PROTOCOL,
            schemas: Vec::new(),
            authority_scopes: Vec::new(),
            clock_mode: ClockMode::HostDriven,
            capabilities: BTreeSet::new(),
            required_capabilities: BTreeSet::new(),
        }
    }

    pub fn has(&self, capability: &str) -> bool {
        self.capabilities.contains(capability)
    }
}

/// Scoped read capability. Providers must filter payloads, identifiers and diagnostics
/// that would disclose information outside the observer's grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observer {
    pub id: String,
    pub unrestricted: bool,
    /// Visibility policies the observer may read.
    pub policies: BTreeSet<String>,
}

impl Observer {
    pub fn unrestricted(id: &str) -> Observer {
        Observer { id: id.into(), unrestricted: true, policies: BTreeSet::new() }
    }

    pub fn scoped(id: &str, policies: &[&str]) -> Observer {
        Observer { id: id.into(), unrestricted: false, policies: policies.iter().map(|s| s.to_string()).collect() }
    }

    pub fn may_read(&self, policy: &str) -> bool {
        self.unrestricted || policy == "public" || self.policies.contains(policy)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionPage {
    pub frontier: Frontier,
    pub items: Vec<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventPage {
    pub events: Vec<Event>,
    /// Cursor to resume from; advances past invisible events too.
    pub next_cursor: Cursor,
    pub frontier: Frontier,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationResult {
    pub ok: bool,
    pub code: Option<ErrorCode>,
    pub message: String,
}

impl ValidationResult {
    pub fn ok() -> Self {
        ValidationResult { ok: true, code: None, message: String::new() }
    }
    pub fn fail(e: &NexusError) -> Self {
        ValidationResult { ok: false, code: Some(e.code), message: e.message.clone() }
    }
}

pub trait Provider {
    fn describe(&self) -> ServiceDescriptor;
    fn get_frontier(&self, scope: &str) -> Result<Frontier>;
    fn query_at(&self, frontier: Option<&Frontier>, query: &Value, observer: &Observer) -> Result<ProjectionPage>;
    fn read_events(&self, after: Cursor, limit: usize, observer: &Observer) -> Result<EventPage>;

    fn validate(&self, _intent: &Intent) -> Result<ValidationResult> {
        Err(NexusError::new(ErrorCode::Unsupported, "validate"))
    }
    fn submit(&mut self, _intent: &Intent) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::Unsupported, "submit"))
    }
    fn status(&self, _operation_id: &str) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::Unsupported, "status"))
    }
    fn cancel(&mut self, _operation_id: &str, _reason: &str) -> Result<Receipt> {
        Err(NexusError::new(ErrorCode::Unsupported, "cancel"))
    }
}

/// A profile declares required and optional capabilities per engine type.
#[derive(Clone, Debug, Default)]
pub struct Profile {
    pub required: BTreeMap<String, BTreeSet<String>>,
}

impl Profile {
    pub fn require(mut self, engine_type: &str, caps: &[&str]) -> Self {
        self.required.entry(engine_type.into()).or_default().extend(caps.iter().map(|c| c.to_string()));
        self
    }
}

#[derive(Default)]
pub struct Registry {
    services: BTreeMap<String, ServiceDescriptor>,
    scope_owner: BTreeMap<String, String>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a service, rejecting overlapping authority and incompatible protocol ranges.
    pub fn register(&mut self, d: ServiceDescriptor) -> Result<()> {
        if self.services.contains_key(&d.instance_id) {
            return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("instance {} already registered", d.instance_id)));
        }
        crate::message::negotiate((PROTOCOL, PROTOCOL), (d.protocol_min, d.protocol_max))?;
        for s in &d.authority_scopes {
            if let Some(o) = self.scope_owner.get(s) {
                return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("scope {s} already owned by {o}")));
            }
        }
        for s in &d.authority_scopes {
            self.scope_owner.insert(s.clone(), d.instance_id.clone());
        }
        self.services.insert(d.instance_id.clone(), d);
        Ok(())
    }

    pub fn get(&self, instance_id: &str) -> Option<&ServiceDescriptor> {
        self.services.get(instance_id)
    }

    pub fn owner_of(&self, scope: &str) -> Option<&str> {
        self.scope_owner.get(scope).map(String::as_str)
    }

    pub fn find_with(&self, capability: &str) -> Vec<&ServiceDescriptor> {
        self.services.values().filter(|d| d.has(capability)).collect()
    }

    /// Rejects activation when a required capability is absent; never substitutes a local result.
    pub fn activate(&self, profile: &Profile) -> Result<()> {
        for (engine, caps) in &profile.required {
            for cap in caps {
                if !self.services.values().any(|d| &d.engine_type == engine && d.has(cap)) {
                    return Err(NexusError::new(
                        ErrorCode::PreconditionFailed,
                        format!("profile requires {engine} capability {cap}"),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// In-process composition: providers addressed by instance id.
#[derive(Default)]
pub struct LocalBus {
    pub registry: Registry,
    providers: BTreeMap<String, Box<dyn Provider>>,
}

impl LocalBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attach(&mut self, p: Box<dyn Provider>) -> Result<()> {
        let d = p.describe();
        self.registry.register(d.clone())?;
        self.providers.insert(d.instance_id, p);
        Ok(())
    }

    pub fn provider(&self, id: &str) -> Result<&dyn Provider> {
        self.providers
            .get(id)
            .map(|b| b.as_ref())
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("no provider {id}")))
    }

    pub fn provider_mut(&mut self, id: &str) -> Result<&mut (dyn Provider + 'static)> {
        self.providers
            .get_mut(id)
            .map(|b| b.as_mut())
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("no provider {id}")))
    }

    pub fn submit(&mut self, destination: &str, intent: &Intent) -> Result<Receipt> {
        if !self.registry.get(destination).map_or(false, |d| d.has(cap::ACTION_SUBMIT)) {
            return Err(NexusError::new(ErrorCode::Unsupported, format!("{destination} does not advertise action.submit")));
        }
        self.provider_mut(destination)?.submit(intent)
    }
}
