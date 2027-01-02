//! The whole problem model on the wire: `schedule_tasks` and `check_tasks`.
//!
//! `run_schedule` takes jobs of one step on identical machines and `solve_jobshop`
//! machines that differ in nothing but their id. Here a request states what the
//! library's own model does -- shifts, changeovers, people and tools held
//! together, loads, splitting, overlaps and lags -- in seconds, as the other
//! operations count them. This file holds the types and the conversion; the
//! exports are in the parent module, beside the others.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::*;
use crate::models::{
    Calendar, Loads, Part, Split, TimeOnlySpan, TransitionMatrix, TransitionMatrixCollection,
};
use crate::scheduler::{check_changeovers, DispatchSearch, SimpleScheduler};

// ── input schema ────────────────────────────────────────────────────────────

/// A scheduling problem and how to schedule it. Times are in seconds from a
/// moment the caller chooses.
#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct TasksInput {
    tasks: Vec<TaskInput>,
    resources: Vec<ResourceInput>,
    /// The dispatching rule that decides what goes first (default `"SPT"`).
    #[serde(default = "default_rule")]
    #[tsify(
        optional,
        type = "\"SPT\" | \"LPT\" | \"EDD\" | \"FCFS\" | \"CR\" | \"WSPT\" | \"MST\" | \"S/RO\" | \"SRO\" | \"ATC\" | \"LWKR\" | \"MWKR\" | \"PRIORITY\""
    )]
    #[cfg_attr(test, schemars(schema_with = "card_schema::rule"))]
    rule: String,
    /// Lookahead parameter `k` of the `ATC` rule (> 0, default 2); refused
    /// with any other rule.
    #[serde(default)]
    #[tsify(optional, type = "number | null")]
    atc_k: Option<f64>,
    /// When the schedule begins: nothing starts before it (default 0).
    #[serde(default)]
    #[tsify(optional)]
    start_time: f64,
    /// Searches for a better schedule than the rule's own. Left out: the
    /// rule's schedule is the answer.
    #[serde(default)]
    #[tsify(optional, type = "SearchConfig | null")]
    search: Option<SearchConfig>,
}

/// A piece of work: its operations run in the order listed, each after the one
/// before it ends unless it `overlap`s it.
#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct TaskInput {
    id: String,
    operations: Vec<OperationInput>,
    /// What changeovers and loads tell tasks apart by (a product, a colour, a
    /// recipe).
    #[serde(default)]
    #[tsify(optional)]
    category: String,
    #[serde(default)]
    #[tsify(optional, type = "number | null")]
    due_date: Option<f64>,
    #[serde(default)]
    #[tsify(optional, type = "number | null")]
    release_time: Option<f64>,
    /// WSPT/ATC weight (> 0, default 1).
    #[serde(default = "default_weight")]
    #[tsify(optional)]
    weight: f64,
    /// Read by the `PRIORITY` rule only (higher goes first, default 0).
    #[serde(default, deserialize_with = "whole")]
    #[tsify(optional, type = "number")]
    priority: i128,
}

/// One step of a task.
#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct OperationInput {
    /// Its own id, unique in the problem. Default: the task's id, `_` and its
    /// place counting from 1 (`"T1_2"`).
    #[serde(default)]
    #[tsify(optional, type = "string | null")]
    id: Option<String>,
    processing_time: f64,
    /// Preparation before the processing; a resource with a `changeover` sets
    /// its own in its place.
    #[serde(default)]
    #[tsify(optional)]
    setup_time: f64,
    /// Clearing after the processing, during which the resources stay held.
    #[serde(default)]
    #[tsify(optional)]
    teardown_time: f64,
    /// What the operation holds while it runs, all of it at once. None: it
    /// takes time and no resource (a cure, a wait).
    #[serde(default)]
    #[tsify(optional)]
    requires: Vec<RequirementInput>,
    /// The processing time on particular resources, by resource id.
    #[serde(default)]
    #[tsify(optional, type = "Record<string, number>")]
    resource_times: BTreeMap<String, f64>,
    /// How fast particular resources are, by resource id: the time is divided
    /// by it (2 is twice as fast).
    #[serde(default)]
    #[tsify(optional, type = "Record<string, number>")]
    resource_speeds: BTreeMap<String, f64>,
    /// Whether the work may pause while its resources are off and go on after.
    /// Otherwise it fits in one stretch of working time.
    #[serde(default)]
    #[tsify(optional)]
    resumable: bool,
    #[serde(default)]
    #[tsify(optional, type = "number | null")]
    release_time: Option<f64>,
    /// When the operation itself may run, on top of its resources' calendars.
    #[serde(default)]
    #[tsify(optional, type = "CalendarInput | null")]
    calendar: Option<CalendarInput>,
    /// Operations of any task that end before this one starts.
    #[serde(default)]
    #[tsify(optional)]
    predecessors: Vec<PredecessorInput>,
    /// Starts before the task's previous operation ends. Not on the first.
    #[serde(default)]
    #[tsify(optional, type = "JobShopOverlap | null")]
    overlap: Option<JobShopOverlap>,
    /// May be split into parts that run apart.
    #[serde(default)]
    #[tsify(optional, type = "SplitInput | null")]
    split: Option<SplitInput>,
}

/// Resources an operation holds: some of those named, or of a type.
#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct RequirementInput {
    /// Any resource of this `type`. Not read where `candidates` are named.
    #[serde(default, rename = "type")]
    #[tsify(optional, type = "string | null")]
    resource_type: Option<String>,
    /// The resources it may be, by id.
    #[serde(default)]
    #[tsify(optional)]
    candidates: Vec<String>,
    /// How many of them at once, each a different one (default 1).
    #[serde(default = "one", deserialize_with = "whole")]
    #[tsify(optional, type = "number")]
    quantity: i128,
    /// How much of each one's `capacity` it takes (default 1).
    #[serde(default = "one", deserialize_with = "whole")]
    #[tsify(optional, type = "number")]
    usage: i128,
    /// Skills each of them has, every one.
    #[serde(default)]
    #[tsify(optional)]
    skills: Vec<String>,
}

