# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
Maintained from 0.2.3 onward; earlier entries list release dates only (see git history).

## [Unreleased]

## [0.45.0] - 2027-01-02

### Added

- `MoveSearch`: searches an order of dispatching that holds up when the times vary, by moving a few tasks at a time in a ranking by slack.
  A move is judged on scenarios of the same work and dropped as soon as it looks worse; the choice between runs is made on scenarios
  kept back. The `Ranking` it returns can begin the next search of the same work, and the `order` is what
  `SimpleScheduler::with_decision_order` follows. An order that leaves an activity without a place is worse than a late one, and the
  result counts the scenarios in which that happens (`MoveResult::left_out`).
- **Breaking** — `Loads::max_load`: how far a load is filled, from `min_load` to the resource's capacity (`None`, the default: all there is
  room for). A load lasts as long as its longest activity, so a smaller one can give short work back sooner. `DispatchSearch`
  keeps to the one given. A value out of range is refused (`ValidationErrorKind::LoadWaitOutOfRange`).
  A `Loads` written out field by field needs the new one, or `..Loads::default()`; JSON without it reads as before.
- npm `schedule_tasks`: tasks of several operations on machines, people and tools with working hours, changeovers between categories, skills,
  several resources held at once, loads, splitting, overlaps and minimum time lags, by a rule or, with `search`, the best order a search finds.
  `check_tasks` checks a schedule of such a problem, whoever made it.
- `check_changeovers`: whether each activity on a resource of capacity 1 records the setup its transition matrix asks for after the work
  before it. **Breaking** for an exhaustive `match` on `ViolationType`, which gains `SetupTooShort`.
- **Breaking** (npm types) — `JobShopViolation` is `ScheduleViolation`, shared by both checks, with four more codes: `missing_skill`,
  `joined_running_load`, `mixed_load` and `setup_too_short`. `check_jobshop` itself reports what it did.

### Changed

- `DispatchSearch` and `SimpleScheduler` place a schedule about twice as fast, and decide the same. Over jobs of six steps on ten machines a
  search tries 1.9 to 2.6 times as many schedules in the same time (`examples/dispatch_speed.rs`). A search looks a problem up once, not
  once per schedule, keeps only the ends its cost is made of, and asks an activity again only when it may be the next to start.
- `DispatchSearch` can take the least work first. Its orders were the deadline less 0 to 4 times the work left, which puts long work
  before short where deadlines are alike or all missed; for the time until each result is out that is the wrong way round. It now
  tries the least work first before it starts and, where that costs less than the other orders, searches around it as well.
  Elsewhere the search is as before. `MoveSearch` begins from the least work first too where that is best.
- `DispatchSearch` places a schedule another four to eight times as fast where every activity takes one unit of one resource of capacity 1,
  on or off a calendar, and nothing else is asked of it: no setups by sequence, transport, companions, pins, loads, overlaps or splits. It
  then works on a few numbers for each task, and decides the same. Other problems are placed as before.

### Fixed

- `SimpleScheduler` and `DispatchSearch`: an activity whose predecessor holds no resource (or is pinned) and belongs to a task listed later was
  offered one decision late, and left unplaced where nothing else was waiting. It now competes as soon as that predecessor has run, in
  whichever order the tasks are listed.
- On a resource with a transition matrix, work no longer slips into idle time ahead of a later part of a split activity. It was set up as
  if it came after that part, and the part kept the setup it had before the work went in.

## [0.44.0] - 2027-01-01

### Added

- `Resource::loads`: a machine whose activities start and end together and that nothing joins while it runs (an oven, a centrifuge).
  The feasibility check reports an activity that joins a running load (`ViolationType::JoinedRunningLoad`), a load above the capacity,
  and, with `Loads::same_category`, one of several categories (`ViolationType::MixedLoad`). `SimpleScheduler` and
  `DispatchSearch` put the loads together, in the order the rule picks; `Loads::min_load` and `Loads::max_wait_ms` say how full a load is worth
  starting and how long to wait for it. `DispatchSearch` also searches those two values for each such resource, within a longest wait
  that is given, and returns them (`DispatchSearchResult::loads`, `ScenarioSearchResult::loads`). The GA decoders and the CP builder run each activity in a load of its own. An activity that is
  resumable, split or overlapping is refused where it could run in a load (`ValidationErrorKind::NotInALoad`), and so is a wait out of
  range (`ValidationErrorKind::LoadWaitOutOfRange`).
  **Breaking** for code that builds `Resource` or `DispatchSearchResult` field by field, and for an exhaustive `match` on `ViolationType` or `ValidationErrorKind`.

### Changed

- **Breaking**: built on u-metaheur 0.23, whose `BrkgaConfig` a `DispatchSearch` takes. Code that builds one with u-metaheur itself needs
  u-metaheur 0.23.

### Fixed

- `Schedule::resource_utilization`, `Schedule::all_utilizations` and the indicators built on them count the time a resource is busy once:
  activities side by side on a capacity above one were added up, and a resource could be over 100 % utilized.
- WebAssembly: an array where an object belongs (`run_schedule([jobs])`, `jobs: [["a", 5]]`) was read as the object's fields in order; it is refused
  (`malformed_input`, at its position).
- An activity that is placed in full (with a transition matrix, split, or its own calendar, for instance) and two of whose
  requirements may take the same resource kept an offer that a later booking could have made earlier; the offer is now made
  again. Schedules change only for such activities.

## [0.43.0] - 2027-01-01

### Changed

- The local search of the genetic algorithm works on every late task when tardiness has a weight, not only on the chain
  that ends last: its steps take the late tasks' critical paths in turn, and a move is ranked by what it does to every
  task's end (Mati, Dauzère-Pérès & Lahlou 2011). `solve_jobshop` then also keeps the schedules of a generation distinct
  in fitness (`GaConfig::with_distinct_fitness`), so that copies of one do not fill the population. On 33 job shops of
  10 jobs on 10 machines with due dates the total tardiness after 30 s is 8 % lower, on 36 of 15 to 20 jobs on 10 to 15
  machines 12 % lower, on 20 flexible ones after 8 s 5 % lower. The same seed gives another schedule than before where
  a task has a due date and `tardiness_weight` is above 0 (the default is 0.5); otherwise the schedules are the same.

### Added

- The npm package carries `LICENSE` and `THIRD-PARTY-NOTICES`: the crates compiled into the WebAssembly module, with their
  licence texts, taken from the build being packed.

### Fixed

- Dispatching placed every offer of a resumable activity in full. One that holds a single resource, without companions,
  is now asked for its start alone like other work. Schedules are the same. With 46 machines on shifts, 4,000 such
  operations are dispatched in 0.27 s instead of 2.7 s.
- A requirement that lists its `candidates` had the names compared with every resource at every offer. They are looked up
  once per schedule. With 15 candidates among 30 machines, 1,800 operations are dispatched in 41 ms instead of 57 ms, and
  a list costs no more than a resource type.

## [0.42.0] - 2026-12-27

### Fixed

- A companion on any resource made the dispatcher place every offer of every activity in full. Resources with companions
  are now asked for their start alone like the others, and a transition matrix or transport times cost only the
  activities they concern. Schedules are the same. With a companion on each of 46 machines on shifts and operators
  taken alongside, 4,000 operations are dispatched in 0.4 s instead of 2.1 s, as fast as without the companions.
- The work after a pinned activity (`SimpleScheduler::with_fixed_assignments`) changes over from the pinned activity's
  category. The pin was not read, so on a resource with a transition matrix the setup after it was the one from
  whatever ran before the pin -- or none, when a plan is carried on around what has started. A pin of an activity the
  problem does not have still leaves the resource set up as it was.

### Changed

- **Breaking**: built on u-metaheur 0.22, whose `BrkgaConfig` a `DispatchSearch` takes. Code that builds one with
  `BrkgaConfig::new` needs only the new version.
- `DispatchSearch` draws its population anew, keeping the best, after 20 generations without a better schedule;
  `with_restart_after` sets how many, or 0 for never. At 300 generations of 100, on 12 shops of 20 to 40 jobs on shifts
  with due dates, the total tardiness is 20 % lower on average and higher on none by more than 1 %; on six searched for
  makespan it is 2.8 % shorter, longer on none. A `stagnation_limit` of 20 or less still ends the search first. The same
  seed gives another schedule than before.
- A resource of capacity above one looks for a start among the bookings that overlap it, not among all it has: on the
  same shop with 10,000 operations and operators of capacity two, dispatching takes 1.8 s instead of 2.7 s.

## [0.41.0] - 2026-12-26

### Added

- `Schedule::decision_order()` lists the activities in the order the dispatcher took them, and
  `SimpleScheduler::with_decision_order` decides by such an order: a plan can be followed, or carried on around what
  has started, when its times no longer hold.
- `DispatchSearch::search_across` searches one order of the activities to follow over several scenarios -- the same work
  with other times -- by its mean cost over them. On eight shops of about 3,000 operations whose times vary by 30 %,
  the order it finds in 20 s on eight threads is 38 % less late than the earliest due date rule asked at every decision,
  and 24 % less than the order searched on the planned times, over draws the search did not see.
- The `parallel` feature: `DispatchSearch` and the genetic algorithms place a generation's schedules on several threads.

### Fixed

- A rule of your own that scores a task `f64::INFINITY` puts it after every task with a finite score. It tied with all
  of them, so the order of the input decided.

### Changed

- `DispatchSearch` also moves tasks around their slack -- the deadline less a multiple of the work left, the multiple
  searched too -- and not only around the order the scheduler's rules decided in, where moving one task changed little.
  On 15 shops of about 3,000 operations with shifts and due dates, from the earliest due date rule and 12 s each, the
  total tardiness is 19 % below the search of 0.40.0 on average and on none above it; on five searched for makespan it
  is 2.5 % shorter. The same seed gives another schedule than before.

## [0.40.0] - 2026-12-26

### Documentation

- The README's job-shop table says what it was measured with -- version, date, machine, source of the instances -- and is
  measured again (no value changed). A comparison with OR-Tools CP-SAT on 26 instances stands next to it: CP-SAT proves
  more optima, the GA's schedules are better on one thread.
