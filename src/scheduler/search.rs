//! Searching the order dispatching takes the tasks in.
//!
//! A biased random-key genetic algorithm gives each task a key, which moves
//! it earlier or later than a base order has it; the key in the middle leaves
//! it in place. Two more keys choose the base: the order the scheduler's own
//! schedule (its configured rules) decided in, or the slack of each activity
//! — its task's deadline less a multiple, itself a key, of the work the task
//! has left. Where taking the least work first costs less than those orders
//! do, the multiple may be below 0 too, which says that. The own order is a sequence, and moving a task within it says
//! little once the others have moved; the slack stays true wherever the task
//! stands, so moves around it add up. A chromosome is decoded by
//! [`SimpleScheduler`] deciding by the places so moved (no rule to evaluate
//! and no context to build), so every decoded schedule keeps everything the
//! dispatcher keeps — calendars, several requirements at once, usages,
//! companions, transport times, releases. The search starts from the
//! scheduler's own order and slack orders of several multiples, and returns
//! the best of what it saw and the scheduler's own schedule: it is never
//! worse than dispatching alone.
//!
//! A resource that runs [loads](crate::models::Resource::loads) of more than
//! one unit adds two keys: how full a load is worth starting, and how long an
//! activity waits for it at most. A longest wait
//! or a most load the resource gives is never exceeded; its minimum load is
//! where the search starts from.
//!
//! # Reference
//! Hartmann (1998), "A competitive genetic algorithm for resource-constrained
//! project scheduling", *Naval Research Logistics* 45 — priority-value
//! representation decoded by a schedule generation scheme; Gonçalves,
//! Resende & Mendes (2011), "A biased random-key genetic algorithm with
//! forward-backward improvement for the RCPSP", *J. Heuristics* 17.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};

use u_metaheur::brkga::{BrkgaConfig, BrkgaDecoder, BrkgaRunner};
use u_metaheur::{ConfigError, Deadline, StopReason};

use super::simple::Prepared;
use super::SimpleScheduler;
use crate::models::{Loads, Schedule, Task};
use crate::Problem;

/// The best schedule a [`DispatchSearch`] found.
#[derive(Debug, Clone)]
pub struct DispatchSearchResult {
    /// The schedule.
    pub schedule: Schedule,
    /// Its cost: `(1 − w)` × makespan + `w` × total tardiness (ms), `w` the
    /// search's tardiness weight.
    pub cost: f64,
    /// The cost of the scheduler's own schedule (its configured rules).
    pub dispatching_cost: f64,
    /// How the schedule fills its loads, by the id of each resource that runs
    /// them: as [`Resource::loads`](crate::models::Resource::loads) of the
    /// problem, the scheduler waits as this schedule did.
    pub loads: BTreeMap<String, Loads>,
    /// Generations the search ran.
    pub generations: usize,
    /// Why it stopped.
    pub stop_reason: StopReason,
}

/// The order [`DispatchSearch::search_across`] found, and what following it costs on average.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ScenarioSearchResult {
    /// The activities, the one to take first first: what
    /// [`SimpleScheduler::with_decision_order`] follows.
    pub order: Vec<String>,
    /// How loads are filled while following it, by the id of each resource of the problem that
    /// runs them (its [`Resource::loads`](crate::models::Resource::loads)).
    pub loads: BTreeMap<String, Loads>,
    /// The problem itself scheduled by that order.
    pub schedule: Schedule,
    /// The mean cost of following `order` in the scenarios, each `(1 − w)` × makespan + `w` ×
    /// total tardiness (ms).
    pub cost: f64,
    /// The mean cost of following the order of the scheduler's own plan of the problem in
    /// them: `cost` is never above it.
    pub own_order_cost: f64,
    /// The mean cost of the scheduler's rules deciding afresh in each scenario, as they would
    /// where they are asked at every decision. An order fixed beforehand can be worse than
    /// that: compare the two before following it.
    pub dispatching_cost: f64,
    /// Generations the search ran.
    pub generations: usize,
    /// Why it stopped.
    pub stop_reason: StopReason,
}

/// Searches the order a [`SimpleScheduler`] takes the tasks in (see the
/// module documentation).
#[derive(Debug, Clone)]
pub struct DispatchSearch {
    scheduler: SimpleScheduler,
    config: BrkgaConfig,
    tardiness_weight: f64,
    restart_after: usize,
}

/// The generations without a better schedule after which a [`DispatchSearch`] starts over,
/// unless told otherwise.
const RESTART_AFTER: usize = 20;

impl DispatchSearch {
    /// A search over `scheduler`'s decisions, with `config`'s population,
    /// generations, seed and time limit (its chromosome length is set from
    /// the problem: one key per task, and two that choose the order they
    /// move; when it starts over, from
    /// [`with_restart_after`](Self::with_restart_after)).
    pub fn new(scheduler: SimpleScheduler, config: BrkgaConfig) -> Self {
        Self {
            scheduler,
            config,
            tardiness_weight: 0.0,
            restart_after: RESTART_AFTER,
        }
    }

    /// Starts over after `generations` without a better schedule: the best is kept and the
    /// rest of the population drawn anew (0: never). 20 unless set. A `stagnation_limit` of
    /// the configuration no larger than this ends the search first.
    pub fn with_restart_after(mut self, generations: usize) -> Self {
        self.restart_after = generations;
        self
    }

    /// Weighs total tardiness against makespan in the cost: 0 = makespan
    /// only (the default), 1 = tardiness only.
    pub fn with_tardiness_weight(mut self, weight: f64) -> Self {
        self.tardiness_weight = weight;
        self
    }

    /// Searches `problem` from `start_time_ms`.
    ///
    /// # Errors
    /// The configuration is invalid (a population too small, fractions out
    /// of range, …), or the tardiness weight is outside `[0, 1]`.
    pub fn search(
        &self,
        problem: &Problem,
        start_time_ms: i64,
    ) -> Result<DispatchSearchResult, ConfigError> {
        self.check_weight()?;
        // The time limit covers the whole search, the dispatching it starts from included: the
        // search that follows gets what that leaves.
        let deadline = Deadline::start(self.config.time_limit_ms);
        let own = self.scheduler.schedule(problem, start_time_ms);
        let dispatching_cost = cost(&own, problem.tasks(), self.tardiness_weight);
        let given = loads_of(problem);
        let tasks = problem.tasks();
        if tasks.len() < 2 {
            return Ok(DispatchSearchResult {
                schedule: own,
                cost: dispatching_cost,
                dispatching_cost,
                loads: given,
                generations: 0,
                stop_reason: StopReason::Completed,
            });
        }
        let problems = std::slice::from_ref(problem);
        let decoder = Decoder::new(self, problems, start_time_ms, &own, tasks, &given)
            .with_least_work_if_better(&deadline);
        let mut config = self.config.clone();
        config.chromosome_length = decoder.key_count();
        config.restart_after = self.restart_after;
        config.validate()?;
        // Dispatching alone used up the budget: it is the answer, as good as the search could
        // promise (never worse than it) -- a search that began now would decode at least one
        // more schedule, and one more to hand the best back, each as long as the first.
        if deadline.passed() {
            return Ok(DispatchSearchResult {
                schedule: own,
                cost: dispatching_cost,
                dispatching_cost,
                loads: given,
                generations: 0,
                stop_reason: StopReason::TimeLimit,
            });
        }
        config.time_limit_ms = deadline.remaining_ms().map(|ms| ms.max(1));
        let found = BrkgaRunner::run(&decoder, &config)?;
        let keyed = decoder
            .scheduler(&found.best_keys)
            .schedule(problem, start_time_ms);
        let keyed_cost = cost(&keyed, tasks, self.tardiness_weight);
        let (schedule, cost, loads) = if keyed_cost < dispatching_cost {
            (keyed, keyed_cost, decoder.waits(&found.best_keys))
        } else {
            (own, dispatching_cost, given)
        };
        Ok(DispatchSearchResult {
            schedule,
            cost,
            dispatching_cost,
            loads,
            generations: found.generations,
            stop_reason: found.stop_reason,
        })
    }

