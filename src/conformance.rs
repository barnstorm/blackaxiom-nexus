//! Reusable conformance checks any writable provider must pass.

use crate::contract::{Checkpoint, NarrativeRunner, PendingRequest};
use crate::error::ErrorCode;
use crate::id::{Frontier, Revision};
use crate::json;
use crate::message::{Intent, Status};
use crate::provider::{cap, EventFilter, Observer, Provider};
use crate::value::Value;
use std::collections::BTreeMap;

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

/// Checks observer-scoped `query_at` isolation (NEXUS §6, §8, I-06; `NX-R01.T1`):
/// - the provider advertises `state.query` ([`cap::STATE_QUERY`]);
/// - `privileged` reads `query` at the current frontier and observes `forbidden_marker` in the returned projection
///   (guaranteeing the check is non-vacuous);
/// - `restricted` (which must not be unrestricted) either fails with `NotAuthorised` or returns a projection whose
///   frontier matches, whose canonical JSON does not contain `forbidden_marker`, and whose items differ from
///   `privileged`'s view;
/// - querying at the explicit current frontier matches `None`, querying at an unavailable revision returns
///   `StaleCursor`, and no query mutates the provider's frontier.
pub fn check_observer_query(
    p: &dyn Provider,
    scope: &str,
    query: &Value,
    restricted: &Observer,
    privileged: &Observer,
    forbidden_marker: &str,
) -> Result<(), String> {
    if !p.describe().has(cap::STATE_QUERY) {
        return Err(format!("provider {} does not advertise {}", p.describe().instance_id, cap::STATE_QUERY));
    }
    if restricted.unrestricted {
        return Err("restricted observer passed to check_observer_query must not be unrestricted".into());
    }
    if forbidden_marker.is_empty() {
        return Err("forbidden_marker passed to check_observer_query must not be empty".into());
    }
    let before = p.get_frontier(scope).map_err(|e| format!("get_frontier before query: {e}"))?;

    let priv_page = p.query_at(None, query, privileged).map_err(|e| format!("privileged query_at: {e}"))?;
    if priv_page.frontier != before {
        return Err(format!("privileged query_at frontier {:?} differs from get_frontier {:?}", priv_page.frontier, before));
    }
    let priv_encoded = json::encode(&Value::List(priv_page.items.clone()));
    if !priv_encoded.contains(forbidden_marker) {
        return Err(format!("privileged observer did not see forbidden_marker {forbidden_marker:?}: check fixture is vacuous"));
    }

    match p.query_at(None, query, restricted) {
        Err(e) if e.code == ErrorCode::NotAuthorised => {}
        Err(e) => return Err(format!("restricted query_at returned unexpected error {} (expected NotAuthorised or redacted page): {}", e.code.as_str(), e.message)),
        Ok(rest_page) => {
            if rest_page.frontier != before {
                return Err(format!("restricted query_at frontier {:?} differs from get_frontier {:?}", rest_page.frontier, before));
            }
            let rest_encoded = json::encode(&Value::List(rest_page.items.clone()));
            if rest_encoded.contains(forbidden_marker) {
                return Err(format!("restricted observer {} leaked forbidden_marker {forbidden_marker:?} in query_at", restricted.id));
            }
            if rest_page.items == priv_page.items {
                return Err(format!("restricted observer {} received identical items to privileged observer {}", restricted.id, privileged.id));
            }
        }
    }

    let at_current = p.query_at(Some(&before), query, privileged).map_err(|e| format!("query_at(Some(current)): {e}"))?;
    if at_current.frontier != before || at_current.items != priv_page.items {
        return Err("query_at at explicit current frontier must match query_at(None)".into());
    }

    let stale = Frontier {
        revision: Revision("conformance:stale:revision".into()),
        cursor: before.cursor,
        tick: before.tick,
    };
    match p.query_at(Some(&stale), query, privileged) {
        Err(e) if e.code == ErrorCode::StaleCursor => {}
        other => return Err(format!("unavailable frontier revision must return STALE_CURSOR, got {other:?}")),
    }

    let after = p.get_frontier(scope).map_err(|e| format!("get_frontier after query: {e}"))?;
    if after != before {
        return Err(format!("query_at mutated frontier from {before:?} to {after:?}"));
    }
    Ok(())
}

