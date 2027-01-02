//! Input validation for scheduling problems.
//!
//! Checks structural integrity of tasks, activities, and resources
//! before scheduling. [`Problem::new`](crate::Problem::new) runs it, and the
//! solvers take only a [`Problem`](crate::Problem). Detects:
//! - Duplicate IDs
//! - Missing resource references
//! - Circular precedence dependencies (DAG validation)
//! - Empty tasks
//! - Weights that are not finite and positive
//! - Activity durations below 0 and resource capacities below 1
//! - Calendar windows and blocked periods whose start is after their end
//!
//! # Reference
//! Cormen et al. (2009), "Introduction to Algorithms", Ch. 22.4 (Topological Sort)

use crate::models::{Resource, ResourceTiming, Task};
use std::collections::{HashMap, HashSet};

/// Validation result.
pub type ValidationResult = Result<(), Vec<ValidationError>>;

/// A validation error.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidationError {
    /// Error category.
    pub kind: ValidationErrorKind,
    /// Human-readable description.
    pub message: String,
}

/// What a validation error is about, with the ids that locate it.
#[derive(Debug, Clone, PartialEq)]
pub enum ValidationErrorKind {
    /// Two entities of the same kind share an id.
    DuplicateId {
        /// Which kind of entity the id is repeated among.
        entity: Entity,
        /// The repeated id.
        id: String,
    },
    /// An activity names a candidate resource that doesn't exist.
    InvalidResourceReference {
        /// The activity naming the resource.
        activity: String,
        /// The resource id that matches no resource.
        resource: String,
    },
    /// A resource names a companion that doesn't exist, or itself.
    InvalidCompanion {
        /// The resource naming the companion.
        resource: String,
        /// The companion id.
        companion: String,
    },
    /// A resource gives a transport time to a resource that doesn't exist, or
    /// to itself ([`Resource::transport_ms`](crate::models::Resource::transport_ms)).
    InvalidTransportTarget {
        /// The resource the work moves from.
        resource: String,
        /// The id it moves to.
        to: String,
    },
    /// A transport time below 0: the next activity could start before the
    /// work arrives.
    NegativeTransport {
        /// The resource the work moves from.
        resource: String,
        /// The resource it moves to.
        to: String,
        /// The time given (ms).
        time_ms: i64,
    },
    /// Two activities of one task share a
    /// [`sequence`](crate::models::Activity::sequence): which runs first, and
    /// which step an [`Overlap`](crate::models::Overlap) refers to, would be
    /// left to the order they were listed in.
    DuplicateSequence {
        /// The task.
        task: String,
        /// The repeated sequence number.
        sequence: i32,
    },
    /// An [`Overlap`](crate::models::Overlap) on the first step of its task —
    /// there is no previous step to overlap.
    OverlapWithoutPreviousStep {
        /// The activity.
        activity: String,
    },
    /// An overlap's [`start_after`](crate::models::Overlap::start_after) is
    /// not a number in `[0, 1]`.
    OverlapShareOutOfRange {
        /// The activity.
        activity: String,
        /// The share given.
        start_after: f64,
    },
    /// An overlap's [`finish_after_ms`](crate::models::Overlap::finish_after_ms)
    /// is below 0: the step could end before the one it follows.
    NegativeOverlapLag {
        /// The activity.
        activity: String,
        /// The lag given (ms).
        finish_after_ms: i64,
    },
    /// A [`Split`](crate::models::Split) setting below its least:
    /// `max_parts` below 1, `min_part_ms` or `part_overhead_ms` below 0.
    SplitOutOfRange {
        /// The activity.
        activity: String,
        /// Which setting: `max_parts`, `min_part_ms` or `part_overhead_ms`.
        parameter: &'static str,
        /// Its least value.
        min: i64,
        /// The value given.
        got: i64,
    },
    /// The precedence graph contains a cycle.
    CyclicDependency {
        /// An activity on the cycle.
        activity: String,
    },
    /// A task has no activities.
    EmptyTask {
        /// The task.
        task: String,
    },
    /// An activity names a predecessor that doesn't exist.
    InvalidPredecessor {
        /// The activity naming the predecessor.
        activity: String,
        /// The predecessor id that matches no activity.
        predecessor: String,
    },
    /// A [time lag](crate::models::Activity::predecessor_lags) after an
    /// activity that is not one of the predecessors: nothing would wait for it.
    LagWithoutPredecessor {
        /// The activity giving the lag.
        activity: String,
        /// The id the lag is given for.
        predecessor: String,
    },
    /// A [time lag](crate::models::Activity::predecessor_lags) below 0: the
    /// activity could start before its predecessor ends.
    NegativePredecessorLag {
        /// The activity.
        activity: String,
        /// The predecessor the lag follows.
        predecessor: String,
        /// The lag given (ms).
        lag_ms: i64,
    },
    /// A task's [`weight`](crate::models::Task::weight) is not finite and
    /// `> 0`. WSPT and ATC divide by processing time and multiply by the
    /// weight, so zero, negative, or non-finite weights would rank the task
    /// silently wrong rather than fail.
    WeightOutOfRange {
        /// The task.
        task: String,
        /// The weight it carries.
        weight: f64,
    },
    /// An activity's setup, process or teardown time is below 0. A negative
    /// part would end the activity before it starts.
    NegativeDuration {
        /// The activity.
        activity: String,
        /// Its total duration (ms).
        duration_ms: i64,
    },
    /// An activity's [`ResourceTiming::Speed`]
    /// on a resource is not finite and `> 0` — the processing time is divided
    /// by it.
    SpeedOutOfRange {
        /// The activity.
        activity: String,
        /// The resource the speed is given for.
        resource: String,
        /// The speed given.
        speed: f64,
    },
    /// A requirement's [`usage`](crate::models::ResourceRequirement::usage)
    /// is below 1: the activity would take nothing of the resource it holds.
    UsageOutOfRange {
        /// The activity.
        activity: String,
        /// The usage given.
        usage: i32,
    },
    /// A resource's capacity is below 1: it could never hold an activity.
    CapacityOutOfRange {
        /// The resource.
        resource: String,
        /// The capacity it declares.
        capacity: i32,
    },
    /// How a resource's [`loads`](crate::models::Resource::loads) wait is out
    /// of range: a minimum load below 1 or above the capacity (it could never
    /// be reached), a negative longest wait, or a most load below the minimum
    /// or above the capacity.
    LoadWaitOutOfRange {
        /// The resource.
        resource: String,
        /// `"min_load"`, `"max_wait_ms"` or `"max_load"`.
        parameter: &'static str,
        /// The value it declares.
        got: i64,
        /// The least it may be.
        min: i64,
        /// The most it may be, if it has an upper end.
        max: Option<i64>,
    },
    /// A resource calendar's availability window or blocked period starts
    /// after it ends. Such a period contains no instant, so it used to be
    /// skipped without a word: a reversed window made the resource silently
    /// unavailable for that shift, a reversed blocked period silently did not
    /// block.
    ReversedCalendarPeriod {
        /// The resource whose calendar holds the period.
        resource: String,
        /// Which list the period is in.
        period: CalendarPeriod,
        /// Its position in that list.
        index: usize,
        /// Its start (ms).
        start_ms: i64,
        /// Its end (ms).
        end_ms: i64,
    },
    /// An activity calendar's ([`Activity::calendar`](crate::models::Activity::calendar))
    /// availability window or blocked period starts after it ends — as
    /// [`ReversedCalendarPeriod`](Self::ReversedCalendarPeriod) for a resource's.
    ReversedActivityCalendarPeriod {
        /// The activity whose calendar holds the period.
        activity: String,
        /// Which list the period is in.
        period: CalendarPeriod,
        /// Its position in that list.
        index: usize,
        /// Its start (ms).
        start_ms: i64,
        /// Its end (ms).
        end_ms: i64,
    },
    /// An activity that pauses, splits or overlaps the step before it could run
    /// on a resource that runs [`loads`](crate::models::Resource::loads), where
    /// everything starts together and ends together.
    NotInALoad {
        /// The activity.
        activity: String,
        /// The resource that runs loads.
        resource: String,
        /// What a load does not allow: `"resumable"`, `"split"` or `"overlap"`.
        parameter: &'static str,
    },
    /// A GA tardiness weight outside `[0, 1]` (0 = pure makespan, 1 = pure
    /// tardiness). It used to be clamped into range.
    TardinessWeightOutOfRange {
        /// The weight given.
        weight: f64,
    },
}

