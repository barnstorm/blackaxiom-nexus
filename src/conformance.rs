//! Reusable conformance checks any writable provider must pass.

use crate::error::ErrorCode;
use crate::message::{Intent, Status};
use crate::provider::{Observer, Provider};
use crate::value::Value;

/// Checks the submission contract: idempotent resubmission, payload-conflict rejection,
/// status lookup, side-effect-free reads and monotonic frontiers.
pub fn check_submission_contract(p: &mut dyn Provider, intent: &Intent) -> Result<(), String> {
    let obs = Observer::unrestricted("conformance");
    let before = p.get_frontier("world").map_err(|e| e.to_string())?;

    let r1 = p.submit(intent).map_err(|e| format!("submit: {e}"))?;
    if r1.operation_id != intent.operation_id {
        return Err("receipt operation id mismatch".into());
    }
    let r2 = p.submit(intent).map_err(|e| format!("resubmit: {e}"))?;
    if r1 != r2 {
        return Err("identical resubmission must return the original receipt".into());
    }

    let mut changed = intent.clone();
    changed.parameters = Value::List(vec![Value::Str("conformance-conflict".into())]);
    match p.submit(&changed) {
        Ok(r) if r.status == Status::Rejected && r.code == Some(ErrorCode::DuplicateConflict) => {}
        Err(e) if e.code == ErrorCode::DuplicateConflict => {}
        other => return Err(format!("same id with different payload must conflict, got {other:?}")),
    }

    let st = p.status(&intent.operation_id).map_err(|e| format!("status: {e}"))?;
    if st.operation_id != intent.operation_id {
        return Err("status operation id mismatch".into());
    }

    let f1 = p.get_frontier("world").map_err(|e| e.to_string())?;
    match p.query_at(None, &Value::map([]), &obs) {
        Ok(_) => {}
        Err(e) if e.code == crate::ErrorCode::InvalidSchema => {}
        Err(e) => return Err(format!("query: {e}")),
    }
    p.read_events(0, 1000, &obs).map_err(|e| format!("read_events: {e}"))?;
    let f2 = p.get_frontier("world").map_err(|e| e.to_string())?;
    if f1 != f2 {
        return Err("reads must not change the frontier".into());
    }
    if f1.cursor < before.cursor || f1.tick < before.tick {
        return Err("frontier moved backwards".into());
    }
    Ok(())
}