fn one() -> i128 {
    1
}

/// An operation that ends first, by id, and the least time after it.
#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct PredecessorInput {
    operation: String,
    /// The least time from its end to this one's start (>= 0, default 0).
    #[serde(default)]
    #[tsify(optional)]
    min_lag: f64,
}

/// How an operation may be split.
#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct SplitInput {
    /// The most parts, at least 1.
    #[serde(deserialize_with = "whole")]
    #[tsify(type = "number")]
    max_parts: i128,
    /// The least processing a part does when there are several (default 0).
    #[serde(default)]
    #[tsify(optional)]
    min_part: f64,
    /// The extra time of each part after the first (default 0).
    #[serde(default)]
    #[tsify(optional)]
    part_overhead: f64,
}

/// Working time: in one of `time_windows` (none: always) and in none of
/// `blocked_periods`.
#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct CalendarInput {
    #[serde(default)]
    #[tsify(optional)]
    time_windows: Vec<PeriodInput>,
    #[serde(default)]
    #[tsify(optional)]
    blocked_periods: Vec<PeriodInput>,
}

/// From `start` up to `end`.
#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct PeriodInput {
    start: f64,
    end: f64,
}

/// A machine, a person, a tool, a room.
#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct ResourceInput {
    id: String,
    /// What a requirement of this `type` is filled by.
    #[serde(default, rename = "type")]
    #[tsify(optional)]
    resource_type: String,
    /// Units it offers at once, at least 1 (default 1).
    #[serde(default = "one", deserialize_with = "whole")]
    #[tsify(optional, type = "number")]
    capacity: i128,
    #[serde(default)]
    #[tsify(optional)]
    skills: Vec<String>,
    #[serde(default)]
    #[tsify(optional, type = "CalendarInput | null")]
    calendar: Option<CalendarInput>,
    /// Resources held with this one whenever it runs something, by id.
    #[serde(default)]
    #[tsify(optional)]
    companions: Vec<String>,
    /// Time to move a task's work from here to another resource, by its id.
    #[serde(default)]
    #[tsify(optional, type = "Record<string, number>")]
    transport_times: BTreeMap<String, f64>,
    /// What changing from one task `category` to another takes.
    #[serde(default)]
    #[tsify(optional, type = "ChangeoverInput | null")]
    changeover: Option<ChangeoverInput>,
    /// The work here starts and ends together, and nothing joins while it
    /// runs (an oven, a centrifuge).
    #[serde(default)]
    #[tsify(optional, type = "LoadsInput | null")]
    loads: Option<LoadsInput>,
}

/// The setup of a resource by the category it ran last and the one it runs
/// next. The same category again takes none unless `times` says so.
#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct ChangeoverInput {
    #[serde(default)]
    #[tsify(optional)]
    times: Vec<ChangeoverTime>,
    /// Between two categories `times` does not list (default 0).
    #[serde(default)]
    #[tsify(optional)]
    default_time: f64,
    /// Before the resource's first work (default 0).
    #[serde(default)]
    #[tsify(optional)]
    initial_time: f64,
    /// Before its first work, by the category of it.
    #[serde(default)]
    #[tsify(optional, type = "Record<string, number>")]
    initial_times: BTreeMap<String, f64>,
}

/// The time to change from category `from` to category `to`.
#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct ChangeoverTime {
    from: String,
    to: String,
    time: f64,
}

/// How a resource's loads are put together.
#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct LoadsInput {
    /// Only tasks of one `category` share a load (default false).
    #[serde(default)]
    #[tsify(optional)]
    same_category: bool,
    /// Units a load is worth starting with (default 1).
    #[serde(default = "one", deserialize_with = "whole")]
    #[tsify(optional, type = "number")]
    min_load: i128,
    /// Units a load is filled up to (default: the capacity).
    #[serde(default, deserialize_with = "optional_whole")]
    #[tsify(optional, type = "number | null")]
    max_load: Option<i128>,
    /// How long work waits at most for `min_load` (default: until nothing
    /// more can come).
    #[serde(default)]
    #[tsify(optional, type = "number | null")]
    max_wait: Option<f64>,
}

// ── output schema ───────────────────────────────────────────────────────────

/// One resource held by one operation (or one part of it).
#[derive(Debug, Clone, Serialize, Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct TaskAssignment {
    task_id: String,
    operation_id: String,
    resource: String,
    start: f64,
    end: f64,
    /// The preparation at the beginning of `[start, end)`.
    #[serde(default)]
    #[tsify(optional)]
    setup: f64,
    /// Which part this is of an operation that was split.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[tsify(optional)]
    part: Option<TaskPart>,
}

/// A part of a split operation: which one, counting from 0, and the
/// processing it does.
#[derive(Debug, Clone, Serialize, Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct TaskPart {
    #[serde(deserialize_with = "whole")]
    #[tsify(type = "number")]
    index: i128,
    processing_time: f64,
}

/// When an operation that holds no resource runs.
#[derive(Debug, Clone, Serialize, Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct TaskWait {
    task_id: String,
    operation_id: String,
    start: f64,
    end: f64,
}

/// How a task ends.
#[derive(Debug, Serialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(super) struct TaskResult {
    id: String,
    /// When its last operation ends. Absent when one of them is `unplaced`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[tsify(optional)]
    completion: Option<f64>,
    /// `max(0, completion - due_date)`; 0 without a `due_date` or a
    /// `completion`.
    tardiness: f64,
}

/// What the search did.
#[derive(Debug, Serialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(super) struct TasksSearchOutput {
    /// `(1 - w)` × `makespan` + `w` × `total_tardiness`.
    cost: f64,
    /// The cost of the rule's own schedule; `cost` is never above it.
    dispatching_cost: f64,
    generations: usize,
    #[tsify(
        type = "\"completed\" | \"optimal\" | \"target_reached\" | \"iteration_limit\" | \"no_improvement\" | \"time_limit\" | \"cancelled\""
    )]
    #[cfg_attr(test, schemars(schema_with = "card_schema::stop_reason"))]
    stop_reason: StopReason,
    /// How the loads of the schedule were put together, by resource id: given
    /// as the resources' `loads`, the same order makes the same loads.
    #[tsify(type = "Record<string, LoadsOutput>")]
    loads: BTreeMap<String, LoadsOutput>,
}

