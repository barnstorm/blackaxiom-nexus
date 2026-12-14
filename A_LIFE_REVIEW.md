# A-Life review: what S.T.A.L.K.E.R. teaches, and what BlackAxiom does about it

Status, 2026-12-01: the review found eight gaps; all eight are now built on the branch `alife` of each package, with
the limits listed under each gap and in section 5. Tasks: Taskwarrior, project:blackaxiom, tag `+alife`.

GSC Game World's A-Life (S.T.A.L.K.E.R.: Shadow of Chernobyl, 2007; Clear Sky; Call of Pripyat) is the best-known
attempt at what BlackAxiom calls artificial life: actors who keep living whether or not anyone is watching. This page
does three things:
1. sets out how that system was built, from the developers' own account and the engine source;
2. maps each part onto the BlackAxiom package responsible for it, under the rules in [ARCHITECTURE.md](ARCHITECTURE.md);
3. lists the gaps the review found and what was built for each, separating the four questions: specified,
   run-time, SCRIBE, Godot.

No gap called for a new engine. Most of what S.T.A.L.K.E.R. did was already **specified**, usually more generally.
The shortfall was in the run-time, and above all in the joins between engines, which is why this page lives in NEXUS.

## 1. How S.T.A.L.K.E.R.'s A-Life works

**Sources:**
- Dmitriy Iassenev's 2008 interview, "Inside the AI of S.T.A.L.K.E.R." (Game Developer / AIGameDev highlights).
- The X-Ray engine source as published in OpenXRay: `alife_switch_manager`, `alife_combat_manager.cpp`,
  `action_planner_inline.h`, `stalker_decision_space.h` and `xrAICore/Components/problem_solver_inline.h`.
- A Call of Pripyat modding guide, for the simulation board.

Claims made only in secondary write-ups are marked as such.

| Layer | What it did |
|---|---|
| **Two levels of detail** | Every character always exists, either **online** (fully detailed) or **offline** (no animation, sound, inventory handling or smooth paths, but still moving on a global navigation graph). Iassenev calls offline "the LoD of online". About 150 m around the player is online, set per level; everything else, including all other levels, is offline. A switch manager moves characters across, and the server object persists (`remove_online` saves children and turns the character into a server object; `add_online` respawns from it). |
| **Offline outcomes** | Offline encounters were resolved "based on a formula and the random factor": flee, die, not notice, avoid. In the published source this code is commented out. It shows detection probability, victory probability against a retreat threshold, shots per round, hit chance and damage times immunity. |
| **News** | A character who saw an event, or its consequences, produced news. That is how off-screen life reached the player. |
| **Per-NPC planning** | GOAP, in Iassenev's words and in the source. `CActionPlanner` searches world states. Evaluators compute properties lazily, operators carry preconditions, effects and weight, and the heuristic counts unmet goal properties. It re-solves each update but keeps the cached plan while no evaluator value has changed. It runs only the first action, with an **inertia time** against flip-flopping. A stalker has about 76 world properties and 95 operators. **Planners nest:** the Death, ALife, Combat, Anomaly and Danger planners are operators of the top level. |
| **Places that give work** | Dealer-issued quests were replaced by **smart terrains**: areas that own jobs. A character takes a task from a terrain, walks there, then the terrain directs it for a while by job priority. Faction bases, campfires and migration between levels came out of this. |
| **Squad targeting (Call of Pripyat)** | A simulation board gathers candidate terrains for a squad, filters them by each terrain's precondition (including its population cap), and scores the rest (`evaluate_prior`). The terrain gives the squad jobs when it arrives. |
| **Fencing the plot** | NPCs essential to the story were kept static until their questline ended. |
| **Scope** | Needs (food, sleep) were wanted, but smart-terrain jobs stood in for them. Team AI was "imitation". Designers reined in the original simulation for the player's sake. The "players were constantly outsmarted" anecdote is secondary, not verified. |
| **Lessons** (Iassenev) | Prototype before building. Build a debug view for every layer (paths, visibility, cover, a per-character screen of all layers, pause and time scale). Give designers tools, not scripts. |
| **The counter-example** | S.T.A.L.K.E.R. 2's "A-Life 2.0" shipped as NPCs spawned near the player rather than persisting. Players called it a spawner, and GSC acknowledged it was not working. Persistence was the part that mattered. |

## 2. The same parts in BlackAxiom