    /// Searches one order of the activities to follow in every one of `scenarios`: the same
    /// tasks and activities as `problem` with other times (drawn from how long the work has
    /// taken, say), other calendars or other resources. The cost of an order is the mean over
    /// the scenarios of the cost of scheduling by it; the scenarios are the caller's to draw.
    ///
    /// A plan searched for the times it was given is tight where they leave no room. An order
    /// that is good over many draws holds up better when the times are not known, and an order
    /// is all that can be followed then ([`Schedule::decision_order`]). A schedule tried costs
    /// as many dispatches as there are scenarios.
    ///
    /// # Errors
    /// As [`search`](Self::search); there is no scenario, or one whose tasks or activities are
    /// not `problem`'s, in the same order.
    pub fn search_across(
        &self,
        problem: &Problem,
        scenarios: &[Problem],
        start_time_ms: i64,
    ) -> Result<ScenarioSearchResult, ConfigError> {
        self.check_weight()?;
        let invalid = |reason: String| ConfigError::Invalid {
            parameter: "scenarios",
            reason,
        };
        if scenarios.is_empty() {
            return Err(invalid("at least one scenario is needed".to_string()));
        }
        if let Some(k) = scenarios.iter().position(|s| !same_work(problem, s)) {
            return Err(invalid(format!(
                "scenario {k} does not have the problem's tasks and activities, in the same order"
            )));
        }
        let deadline = Deadline::start(self.config.time_limit_ms);
        let own = self.scheduler.place_all(problem, start_time_ms);
        let prepared: Vec<Prepared> = scenarios.iter().map(Prepared::new).collect();
        let mean = |scheduler: &SimpleScheduler| {
            mean_cost(scheduler, &prepared, start_time_ms, self.tardiness_weight)
        };
        let dispatching_cost = mean(&self.scheduler);
        let given = loads_of(problem);
        let decoder = Decoder::new(
            self,
            scenarios,
            start_time_ms,
            &own,
            problem.tasks(),
            &given,
        )
        .with_least_work_if_better(&deadline);
        let own_keys = decoder.in_place(OWN_ORDER, 0.0);
        let mut config = self.config.clone();
        config.chromosome_length = decoder.key_count();
        config.restart_after = self.restart_after;
        config.validate()?;
        let (keys, generations, stop_reason) = if problem.tasks().len() < 2 {
            (own_keys.clone(), 0, StopReason::Completed)
        } else if deadline.passed() {
            (own_keys.clone(), 0, StopReason::TimeLimit)
        } else {
            config.time_limit_ms = deadline.remaining_ms().map(|ms| ms.max(1));
            let found = BrkgaRunner::run(&decoder, &config)?;
            (found.best_keys, found.generations, found.stop_reason)
        };
        // Both are measured as they are handed out: by following the order.
        let follow = |keys: &[f64]| {
            let order = decoder.order(keys);
            let loads = decoder.waits(keys);
            let scheduler = self
                .scheduler
                .clone()
                .with_decision_order(order.clone())
                .with_load_waits(loads.clone());
            let cost = mean(&scheduler);
            (order, scheduler, cost, loads)
        };
        let own_order = follow(&own_keys);
        let own_order_cost = own_order.2;
        let found = follow(&keys);
        let (order, scheduler, cost, loads) = if found.2 < own_order_cost {
            found
        } else {
            own_order
        };
        Ok(ScenarioSearchResult {
            schedule: scheduler.schedule(problem, start_time_ms),
            order,
            loads,
            cost,
            own_order_cost,
            dispatching_cost,
            generations,
            stop_reason,
        })
    }

    fn check_weight(&self) -> Result<(), ConfigError> {
        if !(0.0..=1.0).contains(&self.tardiness_weight) {
            return Err(ConfigError::OutOfRange {
                parameter: "tardiness_weight",
                min: Some(0.0),
                max: Some(1.0),
                exclusive_min: None,
                exclusive_max: None,
                got: self.tardiness_weight,
                range: "in [0, 1]",
            });
        }
        Ok(())
    }
}

/// `(1 − w)` × makespan + `w` × total tardiness, both in ms from the
/// schedule's clock.
fn cost(schedule: &Schedule, tasks: &[Task], tardiness_weight: f64) -> f64 {
    let index = schedule.index();
    let tardiness: i64 = tasks
        .iter()
        .filter_map(|t| Some(t.tardiness_ms(index.task_completion_time(&t.id)?)))
        .sum();
    weigh(schedule.makespan_ms(), tardiness, tardiness_weight)
}

fn weigh(makespan_ms: i64, tardiness_ms: i64, tardiness_weight: f64) -> f64 {
    (1.0 - tardiness_weight) * makespan_ms as f64 + tardiness_weight * tardiness_ms as f64
}

/// The mean [`cost`] of `scheduler`'s schedules of `problems`.
fn mean_cost(
    scheduler: &SimpleScheduler,
    problems: &[Prepared],
    start_time_ms: i64,
    tardiness_weight: f64,
) -> f64 {
    let of = |p: &Prepared| {
        let ends = scheduler.ends(p, start_time_ms);
        weigh(ends.makespan_ms(), ends.tardiness_ms(), tardiness_weight)
    };
    problems.iter().map(of).sum::<f64>() / problems.len() as f64
}

/// How the resources that run loads fill them, by id.
fn loads_of(problem: &Problem) -> BTreeMap<String, Loads> {
    problem
        .resources()
        .iter()
        .filter_map(|r| Some((r.id.clone(), r.loads?)))
        .collect()
}

/// Whether two problems have the same tasks and activities in the same order.
pub(super) fn same_work(a: &Problem, b: &Problem) -> bool {
    let ids = |t: &Task| {
        t.activities
            .iter()
            .map(|a| a.id.clone())
            .collect::<Vec<_>>()
    };
    a.tasks().len() == b.tasks().len()
        && a.tasks()
            .iter()
            .zip(b.tasks())
            .all(|(x, y)| x.id == y.id && ids(x) == ids(y))
}

/// The key that leaves a task where the base order has it.
const IN_PLACE: f64 = 0.5;

/// The base keys that choose between the two orders: below the middle the scheduler's own,
/// from it on the slack.
const OWN_ORDER: f64 = 0.25;
const SLACK_ORDER: f64 = 0.75;

