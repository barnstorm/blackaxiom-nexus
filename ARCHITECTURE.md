# BlackAxiom architecture: what the suite is, and who is responsible for what

This page is a summary. The specifications are the authority, and the summary has been wrong before: an agent that
followed an earlier version of this page, and the code, built against the intent of the specifications for a day.
So:

- Read this page first.
- Then read, start to finish, the specification and addendum of every package you will change or pass judgement
  on ([the list is below](#the-documents)). A README, an example, the existing code and another agent's summary do
  not tell you what a package is for.
- Where this page and a specification disagree, the specification governs. Say so, and correct this page.

This page lives in NEXUS because NEXUS is the glue between the other packages.

## What the suite is

BlackAxiom is three simulation engines, the glue between them, and one authoring tool.

| Part | What it is |
|---|---|
| **EDICT** | Engine. Authoritative state and the changes permitted to it: the world, its facts and its structures. |
| **ANIMUS** | Engine. Persistent agency: what an actor believes, needs, wants, plans and is doing. |
| **OMEN** | Engine. Conditional developments: the narrative scaffolding laid over the other two. |
| **NEXUS** | The glue. Shared symbols and identifiers, messages, the provider contract, who owns which state, tick coordination, checkpoints. No simulation logic. |
| **SCRIBE** | The tool people use. One application with a view per engine over one project, in which the shared vocabulary is written down. |
| **ORACLE** | Optional. A contract for decision code and a library of decision algorithms. A host with a game engine can decide in its own code and use none of it. |

These folders are **not** the architecture. Do not copy their shape, and do not put new cross-engine design in them:

| Folder | What it is |
|---|---|
| `blackaxiom-link` | Was a stopgap written in one agent session on 2026-12-01: it joined the engines by calling each one's Rust API directly and linked all four engine crates — the work the NEXUS specification gives to NEXUS adapters (§12, §13), done in a way that only worked when every engine was present. Deleted from the vision worktrees on 2026-12-05; the main tree still carries it until Bill lands. |
| `blackaxiom-godot`, `blackaxiom-game` | Scratch hosts. They show one way a host can use the suite. |
| `blackaxiom-settlement` | A test composition of all the packages. |

## Three rules that settle most questions

### 1. Every part is optional and replaceable

A project uses the parts it needs. Any slot can be filled by a BlackAxiom part or by the host's own code, and the
rest must not be able to tell the difference.

| Slot | BlackAxiom part | Or |
|---|---|---|
| World state and its rules | EDICT | The game's own world code, or an external service |
| Agency | ANIMUS | The game's own AI |
| Choosing | ANIMUS's reference utility and planning stages, or an ORACLE algorithm | The game's own decision code |
| Narrative structure | OMEN | The game's own code reading the same authored content |
| The clock | The host, or a designated clock | |
| Carrying out an action | An abstract executor | The host |
| Showing it, taking input | | The host |

This is what the specifications require, with tests:

- NEXUS §1: "Enable any subset of the engines to operate in the same process or in separate processes. Enable an
  external world simulation, decision system, clock, physical executor, or presentation system to replace the
  corresponding reference implementation."
- NEXUS ARC-001: "No engine shall link to another engine to implement its core functions." ARC-005: an external
  provider implements the same contracts as an internal one. Tests I-01 and I-02.
- EDICT ED-A001, ANIMUS AN-A001 and ARC-002, OMEN §3 and AT-44: each engine runs with the others absent.
- ORACLE DEC-002: "A host shall be able to use its own decision code without linking to an algorithm library."
  ORACLE §24 gives the procedure.
- Authoring guidance AA-008 and test AA-T13: exported content is usable by "host-defined integrations", and a model
  can be bound to "a compatible host-defined provider instead of a BlackAxiom world or decision engine".

Consequences:

- Nothing may hard-require another part. One engine does not call another's Rust API, read its state or link its
  crate. Engines use NEXUS's shared types and need not run its coordinator (ARC-003).
- What SCRIBE exports for a part must be data that the game's own code could read in that part's place. Test a
  design with this question: **could a GDScript function read this file, do this part's job, and still use the same
  symbols and messages as everything else?** A list of instructions for one engine fails the test. So does a file
  that only one engine can decode.

### 2. One shared vocabulary

The host and every BlackAxiom part must be able to talk about the same things. That is what makes rule 1 possible.

- A noun, fact, relationship, action or event has one name and one definition, used by the world, the actors, the
  narrative and the game. A second name or a second copy is a defect.
- The vocabulary is a NEXUS concern and is written in SCRIBE. NEXUS §15: "The registry shall expose action
  signatures, result schemas, predicate signatures, entity types, units, resource types, observer policies, and
  procedural transition schemas. Cross-reference validation shall use exported schemas, not engine-private
  records."
- The authoring guidance (§6) lists the kinds of shared symbol: entity types, attributes, resources, units,
  relationships, predicates, action signatures, result types, event schemas, capabilities, authority scopes and
  logical time types. Its rules AA-020 to AA-028 say how a symbol keeps its identity and owner.

### 3. No competing machinery, and content is not code

The owner's words (2026-12-01), which stand: "we dont want to get into the business of building competing machinery
in effing json and specialized machinery in rust to boot." The machinery it must not compete with is the game
engine's: scripting, behaviour trees, pathfinding, animation, moment-to-moment behaviour.

Narrowed by decision D11 (2026-12-17). Until then this page read the rule more widely: as stricter than the
specifications, governing where they differ, and as a reason to freeze condition operators, selection predicates,
weights and other parts the specifications ask for. That reading was written before anything had been measured, and
it is withdrawn.

What the systems are for, in their own words:

- EDICT §2: "Resolve actions from goals, conditions, capabilities, and available resources." §3: it "shall not
  require a particular game framework".
- ANIMUS §1: it "must operate independently of a game engine". §2.1: the kernel is to "Select goals, plan actions,
  schedule work". ARC-009: "A host adapter must not contain the only implementation of an agent decision rule."
- OMEN §1: "Select eligible developments." OBJ-04: "Permit fixed and dynamic participant assignments." OBJ-12:
  "Permit replacement of predicates, selection policies, and presentation adapters through defined interfaces."
- SCRIBE AUT-003: "Authors shall be able to edit every supported declarative definition without writing executable
  code."

So each engine does its whole job alone, with no game engine present, and every part that chooses can be replaced.
The wide reading took "a host could do it" to mean "do not build it". The specifications say: build it, and let the
host replace it.

The rule as narrowed:

- Content says what exists, what is true and what may change, in the typed forms the specifications define:
  conditions, comparisons, variables over declared types, derived values, weights. One declaration that serves
  every entity it fits is declaring, not programming.
- Content is never arbitrary code. EDICT §16.1: "Do not evaluate arbitrary content strings as executable source
  code." OMEN §28: "Declarative content shall not execute arbitrary code."
- What a specification asks for is to be built, and built to be fast. The reference machinery is part of its
  specification: EDICT's decision procedure (§14); ANIMUS's utility scoring and planner (§9.2, §10.2); OMEN's role
  selection and ranking (§11) and its scheduler score (§15.1); ORACLE's algorithm libraries (§16); SCRIBE's binary
  package (§17). It may be completed to its specification and rewritten for speed.
- One specified part comes close to a scripting language: EDICT's effect programs, with branches, bounded loops and
  local variables (addendum E5.1). There the owner's words bite. Build the least that a game or a measurement needs,
  and say which.
- Each piece of reference machinery sits behind an interface that a host can answer in its place. No part may require another part's
  reference machinery (rule 1).
- Do not add an operator, a rule form, a formula or a format that no specification asks for, unless a game or a
  measurement shows the need. Say which.

## Who owns which state

One owner for each kind of state; everyone else holds a projection and asks the owner to change it (NEXUS §7,
AUTH-001 and AUTH-002). "The world" below means whoever fills the world slot: EDICT when it is used.

| State | Owner |
|---|---|
| Entities, places, institutions, memberships, offices, resources, world facts, the event history | The world |
| Relationships between entities | The world (ANIMUS addendum A8: "If the world owns a relationship, submit a permitted relationship update instead of mutating a local copy") |
| Capabilities that decide whether an action is allowed | The world (A8) |
| Persistent beliefs and goals | The world, with authorised updates from ANIMUS, in the integrated profile (NEXUS §7); ANIMUS when it runs alone (addendum A3) |
| Motivation, working memory, plans, the activity in progress | ANIMUS |
| Graph instances, role bindings, assertions, obligations, what the audience has been shown | OMEN |
| Physical position and motion | The host, or whichever provider is configured |
| Logical time | One designated clock |

This is the reference profile. A project that fills a slot differently registers its own map, still with one owner
for each kind of state.

Facts and structures therefore live in the world, not in the actors. ANIMUS addendum AN-A005: "Domain rules must
remain under the configured world authority. The kernel must not duplicate those rules as authoritative effects."

## What it adds up to

The suite is a set of libraries a game links to get simulation, game AI and conditional narrative, all speaking one
set of symbols, so that a game builder can declare content and get mechanics that are large, dynamic and fast
(project owner, 2026-12-17). Speed and size are part of the product.

The table below is one use of the parts together. It is an example, not the definition of the suite. Used together
in that way, the parts are three things at once:

| | What it means | Where it comes from |
|---|---|---|
| **A nemesis-like system** | Actors and their standing persist and are changed by what actually happened: who did what to whom is recorded, remembered and acted on later. | The world's event history and directional relationships; the actors' beliefs and memory |
| **Artificial life** | Actors keep living whether or not anyone is watching: needs build, goals are chosen, plans are made and carried out, at whatever level of detail is affordable. | Agency, acting on world state |
| **Narrative scaffolding** | Structure laid over that activity: what must eventually happen, what may not, and what has to be closed once opened. | OMEN |

The point of the third is to constrain the first two. Emergent behaviour is free to vary, and the scaffolding
keeps it within what the larger system needs to achieve. Dynamism without the scaffolding drifts; scaffolding
without the dynamism is a script.

"Nemesis-like" means inspired by that idea. It does not mean a reproduction of another game's system, features or
names.

In a game this reads as rivals who remember, a world that carries on, and a story that still lands. The same
arrangement fits any system where independent actors must be left to act but the whole has goals to meet. A
project may get any of the three from a BlackAxiom engine or from its own code (rule 1).

## How a project is authored

Authoring is iterative, and the vocabulary grows as it goes. A typical path:

1. A story is conceived and outlined.
2. The setting, the places and the people are identified. The first rules and facts of the world are pinned down.
3. The game loops are identified. More rules and facts are added.
4. The story is fleshed out. Facts about the nouns and how they interact emerge.
5. Narrative scaffolding is added. Characters and archetypes are fleshed out.

At every step the shared vocabulary gains names. The game and the engines then pass that information around, read
it, change it and react to it.

- No order is required: a project can start in any view (AA-016).
- A half-finished project is a normal state: a noun that is named with nothing behind it yet is kept, and is
  reported where it is used (AA-026).
- Judge a feature, or a gap, by whether it serves this loop.

## Responsibilities

| Package | Responsible for | Not responsible for |
|---|---|---|
| **EDICT** | Authoritative state, and which changes to it are permitted. The domain can be physical, social, economic, procedural or abstract. | Deciding what an actor wants. Judging what a development means. Drawing, animating or moving anything. |
| **ANIMUS** | Persistent agency: what an actor believes, needs, wants, plans and is doing, whatever the environment looks like and however its actions are carried out. | Owning the truth about the world (it holds beliefs, and asks a provider for facts). Carrying out an action (an executor does that and reports the result). Being the only way to decide: a game-native or external decider can take any stage (addendum AN-A002). |
| **OMEN** | Conditional developments: what may happen, when it becomes eligible, what it obliges, and how it resolves, evaluated against a changing state. | Changing world state itself (it asks for actions and disclosures through its outbox). Choosing for actors. |
| **NEXUS** | The glue: identifiers and shared symbols, values, messages, the provider contract, the map of who owns what, adapters for each engine, tick coordination and checkpoints. | Any simulation logic, and the meaning of another engine's content. |
| **ORACLE** | Optional decision algorithms and the contract for decision providers (utility, planning, search and others). | Any state. Being required: nothing may depend on it to run. |
| **SCRIBE** | Authoring, validating and analysing the content, and writing down the shared vocabulary. | Run-time behaviour. What it exports is used without it. |
| **Host** (a game, a tool, a service) | Representation, input and the physical carrying-out of actions. Also any slot it chooses to fill itself: the world, the deciding, the narrative, the clock. | Deciding an outcome that another part owns in that project. |

## Names in the specifications

The specifications were written before the packages were named.

| Specification title | Name in its text | Package |
|---|---|---|
| Persistent World Simulation Engine | PWSE | EDICT |
| A-Life Middleware Engine | A-Life | ANIMUS |
| Conditional Narrative Graph Engine | CNG | OMEN |
| Simulation Integration SDK | the SDK, the coordinator | NEXUS |
| Decision Provider SDK | the Decision SDK | ORACLE |
| Conditional Narrative Graph Authoring Studio | the studio, `cng` | SCRIBE (it describes the narrative view only; the other views are in the authoring guidance) |

### The documents

| Package | Read |
|---|---|
| NEXUS | `blackaxiom-nexus/SPECIFICATION.md` |
| EDICT | `blackaxiom-edict/SPECIFICATION.md`, `blackaxiom-edict/edict_addendum_01.md` |
| ANIMUS | `blackaxiom-animus/SPECIFICATION.md`, `blackaxiom-animus/animus_addendum_01.md` |
| OMEN | `blackaxiom-omen/SPECIFICATION.md` |
| ORACLE | `blackaxiom-oracle/SPECIFICATION.md` |
| SCRIBE | `blackaxiom-scribe/SPECIFICATION.md`, `blackaxiom-scribe/AUTHORING_GUIDANCE.md` |

About 5,300 lines in all. Sections 1 to 3 of each say what the package is for and what it must not require.

## Do not read an engine by its examples

The examples in these repositories are mostly about stock, trade, settlements and inquiries. That is what was
convenient to test, not the limit of the machinery.

| Easy misreading | What it is |
|---|---|
| EDICT is a society simulator | EDICT is authoritative state and its permitted transformations. A door, a parliament, a tannery and a deck of cards differ in their definitions, relationships, operations and rules, not in the engine they need. |
| ANIMUS is NPC AI | ANIMUS is persistent agency inside whatever environment a provider describes: a graph, a grid, continuous space, or no space at all. |
| OMEN is a quest engine | OMEN evaluates and resolves conditional developments. A quest is one use. |
| There is no environment engine | The environment is state (the world), seen through a provider (agency) and represented by the host. |
| The code shows the design | The code is behind the specifications and departs from them in places (see below). Read the specification. |

## The same machinery, two readings

| Abstract capability | Spatial gameplay reading |
|---|---|
| Resource account | Warehouse inventory |
| Resource reservation | A workstation someone is using |
| Conditional operation | Opening a locked door |
| Scheduled work | Repairing a damaged building |
| Information transmission | Overhearing a conversation |
| Authority restriction | Entering a guarded room |
| Persistent activity | Manufacturing an item |
| Executor transition | An actor switching from abstract to embodied activity |
| Conditional development | Discovering concealed evidence |

Nothing in the right-hand column needs a new engine.

## Decompose a requirement before looking for it by name

Do not search for a feature called "warehouse" or "door". Split the requirement into what must be true and ask
who is responsible for each part.

| Part of the requirement | Responsible |
|---|---|
| Name the thing, so that every part can refer to it | The shared vocabulary (NEXUS, written in SCRIBE) |
| Represent the thing | The world (EDICT) |
| Define its condition | The world |
| Govern how it may change | The world |
| Notice an opportunity to act | Agency (ANIMUS) |
| Choose an action | Agency, by its reference stages, an ORACLE algorithm or the host's own decision code |
| Carry out the action and confirm the result | An executor (the host, or an abstract one), reported to agency and committed by the world |
| Recognise that something significant has happened | OMEN |
| Show it, and take input | The host |

Example, a working warehouse: goods are a resource held in an account (world); a full shelf is a capacity rule
(world); a worker believes the shelf is low and wants it stocked (agency); the worker carries a crate, which the
host animates and then reports as done (executor); the transfer is committed (world); a shortage that lasts too
long opens an obligation (OMEN).

## Is it missing? Four different questions

"Is it supported?" is four questions. A "no" to one says nothing about the others.

| Question | Where the answer is |
|---|---|
| Is it specified? | Each engine's `SPECIFICATION.md` and addendum |
| Does the run-time do it? | The engine's source and tests; the "Implemented" section of its README |
| Can SCRIBE author it? | `blackaxiom-scribe/README.md`, "Not covered yet" |
| Does a host show it? | For the scratch Godot host, `blackaxiom-godot/README.md` |

Ask them in that order. **Before calling something missing, look for it in the specification.** Most of what looks
missing is specified and not built, and then the work is to build what the specification says, not to design
something new. If it is in no specification, apply rule 3 before proposing it.

## Where the code stands, as of 2026-12-13

Checked against the source on the `vision` branches on 2026-12-01 (NEXUS 64d6642, EDICT 973dded, ANIMUS a9d91ec,
OMEN 1f496af, ORACLE 2159ac1, SCRIBE 91c34ca, link f6c60f6). Each line was read in the source; none was run
unless it says so. Check the source before relying on any line here. The full list, one task for each gap with
its evidence, is in the task list: `tw project:blackaxiom +vision`.
Re-checked on 2026-12-04 (evening) at NEXUS a012fa2, EDICT 8359044, ANIMUS 7b8de79, OMEN 3acff46, ORACLE 807b90f,
SCRIBE 226f206, link 56de48c, godot 96da692, game 638be85, settlement df91bed and the new host library
`blackaxiom-host` 2dc2b4c; a row or bullet that names a commit is that commit's. Re-checked on 2026-12-05 at
  nexus e14fcbf, edict cfbaac6, animus 110220b, omen 3acff46, oracle 807b90f, scribe 1d14eb7, godot b7914a1,
  game 638be85, settlement df91bed, host 2dc2b4c: `blackaxiom-link` is deleted from the vision worktrees, and the
  live Corvasse game runs on `BlackAxiomSession` (branch `blackaxiom-session`, commits `71f7edc`, `50f5e93`,
  `ef6a83b` — the seven tests, save and load, parity session vs living 45 = 45 over 20 seeds).

Corrected on 2026-12-06 from BA-CAR-001, the gap-correction document (its records are in `audit/ba-car-001/` of the vision working
area; every change is test-first, on `vision`, not pushed). ANIMUS resynchronizes on a detected event gap and on a `HISTORY_GAP`
from the world, carries a refused observation instead of dropping it, follows a page's own cursor, keeps the decision journal's
cursor monotone, and saves every persistent field in a schema-2 snapshot with an all-or-nothing restore (animus `a165ead` to
`6327e44`); a grounding cut, an exhausted planning budget and a refusal at admission are recorded events, and an abort restores
the whole decision cycle. NEXUS records an aborted transaction and aborts the agency on a failure before the world commits, asks
the world to cancel the intents it accepted, refuses an advance stopped short of the target and a coordinator checkpoint of another
engine version, and tells the narrative at once when its request's submit fails (nexus `b045a94` to `b8a0258`). The host session
validates a whole save before it restores any of it, refuses a component of another engine version, and proves save and load and the
reference session through its public surface (host `a4242e8` to `18cfbb5`). OMEN reads a filtered stream without false gaps, names
`HISTORY_GAP`, and puts `actor_id` and `graph_id` at the top level of a pending request, so the composition asks the actor's decision
authority (omen `29a610d` to `abc2678`); settlement holds the cross-engine tests of both (settlement `accc347` to `8bf24d0`). SCRIBE
refuses an action name used by two action sections instead of dropping one (scribe `91b8b66`). The reference planner's heuristic was not minimum-cost: ANIMUS's copy now uses the zero heuristic its specification names (ANIMUS 10.2, V-006; animus `b8b5f74`, no expectation moved) and ORACLE's copy is left to the owner under D4 (a) (ORACLE `f430909`, an ignored test). Also on 2026-12-06: the cohort expansion conserves a signed total (animus `b051378`); a threshold as derived facts, a relation by the CSP and an expired proposal by the arbiter are demonstrated with the ORACLE library as it stands (oracle `ccecf79`); a failed expectation of a living run names its evidence (scribe `0075398`).

**BA-CAR-002, NEXUS fix round 1 (2026-12-13, nexus `aa71d0f` to `2ad57d9`).** `nexus::Intent` carries a correlation id and causal
references (under the reserved `parameters` keys `correlation_id` and `causation_refs`, the envelope's names, so the
struct's shape and every consumer's literals are unchanged: `Intent::correlation_id`, `causation_refs`,
`with_correlation`, `with_causation`, `domain_parameters`; left out of `payload_hash`). The composition keeps the trace
and never sends it to the world inside the intent's parameters (a world commits a content action's parameters into its
events): it records it with the operation at B3 and on the outstanding request at B6, cites it in the coordinator
journal's records, passes it in the `NarrativeRequest` it asks the agency with, returns it on each task result to the
narrative (`correlation_id`, `cause_event_ids`: the committed world events alone), and checkpoints it with a legacy
migration; the world correlates each operation by its operation id (NX-R01.T3). A B6 submit whose outcome is unknown is reconciled through `world.status` before it fails
or is sent again, and at B4 a status the world cannot answer for one operation leaves it owed while the others are
delivered (INT-03.T3). `CoordinatorLimits::max_queue_depth` bounds the owed work with backpressure: a B3 intent beyond it
is held in `Composition::deferred_intents`, in order, and submitted when room is made; the queue and the limits are
checkpointed (INT-03.T5). `Composition::with_profile` activates and enforces a deployment profile (Observation and
Analysis issue no world-changing request; the profile is in the content hash and the step scheduling), and
`ProfileKind::Remote` is refused `Unsupported` everywhere, the README listing the supported and unsupported modes
(NX-R01.T2, NX-R01.T5). `nexus::conformance` gained `check_observer_query` and `check_checkpoint_contract` /
`check_checkpoint_restore_after`, for the animus and oracle lanes (NX-R01.T1).

**BA-CAR-001 closed its rounds on 2026-12-12** (`audit/ba-car-001/BA-CAR-001-close.md`): ANIMUS, ORACLE, EDICT, OMEN
and SCRIBE ALL MET; NEXUS and SYS NOT MET on one host finding each, both addressed by host `0142121` and awaiting an
independent verify round. **BA-CAR-002** (2026-12-12 on, `audit/ba-car-002/`) is the residual gap closure: its round-1
verification (`audit/ba-car-002/verify/r1-nexus.md`) found the NEXUS gaps this page now records under
"Where the code stands" and the fix lanes closed in the `vision` worktrees; its records say which.

**BA-CAR-001, the list in full (D9), 2026-12-06 to 2026-12-10.** Every exit criterion was built test-first on `vision`
(not pushed), then judged by three rounds of independent verification that default to NOT MET, with two fix rounds
between. Records: `audit/ba-car-001/` of the vision working area (`BA-CAR-001-closure-records.md`, one record per item
with its tests and commits; `BA-CAR-001-builds.md`, the lanes; `BUDGETS.md`). Heads: nexus `b88ec62`, edict `1d7a7a7`,
animus `0d230fa`, omen `f3b1f19`, oracle `ff06cc4`, scribe `3952a64`, host `7159e42`, settlement `e877289`. What changed:

- **ANIMUS** (animus `b8b5f74` to `0d230fa`): a collective decides through its own profile and the decision point from
  what it is told, and each member answers its assignment itself; a failed step brings the configured response (AN-01).
  A plan step names the revision it read each world at, and the world refuses a stale one (AN-02). A goal's utility
  moves with believed facts, with hysteresis, minimum commitment and the terms traced (AN-03). Decision profiles name a
  provider, a version and a budget per stage; two providers run in one session; a failing or panicking provider is a
  named result and other subjects advance; recorded results replay to the same hash with no live dispatch (AN-04,
  AN-05). Deadlines and windows reject an infeasible sequence, an interrupted activity resumes from confirmed progress,
  and `interruptible` goals and actions are honoured at run time (AN-06; animus `b5684e3`). Two actors propose, revise,
  accept and reject offers, with reservations released on rejection and expiry and no commitment without every
  authorisation (AN-07). An outcome after a hand-over must name its executor and epoch (AN-10). The snapshot is schema 3
  and carries the decision journal (AN-11).
- **ORACLE** (oracle `ccecf79` to `ff06cc4`): typed numeric and relational predicates and arithmetic effects in GOAP,
  exact equality kept as a compatible mode, limits and unknown values defined; ORACLE's copy of the heuristic is
  corrected and checked against a full search (OR-01). MCTS spends a job budget across slices and its jobs survive a
  checkpoint; the job scheduler takes triggers, priority and due ticks through `submit`, and a confirmed unexpected
  outcome causes reevaluation (OR-02). Deadline and resource feasibility, with infeasible told apart from
  budget-exhausted through the contract (OR-03). A permitted decision model is built from a provider's facts through an
  observer and a frontier, and an obsolete frontier is detected (OR-04).
- **EDICT** (edict `76877ba` to `1d7a7a7`): tick-time and memory benchmarks at 100, 1,000 and 10,000 individuals
  (ED-01); sparse advancement equal to tick by tick, stopping at every kind of boundary, with a fallback (ED-02); a
  conservation check on every commit and a configurable invariant interval (ED-03); the command log with a checkpoint,
  replay from a checkpoint, the state at a recorded frontier with lineage, checkpoint format 3 with the decision leases
  (ED-04); resource expiry at run time (EDICT 12.1); the Addendum 01 pieces OR-04 and SCRIBE's forms need, and the
  withdrawal of an aborted tick's operations (NEXUS `WITHDRAW_REASON`).
- **OMEN** (omen `abc2678` to `f3b1f19`): declared triggers start a template with its roles bound from the event's
  context, with repeat, cooldown, role constraints and budget explained (OM-01); configured weights, a bounded age term,
  occurrence budgets and obligation deadlines in arbitration (OM-02); event-context routing with consumption scopes and
  an index equal to the full scan (OM-03); edges and obligation priority between developments (OM-04).
- **NEXUS** (nexus `3bcde63` to `b88ec62`): a registered clock owner, `PartSchedule` intervals, host wakes and
  `advance_to` (NX-02); run records and replay with the first divergence reported (NX-03); B3 judges an agency intent by
  the state family its operation writes and the actor by agent id or registered world entity (NX-01); content manifests
  with definition paths, hashes and engine sections (NEXUS 15); a narrative scope suspended on `HISTORY_GAP` until the
  world resynchronizes; commits and receipts owed after a failure retried once.
- **The host library** (host `18cfbb5` to `7159e42`): ORACLE as a decision provider through a host adapter behind
  ANIMUS's trait (feature `oracle`); a second world and recovery of a failed part; multi-rate schedules; recording,
  replay and the first divergence; the agency's decision epochs in the save; changes of representation at the host's
  request; and the system acceptance fixture (`tests/system_acceptance.rs`, SYS-01 to SYS-10).
- **SCRIBE** (scribe `0075398` to `3952a64`): imports pinned by version and hash with a locked export (SC-05); run
  assertions over world, actor, outcome and development state (SC-02); a structured-content generator under its
  section 31 (SC-03); the history inspector (SC-04); forms for every EDICT, ANIMUS and OMEN definition and Addendum 01's
  general-purpose state (SC-01). **Settlement** holds the cross-engine proofs of OR-04, ED-03, AN-01, AN-07 and OM-04.

**Still open after BA-CAR-001.** The closure records list 13 of 41 records open after verify round 3 (each record names
its findings and what closes it). Since then (fix round 4, D11 and verify round 5, 2026-12-10):

- **Approved (D11, `BA-CAR-001-decisions.md`).** Bill approved the budgets in `BUDGETS.md` for ED-01.T1, ED-02.T4,
  ED-04.T3, OM-03.T3 and SYS-09 as recorded, on 2026-12-10, with an optimization for later (Taskwarrior task
  "BA-CAR-001 budgets optimization"); and SCRIBE specification section 31 (SC-03, class E) as written at scribe
  `5013db6` and later. The approvals came after implementation, and D11 says so. None of these awaits approval now.
- **Code closed in fix round 4.** Verify round 5 found every animus, oracle, edict and scribe criterion MET, AN-02.T3,
  OR-02.T3 and ED-04.T1 among them. NX-01.T2's other parts are done: EDICT's commands declare the state families they
  write, `core:set_belief` and `core:set_beliefs` `agent.beliefs` and `core:set_goal` `agent.goals` (edict `0186fd7`),
  and a committed host test shows a claimed actor's belief and goal writes reaching the world while its actions stay
  held for the host, under both routes (host `a92f7b1`, `tests/claim_and_epoch.rs`). The coordinator checkpoint keeps
  the identities and operation scopes B3 fences by (nexus `03ba5e4`); a wake is spent only by the evaluation it asks
  for, the narrative's by an epoch that succeeds (nexus `50f589d`); a host's replay compares the scheduling it gives
  again with the record's and reports a difference as the first divergence (nexus `768a6da`).
- **The host's recorder is NEXUS's** (host `1b32cd0`, NX-03, SYS-08). `start_recording` begins NEXUS's `RunRecord`
  (`Composition::begin_run_with`), every host call goes into it with `Composition::input_recorded` and every step with
  `Composition::step_tick_recorded` (format version 2, `RUN_RECORD_VERSION`, carrying `world_frontier` on
  `StepOutcome::Failed` whenever the world committed at B3 before a B4, B5, or B6 failure; version 1 records omitting
  that field migrate on load and compare failed steps without a frontier on their failure and hashes only);
  `replay_recording` replays it on the session's own composition with
  `replay_begin`, `Replay::host_input`, `Replay::step` and `finish`, so every divergence is NEXUS's, by NEXUS's
  component names. The session keeps beside each step only what is its own: the narrative's hash, the events each
  journal gained, the world's answers to its commands, what each part was shown, and the answers its chooser, promotion
  callback and decision providers gave. `compare_recordings` (SC-04.T2's library call) compares two NEXUS records with
  those observations; NEXUS has no record comparison, so it is not a second copy (whether it moves to NEXUS is the
  host's open question). The second recorder's own tick records and comparison are gone.
- **Verified.** An execution assignment keyed by an actor's world entity (as content
  keys it) did not fence the agency's intent naming the actor by its agent id at B3, so the world committed it, and a
  holder graph's request naming the agent id was put to the decision authority at B6 (verify round 5, NX-01.T2). B3 and
  B6 now find an authority by any of the actor's names, and two holders under an actor's two names are refused (nexus
  `fea759b`). Verify rounds 6 to 15 found every INT-01 and NX-01 criterion MET (`audit/ba-car-001/verify/verify-nexus.md`
  round 15; `audit/ba-car-002/verify/r1-nexus.md`: NX-01.T1, NX-01.T2, NX-01.T3 and INT-01.T1 to INT-01.T6 MET at
  nexus `dda91e2`, host `0142121`).
- **Closed: the Corvasse regression** (`baseline/run_runs.sh`, 2026-12-10): 12 of Corvasse's 52 proof runs failed (40 pass;
  149 of 168 expectations), all of them the weekly gallows: no `corvasse:hanged` event was committed. The game copy's
  `arcs_live_test` fails the same way; its other six tests pass, Corvasse parity over 20 seeds is unchanged (PARITY OK, 54
  against 45), and every test suite passes. Bisected over the 301 commits since phase 13b
  (`baseline/bisect-car001-gallows/`): the first bad commit is omen `dd0c9d9` (OM-04.T2), which puts a pending request's
  `actor_id` at the top level. NEXUS B6 then classes Corvasse's weekly `corvasse:hang_stranger`, which names
  `individual:jessen`, as a NEXUS 14 motivation request and asks the agency's decision authority; ANIMUS refuses it
  (`NO_DECISION_HANDLER` with no decision point, as in `scribe run`), and nothing reaches the world. Before it, the request
  went to the world as an opportunity. The behaviour is NEXUS 14's. The assignment NEXUS 14 asks for ("Direct execution
  requires assigned authority and an executor") is part of the public contract since fix round 4, as a grant in the
  one authority map (NEXUS 7: ownership "of each mutable field family and operation type"): execution authority over an
  operation type, for an actor or for any, held by a graph (nexus `f059d0d`). A host declares it with
  `Composition::assign_execution_authority` (and ends it with `release_execution_authority`); content declares it in the
  shared vocabulary, as an `authority_scope` symbol with `authority: "execution"`, `holder` (the graph id its requests
  carry), `operations` (action symbols) and optionally `actors` (by agent id or world entity), which
  `Composition::declare_operations` registers. B6 sends that graph's request for that operation and actor straight to
  the world; B3 refuses the agency's own intent of it for that actor; the actor's other actions stay its decision
  authority's; the grant is in the coordinator's checkpoint. The host's `Session::open` declares the export's symbol file
  with the world's commands (host `bce9b82`), and SCRIBE authors the assignment in the narrative view's progression form,
  with an Assign button for each uncovered request that names an actor (scribe `0868db0`). The **migration** for content
  written before omen `dd0c9d9`: a graph whose world-action request names an actor and must happen whatever the actor
  decides declares that assignment for its graph id and operation (for Corvasse, `corvasse:hang_stranger` for
  `individual:jessen`); without it the request is put to the actor's decision authority. EDICT's `World::describe` now
  registers every loaded content action among its schemas (edict `9470558`, OM-04.T1 and SYS-05), and the host's SYS-05
  test exercises a development requesting a content action through the composition (host `e470d8b`). What still stopped
  a direct-execution request for a leased actor was EDICT's decision-lease fence: the agency held a whole-actor lease on
  `individual:jessen`, and B6's intent from `<session>:narrative` carried no execution epoch. NEXUS now supplies scoped
  partitions on `LeaseManager` (`grant_scoped`, `revoke_scoped`, `transfer_scoped`, `current_scoped`, `validate_scoped`,
  `effective`, `validate_effective`), registers the disjoint operation partition at the world through
  `core:register_decision_provider {scope, provider, operations}` (ED-A020), resolves B6's `actor_ref` to the actor's
  registered world entity, sends direct-execution intents under that partition's epoch for its recorded holder, flushes
  pending revocations through `core:revoke_decision_provider` fail-closed at B3 before commit (I-14), keeps active
  holder-tagged partitions and pending revocations in the coordinated checkpoint without blindly re-granting revoked
  partitions on restore (relying on the restored world's §18 lease checkpoint), records `partition_revocations` in step
  scheduling (alongside `agency_executors`) for replay (NEXUS §19), verifies decision authority (AUTH-005) before calling
  `DecisionCollector::narrative_request` on motivation requests and checks disjoint execution authority (one shared
  rule across `execution_assignment`, `authorise_execution`, `effective_execution_holder`, `execution_unauthorised`,
  `executes_directly`, `handle_narrative_request`, `prune_released_partitions`, `register_agency_executor`,
  `register_identity` (pruning both non-world-entity alias partitions and any entity-keyed partition displaced across
  the linked actor names), `hand_off`, and checkpoint `restore`: an agency executor — `agency_scope` or
  `agency_executors` — is never an external execution holder; explicit operation assignment takes precedence over
  whole-actor `family::DECISIONS`, then declared `agent.beliefs`/`agent.goals` decision-state writes have no execution
  holder and stay under decision authority, then whole-actor `family::DECISIONS`; pre-round-7 legacy
  `execution_partitions` entries omitting `holder` fail closed into `partition_revocations` at the first B3 rather than
  inferring a holder from post-change `ownership`, NEXUS §18, I-14, NX-03.T3; `restore` and replay `apply_scheduling`
  also reject empty or duplicate-actor `identities` and cross-name exclusive authority conflicts atomically, AUTH-005,
  I-05, NX-03.T3) before
  querying `DecisionCollector::decision_authorization`, and
  rejects state families
  (`family::ALL`, including `family::DECISIONS`) and empty names in `release_execution_authority` so whole-actor
  execution authority moves only via `hand_off` (NEXUS §13, AUTH-006).
  Corvasse's content declares the weekly-gallows `authority_scopes` entry (`Lowfantasyrpgarm/blackaxiom/project.json`,
  D11), and EDICT (`727abad`) implements `operations` on `core:register_decision_provider`,
  `core:revoke_decision_provider`, and `lease_fence` reading `effective`.
  **Closed** (2026-12-12): with the content migration, the patched project's 52 proof runs and 168 expectations pass
  (GEN-03 MET, 52 PASS / 0 FAIL, confirmed by the verifier in rounds 14 and 15:
  `audit/ba-car-001/BA-CAR-001-close.md`), and the live Corvasse project runs on `BlackAxiomSession`.

**Specified and not built.**

| Capability | Specified in | What the run-time does |
|---|---|---|
| Relationship changes made by rules on committed events, recording the cause | EDICT §11.2 | On `vision` (edict `072c9a8`): every dimension change records its cause and the change applied; any command or intent may carry `cause_event_id`; decay emits an event; a reciprocal change is an explicit rule written with the operators that exist (`edict/tests`, 105 pass) |
| Filling an office by the institution's procedure: a vote, or the host deciding | EDICT §10.3, §10.5 | On `vision` (edict `f59d407`, D5): the office's appointment procedure puts the question as an external task with the candidates in fixed order; the host or any decision provider answers, the first candidate is the default. The vote procedures are untouched. Left to build (EDICT §10.3; no longer frozen, D11): quorum, tie, abstention and expiry inside those procedures |
| A selection condition and a ranking for who fills a narrative role | OMEN §11 | On `vision` (omen `bee71b7`, D5): who fills a role is put to a decision point with the candidates in fixed order as the default; the alternatives and their reason codes are returned. Left to build (OMEN §11; no longer held back, D11): the selection predicate and the ranking expression as content, behind the same decision point |
| Conditions on membership, quantities, counts and comparisons; conditions on the event that was matched | OMEN §9.2, §9.3 | On `vision` (omen `98c76d8`): membership, quantity and count conditions are the world's predicates, asked through the shared query; comparisons on the event that matched, and the general operators of OMEN §9.1 (ordered comparison, set membership, existence, bounded count), are left to build (no longer held back, D11) |
| Repeat limits per binding (once per person) | OMEN §12.1 | On `vision` (omen `bcd2489`): a repeat may be scoped per binding with key roles (once per person); old content without a scope repeats per instance as before. SCRIBE authors it in the node's `repeat` object (`scope`, `key_roles`), which reaches the pack as written, and `scribe validate` reports a key role the node does not have at the node: the compiled pack is now put through OMEN's own content validation (scribe `b09ede3`). Since scribe `7e9e936` (2026-12-10) the narrative view's page edits every part of a graph OMEN's loader reads, a node's repetition, visibility, policy, cost, exclusion keys, timeout, failure policy and invalidation included |
| Starting a graph instance with a context | OMEN §7.2, §22 | On `vision` (omen `432bdfb`): reachable through the input envelope. `blackaxiom-link` passed an empty context and is deleted (2026-12-05); the settlement composition still passes an empty context |
| Use of episodic memory and of summaries of dealings with others | ANIMUS §8, addendum A8 | On `vision` (animus `8a46d37`): memory is saved (when non-empty), restored and read, and goes to the decision point with each goal and action candidate; relationship summaries are a projection written from the world's committed `relationship.dimension_changed` and changed only by asking the world (`AnimusKernel::request_relationship_update`, which submits `core:set_dimension` through the provider contract). Left to build (ANIMUS addendum A8; no longer frozen, D11): an assessment the actor computes (the adaptation formula) |
| Inference rules, routines and activities in SCRIBE | ANIMUS §8, addendum A4 | Inference rules are the actors view's `inference_rules` section (scribe `fcaad16`); persistent activities and recurring routines are its `activities` and `routines` sections (scribe `66a4569`): an `ActivityDefinition` (the archetypes permitted to carry it out, the capabilities it requires as shared names, the goals it serves, the progress units that complete it, its conflict scope, whether it can be interrupted) and a `RoutineSpec` (every actor of an archetype or one named actor; the activity, interval, first tick, and the units, overlap and scope it overrides) load with the actor package, are validated against its goals, archetypes, actors and activities, register one routine per actor named, and gate which activities an actor may start (animus `0a6d8aa`). An entry that does not load is reported at its place (animus `cfb6db7`). Left to build (no longer held back, D11): the assignment rules and lifecycle conditions A4.1 names beyond these fields |
| Hazards, access rules and space that does not depend on the provider | ANIMUS §6.4, §14.3 | On `vision` (animus `0fe513a`): a location exposes hazards, access rules, capacity, affordances and containment (`location.changed`); route estimates carry duration, risk and restriction; the world says which `topology.*` kinds it serves; the kernel asks the world on the actor's behalf and what it learns reaches the decision point. The `topology.*` names are the world's, owner `edict:topology`, ruled 2026-12-04 (D6): EDICT publishes them in its built-in vocabulary (edict `cfbaac6`) and ANIMUS's reference world republishes them, owning none (animus `110220b`). EDICT answers no location or route query through the contract yet, so it advertises none; answering them is a recorded task |
| Adapters for each engine | NEXUS §12 | On `vision`, each engine speaks NEXUS's contract itself, in a module that links only NEXUS (owner ruling D2 (a)): EDICT answers the shared queries (`nexus::SharedQuery`) beside its own; ANIMUS takes any `nexus::Provider` as its world through `animus::NexusWorld`; OMEN reads any `nexus::Provider` through `omen::ProviderView`; and `nexus::compose::Composition` drives a tick over traits only (`tests/composition.rs` in NEXUS runs an external world that is not EDICT: I-01, I-02). EDICT's phase-6 hook now reads the committed world as a read-only `Provider` through the decision observer (`edict::PhaseView`, `edict/tests/phase6.rs`). Decision scope is registered per actor (`World::register_decision_provider`, ED-A020) and the reference module stands down for that actor only (`edict/tests/phase6.rs`); any `nexus::DecisionCollector` fills phase 6 through `edict::CollectorHook` (`settlement/tests/same_tick.rs`: ANIMUS decides inside EDICT's tick, I-07). ANIMUS and OMEN read `nexus::Event` directly: their own world-event types and the adapters that copied into them are gone (animus `884ee51`, omen `324d4f7`), and NEXUS owns the `witnessed` observer policy and `event_readable`, the one rule for who reads an event (nexus `8c23915`). Done 2026-12-05: `blackaxiom-link`, which called the engines directly, is deleted from the vision worktrees; its last consumer, the game's thin layer, went with godot `b7914a1` |
| The shared registry of signatures and types | NEXUS §15 | On `vision`, Phase 1 is complete: NEXUS has `nexus::vocabulary` (14 kinds, fixed `FieldType`, `builtin_vocabulary()` owning the 25 families and the `public` and `witnessed` observer policies; EDICT's own `witnessed` definition is gone, one name and one owner), EDICT, ANIMUS and OMEN each publish `builtin_vocabulary()`, collect `references()` and check at load, and SCRIBE writes one `blackaxiom.symbols` v2 file for all 12+ kinds in both `export` and `bundle` and checks every enabled engine against it (warnings in drafts, AA-026; refused on export/bundle, AA-004). NEXUS's `ContentManifest` has the definition paths with their hashes and the engine sections §15 asks for (nexus `a79e100`), and SCRIBE pins imports by version and hash (SC-05) |
| Handing an activity between executors | NEXUS §13 | NEXUS has a lease manager with epochs, the `HandoffRequest` message and, since nexus `e0d27b1`, the procedure: `nexus::ActivityHandoff` (an agency's execution checkpoint of an actor and `hand_off`: the executor named must hold the lease at the revoked epoch, the checkpoint version must be supported, the lease moves at the granted epoch, a refusal changes nothing) and `Composition::hand_off`, which drives it at a barrier and moves the actor's execution authority in the ownership map with it. EDICT handles reservations through the contract. ANIMUS's execution leases are NEXUS's (animus `7a6ebaa`) and it implements `ActivityHandoff` over them: the checkpoint of an actor's activity as data (version `CHECKPOINT_VERSION`), `hand_off` fencing the old executor and granting the next epoch, any refusal changing nothing (animus `9e5292c`, `tests/handoff.rs`). The Godot session's `claim` and `release` are hand-overs through it (godot `126f2d4`); the session's `claim` pins the actor's fidelity until `release`, so the kernel's level-of-detail policy does not take it back (host `23eb1da`). (The legacy link path is gone with link, 2026-12-05.) |
| The provider contract covering what a composition needs | NEXUS §6, §8, §12 | On `vision`, NEXUS has `nexus::query` (the shared `Fact` and `SharedQuery` shapes of ANIMUS §6.2, answered by EDICT) and `nexus::contract`: optional traits beside `Provider`, one per capability (`Advance`, `Checkpoint`, `DecisionCollector`, `NarrativeRunner`, `ReservationProvider`) and the messages of §13 and §14 (`HandoffRequest`, `NarrativeRequest`, `InterventionDecision`). EDICT implements `Advance`, `Checkpoint` and `ReservationProvider` (reservations over `core:reserve`/`core:release`, recorded by id, release fenced by lease epoch), ANIMUS `Advance`, `Checkpoint` and `DecisionCollector`, OMEN `NarrativeRunner`; each advertises only what it has. The contract now reads as §8 and §9 say: `Provider::read_events(scope, after, through, filter, observer, limit)` reads a named journal (`nexus::journal`: world, decision, narrative, presentation, coordinator) through a declared cursor with `nexus::EventFilter`, every provider's own filter and query name gone (nexus `a5237b7`; edict `7324616`, animus `e47bd92`, omen `3acff46`, oracle `807b90f`, godot `01fa9e8`); `Intent.expected_revisions` names the revision each authority is expected at, by instance id, and a provider compares its own (EDICT: `RevisionConflict`, the world does not move); the payload hash is what the operation does; a replay is answered from its receipt and the same id with another payload is `DuplicateConflict` on every provider that keeps receipts (the reference world included). The conformance kit runs on each provider's own journal. EDICT takes `core:register_decision_provider` (ED-A020 through the contract: answered at once, idempotent for the same authority) and advertises the belief and goal families only where its profile runs their commands (edict `8359044`). One field serves two leases: EDICT's submit fence reads an intent's `execution_epoch` against the actor's decision lease, while the kernel's execution epochs are its own; the host session carries the decision lease's epoch on agency intents (host `23eb1da`). NEXUS's own fence at B3 does not read that field (2026-12-10, nexus `75a5b74`): it judges an agency intent by the state family its operation type writes, as the shared vocabulary's action signature declares it (`Composition::declare_operations`; a write of the beliefs or goals the world holds for agency needs decision authority only, anything else naming an actor is an action and needs execution authority, an undeclared type included), and the actor by its agent id or its registered world entity (`Composition::register_identity`). |
| Who owns which state, registered and enforced | NEXUS §7, AUTH-001, AUTH-002 | On `vision`, every engine declares shared family names (`nexus::ownership::family`) instead of instance-prefixed scopes, and `nexus::compose::Composition` builds the map from the reference profile plus what the parts declare, refuses an overlap (I-05), refuses a change by a non-owner (AUTH-001) and registers one decision controller per actor (AUTH-005); EDICT's bus refuses two unpartitioned worlds. ANIMUS projects world-owned memberships, capabilities and relationship dimensions. The per-actor visibility rule costs no allocation for public or witnessed events (animus `9783af5`), and EDICT's tick backup is copy-on-write per record (edict `0ce952b`), because a world that holds its actors' beliefs grows many times over and the per-tick clone had grown with it (a Corvasse tick: the clone from a deep copy of thousands of records to under two milliseconds). The beliefs an actor forms in one step go to the world as one command and come back as one event (EDICT `016db0e`: `core:set_beliefs`, `beliefs.updated`; ANIMUS `1341ca8`), EDICT's rules are indexed by the event type they trigger (edict `978aa07`), and the game copy's host library is built in release by the baseline. Measured on the Corvasse campaign (session replay, seeds 1/7/17): 20 ticks/s before the puts, 2.5 with the puts and nothing done (debug DLL), 19.9 / 16.1 / 15.5 with everything above, the curves unchanged; the game's `raid_test`, which had failed 2 of 6 chains and 5 of 6 in a measured series, passed 10 of 10. The remaining cost against the pre-put tick is the ownership itself (one command and one event an actor a tick). Persistent beliefs: EDICT declares the `agent.beliefs` family and takes an actor's belief through the contract (`core:set_belief` about a proposition the world holds no fact for, with the committed content on `belief.updated`; `SharedQuery::Beliefs` answered; edict `7ee0561`, `fd8206a`, `aa016f8`). Persistent goals the same way: EDICT declares `agent.goals`, `core:set_goal` takes a status (cancelled by the authority that set it), every goal event says whose and which, `SharedQuery::Goals` is answered (edict `99c5d5c`, nexus `acf9160`); In the composition profile (no world of the kernel's own) the families the handed world declares at B2 are read for the collection and the puts are returned as intents for B3, the world's receipts recorded when handed back (animus `4023aae`; before that the write path fired only with a `NexusWorld` of the kernel's own). ANIMUS puts a selected goal to the world that declares the family and cancels the one it leaves (`request_goal_update`, animus `d64e602`), projects `goal.set` into the actor's current goal and clears it on `completed`, `expired` or `cancelled` (animus `3cde8ae`), takes up the active goal from the world on registration and restore (animus `519edc7`), and does not choose again a goal the world ended until the world sets it (animus `724468a`). ANIMUS puts an actor's belief to the world that declares the family (`AnimusKernel::request_belief_update`, and the kernel itself when an observation or an inference forms or confirms one), rewrites the actor's belief from the world's `belief.updated` and takes up the world's beliefs on registration and restore (animus `b25a2bd`, `c3f7ae6`, `067445f`). Who an event may reach is decided per actor through the agent's observer policies, its own `belief:<entity>` and what the host granted (animus `821389f`). The legacy link path's belief copy was released with link (2026-12-04). Under the composition: an actor's place is taken up at the first collection (animus `da0ec11`); who decides for each actor is registered with the world too, so EDICT's reference module stands down for the actors (edict `8359044`, host `0de34b3`); a page of events larger than the observation queue is carried forward, nothing dropped (animus `7b8de79`) |
| Barriers that parts complete; decisions collected inside the world's tick and discarded if it fails | NEXUS §11, I-07 to I-10 | On `vision`, `nexus::compose::Composition::step_tick` drives B0 to B7 through the contract: decisions collected at B2 against the world as `Provider`, provisional agency state committed only when the world's tick commits and aborted when it fails (I-07, I-08), events delivered at B4, the narrative epoch at B5 checked not to advance world time (I-10). With EDICT in the world slot, a decision module reading through the contract has its intent committed in the same tick (`edict/tests/phase6.rs`, I-07) and sees only what its observer may read. ED-A020 is registered per actor and the reference module stands down where another authority holds the scope. I-08 is shown with EDICT too: a failed tick rolls the world back and discards the collector's provisional state (`settlement/tests/same_tick.rs`). A composition joining a running world reads its journal from the frontier (nexus `8a695be`; spec 6.3). (The legacy outbox hook is gone with link, 2026-12-05.) |
| What the narrative may ask of an actor, and the actor's acceptance or refusal | NEXUS §14, AUTH-003, AUTH-004 | The composition checks decision authority first (refusing `NOT_AUTHORISED` without calling `narrative_request` if another controller holds `family::DECISIONS` decision authority, AUTH-005), otherwise routes a narrative request that names an actor to the agency's decision authority (`DecisionCollector::narrative_request`: accept, refuse or defer; the default refuses) and to the world only on acceptance, resolving the actor to its registered world entity, checking disjoint execution authority (matching `effective_execution_holder`) before querying `DecisionCollector::decision_authorization` so leased actors pass the world's fence at admission and commit; a refusal is told to the narrative as a failed task result; only a non-agency graph holding effective execution authority for that operation and actor sends a request straight through (agency executors — `agency_scope` or `agency_executors` — are never external direct-execution holders, and whole-actor `family::DECISIONS` does not grant direct execution over declared `agent.beliefs`/`agent.goals` decision-state writes without an explicit operation assignment; nexus `286194a`). ANIMUS answers through the one decision point the host already holds (`DecisionRequest::Narrative`: `Choose` accepts, `Decline` refuses; no point, nobody takes it up) and logs `narrative.request` (animus `ce1faea`; end to end under the composition in `animus/tests/contract.rs`). The legacy link path can still let a role act without registered execution authority |
| A decision made by the host or any decision provider in place of ANIMUS's stages | ANIMUS addendum AN-A002, A6, AN-V033 | On `vision`, the kernel puts its two choices to a decision point (`animus::decision`: the goal candidates in reference utility order, the plan's remaining steps in order; answer: choose one or decline; default: the first). A host callback that answers is stepped with (`animus/tests/decision_point.rs`, AN-V033). Since BA-CAR-001 (AN-04, AN-05): a decision profile names a provider, its version and a budget for each stage (A6.1), a host's plan is checked as the kernel would make it, and the host library registers ORACLE's algorithms as a provider through its adapter; D1 (a) keeps the reference planner in ANIMUS |
| Tests that each part runs alone, and with a world that is not EDICT | NEXUS I-01, I-02; EDICT ED-AT-33; ANIMUS AN-V044; OMEN AT-44 | On `vision`, written: each of NEXUS, EDICT, ANIMUS and OMEN has a test (`tests/alone.rs`) that fails the moment another engine is in its `cargo tree`; ANIMUS's, OMEN's and ORACLE's EDICT-linking tests moved, with their names, to `blackaxiom-settlement/tests/cross_engine.rs` and EDICT is no longer a dev-dependency of any engine. I-02 is shown by `nexus/tests/composition.rs`, `animus/tests/contract.rs` and `omen/tests/contract.rs` against a world that is not EDICT. AN-V044 also rejects a dependency on ORACLE after D1 (a). The host library is not an engine: its `cargo tree` names the engines its features select and nothing else; `run_tests.sh` lists it

The audit of 2026-12-01 found about 250 further gaps against the specifications, each recorded as a task. By
package and kind (as found on 2026-12-01; BA-CAR-001 has since built several, among them one clock owner, recording and
replaying a composition, decision providers and profiles, collectives' shared plans, the job scheduler, replay from a
checkpoint and SCRIBE's replay inspector: the closure records say which, and the task list is not yet reconciled):

| Package | Gaps recorded | The larger ones |
|---|---|---|
| NEXUS | 21 | Transport and envelopes; negotiation; deployment profiles; event causality across parts; one clock owner; saving and replaying a whole composition; a test kit with reference providers; a host session that routes |
| EDICT | 58 | Addendum 01 mostly: typed record registry, operation definitions, effect programs, hidden information, decision transactions, branches and the model interface, legal-action enumeration. Base: scheduled actions, route access, resource expiry, observer-scoped decisions, checkpoint migration, replay from a checkpoint |
| ANIMUS | 56 | Decision providers and profiles; persistent activities and routines; collectives' authority and shared plans; adaptation; scheduler budgets and fairness; snapshot of everything it holds; random streams; the C interface beyond creating an agent |
| OMEN | 49 | Restore; atomic epochs; edges other than `requires` (parsed and ignored); obligation deadlines; observer-filtered queries; replay; the predicate families; failed and cancelled instances; a default outcome |
| ORACLE | 27 | Scheduling of jobs; executed fallback; pipelines; the query path; transports; plugin loading; bindings beyond C; separable protocol and algorithm packages |
| SCRIBE | 32 | Binding a model to a host-defined provider; diagnostics with a source range; the reference command line; debugger, replay and batch tools; a decision view |
| `blackaxiom-link` and hosts | 13 | Listed under the NEXUS rows above, seen from the composition |

**Code that departs from the specifications.**

- (Resolved 2026-12-02, decision D1 (a):) ANIMUS no longer links ORACLE. Its plan search, its group ranking and the
  package's state type come from `animus::reference`, the kernel's own copy of the reference algorithms; its
  same-tick transaction is its own record. `tests/alone.rs` (AN-V044) fails if ORACLE, EDICT, OMEN or link enters
  the tree.
- On `vision`, ANIMUS, OMEN and ORACLE no longer link EDICT for their tests. The three cross-engine tests run in
  settlement, and the phase 7a package comparison recorded all three as moved and passing.
- (Deleted 2026-12-05:) `blackaxiom-link` linked the three engine crates and ORACLE, none optional, and took the
  engines as concrete types. A bundle could leave out the actors or the narrative, never the world, and no slot
  could be filled by the host's own code (NEXUS §1, ARC-005, ARC-007). It used ORACLE only in its tests. It is gone
  from the vision worktrees; the main tree still carries it until Bill lands.
- SCRIBE links neither `blackaxiom-link` nor ORACLE (2026-12-04: scribe `8f70b0b`, `347161e`): its living runs run on
  `blackaxiom_host::Session`, the one session the Godot binding stands on, and its bundle is data a host reads (no
  `bindings`; `promotions` and `perceive_setup` at the top level; NEXUS's `BUNDLE_FORMAT` and `bundle_hash`, nexus
  `1ffeda2`). The settlement composition links ORACLE (its candidate table) and no longer SCRIBE: it loads
  the narrative as the readable pack with OMEN alone. The Godot binding stands on `blackaxiom-host` alone: `BlackAxiomLiving`, `BlackAxiomSettlement` and the `settlement`
  feature are removed (godot `b7914a1`, 2026-12-05), the live Corvasse game runs on `BlackAxiomSession` (branch
  `blackaxiom-session` in its repository: commits `71f7edc`, `50f5e93`, `ef6a83b`), and `blackaxiom-link` is deleted
  from the vision worktrees. Nothing links link.
- The `vision` composition registers its ownership map (NEXUS §7). ANIMUS projects relationship dimensions,
  memberships and capabilities from committed world events in that profile. Persistent beliefs and goals are the
  world's when a world declares the family, with ANIMUS's authorised puts (animus `b25a2bd`, `4023aae`; EDICT `7ee0561`, `99c5d5c`).
  The legacy copy rule was released with link (2026-12-04): the session's promotions put what a new actor starts
  knowing to the world as its beliefs, and nothing is copied into the kernel.
- Second copies of shared things (rule 2): ORACLE's own message envelope; EDICT's two stores for one relationship;
  ANIMUS's older `TradeCoordinator` beside its negotiation ledger (used only by `tests/animus_acceptance.rs`).
  (Removed on 2026-12-10, host `1b32cd0`: the host library's own recorder beside NEXUS's record and replay. The
  session's `start_recording` and `replay_recording` are built on NEXUS's `begin_run_with`, `input_recorded`,
  `step_tick_recorded`, `replay_begin` and `Replay`; beside them it keeps its own observations and answers, and
  `compare_recordings` compares two NEXUS records with them.)
  (Removed on 2026-12-03: ANIMUS's own lease and ANIMUS's and OMEN's own world-event types, now NEXUS's. Earlier, in
  Phase 1: EDICT's duplicate `DOMAIN_COMMANDS` list and repeated capability string literals in OMEN and SCRIBE.)
- OMEN's state query enforces the observer: `OmenDomain::query_at` (`blackaxiom-omen/src/domain.rs`) answers an
  unrestricted observer with the canonical state and any other with the observer's projection (`observer_view`, AT-31).
  ANIMUS's and ORACLE's `query_at` still ignore the observer (`AnimusKernel::query_at`, `DecisionRuntime::query_at`):
  BA-CAR-002 `FINDING NX-R01.T1 | animus` and `| oracle` (`audit/ba-car-002/verify/r1-nexus.md`), open in the animus
  and oracle lanes; the reusable check is `nexus::conformance::check_observer_query`. On `vision`, OMEN implements and
  advertises checkpoint restore. ANIMUS and ORACLE handle their supported submissions and return refusal receipts for
  the others.
- On `vision`, `scribe export` writes the narrative as the readable content pack (`.cngpack.json`, what
  `omen::load::content_pack` reads) with `.cngb` as the extra, and `blackaxiom-game/tests/read_export.gd` reads the
  symbol file and that pack headless in Godot 4.7.2 with no BlackAxiom class and answers what exists, what is true
  and what may change. SCRIBE now exports initial world state in `initial_records`. The alife and stock exports
  have an empty `setup` list. The bundle carries no `bindings`: it is data a host reads (scribe `347161e`).

- ANIMUS's README heads its coverage "Implemented (full specification coverage)", and several test headers
  name requirements the tests do not check. OMEN's and ORACLE's READMEs now say what is not built (OMEN: "Specified and
  not built"; ORACLE: "This is not full coverage of `SPECIFICATION.md`").
- The reference machinery below was frozen from 2026-12-02 to 2026-12-17 under decision D4 ("not extended, not
  removed, no new part depends on it"). D11 withdrew the freeze. Each piece is reference machinery of its
  specification: it may be completed to the specification and rewritten for speed, an engine may index its own
  operators, and a host can replace it. The list is kept so that work that was held back can be found:
  - EDICT: the expression operators; the action score (six terms summed, with no weights) and the choice of the
    best-scoring action for each actor; the vote procedures; the exchange policy inside the reference scenario;
  - ANIMUS: utility weights written as data; the score weights of collectives; ranking of an action's targets;
    level-of-detail policy rules; the accept-or-decline rule for assignments; the adaptation formula;
  - OMEN: the condition operators; the scheduler's score with fixed weights; soft penalties and urgency
    adjustments written as data;
  - ORACLE: its algorithm library (specified as optional, §16);
  - `blackaxiom-link`: promotion rules, the template that turns an actor's action into a world command, the
    `resolve_priority` request parameter, and the rule that copies beliefs (released 2026-12-04: not extended, they go
    with link; see D4, blackaxiom-link only, under Decisions);
  - SCRIBE: the step and expectation languages of its runs, including a `check` expectation that is an EDICT
    expression; the stand-in host policy;
  - the settlement composition: a hand-written table of candidates ranked by ORACLE.

**Other gaps between the levels.**

- **EDICT in SCRIBE's forms** (as of scribe `5013db6`, 2026-12-10): the world view has a form for every EDICT
  definition, rendered from the catalogue built from EDICT's own schemas (scribe `aa4f976`): world actions (command,
  inputs, required capabilities, precondition, effects, score terms), projections, end conditions, a resource's
  expiry and conservation, the intent order, one form per society and setup command (places, individuals,
  institutions and the rest), and the shared kinds. Addendum 01's general-purpose state has its forms too (scribe
  `5013db6`): collection definitions, procedures with their steps, permitted operations, costs and cancellation,
  stabilization rules and content invariants, and collection instances, rule instances and procedure windows as
  society entries, each checked by EDICT's own parser and exported in the world package. Work a place offers, holds,
  witnessed events and report templates had forms before. (Imports pinned by version and hash were built earlier:
  scribe `66ced56`.)
- **The host library and its Godot binding** have, on `vision` (host `0b1ee89` to `86ae3e8`, its own repository; godot
  `22c9ba3` to `96da692`): `blackaxiom-host`, the session over `nexus::compose::Composition`, with NEXUS always and the
  engines behind cargo features (`edict`, `animus`, `omen`; `--no-default-features` builds NEXUS alone) and no host
  toolkit in it; `blackaxiom-godot` is its binding (`BlackAxiomSession`: Variants at the edges; a GDScript node as the
  host world `HostWorld`, as the chooser `HostChooser` and as the answer to "who becomes an actor"). SCRIBE's living
  runs stand on the same session. It reads a `scribe export` as data, registers whichever engines are compiled in,
  lets a GDScript fill the world slot or the choosing slot through the contract, routes an actor's action by its
  definition's `performs` with the identity map from the symbol file, holds a claimed actor's actions for the host
  (pinning its fidelity), answers "who becomes an actor" from the project's declarations in fixed order unless a
  callback answers, registers each actor's decision authority with the world (ED-A020), reads the world's journal from
  its frontier (spec 6.3; `perceive_setup` rewinds it), keeps the outcome telemetry of every action whoever carried it
  out, and saves and loads every slot with the composition's own record. The three proofs run headless in Godot 4.7.2
  on the alife export (`blackaxiom-game/tests/proof_6a_host_world.gd`, `proof_6b_host_chooser.gd`,
  `proof_6c_one_slot_absent.gd`), each printing the DLL's feature set: 6a the world filled by a GDScript with no EDICT
  in the build, 6b choosing by a GDScript in place of ANIMUS's planner, 6c one slot by a script with the engines
  absent. `BlackAxiomLiving`, `BlackAxiomSettlement` and the `settlement` feature are removed (godot `b7914a1`,
  2026-12-05): the live Corvasse game runs on `BlackAxiomSession`.
- **A reference scenario** across EDICT, ANIMUS and OMEN is `blackaxiom-scribe/examples/alife`: a market and a yard,
  with work on offer, a watch that takes orders, a brawl that only those present know of, and a host that plays
  one actor. It is a set of proof runs, not a physical space with doors and rooms. SCRIBE's living runs are built on
  the host session (2026-12-04); `run:brawl`'s steps probe the narrative's hold at tick 4, the tick the specified
  order gives it (Bill's ruling on F5, 2026-12-04).
- **Artificial life:** [A_LIFE_REVIEW.md](A_LIFE_REVIEW.md) lists eight gaps and what was built for each. Several
  of those joins were built in `blackaxiom-link`: a host claiming and releasing an actor, the actor's location
  following its individual, the identity map, promotion, outcome reports and the routing of holds. That page still
  says the work is on a branch named `alife`.
- **A slot filled by the host's own code is proved** (on `vision`): examples/alife runs with the world slot filled by a
  GDScript `HostWorld` and no EDICT in the build (6a), with choosing by a GDScript `HostChooser` in place of
  ANIMUS's planner (6b), and with one slot by a script and the engines absent (6c), on the same exported files;
  the expectations that go through the shared query are checked through it, and the run's `check` form (an EDICT
  expression) was not extended. In the Corvasse game copy, the `session_world.gd` adapter used `BlackAxiomSession`
  and passed all seven headless game tests. Over 20 seeds it matched the legacy backend's 45 reprisals and had
  a largest mean weekly notice gap of 0.2. Seeds 7 and 17 still had different late-campaign marching patterns; the
  first divergence is traced (tw 0ecca2b2, closed; `audit/divergence-seeds-7-17.json`): the game's rules react to
  where a narrative request's commit sits within a tick, and the composition routes it at B6 for the next boundary
  (NEXUS §11). The game agent was told on the bus.
  The phase 7 projection rerun matched the prior session's notice, reprisals and reprisal attempts week by week
  across all 20 seeds. The difference against the legacy backend persists. The live Corvasse project runs on `BlackAxiomSession` (2026-12-05, branch `blackaxiom-session`: the patch's
  declarations applied, the regenerated bundle byte-identical to the validated one, the export folder the session
  reads now tracked, and parity session vs living 45 = 45 over 20 seeds).
- **The machinery validated in the game** (2026-12-04, after phase 8; `blackaxiom-vision/baseline/ingame-phase9c`):
  on a fresh export of the patched project, the game copy runs over `BlackAxiomSession` with the engines behind the
  NEXUS contract and no link. Its seven headless tests pass; the 43-step campaign replayed for 20 seeds and 2 repeats
  matches the living curve week by week (largest notice gap 0.2; reprisals 45 against 45; the same seed twice gives the
  same state hashes); save and load keep every slot and the week after a restore decides and commits the same
  (`baseline/corvasse/game/tests/spike_save_load_corvasse.gd`, 17 checks); the patched project's 52 proof runs and 168
  expectations pass on today's scribe. The validation found three defects in the machinery, each fixed with its test:
  ANIMUS's snapshot dropped the observations perceived at the saved tick and not yet delivered, so a loaded game's
  actors decided nothing and put no belief (V-015; animus `4a77018`, which also keeps the scheduler queue and its
  tokens); the session's save lacked the composition's own record, so a loaded session lost the narrative requests
  outstanding at the world and the receipts owed, and the narrative's first epoch after a load ran short (godot
  `017c30e`); and a claimed actor's beliefs and goals were held for the host instead of reaching the world (godot
  `017c30e`: execution authority is over an actor's actions, not over the writes the state's owner takes from agency).
  Since then (2026-12-04, evening) SCRIBE's living runs run on that session too, and the port found nine gaps in
  the machinery under the composition that link had papered over, each fixed with its test: an actor's place under the
  composition (animus `da0ec11`); EDICT's reference decision module deciding for the actors, because since phase 8
  ANIMUS writes goals into the world and nobody had registered who decides for those individuals (edict `8359044`:
  `core:register_decision_provider`, ED-A020 through the contract; host `0de34b3`); the telemetry of the world's
  answers to the agency's actions (host `0de34b3`); stale first-collection intents and a minimal-profile world
  declaring families it refuses (animus `da0ec11`, edict `8359044`); a claim undone a tick later by the level-of-detail
  policy (host `23eb1da`); two lease epochs over one actor (host `23eb1da`); a host intent's own parameters (host
  `23eb1da`); the first tick replaying the whole setup journal and overflowing the observation queue (nexus `8a695be`,
  host `86ae3e8`, animus `7b8de79`). On the heads of that evening (`baseline/ingame-phase9f`, parity against the
  link-based baseline binary): seven tests, save and load, 22-seed replay, notice gap 0.2, reprisals 45 against 45,
  deterministic, 28 ticks/s. The proofs on the composition all pass: alife's 7 runs and 33 expectations, Corvasse's 52
  runs and 168 expectations (scribe `226f206`: `each_tick` reads from a stated tick, and the campaign proofs read
  from tick 3, the first week the order of NEXUS §11 gives a hanging). The game copy's adapter hands the project's
  promotion declarations to the session and keeps no rule of its own.