/// Builds tampered variants of an exported checkpoint covering malformed inputs, checksum tampering, body/payload
/// tampering, and component-envelope tampering.
fn tampered_checkpoints(cp: &Value) -> Vec<(&'static str, Value)> {
    let mut cases = vec![("null checkpoint", Value::Null), ("empty object checkpoint", Value::Map(BTreeMap::new()))];
    if let Value::Map(m) = cp {
        if let Some(Value::Str(sum)) = m.get("checksum") {
            let mut bad_sum = m.clone();
            let flipped = if sum == "0000000000000000000000000000000000000000000000000000000000000000" {
                "1111111111111111111111111111111111111111111111111111111111111111"
            } else {
                "0000000000000000000000000000000000000000000000000000000000000000"
            };
            bad_sum.insert("checksum".into(), flipped.into());
            cases.push(("tampered checksum", Value::Map(bad_sum)));
            if let Some(Value::Map(body)) = m.get("body") {
                let mut bad_body = body.clone();
                bad_body.insert("__conformance_tamper__".into(), Value::Bool(true));
                let mut with_bad_body = m.clone();
                with_bad_body.insert("body".into(), Value::Map(bad_body));
                cases.push(("tampered body with original checksum", Value::Map(with_bad_body)));
            }
        } else if let Some(Value::Str(hash)) = m.get("state_hash") {
            let mut bad_hash = m.clone();
            let flipped = if hash == "0000000000000000000000000000000000000000000000000000000000000000" {
                "1111111111111111111111111111111111111111111111111111111111111111"
            } else {
                "0000000000000000000000000000000000000000000000000000000000000000"
            };
            bad_hash.insert("state_hash".into(), flipped.into());
            cases.push(("tampered state_hash", Value::Map(bad_hash)));
            if let Some(Value::Map(payload)) = m.get("payload") {
                let mut bad_payload = payload.clone();
                bad_payload.insert("__conformance_tamper__".into(), Value::Bool(true));
                let mut with_bad_payload = m.clone();
                with_bad_payload.insert("payload".into(), Value::Map(bad_payload));
                cases.push(("tampered payload with original state_hash", Value::Map(with_bad_payload)));
            }
        } else {
            let mut tampered = m.clone();
            tampered.insert("__conformance_tamper__".into(), Value::Bool(true));
            cases.push(("tampered checkpoint map", Value::Map(tampered)));
        }
    }
    cases
}

fn check_tamper_rejected<P: Provider + Checkpoint + ?Sized>(p: &mut P, scope: &str, cp: &Value) -> Result<(), String> {
    let hash_before = p.state_hash();
    let frontier_before = p.get_frontier(scope).map_err(|e| format!("get_frontier before tamper check: {e}"))?;
    for (label, tampered) in tampered_checkpoints(cp) {
        match p.restore_checkpoint(&tampered) {
            Ok(()) => return Err(format!("tampered checkpoint ({label}) was accepted instead of rejected")),
            Err(e) if matches!(e.code, ErrorCode::InvalidSchema | ErrorCode::IncompatibleVersion) => {}
            Err(e) => {
                return Err(format!(
                    "tampered checkpoint ({label}) returned {} (expected InvalidSchema or IncompatibleVersion): {}",
                    e.code.as_str(),
                    e.message
                ))
            }
        }
        let hash_after = p.state_hash();
        let frontier_after = p.get_frontier(scope).map_err(|e| format!("get_frontier after tamper ({label}): {e}"))?;
        if hash_after != hash_before || frontier_after != frontier_before {
            return Err(format!("failed restore of tampered checkpoint ({label}) mutated live provider state"));
        }
    }
    Ok(())
}

