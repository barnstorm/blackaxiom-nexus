# BlackAxiom NEXUS

**What it is for.** NEXUS is the shared protocol every other package speaks. It contains no simulation logic. How the packages divide the work, and how to tell a missing capability from a missing example: [ARCHITECTURE.md](ARCHITECTURE.md).

Shared protocol, identifiers, canonical JSON/SHA-256 codec, `Provider` contract, `LocalBus`, `LeaseManager`, `ContentRegistry`, `Coordinator` (B0–B7 barriers & `CoordinatedCheckpoint`), C Session ABI (`include/nexus.h`), and cross-engine conformance checks. Depends on **no** simulation engine.

## Build & Test

```powershell
cargo test                      # 17 tests (protocol, leases, content manifests, coordinator, C ABI, I-04..I-24)
cargo build --release           # builds rlib + cdylib (include/nexus.h)
```

## Modules

- **`id` / `value` / `json` / `error`**: `QualifiedId`, `RecordRef`, `Tick`, `Frontier`, integer/fixed-point `Value` (distinct absent/`Null`/`Unknown`/`Bool(false)`), strict canonical JSON + SHA-256, and machine-readable `ErrorCode`s with `details`.
- **`message`**: `Envelope`, `Intent` (with `execution_epoch`), `Receipt` (with `external_task_id`), `Event`, and protocol version negotiation.
- **`provider`**: `Provider` trait, `ServiceDescriptor`, `Observer`, `Registry`, `Profile`/`ProfileKind` (`Observation`/`Analysis` isolation), `LeaseManager`, and in-process `LocalBus`.
- **`content`**: `ContentManifest` and `ContentRegistry` with topological dependency resolution and lockfile hashing.
- **`coordinator`**: `Coordinator` (`Barrier` B0–B7, `TxDecision`, backpressure, failure isolation) and `CoordinatedCheckpoint` manifest with content-hash locking.
- **`abi` / `include/nexus.h`**: Pure canonical helpers (`nx_*`) and versioned C Session ABI (`sim_create`, `sim_register`, `sim_start`, `sim_receive`, `sim_poll`, `sim_advance`, `sim_checkpoint`, `sim_restore`, `sim_destroy`, `sim_buffer_free`).
- **`conformance`**: Reusable `check_submission_contract`, `check_stale_cursor`, and `check_filtered_cursor` checks passed by EDICT, ORACLE, ANIMUS, and OMEN.
