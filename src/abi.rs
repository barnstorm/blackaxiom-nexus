//! Native C ABI conventions (NEXUS §16, I-03): versioned C11 functions with opaque session handles,
//! fixed-width `int32_t` status codes (`0` = `NX_OK`), pointer-and-length input views (`SimView`),
//! and library-owned output buffers (`NxBuffer` freed via `nx_buffer_free`, `SimBuffer` freed via
//! `sim_buffer_free`).
//!
//! ABI contract:
//! - Calling convention: C (`extern "C"`), standard C struct alignment (`#[repr(C)]`).
//! - Null handling: required pointer arguments return `NX_NULL_ARGUMENT` (`100`) and initialize output
//!   handles/buffers to `{NULL, 0}`; `nx_buffer_free(NULL)`, `sim_destroy(NULL)`, and freeing empty
//!   buffers are safe no-ops.
//! - Ownership: input views are borrowed for the duration of the call; output buffers are owned by the
//!   caller until released via the matching `*_free` function; session handles are owned by the caller
//!   until released via `sim_destroy`.
//! - Panics: every entry point catches Rust unwinds with `catch_unwind` and returns `NX_PANIC` (`98`).
//! - Thread safety: mutating calls on one `SimSession` must be serialized by the host; independent
//!   `SimSession` handles may run concurrently across threads.

use crate::json;
use std::panic::{catch_unwind, AssertUnwindSafe};

pub const NX_ABI_VERSION: u32 = 1;
pub const NX_OK: i32 = 0;
pub const NX_NULL_ARGUMENT: i32 = 100;
pub const NX_PANIC: i32 = 98;

#[repr(C)]
pub struct NxBuffer {
    pub ptr: *mut u8,
    pub len: usize,
    pub cap: usize,
}

impl NxBuffer {
    fn empty() -> NxBuffer {
        NxBuffer {
            ptr: std::ptr::null_mut(),
            len: 0,
            cap: 0,
        }
    }

    fn from_string(s: String) -> NxBuffer {
        let mut b = s.into_bytes().into_boxed_slice().into_vec();
        let out = NxBuffer {
            ptr: b.as_mut_ptr(),
            len: b.len(),
            cap: b.capacity(),
        };
        std::mem::forget(b);
        out
    }
}

#[no_mangle]
pub extern "C" fn nx_abi_version() -> u32 {
    NX_ABI_VERSION
}

unsafe fn run(
    input: *const u8,
    len: usize,
    out: *mut NxBuffer,
    f: fn(&[u8]) -> Result<String, i32>,
) -> i32 {
    if out.is_null() {
        return NX_NULL_ARGUMENT;
    }
    *out = NxBuffer::empty();
    if input.is_null() && len != 0 {
        return NX_NULL_ARGUMENT;
    }
    let bytes: &[u8] = if len == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(input, len)
    };
    match catch_unwind(AssertUnwindSafe(|| f(bytes))) {
        Ok(Ok(s)) => {
            *out = NxBuffer::from_string(s);
            NX_OK
        }
        Ok(Err(code)) => code,
        Err(_) => NX_PANIC,
    }
}

/// Parses strict JSON and writes its canonical encoding.
///
/// # Safety
/// `input` must be valid for `len` bytes (or null when `len == 0`); `out` must be valid for writes.
#[no_mangle]
pub unsafe extern "C" fn nx_canonicalize(input: *const u8, len: usize, out: *mut NxBuffer) -> i32 {
    run(input, len, out, |b| {
        json::parse_bytes(b)
            .map(|v| json::encode(&v))
            .map_err(|e| e.code.abi_status())
    })
}

/// Writes the lowercase hex SHA-256 of the canonical encoding.
///
/// # Safety
/// Same as [`nx_canonicalize`].
#[no_mangle]
pub unsafe extern "C" fn nx_hash(input: *const u8, len: usize, out: *mut NxBuffer) -> i32 {
    run(input, len, out, |b| {
        json::parse_bytes(b)
            .map(|v| json::hash(&v))
            .map_err(|e| e.code.abi_status())
    })
}