/// Checks `Checkpoint` export/restore round-trip and tamper rejection on any `Provider + Checkpoint`
/// (NEXUS §6, §18, I-17, I-22; `NX-R01.T1`):
/// - the provider advertises `checkpoint.export` and `checkpoint.restore`;
/// - `export_checkpoint` is deterministic and leaves `state_hash` and `get_frontier(scope)` unchanged;
/// - `restore_checkpoint` round-trips cleanly to the same `state_hash`, `frontier`, and re-exported checkpoint;
/// - malformed and tampered checkpoints (null, empty object, tampered checksum/state_hash, tampered body/payload) are
///   refused atomically with `InvalidSchema` or `IncompatibleVersion` and zero mutation of live state.
pub fn check_checkpoint_contract<P: Provider + Checkpoint + ?Sized>(p: &mut P, scope: &str) -> Result<(), String> {
    let desc = p.describe();
    if !desc.has(cap::CHECKPOINT_EXPORT) {
        return Err(format!("provider {} does not advertise {}", desc.instance_id, cap::CHECKPOINT_EXPORT));
    }
    if !desc.has(cap::CHECKPOINT_RESTORE) {
        return Err(format!("provider {} does not advertise {}", desc.instance_id, cap::CHECKPOINT_RESTORE));
    }
    let hash_before = p.state_hash();
    let frontier_before = p.get_frontier(scope).map_err(|e| format!("get_frontier before export: {e}"))?;

    let cp1 = p.export_checkpoint().map_err(|e| format!("export_checkpoint #1: {e}"))?;
    let cp2 = p.export_checkpoint().map_err(|e| format!("export_checkpoint #2: {e}"))?;
    if cp1 != cp2 {
        return Err("export_checkpoint must be deterministic across repeated calls".into());
    }
    if p.state_hash() != hash_before || p.get_frontier(scope).map_err(|e| format!("get_frontier after export: {e}"))? != frontier_before {
        return Err("export_checkpoint must not mutate provider state or frontier".into());
    }

    p.restore_checkpoint(&cp1).map_err(|e| format!("restore_checkpoint round-trip: {e}"))?;
    if p.state_hash() != hash_before {
        return Err(format!("restore_checkpoint changed state_hash from {hash_before} to {}", p.state_hash()));
    }
    let frontier_after = p.get_frontier(scope).map_err(|e| format!("get_frontier after restore: {e}"))?;
    if frontier_after != frontier_before {
        return Err(format!("restore_checkpoint changed frontier from {frontier_before:?} to {frontier_after:?}"));
    }
    let cp3 = p.export_checkpoint().map_err(|e| format!("export_checkpoint after restore: {e}"))?;
    if cp3 != cp1 {
        return Err("re-exported checkpoint after restore differs from the original checkpoint".into());
    }

    check_tamper_rejected(p, scope, &cp1)
}

/// Runs [`check_checkpoint_contract`], mutates the provider via `mutate`, verifies tampered checkpoints are refused
/// without altering the mutated state, and then restores the pre-mutation checkpoint verifying exact recovery of
/// `state_hash`, `frontier`, and re-exported checkpoint (NEXUS §18, I-17, I-22; `NX-R01.T1`).
pub fn check_checkpoint_restore_after<P: Provider + Checkpoint + ?Sized>(
    p: &mut P,
    scope: &str,
    mutate: impl FnOnce(&mut P) -> Result<(), String>,
) -> Result<(), String> {
    check_checkpoint_contract(p, scope)?;
    let hash_before = p.state_hash();
    let frontier_before = p.get_frontier(scope).map_err(|e| format!("get_frontier before mutate: {e}"))?;
    let cp = p.export_checkpoint().map_err(|e| format!("export_checkpoint before mutate: {e}"))?;

    mutate(p)?;
    let hash_mutated = p.state_hash();
    if hash_mutated == hash_before {
        return Err("mutate callback did not change provider state_hash: rollback check is vacuous".into());
    }

    // Tampered checkpoints must fail atomically without overwriting the mutated state.
    check_tamper_rejected(p, scope, &cp)?;

    p.restore_checkpoint(&cp).map_err(|e| format!("restore_checkpoint after mutation: {e}"))?;
    if p.state_hash() != hash_before {
        return Err(format!("restore_checkpoint did not recover state_hash {hash_before}, got {}", p.state_hash()));
    }
    let frontier_after = p.get_frontier(scope).map_err(|e| format!("get_frontier after recovery restore: {e}"))?;
    if frontier_after != frontier_before {
        return Err(format!("restore_checkpoint did not recover frontier {frontier_before:?}, got {frontier_after:?}"));
    }
    let cp_after = p.export_checkpoint().map_err(|e| format!("export_checkpoint after recovery restore: {e}"))?;
    if cp_after != cp {
        return Err("checkpoint exported after recovery restore differs from original checkpoint".into());
    }
    Ok(())
}
