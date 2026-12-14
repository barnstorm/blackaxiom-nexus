//! The shared account-quantity query and the shared atomic transfer (SYS-06; NEXUS 13, 15; rules 1 and 2).
//!
//! A change of representation (members' quantities moved into a collective's account and back) needs to read how much
//! of a resource an account holds and to move several quantities at once, all or nothing. Both are shared names a
//! host or coordinator sends to whatever fills the world slot: `nexus::query::BalanceQuery` and
//! `nexus::contract::Transfer` under `nexus::contract::TRANSFER_ACTION`. The world here is NOT EDICT: it answers only
//! those shared names, and the change of representation runs over it.

use nexus::contract::{Transfer, TransferLeg, TRANSFER_ACTION};
use nexus::provider::{EventPage, ProjectionPage};
use nexus::query::{Balance, BalanceQuery};
use nexus::{ErrorCode, Frontier, Intent, NexusError, Observer, Provider, Receipt, Result, Revision, ServiceDescriptor, Status, Value};
use std::collections::BTreeMap;

/// A world of accounts that knows only the shared names: the balance query and the atomic transfer.
#[derive(Default)]
struct LedgerWorld {
    held: BTreeMap<(String, String), i64>,
    reserved: BTreeMap<(String, String), i64>,
    receipts: BTreeMap<String, Receipt>,
    rev: u64,
}

impl Provider for LedgerWorld {
    fn describe(&self) -> ServiceDescriptor {
        let mut d = ServiceDescriptor::new("ledger:1", "host_ledger", "0.1.0");
        d.schemas = vec![TRANSFER_ACTION.into()];
        d
    }
    fn get_frontier(&self, _scope: &str) -> Result<Frontier> {
        Ok(Frontier { revision: Revision(format!("r{}", self.rev)), cursor: 0, tick: 0 })
    }
    fn query_at(&self, _frontier: Option<&Frontier>, query: &Value, _observer: &Observer) -> Result<ProjectionPage> {
        let q = BalanceQuery::try_from_value(query)?.ok_or_else(|| NexusError::new(ErrorCode::Unsupported, "this world answers the shared balance query only"))?;
        let key = (q.account.clone(), q.resource.clone());
        if !self.held.keys().any(|(a, _)| a == &q.account) {
            return Err(NexusError::new(ErrorCode::UnknownReference, format!("no account {}", q.account)));
        }
        let balance = self.held.get(&key).copied().unwrap_or(0);
        let available = balance - self.reserved.get(&key).copied().unwrap_or(0);
        Ok(ProjectionPage { frontier: self.get_frontier("world")?, items: vec![Balance { balance, available }.to_value()] })
    }
    fn read_events(&self, _scope: &str, after: u64, _through: Option<u64>, _filter: &nexus::EventFilter, _observer: &Observer, _limit: usize) -> Result<EventPage> {
        Ok(EventPage { events: Vec::new(), next_cursor: after, frontier: self.get_frontier("world")? })
    }
    fn submit(&mut self, intent: &Intent) -> Result<Receipt> {
        if let Some(r) = self.receipts.get(&intent.operation_id) {
            return Ok(r.clone());
        }
        if intent.action_type != TRANSFER_ACTION {
            return Err(NexusError::new(ErrorCode::UnknownReference, format!("this world takes {TRANSFER_ACTION} only")));
        }
        let transfer = Transfer::from_parameters(&intent.parameters)?;
        // All legs or none: check every leg against what is available after the legs before it, then apply.
        let mut after = self.held.clone();
        for leg in &transfer.legs {
            let from = (leg.from.clone(), leg.resource.clone());
            let available = after.get(&from).copied().unwrap_or(0) - self.reserved.get(&from).copied().unwrap_or(0);
            if available < leg.quantity {
                let mut r = Receipt::new(&intent.operation_id, Status::Rejected);
                r.code = Some(ErrorCode::PreconditionFailed);
                r.message = format!("{} holds {available} {} available, the leg moves {}", leg.from, leg.resource, leg.quantity);
                self.receipts.insert(intent.operation_id.clone(), r.clone());
                return Ok(r);
            }
            *after.entry(from).or_default() -= leg.quantity;
            *after.entry((leg.to.clone(), leg.resource.clone())).or_default() += leg.quantity;
        }
        self.held = after;
        self.rev += 1;
        let r = Receipt::new(&intent.operation_id, Status::Completed);
        self.receipts.insert(intent.operation_id.clone(), r.clone());
        Ok(r)
    }
    fn status(&self, operation_id: &str) -> Result<Receipt> {
        self.receipts.get(operation_id).cloned().ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, operation_id.to_string()))
    }
}

fn balance(world: &LedgerWorld, account: &str, resource: &str) -> i64 {
    let page = world.query_at(None, &BalanceQuery { account: account.into(), resource: resource.into() }.to_value(), &Observer::scoped("host", &[])).unwrap();
    Balance::from_value(&page.items[0]).unwrap().balance
}

