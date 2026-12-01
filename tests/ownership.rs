//! Who owns which state (specification 7, AUTH-001, AUTH-002, AUTH-005, I-05).
//!
//! A kind of state has one owner, whoever fills that slot: an engine or the host's own code. The map is
//! registered for a composition, it names kinds of state every part shares, and a part that is not the owner
//! is refused when it tries to commit.

use nexus::ownership::{family, Authority, OwnershipMap, Slots};
use nexus::{json, ErrorCode};

#[test]
fn one_kind_of_state_has_one_writer() {
    let mut map = OwnershipMap::new();
    map.register(family::BELIEFS, Authority::Write, "world:1", None).unwrap();
    // The same registration again changes nothing.
    map.register(family::BELIEFS, Authority::Write, "world:1", None).unwrap();
    // I-05: a second owner of the same kind of state is refused, whatever each part calls itself.
    let e = map.register(family::BELIEFS, Authority::Write, "agency:1", None).unwrap_err();
    assert_eq!(e.code, ErrorCode::DuplicateConflict);
    assert_eq!(map.owner(family::BELIEFS, Authority::Write, None), Some("world:1"));
    // Another kind of state is another matter.
    map.register(family::PLANS, Authority::Write, "agency:1", None).unwrap();
}

#[test]
fn a_partition_makes_two_owners_disjoint_and_nothing_else_does() {
    let mut map = OwnershipMap::new();
    map.register(family::POSITION, Authority::Write, "world:1", Some("offstage")).unwrap();
    map.register(family::POSITION, Authority::Write, "host:game", Some("onstage")).unwrap();
    assert_eq!(map.owner(family::POSITION, Authority::Write, Some("onstage")), Some("host:game"));
    assert_eq!(map.owner(family::POSITION, Authority::Write, Some("offstage")), Some("world:1"));
    // A partition nobody registered has no owner.
    assert_eq!(map.owner(family::POSITION, Authority::Write, Some("backstage")), None);
    // Asking without saying which partition does not pick one.
    assert_eq!(map.owner(family::POSITION, Authority::Write, None), None);
    // Someone claiming the whole family overlaps both partitions.
    assert_eq!(map.register(family::POSITION, Authority::Write, "agency:1", None).unwrap_err().code, ErrorCode::DuplicateConflict);
    // And a whole-family owner cannot be partitioned around.
    map.register(family::FACTS, Authority::Write, "world:1", None).unwrap();
    assert_eq!(map.register(family::FACTS, Authority::Write, "host:game", Some("weather")).unwrap_err().code, ErrorCode::DuplicateConflict);
}

#[test]
fn only_the_owner_commits_and_a_reader_gains_nothing() {
    let mut map = OwnershipMap::new();
    map.register(family::MEMBERSHIPS, Authority::Write, "world:1", None).unwrap();
    // Many parts may read. Reading is registered separately and is never authority to write (AUTH-002).
    map.register(family::MEMBERSHIPS, Authority::Read, "agency:1", None).unwrap();
    map.register(family::MEMBERSHIPS, Authority::Read, "story:1", None).unwrap();
    map.authorise(family::MEMBERSHIPS, Authority::Read, "agency:1", None).unwrap();
    map.authorise(family::MEMBERSHIPS, Authority::Write, "world:1", None).unwrap();
    let e = map.authorise(family::MEMBERSHIPS, Authority::Write, "agency:1", None).unwrap_err();
    assert_eq!(e.code, ErrorCode::NotAuthorised);
    assert!(e.message.contains("world:1"), "the refusal names the owner to ask: {}", e.message);
    // AUTH-001 with nobody registered: no owner, so nobody may commit. An absent owner is not made up.
    let e = map.authorise(family::CAPABILITIES, Authority::Write, "agency:1", None).unwrap_err();
    assert_eq!(e.code, ErrorCode::NotAuthorised);
}

#[test]
fn deciding_and_carrying_out_are_separate_from_owning_the_state() {
    let mut map = OwnershipMap::new();
    map.register(family::ENTITIES, Authority::Write, "world:1", None).unwrap();
    // AUTH-005: one controller decides for an agent and scope; another may carry the action out; neither owns
    // the world state the action changes.
    map.register(family::DECISIONS, Authority::Decision, "host:game", Some("agent:ada")).unwrap();
    map.register(family::DECISIONS, Authority::Decision, "agency:1", Some("agent:ben")).unwrap();
    map.register(family::ACTIVITIES, Authority::Execution, "host:game", Some("agent:ben")).unwrap();
    assert_eq!(map.register(family::DECISIONS, Authority::Decision, "agency:1", Some("agent:ada")).unwrap_err().code, ErrorCode::DuplicateConflict);
    map.authorise(family::DECISIONS, Authority::Decision, "host:game", Some("agent:ada")).unwrap();
    assert_eq!(map.authorise(family::ENTITIES, Authority::Write, "host:game", None).unwrap_err().code, ErrorCode::NotAuthorised);
    // Authority changes hands only by an explicit transfer, which says who had it.
    let before = map.transfer(family::DECISIONS, Authority::Decision, Some("agent:ada"), "agency:1").unwrap();
    assert_eq!(before.as_deref(), Some("host:game"));
    assert_eq!(map.owner(family::DECISIONS, Authority::Decision, Some("agent:ada")), Some("agency:1"));
    assert_eq!(map.authorise(family::DECISIONS, Authority::Decision, "host:game", Some("agent:ada")).unwrap_err().code, ErrorCode::NotAuthorised);
}

