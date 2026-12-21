# Simulation Integration SDK

## Shared protocol, native bindings, provider adapters, and coordination

Version 0.1 — Implementation specification

## 1. Purpose

Implement independently distributable integration libraries for PWSE, A-Life, CNG, and external applications. Enable any subset of the engines to operate in the same process or in separate processes. Enable an external world simulation, decision system, clock, physical executor, or presentation system to replace the corresponding reference implementation.

Use `shall` for mandatory requirements, `should` for recommended requirements, and `may` for permitted alternatives. Use stable requirement IDs. Treat examples as reference fixtures.

## 2. Architecture and deliverables

| Component | Responsibility | Required dependencies |
|---|---|---|
| `sim-protocol` | Schemas, identifiers, messages, canonical encoding, version negotiation | None of the engines |
| `sim-coordinator` | Time, phase barriers, routing, authority registration, recovery | Protocol |
| `sim-content` | Shared manifests, schema registry, capability requirements, package validation | Protocol |
| `sim-adapter-pwse` | PWSE public API translation | Protocol, PWSE public interface |
| `sim-adapter-alife` | A-Life public API translation | Protocol, A-Life public interface |
| `sim-adapter-cng` | CNG public API translation | Protocol, CNG public interface |
| `sim-host-sdk` | C ABI helpers, event pumps, bindings, transport interfaces | Protocol |
| `sim-testkit` | Reference providers, conformance tests, fault injection, replay | Protocol; optional adapters |

```mermaid
flowchart TD
 H[Host or headless application] --> S[Host SDK]
 S --> C[Optional coordinator]
 C --> P[Protocol and content contracts]
 P --> W[PWSE adapter]
 P --> A[A-Life adapter]
 P --> N[CNG adapter]
 P --> X[External provider adapter]
 W --> PW[PWSE]
 A --> AL[A-Life]
 N --> CN[CNG]
 X --> EX[External service]
```

- ARC-001: No engine shall link to another engine to implement its core functions.
- ARC-002: The coordinator shall not contain gameplay rules, agent policies, or narrative selection rules.
- ARC-003: A host shall be able to use one engine without the coordinator.
- ARC-004: Each adapter shall access its engine through a public interface only.
- ARC-005: An external provider shall implement the same protocol contracts as an internal provider.
- ARC-006: The SDK shall support multiple isolated instances of each engine.
- ARC-007: Engine-specific SDK packages shall be optional. Installation of one package shall not install the other engines.

## 3. Deployment profiles

| Profile | Required services | Time owner |
|---|---|---|
| Single library | One engine and its required providers | Host |
| In-process composition | Selected engines, coordinator, adapters | Host or designated clock |
| External world | External world provider and selected behavior/progression engines | External or host clock |
| Remote composition | Selected engines behind transport adapters | Designated clock service |
| Observation | Read-only providers and observers | Observed clock |
| Analysis | Isolated clones and simulated external services | Analysis clock |

A profile shall declare required and optional capabilities. Reject activation when a required capability is absent. Do not replace an absent authoritative capability with a speculative local result. An observation profile shall not issue world-changing requests. An analysis profile shall not route requests to live services.

## 4. Terms and common types

| Term | Definition |
|---|---|
| Authority | Service permitted to commit a defined state scope |
| Frontier | Committed revision, event cursor, and logical time of a provider |
| Projection | Immutable, observer-scoped view of state |
| Intent | Proposed operation that requires validation or execution |
| Receipt | Recorded acceptance, rejection, progress, or terminal outcome |
| Barrier | Boundary at which specified participants complete required work |
| Epoch | CNG evaluation interval against a specified frontier |
| Lease | Revocable execution right with a fencing epoch |
| Branch | Isolated state derived from a checkpoint |

Use UTF-8 qualified identifiers. Identify a record by `(instance_id, namespace, local_id)`. Preserve local IDs in adapter mappings. Use opaque revisions and stream-specific cursors. Do not compare revisions from different authorities as integers. Use signed 64-bit logical ticks and explicit units. Use integer or specified fixed-point values for deterministic domain quantities. Distinguish absent, null, unknown, and false.

## 5. Shared message envelope

