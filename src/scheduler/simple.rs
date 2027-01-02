//! Priority-dispatching scheduler.
//!
//! # Algorithm
//!
//! Operation-level, non-delay dispatching (an event-driven simulation: a
//! decision is taken whenever a resource could start work, among the work
//! waiting for it then):
//!
//! 1. Every unfinished task offers its next activity. Each is placed at its
//!    earliest feasible start on eligible resources
//!    ([`ResourceRequirement::accepts`](crate::models::ResourceRequirement::accepts):
//!    a listed candidate, or one of the requirement's type, with the skills),
//!    honoring calendars, capacities and sequence-dependent setups.
//! 2. The decision time is the earliest of those starts; the offers that can
//!    start then compete.
//! 3. The rule (or task priority, without a rule engine) picks one of them,
//!    judged on a [`SchedulingContext`] filled for that decision: the time,
//!    each task's imminent activity, work left, arrival in the queue, the
//!    queue at its next resource, the average imminent operation of the
//!    competitors, and planned resource utilization.
//! 4. The pick is booked, and the step repeats until no activity is left. On a
//!    resource that runs [loads](crate::models::Resource::loads) the pick opens
//!    one and the others that could start with it join, in the rule's order.
//!
//! An activity that holds no resource takes its time as soon as its task
//! reaches it — within its own [calendar](crate::models::Activity::calendar),
//! if it has one — and is reported in [`Schedule::time_only`]; it competes
//! for nothing.
//!
//! A resource never idles while work it can start waits — no slot is held
//! for a task that arrives later, however much the rule prefers it; only a
//! load below its [minimum](crate::models::Loads::min_load) waits. On
//! Taillard's job-shop instances this beats holding slots (active,
//! Giffler–Thompson schedules) for every rule measured; see
//! `examples/taillard.rs`.
//!
//! # Complexity
//! O(A · n · P) where A = activities, n = tasks, P = one placement
//! (candidate resources × timeline query).
//!
//! # Reference
//! Pinedo (2016), "Scheduling", Ch. 4: Priority Dispatching; Kolisch (1996),
//! "Serial and parallel resource-constrained project scheduling methods
//! revisited", *EJOR* 90(2) — the parallel (non-delay) scheme with priority
//! rules.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use super::timeline::ResourceTimeline;
use crate::dispatching::policy::SharedPolicy;
use crate::dispatching::{
    comes_before, rules, ContextFields, Decision, RuleEngine, RulePolicy, SchedulingContext,
    DEFAULT_EPSILON,
};
use crate::fast_map::FastMap;
use crate::models::{
    transport_between, Activity, Assignment, Loads, Part, Resource, Schedule, Task, TimeOnlySpan,
    TransitionMatrixCollection,
};
use crate::Problem;

mod loads;
mod plain;
mod proposal;

use loads::{Asking, Hold, Joined, Load};
use plain::Plain;
use proposal::{Books, Cheap, Memo, Start};

/// Safety bound for the serial-SGS fixed-point search.
const MAX_FIXED_POINT_ITERS: usize = 10_000;

/// Input container for scheduling.
#[derive(Debug, Clone)]
pub struct ScheduleRequest {
    /// The tasks to schedule and the resources available to them.
    pub problem: Problem,
    /// Schedule start time (ms).
    pub start_time_ms: i64,
    /// Sequence-dependent setup time matrices.
    pub transition_matrices: TransitionMatrixCollection,
    /// Additional constraints. The greedy scheduler does not yet place
    /// against these — they are validated post-hoc, so any breach shows
    /// up honestly in `Schedule::violations`.
    pub constraints: Vec<crate::models::Constraint>,
}

impl ScheduleRequest {
    /// Creates a new schedule request.
    pub fn new(problem: Problem) -> Self {
        Self {
            problem,
            start_time_ms: 0,
            transition_matrices: TransitionMatrixCollection::new(),
            constraints: Vec::new(),
        }
    }

    /// Sets the schedule start time.
    pub fn with_start_time(mut self, start_time_ms: i64) -> Self {
        self.start_time_ms = start_time_ms;
        self
    }

    /// Sets transition matrices.
    pub fn with_transition_matrices(mut self, matrices: TransitionMatrixCollection) -> Self {
        self.transition_matrices = matrices;
        self
    }

    /// Sets additional constraints (validated post-hoc).
    pub fn with_constraints(mut self, constraints: Vec<crate::models::Constraint>) -> Self {
        self.constraints = constraints;
        self
    }
}

/// Priority-dispatching scheduler.
///
/// At each decision point — the earliest time some waiting activity can
/// start — picks one of the activities that can start then, by dispatching
/// rule (or task priority), and books it on the earliest-available eligible
/// resource. Supports
/// sequence-dependent setup times via transition matrices.
///
/// # Example
///
/// ```
/// use u_schedule::scheduler::{SimpleScheduler, ScheduleRequest};
/// use u_schedule::models::{Task, Resource, Activity, ActivityDuration, ResourceRequirement};
/// use u_schedule::Problem;
///
/// let tasks = vec![
///     Task::new("J1").with_activity(
///         Activity::new("O1", "J1", 0)
///             .with_duration(ActivityDuration::fixed(1000))
///             .with_requirement(
///                 ResourceRequirement::new("Machine")
///                     .with_candidates(vec!["M1".into()])
///             )
///     ),
/// ];
/// let resources = vec![Resource::new("M1", "Machine")];
/// let problem = Problem::new(tasks, resources).expect("valid input");
/// let request = ScheduleRequest::new(problem);
///
/// let scheduler = SimpleScheduler::new();
/// let schedule = scheduler.schedule_request(&request);
/// assert_eq!(schedule.assignment_count(), 1);
/// ```
#[derive(Debug, Clone)]
pub struct SimpleScheduler {
    transition_matrices: TransitionMatrixCollection,
    rules: Rules,
    fixed: Vec<Assignment>,
    /// How full loads are started, by resource id, in place of what the resource says.
    load_waits: BTreeMap<String, Loads>,
    /// Whether an offer's start is found without placing the activity
    /// ([`proposal`]) where that is exact. Off only in tests, as the reference the
    /// dispatcher must agree with.
    cheap_offers: bool,
    /// Whether an offer's start goes on from where the last decision left it
    /// ([`proposal`]'s `Memo`) instead of being searched again. Off only in tests, as the
    /// reference the memories must agree with.
    offer_memos: bool,
}

/// What decides each conflict.
#[derive(Debug, Clone)]
enum Rules {
    /// The higher `Task::priority`.
    Priority,
    /// One engine for every decision.
    Engine(RuleEngine),
    /// An engine chosen for each decision.
    Policy(SharedPolicy),
    /// The lowest key: per task, one key for each of its activities (the one of the activity
    /// the decision would start next counts), looked up by position. What a rule that reads
    /// nothing of the decision but such a key decides, without the rule engine and the context.
    Keys(Vec<Vec<f64>>),
    /// The activity earliest in a given order: per activity id its place in it.
    Order(HashMap<String, usize>),
}

impl SimpleScheduler {
    /// The scheduler placing every offer in full, as it did before offers' starts were
    /// found without placing: what [`schedule`](Self::schedule) must agree with.
    #[cfg(test)]
    fn without_cheap_offers(mut self) -> Self {
        self.cheap_offers = false;
        self
    }

    /// The scheduler asking each offer's start afresh at every decision, as it did before
    /// offers remembered: what [`schedule`](Self::schedule) must agree with.
    #[cfg(test)]
    fn without_offer_memos(mut self) -> Self {
        self.offer_memos = false;
        self
    }

    /// Creates a new scheduler.
    pub fn new() -> Self {
        Self {
            transition_matrices: TransitionMatrixCollection::new(),
            rules: Rules::Priority,
            fixed: Vec::new(),
            load_waits: BTreeMap::new(),
            cheap_offers: true,
            offer_memos: true,
        }
    }

    /// Sets transition matrices.
    pub fn with_transition_matrices(mut self, matrices: TransitionMatrixCollection) -> Self {
        self.transition_matrices = matrices;
        self
    }

    /// Decides each conflict by key: among the tasks that can start now, the one whose key for
    /// the activity it would start next is lowest (`keys[task][activity]`, the tasks in the
    /// order of the problem; scores within the rule engine's tolerance of each other are tied,
    /// and a tie goes to the task listed first). The decision of a rule that reads nothing of
    /// the state, without evaluating rules or building the context for them: what a search
    /// over orders does at every decision of every schedule it tries.
    pub(crate) fn with_decision_keys(mut self, keys: Vec<Vec<f64>>) -> Self {
        self.rules = Rules::Keys(keys);
        self
    }

    /// Fills the loads of the resources named as given here, not as
    /// [`Resource::loads`] says: what a search over the waiting does at every schedule it tries.
    pub(crate) fn with_load_waits(mut self, waits: BTreeMap<String, Loads>) -> Self {
        self.load_waits = waits;
        self
    }

    /// Sets the rule engine that decides each conflict.
    ///
    /// Without one, the higher `Task::priority` wins (ties: input order).
    /// Replaces a [`with_rule_policy`](Self::with_rule_policy).
    pub fn with_rule_engine(mut self, engine: RuleEngine) -> Self {
        self.rules = Rules::Engine(engine);
        self
    }

    /// Chooses the rule engine for each conflict from that decision's state
    /// ([`RulePolicy`] — a rule for the start of the horizon and another
    /// once tasks run late, say). Replaces a
    /// [`with_rule_engine`](Self::with_rule_engine).
    pub fn with_rule_policy(mut self, policy: impl RulePolicy + 'static) -> Self {
        self.rules = Rules::Policy(SharedPolicy(std::sync::Arc::new(policy)));
        self
    }

    /// Decides each conflict by a given order of activities, the earliest in it first --
    /// [`Schedule::decision_order`] of a plan, to follow that plan's decisions rather than its
    /// clock. On the same problem from the same start it gives the same schedule; once times
    /// have moved, or some of the work is pinned ([`with_fixed_assignments`](Self::with_fixed_assignments)),
    /// it is the plan's order carried on from there. So it is where a load waits to fill
    /// ([`Loads::min_load`](crate::models::Loads::min_load)): the order says who went first, not
    /// who waited, and work that holds other resources with the load can go another way.
    ///
    /// An activity the order does not name comes after all it does (ties: input order), and an
    /// id that is not in the problem is passed over, so the order of a whole plan serves what is
    /// left of it. Of an id named twice the first place counts. Replaces a
    /// [`with_rule_engine`](Self::with_rule_engine) or [`with_rule_policy`](Self::with_rule_policy).
    pub fn with_decision_order<S: Into<String>>(
        mut self,
        order: impl IntoIterator<Item = S>,
    ) -> Self {
        let mut places = HashMap::new();
        for (place, id) in order.into_iter().enumerate() {
            places.entry(id.into()).or_insert(place);
        }
        self.rules = Rules::Order(places);
        self
    }

    /// Seeds the schedule with fixed (pinned) assignments.
    ///
    /// Each pin is an externally-decided `Assignment` — a specific
    /// (`activity_id`, `resource_id`, `[start_ms, end_ms)`) hold. Seeded
    /// activities are honored verbatim: the scheduler
    ///
    /// 1. **pre-books** each pin's resource timeline, so SGS-scheduled
    ///    activities steer clear of the reserved interval;
    /// 2. **skips** the pinned activity in the SGS loop and emits the pin
    ///    unchanged into the result;
    /// 3. advances the intra-task cursor to the pin's `end_ms`, so later
    ///    activities of the same task start no earlier than the pin ends;
    /// 4. **never silently moves** a pin: if a pin itself is infeasible
    ///    (double-booked resource, outside a calendar, over capacity), the
    ///    self-annotating feasibility pass reports it in
    ///    [`Schedule::violations`] rather than relocating it.
    ///
    /// # Multi-requirement / quantity semantics
    ///
    /// A pin is per-(activity, resource). An activity that holds several
    /// resources simultaneously (multiple requirements, or `quantity > 1`)
    /// is pinned by supplying one `Assignment` **per held resource**, all
    /// sharing the `activity_id`. An activity that appears in the fixed set
    /// is treated **all-or-nothing**: it is skipped by SGS entirely, so the
    /// caller must fully specify every resource hold. A partially pinned
    /// activity leaves its un-pinned requirements unfilled, honestly
    /// reported as [`ViolationType::RequirementUnfilled`] — the scheduler
    /// does not fill them in.
    ///
    /// # Setup
    ///
    /// A pin's own setup is part of the interval it is given. What it leaves
    /// behind is read: the next activity placed on the resource after a pin
    /// of one of the problem's activities changes over from the category of
    /// that activity's task. A pin of anything else is an interval only, and
    /// leaves the resource set up as it was.
    ///
    /// [`ViolationType::RequirementUnfilled`]: crate::models::ViolationType::RequirementUnfilled
    pub fn with_fixed_assignments(mut self, fixed: Vec<Assignment>) -> Self {
        self.fixed = fixed;
        self
    }

    /// Schedules tasks on resources.
    ///
    /// # Algorithm (non-delay dispatching)
    /// 1. Every unfinished task offers its next activity, placed via
    ///    fixed-point search at the earliest common start where **every**
    ///    resource requirement can hold `quantity` resources simultaneously
    ///    — honoring calendars and capacities through [`ResourceTimeline`].
    /// 2. The earliest start among the offers is the decision time; the
    ///    offers that start then compete.
    /// 3. The rule engine (or task priority) picks one of them on a
    ///    [`SchedulingContext`] filled for this decision; ties go to input
    ///    order. The pick is booked; the rest are offered again.
    /// 4. The occupied span is `max(setup) + process + teardown`, where a
    ///    resource's setup comes from its transition matrix if one is
    ///    defined, else from `ActivityDuration::setup_ms`.
    ///
    /// Activities whose requirements cannot be met (too few eligible
    /// resources -- listed, or of the requirement's type when none are
    /// listed, and holding the required skills -- or a calendar that can
    /// never contain the duration) are left unassigned;
    /// the self-annotating feasibility check reports them as
    /// `RequirementUnfilled` rather than silently shrinking the schedule.
    ///
    /// # Reference
    /// Kolisch (1996), parallel schedule generation; Kolisch & Hartmann
    /// (1999) for the resource-feasibility check.
    pub fn schedule(&self, problem: &Problem, start_time_ms: i64) -> Schedule {
        let mut schedule = self.place_all(problem, start_time_ms);
        let input = super::feasibility::FeasibilityInput {
            tasks: problem.tasks(),
            resources: problem.resources(),
            constraints: &[],
        };
        super::feasibility::annotate_schedule(&mut schedule, &input);
        schedule
    }

    /// [`schedule`](Self::schedule) without its check: the assignments in the order they were
    /// decided (the pinned ones first), no violation reported. A search that places the same
    /// problem over and over needs the check only of the schedule it hands back.
    pub(crate) fn place_all(&self, problem: &Problem, start_time_ms: i64) -> Schedule {
        self.place_prepared(&Prepared::new(problem), start_time_ms, Schedule::new())
    }