/// The two lists of a [`Calendar`](crate::models::Calendar).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalendarPeriod {
    /// [`Calendar::time_windows`](crate::models::Calendar::time_windows).
    TimeWindow,
    /// [`Calendar::blocked_periods`](crate::models::Calendar::blocked_periods).
    BlockedPeriod,
}

impl CalendarPeriod {
    /// The list's field name, as messages spell it.
    pub fn name(self) -> &'static str {
        match self {
            CalendarPeriod::TimeWindow => "time_windows",
            CalendarPeriod::BlockedPeriod => "blocked_periods",
        }
    }
}

/// The kinds of entity a scheduling problem identifies by id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entity {
    /// A [`Task`].
    Task,
    /// An [`Activity`](crate::models::Activity).
    Activity,
    /// A [`Resource`].
    Resource,
}

impl Entity {
    /// The entity's name in lower case, as messages and wire fields spell it.
    pub fn name(self) -> &'static str {
        match self {
            Entity::Task => "task",
            Entity::Activity => "activity",
            Entity::Resource => "resource",
        }
    }
}

impl ValidationErrorKind {
    /// A stable snake_case name for the reason, for callers that branch on it
    /// across a wire (`duplicate_id`, `invalid_resource_reference`, ...).
    pub fn code(&self) -> &'static str {
        match self {
            ValidationErrorKind::DuplicateId { .. }
            | ValidationErrorKind::DuplicateSequence { .. } => "duplicate_id",
            ValidationErrorKind::OverlapWithoutPreviousStep { .. }
            | ValidationErrorKind::NotInALoad { .. }
            | ValidationErrorKind::LagWithoutPredecessor { .. } => "invalid_option",
            ValidationErrorKind::InvalidResourceReference { .. }
            | ValidationErrorKind::InvalidCompanion { .. }
            | ValidationErrorKind::InvalidTransportTarget { .. } => "invalid_resource_reference",
            ValidationErrorKind::CyclicDependency { .. } => "cyclic_dependency",
            // The shared reason: a list with nothing in it -- `parameter` names it.
            ValidationErrorKind::EmptyTask { .. } => "empty_input",
            ValidationErrorKind::InvalidPredecessor { .. } => "invalid_predecessor",
            ValidationErrorKind::ReversedCalendarPeriod { .. }
            | ValidationErrorKind::ReversedActivityCalendarPeriod { .. } => {
                "invalid_calendar_period"
            }
            ValidationErrorKind::WeightOutOfRange { .. }
            | ValidationErrorKind::NegativeDuration { .. }
            | ValidationErrorKind::SpeedOutOfRange { .. }
            | ValidationErrorKind::CapacityOutOfRange { .. }
            | ValidationErrorKind::LoadWaitOutOfRange { .. }
            | ValidationErrorKind::UsageOutOfRange { .. }
            | ValidationErrorKind::NegativeTransport { .. }
            | ValidationErrorKind::OverlapShareOutOfRange { .. }
            | ValidationErrorKind::NegativeOverlapLag { .. }
            | ValidationErrorKind::NegativePredecessorLag { .. }
            | ValidationErrorKind::SplitOutOfRange { .. }
            | ValidationErrorKind::TardinessWeightOutOfRange { .. } => "parameter_out_of_range",
        }
    }
}