/// Releases a buffer produced by this library. Safe on empty buffers.
///
/// # Safety
/// `buf` must be null or a buffer previously returned by this library and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn nx_buffer_free(buf: *mut NxBuffer) {
    if buf.is_null() {
        return;
    }
    let b = &mut *buf;
    if !b.ptr.is_null() {
        drop(Vec::from_raw_parts(b.ptr, b.len, b.cap));
    }
    *b = NxBuffer::empty();
}

// ---------------------------------------------------------------- Spec 16: Session C ABI

use crate::error::ErrorCode;
use crate::message::{Envelope, PROTOCOL};
use crate::provider::{Registry, ServiceDescriptor};
use crate::value::Value;
use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;

/// C callback signature for delivering routed protocol envelopes to a registered service (NEXUS §16; tw 267).
///
/// Returning `NX_OK` (`0`) acknowledges delivery; returning any non-zero status preserves the envelope in the
/// session's pending dispatch queue so no message is silently dropped. The callback must not retain `envelope.data`
/// after returning.
pub type SimMessageHandler = unsafe extern "C" fn(user_data: *mut c_void, envelope: SimView) -> i32;

#[repr(C)]
pub struct SimView {
    pub data: *const u8,
    pub len: usize,
}

#[repr(C)]
pub struct SimBuffer {
    pub data: *mut u8,
    pub len: usize,
}

impl SimBuffer {
    fn empty() -> SimBuffer {
        SimBuffer {
            data: std::ptr::null_mut(),
            len: 0,
        }
    }

    fn from_string(s: String) -> SimBuffer {
        let mut b = s.into_bytes().into_boxed_slice();
        let len = b.len();
        let data = b.as_mut_ptr();
        std::mem::forget(b);
        SimBuffer { data, len }
    }
}

/// Opaque host session handle coordinating descriptors, message queues, service routing, logical time, and checkpoints.
pub struct SimSession {
    pub session_id: String,
    pub started: bool,
    pub tick: i64,
    pub registry: Registry,
    pub outbox: VecDeque<String>,
    pub received: Vec<Envelope>,
    /// Received envelopes awaiting dispatch to their registered destination service via [`sim_dispatch`] (tw 267).
    pub pending_dispatch: VecDeque<Envelope>,
    /// Transient host-registered service callbacks keyed by `instance_id` (re-attached by the host after restore).
    handlers: BTreeMap<String, (SimMessageHandler, *mut c_void)>,
}

impl SimSession {
    fn to_value(&self) -> Value {
        Value::map([
            ("session_id", self.session_id.as_str().into()),
            ("started", self.started.into()),
            ("tick", self.tick.into()),
            ("registry", self.registry.to_value()),
            (
                "outbox",
                Value::List(self.outbox.iter().map(|s| s.as_str().into()).collect()),
            ),
            (
                "received",
                Value::List(self.received.iter().map(Envelope::to_value).collect()),
            ),
            (
                "pending_dispatch",
                Value::List(
                    self.pending_dispatch
                        .iter()
                        .map(Envelope::to_value)
                        .collect(),
                ),
            ),
        ])
    }