- The package holds `examples/taillard.rs`, the program behind the table.

### Changed

- `DispatchSearch` starts from the scheduler's own schedule and looks around it: one key per task moves the task earlier
  or later than the scheduler's rules decided on it, where a key per activity stood for the whole order and the search
  began from the tasks' priorities, a hundred times the same. On shops of 3,000 operations with shifts and due dates,
  12 s of the old search left the total tardiness of the rule as it was; the new one lowers it on most of them, by a
  few percent to all of it. The same seed gives another schedule than before.
- Placing work on a resource with a calendar no longer goes over every window for every question: the working time is laid
  out once and searched. A dispatch of 3,500 activities on 46 machines with 280 windows each takes a quarter of the time,
  resumable work and resources of several units included, and gives the same schedule. `DispatchSearch` checks only the
  schedule it returns, not every one it tries.

### Added

- `ScheduleCpBuilder::unstated()` lists the inputs the CP model does not state as given (`cp::Unstated`), each with the
  activity, resource or constraint it is.
- The CP model keeps `Constraint::TimeWindow`, as bounds of the activity's interval.
- An activity that a `Constraint::NoOverlap` names still chooses among its resources in the CP model, and the exact
  solver searches it: one activity at a time holds on every resource there already.

### Fixed

- `ScheduleCpBuilder::solve` no longer calls the optimum of a smaller problem `Optimal`. Transition matrices,
  calendars, companions, a second resource and the constraints `Synchronize` and `TransitionCost` were dropped without
  a word, and the schedule that ignored them came back as proven optimal; now `solve` returns no schedule and the status
  `Unknown` for them. A resource that could carry two activities at once, an activity held to one of its resources and
  a splittable activity still give a schedule, as `Feasible`.
- The dispatching rules WSPT and ATC put an operation that takes no time last; it goes first now, several by weight. CR
  put a task with no work left last even when it was past its deadline; it goes first then.
- An activity without resources in a CP schedule is in `Schedule::time_only`, as `SimpleScheduler` gives it, instead of
  an assignment to a resource with an empty id; `incumbent` reads it back.
- `SimpleScheduler` no longer overflows on a calendar blocked up to the largest instant: the resource never works again.
- The README said that a GA or CP schedule reports its breaches in `Schedule::violations`; only `SimpleScheduler` does.

## [0.39.0] - 2026-12-25

### Added

- `solve_jobshop` reads `ga_config.stagnation_limit`: how many generations may pass without a better schedule before
  the search stops, from 0; 0 never stops it for that. It was 50 with no way to change it, so a run with a
  `time_limit_ms` could stop long before the time was up. The default stays 50.

### Fixed

- The genetic algorithm (`SchedulingGaProblem`, `solve_jobshop`) keeps to its time limit inside a child's local
  search. The limit was looked at only between children, so on a large problem a run could pass it by the time one
  child takes.

### Changed

- Requires u-metaheur 0.21.

## [0.38.0] - 2026-12-22

### Added

- **Breaking:** `Activity::predecessor_lags` (`with_predecessor_lag(id, lag_ms)`): the least time between a
  predecessor's end and the activity's start -- drying, cooling, a transfer that takes no resource. The predecessor may
  be in any task, or the previous step of its own. `SimpleScheduler` (and `DispatchSearch`), the genetic algorithm's
  two decoders and local search, and the CP model keep it, and the feasibility check reports an earlier start as a
  `PrecedenceViolation`. It is elapsed time: breaks do not stop it, and a transport time passes during it. Without lags
  every schedule is as before. `Problem::new` refuses a lag below 0 (`parameter_out_of_range`) and one after an
  activity that is not a predecessor (`invalid_option`). A new public field: a struct literal of `Activity` needs it;
  `ValidationErrorKind` gains `LagWithoutPredecessor` and `NegativePredecessorLag`.
- `solve_jobshop` and `check_jobshop` (WebAssembly) take an operation's `min_lag` (seconds): it starts at least that long
  after the job's previous operation ends. Refused on a job's first operation and beside an `overlap`
  (`invalid_option`, `parameter: "min_lag"`).

### Changed

- WebAssembly refusals name one place one way, whatever the reason: `parameter` is the path from the request's own
  fields (`jobs[0].processing_time`, `config.rule`), and from `search` in the second argument of `search_schedule`.
  `value_not_finite` put the argument's name in front (`jobs.jobs[0].processing_time`), `malformed_input` left `search`
  out, and an unknown rule was `rule`. The first parameter of `run_schedule` and `search_schedule` is declared as
  `input`, as the README calls it.

## [0.37.1] - 2026-12-19

### Fixed

- WebAssembly `search_schedule` returned a JavaScript `Map` instead of the plain object its declared type
  (`SearchOutput`) describes, so `result.cost`, `result.schedule` and every other field read as `undefined`; the values
  were only reachable through `result.get("cost")`. It now returns a plain object like every other function. A caller
  that worked around it with `.get(...)` reads the properties directly instead. The other functions, the Rust API and
  the schedules themselves are unchanged.

## [0.37.0] - 2026-12-18

### Changed

- Requires u-metaheur 0.20.
- `search_schedule`: `search.stagnation_limit` takes 0 (it was refused below 1), which never stops the search for a
  stall -- it runs on to `max_generations` or `time_limit_ms`. The default stays 30 generations.

### Fixed

- `search_schedule` / `DispatchSearch`: `time_limit_ms` did not count the dispatching the search starts from. The search
  dispatches once with the configured rule (its answer if nothing beats it), and only then started the limit's clock for
  the genetic search, which decodes at least one more schedule and decodes the best again to hand it back: on one machine
  with 1,000 jobs and a limit of 500 ms it took 2.9 s, with 2,000 jobs 15 s. The limit is now one budget for the whole
  search, and a limit already spent by the dispatching ends the search there with `stop_reason` `"time_limit"` and the
  dispatching schedule (1,000 jobs: 1.0 s, 2,000 jobs: 4.9 s -- the time of the one dispatching).

## [0.36.0] - 2026-11-23

### Added

- `DispatchingRule::reads` and `ContextFields`: a rule says which parts of the `SchedulingContext` it reads (the default
  is all of it). `SimpleScheduler` builds only those for each decision; the built-in rules and the search's own key rule
  declare theirs, and a policy that chooses the rules per decision gets the whole context. A rule that reads a part it
  did not declare sees it empty, so declare every field the rule touches.
- `Schedule::index` and `ScheduleIndex`: the assignments and time-only spans of a schedule looked up by activity and by
  task in constant time, with the answers of `assignments_for_activity_all`, `time_only_for_activity` and
  `task_completion_time` (which look through every assignment each time, as they always did: asking about every task of
  a schedule is quadratic through them, linear through the index).
- `solve_jobshop` takes `ga_config.time_limit_ms` (at least 1, a wall-clock budget in milliseconds): the search stops
  between two children once it is spent and returns the best schedule it has, with `stop_reason` `"time_limit"`. The
  call is synchronous and a run decodes about `population_size × max_generations × (1 + local_search_steps)`
  schedules, so without a limit a large problem runs for minutes (300 jobs of four steps on eight machines, population
  30, 30 generations: about two minutes). A child costs its local search, so a run can pass the budget by about that much.

### Changed

- Requires u-numflow 0.17.
- Dispatching (`run_schedule`, `SimpleScheduler::schedule`) does less work per placement: it no longer scans every resource
  by name to look for companions when none has one, skips the transition-matrix lookup when there is none, and reuses its
  buffers, borrows resource ids instead of copying them and no longer copies every pending offer at each decision. The schedules are unchanged (pinned by a test on 24 random
  problems under five rules). With many machines this is about twice as fast (2,000 jobs on 50 machines 45 s → 23 s,
  on 10 machines 11 s → 8.5 s); the work still grows with the square of the number of jobs.
- Dispatching finds when each offer would start without placing the activity, where its resources allow it (no
  transition matrix, companion or transport, and an activity that is not resumable, split or overlapped, with no
  calendar of its own and the same time on every resource), and places only the activity it picks; the rest are
  placed in full as before. A resource of capacity one with no calendar finds the earliest gap in one step through
  a long run of bookings that leave no gap. The schedules are unchanged (the pinned schedules are, and random
  problems with every kind of activity mixed agree with placing every offer in full). It also builds only the parts
  of the scheduling context the rules deciding read (see `DispatchingRule::reads`), where it built all of it for
  every competing job at every decision. With one operation per job, 3,000 jobs on one machine 12.3 s → 1.5 s and on
  10 machines 20.7 s → 5.1 s; with one to three operations per job on a machine pool and a small operator pool, 2,000
  jobs on 5 machines 8.1 s → 4.1 s and on 20 machines 14.6 s → 12.6 s (the work still grows with the square of the
  number of jobs, and with the machines).
- Dispatching asks an offer's start again at each decision only for the resources that were booked since: it keeps,
  per offer, the earliest start each resource gave and goes on from the start found before (a booking only moves
  starts later), where it asked every resource again from the ready time. This applies where the requirements of an
  activity share no resource and the activity is of the kind whose start is found without placing it; the answer is
  the one the full search gives, bound on its passes included. The schedules are unchanged (random problems with every
  kind of activity, and a shop floor of three sizes under three rules, agree with scheduling without it; a test asks
  the same offers again between random bookings). With one to three operations per job on a machine pool and a small
  operator pool, 2,000 jobs on 20 machines: priority 11.5 s → 2.8 s, SPT 12.4 s → 3.8 s, WINQ then SPT 9.9 s → 3.8 s;
  on 5 machines 3.5 s → 1.4 s, 5.5 s → 2.8 s, 4.8 s → 3.1 s. With one operation per job, 3,000 jobs on 10 machines
  5.1 s → 2.3 s. The work at a decision still grows with the number of waiting jobs.