impl ValidationError {
    pub(crate) fn new(kind: ValidationErrorKind) -> Self {
        let message = match &kind {
            ValidationErrorKind::DuplicateId { entity, id } => {
                format!("Duplicate {} ID: {id}", entity.name())
            }
            ValidationErrorKind::InvalidResourceReference { activity, resource } => {
                format!("Activity '{activity}' references unknown resource '{resource}'")
            }
            ValidationErrorKind::InvalidCompanion {
                resource,
                companion,
            } => {
                if resource == companion {
                    format!("Resource '{resource}' names itself as a companion")
                } else {
                    format!("Resource '{resource}' names unknown companion '{companion}'")
                }
            }
            ValidationErrorKind::InvalidTransportTarget { resource, to } => {
                if resource == to {
                    format!("Resource '{resource}' gives a transport time to itself")
                } else {
                    format!("Resource '{resource}' gives a transport time to unknown resource '{to}'")
                }
            }
            ValidationErrorKind::UsageOutOfRange { activity, usage } => format!(
                "Activity '{activity}' takes usage {usage} of a resource; a usage must be at least 1"
            ),
            ValidationErrorKind::NegativeTransport {
                resource,
                to,
                time_ms,
            } => format!(
                "Resource '{resource}' gives transport time {time_ms} ms to '{to}'; a transport time must be >= 0"
            ),
            ValidationErrorKind::DuplicateSequence { task, sequence } => {
                format!("Task '{task}' has two activities with sequence {sequence}")
            }
            ValidationErrorKind::OverlapWithoutPreviousStep { activity } => format!(
                "Activity '{activity}' overlaps the previous step of its task, but it is the first step"
            ),
            ValidationErrorKind::NotInALoad {
                activity,
                resource,
                parameter,
            } => match *parameter {
                "overlap" => format!(
                    "Activity '{activity}' overlaps the previous step, and one of the two may run on '{resource}', which runs loads: a load starts once all its work is there and gives it back when it ends"
                ),
                _ => format!(
                    "Activity '{activity}' sets {parameter} and may run on '{resource}', which runs loads: a load runs through, each activity in one piece"
                ),
            },
            ValidationErrorKind::OverlapShareOutOfRange {
                activity,
                start_after,
            } => format!(
                "Activity '{activity}' starts after {start_after} of the previous step; the share must be in [0, 1]"
            ),
            ValidationErrorKind::NegativeOverlapLag {
                activity,
                finish_after_ms,
            } => format!(
                "Activity '{activity}' ends {finish_after_ms} ms after the previous step; the lag must be >= 0"
            ),
            ValidationErrorKind::SplitOutOfRange {
                activity,
                parameter,
                min,
                got,
            } => format!("Activity '{activity}' splits with {parameter} {got}; it must be >= {min}"),
            ValidationErrorKind::CyclicDependency { activity } => {
                format!("Circular dependency detected involving activity '{activity}'")
            }
            ValidationErrorKind::EmptyTask { task } => format!("Task '{task}' has no activities"),
            ValidationErrorKind::InvalidPredecessor {
                activity,
                predecessor,
            } => format!("Activity '{activity}' references unknown predecessor '{predecessor}'"),
            ValidationErrorKind::LagWithoutPredecessor {
                activity,
                predecessor,
            } => format!(
                "Activity '{activity}' has a time lag after '{predecessor}', which is not one of its predecessors"
            ),
            ValidationErrorKind::NegativePredecessorLag {
                activity,
                predecessor,
                lag_ms,
            } => format!(
                "Activity '{activity}' starts {lag_ms} ms after '{predecessor}' ends; the lag must be >= 0"
            ),
            ValidationErrorKind::WeightOutOfRange { task, weight } => format!(
                "Task '{task}' has weight {weight}; a weight must be finite and greater than 0"
            ),
            ValidationErrorKind::NegativeDuration {
                activity,
                duration_ms,
            } => format!(
                "Activity '{activity}' has a negative duration part (total {duration_ms} ms); \
                 setup, process and teardown must each be >= 0"
            ),
            ValidationErrorKind::SpeedOutOfRange {
                activity,
                resource,
                speed,
            } => format!(
                "Activity '{activity}' has speed {speed} on resource '{resource}'; a speed must be finite and greater than 0"
            ),
            ValidationErrorKind::CapacityOutOfRange { resource, capacity } => format!(
                "Resource '{resource}' has capacity {capacity}; a capacity must be at least 1"
            ),
            ValidationErrorKind::LoadWaitOutOfRange {
                resource,
                parameter,
                got,
                min,
                max,
            } => match max {
                Some(max) => format!(
                    "Resource '{resource}' has loads.{parameter} {got}; it must be from {min} to {max}"
                ),
                None => format!(
                    "Resource '{resource}' has loads.{parameter} {got}; it must be at least {min}"
                ),
            },
            ValidationErrorKind::ReversedCalendarPeriod {
                resource,
                period,
                index,
                start_ms,
                end_ms,
            } => format!(
                "Resource '{resource}' calendar {}[{index}] starts at {start_ms} ms, after its end at {end_ms} ms",
                period.name()
            ),
            ValidationErrorKind::ReversedActivityCalendarPeriod {
                activity,
                period,
                index,
                start_ms,
                end_ms,
            } => format!(
                "Activity '{activity}' calendar {}[{index}] starts at {start_ms} ms, after its end at {end_ms} ms",
                period.name()
            ),
            ValidationErrorKind::TardinessWeightOutOfRange { weight } => format!(
                "tardiness weight {weight} must be a number in [0, 1] (0 = pure makespan, 1 = pure tardiness)"
            ),
        };
        Self { kind, message }
    }
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ValidationError {}

/// The periods of `calendar` that start after they end, by list and position.
fn reversed_periods(
    calendar: &crate::models::Calendar,
) -> impl Iterator<Item = (CalendarPeriod, usize, &crate::models::TimeWindow)> {
    [
        (CalendarPeriod::TimeWindow, &calendar.time_windows),
        (CalendarPeriod::BlockedPeriod, &calendar.blocked_periods),
    ]
    .into_iter()
    .flat_map(|(period, list)| {
        list.iter()
            .enumerate()
            .filter(|(_, w)| w.start_ms > w.end_ms)
            .map(move |(index, w)| (period, index, w))
    })
}

/// Validates the input data for a scheduling problem.
///
/// Checks:
/// 1. No duplicate task IDs
/// 2. No duplicate activity IDs (across all tasks)
/// 3. No duplicate resource IDs
/// 4. All tasks have at least one activity
/// 5. All resource references in activities point to existing resources
/// 6. All predecessor references point to existing activities
/// 7. No circular precedence dependencies
/// 8. Every task's weight is finite and `> 0`
/// 9. Every activity's setup, process and teardown times are `>= 0`
/// 10. Every resource's capacity is at least 1
/// 11. Every calendar window and blocked period — a resource's or an
///     activity's — has `start_ms <= end_ms`
/// 12. Every companion names another existing resource
/// 13. Every transport time is `>= 0` and to another existing resource
/// 14. Every requirement's usage is at least 1
/// 15. No two activities of a task share a `sequence`
/// 16. Every overlap is on a step after the first, with `start_after` in
///     `[0, 1]` and `finish_after_ms >= 0`
/// 17. Every split has `max_parts >= 1`, `min_part_ms >= 0` and
///     `part_overhead_ms >= 0`
/// 18. Every predecessor lag is `>= 0` and after one of the activity's
///     predecessors
/// 19. No activity that is resumable, split or overlapping the step before it
///     could run on a resource that runs loads; nor could the step an
///     overlapping one follows
/// 20. Every `loads` has a `min_load` from 1 to the resource's capacity, a
///     `max_wait_ms >= 0` and a `max_load` from `min_load` to the capacity
///
/// # Returns
/// `Ok(())` if all checks pass, `Err(errors)` with all detected issues.
pub fn validate_input(tasks: &[Task], resources: &[Resource]) -> ValidationResult {
    let mut errors = Vec::new();

    // Collect resource IDs
    let mut resource_ids = HashSet::new();
    for r in resources {
        if r.capacity < 1 {
            errors.push(ValidationError::new(
                ValidationErrorKind::CapacityOutOfRange {
                    resource: r.id.clone(),
                    capacity: r.capacity,
                },
            ));
        }
        if let Some(loads) = &r.loads {
            let (least, most) = (i64::from(loads.min_load), i64::from(r.capacity));
            let wait = loads.max_wait_ms.unwrap_or(0);
            let filled = loads.max_load.map_or(most, i64::from);
            let from = least.clamp(1, most.max(1));
            for (parameter, got, min, max) in [
                ("min_load", least, 1, Some(most)),
                ("max_wait_ms", wait, 0, None),
                ("max_load", filled, from, Some(most)),
            ] {
                if r.capacity >= 1 && (got < min || max.is_some_and(|max| got > max)) {
                    errors.push(ValidationError::new(
                        ValidationErrorKind::LoadWaitOutOfRange {
                            resource: r.id.clone(),
                            parameter,
                            got,
                            min,
                            max,
                        },
                    ));
                }
            }
        }
        if let Some(cal) = &r.calendar {
            for (period, index, w) in reversed_periods(cal) {
                errors.push(ValidationError::new(
                    ValidationErrorKind::ReversedCalendarPeriod {
                        resource: r.id.clone(),
                        period,
                        index,
                        start_ms: w.start_ms,
                        end_ms: w.end_ms,
                    },
                ));
            }
        }
        if !resource_ids.insert(r.id.as_str()) {
            errors.push(ValidationError::new(ValidationErrorKind::DuplicateId {
                entity: Entity::Resource,
                id: r.id.clone(),
            }));
        }
    }

    // Collect task and activity IDs
    let mut task_ids = HashSet::new();
    let mut activity_ids = HashSet::new();

    for task in tasks {
        if !task_ids.insert(task.id.as_str()) {
            errors.push(ValidationError::new(ValidationErrorKind::DuplicateId {
                entity: Entity::Task,
                id: task.id.clone(),
            }));
        }

        if !(task.weight.is_finite() && task.weight > 0.0) {
            errors.push(ValidationError::new(
                ValidationErrorKind::WeightOutOfRange {
                    task: task.id.clone(),
                    weight: task.weight,
                },
            ));
        }

        if task.activities.is_empty() {
            errors.push(ValidationError::new(ValidationErrorKind::EmptyTask {
                task: task.id.clone(),
            }));
        }

        let mut sequences = HashSet::new();
        for act in &task.activities {
            if !sequences.insert(act.sequence) {
                errors.push(ValidationError::new(
                    ValidationErrorKind::DuplicateSequence {
                        task: task.id.clone(),
                        sequence: act.sequence,
                    },
                ));
            }
        }
        for act in &task.activities {
            let Some(split) = &act.split else {
                continue;
            };
            for (parameter, min, got) in [
                ("max_parts", 1, i64::from(split.max_parts)),
                ("min_part_ms", 0, split.min_part_ms),
                ("part_overhead_ms", 0, split.part_overhead_ms),
            ] {
                if got < min {
                    errors.push(ValidationError::new(ValidationErrorKind::SplitOutOfRange {
                        activity: act.id.clone(),
                        parameter,
                        min,
                        got,
                    }));
                }
            }
        }
        let first = task.activities.iter().map(|a| a.sequence).min();
        for act in &task.activities {
            let Some(overlap) = &act.overlap else {
                continue;
            };
            if Some(act.sequence) == first {
                errors.push(ValidationError::new(
                    ValidationErrorKind::OverlapWithoutPreviousStep {
                        activity: act.id.clone(),
                    },
                ));
            }
            if !(0.0..=1.0).contains(&overlap.start_after) {
                errors.push(ValidationError::new(
                    ValidationErrorKind::OverlapShareOutOfRange {
                        activity: act.id.clone(),
                        start_after: overlap.start_after,
                    },
                ));
            }
            if overlap.finish_after_ms < 0 {
                errors.push(ValidationError::new(
                    ValidationErrorKind::NegativeOverlapLag {
                        activity: act.id.clone(),
                        finish_after_ms: overlap.finish_after_ms,
                    },
                ));
            }
        }

        for act in &task.activities {
            if let Some(req) = act.resource_requirements.iter().find(|r| r.usage < 1) {
                errors.push(ValidationError::new(ValidationErrorKind::UsageOutOfRange {
                    activity: act.id.clone(),
                    usage: req.usage,
                }));
            }
            if let Some(cal) = &act.calendar {
                for (period, index, w) in reversed_periods(cal) {
                    errors.push(ValidationError::new(
                        ValidationErrorKind::ReversedActivityCalendarPeriod {
                            activity: act.id.clone(),
                            period,
                            index,
                            start_ms: w.start_ms,
                            end_ms: w.end_ms,
                        },
                    ));
                }
            }
            let d = &act.duration;
            if d.setup_ms < 0 || d.process_ms < 0 || d.teardown_ms < 0 {
                errors.push(ValidationError::new(
                    ValidationErrorKind::NegativeDuration {
                        activity: act.id.clone(),
                        duration_ms: d.total_ms(),
                    },
                ));
            }
            if !activity_ids.insert(act.id.as_str()) {
                errors.push(ValidationError::new(ValidationErrorKind::DuplicateId {
                    entity: Entity::Activity,
                    id: act.id.clone(),
                }));
            }
        }
    }

    // Companions name other existing resources
    for r in resources {
        for c in &r.companions {
            if c == &r.id || !resource_ids.contains(c.as_str()) {
                errors.push(ValidationError::new(
                    ValidationErrorKind::InvalidCompanion {
                        resource: r.id.clone(),
                        companion: c.clone(),
                    },
                ));
            }
        }
    }

    // Transport times go to other existing resources and are not negative
    for r in resources {
        for (to, &time_ms) in &r.transport_ms {
            if to == &r.id || !resource_ids.contains(to.as_str()) {
                errors.push(ValidationError::new(
                    ValidationErrorKind::InvalidTransportTarget {
                        resource: r.id.clone(),
                        to: to.clone(),
                    },
                ));
            }
            if time_ms < 0 {
                errors.push(ValidationError::new(
                    ValidationErrorKind::NegativeTransport {
                        resource: r.id.clone(),
                        to: to.clone(),
                        time_ms,
                    },
                ));
            }
        }
    }

    // Check resource references
    for task in tasks {
        for act in &task.activities {
            for (resource, timing) in &act.resource_timings {
                if !resource_ids.contains(resource.as_str()) {
                    errors.push(ValidationError::new(
                        ValidationErrorKind::InvalidResourceReference {
                            activity: act.id.clone(),
                            resource: resource.clone(),
                        },
                    ));
                }
                match timing {
                    ResourceTiming::Speed(speed) if !(speed.is_finite() && *speed > 0.0) => {
                        errors.push(ValidationError::new(ValidationErrorKind::SpeedOutOfRange {
                            activity: act.id.clone(),
                            resource: resource.clone(),
                            speed: *speed,
                        }));
                    }
                    ResourceTiming::Duration(d)
                        if d.setup_ms < 0 || d.process_ms < 0 || d.teardown_ms < 0 =>
                    {
                        errors.push(ValidationError::new(
                            ValidationErrorKind::NegativeDuration {
                                activity: act.id.clone(),
                                duration_ms: d.total_ms(),
                            },
                        ));
                    }
                    _ => {}
                }
            }
            for req in &act.resource_requirements {
                for cand in &req.candidates {
                    if !resource_ids.contains(cand.as_str()) {
                        errors.push(ValidationError::new(
                            ValidationErrorKind::InvalidResourceReference {
                                activity: act.id.clone(),
                                resource: cand.clone(),
                            },
                        ));
                    }
                }
            }
        }
    }

    // What a load does not allow stays off the resources that run loads
    if resources.iter().any(|r| r.loads.is_some()) {
        let by_id: HashMap<&str, &Resource> =
            resources.iter().map(|r| (r.id.as_str(), r)).collect();
        // The first resource `act` could hold, itself or as a companion, that runs loads.
        let load_of = |act: &crate::models::Activity| -> Option<&str> {
            resources
                .iter()
                .filter(|r| act.resource_requirements.iter().any(|req| req.accepts(r)))
                .flat_map(|r| {
                    let companions = r.companions.iter().filter_map(|c| by_id.get(c.as_str()));
                    std::iter::once(r).chain(companions.copied())
                })
                .find(|r| r.loads.is_some())
                .map(|r| r.id.as_str())
        };
        for task in tasks {
            for act in &task.activities {
                let own = load_of(act);
                let previous = act.overlap.is_some().then(|| {
                    task.activities
                        .iter()
                        .filter(|a| a.sequence < act.sequence)
                        .max_by_key(|a| a.sequence)
                });
                for (parameter, resource) in [
                    ("resumable", own.filter(|_| act.resumable)),
                    ("split", own.filter(|_| act.split.is_some())),
                    (
                        "overlap",
                        previous.and_then(|step| own.or_else(|| step.and_then(load_of))),
                    ),
                ] {
                    if let Some(resource) = resource {
                        errors.push(ValidationError::new(ValidationErrorKind::NotInALoad {
                            activity: act.id.clone(),
                            resource: resource.to_string(),
                            parameter,
                        }));
                    }
                }
            }
        }
    }

    // Check predecessor references
    for task in tasks {
        for act in &task.activities {
            for (pred, &lag_ms) in &act.predecessor_lags {
                if !act.predecessors.contains(pred) {
                    errors.push(ValidationError::new(
                        ValidationErrorKind::LagWithoutPredecessor {
                            activity: act.id.clone(),
                            predecessor: pred.clone(),
                        },
                    ));
                }
                if lag_ms < 0 {
                    errors.push(ValidationError::new(
                        ValidationErrorKind::NegativePredecessorLag {
                            activity: act.id.clone(),
                            predecessor: pred.clone(),
                            lag_ms,
                        },
                    ));
                }
            }
            for pred in &act.predecessors {
                if !activity_ids.contains(pred.as_str()) {
                    errors.push(ValidationError::new(
                        ValidationErrorKind::InvalidPredecessor {
                            activity: act.id.clone(),
                            predecessor: pred.clone(),
                        },
                    ));
                }
            }
        }
    }

    // Check for cycles in precedence graph (DFS-based)
    if let Some(cycle_err) = detect_cycles(tasks) {
        errors.push(cycle_err);
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Detects cycles in the precedence graph using DFS.
///
/// The graph holds every `predecessors` edge and the order a task runs its
/// activities in (each before the next, by `sequence`): an activity waiting on a later
/// activity of its own task, or two tasks each waiting on the other's later
/// step, can never start, though no `predecessors` edges alone close a loop.
///
/// # Algorithm
/// Topological sort via DFS. If a back-edge is found (visiting a node
/// currently in the recursion stack), a cycle exists.
///
/// # Reference
/// Cormen et al. (2009), "Introduction to Algorithms", Ch. 22.4
fn detect_cycles(tasks: &[Task]) -> Option<ValidationError> {
    // Build adjacency list: activity_id → successors
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut all_ids: HashSet<&str> = HashSet::new();

    for task in tasks {
        for act in &task.activities {
            all_ids.insert(&act.id);
            for pred in &act.predecessors {
                adj.entry(pred.as_str()).or_default().push(act.id.as_str());
            }
        }
        let mut steps: Vec<&crate::models::Activity> = task.activities.iter().collect();
        steps.sort_by_key(|a| a.sequence);
        for pair in steps.windows(2) {
            adj.entry(pair[0].id.as_str())
                .or_default()
                .push(pair[1].id.as_str());
        }
    }

    // DFS cycle detection
    let mut visited = HashSet::new();
    let mut in_stack = HashSet::new();

    for &node in &all_ids {
        if !visited.contains(node) && has_cycle_dfs(node, &adj, &mut visited, &mut in_stack) {
            return Some(ValidationError::new(
                ValidationErrorKind::CyclicDependency {
                    activity: node.to_string(),
                },
            ));
        }
    }

    None
}

fn has_cycle_dfs<'a>(
    node: &'a str,
    adj: &HashMap<&'a str, Vec<&'a str>>,
    visited: &mut HashSet<&'a str>,
    in_stack: &mut HashSet<&'a str>,
) -> bool {
    visited.insert(node);
    in_stack.insert(node);

    if let Some(neighbors) = adj.get(node) {
        for &next in neighbors {
            if in_stack.contains(next) {
                return true; // Back edge → cycle
            }
            if !visited.contains(next) && has_cycle_dfs(next, adj, visited, in_stack) {
                return true;
            }
        }
    }

    in_stack.remove(node);
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Activity, ActivityDuration, Resource, ResourceRequirement, Task};

    fn sample_resources() -> Vec<Resource> {
        vec![
            Resource::new("M1", "Machine").with_name("Machine 1"),
            Resource::new("M2", "Machine").with_name("Machine 2"),
            Resource::new("W1", "Operator").with_name("Worker 1"),
        ]
    }

    fn sample_tasks() -> Vec<Task> {
        vec![
            Task::new("J1")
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
                        .with_predecessor("O1")
                        .with_requirement(
                            ResourceRequirement::new("Machine").with_candidates(vec!["M2".into()]),
                        ),
                ),
            Task::new("J2").with_activity(
                Activity::new("O3", "J2", 0)
                    .with_duration(ActivityDuration::fixed(1500))
                    .with_requirement(
                        ResourceRequirement::new("Machine").with_candidates(vec!["M1".into()]),
                    ),
            ),
        ]
    }