    /// When the work of a problem looked up already ends: as [`place_prepared`](Self::place_prepared)
    /// places it, but by numbers alone where nothing else is needed ([`Plain`]).
    pub(crate) fn ends<'p>(&'p self, prepared: &'p Prepared<'p>, start_time_ms: i64) -> Ends<'p> {
        let tasks = prepared.tasks;
        let plain = (prepared.plain.as_ref())
            .filter(|_| self.fixed.is_empty() && self.transition_matrices.is_empty());
        let ends = plain.and_then(|plain| match &self.rules {
            Rules::Keys(keys) => plain.place(tasks, keys, start_time_ms),
            Rules::Order(places) => plain.place(tasks, &keys_of(tasks, places), start_time_ms),
            _ => None,
        });
        ends.unwrap_or_else(|| self.place_prepared(prepared, start_time_ms, Ends::of(tasks)))
    }

    /// [`place_all`](Self::place_all) of a problem looked up already: what a search that places
    /// the same problem many times calls.
    pub(crate) fn place_prepared<'p, R: Record>(
        &'p self,
        prepared: &'p Prepared,
        start_time_ms: i64,
        mut record: R,
    ) -> R {
        let Prepared {
            tasks,
            resources,
            own,
            position,
            pools,
            eligible,
            start_reads,
            unbooked,
            open_end,
            plain: _,
        } = prepared;
        let (tasks, resources) = (*tasks, *resources);
        let start_reads = start_reads.as_deref().unwrap_or(eligible);
        let mut timelines = unbooked.clone();
        let mut last_run = LastRun::default();

        // Fixed-assignment seeding: index pins by activity, pre-book their
        // resources, and emit them verbatim. Pins are opaque reservations —
        // feasibility (below) validates them; we never relocate them.
        let mut fixed_by_activity: HashMap<&str, Vec<&Assignment>> = HashMap::new();
        for pin in &self.fixed {
            fixed_by_activity
                .entry(pin.activity_id.as_str())
                .or_default()
                .push(pin);
            // A pin of one of the problem's activities takes that activity's
            // usage; an external booking, one unit.
            let usage = resources
                .iter()
                .find(|r| r.id == pin.resource_id)
                .and_then(|r| {
                    tasks
                        .iter()
                        .flat_map(|t| &t.activities)
                        .find(|a| a.id == pin.activity_id)
                        .map(|a| a.usage_on(r))
                })
                .unwrap_or(1);
            if let Some(tl) = timelines.get_mut(&pin.resource_id) {
                tl.book(pin.start_ms, pin.end_ms, usage); // 선점 예약 (자원 미상이면 feasibility가 보고)
            }
            record.pinned(pin);
        }
        last_run.pin(&self.fixed, tasks, resources, &self.transition_matrices);

        let by_priority = RuleEngine::new().with_rule(rules::Priority);

        // Per task: the next activity to place, and the earliest it may start.
        let mut cursor: Vec<usize> = vec![0; tasks.len()];
        let mut ready: Vec<i64> = tasks
            .iter()
            .map(|t| t.release_time.unwrap_or(start_time_ms).max(start_time_ms))
            .collect();
        // Per task: the resources its last placed activity ran on, which the
        // work moves on from (`Resource::transport_ms`).
        let mut came_from: Vec<Vec<&'p str>> = vec![Vec::new(); tasks.len()];
        // Per task: the span of its previous step, which a step that
        // overlaps it (`Activity::overlap`) is bounded by — `None` once a
        // step is left unplaced.
        let mut previous: Vec<Option<(i64, i64)>> = vec![None; tasks.len()];

        // Per task: when its offer starts (`NO_OFFER` if it makes none), kept until a booking
        // on a resource it `reads` can change it, and the placement behind it where finding
        // the start took one. The others' starts are found without placing the activity
        // ([`proposal`]).
        let mut starts: Vec<i64> = vec![NO_OFFER; tasks.len()];
        let mut kept: Vec<Option<Placement<'p>>> = vec![None; tasks.len()];
        let mut reads = ResourceSets::empty(tasks.len(), resources.len());
        // Per task: whether its start can only move later, and is not looked up again after a
        // booking before it is among the earliest; and whether that is so of it now.
        let mut only_later: Vec<bool> = vec![false; tasks.len()];
        let mut stale: Vec<bool> = vec![false; tasks.len()];
        // When the last booking ends, and how many there are.
        let mut booked_to = self
            .fixed
            .iter()
            .map(|p| p.end_ms)
            .max()
            .unwrap_or(i64::MIN);
        let mut bookings = self.fixed.len();
        // The tasks to ask for an offer, in order: each that has work left and no offer.
        let mut asks: Vec<usize> = (0..tasks.len()).collect();
        let mut asked: Vec<usize> = Vec::with_capacity(tasks.len());
        let cheap = self.cheap_offers.then(|| Cheap::new(self, resources));
        // Per task: what its offer's last search found, to go on from, and how many times each
        // resource has been booked, which says whether what a search found of it still holds.
        let mut memos: Vec<Option<Memo>> = tasks.iter().map(|_| None).collect();
        let mut books = Books::new(resources, &timelines);
        // What the rules deciding read of the context: only that is built for a decision (a
        // policy reads it itself to choose the rules, so it gets all of it).
        let fields = match &self.rules {
            Rules::Priority => ContextFields::NONE,
            Rules::Engine(engine) => engine.reads(),
            Rules::Policy(_) => ContextFields::ALL,
            Rules::Keys(_) | Rules::Order(_) => ContextFields::NONE,
        };
        // An order of activity ids is one key per activity, looked up once.
        let ordered: Option<Vec<Vec<f64>>> = match &self.rules {
            Rules::Order(places) => Some(keys_of(tasks, places)),
            _ => None,
        };
        let keys = match &self.rules {
            Rules::Keys(keys) => Some(keys),
            _ => ordered.as_ref(),
        };
        // Every activity passed so far, with when it ended — `None` for one
        // left unplaced, which its successors go on without (as the next step
        // of its own task does). An activity waits for its `predecessors`
        // here; `validate_input` has refused the cycles that could leave one
        // waiting for ever.
        let mut settled: FastMap<&str, Option<i64>> = FastMap::default();

        // The task a decision among `conflict` (positions in `offers`) goes to.
        let decide = |conflict: &[usize],
                      offers: &[(usize, i64)],
                      timelines: &Timelines,
                      cursor: &[usize],
                      ready: &[i64]| {
            if let Some(keys) = keys {
                return lowest_key(keys, conflict.iter().map(|&k| offers[k].0), cursor);
            }
            let context = decision_context(
                fields,
                tasks,
                eligible,
                timelines,
                &fixed_by_activity,
                cursor,
                ready,
                offers,
                conflict,
                start_time_ms,
            );
            let candidates: Vec<usize> = conflict.iter().map(|&k| offers[k].0).collect();
            let per_decision;
            let engine = match &self.rules {
                Rules::Priority => &by_priority,
                Rules::Engine(engine) => engine,
                Rules::Policy(policy) => {
                    let waiting: Vec<usize> = offers.iter().map(|(i, _)| *i).collect();
                    per_decision = policy.0.rules_for(&Decision {
                        tasks,
                        waiting: &waiting,
                        competing: &candidates,
                        context: &context,
                    });
                    &per_decision
                }
                Rules::Keys(_) | Rules::Order(_) => unreachable!("decided by key above"),
            };
            engine
                .best_of(tasks, &candidates, &context)
                .expect("the conflict set is non-empty")
        };
        // The resources that run loads, and per task the load its activity waits for.
        let run_loads = ResourceSet::of(
            resources.len(),
            (0..resources.len()).filter(|&r| resources[r].loads.is_some()),
        );
        let any_loads = resources.iter().any(|r| r.loads.is_some());
        let mut held: Vec<Option<Hold>> = tasks.iter().map(|_| None).collect();
        let mut clock = start_time_ms;
        // Whether work of `category` that is not waiting for it already may still come to the
        // resource at `r`.
        let may_come = |r: usize, category: &str, held: &[Option<Hold>], cursor: &[usize]| {
            let apart = resources[r].loads.is_some_and(|l| l.same_category);
            tasks.iter().enumerate().any(|(i, task)| {
                let next = match held[i].as_ref().and_then(|h| h.resource) {
                    Some(at) if at == r => return false,
                    // It is on its way to another: what it does after may come.
                    Some(_) => cursor[i] + 1,
                    None => cursor[i],
                };
                (!apart || task.category == category)
                    && (next..task.activities.len()).any(|step| {
                        eligible[i][step].contains(r)
                            && !fixed_by_activity.contains_key(task.activities[step].id.as_str())
                    })
            })
        };

        // Who offers, and from when, in the order of the tasks.
        let mut offers: Vec<(usize, i64)> = Vec::with_capacity(tasks.len());
        let mut conflict: Vec<usize> = Vec::with_capacity(tasks.len());
        loop {
            asks.sort_unstable();
            std::mem::swap(&mut asks, &mut asked);
            asks.clear();
            let passed = settled.len();
            for &i in &asked {
                let task = &tasks[i];
                (starts[i], stale[i]) = (NO_OFFER, false);
                while let Some(activity) = task.activities.get(cursor[i]) {
                    if let Some(pins) = fixed_by_activity.get(activity.id.as_str()) {
                        // 고정 activity: SGS 스킵, 후속 커서를 pin end 이후로 전진
                        let pin_end = pins.iter().map(|p| p.end_ms).max().unwrap_or(ready[i]);
                        let pin_start = pins.iter().map(|p| p.start_ms).min().unwrap_or(pin_end);
                        ready[i] = ready[i].max(pin_end);
                        came_from[i] = pins.iter().map(|p| p.resource_id.as_str()).collect();
                        previous[i] = Some((pin_start, pin_end));
                        settled.insert(&activity.id, Some(pin_end));
                        cursor[i] += 1;
                        continue;
                    }
                    // A step that overlaps the previous one may start once its
                    // share of that step is done, not only at its end.
                    let finish_floor = match (&activity.overlap, previous[i]) {
                        (Some(overlap), Some(span)) => {
                            ready[i] = overlap.earliest_start(span);
                            Some(overlap.earliest_end(span.1))
                        }
                        _ => None,
                    };
                    let mut waits = false;
                    for predecessor in &activity.predecessors {
                        match settled.get(predecessor.as_str()) {
                            None => waits = true,
                            Some(Some(end)) => {
                                ready[i] = ready[i].max(end + activity.lag_after(predecessor));
                            }
                            // Left unplaced: there is no end to wait for.
                            Some(None) => {}
                        }
                    }
                    if waits {
                        // Asked again once a booking settles more activities.
                        asks.push(i);
                        break;
                    }
                    if activity.resource_requirements.is_empty() {
                        // It holds nothing, so nothing competes for it: it
                        // runs when the task reaches it. The work stays where
                        // it was (`came_from`). Never placed: the feasibility
                        // check reports it.
                        let mut from = activity.release_time.map_or(ready[i], |r| ready[i].max(r));
                        let span = loop {
                            let span =
                                time_only_span(activity, own.get(activity.id.as_str()), from);
                            match (span, finish_floor) {
                                // Ends too early: start later by as much.
                                (Some((start, end)), Some(floor)) if end < floor => {
                                    from = start + (floor - end);
                                }
                                _ => break span,
                            }
                        };
                        let mut end_ms = None;
                        if let Some((start, end)) = span {
                            record.time_only(i, task, cursor[i], (start, end));
                            ready[i] = end;
                            end_ms = Some(end);
                        } else {
                            record.left_out();
                        }
                        previous[i] = span;
                        settled.insert(&activity.id, end_ms);
                        cursor[i] += 1;
                        continue;
                    }
                    let among = Among {
                        resources,
                        pools: &pools[i][cursor[i]],
                    };
                    if let Some(cheap) = cheap
                        .as_ref()
                        .filter(|c| finish_floor.is_none() && !c.moves_from(&came_from[i]))
                    {
                        let own = own.get(activity.id.as_str());
                        let found = if self.offer_memos {
                            cheap.start_remembering(
                                &mut memos[i],
                                cursor[i],
                                activity,
                                own,
                                &timelines,
                                among,
                                &mut books,
                                ready[i],
                            )
                        } else {
                            cheap.start(activity, own, &timelines, among, ready[i])
                        };
                        match found {
                            Start::At(start) => {
                                starts[i] = start;
                                only_later[i] = memos[i].is_some();
                                reads.set(i, &start_reads[i][cursor[i]]);
                                break;
                            }
                            Start::Never => {
                                record.left_out();
                                previous[i] = None;
                                settled.insert(&activity.id, None);
                                cursor[i] += 1;
                                continue;
                            }
                            Start::Declined => {}
                        }
                    }
                    match self.place_ending_after(
                        activity,
                        task,
                        &timelines,
                        own.get(activity.id.as_str()),
                        &last_run,
                        among,
                        ready[i],
                        &came_from[i],
                        finish_floor,
                    ) {
                        Some(placement) => {
                            let read = self.read_by(activity, &placement, among);
                            let read = read.iter().map(|&r| position[r]);
                            reads.set(i, &ResourceSet::of(resources.len(), read));
                            starts[i] = placement.start_ms;
                            only_later[i] = false;
                            kept[i] = Some(placement);
                            break;
                        }
                        // 충족 불가 — feasibility 검사가 RequirementUnfilled로 보고
                        None => {
                            record.left_out();
                            previous[i] = None;
                            settled.insert(&activity.id, None);
                            cursor[i] += 1;
                        }
                    }
                }
            }
            // A task may wait for what another, asked after it, went past without a booking: a
            // step that holds no resource, a pin. It is asked again before anything is decided.
            if !asks.is_empty() && settled.len() > passed {
                continue;
            }
            if !any_loads {
                // Non-delay: decide at the earliest start, among what can start then.
                earliest(starts.iter().copied().enumerate(), &mut conflict);
                if conflict.is_empty() {
                    break;
                }
                let mut again = |i: usize, books: &mut Books| {
                    let activity = &tasks[i].activities[cursor[i]];
                    cheap.as_ref().zip(memos[i].as_mut()).and_then(|(c, memo)| {
                        c.start_again(memo, activity, &timelines, resources, books)
                    })
                };
                if let Some(keys) = keys {
                    // By key only the one that wins matters: where it still starts now, the
                    // others that do are behind it, and need not be looked up.
                    let first = lowest_key(keys, conflict.iter().copied(), &cursor);
                    let now = starts[first];
                    if stale[first] && again(first, &mut books) == Some(now) {
                        stale[first] = false;
                    }
                    if !stale[first] {
                        conflict.clear();
                        conflict.push(first);
                    }
                }
                let mut looked_up = false;
                for &i in &conflict {
                    if !stale[i] {
                        continue;
                    }
                    looked_up = true;
                    match again(i, &mut books) {
                        Some(start) => (starts[i], stale[i]) = (start, false),
                        None => asks.push(i),
                    }
                }
                if looked_up {
                    continue;
                }
            }
            if any_loads || keys.is_none() {
                offers.clear();
                offers.extend(
                    starts
                        .iter()
                        .enumerate()
                        .filter(|(_, &start)| start != NO_OFFER)
                        .map(|(i, &start)| (i, start)),
                );
            }
            if any_loads && offers.is_empty() {
                break;
            }

            // What waits for a load competes again when it has waited long enough, or nothing
            // more can come to join it. Where everything waits for everything, nothing comes.
            let mut stuck = false;
            let natural = if any_loads && held.iter().any(Option::is_some) {
                let natural = offers.clone();
                let mut coming: FastMap<(usize, &str), bool> = FastMap::default();
                for (i, start) in &mut offers {
                    let Some(hold) = &held[*i] else { continue };
                    let category = tasks[*i].category.as_str();
                    let waits = hold.resource.is_some_and(|r| {
                        *coming
                            .entry((r, category))
                            .or_insert_with(|| may_come(r, category, &held, &cursor))
                    });
                    let from = if waits { hold.until } else { hold.not_before };
                    *start = (*start).max(from).max(clock);
                }
                stuck = offers.iter().all(|&(_, start)| start == i64::MAX);
                if stuck {
                    for (offer, &(i, start)) in offers.iter_mut().zip(&natural) {
                        let from = held[i].as_ref().map_or(clock, |h| h.not_before.max(clock));
                        offer.1 = start.max(from);
                    }
                }
                Some(natural)
            } else {
                None
            };

            let chosen = if any_loads {
                earliest(
                    offers.iter().map(|&(_, start)| start).enumerate(),
                    &mut conflict,
                );
                decide(&conflict, &offers, &timelines, &cursor, &ready)
            } else if keys.is_some() {
                conflict[0]
            } else {
                for i in &mut conflict {
                    *i = offers
                        .binary_search_by_key(i, |&(task, _)| task)
                        .expect("a task that competes makes an offer");
                }
                decide(&conflict, &offers, &timelines, &cursor, &ready)
            };
            if any_loads
                && (held[chosen].is_some() || eligible[chosen][cursor[chosen]].meets(&run_loads))
            {
                let now = offers[conflict[0]].1;
                clock = clock.max(now);
                let natural = natural.as_deref().unwrap_or(&offers);
                let asking = |i: usize| {
                    let activity = &tasks[i].activities[cursor[i]];
                    Asking {
                        index: i,
                        task: &tasks[i],
                        activity,
                        pools: &pools[i][cursor[i]],
                        own: own.get(activity.id.as_str()),
                        ready: activity.release_time.map_or(ready[i], |r| ready[i].max(r)),
                        came_from: &came_from[i],
                    }
                };
                // From now on -- or, where waiting let the last time for it go by, from when it
                // could have started.
                let place = |i: usize| {
                    let at = asking(i);
                    let among = Among {
                        resources,
                        pools: at.pools,
                    };
                    let from = |not_before: i64| {
                        self.place_activity_from(
                            at.activity,
                            at.task,
                            &timelines,
                            at.own,
                            &last_run,
                            among,
                            at.ready,
                            at.came_from,
                            not_before,
                        )
                    };
                    from(now)
                        .or_else(|| from(i64::MIN))
                        .expect("an activity that made an offer can be placed")
                };
                let offered = place(chosen);
                if offered.start_ms > now {
                    held[chosen] = Some(Hold {
                        resource: None,
                        until: offered.start_ms,
                        not_before: offered.start_ms,
                    });
                    continue;
                }
                // The load that is started, or `None` when it waits with the chosen activity
                // in it. A load that waits without it leaves it to open one of its own.
                let mut after_waiting = true;
                let started = loop {
                    let (mut first, mut placement) = (chosen, offered.clone());
                    // Work already waiting for the same load may come before it.
                    let on = Load::runs_on(&placement, resources, position);
                    if let Some(on) = on.filter(|_| after_waiting) {
                        let at_now: Vec<(usize, i64)> = natural
                            .iter()
                            .filter(|&&(i, start)| {
                                start <= now
                                    && (i == first
                                        || held[i].as_ref().is_some_and(|h| h.resource == Some(on)))
                            })
                            .map(|&(i, _)| (i, now))
                            .collect();
                        if at_now.len() > 1 {
                            let all: Vec<usize> = (0..at_now.len()).collect();
                            let before = decide(&all, &at_now, &timelines, &cursor, &ready);
                            if before != first {
                                let other = place(before);
                                if other.start_ms <= now
                                    && Load::runs_on(&other, resources, position) == Some(on)
                                {
                                    (first, placement) = (before, other);
                                }
                            }
                        }
                    }
                    let start = placement.start_ms;
                    let rules = on.and_then(|on| {
                        let searched = self.load_waits.get(&resources[on].id).copied();
                        searched.or(resources[on].loads)
                    });
                    let load = rules.and_then(|rules| {
                        Load::open(
                            &asking(first),
                            &placement,
                            resources,
                            &timelines,
                            position,
                            &self.transition_matrices,
                            &last_run,
                            rules,
                        )
                    });
                    let (members, bookings) = match (on, rules, load) {
                        (Some(on), Some(rules), Some(mut load)) => {
                            // The others that could start with it, the one the rule picks first.
                            let at_start: Vec<(usize, i64)> = natural
                                .iter()
                                .map(|&(i, from)| (i, from.max(start)))
                                .collect();
                            let mut open: Vec<usize> = (0..at_start.len())
                                .filter(|&k| {
                                    let (i, from) = at_start[k];
                                    i != first
                                        && from == start
                                        && eligible[i][cursor[i]].contains(on)
                                })
                                .collect();
                            let mut full = !load.has_room();
                            while load.has_room() && !open.is_empty() {
                                let next = decide(&open, &at_start, &timelines, &cursor, &ready);
                                open.retain(|&k| at_start[k].0 != next);
                                full |= load.join(&asking(next)) == Joined::NoRoom;
                            }
                            let waited_to = |i: usize| {
                                rules
                                    .max_wait_ms
                                    .map_or(i64::MAX, |wait| asking(i).ready.saturating_add(wait))
                            };
                            if !full && !stuck && load.units() < rules.min_load && start == now {
                                let members: Vec<usize> = load.members().collect();
                                let category = tasks[first].category.as_str();
                                for &i in &members {
                                    held[i] = Some(Hold {
                                        resource: Some(on),
                                        until: waited_to(i),
                                        not_before: now,
                                    });
                                }
                                if members.iter().all(|&i| waited_to(i) > now)
                                    && may_come(on, category, &held, &cursor)
                                {
                                    if members.contains(&chosen) {
                                        break None;
                                    }
                                    after_waiting = false;
                                    continue;
                                }
                            }
                            load.close()
                        }
                        _ => {
                            let bookings = placement
                                .selections
                                .iter()
                                .map(|(rid, _, usage)| (position[rid], *usage))
                                .collect();
                            (vec![(first, placement)], bookings)
                        }
                    };
                    break Some((start, members, bookings));
                };
                let Some((start, members, bookings)) = started else {
                    continue;
                };
                let end = members[0].1.end_ms;
                for &(r, units) in &bookings {
                    let timeline = &mut timelines.ledgers[r];
                    timeline.book(start, end, units);
                    books.booked(r, timeline);
                }
                let booked = ResourceSet::of(resources.len(), bookings.iter().map(|&(r, _)| r));
                for (i, placement) in members {
                    let (task, activity) = (&tasks[i], &tasks[i].activities[cursor[i]]);
                    record.placed(i, task, activity, None, &placement);
                    self.remember(&mut last_run, task, &placement);
                    (starts[i], kept[i], held[i]) = (NO_OFFER, None, None);
                    asks.push(i);
                    ready[i] = end;
                    previous[i] = Some((start, end));
                    settled.insert(&activity.id, Some(end));
                    came_from[i] = placement.selections.into_iter().map(|s| s.0).collect();
                    cursor[i] += 1;
                }
                reads.meeting(&booked, |j| {
                    if starts[j] != NO_OFFER {
                        (starts[j], kept[j]) = (NO_OFFER, None);
                        asks.push(j);
                    }
                });
                continue;
            }

            let i = chosen;
            let (task, activity) = (&tasks[i], &tasks[i].activities[cursor[i]]);
            let placement = match kept[i].take() {
                Some(placement) => placement,
                // Its start was found without placing it: place it now, where it said.
                None => {
                    let placement = self
                        .place_ending_after(
                            activity,
                            task,
                            &timelines,
                            own.get(activity.id.as_str()),
                            &last_run,
                            Among {
                                resources,
                                pools: &pools[i][cursor[i]],
                            },
                            ready[i],
                            &came_from[i],
                            None,
                        )
                        .expect("a start found for an offer is the start of a placement");
                    debug_assert_eq!(placement.start_ms, starts[i]);
                    placement
                }
            };

            // The activity whole, or each of its parts.
            let pieces: Vec<(Option<Part>, &Placement)> = if placement.parts.is_empty() {
                vec![(None, &placement)]
            } else {
                placement
                    .parts
                    .iter()
                    .map(|(p, at)| (Some(*p), at))
                    .collect()
            };
            for (part, piece) in pieces {
                for (resource_id, _, usage) in &piece.selections {
                    let at = position[resource_id];
                    let tl = &mut timelines.ledgers[at];
                    tl.book(piece.start_ms, piece.end_ms, *usage);
                    // What an offer found of this resource is no longer known to hold.
                    books.booked(at, tl);
                }
                record.placed(i, task, activity, part, piece);
                self.remember(&mut last_run, task, piece);
            }
            // The offers that read a resource just booked are made again.
            starts[i] = NO_OFFER;
            asks.push(i);
            let booked = ResourceSet::of(
                resources.len(),
                placement.selections.iter().map(|(rid, _, _)| position[rid]),
            );
            booked_to = booked_to.max(placement.end_ms);
            bookings += placement.selections.len();
            let passes = bookings + open_end.stretches;
            reads.meeting(&booked, |j| {
                if starts[j] == NO_OFFER {
                    return;
                }
                let later = !any_loads && only_later[j] && passes < MAX_FIXED_POINT_ITERS;
                let next = &tasks[j].activities[cursor[j]];
                if later && open_end.holds(next, booked_to.max(ready[j])) {
                    // It may start later than it did, and that is all: what it gave before is
                    // a bound, and asking can wait until that is the earliest there is.
                    stale[j] = true;
                } else {
                    (starts[j], kept[j]) = (NO_OFFER, None);
                    asks.push(j);
                }
            });
            ready[i] = placement.end_ms;
            previous[i] = Some((placement.start_ms, placement.end_ms));
            settled.insert(&activity.id, Some(placement.end_ms));
            came_from[i] = placement
                .selections
                .iter()
                .map(|&(rid, _, _)| rid)
                .collect();
            cursor[i] += 1;
        }
        record
    }

    /// What the resources with a transition matrix are set up for after `piece`.
    fn remember(&self, last_run: &mut LastRun, task: &Task, piece: &Placement) {
        for (resource_id, _, _) in &piece.selections {
            let companion = piece.companions.contains(resource_id);
            if !companion && self.transition_matrices.has_matrix(resource_id) {
                last_run.ran(resource_id, piece.start_ms, &task.category);
            }
        }
    }

    /// The resources a booking on which can change `placement`, the offer of
    /// `activity`: the ones it holds, and the candidates with a transition
    /// matrix. A booking only takes time from a resource, so a candidate the
    /// offer passed over can only get later — except that a matrix charges a
    /// set-up from the category booked last, which a booking changes, and that
    /// where two requirements may take the same resource, what the first takes
    /// decides what the second finds: a booking that turns the first to another
    /// resource can let both start earlier, so every candidate counts.
    fn read_by<'r>(
        &self,
        activity: &'r Activity,
        placement: &Placement,
        among: Among<'r>,
    ) -> Vec<&'r str> {
        let mut read: Vec<&str> = Vec::new();
        let pools = || (0..activity.resource_requirements.len()).map(|k| &among.pools[k]);
        let shared = pools().enumerate().any(|(k, pool)| {
            pools()
                .take(k)
                .any(|earlier| pool.iter().any(|r| earlier.contains(r)))
        });
        for r in (0..activity.resource_requirements.len()).flat_map(|k| among.accepted(k)) {
            let held = placement.selections.iter().any(|&(s, _, _)| s == r.id);
            if held || shared || self.transition_matrices.has_matrix(&r.id) {
                for id in std::iter::once(&r.id).chain(&r.companions) {
                    if !read.contains(&id.as_str()) {
                        read.push(id);
                    }
                }
            }
        }
        read
    }

    /// [`place_activity`](Self::place_activity), ending no earlier than
    /// `finish_floor` plus the transport from `came_from` to the resources
    /// chosen — a step that overlaps the previous one cannot end before it
    /// ([`Overlap::earliest_end`](crate::models::Overlap::earliest_end)). An
    /// offer that ends too early is made again that much later.
    #[allow(clippy::too_many_arguments)]
    fn place_ending_after<'r>(
        &self,
        activity: &Activity,
        task: &Task,
        timelines: &Timelines,
        own: Option<&ResourceTimeline>,
        last_run: &LastRun,
        among: Among<'r>,
        ready: i64,
        came_from: &[&'r str],
        finish_floor: Option<i64>,
    ) -> Option<Placement<'r>> {
        let place = |ready: i64| {
            self.place_pieces(
                activity, task, timelines, own, last_run, among, ready, came_from,
            )
        };
        let placement = place(ready)?;
        let Some(floor) = finish_floor else {
            return Some(placement);
        };
        // How far short of the floor (and the transport to where it runs) an
        // offer ends.
        let short = |p: &Placement| -> i64 {
            let to: Vec<&str> = p.selections.iter().map(|&(rid, _, _)| rid).collect();
            let transport = transport_between(
                |id| among.resources.iter().find(|r| r.id == id),
                came_from.iter().copied(),
                &to,
            );
            floor + transport - p.end_ms
        };
        let (mut lo, mut hi, mut best) = (ready, ready, placement);
        // Later by as much as it ends too early, until it does not — exact
        // for work that runs without a pause. `ready` is before the
        // transport, which the offer adds again.
        while short(&best) > 0 {
            lo = hi;
            hi += short(&best);
            best = place(hi)?;
        }
        // Work that pauses (a break inside the span) can overshoot: the
        // earliest start whose end clears the floor lies in `(lo, hi]`.
        while short(&best) < 0 && hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            match place(mid) {
                Some(p) if short(&p) <= 0 => (hi, best) = (mid, p),
                _ => lo = mid,
            }
        }
        Some(best)
    }

    /// `activity` placed whole, or split into parts
    /// ([`Activity::split`]) — whichever ends first, the fewer parts on a
    /// tie. For each number of parts `k` it tries the work in equal parts,
    /// each part going where it fits first with the parts before it booked
    /// (so the next part takes another resource while one is busy), and then
    /// the work divided so the parts end together, from when each part could
    /// start and how fast it runs there — a resource free later gets less
    /// (Xing & Zhang 2000, splitting on parallel machines).
    #[allow(clippy::too_many_arguments)]
    fn place_pieces<'r>(
        &self,
        activity: &Activity,
        task: &Task,
        timelines: &Timelines,
        own: Option<&ResourceTimeline>,
        last_run: &LastRun,
        among: Among<'r>,
        ready: i64,
        came_from: &[&'r str],
    ) -> Option<Placement<'r>> {
        let whole = self.place_activity(
            activity, task, timelines, own, last_run, among, ready, came_from,
        );
        let work = activity.duration.process_ms;
        let Some(split) = activity.split.filter(|s| s.max_parts > 1 && work > 1) else {
            return whole;
        };
        let most = match split.min_part_ms {
            0 => i64::from(split.max_parts),
            min => (work / min).min(i64::from(split.max_parts)),
        }
        .min(work);
        let mut best = whole;
        for k in 2..=most {
            let equal: Vec<i64> = (0..k).map(|i| work / k + i64::from(i < work % k)).collect();
            let place = |works: &[i64]| {
                self.place_parts(
                    activity, task, timelines, own, last_run, among, ready, came_from, works,
                )
            };
            let Some(even) = place(&equal) else {
                continue;
            };
            let balanced = balanced_works(activity, &even, work, split.min_part_ms)
                .and_then(|works| place(&works));
            for tried in std::iter::once(even).chain(balanced) {
                if best.as_ref().is_none_or(|b| tried.end_ms < b.end_ms) {
                    best = Some(tried);
                }
            }
        }
        best
    }

    /// `activity` as parts doing `works` of its processing, placed one
    /// after another, each with the ones before it booked. `None` when a
    /// part cannot be placed.
    #[allow(clippy::too_many_arguments)]
    fn place_parts<'r>(
        &self,
        activity: &Activity,
        task: &Task,
        timelines: &Timelines,
        own: Option<&ResourceTimeline>,
        last_run: &LastRun,
        among: Among<'r>,
        ready: i64,
        came_from: &[&'r str],
        works: &[i64],
    ) -> Option<Placement<'r>> {
        let mut timelines = timelines.clone();
        let mut last_run = last_run.clone();
        let mut parts: Vec<(Part, Placement)> = Vec::with_capacity(works.len());
        for (index, &work_ms) in works.iter().enumerate() {
            let part = Part {
                index: i32::try_from(index).expect("parts are at most max_parts, an i32"),
                work_ms,
            };
            let piece = activity.part(part);
            let at = self.place_activity(
                &piece, task, &timelines, own, &last_run, among, ready, came_from,
            )?;
            for (rid, _, usage) in &at.selections {
                timelines
                    .get_mut(rid)
                    .expect("selection references known resource")
                    .book(at.start_ms, at.end_ms, *usage);
                if !at.companions.contains(rid) && self.transition_matrices.has_matrix(rid) {
                    last_run.ran(rid, at.start_ms, &task.category);
                }
            }
            parts.push((part, at));
        }
        let start_ms = parts.iter().map(|(_, at)| at.start_ms).min()?;
        let end_ms = parts.iter().map(|(_, at)| at.end_ms).max()?;
        let mut selections: Vec<(&'r str, i64, i32)> = Vec::new();
        let mut companions: Vec<&'r str> = Vec::new();
        for (_, at) in &parts {
            selections.extend(at.selections.iter().cloned());
            companions.extend(at.companions.iter().cloned());
        }
        Some(Placement {
            start_ms,
            end_ms,
            selections,
            companions,
            parts,
        })
    }

    /// Finds the earliest common start for an activity across all its
    /// resource requirements (serial-SGS fixed point), from `ready` on --
    /// and on each resource, no earlier than the work arrives there from the
    /// resources its task's previous activity ran on (`came_from`, by
    /// [`Resource::transport_ms`]).
    #[allow(clippy::too_many_arguments)]
    fn place_activity<'r>(
        &self,
        activity: &Activity,
        task: &Task,
        timelines: &Timelines,
        own: Option<&ResourceTimeline>,
        last_run: &LastRun,
        among: Among<'r>,
        ready: i64,
        came_from: &[&'r str],
    ) -> Option<Placement<'r>> {
        self.place_activity_from(
            activity,
            task,
            timelines,
            own,
            last_run,
            among,
            ready,
            came_from,
            i64::MIN,
        )
    }

    /// [`place_activity`](Self::place_activity), starting no earlier than
    /// `not_before`.
    #[allow(clippy::too_many_arguments)]
    fn place_activity_from<'r>(
        &self,
        activity: &Activity,
        task: &Task,
        timelines: &Timelines,
        own: Option<&ResourceTimeline>,
        last_run: &LastRun,
        among: Among<'r>,
        ready: i64,
        came_from: &[&'r str],
        not_before: i64,
    ) -> Option<Placement<'r>> {
        let resources = among.resources;
        let ready = activity.release_time.map_or(ready, |r| ready.max(r));
        let lookup = |id: &str| resources.iter().find(|r| r.id == id);
        let moves = came_from
            .iter()
            .any(|id| lookup(id).is_some_and(|r| !r.transport_ms.is_empty()));
        let arrival = |rid: &str| -> i64 {
            if moves {
                ready + transport_between(lookup, came_from.iter().copied(), &[rid])
            } else {
                ready
            }
        };
        // The setup a resource charges for this activity when it starts there at
        // `t`, given the activity's own setup on the resources it runs on.
        let any_matrix = !self.transition_matrices.is_empty();
        let setup_for = |resource_id: &str, t: i64, own_setup_ms: i64| -> i64 {
            if !any_matrix {
                return own_setup_ms;
            }
            self.transition_matrices.setup_ms(
                resource_id,
                last_run.before(resource_id, t),
                &task.category,
                own_setup_ms,
            )
        };

        let any_companions = resources.iter().any(|r| !r.companions.is_empty());

        // Phase 1: 고정점 — 모든 requirement가 t에서 시작 가능한 최소 t.
        // Each candidate is judged on its own time there; at the same start
        // the one that processes faster is taken (non-delay first, then the
        // shorter processing).
        let mut t = ready.max(not_before);
        let mut selections: Vec<(&'r str, i32)> = Vec::new();
        let mut fits: Vec<(i64, i64, &'r str)> = Vec::new();
        for _ in 0..MAX_FIXED_POINT_ITERS {
            selections.clear();
            let mut t_next = t;
            for (k, req) in activity.resource_requirements.iter().enumerate() {
                fits.clear();
                fits.extend(among.placed(k).filter_map(|(at, r)| {
                    let rid = r.id.as_str();
                    let d = activity.duration_on([rid]);
                    let mut from = t.max(arrival(rid)).max(last_run.since(rid));
                    // What an earlier requirement of this activity already takes of the
                    // resource counts: two requirements overload a resource of capacity
                    // one, which then fills only one of them.
                    let usage = req.usage
                        + selections
                            .iter()
                            .filter(|(taken, _)| *taken == rid)
                            .map(|&(_, units)| units)
                            .sum::<i32>();
                    // The setup holds until the next pin there starts: from then on
                    // the resource is set up for the pin's work.
                    let fit = loop {
                        let span = setup_for(rid, from, d.setup_ms) + d.process_ms + d.teardown_ms;
                        let fit = earliest_start_on(
                            at,
                            r,
                            usage,
                            from,
                            span,
                            activity.resumable,
                            timelines,
                        );
                        match (fit, last_run.next_pin(rid, from)) {
                            (fit, Some(pin)) if fit.is_none_or(|fit| fit >= pin) => from = pin,
                            (fit, _) => break fit?,
                        }
                    };
                    Some((fit, d.process_ms, rid))
                }));
                // 동시각이면 짧은 처리, 그다음 자원 선언 순서 (stable sort)
                fits.sort_by_key(|&(fit, process, _)| (fit, process));
                if (fits.len() as i32) < req.quantity {
                    return None; // 후보 부족 — 영원히 충족 불가
                }
                for &(fit, _, rid) in fits.iter().take(req.quantity as usize) {
                    t_next = t_next.max(fit);
                    selections.push((rid, req.usage));
                }
            }
            if t_next == t {
                break;
            }
            t = t_next;
        }

        // Phase 2: the time on the chosen resources together, with a common
        // span D (the largest setup), re-checked on every resource.
        let time = activity.duration_on(selections.iter().map(|&(rid, _)| rid));
        let mut selections: Vec<(&'r str, i64, i32)> = selections
            .into_iter()
            .map(|(rid, usage)| (rid, 0, usage))
            .collect();
        let runs_on = selections.len();
        // The setups when it starts at `t`, and the span they make.
        let set_up = |selections: &mut Vec<(&'r str, i64, i32)>, t: i64| -> i64 {
            for (rid, setup, _) in &mut selections[..runs_on] {
                *setup = setup_for(rid, t, time.setup_ms);
            }
            let setups = selections.iter().map(|&(_, setup, _)| setup);
            setups.max().unwrap_or(0) + time.process_ms + time.teardown_ms
        };
        // The resources chosen hold their companions for the same span; a
        // companion has no setup of its own and does not change the time.
        let mut companions: Vec<&'r str> = Vec::new();
        for c in selections
            .iter()
            .filter(|_| any_companions)
            .flat_map(|(rid, _, _)| companions_of(rid, resources))
        {
            if selections.iter().all(|(s, _, _)| s != c) && !companions.contains(&c.as_str()) {
                companions.push(c);
            }
        }
        selections.extend(companions.iter().map(|&c| (c, 0, 1)));
        // Until when those setups hold.
        let next_pin = |selections: &[(&'r str, i64, i32)], t: i64| {
            let pins = selections[..runs_on]
                .iter()
                .filter_map(|(rid, _, _)| last_run.next_pin(rid, t));
            pins.min()
        };
        if activity.resumable {
            loop {
                let d = set_up(&mut selections, t);
                let pin = next_pin(&selections, t);
                let (at, with) = (selections.clone(), companions.clone());
                let placed = Self::place_resumable(timelines, own, at, with, t, d);
                match pin {
                    Some(pin) if placed.as_ref().is_none_or(|p| p.start_ms >= pin) => t = pin,
                    _ => return placed,
                }
            }
        }
        for _ in 0..MAX_FIXED_POINT_ITERS {
            let d = set_up(&mut selections, t);
            // None: 캘린더가 D를 영원히 못 담음
            let fits = || -> Option<i64> {
                let mut fits = t;
                for (rid, _, _) in &selections {
                    let tl = timelines.get(rid).expect("selected resource has timeline");
                    fits = fits.max(tl.earliest_fit(t, d, taken_of(&selections, rid))?);
                }
                // Within the activity's own working time.
                if let Some(own) = own {
                    fits = fits.max(own.earliest_fit(t, d, 1)?);
                }
                Some(fits)
            };
            let t_next = match (fits(), next_pin(&selections, t)) {
                (fits, Some(pin)) if fits.is_none_or(|fits| fits >= pin) => pin,
                (fits, _) => fits?,
            };
            if t_next == t {
                return Some(Placement {
                    start_ms: t,
                    end_ms: t + d,
                    selections,
                    companions,
                    parts: Vec::new(),
                });
            }
            t = t_next;
        }
        None // 고정점 미수렴 (방어적 상한 — property test가 실질 커버)
    }

    /// The earliest `[start, end)` from `t` on in which `work_ms` of work
    /// runs while every selected resource is in working time, pausing
    /// otherwise, with every selected resource free throughout
    /// ([`Activity::resumable`]).
    fn place_resumable<'r>(
        timelines: &Timelines,
        own: Option<&ResourceTimeline>,
        selections: Vec<(&'r str, i64, i32)>,
        companions: Vec<&'r str>,
        t: i64,
        work_ms: i64,
    ) -> Option<Placement<'r>> {
        let selected: Vec<(&ResourceTimeline, i32)> = selections
            .iter()
            .map(|(rid, _, _)| {
                (
                    timelines.get(rid).expect("selected resource has timeline"),
                    taken_of(&selections, rid),
                )
            })
            .collect();
        if selected.iter().any(|(tl, usage)| *usage > tl.capacity()) {
            return None; // never fits
        }
        // The activity's own working time joins its resources'.
        let working: Vec<&crate::models::WorkingTime> = selected
            .iter()
            .map(|(tl, _)| *tl)
            .chain(own)
            .filter_map(ResourceTimeline::working)
            .collect();
        let mut from = t;
        loop {
            let (start_ms, end_ms) = crate::models::joint_resumable(&working, from, work_ms)?;
            let held = selected
                .iter()
                .filter_map(|(tl, usage)| tl.held_until(start_ms, end_ms, *usage))
                .max();
            match held {
                Some(later) => from = later,
                None => {
                    return Some(Placement {
                        start_ms,
                        end_ms,
                        selections,
                        companions,
                        parts: Vec::new(),
                    })
                }
            }
        }
    }

    /// Schedules from a request.
    ///
    /// Re-annotates with the request's constraints so `TimeWindow`,
    /// `Synchronize`, `NoOverlap`, tightened `Capacity`, and cross-task
    /// `Precedence` breaches are reported in `Schedule::violations`.
    pub fn schedule_request(&self, request: &ScheduleRequest) -> Schedule {
        let scheduler = Self {
            load_waits: self.load_waits.clone(),
            transition_matrices: request.transition_matrices.clone(),
            rules: self.rules.clone(),
            fixed: self.fixed.clone(),
            cheap_offers: self.cheap_offers,
            offer_memos: self.offer_memos,
        };
        let mut schedule = scheduler.schedule(&request.problem, request.start_time_ms);
        let input = super::feasibility::FeasibilityInput {
            tasks: request.problem.tasks(),
            resources: request.problem.resources(),
            constraints: &request.constraints,
        };
        super::feasibility::annotate_schedule(&mut schedule, &input);
        schedule
    }
}

/// The working time of `activity`'s own calendar as a timeline nothing books,
/// if it has one.
fn own_timeline(activity: &Activity) -> Option<ResourceTimeline> {
    let calendar = activity.calendar.clone()?;
    Some(ResourceTimeline::new(
        &Resource::new(&activity.id, "").with_calendar(calendar),
    ))
}

/// When `activity`, which holds no resource, runs from `from` on: its whole
/// time at once, within its own working time (`own`) — pausing outside it
/// when the activity is resumable. `None` if that time never holds it.
fn time_only_span(
    activity: &Activity,
    own: Option<&ResourceTimeline>,
    from: i64,
) -> Option<(i64, i64)> {
    let work = activity.duration.total_ms();
    match own {
        None => Some((from, from + work)),
        Some(own) if activity.resumable => own.earliest_resumable(from, work, 1),
        Some(own) => own.earliest_fit(from, work, 1).map(|t| (t, t + work)),
    }
}

/// The start of a task that makes no offer: it is done, or waits for another's.
const NO_OFFER: i64 = i64::MAX;

/// The ledger of every resource, in the order of the problem's resources.
#[derive(Clone, Default)]
struct Timelines {
    ledgers: Vec<ResourceTimeline>,
    /// Where each resource stands, by id. The copies share it.
    position: Arc<FastMap<String, usize>>,
}

impl Timelines {
    fn of(resources: &[Resource]) -> Self {
        resources.iter().map(ResourceTimeline::new).collect()
    }

    fn get(&self, id: &str) -> Option<&ResourceTimeline> {
        Some(&self.ledgers[*self.position.get(id)?])
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut ResourceTimeline> {
        Some(&mut self.ledgers[*self.position.get(id)?])
    }
}

impl FromIterator<ResourceTimeline> for Timelines {
    fn from_iter<I: IntoIterator<Item = ResourceTimeline>>(ledgers: I) -> Self {
        let ledgers: Vec<ResourceTimeline> = ledgers.into_iter().collect();
        let places = ledgers.iter().enumerate();
        let position = places.map(|(k, l)| (l.resource_id.clone(), k)).collect();
        Self {
            ledgers,
            position: Arc::new(position),
        }
    }
}

/// The time every resource works through to the end: whatever starts in it after the last
/// booking is in nobody's way, so an activity that fits there can always be placed.
struct OpenEnd {
    from: i64,
    to: i64,
    /// The stretches of working time of all the resources.
    stretches: usize,
}

impl OpenEnd {
    fn of<'t>(timelines: impl Iterator<Item = &'t ResourceTimeline>) -> Self {
        let mut open = Self {
            from: i64::MIN,
            to: i64::MAX,
            stretches: 0,
        };
        for working in timelines.filter_map(ResourceTimeline::working) {
            let (from, to) = working.last_stretch().unwrap_or((i64::MAX, i64::MIN));
            open.from = open.from.max(from);
            open.to = open.to.min(to);
            open.stretches += working.stretches();
        }
        open
    }

    /// Whether `activity`, ready and with every resource free from `free` on, fits in it.
    fn holds(&self, activity: &Activity, free: i64) -> bool {
        let from = activity
            .release_time
            .unwrap_or(free)
            .max(free)
            .max(self.from);
        let d = activity.duration;
        from.checked_add(d.setup_ms + d.process_ms + d.teardown_ms)
            .is_some_and(|end| end <= self.to)
    }
}

/// Puts into `at` the places of the earliest of `starts`, in order; none where nobody offers.
fn earliest(starts: impl Iterator<Item = (usize, i64)>, at: &mut Vec<usize>) {
    at.clear();
    let mut now = NO_OFFER;
    for (k, start) in starts {
        if start < now {
            now = start;
            at.clear();
        }
        if start == now && start != NO_OFFER {
            at.push(k);
        }
    }
}

/// What a placement leaves behind: the whole schedule, or for a search only what its cost is
/// made of ([`Ends`]).
pub(crate) trait Record {
    /// A pin, before anything is placed.
    fn pinned(&mut self, pin: &Assignment);
    /// The `i`-th task's `activity`, or a part of it, on its resources.
    fn placed(
        &mut self,
        i: usize,
        task: &Task,
        activity: &Activity,
        part: Option<Part>,
        piece: &Placement,
    );
    /// The `i`-th task's activity at `step`, which holds no resource.
    fn time_only(&mut self, i: usize, task: &Task, step: usize, span: (i64, i64));
    /// An activity that nothing it needs ever has room for is left out.
    fn left_out(&mut self) {}
}

impl Record for Schedule {
    fn pinned(&mut self, pin: &Assignment) {
        self.add_assignment(pin.clone());
    }

    fn placed(
        &mut self,
        _: usize,
        task: &Task,
        activity: &Activity,
        part: Option<Part>,
        piece: &Placement,
    ) {
        for (resource_id, setup_ms, _) in &piece.selections {
            let mut assignment = Assignment::new(
                &activity.id,
                &task.id,
                *resource_id,
                piece.start_ms,
                piece.end_ms,
            )
            .with_setup(*setup_ms);
            assignment.part = part;
            self.add_assignment(assignment);
        }
    }

    fn time_only(&mut self, _: usize, task: &Task, step: usize, (start, end): (i64, i64)) {
        self.time_only.push(
            TimeOnlySpan::new(&task.activities[step].id, &task.id, start, end)
                .with_sequence(step as i32 + 1),
        );
    }
}

/// When the work ends, and nothing else of the schedule.
pub(crate) struct Ends<'a> {
    tasks: &'a [Task],
    /// By task, in the problem's order; `None` while nothing of it is placed.
    of_task: Vec<Option<i64>>,
    /// The latest of all, an external booking's included.
    latest: Option<i64>,
    /// Whether an activity found no place.
    left_out: bool,
}