#[test]
fn sys06_a_change_of_representation_runs_over_a_world_that_answers_only_the_shared_names() {
    // SYS-06: "Aggregate and individual representations conserve the required quantities and protected attributes."
    // NEXUS 15: "Cross-reference validation shall use exported schemas, not engine-private records"; NEXUS 13: "Use
    // stable resource order or an atomic bundle ... Do not report compensated partial execution as atomic success".
    let mut world = LedgerWorld::default();
    for (account, grain, coin) in [("acct:m1", 5, 2), ("acct:m2", 3, 0), ("acct:m3", 0, 7)] {
        world.held.insert((account.into(), "grain".into()), grain);
        world.held.insert((account.into(), "coin".into()), coin);
    }
    world.held.insert(("acct:cohort".into(), "grain".into()), 0);
    let members = ["acct:m1", "acct:m2", "acct:m3"];
    let total = |w: &LedgerWorld, r: &str| members.iter().chain(["acct:cohort"].iter()).map(|a| balance(w, a, r)).sum::<i64>();
    let (grain0, coin0) = (total(&world, "grain"), total(&world, "coin"));

    // Contract: what each member holds is read through the shared query, and moved into the cohort's account in one
    // atomic transfer of several legs.
    let mut legs = Vec::new();
    for m in members {
        for r in ["grain", "coin"] {
            let q = balance(&world, m, r);
            if q > 0 {
                legs.push(TransferLeg { from: m.into(), to: "acct:cohort".into(), resource: r.into(), quantity: q });
            }
        }
    }
    let contract = Transfer { legs: legs.clone() }.intent("op:contract", "host");
    assert_eq!(contract.action_type, TRANSFER_ACTION);
    let r = world.submit(&contract).unwrap();
    assert_eq!(r.status, Status::Completed);
    assert_eq!((balance(&world, "acct:cohort", "grain"), balance(&world, "acct:cohort", "coin")), (8, 9));
    assert!(members.iter().all(|m| balance(&world, m, "grain") == 0 && balance(&world, m, "coin") == 0));
    assert_eq!((total(&world, "grain"), total(&world, "coin")), (grain0, coin0), "conserved at the boundary");

    // A transfer one of whose legs cannot be met moves nothing: no partial execution reported as success.
    let before = world.held.clone();
    let expand = Transfer {
        legs: vec![
            TransferLeg { from: "acct:cohort".into(), to: "acct:m1".into(), resource: "grain".into(), quantity: 5 },
            TransferLeg { from: "acct:cohort".into(), to: "acct:m2".into(), resource: "grain".into(), quantity: 4 },
        ],
    }
    .intent("op:expand:bad", "host");
    let r = world.submit(&expand).unwrap();
    assert_eq!((r.status, r.code), (Status::Rejected, Some(ErrorCode::PreconditionFailed)));
    assert_eq!(world.held, before, "a refused transfer changes nothing");

    // Expansion: the cohort gives each member back what it held, in one transfer; the totals are what they were.
    let back = Transfer { legs: legs.iter().map(|l| TransferLeg { from: l.to.clone(), to: l.from.clone(), resource: l.resource.clone(), quantity: l.quantity }).collect() };
    assert_eq!(world.submit(&back.intent("op:expand", "host")).unwrap().status, Status::Completed);
    assert_eq!((balance(&world, "acct:m1", "grain"), balance(&world, "acct:m3", "coin")), (5, 7));
    assert_eq!((total(&world, "grain"), total(&world, "coin")), (grain0, coin0));
}

#[test]
fn the_shared_shapes_are_the_ones_the_reference_world_already_answers() {
    // Rule 2: one name for one thing. The shared query is the `balance` query the reference world (EDICT) answers
    // with `[{balance, available}]`, and the shared operation is its built-in `core:transfer` with `legs`: NEXUS names
    // them as the contract's, so a host sends them to any world and EDICT needs no second name.
    let q = BalanceQuery { account: "acct:1".into(), resource: "grain".into() };
    assert_eq!(q.to_value(), Value::map([("kind", "balance".into()), ("account", "acct:1".into()), ("resource", "grain".into())]));
    assert_eq!(BalanceQuery::try_from_value(&q.to_value()).unwrap(), Some(q));
    assert_eq!(BalanceQuery::try_from_value(&Value::map([("kind", "facts".into())])).unwrap(), None, "another kind is not this query");
    assert_eq!(BalanceQuery::try_from_value(&Value::map([("kind", "balance".into()), ("account", "acct:1".into())])).unwrap_err().code, ErrorCode::InvalidSchema);
    assert_eq!(Balance::from_value(&Value::map([("balance", 7.into()), ("available", 5.into())])).unwrap(), Balance { balance: 7, available: 5 });

    // The parameters a host sends today, as data.
    let sent = Value::map([("legs", Value::List(vec![Value::map([("from", "acct:a".into()), ("to", "acct:b".into()), ("resource", "grain".into()), ("quantity", 2.into())])]))]);
    let t = Transfer::from_parameters(&sent).unwrap();
    assert_eq!(t.legs, vec![TransferLeg { from: "acct:a".into(), to: "acct:b".into(), resource: "grain".into(), quantity: 2 }]);
    assert_eq!(t.parameters(), sent);
    // A transfer that is not one is refused before it is sent.
    for bad in [
        Value::map([("legs", Value::List(vec![]))]),
        Value::map([("legs", Value::List(vec![Value::map([("from", "a".into()), ("to", "b".into()), ("resource", "r".into()), ("quantity", 0.into())])]))]),
        Value::map([("legs", Value::List(vec![Value::map([("from", "a".into()), ("to", "a".into()), ("resource", "r".into()), ("quantity", 1.into())])]))]),
        Value::map([("from", "a".into())]),
    ] {
        assert_eq!(Transfer::from_parameters(&bad).unwrap_err().code, ErrorCode::InvalidSchema, "{bad:?}");
    }
}