```json
{
  "protocol": {"major": 1, "minor": 0},
  "schema": {"id": "sim:action.submit", "version": 1},
  "message_id": "session:message:81",
  "session_id": "session:1",
  "source": "alife:1",
  "destination": "pwse:1",
  "sequence": 81,
  "logical_tick": 25,
  "correlation_id": "operation:32",
  "causation_refs": ["pwse:world:1:event:102"],
  "payload": {}
}
```

The transport shall authenticate the source. The receiver shall validate the envelope before decoding the payload. A message sequence shall identify order within a declared stream. It shall not imply a global order. A request shall have a stable operation ID distinct from its transport message ID. Retransmission may use a new message ID but shall preserve the operation ID and semantic payload.

Canonical encoding shall use sorted object keys, UTF-8, integer decimal representation, and stable ordering for unordered collections. Preserve order for ordered collections. Reject duplicate object keys, out-of-range numbers, and invalid UTF-8. Compute a SHA-256 hash over the canonical encoding. Specify canonical escaping and provide cross-language test vectors. Use JSON as the baseline codec. Additional codecs shall produce equivalent typed values and hashes.

## 6. Negotiation and registry

A service descriptor shall declare its instance ID, engine type, engine version, supported protocol range, schemas, authority scopes, clock mode, optional capabilities, resource limits, and transport endpoints.

Required capability names include `state.query`, `history.read`, `action.submit`, `action.status`, `action.cancel`, `reservation.acquire`, `checkpoint.export`, `checkpoint.restore`, `branch.clone`, `decision.collect`, `execution.checkpoint`, `execution.fencing`, `narrative.epoch`, and `presentation.disclose`.

Negotiate the highest mutually supported minor version within a compatible major version. Reject incompatible major versions. Reject an unknown required feature. Ignore an unknown optional field only when the schema permits it. Negotiate bounds for page size, request size, outstanding work, and retention. Pin negotiated versions for a session. Renegotiate at a quiescent barrier.

## 7. Authority map

Register ownership of each mutable field family and operation type. Reject overlapping owners unless an explicit partition function produces disjoint scopes. Separate write authority, read authority, decision authority, and execution authority.

| Scope | Default integrated owner |
|---|---|
| Entity identity, inventory, institutions, world facts | PWSE or external world |
| Persistent beliefs and goals | PWSE, with authorized A-Life updates |
| Motivation, working memory, plans | A-Life |
| Narrative graph instances, bindings, assertions, obligations | CNG |
| Physical transforms | Configured physical provider |
| Presentation acknowledgment | Host |
| Logical time | Designated clock authority |
| Routing receipts and barriers | Coordinator |

This table defines the reference integration profile. Standalone engines retain their documented ownership. Configure other profiles explicitly.

AUTH-001: Only the owner shall commit a mutation. AUTH-002: A cache shall not grant authority. AUTH-003: A role binding shall not grant control of an entity. AUTH-004: A narrative obligation shall not become an agent obligation without an authorized request. AUTH-005: Decision authority shall have one active controller per agent and scope. AUTH-006: Transfer authority at a barrier, revoke the old lease, reconcile outstanding work, and grant a new epoch.

## 8. Provider interface

```text
describe() -> ServiceDescriptor
get_frontier(scope) -> Frontier
query_at(frontier, query, observer) -> ProjectionPage
read_events(scope, after_cursor, through_cursor, filter, observer, limit) -> EventPage
validate(intent, expected_revisions) -> ValidationResult
submit(intent) -> Receipt
status(operation_id) -> Receipt
cancel(operation_id, reason) -> Receipt
```

A read-only provider shall implement the first four operations or advertise a documented snapshot-polling alternative. A writable provider shall implement submit and status. Validation may occur atomically inside submit. Cancellation and reservations are optional negotiated capabilities.

A query shall not change state, consume random values, or advance time. Bind pagination to a frontier. If a provider does not retain historical revisions, establish a read barrier. Do not claim arbitrary historical queries. Return `STALE_CURSOR` when the required frontier is unavailable.

Use an observer capability token for all scoped reads. Filter payloads, identifiers, counts, diagnostic details, and references that would disclose restricted information. The coordinator shall not pass an unrestricted provider projection to a decision module.

## 9. Action and receipt contract