    fn from_value(v: &Value) -> crate::Result<SimSession> {
        let session_id = crate::message::req_str(v, "session_id")?;
        let started = v.get("started").and_then(Value::as_bool).unwrap_or(false);
        let tick = crate::message::req_int(v, "tick")?;
        let registry = match v.get("registry") {
            None | Some(Value::Null) => Registry::new(),
            Some(r) => Registry::from_value(r)?,
        };
        let mut outbox = VecDeque::new();
        match v.get("outbox") {
            None | Some(Value::Null) => {}
            Some(Value::List(l)) => {
                for x in l {
                    let s = x.as_str().ok_or_else(|| {
                        crate::NexusError::new(
                            ErrorCode::InvalidSchema,
                            "outbox entries must be strings",
                        )
                    })?;
                    outbox.push_back(s.to_string());
                }
            }
            Some(_) => {
                return Err(crate::NexusError::new(
                    ErrorCode::InvalidSchema,
                    "outbox must be a list",
                ))
            }
        }
        let mut received = Vec::new();
        match v.get("received") {
            None | Some(Value::Null) => {}
            Some(Value::List(l)) => {
                for x in l {
                    received.push(Envelope::from_value(x)?);
                }
            }
            Some(_) => {
                return Err(crate::NexusError::new(
                    ErrorCode::InvalidSchema,
                    "received must be a list",
                ))
            }
        }
        let mut pending_dispatch = VecDeque::new();
        match v.get("pending_dispatch") {
            None | Some(Value::Null) => {}
            Some(Value::List(l)) => {
                for x in l {
                    pending_dispatch.push_back(Envelope::from_value(x)?);
                }
            }
            Some(_) => {
                return Err(crate::NexusError::new(
                    ErrorCode::InvalidSchema,
                    "pending_dispatch must be a list",
                ))
            }
        }
        Ok(SimSession {
            session_id,
            started,
            tick,
            registry,
            outbox,
            received,
            pending_dispatch,
            handlers: BTreeMap::new(),
        })
    }
}

unsafe fn view_bytes<'a>(v: SimView) -> Result<&'a [u8], i32> {
    if v.data.is_null() && v.len != 0 {
        return Err(NX_NULL_ARGUMENT);
    }
    Ok(if v.len == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(v.data, v.len)
    })
}

#[no_mangle]
pub extern "C" fn sim_abi_version() -> u32 {
    NX_ABI_VERSION
}

/// Creates a new opaque session from a JSON config object (optional `session_id`).
///
/// # Safety
/// `config` must be a valid buffer view and `out` must be a non-null pointer.
#[no_mangle]
pub unsafe extern "C" fn sim_create(config: SimView, out: *mut *mut SimSession) -> i32 {
    if out.is_null() {
        return NX_NULL_ARGUMENT;
    }
    *out = std::ptr::null_mut();
    let bytes = match view_bytes(config) {
        Ok(b) => b,
        Err(c) => return c,
    };
    match catch_unwind(AssertUnwindSafe(|| -> crate::Result<SimSession> {
        let v = if bytes.is_empty() {
            Value::map([])
        } else {
            json::parse_bytes(bytes)?
        };
        let session_id = v
            .get("session_id")
            .and_then(Value::as_str)
            .unwrap_or("session:1")
            .to_string();
        Ok(SimSession {
            session_id,
            started: false,
            tick: 0,
            registry: Registry::new(),
            outbox: VecDeque::new(),
            received: Vec::new(),
            pending_dispatch: VecDeque::new(),
            handlers: BTreeMap::new(),
        })
    })) {
        Ok(Ok(s)) => {
            *out = Box::into_raw(Box::new(s));
            NX_OK
        }
        Ok(Err(e)) => e.code.abi_status(),
        Err(_) => NX_PANIC,
    }
}

/// Registers a service descriptor JSON into the session's registry.
///
/// # Safety
/// `s` must be a valid session pointer and `descriptor` a valid buffer view.
#[no_mangle]
pub unsafe extern "C" fn sim_register(s: *mut SimSession, descriptor: SimView) -> i32 {
    if s.is_null() {
        return NX_NULL_ARGUMENT;
    }
    let bytes = match view_bytes(descriptor) {
        Ok(b) => b,
        Err(c) => return c,
    };
    match catch_unwind(AssertUnwindSafe(|| -> crate::Result<()> {
        let v = json::parse_bytes(bytes)?;
        let d = ServiceDescriptor::from_value(&v)?;
        (*s).registry.register(d)
    })) {
        Ok(Ok(())) => NX_OK,
        Ok(Err(e)) => e.code.abi_status(),
        Err(_) => NX_PANIC,
    }
}

/// Starts a session so it can process messages and advance logical time.
///
/// # Safety
/// `s` must be a valid session pointer.
#[no_mangle]
pub unsafe extern "C" fn sim_start(s: *mut SimSession) -> i32 {
    if s.is_null() {
        return NX_NULL_ARGUMENT;
    }
    match catch_unwind(AssertUnwindSafe(|| {
        (*s).started = true;
    })) {
        Ok(()) => NX_OK,
        Err(_) => NX_PANIC,
    }
}

