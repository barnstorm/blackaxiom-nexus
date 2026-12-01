# BlackAxiom architecture: who is responsible for what

BlackAxiom is a set of engines that are meant to be used together. Each engine is described by what it is
**responsible for**, not by the examples it ships with. Read this page before deciding that something is
missing: most requirements are covered by combining what already exists.

This page lives in NEXUS because NEXUS is the one package every other package depends on.

## What it adds up to

Used together, the packages are three things at once:

| | What it means | Where it comes from |
|---|---|---|
| **A nemesis-like system** | Actors and their standing persist and are changed by what actually happened: who did what to whom is recorded, remembered and acted on later. | EDICT's event history and directional relationships; ANIMUS beliefs and memory |
| **Artificial life** | Actors keep living whether or not anyone is watching: needs build, goals are chosen, plans are made and carried out, at whatever level of detail is affordable. | ANIMUS (with ORACLE), acting on EDICT state |
| **Narrative scaffolding** | Structure laid over that activity: what must eventually happen, what may not, and what has to be closed once opened. | OMEN |

The point of the third is to constrain the first two. Emergent behaviour is free to vary, and the scaffolding
keeps it within what the larger system needs to achieve. Dynamism without the scaffolding drifts; scaffolding
without the dynamism is a script.

**Use the kit.** Each package works on its own, and a project can adopt one without the others: narrative
structure alone, a world alone, actors alone. That is supported and tested. But the value described above only
exists when they run together, because each one supplies what the others lack. Treat a single package as a way
in, and the combination as the product.

In a game that reads as rivals who remember, a world that carries on, and a story that still lands. The same
arrangement fits any system where independent actors must be left to act but the whole has goals to meet.

## Responsibilities

| Package | Responsible for | Not responsible for |
|---|---|---|
| **EDICT** | Authoritative state, and which changes to it are permitted. The domain can be physical, social, economic, procedural or abstract. | Deciding what an actor wants. Judging what a development means. Drawing, animating or moving anything. |
| **ANIMUS** | Persistent agency: what an actor believes, needs, wants, plans and is doing, whatever the environment looks like and however its actions are carried out. | Owning the truth about the world (it holds beliefs, and asks a provider for facts). Carrying out an action (an executor does that and reports the result). |
| **OMEN** | Conditional developments: what may happen, when it becomes eligible, what it obliges, and how it resolves, evaluated against a changing state. | Changing world state itself (it asks for actions and disclosures through its outbox). Choosing for actors. |
| **ORACLE** | Decision algorithms and the contract for decision providers (utility, GOAP, HTN, search, and others). | Any state. It is called by ANIMUS, EDICT or a host and keeps nothing authoritative. |
| **NEXUS** | The shared protocol: identifiers, values, messages, the provider contract, tick coordination and checkpoints. | Any simulation logic. |
| **SCRIBE** | Authoring, validating and analysing the content these engines run. | Run-time behaviour. A package it exports loads with the engine alone. |
| **Host** (a game, a tool, a service; here `blackaxiom-godot` and `blackaxiom-game`) | Representation, input and the physical carrying-out of actions, where an engine hands those over. | Deciding outcomes that an engine owns. |

Dependencies point one way. EDICT, OMEN and ORACLE depend only on NEXUS. ANIMUS depends on NEXUS and ORACLE.
No engine links to another engine's state or to a host.

## Do not read an engine by its examples

The examples in these repositories are mostly about stock, trade, settlements and inquiries. That is what was
convenient to test, not the limit of the machinery.

| Easy misreading | What it is |
|---|---|
| EDICT is a society simulator | EDICT is authoritative state and its permitted transformations. A door, a parliament, a tannery and a deck of cards differ in their definitions, relationships, operations and rules, not in the engine they need. |
| ANIMUS is NPC AI | ANIMUS is persistent agency inside whatever environment a provider describes: a graph, a grid, continuous space, or no space at all. |
| OMEN is a quest engine | OMEN evaluates and resolves conditional developments. A quest is one use. |
| There is no environment engine | The environment is state (EDICT), seen through a provider (ANIMUS) and represented by the host. |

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
| Represent the thing | EDICT |
| Define its condition | EDICT |
| Govern how it may change | EDICT |
| Notice an opportunity to act | ANIMUS |
| Choose an action | ANIMUS (using ORACLE) |
| Carry out the action and confirm the result | Executor (host or abstract), reported to ANIMUS and committed by EDICT |
| Recognise that something significant has happened | OMEN |
| Show it, and take input | Host |

Example, a working warehouse: goods are a resource held in an account (EDICT); a full shelf is a capacity rule
(EDICT); a worker believes the shelf is low and wants it stocked (ANIMUS); the worker carries a crate, which the
host animates and then reports as done (executor); the transfer is committed (EDICT); a shortage that lasts too
long opens an obligation (OMEN).

## Four different questions

"Is it supported?" is four questions. A "no" to one says nothing about the others.

| Question | Where the answer is |
|---|---|
| Does the architecture allow it? | Each engine's `SPECIFICATION.md` and addendum |
| Does the run-time do it? | The engine's source and tests; the "Implemented" section of its README |
| Can SCRIBE author it? | `blackaxiom-scribe/README.md`, "Not covered yet" |
| Does the Godot host show it? | `blackaxiom-godot/README.md` |

Known gaps between the levels, as of 2026-12-01 (branch `alife` of each package):

- **Specified in ANIMUS, with no authoring form in SCRIBE:** inference rules, routines and activities. SCRIBE
  authors needs, goals, actions (with what they are aimed at), archetypes, actors, fading beliefs, collectives,
  promotions and the level-of-detail policy.
- **ANIMUS environment concepts.** Affordances are sensor rules over what a place offers
  (`animus::affordance_perception`); executors are chosen by the fidelity policy or claimed by a host. Hazards,
  access rules and provider-independent space are specified and not built. Check the source before assuming more.
- **EDICT beyond what SCRIBE has forms for:** society commands (places, individuals, institutions) are editable only
  as JSON; Addendum 01 features (collections, procedures, stabilisation and others) have no forms. Work a place
  offers, holds, witnessed events and report templates have forms.
- **The Godot extension** has `BlackAxiomLiving`, which runs any bundle from `scribe bundle` (world, actors and
  narrative, through `link::living`), including claiming and releasing an actor, the identity map, news and outcome
  telemetry. It compiles against the Godot 4.7 API and has not yet been run in Godot 4.7.
- **A reference scenario** across EDICT, ANIMUS and OMEN is `blackaxiom-scribe/examples/alife`: a market and a yard,
  with work on offer, a watch that takes orders, a brawl that only those present know of, and a host that plays
  one actor. It is a set of proof runs, not a physical space with doors and rooms.
- **Artificial life compared with S.T.A.L.K.E.R.'s A-Life:** [A_LIFE_REVIEW.md](A_LIFE_REVIEW.md).
  - The review found eight gaps, most of them joins between engines: choosing and handing over fidelity, places
    that offer work, collectives that pick targets, belief decay, calibration, witnesses and news, entity holds,
    and promoting a stranger to an actor.
  - All eight are built. The page says, per gap and by the four questions above, what is there, which tests prove
    it, and what is still missing.

## For people and agents changing these repositories

Before proposing a new engine, module or subsystem:

1. Decompose the requirement as above and name the responsible package for each part.
2. Read that package's specification, not only its README.
3. Say which of the four questions the gap is in. A missing form in SCRIBE or a missing binding in Godot is not a
   missing engine capability.
4. Propose new machinery only for a part that no package is responsible for.

Keep the boundaries: no engine reads another engine's state directly, and no engine links to a host.