/// The multiples of the work left the slack takes off the deadline.
const WORK_WEIGHTS: (f64, f64) = (0.0, 4.0);

/// The same where the least work first is the best order to begin from: below 0 the task with
/// the least work left comes first. That is so where most of the work will be late whatever is
/// done, or what counts is the time each result takes.
const LEAST_WORK_WEIGHTS: (f64, f64) = (-2.0, 4.0);

/// The multiples the first population tries with every task in its place, and those it tries
/// too where the least work first is the best order to begin from.
const FIRST_WORK_WEIGHTS: [f64; 8] = [0.0, 0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 4.0];
const FIRST_LEAST_WORK_WEIGHTS: [f64; 2] = [-0.5, -2.0];

/// From this wait key on a load waits until nothing more can come, where the resource gives no
/// longest wait.
const WAIT_FOR_ALL: f64 = 0.9;

/// How full the first population's fixed chromosomes have loads start, as shares of a
/// resource's capacity, all resources alike.
const FIRST_FILLS: [f64; 3] = [0.0, 0.5, 1.0];

/// A resource whose waiting is searched.
struct Filled {
    id: String,
    capacity: i32,
    given: Loads,
    /// The longest wait a key stands for (ms).
    max_wait_ms: i64,
}

impl Filled {
    /// The keys of `min_load` and of the wait given (or for all there is to come).
    fn keys(&self, min_load: i32) -> [f64; 2] {
        [(f64::from(min_load) - 0.5) / f64::from(self.capacity), 1.0]
    }

    fn loads(&self, keys: &[f64]) -> Loads {
        let min_load = 1 + (keys[0] * f64::from(self.capacity)) as i32;
        // Short waits are told apart more finely than long ones.
        let share = |key: f64| (key.powi(3) * self.max_wait_ms as f64).round() as i64;
        let max_wait_ms = match self.given.max_wait_ms {
            Some(_) => Some(share(keys[1])),
            None if keys[1] >= WAIT_FOR_ALL => None,
            None => Some(share(keys[1] / WAIT_FOR_ALL)),
        };
        let most = self.given.max_load.unwrap_or(self.capacity);
        Loads {
            min_load: min_load.min(most),
            max_wait_ms,
            ..self.given
        }
    }
}

struct Decoder<'a> {
    search: &'a DispatchSearch,
    /// The scheduler without its rules, which the keys stand in for: an order of many
    /// activities is not copied for each chromosome.
    bare: SimpleScheduler,
    /// What a chromosome is judged on: its mean cost over these.
    problems: Vec<Prepared<'a>>,
    start_time_ms: i64,
    /// The tasks the keys are for.
    tasks: &'a [Task],
    /// Per task and activity: its place in the order the scheduler decided on its own, as a
    /// share of the whole. An activity it did not decide on (pinned, holding no resource, never
    /// placeable) has none, and never competes.
    own_order: Vec<Vec<f64>>,
    /// Per task and activity: the task's deadline, and the work it has left from that activity
    /// on, both as shares of the own schedule's length. A task without a deadline is due at
    /// that schedule's end: among such tasks the one with the most work left comes first.
    slack: Vec<Vec<(f64, f64)>>,
    /// How far a key moves its task from its place: the power of the key's distance from the
    /// middle. It grows with the number of tasks `n`, `2 log2(n)`: half the keys drawn at
    /// random move a task by less than `1 / n²` of the order, the others farther, up to past
    /// all of them -- near the rule in a large problem, any order in a small one. Chosen by
    /// measurement on 4 to 80 tasks.
    shift_power: f64,
    /// The range of the multiple of the work left that the slack takes off the deadline.
    work_weights: (f64, f64),
    /// The resources whose waiting is searched: those that run loads of more than one unit.
    filled: Vec<Filled>,
    /// How every resource that runs loads is told to fill them.
    given: BTreeMap<String, Loads>,
    /// How many of the first population's fixed chromosomes have been handed out.
    seeded: AtomicUsize,
}

impl<'a> Decoder<'a> {
    fn new(
        search: &'a DispatchSearch,
        problems: &'a [Problem],
        start_time_ms: i64,
        own: &Schedule,
        tasks: &'a [Task],
        loads: &BTreeMap<String, Loads>,
    ) -> Self {
        // The assignments stand in the order they were decided; an activity on several
        // resources, or in parts, is one decision.
        let mut place: HashMap<&str, usize> = HashMap::new();
        for assignment in &own.assignments {
            let next = place.len();
            place.entry(&assignment.activity_id).or_insert(next);
        }
        let decided = place.len().max(1) as f64;
        let own_order = tasks
            .iter()
            .map(|task| {
                task.activities
                    .iter()
                    .map(|a| {
                        place
                            .get(a.id.as_str())
                            .map_or(0.0, |&p| p as f64 / decided)
                    })
                    .collect()
            })
            .collect();
        let length = (own.makespan_ms() - start_time_ms).max(1);
        let slack = tasks
            .iter()
            .map(|task| {
                let due = task.deadline.map_or(length, |d| d - start_time_ms);
                let mut left = task.total_duration_ms();
                task.activities
                    .iter()
                    .map(|a| {
                        let from_here = left;
                        left -= a.duration.total_ms();
                        (due as f64 / length as f64, from_here as f64 / length as f64)
                    })
                    .collect()
            })
            .collect();
        let filled = problems[0]
            .resources()
            .iter()
            .filter(|r| r.capacity > 1)
            .filter_map(|r| {
                let given = *loads.get(&r.id)?;
                Some(Filled {
                    id: r.id.clone(),
                    capacity: r.capacity,
                    given,
                    max_wait_ms: given.max_wait_ms.unwrap_or(length),
                })
            })
            .collect();
        Self {
            filled,
            given: loads.clone(),
            search,
            bare: search.scheduler.clone().with_decision_keys(Vec::new()),
            problems: problems.iter().map(Prepared::new).collect(),
            start_time_ms,
            tasks,
            own_order,
            slack,
            work_weights: WORK_WEIGHTS,
            shift_power: (2.0 * (tasks.len().max(1) as f64).log2()).max(1.0),
            seeded: AtomicUsize::new(0),
        }
    }

    /// Opens the orders that take the least work first if one of them, every task in its place,
    /// costs less than the other orders do. Only then: they make the others rarer.
    fn with_least_work_if_better(mut self, deadline: &Deadline) -> Self {
        self.work_weights = LEAST_WORK_WEIGHTS;
        let least = |orders: &[(f64, f64)]| {
            let mut least = f64::INFINITY;
            for &(base, work_weight) in orders {
                if deadline.passed() {
                    return None;
                }
                least = least.min(self.decode(&self.in_place(base, work_weight)));
            }
            Some(least)
        };
        let others = [
            (OWN_ORDER, 0.0),
            (SLACK_ORDER, 0.0),
            (SLACK_ORDER, 1.0),
            (SLACK_ORDER, 2.0),
        ];
        let better = least(&others)
            .zip(least(&FIRST_LEAST_WORK_WEIGHTS.map(|w| (SLACK_ORDER, w))))
            .is_some_and(|(others, least_work)| least_work < others);
        if !better {
            self.work_weights = WORK_WEIGHTS;
        }
        self
    }