## blackaxiom-link: deleted 2026-12-05

`blackaxiom-link` was a one-day stopgap (2026-12-01) that joined the engines by calling their Rust APIs directly,
because NEXUS's joining layers were specified and not built. Everything the suite needed moved to the home the
specifications give it — the composition (`nexus::compose::Composition`), the provider contract and the per-engine
adapter modules, the host session (`blackaxiom-host`), and the vocabulary's `performs` mapping and identity map in
SCRIBE's symbol file — and the game's thin layer went with it. On 2026-12-05 the live Corvasse game runs on
`BlackAxiomSession` (its repository's branch `blackaxiom-session`: the symbol patch applied, the autoload routed to
`session_world.gd`, `commission_world="session"`, the regenerated bundle, parity session vs living 45 = 45 over
20 seeds), `BlackAxiomLiving`, `BlackAxiomSettlement` and the `settlement` feature are removed from
blackaxiom-godot (godot `b7914a1`), and `blackaxiom-link` is deleted from the vision worktrees. What retired with
it: the promotion rules, the action template, `resolve_priority` and the belief-copy rule (released from D4 by the
owner, 2026-12-04) and the legacy paths nothing else used. The historical table of its 48 behaviours and where each
one went is `audit/link-hosts.json`; the owner's rulings are under Decisions of the project owner. The main tree
still carries the old crate until Bill lands `vision`.
## Decisions of the project owner (2026-12-02)