    #[test]
    fn test_valid_input() {
        let tasks = sample_tasks();
        let resources = sample_resources();
        assert!(validate_input(&tasks, &resources).is_ok());
    }

    #[test]
    fn test_duplicate_task_id() {
        let tasks = vec![
            Task::new("J1").with_activity(Activity::new("O1", "J1", 0).with_process_time(100)),
            Task::new("J1").with_activity(Activity::new("O2", "J1", 0).with_process_time(100)),
        ];
        let resources = sample_resources();

        let errors = validate_input(&tasks, &resources).unwrap_err();
        assert!(errors.iter().any(|e| e.kind
            == ValidationErrorKind::DuplicateId {
                entity: Entity::Task,
                id: "J1".into()
            }));
    }

    #[test]
    fn test_duplicate_resource_id() {
        let tasks = sample_tasks();
        let resources = vec![
            Resource::new("M1", "Machine"),
            Resource::new("M1", "Machine"),
        ];

        let errors = validate_input(&tasks, &resources).unwrap_err();
        assert!(errors.iter().any(|e| e.kind
            == ValidationErrorKind::DuplicateId {
                entity: Entity::Resource,
                id: "M1".into()
            }));
    }

    #[test]
    fn test_empty_task() {
        let tasks = vec![Task::new("empty")]; // No activities
        let resources = sample_resources();

        let errors = validate_input(&tasks, &resources).unwrap_err();
        assert!(errors.iter().any(|e| e.kind
            == ValidationErrorKind::EmptyTask {
                task: "empty".into()
            }));
    }