| S.T.A.L.K.E.R. part | Responsible | Specified in | Run-time today |
|---|---|---|---|
| Persistent characters | EDICT (the individual) + ANIMUS (the agent) | EDICT society; ANIMUS §7 | Yes |
| Online/offline levels of detail | ANIMUS (profile and transition), the link (claim and release), host (embodied execution) | ANIMUS §12 (Embodied, Individual, Event-based, Aggregate; selection inputs; 9-step transition); NEXUS §13 | Yes: G1. Aggregate cohorts are still contracted and expanded by hand |
| Offline outcome by formula | ANIMUS abstract executor, or EDICT rules with seeded random streams | ANIMUS §14.4, including **calibration against embodied outcomes** | Yes: G5 |
| News from what was witnessed | EDICT (events, witnesses, information channels, reports), ANIMUS (sensors), OMEN (disclosure) | EDICT reports and channels; ANIMUS §8 sensors | Yes: G6 |
| Per-NPC GOAP | ANIMUS with ORACLE | ANIMUS §9–10; ORACLE GOAP | Yes: belief-grounded parameters, commitment ticks, hysteresis, failure cooldowns, intent basis |
| Nested planners (combat takes over) | ANIMUS goal selection, or the host for real-time tactics | ANIMUS §9 (priority classes, interruption); ORACLE HTN | Priority classes yes; nesting not needed while the host owns tactics |
| Smart terrains (places that offer jobs) | EDICT (place, capacity, the work it offers), ANIMUS (discovering and choosing it), collective (assigning it) | EDICT places with capacity and "reserve capacity for a scheduled activity"; ANIMUS §14.3 semantic locations with affordances; §14.2 tasks; A5 collectives | Yes: G2. Place policies are not built |
| Squad targeting board | ANIMUS collective, ORACLE scorer, EDICT caps | ANIMUS A5.2–A5.3; ORACLE | Yes: G3 |
| Memory that fades | ANIMUS beliefs | ANIMUS §8: confidence decay, expiry, bounded episodic memory | Yes: G4 |
| Story NPCs kept safe | OMEN asks; EDICT enforces | OMEN §11.2 (a narrative reservation does **not** protect a world entity; use the provider's reservation) | Yes: G7 |
| Promoting a stranger into a persistent character | EDICT + ANIMUS + the link | ANIMUS §7 lifecycle | Yes: G8 |
| A debug view for every layer | SCRIBE | Authoring guidance | Intent basis and `explain()`; a living run's tick-by-tick account in the studio; no per-layer view (tw 200) |
| Needs | ANIMUS | ANIMUS §9.1 | Yes. S.T.A.L.K.E.R. never shipped these. |

## 3. The eight gaps, and what was built for each

All of this is on the branch `alife` of each package (worktrees under `blackaxiom-alife/`). Nothing below names a
game's content. Each gap states the four questions separately: what the specification asks, what the run-time now
does, what SCRIBE can author, and what the Godot host exposes. "Proof" names the tests.

The example project `blackaxiom-scribe/examples/alife` runs every join through `link::living`, the runtime a game
uses. Its six living runs and its calibration pass from `scribe run examples/alife`.

### G1. Choosing and handing over the level of detail (online/offline)
- **Specified:** ANIMUS §12.1: a profile sets decision frequency, observation detail, executor and retention, and is
  chosen "from observation demand, task significance, external provider constraints, resource budget, and host
  requests", with hysteresis, minimum residence and pins. §12.2 gives the transition procedure. NEXUS §13 gives the
  fidelity transfer.
- **Run-time (ANIMUS, `life.rs`):**
  - A fidelity policy is content: per-profile settings (decision interval, whether the actor hears everything it may
    perceive or only what is addressed to it, executor, room for how many) and ordered rules (minimum demand, minimum
    goal class, archetypes). Hysteresis and minimum residence apply.
  - Each tick the kernel places actors, most watched first, so a budget goes to those who need it most.
  - An actor changes profile only at a safe point (no action under way).
  - The profile is used: an actor decides every `decision_interval` ticks, and an actor at an `addressed` profile
    does not receive broadcast events.
  - A host request outranks the policy until it is withdrawn.
- **Run-time (link):**
  - `Link::claim(actor, executor)`: the actor's lease passes to the host's executor with a new epoch. Every intent
    of that actor then goes to the host, whatever its action is bound to. The world still commits each change, as
    the host's commands.
  - `Link::release(actor, report)`: refused while an intent handed over for the actor has no outcome. The report
    gives the actor's location and what it observed in play; ANIMUS resumes at the policy's profile with a new epoch.
  - A report under a superseded epoch or from another executor is refused and changes nothing.
  - The actor's identity (its individual, its beliefs, OMEN's role bindings) is the same before, during and after.
  - `link::living::Living` has `claim`, `release`, `set_demand` and `fidelity`. All three are in the save's replay
    log, and the tick report lists who changed hands and why.