    /// The multiples the first population tries, every task in its place.
    fn first_work_weights(&self) -> impl Iterator<Item = f64> {
        let more: &[f64] = match self.work_weights == LEAST_WORK_WEIGHTS {
            true => &FIRST_LEAST_WORK_WEIGHTS,
            false => &[],
        };
        FIRST_WORK_WEIGHTS.iter().chain(more).copied()
    }

    /// One key per task, then the base order's and the work weight's, then two per resource
    /// whose waiting is searched.
    fn key_count(&self) -> usize {
        self.own_order.len() + 2 + 2 * self.filled.len()
    }

    /// How loads are filled under `keys`, by resource id.
    fn waits(&self, keys: &[f64]) -> BTreeMap<String, Loads> {
        let keys = keys[self.own_order.len() + 2..].chunks(2);
        let mut waits = self.given.clone();
        waits.extend(
            self.filled
                .iter()
                .zip(keys)
                .map(|(filled, keys)| (filled.id.clone(), filled.loads(keys))),
        );
        waits
    }

    /// Every task in its place in the base order `base` chooses.
    fn in_place(&self, base: f64, work_weight: f64) -> Vec<f64> {
        let mut keys = vec![IN_PLACE; self.own_order.len()];
        let (least, most) = self.work_weights;
        keys.extend([base, (work_weight - least) / (most - least)]);
        keys.extend(self.filled.iter().flat_map(|f| f.keys(f.given.min_load)));
        keys
    }

    /// `keys` with every load started at `fill` of its resource's capacity.
    fn with_fill(&self, mut keys: Vec<f64>, fill: f64) -> Vec<f64> {
        keys.truncate(self.own_order.len() + 2);
        keys.extend(self.filled.iter().flat_map(|f| {
            f.keys(((f64::from(f.capacity) * fill).round() as i32).clamp(1, f.capacity))
        }));
        keys
    }

    /// The scheduler deciding by `keys`: every activity of a task is moved from its place in
    /// the base order by as much, earlier below [`IN_PLACE`] and later above.
    fn scheduler(&self, keys: &[f64]) -> SimpleScheduler {
        let by_task = self.places(keys);
        let scheduler = self.bare.clone().with_decision_keys(by_task);
        if self.filled.is_empty() {
            return scheduler;
        }
        scheduler.with_load_waits(self.waits(keys))
    }

    /// The activities by their places under `keys`, first to last: deciding by it decides as
    /// by the keys (a tie goes to the task listed first in both).
    fn order(&self, keys: &[f64]) -> Vec<String> {
        let mut order: Vec<(f64, &str)> = self
            .tasks
            .iter()
            .zip(self.places(keys))
            .flat_map(|(t, p)| {
                p.into_iter()
                    .zip(&t.activities)
                    .map(|(p, a)| (p, a.id.as_str()))
            })
            .collect();
        order.sort_by(|a, b| a.0.total_cmp(&b.0));
        order.into_iter().map(|(_, id)| id.to_string()).collect()
    }

    /// Per task and activity: its place under `keys`.
    fn places(&self, keys: &[f64]) -> Vec<Vec<f64>> {
        let (moves, base) = keys.split_at(self.own_order.len());
        let by_slack = base[0] >= IN_PLACE;
        let (least, most) = self.work_weights;
        let work_weight = least + base[1] * (most - least);
        moves
            .iter()
            .enumerate()
            .map(|(i, key)| {
                let from_middle = (key - IN_PLACE) / IN_PLACE;
                let shift = from_middle
                    .abs()
                    .powf(self.shift_power)
                    .copysign(from_middle);
                if by_slack {
                    self.slack[i]
                        .iter()
                        .map(|(due, left)| due - work_weight * left + shift)
                        .collect()
                } else {
                    self.own_order[i].iter().map(|p| p + shift).collect()
                }
            })
            .collect()
    }
}