impl<'a> Ends<'a> {
    pub(crate) fn of(tasks: &'a [Task]) -> Self {
        Self {
            tasks,
            of_task: vec![None; tasks.len()],
            latest: None,
            left_out: false,
        }
    }

    /// The makespan, as [`Schedule::makespan_ms`] has it.
    pub(crate) fn makespan_ms(&self) -> i64 {
        self.latest.unwrap_or(0)
    }

    /// The tardiness of every task placed, added up.
    pub(crate) fn tardiness_ms(&self) -> i64 {
        self.tasks
            .iter()
            .zip(&self.of_task)
            .filter_map(|(task, end)| Some(task.tardiness_ms((*end)?)))
            .sum()
    }

    fn ends(&mut self, i: Option<usize>, end_ms: i64) {
        self.latest = self.latest.max(Some(end_ms));
        if let Some(i) = i {
            self.of_task[i] = self.of_task[i].max(Some(end_ms));
        }
    }
}

impl Record for Ends<'_> {
    fn pinned(&mut self, pin: &Assignment) {
        let of = self.tasks.iter().position(|t| t.id == pin.task_id);
        self.ends(of, pin.end_ms);
    }

    fn placed(&mut self, i: usize, _: &Task, _: &Activity, _: Option<Part>, piece: &Placement) {
        self.ends(Some(i), piece.end_ms);
    }

    fn time_only(&mut self, i: usize, _: &Task, _: usize, (_, end): (i64, i64)) {
        self.ends(Some(i), end);
    }

    fn left_out(&mut self) {
        self.left_out = true;
    }
}