```yaml
operation_id: operation:32
issuer_id: alife:agent:17
actor_ref: {provider: pwse:1, id: individual:17}
action_type: example:transfer_resource
schema_version: 1
effective_tick: 25
expected_revisions: {world: r108}
execution_epoch: 4
parameters: {quantity: 5, resource: example:food}
```

Receipts shall contain operation ID, status, code, details, authority revision, committed event references, and optional external task ID. Use statuses `queued`, `accepted`, `running`, `completed`, `failed`, `rejected`, `cancelled`, `expired`, and `reconciling`. Define terminal statuses in the schema. A queued receipt shall not indicate successful execution. Store a canonical semantic payload hash for each operation ID. Return the original receipt on identical duplicate submission. Reject the same ID with a different payload.

Before retrying an operation with an unknown result, query its status. If the receiver cannot establish status or deduplicate, retain the operation in reconciliation. Do not issue another irreversible operation. Validate an execution epoch at the actual commit boundary, not only at dispatch.

## 10. Event streams and causality

Each event shall identify its source journal, sequence, event ID, effective tick, schema, visibility, correlation ID, and causal references. Assign sequences at commitment. Preserve the original event identity through translation. A translated view shall identify its source event and transformation schema.

Maintain independent world, decision, narrative, presentation, and coordinator journals. Use causal references, not a fabricated global sequence, to connect them. Reject unverified cause references and cycles. Do not rewrite prior events. Use correction events.

Read events after the saved cursor through the declared frontier. Apply each event once per consumer scope. Detect gaps using the provider cursor contract; a filtered stream shall expose a next cursor even when intervening events are not visible. Suspend dependent processing on an unresolved gap. Recover by replay or compatible snapshot and cursor.

## 11. Clock and processing barriers

The clock owner shall authorize each target logical tick. Other services shall not advance it independently. Support discrete turns, fixed steps, event time, and externally driven clocks. Use an explicit mapping if providers use different tick units. Reject lossy mappings for deadlines that require exact time.

Use the PWSE default tick phases when PWSE owns the world. Insert the A-Life decision collector at PWSE phase 6, before intent resolution. Do not expose a partially committed tick as a public frontier.

| Boundary | Operation |
|---|---|
| B0 | Authorize target tick and freeze due inputs |
| B1 | PWSE phases 1–5; construct permitted read-only decision views |
| B2 | Collect A-Life decisions for assigned agents; retain PWSE fallback only for other agents |
| B3 | PWSE phases 7–10; resolve and commit world tick |
| B4 | Deliver committed world events to A-Life and CNG |
| B5 | Process CNG epoch at the committed world frontier |
| B6 | Persist outgoing narrative requests and route them for the next permitted world boundary |
| B7 | Publish authorized host tasks and presentation projections |

The B1/B2 interface requires a PWSE decision-module hook or resumable phase API. Implement a hook that receives an immutable phase view, observer capabilities, decision budget, and deterministic input context. It shall return intents plus provisional decision-state changes. It shall not perform irreversible external operations. Commit the associated A-Life decision state only when PWSE commits the tick; otherwise discard or restore it. Use a durable transaction decision record if the engines are separate processes.

If a deployment cannot supply the phase hook, use the committed-frontier profile. A-Life reads tick N and submits intents for N+1 or a later permitted tick. Declare this timing difference in the profile. Do not approximate phase-6 behavior with an unrestricted callback inside `step`.

For an external world, negotiate equivalent barriers or use the committed-frontier profile. A narrative request shall not advance world time. Work submitted after a phase closes shall execute at the next permitted boundary. Bound immediate reaction queues; retain continuation state when the budget is exhausted.

## 12. Adapter mappings

### 12.1 PWSE

| Shared operation | PWSE operation |
|---|---|
| Read projection | `query` |
| Read events | `read_events` |
| Submit action | `submit_command` |
| Advance | `step`, `advance_to` |
| External tasks | `read_pending_tasks` |
| Resolve task | `submit_command` with `resolve_external_task` |
| Checkpoint | `export_checkpoint`, `restore_world` |
| Hash | `get_state_hash` |

Map the operation ID to `command_id`. Preserve `type`, `schema_version`, `issuer_id`, `effective_tick`, `expected_revision`, and `payload`. Maintain a durable command-to-receipt index. Resolve status from final receipts or correlated committed events. Implement cancellation only through a registered PWSE command that permits it.

### 12.2 A-Life