- **SCRIBE:** the form "Perception and detail" (default profile, hysteresis, residence, the four profiles, the
  rules). Living runs take `claim`, `release` and `demand` steps and a `fidelity` expectation.
- **Godot:** `BlackAxiomLiving.claim`, `release`, `set_demand`, `fidelity`. Compiled; not yet run in Godot 4.7.
- **Proof:** `blackaxiom-animus/tests/life.rs`; `blackaxiom-link/tests/alife.rs`
  (`a_host_claims_an_actor_carries_out_its_actions_and_gives_it_back`); SCRIBE `run:embodied`, which also saves
  mid-claim and carries on from the loaded save.
- **Not built:**
  - The policy can hold an actor at `aggregate`, but nothing contracts actors into a cohort or expands them;
    `AggregateCohort` is still used by hand.
  - The link uses ANIMUS's execution lease and epoch. It does not send NEXUS §13's fidelity transfer message.
  - No host embodies an actor yet, so the contract has been exercised only by SCRIBE's stand-in host.

### G2. Places that offer work (smart terrains)
- **Specified:** EDICT: a place graph with capacity, and "Reserve capacity for a scheduled activity". ANIMUS §14.3: a
  location "exposes affordances, capacity, access rules, hazards"; an agent "discovers available affordances through
  its observations"; "reserve limited-capacity opportunities before execution".
- **Run-time (EDICT):** an offer is a record: a place, a world action and a capacity.
  - `core:offer_work`, `core:set_offer` (open, close, change capacity), `core:take_offer`, `core:leave_offer`.
  - Once any offer exists for an action, the world lets an actor do that action only while it holds a slot.
  - A slot needs the individual to be at the place. It is freed when the individual leaves it, moves away or is
    deactivated.
  - Every offer event carries `remaining` and `available`.
- **Run-time (ANIMUS):** `affordance_perception()` is three ordinary sensor rules: whoever sees an offer event
  believes the offer is `available`, what it `offers` and where it is `at`. An action's target can require further
  beliefs (`also`), with `$location` for where the actor is. Offers are then chosen by ordinary goals and plans.
- **Run-time (link):** an actor with no authored location starts where its individual is, and its location follows
  `individual.arrived`. With `perceive_setup`, actors perceive the world's setup (who is where, what is offered).
  The fed event carries `agents.<field>`, the actor for each payload field that names a bound individual, so a
  sensor can address the one an event is about.
- **OMEN:** opens and closes offers with a world request for `core:set_offer`, like any other request.
- **SCRIBE:** forms "Work on offer" and an action's "Aimed at" (targets with further conditions); the two settings
  "Actors see the world's setup" and "Actors notice work on offer".
- **Godot:** `BlackAxiomLiving.affordances(actor)`.
- **Proof:** `blackaxiom-edict/tests/place_offers.rs`; `blackaxiom-animus/tests/life.rs`;
  `blackaxiom-link/tests/alife.rs` and `tests/narrative.rs` (the narrative closes an offer); SCRIBE `run:market`.
- **Not built:** place policies and access rules; hazards; `modules::assign_tasks` is still not called by the kernel
  (collectives do the assigning, G3).

### G3. A collective that picks targets (the simulation board)
- **Specified:** ANIMUS A5 (collective agents, assignments with nine states, coordination). In ORACLE, scoring is a
  provider algorithm.
- **Run-time (ANIMUS, `life.rs`):** a collective is content.
  - Its members are the active actors in a group. It decides on its leader's beliefs, or pools its members'.
  - A target is any subject believed to have a named kind of belief. Targets are ranked with ORACLE's
    `UtilityEvaluator` over believed numbers and weights.
  - Limits: members per target, orders open at once, required capabilities, a lease after which an order lapses.
  - An assigned member comes to believe `{target}.<assigns> = true`, and false again when the order ends. Its
    ordinary goals and actions use that belief.
  - A member whose own goal has a higher priority class declines, unless the order is compulsory.
  - The leader hears how each order ended as a belief, `{target}.<assigns>_outcome`.
  - It reads beliefs only, never the world. Assignments are saved in the kernel snapshot.
- **Caps are world-side:** a patrol ordered on a wrong belief is refused by the world action's precondition, the
  member's intent fails with the world's code, and the order is reported as failed.
