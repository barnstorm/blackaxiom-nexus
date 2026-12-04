//! Reusable conformance checks any writable provider must pass.

use crate::error::ErrorCode;
use crate::message::{Intent, Status};
use crate::provider::{EventFilter, Observer, Provider};
use crate::value::Value;

/// Checks the submission contract on the provider's journal `scope`: idempotent resubmission, payload-conflict
/// rejection, status lookup, side-effect-free reads and monotonic frontiers.
pub fn check_submission_contract(p: &mut dyn Provider, scope: &str, intent: &Intent) -> Result<(), String> {
    let obs = Observer::unrestricted("conformance");
    let before = p.get_frontier(scope).map_err(|e| e.to_string())?;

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

    let f1 = p.get_frontier(scope).map_err(|e| e.to_string())?;
    match p.query_at(None, &Value::map([]), &obs) {
        Ok(_) => {}
        Err(e) if e.code == crate::ErrorCode::InvalidSchema => {}
        Err(e) => return Err(format!("query: {e}")),
    }
    p.read_events(scope, 0, None, &EventFilter::any(), &obs, 1000).map_err(|e| format!("read_events: {e}"))?;
    let f2 = p.get_frontier(scope).map_err(|e| e.to_string())?;
    if f1 != f2 {
        return Err("reads must not change the frontier".into());
    }
    if f1.cursor < before.cursor || f1.tick < before.tick {
        return Err("frontier moved backwards".into());
    }
    Ok(())
}

/// Checks stale-cursor detection: reading beyond the provider head must return `StaleCursor`.
pub fn check_stale_cursor(p: &dyn Provider, scope: &str) -> Result<(), String> {
    let obs = Observer::unrestricted("conformance");
    let head = p.get_frontier(scope).map_err(|e| e.to_string())?.cursor;
    match p.read_events(scope, head + 100, None, &EventFilter::any(), &obs, 10) {
        Err(e) if e.code == ErrorCode::StaleCursor => Ok(()),
        other => Err(format!("expected STALE_CURSOR beyond head {head}, got {other:?}")),
    }
}

/// Checks that an unauthorised observer cannot read restricted events and that its cursor still advances (I-06, I-16).
pub fn check_filtered_cursor(p: &dyn Provider, scope: &str, restricted_policy: &str) -> Result<(), String> {
    let head = p.get_frontier(scope).map_err(|e| e.to_string())?.cursor;
    let restricted = Observer::scoped("conformance:unauthorised", &[]);
    let page = p.read_events(scope, 0, None, &EventFilter::any(), &restricted, (head as usize).saturating_add(1)).map_err(|e| e.to_string())?;
    if page.next_cursor != head {
        return Err(format!("filtered cursor must advance to head {head}, got {}", page.next_cursor));
    }
    if page.events.iter().any(|e| e.visibility == restricted_policy) {
        return Err(format!("restricted event with policy {restricted_policy:?} leaked to unauthorised observer"));
    }
    Ok(())
}

/// Checks the `scope` and `through` of `read_events` (NEXUS §8): the journal the provider keeps is read, another is
/// `UnknownReference`, and a `through` beyond the head is `StaleCursor` while one at the head bounds the page.
pub fn check_scope_and_through(p: &dyn Provider, scope: &str) -> Result<(), String> {
    let obs = Observer::unrestricted("conformance");
    let head = p.get_frontier(scope).map_err(|e| e.to_string())?.cursor;
    match p.read_events("no:such:journal", 0, None, &EventFilter::any(), &obs, 10) {
        Err(e) if e.code == ErrorCode::UnknownReference => {}
        other => return Err(format!("an unknown journal must be UNKNOWN_REFERENCE, got {other:?}")),
    }
    match p.read_events(scope, 0, Some(head + 1), &EventFilter::any(), &obs, 10) {
        Err(e) if e.code == ErrorCode::StaleCursor => {}
        other => return Err(format!("a through-cursor beyond the head must be STALE_CURSOR, got {other:?}")),
    }
    let page = p.read_events(scope, 0, Some(head), &EventFilter::any(), &obs, usize::MAX).map_err(|e| e.to_string())?;
    if page.next_cursor != head {
        return Err(format!("a page read through the head ends at the head {head}, got {}", page.next_cursor));
    }
    Ok(())
}