/// [`LoadsInput`] as the search chose it.
#[derive(Debug, Serialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(super) struct LoadsOutput {
    same_category: bool,
    min_load: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[tsify(optional)]
    max_load: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[tsify(optional)]
    max_wait: Option<f64>,
}

#[derive(Debug, Serialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(super) struct TasksOutput {
    /// Every resource held, in the order the work was decided.
    schedule: Vec<TaskAssignment>,
    /// The operations that hold no resource.
    waits: Vec<TaskWait>,
    /// Every task, in the order of the request.
    tasks: Vec<TaskResult>,
    /// Ids of operations no time or resource was found for: too few resources
    /// that fit, or no stretch of working time long enough.
    unplaced: Vec<String>,
    /// When the last operation ends (`start_time` when nothing is placed).
    makespan: f64,
    /// The sum of `tasks[].tardiness`.
    total_tardiness: f64,
    /// Present when the request asked for a `search`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[tsify(optional)]
    search: Option<TasksSearchOutput>,
}

/// A schedule to check: that of a `schedule_tasks` answer, or one built
/// elsewhere in its shape.
#[derive(Debug, Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct TasksPlan {
    schedule: Vec<TaskAssignment>,
    #[serde(default)]
    #[tsify(optional)]
    waits: Vec<TaskWait>,
    /// The makespan the schedule claims, compared with its latest end.
    #[serde(default)]
    #[tsify(optional, type = "number | null")]
    makespan: Option<f64>,
}

/// The input of `check_tasks`: the problem as given to `schedule_tasks`,
/// unchanged, and the schedule to check against it.
#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(super) struct TasksCheckInput {
    problem: TasksInput,
    solution: TasksPlan,
}

/// Whether a schedule keeps its problem, and every way it does not.
#[derive(Debug, Serialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(super) struct TasksCheckOutput {
    feasible: bool,
    violations: Vec<ScheduleViolation>,
}

// ── conversion ──────────────────────────────────────────────────────────────

/// A whole number of the request as the engine's 32-bit one. Which values
/// make sense is the problem check's to say; here only what does not fit is
/// refused.
fn int(parameter: &str, value: i128) -> Result<i32, WireError> {
    whole_in(parameter, value, i32::MIN.into(), i32::MAX.into())
}

/// A time that cannot be negative and that the problem check does not see.
fn not_negative(parameter: String, resource: &str, seconds: f64) -> Result<i64, WireError> {
    if seconds >= 0.0 {
        return Ok(sec_to_ms(seconds));
    }
    Err(WireError::new(
        Code::ParameterOutOfRange,
        format!("Resource '{resource}': {parameter} must be >= 0, got {seconds}"),
        json!({
            "parameter": parameter, "resource": resource, "min": 0.0, "max": null, "got": seconds,
        }),
    ))
}

impl CalendarInput {
    fn calendar(&self, id: &str) -> Calendar {
        let mut calendar = Calendar::new(id);
        for w in &self.time_windows {
            calendar = calendar.with_window(sec_to_ms(w.start), sec_to_ms(w.end));
        }
        for b in &self.blocked_periods {
            calendar = calendar.with_blocked(sec_to_ms(b.start), sec_to_ms(b.end));
        }
        calendar
    }

    /// The farthest from 0 any of its periods reaches.
    fn reach(&self) -> f64 {
        let periods = self.time_windows.iter().chain(&self.blocked_periods);
        periods
            .flat_map(|p| [p.start.abs(), p.end.abs()])
            .fold(0.0, f64::max)
    }
}

impl LoadsInput {
    fn loads(&self, at: &str) -> Result<Loads, WireError> {
        let most = self
            .max_load
            .map(|most| int(&format!("{at}.max_load"), most));
        Ok(Loads {
            same_category: self.same_category,
            min_load: int(&format!("{at}.min_load"), self.min_load)?,
            max_wait_ms: self.max_wait.map(sec_to_ms),
            max_load: most.transpose()?,
        })
    }
}

impl ChangeoverInput {
    fn matrix(&self, resource: &str) -> Result<TransitionMatrix, WireError> {
        let time = |field: &str, seconds: f64| {
            not_negative(format!("changeover.{field}"), resource, seconds)
        };
        let mut matrix = TransitionMatrix::new(resource, resource)
            .with_default(time("default_time", self.default_time)?)
            .with_initial(time("initial_time", self.initial_time)?);
        for (category, &seconds) in &self.initial_times {
            matrix.set_initial(category, time("initial_times", seconds)?);
        }
        let mut first_at: HashMap<(&str, &str), usize> = HashMap::new();
        for (position, t) in self.times.iter().enumerate() {
            if let Some(first) = first_at.insert((&t.from, &t.to), position) {
                let id = format!("{}->{}", t.from, t.to);
                return Err(WireError::new(
                    Code::DuplicateId,
                    format!(
                        "Resource '{resource}': changeover {id} is given twice, at positions {first} and {position} (counting from 0)"
                    ),
                    json!({
                        "entity": "changeover", "id": id, "first": first, "second": position,
                    }),
                ));
            }
            matrix.set_transition(&t.from, &t.to, time("times", t.time)?);
        }
        Ok(matrix)
    }

    /// The longest of its times.
    fn longest(&self) -> f64 {
        let times = self.times.iter().map(|t| t.time);
        times
            .chain(self.initial_times.values().copied())
            .chain([self.default_time, self.initial_time])
            .map(f64::abs)
            .fold(0.0, f64::max)
    }
}

impl OperationInput {
    fn id(&self, task: &str, place: usize) -> String {
        match &self.id {
            Some(id) => id.clone(),
            None => format!("{task}_{}", place + 1),
        }
    }