- **SCRIBE:** form "Collective"; an `assignment_count` expectation; `Living::assignments()`.
- **Godot:** `BlackAxiomLiving.assignments()`.
- **Proof:** `blackaxiom-animus/tests/life.rs` (ranking, limits, declining, expiry, snapshot); SCRIBE `run:watch`.
- **Not built:** assignment is greedy by rank, not a matching algorithm; a member's plan to reach a far target is
  whatever its own actions give it.

### G4. Memory that fades
- **Specified:** ANIMUS §8: "confidence decay, expiry, bounded episodic memory".
- **Run-time (ANIMUS):** fading rules are content, per kind of belief and optionally per archetype: confidence lost
  per tick, and the level at or below which the belief is forgotten. A belief with no rule keeps its confidence. A
  plan that rested on a forgotten belief is dropped. (Before this the kernel called the decay step with zero.)
- **Also fixed:** restoring a kernel snapshot did not restore capabilities, memberships, preferences, lifecycle or
  the tick a goal was chosen.
- **SCRIBE:** form "Fading belief"; a `belief` expectation (equals a value, or is absent).
- **Proof:** `blackaxiom-animus/tests/content.rs`; SCRIBE `run:fade`.

### G5. Calibrating abstract outcomes against embodied ones
- **Specified:** ANIMUS §14.4: "Calibrate abstract outcome distributions against embodied outcomes for equivalent
  conditions."
- **Run-time (link):** `Living::telemetry()` is every action outcome of a run in one schema, whoever carried the
  action out: actor, action, executor, success, code, duration in ticks, and what the host measured
  (`report_outcome_measured`). World-resolved outcomes carry the world's code.
- **Run-time (ANIMUS, `calibration.rs`):** `OutcomeSummary` (success rate, mean duration, frequency of each code,
  mean of each measure) and `CalibrationCheck`, which compares two summaries within declared tolerances and exact
  agreements. It reuses `CalibrationFixture::verify`. Too few outcomes on either side is a failure to measure.
- **SCRIBE:** a calibration repeats a living run over seeds for the simulated outcomes and compares them with
  recorded telemetry files. Form "Calibration" with a Compare button; `scribe run` runs calibrations.
- **Godot:** `BlackAxiomLiving.telemetry()` and `report_outcome_measured`.
- **Proof:** `blackaxiom-animus/tests/calibration.rs`; SCRIBE `calibration:work`.
- **Not built:** it compares rates and means, not whole distributions. "Equivalent conditions" is the author's to
  arrange: the comparison is by action. Telemetry is a file the game writes, not versioned engine configuration.

### G6. News: who witnessed what, and how word travels
- **Specified:** EDICT: event visibility, information channels, structured reports from committed events. ANIMUS §8:
  sensors, including "abstract visibility rules".
- **Run-time (EDICT):**
  - An event is committed as witnessed when it is emitted with that visibility or its type is listed in the
    content. The world records where it happened and which active individuals were there.
  - Only an unrestricted observer or a witness reads a witnessed event (`edict::event_readable`).
  - Report templates are content: for an event type and optional payload values, a severity, a title and a body
    with `{field}` placeholders. `diagnostics::content_reports(world, after, observer)` gives the news that
    observer may read, each report with its sources (the witnesses).
- **Run-time (link):** the feed uses `event_readable`, so only actors whose individual was present perceive a
  witnessed event, through ordinary sensor rules. `Living::reports(after, individual)` gives the host the news, or
  what one individual could tell; the tick report carries the tick's news.
- **Word of mouth:**
  - Telling is an ordinary action that performs `core:transmit_information`, so whether to tell is the actor's
    choice and the channel's delay and reliability are the world's.
  - EDICT's `information.delivered` event now says what arrived: the fact's subject, predicate and value, the
    sender, whose word it is, and the confidence the channel carried.
  - The world keeps its own record of who has been told what, and corroborates it. `link::belief_perception()`,
    which `Living` always registers, turns the world's `belief.updated` into the belief of the actor of the one
    told, at the world's confidence, with the channel and sources as evidence. Nobody else learns it. (This rule
    predates the A-Life work; what was missing was a run in which an actor chooses to tell.)
- **SCRIBE:** "Witnessed" on an event type; form "Report"; a `report_count` expectation.
- **Godot:** `BlackAxiomLiving.reports(after, individual)`.
- **Proof:** `blackaxiom-edict/tests/holds_and_witnesses.rs` and `tests/acceptance.rs` (AT-13); `blackaxiom-link/tests/alife.rs`;
  SCRIBE `run:brawl` and `run:rumour`.