/// Validates and queues an incoming protocol envelope.
///
/// # Safety
/// `s` must be a valid session pointer and `message` a valid buffer view.
#[no_mangle]
pub unsafe extern "C" fn sim_receive(s: *mut SimSession, message: SimView) -> i32 {
    if s.is_null() {
        return NX_NULL_ARGUMENT;
    }
    let bytes = match view_bytes(message) {
        Ok(b) => b,
        Err(c) => return c,
    };
    match catch_unwind(AssertUnwindSafe(|| -> crate::Result<()> {
        let sess = &mut *s;
        if !sess.started {
            return Err(crate::NexusError::new(
                ErrorCode::InvalidTransition,
                "session has not started",
            ));
        }
        let v = json::parse_bytes(bytes)?;
        let env = Envelope::from_value(&v)?;
        let ack = Envelope {
            protocol: PROTOCOL,
            schema_id: "sim:message.ack".into(),
            schema_version: 1,
            message_id: format!("ack:{}", env.message_id),
            session_id: sess.session_id.clone(),
            source: "nexus:session".into(),
            destination: env.source.clone(),
            sequence: (sess.received.len() + 1) as u64,
            logical_tick: sess.tick,
            correlation_id: env.correlation_id.clone(),
            causation_refs: vec![env.message_id.clone()],
            payload: Value::map([
                ("accepted", true.into()),
                ("destination", env.destination.as_str().into()),
            ]),
        };
        sess.pending_dispatch.push_back(env.clone());
        sess.received.push(env);
        sess.outbox.push_back(ack.encode());
        Ok(())
    })) {
        Ok(Ok(())) => NX_OK,
        Ok(Err(e)) => e.code.abi_status(),
        Err(_) => NX_PANIC,
    }
}

/// Attaches or detaches (`handler == NULL`) a message handler callback for the registered service `instance_id`
/// (NEXUS §16; tw 267). Refuses unregistered services with `UnknownReference`.
///
/// # Safety
/// `s` must be a valid session pointer, `instance_id` a valid buffer view, and `user_data` must remain valid
/// for as long as the handler is registered and `sim_dispatch` may invoke it.
#[no_mangle]
pub unsafe extern "C" fn sim_register_handler(
    s: *mut SimSession,
    instance_id: SimView,
    handler: Option<SimMessageHandler>,
    user_data: *mut c_void,
) -> i32 {
    if s.is_null() {
        return NX_NULL_ARGUMENT;
    }
    let bytes = match view_bytes(instance_id) {
        Ok(b) => b,
        Err(c) => return c,
    };
    match catch_unwind(AssertUnwindSafe(|| -> crate::Result<()> {
        let id = std::str::from_utf8(bytes)
            .map_err(|_| crate::NexusError::new(ErrorCode::InvalidSchema, "instance_id must be UTF-8"))?;
        if id.is_empty() {
            return Err(crate::NexusError::new(
                ErrorCode::InvalidSchema,
                "instance_id must not be empty",
            ));
        }
        let sess = &mut *s;
        if sess.registry.get(id).is_none() {
            return Err(crate::NexusError::new(
                ErrorCode::UnknownReference,
                format!("service {id} is not registered"),
            ));
        }
        match handler {
            Some(cb) => {
                sess.handlers.insert(id.to_string(), (cb, user_data));
            }
            None => {
                sess.handlers.remove(id);
            }
        }
        Ok(())
    })) {
        Ok(Ok(())) => NX_OK,
        Ok(Err(e)) => e.code.abi_status(),
        Err(_) => NX_PANIC,
    }
}