Map provider discovery, snapshot, query, subscription, validation, submission, status, and cancellation to the shared provider contract. Drive the native message pump through `al_receive`, `al_poll`, and `al_step` or equivalent versioned operations. Register the world provider and executor descriptors before start. Translate actual committed outcomes into A-Life outcomes. Do not apply predicted planning effects as world facts.

Expose decision collection, provisional state commit/abort, and observer-scoped phase views as additional capabilities for the same-tick profile. Expose execution checkpoint and fencing for fidelity transfer. Disable local authoritative domain modules when PWSE or an external provider owns their fields.

### 12.3 CNG

Map `process_epoch` to B5. Map `read_pending_requests` to the coordinator outbox. Map incoming receipts and task results to `submit_input`. Use `query`, `read_history`, `explain_candidate`, and `explain_selection` for read-only inspection. Preserve CNG occurrence IDs and request IDs. Map graph requests to world operations through registered action schemas. Deliver terminal outcomes only after the authoritative owner commits them.

If the world creates an external task, route that task to its executor. Do not create a second CNG host task for the same interaction. Distinguish narrative-only effects and audience disclosures from world actions.

## 13. Execution, reservations, and fidelity transfer

Reserve resources at their authoritative owner. Use stable resource order or an atomic bundle. Include reservation ID, intent, owner, quantity, expiry, and lease epoch. Revalidate at commit. For strict multi-owner atomicity, require a shared transaction authority. Otherwise use durable compensation rules and expose intermediate status. Do not report compensated partial execution as atomic success.

For fidelity transfer, request a safe point, reconcile committed effects, record a checkpoint, revoke the old lease, convert state, grant a higher epoch, and resume. Preserve entity identity, progress, resource claims, and operation ID. The destination shall reject unsupported checkpoint versions. Restore the prior executor with a new lease or suspend if conversion fails.

## 14. Narrative interventions

Register four intervention classes: observe, establish opportunity, request motivation, and direct execution. Observation shall not mutate the world. Opportunity requests shall use world action schemas. Motivation requests shall use an authorized goal or commitment interface with explicit acceptance/refusal rules. Direct execution requires assigned authority and an executor. A CNG request shall not override agent decisions implicitly.

Record originating graph, occurrence, role binding, control policy, target scope, allowed operations, expiry, result schema, and correlation ID. Apply world constraints before accepting a request. Return rejection, refusal, expiration, or completion as explicit outcomes. Keep audience disclosures separate from agent observations.

## 15. Shared content packages

A manifest shall contain pack ID, version, schema versions, pinned dependencies, definition paths, content hashes, required capabilities, extension IDs, and per-engine sections. Resolve the dependency graph before loading content. Reject conflicts and undeclared overrides. Pin a package hash for each active instance.

The registry shall expose action signatures, result schemas, predicate signatures, entity types, units, resource types, observer policies, and procedural transition schemas. Cross-reference validation shall use exported schemas, not engine-private records. Build a dependency lockfile. Load declarative content without executing untrusted code. Run executable extensions only within an approved trust boundary.

## 16. Native ABI and host bindings

Use portable compiled libraries. Use a versioned C ABI with opaque handles, fixed-width integer status types, pointer-and-length buffer views, and library-owned output buffers. Do not expose Rust or C++ layouts, exceptions, or ownership across the ABI.

```c
#include <stdint.h>
#include <stddef.h>
typedef struct sim_session sim_session;
typedef struct { const uint8_t *data; size_t len; } sim_view;
typedef struct { uint8_t *data; size_t len; } sim_buffer;
uint32_t sim_abi_version(void);
int32_t sim_create(sim_view config, sim_session **out);
int32_t sim_register(sim_session *s, sim_view descriptor);
int32_t sim_start(sim_session *s);
int32_t sim_receive(sim_session *s, sim_view message);
int32_t sim_poll(sim_session *s, sim_buffer *out);
int32_t sim_advance(sim_session *s, int64_t target, uint32_t budget);
int32_t sim_checkpoint(sim_session *s, sim_buffer *out);
int32_t sim_restore(sim_view checkpoint, sim_session **out);
void sim_destroy(sim_session *s);
void sim_buffer_free(sim_buffer buffer);
```