Each decision records the ruling, the road not taken and its consequences, and what would make the suite revisit it.
The tasks are `tw project:blackaxiom +vision +decide`.

| Decision | Ruling | The road not taken | Re-evaluate when |
|---|---|---|---|
| **D1** Where ANIMUS's reference utility and GOAP planner live | **(a)** ANIMUS carries its own reference utility evaluator and GOAP planner, as ANIMUS 9.2, 10.2 and addendum A6 say. ANIMUS stops linking ORACLE. The decision point (`animus::decision`) stays in front of both. | (b) ANIMUS keeps only the decision point; GOAP plugs in from ORACLE through an optional adapter. Consequences not taken: ANIMUS alone could not plan; its planning tests would move out; the Corvasse host would have to load ORACLE. Cost accepted: two plan searches in the suite. | A second planner proves a maintenance burden, or a host wants one planner for every subject. |
| **D2** Where the per-engine adapters of NEXUS 12 live | **(a)** Each engine speaks NEXUS's contract in a module that links only NEXUS (`edict::PhaseView`/`CollectorHook`, `animus::NexusWorld`, `omen::ProviderView`); NEXUS has the composition over the traits. NEXUS §2 still describes separate packages. The specification edit belongs to the owner. | (b) A separate optional adapter crate per engine (the letter of NEXUS 2). Consequence not taken: four more crates with the same code. The move is mechanical if wanted later. | A host needs an adapter for an engine it cannot rebuild. |
| **D3** Which specified-and-not-built gaps are in scope for condition 8 | **(a)** The 18 rows on the page and whatever the nine conditions need. The rest stay in the backlog by group with the reason "not necessary for the nine conditions; the owner's ruling": transports and remote deployment; bindings beyond C and plugin loading; benchmarks; debugger, replay and batch tools; most of the EDICT Addendum 01; the ORACLE scheduler and pipelines. **Amended 2026-12-17 (D11): benchmarks and speed budgets are in scope.** | (b) All ~250 gaps in scope. Consequence not taken: condition 8 open for a long time. | A game or a host needs a group. |
| **D4** The machinery that broke the old rule 3 | **Withdrawn 2026-12-17 (D11).** Was: keep it frozen, not extended, not removed, no new part depending on it. Nothing is frozen now. | | |
| **D5** The 32 capabilities that come down to choosing or scoring | **Amended 2026-12-17 (D11).** The decision points stay: the host or a decision provider can answer each one, with a fixed-order default. "No formula" is withdrawn: where a specification defines a selection condition, a ranking or a score, the engine may carry it as the reference answer behind the same decision point, and may ask in bulk. | A formula or a policy language that no specification asks for. | A capability needs a form no specification defines. |
| **D6** Shared vocabulary questions | As recommended: keep the `core:` names with true owners `edict:core`/`omen:core`; one predicate symbol for a fact and a belief; keep unqualified built-in names; needs and preferences are attributes of the actor's entity type, archetypes are not shared; the actor's action is the shared action symbol and its definition names the world action that carries it out; attribute ids are bare keys with an optional `of` list. | Renaming built-ins (changes saved data and the game); a second symbol kind for beliefs. | A clash in the `core:` namespace, or a saved-data migration. |
| **D7** Reference scenarios in engine crates | Keep them as neutral reference content; do not add to them. | Remove them from the engines. | A scenario grows game-specific content. |
| **D8** Document disagreements found by the audit | They stand as reported. Where the documents are already aligned, the aligned reading applies and rules: a specification over ARCHITECTURE.md, a README and the code. No separate rulings. **Amended 2026-12-17 (D11): "rule 3 over a specification" is withdrawn; the owner's decisions govern where they speak, the latest first.** | A ruling per disagreement now. | A phase reaches a disagreement that the aligned reading does not settle. |
| **D9** The BA-CAR-001 list in full (Bill, 2026-12-06: "100% the gap list - i need it done") | **(a)** Every exit criterion of every item of `blackaxiom-gap-correction-and-exit-criteria.md` is in scope, with the demonstrations SYS-01 to SYS-10. Where an item conflicts with D1 (a), D3 (a), D4 (a) or D5, this later ruling governs for that item: AN-04.T2, AN-05 and AN-06 take road (b) of D1 through an adapter outside the engines; the groups of D3 (a) that the list names are pulled forward; the frozen pieces the list needs are unfrozen for that work (the planner's heuristic, typed predicates, a provider model, a policy or a formula where a criterion needs it), built as the smallest that meets the criterion. The three rules of AGENTS.md stand without exception: every part stays optional and replaceable, one name for one thing, and nothing is built that a game engine does (rule 3 is since restated by D11). Records and plan: `audit/ba-car-001/`. | Leaving the rulings as they were and closing the items as not applicable. | Only if the owner withdraws it. |
| **D11** Constraints follow from what the systems are for (Bill, 2026-12-17) | Rule 3 is narrowed to the owner's own words: no competing with the game engine, and content is not code. It no longer holds back what a specification asks for. D4 is withdrawn. D5's "no formula" is withdrawn and its decision points stay. Benchmarks and speed budgets are in scope. "Rule 3 over a specification" is withdrawn. Rules 1 and 2 are unchanged. | Leaving the freezes in place and narrowing them one piece at a time. Not taken because the freezes were blocking the indexes and the declared forms that size and speed need. | The owner corrects this record, or a restated rule lets a scripting language grow in content. |

**D11, constraints follow from what the systems are for (Bill, 2026-12-17).** The owner's words: the suite is "a set of
external libs to help implement things like simulations, game ai and conditional narrative machinery that all use common
symbols so giving game builders a way to build declaratively to get large dynamic and FAST game mechanics/content". Of the
blockers in these documents: "that was written before I had performance or other behaviors understood", "we put a guardrail
in a place that maybe was inappropriate given the goals", and the instruction: "look at the intent of the systems to help
inform the direction and remove premature/confounding constraints from docs and things."

This record was written by the agent that made the edits, from that instruction and from the purpose and objectives
sections of the specifications. The owner has not yet read its wording and may correct it.

- What it changes: rule 3 as narrowed above; D4 withdrawn; D5 and D3 (a) and D8 amended as their rows say. A constant in
  the code (a search limit, a retention count, an order of iteration) is not a ruling and never was.
- What it does not change: rules 1 and 2; that no engine reads another's state, links its crate or links a host; that
  nothing requires ORACLE; the same results on every machine; history and causes kept; hidden things kept hidden.
- D10 is the approval of the BA-CAR-001 budgets (2026-12-10, `audit/ba-car-001/BUDGETS.md`). Those budgets are 1.5 times
  what was measured on 2026-12-06, and the owner noted then that they are "not targets derived from a frame budget".
  They guard against getting slower. They do not say what fast is, and meeting them is not evidence of being fast. No
  target has been set yet.
- What it does not do: it lifts prohibitions and orders nothing built. What is built, and when, is ordinary scope: the
  specifications, the release lists, and the performance work (`PERFORMANCE-AUDIT.md`,
  `RESEARCH-STRUCTURES-AND-TRAVERSAL.md` section 7 in the workspace folder).

**D9, the gap-correction list in full (Bill, 2026-12-06).** The owner asked for BA-CAR-001 to be done in full. The first pass closed the
defects and put fifteen questions to him; twelve were withdrawn on reread as answered by a specification or a ruling, and the
three that remained are answered by this ruling: the frozen decision machinery is extended where a criterion asks it (AN-04.T2,
AN-05, AN-06), the ORACLE planner's heuristic is corrected, every authoring form is in scope, and the D3 (a) groups the list names
are pulled forward. Rules 1 and 2 are not touched: an engine still never links, calls or reads another engine, and a host can still
fill any slot; the ORACLE adapters live outside the engines.

**F5, the proofs' order (Bill, 2026-12-04: "do it").** NEXUS §11 routes a narrative request for the next permitted world boundary;
the composition does, and link executed it in the same tick. The proof scenarios that were written against link's order move
to the specified one: alife `run:brawl`'s two `core:deactivate_individual` steps from tick 5 to 4 (the hold is probed while it
is still on), and the Corvasse campaign expectations by one tick (the first hanging lands at tick 3). No tolerance changes;
every check keeps its meaning.

