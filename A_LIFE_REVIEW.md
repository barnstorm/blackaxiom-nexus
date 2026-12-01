# A-Life review: what S.T.A.L.K.E.R. teaches, and where BlackAxiom falls short

Status: review, 2026-12-01. Each gap below is filed in Taskwarrior (project:blackaxiom, tag `+alife`).

GSC Game World's A-Life (S.T.A.L.K.E.R.: Shadow of Chernobyl, 2007; Clear Sky; Call of Pripyat) is the best-known
attempt at what BlackAxiom calls artificial life: actors who keep living whether or not anyone is watching. This page
does three things:
1. sets out how that system was built, from the developers' own account and the engine source;
2. maps each part onto the BlackAxiom package responsible for it, under the rules in [ARCHITECTURE.md](ARCHITECTURE.md);
3. lists the gaps, separating the four questions: specified, run-time, SCRIBE, Godot.

No gap here calls for a new engine. Most of what S.T.A.L.K.E.R. did is already **specified**, usually more generally.
The shortfall is in the run-time, and above all in the joins between engines, which is why this page lives in NEXUS.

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
| Online/offline levels of detail | ANIMUS (profile and transition), NEXUS (transfer protocol), host (embodied execution) | ANIMUS §12 (Embodied, Individual, Event-based, Aggregate; selection inputs; 9-step transition); NEXUS §13 | Partial: see G1 |
| Offline outcome by formula | ANIMUS abstract executor, or EDICT rules with seeded random streams | ANIMUS §14.4, including **calibration against embodied outcomes** | EDICT rules yes; calibration tooling no (G5) |
| News from what was witnessed | EDICT (events, visibility, information channels, reports), ANIMUS (sensors), OMEN (disclosure) | EDICT reports and channels; ANIMUS §8 sensors | Partial: G6 |
| Per-NPC GOAP | ANIMUS with ORACLE | ANIMUS §9–10; ORACLE GOAP | Yes: belief-grounded parameters, commitment ticks, hysteresis, failure cooldowns, intent basis |
| Nested planners (combat takes over) | ANIMUS goal selection, or the host for real-time tactics | ANIMUS §9 (priority classes, interruption); ORACLE HTN | Priority classes yes; nesting not needed while the host owns tactics |
| Smart terrains (places that offer jobs) | EDICT (place, capacity, the work it offers), ANIMUS (discovering and choosing it), collective (assigning it) | EDICT places with capacity and "reserve capacity for a scheduled activity"; ANIMUS §14.3 semantic locations with affordances; §14.2 tasks; A5 collectives | Mostly no: G2 |
| Squad targeting board | ANIMUS collective, ORACLE assignment provider, EDICT caps | ANIMUS A5.2–A5.3; ORACLE | Library pieces only: G3 |
| Memory that fades | ANIMUS beliefs | ANIMUS §8: confidence decay, expiry, bounded episodic memory | Decay is never applied: G4 |
| Story NPCs kept safe | OMEN asks; EDICT enforces | OMEN §11.2 (a narrative reservation does **not** protect a world entity; use the provider's reservation) | No world-side hold: G7 |
| Promoting a stranger into a persistent character | EDICT + ANIMUS + the link | ANIMUS §7 lifecycle | Agents can be created; the link cannot bind them mid-run: G8 |
| A debug view for every layer | SCRIBE | Authoring guidance | Intent basis and `explain()` yes; no studio view (tw 200) |
| Needs | ANIMUS | ANIMUS §9.1 | Yes. S.T.A.L.K.E.R. never shipped these. |

## 3. Gaps

Each gap names the four-question level it sits at, the responsible packages, and the cross-engine contract it
needs. The cross-engine contracts are the point: every gap except G4 is a join, not a single engine's omission.

### G1. Choosing and handing over the level of detail (online/offline)
- **Specified:** ANIMUS §12.1 says a profile sets decision frequency, observation detail, executor and retention, and
  is chosen "from observation demand, task significance, external provider constraints, resource budget, and host
  requests", with hysteresis, minimum residence and pins. §12.2 gives the transition procedure. NEXUS §13 gives the
  fidelity transfer, and §21 has a reference application ("change room fidelity while a persistent agent travels").
- **Run-time:**
  - ANIMUS has `FidelityManager::transition` (pin and residence checks, checkpoint, lease revocation, new epoch) and
    `AggregateCohort` contract and expand.
  - **Nothing selects a profile.** There is no policy and no input for observation demand or host requests.
  - **The kernel does not vary decision frequency or observation detail by profile.** The profile is stored, not used.
  - NEXUS has lease transfer only. The link and `link::living` have no way for a host to claim an actor for embodied
    play and hand it back.
- **SCRIBE:** no forms for fidelity profiles. **Godot:** nothing.
- **Cross-engine contract needed:**
  1. **Claim.** `claim(actor, executor)`: at a safe point, the actor's lease passes to the host's executor. The host
     now carries out its actions, and the world still commits every change as host commands.
  2. **Release.** `release(actor, checkpoint)`: the host reports what changed (position, health, inventory and what
     was witnessed) as world commands and observations. ANIMUS resumes at its own profile with a new epoch.
  3. **Bindings survive.** OMEN role bindings and the actor's identity persist across both moves.
  4. **Profile policy is content**, with per-profile decision intervals.
- **Why it matters:** this is the online/offline split. Without it, every host either simulates everyone in detail or
  hand-writes the boundary.

### G2. Places that offer work (smart terrains)
- **Specified:**
  - EDICT: a place graph with "type, tags, capacity values, and references to applicable policies", and "Reserve
    capacity for a scheduled activity".
  - ANIMUS §14.3: a location "exposes affordances, capacity, access rules, hazards"; an agent "discovers available
    affordances through its observations"; "reserve limited-capacity opportunities before execution".
  - ANIMUS §14.2: tasks with capacity, reward and assignment.
- **Run-time:**
  - EDICT has `core:create_place`, `core:link_places`, and a capacity check when an individual moves. It has no
    capacity reservation for an activity and no place policies.
  - ANIMUS has no affordances at all (the word does not appear in the source). `modules::assign_tasks` exists but the
    kernel never calls it.
- **SCRIBE:** no forms for places' work, routines, activities or collectives. **Godot:** nothing.
- **Cross-engine contract needed:**
  - **EDICT** declares what a place offers: world actions bound to the place, each with a capacity it reserves when
    taken and releases when finished or abandoned.
  - **ANIMUS** perceives offers through ordinary perception, treats them as action candidates, and chooses among
    them with its normal goal and utility machinery.
  - **OMEN** may open or close a place's offers as a constraint (a base closes during a siege).
- Nothing here needs a new engine. It needs the two specified halves built and joined through the provider and
  perception.

### G3. A collective that picks targets (the simulation board)
- **Specified:** ANIMUS A5 (collective agents, assignments with nine states, coordination, a custom ORACLE assignment
  provider). In ORACLE, assignment and matching are provider algorithms.
- **Run-time:** `CollectiveAgent`, `AssignmentRecord` and `assign_tasks` exist as library pieces. No content defines a
  collective, and no tick cycles collectives into assignments and then member intents.
- **Corvasse today:** a per-district company per actor, a world-side march cap, and a rotating intent order
  (EDICT `intent_order: rotating`) stand in for a board. Ranking by the Commission's belief is deferred to slice 2.
- **Cross-engine contract needed:**
  - A collective chooses targets from **its members' or its own beliefs** (never world truth), ranks them with an
    ORACLE scorer (the `evaluate_prior` analogue), and assigns.
  - Caps and population limits are **EDICT preconditions**, so a wrong belief is refused and explained, as with
    actions today.
  - Assignment outcomes flow up only through reports (A5.3).

### G4. Memory that fades (run-time defect)
- **Specified:** ANIMUS §8 asks for "confidence decay, expiry, bounded episodic memory".
- **Run-time:** `BeliefStore::decay_and_expire` exists, but the kernel calls it with `decay_per_step = 0` (kernel.rs,
  the perception step), so beliefs never fade. Expiry works.
- **Fix:** decay rates belong in content, per predicate or per archetype (a sighting fades in days, a grudge never),
  with SCRIBE forms for them. This is one engine's gap, but every nemesis-style grudge and every "last seen at"
  depends on it.

### G5. Calibrating abstract outcomes against embodied ones
- **Specified:** ANIMUS §14.4: "Calibrate abstract outcome distributions against embodied outcomes for equivalent
  conditions. Store calibration data as versioned domain configuration."
- **Run-time:** `CalibrationFixture::verify` compares two samples. Nothing records embodied outcomes from a host, and
  nothing runs a comparison over many seeds. Corvasse's `parity.py` does this by hand for reprisals.
- **Needed:**
  - a host telemetry record of resolved actions, in the same outcome schema as the abstract executor;
  - a SCRIBE run kind that compares an abstract run's distribution with recorded embodied outcomes, within declared
    tolerances.

  This is what keeps offline life believable when the player arrives.

### G6. News: who witnessed what, and how word travels
- **Specified:**
  - EDICT: event visibility policies, information channels (delay, reliability, capacity), and structured reports
    from committed events.
  - ANIMUS §8: sensors, including "abstract visibility rules".
  - OMEN: disclosures and presentation history.
- **Run-time:**
  - Events carry a visibility string, default public.
  - Information channels work. Corvasse dispatches use them.
  - Reports exist only as a diagnostics function (`diagnostics::generate_reports`, a fixed list of society events),
    with no content-defined templates and nothing in `link::living`.
  - **No run-time derives an event's witnesses from who was present at its place.**
- **Cross-engine contract needed:**
  1. **EDICT** computes an event's witnesses from presence: individuals at the place, by a visibility rule.
  2. **ANIMUS** turns each witness's observation into a belief.
  3. **EDICT channels** carry what witnesses tell, which is how rumour travels.
  4. **Reports or OMEN disclosures** give the host the news, with content templates.
- This also gives Corvasse its witnesses (promoted survivors) and the Gazette's sources.

### G7. Keeping a story-critical actor safe
- **Specified:** OMEN §11.2: a reservation "protects a narrative role ... It does not prevent autonomous changes to a
  world entity. Use the provider's authorized reservation operation when a world resource must remain available."
- **Run-time:** EDICT reserves resource quantities only. There is no world-side hold on an entity or individual that
  refuses named operations (deactivate, appoint elsewhere, move) for a scope and a holder.
- **Cross-engine contract needed:**
  - **EDICT** gets an entity hold `{entity, holder, refuses: [operation kinds], until}`, released by its holder.
  - **OMEN** places and releases holds through its outbox when it binds a role.
  - **ANIMUS** sees a refusal like any other, with an explained failure and a cooldown.
- Corvasse now does this in content: the crew can never be hanged by `corvasse:hang`. That works, but every game
  will need it for every key character. S.T.A.L.K.E.R. froze such characters instead; holds keep them alive and
  acting.

### G8. Promoting a stranger into a persistent character
- **Specified:** ANIMUS §7 lifecycle (agents are created, suspended, retired).
- **Run-time:**
  - ANIMUS `create_agent` works mid-run.
  - `Link` builds its actor bindings once, at `attach`.
  - `link::living` has no call to add an actor.
  - No content can say "when this world event happens, this individual becomes an actor of archetype X". The
    Corvasse witness-promotion decision (survivors become persistent individuals, capped) has no generic path.
- **Cross-engine contract needed:**
  - An EDICT event (or a host command) creates the individual.
  - **Promotion content** names the archetype, the initial beliefs (seeded from what the individual witnessed), the
    cap and the eviction rule.
  - The link binds the new agent to the individual mid-run, and the save log replays it.
- **Identity** is the NEXUS concern: one person must be the same identifier as EDICT individual, ANIMUS agent
  subject, OMEN binding and host node. Today that holds by naming convention (`individual:x`, `agent:x`) plus link
  bindings. NEXUS §4 asks for adapter mappings that preserve local identifiers. SCRIBE's shared symbols cover kinds
  (types, resources, events), not instances. An instance identity map, owned by the link and saved with it, would
  make promotion, fidelity hand-over (G1) and role binding agree.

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

## 5. Order of work proposed
1. **G4 memory decay.** Small, one engine, and every grudge depends on it.
2. **G8 promotion and the instance identity map.** Needed by Corvasse slice 2 (witnesses), and G1 builds on it.
3. **G6 witnesses and news.** Feeds G8 (who is promoted) and the Gazette.
4. **G7 entity holds.** Small in EDICT, and gives OMEN its missing lever.
5. **G2 and G3, places that offer work, and collectives.** The largest. Design them together.
6. **G1 claim and release with the host.** Needs G8's identity map, and a host that embodies actors.
7. **G5 calibration tooling.** Once a host records embodied outcomes.

Each of these is generic. None may name a game's content, and each needs a SCRIBE form and a test in the engine that
owns it, with a living-run proof in SCRIBE for the joins.