The host shall route polled messages to registered services and return responses via receive. Advance shall perform bounded work and shall not block on remote I/O. Serialize mutating calls per session. Permit independent sessions to run concurrently. Initialize output buffers on failure. Catch language exceptions and panics at the ABI boundary. Document null handling, ownership, calling convention, alignment, and thread rules.

Distribute static and dynamic builds for supported target triples. Generate C and C++ headers, C# bindings, and Rust bindings. Provide Godot GDExtension, Unity native plugin, Unreal module, Bevy plugin, and raylib C example packages. Keep host APIs outside the core. Perform host-specific operations on their required thread. Use bounded queues and bulk projections. Do not marshal every entity every frame.

## 17. Transport and security

Implement in-process transport first. Add reliable framed transport with authentication, authorization, message length limits, backpressure, reconnect, and heartbeat. Treat network delivery as at-least-once. Do not depend on transport exactly-once behavior. Validate scope and schema after authentication. Restrict untrusted extensions to declared capabilities. Separate privileged inspection channels from player channels.

## 18. Coordinated persistence

At a save boundary, pause new dispatch or persist all in-flight operations. Export committed component checkpoints. Record component version, content hash, state hash, frontier, cursors, outbox, receipt index, clock, lease epochs, transaction decisions, and phase continuation. A provider checkpoint shall contain the history consumed by each dependent engine. Record unread suffixes explicitly.

Write checkpoint components to temporary storage. Verify checksums. Atomically publish a manifest after all components are durable. Retain the previous complete manifest. On restore, validate the complete manifest, restore all components without executing decisions, reconcile pending operations, restore cursors and barriers, then enable dispatch. Never restore one component into a live composite session without a compatible reconciliation procedure.

## 19. Analysis and replay

Record accepted inputs, provider observations, external outcomes, content versions, random state, work budgets, and scheduling order. Use canonical per-engine hashes and a composite manifest hash. Replay with live dispatch disabled. Report the first divergent component, frontier, event, and input.

For hypothetical execution, require `branch.clone` or an equivalent immutable snapshot contract. Allocate branch-local IDs and random streams. Supply simulated or recorded host results. Do not reuse a result for a different request or binding. Discard the branch without modifying the parent. Support a lightweight evaluation provider for adversarial search; do not require durable journaling for every hypothetical move. Validate the chosen live action again against the current authority.

## 20. Operational limits and diagnostics

Configure maximum queue size, message size, in-flight operations, per-barrier work, query page size, and retained history. Apply backpressure before hard limits. Preserve mandatory receipts and committed outcomes. Suspend dependent scopes when providers fail. Continue independent scopes. Report `HISTORY_GAP`, `PROVIDER_UNAVAILABLE`, `REVISION_CONFLICT`, `DUPLICATE_CONFLICT`, `MISSING_CAPABILITY`, `WORK_LIMIT_REACHED`, and `STALE_CURSOR` with stable codes. Preserve native error details in a namespaced field.

Expose barrier status, queue depth, oldest outstanding operation, provider lag, lease owner, authority conflicts, event cursor, reconciliation status, and component hashes. Trace one correlation ID across engines. Administrative interventions shall use authorized commands and produce audit records.

## 21. Reference applications

- Shooter: change room fidelity while a persistent agent travels; resolve a world-owned host task once; recognize a progression milestone.
- RTS: delegate a formation goal; collect decisions at a PWSE phase hook; resolve shared resource contention; preserve observer-restricted information.
- Abstract card game: use a nonspatial world provider; route hidden-information decisions; execute conditional phases; branch hypothetical states without committing them.
- CNG standalone: run with a variable-based reference provider and mock host, without PWSE or A-Life.

## 22. Acceptance tests

