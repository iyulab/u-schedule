# u-schedule

**Scheduling framework in Rust**

[![Crates.io](https://img.shields.io/crates/v/u-schedule.svg)](https://crates.io/crates/u-schedule)
[![docs.rs](https://docs.rs/u-schedule/badge.svg)](https://docs.rs/u-schedule)
[![CI](https://github.com/iyulab/u-schedule/actions/workflows/ci.yml/badge.svg)](https://github.com/iyulab/u-schedule/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

## Overview

u-schedule provides domain models, constraints, validation, dispatching rules, and a greedy scheduler for scheduling problems. It builds on `u-metaheur` for metaheuristic algorithms and `u-numflow` for mathematical primitives.

## Modules

| Module | Description |
|--------|-------------|
| `models` | Domain types: `Task`, `Activity`, `Resource`, `Schedule`, `Assignment`, `Calendar`, `Constraint`, `TransitionMatrix` |
| `problem` | `Problem` — tasks and resources that passed validation; the only input the solvers take |
| `validation` | Input integrity checks: duplicate IDs, DAG cycle detection, resource reference validation |
| `dispatching` | Priority dispatching rules and rule engine |
| `scheduler` | Greedy scheduler and KPI evaluation |
| `ga` | GA-based scheduling with OSV/MAV dual-vector encoding |
| `cp` | CP formulation (`ScheduleCpBuilder`) — solved exactly by u-metaheur's `BranchAndBoundSolver`, an activity with several candidate resources choosing among them (the flexible job shop) |

## Dispatching Rules

| Rule | Description |
|------|-------------|
| SPT | Shortest Processing Time — of the imminent operation |
| LPT | Longest Processing Time — of the imminent operation |
| EDD | Earliest Due Date |
| FIFO | First In First Out — by arrival in the queue (release, or end of the previous operation) |
| MST | Minimum Slack Time — `due − now − work left` |
| CR | Critical Ratio — `(due − now) / work left` |
| S/RO | Slack per Remaining Operations |
| ATC | Apparent Tardiness Cost — `(w/p)·exp(−max(0, due − now − work left) / (k·p̄))`, `p̄` the average imminent operation of the jobs competing (reads `Task::weight`) |
| WSPT | Weighted Shortest Processing Time — `weight / processing time`, reads `Task::weight` |
| MWKR | Most Work Remaining — this operation and the ones after it |
| LWKR | Least Work Remaining |
| WINQ | Work In Next Queue — how many other waiting jobs want a machine the job's next operation can use |
| LPUL | Least Planned Utilization Level — booked time over the planned span, per unit of capacity |
| PRIORITY | Job Priority — reads `Task::priority`, higher first |

`Task::weight` (default 1, finite and `> 0`) is the weight `w_j` of the
weighted rules; `Task::priority` is a separate ordinal read only by `PRIORITY`.

### When a rule decides

`SimpleScheduler` (and `run_schedule`) dispatch **operation by operation,
without delay**: whenever a machine could start work, the rule chooses among
the operations that can start then, and judges them on that moment's
`SchedulingContext` — the clock, each job's imminent operation, the work left,
when it joined the queue, the queue at its next machine, and machine load. A
machine never idles while work it can start is waiting; no slot is held for a
job that arrives later. Without a rule engine, `Task::priority` decides (higher
first, ties in input order).

A `SchedulingContext` you build yourself for `RuleEngine::sort_indices` may
leave fields empty; each rule then reads the task as a whole (SPT the total
processing time, LWKR the total work, WINQ 0).

A rule of your own implements `DispatchingRule`. Say which parts of the context
it reads with `reads`: a decision builds only those, so the rest is not built
for every competing job at every decision (the default is all of the context, so
a rule that says nothing is always right, only slower). A part a rule reads
without declaring it comes empty.

```rust
use u_schedule::dispatching::{ContextFields, DispatchingRule, SchedulingContext};
use u_schedule::models::Task;

/// The job with the least work left goes first.
#[derive(Debug)]
struct LeastWorkLeft;

impl DispatchingRule for LeastWorkLeft {
    fn name(&self) -> &'static str {
        "LEAST_WORK_LEFT"
    }

    fn evaluate(&self, task: &Task, context: &SchedulingContext) -> f64 {
        context.remaining_work_ms(task) as f64
    }

    fn reads(&self) -> ContextFields {
        ContextFields::REMAINING_WORK
    }
}

let context = SchedulingContext::at_time(0).with_remaining_work("J1", 500);
let rule = LeastWorkLeft;
assert_eq!(rule.evaluate(&Task::new("J1"), &context), 500.0);
assert!(rule.reads().contains(ContextFields::REMAINING_WORK));
assert!(!rule.reads().contains(ContextFields::NEXT_QUEUE));
```

Measured on Taillard's 40 job-shop instances `ta01`–`ta40` (15×15 to 30×15),
makespan gap to the optimum or best known upper bound, mean over instances
(`examples/taillard.rs`, in the package too):

| Rule | Gap |
|------|-----|
| MWKR | 21.9 % |
| FIFO | 28.4 % |
| SPT | 30.3 % |
| WINQ | 34.3 % |
| LPUL | 42.0 % |
| LPT | 44.2 % |
| LWKR | 47.9 % |
| GA (population 50, 200 generations, seed 1) | 3.5 % |

Measured December 2026 on the code after version 0.39.0, AMD Ryzen 5 3500U, Windows 11, one thread per
run; instances and reference values (17 optima, 23 upper bounds) from the
[JSPLIB](https://github.com/tamy0612/JSPLIB) collection as of October 2026. Every schedule passed the
crate's own feasibility check.

The rules take milliseconds; the GA about 16 s per instance here. Its first
population holds the rules' schedules (MWKR, SPT, LPT, FIFO, LWKR, and EDD and
ATC when tasks have deadlines) beside random ones, and it keeps its best, so it
never ends worse than the best rule — on all 40 instances it was at least as
good as MWKR. A chromosome is decoded two ways and the shorter schedule is
kept: in the order its OSV gives, and as an *active* schedule
(Giffler–Thompson) that lets an activity use idle time before a longer one
when that delays nothing. Decoding only in the OSV's order left the same GA at
19.7 %. Each child of a crossover and each mutated chromosome is then improved
by a local search on the critical path: only rearranging a *block* -- a run of
the longest chain on one machine -- at its edges can shorten it, by swapping
its first two or last two activities (Nowicki & Smutnicki 1996) or by moving one
of its activities to its front or back (Zhang et al. 2007), so the search
estimates those moves from the current heads and tails, times the three that
look best and makes the best, even when it lengthens the schedule, forbidding
the undoing of a move for six steps (taboo search) so that it leaves the local
optimum a plain descent stops in; it writes the best order seen back. When
tardiness has a weight, the steps take the late tasks' own paths in turn and a
move is ranked by what it does to every task's end (Mati, Dauzère-Pérès &
Lahlou 2011).
Without the local search (`local_search_steps` 0) the same GA was at 16.4 %,
with a descent that stops at its first optimum (20 swaps) at 10.0 %. The run is
reproducible: the same seed gives the same schedule.

Where activities choose among resources (a flexible job shop), crossover also
recombines the machine assignments gene by gene, a load-balanced chromosome
puts each activity where it would end the least loaded given its time there,
and the local search may move a critical activity to another of its
candidates -- where on that resource the longest path through it is shortest
(Mastrolilli & Gambardella 2000) -- the assignment written back with the
order. On Brandimarte's ten instances (`examples/taillard.rs` reads the
`.fjs` format; 200 generations, seed 1) the mean gap to the best known
makespans is 0.45 %, six of the ten at the best known.

### Next to OR-Tools CP-SAT

The same machine, 60 s per instance, 16 job shops picked by size from JSPLIB (36 to 1000 activities) and
Brandimarte's ten flexible ones, the rules of the comparison fixed before it was run. `CP` is the exact
search (`ScheduleCpBuilder` with u-metaheur's `BranchAndBoundSolver`, no starting schedule), `GA` the
genetic algorithm above:

| | Job shop: proven optimal | mean gap | Flexible: proven optimal | mean gap |
|---|---|---|---|---|
| `CP`, one thread | 4 of 16 | 4.75 % | 2 of 10 | 14.89 % |
| `GA`, one thread, seeds 1 to 5 | – | 2.54 % (2.36–2.69) | – | 0.43 % (0.21–0.56) |
| CP-SAT, one worker | 7 of 16 | 5.04 % | 4 of 10 | 5.28 % |
| CP-SAT, eight workers | 9 of 16 | 2.58 % | 8 of 10 | 1.94 % |

- **CP-SAT proves more.** Where the proof matters, or the shop is small, use it: on the seven job shops of
  at most 225 activities its mean gap was 0.36 % with one worker, the GA's 0.71 %.
- **On one thread the GA's schedules were better on average**, from the larger job shops and the flexible
  ones. One worker is not how CP-SAT is meant to run -- its workers search in different ways -- and with
  eight, on eight times the processor, it is level on the job shops.
- **Do not use `CP` alone on a flexible shop**: start it from the GA's schedule (`with_incumbent`).

CP-SAT 9.15.6755 with the textbook model (intervals, one no-overlap per machine, optional intervals for
the choices), no hints, other settings at their defaults. `CP` is version 0.36.0, `GA` the code after
0.37.1, December 2026. The eight-worker runs were added after the comparison, and are not part of
its fixed rules. One machine, 26 instances, one time limit.

## GA Encoding

The GA module uses dual-vector encoding for job-shop scheduling:

- **OSV (Operation Sequence Vector)** — Permutation encoding that determines operation processing order
- **MAV (Machine Assignment Vector)** — Integer vector that assigns each operation to a specific machine (for flexible job shops)

`SchedulingGaProblem::decode` turns a chromosome into a schedule — the shorter, by the fitness the
search minimizes, of `decode_semi_active` (each activity as early as its machine and its job allow,
in the OSV's order) and `decode_active` (the Giffler–Thompson active schedule that order prioritizes).
It holds one machine per operation and reads no calendars.

### Searching the dispatching order

`DispatchSearch` searches the order `SimpleScheduler` takes the tasks in, with a biased random-key
genetic algorithm (u-metaheur's BRKGA). Each task gets a key that moves it earlier or later in a
base order, and the search chooses the base as well: the order the scheduler's own rules decided in,
or the slack of each activity — the deadline less a multiple of the work the task has left. Where taking the
least work first is the best order to begin from, as it is when most of the work is late whatever is done, the
search moves tasks from that order too. It starts
from the scheduler's own schedule and from slack orders of several multiples, and a chromosome is
decoded by the scheduler deciding by the places so moved. Every schedule it considers is one the
dispatcher builds, so it keeps everything the dispatcher keeps: calendars, several requirements at
once, usages, companions, transport times, releases. It returns the better of the best keyed
schedule and the scheduler's own (Hartmann 1998; Gonçalves, Resende & Mendes 2011).

Where a resource runs [loads](#how-much-of-a-resource-an-activity-takes) the search also chooses how full a
load is worth starting and how long to wait for it, one pair of values a resource. It starts from the
values the resource gives and from starting at once, half full and full. A `max_wait_ms` or a
`max_load` that is given is never exceeded. The result says what it chose (`loads`, by resource id): set as the resources' `loads`, the
dispatcher waits as the schedule found did.

After 20 generations without a better schedule the population starts over: the best is kept and the
rest drawn anew (`with_restart_after`, 0 for never). A search given minutes rather than seconds gains
by it, provided `stagnation_limit` does not end it first -- 0 leaves the end to the generations or the
time limit.

```rust
use u_metaheur::brkga::BrkgaConfig;
use u_schedule::models::{Activity, Resource, ResourceRequirement, Task};
use u_schedule::scheduler::{DispatchSearch, SimpleScheduler};
use u_schedule::Problem;

let on = |id: &str, task: &str, ms: i64| {
    Activity::new(id, task, 0)
        .with_process_time(ms)
        .with_requirement(ResourceRequirement::new("Machine"))
};
let problem = Problem::new(
    vec![
        Task::new("LONG").with_activity(on("L", "LONG", 10_000)),
        Task::new("URGENT").with_activity(on("U", "URGENT", 1_000)).with_deadline(1_000),
    ],
    vec![Resource::new("M", "Machine")],
)
.expect("valid input");
let config = BrkgaConfig::new(2).with_population_size(20).with_max_generations(20).with_seed(7);
let found = DispatchSearch::new(SimpleScheduler::new(), config)
    .with_tardiness_weight(1.0)
    .search(&problem, 0)
    .expect("a valid configuration");
assert_eq!(found.dispatching_cost, 10_000.0); // in input order, URGENT ends 10 s late
assert_eq!(found.cost, 0.0);
```

With the crate's `parallel` feature a search places the schedules of a generation on several threads
(rayon's pool: one per core, or as many as `RAYON_NUM_THREADS` or a pool of your own says). The same
seed gives the same schedule on any number of threads; under a time limit, more threads see more
generations.

### Following a plan's order

A plan's clock is wrong as soon as an operation runs long; the order it decided the work in is still
worth following. `Schedule::decision_order` gives that order, one place per activity, and
`SimpleScheduler::with_decision_order` decides by it:

```rust
use u_schedule::models::{Activity, Resource, ResourceRequirement, Task};
use u_schedule::scheduler::SimpleScheduler;
use u_schedule::Problem;

let job = |id: &str, ms: i64| {
    Task::new(id).with_activity(
        Activity::new(format!("{id}-op"), id, 0)
            .with_process_time(ms)
            .with_requirement(ResourceRequirement::new("Machine")),
    )
};
let shop = |a_ms: i64| {
    Problem::new(vec![job("A", a_ms), job("B", 200), job("C", 300)], vec![Resource::new("M", "Machine")])
        .expect("valid input")
};
// The plan: C before A before B.
let plan = SimpleScheduler::new().with_decision_order(["C-op", "A-op", "B-op"]).schedule(&shop(100), 0);

// C ran as planned, and A takes four times as long: pin what has started, place the rest in the plan's order.
let started = plan.assignments.iter().filter(|a| a.start_ms < 300).cloned().collect();
let rest = SimpleScheduler::new()
    .with_decision_order(plan.decision_order())
    .with_fixed_assignments(started)
    .schedule(&shop(400), 300);
assert_eq!(rest.assignment_for_activity("A-op").unwrap().start_ms, 300);
assert_eq!(rest.assignment_for_activity("B-op").unwrap().start_ms, 700);
```

When the times are known to vary, search for an order that holds up rather than for the best plan of
one set of times: `DispatchSearch::search_across(&problem, &scenarios, start)` takes the same work with
other times — drawn by you, from how long the work has taken — and returns the `order` with the lowest
mean cost over them, next to what your rules cost there when they decide afresh each time
(`dispatching_cost`). A fixed order can be the worse of the two; compare them before following it. Each
order tried costs one dispatch per scenario, so the `parallel` feature matters most here.

A wait between two steps (a cure, a cooling) that has begun must not start over at the new start time:
state it as a lag of the next step (`Activity::with_predecessor_lag`), or, when it is an activity that
holds no resource, pin it with the rest.

### Searching by moves

`MoveSearch` searches such an order for the least total tardiness in small steps. It ranks the activities by
slack — the deadline less a multiple of the work left, or plus one — plus a number of ms for each task, and changes a few of
those numbers at a time. A move is placed in one scenario after another and dropped once it looks worse than
what it would replace (Birattari et al. 2002), so most of the time goes to moves that may be kept.

```rust
use u_schedule::models::{Activity, Resource, ResourceRequirement, Task};
use u_schedule::scheduler::{MoveSearch, SimpleScheduler};
use u_schedule::Problem;

let job = |id: &str, ms: i64, due: i64| {
    Task::new(id).with_deadline(due).with_activity(
        Activity::new(format!("{id}-op"), id, 0)
            .with_process_time(ms)
            .with_requirement(ResourceRequirement::new("Machine")),
    )
};
// The same work, with the times of scenario `k`.
let shop = |k: i64| {
    Problem::new(
        vec![job("A", 900 + 10 * (k % 7), 1_000), job("B", 100 + 10 * (k % 3), 1_050), job("C", 200, 1_300)],
        vec![Resource::new("M", "Machine")],
    )
    .expect("valid input")
};
let found = MoveSearch::new(SimpleScheduler::new(), 2_000, 500.0) // schedules placed, ms moved at most
    .search_across(&shop(0), (1..33).map(shop), (100..116).map(shop), 0, &[])
    .expect("a valid search");
assert_eq!(found.left_out, 0);
let plan = SimpleScheduler::new().with_decision_order(found.order).schedule(&shop(0), 0);
assert!(plan.is_valid());
```

The second set of scenarios is kept back from the moves: where to begin and which run to hand out are decided on
it, and `cost` is the mean there. Hand `found.ranking` to the next search of the same work (the numbers of the
tasks that are still open, in the new problem's order) and it starts from there. It decides by tardiness alone
and does not search how loads are filled; `DispatchSearch::search_across` does both.

## Quick Start

```toml
[dependencies]
u-schedule = "0.44"
```

```rust
use u_schedule::models::{Activity, ActivityDuration, Resource, ResourceRequirement, Task};
use u_schedule::scheduler::SimpleScheduler;
use u_schedule::Problem;

// Two jobs, one operation each, both on machine M1. Times are milliseconds.
let job = |id: &str, ms: i64| {
    Task::new(id).with_activity(
        Activity::new(format!("{id}-op1"), id, 0)
            .with_duration(ActivityDuration::fixed(ms))
            .with_requirement(
                ResourceRequirement::new("Machine").with_candidates(vec!["M1".into()]),
            ),
    )
};
let tasks = vec![job("J1", 30_000), job("J2", 20_000)];
let resources = vec![Resource::new("M1", "Machine")];

// Duplicate ids, unknown resources and precedence cycles are refused here, so
// the solvers never see them: they take only a `Problem`.
let problem = Problem::new(tasks, resources).expect("valid input");

let schedule = SimpleScheduler::new().schedule(&problem, 0);
assert!(schedule.is_valid());
assert_eq!(schedule.makespan_ms(), 50_000); // the two jobs run back to back
```

### Rules chosen decision by decision

`SimpleScheduler::with_rule_policy` takes a `RulePolicy` — any
`Fn(&Decision) -> RuleEngine` — and asks it for the rules at every conflict.
The `Decision` carries the tasks, which of them wait and which compete now,
and the `SchedulingContext` (the time, each resource's utilization, …), so a
caller can dispatch by one rule early in the horizon and another once its
tasks run late, without the scheduler knowing the conditions:

```rust
use u_schedule::dispatching::{rules, Decision, RuleEngine};
use u_schedule::scheduler::SimpleScheduler;

let scheduler = SimpleScheduler::new().with_rule_policy(|d: &Decision<'_>| {
    let late = d.waiting.iter().any(|&i| {
        d.tasks[i].deadline.is_some_and(|due| due < d.context.current_time_ms)
    });
    let engine = RuleEngine::new();
    if late { engine.with_rule(rules::Edd) } else { engine.with_rule(rules::Spt) }
});
# let _ = scheduler;
```

### Which resources fill a requirement

A `ResourceRequirement` and a `Resource` share one type vocabulary — free-form
names such as `"Machine"` or `"Operator"`, compared exactly. A requirement is
filled by:

- **its listed `candidates`**, when it lists any — the list wins, and a listed
  resource is accepted whatever its type;
- **otherwise, every resource whose `resource_type` equals the requirement's.**

Either way the resource must hold every `required_skills` entry (skills are
names, matched exactly). `SimpleScheduler`, the GA, the CP builder and the
feasibility checker all apply this one rule, `ResourceRequirement::accepts`.

```rust
use u_schedule::models::{Activity, ActivityDuration, Resource, ResourceRequirement, Task};
use u_schedule::scheduler::SimpleScheduler;
use u_schedule::Problem;

let task = Task::new("J1").with_activity(
    Activity::new("J1-op1", "J1", 0)
        .with_duration(ActivityDuration::fixed(1_000))
        // No candidates: any machine that can mill.
        .with_requirement(ResourceRequirement::new("Machine").with_skill("milling")),
);
let resources = vec![
    Resource::new("W1", "Operator").with_skill("milling"), // not a machine
    Resource::new("M1", "Machine"),                        // cannot mill
    Resource::new("M2", "Machine").with_skill("milling"),
];
let problem = Problem::new(vec![task], resources).expect("valid input");
let schedule = SimpleScheduler::new().schedule(&problem, 0);
let placed = schedule.assignment_for_activity("J1-op1").expect("placed");
assert_eq!(placed.resource_id, "M2");
```

### Time that depends on the resource

An activity's `duration` is its time on a resource with nothing of its own.
On a particular resource it can instead run at a **speed** — processing time
÷ speed, setup and teardown unchanged (a faster machine, a worker's
efficiency: Pinedo's uniform machines `Q`) — or take a **duration** of its own
there (unrelated machines `R`, `p_ij`):

- on several resources at once (a machine and its operator), the speeds
  multiply; a resource with a duration of its own sets the whole time;
- the time is rounded to the nearest millisecond.

`Activity::duration_on(resources)` is the one rule `SimpleScheduler`, the GA
decoders and local search, the CP builder and the feasibility checker read.
`SimpleScheduler` stays non-delay — the earliest start wins, and at the same
start the resource that processes faster. A speed that is not finite and
`> 0`, a negative duration, or a timing for a resource the problem does not
have is refused by `Problem::new`.

```rust
use u_schedule::models::{Activity, ActivityDuration, Resource, ResourceRequirement, Task};
use u_schedule::scheduler::SimpleScheduler;
use u_schedule::Problem;

let job = |id: &str| {
    Task::new(id).with_activity(
        Activity::new(format!("{id}-1"), id, 0)
            .with_process_time(60_000)
            .with_requirement(ResourceRequirement::new("Machine"))
            .with_speed_on("FAST", 2.0) // 30 s there
            .with_duration_on("OLD", ActivityDuration::fixed(90_000)),
    )
};
let resources = vec![Resource::new("OLD", "Machine"), Resource::new("FAST", "Machine")];
let problem = Problem::new(vec![job("A"), job("B")], resources).expect("valid input");
let schedule = SimpleScheduler::new().schedule(&problem, 0);
let a = schedule.assignment_for_activity("A-1").expect("placed");
let b = schedule.assignment_for_activity("B-1").expect("placed");
assert_eq!((a.resource_id.as_str(), a.end_ms), ("FAST", 30_000)); // free at 0 and faster
assert_eq!((b.resource_id.as_str(), b.end_ms), ("OLD", 90_000)); // free at 0: not left idle
```

### Working time and pauses

A resource with a `Calendar` works inside its availability windows and
outside its blocked periods. By default an activity's whole span — setup,
processing, teardown — must lie in one stretch of working time on every
resource it uses. An activity marked `resumable()` may instead pause while its
resources are not all working (a break, a night) and resume after; the
resources stay held across the pause, and the work advances only in the time
**every** one of them works (`joint_work_end`). Its assignment spans the
pauses: it starts in working time and ends when the work is done.

```rust
use u_schedule::models::{Activity, Calendar, Resource, ResourceRequirement, Task};
use u_schedule::scheduler::SimpleScheduler;
use u_schedule::Problem;

const H: i64 = 3_600_000;
let shift = Calendar::new("day").with_window(8 * H, 12 * H).with_window(13 * H, 17 * H);
let task = Task::new("A").with_activity(
    Activity::new("A-1", "A", 0)
        .with_process_time(3 * H)
        .with_requirement(ResourceRequirement::new("Machine"))
        .resumable(),
);
let resources = vec![Resource::new("M", "Machine").with_calendar(shift)];
let problem = Problem::new(vec![task], resources).expect("valid input");
let a = SimpleScheduler::new().schedule(&problem, 11 * H).assignments.remove(0);
assert_eq!((a.start_ms, a.end_ms), (11 * H, 15 * H)); // 11–12, lunch, 13–15
```

An activity can have a calendar of its own — `Activity::with_calendar` — that
it runs within on top of its resources' calendars. An activity that holds **no
resource** (a cure, a wait for a carrier) still takes its time: it starts when
its task reaches it, within its own calendar if it has one, and the task's
next activity starts after it. It competes for nothing, holds nothing, and is
reported in `Schedule::time_only` (a `TimeOnlySpan` each) rather than as an
assignment; `makespan_ms` and `task_completion_time` count it.

```rust
use u_schedule::models::{Activity, Calendar, Resource, ResourceRequirement, Task};
use u_schedule::scheduler::SimpleScheduler;
use u_schedule::Problem;

const H: i64 = 3_600_000;
let machine = |id: &str, step: i32| {
    Activity::new(id, "J", step)
        .with_process_time(H)
        .with_requirement(ResourceRequirement::new("Machine"))
};
let cure = Activity::new("J-2", "J", 1)
    .with_process_time(3 * H)
    .with_calendar(Calendar::new("plant").with_window(8 * H, 20 * H))
    .resumable();
let task = Task::new("J")
    .with_activity(machine("J-1", 0))
    .with_activity(cure)
    .with_activity(machine("J-3", 2));
let problem = Problem::new(vec![task], vec![Resource::new("M", "Machine")]).expect("valid input");
let schedule = SimpleScheduler::new().schedule(&problem, 6 * H);
let span = schedule.time_only_for_activity("J-2").unwrap();
assert_eq!((span.start_ms, span.end_ms), (8 * H, 11 * H)); // waits for the plant
assert_eq!(schedule.assignment_for_activity("J-3").unwrap().start_ms, 11 * H);
```

### Resources held together

A resource can name **companions** it holds whenever an activity runs on it —
a robot that occupies its cell, a machine that needs its fixture:
`Resource::new("ROBOT", "Machine").with_companion("CELL")`. A candidate is
taken only when it and its companions are free for the whole span; the
companion gets an assignment of its own (same span, no setup), takes no unit
of any requirement and does not change the activity's time — but its calendar
counts for a resumable activity. The feasibility check reports a resource used
without its companion.

### How much of a resource an activity takes

A resource's `capacity` is how much it carries at once, and a requirement's
`usage` (default 1) how much of it each activity takes: an operator at
capacity 10 runs two activities that each need half of them
(`ResourceRequirement::new("Operator").with_usage(5)`) side by side, and a
third waits. `quantity` is a different count — how many different resources a
requirement takes. `SimpleScheduler` and the feasibility check read usages;
the GA decoders and the CP builder hold each resource for one activity at a
time, so their schedules stay within any capacity without sharing it.

The places of a capacity are independent: activities enter and leave one at a
time. A machine that takes a **load** — an oven, a centrifuge, a steriliser —
says so with `loads`: everything in a load starts and ends together, its usages
stay within the capacity, and nothing joins while it runs. `same_category`
keeps tasks of different categories out of one load.

```rust
use u_schedule::models::{Assignment, Loads, Resource, Schedule, ViolationType};
use u_schedule::models::{Activity, ResourceRequirement, Task};
use u_schedule::scheduler::{check_schedule, FeasibilityInput};

let spin = |id: &str| {
    Task::new(id).with_activity(
        Activity::new(format!("{id}-spin"), id, 0)
            .with_process_time(600)
            .with_requirement(ResourceRequirement::new("Centrifuge")),
    )
};
let tasks = [spin("T1"), spin("T2")];
let resources = [Resource::new("C1", "Centrifuge").with_capacity(12).with_loads(Loads::default())];
let check = |second: i64| {
    let mut plan = Schedule::new();
    plan.add_assignment(Assignment::new("T1-spin", "T1", "C1", 0, 600));
    plan.add_assignment(Assignment::new("T2-spin", "T2", "C1", second, second + 600));
    check_schedule(&plan, &FeasibilityInput { tasks: &tasks, resources: &resources, constraints: &[] })
};

assert!(check(0).is_empty()); // one load
assert!(check(600).is_empty()); // one load after the other
assert_eq!(check(100)[0].violation_type, ViolationType::JoinedRunningLoad);
```

`SimpleScheduler` (and `DispatchSearch`, which searches over it) puts the loads
together: the activity the rule picks opens one, and what else could start there
then joins in the order the rule picks it, while there is room. By default a
machine starts with what is there. `min_load` makes it wait until that many
places are taken, for at most `max_wait_ms` from when an activity was ready
(without it, until nothing more can come). `max_load` closes a load before the
machine is full, which gives short work back sooner than a load that also holds
long work:

```rust
use u_schedule::models::{Activity, Loads, Resource, ResourceRequirement, Task};
use u_schedule::{scheduler::SimpleScheduler, Problem};

let spin = |id: &str, release_ms: i64| {
    Task::new(id).with_release_time(release_ms).with_activity(
        Activity::new(format!("{id}-spin"), id, 0)
            .with_process_time(600)
            .with_requirement(ResourceRequirement::new("Centrifuge")),
    )
};
let makespan = |loads: Loads| {
    let machine = Resource::new("C1", "Centrifuge").with_capacity(2).with_loads(loads);
    let problem = Problem::new(vec![spin("T1", 0), spin("T2", 100)], vec![machine]).unwrap();
    SimpleScheduler::new().schedule(&problem, 0).makespan_ms()
};

assert_eq!(makespan(Loads::default()), 1_200); // T1 at once, T2 after it
assert_eq!(makespan(Loads { min_load: 2, ..Loads::default() }), 700); // both at 100
assert_eq!(makespan(Loads { min_load: 1, max_load: Some(1), ..Loads::default() }), 1_200); // one at a time
```

A load lasts as long as its longest activity, so a programme of fixed length is
given as the processing time on that machine. An activity that is resumable,
split or overlapping cannot run in a load; the problem is refused. The GA
decoders and the CP builder run each activity in a load of its own.

### Moving work between resources

Work can take time to move from one resource to another — between machines
on different floors, from one site to the next:
`Resource::new("M1", "Machine").with_transport_to("M2", 60_000)`. When a
task's next activity runs on `M2`, it starts no earlier than the previous
activity's end plus the minute; a pair not listed takes none, and over several
resources the longest pair counts. Every scheduler reads it (the GA on the
resource it chose, the CP builder on the ones it may choose -- an activity
chooses only when every candidate moves the work in the same time), and the
feasibility check reports an activity that starts before its work arrives as a
precedence violation.

```rust
use u_schedule::models::{Activity, Resource, ResourceRequirement, Task};
use u_schedule::scheduler::SimpleScheduler;
use u_schedule::Problem;

let on = |id: &str, step: i32, machine: &str| {
    Activity::new(id, "J1", step)
        .with_process_time(1_000)
        .with_requirement(ResourceRequirement::new("Machine").with_candidates(vec![machine.into()]))
};
let problem = Problem::new(
    vec![Task::new("J1").with_activity(on("J1-1", 0, "M1")).with_activity(on("J1-2", 1, "M2"))],
    vec![
        Resource::new("M1", "Machine").with_transport_to("M2", 5_000),
        Resource::new("M2", "Machine"),
    ],
)
.expect("valid input");
let schedule = SimpleScheduler::new().schedule(&problem, 0);
assert_eq!(schedule.assignment_for_activity("J1-2").unwrap().start_ms, 6_000);
```

### Overlapping steps

A task's steps run in `sequence` order, each after the one before ends —
unless it overlaps it, as when the work moves on in transfer batches:
`with_overlap(Overlap::new(0.25))` lets a step start once a quarter of the
previous step's scheduled span has passed, and it still ends no earlier than
the previous step (plus `with_finish_after(lag_ms)`); a transport time adds to
both bounds. A short step is held back so that it does not finish first. Every
scheduler reads it — the CP builder as an end-to-start delay that may be
negative — and the feasibility check reports either bound broken as a
precedence violation.

```rust
use u_schedule::models::{Activity, Overlap, Resource, ResourceRequirement, Task};
use u_schedule::scheduler::SimpleScheduler;
use u_schedule::Problem;

let on = |id: &str, step: i32, ms: i64, machine: &str| {
    Activity::new(id, "J1", step)
        .with_process_time(ms)
        .with_requirement(ResourceRequirement::new("Machine").with_candidates(vec![machine.into()]))
};
let problem = Problem::new(
    vec![Task::new("J1")
        .with_activity(on("cut", 0, 1_000, "M1"))
        .with_activity(on("bend", 1, 1_000, "M2").with_overlap(Overlap::new(0.25)))],
    vec![Resource::new("M1", "Machine"), Resource::new("M2", "Machine")],
)
.expect("valid input");
let schedule = SimpleScheduler::new().schedule(&problem, 0);
let bend = schedule.assignment_for_activity("bend").unwrap();
assert_eq!((bend.start_ms, bend.end_ms), (250, 1_250));
assert!(schedule.violations.is_empty());
```

### Minimum time lags

`with_predecessor_lag("paint", ms)` makes an activity wait at least `ms` after
that predecessor ends — drying, cooling, a transfer that takes no resource.
The predecessor may be in any task, or the previous step of its own. It is
elapsed time: it passes through breaks and closed hours, and a transport time
passes during it. Every scheduler keeps it (the CP builder as the precedence's
delay), and the feasibility check reports a start before the lag has passed as
a precedence violation.

```rust
use u_schedule::models::{Activity, Resource, ResourceRequirement, Task};
use u_schedule::scheduler::SimpleScheduler;
use u_schedule::Problem;

let on = |id: &str, step: i32, ms: i64, machine: &str| {
    Activity::new(id, "J1", step)
        .with_process_time(ms)
        .with_requirement(ResourceRequirement::new("Machine").with_candidates(vec![machine.into()]))
};
let problem = Problem::new(
    vec![Task::new("J1")
        .with_activity(on("paint", 0, 1_000, "M1"))
        .with_activity(on("pack", 1, 500, "M2").with_predecessor_lag("paint", 3_000))],
    vec![Resource::new("M1", "Machine"), Resource::new("M2", "Machine")],
)
.expect("valid input");
let schedule = SimpleScheduler::new().schedule(&problem, 0);
assert_eq!(schedule.assignment_for_activity("pack").unwrap().start_ms, 4_000);
assert!(schedule.violations.is_empty());
```

### Splitting an activity into parts

`with_split(Split::new(3))` lets an activity's processing be split into up to
three parts that run apart — on several resources at once, or at different
times (`with_min_part(ms)` bounds a part from below, `with_part_overhead(ms)`
adds time to each part after the first). Each part is an assignment carrying
its `Part { index, work_ms }`. `SimpleScheduler` splits when that ends the
activity sooner: for each number of parts it tries equal parts and parts that
end together (a resource free later, or slower, does less), and keeps the
placement that ends first. Splitting is allowed, not required — the GA
decoders and the CP builder place an activity whole, which the feasibility
check accepts as well.

```rust
use u_schedule::models::{Activity, Resource, ResourceRequirement, Split, Task};
use u_schedule::scheduler::SimpleScheduler;
use u_schedule::Problem;

let cut = Activity::new("cut", "J1", 0)
    .with_process_time(1_000)
    .with_requirement(ResourceRequirement::new("Machine"))
    .with_split(Split::new(2));
let problem = Problem::new(
    vec![Task::new("J1").with_activity(cut)],
    vec![Resource::new("M1", "Machine"), Resource::new("M2", "Machine")],
)
.expect("valid input");
let schedule = SimpleScheduler::new().schedule(&problem, 0);
assert_eq!(schedule.assignments_for_activity_all("cut").len(), 2);
assert_eq!(schedule.makespan_ms(), 500);
assert!(schedule.violations.is_empty());
```

`SimpleScheduler` and the feasibility check read calendars, activity
calendars, activities without resources and companions; the GA decoders do
not, so on calendared resources their schedules are not built against working
time, and an activity without resources has no time in them. Only
`SimpleScheduler` fills `Schedule::violations` itself: check a GA schedule with
`scheduler::check_schedule` (or `annotate_schedule`) before relying on
`Schedule::is_valid()`.

The CP builder solves nothing it cannot state. `ScheduleCpBuilder::unstated()`
lists the inputs its model has no form for -- transition matrices, calendars,
companions, a second resource, `Synchronize` -- and with one of those `solve`
returns no schedule and the status `Unknown`. Where the model is only stricter
than the input (a resource that could carry two activities at once, an activity
held to one of its resources), the schedule keeps the input but is `Feasible`,
never `Optimal`.

## Build & Test

```bash
cargo build
cargo test
# Taillard measurement (instances downloaded separately — see the file header)
cargo run --release --example taillard -- <dir> [bks.csv] [SPT,MWKR,...,GA]
```

## Academic References

- Pinedo (2016), *Scheduling: Theory, Algorithms, and Systems*
- Brucker (2007), *Scheduling Algorithms*
- Blazewicz et al. (2019), *Handbook on Scheduling*
- Haupt (1989), *A Survey of Priority Rule-Based Scheduling*

## Dependencies

- [u-metaheur](https://github.com/iyulab/u-metaheur) — Metaheuristic algorithms (GA, SA, ALNS, CP)
- [u-numflow](https://github.com/iyulab/u-numflow) — Mathematical primitives (statistics, RNG)
- `serde` 1.0 — Serialization
- `rand` 0.10 — Random number generation

## License

MIT License — see [LICENSE](LICENSE).

## WebAssembly / npm

Available as an npm package via [wasm-pack](https://rustwasm.github.io/wasm-pack/).

```bash
npm install @iyulab/u-schedule
```

### TypeScript

Every exported function declares its parameter and return types, and the
declarations are generated from the same structs the binding reads and
serialises, so they cannot drift from what it actually accepts and returns:

```ts
export function solve_jobshop(problem: JobShopInput): JobShopOutput;
```

An absent optional value is declared `T | undefined`, which is what the binding
sends. Nothing needs an `as` cast -- and a wrong assumption about a result's
shape is a compile error rather than something that fails at run time.

The same holds on the way in: a dispatching rule, crossover or mutation the
binding does not know (`"spt"` for `"SPT"`, `"PMX"`) does not compile. The
binding still validates every input at the boundary, for JavaScript callers
and for values that reach it through a cast, and a rejected one says what was
wrong.

### Quick Start

```javascript
import { run_schedule, solve_jobshop } from '@iyulab/u-schedule';

const result = run_schedule({
  jobs: [
    { id: "A", processing_time: 5.0, due_date: 10.0 },
    { id: "B", processing_time: 3.0, due_date: 8.0 },
  ],
  config: { rule: "EDD" }
});
```

### Functions

#### `run_schedule(input) -> ScheduleOutput`

Priority dispatching on a flat job list (single or parallel machines). Supports 12 rules: SPT, LPT, EDD, FCFS, CR, WSPT, MST, S/RO, ATC, LWKR, MWKR, PRIORITY.
Whenever a machine frees, the rule picks among the jobs released by then —
judged at that moment, so CR, MST, S/RO and ATC see the current time — and a
machine never waits for a job that is not yet released while another is
([When a rule decides](#when-a-rule-decides)).

**Input:**
```json
{
  "jobs": [
    { "id": "A", "processing_time": 5.0, "due_date": 10.0, "release_time": 0.0, "weight": 1.0, "priority": 0 }
  ],
  "config": { "rule": "ATC", "num_machines": 1, "atc_k": 2.0 }
}
```

**Output:**
```json
{
  "schedule": [{ "id": "A", "start": 0.0, "end": 5.0, "tardiness": 0.0, "machine": 0 }],
  "makespan": 5.0,
  "total_tardiness": 0.0,
  "machine_utilization": [{ "machine": 0, "busy_time": 5.0, "utilization": 1.0 }]
}
```

Times are in seconds. The engine schedules in whole milliseconds, so every time you send (`processing_time`, `due_date`, `release_time`) is rounded to the nearest millisecond — `0.0004` becomes `0` and `0.0005` becomes `0.001`. `machine_utilization` has one entry per machine (`num_machines`, one included): its busy time and that time over the makespan.
`weight` (default 1, `> 0`) is the WSPT/ATC weight — a heavier job goes earlier;
`priority` (integer, default 0) is read only by `PRIORITY`, higher first.
`processing_time` must be `>= 0` and `num_machines` at least 1.
`atc_k` (`> 0`, default 2) is the lookahead `k` of `ATC` and is read by `ATC`
only: given with any other rule it is refused as `invalid_option`, not ignored.
`available_rules()` returns which rule reads which setting -- the table that
refusal is made from -- so a form can offer `atc_k` only where it has an effect:

```js
import { available_rules } from '@iyulab/u-schedule';

const rules = available_rules();
// [{ name: "SPT", reads: ["num_machines"] }, ..., { name: "ATC", reads: ["num_machines", "atc_k"] }, ...]
console.log(rules.filter((r) => r.reads.includes('atc_k')).map((r) => r.name)); // ["ATC"]
```

#### `available_rules() -> RuleInfo[]`

Every rule `run_schedule` takes, once each (`"SRO"` is accepted as another spelling of
`"S/RO"`), with the `config` settings it reads (`{ name, reads }`).

#### `search_schedule(input, search?) -> SearchOutput`

Searches the order `run_schedule` dispatches in. A biased random-key genetic
algorithm gives each job a key that moves it in a base order (the one `config.rule`
decides in, or the jobs' slack), and each set of keys is decoded by the same
dispatcher with the places so moved deciding — so every schedule it
considers is one `run_schedule` could build, and the answer is the better of
the best keyed schedule and `config.rule`'s own: never worse than `run_schedule`
on the same input ([Searching the dispatching order](#searching-the-dispatching-order)).

```js
import { search_schedule } from '@iyulab/u-schedule';

const found = search_schedule(
  {
    jobs: [
      { id: 'long', processing_time: 10, due_date: 30 },
      { id: 'urgent', processing_time: 1, due_date: 1 },
    ],
    config: { rule: 'FCFS' },
  },
  { seed: 7, tardiness_weight: 1 },
);
console.log(found.dispatching_cost, found.cost); // 10 0 -- FCFS runs the urgent job second
```

`input` is `run_schedule`'s. `search` (optional) takes `population_size` (at least 3,
default 40), `max_generations` (at least 1, default 100), `stagnation_limit`
(generations without a better schedule before stopping, at least 0, default 30; 0 never stops for a stall),
`seed` (a whole number 0 to 2^64 − 1 — the same input and seed give the same
schedule when no `time_limit_ms` is set; absent: fresh entropy), `time_limit_ms`
(at least 1) and `tardiness_weight` (`w` in `[0, 1]`, default 0). The output is
`run_schedule`'s plus `cost` — `(1 − w)` × makespan + `w` × total tardiness, in
seconds — `dispatching_cost` (the same for `config.rule` alone; `cost` is never
above it), `generations` and `stop_reason` (`"iteration_limit"`,
`"no_improvement"`, `"time_limit"`, or `"completed"` for fewer than two jobs).

#### `schedule_tasks(input) -> TasksOutput`

Schedules tasks of several operations on machines, people and tools as they are:
working hours, changeovers between categories, skills, several resources held at
once, loads, splitting, overlaps and time lags — the model the sections above
describe, in seconds. The dispatcher decides by `rule`; with `search` a better
order is searched from there.

```js
import { schedule_tasks, check_tasks } from '@iyulab/u-schedule';

const paint = (id, category) => ({
  id, category, operations: [{ processing_time: 40, requires: [{ type: 'Painter' }] }],
});
const problem = {
  tasks: [paint('A', 'red'), paint('B', 'blue'), paint('C', 'red')],
  resources: [{
    id: 'P1',
    type: 'Painter',
    calendar: { time_windows: [{ start: 0, end: 100 }, { start: 200, end: 400 }] },
    changeover: { default_time: 30, initial_time: 5 },
  }],
  rule: 'FCFS',
  search: { seed: 1 },
};
const plan = schedule_tasks(problem);
console.log(plan.makespan); // 270 -- both reds in the first shift, blue in the second

const { schedule, waits, makespan } = plan;
console.log(check_tasks({ problem, solution: { schedule, waits, makespan } }).feasible); // true
```

Only the ids, `operations` and `processing_time` are required; the rest is left out
where it does not apply.

| Of a | Fields |
|---|---|
| request | `tasks`, `resources`, `rule` (default `"SPT"`), `atc_k` (with `ATC` only), `start_time` (nothing starts before it, default 0), `search` (the settings of [`search_schedule`](#search_scheduleinput-search---searchoutput); left out, the rule's own schedule is the answer) |
| task | `id`, `operations` (run in the order listed), `category`, `due_date`, `release_time`, `weight`, `priority` |
| operation | `processing_time`, `id` (default `"<task>_<n>"`, counting from 1), `setup_time`, `teardown_time`, `requires` (all held at once; none: it takes time and no resource), `resource_times` and `resource_speeds` (by resource id), `resumable`, `release_time`, `calendar`, `predecessors` (`[{ operation, min_lag? }]`, of any task), `overlap` (`{ start_after, finish_after? }`), `split` (`{ max_parts, min_part?, part_overhead? }`) |
| requirement | `type` or `candidates` (resource ids), `quantity`, `usage`, `skills` |
| resource | `id`, `type`, `capacity`, `skills`, `calendar` (`{ time_windows?, blocked_periods? }`, lists of `{ start, end }`), `companions`, `transport_times` (by resource id), `changeover`, `loads` (`{ same_category?, min_load?, max_load?, max_wait? }`) |
| changeover | `times` (`[{ from, to, time }]`, by task `category`), `default_time` between categories not listed, `initial_time` and `initial_times` (by category) before the first work |

The answer: `schedule` has a row for every resource an operation (or a part of it)
holds — `{ task_id, operation_id, resource, start, end, setup, part? }` —, `waits` the
operations that hold none, `tasks` each task's `completion` and `tardiness`, and
`unplaced` the ids of operations no time or resource was found for; the task of one has
no `completion`. `makespan` is when the last operation ends, `total_tardiness` the sum
over the tasks. With a `search`, `search` carries `cost` — `(1 − w)` × `makespan` +
`w` × `total_tardiness`, `w` the `tardiness_weight` —, `dispatching_cost` (the rule's own schedule;
`cost` is never above it), `generations`, `stop_reason` and the `loads` it chose, by
resource id.

#### `check_tasks({ problem, solution }) -> TasksCheckOutput`

Checks a schedule of a `schedule_tasks` problem, whoever made it. `problem` is the
`schedule_tasks` input, read the same way; `solution` is `{ schedule, waits?, makespan? }`
in the shape of its answer. A schedule that breaks the problem is a result, not an error:
`{ feasible, violations }`, with the codes listed under
[`check_jobshop`](#check_jobshop-problem-solution----jobshopcheckoutput). Changeovers are
checked on resources of capacity 1, where there is one work before each.

#### `codes() -> Codes`

Every refusal `code` this package's functions throw, with the fields that can come
with it, and every violation `code` `check_jobshop` and `check_tasks` report:
`{ refusals: [{ code, fields }], violations: [{ code, fields, checkers }] }`. It is
built from the tables the refusals and violations come from; the tables under
[Errors](#errors) and `check_jobshop` list the same codes with their meaning.

#### `solve_jobshop(input) -> JobShopOutput`

GA-based job-shop scheduling with multi-machine routing and precedence constraints.

**Input:**
```json
{
  "jobs": [
    {
      "id": "J1",
      "operations": [
        { "machine": "M1", "processing_time": 3.0 },
        { "machines": ["M2", "M3"], "processing_time": 2.0, "machine_times": { "M3": 1.5 },
          "release_time": 4.0, "overlap": { "start_after": 0.5, "finish_after": 0.2 } }
      ],
      "due_date": 15.0
    }
  ],
  "num_machines": 3,
  "transport_times": [{ "from": "M1", "to": "M3", "time": 0.5 }],
  "ga_config": {
    "population_size": 100, "max_generations": 200,
    "mutation_rate": 0.1, "seed": 42,
    "tardiness_weight": 0.5,
    "crossover": "POX", "mutation": "Swap"
  }
}
```

An operation runs on one of its `machines` (or its one `machine`) for
`processing_time` seconds — or, on a machine named in `machine_times`, for
that machine's own time (a flexible job shop's per-machine times; each key one
of the operation's machines, each time ≥ 0).

An operation's `release_time` (optional, seconds) holds it back on top of its
job's: it starts no earlier than that (`check_jobshop` reports an earlier
start as `early_start`).

An operation's `overlap` (optional, not on a job's first operation) lets it
overlap the job's previous operation, as when the work moves on in transfer
batches: it starts once `start_after` (a share in `[0, 1]`) of the previous
operation's scheduled span has passed, and ends no earlier than the previous
operation's end plus `finish_after` seconds (≥ 0, default 0) — so a short
operation is held back until the last batch reaches it. A transport time
between their machines adds to both bounds. `check_jobshop` reports either bound
broken as `precedence_violation`.

An operation's `min_lag` (optional, seconds ≥ 0, not on a job's first
operation, nor together with `overlap`) is the least time between the end of
the job's previous operation and its start — drying, cooling, a transfer that
takes no machine. A transport time between their machines passes during it.
`check_jobshop` reports an earlier start as `precedence_violation`.

`transport_times` (optional) is the time a job's work takes to move between
machines: when a job's next operation runs on `to`, it starts no earlier than
the previous one's end on `from` plus `time` seconds. A pair not listed takes
none; each pair is given once, between two different machines the operations
name, with a time ≥ 0. `check_jobshop` reads the same field and reports a step
that starts before its work arrives as `precedence_violation`.

**Output:**
```json
{
  "schedule": [
    { "job_id": "J1", "operation": 1, "machine": "M1", "start": 0.0, "end": 3.0 },
    { "job_id": "J1", "operation": 2, "machine": "M2", "start": 3.0, "end": 5.0 }
  ],
  "jobs": [{ "id": "J1", "completion": 5.0, "tardiness": 0.0 }],
  "makespan": 5.0,
  "total_tardiness": 0.0,
  "fitness": 5.0,
  "generations": 200,
  "fitness_history": [10.0, 8.0, 5.0],
  "stop_reason": "iteration_limit"
}
```

`stop_reason` says why the search stopped: `"iteration_limit"` when it ran its
`max_generations`, `"no_improvement"` when it stalled first (`"completed"` for a
problem with no jobs).

`operation` counts from 1 in the order the job's `operations` array lists them,
not the order they run on the timeline.

`jobs` lists every job in request order with its `completion` (when its last step
ends) and `tardiness` (`max(0, completion − due_date)`, 0 without a `due_date`);
`total_tardiness` is their sum. It is the tardiness the search weighs against
the makespan (`tardiness_weight`), and the same measure as `run_schedule`'s.

Crossover types: `"POX"` | `"LOX"` | `"JOX"`. Mutation types: `"Swap"` | `"Insert"` | `"Invert"`.

#### `check_jobshop({ problem, solution }) -> JobShopCheckOutput`

Checks a job-shop schedule against the problem it answers — each step of each
job placed once, on a machine it can run on, for its processing time, after the
step ahead of it and the job's release, no two steps on one machine at once,
and the reported `makespan` equal to the latest end. `problem` is the
`solve_jobshop` input, read the same way (the same refusals); `solution` is
`{ schedule, makespan? }`. A schedule that breaks the problem is a result, not
an error.

```js
import { solve_jobshop, check_jobshop } from '@iyulab/u-schedule';

const problem = {
  jobs: [
    { id: 'J1', operations: [{ machine: 'M1', processing_time: 3 }, { machine: 'M2', processing_time: 2 }] },
    { id: 'J2', operations: [{ machine: 'M2', processing_time: 4 }, { machine: 'M1', processing_time: 1 }] },
  ],
  ga_config: { seed: 1 },
};
const answer = solve_jobshop(problem);
const plan = { schedule: answer.schedule, makespan: answer.makespan };
console.log(check_jobshop({ problem, solution: plan }).feasible); // true

plan.schedule[0].end = plan.schedule[0].start + 1;
console.log(check_jobshop({ problem, solution: plan }).violations.map((v) => v.code));
// ["duration_too_short", ...]
```

```json
{ "feasible": false, "violations": [{ "code": "duration_too_short", "entity": "J1_1", "message": "..." }] }
```

Each violation carries its `code`; every code but `makespan_mismatch` also
carries `entity` (the step `"J1_2"` — job and step number —, job or machine)
and a readable `message`; `makespan_mismatch` carries `reported` and `actual`.

| `code` | The schedule breaks |
|---|---|
| `unknown_activity` | a job or step the problem does not have, or a step placed twice |
| `requirement_unfilled` | a step left out, or put on a machine it cannot run on |
| `capacity_exceeded` | two steps on one machine at once |
| `precedence_violation` | a step that starts before the step ahead of it ends |
| `duration_too_short` | a step shorter than its processing time |
| `early_start` | a step that starts before its job's `release_time` |
| `deadline_miss` | a job that ends after its `due_date` |
| `makespan_mismatch` | a reported `makespan` other than the latest end |
| `resource_unavailable` · `time_window_violation` | a step outside its machine's availability or its window (`check_tasks`; a job shop has neither) |
| `missing_skill` | a resource without a skill the operation needs (`check_tasks`) |
| `joined_running_load` | an operation that starts on a resource while a load it is not part of runs (`check_tasks`) |
| `mixed_load` | a load of several categories on a resource that keeps them apart (`check_tasks`) |
| `setup_too_short` | an operation whose `setup` is less than its resource's changeover takes (`check_tasks`) |

**GA config constraints:**

| Parameter | Constraint | Default |
|-----------|-----------|---------|
| `population_size` | >= 2 | 100 |
| `max_generations` | >= 1 | 200 |
| `local_search_steps` | >= 0 (0 turns the local search off) | 60 |
| `stagnation_limit` | >= 0, generations without a better schedule before the search stops (0: never for that) | 50 |
| `mutation_rate` | 0.0 -- 1.0 | 0.1 |
| `tardiness_weight` | 0.0 -- 1.0 | 0.5 |
| `seed` | optional, a whole number from 0 to 2^64 − 1 | random |
| `time_limit_ms` | optional, a whole number >= 1 (milliseconds) | none |

A run decodes about `population_size × max_generations × (1 + local_search_steps)` schedules, and the
call is synchronous: 300 jobs of four steps on eight machines with a population of 30 and 30 generations takes
about two minutes. Set `time_limit_ms` to bound it: the search stops once the budget is spent -- inside a
child's local search too -- and returns the best schedule it has (`stop_reason` `"time_limit"`). It may stop
earlier: after 50 generations without a better schedule (`"no_improvement"`). To spend the whole budget, set
`stagnation_limit` to 0 and `max_generations` higher than the time reaches. Lowering `local_search_steps` (0
turns it off) makes every generation cheaper.

#### Errors

Every function is synchronous and throws an `Error` whose `message` is
readable text and which carries a `code` naming the reason, next to the values
behind it — so a program can point at what to change without parsing the
message:

```js
import { solve_jobshop } from '@iyulab/u-schedule';

try {
  solve_jobshop({
    jobs: [{ id: 'J1', operations: [{ machine: 'M1', processing_time: 3 }] }],
    ga_config: { population_size: 1 },
  });
} catch (err) {
  console.log(err.code, err.parameter, err.min, err.got); // parameter_out_of_range ga_config.population_size 2 1
}
```

| `code` | Fields | Meaning |
|---|---|---|
| `duplicate_id` | `entity`, `id` (and `first`, `second` for jobs, transport times and changeovers; `task` for two steps of one task with one sequence, not produced by today's inputs) | Two jobs share an `id` (at positions `first` and `second`, from 0), a `transport_times` pair is given twice (`entity` `transport_time`, `id` `"M1->M2"`), a changeover of one resource is (`entity` `changeover`, `id` `"red->blue"`), or two tasks, activities or resources do |
| `unknown_option` | `parameter`, `got`, `expected` | A `rule`, `ga_config.crossover` or `ga_config.mutation` that names none of the supported values |
| `parameter_out_of_range` | `parameter`, `min`, `max`, `exclusive_min`, `exclusive_max`, `got` (and `index`, `id` for a job) | Times that add up to more than about 2.3e15 seconds (`parameter: "total_time"`, `min: 0`, `max` that bound — the engine counts milliseconds in 64 bits: every processing time, plus the latest release, plus a job shop's longest transport time once per operation), a `ga_config` value outside the table above, a `search` value outside its range (`search.population_size` below 3, `search.tardiness_weight` outside `[0, 1]`, …), `config.num_machines` below 1, a job-shop `num_machines` below the number of machines the operations name, a job's `processing_time` below 0 or `weight` not above 0, a job-shop `machine_times` value below 0 (`parameter` `machine_times`, `activity`, `resource`), a `transport_times` time below 0 (`parameter` `transport_times`, `resource` and `to` the pair), an operation's `overlap.start_after` outside `[0, 1]` or `overlap.finish_after` below 0 (`parameter` `overlap.start_after` / `overlap.finish_after`, `activity` the step, `J1_2`), `config.atc_k` not above 0, or a setting of a `schedule_tasks` problem outside its range (`changeover.times`, `loads.max_wait`, `split.max_parts`, `capacity`, … with the `resource` or `activity` it is on). A count or seed is checked as the whole number it is, so a negative one is refused like a too-small one: `config.num_machines: -1` is `{ min: 1, max: null, got: -1 }`, as `0` is. `min` / `max` are the closed (included) bounds and are always present — `null` on a side that is open or unbounded; `exclusive_min` / `exclusive_max` are the open (excluded) bounds, present only when that end is open: a `processing_time` of -1 is refused with `min: 0`, a `weight` of 0 with `min: null, exclusive_min: 0` |
| `missing_machine` | `job`, `operation` | A job-shop operation with neither `machine` nor `machines` |
| `no_machines` | — | A job-shop request whose operations name no machine at all |
| `empty_input` | `parameter`, `task` | A job or task with no operations (`parameter` `operations`, `task`), or a requirement with neither a `type` nor `candidates` (`parameter` the path to it) |
| `invalid_option` | `parameter` (and `rule` for `config.atc_k`, `activity` for `overlap` and `min_lag`) | GA or search settings the runner refuses only in combination (`ga_config.elite_ratio` leaving no elite in the population), `config.atc_k` given with a `rule` other than `ATC` — `rule` names the chosen one — or an `overlap` on a job's first operation, which has no previous one (`parameter` `overlap`, `activity` the step), or a `min_lag` on a job's first operation or beside an `overlap` (`parameter` `min_lag`); a single setting outside its range is `parameter_out_of_range`. In `schedule_tasks`, a `resource_times` and a `resource_speeds` for one resource, or an operation on a resource with `loads` that is `resumable`, `split` or overlapping |
| `value_not_finite` | `parameter`, `index` | A NaN or ±Infinity anywhere in an argument — `parameter` is the path to it (`jobs[0].processing_time`; `search.tardiness_weight` in the second argument), `index` its position in that array, or `null` |
| `malformed_input` | `parameter` | An argument of the wrong shape or type (a missing or unknown key), a count or seed that is not a whole number (`config.num_machines: 2.5` — `parameter` is the field), or a JSON string |
| `invalid_resource_reference` | `activity`, `resource`, `companion`, `to` | A job-shop operation's `machine_times` naming a machine that is not one of its `machines` (`activity` is the step, `J1_2`; `resource` the machine), or a `transport_times` pair whose `from` or `to` no operation runs on, or that moves a machine to itself (`resource` is `from`). In `schedule_tasks`, an operation naming a resource the problem does not have, or a resource whose `companions` name an unknown one or itself |
| `invalid_predecessor` | `activity`, `predecessor` | An operation whose `predecessors` name one the problem does not have |
| `cyclic_dependency` | `activity` | Operations that wait on each other in a cycle |
| `invalid_calendar_period` | `parameter`, `resource`, `activity`, `index`, `start`, `end` | A machine's (`resource`) or a step's own (`activity`) calendar period that ends before it starts |
| `internal` | — | A fault in this package rather than in the request — please report it |

`codes()` returns this table and the violations of `check_jobshop` and `check_tasks` as data —
`{ refusals: [{ code, fields }], violations: [{ code, fields, checkers }] }` — built
from the same tables the refusals and violations are, so a caller that translates
codes can compare its list with the package's.

When the problem check finds several things wrong (two jobs without operations, a
duplicate id and a cycle, …), `code` and its fields are the first finding's, and
`err.errors` lists every finding the same way — `code`, `message` and its fields —
so all of them can be shown at once.

## npm (WebAssembly)

```bash
npm install @iyulab/u-schedule
```

The package resolves per environment via a conditional `exports` map:

| Environment | Entry |
|---|---|
| Bundlers (webpack, Vite, …) | ESM + WebAssembly ESM-integration (`default` condition) |
| Node.js — `require()`, ESM `import`, CJS TS runners (`tsx`, `ts-node`) | CJS glue loading the wasm from the filesystem (`node` condition) — no loader hooks or flags |

A browser **without** a bundler is not supported: the package loads its `.wasm`
file with an ES module import, which browsers refuse (`application/wasm` is not a
module script type), so `<script type="module">` from a CDN fails, and CDN
re-bundling services fail on the same import. Use a bundler or Node.

## Related

- [u-numflow](https://github.com/iyulab/u-numflow) — Mathematical primitives
- [u-metaheur](https://github.com/iyulab/u-metaheur) — Metaheuristic optimization (GA, SA, ALNS, CP)
- [u-geometry](https://github.com/iyulab/u-geometry) — Computational geometry
- [u-nesting](https://github.com/iyulab/U-Nesting) — 2D/3D nesting and bin packing