impl BrkgaDecoder for Decoder<'_> {
    fn decode(&self, keys: &[f64]) -> f64 {
        mean_cost(
            &self.scheduler(keys),
            &self.problems,
            self.start_time_ms,
            self.search.tardiness_weight,
        )
    }

    /// The scheduler's own order, then the slack orders of
    /// [`first_work_weights`](Self::first_work_weights), and where there are loads to fill each
    /// kind of order with each of [`FIRST_FILLS`]: the rest of the first population is drawn.
    fn seed_chromosome<R: rand::Rng>(&self, _rng: &mut R) -> Option<Vec<f64>> {
        let k = self.seeded.fetch_add(1, Ordering::Relaxed);
        let Some(k) = k.checked_sub(1) else {
            return Some(self.in_place(OWN_ORDER, 0.0));
        };
        if let Some(work_weight) = self.first_work_weights().nth(k) {
            return Some(self.in_place(SLACK_ORDER, work_weight));
        }
        if self.filled.is_empty() {
            return None;
        }
        let k = k - self.first_work_weights().count();
        let least_work = (SLACK_ORDER, LEAST_WORK_WEIGHTS.0);
        let bases = [(OWN_ORDER, 1.0), (SLACK_ORDER, 1.0), least_work];
        let bases = &bases[..2 + usize::from(self.work_weights == LEAST_WORK_WEIGHTS)];
        let (base, work_weight) = bases[k % bases.len()];
        let fill = FIRST_FILLS.get(k / bases.len())?;
        Some(self.with_fill(self.in_place(base, work_weight), *fill))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatching::{rules, RuleEngine};
    use crate::models::{Activity, Calendar, Resource, ResourceRequirement};

    /// Two tasks on one machine, the later-listed one due early: dispatching
    /// by priority (input order) makes it late; ordering by key need not.
    fn problem() -> Problem {
        let on = |id: &str, task: &str, ms: i64| {
            Activity::new(id, task, 0)
                .with_process_time(ms)
                .with_requirement(ResourceRequirement::new("Machine"))
        };
        Problem::new(
            vec![
                Task::new("LONG").with_activity(on("L", "LONG", 10_000)),
                Task::new("URGENT")
                    .with_activity(on("U", "URGENT", 1_000))
                    .with_deadline(1_000),
            ],
            vec![Resource::new("M", "Machine")],
        )
        .expect("a valid problem")
    }

    fn config() -> BrkgaConfig {
        BrkgaConfig::new(1)
            .with_population_size(20)
            .with_max_generations(20)
            .with_seed(7)
    }

    /// How long one decode of the search takes on shop-floor shaped problems (1 to 3 activities
    /// a job, a machine pool and a small operator pool), against dispatching by priority: a
    /// measurement, `cargo test --release --lib decode_cost_at_scale -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement: run it in release"]
    fn decode_cost_at_scale() {
        let mut state = 12345u64;
        let mut next = move |n: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) % n
        };
        for (n, m) in [(1_000usize, 20usize), (2_000, 20), (4_000, 20)] {
            let mut resources: Vec<Resource> = (0..m)
                .map(|k| Resource::new(format!("M{k}"), "Machine"))
                .collect();
            resources.extend((0..3).map(|k| Resource::new(format!("W{k}"), "Operator")));
            let tasks: Vec<Task> = (0..n)
                .map(|i| {
                    let mut task = Task::new(format!("T{i}")).with_priority(next(5) as i32);
                    for s in 0..1 + next(3) {
                        let mut a = Activity::new(format!("T{i}-{s}"), format!("T{i}"), s as i32)
                            .with_process_time(300 + next(30) as i64 * 100)
                            .with_requirement(ResourceRequirement::new("Machine"));
                        if next(3) == 0 {
                            a = a.with_requirement(ResourceRequirement::new("Operator"));
                        }
                        task = task.with_activity(a);
                    }
                    task
                })
                .collect();
            let problem = Problem::new(tasks, resources).expect("valid");
            let search = DispatchSearch::new(SimpleScheduler::new(), config());
            let decoder = Decoder::new(
                &search,
                std::slice::from_ref(&problem),
                0,
                &Schedule::new(),
                problem.tasks(),
                &BTreeMap::new(),
            );
            let keys: Vec<f64> = (0..decoder.key_count())
                .map(|_| next(1_000) as f64 / 1_000.0)
                .collect();
            let t = std::time::Instant::now();
            let keyed = decoder.scheduler(&keys).place_all(&problem, 0);
            let keyed_s = t.elapsed().as_secs_f64();
            let t = std::time::Instant::now();
            let _cost = cost(&keyed, problem.tasks(), 0.0);
            let cost_s = t.elapsed().as_secs_f64();
            let t = std::time::Instant::now();
            let _own = SimpleScheduler::new().schedule(&problem, 0);
            let prio_s = t.elapsed().as_secs_f64();
            eprintln!("n={n:>5} m={m} decode by keys {keyed_s:.2} s (cost {cost_s:.4} s) · dispatching by priority {prio_s:.2} s");
        }
    }

    #[test]
    fn the_search_finds_an_order_dispatching_misses() {
        let search =
            DispatchSearch::new(SimpleScheduler::new(), config()).with_tardiness_weight(1.0);
        let found = search.search(&problem(), 0).expect("a valid search");
        assert_eq!(found.dispatching_cost, 10_000.0); // URGENT ends at 11 000
        assert_eq!(found.cost, 0.0);
        assert_eq!(
            found
                .schedule
                .assignment_for_activity("U")
                .unwrap()
                .start_ms,
            0
        );
        assert!(found.schedule.violations.is_empty());
    }

    /// Every task late from the start: the sum of the lateness is least with the least work first,
    /// which no slack less a share of the work says.
    #[test]
    fn work_that_is_late_whatever_is_done_is_taken_shortest_first() {
        let on = |i: i64| {
            let id = format!("T{i:03}");
            Task::new(&id).with_deadline(0).with_activity(
                Activity::new(format!("A{i}"), &id, 0)
                    .with_process_time(1 + i * 37 % 101)
                    .with_requirement(ResourceRequirement::new("Machine")),
            )
        };
        let machine = Resource::new("M", "Machine");
        let problem = Problem::new((0..100).map(on).collect(), vec![machine]).expect("valid");
        let found = DispatchSearch::new(SimpleScheduler::new(), config().with_max_generations(1))
            .with_tardiness_weight(1.0)
            .search(&problem, 0)
            .expect("a valid search");
        let mut times: Vec<i64> = (0..100).map(|i| 1 + i * 37 % 101).collect();
        times.sort_unstable();
        let least: i64 = (1i64..).zip(times.iter().rev()).map(|(k, t)| k * t).sum();
        assert_eq!(found.cost, least as f64);
    }

    /// The orders that take the least work first are searched where one of them is the best to
    /// begin from, and nothing of the search is theirs elsewhere or without time to find out.
    #[test]
    fn the_least_work_first_is_searched_only_where_it_wins() {
        let search =
            DispatchSearch::new(SimpleScheduler::new(), config()).with_tardiness_weight(1.0);
        let opened = |deadline: fn(i64) -> i64, limit: Option<u64>| {
            let on = |i: i64| {
                let id = format!("T{i}");
                let cut = Activity::new(format!("A{i}"), &id, 0).with_process_time(1 + i * 7 % 31);
                let cut = cut.with_requirement(ResourceRequirement::new("Machine"));
                Task::new(&id).with_deadline(deadline(i)).with_activity(cut)
            };
            let machine = Resource::new("M", "Machine");
            let problem = Problem::new((0..30).map(on).collect(), vec![machine]).expect("valid");
            let own = search.scheduler.place_all(&problem, 0);
            let problems = std::slice::from_ref(&problem);
            let none = BTreeMap::new();
            let decoder = Decoder::new(&search, problems, 0, &own, problem.tasks(), &none)
                .with_least_work_if_better(&Deadline::start(limit));
            decoder.work_weights == LEAST_WORK_WEIGHTS
        };
        assert!(opened(|_| 0, None));
        assert!(!opened(|i| 20 * (30 - i), None)); // met by the earliest deadline first
        assert!(!opened(|_| 0, Some(0)));
    }

    #[test]
    fn the_search_is_never_worse_than_dispatching() {
        // Makespan only: every order gives 11 000.
        let found = DispatchSearch::new(SimpleScheduler::new(), config())
            .search(&problem(), 0)
            .expect("a valid search");
        assert_eq!(found.cost, found.dispatching_cost);
    }

    /// A shop with shifts and due dates: `tasks` of 1 to 4 steps on 5 machines of 3 kinds.
    fn shop(seed: u64, tasks: usize) -> Problem {
        let mut state = seed;
        let mut next = move |n: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 33) % n) as i64
        };
        let resources = (0..5)
            .map(|k| {
                let shifts = (0..200).fold(Calendar::new(format!("C{k}")), |c, d| {
                    c.with_window(d * 1_000, d * 1_000 + 500 + 100 * (k % 3))
                });
                Resource::new(format!("M{k}"), format!("K{}", k % 3)).with_calendar(shifts)
            })
            .collect();
        let tasks = (0..tasks)
            .map(|i| {
                let id = format!("T{i}");
                let mut task = Task::new(&id)
                    .with_priority(next(4) as i32)
                    .with_deadline(500 + next(6_000));
                for s in 0..=next(4) {
                    task = task.with_activity(
                        Activity::new(format!("{id}-{s}"), &id, s as i32)
                            .with_process_time(50 + next(400))
                            .with_requirement(ResourceRequirement::new(format!("K{}", next(3)))),
                    );
                }
                task
            })
            .collect();
        Problem::new(tasks, resources).expect("a valid problem")
    }

    /// A shop on two shifts a day with due dates: `jobs` of 10 to 20 steps, each on one or two of
    /// 12 machines.
    fn factory(seed: u64, jobs: usize) -> Problem {
        const HOUR: i64 = 60;
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut next = move |n: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 33) % n) as i64
        };
        let resources = (0..12)
            .map(|k| {
                let long = if k % 3 == 0 { 21 } else { 12 };
                let shifts = (0..400)
                    .filter(|day| day % 7 < 5)
                    .fold(Calendar::new(format!("C{k}")), |c, day| {
                        c.with_window((day * 24 + 9) * HOUR, (day * 24 + 9 + long) * HOUR)
                    });
                Resource::new(format!("M{k}"), "Machine").with_calendar(shifts)
            })
            .collect();
        let tasks = (0..jobs)
            .map(|i| {
                let id = format!("T{i}");
                let steps = 10 + next(11);
                let mut task = Task::new(&id)
                    .with_deadline((steps * (4 + next(8)) + jobs as i64 * next(8)) * HOUR);
                for s in 0..steps {
                    let machines = (0..1 + next(2)).map(|_| format!("M{}", next(12))).collect();
                    task = task.with_activity(
                        Activity::new(format!("{id}-{s}"), &id, s as i32)
                            .with_process_time(20 + next(280))
                            .with_requirement(
                                ResourceRequirement::new("Machine").with_candidates(machines),
                            ),
                    );
                }
                task
            })
            .collect();
        Problem::new(tasks, resources).expect("a valid problem")
    }

    /// What starting over gains at the same number of generations. A measurement:
    /// `cargo test --release --features parallel --lib starting_over_at_scale -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement: run it in release"]
    fn starting_over_at_scale() {
        let ruled =
            SimpleScheduler::new().with_rule_engine(RuleEngine::new().with_rule(rules::Edd));
        let run = |problem: &Problem, weight: f64, seed: u64, restart_after: usize| {
            let config = BrkgaConfig::new(1)
                .with_population_size(100)
                .with_max_generations(300)
                .with_stagnation_limit(0)
                .with_seed(seed);
            DispatchSearch::new(ruled.clone(), config)
                .with_tardiness_weight(weight)
                .with_restart_after(restart_after)
                .search(problem, 0)
                .expect("a valid search")
        };
        for (weight, problems) in [(1.0, 12u64), (0.0, 6)] {
            let mut ratios = Vec::new();
            for k in 0..problems {
                let jobs = [20, 30, 40][k as usize % 3];
                let problem = factory(100 + k, jobs);
                let started = std::time::Instant::now();
                let mean = |restart_after| {
                    [1, 2]
                        .map(|seed| run(&problem, weight, seed, restart_after).cost)
                        .iter()
                        .sum::<f64>()
                        / 2.0
                };
                let (without, with) = (mean(0), mean(RESTART_AFTER));
                let rule = cost(&ruled.schedule(&problem, 0), problem.tasks(), weight);
                let ratio = if without > 0.0 { with / without } else { 1.0 };
                ratios.push(ratio);
                eprintln!(
                    "w={weight} #{k} jobs={jobs} rule {rule:>9.0} without {without:>9.0} with {with:>9.0} ratio {ratio:.3}  {:.0} s",
                    started.elapsed().as_secs_f64()
                );
            }
            eprintln!(
                "w={weight} mean ratio {:.4}, worse by over 1 %: {}",
                ratios.iter().sum::<f64>() / ratios.len() as f64,
                ratios.iter().filter(|&&r| r > 1.01).count()
            );
        }
    }

    /// The first chromosome is the scheduler's own schedule, whatever its rule; the ones after
    /// it are left to be drawn.
    #[test]
    fn the_search_starts_from_the_rules_own_schedule() {
        let engines = [
            RuleEngine::new().with_rule(rules::Edd),
            RuleEngine::new().with_rule(rules::Spt),
            RuleEngine::new()
                .with_rule(rules::Mwkr)
                .with_tie_breaker(rules::Edd),
        ];
        for (seed, engine) in (1..=30).flat_map(|s| engines.iter().map(move |e| (s, e))) {
            let problem = shop(seed, 14);
            let scheduler = SimpleScheduler::new().with_rule_engine(engine.clone());
            let own = scheduler.schedule(&problem, 0);
            let search = DispatchSearch::new(scheduler, config());
            let decoder = Decoder::new(
                &search,
                std::slice::from_ref(&problem),
                0,
                &own,
                problem.tasks(),
                &loads_of(&problem),
            );
            let mut rng = rand::rng();
            let first = decoder
                .seed_chromosome(&mut rng)
                .expect("the own order comes first");
            let again = decoder.scheduler(&first).schedule(&problem, 0);
            assert_eq!(
                format!("{:?}", again.assignments),
                format!("{:?}", own.assignments)
            );
            for _ in FIRST_WORK_WEIGHTS {
                assert!(decoder.seed_chromosome(&mut rng).is_some());
            }
            assert!(decoder.seed_chromosome(&mut rng).is_none());
        }
    }

    /// The slack order without the work left is the earliest deadline first, and with it the
    /// least of deadline less that many times the work left.
    #[test]
    fn the_slack_order_is_the_deadline_less_the_work_left() {
        #[derive(Debug)]
        struct Slack(f64);
        impl crate::dispatching::DispatchingRule for Slack {
            fn name(&self) -> &'static str {
                "SLACK"
            }
            fn evaluate(
                &self,
                task: &Task,
                context: &crate::dispatching::SchedulingContext,
            ) -> f64 {
                let due = task.deadline.expect("the shop's tasks have one");
                due as f64 - self.0 * context.remaining_work_ms(task) as f64
            }
        }
        for (seed, weight) in (1..=20).flat_map(|s| [0.0, 1.0, 2.5].map(|w| (s, w))) {
            let problem = shop(seed, 14);
            let own = SimpleScheduler::new().schedule(&problem, 0);
            let search = DispatchSearch::new(SimpleScheduler::new(), config());
            let decoder = Decoder::new(
                &search,
                std::slice::from_ref(&problem),
                0,
                &own,
                problem.tasks(),
                &loads_of(&problem),
            );
            let keyed = decoder
                .scheduler(&decoder.in_place(SLACK_ORDER, weight))
                .schedule(&problem, 0);
            let ruled = SimpleScheduler::new()
                .with_rule_engine(RuleEngine::new().with_rule(Slack(weight)))
                .schedule(&problem, 0);
            assert_eq!(
                format!("{:?}", keyed.assignments),
                format!("{:?}", ruled.assignments)
            );
        }
    }

    /// A plan's own order gives the plan back, whatever decided it, and gives the rest of it
    /// once what had started by some time is pinned.
    #[test]
    fn the_order_of_a_plan_gives_the_plan_back() {
        for seed in 1..=20 {
            let problem = shop(seed, 14);
            let ruled =
                SimpleScheduler::new().with_rule_engine(RuleEngine::new().with_rule(rules::Cr));
            let searched = DispatchSearch::new(ruled.clone(), config())
                .with_tardiness_weight(1.0)
                .search(&problem, 0)
                .expect("a valid search")
                .schedule;
            for plan in [ruled.schedule(&problem, 0), searched] {
                let follow = SimpleScheduler::new().with_decision_order(plan.decision_order());
                let again = follow.schedule(&problem, 0);
                assert_eq!(
                    format!("{:?}", again.assignments),
                    format!("{:?}", plan.assignments)
                );

                let now = plan.makespan_ms() / 3;
                let started = |a: &&crate::models::Assignment| a.start_ms < now;
                let pins: Vec<_> = plan.assignments.iter().filter(started).cloned().collect();
                assert!(!pins.is_empty() && pins.len() < plan.assignments.len());
                let rest = follow.with_fixed_assignments(pins).schedule(&problem, now);
                let spans = |s: &Schedule| {
                    let mut spans: Vec<_> = s
                        .assignments
                        .iter()
                        .map(|a| {
                            (
                                a.activity_id.clone(),
                                a.resource_id.clone(),
                                a.start_ms,
                                a.end_ms,
                            )
                        })
                        .collect();
                    spans.sort();
                    spans
                };
                assert_eq!(spans(&rest), spans(&plan));
            }
        }
    }

    /// Work that comes in over time to one machine that runs loads of four.
    fn arrivals(seed: u64, loads: Loads) -> Problem {
        let tasks = (0..16u64)
            .map(|i| {
                let release = (i * 7_919 + seed * 104_729) % 4_000;
                let id = format!("T{i}");
                Task::new(&id)
                    .with_release_time(release as i64)
                    .with_deadline(release as i64)
                    .with_activity(
                        Activity::new(format!("{id}-1"), &id, 0)
                            .with_process_time(1_000)
                            .with_requirement(ResourceRequirement::new("Oven")),
                    )
            })
            .collect();
        let oven = Resource::new("O", "Oven")
            .with_capacity(4)
            .with_loads(loads);
        Problem::new(tasks, vec![oven]).expect("a valid problem")
    }

    /// Waiting pays here, and the search finds it: the loads it returns, given to the machine,
    /// make the schedule again.
    #[test]
    fn how_long_to_wait_is_searched_and_handed_back() {
        let mut waited = 0;
        for seed in 1..=10 {
            let problem = arrivals(seed, Loads::default());
            let found = DispatchSearch::new(SimpleScheduler::new(), config())
                .with_tardiness_weight(1.0)
                .search(&problem, 0)
                .expect("a valid search");
            assert!(found.cost <= found.dispatching_cost);
            waited += usize::from(found.loads["O"].min_load > 1);

            let mut oven = problem.resources()[0].clone();
            oven.loads = Some(found.loads["O"]);
            let told = Problem::new(problem.tasks().to_vec(), vec![oven]).expect("still valid");
            let again = SimpleScheduler::new()
                .with_decision_order(found.schedule.decision_order())
                .schedule(&told, 0);
            assert_eq!(
                format!("{:?}", again.assignments),
                format!("{:?}", found.schedule.assignments)
            );
        }
        assert!(waited >= 5, "waiting was chosen in {waited} of 10");
    }

    /// A longest wait or a most load that is given may be a limit of the work: the search stays
    /// within it.
    #[test]
    fn the_limits_given_are_not_exceeded() {
        for seed in 1..=10 {
            let given = Loads {
                max_wait_ms: Some(150),
                max_load: Some(3),
                ..Loads::default()
            };
            let problem = arrivals(seed, given);
            let search =
                DispatchSearch::new(SimpleScheduler::new(), config()).with_tardiness_weight(1.0);
            let found = search.search(&problem, 0).expect("a valid search");
            let across = search
                .search_across(&problem, std::slice::from_ref(&problem), 0)
                .expect("a valid search");
            assert!(across.cost <= across.own_order_cost);
            for loads in [&found.loads, &across.loads] {
                assert!(loads["O"]
                    .max_wait_ms
                    .is_some_and(|w| (0..=150).contains(&w)));
                assert_eq!(loads["O"].max_load, Some(3));
                assert!((1..=3).contains(&loads["O"].min_load));
            }
        }
    }

    #[test]
    fn the_first_chromosomes_say_what_was_given() {
        for (min_load, max_wait_ms, max_load) in [
            (1, None, None),
            (3, Some(70), None),
            (4, Some(0), Some(4)),
            (2, None, Some(3)),
        ] {
            let given = Loads {
                min_load,
                max_wait_ms,
                max_load,
                same_category: true,
            };
            let problem = arrivals(1, given);
            let search = DispatchSearch::new(SimpleScheduler::new(), config());
            let own = SimpleScheduler::new().schedule(&problem, 0);
            let decoder = Decoder::new(
                &search,
                std::slice::from_ref(&problem),
                0,
                &own,
                problem.tasks(),
                &loads_of(&problem),
            );
            let keys = decoder.in_place(OWN_ORDER, 0.0);
            assert_eq!(keys.len(), decoder.key_count());
            assert_eq!(decoder.waits(&keys)["O"], given);
            for (fill, want) in [(0.0, 1), (0.5, 2), (1.0, max_load.unwrap_or(4))] {
                let filled = decoder.with_fill(keys.clone(), fill);
                assert_eq!(decoder.waits(&filled)["O"].min_load, want);
            }
        }
    }

    /// Placing a generation on several threads (the `parallel` feature) changes nothing of what
    /// a seed gives.
    #[test]
    fn threads_do_not_change_what_a_seed_gives() {
        for seed in 1..=5 {
            let problem = shop(seed, 14);
            let run = |parallel: bool| {
                DispatchSearch::new(SimpleScheduler::new(), config().with_parallel(parallel))
                    .with_tardiness_weight(0.5)
                    .search(&problem, 0)
                    .expect("a valid search")
            };
            let (one, many) = (run(false), run(true));
            assert_eq!((one.cost, one.generations), (many.cost, many.generations));
            assert_eq!(
                format!("{:?}", one.schedule.assignments),
                format!("{:?}", many.schedule.assignments)
            );
        }
    }

    /// `problem` with each activity's time multiplied by a factor drawn from 0.5 to 2.
    fn draw(problem: &Problem, seed: u64) -> Problem {
        let mut state = seed;
        let mut factor = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            0.5 + ((state >> 33) % 1_000) as f64 * 0.0015
        };
        let mut tasks = problem.tasks().to_vec();
        for activity in tasks.iter_mut().flat_map(|t| &mut t.activities) {
            let ms = activity.duration.process_ms as f64;
            activity.duration.process_ms = (ms * factor()).round() as i64;
        }
        Problem::new(tasks, problem.resources().to_vec()).expect("still valid")
    }

    /// What is reported is what following the order costs, it is no worse than following the
    /// scheduler's own plan, and over the scenarios it was searched for it beats the order
    /// searched on the times of the plan alone.
    #[test]
    fn an_order_across_scenarios_costs_what_following_it_costs() {
        let mut gained = 0.0;
        for seed in 1..=8 {
            let problem = shop(seed, 14);
            let scenarios: Vec<Problem> = (0..6).map(|k| draw(&problem, seed * 100 + k)).collect();
            let ruled =
                SimpleScheduler::new().with_rule_engine(RuleEngine::new().with_rule(rules::Edd));
            let search = DispatchSearch::new(ruled.clone(), config()).with_tardiness_weight(1.0);
            let found = search
                .search_across(&problem, &scenarios, 0)
                .expect("a valid search");
            let prepared: Vec<Prepared> = scenarios.iter().map(Prepared::new).collect();
            let follow = |order: Vec<String>| {
                let scheduler = SimpleScheduler::new().with_decision_order(order);
                mean_cost(&scheduler, &prepared, 0, 1.0)
            };
            assert_eq!(found.cost, follow(found.order.clone()));
            assert!(found.cost <= found.own_order_cost);
            assert_eq!(found.dispatching_cost, mean_cost(&ruled, &prepared, 0, 1.0));
            assert_eq!(
                found.order.len(),
                problem
                    .tasks()
                    .iter()
                    .map(|t| t.activities.len())
                    .sum::<usize>()
            );
            assert_eq!(
                format!("{:?}", found.schedule.assignments),
                format!(
                    "{:?}",
                    SimpleScheduler::new()
                        .with_decision_order(found.order.clone())
                        .schedule(&problem, 0)
                        .assignments
                )
            );
            let nominal = search.search(&problem, 0).expect("a valid search").schedule;
            let nominal = nominal
                .decision_order()
                .into_iter()
                .map(String::from)
                .collect();
            gained += follow(nominal) - found.cost;
        }
        assert!(gained > 0.0, "{gained}");
    }

    /// Deciding by the order of a chromosome's places decides as by its keys.
    #[test]
    fn the_order_of_the_keys_decides_as_the_keys() {
        for seed in 1..=40u64 {
            let problem = shop(seed, 14);
            let own = SimpleScheduler::new().schedule(&problem, 0);
            let search = DispatchSearch::new(SimpleScheduler::new(), config());
            let decoder = Decoder::new(
                &search,
                std::slice::from_ref(&problem),
                0,
                &own,
                problem.tasks(),
                &loads_of(&problem),
            );
            let mut x = seed;
            let keys: Vec<f64> = (0..decoder.key_count())
                .map(|_| {
                    x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(11);
                    ((x >> 33) % 1_000) as f64 / 1_000.0
                })
                .collect();
            let by_order = SimpleScheduler::new().with_decision_order(decoder.order(&keys));
            assert_eq!(
                format!("{:?}", by_order.schedule(&problem, 0).assignments),
                format!(
                    "{:?}",
                    decoder.scheduler(&keys).schedule(&problem, 0).assignments
                )
            );
        }
    }

    #[test]
    fn scenarios_of_other_work_are_refused() {
        let search = DispatchSearch::new(SimpleScheduler::new(), config());
        let problem = shop(1, 5);
        for scenarios in [vec![], vec![problem.clone(), shop(1, 6)]] {
            let refused = search.search_across(&problem, &scenarios, 0);
            assert_eq!(refused.expect_err("refused").parameter(), "scenarios");
        }
    }

    /// What an order does not name comes after what it does, in input order; a name it repeats
    /// or the problem does not have changes nothing.
    #[test]
    fn an_order_names_some_of_the_work() {
        let problem = crowded(4);
        let order = |ids: &[&str]| {
            let scheduler = SimpleScheduler::new().with_decision_order(ids.iter().copied());
            let schedule = scheduler.schedule(&problem, 0);
            schedule.decision_order().join(" ")
        };
        assert_eq!(order(&["A2"]), "A2 A0 A1 A3");
        assert_eq!(order(&["GONE", "A3", "A1", "A3"]), "A3 A1 A0 A2");
        assert_eq!(order(&[]), "A0 A1 A2 A3");
    }

    /// The keys reach every order of the tasks: on one machine the least total tardiness of
    /// all of them is found, from a rule that does not give it.
    #[test]
    fn the_search_reaches_the_best_of_all_orders() {
        let (ms, due) = (
            [700, 300, 500, 200, 600, 400],
            [900, 2_700, 800, 300, 2_000, 1_200],
        );
        let tasks = (0..6)
            .map(|i| {
                let id = format!("T{i}");
                Task::new(&id).with_deadline(due[i]).with_activity(
                    Activity::new(format!("A{i}"), &id, 0)
                        .with_process_time(ms[i])
                        .with_requirement(ResourceRequirement::new("Machine")),
                )
            })
            .collect();
        let problem = Problem::new(tasks, vec![Resource::new("M", "Machine")]).expect("valid");
        fn best(left: &mut Vec<usize>, at: i64, ms: &[i64], due: &[i64]) -> i64 {
            if left.is_empty() {
                return 0;
            }
            (0..left.len())
                .map(|k| {
                    let i = left.remove(k);
                    let end = at + ms[i];
                    let late = (end - due[i]).max(0) + best(left, end, ms, due);
                    left.insert(k, i);
                    late
                })
                .min()
                .expect("one is left")
        }
        let least = best(&mut (0..6).collect(), 0, &ms, &due) as f64;
        let found = DispatchSearch::new(
            SimpleScheduler::new(),
            config()
                .with_max_generations(200)
                .with_population_size(50)
                .with_stagnation_limit(0),
        )
        .with_tardiness_weight(1.0)
        .search(&problem, 0)
        .expect("a valid search");
        assert!(found.dispatching_cost > least);
        assert_eq!(found.cost, least);
    }

    #[test]
    fn a_tardiness_weight_outside_zero_to_one_is_refused() {
        let refused = DispatchSearch::new(SimpleScheduler::new(), config())
            .with_tardiness_weight(1.5)
            .search(&problem(), 0);
        assert!(refused.is_err());
    }

    /// Many tasks on one machine, so that dispatching alone takes longer than the limit.
    fn crowded(tasks: usize) -> Problem {
        let tasks = (0..tasks)
            .map(|i| {
                Task::new(format!("T{i}")).with_activity(
                    Activity::new(format!("A{i}"), format!("T{i}"), 0)
                        .with_process_time(1_000 + (i as i64 % 7) * 100)
                        .with_requirement(ResourceRequirement::new("Machine")),
                )
            })
            .collect();
        Problem::new(tasks, vec![Resource::new("M", "Machine")]).expect("a valid problem")
    }

    /// The limit counts the dispatching the search starts from: when that alone takes longer
    /// than the limit the search does not begin, and the answer is the dispatching one.
    #[test]
    fn a_limit_spent_by_dispatching_ends_the_search_there() {
        let problem = crowded(300);
        // The quickest of several: what else the machine does at the moment only adds to one.
        fn quickest<T>(of: impl Fn() -> T) -> (T, std::time::Duration) {
            let timed = || {
                let started = std::time::Instant::now();
                (of(), started.elapsed())
            };
            (0..9).map(|_| timed()).min_by_key(|t| t.1).expect("nine")
        }
        let (alone, dispatching) = quickest(|| SimpleScheduler::new().schedule(&problem, 0));
        assert_eq!(alone.assignments.len(), 300);

        let search = DispatchSearch::new(SimpleScheduler::new(), config().with_time_limit_ms(1));
        let (found, searched) = quickest(|| search.search(&problem, 0).expect("a valid search"));
        assert_eq!(found.stop_reason, StopReason::TimeLimit);
        assert_eq!(found.generations, 0);
        assert_eq!(found.cost, found.dispatching_cost);
        assert_eq!(found.schedule.assignments.len(), 300);
        // Dispatching once, not that and then two more decodes of the same length (about three
        // times as long before the limit covered it).
        assert!(
            searched < dispatching * 2,
            "{searched:?} for a dispatching of {dispatching:?}"
        );
    }

    /// A limit the dispatching leaves room under still lets the search run.
    #[test]
    fn a_limit_with_room_left_runs_the_search() {
        let found =
            DispatchSearch::new(SimpleScheduler::new(), config().with_time_limit_ms(60_000))
                .with_tardiness_weight(1.0)
                .search(&problem(), 0)
                .expect("a valid search");
        assert!(found.generations > 0);
        assert_eq!(found.cost, 0.0);
    }
}