/// What placing a problem looks up in it, found once however many times it is placed.
pub(crate) struct Prepared<'a> {
    tasks: &'a [Task],
    resources: &'a [Resource],
    /// The working time of each activity with a calendar of its own, as a timeline nothing
    /// books.
    own: FastMap<&'a str, ResourceTimeline>,
    /// Where each resource stands among the problem's.
    position: FastMap<&'a str, usize>,
    /// The resources each requirement accepts, by task and step, read from the names it lists.
    pools: Vec<Vec<Vec<Vec<usize>>>>,
    /// The ones each activity may run on, as sets (WINQ asks whether two meet).
    eligible: Vec<Vec<ResourceSet>>,
    /// The resources a booking on which can move the start of each activity's offer, where that
    /// is more than `eligible`: the companions they hold as well.
    start_reads: Option<Vec<Vec<ResourceSet>>>,
    /// Every resource's ledger before anything is booked.
    unbooked: Timelines,
    open_end: OpenEnd,
    /// The problem laid out for placing by key alone, where it can be.
    plain: Option<Plain>,
}

impl<'a> Prepared<'a> {
    pub(crate) fn new(problem: &'a Problem) -> Self {
        let (tasks, resources) = (problem.tasks(), problem.resources());
        let position: FastMap<&str, usize> = resources
            .iter()
            .enumerate()
            .map(|(k, r)| (r.id.as_str(), k))
            .collect();
        let pools: Vec<Vec<Vec<Vec<usize>>>> = tasks
            .iter()
            .map(|t| {
                t.activities
                    .iter()
                    .map(|a| pools_of(a, resources, &position))
                    .collect()
            })
            .collect();
        let eligible: Vec<Vec<ResourceSet>> = pools
            .iter()
            .map(|steps| {
                steps
                    .iter()
                    .map(|pools| ResourceSet::of(resources.len(), pools.iter().flatten().copied()))
                    .collect()
            })
            .collect();
        let held = resources.iter().any(|r| !r.companions.is_empty());
        let start_reads = held.then(|| {
            eligible
                .iter()
                .map(|steps| {
                    steps
                        .iter()
                        .map(|set| set.with_companions(resources, &position))
                        .collect()
                })
                .collect()
        });
        let unbooked = Timelines::of(resources);
        Self {
            plain: Plain::of(tasks, resources, &position),
            tasks,
            resources,
            own: tasks
                .iter()
                .flat_map(|t| &t.activities)
                .filter_map(|a| Some((a.id.as_str(), own_timeline(a)?)))
                .collect(),
            position,
            pools,
            eligible,
            start_reads,
            open_end: OpenEnd::of(unbooked.ledgers.iter()),
            unbooked,
        }
    }
}

/// A problem of its own, for placing by key again and again: as numbers where that is enough
/// (a fraction of the problem's memory), and whole where it is not.
pub(super) enum Laid {
    Plain(Plain),
    Whole(Box<Problem>),
}

impl Laid {
    /// For `scheduler`, whose pins and setups take the whole problem.
    pub(super) fn of(problem: Problem, scheduler: &SimpleScheduler) -> Self {
        if !(scheduler.fixed.is_empty() && scheduler.transition_matrices.is_empty()) {
            return Self::Whole(Box::new(problem));
        }
        let position: FastMap<&str, usize> = (problem.resources().iter().enumerate())
            .map(|(k, r)| (r.id.as_str(), k))
            .collect();
        match Plain::of(problem.tasks(), problem.resources(), &position) {
            Some(plain) => Self::Plain(plain),
            None => Self::Whole(Box::new(problem)),
        }
    }

    /// The total tardiness of the problem placed by `keys`, by the deadlines of `tasks` (its own
    /// but for their times and deadlines); `None` if an activity found no place, as the
    /// lateness of what is left out is not known.
    pub(super) fn tardiness_ms(
        &self,
        tasks: &[Task],
        scheduler: &SimpleScheduler,
        keys: &[Vec<f64>],
        start_ms: i64,
    ) -> Option<i64> {
        let of_task = match self {
            Self::Plain(plain) => plain.place(tasks, keys, start_ms)?.of_task,
            Self::Whole(problem) => {
                let by_key = scheduler.clone().with_decision_keys(keys.to_vec());
                let ends = Ends::of(problem.tasks());
                let ends = by_key.place_prepared(&Prepared::new(problem), start_ms, ends);
                if ends.left_out {
                    return None;
                }
                ends.of_task
            }
        };
        let late = |(task, end): (&Task, &Option<i64>)| end.map_or(0, |end| task.tardiness_ms(end));
        Some(tasks.iter().zip(&of_task).map(late).sum())
    }
}

/// An order of activity ids as one key per activity: its place, and last of all where it has none.
fn keys_of(tasks: &[Task], places: &HashMap<String, usize>) -> Vec<Vec<f64>> {
    let key = |a: &Activity| places.get(&a.id).map_or(f64::INFINITY, |&p| p as f64);
    tasks
        .iter()
        .map(|task| task.activities.iter().map(key).collect())
        .collect()
}

/// The candidate with the lowest key for the activity it would start next (`cursor[task]`):
/// as [`RuleEngine::best_of`] decides for one rule that scores a task by that key -- a score
/// beats the best so far only by more than the engine's relative tolerance, so a tie goes to
/// the candidate listed first.
fn lowest_key(
    keys: &[Vec<f64>],
    mut candidates: impl Iterator<Item = usize>,
    cursor: &[usize],
) -> usize {
    let key = |i: usize| {
        keys.get(i)
            .and_then(|task| task.get(cursor[i]))
            .copied()
            .unwrap_or(f64::INFINITY)
    };
    let mut best = candidates.next().expect("the conflict set is non-empty");
    let mut best_key = key(best);
    for i in candidates {
        let k = key(i);
        if comes_before(k, best_key, DEFAULT_EPSILON) {
            best = i;
            best_key = k;
        }
    }
    best
}

/// The state a rule judges one decision on.
///
/// Every task with an offer is waiting; for each one competing now: its
/// imminent activity, the work left on it, when it joined the queue, and how
/// many other waiting tasks want a resource its next activity can use
/// (WINQ). The average imminent operation
/// is over the conflict set (ATC's `p̄`). Utilization is booked time over the
/// planned span so far, per unit of capacity (LPUL).
#[allow(clippy::too_many_arguments)]
fn decision_context(
    fields: ContextFields,
    tasks: &[Task],
    eligible: &[Vec<ResourceSet>],
    timelines: &Timelines,
    fixed: &HashMap<&str, Vec<&Assignment>>,
    cursor: &[usize],
    ready: &[i64],
    offers: &[(usize, i64)],
    conflict: &[usize],
    start_time_ms: i64,
) -> SchedulingContext {
    let time = conflict
        .iter()
        .map(|&k| offers[k].1)
        .min()
        .expect("the conflict set is non-empty");
    let mut context = SchedulingContext::at_time(time);

    // The offers by the resources their activity may use, counted: a queue is asked of a few
    // distinct sets of resources, never of every offer (that would be competing tasks times
    // offers at each decision), and each distinct set is asked once.
    let mut wanted: Vec<(&ResourceSet, usize)> = Vec::new();
    let mut queue_of: HashMap<&[u64], usize> = HashMap::new();
    if fields.contains(ContextFields::NEXT_QUEUE) {
        let mut at: HashMap<&[u64], usize> = HashMap::new();
        for &(i, _) in offers {
            let set = &eligible[i][cursor[i]];
            match at.get(set.0.as_slice()) {
                Some(&g) => wanted[g].1 += 1,
                None => {
                    at.insert(set.0.as_slice(), wanted.len());
                    wanted.push((set, 1));
                }
            }
        }
    }
    // The rules judge the competing tasks only, so their entries are the
    // ones filled.
    let per_task = ContextFields::REMAINING_WORK
        .union(ContextFields::NEXT_QUEUE)
        .union(ContextFields::ARRIVALS)
        .union(ContextFields::IMMINENT_ACTIVITY);
    if fields.intersects(per_task) {
        for &k in conflict {
            let i = offers[k].0;
            let (task, c) = (&tasks[i], cursor[i]);
            if fields.contains(ContextFields::REMAINING_WORK) {
                let remaining: i64 = task.activities[c..]
                    .iter()
                    .map(|a| a.duration.total_ms())
                    .sum();
                context.remaining_work.insert(task.id.clone(), remaining);
            }
            if fields.contains(ContextFields::NEXT_QUEUE) {
                let next_queue = task.activities[c + 1..]
                    .iter()
                    .position(|a| {
                        !a.resource_requirements.is_empty() && !fixed.contains_key(a.id.as_str())
                    })
                    .map(|n| {
                        let usable = &eligible[i][c + 1 + n];
                        let ahead = *queue_of.entry(usable.0.as_slice()).or_insert_with(|| {
                            wanted
                                .iter()
                                .filter(|(set, _)| set.meets(usable))
                                .map(|&(_, offers)| offers)
                                .sum()
                        });
                        // The task's own offer is not in the queue ahead of it.
                        ahead - usize::from(eligible[i][c].meets(usable))
                    })
                    .unwrap_or(0);
                context
                    .next_queue_length
                    .insert(task.id.clone(), next_queue);
            }
            if fields.contains(ContextFields::IMMINENT_ACTIVITY) {
                context.imminent_activity.insert(task.id.clone(), c);
            }
            if fields.contains(ContextFields::ARRIVALS) {
                context.arrival_times.insert(task.id.clone(), ready[i]);
            }
        }
    }

    if fields.contains(ContextFields::AVERAGE_PROCESSING_TIME) {
        let competing: i64 = conflict
            .iter()
            .map(|&k| {
                let i = offers[k].0;
                tasks[i].activities[cursor[i]].duration.total_ms()
            })
            .sum();
        context.average_processing_time = Some(competing as f64 / conflict.len() as f64);
    }

    if fields.contains(ContextFields::UTILIZATION) {
        let span = timelines
            .ledgers
            .iter()
            .filter_map(ResourceTimeline::latest_end)
            .max()
            .map_or(0, |end| end - start_time_ms);
        for tl in &timelines.ledgers {
            let load = if span > 0 {
                (tl.booked_ms() as f64 / (f64::from(tl.capacity()) * span as f64)).min(1.0)
            } else {
                0.0
            };
            context
                .resource_utilization
                .insert(tl.resource_id.clone(), load);
        }
    }
    context
}

impl Default for SimpleScheduler {
    fn default() -> Self {
        Self::new()
    }
}

/// The resources of the problem, and the ones an activity's requirements accept.
#[derive(Clone, Copy)]
struct Among<'a> {
    resources: &'a [Resource],
    /// The activity's [`pools_of`].
    pools: &'a [Vec<usize>],
}

impl<'a> Among<'a> {
    /// The resources the `k`-th requirement accepts, in the order declared
    /// ([`ResourceRequirement::eligible`](crate::models::ResourceRequirement::eligible)).
    fn accepted(&self, k: usize) -> impl Iterator<Item = &'a Resource> {
        self.placed(k).map(|(_, r)| r)
    }

    /// [`accepted`](Self::accepted), each with its position.
    fn placed(&self, k: usize) -> impl Iterator<Item = (usize, &'a Resource)> {
        let resources = self.resources;
        self.pools[k].iter().map(move |&at| (at, &resources[at]))
    }
}

/// The positions of the resources each requirement of `activity` accepts, in
/// order. A requirement names its candidates by id: looking them up once is
/// the work of every offer otherwise.
fn pools_of(
    activity: &Activity,
    resources: &[Resource],
    position: &FastMap<&str, usize>,
) -> Vec<Vec<usize>> {
    activity
        .resource_requirements
        .iter()
        .map(|req| {
            if req.candidates.is_empty() {
                return (0..resources.len())
                    .filter(|&k| req.accepts(&resources[k]))
                    .collect();
            }
            let mut pool: Vec<usize> = req
                .candidates
                .iter()
                .filter_map(|id| position.get(id.as_str()).copied())
                .filter(|&k| {
                    req.required_skills
                        .iter()
                        .all(|s| resources[k].has_skill(s))
                })
                .collect();
            pool.sort_unstable();
            pool.dedup();
            pool
        })
        .collect()
}