    fn activity(&self, task: &str, place: usize, at: &str) -> Result<Activity, WireError> {
        let id = self.id(task, place);
        let (setup, teardown) = (sec_to_ms(self.setup_time), sec_to_ms(self.teardown_time));
        let taking = |seconds: f64| ActivityDuration::new(setup, sec_to_ms(seconds), teardown);
        let mut activity =
            Activity::new(&id, task, place as i32).with_duration(taking(self.processing_time));
        activity.resumable = self.resumable;
        activity.release_time = self.release_time.map(sec_to_ms);
        activity.calendar = self.calendar.as_ref().map(|c| c.calendar(&id));
        for (resource, &seconds) in &self.resource_times {
            if self.resource_speeds.contains_key(resource) {
                return Err(WireError::new(
                    Code::InvalidOption,
                    format!("Operation '{id}' gives both a time and a speed on '{resource}'"),
                    json!({ "parameter": "resource_speeds", "activity": id }),
                ));
            }
            activity = activity.with_duration_on(resource, taking(seconds));
        }
        for (resource, &speed) in &self.resource_speeds {
            activity = activity.with_speed_on(resource, speed);
        }
        for (k, requirement) in self.requires.iter().enumerate() {
            activity =
                activity.with_requirement(requirement.requirement(&format!("{at}.requires[{k}]"))?);
        }
        for p in &self.predecessors {
            activity = match sec_to_ms(p.min_lag) {
                0 => activity.with_predecessor(&p.operation),
                lag => activity.with_predecessor_lag(&p.operation, lag),
            };
        }
        if let Some(overlap) = &self.overlap {
            activity = activity.with_overlap(
                crate::models::Overlap::new(overlap.start_after)
                    .with_finish_after(sec_to_ms(overlap.finish_after)),
            );
        }
        if let Some(split) = &self.split {
            let most = int(&format!("{at}.split.max_parts"), split.max_parts)?;
            activity = activity.with_split(
                Split::new(most)
                    .with_min_part(sec_to_ms(split.min_part))
                    .with_part_overhead(sec_to_ms(split.part_overhead)),
            );
        }
        Ok(activity)
    }

    /// The most time it can add to a schedule, whatever it runs on.
    fn reach(&self) -> f64 {
        let slowest = self
            .resource_speeds
            .values()
            .map(|speed| (self.processing_time / speed).abs())
            .filter(|time| time.is_finite())
            .chain(self.resource_times.values().map(|time| time.abs()))
            .fold(self.processing_time.abs(), f64::max);
        let lags = self.predecessors.iter().map(|p| p.min_lag.abs());
        let overlap = self.overlap.as_ref().map_or(0.0, |o| o.finish_after.abs());
        let parts = self.split.as_ref().map_or(0.0, |s| {
            (s.max_parts as f64).abs() * (s.part_overhead.abs() + self.setup_time.abs())
        });
        let once = self.setup_time.abs() + slowest + self.teardown_time.abs();
        once + lags.fold(0.0, f64::max) + overlap + parts
    }
}

impl RequirementInput {
    fn requirement(&self, at: &str) -> Result<ResourceRequirement, WireError> {
        let of_type = self.resource_type.as_deref().unwrap_or_default();
        if of_type.is_empty() && self.candidates.is_empty() {
            return Err(WireError::new(
                Code::EmptyInput,
                format!("{at} names neither a type nor candidates"),
                json!({ "parameter": format!("{at}.candidates") }),
            ));
        }
        let quantity = whole_in(&format!("{at}.quantity"), self.quantity, 1, i32::MAX.into())?;
        let mut requirement = ResourceRequirement::new(of_type)
            .with_candidates(self.candidates.clone())
            .with_quantity(quantity)
            .with_usage(int(&format!("{at}.usage"), self.usage)?);
        requirement.required_skills = self.skills.clone();
        Ok(requirement)
    }
}

impl ResourceInput {
    fn resource(&self, at: &str) -> Result<Resource, WireError> {
        let mut resource = Resource::new(&self.id, &self.resource_type)
            .with_capacity(int(&format!("{at}.capacity"), self.capacity)?);
        resource.skills = self.skills.clone();
        resource.companions = self.companions.clone();
        resource.calendar = self.calendar.as_ref().map(|c| c.calendar(&self.id));
        resource.transport_ms = self
            .transport_times
            .iter()
            .map(|(to, &seconds)| (to.clone(), sec_to_ms(seconds)))
            .collect();
        let loads = self.loads.as_ref().map(|l| l.loads(&format!("{at}.loads")));
        resource.loads = loads.transpose()?;
        Ok(resource)
    }
}

impl TasksInput {
    /// The checked problem and the changeovers of its resources.
    fn problem(&self) -> Result<(Problem, TransitionMatrixCollection), WireError> {
        refuse_time_span(self.reach())?;
        let mut tasks = Vec::with_capacity(self.tasks.len());
        for (i, t) in self.tasks.iter().enumerate() {
            let mut task = Task::new(&t.id)
                .with_category(&t.category)
                .with_weight(t.weight)
                .with_priority(int(&format!("tasks[{i}].priority"), t.priority)?);
            task.deadline = t.due_date.map(sec_to_ms);
            task.release_time = t.release_time.map(sec_to_ms);
            for (k, operation) in t.operations.iter().enumerate() {
                let at = format!("tasks[{i}].operations[{k}]");
                task = task.with_activity(operation.activity(&t.id, k, &at)?);
            }
            tasks.push(task);
        }
        let mut resources = Vec::with_capacity(self.resources.len());
        let mut changeovers = TransitionMatrixCollection::new();
        for (i, r) in self.resources.iter().enumerate() {
            resources.push(r.resource(&format!("resources[{i}]"))?);
            if let Some(changeover) = &r.changeover {
                changeovers.add(changeover.matrix(&r.id)?);
            }
        }
        Ok((Problem::new(tasks, resources)?, changeovers))
    }