- **Not built:**
  - The world can only transmit a fact it holds, and a rule cannot assert a fact, so in `run:rumour` the host records
    the fact when the event happens.
  - OMEN disclosures are unchanged.

### G7. Keeping a story-critical actor safe
- **Specified:** OMEN §11.2: "Use the provider's authorized reservation operation when a world resource must remain
  available."
- **Run-time (EDICT):** `core:place_hold {entity, holder, refuses, until?, reason?}` and `core:release_hold`. The
  world refuses the named operations on the entity for everyone: core commands, commands that reach one
  indirectly, and content actions whose parameters name it. What the hold does not name still works, so the held
  person keeps acting. The refusal names the holder and the reason.
- **Run-time (OMEN):** a role may declare a hold. When the role is first bound, the domain asks the world for the
  hold through its outbox; when the graph resolves, or the role is given to someone else, it asks for the release.
  Each is asked once.
- **ANIMUS:** an actor whose action is refused by a hold sees a failure like any other.
- **SCRIBE:** form "Hold" for holds placed at the start; a role's "While it has the role, the world refuses".
- **Proof:** `blackaxiom-edict/tests/holds_and_witnesses.rs`; `blackaxiom-omen/tests/role_holds.rs`;
  `blackaxiom-link/tests/narrative.rs`; SCRIBE `run:brawl`.
- **Not built:** holds are released when a graph resolves. A graph that is cancelled or fails has no path that
  releases them yet, because the domain has no command that ends an instance that way.

### G8. Promoting a stranger into a persistent character
- **Specified:** ANIMUS §7 lifecycle. NEXUS §4 asks for adapter mappings that preserve local identifiers.
- **Run-time (link):**
  - A promotion rule is content in the bindings: an event type, which individual it concerns (`$subject`, `$actor`,
    `$witnesses` or a payload field), the archetype, starting beliefs, capabilities and needs, a cap, and what
    happens when the cap is reached (refuse, or retire the oldest promoted actor).
  - The new actor is created and bound in the same tick, starts where its individual is, and perceives the event
    that promoted it.
  - A promoted actor is retired when its individual is deactivated.
  - The **instance identity map** (which actor is which individual, promoted ones included) is owned by the link,
    saved in its checkpoint, and rebuilt by `Living`'s replay. `Link::actors()`, `agent_of()`, `Living::actors()`.
- **SCRIBE:** form "Promotion"; an `actor_count` expectation; the tick report lists who was promoted and retired.
- **Godot:** `BlackAxiomLiving.actors()`; `step()` reports `promoted` and `retired`.
- **Proof:** `blackaxiom-link/tests/alife.rs`; SCRIBE `run:brawl`.
- **Not built:** the map covers EDICT and ANIMUS. OMEN binds roles to world identifiers, which is consistent with
  it, but a host node's identifier is still the host's own mapping.

## 4. What not to copy
- **The spawn bubble.** S.T.A.L.K.E.R. 2's failure was replacing persistence with spawning near the player. Under
  BlackAxiom, an actor that matters exists before the player arrives and after they leave (EDICT plus ANIMUS). The
  host may only change how detailed that actor is (G1).
- **Freezing story characters.** Holds (G7) and OMEN constraints keep the plot's people alive and acting. OMEN
  constrains the dynamism instead of switching it off.
- **Simulation that outruns the player.** GSC reined theirs in by hand. BlackAxiom's equivalent levers are:
  - world-side caps (EDICT preconditions), as in Corvasse's march cap;
  - OMEN obligations and budgets;
  - calibration (G5), so tuning is measured, not guessed.

## 5. What remains

In SCRIBE:
- Places, individuals and the rest of a world's society, sensor rules and world actions are still edited as JSON
  in the project file. The new forms pick from them but do not create them.
- A living run's steps, host policy and expectations are JSON fields inside its form.
- There is no per-layer debug view (tw 200).

In the engines:
- Aggregate cohorts chosen by the policy (G1).
- Place policies, access rules and hazards (G2).
- A rule or an action that records an event as a fact, so word of it can be passed on without the host (G6).
- Releasing a role's hold when a graph is cancelled or fails (G7).

In the hosts:
- `BlackAxiomLiving`'s new calls compile against Godot 4.7's API and have not been run in the editor.
- No game claims an actor yet. Until one does, the claim and release contract is proved only against SCRIBE's
  stand-in host, and calibration only against telemetry that stand-in produced.

Each of these is generic. None may name a game's content, and each needs a SCRIBE form and a test in the engine that
owns it, with a living-run proof in SCRIBE for the joins.