| ID | Test | Acceptance condition |
|---|---|---|
| I-01 | Independent install | Each engine loads without the other two |
| I-02 | External world | A-Life and CNG operate with PWSE absent |
| I-03 | ABI | C, C#, Rust clients exchange messages and free buffers correctly |
| I-04 | Version mismatch | Activation rejects incompatible required schemas |
| I-05 | Authority | Overlapping ownership is rejected |
| I-06 | Observer scope | Hidden values do not reach unauthorized decision or presentation clients |
| I-07 | Phase hook | A-Life intents enter phase 6 and resolve in the same tick |
| I-08 | Rollback | Failed world tick restores provisional A-Life decision state |
| I-09 | Fallback | Committed-frontier profile submits only to permitted future boundaries |
| I-10 | Narrative timing | CNG requests do not independently advance world time |
| I-11 | Task routing | One world-owned task has one execution path |
| I-12 | Deduplication | Duplicate messages cannot duplicate effects |
| I-13 | Unknown outcome | Timeout after commit reconciles without re-execution |
| I-14 | Lease fencing | Revoked epoch cannot commit effects |
| I-15 | History gap | Consumer suspends and resynchronizes |
| I-16 | Filtered cursor | Invisible events do not cause false gaps |
| I-17 | Checkpoint | Restore preserves pending operations and unread suffixes |
| I-18 | Replay | Same inputs produce matching component hashes |
| I-19 | Branch isolation | Analysis cannot dispatch to live services |
| I-20 | Overload | Backpressure preserves mandatory outcomes |
| I-21 | Host portability | Same package runs through two independent host bindings |
| I-22 | Content lock | Mismatched content hash prevents incompatible restore |
| I-23 | Failure isolation | Unaffected scopes continue after provider failure |
| I-24 | Canonical encoding | Cross-language fixtures produce identical hashes |

## 23. Implementation sequence

1. Implement protocol schemas, encoding fixtures, capability registry, and reference transport.
2. Implement independent native bindings and adapter conformance tests.
3. Implement committed-frontier coordination and authority checks.
4. Implement PWSE phase-6 hook and provisional A-Life commit/abort.
5. Implement CNG request routing and host task reconciliation.
6. Implement coordinated persistence, replay, and branch isolation.
7. Implement host SDK packages and reference applications.
8. Profile message batching, query overhead, and scheduler latency. Optimize measured bottlenecks.

## 24. Definition of completion

All acceptance tests shall pass. Publish versioned schemas, C headers, binding packages, adapter examples, and compatibility fixtures. Demonstrate standalone, integrated, external-world, and analysis profiles. The engines shall remain independently deployable.

## 25. Optional association discovery

### 25.1 Vocabulary

An association relates a RecordRef to one existing (kind, id) symbol. A plain classification may be declared
as kind `mark` with a qualified id, owner, version and the empty object as its definition. It conveys no
action, permission, inheritance, asset resolution, world fact or relationship. Preserve the kind on the wire.
Resolve by shared label plus kind in memory. Keep label numbers and local row numbers out of persistent content.

Symbol files containing marks use `blackaxiom.symbols` format version 3. Declare all other files as version 2
using the existing encoding. A v2 document containing a mark is invalid. Readers supporting v3 must still read
v2. Reject unsupported required versions before activation. A Rust client matching SymbolKind exhaustively must
handle the added Mark variant. Existing typed symbols retain their identities and definitions.

### 25.2 Providers

Resolve each requested service at activation. Absence is allowed only for optional services. No engine is
required to provide or use association discovery. A provider advertises only supported capabilities.
`association.read` covers find and labels. Return distinct active references sorted by instance, namespace
and local id, or distinct symbols sorted by serialized kind and id. A known endpoint may have zero matches.
Return UNKNOWN_REFERENCE for both missing and invisible endpoints. Bind access before answering, including
diagnostics, pagination and change delivery. A player must only receive data permitted for that player.

The `association.query.v1` schema accepts op find with symbol {kind,id}, labels with reference
{instance_id,namespace,local_id}, or select with query, optional after, limit and budget. A select query
conjoins all, any, none, instance and namespace. Any is a union and none excludes every member. An empty
explicit union matches nothing. Exclusion alone requires an instance. Resolve all supplied terms. Return
rows, next (null at end) and inspected. A page may have no rows and still require continuation. Reject a
cursor reused across a changed query, grant or view. Poll a pinned frontier for `association.snapshot`.

`association.write` accepts a scope-bound batch of registration, retirement, reinstatement, attach or detach
edits with an operation id and expected revision. Validate against staged rows and commit atomically. A retry
with identical content retrieves the original receipt. Other reuse conflicts. The registration owner controls
lifecycle and each writer controls its own contributions. The effective pair exists while at least one visible
contribution remains on an active registration. `association.changes` reports effective changes after a
revision. HISTORY_GAP requires rebuilding from an authorized snapshot. No cross-provider transactions.
