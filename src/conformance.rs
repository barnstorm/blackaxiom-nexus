//! Reusable conformance checks any writable provider must pass.

use crate::contract::{NarrativeRunner, PendingRequest};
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

/// Checks a narrative's open requests against the shape the contract pins (NEXUS §12.3, §14;
/// [`PendingRequest`]): every entry reads; no request id appears more than once; an entry whose parameters name an
/// `actor_id` names the same actor at the top level, where the composition reads it (one that names its actor only
/// inside its parameters would reach the world without the actor having been asked: AUTH-003, AUTH-004); and an
/// entry that names an actor names the graph that asks (`graph_id`), in whose name the actor is asked. Run it on a
/// narrative that has requests pending.
pub fn check_pending_requests(narrative: &dyn NarrativeRunner) -> Result<(), String> {
    let mut seen = std::collections::BTreeSet::new();
    for (index, entry) in narrative.pending_requests().iter().enumerate() {
        let r = PendingRequest::from_value(entry).map_err(|e| format!("pending request #{index}: {}", e.message))?;
        if !seen.insert(r.request_id.clone()) {
            return Err(format!("pending request {} is listed more than once", r.request_id));
        }
        if let Some(inner) = r.parameters.get("actor_id").and_then(Value::as_str) {
            match r.actor_id.as_deref() {
                Some(top) if top == inner => {}
                Some(top) => return Err(format!("pending request {} names actor {top} at the top level and {inner} in its parameters", r.request_id)),
                None => return Err(format!("pending request {} names actor_id {inner} only inside its parameters: actor_id belongs at the top level", r.request_id)),
            }
        }
        if r.actor_id.is_some() && r.graph_id.as_deref().map_or(true, str::is_empty) {
            return Err(format!("pending request {} names an actor and no graph_id: the actor is asked in a graph's name", r.request_id));
        }
    }
    Ok(())
}

/// Checks the withdrawal contract ([`WITHDRAW_REASON`](crate::contract::WITHDRAW_REASON); NEXUS 8, 9, 11, I-08) with
/// an intent the provider queues and has not resolved: cancelled under that reason it is answered `cancelled`; the
/// provider then keeps no record of it (`status` is `UNKNOWN_REFERENCE`); and the same intent submitted again is
/// taken as a new operation, not answered `cancelled`. A provider that completes the intent at submit has nothing to
/// withdraw, and fails the check: give it an intent it queues.
pub fn check_withdrawal(p: &mut dyn Provider, intent: &Intent) -> Result<(), String> {
    let op = intent.operation_id.as_str();
    let first = p.submit(intent).map_err(|e| format!("submit: {e}"))?;
    if first.status.is_terminal() {
        return Err(format!("{op} was resolved at submit ({}): nothing to withdraw", first.status.as_str()));
    }
    let cancelled = p.cancel(op, crate::contract::WITHDRAW_REASON).map_err(|e| format!("cancel under the withdraw reason: {e}"))?;
    if cancelled.status != Status::Cancelled || cancelled.operation_id != op {
        return Err(format!("a withdrawn operation is answered cancelled, not {} for {}", cancelled.status.as_str(), cancelled.operation_id));
    }
    match p.status(op) {
        Err(e) if e.code == ErrorCode::UnknownReference => {}
        Err(e) => return Err(format!("status of a withdrawn operation is UNKNOWN_REFERENCE, not {}", e.code.as_str())),
        Ok(r) => return Err(format!("the provider still keeps a record of a withdrawn operation: {}", r.status.as_str())),
    }
    let again = p.submit(intent).map_err(|e| format!("a withdrawn id submitted again: {e}"))?;
    if again.operation_id != op || again.status == Status::Cancelled {
        return Err(format!("a withdrawn id submitted again is a new operation, not answered {}", again.status.as_str()));
    }
    Ok(())
}
