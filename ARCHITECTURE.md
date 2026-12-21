# BlackAxiom architecture: what the suite is, and who is responsible for what

This page is a summary. The specifications are the authority. Read this page, then read, start to finish, the
specification and addendum of every package you will change ([the list is below](#the-documents)). Where this page
and a specification disagree, the specification governs: say so, and correct this page.

This page lives in NEXUS because NEXUS is the glue between the other packages.

## What the suite is for

A set of libraries a game links to get simulation, game AI and conditional narrative, all speaking one set of
symbols, so that a game builder can declare content and get mechanics that are large, dynamic and fast. Speed and
size are part of the product.

## What the suite is

| Part | What it is |
|---|---|
| **EDICT** | Engine. Authoritative state and the changes permitted to it: the world, its facts and its structures. |
| **ANIMUS** | Engine. Persistent agency: what an actor believes, needs, wants, plans and is doing. |
| **OMEN** | Engine. Conditional developments: the narrative scaffolding laid over the other two. |
| **NEXUS** | The glue, and only the glue: the shared label space, the message API, the hook and handle contract, who owns which state, tick coordination, checkpoints. No simulation logic. |
| **SCRIBE** | The authoring tool. It follows the engines. |
| **ORACLE** | Optional. A contract for decision code and a library of decision algorithms. A host with a game engine can decide in its own code and use none of it. |

These folders are **not** the architecture. Do not copy their shape, and do not put cross-engine design in them:

| Folder | What it is |
|---|---|
| `blackaxiom-link` | An obsolete stopgap that called the engines' Rust APIs directly. |
| `blackaxiom-godot`, `blackaxiom-game` | Scratch hosts. They show one way a host can use the suite. |
| `blackaxiom-settlement` | A test composition of all the packages. |

## How it is built

- **Shared between engines:** a label space (a number for every declared name, the same in every engine that loaded
  the same content), a message-passing API, and common hooks and handles. Nothing else.
- **Local to each engine:** everything else, laid out and optimised for that engine's job, compiled from the
  declared content at load.
  - The structure is known at compile time: every fact kind, condition, action, rule and story is declared, so the
    dependency graph is built once. Play adds rows to tables whose shape is already fixed.
  - Data lives in tables. A reference is a row number.
  - Conditions are compiled to instructions over slots.
  - Watchers are keyed on what is written. Reacting to a change is a key lookup, never a scan.
  - Behaviour is layered state machines (an actor's loop, a story node), driven by watched keys and one queue of due
    work.
  - Planning is per actor and bounded by its archetype: which predicates it can believe, which actions serve which
    goals, and which slots each action reads and writes are worked out at load.
- **The engines are not one data structure.** A generic container is never an engine's storage. Text and JSON exist
  only at the edges: loading, saving, the state hash, and messages a game's script reads.

## Three rules

### 1. Every part is optional and replaceable

A project uses the parts it needs. Any slot can be filled by a BlackAxiom part or by the host's own code, and the
rest must not be able to tell the difference.

| Slot | BlackAxiom part | Or |
|---|---|---|
| World state and its rules | EDICT | The game's own world code, or an external service |
| Agency | ANIMUS | The game's own AI |
| Choosing | ANIMUS's reference utility and planning stages, or an ORACLE algorithm | The game's own decision code |
| Narrative structure | OMEN | The game's own code reading the same content |
| The clock | The host, or a designated clock | |
| Carrying out an action | An abstract executor | The host |
| Showing it, taking input | | The host |

What the specifications require:

- NEXUS §1: "Enable any subset of the engines to operate in the same process or in separate processes. Enable an
  external world simulation, decision system, clock, physical executor, or presentation system to replace the
  corresponding reference implementation."
- NEXUS ARC-001: "No engine shall link to another engine to implement its core functions." ARC-005: an external
  provider implements the same contracts as an internal one. Tests I-01 and I-02.
- EDICT ED-A001, ANIMUS AN-A001 and ARC-002, OMEN §3 and AT-44: each engine runs with the others absent.
- ORACLE DEC-002: "A host shall be able to use its own decision code without linking to an algorithm library."

Consequences:

- Nothing may hard-require another part. One engine does not call another's API, read its state or link its crate.
- Exported content must be data that a game's own code could read in a part's place, with the same symbols and
  messages as everything else.

### 2. One shared vocabulary

- A noun, fact, relationship, action or event has one name and one definition, used by the world, the actors, the
  narrative and the game. A second name or a second copy is a defect.
- The vocabulary is a NEXUS concern. NEXUS §15: "The registry shall expose action signatures, result schemas,
  predicate signatures, entity types, units, resource types, observer policies, and procedural transition schemas.
  Cross-reference validation shall use exported schemas, not engine-private records."

### 3. No competing machinery, and content is not code

Do not build what a game engine already does: scripting, behaviour trees, pathfinding, animation, moment-to-moment
behaviour.

- Content says what exists, what is true and what may change, in the typed forms the specifications define:
  conditions, comparisons, variables over declared types, derived values, weights. One declaration that serves every
  entity it fits is declaring, not programming.
- Content is never arbitrary code. EDICT §16.1: "Do not evaluate arbitrary content strings as executable source
  code." OMEN §28: "Declarative content shall not execute arbitrary code."
- What a specification asks for is to be built, and built fast. Each engine does its whole job alone, with no game
  engine present. Each piece of reference machinery sits behind an interface a host can answer in its place.
- EDICT's effect programs (addendum E5.1), with branches, bounded loops and local variables, come close to a
  scripting language. Build the least a game needs there.

## Who owns which state

One owner for each kind of state; everyone else holds a projection and asks the owner to change it (NEXUS §7,
AUTH-001 and AUTH-002). "The world" means whoever fills the world slot.

| State | Owner |
|---|---|
| Entities, places, institutions, memberships, offices, resources, world facts, the event history | The world |
| Relationships between entities | The world (ANIMUS addendum A8) |
| Capabilities that decide whether an action is allowed | The world (A8) |
| Persistent beliefs and goals | The world, with authorised updates from ANIMUS, in the integrated profile (NEXUS §7); ANIMUS when it runs alone (addendum A3) |
| Motivation, working memory, plans, the activity in progress | ANIMUS |
| Graph instances, role bindings, assertions, obligations, what the audience has been shown | OMEN |
| Physical position and motion | The host, or whichever provider is configured |
| Logical time | One designated clock |

A project that fills a slot differently registers its own map, still with one owner for each kind of state. ANIMUS
addendum AN-A005: "Domain rules must remain under the configured world authority. The kernel must not duplicate those
rules as authoritative effects."

## Responsibilities

| Package | Responsible for | Not responsible for |
|---|---|---|
| **EDICT** | Authoritative state, and which changes to it are permitted. The domain can be physical, social, economic, procedural or abstract. | Deciding what an actor wants. Judging what a development means. Drawing, animating or moving anything. |
| **ANIMUS** | Persistent agency: what an actor believes, needs, wants, plans and is doing, whatever the environment looks like and however its actions are carried out. | Owning the truth about the world. Carrying out an action. Being the only way to decide (addendum AN-A002). |
| **OMEN** | Conditional developments: what may happen, when it becomes eligible, what it obliges, and how it resolves. | Changing world state itself (it asks through its outbox). Choosing for actors. |
| **NEXUS** | Labels, values, messages, the provider contract, the hook and handle contract, the map of who owns what, tick coordination and checkpoints. | Any simulation logic, the meaning of another engine's content, and any engine's storage. |
| **ORACLE** | Optional decision algorithms and the contract for decision providers. | Any state. Being required. |
| **SCRIBE** | Authoring, validating and analysing content. | Run-time behaviour. What it exports is used without it. |
| **Host** (a game, a tool, a service) | Representation, input and the physical carrying-out of actions; any slot it chooses to fill itself. | Deciding an outcome that another part owns in that project. |

Godot and any game are implementors of these engines, not the other way round. No engine, NEXUS or SCRIBE source names
a host.

## Names in the specifications

| Specification title | Name in its text | Package |
|---|---|---|
| Persistent World Simulation Engine | PWSE | EDICT |
| A-Life Middleware Engine | A-Life | ANIMUS |
| Conditional Narrative Graph Engine | CNG | OMEN |
| Simulation Integration SDK | the SDK, the coordinator | NEXUS |
| Decision Provider SDK | the Decision SDK | ORACLE |
| Conditional Narrative Graph Authoring Studio | the studio, `cng` | SCRIBE |

### The documents

| Package | Read |
|---|---|
| NEXUS | `blackaxiom-nexus/SPECIFICATION.md` |
| EDICT | `blackaxiom-edict/SPECIFICATION.md`, `blackaxiom-edict/edict_addendum_01.md` |
| ANIMUS | `blackaxiom-animus/SPECIFICATION.md`, `blackaxiom-animus/animus_addendum_01.md` |
| OMEN | `blackaxiom-omen/SPECIFICATION.md` |
| ORACLE | `blackaxiom-oracle/SPECIFICATION.md` |
| SCRIBE | `blackaxiom-scribe/SPECIFICATION.md`, `blackaxiom-scribe/AUTHORING_GUIDANCE.md` |

## Do not read an engine by its examples

The examples in these repositories are mostly about stock, trade, settlements and inquiries. That is what was
convenient to test, not the limit of the machinery.

| Easy misreading | What it is |
|---|---|
| EDICT is a society simulator | EDICT is authoritative state and its permitted transformations. A door, a parliament, a tannery and a deck of cards differ in their definitions, not in the engine they need. |
| ANIMUS is NPC AI | ANIMUS is persistent agency inside whatever environment a provider describes: a graph, a grid, continuous space, or no space at all. |
| OMEN is a quest engine | OMEN evaluates and resolves conditional developments. A quest is one use. |
| The code shows the design | The code is behind the specifications and departs from them. Read the specification. |

## Decompose a requirement

Do not search for a feature called "warehouse" or "door". Split the requirement into what must be true:

| Part of the requirement | Responsible |
|---|---|
| Name the thing, so that every part can refer to it | The shared vocabulary (NEXUS) |
| Represent the thing, define its condition, govern how it may change | The world (EDICT) |
| Notice an opportunity to act | Agency (ANIMUS) |
| Choose an action | Agency, by its reference stages, an ORACLE algorithm or the host's own decision code |
| Carry out the action and confirm the result | An executor (the host, or an abstract one), reported to agency and committed by the world |
| Recognise that something significant has happened | OMEN |
| Show it, and take input | The host |

Most of what looks missing is specified and not built. Look in the specification first.

## Where the code departs from this design

- NEXUS supplies labels, typed messages and hook keys. Some providers still project messages through
  text at the boundaries between parts. A provider that cannot report every change forces its consumers
  to invalidate all dependencies for that query.
- ANIMUS compiles profile programs, fixed belief slots, sensor routes and bound plan steps. Observation
  queues carry labels. Dynamic subjects need keyed lookup. Parts of the intent, actor and journal records
  and some world projections still carry text.
- EDICT compiles rule programs and keeps declared entity attributes in columns per type. Legacy attributes
  use label-sorted pairs. Some mutations still materialise whole records. Some stabilization conditions
  still enumerate matching entities at the boundary.
- OMEN compiles node conditions, outcomes and triggers. Its scheduler reads graph rows. Deferred reasons,
  selection traces and trigger deduplication use local tables. Some transitions still write a text record
  and rebuild the row. Volatile predicates still poll when changes or due times cannot be determined.
- The implementation gaps are tracked with `tw project:blackaxiom +structures` and
  `tw project:blackaxiom +vision`. See `verify/scribe-constraints.md` in the workspace for authoring limits.

## Rulings of the project owner

| | Ruling |
|---|---|
| **D1** | ANIMUS carries its own reference utility evaluator and planner (ANIMUS 9.2, 10.2, addendum A6) and does not link ORACLE. The decision point stays in front of both. |
| **D2** | Each engine speaks NEXUS's contract in a module that links only NEXUS. NEXUS holds the composition over the traits. |
| **D5** | Choosing and scoring go through decision points that the host or a decision provider can answer, with a fixed-order default. Where a specification defines a selection condition, a ranking or a score, the engine carries it as the reference answer behind the same decision point, and may ask in bulk. |
| **D6** | The `core:` names keep their owners (`edict:core`, `omen:core`); one predicate symbol serves a fact and a belief; needs and preferences are attributes of the actor's entity type; archetypes are not shared; an actor's action is the shared action symbol, and its definition names the world action that carries it out. The `topology.*` names are the world's (`edict:topology`). |
| **D7** | Reference scenarios in engine crates are neutral reference content. Do not add to them. |
| **D8** | A specification governs over this page, a README and the code. The owner's rulings govern where they speak, the latest first. |
| **D10** | The recorded speed budgets guard against getting slower. They are not targets. |
| **F5** | A request that observes tick T lands at T+1 (NEXUS §11). |

A constant in the code (a search limit, a retention count, an order of iteration) is not a ruling.

## Boundaries

- No engine reads another engine's state, calls its API or links its crate.
- No engine links to a host.
- Nothing requires ORACLE.
- Cross-engine work belongs to NEXUS, through the provider contract and the shared vocabulary, not to
  `blackaxiom-link` or a host binding.
- A game's content never goes into an engine.

### Optional discovery

NEXUS defines the association contract in Specification §25. SIGIL supplies a replaceable catalog over existing
references and the shared vocabulary. SCRIBE can author its inputs. A host can also supply discovery directly
or omit it. The host resolves returned references and asks the appropriate authority whether an action can
proceed. No engine depends on SIGIL or treats a match as a change to the world.