/// A set of resources by their position in the problem, as bits.
#[derive(Clone)]
struct ResourceSet(Vec<u64>);

impl ResourceSet {
    /// The set of `positions` among `n` resources.
    fn of(n: usize, positions: impl Iterator<Item = usize>) -> Self {
        let mut bits = vec![0u64; n.div_ceil(64)];
        for k in positions {
            bits[k / 64] |= 1 << (k % 64);
        }
        Self(bits)
    }

    /// The set with the companions of its resources.
    fn with_companions(&self, resources: &[Resource], position: &FastMap<&str, usize>) -> Self {
        let held = resources
            .iter()
            .enumerate()
            .filter(|(k, _)| self.contains(*k))
            .flat_map(|(k, r)| {
                std::iter::once(k).chain(
                    r.companions
                        .iter()
                        .filter_map(|c| position.get(c.as_str()).copied()),
                )
            });
        Self::of(resources.len(), held)
    }

    /// Whether the resource at `position` is in the set.
    fn contains(&self, position: usize) -> bool {
        self.0[position / 64] & (1 << (position % 64)) != 0
    }

    /// Whether the two sets share a resource.
    fn meets(&self, other: &Self) -> bool {
        self.0.iter().zip(&other.0).any(|(a, b)| a & b != 0)
    }
}

/// One [`ResourceSet`] per task, side by side: every decision looks through all of them.
struct ResourceSets {
    /// The words of one set.
    words: usize,
    bits: Vec<u64>,
}

impl ResourceSets {
    fn empty(tasks: usize, resources: usize) -> Self {
        let words = resources.div_ceil(64).max(1);
        Self {
            words,
            bits: vec![0; tasks * words],
        }
    }

    fn set(&mut self, i: usize, to: &ResourceSet) {
        self.bits[i * self.words..][..to.0.len()].copy_from_slice(&to.0);
    }

    /// Calls `found` with each task whose set shares a resource with `other`.
    fn meeting(&self, other: &ResourceSet, mut found: impl FnMut(usize)) {
        for (i, set) in self.bits.chunks_exact(self.words).enumerate() {
            if set.iter().zip(&other.0).any(|(a, b)| a & b != 0) {
                found(i);
            }
        }
    }
}

/// What each resource with a transition matrix was last set up for.
#[derive(Clone, Default)]
struct LastRun {
    /// The activity placed there last: its start and its task's category.
    placed: HashMap<String, (i64, String)>,
    /// The pinned activities there, by start.
    pinned: HashMap<String, Vec<(i64, String)>>,
}

impl LastRun {
    /// Reads the pins of the problem's activities. A pin held only as the
    /// companion of another resource of its activity is not run there.
    fn pin(
        &mut self,
        pins: &[Assignment],
        tasks: &[Task],
        resources: &[Resource],
        matrices: &TransitionMatrixCollection,
    ) {
        for pin in pins {
            let rid = &pin.resource_id;
            if !matrices.has_matrix(rid) {
                continue;
            }
            let of_pin = |t: &&Task| t.activities.iter().any(|a| a.id == pin.activity_id);
            let Some(task) = tasks.iter().find(of_pin) else {
                continue;
            };
            let companion = pins.iter().any(|p| {
                p.activity_id == pin.activity_id
                    && companions_of(&p.resource_id, resources).contains(rid)
            });
            if !companion {
                let there = self.pinned.entry(rid.clone()).or_default();
                there.push((pin.start_ms, task.category.clone()));
            }
        }
        for there in self.pinned.values_mut() {
            there.sort_by_key(|&(start, _)| start);
        }
    }

    /// An activity of `category` was placed on `resource_id` at `start_ms`.
    fn ran(&mut self, resource_id: &str, start_ms: i64, category: &str) {
        self.placed
            .insert(resource_id.to_string(), (start_ms, category.to_string()));
    }

    /// What `resource_id` is set up for at `t`: the work placed there last, or
    /// the last pin to have started by then if that started later.
    fn before(&self, resource_id: &str, t: i64) -> Option<&str> {
        let placed = self.placed.get(resource_id);
        let pinned = self.pinned.get(resource_id).and_then(|there| {
            let started = there.partition_point(|&(start, _)| start <= t);
            there[..started].last()
        });
        match (placed, pinned) {
            (Some(placed), Some(pinned)) if pinned.0 < placed.0 => Some(&placed.1),
            (placed, pinned) => pinned.or(placed).map(|(_, category)| category.as_str()),
        }
    }

    /// From when on work can be placed on `resource_id`: the start of the work placed there
    /// last, whose setup was made for what ran before it. Only the later parts of a split
    /// activity leave idle time ahead of them.
    fn since(&self, resource_id: &str) -> i64 {
        let placed = self.placed.get(resource_id);
        placed.map_or(i64::MIN, |&(start, _)| start)
    }

    /// When the next pin on `resource_id` after `t` starts.
    fn next_pin(&self, resource_id: &str, t: i64) -> Option<i64> {
        let there = self.pinned.get(resource_id)?;
        let started = there.partition_point(|&(start, _)| start <= t);
        there.get(started).map(|&(start, _)| start)
    }
}

/// A resolved activity placement: common interval plus per-resource setup.
#[derive(Clone)]
pub(crate) struct Placement<'r> {
    start_ms: i64,
    end_ms: i64,
    selections: Vec<(&'r str, i64, i32)>, // (resource_id, setup_ms, usage) — companions included
    /// The selections held only as companions of another.
    companions: Vec<&'r str>,
    /// The parts of a split activity, each placed; empty when it runs
    /// whole. Then the span and selections above are the parts' together.
    parts: Vec<(Part, Placement<'r>)>,
}

/// The work of `trial`'s parts divided again so they end together: each part
/// is ready when its setup is done on the resource it took (`r`) and does a
/// ms of work in `c` ms there, so all end at `E` with `Σ (E − r) / c = work`.
/// `None` when a part would get less than `min_part_ms` (or nothing) — that
/// many parts is too many to end together — or when nothing would change.
fn balanced_works(
    activity: &Activity,
    trial: &Placement,
    work: i64,
    min_part_ms: i64,
) -> Option<Vec<i64>> {
    let mut ready_rate: Vec<(f64, f64)> = Vec::with_capacity(trial.parts.len());
    for (part, at) in &trial.parts {
        let runs_on = at
            .selections
            .iter()
            .map(|&(rid, _, _)| rid)
            .filter(|rid| !at.companions.iter().any(|c| c == rid));
        let process = activity.part(*part).duration_on(runs_on).process_ms;
        if part.work_ms <= 0 || process <= 0 {
            return None;
        }
        let ready = (at.end_ms - process) as f64;
        ready_rate.push((ready, process as f64 / part.work_ms as f64));
    }
    let speed: f64 = ready_rate.iter().map(|&(_, c)| 1.0 / c).sum();
    let end = (work as f64 + ready_rate.iter().map(|&(r, c)| r / c).sum::<f64>()) / speed;
    let mut works: Vec<i64> = ready_rate
        .iter()
        .map(|&(r, c)| ((end - r) / c).round() as i64)
        .collect();
    // Whole ms that add up to the work: the rounding goes to the largest.
    let largest = (0..works.len()).max_by_key(|&i| works[i])?;
    works[largest] += work - works.iter().sum::<i64>();
    let floor = min_part_ms.max(1);
    let changed = works
        .iter()
        .zip(&trial.parts)
        .any(|(w, (p, _))| *w != p.work_ms);
    (works.iter().all(|&w| w >= floor) && changed).then_some(works)
}

/// The units of `resource_id` the selected requirements take together.
fn taken_of(selections: &[(&str, i64, i32)], resource_id: &str) -> i32 {
    selections
        .iter()
        .filter(|&&(rid, _, _)| rid == resource_id)
        .map(|&(_, _, usage)| usage)
        .sum()
}

/// The companions `resource_id` declares ([`Resource::companions`]).
fn companions_of<'a>(resource_id: &str, resources: &'a [Resource]) -> &'a [String] {
    resources
        .iter()
        .find(|r| r.id == resource_id)
        .map_or(&[], |r| r.companions.as_slice())
}