/// Routes buffered received envelopes in FIFO order to their registered destination service handlers
/// (NEXUS §16; tw 267), bounded by `max_messages` (`0` = all queued). Writes the number of envelopes
/// successfully dispatched into `out_dispatched` when non-null (initialized to `0` even on failure).
///
/// Each delivered envelope pushes a `sim:message.delivered` confirmation envelope onto `outbox` (pollable
/// via [`sim_poll`]). If a destination service is unregistered (`UnknownReference`), has no attached handler
/// (`ProviderUnavailable`), or its handler returns a non-zero status code, that envelope remains queued in
/// `pending_dispatch` without silent loss and the error status is returned.
///
/// # Safety
/// `s` must be a valid session pointer; `out_dispatched`, if non-null, must be valid for writes.
#[no_mangle]
pub unsafe extern "C" fn sim_dispatch(
    s: *mut SimSession,
    max_messages: u32,
    out_dispatched: *mut u32,
) -> i32 {
    if !out_dispatched.is_null() {
        *out_dispatched = 0;
    }
    if s.is_null() {
        return NX_NULL_ARGUMENT;
    }
    match catch_unwind(AssertUnwindSafe(|| -> Result<u32, i32> {
        let sess = &mut *s;
        if !sess.started {
            return Err(ErrorCode::InvalidTransition.abi_status());
        }
        let limit = if max_messages == 0 {
            usize::MAX
        } else {
            max_messages as usize
        };
        let mut dispatched: u32 = 0;
        while (dispatched as usize) < limit {
            let Some(env) = sess.pending_dispatch.front().cloned() else {
                break;
            };
            if sess.registry.get(&env.destination).is_none() {
                if !out_dispatched.is_null() {
                    *out_dispatched = dispatched;
                }
                return Err(ErrorCode::UnknownReference.abi_status());
            }
            let Some(&(handler, user_data)) = sess.handlers.get(&env.destination) else {
                if !out_dispatched.is_null() {
                    *out_dispatched = dispatched;
                }
                return Err(ErrorCode::ProviderUnavailable.abi_status());
            };
            let encoded = env.encode();
            let view = SimView {
                data: encoded.as_ptr(),
                len: encoded.len(),
            };
            let rc = handler(user_data, view);
            if rc != NX_OK {
                if !out_dispatched.is_null() {
                    *out_dispatched = dispatched;
                }
                return Err(rc);
            }
            sess.pending_dispatch.pop_front();
            dispatched += 1;
            let delivered = Envelope {
                protocol: PROTOCOL,
                schema_id: "sim:message.delivered".into(),
                schema_version: 1,
                message_id: format!("delivered:{}", env.message_id),
                session_id: sess.session_id.clone(),
                source: env.destination.clone(),
                destination: env.source.clone(),
                sequence: (sess.received.len() + dispatched as usize) as u64,
                logical_tick: sess.tick,
                correlation_id: env.correlation_id.clone(),
                causation_refs: vec![env.message_id.clone()],
                payload: Value::map([
                    ("delivered", true.into()),
                    ("message_id", env.message_id.as_str().into()),
                    ("service", env.destination.as_str().into()),
                ]),
            };
            sess.outbox.push_back(delivered.encode());
        }
        if !out_dispatched.is_null() {
            *out_dispatched = dispatched;
        }
        Ok(dispatched)
    })) {
        Ok(Ok(_)) => NX_OK,
        Ok(Err(code)) => code,
        Err(_) => NX_PANIC,
    }
}

/// Polls the next outbound message from the session. Writes an empty buffer when no message is pending.
///
/// # Safety
/// `s` and `out` must be valid non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn sim_poll(s: *mut SimSession, out: *mut SimBuffer) -> i32 {
    if s.is_null() || out.is_null() {
        return NX_NULL_ARGUMENT;
    }
    *out = SimBuffer::empty();
    match catch_unwind(AssertUnwindSafe(|| {
        if let Some(msg) = (*s).outbox.pop_front() {
            *out = SimBuffer::from_string(msg);
        }
    })) {
        Ok(()) => NX_OK,
        Err(_) => NX_PANIC,
    }
}