    /// The most the times of the request can add up to.
    fn reach(&self) -> f64 {
        let operations = || self.tasks.iter().flat_map(|t| &t.operations);
        let work: f64 = operations().map(OperationInput::reach).sum();
        let moments = self
            .tasks
            .iter()
            .flat_map(|t| [t.due_date, t.release_time])
            .chain(operations().map(|o| o.release_time))
            .flatten()
            .chain([self.start_time]);
        let calendars = operations()
            .filter_map(|o| o.calendar.as_ref())
            .chain(self.resources.iter().filter_map(|r| r.calendar.as_ref()))
            .map(CalendarInput::reach);
        let latest = moments.chain(calendars).map(f64::abs).fold(0.0, f64::max);
        let between = self.resources.iter().map(|r| {
            let moving = r.transport_times.values().map(|t| t.abs());
            let waiting = r.loads.as_ref().and_then(|l| l.max_wait);
            moving.fold(0.0, f64::max)
                + r.changeover.as_ref().map_or(0.0, ChangeoverInput::longest)
                + waiting.unwrap_or(0.0).abs()
        });
        // A split operation changes over, moves and waits once a part.
        let pieces: f64 = operations()
            .map(|o| o.split.as_ref().map_or(1.0, |s| (s.max_parts as f64).abs()))
            .sum();
        work + latest + between.fold(0.0, f64::max) * pieces
    }
}

// ── schedule_tasks ──────────────────────────────────────────────────────────

/// The whole of `schedule_tasks` past the JS boundary.
pub(super) fn schedule(input: &TasksInput) -> Result<TasksOutput, WireError> {
    let engine = build_engine(&input.rule, input.atc_k, "")?;
    let search = input.search.as_ref().map(brkga_config).transpose()?;
    let (problem, changeovers) = input.problem()?;
    let start_ms = sec_to_ms(input.start_time);
    let scheduler = SimpleScheduler::new()
        .with_rule_engine(engine)
        .with_transition_matrices(changeovers);
    let (schedule, search) = match (search, &input.search) {
        (Some(config), Some(asked)) => {
            let found = DispatchSearch::new(scheduler, config)
                .with_tardiness_weight(asked.tardiness_weight)
                .search(&problem, start_ms)
                .map_err(|e| settings_refused("search", e))?;
            let loads = found.loads.iter().map(|(id, loads)| {
                let chosen = LoadsOutput {
                    same_category: loads.same_category,
                    min_load: loads.min_load,
                    max_load: loads.max_load,
                    max_wait: loads.max_wait_ms.map(ms_to_sec),
                };
                (id.clone(), chosen)
            });
            let output = TasksSearchOutput {
                cost: found.cost / 1_000.0,
                dispatching_cost: found.dispatching_cost / 1_000.0,
                generations: found.generations,
                stop_reason: found.stop_reason,
                loads: loads.collect(),
            };
            (found.schedule, Some(output))
        }
        _ => (scheduler.schedule(&problem, start_ms), None),
    };
    Ok(answer(&problem, &schedule, start_ms, search))
}

fn answer(
    problem: &Problem,
    schedule: &Schedule,
    start_ms: i64,
    search: Option<TasksSearchOutput>,
) -> TasksOutput {
    let placed: HashSet<&str> = schedule
        .assignments
        .iter()
        .map(|a| a.activity_id.as_str())
        .chain(schedule.time_only.iter().map(|w| w.activity_id.as_str()))
        .collect();
    let mut unplaced = Vec::new();
    let mut total_ms = 0;
    let completions = schedule.index();
    let tasks = problem
        .tasks()
        .iter()
        .map(|task| {
            let before = unplaced.len();
            let left_out = task.activities.iter().map(|a| &a.id);
            unplaced.extend(left_out.filter(|id| !placed.contains(id.as_str())).cloned());
            let completion = match unplaced.len() == before {
                true => completions.task_completion_time(&task.id),
                false => None,
            };
            let tardiness_ms = completion.map_or(0, |end| task.tardiness_ms(end));
            total_ms += tardiness_ms;
            TaskResult {
                id: task.id.clone(),
                completion: completion.map(ms_to_sec),
                tardiness: ms_to_sec(tardiness_ms),
            }
        })
        .collect();
    let ends = schedule.assignments.iter().map(|a| a.end_ms);
    let latest = ends
        .chain(schedule.time_only.iter().map(|w| w.end_ms))
        .max();
    TasksOutput {
        schedule: schedule.assignments.iter().map(on_the_wire).collect(),
        waits: schedule
            .time_only
            .iter()
            .map(|w| TaskWait {
                task_id: w.task_id.clone(),
                operation_id: w.activity_id.clone(),
                start: ms_to_sec(w.start_ms),
                end: ms_to_sec(w.end_ms),
            })
            .collect(),
        tasks,
        unplaced,
        makespan: ms_to_sec(latest.unwrap_or(start_ms)),
        total_tardiness: ms_to_sec(total_ms),
        search,
    }
}

fn on_the_wire(a: &Assignment) -> TaskAssignment {
    TaskAssignment {
        task_id: a.task_id.clone(),
        operation_id: a.activity_id.clone(),
        resource: a.resource_id.clone(),
        start: ms_to_sec(a.start_ms),
        end: ms_to_sec(a.end_ms),
        setup: ms_to_sec(a.setup_ms),
        part: a.part.map(|p| TaskPart {
            index: p.index.into(),
            processing_time: ms_to_sec(p.work_ms),
        }),
    }
}

// ── check_tasks ─────────────────────────────────────────────────────────────