/// The earliest start from `from` on at which `resource` fits `usage` over
/// `span` and its companions ([`Resource::companions`]) are free over the same
/// span, a unit each -- or `None` if they never are. The one place that says
/// when a resource can start, for the offers placed in full and for the ones
/// whose start alone is asked ([`proposal`]).
fn earliest_start_on(
    at: usize,
    resource: &Resource,
    usage: i32,
    from: i64,
    span: i64,
    resumable: bool,
    timelines: &Timelines,
) -> Option<i64> {
    let fit = |timeline: &ResourceTimeline, t: i64, units: i32| {
        if resumable {
            timeline
                .earliest_resumable(t, span, units)
                .map(|(start, _)| start)
        } else {
            timeline.earliest_fit(t, span, units)
        }
    };
    let own = timelines.ledgers.get(at)?;
    let mut t = fit(own, from, usage)?;
    if resource.companions.is_empty() {
        return Some(t);
    }
    // Each pass that moves `t` goes past a booking or into a later stretch of
    // working time, and there are finitely many of both.
    loop {
        let mut next = t;
        for companion in &resource.companions {
            next = fit(timelines.get(companion)?, next, 1)?;
        }
        next = fit(own, next, usage)?;
        if next == t {
            return Some(t);
        }
        t = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatching::rules;
    use crate::models::{
        Activity, ActivityDuration, Resource, ResourceRequirement, TransitionMatrix,
    };

    /// A checked problem, for tests whose input is valid by construction.
    fn valid(tasks: &[Task], resources: &[Resource]) -> crate::Problem {
        crate::Problem::new(tasks.to_vec(), resources.to_vec()).expect("a valid problem")
    }

    /// A one-activity task on any of `machines`, 60 s of processing that runs
    /// at `speeds` on them.
    fn sped_task(id: &str, machines: &[(&str, f64)]) -> Task {
        let mut activity = Activity::new(format!("{id}-1"), id, 0)
            .with_process_time(60_000)
            .with_requirement(
                ResourceRequirement::new("Machine")
                    .with_candidates(machines.iter().map(|(m, _)| m.to_string()).collect()),
            );
        for &(m, speed) in machines {
            activity = activity.with_speed_on(m, speed);
        }
        Task::new(id).with_activity(activity)
    }

    fn on(id: &str, machine: &str, ms: i64) -> Task {
        Task::new(id).with_activity(
            Activity::new(format!("{id}-1"), id, 0)
                .with_process_time(ms)
                .with_requirement(
                    ResourceRequirement::new("Machine").with_candidates(vec![machine.into()]),
                ),
        )
    }

    /// An activity that waits for one that holds no resource is placed once that one has run,
    /// whichever of their tasks is listed first.
    #[test]
    fn a_wait_for_a_step_without_resources_does_not_depend_on_the_order_of_tasks() {
        let after = Task::new("after").with_activity(
            Activity::new("a", "after", 0)
                .with_process_time(10)
                .with_requirement(ResourceRequirement::new("Machine"))
                .with_predecessor("b"),
        );
        let before =
            Task::new("before").with_activity(Activity::new("b", "before", 0).with_process_time(5));
        // Starts when `a` could: decided before `a` is asked again, it would take the machine.
        let other = Task::new("other").with_release_time(5).with_activity(
            Activity::new("c", "other", 0)
                .with_process_time(10)
                .with_requirement(ResourceRequirement::new("Machine")),
        );
        let after = after.with_priority(1);
        for tasks in [
            vec![after.clone(), before.clone(), other.clone()],
            vec![before, after, other],
        ] {
            let problem =
                Problem::new(tasks, vec![Resource::new("M", "Machine")]).expect("a valid problem");
            let schedule = SimpleScheduler::new().schedule(&problem, 0);
            let starts: Vec<(&str, i64)> = schedule
                .assignments
                .iter()
                .map(|a| (a.activity_id.as_str(), a.start_ms))
                .collect();
            assert_eq!(starts, [("a", 5), ("c", 15)], "{:?}", schedule.violations);
        }
    }

    #[test]
    fn test_a_resource_holds_its_companion_for_the_whole_span() {
        // The robot works in its cell: running on the robot occupies the cell.
        let tasks = vec![on("A", "ROBOT", 30_000), on("B", "CELL", 20_000)];
        let resources = vec![
            Resource::new("ROBOT", "Machine").with_companion("CELL"),
            Resource::new("CELL", "Machine"),
        ];

        let schedule = SimpleScheduler::new().schedule(&valid(&tasks, &resources), 0);

        assert!(schedule.violations.is_empty(), "{:?}", schedule.violations);
        let spans: Vec<(&str, &str, i64, i64)> = schedule
            .assignments
            .iter()
            .map(|a| {
                (
                    a.activity_id.as_str(),
                    a.resource_id.as_str(),
                    a.start_ms,
                    a.end_ms,
                )
            })
            .collect();
        assert!(spans.contains(&("A-1", "ROBOT", 0, 30_000)));
        assert!(
            spans.contains(&("A-1", "CELL", 0, 30_000)),
            "the companion is booked: {spans:?}"
        );
        assert!(spans.contains(&("B-1", "CELL", 30_000, 50_000)));
    }

    #[test]
    fn test_a_companion_in_use_holds_back_its_resource() {
        // The cell is busy first; the robot cannot start until it is free.
        let tasks = vec![on("A", "CELL", 20_000), on("B", "ROBOT", 10_000)];
        let resources = vec![
            Resource::new("CELL", "Machine"),
            Resource::new("ROBOT", "Machine").with_companion("CELL"),
        ];

        let schedule = SimpleScheduler::new().schedule(&valid(&tasks, &resources), 0);

        assert!(schedule.violations.is_empty(), "{:?}", schedule.violations);
        let b = schedule.assignment_for_activity("B-1").expect("placed");
        assert_eq!((b.start_ms, b.end_ms), (20_000, 30_000));
    }

    #[test]
    fn test_feasibility_requires_the_companion_and_counts_it_as_no_unit() {
        let tasks = vec![on("A", "ROBOT", 30_000)];
        let resources = vec![
            Resource::new("ROBOT", "Machine").with_companion("CELL"),
            Resource::new("CELL", "Machine"),
        ];
        let input = super::super::feasibility::FeasibilityInput {
            tasks: &tasks,
            resources: &resources,
            constraints: &[],
        };
        let mut with = Schedule::new();
        with.add_assignment(Assignment::new("A-1", "A", "ROBOT", 0, 30_000));
        with.add_assignment(Assignment::new("A-1", "A", "CELL", 0, 30_000));
        assert!(super::super::feasibility::check_schedule(&with, &input).is_empty());
        let mut without = Schedule::new();
        without.add_assignment(Assignment::new("A-1", "A", "ROBOT", 0, 30_000));
        let found = super::super::feasibility::check_schedule(&without, &input);
        assert!(
            found
                .iter()
                .any(|v| v.message.contains("without its companion 'CELL'")),
            "{found:?}"
        );
    }

    #[test]
    fn test_a_companion_must_be_another_known_resource() {
        let resources = vec![
            Resource::new("ROBOT", "Machine").with_companion("NOPE"),
            Resource::new("CELL", "Machine").with_companion("CELL"),
        ];
        let errors = crate::Problem::new(vec![on("A", "CELL", 1)], resources).expect_err("refused");
        assert_eq!(
            errors
                .iter()
                .filter(|e| e.kind.code() == "invalid_resource_reference")
                .count(),
            2,
            "{errors:?}"
        );
    }

    #[test]
    fn test_the_first_activity_on_a_resource_takes_the_initial_setup() {
        let task = |id: &str, category: &str| {
            Task::new(id).with_category(category).with_activity(
                Activity::new(format!("{id}-1"), id, 0)
                    .with_process_time(1_000)
                    .with_requirement(ResourceRequirement::new("Machine")),
            )
        };
        let tasks = vec![task("A", "red"), task("B", "blue")];
        let resources = vec![Resource::new("M", "Machine")];
        let mut matrix = TransitionMatrix::new("m", "M")
            .with_default(300)
            .with_initial(500);
        matrix.set_initial("blue", 50);
        let matrices = TransitionMatrixCollection::new().with_matrix(matrix);

        let schedule = SimpleScheduler::new()
            .with_transition_matrices(matrices)
            .schedule(&valid(&tasks, &resources), 0);

        let at = |a: &str| schedule.assignment_for_activity(a).expect("placed");
        assert_eq!((at("A-1").setup_ms, at("A-1").end_ms), (500, 1_500)); // from the initial state
        assert_eq!((at("B-1").setup_ms, at("B-1").end_ms), (300, 2_800)); // red → blue: the default
    }

    const HOUR: i64 = 3_600_000;

    /// 08–12 and 13–17 on each of `days` days from 0.
    fn day_shifts(id: &str, days: i64) -> crate::models::Calendar {
        (0..days).fold(crate::models::Calendar::new(id), |c, d| {
            let day = d * 24 * HOUR;
            c.with_window(day + 8 * HOUR, day + 12 * HOUR)
                .with_window(day + 13 * HOUR, day + 17 * HOUR)
        })
    }

    fn one_activity(id: &str, hours: i64, resumable: bool) -> Task {
        let mut a = Activity::new(format!("{id}-1"), id, 0)
            .with_process_time(hours * HOUR)
            .with_requirement(ResourceRequirement::new("Machine"));
        if resumable {
            a = a.resumable();
        }
        Task::new(id).with_activity(a)
    }

    #[test]
    fn test_resumable_work_pauses_over_a_break_and_holds_the_resource() {
        let resources = vec![Resource::new("M", "Machine").with_calendar(day_shifts("c", 3))];
        let tasks = vec![one_activity("A", 3, true), one_activity("B", 6, true)];

        let schedule = SimpleScheduler::new().schedule(&valid(&tasks, &resources), 11 * HOUR);

        assert!(schedule.violations.is_empty(), "{:?}", schedule.violations);
        let at = |a: &str| {
            let x = schedule.assignment_for_activity(a).expect("placed");
            (x.start_ms, x.end_ms)
        };
        // 11–12, lunch, 13–15.
        assert_eq!(at("A-1"), (11 * HOUR, 15 * HOUR));
        // 15–17, night, next day 08–12.
        assert_eq!(at("B-1"), (15 * HOUR, (24 + 12) * HOUR));
    }

    #[test]
    fn test_work_that_is_not_resumable_waits_for_a_stretch_long_enough() {
        let resources = vec![Resource::new("M", "Machine").with_calendar(day_shifts("c", 3))];
        let tasks = vec![one_activity("A", 3, false)];

        let schedule = SimpleScheduler::new().schedule(&valid(&tasks, &resources), 11 * HOUR);

        let a = schedule.assignment_for_activity("A-1").expect("placed");
        assert_eq!((a.start_ms, a.end_ms), (13 * HOUR, 16 * HOUR));
    }

    #[test]
    fn test_resumable_work_runs_only_while_every_resource_works() {
        // The machine runs around the clock; the operator works 08–12, 13–17.
        let tasks = vec![Task::new("A").with_activity(
            Activity::new("A-1", "A", 0)
                .with_process_time(5 * HOUR)
                .with_requirement(ResourceRequirement::new("Machine"))
                .with_requirement(ResourceRequirement::new("Operator"))
                .resumable(),
        )];
        let resources = vec![
            Resource::new("M", "Machine"),
            Resource::new("OP", "Operator").with_calendar(day_shifts("c", 2)),
        ];

        let schedule = SimpleScheduler::new().schedule(&valid(&tasks, &resources), 0);

        assert!(schedule.violations.is_empty(), "{:?}", schedule.violations);
        for a in &schedule.assignments {
            assert_eq!(
                (a.start_ms, a.end_ms),
                (8 * HOUR, 14 * HOUR),
                "{}",
                a.resource_id
            );
        }
    }

    #[test]
    fn test_feasibility_counts_the_working_time_of_resumable_work() {
        let tasks = vec![one_activity("A", 3, true)];
        let resources = vec![Resource::new("M", "Machine").with_calendar(day_shifts("c", 1))];
        let input = super::super::feasibility::FeasibilityInput {
            tasks: &tasks,
            resources: &resources,
            constraints: &[],
        };
        let check = |start: i64, end: i64| {
            let mut s = Schedule::new();
            s.add_assignment(Assignment::new("A-1", "A", "M", start, end));
            super::super::feasibility::check_schedule(&s, &input)
        };
        assert!(check(11 * HOUR, 15 * HOUR).is_empty());
        // Only 2 h of working time in 11–14.
        assert!(!check(11 * HOUR, 14 * HOUR).is_empty());
        // Starts in the lunch break.
        assert!(!check(12 * HOUR, 16 * HOUR).is_empty());
    }

    #[test]
    fn test_speed_divides_processing_and_breaks_a_tie_at_the_same_start() {
        let machines = [("SLOW", 0.5), ("FAST", 2.0)];
        let tasks: Vec<Task> = ["A", "B", "C"]
            .iter()
            .map(|id| sped_task(id, &machines))
            .collect();
        let resources = vec![
            Resource::new("SLOW", "Machine"),
            Resource::new("FAST", "Machine"),
        ];

        let schedule = SimpleScheduler::new().schedule(&valid(&tasks, &resources), 0);

        assert!(schedule.violations.is_empty(), "{:?}", schedule.violations);
        let at = |a: &str| schedule.assignment_for_activity(a).expect("placed");
        // Both free at 0: the faster takes the first; the slow one is not left
        // idle (non-delay) and takes the second; the third waits for FAST.
        assert_eq!(
            (at("A-1").resource_id.as_str(), at("A-1").end_ms),
            ("FAST", 30_000)
        );
        assert_eq!(
            (at("B-1").resource_id.as_str(), at("B-1").end_ms),
            ("SLOW", 120_000)
        );
        assert_eq!(
            (
                at("C-1").resource_id.as_str(),
                at("C-1").start_ms,
                at("C-1").end_ms
            ),
            ("FAST", 30_000, 60_000)
        );
    }

    #[test]
    fn test_a_duration_of_its_own_on_a_worker_outweighs_the_machine_speed() {
        let activity = Activity::new("A-1", "A", 0)
            .with_duration(ActivityDuration::new(1_000, 60_000, 0))
            .with_requirement(ResourceRequirement::new("Machine"))
            .with_requirement(ResourceRequirement::new("Worker"))
            .with_speed_on("M", 2.0)
            .with_speed_on("ALICE", 1.5)
            .with_duration_on("BOB", ActivityDuration::new(0, 50_000, 0));
        assert_eq!(activity.duration_on(["M", "ALICE"]).process_ms, 20_000); // 60 s ÷ 3
        assert_eq!(activity.duration_on(["M", "ALICE"]).setup_ms, 1_000); // setup unchanged
        assert_eq!(
            activity.duration_on(["M", "BOB"]),
            ActivityDuration::new(0, 50_000, 0)
        );
        assert_eq!(activity.duration_on(["X"]), activity.duration);

        // Scheduled: the machine's speed does not apply under BOB's own time.
        let mut activity = activity;
        activity.resource_timings.remove("ALICE");
        let tasks = vec![Task::new("A").with_activity(activity)];
        let resources = vec![
            Resource::new("M", "Machine"),
            Resource::new("BOB", "Worker"),
        ];
        let schedule = SimpleScheduler::new().schedule(&valid(&tasks, &resources), 0);
        assert!(schedule.violations.is_empty(), "{:?}", schedule.violations);
        for a in &schedule.assignments {
            assert_eq!((a.start_ms, a.end_ms), (0, 50_000), "{}", a.resource_id);
        }
    }

    #[test]
    fn test_feasibility_reads_the_time_on_the_resources_used() {
        let tasks = vec![sped_task("A", &[("FAST", 2.0)])];
        let resources = vec![Resource::new("FAST", "Machine")];
        let input = super::super::feasibility::FeasibilityInput {
            tasks: &tasks,
            resources: &resources,
            constraints: &[],
        };
        let mut schedule = Schedule::new();
        schedule.add_assignment(Assignment::new("A-1", "A", "FAST", 0, 30_000));
        assert!(super::super::feasibility::check_schedule(&schedule, &input).is_empty());
        let mut short = Schedule::new();
        short.add_assignment(Assignment::new("A-1", "A", "FAST", 0, 29_999));
        let found = super::super::feasibility::check_schedule(&short, &input);
        assert!(
            found
                .iter()
                .any(|v| v.violation_type == crate::models::ViolationType::DurationTooShort),
            "{found:?}"
        );
    }

    fn make_resource(id: &str) -> Resource {
        Resource::new(id, "Machine")
    }

    fn make_task_with_resource(
        id: &str,
        duration_ms: i64,
        resource_id: &str,
        priority: i32,
    ) -> Task {
        Task::new(id)
            .with_priority(priority)
            .with_category("default")
            .with_activity(
                Activity::new(format!("{id}_O1"), id, 0)
                    .with_duration(ActivityDuration::fixed(duration_ms))
                    .with_requirement(
                        ResourceRequirement::new("Machine")
                            .with_candidates(vec![resource_id.into()]),
                    ),
            )
    }

    #[test]
    fn test_multi_resource_simultaneous_hold() {
        // probe S1: 설비+금형 — 금형(TOOL1) 공유로 두 작업 직렬화
        let mk = |tid: &str, machine: &str| {
            Task::new(tid)
                .with_priority(1)
                .with_category("default")
                .with_activity(
                    Activity::new(format!("{tid}_O1"), tid, 0)
                        .with_duration(ActivityDuration::fixed(1000))
                        .with_requirement(
                            ResourceRequirement::new("Machine")
                                .with_candidates(vec![machine.into()]),
                        )
                        .with_requirement(
                            ResourceRequirement::new("Mold").with_candidates(vec!["TOOL1".into()]),
                        ),
                )
        };
        let tasks = vec![mk("J1", "M1"), mk("J2", "M2")];
        let resources = vec![
            Resource::new("M1", "Machine"),
            Resource::new("M2", "Machine"),
            Resource::new("TOOL1", "Mold"),
        ];
        let s = SimpleScheduler::new().schedule(&valid(&tasks, &resources), 0);

        // 각 activity가 설비+금형 2개 배정
        assert_eq!(s.assignments_for_task("J1").len(), 2);
        assert_eq!(s.assignments_for_task("J2").len(), 2);
        // 금형 위에서 직렬화 (겹침 없음)
        let tool = s.assignments_for_resource("TOOL1");
        assert_eq!(tool.len(), 2);
        let (a, b) = (tool[0], tool[1]);
        assert!(
            a.end_ms <= b.start_ms || b.end_ms <= a.start_ms,
            "TOOL1 double-booked: {a:?} vs {b:?}"
        );
        // 동시 점유: 같은 activity의 두 배정 구간 동일
        let j1 = s.assignments_for_task("J1");
        assert_eq!(j1[0].start_ms, j1[1].start_ms);
        assert_eq!(j1[0].end_ms, j1[1].end_ms);
    }

    #[test]
    fn test_calendar_enforced() {
        // probe S3: 가용창 [0,5000)∪[10000,20000), 3000ms 작업 2건 → 둘째는 10000 시작
        let cal = crate::models::Calendar::new("shift")
            .with_window(0, 5000)
            .with_window(10_000, 20_000);
        let tasks = vec![
            make_task_with_resource("J1", 3000, "M1", 10),
            make_task_with_resource("J2", 3000, "M1", 5),
        ];
        let resources = vec![Resource::new("M1", "Machine").with_calendar(cal)];
        let s = SimpleScheduler::new().schedule(&valid(&tasks, &resources), 0);
        let j2 = s.assignment_for_activity("J2_O1").unwrap();
        assert_eq!(j2.start_ms, 10_000);
        assert_eq!(j2.end_ms, 13_000);
    }

    /// Machine work, a cure that holds nothing, then machine work again.
    fn cured(cure: Activity) -> Vec<Task> {
        let on_m = |id: &str, seq: i32| {
            Activity::new(id, "J", seq)
                .with_process_time(HOUR)
                .with_requirement(ResourceRequirement::new("Machine"))
        };
        vec![Task::new("J")
            .with_activity(on_m("J-1", 0))
            .with_activity(cure)
            .with_activity(on_m("J-3", 2))]
    }

    #[test]
    fn an_activity_without_resources_takes_its_time_before_the_next() {
        let tasks = cured(Activity::new("J-2", "J", 1).with_process_time(3 * HOUR));
        let resources = vec![Resource::new("M", "Machine")];
        let s = SimpleScheduler::new().schedule(&valid(&tasks, &resources), 0);
        assert!(s.violations.is_empty(), "{:?}", s.violations);
        let cure = s
            .time_only_for_activity("J-2")
            .expect("the cure has a span");
        assert_eq!((cure.start_ms, cure.end_ms), (HOUR, 4 * HOUR));
        assert_eq!(cure.sequence, Some(2));
        assert_eq!(s.assignment_for_activity("J-3").unwrap().start_ms, 4 * HOUR);
        assert_eq!(s.makespan_ms(), 5 * HOUR);
        assert!(s.assignment_for_activity("J-2").is_none());
    }

    #[test]
    fn an_activity_without_resources_runs_in_its_own_calendar() {
        // 1 h of machine work from 0, then a 6 h cure in day shifts: it waits
        // for 08:00 and, resumable, pauses over lunch.
        let cure = Activity::new("J-2", "J", 1)
            .with_process_time(6 * HOUR)
            .with_calendar(day_shifts("plant", 2));
        let resources = vec![Resource::new("M", "Machine")];
        // Not resumable: it needs one 6 h stretch, and the shifts are 4 h —
        // never placed, and said so.
        let s = SimpleScheduler::new().schedule(&valid(&cured(cure.clone()), &resources), 0);
        assert!(s.time_only_for_activity("J-2").is_none());
        assert!(s.violations.iter().any(|v| v.entity_id == "J-2"
            && v.violation_type == crate::models::ViolationType::TimeWindowViolation));
        let s = SimpleScheduler::new().schedule(&valid(&cured(cure.resumable()), &resources), 0);
        assert!(s.violations.is_empty(), "{:?}", s.violations);
        let span = s.time_only_for_activity("J-2").unwrap();
        assert_eq!((span.start_ms, span.end_ms), (8 * HOUR, 15 * HOUR));
    }

    #[test]
    fn an_activity_calendar_holds_resourced_work_to_its_windows() {
        let tasks = vec![Task::new("J").with_activity(
            Activity::new("J-1", "J", 0)
                .with_process_time(HOUR)
                .with_requirement(ResourceRequirement::new("Machine"))
                .with_calendar(crate::models::Calendar::new("w").with_window(5 * HOUR, 9 * HOUR)),
        )];
        let resources = vec![Resource::new("M", "Machine")];
        let s = SimpleScheduler::new().schedule(&valid(&tasks, &resources), 0);
        assert!(s.violations.is_empty(), "{:?}", s.violations);
        assert_eq!(s.assignment_for_activity("J-1").unwrap().start_ms, 5 * HOUR);
    }

    #[test]
    fn test_capacity_two_parallel() {
        // probe S4: capacity=2 → 두 작업 병렬
        let tasks = vec![
            make_task_with_resource("J1", 1000, "M1", 10),
            make_task_with_resource("J2", 1000, "M1", 5),
        ];
        let resources = vec![Resource::new("M1", "Machine").with_capacity(2)];
        let s = SimpleScheduler::new().schedule(&valid(&tasks, &resources), 0);
        assert_eq!(s.assignment_for_activity("J1_O1").unwrap().start_ms, 0);
        assert_eq!(s.assignment_for_activity("J2_O1").unwrap().start_ms, 0);
    }

    #[test]
    fn test_duration_components_enforced() {
        // probe S5: (500,1000,300) → 점유 1800ms, setup 기록 500
        let task = Task::new("J1")
            .with_priority(1)
            .with_category("default")
            .with_activity(
                Activity::new("J1_O1", "J1", 0)
                    .with_duration(ActivityDuration::new(500, 1000, 300))
                    .with_requirement(
                        ResourceRequirement::new("Machine").with_candidates(vec!["M1".into()]),
                    ),
            );
        let s =
            SimpleScheduler::new().schedule(&valid(&[task], &[Resource::new("M1", "Machine")]), 0);
        let a = s.assignment_for_activity("J1_O1").unwrap();
        assert_eq!(a.end_ms - a.start_ms, 1800);
        assert_eq!(a.setup_ms, 500);
    }

    #[test]
    fn test_simple_single_task() {
        let tasks = vec![make_task_with_resource("J1", 1000, "M1", 0)];
        let resources = vec![make_resource("M1")];
        let scheduler = SimpleScheduler::new();

        let schedule = scheduler.schedule(&valid(&tasks, &resources), 0);
        assert_eq!(schedule.assignment_count(), 1);

        let a = schedule.assignment_for_activity("J1_O1").unwrap();
        assert_eq!(a.start_ms, 0);
        assert_eq!(a.end_ms, 1000);
        assert_eq!(a.resource_id, "M1");
    }

    #[test]
    fn test_priority_ordering() {
        let tasks = vec![
            make_task_with_resource("low", 1000, "M1", 1),
            make_task_with_resource("high", 1000, "M1", 10),
        ];
        let resources = vec![make_resource("M1")];
        let scheduler = SimpleScheduler::new();

        let schedule = scheduler.schedule(&valid(&tasks, &resources), 0);

        // High priority scheduled first
        let high_a = schedule.assignment_for_activity("high_O1").unwrap();
        let low_a = schedule.assignment_for_activity("low_O1").unwrap();
        assert!(high_a.start_ms < low_a.start_ms);
    }

    #[test]
    fn test_two_resources() {
        let tasks = vec![
            make_task_with_resource("J1", 2000, "M1", 10),
            make_task_with_resource("J2", 1000, "M1", 5),
        ];
        // Only M1 → J1 first (priority), then J2 at 2000
        let resources = vec![make_resource("M1")];
        let scheduler = SimpleScheduler::new();

        let schedule = scheduler.schedule(&valid(&tasks, &resources), 0);
        let j1 = schedule.assignment_for_activity("J1_O1").unwrap();
        let j2 = schedule.assignment_for_activity("J2_O1").unwrap();
        assert_eq!(j1.start_ms, 0);
        assert_eq!(j1.end_ms, 2000);
        assert_eq!(j2.start_ms, 2000);
        assert_eq!(j2.end_ms, 3000);
    }

    #[test]
    fn test_parallel_resources() {
        // J1→M1, J2→M2 can run in parallel
        let tasks = vec![
            make_task_with_resource("J1", 2000, "M1", 10),
            make_task_with_resource("J2", 1000, "M2", 5),
        ];
        let resources = vec![make_resource("M1"), make_resource("M2")];
        let scheduler = SimpleScheduler::new();

        let schedule = scheduler.schedule(&valid(&tasks, &resources), 0);
        let j1 = schedule.assignment_for_activity("J1_O1").unwrap();
        let j2 = schedule.assignment_for_activity("J2_O1").unwrap();
        // Both start at 0 since they use different resources
        assert_eq!(j1.start_ms, 0);
        assert_eq!(j2.start_ms, 0);
    }

    #[test]
    fn test_multi_activity_task() {
        let task = Task::new("J1")
            .with_priority(1)
            .with_category("TypeA")
            .with_activity(
                Activity::new("O1", "J1", 0)
                    .with_duration(ActivityDuration::fixed(1000))
                    .with_requirement(
                        ResourceRequirement::new("Machine").with_candidates(vec!["M1".into()]),
                    ),
            )
            .with_activity(
                Activity::new("O2", "J1", 1)
                    .with_duration(ActivityDuration::fixed(2000))
                    .with_requirement(
                        ResourceRequirement::new("Machine").with_candidates(vec!["M1".into()]),
                    ),
            );

        let resources = vec![make_resource("M1")];
        let scheduler = SimpleScheduler::new();
        let schedule = scheduler.schedule(&valid(&[task], &resources), 0);

        let o1 = schedule.assignment_for_activity("O1").unwrap();
        let o2 = schedule.assignment_for_activity("O2").unwrap();
        // O2 must start after O1 ends (intra-task precedence)
        assert_eq!(o1.end_ms, 1000);
        assert!(o2.start_ms >= o1.end_ms);
        assert_eq!(o2.end_ms, 3000);
    }

    #[test]
    fn test_transition_matrix_setup() {
        let mut tm = TransitionMatrix::new("changeover", "M1").with_default(500);
        tm.set_transition("TypeA", "TypeB", 1000);

        let matrices = TransitionMatrixCollection::new().with_matrix(tm);

        let tasks = vec![
            Task::new("J1")
                .with_priority(10)
                .with_category("TypeA")
                .with_activity(
                    Activity::new("O1", "J1", 0)
                        .with_duration(ActivityDuration::fixed(1000))
                        .with_requirement(
                            ResourceRequirement::new("Machine").with_candidates(vec!["M1".into()]),
                        ),
                ),
            Task::new("J2")
                .with_priority(5)
                .with_category("TypeB")
                .with_activity(
                    Activity::new("O2", "J2", 0)
                        .with_duration(ActivityDuration::fixed(1000))
                        .with_requirement(
                            ResourceRequirement::new("Machine").with_candidates(vec!["M1".into()]),
                        ),
                ),
        ];

        let resources = vec![make_resource("M1")];
        let scheduler = SimpleScheduler::new().with_transition_matrices(matrices);

        let schedule = scheduler.schedule(&valid(&tasks, &resources), 0);
        let o2 = schedule.assignment_for_activity("O2").unwrap();
        // J1 ends at 1000, setup A→B = 1000, J2 starts at 1000, ends at 1000+1000+1000 = 3000
        assert_eq!(o2.start_ms, 1000);
        assert_eq!(o2.setup_ms, 1000);
        assert_eq!(o2.end_ms, 3000);
    }

    #[test]
    fn test_with_rule_engine() {
        // Use SPT rule → shorter task first regardless of priority
        let tasks = vec![
            make_task_with_resource("long", 5000, "M1", 100), // High priority but long
            make_task_with_resource("short", 1000, "M1", 1),  // Low priority but short
        ];
        let resources = vec![make_resource("M1")];
        let engine = RuleEngine::new().with_rule(rules::Spt);
        let scheduler = SimpleScheduler::new().with_rule_engine(engine);

        let schedule = scheduler.schedule(&valid(&tasks, &resources), 0);
        let short_a = schedule.assignment_for_activity("short_O1").unwrap();
        let long_a = schedule.assignment_for_activity("long_O1").unwrap();
        // SPT orders short first despite lower priority
        assert_eq!(short_a.start_ms, 0);
        assert!(long_a.start_ms >= short_a.end_ms);
    }

    #[test]
    fn test_schedule_request() {
        let tasks = vec![make_task_with_resource("J1", 1000, "M1", 0)];
        let resources = vec![make_resource("M1")];
        let request = ScheduleRequest::new(valid(&tasks, &resources)).with_start_time(5000);

        let scheduler = SimpleScheduler::new();
        let schedule = scheduler.schedule_request(&request);

        let a = schedule.assignment_for_activity("J1_O1").unwrap();
        assert_eq!(a.start_ms, 5000);
        assert_eq!(a.end_ms, 6000);
    }

    #[test]
    fn test_release_time_respected() {
        let mut task = make_task_with_resource("J1", 1000, "M1", 0);
        task.release_time = Some(5000);
        let resources = vec![make_resource("M1")];
        let scheduler = SimpleScheduler::new();

        let schedule = scheduler.schedule(&valid(&[task], &resources), 0);
        let a = schedule.assignment_for_activity("J1_O1").unwrap();
        // Must not start before release_time
        assert_eq!(a.start_ms, 5000);
    }

    #[test]
    fn an_activity_waits_for_its_predecessors_in_other_tasks() {
        // B waits for A, which runs on another machine; C, free, starts at 0.
        let a = on("A", "M1", 5_000);
        let mut b = on("B", "M2", 1_000);
        b.activities[0].predecessors.push("A-1".into());
        let c = on("C", "M2", 1_000);
        let resources = machines(&["M1", "M2"]);
        let schedule = SimpleScheduler::new().schedule(&valid(&[b, a, c], &resources), 0);
        let at = |id: &str| schedule.assignment_for_activity(id).expect(id).start_ms;
        assert_eq!(at("A-1"), 0);
        assert_eq!(at("B-1"), 5_000, "B starts when A ends");
        assert_eq!(at("C-1"), 0, "M2 is not held back for B");
        assert!(schedule.violations.is_empty(), "{:?}", schedule.violations);

        // A predecessor nothing can run goes unplaced; its successor goes on
        // without it, as the next step of its own task would.
        let stuck = Task::new("X").with_activity(
            Activity::new("X-1", "X", 0)
                .with_process_time(1_000)
                .with_requirement(ResourceRequirement::new("Oven")),
        );
        let mut after = on("Y", "M1", 1_000);
        after.activities[0].predecessors.push("X-1".into());
        let schedule = SimpleScheduler::new().schedule(&valid(&[stuck, after], &resources), 0);
        assert!(schedule.assignment_for_activity("X-1").is_none());
        assert_eq!(
            schedule.assignment_for_activity("Y-1").expect("Y").start_ms,
            0
        );
    }

    #[test]
    fn test_empty_input() {
        let scheduler = SimpleScheduler::new();
        let schedule = scheduler.schedule(&valid(&[], &[]), 0);
        assert_eq!(schedule.assignment_count(), 0);
        assert_eq!(schedule.makespan_ms(), 0);
    }

    #[test]
    fn without_candidates_only_a_resource_of_the_requirement_type_is_picked() {
        // The operator is free at 0 and has the skill, but is not a machine;
        // the machine is busy until 1000 with a pinned job.
        let task = Task::new("J1").with_priority(1).with_activity(
            Activity::new("O1", "J1", 0)
                .with_duration(ActivityDuration::fixed(500))
                .with_requirement(ResourceRequirement::new("Machine").with_skill("milling")),
        );
        let resources = vec![
            Resource::new("W1", "Operator").with_skill("milling"),
            Resource::new("M1", "Machine").with_skill("milling"),
            Resource::new("M2", "Machine"), // right type, no skill
        ];
        let scheduler = SimpleScheduler::new()
            .with_fixed_assignments(vec![Assignment::new("PIN", "PIN", "M1", 0, 1000)]);
        let problem = valid(&[task], &resources);
        let s = scheduler.schedule(&problem, 0);
        let a = s.assignment_for_activity("O1").expect("placed");
        assert_eq!(a.resource_id, "M1");
        assert_eq!(a.start_ms, 1000);

        let input = crate::scheduler::FeasibilityInput {
            tasks: problem.tasks(),
            resources: problem.resources(),
            constraints: &[],
        };
        assert!(crate::scheduler::check_schedule(&s, &input).is_empty());
    }

    #[test]
    fn without_candidates_and_no_resource_of_the_type_the_activity_is_unfilled() {
        let task = Task::new("J1").with_priority(1).with_activity(
            Activity::new("O1", "J1", 0)
                .with_duration(ActivityDuration::fixed(500))
                .with_requirement(ResourceRequirement::new("Machine")),
        );
        let resources = vec![Resource::new("W1", "Operator")];
        let request = ScheduleRequest::new(valid(&[task], &resources));
        let s = SimpleScheduler::new().schedule_request(&request);
        assert_eq!(s.assignment_count(), 0);
        assert!(s
            .violations
            .iter()
            .any(|v| v.violation_type == crate::models::ViolationType::RequirementUnfilled));
    }

    #[test]
    fn test_no_candidate_resources() {
        // Activity with no resource requirement → skipped
        let task = Task::new("J1").with_priority(1).with_activity(
            Activity::new("O1", "J1", 0).with_duration(ActivityDuration::fixed(1000)),
            // No resource requirement
        );
        let resources = vec![make_resource("M1")];
        let scheduler = SimpleScheduler::new();
        let schedule = scheduler.schedule(&valid(&[task], &resources), 0);
        assert_eq!(schedule.assignment_count(), 0);
    }

    // ── decision-time context: each rule reads the state it is about ──

    /// A task of operations `(resource, ms)` run in order.
    fn routed(id: &str, ops: &[(&str, i64)]) -> Task {
        let mut task = Task::new(id).with_category("default");
        for (k, &(resource, ms)) in ops.iter().enumerate() {
            task = task.with_activity(
                Activity::new(format!("{id}_O{}", k + 1), id, k as i32)
                    .with_duration(ActivityDuration::fixed(ms))
                    .with_requirement(
                        ResourceRequirement::new("Machine").with_candidates(vec![resource.into()]),
                    ),
            );
        }
        task
    }

    fn machines(ids: &[&str]) -> Vec<Resource> {
        ids.iter().map(|id| make_resource(id)).collect()
    }

    fn by_rule<R: crate::dispatching::DispatchingRule + 'static>(
        rule: R,
        tasks: &[Task],
        resources: &[Resource],
    ) -> Schedule {
        SimpleScheduler::new()
            .with_rule_engine(RuleEngine::new().with_rule(rule))
            .schedule(&valid(tasks, resources), 0)
    }

    fn start_of(s: &Schedule, activity: &str) -> i64 {
        s.assignment_for_activity(activity)
            .expect(activity)
            .start_ms
    }

    #[test]
    fn critical_ratio_is_judged_at_each_decision_not_once_at_the_start() {
        // t=0: CR J2 = 60/50 = 1.2 < J1 = 10 < J3 = 14 → J2 runs 0..50.
        // t=50: J1 = 50/10 = 5, J3 = 20/5 = 4 → J3 before J1 (a sort at
        // t=0 would have kept J1 ahead of J3).
        let tasks = vec![
            routed("J1", &[("M1", 10)]).with_deadline(100),
            routed("J2", &[("M1", 50)]).with_deadline(60),
            routed("J3", &[("M1", 5)]).with_deadline(70),
        ];
        let s = by_rule(rules::Cr, &tasks, &machines(&["M1"]));
        assert_eq!(start_of(&s, "J2_O1"), 0);
        assert_eq!(start_of(&s, "J3_O1"), 50);
        assert_eq!(start_of(&s, "J1_O1"), 55);
    }

    #[test]
    fn spt_reads_the_imminent_operation_and_lwkr_the_work_left() {
        // Both start on M1. J1's first operation is short but its job is
        // long; J2 is one medium operation.
        let tasks = vec![
            routed("J1", &[("M1", 5), ("M2", 100)]),
            routed("J2", &[("M1", 30)]),
        ];
        let resources = machines(&["M1", "M2"]);
        let spt = by_rule(rules::Spt, &tasks, &resources);
        assert_eq!(start_of(&spt, "J1_O1"), 0, "SPT: 5 < 30");
        let lwkr = by_rule(rules::Lwkr, &tasks, &resources);
        assert_eq!(start_of(&lwkr, "J2_O1"), 0, "LWKR: 30 < 105");
        let mwkr = by_rule(rules::Mwkr, &tasks, &resources);
        assert_eq!(start_of(&mwkr, "J1_O1"), 0, "MWKR: 105 > 30");
    }

    /// The queue ahead of a task is the number of the other offers whose activity may use a
    /// resource the task's next activity may. The count is made over sets of resources, not
    /// offer by offer, and must be what the definition gives.
    #[test]
    fn the_queue_at_the_next_step_counts_what_the_definition_counts() {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut below = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let kinds = ["A", "B", "C"];
        let (mut asked, mut waiting) = (0, 0);
        for _ in 0..600 {
            let resources: Vec<Resource> = (0..2 + below(7))
                .map(|k| Resource::new(format!("R{k}"), kinds[below(3) as usize]))
                .collect();
            let tasks: Vec<Task> = (0..2 + below(30))
                .map(|t| {
                    let mut task = Task::new(format!("T{t}"));
                    for s in 0..1 + below(3) {
                        let mut a = Activity::new(format!("T{t}-{s}"), format!("T{t}"), s as i32)
                            .with_process_time(100);
                        for _ in 0..below(3) {
                            let mut req = ResourceRequirement::new(kinds[below(3) as usize]);
                            if below(4) == 0 {
                                let pick = format!("R{}", below(resources.len() as u64));
                                req = req.with_candidates(vec![pick]);
                            }
                            a = a.with_requirement(req);
                        }
                        task = task.with_activity(a);
                    }
                    task
                })
                .collect();
            let position: HashMap<&str, usize> = resources
                .iter()
                .enumerate()
                .map(|(k, r)| (r.id.as_str(), k))
                .collect();
            let eligible: Vec<Vec<ResourceSet>> = tasks
                .iter()
                .map(|t| {
                    t.activities
                        .iter()
                        .map(|a| {
                            ResourceSet::of(
                                resources.len(),
                                a.eligible_resources(&resources)
                                    .iter()
                                    .map(|id| position[id]),
                            )
                        })
                        .collect()
                })
                .collect();
            let cursor: Vec<usize> = tasks
                .iter()
                .map(|t| below(t.activities.len() as u64) as usize)
                .collect();
            let offers: Vec<(usize, i64)> = (0..tasks.len())
                .filter(|_| below(3) != 0)
                .map(|i| (i, 0))
                .collect();
            if offers.is_empty() {
                continue;
            }
            let conflict: Vec<usize> = (0..offers.len()).filter(|_| below(2) == 0).collect();
            if conflict.is_empty() {
                continue;
            }
            let context = decision_context(
                ContextFields::NEXT_QUEUE,
                &tasks,
                &eligible,
                &Timelines::default(),
                &HashMap::new(),
                &cursor,
                &vec![0; tasks.len()],
                &offers,
                &conflict,
                0,
            );
            for &k in &conflict {
                let i = offers[k].0;
                let c = cursor[i];
                let want = tasks[i].activities[c + 1..]
                    .iter()
                    .position(|a| !a.resource_requirements.is_empty())
                    .map_or(0, |n| {
                        let usable = &eligible[i][c + 1 + n];
                        offers
                            .iter()
                            .filter(|&&(j, _)| j != i && eligible[j][cursor[j]].meets(usable))
                            .count()
                    });
                assert_eq!(context.next_queue_length[&tasks[i].id], want, "task {i}");
                asked += 1;
                waiting += usize::from(want > 0);
            }
        }
        // The comparison must have met both an empty queue and a waiting one.
        assert!(
            asked > 1_000 && waiting > 200,
            "{asked} asked, {waiting} waiting"
        );
    }

    #[test]
    fn winq_counts_who_waits_at_the_next_machine() {
        // J1 goes on to M2, where J3 already waits; J2 goes on to the idle M3.
        let tasks = vec![
            routed("J1", &[("M1", 10), ("M2", 10)]),
            routed("J2", &[("M1", 10), ("M3", 10)]),
            routed("J3", &[("M2", 10)]),
        ];
        let s = by_rule(rules::Winq, &tasks, &machines(&["M1", "M2", "M3"]));
        assert_eq!(start_of(&s, "J2_O1"), 0);
        assert_eq!(start_of(&s, "J1_O1"), 10);
    }

    #[test]
    fn lpul_prefers_the_less_loaded_machine() {
        // M1 (capacity 2) is half booked by a pin; M2 is idle. Both jobs can
        // start at 0, so the decision order is the rule's.
        let pin_task = routed("P", &[("M1", 100)]);
        let tasks = vec![
            pin_task,
            routed("J1", &[("M1", 10)]),
            routed("J2", &[("M2", 10)]),
        ];
        let resources = vec![make_resource("M1").with_capacity(2), make_resource("M2")];
        let s = SimpleScheduler::new()
            .with_rule_engine(RuleEngine::new().with_rule(rules::Lpul))
            .with_fixed_assignments(vec![Assignment::new("P_O1", "P", "M1", 0, 100)])
            .schedule(&valid(&tasks, &resources), 0);
        let order: Vec<&str> = s.assignments.iter().map(|a| a.task_id.as_str()).collect();
        assert_eq!(order, ["P", "J2", "J1"]);
    }

    /// The work after a pin changes over from the pin's category, and the work
    /// that fits before a later pin from what ran there until then.
    #[test]
    fn a_pin_leaves_its_resource_set_up_for_its_work() {
        let on_m1 = |id: &str, category: &str| {
            Task::new(id)
                .with_category(category)
                .with_activity(routed(id, &[("M1", 100)]).activities.remove(0))
        };
        let tasks = vec![on_m1("P", "A"), on_m1("B1", "B"), on_m1("A1", "A")];
        let mut matrix = TransitionMatrix::new("SETUP", "M1");
        matrix.set_transition("A", "B", 30);
        matrix.set_transition("B", "A", 50);
        let run = |pins: Vec<Assignment>, resumable: bool| {
            let mut tasks = tasks.clone();
            for task in &mut tasks {
                task.activities[0].resumable = resumable;
            }
            let s = SimpleScheduler::new()
                .with_transition_matrices(
                    TransitionMatrixCollection::new().with_matrix(matrix.clone()),
                )
                .with_fixed_assignments(pins)
                .with_decision_order(["P_O1", "B1_O1", "A1_O1"].map(String::from))
                .schedule(&valid(&tasks, &machines(&["M1"])), 0);
            assert!(s.violations.is_empty(), "{:?}", s.violations);
            ["B1_O1", "A1_O1"].map(|id| {
                let a = s.assignment_for_activity(id).expect("placed");
                (a.start_ms, a.end_ms, a.setup_ms)
            })
        };
        for resumable in [false, true] {
            let pin = |start| vec![Assignment::new("P_O1", "P", "M1", start, start + 100)];
            assert_eq!(run(pin(0), resumable), [(100, 230, 30), (230, 380, 50)]);
            // B1 fits before the pin with no changeover; A1 follows the pin's A.
            assert_eq!(run(pin(120), resumable), [(0, 100, 0), (220, 320, 0)]);
            // A pin of nothing the problem has leaves no category behind.
            let other = vec![Assignment::new("X", "X", "M1", 0, 100)];
            assert_eq!(run(other, resumable)[0], (200, 330, 30));
        }
    }

    #[test]
    fn atc_normalizes_slack_by_the_queue_average() {
        // k = 2. Own-p normalization: J1 0.1·e^(−20/20) = 0.037 < J2 0.05.
        // Queue average p̄ = 15: J1 0.1·e^(−20/30) = 0.051 > J2 0.05.
        let tasks = vec![
            routed("J1", &[("M1", 10)]).with_deadline(30),
            routed("J2", &[("M1", 20)]).with_deadline(20),
        ];
        let s = by_rule(rules::Atc::default(), &tasks, &machines(&["M1"]));
        assert_eq!(start_of(&s, "J1_O1"), 0);
        assert_eq!(start_of(&s, "J2_O1"), 10);
    }

    #[test]
    fn a_waiting_task_is_not_held_back_for_a_later_release() {
        // SPT prefers the short J1, but it is not released until after J2
        // would finish: the machine runs J2 instead of idling.
        let tasks = vec![
            routed("J1", &[("M1", 2)]).with_release_time(5),
            routed("J2", &[("M1", 3)]),
        ];
        let s = by_rule(rules::Spt, &tasks, &machines(&["M1"]));
        assert_eq!(start_of(&s, "J2_O1"), 0);
        assert_eq!(start_of(&s, "J1_O1"), 5);
    }

    #[test]
    fn no_slot_is_held_for_a_later_higher_priority_task() {
        // J1 (priority 10) arrives at 100; J2 (priority 1) waits from 0. The
        // machine starts J2 rather than idling for J1.
        let tasks = vec![
            make_task_with_resource("J1", 500, "M1", 10).with_release_time(100),
            make_task_with_resource("J2", 1000, "M1", 1),
            make_task_with_resource("J3", 300, "M1", 5),
        ];
        let s = SimpleScheduler::new().schedule(&valid(&tasks, &machines(&["M1"])), 0);
        assert_eq!(start_of(&s, "J3_O1"), 0, "J3 outranks J2 at 0");
        // At 300 both J1 (arrived) and J2 wait: priority decides.
        assert_eq!(start_of(&s, "J1_O1"), 300);
        assert_eq!(start_of(&s, "J2_O1"), 800);
    }

    #[test]
    fn ties_between_machines_go_to_declaration_order() {
        let tasks = vec![Task::new("J1").with_category("default").with_activity(
            Activity::new("J1_O1", "J1", 0)
                .with_duration(ActivityDuration::fixed(10))
                .with_requirement(ResourceRequirement::new("Machine")),
        )];
        // "M10" sorts before "M2" as a string; declaration order puts M2 first.
        let s = SimpleScheduler::new().schedule(&valid(&tasks, &machines(&["M2", "M10"])), 0);
        assert_eq!(
            s.assignment_for_activity("J1_O1")
                .expect("placed")
                .resource_id,
            "M2"
        );
    }

    /// A task of two 1 s activities: on `first`, then on any of `next`.
    fn moved(first: &str, next: &[&str]) -> Task {
        let on = |id: &str, seq: i32, machines: Vec<String>| {
            Activity::new(id, "J", seq)
                .with_process_time(1_000)
                .with_requirement(ResourceRequirement::new("Machine").with_candidates(machines))
        };
        Task::new("J")
            .with_activity(on("J-1", 0, vec![first.to_string()]))
            .with_activity(on("J-2", 1, next.iter().map(|m| m.to_string()).collect()))
    }

    #[test]
    fn the_next_activity_waits_for_the_work_to_arrive() {
        let resources = vec![
            Resource::new("A", "Machine").with_transport_to("B", 5_000),
            Resource::new("B", "Machine"),
        ];
        let s = SimpleScheduler::new().schedule(&valid(&[moved("A", &["B"])], &resources), 0);
        assert_eq!(start_of(&s, "J-2"), 6_000);
        assert!(s.violations.is_empty(), "{:?}", s.violations);
    }

    #[test]
    fn the_resource_the_work_reaches_first_is_taken() {
        let resources = vec![
            Resource::new("A", "Machine")
                .with_transport_to("B1", 5_000)
                .with_transport_to("B2", 1_000),
            Resource::new("B1", "Machine"),
            Resource::new("B2", "Machine"),
        ];
        let s =
            SimpleScheduler::new().schedule(&valid(&[moved("A", &["B1", "B2"])], &resources), 0);
        let next = s.assignment_for_activity("J-2").expect("placed");
        assert_eq!((next.resource_id.as_str(), next.start_ms), ("B2", 2_000));
    }

    /// A one-activity task on its own machine `M{id}` with operator `W1`,
    /// taking `usage` of the operator.
    fn shared(id: &str, usage: i32) -> Task {
        Task::new(id).with_activity(
            Activity::new(format!("{id}-1"), id, 0)
                .with_process_time(1_000)
                .with_requirement(
                    ResourceRequirement::new("Machine").with_candidates(vec![format!("M{id}")]),
                )
                .with_requirement(
                    ResourceRequirement::new("Operator")
                        .with_candidates(vec!["W1".into()])
                        .with_usage(usage),
                ),
        )
    }

    fn operator_and_machines(ids: &[&str]) -> Vec<Resource> {
        let mut resources: Vec<Resource> = ids
            .iter()
            .map(|id| Resource::new(format!("M{id}"), "Machine"))
            .collect();
        resources.push(Resource::new("W1", "Operator").with_capacity(10));
        resources
    }

    #[test]
    fn usages_within_the_capacity_run_side_by_side() {
        let s = SimpleScheduler::new().schedule(
            &valid(
                &[shared("A", 5), shared("B", 5), shared("C", 5)],
                &operator_and_machines(&["A", "B", "C"]),
            ),
            0,
        );
        assert_eq!(
            [
                start_of(&s, "A-1"),
                start_of(&s, "B-1"),
                start_of(&s, "C-1")
            ],
            [0, 0, 1_000]
        );
        assert!(s.violations.is_empty(), "{:?}", s.violations);
    }

    #[test]
    fn a_resource_that_runs_loads_takes_what_fits_together() {
        let mut resources = operator_and_machines(&["A", "B"]);
        resources[2] = resources[2]
            .clone()
            .with_loads(crate::models::Loads::default());
        let s = SimpleScheduler::new()
            .schedule(&valid(&[shared("A", 5), shared("B", 5)], &resources), 0);
        assert_eq!([start_of(&s, "A-1"), start_of(&s, "B-1")], [0, 0]);
        assert!(s.violations.is_empty(), "{:?}", s.violations);
        // Eleven of ten places: the second is a load of its own.
        let s = SimpleScheduler::new()
            .schedule(&valid(&[shared("A", 5), shared("B", 6)], &resources), 0);
        assert_eq!([start_of(&s, "A-1"), start_of(&s, "B-1")], [0, 1_000]);
        assert!(s.violations.is_empty(), "{:?}", s.violations);
    }

    #[test]
    fn a_usage_above_every_capacity_is_left_unfilled() {
        let s = SimpleScheduler::new().schedule(
            &valid(&[shared("A", 11)], &operator_and_machines(&["A"])),
            0,
        );
        assert!(s.assignment_for_activity("A-1").is_none());
        assert!(!s.violations.is_empty());
    }

    #[test]
    fn a_rule_policy_chooses_the_rules_at_each_decision() {
        // On one machine: the longest first at the start, the shortest after.
        let tasks = [
            on("A", "M1", 1_000),
            on("B", "M1", 3_000),
            on("C", "M1", 2_000),
        ];
        let problem = valid(&tasks, &machines(&["M1"]));
        let s = SimpleScheduler::new()
            .with_rule_policy(|d: &Decision<'_>| {
                let engine = RuleEngine::new();
                if d.context.current_time_ms == 0 {
                    engine.with_rule(rules::Lpt)
                } else {
                    engine.with_rule(rules::Spt)
                }
            })
            .schedule(&problem, 0);
        assert_eq!(
            [
                start_of(&s, "B-1"),
                start_of(&s, "A-1"),
                start_of(&s, "C-1")
            ],
            [0, 3_000, 4_000]
        );

        // The decision names who waits and who competes.
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&seen);
        SimpleScheduler::new()
            .with_rule_policy(move |d: &Decision<'_>| {
                log.lock()
                    .expect("not poisoned")
                    .push((d.waiting.len(), d.competing.len()));
                RuleEngine::new().with_rule(rules::Spt)
            })
            .schedule(&problem, 0);
        assert_eq!(
            *seen.lock().expect("not poisoned"),
            [(3, 3), (2, 2), (1, 1)]
        );
    }

    /// J1: 1 s on A, then 1 s on B released at 5 s.
    fn released_second() -> Task {
        let on = |id: &str, seq: i32, machine: &str| {
            Activity::new(id, "J1", seq)
                .with_process_time(1_000)
                .with_requirement(
                    ResourceRequirement::new("Machine").with_candidates(vec![machine.into()]),
                )
        };
        Task::new("J1")
            .with_activity(on("J1-1", 0, "A"))
            .with_activity(on("J1-2", 1, "B").with_release_time(5_000))
    }

    #[test]
    fn an_activity_starts_no_earlier_than_its_own_release() {
        let resources = machines(&["A", "B"]);
        let s = SimpleScheduler::new().schedule(&valid(&[released_second()], &resources), 0);
        assert_eq!((start_of(&s, "J1-1"), start_of(&s, "J1-2")), (0, 5_000));
        assert!(s.violations.is_empty(), "{:?}", s.violations);
    }

    /// Cut on M1 (`cut_ms`), then bend on M2 (`bend_ms`) overlapping it.
    fn cut_then_bend(cut_ms: i64, bend_ms: i64, overlap: crate::models::Overlap) -> Task {
        let step = |id: &str, seq: i32, ms: i64, machine: &str| {
            Activity::new(id, "J", seq)
                .with_process_time(ms)
                .with_requirement(
                    ResourceRequirement::new("Machine").with_candidates(vec![machine.into()]),
                )
        };
        Task::new("J")
            .with_activity(step("cut", 1, cut_ms, "M1"))
            .with_activity(step("bend", 2, bend_ms, "M2").with_overlap(overlap))
    }

    fn span_of(s: &Schedule, activity: &str) -> (i64, i64) {
        let a = s.assignment_for_activity(activity).expect(activity);
        (a.start_ms, a.end_ms)
    }

    #[test]
    fn an_overlapping_step_starts_once_its_share_of_the_previous_step_is_done() {
        use crate::models::Overlap;
        let machines = vec![make_resource("M1"), make_resource("M2")];
        let s = SimpleScheduler::new().schedule(
            &valid(&[cut_then_bend(1_000, 1_000, Overlap::new(0.3))], &machines),
            0,
        );
        assert_eq!(span_of(&s, "cut"), (0, 1_000));
        assert_eq!(span_of(&s, "bend"), (300, 1_300));
        assert!(s.violations.is_empty(), "{:?}", s.violations);
    }

    #[test]
    fn a_shorter_overlapping_step_is_held_back_so_it_ends_after_the_previous_one() {
        use crate::models::Overlap;
        let machines = vec![make_resource("M1"), make_resource("M2")];
        // Free to start at once, but 200 ms of bending cannot finish before
        // the last of 1 000 ms of cutting: it starts at 800.
        let s = SimpleScheduler::new().schedule(
            &valid(&[cut_then_bend(1_000, 200, Overlap::new(0.0))], &machines),
            0,
        );
        assert_eq!(span_of(&s, "bend"), (800, 1_000));
        // With a lag, the last batch is still worked after the cut ends.
        let s = SimpleScheduler::new().schedule(
            &valid(
                &[cut_then_bend(
                    1_000,
                    200,
                    Overlap::new(0.0).with_finish_after(50),
                )],
                &machines,
            ),
            0,
        );
        assert_eq!(span_of(&s, "bend"), (850, 1_050));
        assert!(s.violations.is_empty(), "{:?}", s.violations);
    }

    #[test]
    fn the_transport_between_overlapping_steps_adds_to_both_bounds() {
        use crate::models::Overlap;
        let machines = vec![
            make_resource("M1").with_transport_to("M2", 100),
            make_resource("M2"),
        ];
        let long = SimpleScheduler::new().schedule(
            &valid(&[cut_then_bend(1_000, 1_000, Overlap::new(0.3))], &machines),
            0,
        );
        assert_eq!(span_of(&long, "bend"), (400, 1_400));
        let short = SimpleScheduler::new().schedule(
            &valid(&[cut_then_bend(1_000, 200, Overlap::new(0.3))], &machines),
            0,
        );
        assert_eq!(span_of(&short, "bend"), (900, 1_100));
        assert!(long.violations.is_empty() && short.violations.is_empty());
    }

    #[test]
    fn an_overlapping_step_waits_for_its_machine_like_any_other() {
        use crate::models::Overlap;
        let machines = vec![make_resource("M1"), make_resource("M2")];
        // M2 is busy until 600: bend starts there, not at 300.
        let busy = on("other", "M2", 600).with_priority(10);
        let s = SimpleScheduler::new().schedule(
            &valid(
                &[busy, cut_then_bend(1_000, 1_000, Overlap::new(0.3))],
                &machines,
            ),
            0,
        );
        assert_eq!(span_of(&s, "bend"), (600, 1_600));
        assert!(s.violations.is_empty(), "{:?}", s.violations);
    }

    #[test]
    fn resumable_overlapping_work_starts_as_early_as_still_ends_after_the_previous_step() {
        use crate::models::{Calendar, Overlap};
        let machines = vec![
            make_resource("M1"),
            make_resource("M2")
                .with_calendar(Calendar::always_available("M2").with_blocked(900, 1_000)),
        ];
        let mut task = cut_then_bend(1_000, 200, Overlap::new(0.0));
        task.activities[1] = task.activities[1].clone().resumable();
        let s = SimpleScheduler::new().schedule(&valid(&[task], &machines), 0);
        // 199 ms before the break, 1 ms after: ends at 1 001, just past the cut.
        let bend = s.assignment_for_activity("bend").expect("bend");
        assert_eq!((bend.start_ms, bend.end_ms), (701, 1_001));
        assert!(s.violations.is_empty(), "{:?}", s.violations);
    }

    /// A 1 000 ms cut on any machine, split by `split`.
    fn split_cut(split: crate::models::Split) -> Task {
        Task::new("J").with_activity(
            Activity::new("cut", "J", 1)
                .with_process_time(1_000)
                .with_requirement(ResourceRequirement::new("Machine"))
                .with_split(split),
        )
    }

    /// Each part of `activity` as (index, work, resource, start, end), by index.
    fn parts_of(s: &Schedule, activity: &str) -> Vec<(i32, i64, String, i64, i64)> {
        let mut parts: Vec<_> = s
            .assignments_for_activity_all(activity)
            .iter()
            .map(|a| {
                let p = a.part.expect("a part");
                (
                    p.index,
                    p.work_ms,
                    a.resource_id.clone(),
                    a.start_ms,
                    a.end_ms,
                )
            })
            .collect();
        parts.sort();
        parts
    }

    #[test]
    fn a_split_activity_runs_its_parts_side_by_side_on_idle_machines() {
        use crate::models::Split;
        let machines = vec![
            make_resource("M1"),
            make_resource("M2"),
            make_resource("M3"),
        ];
        let s = SimpleScheduler::new().schedule(&valid(&[split_cut(Split::new(2))], &machines), 0);
        assert_eq!(
            parts_of(&s, "cut"),
            [(0, 500, "M1".into(), 0, 500), (1, 500, "M2".into(), 0, 500)]
        );
        assert!(s.violations.is_empty(), "{:?}", s.violations);
        // Three parts when allowed.
        let s = SimpleScheduler::new().schedule(&valid(&[split_cut(Split::new(5))], &machines), 0);
        assert_eq!(s.makespan_ms(), 334);
        assert!(s.violations.is_empty(), "{:?}", s.violations);
    }

    /// Idle time ahead of a part is not filled on a resource that changes over: the part was
    /// set up for what ran before it, and what came in between would change that.
    #[test]
    fn nothing_slips_in_ahead_of_a_part_that_is_set_up() {
        use crate::models::{Calendar, Split, TransitionMatrix, TransitionMatrixCollection};
        let red = Task::new("S").with_category("red").with_activity(
            Activity::new("cut", "S", 0)
                .with_process_time(20)
                .with_split(Split::new(2))
                .with_requirement(
                    ResourceRequirement::new("M").with_candidates(vec!["M0".into(), "M1".into()]),
                ),
        );
        let blue = Task::new("B").with_category("blue").with_activity(
            Activity::new("trim", "B", 0)
                .with_process_time(4)
                .with_requirement(ResourceRequirement::new("M").with_candidates(vec!["M0".into()])),
        );
        let hours = Calendar::new("hours")
            .with_window(0, 5)
            .with_window(8, 1_000);
        let resources = vec![
            Resource::new("M0", "M").with_calendar(hours),
            Resource::new("M1", "M"),
        ];
        let matrix = TransitionMatrix::new("changeover", "M0").with_default(3);
        let problem = Problem::new(vec![red, blue], resources).expect("a valid problem");
        let s = SimpleScheduler::new()
            .with_transition_matrices(TransitionMatrixCollection::new().with_matrix(matrix))
            .schedule(&problem, 0);
        let on_m0: Vec<_> = s
            .assignments
            .iter()
            .filter(|a| a.resource_id == "M0")
            .map(|a| (a.activity_id.as_str(), a.start_ms, a.setup_ms, a.end_ms))
            .collect();
        assert_eq!(on_m0, [("cut", 8, 0, 14), ("trim", 14, 3, 21)]);
    }

    #[test]
    fn the_parts_end_together_when_a_part_takes_longer() {
        use crate::models::Split;
        let machines = vec![make_resource("M1"), make_resource("M2")];
        // The second part's overhead: 550 + 450 + 100 end together at 550.
        let s = SimpleScheduler::new().schedule(
            &valid(
                &[split_cut(Split::new(2).with_part_overhead(100))],
                &machines,
            ),
            0,
        );
        assert_eq!(
            parts_of(&s, "cut"),
            [(0, 550, "M1".into(), 0, 550), (1, 450, "M2".into(), 0, 550)]
        );
        assert!(s.violations.is_empty(), "{:?}", s.violations);
    }

    #[test]
    fn a_machine_free_later_gets_less_of_the_work() {
        use crate::models::Split;
        let machines = vec![make_resource("M1"), make_resource("M2")];
        // M2 is busy until 400: it takes 300, M1 700, both ending at 700.
        let busy = on("other", "M2", 400).with_priority(10);
        let s = SimpleScheduler::new()
            .schedule(&valid(&[busy, split_cut(Split::new(2))], &machines), 0);
        assert_eq!(
            parts_of(&s, "cut"),
            [
                (0, 700, "M1".into(), 0, 700),
                (1, 300, "M2".into(), 400, 700)
            ]
        );
        assert!(s.violations.is_empty(), "{:?}", s.violations);
    }

    #[test]
    fn a_faster_machine_gets_more_of_the_work() {
        use crate::models::Split;
        let machines = vec![make_resource("M1"), make_resource("M2")];
        let mut task = split_cut(Split::new(2));
        task.activities[0] = task.activities[0].clone().with_speed_on("M2", 3.0);
        let s = SimpleScheduler::new().schedule(&valid(&[task], &machines), 0);
        // 1 000 ms of work at speeds 1 and 3 ends at 250: 250 on M1, 750 on M2.
        assert_eq!(
            parts_of(&s, "cut"),
            [(0, 750, "M2".into(), 0, 250), (1, 250, "M1".into(), 0, 250)]
        );
        assert!(s.violations.is_empty(), "{:?}", s.violations);
    }

    #[test]
    fn it_runs_whole_when_splitting_does_not_end_earlier() {
        use crate::models::Split;
        // One machine: parts would run one after another.
        let s = SimpleScheduler::new().schedule(
            &valid(&[split_cut(Split::new(3))], &[make_resource("M1")]),
            0,
        );
        let cut = s.assignment_for_activity("cut").expect("placed");
        assert_eq!((cut.part, cut.start_ms, cut.end_ms), (None, 0, 1_000));
        // Parts of at least 600 ms: 1 000 ms cannot be two.
        let s = SimpleScheduler::new().schedule(
            &valid(
                &[split_cut(Split::new(3).with_min_part(600))],
                &[make_resource("M1"), make_resource("M2")],
            ),
            0,
        );
        assert_eq!(s.assignment_for_activity("cut").expect("placed").part, None);
    }

    #[test]
    fn the_step_after_a_split_one_waits_for_its_last_part() {
        use crate::models::{Overlap, Split};
        let machines = vec![make_resource("M1"), make_resource("M2")];
        let mut task = split_cut(Split::new(2)).with_activity(
            Activity::new("bend", "J", 2)
                .with_process_time(1_000)
                .with_requirement(
                    ResourceRequirement::new("Machine").with_candidates(vec!["M1".into()]),
                ),
        );
        let s = SimpleScheduler::new().schedule(&valid(&[task.clone()], &machines), 0);
        assert_eq!(span_of(&s, "bend"), (500, 1_500));
        assert!(s.violations.is_empty(), "{:?}", s.violations);
        // Overlapping a split step: half of its 0..500 span.
        task.activities[1] = task.activities[1].clone().with_overlap(Overlap::new(0.5));
        let s = SimpleScheduler::new().schedule(&valid(&[task], &machines), 0);
        assert!(s.violations.is_empty(), "{:?}", s.violations);
        assert!(span_of(&s, "bend").0 <= 500);
    }

    #[test]
    fn a_task_listed_out_of_sequence_runs_its_steps_in_sequence_order() {
        let machines = vec![make_resource("M1"), make_resource("M2")];
        let mut task = cut_then_bend(1_000, 1_000, crate::models::Overlap::new(1.0));
        task.activities.reverse();
        let s = SimpleScheduler::new().schedule(&valid(&[task], &machines), 0);
        assert_eq!(span_of(&s, "cut"), (0, 1_000));
        assert_eq!(span_of(&s, "bend"), (1_000, 2_000));
        assert!(s.violations.is_empty(), "{:?}", s.violations);
    }
}

