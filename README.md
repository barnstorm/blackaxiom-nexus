# BlackAxiom NEXUS

**What it is for.** NEXUS is the shared protocol every other package speaks. It contains no simulation logic. How the packages divide the work, and how to tell a missing capability from a missing example: [ARCHITECTURE.md](ARCHITECTURE.md).

Shared protocol, identifiers, canonical JSON/SHA-256 codec, the `Provider` contract and its optional traits, who owns
which state, the shared vocabulary, the composition that drives a tick over the contract (B0 to B7), recording and
replay, content manifests, the C Session ABI (`include/nexus.h`) and a conformance kit. Depends on **no** simulation
engine (`tests/alone.rs`).

## Build & Test

```powershell
cargo test                      # 107 tests: alone 1, bundle 2, clock 11, composition 41, conformance 7, manifest 2,
                                # ownership 6, protocol 20, quantity 2, record 5, vocabulary 10
cargo build --release           # builds rlib + cdylib (include/nexus.h)
```

## Modules

- **`id` / `value` / `json` / `error`**: `QualifiedId`, `RecordRef`, `Tick`, `Cursor`, `Frontier`, integer/fixed-point `Value` (distinct absent/`Null`/`Unknown`/`Bool(false)`), strict canonical JSON + SHA-256, and machine-readable `ErrorCode`s with `details`.
- **`message`**: `Envelope`, `Intent` (with `execution_epoch` and `expected_revisions`), `Receipt` (with `external_task_id`), `Event`, and protocol version negotiation.
- **`provider`**: `Provider` trait (`describe`, `get_frontier`, `query_at`, `read_events` over a named journal with `EventFilter`, `validate`, `submit`, `status`, `cancel`), `ServiceDescriptor` (clock mode, schemas, tick unit), `Observer`, `Journal`, `Registry`, `Profile`/`ProfileKind` (`Observation`/`Analysis` isolation), `LeaseManager`, and in-process `LocalBus`.
- **`contract`**: the optional traits, one per capability (`Advance`, `Checkpoint`, `DecisionCollector`, `NarrativeRunner`, `ReservationProvider`, `ActivityHandoff`), the pinned `PendingRequest` shape, `TRANSFER_ACTION` with its `Transfer` parameters (the atomic multi-leg transfer between accounts, every leg or none), `WITHDRAW_REASON` (an operation of a tick that did not commit is withdrawn: the provider answers its cancel `cancelled` and forgets it, its id free), and the messages of NEXUS 13 and 14 (`HandoffRequest`, `NarrativeRequest`, `InterventionDecision`).
- **`query`**: the shared `Fact` and `SharedQuery` shapes a world answers, and `BalanceQuery` (`{kind: "balance", account, resource}`, answered `Balance {balance, available}`), the account-quantity query a world that keeps accounts answers.
- **`ownership`**: `OwnershipMap` and `Slots`: one owner for each family of state, write, read, decision and execution authority kept apart (NEXUS 7).
- **`vocabulary`**: `Vocabulary`, `Symbol`, `SymbolKind`, `FieldType` and `builtin_vocabulary()`: one name, one definition, imports pinned (NEXUS 15).
- **`content`**: `ContentManifest` (definition paths with their hashes, engine sections) and `ContentRegistry` with topological dependency resolution, definition validation and lockfile hashing; `BUNDLE_FORMAT` and `bundle_hash`.
- **`coordinator`**: `Coordinator` (`Barrier` B0–B7, a registered clock owner, `TxDecision`, the in-flight limit, suspended scopes) and `CoordinatedCheckpoint` with content-hash locking.
- **`compose`**: `Composition`, which drives B0 to B7 over the contract traits only: decisions collected at B2, through the agency's own scoped observer (the one the host registers with `set_decision_observer`, else the one the agency declares with `DecisionCollector::observer`, else its own id with no policy; never an unrestricted one, NEXUS 8, I-06), fenced at B3 by authority (an intent for an actor another part decides for is refused, and so is an action, whatever epoch it carries, for an actor whose execution was handed to an executor not the agency's; a write of an actor's beliefs or goals, as the shared vocabulary's action signatures declare with `declare_operations`, needs decision authority only; an actor is the same by its agent id or by its world entity, `register_identity`), and committed or aborted with the world's tick (a commit the agency fails after the world committed is owed and retried first at the next step, its receipts applied once after it, the composition's own refusals among them), events and final receipts at B4 with gap detection and resynchronization, the narrative epoch at B5 and its requests routed at B6; `PartSchedule` intervals, host wakes (spent by the first committed tick the woken part takes part in, owed until then) and `advance_to`, which steps one world tick at a time (NX-02); the coordinator's and the presentation journals; the coordinator's checkpoint.
- **`record`**: `RunRecord`, `ReplayCollector`, `ReplayNarrative`, `ExternalAnswers`, `ReplayParts` and `Divergence`: a run recorded as data and replayed on a branch with no live dispatch, the first divergence reported (NEXUS 19, I-18); `Composition::replay_with` runs the real agency again from a record begun at a coordinated checkpoint, with only the host's inputs and the decision providers' answers taken from the record.
- **`abi` / `include/nexus.h`**: Pure canonical helpers (`nx_*`) and versioned C Session ABI (`sim_create`, `sim_register`, `sim_start`, `sim_receive`, `sim_poll`, `sim_advance`, `sim_checkpoint`, `sim_restore`, `sim_destroy`, `sim_buffer_free`).
- **`conformance`**: reusable `check_submission_contract`, `check_stale_cursor`, `check_filtered_cursor`, `check_scope_and_through`, `check_withdrawal` and `check_pending_requests`, the four journal checks run by EDICT and ANIMUS in their own tests and, for OMEN's narrative journal and ORACLE's decision journal, by `blackaxiom-settlement/tests/cross_engine.rs`; `check_pending_requests` holds a narrative to the pinned request shape.