/// Advances the session logical tick toward `target`, bounded by `budget` ticks (0 = unlimited).
///
/// # Safety
/// `s` must be a valid session pointer.
#[no_mangle]
pub unsafe extern "C" fn sim_advance(s: *mut SimSession, target: i64, budget: u32) -> i32 {
    if s.is_null() {
        return NX_NULL_ARGUMENT;
    }
    match catch_unwind(AssertUnwindSafe(|| -> crate::Result<()> {
        let sess = &mut *s;
        if !sess.started {
            return Err(crate::NexusError::new(
                ErrorCode::InvalidTransition,
                "session has not started",
            ));
        }
        if target < sess.tick {
            return Err(crate::NexusError::new(
                ErrorCode::PreconditionFailed,
                "target tick is in the past",
            ));
        }
        let delta = target - sess.tick;
        let step = if budget == 0 {
            delta
        } else {
            delta.min(budget as i64)
        };
        sess.tick += step;
        Ok(())
    })) {
        Ok(Ok(())) => NX_OK,
        Ok(Err(e)) => e.code.abi_status(),
        Err(_) => NX_PANIC,
    }
}

/// Exports a canonical JSON checkpoint of the session with checksum.
///
/// # Safety
/// `s` and `out` must be valid non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn sim_checkpoint(s: *mut SimSession, out: *mut SimBuffer) -> i32 {
    if s.is_null() || out.is_null() {
        return NX_NULL_ARGUMENT;
    }
    *out = SimBuffer::empty();
    match catch_unwind(AssertUnwindSafe(|| {
        let body = (*s).to_value();
        let checksum = json::hash(&body);
        let cp = Value::map([
            ("version", 1.into()),
            ("state", body),
            ("checksum", checksum.as_str().into()),
        ]);
        *out = SimBuffer::from_string(json::encode(&cp));
    })) {
        Ok(()) => NX_OK,
        Err(_) => NX_PANIC,
    }
}

/// Restores a session from a checkpoint exported by `sim_checkpoint`.
///
/// # Safety
/// `checkpoint` must be a valid buffer view and `out` must be a non-null pointer.
#[no_mangle]
pub unsafe extern "C" fn sim_restore(checkpoint: SimView, out: *mut *mut SimSession) -> i32 {
    if out.is_null() {
        return NX_NULL_ARGUMENT;
    }
    *out = std::ptr::null_mut();
    let bytes = match view_bytes(checkpoint) {
        Ok(b) => b,
        Err(c) => return c,
    };
    match catch_unwind(AssertUnwindSafe(|| -> crate::Result<SimSession> {
        let cp = json::parse_bytes(bytes)?;
        let version = crate::message::req_int(&cp, "version")?;
        if version != 1 {
            return Err(crate::NexusError::new(
                ErrorCode::IncompatibleVersion,
                format!("unsupported session checkpoint version {version}; expected 1"),
            ));
        }
        let state = crate::message::req(&cp, "state")?;
        let checksum = crate::message::req_str(&cp, "checksum")?;
        if json::hash(state) != checksum {
            return Err(crate::NexusError::new(
                ErrorCode::InvalidSchema,
                "session checkpoint checksum mismatch",
            ));
        }
        SimSession::from_value(state)
    })) {
        Ok(Ok(sess)) => {
            *out = Box::into_raw(Box::new(sess));
            NX_OK
        }
        Ok(Err(e)) => e.code.abi_status(),
        Err(_) => NX_PANIC,
    }
}

/// Destroys a session created by `sim_create` or `sim_restore`. Safe on null.
///
/// # Safety
/// `s` must be null or a valid session pointer not yet destroyed.
#[no_mangle]
pub unsafe extern "C" fn sim_destroy(s: *mut SimSession) {
    if !s.is_null() {
        drop(Box::from_raw(s));
    }
}

/// Frees a `SimBuffer` produced by `sim_poll` or `sim_checkpoint`. Safe on empty buffers.
///
/// # Safety
/// `buffer` must have been returned by this library and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn sim_buffer_free(buffer: SimBuffer) {
    if !buffer.data.is_null() {
        let slice = std::ptr::slice_from_raw_parts_mut(buffer.data, buffer.len);
        drop(Box::from_raw(slice));
    }
}