- The queue at a task's next step (`SchedulingContext::next_queue_length`, read by WINQ) is counted over the distinct
  sets of resources the waiting offers may use, not offer by offer for every competing job: the work at a decision
  grew with competing jobs times waiting offers, and now with the offers plus the distinct sets. The schedules are
  unchanged (a test compares the count with its definition on 600 random problems). With one to three operations per
  job on a machine pool and a small operator pool, WINQ then SPT on 2,000 jobs: 5 machines 11.6 s → 4.8 s, 20 machines
  14.6 s → 9.9 s.
- The feasibility check (`check_schedule`, and what `SimpleScheduler` and the searches run after a schedule is made), the
  KPIs and the search cost ask the schedule about each activity and task through an index instead of looking through
  every assignment each time: checking a schedule grows with its size, not with its square (16,000 jobs of two steps on
  20 machines: 20.9 s → 0.26 s; 2,000 jobs: 0.17 s → 0.02 s). The violations found are unchanged (compared on 2,500
  generated problems with schedules made wrong in eight ways).
- Dispatching finds the start of an offer in a closed form once the offer is asked from after the start of the last
  booking of every resource it may take, where each has one unit and no calendar: such a resource is free from the end
  of its latest booking, so the start is the latest of that time and the times from which the resources of each
  requirement are free. These are found once for all offers that ask the same of the same resources, not once per
  offer. The schedules are unchanged (pinned by comparisons with the search from the ready time on random ledgers:
  bookings ahead of and behind the time asked from, offers of no length, bounds of one to six passes). 2,000 jobs on
  20 machines: priority 2.9 s → 0.7 s, shortest processing time 3.8 s → 1.5 s; 6,000 jobs: 34 s → 17 s and 46 s → 29 s.
  The work still grows with the square of the number of jobs.
- `DispatchSearch` decodes a chromosome by deciding each conflict by the keys directly (the task whose next activity has
  the lowest key, a tie to the one listed first, with the rule engine's tolerance) instead of through a dispatching rule
  that looked each task's key up by its id in two maps at every decision, with a context of the same kind built for it.
  The schedules and the search's results are unchanged (compared with the rule on 1,500 generated problems with keys that
  tie, and on the choice itself with ties, near ties and activities with no key). One decode on shop-floor shaped
  problems with 20 machines: 2,000 jobs 1.3 s → 0.5 s, 4,000 jobs 9.2 s → 3.8 s (as long as dispatching by priority).

### Fixed

- An activity with two requirements of one type (two `Machine` requirements, say) is no longer placed on one resource
  twice while another is free. What the requirements before one take of a resource now counts toward it, so a resource
  of capacity one fills only one of them (the activity is left unplaced and reported as unfilled when no second
  resource can take it), and a resource with room for both usages may fill both. Before, both requirements picked the
  same resource and the schedule overloaded it.
- `Schedule::violations` lists capacity violations in resource-id order. With two or more resources over capacity their
  order used to change from one run to the next on the same input.
- `run_schedule` (WebAssembly) assembles its answer in time linear in the number of jobs: it looked up each assignment's job by
  scanning the job list, which grew with the square of the number of jobs (8,000 jobs: 0.10 s → 0.002 s of the call).

## [0.35.0] - 2026-10-29

Depends on u-metaheur 0.19 and u-numflow 0.16.

### Changed

- Behaviour change: the GA's local search on the critical path also moves an activity of a block
  to the block's front or back (Zhang, Li, Guan & Rao 2007, neighbourhood N6), beside swapping
  its first two or last two activities. Every move is ranked by the longest path through the
  stretch of the machine sequence it reorders, from the current heads and tails (Taillard's swap
  estimate, extended to a stretch), and the three that look best are timed in full, as before.
  Within 5 s per instance the mean gap to the best known makespan falls from 3.9 % to 3.0 % on
  20 JSPLIB instances (`ta` · `la` · `abz`) and from 1.1 % to 0.7 % on Brandimarte's ten; with 200
  generations, from 4.5 % to 3.5 % on Taillard's 40, at about 16 s per instance instead of 12 s.
  Schedules can differ from earlier results.