/// The whole of `check_tasks` past the JS boundary.
pub(super) fn check(input: &TasksCheckInput) -> Result<TasksCheckOutput, WireError> {
    let (problem, changeovers) = input.problem.problem()?;
    let known: HashSet<(&str, &str)> = problem
        .tasks()
        .iter()
        .flat_map(|t| t.activities.iter().map(|a| (t.id.as_str(), a.id.as_str())))
        .collect();
    let mut violations = Vec::new();
    let mut is_known = |task: &str, operation: &str| {
        let found = known.contains(&(task, operation));
        if !found {
            violations.push(ScheduleViolation::UnknownActivity {
                entity: operation.to_string(),
                message: format!("task '{task}' has no operation '{operation}' in the problem"),
            });
        }
        found
    };

    let mut schedule = Schedule::new();
    for (i, a) in input.solution.schedule.iter().enumerate() {
        if !is_known(&a.task_id, &a.operation_id) {
            continue;
        }
        let mut assignment = Assignment::new(
            &a.operation_id,
            &a.task_id,
            &a.resource,
            sec_to_ms(a.start),
            sec_to_ms(a.end),
        )
        .with_setup(sec_to_ms(a.setup));
        if let Some(part) = &a.part {
            assignment.part = Some(Part {
                index: int(&format!("solution.schedule[{i}].part.index"), part.index)?,
                work_ms: sec_to_ms(part.processing_time),
            });
        }
        schedule.assignments.push(assignment);
    }
    for w in &input.solution.waits {
        if is_known(&w.task_id, &w.operation_id) {
            let (start, end) = (sec_to_ms(w.start), sec_to_ms(w.end));
            let span = TimeOnlySpan::new(&w.operation_id, &w.task_id, start, end);
            schedule.time_only.push(span);
        }
    }

    let model = FeasibilityInput {
        tasks: problem.tasks(),
        resources: problem.resources(),
        constraints: &[],
    };
    let found = check_schedule(&schedule, &model)
        .into_iter()
        .chain(check_changeovers(&schedule, &model, &changeovers));
    violations.extend(found.map(ScheduleViolation::of));

    let spans = input.solution.schedule.iter().map(|a| a.end);
    let latest = spans
        .chain(input.solution.waits.iter().map(|w| w.end))
        .reduce(f64::max);
    if let Some(reported) = input.solution.makespan {
        let actual = latest.unwrap_or(input.problem.start_time);
        if sec_to_ms(reported) != sec_to_ms(actual) {
            violations.push(ScheduleViolation::MakespanMismatch { reported, actual });
        }
    }
    Ok(TasksCheckOutput {
        feasible: violations.is_empty(),
        violations,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn read<T: serde::de::DeserializeOwned>(request: Value) -> T {
        serde_json::from_value(request).expect("a request of the declared shape")
    }

    fn solve(request: &Value) -> Value {
        let output = schedule(&read(request.clone())).expect("a valid request");
        serde_json::to_value(output).expect("serializes")
    }

    fn refused(request: Value) -> Value {
        let error = schedule(&read(request)).expect_err("a refusal");
        error.fields
    }

    /// The codes of what a schedule breaks.
    fn broken(problem: &Value, answer: &Value) -> Vec<String> {
        let solution = json!({
            "schedule": answer["schedule"], "waits": answer["waits"], "makespan": answer["makespan"],
        });
        let input = read(json!({ "problem": problem, "solution": solution }));
        let checked = check(&input).expect("a valid request");
        assert_eq!(checked.feasible, checked.violations.is_empty());
        let codes = checked.violations.iter().map(|v| {
            let value = serde_json::to_value(v).expect("serializes");
            value["code"].as_str().expect("tagged").to_string()
        });
        codes.collect()
    }

    /// Two colours on one painter with a shift that ends at 100 and one from 200.
    fn painter() -> Value {
        json!({
            "tasks": [
                { "id": "A", "category": "red", "operations": [{ "processing_time": 40, "requires": [{ "type": "Painter" }] }] },
                { "id": "B", "category": "blue", "operations": [{ "processing_time": 40, "requires": [{ "type": "Painter" }] }] },
                { "id": "C", "category": "red", "operations": [{ "processing_time": 40, "requires": [{ "type": "Painter" }] }] },
            ],
            "resources": [{
                "id": "P1", "type": "Painter",
                "calendar": { "time_windows": [{ "start": 0, "end": 100 }, { "start": 200, "end": 400 }] },
                "changeover": { "default_time": 30, "initial_time": 5, "times": [{ "from": "blue", "to": "red", "time": 10 }] },
            }],
            "rule": "FCFS",
        })
    }

    #[test]
    fn shifts_and_changeovers_are_kept_and_searched() {
        let problem = painter();
        let plan = solve(&problem);
        // 5 + 40; red to blue takes 30 and would end at 115, so it waits for the next shift.
        let rows: Vec<(Value, Value, Value, Value)> = plan["schedule"]
            .as_array()
            .expect("rows")
            .iter()
            .map(|r| {
                (
                    r["operation_id"].clone(),
                    r["start"].clone(),
                    r["end"].clone(),
                    r["setup"].clone(),
                )
            })
            .collect();
        let row = |id: &str, start: f64, end: f64, setup: f64| {
            (json!(id), json!(start), json!(end), json!(setup))
        };
        assert_eq!(rows[0], row("A_1", 0.0, 45.0, 5.0));
        assert!(broken(&problem, &plan).is_empty());
        assert!(plan.get("search").is_none());

        let mut searched = problem.clone();
        searched["search"] = json!({ "seed": 1 });
        let found = solve(&searched);
        // Blue first (5 + 40), since blue to red takes 10; a red ends the shift at 95 and the
        // other begins the next.
        assert_eq!(found["makespan"], json!(240.0));
        assert_eq!(found["search"]["cost"], json!(240.0));
        assert!(broken(&searched, &found).is_empty());
        assert_eq!(solve(&searched), found);

        // The red after blue without its changeover.
        let mut short = found.clone();
        let mut rows = short["schedule"].as_array_mut().expect("rows").iter_mut();
        let red = rows.find(|r| r["setup"] == 10.0).expect("a changeover");
        red["setup"] = json!(0.0);
        red["end"] = json!(85.0);
        assert_eq!(broken(&searched, &short), ["setup_too_short"]);
    }

    /// Times stay on the request's clock, in the makespan and the cost too.
    #[test]
    fn nothing_starts_before_the_start() {
        let mut problem = painter();
        problem["start_time"] = json!(200);
        problem["search"] = json!({ "seed": 1 });
        let found = solve(&problem);
        assert_eq!(found["makespan"], json!(335.0));
        assert_eq!(found["search"]["cost"], json!(335.0));
    }

    #[test]
    fn what_has_no_place_is_named() {
        let mut problem = painter();
        problem["tasks"][1]["operations"][0]["processing_time"] = json!(500);
        problem["tasks"][1]["due_date"] = json!(10);
        let plan = solve(&problem);
        assert_eq!(plan["unplaced"], json!(["B_1"]));
        assert_eq!(plan["tasks"][1], json!({ "id": "B", "tardiness": 0.0 }));
        assert_eq!(broken(&problem, &plan), ["requirement_unfilled"]);

        let nothing = solve(&json!({ "tasks": [], "resources": [], "search": {} }));
        assert_eq!(
            (&nothing["makespan"], &nothing["schedule"]),
            (&json!(0.0), &json!([]))
        );
    }

    #[test]
    fn a_refusal_says_where() {
        let with = |edit: &dyn Fn(&mut Value)| {
            let mut problem = painter();
            edit(&mut problem);
            refused(problem)
        };
        let of = |fields: &Value, keys: &[&str]| -> Vec<Value> {
            keys.iter().map(|k| fields[*k].clone()).collect()
        };
        let op =
            |p: &mut Value, key: &str, value: Value| p["tasks"][0]["operations"][0][key] = value;
        let p1 = |p: &mut Value, key: &str, value: Value| p["resources"][0][key] = value;

        let e = with(&|p| {
            p1(
                p,
                "changeover",
                json!({ "times": [{ "from": "a", "to": "b", "time": -1 }] }),
            )
        });
        assert_eq!(
            of(&e, &["code", "parameter", "resource", "min", "got"]),
            [
                json!("parameter_out_of_range"),
                json!("changeover.times"),
                json!("P1"),
                json!(0.0),
                json!(-1.0)
            ]
        );
        let twice = json!({ "from": "a", "to": "b", "time": 1 });
        let e = with(&|p| p1(p, "changeover", json!({ "times": [twice, twice] })));
        assert_eq!(
            of(&e, &["code", "entity", "id", "second"]),
            [
                json!("duplicate_id"),
                json!("changeover"),
                json!("a->b"),
                json!(1)
            ]
        );
        let e = with(&|p| op(p, "requires", json!([{}])));
        assert_eq!(
            of(&e, &["code", "parameter"]),
            [
                json!("empty_input"),
                json!("tasks[0].operations[0].requires[0].candidates")
            ]
        );
        let e = with(&|p| {
            op(
                p,
                "requires",
                json!([{ "type": "Painter", "quantity": -1 }]),
            )
        });
        assert_eq!(
            of(&e, &["parameter", "min", "got"]),
            [
                json!("tasks[0].operations[0].requires[0].quantity"),
                json!(1.0),
                json!(-1.0)
            ]
        );
        let e = with(&|p| op(p, "requires", json!([{ "candidates": ["P9"] }])));
        assert_eq!(
            of(&e, &["code", "activity", "resource"]),
            [
                json!("invalid_resource_reference"),
                json!("A_1"),
                json!("P9")
            ]
        );
        let e = with(&|p| {
            p1(p, "capacity", json!(3));
            p1(p, "loads", json!({ "max_wait": -2, "max_load": 9 }));
        });
        assert_eq!(
            of(&e, &["code", "parameter", "got"]),
            [
                json!("parameter_out_of_range"),
                json!("loads.max_wait"),
                json!(-2.0)
            ]
        );
        assert_eq!(e["errors"][1]["parameter"], "loads.max_load");
        let e = with(&|p| op(p, "split", json!({ "max_parts": 2, "min_part": -3 })));
        assert_eq!(
            of(&e, &["parameter", "got"]),
            [json!("split.min_part"), json!(-3.0)]
        );
        let e = with(&|p| {
            p1(
                p,
                "calendar",
                json!({ "blocked_periods": [{ "start": 5, "end": 1 }] }),
            )
        });
        assert_eq!(
            of(&e, &["code", "parameter", "index", "start"]),
            [
                json!("invalid_calendar_period"),
                json!("calendar.blocked_periods"),
                json!(0),
                json!(5.0)
            ]
        );
        let e = with(&|p| {
            op(p, "resource_times", json!({ "P1": 3 }));
            op(p, "resource_speeds", json!({ "P1": 2 }));
        });
        assert_eq!(
            of(&e, &["code", "parameter"]),
            [json!("invalid_option"), json!("resource_speeds")]
        );
        let e = with(&|p| p["atc_k"] = json!(1));
        assert_eq!(
            of(&e, &["code", "parameter", "rule"]),
            [json!("invalid_option"), json!("atc_k"), json!("FCFS")]
        );
        let e = with(&|p| p["search"] = json!({ "population_size": 1 }));
        assert_eq!(
            of(&e, &["parameter", "min"]),
            [json!("search.population_size"), json!(3.0)]
        );
        let e = with(&|p| {
            op(
                p,
                "predecessors",
                json!([{ "operation": "C_1", "min_lag": 1e300 }]),
            )
        });
        assert_eq!(of(&e, &["parameter"]), [json!("total_time")]);
    }

    /// With no search, and with a seeded one.
    #[test]
    fn the_same_request_gives_the_same_answer() {
        let mut problem = plant(&mut Lcg(7));
        assert_eq!(solve(&problem), solve(&problem));
        problem["search"] = json!({ "seed": 5, "population_size": 12, "max_generations": 5, "tardiness_weight": 0.3 });
        assert_eq!(solve(&problem), solve(&problem));
    }

    struct Lcg(u64);

    impl Lcg {
        fn below(&mut self, n: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) % n
        }

        fn one_in(&mut self, n: u64) -> bool {
            self.below(n) == 0
        }
    }

    /// A plant drawn at random: every setting of the request turns up in some of them.
    fn plant(rng: &mut Lcg) -> Value {
        let categories = ["red", "blue", "green"];
        let mut resources = Vec::new();
        for i in 0..2 + rng.below(2) {
            let mut r = json!({ "id": format!("M{i}"), "type": "Machine" });
            if rng.one_in(2) {
                let shifts = (0..60).map(|d| json!({ "start": d * 100, "end": d * 100 + 70 }));
                r["calendar"] = json!({ "time_windows": shifts.collect::<Vec<_>>(), "blocked_periods": [{ "start": 120, "end": 130 }] });
            }
            if rng.one_in(2) {
                r["changeover"] = json!({
                    "default_time": rng.below(12), "initial_time": rng.below(5), "initial_times": { "red": 7 },
                    "times": [{ "from": "red", "to": "blue", "time": rng.below(20) }],
                });
            }
            if rng.one_in(3) {
                r["companions"] = json!(["T0"]);
            }
            if rng.one_in(3) {
                r["transport_times"] = json!({ "O0": 6 });
            }
            resources.push(r);
        }
        resources.push(json!({ "id": "T0", "type": "Tool", "capacity": 2 }));
        resources.push(json!({
            "id": "O0", "type": "Oven", "capacity": 3,
            "loads": { "same_category": rng.one_in(2), "min_load": 1 + rng.below(3), "max_wait": 40 },
        }));
        for (i, skills) in [json!(["weld"]), json!(["weld", "paint"]), json!([])]
            .into_iter()
            .enumerate()
        {
            resources.push(json!({ "id": format!("W{i}"), "type": "Worker", "skills": skills }));
        }
        let tasks = (0..5 + rng.below(6)).map(|t| {
            let steps = 1 + rng.below(4);
            let mut operations = Vec::new();
            let mut heated = false;
            for k in 0..steps {
                let time = 5 + rng.below(40);
                let heats = rng.one_in(4);
                let mut o = json!({ "processing_time": time });
                if heats {
                    o["requires"] = json!([{ "type": "Oven" }]);
                } else if !rng.one_in(6) {
                    o["setup_time"] = json!(rng.below(4));
                    o["teardown_time"] = json!(rng.below(3));
                    o["requires"] = json!([{ "type": "Machine" }]);
                    if rng.one_in(3) {
                        let helper = json!({ "type": "Worker", "skills": ["weld"] });
                        o["requires"].as_array_mut().expect("a list").push(helper);
                    }
                    match rng.below(5) {
                        0 => o["resource_times"] = json!({ "M0": time + 3 }),
                        1 => o["resource_speeds"] = json!({ "M1": 1.5 }),
                        2 => {
                            o["split"] =
                                json!({ "max_parts": 3, "min_part": 2, "part_overhead": 1 })
                        }
                        3 => o["resumable"] = json!(true),
                        _ if k > 0 && !heated => {
                            o["overlap"] = json!({ "start_after": 0.5, "finish_after": 2 })
                        }
                        _ => {}
                    }
                }
                if k > 0 && rng.one_in(4) && o.get("overlap").is_none() {
                    o["predecessors"] =
                        json!([{ "operation": format!("J{t}_{k}"), "min_lag": rng.below(15) }]);
                }
                heated = heats;
                operations.push(o);
            }
            json!({
                "id": format!("J{t}"), "category": categories[rng.below(3) as usize],
                "release_time": rng.below(60), "operations": operations,
            })
        });
        json!({ "tasks": tasks.collect::<Vec<_>>(), "resources": resources, "rule": RULES[rng.below(13) as usize] })
    }

    /// What either way of scheduling answers keeps the problem by the checker, whose reading of
    /// a schedule is its own.
    #[test]
    fn answers_keep_problems_of_every_kind() {
        let mut rng = Lcg(2_027);
        let (mut split, mut waited) = (0, 0);
        for case in 0..150 {
            let mut problem = plant(&mut rng);
            if case % 3 == 0 {
                problem["search"] = json!({ "seed": case, "population_size": 12, "max_generations": 5, "tardiness_weight": 0.3 });
            }
            let plan = solve(&problem);
            assert_eq!(plan["unplaced"], json!([]), "case {case}");
            assert_eq!(
                broken(&problem, &plan),
                Vec::<String>::new(),
                "case {case}: {problem} {plan}"
            );
            let rows = plan["schedule"].as_array().expect("rows");
            split += usize::from(rows.iter().any(|r| r.get("part").is_some()));
            waited += usize::from(!plan["waits"].as_array().expect("waits").is_empty());
        }
        assert!(split > 20 && waited > 20, "{split} {waited}");
    }

    #[test]
    fn a_broken_schedule_is_told_by_its_codes() {
        let problem = json!({
            "tasks": [
                { "id": "A", "category": "x", "operations": [{ "processing_time": 10, "requires": [{ "type": "Oven" }] }] },
                { "id": "B", "category": "y", "operations": [{ "processing_time": 10, "requires": [{ "type": "Oven" }] }] },
                { "id": "C", "operations": [{ "processing_time": 10, "requires": [{ "candidates": ["W1", "W2"], "skills": ["weld"] }] }] },
            ],
            "resources": [
                { "id": "O1", "type": "Oven", "capacity": 2, "loads": { "same_category": true } },
                { "id": "W1", "skills": ["weld"] }, { "id": "W2" },
            ],
        });
        let row = |task: &str, on: &str, start: f64| json!({ "task_id": task, "operation_id": format!("{task}_1"), "resource": on, "start": start, "end": start + 10.0 });
        let codes = |rows: Vec<Value>| {
            broken(
                &problem,
                &json!({ "schedule": rows, "waits": [], "makespan": null }),
            )
        };
        let none = Vec::<String>::new();
        assert_eq!(
            codes(vec![
                row("A", "O1", 0.0),
                row("B", "O1", 10.0),
                row("C", "W1", 0.0)
            ]),
            none
        );
        assert_eq!(
            codes(vec![
                row("A", "O1", 0.0),
                row("B", "O1", 0.0),
                row("C", "W1", 0.0)
            ]),
            ["mixed_load"]
        );
        assert_eq!(
            codes(vec![
                row("A", "O1", 0.0),
                row("B", "O1", 5.0),
                row("C", "W1", 0.0)
            ]),
            ["joined_running_load"]
        );
        assert_eq!(
            codes(vec![
                row("A", "O1", 0.0),
                row("B", "O1", 10.0),
                row("C", "W2", 0.0)
            ]),
            ["missing_skill"]
        );
        let stranger = row("Z", "W1", 50.0);
        assert_eq!(
            codes(vec![
                row("A", "O1", 0.0),
                row("B", "O1", 10.0),
                row("C", "W1", 0.0),
                stranger
            ]),
            ["unknown_activity"]
        );
    }
}