#[test]
fn the_reference_profile_follows_the_slots_that_are_filled() {
    // Every slot filled: the table of specification 7.
    let all = OwnershipMap::reference(&Slots {
        world: Some("world:1".into()),
        agency: Some("agency:1".into()),
        narrative: Some("story:1".into()),
        host: Some("host:game".into()),
        physical: None,
        clock: "host:game".into(),
        coordinator: Some("nexus:1".into()),
    })
    .unwrap();
    for f in [family::ENTITIES, family::RESOURCES, family::INSTITUTIONS, family::MEMBERSHIPS, family::OFFICES, family::FACTS, family::HISTORY, family::RELATIONSHIPS, family::CAPABILITIES] {
        assert_eq!(all.owner(f, Authority::Write, None), Some("world:1"), "{f}");
    }
    // Persistent beliefs and goals are the world's when there is a world.
    assert_eq!(all.owner(family::BELIEFS, Authority::Write, None), Some("world:1"));
    assert_eq!(all.owner(family::GOALS, Authority::Write, None), Some("world:1"));
    for f in [family::MOTIVATION, family::WORKING_MEMORY, family::PLANS, family::ACTIVITIES] {
        assert_eq!(all.owner(f, Authority::Write, None), Some("agency:1"), "{f}");
    }
    for f in [family::GRAPH_INSTANCES, family::BINDINGS, family::ASSERTIONS, family::OBLIGATIONS, family::DISCLOSURES] {
        assert_eq!(all.owner(f, Authority::Write, None), Some("story:1"), "{f}");
    }
    assert_eq!(all.owner(family::ACKNOWLEDGMENT, Authority::Write, None), Some("host:game"));
    assert_eq!(all.owner(family::TIME, Authority::Write, None), Some("host:game"));
    assert_eq!(all.owner(family::RECEIPTS, Authority::Write, None), Some("nexus:1"));
    // No physical provider was named, so position and motion are the host's.
    assert_eq!(all.owner(family::POSITION, Authority::Write, None), Some("host:game"));
    // Who decides for an actor is registered for each actor, not assumed.
    assert_eq!(all.owner(family::DECISIONS, Authority::Decision, Some("agent:ada")), None);

    // Agency alone: it owns its actors' beliefs and goals itself, and nobody owns a world.
    let alone = OwnershipMap::reference(&Slots { world: None, agency: Some("agency:1".into()), narrative: None, host: None, physical: None, clock: "agency:1".into(), coordinator: None }).unwrap();
    assert_eq!(alone.owner(family::BELIEFS, Authority::Write, None), Some("agency:1"));
    assert_eq!(alone.owner(family::GOALS, Authority::Write, None), Some("agency:1"));
    assert_eq!(alone.owner(family::ENTITIES, Authority::Write, None), None);
    assert_eq!(alone.owner(family::BINDINGS, Authority::Write, None), None);
    assert_eq!(alone.owner(family::POSITION, Authority::Write, None), None);

    // The world slot filled by the host's own code: the same map, a different name in it.
    let host_world = OwnershipMap::reference(&Slots { world: Some("host:game".into()), agency: Some("agency:1".into()), narrative: None, host: Some("host:game".into()), physical: Some("host:game".into()), clock: "host:game".into(), coordinator: None }).unwrap();
    assert_eq!(host_world.owner(family::FACTS, Authority::Write, None), Some("host:game"));
    assert_eq!(host_world.owner(family::POSITION, Authority::Write, None), Some("host:game"));
}

#[test]
fn a_map_is_plain_data_that_survives_a_save() {
    let mut map = OwnershipMap::reference(&Slots { world: Some("world:1".into()), agency: Some("agency:1".into()), narrative: None, host: Some("host:game".into()), physical: None, clock: "host:game".into(), coordinator: None }).unwrap();
    map.register(family::DECISIONS, Authority::Decision, "host:game", Some("agent:ada")).unwrap();
    let text = json::encode(&map.to_value());
    let back = OwnershipMap::from_value(&json::parse(&text).unwrap()).unwrap();
    assert_eq!(json::encode(&back.to_value()), text);
    assert_eq!(back.owner(family::DECISIONS, Authority::Decision, Some("agent:ada")), Some("host:game"));
    // What comes back is checked like any registration: a file with two owners for one family does not load.
    let two_owners = r#"{"format":"blackaxiom.ownership","format_version":1,"grants":[
        {"authority":"write","family":"world.facts","owner":"world:1"},
        {"authority":"write","family":"world.facts","owner":"agency:1"}]}"#;
    assert_eq!(OwnershipMap::from_value(&json::parse(two_owners).unwrap()).unwrap_err().code, ErrorCode::DuplicateConflict);
    // Everything the reference profile names is a family this module declares, so the shared list is complete.
    for g in map.grants() {
        assert!(family::ALL.contains(&g.family.as_str()), "{} is not a declared family", g.family);
    }
    // The families are names in the shared vocabulary like any other, so content can refer to them.
    let names = family::vocabulary();
    for f in family::ALL {
        assert!(names.contains(nexus::SymbolKind::AuthorityScope, f), "{f}");
    }
    assert_eq!(names.len(), family::ALL.len());
}