- A CP formulation (`ScheduleCpBuilder`) is solved by u-metaheur 0.19's `BranchAndBoundSolver`,
  which now searches in rounds of limited discrepancy: within 1 s the mean gap on Brandimarte's
  ten falls from 22.6 % to 18.3 % (from 18.8 % to 17.2 % starting from MWKR's schedule), and a
  search that runs to the end still proves its makespan optimal.

## [0.34.0] - 2026-10-29

Depends on u-metaheur 0.18 and u-numflow 0.16.

### Changed

- **Breaking** (through u-metaheur): `SchedulingGaProblem::initial_individuals` takes the run's
  `u_metaheur::Deadline`, as the GA trait now does.

## [0.33.0] - 2026-10-28

Depends on u-numflow 0.15 and u-metaheur 0.17.

### Added

- `cp::ScheduleCpBuilder::incumbent(&schedule)`: a schedule of the problem as a solution of
  the model the builder makes, to start a solver's search from (`BranchAndBoundSolver::
  with_incumbent`) -- each activity from its assignment and, for one that chooses its
  resource, the alternative on the resource it was assigned present and the others absent.
  Before, a caller had to know how the model names an activity's alternatives.

### Changed

- `scheduler::DispatchSearch` (and the WASM `search_schedule`) keys each activity instead of each
  task: at a decision the task whose next activity has the lower key wins, so a task can come
  early at one step and late at another. The chromosome is one key per activity; its seed keys
  every activity of a task by the task's priority rank, as before. Through a consumer's request,
  5 s searches on 8 JSPLIB instances drop from a mean gap of 6.8 % to 5.1 %, and on Brandimarte's
  instances with one time per operation the makespans drop by up to 21 % (mk04 72 to 57).
  Searches with the same seed find different schedules than before.
- The GA's local search moves a critical activity to another candidate resource at the
  position where the longest path through it -- the later of its task predecessor's and its
  new machine predecessor's ends, its time on that resource, and the longer of the tails
  behind its task successor and its new machine successor -- is shortest, among the positions
  that cannot close a cycle, and times the moves that look shortest by that length (before:
  inserted where its present start fell, ranked by its time on the resource). On
  Brandimarte's ten flexible job-shop instances (200 generations, seed 1) the mean gap to the
  best known makespans drops from 2.6 % to 0.5 % (mk02, mk05, mk06 and mk10 improved; seven of
  ten at the best known), and with a 5 s time limit from 3.5 % to 1.2 %. Results without a
  choice of resource are unchanged.

## [0.32.0] - 2026-10-28

Depends on u-numflow 0.15 and u-metaheur 0.16 (whose `Constraint::Alternative` the CP
builder now emits and whose solvers now solve).

### Changed

- Behaviour change: `cp::ScheduleCpBuilder` lets the solver choose an activity's resource. An
  activity with one requirement that several resources fill becomes one optional interval per
  candidate, each for the activity's time on it (`duration_on`), under an `Alternative`; the
  schedule reports it on the candidate the solution chose, with that resource's setup. Before,
  it ran on its first eligible resource only. An activity keeps its first eligible resource
  when the choice would change a delay the model fixes -- an overlap with the step before or
  after it, a transport time that differs between candidates -- or when a user `NoOverlap`
  names it. `ScheduleCpBuilder::choices` lists the activities that choose and their
  candidates. With u-metaheur's `BranchAndBoundSolver` this solves the flexible job shop
  exactly; `SimpleCpSolver` places each such activity on the candidate that ends first.
- GA: crossover recombines the machine assignments. Each of POX, LOX and JOX copied the
  first parent's MAV into its child unchanged, so an assignment changed only by the
  one-gene MAV mutation; where the parents differ, each child now takes either parent's
  resource with even odds (uniform crossover). On Brandimarte's flexible job shops mk01-mk10
  (200 generations, seed 1) the mean gap to the best known makespans drops from 16.5 % to
  12.1 %. Problems where no activity chooses among resources draw nothing extra and give the
  same results.
- **Breaking:** `ga::ScheduleChromosome::with_load_balancing(activities, time_on, rng)` takes
  the activity's time on a resource instead of the (unread) resource capacities, and puts each
  activity on the candidate where it would end the least loaded -- that resource's load plus
  the activity's time on it -- taking tasks in a random order (Zhang, Gao & Shi 2011's global
  selection). It used to pick the least-loaded candidate and add the activity's base duration
  whatever the resource. With the crossover above, mk01-mk10's mean gap is 6.9 % (mk01, mk03,
  mk08 at the optimum).
- GA: where activities choose among resources, the local search may also move a critical
  activity to another of its candidates (inserted where its start falls in that resource's
  sequence; moving it back is taboo for six steps), and the chromosome takes the new
  assignment with the order (Mastrolilli & Gambardella 2000's assignment move). mk01-mk10's
  mean gap drops to 2.6 % (mk04 and mk09 now at the best known); a 200-generation run takes
  longer on large instances (mk10: 3 s -> 60 s) -- a time limit bounds it as before. Problems
  without a choice of resource search exactly as before.

### Added

- `examples/taillard.rs` reads flexible job-shop instances (`.fjs`, Brandimarte's format) and
  gives a warm-started exact search the machines the GA chose.

## [0.31.0] - 2026-10-28

Depends on u-numflow 0.15 and u-metaheur 0.15 (whose CP types `cp::ScheduleCpBuilder::solve`
takes and returns).

### Fixed

- `cp::ScheduleCpBuilder`: an activity eligible for several resources occupies only the one
  it is reported on (its first eligible resource, whose duration it takes). Each of its
  eligible resources had a no-overlap constraint over it, so the model kept every one of them
  busy for its span and delayed the other activities there for nothing.

### Changed

- `cp::ScheduleCpBuilder` documents which models u-metaheur's exact `BranchAndBoundSolver`
  solves (no overlapping steps, no second no-overlap constraint over an activity), with a
  runnable example.

## [0.30.2] - 2026-10-27

Depends on u-numflow 0.14 and u-metaheur 0.14.

### Added

- `VERSION`: the crate's own version (`CARGO_PKG_VERSION`) as a constant at the
  crate root, so a consumer can report what it was built against without
  reading a lock file -- which names the wrong version once the crate is linked
  from another package.

## [0.30.1] - 2026-10-20

Depends on u-numflow 0.14 and u-metaheur 0.14.

### Fixed

- Times that added up past what the engine's 64-bit milliseconds hold (processing
  times of a few 1e15 seconds, or a finite value like 1e300 standing in for
  "never") overflowed: a panic in a debug build and, in a WebAssembly release build,
  a wrapped negative time. `run_schedule`, `search_schedule`, `solve_jobshop` and
  `check_jobshop` now refuse a request whose times add up to more than about 2.3e15
  seconds (73 million years): `parameter_out_of_range`, `parameter: "total_time"`.
- `RuleEngine` decided that two scores were tied when they differed by less than an
  absolute 1e-9. A ratio rule's score shrinks as the jobs get longer (`WSPT` scores
  `w / p` with `p` in milliseconds, about 4e-9 for a three-day job), so jobs of
  three and four days were tied and left in the order they arrived in, and a
  schedule changed with the unit its times were given in. Scores are now tied when
  they differ by less than 1e-9 of the larger one.

## [0.30.0] - 2026-10-19

Depends on u-numflow 0.14 and u-metaheur 0.14.

### Added

- `search_schedule(input, search?)` (WebAssembly): searches the order
  `run_schedule` dispatches in -- a biased random-key genetic algorithm whose
  keys the dispatcher decodes -- and returns the better of the best keyed
  schedule and `config.rule`'s own, never worse than `run_schedule`, with its
  cost, the rule's cost, the generations run and why it stopped. `search`
  takes the population, the generation and stagnation budgets, a seed, a time
  limit and the weight of tardiness against makespan.
- **Breaking:** `Activity::overlap` (`models::Overlap { start_after,
  finish_after_ms }`): a step that overlaps the previous step of its task, as
  when the work moves on in transfer batches. It may start once
  `start_after` (a share in `[0, 1]`) of the previous step's scheduled span
  has passed, and ends no earlier than the previous step's end plus
  `finish_after_ms` -- the transport between their resources adding to both.
  `SimpleScheduler` (and `DispatchSearch`) and the genetic algorithm's two
  decoders and local search place by both bounds, holding back a step that
  would end too early; the CP model states both as one end-to-start delay,
  which may be negative (exact, since its spans are fixed); and the
  feasibility check reports either
  bound broken as a `PrecedenceViolation`. `Problem::new` refuses an overlap
  on a task's first step (`invalid_option`), a share outside `[0, 1]` or a
  negative lag (`parameter_out_of_range`). A new public field: a struct
  literal of `Activity` needs it.
- **Breaking:** `Activity::split` (`models::Split { max_parts, min_part_ms,
  part_overhead_ms }`) lets an activity's processing be split into parts --
  on several resources at once, or at different times -- and
  `Assignment::part` (`models::Part { index, work_ms }`) says which part an
  assignment is and how much of the processing it does. `Activity::part`
  is the part as an activity of its own: its share of the processing, each
  resource's own time in the same proportion, and after the first part the
  split's overhead (not replaced by a changeover, not divided by a speed).
  The feasibility check judges each part on its own (requirements, time,
  calendars) and the parts together: at most `max_parts`, each a different
  one, doing exactly the activity's processing, each at least `min_part_ms`
  when there are several, none beside a whole placement. `Problem::new`
  refuses `max_parts` below 1 and a negative `min_part_ms` or
  `part_overhead_ms` (`parameter_out_of_range`). Splitting is allowed, not
  required: a whole placement still passes. `SimpleScheduler` (and
  `DispatchSearch`) split: for each number of parts it tries the work in
  equal parts -- each going where it fits first, the parts before it booked
  -- and divided so the parts end together (a resource free later, or
  slower, gets less), and keeps whichever placement, whole or split, ends
  first (the fewer parts on a tie). The genetic algorithm and the CP model
  place every activity whole.
- The feasibility check judges the start of each part of the next step on
  its own: a part waits for the work to reach its resources only, not the
  longest move to any of the step's resources (one piece for a whole
  activity, as before).
- `solve_jobshop` and `check_jobshop` (WebAssembly): an operation's
  `overlap: { start_after, finish_after? }` (seconds) -- it starts once
  `start_after` of the job's previous operation has passed and ends no
  earlier than `finish_after` after it. Refused on a job's first operation
  (`invalid_option`, `parameter: "overlap"`) and out of range
  (`parameter_out_of_range`, `parameter: "overlap.start_after"` /
  `"overlap.finish_after"`, `activity` the step).

### Fixed

- The genetic algorithm's local search no longer lengthens a schedule whose
  activities wait for `predecessors` in other tasks. Its timing of a swap left
  those predecessors out, so a swap that looked shorter decoded longer (28 of
  200 improvements on random job shops with such predecessors); it now waits
  for them, as the decoders do, and follows them along the critical path.

### Changed

- **Breaking:** a task's steps run in `sequence` order everywhere.
  `Problem::new` keeps each task's activities sorted by `sequence` and refuses
  two activities of one task with the same `sequence` (`duplicate_id`,
  `ValidationErrorKind::DuplicateSequence`). The schedulers (`SimpleScheduler`,
  the genetic algorithm, the CP model) used to read the order the activities
  were listed in, while the feasibility check read `sequence` -- a task listed
  out of order was scheduled in one order and checked in the other.

## [0.29.0] - 2026-10-18

Depends on u-numflow 0.14 and u-metaheur 0.14.

### Added

- `models::joint_working_spans(calendars, start, end)`: the stretches of
  joint working time within a range — where resumable work placed on it
  actually runs, the gaps being its pauses. A sibling of `joint_work_end`
  and `joint_available_ms`.

### Fixed

- **`SimpleScheduler` now waits for an activity's `predecessors`**, in any
  task (and so does `DispatchSearch`, which decodes with it). It used to read
  only the order of a task's own activities, so an activity naming one of
  another task's started at once; the feasibility check reported it as a
  `PrecedenceViolation`. A predecessor left unplaced does not hold its
  successors back, as an unplaced step of a task does not hold the next.
- **The genetic algorithm (`ga::SchedulingGaProblem`) and the CP model
  (`cp::ScheduleCpBuilder`) keep `predecessors` too.** Both decoders place an
  activity only once its predecessors are placed, and not before they end —
  the order-based one reading the chromosome's order in a precedence-feasible
  order (a serial schedule generation scheme), the active one leaving an
  activity out of the conflict set until then; the CP model states each as a
  precedence constraint. Both ordered a task's activities only, so a schedule
  they built from a `Problem` with cross-task predecessors could break them.

### Changed

- `Problem::new` (`validate_input`) refuses a precedence cycle that runs
  through the order of a task's activities as `CyclicDependency` — an
  activity waiting for a later activity of its own task, or two tasks each
  waiting for the other's later step. Such a problem was accepted, and no
  schedule could keep it.

## [0.28.0] - 2026-10-18

Depends on u-numflow 0.14 and u-metaheur 0.14.

### Added

- An activity's own calendar: `Activity::with_calendar` (held in
  `Activity::calendar`). `SimpleScheduler` runs the activity only within it,
  on top of its resources' calendars — a resumable one pauses outside it too.
  The feasibility check reports work outside it as a `TimeWindowViolation`,
  and `Problem::new` refuses a reversed period in it as
  `ValidationErrorKind::ReversedActivityCalendarPeriod` (code
  `invalid_calendar_period`, with `activity` in place of `resource`).
- `Schedule::time_only` — one `TimeOnlySpan` (activity, step, task, start,
  end) for each activity that holds no resource — and
  `Schedule::time_only_for_activity`.
- `scheduler::DispatchSearch`: a biased random-key genetic algorithm over the
  order `SimpleScheduler` takes the tasks in. Each task gets a key, and a
  chromosome is decoded by the scheduler with the keys as its rule, so every
  schedule it considers keeps what the dispatcher keeps (calendars, several
  requirements at once, usages, companions, transport times, releases).
  `search` returns a `DispatchSearchResult` — the better of the best keyed
  schedule and the scheduler's own, its cost (makespan and total tardiness
  weighted by `with_tardiness_weight`), the scheduler's own cost, the
  generations and the stop reason. The population starts from the tasks in
  priority order.

### Changed

- **Breaking**: an activity with no resource requirements takes its time in
  `SimpleScheduler`. It starts when its task reaches it (and not before its
  release), within its own calendar if it has one, and the task's next
  activity starts after it; it is reported in `Schedule::time_only`. Before,
  it was skipped: it took no time, and the activity after it could start
  where it should have been running. `makespan_ms` and
  `task_completion_time` count these spans.
- The feasibility check holds activities without resources to the same
  rules — one span, at least its time long (resumable: in its own working
  time), not before its release, in order with its task — and reports one
  with no span as a `TimeWindowViolation`. The GA decoders and the CP builder
  still leave such an activity out, so their schedules now say so.
- A resumable activity is placed against the joint working time of its
  resources (and its own calendar) laid out once, not once per candidate
  start. With calendars a year long that never work together, finding that
  out used to take time in the number of candidate starts squared; it is now
  one pass.
- `SimpleScheduler` decides faster on problems with many tasks waiting at
  once: the count of other waiting tasks that want an activity's next
  resources (WINQ) compares resource sets as bits instead of resource ids,
  and a resource timeline keeps its booked time and latest end instead of
  summing its bookings each decision. On 600 activities over 10 machines
  with 6 candidates each, a schedule takes 193 ms instead of 300 ms; the
  schedules are the same.

## [0.27.0] - 2026-10-18

Depends on u-numflow 0.14 and u-metaheur 0.14.

### Added

- Transport times between resources: `Resource::with_transport_to(to, ms)`
  (held in `Resource::transport_ms`, read with `Resource::transport_to`) — when
  a task's next activity runs on `to`, it starts no earlier than the previous
  activity's end plus the time (transportation times between machines, `t_kl`).
  Over several resources the longest pair counts (`transport_between`).
  `SimpleScheduler` takes, at the same start, the resource the work reaches
  first; the GA decoders and local search, the CP builder (on the resource it
  reports) and the feasibility check (as a precedence violation) all read it.
  `Problem::new` refuses a transport time to an unknown resource or to itself
  (`InvalidTransportTarget` — `invalid_resource_reference`) and a negative one
  (`NegativeTransport` — `parameter_out_of_range`).
- WebAssembly `solve_jobshop` / `check_jobshop`: `transport_times`
  (`[{ from, to, time }]`, seconds) — a pair given twice is refused as
  `duplicate_id` (`entity` `transport_time`), an unknown machine or a machine
  to itself as `invalid_resource_reference` (new field `to`), a negative time
  as `parameter_out_of_range`.

- How much of a resource an activity takes: `ResourceRequirement::usage`
  (`with_usage`, default 1) — a resource carries activities at once while
  their usages sum to at most its capacity (an operator at capacity 10 runs two
  activities of usage 5 side by side). `Activity::usage_on(resource)` reads it
  for the resource an activity runs on. `SimpleScheduler` books it, the
  feasibility check sums it against capacity (`capacity_exceeded` reports the
  peak load), `Problem::new` refuses a usage below 1 (`UsageOutOfRange` —
  `parameter_out_of_range`). The GA decoders and the CP builder hold each
  resource for one activity at a time, as they did — their schedules stay
  within any capacity.

- Rules chosen decision by decision: `SimpleScheduler::with_rule_policy`
  takes a `RulePolicy` (any `Fn(&Decision) -> RuleEngine`) and asks it for
  the engine at each conflict, given the `Decision` — every task, the ones
  waiting, the ones competing and the `SchedulingContext`. A rule for the
  start of the horizon and another once tasks run late, say, with the
  conditions the caller's. It and `with_rule_engine` replace each other.

- A release for one activity: `Activity::with_release_time` (held in
  `Activity::release_time`) — it starts no earlier than that, on top of its
  task's release. Every scheduler reads it; the feasibility check reports an
  earlier start as `EarlyStart`. WebAssembly `solve_jobshop` /
  `check_jobshop`: `operations[].release_time` (seconds).

### Changed

- **Breaking:** `Resource` has a `transport_ms` field, `ResourceRequirement` a
  `usage` field, `Activity` a `release_time` field, and `ValidationErrorKind`
  the variants
  `InvalidTransportTarget`, `NegativeTransport` and `UsageOutOfRange` — a
  struct literal or an exhaustive `match` must name them.
- **Breaking:** `ResourceTimeline::fits`, `earliest_fit`, `earliest_resumable`,
  `is_free` and `book` take the units to fit or book; `booked_ms` is booked
  unit-time (length × units).
- `ResourceRequirement::quantity` is documented as what it always was: the
  number of different resources taken at once.
- `SimpleScheduler` is faster, with the same schedules: a waiting task keeps
  its offer until a booking on a resource it holds (or a candidate with a
  transition matrix) can change it — a booking only makes a resource later —
  and a capacity-1 resource answers in O(log K) whether an interval is free
  and, without a calendar, finds its earliest gap in one pass. On Taillard
  ta01/ta11/ta21 dispatching takes 4–8 ms where 0.26.0 took 13–32 ms; on a
  1,000-operation request with 11 alternative machines per operation, 14.7 s
  became 3.4 s (release build). The `SchedulingContext` it builds fills the
  per-task entries (remaining work, arrival, WINQ, imminent activity) for the
  tasks competing at the decision — the ones the rules judge.

## [0.26.0] - 2026-10-18

Depends on u-numflow 0.14 and u-metaheur 0.14.

### Added

- Processing time that depends on the resource: `Activity::with_speed_on`
  (processing ÷ speed on that resource) and `Activity::with_duration_on` (a
  duration of its own there), held in `Activity::resource_timings`
  (`ResourceTiming::Speed` / `ResourceTiming::Duration`).
  `Activity::duration_on(resources)` is the rule every scheduler reads: the
  speeds of the resources an activity runs on multiply, a resource with a
  duration of its own sets the whole time, the result is rounded to the
  nearest millisecond. `SimpleScheduler` keeps its non-delay choice — the
  earliest start, then the faster resource at the same start; the GA decoders
  and local search, the CP builder and the feasibility check all use it.
  `Problem::new` refuses a speed that is not finite and `> 0`
  (`SpeedOutOfRange` — `parameter_out_of_range`), a negative duration and a
  timing for an unknown resource.

- Resumable activities: `Activity::resumable()` lets the work pause while its
  resources are not all in working time and resume after, the resources held
  across the pause; the work advances only in their joint working time
  (`joint_work_end`, `joint_available_ms`). `SimpleScheduler` places it, and
  the feasibility check judges such an assignment by the joint working time in
  its span instead of requiring one unbroken stretch.
  `ResourceTimeline::earliest_resumable`, `calendar` and `is_free`.

- WebAssembly `solve_jobshop`: an operation's `machine_times` — its processing
  time on particular candidate machines (a flexible job shop's per-machine
  times), in place of `processing_time` there. A key that is not one of the
  operation's machines is `invalid_resource_reference`, a time below 0
  `parameter_out_of_range` (`parameter` `machine_times`, with `activity` and
  `resource`).
- Companion resources: `Resource::with_companion` — a resource held together
  with this one whenever an activity runs on it (a robot and its cell).
  `SimpleScheduler` takes a candidate only when its companions are free too and
  books them (an assignment each, same span, no setup); the feasibility check
  counts them as no unit and reports a resource used without its companion.
  An unknown companion, or a resource naming itself, is refused
  (`InvalidCompanion` — `invalid_resource_reference`, field `companion`).
- Initial setup: `TransitionMatrix::with_initial` / `set_initial(category, ms)`
  — the setup before a resource's first activity, from its initial state
  (Allahverdi's `s_0j`). It was always 0; it still is unless set.

### Fixed

- The GA scheduled every activity with its own duration on every resource:
  per-resource processing times (`with_process_times`) only chose the
  resources of a quarter of the first population, so a schedule's times
  disagreed with the ones the problem declared.

### Removed

- **Breaking:** `SchedulingGaProblem::process_times` and
  `with_process_times` — give the times on the activities
  (`with_speed_on` / `with_duration_on`), where every scheduler reads them.
  `ScheduleChromosome::with_shortest_time` takes the processing time as a
  function of (activity index, resource) instead of a map.

## [0.25.0] - 2026-10-18

Depends on u-numflow 0.14 and u-metaheur 0.14.

### Changed

- The GA's local search forbids undoing a swap for six steps, not eight (the value
  Nowicki & Smutnicki use over thousands of steps; a chromosome gets 60 here). On
  Taillard's 40 job-shop instances (200 generations, seed 1) the mean gap to the best
  known makespan is 4.9 % at 3 steps, 4.3 % at 5, 4.5 % at 6, 4.7 % at 8, 4.9 % at 12
  and 5.2 % at 24.

## [0.24.0] - 2026-10-17

Depends on u-numflow 0.14 and u-metaheur 0.13.

### Changed

- The GA's local search is a taboo search: each step makes the best block-edge
  swap even when it lengthens the schedule, undoing a swap is forbidden for eight
  steps, and the best sequences seen are written back. A plain descent stopped in
  the first local optimum, so raising `local_search_steps` hardly helped. The
  default is now 60 steps (was 20): on Taillard's 40 job-shop instances the GA's
  mean gap to the best known makespan falls from 10.0 to 4.7 %, in about 12 s per
  instance instead of 4 s; 20 steps give 7.4 % in 7 s and 200 steps 3.9 % in 15 s.
  `local_search_steps` 0 still turns the search off.
- `solve_jobshop` takes `ga_config.local_search_steps` (a whole number from 0,
  default 60), the knob that trades the schedule's length for the run's.

## [0.23.0] - 2026-10-17

Depends on u-numflow 0.14 and u-metaheur 0.13.

### Changed

- The GA improves each child of a crossover and each mutated chromosome with a
  local search on the critical path (Nowicki & Smutnicki 1996, neighbourhood
  N5): it swaps the first two and the last two activities of each block of the
  longest chain on one machine, ranks the swaps by the longest path they leave
  through the two (Taillard 1994), times the best three, keeps the swap that
  lowers the fitness most and repeats, up to `local_search_steps` swaps (20),
  then writes the improved order back into the chromosome. On Taillard
  `ta01`–`ta40` (population 50, 200 generations, seed 1) the mean makespan gap
  falls from 16.4 % to 10.0 % (MWKR 21.9 %), at least as good as MWKR on all 40
  instances and no longer than before on 39, in about 3.8 s per instance (1.3 s
  before). Rust: `SchedulingGaProblem::local_search_steps` and
  `with_local_search_steps`; 0 gives the search of 0.22.0.

## [0.22.0] - 2026-10-17

Depends on u-numflow 0.14 and u-metaheur 0.13.

### Changed

- The GA decodes a chromosome two ways and keeps the shorter schedule: in the
  order of its OSV as before, and as an active schedule (Giffler & Thompson
  1960) that lets an activity use the idle time before a longer one when that
  delays nothing. On Taillard `ta01`–`ta40` (population 50, 200 generations,
  seed 1) the mean makespan gap falls from 19.7 % to 16.4 % (MWKR 21.9 %), at
  least as good as MWKR on all 40 instances, in about 1.7 s per instance (2.6 s
  before). The decoders work on indices rather than ids, which is where the
  time went. Rust: `SchedulingGaProblem::decode_semi_active` and
  `decode_active`; `decode` is the better of the two.

### Fixed

- A seeded GA run repeats. POX crossover drew its sample from the task ids in
  a hash map's order, which differs from run to run, so the same seed ended on
  different schedules (1397, 1405, 1412 on one instance).
- `run_schedule` reports `machine_utilization` for every machine, one machine
  included. It used to leave the field out when `num_machines` was 1 (and
  returned an empty list for a schedule of zero length), so a caller charting
  busy time re-summed the schedule in exactly that case. The README example
  already showed the entry.
- The GA (`SchedulingGaProblem`, and so `solve_jobshop`) starts from the
  dispatching rules' schedules — MWKR, SPT, LPT, FIFO, LWKR, and EDD and ATC
  when a task has a deadline — beside random chromosomes. From random ones
  alone it ended worse than a single dispatching rule: on Taillard
  `ta01`–`ta40` (population 50, 200 generations) its mean makespan gap was
  33.0 % against MWKR's 21.9 %; seeded it is 19.5 %, at least as good as MWKR
  on every instance. Rust: `SchedulingGaProblem::chromosome_of` writes a
  schedule as a chromosome that decodes no longer.

### Added

- `examples/taillard.rs` measures the GA too (`GA`, or `GA@<ms>` for a time
  limit).

## [0.21.0] - 2026-10-16

Depends on u-numflow 0.14.

### Changed

- **Breaking** `SimpleScheduler` dispatches operation by operation, without
  delay: whenever a resource could start work, the rule (or task priority)
  chooses among the activities that can start then, judged on a
  `SchedulingContext` filled for that decision — the time, each task's
  imminent activity, work left, arrival in the queue, the queue at its next
  resource, the competitors' average imminent operation, and planned resource
  utilization. It used to sort whole tasks once at the start with an empty
  context and place them one after another, so LWKR ordered like SPT, MWKR
  like LPT, WINQ and LPUL like input order, ATC normalized each task's slack by
  its own processing time, CR/MST/S-RO never saw the clock move, and a machine
  could idle waiting for a preferred task not yet released. Mean makespan gap
  on Taillard `ta01`–`ta40`: MWKR 55.3 % → 21.9 %, SPT 73.0 % → 30.3 %.
- `run_schedule` runs on the same scheduler (its own single- and
  parallel-machine simulations are gone), with the same decision-time rules.
- SPT, LPT, WSPT and ATC read the imminent operation's processing time; ATC's
  slack subtracts the work left and divides by `k` × the competitors' average;
  S/RO counts the operations left; LPUL reads the imminent activity's
  resources. With an empty context each rule reads the task as a whole, as
  before.
- **Breaking** `SchedulingContext` has an `imminent_activity` field (and
  `with_imminent_activity`, `imminent`, `processing_time_ms`,
  `remaining_work_ms`, `remaining_operations`).
- Equal earliest starts on several eligible resources go to the resource
  declared first (it was the lexicographically smallest id, so `M10` beat
  `M2`).

### Added

- `RuleEngine::best_of` — the highest-priority task among given candidates.
- `examples/taillard.rs` — measures the rules on Taillard's job-shop instances.

## [0.20.0] - 2026-10-16

Depends on u-metaheur 0.12 and u-numflow 0.13.

### Fixed

- A result the package fails to hand back to JavaScript is refused as
  `internal`, not as `malformed_input` with `parameter: "result"` — the fault
  is the package's, not the caller's input.

## [0.19.0] - 2026-10-16

### Added

- `solve_jobshop` reports how late each job is: `jobs` (`{ id, completion,
  tardiness }` in request order) and `total_tardiness`, in seconds — the
  tardiness the search weighs through `tardiness_weight`, which the answer did
  not carry. Rust: `tardiness_ms` and `Task::tardiness_ms`, the one definition
  of tardiness behind the KPIs, the GA fitness, the feasibility check and every
  reported value.
- `codes()`: every refusal `code` the package throws (with the fields that can
  come with it) and every `check_jobshop` violation `code`, as data —
  `{ refusals: [{ code, fields }], violations: [{ code, fields, checkers }] }` —
  built from the tables the refusals and violations are built from, so a caller
  that translates codes can check its list against the package's rather than
  parse the README.

### Fixed

- The README's refusal table now lists every code the package throws:
  `invalid_resource_reference`, `invalid_predecessor`, `cyclic_dependency`,
  `invalid_calendar_period` and `internal` were missing. A test keeps the tables
  and `codes()` equal.
- A problem refused with no finding is `internal`, not the undocumented
  `invalid_input` (no input reaches it).

## [0.18.0] - 2026-10-15

### Added

- **A job-shop schedule checker on the wire**: WASM `check_jobshop({ problem,
  solution })` — `problem` is the `solve_jobshop` input, read the same way;
  `solution` is `{ schedule, makespan? }` — answers `{ feasible, violations:
  [{ code, entity, message }] }` from the library's own `check_schedule`, plus
  `makespan_mismatch` for a reported makespan other than the latest end. Every
  schedule `solve_jobshop` returns checks clean.
- `solve_jobshop` says why its search stopped: `stop_reason` —
  `"iteration_limit"` when it ran its `max_generations`, `"no_improvement"`
  when it stalled first, `"completed"` for a problem with no jobs (the
  `StopReason` vocabulary of `u-metaheur`'s runners).

- `check_schedule` judges each assignment against its activity: an assignment
  under a model task must name one of that task's activities (`UnknownActivity`
  — also when an activity is assigned more times than its requirements take
  units), last at least its recorded setup + processing + teardown
  (`DurationTooShort`), and start no earlier than its task's release time
  (`EarlyStart`). An assignment under a task the model does not have — a pinned
  booking — still counts against capacity and calendars only.

- `TransitionMatrixCollection::setup_ms(resource, previous_category, category,
  own_setup_ms)`: the setup an activity incurs — the changeover where the
  resource has a transition matrix (none before its first activity), the
  activity's own setup elsewhere. `SimpleScheduler` and the GA place by it.

### Fixed

- The GA and CP schedulers dropped an activity's own setup and teardown: an
  activity of setup 100, processing 1000 and teardown 50 ms was scheduled for
  1000 ms (GA: plus a changeover only where one applied; CP: processing only).
  Both now schedule the whole span — the GA takes the resource's changeover
  where it has a transition matrix and the activity's setup otherwise, as
  `SimpleScheduler` does, and CP records the activity's setup on the
  assignment. **Breaking:** `ga::ActivityInfo::process_ms` is replaced by
  `duration: ActivityDuration`.

## [0.17.0] - 2026-10-14

### Added

- **WASM `available_rules()`**: every dispatching rule `run_schedule` takes, with
  the `config` settings it reads (`[{ name: "ATC", reads: ["num_machines",
  "atc_k"] }, ...]`, typed `RuleInfo[]`). It is made from the same table as the
  refusal of a setting the rule does not read, so a form can show `atc_k` only
  for the rules that read it without restating which.

### Changed

- **Breaking:** removed `ConstraintViolation`, `ConstraintViolationType` and
  `ViolationSeverity`. No scheduler or check produced them; a schedule's
  findings are `schedule::Violation` / `ViolationType`.
- **Breaking:** a job with no operations is refused as `empty_input` — the
  shared reason for an input with nothing in it — with `parameter`
  `"operations"` beside the job's `task` id (was `empty_task`).
  `ValidationErrorKind::EmptyTask` is unchanged; its `code()` is `empty_input`.
- **Breaking:** a requirement that lists no `candidates` is filled only by
  resources whose `resource_type` equals its own (and that hold its
  `required_skills`). It used to accept any resource with the skills, whatever
  its type, although the field documentation promised "any resource of the
  correct type". A requirement that lists candidates still takes exactly those,
  whatever their type. `SimpleScheduler`, the GA, the CP builder and the
  feasibility checker apply the same rule, `ResourceRequirement::accepts`; the
  GA and the CP builder used to see no resource at all for a requirement
  without candidates.
- **Breaking:** `Resource::resource_type` is a `String` from the same vocabulary
  as `ResourceRequirement::resource_type`; the `ResourceType` enum is removed,
  and so are `Resource::primary`, `Resource::secondary` and `Resource::human`.
  Migration: `Resource::primary("M1")` → `Resource::new("M1", "Machine")` — use
  the type name your requirements ask for.
- **Breaking:** skills are names. `Resource::skills` is a `Vec<String>`,
  `Resource::with_skill(name)` takes no level, and the `Skill` type,
  `Resource::skill_level` and the `SkillLevelOutOfRange` validation finding are
  removed — no solver read the level. Migration: drop the level argument.
- **Breaking:** removed fields no solver or check read: `Resource::efficiency`
  (`with_efficiency`), `Resource::cost_per_hour` (`with_cost`),
  `Activity::splittable` and `Activity::min_split_ms` (`with_splitting`).
- **Breaking:** removed `ActivityTimeConstraint` with the `ConstraintType` and
  `TimeWindowViolation` types only it produced. No scheduler or check read it;
  use `Task::deadline` / `Task::release_time` or `Constraint::TimeWindow`.
- **Breaking:** `Activity::candidate_resources()` is replaced by
  `Activity::eligible_resources(&resources)`, which applies the rule above, and
  `ga::ActivityInfo::from_tasks(&tasks)` by `ActivityInfo::from_problem(&problem)`.
- **Breaking:** WebAssembly: `run_schedule` refuses `config.atc_k` given with a
  rule other than `ATC` as `invalid_option` (`parameter: "config.atc_k"`,
  `rule`); it used to be ignored. Under `ATC`, an `atc_k` that is not above 0 is
  `parameter_out_of_range` (`exclusive_min: 0`). Leaving it out keeps the
  default 2.

## [0.16.1] - 2026-10-13

Depends on u-numflow 0.12.

## [0.16.0] - 2026-10-13

Depends on u-numflow 0.11 and u-metaheur 0.8.

### Changed

- **Breaking:** WebAssembly: a `parameter_out_of_range` refusal carries an open
  (excluded) bound as `exclusive_min` / `exclusive_max` instead of `min` / `max`.
  A job or task `weight` that is not above 0 is refused with
  `{ min: null, max: null, exclusive_min: 0 }` — it used to say `min: 0`, as if
  0 were accepted. `min` and `max` are still always present and now hold closed
  bounds only; the `exclusive_*` fields appear only on an open end, so refusals
  with closed bounds (`processing_time` below 0, `config.num_machines` below 1,
  `ga_config.mutation_rate` outside [0, 1]) keep their shape.
- A GA setting the runner refuses forwards the runner's `exclusive_min` /
  `exclusive_max` beside `min` / `max`.
- **Breaking:** WebAssembly: `config.num_machines`, the job-shop `num_machines`,
  `ga_config.population_size`, `ga_config.max_generations` and `ga_config.seed`
  are read as whole numbers rather than unsigned integers, so a negative value is
  refused by the range check like a too-small one — `config.num_machines: -1` is
  `parameter_out_of_range` `{ parameter: "config.num_machines", min: 1, max: null,
  got: -1 }`, as `0` is, and a negative seed `{ min: 0 }` — instead of
  `malformed_input` ("invalid value: integer `-1`, expected usize"). A value with
  a fractional part (`2.5`) stays `malformed_input`, naming the field and saying
  it must be a whole number.

## [0.15.0] - 2026-10-07

Depends on u-numflow 0.10 and u-metaheur 0.7.

### Added

- A refusal from the problem check carries `errors`: every finding with its own
  `code`, `message` and fields (`task`, `id`, `activity`, …). `code` and the
  top-level fields stay the first finding's; only the message named the others
  before.

### Changed

- GA settings the runner refuses name their field: a value outside its range is
  `parameter_out_of_range` with `parameter` (`ga_config.population_size`), `min`,
  `max` and `got`; a setting wrong only beside the others is `invalid_option` on that
  field. Both were `invalid_option` on `ga_config` with the reason in the message.

## [0.14.1] - 2026-10-07

### Fixed

- WebAssembly: a value of the wrong type inside an argument -- a `null` or a
  string where a number belongs (`jobs[1].processing_time`), or a missing field -- is refused as
  `malformed_input` with `parameter` naming the field and `index` its position in
  its array. It named only the argument ("invalid type: null, expected f64"),
  so a caller could not say which row was wrong.

## [0.14.0] - 2026-10-07

Depends on u-numflow 0.9 (`IntervalSet`) and u-metaheur 0.6.

### Changed

- **Breaking:** `validate_input` (and so `Problem::new`) refuses a resource
  calendar whose time window or blocked period starts after it ends:
  `ReversedCalendarPeriod` (code `invalid_calendar_period`) with the resource,
  the list (`CalendarPeriod::TimeWindow` / `BlockedPeriod`), the index and both
  bounds. Such a period contains no instant, so it used to be skipped without a
  word — a reversed window made the resource unavailable for that shift, a
  reversed blocked period did not block.

### Fixed

- `Calendar::available_time_in_range` counted overlapping blocked periods (and
  overlapping windows) once per period, and subtracted blocked time lying
  outside every window from the window time. A planned and an unplanned stop
  sharing 14 h in a 168 h week gave 124 h available instead of 138 h. It now
  computes `(∪ windows ∩ range) − ∪ blocked` on an interval set, so each
  instant counts once.
- `Calendar::next_available_time` returned `None` when the end of one blocked
  period fell inside another (blocked `[10, 20)` and `[15, 30)`, asked from 12),
  although the calendar is free again at 30. It now returns the first free
  instant after every overlapping or adjacent blocked period.
- The validation messages for an out-of-range skill level and tardiness weight
  had a run of 18 spaces in the middle of the sentence.

## [0.13.0] - 2026-10-04

Depends on u-numflow 0.8 and u-metaheur 0.6.1.

### Changed

- **Breaking (Rust API):** `SchedulingGaProblem::with_tardiness_weight`
  returns `Result` and refuses a weight that is not a number in `[0, 1]`
  (`TardinessWeightOutOfRange`, code `parameter_out_of_range`). It used to
  clamp, so 1.5 ran as pure tardiness and a NaN reached every fitness.
- **Breaking (Rust API):** `Skill::new` and `Resource::with_skill` store the
  level as given, and `validate_input` refuses a level that is not a number in
  `[0, 1]` (`SkillLevelOutOfRange`). A level of 2 used to run as 1.

### Documentation

- The WebAssembly README states that times in seconds are rounded to the
  nearest millisecond, the engine's unit.

## [0.12.0] - 2026-10-03

### Changed

- Depends on u-metaheur 0.6.

- **Breaking:** `PertEstimate::duration_at_confidence` and
  `DurationDistribution::duration_at_confidence` return `Option<i64>`, `None`
  for a confidence level outside [0, 1] (NaN included), or 1 for a log-normal.
  They used to extrapolate past the range (uniform), return an end of it
  (triangular), or the centre (PERT, NaN).

### Fixed

- `validate_input` (and so `Problem::new`) refuses an activity with a negative
  setup, process or teardown time and a resource with capacity below 1
  (`parameter_out_of_range`). Capacity was floored to 1 without a word.
- WASM `solve_jobshop`:
  - a `num_machines` smaller than the number of machines the operations name
    is refused; it used to be ignored. Padding to `num_machines` no longer
    repeats a machine id the operations already use.
  - `ga_config` is checked even when `jobs` is empty; an unknown crossover or
    a population of 0 used to return an empty schedule.
  - a negative `processing_time` is refused (`parameter_out_of_range`, with the
    `activity`).

## [0.11.0] - 2026-10-03

### Added

- `Task::weight` (default 1) and `Task::with_weight` — the weight `w_j` that
  WSPT and ATC read. `validate_input` refuses a weight that is not finite and
  greater than 0 (`ValidationErrorKind::WeightOutOfRange`, code
  `parameter_out_of_range`).
- WASM `run_schedule`: a job's `priority` (integer, default 0), read by the
  `PRIORITY` rule.

### Fixed

- **Breaking:** WSPT and ATC ranked a heavier job later. They derived the weight
  from `Task::priority` as `1000 / (priority + 1)` — lower priority meaning more
  important — while `Task::priority` and the `PRIORITY` rule treat a higher
  value as more important, and the WASM binding stored `weight` as
  `priority = 1000 × weight`. Every unequal pair of weights came out in the
  reverse of Smith's order, and a weight below 0.001 rounded to the most
  important job. Both rules now read `Task::weight`; `priority` no longer
  affects them. Rust callers that encoded importance in `priority` for WSPT/ATC
  set `with_weight` instead; JS callers that compensated by passing `1 / w`
  pass `w` again.
- **Breaking:** WASM `run_schedule` refuses `config.num_machines: 0`, which
  was silently treated as 1, and a job with a negative `processing_time` or a
  `weight` that is not above 0, with `parameter_out_of_range` naming the job by
  `index` and `id`. An unknown `rule` or zero machines is refused even when
  `jobs` is empty.
- **Breaking (WASM):** the `PRIORITY` rule reads the new `priority` field
  instead of `weight`.
- WASM: a NaN or ±Infinity anywhere in an argument is refused with
  `value_not_finite`, with `parameter` the path to it and `index` its position
  in that array. JSON has no such numbers, so it used to reach the wire schema
  as `null` and be refused as `malformed_input` ("invalid type: null, expected
  f64") — the wrong reason, and the library's own non-finite checks behind the
  binding could not be reached.
- WASM `run_schedule` with `config` left out was refused as an unknown rule
  `""`: the omitted object took a derived default that skipped the field
  defaults. It now means the same as `config: {}` — SPT on one machine.

### Documentation

- The README's rule table listed rules that do not exist (SLACK, MOPNR,
  RANDOM) and left out MST, S/RO, WINQ and LPUL.

## [0.10.0] - 2026-09-30

### Added

- `Problem` — tasks and resources that passed `validate_input`. `Problem::new`
  runs the check once and returns every finding.
- `ValidationErrorKind::code()` and `Entity`; `ValidationError` implements
  `Display` and `std::error::Error`.

### Changed

- Depends on u-numflow 0.7 and u-metaheur 0.5.

- **Breaking:** the solvers take only a checked `Problem`:
  `SchedulingGaProblem::new(&problem)`, `ScheduleCpBuilder::new(&problem)`,
  `SimpleScheduler::schedule(&problem, start_time_ms)` and
  `ScheduleRequest::new(problem)` (its `tasks`/`resources` fields are now one
  `problem` field). The check existed but nothing made a caller run it, and the
  solvers look entities up by id: two tasks sharing an id were solved as one,
  and the other was missing from the schedule with nothing saying so. An
  activity naming a resource that does not exist is now refused up front rather
  than scheduled and reported as `RequirementUnfilled`.
- **Breaking:** `ValidationErrorKind` variants carry the ids that locate the
  problem (`DuplicateId { entity, id }`, `InvalidResourceReference { activity,
  resource }`, ...).
- **Breaking:** the WebAssembly functions throw an `Error` carrying a stable
  `code` and the values behind it (`duplicate_id`, `unknown_option`,
  `parameter_out_of_range`, `missing_machine`, ...) instead of a bare string —
  `err.message` reads as before, but `String(err)` now starts with `Error: `.
  The README lists every code and its fields.

- The README says a browser without a bundler is not supported (the package
  loads its `.wasm` through an ES module import, which browsers refuse), instead
  of listing only the environments that work.

## [0.9.0] - 2026-09-30

### Changed

- The publishing workflow runs the README's JavaScript examples against the
  built package before it publishes, so an example that throws is caught
  before a reader copies it.

### Fixed

- The README's JavaScript example imported a default `init` and called
  `await init()`. This package has no default export -- it initialises when it
  is imported, in Node and in bundlers alike -- so the example threw
  `init is not a function` on its first line. It now imports the functions
  directly.
- **A job `id` given to two jobs is refused** by `run_schedule` and
  `solve_jobshop`, naming the id and both positions. `solve_jobshop` used to
  drop one of the two jobs from the schedule without a word; `run_schedule`
  listed both under one name. Input that used to be accepted is now refused.
- The README said a rejected input is returned rather than thrown. Both
  functions throw the message string.
- The README's Rust example did not compile: it imported a
  `DispatchingEngine` and `Rule` that do not exist, called `Activity::new`
  and `Resource::new` with the wrong arguments, and read `validate_input`'s
  `Result` as a list. It now validates and schedules two jobs with
  `SimpleScheduler`. The Quick Start pointed at the git repository instead of
  the published crate.
  The README's Rust examples are now compiled and run with the doc-tests,
  so an example that stops matching the API fails CI.

## [0.8.0] - 2026-09-29

### Changed

- **Every exported WASM function declares its parameter types.** Inputs were
  typed `any`; `run_schedule` takes `ScheduleInput` and `solve_jobshop`
  `JobShopInput`, declared from the structs the binding deserialises, with the
  rule, crossover and mutation as unions of the names accepted. **TypeScript
  code that passed a wrong shape or an unknown name now fails to compile**;
  the runtime path is unchanged.
- The publishing workflow now also fails if an exported function takes a
  parameter typed `any` (`check-typed-dts.sh`).

## [0.7.2] - 2026-09-25

### Fixed

- **`PertEstimate` percentiles stay within the estimate.**
  `duration_at_confidence` (and so `p85`, `p95` and
  `DurationDistribution::Pert`) used the textbook normal approximation
  without bounds, so a low confidence level returned a duration shorter than
  the optimistic estimate: for O = M − s, the 0.1 % point was M − 1.03 s. It
  is now clamped to `[O, P]`, and `probability_of_completion` is 0 before O
  and 1 from P on -- including a zero-width estimate, which divided by zero.
  Inside the interval the textbook values are unchanged; the type
  documentation now says it is the textbook convention, not the Beta-PERT
  quantile.

## [0.7.1] - 2026-09-20

### Added

- **Every exported WASM function declares its return type.** They were typed
  `(...) => any`, with the output's field *names* in the doc comment and the
  element types only in the README -- so a consumer's wrong assumption about a
  result's shape compiled and shipped. `as` is the only thing that can be
  written against `any`, and it is exactly the construct that silences this.

  The declarations are derived from the structs the binding already
  serialises, so there is no second copy to drift: `tsify` emits the interface
  and `unchecked_return_type` names it in the signature. The runtime path is
  unchanged -- same serializer, same bytes. An optional field is declared
  `T | undefined`, which is what the binding sends.

  A publish-path check (`scripts/check-typed-dts.sh`) fails the release if any
  exported function returns `any`, or if a declaration names a type the file
  does not declare. It runs before publishing rather than beside it in CI,
  because the two run on the same push.

  Inputs remain `any`; they are validated at the boundary.

## [0.7.0] - 2026-09-16

### Fixed

- **A job-shop schedule says which step of its job each entry is.** Every row
  of `solve_jobshop`'s `schedule` reported `operation: 1`, whatever step it
  actually was. Machines, start/end times and makespan were all correct, so
  nothing downstream could detect it.

  The cause was two things covering for each other. `ActivityInfo`, which the
  genetic decoder works from, dropped the activity's own id -- so with nothing
  else to hand, the decoder put the *task* id in each assignment's
  `activity_id`, the same string for every step of a job. The WebAssembly
  binding then recovered the step by parsing a trailing number out of that id
  and falling back to `1` when it could not. The CP solver never had the
  defect; it passes the activity id.

### Changed (breaking)

- **`Assignment` carries `sequence: Option<i32>`** -- which step of its task
  the activity is, counting from 1 in the order the task lists them. Both
  solvers set it; `Assignment::new` leaves it `None` and `with_sequence` sets
  it. It is an `Option` rather than a number because a schedule that reports
  every entry as step 1 is exactly the failure above.

- **`ActivityInfo` carries `id`** -- the activity's own id, which it used to
  discard.

- `solve_jobshop`'s `operation` is read from `sequence` rather than parsed out
  of an id. The value and its base are unchanged (counting from 1, in the order
  the job's `operations` array lists them); the README now says so.

## [0.6.1] - 2026-09-15

### Fixed

- Confidence-based durations and on-time probabilities use `u-numflow` 0.6's
  normal quantile and CDF: the quantile was accurate only to 4.5e-4
  (Abramowitz & Stegun 26.2.23) and the CDF to an absolute 7.5e-8; both are now
  accurate to double precision, so these values change in their trailing digits.

## [0.6.0] - 2026-09-07

### Changed (breaking)

- **`rand` is now 0.10** (previously 0.9). `rand::Rng` appears in this crate's
  public signatures, so the two versions are not interchangeable at the boundary
  and callers must move to `rand` 0.10 as well. The generated sequences for a
  given seed are unchanged, so seeded runs reproduce the previous release's
  results.
- **The minimum supported Rust version is now declared as 1.87** and is verified
  by building on that exact toolchain; 1.86 and below fail. The requirement comes
  from this crate's own use of `unsigned_is_multiple_of`, stabilised in 1.87.
  The crate previously declared no `rust-version` at all.
- **`u-metaheur` is now required at 0.4 and `u-numflow` at 0.4** (previously 0.3
  for both), following those crates' own `rand` 0.10 breaks.

### Changed

- **`getrandom` is now 0.4** on WebAssembly targets, reaching the browser entropy
  source through its `wasm_js` crate feature alone. The
  `RUSTFLAGS --cfg getrandom_backend="wasm_js"` that 0.3 required is no longer
  needed.

## [0.5.0] - 2026-07-19

Recorded retroactively: 0.5.0 was released without a changelog entry, and this
one is reconstructed from the release commits (`9ec48f6`, `7576eaf`, `9fca2d8`,
`30ed271`). Dates and contents come from those commits, not from a contemporary
note.

### Added

- `SimpleScheduler::with_fixed_assignments` — seeds the schedule with
  assignments that are fixed in advance ("pins"). At most one pin applies per
  `(activity, resource)` pair. The serial SGS honours a pin all-or-nothing: an
  activity whose pin cannot be placed is skipped rather than partially placed,
  and pins that conflict with each other are reported through the existing
  feasibility annotation as violations rather than being silently dropped.

### Known limitations

- Setup time from `TransitionMatrix` does not participate in pin accounting, so
  a pinned start does not reserve its own changeover window.

## [0.4.0] - 2026-07-18

Closes the model-solver enforcement gap surfaced by a consumer-side
runtime probe: models expressed multi-resource requirements, calendars,
capacities, and duration components, but no solver enforced them and
`Schedule::is_valid()` was vacuously true.

### Added

- `scheduler::ResourceTimeline` — capacity- and calendar-aware booking
  ledger (`earliest_fit`/`fits`/`book`), verified against brute-force by
  property tests.
- `scheduler::{check_schedule, annotate_schedule, FeasibilityInput}` —
  post-hoc feasibility validation filling `Schedule::violations`
  (requirement coverage, simultaneity, skills, capacity incl.
  `Constraint::Capacity` tightening, calendars, precedence, deadlines,
  `TimeWindow`/`NoOverlap`/`Synchronize`).
- `Calendar::interval_fits` — whole-interval working-time check
  (single-window containment semantics).
- `ViolationType::{RequirementUnfilled, TimeWindowViolation,
  SynchronizeViolation}` + `Violation` constructors.
- `Schedule::assignments_for_activity_all` — full assignment set of a
  multi-resource activity.
- `ScheduleRequest::constraints` + `with_constraints` — validated
  post-hoc on `schedule_request` output.
- `TransitionMatrixCollection::has_matrix`.
- Integration + property test suite `tests/enforcement.rs`
  (proptest dev-dependency).

### Changed

- **`SimpleScheduler` now enforces the model** (serial SGS fixed-point,
  Kolisch & Hartmann 1999): an activity books **all** its resource
  requirements (`quantity` units each) for one simultaneous interval;
  calendars and capacities are honored; the occupied span is
  `max(setup) + process + teardown` where setup comes from a resource's
  transition matrix when defined, else `ActivityDuration::setup_ms`.
  Consequences: multi-requirement activities now yield one `Assignment`
  per held resource (`assignment_for_activity` returns the first);
  schedules may differ from 0.3.x where declared constraints were being
  silently ignored. Unfillable requirements leave the activity
  unassigned and are reported as `RequirementUnfilled` instead of being
  silently dropped.
- `SimpleScheduler` output self-annotates via the feasibility checker —
  `Schedule::is_valid()` is now meaningful on this path.

### Unchanged

- GA decode and CP builder enforcement (single-resource, no calendar) —
  see the solver enforcement matrix in the crate docs; run
  `check_schedule` on their output for honest violation reports.
- WASM surface (`run_schedule`, `solve_jobshop`) — separate dispatching
  DTOs, no schema change.

## [0.3.2] - 2026-07-05

### Fixed

- npm: expose the `./package.json` subpath in the `exports` map so tools
  that `require('<pkg>/package.json')` (license scanners, version
  reporters) keep working alongside the conditional exports introduced in
  the previous release (`ERR_PACKAGE_PATH_NOT_EXPORTED`).

## [0.3.1] - 2026-07-05

### Fixed

- **npm packaging — Node-compatible entry.** The npm package previously
  shipped only the wasm-bindgen *bundler*-target output, whose static
  `.wasm` import fails on Node's CJS path (`tsx`/`ts-node` in non-ESM
  packages) with an opaque `SyntaxError: Invalid or unexpected token`.
  The package now additionally ships the *nodejs*-target CJS glue under
  `node/` and routes Node consumers to it via a conditional `exports`
  map (`node` → CJS with filesystem wasm loading, `default` → bundler
  ESM). `require()`, native ESM `import`, and CJS TS runners all work
  without loader hooks. A pre-publish smoke test (CJS `require` + ESM
  `import`) now guards this path in CI. Rust API unchanged.

### Changed

- `u-numflow` dependency `^0.2` → `^0.3` (compatible; 0.3.0 publishes the
  previously-unreleased `wasm` feature and input-validation hardening —
  no API used by this crate changed).


## [0.3.0] - 2026-06-12

### Changed — BREAKING (WASM)

- WASM input/config objects (`run_schedule`, `solve_jobshop` — including nested
  job, operation, and `ga_config` objects) now **reject unknown keys** with an
  explicit `unknown field` error instead of silently ignoring them
  (`serde(deny_unknown_fields)`). Remove any extra keys when upgrading.

### Changed

- Dependency: `u-metaheur` `^0.2` → `^0.3`.

### Fixed

- Latent test defect (wasm feature only): minimal jobshop GA test used
  population 4 with the default elite ratio, flooring to 0 elites, which
  `GaConfig::validate` rejects.

## [0.2.3] - 2026-06-10

### Changed

- WASM: dropped legacy `*_json` parameter-name suffixes — exported functions
  take native JS objects/arrays, and JSON-string arguments are now rejected
  early with a descriptive error.

## Earlier releases

- 0.2.2 — 2026-03-09
- 0.2.1 — 2026-03-08
- 0.2.0 — 2026-03-08