#[cfg(test)]
mod requirement_tests {
    use super::*;
    use crate::models::{ResourceRequirement, ViolationType};

    fn two_requirements(resources: Vec<Resource>) -> Schedule {
        let activity = Activity::new("A", "T", 0)
            .with_process_time(100)
            .with_requirement(ResourceRequirement::new("Machine"))
            .with_requirement(ResourceRequirement::new("Machine"));
        let problem =
            Problem::new(vec![Task::new("T").with_activity(activity)], resources).expect("valid");
        SimpleScheduler::new().schedule(&problem, 0)
    }

    fn on(schedule: &Schedule) -> Vec<&str> {
        let mut ids: Vec<&str> = schedule
            .assignments
            .iter()
            .map(|a| a.resource_id.as_str())
            .collect();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn two_requirements_of_one_type_take_two_resources() {
        let schedule = two_requirements(vec![
            Resource::new("M0", "Machine"),
            Resource::new("M1", "Machine"),
        ]);
        assert_eq!(on(&schedule), ["M0", "M1"]);
        assert!(schedule.violations.is_empty(), "{:?}", schedule.violations);
    }

    #[test]
    fn one_resource_cannot_fill_two_requirements_that_overload_it() {
        let schedule = two_requirements(vec![Resource::new("M0", "Machine")]);
        assert!(
            schedule.assignments.is_empty(),
            "{:?}",
            schedule.assignments
        );
        assert!(schedule
            .violations
            .iter()
            .any(|v| v.violation_type == ViolationType::RequirementUnfilled));
    }

    #[test]
    fn a_resource_with_room_for_both_usages_may_fill_both() {
        let schedule = two_requirements(vec![Resource::new("M0", "Machine").with_capacity(2)]);
        assert_eq!(on(&schedule), ["M0", "M0"]);
        assert!(schedule.violations.is_empty(), "{:?}", schedule.violations);
    }
}