**`each_tick`'s window (Bill, 2026-12-04: "link was a stopgap, it should not taint our work").** A proof that recurs
states the first tick it reads (`from`); the default is unchanged, so no other proof moves. The Corvasse campaign
proofs read from tick 3, the first week the specified order gives a hanging. A rule of a game that assumed a narrative
effect in the same tick as its trigger (link's order) moves one tick or is made robust to that latency; the
composition's order stays (NEXUS §11: a request that observes tick T lands at T+1).

**Bill's working rule of 2026-12-02** (tw 553), which governs everything from the host proofs on: "Godot and any game
are implementors of these engines, NOT the other way round. Keep the split clean." Applied: no engine, NEXUS, SCRIBE
or link source names a host; a host fills a slot by implementing a NEXUS contract and the composition drives it like any
engine; the engines are optional modules behind build features in the host library; proofs 6a to 6c are built that way
round; `scribe bundle` and its `bindings` are a stopgap for link until the game composes itself from the exports.

**D4, blackaxiom-link only (Bill, 2026-12-04): "You can't be blocked by changes to a thing that shouldn't exist."** The four
frozen pieces in `blackaxiom-link` are released from D4 (a): they are not extended, and they go with link. Their
replacements are the ones the session already runs on: promotion as a host question with a fixed-order default, an
action's `performs` from the vocabulary, the composition's routing of narrative requests, and no belief copy (beliefs are
the world's). SCRIBE's living runs move onto the composition on them; link is deleted once the game has moved. Every
other frozen piece on the list above stays frozen as D4 (a) says. (No longer: D11 withdrew D4 on 2026-12-17.)

**D6 follow-up, `topology.*` (Bill, 2026-12-04: "it would seem that EDICT would know about and describe world facts" — "FIX IT").**
The six `topology.*` capability names of ANIMUS 6.4 (locations, connectivity, route, proximity, conditions, opportunities)
are the world's, not agency's: the world knows and describes its facts. Their owner in the registry is `edict:topology`;
EDICT publishes them in its built-in vocabulary (edict `cfbaac6`), and ANIMUS's reference world republishes them and owns
none (animus `110220b`). A world advertises which kinds it serves (ANIMUS's `WorldProvider::topology`; a host world
through its provider capabilities, as data). EDICT serves none through the contract yet — it answers no location or route
query — so it advertises none; answering them is recorded as a task. The road not taken: NEXUS owning the names as
contract vocabulary (the `public`/`witnessed` precedent), refused because the kinds describe the world's content, not the
contract's rules. The strings are unchanged, so no saved data or game content moves.

## For people and agents changing these repositories

Before proposing or building anything:

1. Read the specification and addendum of each package involved, in full.
2. Decompose the requirement as above and name the responsible part for each piece.
3. Say which of the four questions the gap is in. A missing form in SCRIBE or a missing binding in a host is not a
   missing engine capability. "Specified and not built" is not a missing design.
4. Check the three rules:
   - Would it still work with another part absent, or with the game's own code in that slot?
   - Does it use the shared names, or does it add a second name or a second copy?
   - Is it declared content in a typed form, or has it become code? Does a specification ask for it?
5. Propose new machinery only for a piece that no specification covers, and show the need from a game or a
   measurement.

Keep the boundaries:

- No engine reads another engine's state, calls its API or links its crate.
- No engine links to a host.
- Nothing requires ORACLE.
- Cross-engine work belongs to NEXUS, through the provider contract and the shared vocabulary. It does not belong
  in `blackaxiom-link` or in a host binding.
- A game's content never goes into an engine.

If you find that this page, a specification, the code and the rules disagree, say so in your report. Do not pick
one silently.