    #[test]
    fn test_invalid_resource_reference() {
        let tasks = vec![Task::new("J1").with_activity(
            Activity::new("O1", "J1", 0)
                .with_process_time(100)
                .with_requirement(
                    ResourceRequirement::new("Machine").with_candidates(vec!["NONEXISTENT".into()]),
                ),
        )];
        let resources = sample_resources();

        let errors = validate_input(&tasks, &resources).unwrap_err();
        assert!(errors.iter().any(|e| e.kind
            == ValidationErrorKind::InvalidResourceReference {
                activity: "O1".into(),
                resource: "NONEXISTENT".into()
            }));
    }

    #[test]
    fn test_invalid_predecessor() {
        let tasks = vec![Task::new("J1").with_activity(
            Activity::new("O1", "J1", 0)
                .with_process_time(100)
                .with_predecessor("NONEXISTENT"),
        )];
        let resources = sample_resources();

        let errors = validate_input(&tasks, &resources).unwrap_err();
        assert!(errors.iter().any(|e| e.kind
            == ValidationErrorKind::InvalidPredecessor {
                activity: "O1".into(),
                predecessor: "NONEXISTENT".into()
            }));
    }

    #[test]
    fn test_cyclic_dependency() {
        // O1 → O2 → O3 → O1 (cycle)
        let tasks = vec![Task::new("J1")
            .with_activity(
                Activity::new("O1", "J1", 0)
                    .with_process_time(100)
                    .with_predecessor("O3"),
            )
            .with_activity(
                Activity::new("O2", "J1", 1)
                    .with_process_time(100)
                    .with_predecessor("O1"),
            )
            .with_activity(
                Activity::new("O3", "J1", 2)
                    .with_process_time(100)
                    .with_predecessor("O2"),
            )];
        let resources = sample_resources();

        let errors = validate_input(&tasks, &resources).unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e.kind, ValidationErrorKind::CyclicDependency { .. })));
    }

    #[test]
    fn a_cycle_through_the_order_of_two_tasks_is_refused() {
        // J1: A1 then A2; J2: B1 then B2. A1 waits on B2 and B1 on A2, so
        // A1 → A2 → B1 → B2 → A1 — no predecessors edge alone closes it.
        let tasks = vec![
            Task::new("J1")
                .with_activity(
                    Activity::new("A1", "J1", 0)
                        .with_process_time(100)
                        .with_predecessor("B2"),
                )
                .with_activity(Activity::new("A2", "J1", 1).with_process_time(100)),
            Task::new("J2")
                .with_activity(
                    Activity::new("B1", "J2", 0)
                        .with_process_time(100)
                        .with_predecessor("A2"),
                )
                .with_activity(Activity::new("B2", "J2", 1).with_process_time(100)),
        ];
        let errors = validate_input(&tasks, &sample_resources()).unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e.kind, ValidationErrorKind::CyclicDependency { .. })));

        // An activity waiting on a later step of its own task.
        let tasks = vec![Task::new("J1")
            .with_activity(
                Activity::new("O1", "J1", 0)
                    .with_process_time(100)
                    .with_predecessor("O2"),
            )
            .with_activity(Activity::new("O2", "J1", 1).with_process_time(100))];
        let errors = validate_input(&tasks, &sample_resources()).unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e.kind, ValidationErrorKind::CyclicDependency { .. })));
    }

    #[test]
    fn test_no_cycle_in_chain() {
        // O1 → O2 → O3 (linear chain, no cycle)
        let tasks = vec![Task::new("J1")
            .with_activity(Activity::new("O1", "J1", 0).with_process_time(100))
            .with_activity(
                Activity::new("O2", "J1", 1)
                    .with_process_time(100)
                    .with_predecessor("O1"),
            )
            .with_activity(
                Activity::new("O3", "J1", 2)
                    .with_process_time(100)
                    .with_predecessor("O2"),
            )];
        let resources = sample_resources();

        assert!(validate_input(&tasks, &resources).is_ok());
    }

    #[test]
    fn test_multiple_errors() {
        // Empty task + invalid resource reference
        let tasks = vec![
            Task::new("empty"), // Empty task
            Task::new("J1").with_activity(
                Activity::new("O1", "J1", 0)
                    .with_process_time(100)
                    .with_requirement(
                        ResourceRequirement::new("M").with_candidates(vec!["UNKNOWN".into()]),
                    ),
            ),
        ];
        let resources = vec![];

        let errors = validate_input(&tasks, &resources).unwrap_err();
        assert!(errors.len() >= 2);
    }

    #[test]
    fn a_weight_that_is_not_finite_and_positive_is_refused() {
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let mut tasks = sample_tasks();
            tasks[0].weight = bad;
            let errors = validate_input(&tasks, &sample_resources()).unwrap_err();
            assert_eq!(errors.len(), 1, "weight {bad}");
            assert_eq!(errors[0].kind.code(), "parameter_out_of_range");
            match &errors[0].kind {
                ValidationErrorKind::WeightOutOfRange { task, weight } => {
                    assert_eq!(task, "J1");
                    assert!(weight.to_bits() == bad.to_bits());
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        let mut tasks = sample_tasks();
        tasks[0].weight = 1e-6;
        assert!(validate_input(&tasks, &sample_resources()).is_ok());
    }

    #[test]
    fn a_resource_timing_is_checked() {
        use crate::models::ActivityDuration;
        let mut tasks = sample_tasks();
        let resource = sample_resources()[0].id.clone();
        let a = tasks[0].activities[0].clone();
        tasks[0].activities[0] = a
            .with_speed_on(&resource, 0.0)
            .with_duration_on("NOPE", ActivityDuration::new(0, -5, 0));
        let errors = validate_input(&tasks, &sample_resources()).unwrap_err();
        let kinds: Vec<_> = errors.iter().map(|e| e.kind.clone()).collect();
        let id = tasks[0].activities[0].id.clone();
        assert!(kinds.contains(&ValidationErrorKind::SpeedOutOfRange {
            activity: id.clone(),
            resource,
            speed: 0.0,
        }));
        assert!(
            kinds.contains(&ValidationErrorKind::InvalidResourceReference {
                activity: id.clone(),
                resource: "NOPE".into(),
            })
        );
        assert!(kinds.contains(&ValidationErrorKind::NegativeDuration {
            activity: id,
            duration_ms: -5,
        }));
    }

    #[test]
    fn a_reversed_calendar_period_is_refused_with_its_place() {
        use crate::models::Calendar;
        let mut resources = sample_resources();
        resources[0].calendar = Some(
            Calendar::new("c")
                .with_window(0, 10)
                .with_window(50, 40)
                .with_blocked(7, 3),
        );
        let errors = validate_input(&sample_tasks(), &resources).unwrap_err();
        let kinds: Vec<_> = errors.iter().map(|e| e.kind.clone()).collect();
        assert_eq!(
            kinds,
            vec![
                ValidationErrorKind::ReversedCalendarPeriod {
                    resource: "M1".into(),
                    period: CalendarPeriod::TimeWindow,
                    index: 1,
                    start_ms: 50,
                    end_ms: 40,
                },
                ValidationErrorKind::ReversedCalendarPeriod {
                    resource: "M1".into(),
                    period: CalendarPeriod::BlockedPeriod,
                    index: 0,
                    start_ms: 7,
                    end_ms: 3,
                },
            ]
        );
        assert_eq!(errors[0].kind.code(), "invalid_calendar_period");
        assert_eq!(
            errors[0].message,
            "Resource 'M1' calendar time_windows[1] starts at 50 ms, after its end at 40 ms"
        );
        // An empty period (start == end) is not reversed.
        resources[0].calendar = Some(Calendar::new("c").with_window(5, 5));
        assert!(validate_input(&sample_tasks(), &resources).is_ok());

        // An activity's own calendar is held to the same rule.
        let mut tasks = sample_tasks();
        let activity = &mut tasks[0].activities[0];
        activity.calendar = Some(Calendar::new("own").with_blocked(9, 2));
        let id = activity.id.clone();
        let errors = validate_input(&tasks, &resources).unwrap_err();
        assert_eq!(
            errors.iter().map(|e| e.kind.clone()).collect::<Vec<_>>(),
            vec![ValidationErrorKind::ReversedActivityCalendarPeriod {
                activity: id,
                period: CalendarPeriod::BlockedPeriod,
                index: 0,
                start_ms: 9,
                end_ms: 2,
            }]
        );
        assert_eq!(errors[0].kind.code(), "invalid_calendar_period");
    }

    #[test]
    fn a_negative_duration_and_a_capacity_below_one_are_refused() {
        let mut tasks = sample_tasks();
        tasks[0].activities[0].duration = ActivityDuration::fixed(-5);
        let mut resources = sample_resources();
        resources[0].capacity = 0;
        let errors = validate_input(&tasks, &resources).unwrap_err();
        let kinds: Vec<_> = errors.iter().map(|e| e.kind.clone()).collect();
        assert!(kinds.contains(&ValidationErrorKind::CapacityOutOfRange {
            resource: "M1".into(),
            capacity: 0,
        }));
        assert!(kinds.contains(&ValidationErrorKind::NegativeDuration {
            activity: "O1".into(),
            duration_ms: -5,
        }));
        assert!(errors
            .iter()
            .all(|e| e.kind.code() == "parameter_out_of_range"));
    }

    #[test]
    fn a_transport_time_goes_to_another_known_resource_and_is_not_negative() {
        let tasks = sample_tasks();
        let codes = |resources: Vec<Resource>| -> Vec<&'static str> {
            match validate_input(&tasks, &resources) {
                Ok(()) => Vec::new(),
                Err(errors) => errors.iter().map(|e| e.kind.code()).collect(),
            }
        };
        let with = |m1: Resource| {
            let mut r = sample_resources();
            r[0] = m1;
            r
        };
        assert!(codes(with(
            Resource::new("M1", "Machine").with_transport_to("M2", 0)
        ))
        .is_empty());
        assert_eq!(
            codes(with(
                Resource::new("M1", "Machine").with_transport_to("M9", 10)
            )),
            ["invalid_resource_reference"]
        );
        assert_eq!(
            codes(with(
                Resource::new("M1", "Machine").with_transport_to("M1", 10)
            )),
            ["invalid_resource_reference"]
        );
        assert_eq!(
            codes(with(
                Resource::new("M1", "Machine").with_transport_to("M2", -1)
            )),
            ["parameter_out_of_range"]
        );
    }

    #[test]
    fn a_load_waits_for_what_it_can_hold() {
        use crate::models::Loads;
        let refused = |min_load: i32, max_wait_ms: Option<i64>| -> Vec<(&'static str, i64)> {
            let oven = Resource::new("OVEN", "Oven")
                .with_capacity(4)
                .with_loads(Loads {
                    min_load,
                    max_wait_ms,
                    ..Loads::default()
                });
            match validate_input(&[], &[oven]) {
                Ok(()) => Vec::new(),
                Err(errors) => errors
                    .into_iter()
                    .map(|e| match e.kind {
                        ValidationErrorKind::LoadWaitOutOfRange { parameter, got, .. } => {
                            (parameter, got)
                        }
                        other => panic!("{other:?}"),
                    })
                    .collect(),
            }
        };
        assert_eq!(refused(1, None), []);
        assert_eq!(refused(4, Some(0)), []);
        assert_eq!(refused(0, None), [("min_load", 0)]);
        assert_eq!(refused(5, Some(-1)), [("min_load", 5), ("max_wait_ms", -1)]);

        let up_to = |max_load: i32| {
            let oven = Resource::new("OVEN", "Oven")
                .with_capacity(4)
                .with_loads(Loads {
                    min_load: 2,
                    max_load: Some(max_load),
                    ..Loads::default()
                });
            validate_input(&[], &[oven]).is_ok()
        };
        assert_eq!([1, 2, 4, 5].map(up_to), [false, true, true, false]);
    }

    #[test]
    fn what_a_load_does_not_allow_is_refused_where_a_load_could_run_it() {
        use crate::models::{Loads, Overlap, Split};
        let oven = Resource::new("OVEN", "Oven")
            .with_capacity(4)
            .with_loads(Loads::default());
        let resources = [
            oven,
            Resource::new("SAW", "Saw"),
            Resource::new("RACK", "Rack").with_companion("OVEN"),
        ];
        let step = |id: &str, sequence: i32, kind: &str| {
            Activity::new(id, "J", sequence)
                .with_process_time(100)
                .with_requirement(ResourceRequirement::new(kind))
        };
        let refused = |steps: Vec<Activity>| -> Vec<(String, String, &'static str)> {
            let task = steps
                .into_iter()
                .fold(Task::new("J"), |task, step| task.with_activity(step));
            match validate_input(&[task], &resources) {
                Ok(()) => Vec::new(),
                Err(errors) => errors
                    .into_iter()
                    .map(|e| match e.kind {
                        ValidationErrorKind::NotInALoad {
                            activity,
                            resource,
                            parameter,
                        } => (activity, resource, parameter),
                        other => panic!("{other:?}"),
                    })
                    .collect(),
            }
        };
        let of =
            |activity: &str, parameter| vec![(activity.to_string(), "OVEN".to_string(), parameter)];
        let pausing = |mut a: Activity| {
            a.resumable = true;
            a
        };
        let split = |mut a: Activity| {
            a.split = Some(Split {
                max_parts: 2,
                min_part_ms: 0,
                part_overhead_ms: 0,
            });
            a
        };
        let overlapping = |mut a: Activity| {
            a.overlap = Some(Overlap {
                start_after: 0.5,
                finish_after_ms: 0,
            });
            a
        };

        assert_eq!(refused(vec![step("A", 0, "Oven"), step("B", 1, "Saw")]), []);
        assert_eq!(
            refused(vec![pausing(step("A", 0, "Oven"))]),
            of("A", "resumable")
        );
        assert_eq!(
            refused(vec![pausing(step("A", 0, "Rack"))]),
            of("A", "resumable")
        );
        assert_eq!(refused(vec![split(step("A", 0, "Oven"))]), of("A", "split"));
        // Neither into a load nor out of one.
        for (first, second) in [("Saw", "Oven"), ("Oven", "Saw")] {
            assert_eq!(
                refused(vec![step("A", 0, first), overlapping(step("B", 1, second))]),
                of("B", "overlap")
            );
        }
        // Away from the oven they are fine.
        assert_eq!(
            refused(vec![
                pausing(step("A", 0, "Saw")),
                overlapping(split(step("B", 1, "Saw"))),
            ]),
            []
        );
    }

    #[test]
    fn a_usage_is_at_least_one() {
        let task = |usage: i32| {
            Task::new("J1").with_activity(
                Activity::new("O1", "J1", 0)
                    .with_process_time(1)
                    .with_requirement(ResourceRequirement::new("Machine").with_usage(usage)),
            )
        };
        assert!(validate_input(&[task(1)], &sample_resources()).is_ok());
        let errors = validate_input(&[task(0)], &sample_resources()).expect_err("refused");
        assert_eq!(
            errors[0].kind,
            ValidationErrorKind::UsageOutOfRange {
                activity: "O1".into(),
                usage: 0
            }
        );
        assert_eq!(errors[0].kind.code(), "parameter_out_of_range");
    }
}
