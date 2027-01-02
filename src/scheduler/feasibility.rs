//! Post-hoc feasibility validation of produced schedules.
//!
//! Independent of any scheduler: compares a `Schedule` against the model
//! declarations (requirements, calendars, capacities, constraints) and
//! reports violations. Schedulers self-annotate their output with this
//! checker so `Schedule::is_valid()` is meaningful.
//!
//! Requirement attribution is greedy (requirements claim unclaimed
//! assigned resources in declaration order) — an approximation that is
//! exact when requirement candidate sets are disjoint, the common case.
//! A requirement claims only resources in its pool
//! ([`ResourceRequirement::is_candidate`](crate::models::ResourceRequirement::is_candidate): listed in `candidates`, or of its
//! `resource_type` when none are listed), so a resource of another type
//! leaves the requirement unfilled. A claimed resource that lacks a required
//! skill is reported as a skill mismatch -- together the two checks apply
//! [`ResourceRequirement::accepts`](crate::models::ResourceRequirement::accepts), the rule the schedulers place by.
//!
//! Every assignment under a model task must name one of its activities (an
//! assignment under another task is an external booking -- a pinned job --
//! that counts only against capacity and calendars), at most once per unit its
//! requirements take, last at least its setup (as the assignment records it -- a changeover or
//! the activity's own), processing and teardown on the resources it runs on
//! ([`Activity::duration_on`](crate::models::Activity::duration_on)), and start no earlier than its
//! task's release time. An activity starts no earlier than the one before it
//! in its task ends, plus the time the work takes to move between the
//! resources they run on ([`Resource::transport_ms`]).
//!
//! A [split](crate::models::Split) activity's assignments each carry the
//! [`Part`] they belong to, and every part is judged as
//! the activity would be on its own ([`Activity::part`]) — its requirements
//! filled at once, its time on its resources, its calendars. Its parts are at
//! most `max_parts`, each a different one, doing together exactly the
//! activity's processing, each at least `min_part_ms` of it when there are
//! several. A part on an activity that is not split, or an activity placed
//! both whole and in parts, is an unknown activity.
//!
//! An activity with a calendar of its own
//! ([`Activity::calendar`](crate::models::Activity::calendar)) runs within it, on
//! top of its resources' calendars. An activity that holds no resource has one
//! [`TimeOnlySpan`](crate::models::TimeOnlySpan) in
//! [`Schedule::time_only`], at least its whole time long (resumable: that much
//! of its own working time), starting no earlier than its and its task's
//! release.
//!
//! On a resource that runs [loads](crate::models::Resource::loads), the
//! assignments with one start and one end are a load: their usages together
//! stay within its capacity, no other load runs meanwhile, and with
//! [`same_category`](crate::models::Loads::same_category) their tasks share one
//! category (an external booking has none to compare). A
//! [companion](crate::models::Resource::companions) of the resource is held
//! once by the whole load.
//!
//! [`check_schedule`] takes an assignment's recorded setup as given, and leaves
//! `Constraint::TransitionCost` unchecked. Whether the setup is the one the
//! resource's transition matrix calls for is [`check_changeovers`]'s question.
//!
//! # Reference
//! Brucker (2007), "Scheduling Algorithms", Ch. 2 — constraint taxonomy.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::models::{
    transport_between, Activity, Assignment, Constraint, Loads, Part, Resource, Schedule,
    ScheduleIndex, Task, TransitionMatrixCollection, Violation,
};

/// One piece of an activity in a schedule: the activity, or one of its parts.
type PieceKey<'a> = (&'a str, Option<i32>);

fn piece_key(a: &Assignment) -> PieceKey<'_> {
    (a.activity_id.as_str(), a.part.map(|p| p.index))
}

/// What a piece is judged as: the activity whole, or the part it is.
fn piece_of(activity: &Activity, part: Option<Part>) -> Cow<'_, Activity> {
    match part {
        Some(part) if activity.split.is_some() => Cow::Owned(activity.part(part)),
        _ => Cow::Borrowed(activity),
    }
}

/// The resources among `assigned` (one activity's) held only as a companion
/// of another of them ([`Resource::companions`]).
fn companions_among<'a>(
    assigned: &[&'a str],
    res_by_id: &HashMap<&str, &Resource>,
) -> HashSet<&'a str> {
    assigned
        .iter()
        .filter(|&&r| {
            assigned.iter().any(|&p| {
                p != r
                    && res_by_id
                        .get(p)
                        .is_some_and(|res| res.companions.iter().any(|c| c == r))
            })
        })
        .copied()
        .collect()
}

/// Model context a schedule is validated against.
pub struct FeasibilityInput<'a> {
    /// Tasks whose activities the schedule should cover.
    pub tasks: &'a [Task],
    /// Resources with calendars and capacities.
    pub resources: &'a [Resource],
    /// Additional scheduling constraints.
    pub constraints: &'a [Constraint],
}

/// Checks a schedule against the model; returns all detected violations.
pub fn check_schedule(schedule: &Schedule, input: &FeasibilityInput) -> Vec<Violation> {
    let mut v = Vec::new();
    let res_by_id: HashMap<&str, &Resource> =
        input.resources.iter().map(|r| (r.id.as_str(), r)).collect();
    // What the checks ask of the schedule by activity and by task is looked up in one place:
    // asking the schedule itself looks through every assignment each time.
    let idx = schedule.index();
    check_assignments(schedule, input, &res_by_id, &mut v);
    check_time_only(schedule, input, &mut v);
    check_parts(&idx, input, &mut v);
    check_requirements(&idx, input, &res_by_id, &mut v);
    check_capacity(schedule, input, &res_by_id, &mut v);
    check_calendars(schedule, &idx, input, &res_by_id, &mut v);
    check_precedence(&idx, input, &res_by_id, &mut v);
    check_deadlines(&idx, input, &mut v);
    check_constraints(&idx, input, &mut v);
    v
}

/// Checks the changeovers of a schedule: on every resource of capacity 1 with a
/// matrix in `matrices`, each assignment records at least the setup the matrix
/// asks for between the category that ran there before and its own -- before
/// the first, the matrix's initial one. [`check_schedule`] has the assignment
/// last that setup and its work.
///
/// A resource held only as a companion of another does not change over, and an
/// external booking leaves the resource set up as it was. On a resource of
/// larger capacity work runs side by side and "the one before" is not a fact of
/// the schedule, so those are not checked.
pub fn check_changeovers(
    schedule: &Schedule,
    input: &FeasibilityInput,
    matrices: &TransitionMatrixCollection,
) -> Vec<Violation> {
    let res_by_id: HashMap<&str, &Resource> =
        input.resources.iter().map(|r| (r.id.as_str(), r)).collect();
    let category_of: HashMap<&str, &str> = input
        .tasks
        .iter()
        .flat_map(|t| {
            let category = t.category.as_str();
            t.activities.iter().map(move |a| (a.id.as_str(), category))
        })
        .collect();
    let mut held: HashMap<PieceKey<'_>, Vec<&str>> = HashMap::new();
    for a in &schedule.assignments {
        held.entry(piece_key(a)).or_default().push(&a.resource_id);
    }
    let mut runs: BTreeMap<&str, Vec<(&Assignment, &str)>> = BTreeMap::new();
    for a in &schedule.assignments {
        let on = a.resource_id.as_str();
        let (Some(resource), Some(&category)) =
            (res_by_id.get(on), category_of.get(a.activity_id.as_str()))
        else {
            continue;
        };
        let changes_over = resource.capacity == 1
            && matrices.has_matrix(on)
            && !companions_among(&held[&piece_key(a)], &res_by_id).contains(on);
        if changes_over {
            runs.entry(on).or_default().push((a, category));
        }
    }
    let mut v = Vec::new();
    for (on, mut there) in runs {
        there.sort_by_key(|(a, _)| (a.start_ms, a.end_ms));
        let mut before = None;
        for (a, category) in there {
            let needed = matrices.setup_ms(on, before, category, 0);
            if a.setup_ms < needed {
                let from = before.map_or("its initial state".into(), |b| format!("'{b}'"));
                v.push(Violation::setup_too_short(
                    &a.activity_id,
                    format!(
                        "Activity '{}' sets up for {} ms on '{on}'; changing it over from {from} to '{category}' takes {needed} ms",
                        a.activity_id, a.setup_ms
                    ),
                ));
            }
            before = Some(category);
        }
    }
    v
}

/// Runs `check_schedule` and stores the result in `schedule.violations`.
pub fn annotate_schedule(schedule: &mut Schedule, input: &FeasibilityInput) {
    let violations = check_schedule(schedule, input);
    schedule.violations = violations;
}

/// Each assignment under a model task names one of its activities, at most as
/// many times as the activity's requirements take units, lasts at least the
/// activity's span (its recorded setup + processing + teardown) and starts no
/// earlier than the task's release time. An assignment under a task the model
/// does not have is an external booking and is not judged here.
fn check_assignments(
    schedule: &Schedule,
    input: &FeasibilityInput,
    res_by_id: &HashMap<&str, &Resource>,
    out: &mut Vec<Violation>,
) {
    let mut by_id: HashMap<&str, (&Task, &Activity)> = HashMap::new();
    for task in input.tasks {
        for activity in &task.activities {
            by_id.insert(activity.id.as_str(), (task, activity));
        }
    }
    let model_tasks: HashSet<&str> = input.tasks.iter().map(|t| t.id.as_str()).collect();
    // The resources each piece of an activity runs on (its time depends on
    // them), and those it only holds as companions (they take no unit and no
    // time).
    let mut runs_on: HashMap<PieceKey, Vec<&str>> = HashMap::new();
    for a in &schedule.assignments {
        runs_on
            .entry(piece_key(a))
            .or_default()
            .push(a.resource_id.as_str());
    }
    let held: HashMap<PieceKey, HashSet<&str>> = runs_on
        .iter()
        .map(|(&piece, assigned)| (piece, companions_among(assigned, res_by_id)))
        .collect();
    for (piece, assigned) in runs_on.iter_mut() {
        assigned.retain(|r| !held[piece].contains(r));
    }
    let mut uses: HashMap<PieceKey, i32> = HashMap::new();
    for a in &schedule.assignments {
        let Some(&(task, activity)) = by_id.get(a.activity_id.as_str()) else {
            // An assignment under a task the model does not have is an
            // external booking (a pinned job): it counts against capacity and
            // calendars, and is not judged as an activity.
            if model_tasks.contains(a.task_id.as_str()) {
                out.push(Violation::unknown_activity(
                    &a.activity_id,
                    format!("task '{}' has no activity '{}'", a.task_id, a.activity_id),
                ));
            }
            continue;
        };
        if a.task_id != task.id {
            out.push(Violation::unknown_activity(
                &a.activity_id,
                format!(
                    "activity '{}' belongs to task '{}', not '{}'",
                    a.activity_id, task.id, a.task_id
                ),
            ));
            continue;
        }
        if a.part.is_some() && activity.split.is_none() {
            out.push(Violation::unknown_activity(
                &a.activity_id,
                format!(
                    "activity '{}' is placed in parts, but it is not split",
                    a.activity_id
                ),
            ));
            continue;
        }
        let key = piece_key(a);
        // More assignments than the activity's requirements take units: a
        // repeated placement, which the greedy attribution would let pass.
        let units: i32 = activity
            .resource_requirements
            .iter()
            .map(|r| r.quantity)
            .sum();
        if held[&key].contains(a.resource_id.as_str()) {
            continue; // a companion: no unit, no time of its own
        }
        let used = uses.entry(key).or_default();
        *used += 1;
        if *used > units.max(1) {
            out.push(Violation::unknown_activity(
                &a.activity_id,
                format!(
                    "activity '{}' is assigned {} times; its requirements take {} unit(s)",
                    a.activity_id,
                    used,
                    units.max(1)
                ),
            ));
        }
        let duration = piece_of(activity, a.part).duration_on(runs_on[&key].iter().copied());
        let needed = a.setup_ms + duration.process_ms + duration.teardown_ms;
        if a.end_ms - a.start_ms < needed {
            out.push(Violation::duration_too_short(
                &a.activity_id,
                format!(
                    "activity '{}' on '{}' lasts {} ms; setup {} + processing {} + teardown {} need {needed}",
                    a.activity_id,
                    a.resource_id,
                    a.end_ms - a.start_ms,
                    a.setup_ms,
                    duration.process_ms,
                    duration.teardown_ms
                ),
            ));
        }
        if let Some(release) = activity.release_time {
            if a.start_ms < release {
                out.push(Violation::early_start(
                    &a.activity_id,
                    format!(
                        "activity '{}' starts at {} before its release {release}",
                        a.activity_id, a.start_ms
                    ),
                ));
            }
        }
        if let Some(release) = task.release_time {
            if a.start_ms < release {
                out.push(Violation::early_start(
                    &a.activity_id,
                    format!(
                        "activity '{}' starts at {} before its task's release {release}",
                        a.activity_id, a.start_ms
                    ),
                ));
            }
        }
    }
}

/// The parts of each split activity: at most `max_parts`, each a different
/// one, doing together exactly its processing, each at least `min_part_ms` of
/// it when there are several — and none beside a whole placement.
fn check_parts(idx: &ScheduleIndex<'_>, input: &FeasibilityInput, out: &mut Vec<Violation>) {
    for task in input.tasks {
        for activity in &task.activities {
            let Some(split) = &activity.split else {
                continue;
            };
            let assigns = idx.assignments_for_activity_all(&activity.id);
            let mut parts: BTreeMap<i32, i64> = BTreeMap::new();
            let mut whole = false;
            for a in assigns {
                match a.part {
                    None => whole = true,
                    Some(part) => {
                        if parts
                            .insert(part.index, part.work_ms)
                            .is_some_and(|w| w != part.work_ms)
                        {
                            out.push(Violation::unknown_activity(
                                &activity.id,
                                format!(
                                    "part {} of '{}' is given two different amounts of work",
                                    part.index, activity.id
                                ),
                            ));
                        }
                    }
                }
            }
            if parts.is_empty() {
                continue;
            }
            if whole {
                out.push(Violation::unknown_activity(
                    &activity.id,
                    format!(
                        "activity '{}' is placed both whole and in parts",
                        activity.id
                    ),
                ));
            }
            let outside = parts
                .keys()
                .filter(|&&i| i < 0 || i >= split.max_parts)
                .count();
            if parts.len() > split.max_parts as usize || outside > 0 {
                out.push(Violation::unknown_activity(
                    &activity.id,
                    format!(
                        "activity '{}' has parts {:?}; it splits into at most {} (0 to {})",
                        activity.id,
                        parts.keys().collect::<Vec<_>>(),
                        split.max_parts,
                        split.max_parts - 1
                    ),
                ));
            }
            let work: i64 = parts.values().sum();
            let needed = activity.duration.process_ms;
            if work < needed {
                out.push(Violation::duration_too_short(
                    &activity.id,
                    format!(
                        "the parts of '{}' do {work} ms of its {needed} ms of processing",
                        activity.id
                    ),
                ));
            } else if work > needed {
                out.push(Violation::unknown_activity(
                    &activity.id,
                    format!(
                        "the parts of '{}' do {work} ms; it has {needed} ms of processing",
                        activity.id
                    ),
                ));
            }
            if parts.len() > 1 {
                for (index, &w) in &parts {
                    if w < split.min_part_ms {
                        out.push(Violation::duration_too_short(
                            &activity.id,
                            format!(
                                "part {index} of '{}' does {w} ms; a part does at least {} ms",
                                activity.id, split.min_part_ms
                            ),
                        ));
                    }
                }
            }
        }
    }
}

/// Each activity that holds no resource has one time-only span, at least its
/// time long (in its own working time, if it has a calendar), from its
/// releases on; a span for any other activity is unknown.
fn check_time_only(schedule: &Schedule, input: &FeasibilityInput, out: &mut Vec<Violation>) {
    let mut by_id: HashMap<&str, (&Task, &Activity)> = HashMap::new();
    for task in input.tasks {
        for activity in &task.activities {
            by_id.insert(activity.id.as_str(), (task, activity));
        }
    }
    let mut seen: HashSet<&str> = HashSet::new();
    for span in &schedule.time_only {
        let id = span.activity_id.as_str();
        let known = by_id
            .get(id)
            .filter(|(task, a)| a.resource_requirements.is_empty() && task.id == span.task_id);
        let Some(&(task, activity)) = known else {
            out.push(Violation::unknown_activity(
                id,
                format!(
                    "time-only span of '{id}' under task '{}' names no activity of that task that holds no resource",
                    span.task_id
                ),
            ));
            continue;
        };
        if !seen.insert(id) {
            out.push(Violation::unknown_activity(
                id,
                format!("activity '{id}' has more than one time-only span"),
            ));
            continue;
        }
        let work = activity.duration.total_ms();
        let calendars: Vec<&crate::models::Calendar> = activity.calendar.iter().collect();
        let worked = if activity.resumable {
            crate::models::joint_available_ms(&calendars, span.start_ms, span.end_ms)
        } else {
            span.end_ms - span.start_ms
        };
        if worked < work {
            out.push(Violation::duration_too_short(
                id,
                format!(
                    "time-only activity '{id}' [{}..{}) has {worked} ms of its time; it needs {work}",
                    span.start_ms, span.end_ms
                ),
            ));
        }
        let in_own = match &activity.calendar {
            None => true,
            Some(_) if activity.resumable => {
                crate::models::joint_work_end(&calendars, span.start_ms, 0).is_some()
            }
            Some(cal) => cal.interval_fits(span.start_ms, span.end_ms),
        };
        if !in_own {
            out.push(Violation::time_window(
                id,
                format!(
                    "time-only activity '{id}' [{}..{}) is outside its calendar",
                    span.start_ms, span.end_ms
                ),
            ));
        }
        for (release, whose) in [
            (activity.release_time, "its"),
            (task.release_time, "its task's"),
        ] {
            if let Some(release) = release.filter(|&r| span.start_ms < r) {
                out.push(Violation::early_start(
                    id,
                    format!(
                        "activity '{id}' starts at {} before {whose} release {release}",
                        span.start_ms
                    ),
                ));
            }
        }
    }
    for task in input.tasks {
        for activity in &task.activities {
            if activity.resource_requirements.is_empty() && !seen.contains(activity.id.as_str()) {
                out.push(Violation::time_window(
                    &activity.id,
                    format!(
                        "activity '{}' holds no resource and has no time in the schedule — its calendar never holds its time",
                        activity.id
                    ),
                ));
            }
        }
    }
}

fn check_requirements(
    idx: &ScheduleIndex<'_>,
    input: &FeasibilityInput,
    res_by_id: &HashMap<&str, &Resource>,
    out: &mut Vec<Violation>,
) {
    for task in input.tasks {
        for activity in &task.activities {
            if activity.resource_requirements.is_empty() {
                continue;
            }
            // Each piece (the activity, or each of its parts) fills the
            // requirements on its own.
            let mut pieces: BTreeMap<Option<i32>, Vec<&Assignment>> = BTreeMap::new();
            for &a in idx.assignments_for_activity_all(&activity.id) {
                pieces.entry(a.part.map(|p| p.index)).or_default().push(a);
            }
            if pieces.is_empty() {
                pieces.insert(None, Vec::new());
            }
            for assigns in pieces.values() {
                check_piece_requirements(activity, assigns, input, res_by_id, out);
            }
        }
    }
}

/// One piece of `activity` — its assignments `assigns` — holds its resources
/// at once and fills every requirement.
fn check_piece_requirements(
    activity: &Activity,
    assigns: &[&Assignment],
    input: &FeasibilityInput,
    res_by_id: &HashMap<&str, &Resource>,
    out: &mut Vec<Violation>,
) {
    // 동시 점유: 모든 assignment 구간 동일
    if let Some(first) = assigns.first() {
        if assigns
            .iter()
            .any(|a| a.start_ms != first.start_ms || a.end_ms != first.end_ms)
        {
            out.push(Violation::requirement_unfilled(
                &activity.id,
                format!(
                    "activity '{}' assignments are not simultaneous",
                    activity.id
                ),
            ));
        }
    }
    // greedy 귀속: 요구별로 미귀속 자원 claim — companions are held,
    // not claimed; each resource that is claimed holds its own.
    let assigned: Vec<&str> = assigns.iter().map(|a| a.resource_id.as_str()).collect();
    let held = companions_among(&assigned, res_by_id);
    for &r in assigned.iter().filter(|r| !held.contains(*r)) {
        if let Some(res) = res_by_id.get(r) {
            for c in &res.companions {
                if !assigned.contains(&c.as_str()) {
                    out.push(Violation::requirement_unfilled(
                        &activity.id,
                        format!(
                            "activity '{}' runs on '{r}' without its companion '{c}'",
                            activity.id
                        ),
                    ));
                }
            }
        }
    }
    let mut unclaimed: Vec<&str> = assigned
        .iter()
        .copied()
        .filter(|r| !held.contains(r))
        .collect();
    for req in &activity.resource_requirements {
        let candidates: HashSet<&str> = input
            .resources
            .iter()
            .filter(|r| req.is_candidate(r))
            .map(|r| r.id.as_str())
            .collect();
        let mut claimed = 0;
        let mut i = 0;
        while i < unclaimed.len() && claimed < req.quantity {
            if candidates.contains(unclaimed[i]) {
                let rid = unclaimed.remove(i);
                claimed += 1;
                if let Some(res) = res_by_id.get(rid) {
                    for skill in &req.required_skills {
                        if !res.has_skill(skill) {
                            out.push(Violation::skill_mismatch(
                                rid,
                                format!(
                                    "resource '{rid}' lacks skill '{skill}' for activity '{}'",
                                    activity.id
                                ),
                            ));
                        }
                    }
                }
            } else {
                i += 1;
            }
        }
        if claimed < req.quantity {
            out.push(Violation::requirement_unfilled(
                &activity.id,
                format!(
                    "activity '{}' requirement '{}' filled {claimed}/{} units",
                    activity.id, req.resource_type, req.quantity
                ),
            ));
        }
    }
}

fn check_capacity(
    schedule: &Schedule,
    input: &FeasibilityInput,
    res_by_id: &HashMap<&str, &Resource>,
    out: &mut Vec<Violation>,
) {
    // Constraint::Capacity로 조여진 한도 반영
    let mut cap_override: HashMap<&str, i32> = HashMap::new();
    for c in input.constraints {
        if let Constraint::Capacity {
            resource_id,
            max_capacity,
        } = c
        {
            cap_override.insert(resource_id.as_str(), *max_capacity);
        }
    }
    let activities: HashMap<&str, (&Task, &Activity)> = input
        .tasks
        .iter()
        .flat_map(|t| t.activities.iter().map(move |a| (a.id.as_str(), (t, a))))
        .collect();
    // Each assignment takes its activity's usage of the resource; an
    // external booking, one unit.
    // By resource id: the violations come out in one order, whatever the hasher.
    let mut by_resource: BTreeMap<&str, Vec<Held>> = BTreeMap::new();
    // What a resource that runs loads holds as its companion is held by the load: once,
    // however many activities are in it.
    let mut loads_of: HashMap<&str, Vec<&Resource>> = HashMap::new();
    for a in &schedule.assignments {
        if let Some(&r) = res_by_id.get(a.resource_id.as_str()) {
            if r.loads.is_some() && !r.companions.is_empty() {
                loads_of.entry(a.activity_id.as_str()).or_default().push(r);
            }
        }
    }
    let mut by_load: HashMap<(&str, &str, i64, i64), usize> = HashMap::new();
    for a in &schedule.assignments {
        let usage = match (
            activities.get(a.activity_id.as_str()),
            res_by_id.get(a.resource_id.as_str()),
        ) {
            (Some((_, activity)), Some(resource)) => activity.usage_on(resource),
            _ => 1,
        };
        let holds = by_resource.entry(a.resource_id.as_str()).or_default();
        let load = loads_of
            .get(a.activity_id.as_str())
            .and_then(|on| on.iter().find(|r| r.companions.contains(&a.resource_id)));
        if let Some(r) = load {
            let key = (a.resource_id.as_str(), r.id.as_str(), a.start_ms, a.end_ms);
            if let Some(&at) = by_load.get(&key) {
                let hold: &mut Held = &mut holds[at];
                hold.usage = hold.usage.max(usage);
                continue;
            }
            by_load.insert(key, holds.len());
        }
        holds.push(Held {
            start_ms: a.start_ms,
            end_ms: a.end_ms,
            usage,
            activity_id: a.activity_id.as_str(),
            category: activities
                .get(a.activity_id.as_str())
                .map(|(task, _)| task.category.as_str()),
        });
    }
    for (rid, mut intervals) in by_resource {
        let base = res_by_id.get(rid).map_or(1, |r| r.capacity.max(1));
        let cap = cap_override.get(rid).map_or(base, |&c| base.min(c));
        if let Some(loads) = res_by_id.get(rid).and_then(|r| r.loads) {
            check_loads(rid, loads, cap, &mut intervals, out);
            continue;
        }
        // 부하는 구간 시작점에서만 증가
        let peak = intervals
            .iter()
            .map(|at| {
                intervals
                    .iter()
                    .filter(|h| h.start_ms <= at.start_ms && at.start_ms < h.end_ms)
                    .map(|h| h.usage)
                    .sum::<i32>()
            })
            .max()
            .unwrap_or(0);
        if peak > cap {
            out.push(Violation::capacity_exceeded(
                rid,
                format!("resource '{rid}' peak load {peak} exceeds capacity {cap}"),
            ));
        }
    }
}

/// One assignment's hold on a resource.
struct Held<'a> {
    start_ms: i64,
    end_ms: i64,
    usage: i32,
    activity_id: &'a str,
    /// Its task's category; an external booking has none.
    category: Option<&'a str>,
}

/// The loads of `resource_id`: the holds with one start and one end are one
/// load, within `capacity`, alone on the resource while it runs.
fn check_loads(
    resource_id: &str,
    loads: Loads,
    capacity: i32,
    held: &mut [Held],
    out: &mut Vec<Violation>,
) {
    held.sort_by_key(|h| (h.start_ms, h.end_ms));
    // The load before, of those so far, that runs on the longest.
    let mut running: Option<(i64, i64)> = None;
    for load in held.chunk_by(|a, b| (a.start_ms, a.end_ms) == (b.start_ms, b.end_ms)) {
        let (start, end) = (load[0].start_ms, load[0].end_ms);
        if let Some((from, until)) = running.filter(|&(_, until)| start < until) {
            for h in load {
                out.push(Violation::joined_running_load(
                    h.activity_id,
                    format!(
                        "activity '{}' [{start}..{end}) runs on '{resource_id}' while its load [{from}..{until}) does",
                        h.activity_id
                    ),
                ));
            }
        }
        let usage: i32 = load.iter().map(|h| h.usage).sum();
        if usage > capacity {
            out.push(Violation::capacity_exceeded(
                resource_id,
                format!(
                    "the load of '{resource_id}' at {start} takes {usage}; its capacity is {capacity}"
                ),
            ));
        }
        if loads.same_category {
            let mut categories = load.iter().filter_map(|h| h.category);
            if let Some(first) = categories.next() {
                if let Some(other) = categories.find(|&c| c != first) {
                    out.push(Violation::mixed_load(
                        resource_id,
                        format!(
                            "the load of '{resource_id}' at {start} mixes categories '{first}' and '{other}'"
                        ),
                    ));
                }
            }
        }
        if running.is_none_or(|(_, until)| end > until) {
            running = Some((start, end));
        }
    }
}

fn check_calendars(
    schedule: &Schedule,
    idx: &ScheduleIndex<'_>,
    input: &FeasibilityInput,
    res_by_id: &HashMap<&str, &Resource>,
    out: &mut Vec<Violation>,
) {
    let activities: HashMap<&str, &Activity> = input
        .tasks
        .iter()
        .flat_map(|t| &t.activities)
        .map(|a| (a.id.as_str(), a))
        .collect();
    for a in &schedule.assignments {
        let Some(res) = res_by_id.get(a.resource_id.as_str()) else {
            continue;
        };
        match activities.get(a.activity_id.as_str()) {
            // Resumable work may pause: it starts in the joint working time
            // of every resource it runs on, and that time within its span
            // covers the work.
            Some(activity) if activity.resumable => {
                let runs_on: Vec<&str> = idx
                    .assignments_for_activity_all(&activity.id)
                    .iter()
                    .filter(|x| x.part.map(|p| p.index) == a.part.map(|p| p.index))
                    .map(|x| x.resource_id.as_str())
                    .collect();
                let calendars: Vec<&crate::models::Calendar> = runs_on
                    .iter()
                    .filter_map(|r| res_by_id.get(r).and_then(|res| res.calendar.as_ref()))
                    .chain(&activity.calendar)
                    .collect();
                let held = companions_among(&runs_on, res_by_id);
                let d = piece_of(activity, a.part)
                    .duration_on(runs_on.iter().copied().filter(|r| !held.contains(r)));
                let needed = a.setup_ms + d.process_ms + d.teardown_ms;
                let starts_in_work =
                    crate::models::joint_work_end(&calendars, a.start_ms, 0).is_some();
                let worked = crate::models::joint_available_ms(&calendars, a.start_ms, a.end_ms);
                if !starts_in_work || worked < needed {
                    out.push(Violation::resource_unavailable(
                        &a.resource_id,
                        format!(
                            "assignment '{}' [{}..{}) on '{}' has {worked} ms of joint working time{}; its work needs {needed}",
                            a.activity_id,
                            a.start_ms,
                            a.end_ms,
                            a.resource_id,
                            if starts_in_work { "" } else { " and starts outside it" }
                        ),
                    ));
                }
            }
            other => {
                if let Some(cal) = &res.calendar {
                    if !cal.interval_fits(a.start_ms, a.end_ms) {
                        out.push(Violation::resource_unavailable(
                            &a.resource_id,
                            format!(
                                "assignment '{}' [{}..{}) outside working time of '{}'",
                                a.activity_id, a.start_ms, a.end_ms, a.resource_id
                            ),
                        ));
                    }
                }
                if let Some(own) = other.and_then(|activity| activity.calendar.as_ref()) {
                    if !own.interval_fits(a.start_ms, a.end_ms) {
                        out.push(Violation::time_window(
                            &a.activity_id,
                            format!(
                                "assignment '{}' [{}..{}) on '{}' is outside the activity's calendar",
                                a.activity_id, a.start_ms, a.end_ms, a.resource_id
                            ),
                        ));
                    }
                }
            }
        }
    }
}

/// Activity span in the schedule: (min start, max end) across its
/// assignments, or its time-only span.
fn activity_span(idx: &ScheduleIndex<'_>, activity_id: &str) -> Option<(i64, i64)> {
    if let Some(span) = idx.time_only_for_activity(activity_id) {
        return Some((span.start_ms, span.end_ms));
    }
    let assigns = idx.assignments_for_activity_all(activity_id);
    let start = assigns.iter().map(|a| a.start_ms).min()?;
    let end = assigns
        .iter()
        .map(|a| a.end_ms)
        .max()
        .expect("non-empty when min exists");
    Some((start, end))
}

fn check_precedence(
    idx: &ScheduleIndex<'_>,
    input: &FeasibilityInput,
    res_by_id: &HashMap<&str, &Resource>,
    out: &mut Vec<Violation>,
) {
    // `after` starts no earlier than `delay` after `before` ends.
    let end_to_start = |before: &str, after: &str, delay: i64| -> Option<Violation> {
        let (Some((_, before_end)), Some((after_start, _))) =
            (activity_span(idx, before), activity_span(idx, after))
        else {
            return None;
        };
        (after_start < before_end + delay).then(|| {
            Violation::precedence_violation(
                after,
                format!(
                    "'{after}' starts at {after_start} before '{before}' end {before_end} + delay {delay}"
                ),
            )
        })
    };
    let runs_on = |activity: &str| -> Vec<&str> {
        idx.assignments_for_activity_all(activity)
            .iter()
            .map(|a| a.resource_id.as_str())
            .collect()
    };
    // The pieces of an activity (it whole, or each of its parts): when each
    // starts and the resources it runs on. Each gets its own share of the
    // work, which moves to its resources only.
    let pieces_of = |activity: &str| -> Vec<(i64, Vec<&str>)> {
        let mut by_part: BTreeMap<Option<i32>, (i64, Vec<&str>)> = BTreeMap::new();
        for a in idx.assignments_for_activity_all(activity) {
            let piece = by_part
                .entry(a.part.map(|p| p.index))
                .or_insert((a.start_ms, Vec::new()));
            piece.0 = piece.0.min(a.start_ms);
            piece.1.push(a.resource_id.as_str());
        }
        if by_part.is_empty() {
            // Time only: it moves nowhere.
            return activity_span(idx, activity)
                .map(|(start, _)| (start, Vec::new()))
                .into_iter()
                .collect();
        }
        by_part.into_values().collect()
    };
    let transport = |from: &[&str], to: &[&str]| -> i64 {
        transport_between(|id| res_by_id.get(id).copied(), from.iter().copied(), to)
    };
    for task in input.tasks {
        let mut ordered: Vec<&Activity> = task.activities.iter().collect();
        ordered.sort_by_key(|a| a.sequence);
        for pair in ordered.windows(2) {
            let (before, after) = (pair[0], pair[1]);
            let Some(previous) = activity_span(idx, &before.id) else {
                continue;
            };
            let from = runs_on(&before.id);
            let pieces = pieces_of(&after.id);
            // Each piece starts no earlier than the work reaches it: when the
            // step before ends — or, overlapping it, once its share is done —
            // plus the move from where that one ran to where the piece runs.
            let after_previous = match &after.overlap {
                None => previous.1,
                Some(overlap) => overlap.earliest_start(previous),
            };
            if let Some((start, moved)) = pieces
                .iter()
                .map(|(start, to)| (*start, transport(&from, to)))
                .find(|&(start, moved)| start < after_previous + moved)
            {
                let bound = match &after.overlap {
                    None => format!("'{}' end {}", before.id, previous.1),
                    Some(overlap) => format!(
                        "{} of '{}' ({}..{})",
                        overlap.start_after, before.id, previous.0, previous.1
                    ),
                };
                out.push(Violation::precedence_violation(
                    &after.id,
                    format!(
                        "'{}' starts at {start}, before {}: {bound} + transport {moved}",
                        after.id,
                        after_previous + moved
                    ),
                ));
            }
            // Overlapping: it ends no earlier than the step before, plus the
            // lag and the move to where it runs.
            if let (Some(overlap), Some((_, end))) = (&after.overlap, activity_span(idx, &after.id))
            {
                let to: Vec<&str> = pieces
                    .iter()
                    .flat_map(|(_, to)| to.iter().copied())
                    .collect();
                let moved = transport(&from, &to);
                let earliest_end = overlap.earliest_end(previous.1) + moved;
                if end < earliest_end {
                    out.push(Violation::precedence_violation(
                        &after.id,
                        format!(
                            "'{}' ends at {end}, before {earliest_end}: '{}' end {} + lag {} + transport {moved}",
                            after.id, before.id, previous.1, overlap.finish_after_ms
                        ),
                    ));
                }
            }
        }
        for activity in &task.activities {
            for pred in &activity.predecessors {
                out.extend(end_to_start(pred, &activity.id, activity.lag_after(pred)));
            }
        }
    }
    for c in input.constraints {
        if let Constraint::Precedence {
            before,
            after,
            min_delay_ms,
        } = c
        {
            out.extend(end_to_start(before, after, *min_delay_ms));
        }
    }
}

fn check_deadlines(idx: &ScheduleIndex<'_>, input: &FeasibilityInput, out: &mut Vec<Violation>) {
    for task in input.tasks {
        if let (Some(deadline), Some(completion)) =
            (task.deadline, idx.task_completion_time(&task.id))
        {
            if task.tardiness_ms(completion) > 0 {
                out.push(Violation::deadline_miss(
                    &task.id,
                    format!(
                        "task '{}' completes at {completion}, deadline {deadline}",
                        task.id
                    ),
                ));
            }
        }
    }
}

fn check_constraints(idx: &ScheduleIndex<'_>, input: &FeasibilityInput, out: &mut Vec<Violation>) {
    for c in input.constraints {
        match c {
            Constraint::TimeWindow {
                activity_id,
                start_ms,
                end_ms,
            } => {
                if let Some((s, e)) = activity_span(idx, activity_id) {
                    if s < *start_ms || e > *end_ms {
                        out.push(Violation::time_window(
                            activity_id,
                            format!(
                                "'{activity_id}' [{s}..{e}) outside window [{start_ms}..{end_ms})"
                            ),
                        ));
                    }
                }
            }
            Constraint::NoOverlap {
                resource_id,
                activity_ids,
            } => {
                let spans: Vec<(&str, i64, i64)> = activity_ids
                    .iter()
                    .filter_map(|id| {
                        idx.assignments_for_activity_all(id)
                            .iter()
                            .find(|a| &a.resource_id == resource_id)
                            .map(|a| (id.as_str(), a.start_ms, a.end_ms))
                    })
                    .collect();
                for i in 0..spans.len() {
                    for j in (i + 1)..spans.len() {
                        let (ia, sa, ea) = spans[i];
                        let (ib, sb, eb) = spans[j];
                        if sa < eb && sb < ea {
                            out.push(Violation::capacity_exceeded(
                                resource_id,
                                format!("no-overlap: '{ia}' and '{ib}' overlap on '{resource_id}'"),
                            ));
                        }
                    }
                }
            }
            Constraint::Synchronize { activity_ids } => {
                let starts: Vec<i64> = activity_ids
                    .iter()
                    .filter_map(|id| activity_span(idx, id).map(|(s, _)| s))
                    .collect();
                if starts.len() == activity_ids.len() && starts.windows(2).any(|w| w[0] != w[1]) {
                    out.push(Violation::synchronize(
                        activity_ids.join(","),
                        "synchronized activities have differing starts".to_string(),
                    ));
                }
            }
            // Precedence는 check_precedence, Capacity는 check_capacity에서 처리.
            // TransitionCost는 미지원 (모듈 doc 참조).
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{
        Activity, ActivityDuration, Assignment, Calendar, Resource, ResourceRequirement,
        ViolationType,
    };

    fn machine_activity(id: &str, task: &str, cands: Vec<String>) -> Activity {
        Activity::new(id, task, 0)
            .with_duration(ActivityDuration::fixed(1000))
            .with_requirement(ResourceRequirement::new("Machine").with_candidates(cands))
    }

    #[test]
    fn assignments_name_model_activities_last_their_span_and_respect_release() {
        let task = Task::new("J1").with_release_time(500).with_activity(
            Activity::new("O1", "J1", 0)
                .with_duration(ActivityDuration::new(100, 1000, 50))
                .with_requirement(ResourceRequirement::new("Machine")),
        );
        let resources = vec![Resource::new("M1", "Machine")];
        let input = FeasibilityInput {
            tasks: std::slice::from_ref(&task),
            resources: &resources,
            constraints: &[],
        };
        let kinds = |s: &Schedule| -> Vec<ViolationType> {
            check_schedule(s, &input)
                .into_iter()
                .map(|v| v.violation_type)
                .collect()
        };
        let mut ok = Schedule::new();
        ok.add_assignment(Assignment::new("O1", "J1", "M1", 500, 1650).with_setup(100));
        assert_eq!(kinds(&ok), []);

        let mut bad = Schedule::new();
        // Before release, and 1000 long where 100 + 1000 + 50 are needed.
        bad.add_assignment(Assignment::new("O1", "J1", "M1", 0, 1000).with_setup(100));
        bad.add_assignment(Assignment::new("X9", "J1", "M1", 2000, 3000));
        // An external booking under another task is not an activity.
        bad.add_assignment(Assignment::new("PIN", "PIN", "M1", 6000, 7000));
        // The same activity a second time, on a second resource.
        bad.add_assignment(Assignment::new("O1", "J1", "M1", 4000, 5150).with_setup(100));
        assert_eq!(
            kinds(&bad),
            [
                ViolationType::DurationTooShort,
                ViolationType::EarlyStart,
                ViolationType::UnknownActivity,
                ViolationType::UnknownActivity,
                // ... and the second O1 is not simultaneous with the first.
                ViolationType::RequirementUnfilled,
            ]
        );
    }

    /// Every scheduler's schedule keeps the model -- setup, teardown and
    /// release included, which the GA and CP schedulers used to drop.
    #[test]
    fn every_scheduler_s_schedule_passes_the_check() {
        use crate::cp::ScheduleCpBuilder;
        use crate::ga::SchedulingGaProblem;
        use crate::scheduler::SimpleScheduler;
        use crate::Problem;
        use u_metaheur::cp::{SimpleCpSolver, SolverConfig};
        use u_metaheur::ga::{GaConfig, GaRunner};

        // Odd jobs overlap their second step with the first: from 0.4 of it
        // on, and ending 300 ms after it.
        let tasks: Vec<Task> = (0..4)
            .map(|j| {
                let id = format!("J{j}");
                let mut t = Task::new(&id).with_release_time(200 * j as i64);
                for k in 0..2 {
                    let mut step = Activity::new(format!("{id}-O{k}"), &id, k)
                        .with_duration(ActivityDuration::new(100, 1000 + 100 * k as i64, 50))
                        .with_requirement(ResourceRequirement::new("Machine"));
                    if k == 1 && j % 2 == 1 {
                        step = step
                            .with_overlap(crate::models::Overlap::new(0.4).with_finish_after(300));
                    }
                    t = t.with_activity(step);
                }
                t
            })
            .collect();
        let resources = vec![
            Resource::new("M1", "Machine"),
            Resource::new("M2", "Machine"),
        ];
        let problem = Problem::new(tasks.clone(), resources.clone()).expect("a valid problem");
        let input = FeasibilityInput {
            tasks: &tasks,
            resources: &resources,
            constraints: &[],
        };
        let simple = SimpleScheduler::new().schedule(&problem, 0);
        let ga_problem = SchedulingGaProblem::new(&problem);
        let config = GaConfig::default()
            .with_population_size(10)
            .with_max_generations(5)
            .with_seed(3)
            .with_parallel(false);
        let best = GaRunner::run(&ga_problem, &config).expect("GA ran").best;
        let ga = ga_problem.decode(&best);
        let (cp, _) = ScheduleCpBuilder::new(&problem).solve(
            &SimpleCpSolver::new(),
            &SolverConfig::default(),
            60_000,
        );
        for (name, schedule) in [("simple", simple), ("ga", ga), ("cp", cp)] {
            let v = check_schedule(&schedule, &input);
            assert!(v.is_empty(), "{name}: {v:?}");
            for a in &schedule.assignments {
                assert!(a.end_ms - a.start_ms >= 1150, "{name}: {a:?}");
            }
        }
    }

    #[test]
    fn test_detects_unfilled_requirement() {
        // activity가 Machine+Mold를 요구하는데 Machine assignment만 있음
        let task = Task::new("J1").with_activity(
            machine_activity("O1", "J1", vec!["M1".into()]).with_requirement(
                ResourceRequirement::new("Mold").with_candidates(vec!["T1".into()]),
            ),
        );
        let resources = vec![Resource::new("M1", "Machine"), Resource::new("T1", "Mold")];
        let mut s = Schedule::new();
        s.add_assignment(Assignment::new("O1", "J1", "M1", 0, 1000));
        let v = check_schedule(
            &s,
            &FeasibilityInput {
                tasks: &[task],
                resources: &resources,
                constraints: &[],
            },
        );
        assert!(v
            .iter()
            .any(|x| x.violation_type == ViolationType::RequirementUnfilled));
    }

    #[test]
    fn test_detects_capacity_exceeded() {
        let t1 = Task::new("J1").with_activity(machine_activity("O1", "J1", vec!["M1".into()]));
        let t2 = Task::new("J2").with_activity(machine_activity("O2", "J2", vec!["M1".into()]));
        let resources = vec![Resource::new("M1", "Machine")]; // capacity 1
        let mut s = Schedule::new();
        s.add_assignment(Assignment::new("O1", "J1", "M1", 0, 1000));
        s.add_assignment(Assignment::new("O2", "J2", "M1", 500, 1500)); // 겹침
        let v = check_schedule(
            &s,
            &FeasibilityInput {
                tasks: &[t1, t2],
                resources: &resources,
                constraints: &[],
            },
        );
        assert!(v
            .iter()
            .any(|x| x.violation_type == ViolationType::CapacityExceeded));
    }

    #[test]
    fn test_capacity_two_allows_overlap() {
        let t1 = Task::new("J1").with_activity(machine_activity("O1", "J1", vec!["M1".into()]));
        let t2 = Task::new("J2").with_activity(machine_activity("O2", "J2", vec!["M1".into()]));
        let resources = vec![Resource::new("M1", "Machine").with_capacity(2)];
        let mut s = Schedule::new();
        s.add_assignment(Assignment::new("O1", "J1", "M1", 0, 1000));
        s.add_assignment(Assignment::new("O2", "J2", "M1", 500, 1500));
        let v = check_schedule(
            &s,
            &FeasibilityInput {
                tasks: &[t1, t2],
                resources: &resources,
                constraints: &[],
            },
        );
        assert!(!v
            .iter()
            .any(|x| x.violation_type == ViolationType::CapacityExceeded));
    }

    #[test]
    fn test_detects_calendar_violation() {
        let cal = Calendar::new("shift")
            .with_window(0, 5000)
            .with_window(10_000, 20_000);
        let task = Task::new("J1").with_activity(machine_activity("O1", "J1", vec!["M1".into()]));
        let resources = vec![Resource::new("M1", "Machine").with_calendar(cal)];
        let mut s = Schedule::new();
        s.add_assignment(Assignment::new("O1", "J1", "M1", 3000, 6000)); // 창 침범
        let v = check_schedule(
            &s,
            &FeasibilityInput {
                tasks: &[task],
                resources: &resources,
                constraints: &[],
            },
        );
        assert!(v
            .iter()
            .any(|x| x.violation_type == ViolationType::ResourceUnavailable));
    }

    #[test]
    fn without_candidates_a_resource_of_another_type_does_not_fill_the_requirement() {
        let task = Task::new("J1").with_activity(
            Activity::new("O1", "J1", 0)
                .with_duration(ActivityDuration::fixed(1000))
                .with_requirement(ResourceRequirement::new("Machine").with_skill("milling")),
        );
        let resources = vec![
            Resource::new("W1", "Operator").with_skill("milling"),
            Resource::new("M1", "Machine").with_skill("milling"),
        ];
        let input = FeasibilityInput {
            tasks: std::slice::from_ref(&task),
            resources: &resources,
            constraints: &[],
        };

        // The operator has the skill but not the type.
        let mut wrong = Schedule::new();
        wrong.add_assignment(Assignment::new("O1", "J1", "W1", 0, 1000));
        let v = check_schedule(&wrong, &input);
        assert!(
            v.iter()
                .any(|x| x.violation_type == ViolationType::RequirementUnfilled),
            "{v:?}"
        );

        // The machine is accepted.
        let mut right = Schedule::new();
        right.add_assignment(Assignment::new("O1", "J1", "M1", 0, 1000));
        assert!(check_schedule(&right, &input).is_empty());
    }

    #[test]
    fn without_candidates_a_resource_of_the_type_without_the_skill_is_a_skill_mismatch() {
        let task = Task::new("J1").with_activity(
            Activity::new("O1", "J1", 0)
                .with_duration(ActivityDuration::fixed(1000))
                .with_requirement(ResourceRequirement::new("Machine").with_skill("milling")),
        );
        let resources = vec![Resource::new("M1", "Machine")];
        let mut s = Schedule::new();
        s.add_assignment(Assignment::new("O1", "J1", "M1", 0, 1000));
        let v = check_schedule(
            &s,
            &FeasibilityInput {
                tasks: &[task],
                resources: &resources,
                constraints: &[],
            },
        );
        assert!(v
            .iter()
            .any(|x| x.violation_type == ViolationType::SkillMismatch));
    }

    #[test]
    fn test_detects_skill_mismatch() {
        let task = Task::new("J1").with_activity(
            Activity::new("O1", "J1", 0)
                .with_duration(ActivityDuration::fixed(1000))
                .with_requirement(
                    ResourceRequirement::new("Machine")
                        .with_candidates(vec!["M1".into()])
                        .with_skill("welding"),
                ),
        );
        let resources = vec![Resource::new("M1", "Machine")]; // welding 없음
        let mut s = Schedule::new();
        s.add_assignment(Assignment::new("O1", "J1", "M1", 0, 1000));
        let v = check_schedule(
            &s,
            &FeasibilityInput {
                tasks: &[task],
                resources: &resources,
                constraints: &[],
            },
        );
        assert!(v
            .iter()
            .any(|x| x.violation_type == ViolationType::SkillMismatch));
    }

    #[test]
    fn test_clean_schedule_no_violations() {
        let task = Task::new("J1").with_activity(machine_activity("O1", "J1", vec!["M1".into()]));
        let resources = vec![Resource::new("M1", "Machine")];
        let mut s = Schedule::new();
        s.add_assignment(Assignment::new("O1", "J1", "M1", 0, 1000));
        let v = check_schedule(
            &s,
            &FeasibilityInput {
                tasks: &[task],
                resources: &resources,
                constraints: &[],
            },
        );
        assert!(v.is_empty(), "clean schedule flagged: {v:?}");
    }

    #[test]
    fn test_detects_precedence_violation() {
        let task = Task::new("J1")
            .with_activity(machine_activity("O1", "J1", vec!["M1".into()]))
            .with_activity({
                let mut a = machine_activity("O2", "J1", vec!["M2".into()]);
                a.sequence = 1;
                a
            });
        let resources = vec![
            Resource::new("M1", "Machine"),
            Resource::new("M2", "Machine"),
        ];
        let mut s = Schedule::new();
        s.add_assignment(Assignment::new("O1", "J1", "M1", 500, 1500));
        s.add_assignment(Assignment::new("O2", "J1", "M2", 0, 1000)); // 선행보다 먼저
        let v = check_schedule(
            &s,
            &FeasibilityInput {
                tasks: &[task],
                resources: &resources,
                constraints: &[],
            },
        );
        assert!(v
            .iter()
            .any(|x| x.violation_type == ViolationType::PrecedenceViolation));
    }

    #[test]
    fn a_time_only_span_is_checked_like_an_assignment() {
        use crate::models::TimeOnlySpan;
        let task = Task::new("J1")
            .with_activity(machine_activity("O1", "J1", vec!["M1".into()]))
            .with_activity({
                let mut cure = Activity::new("CURE", "J1", 1).with_process_time(2000);
                cure.calendar = Some(crate::models::Calendar::new("c").with_window(0, 10_000));
                cure
            });
        let resources = vec![Resource::new("M1", "Machine")];
        let check = |s: &Schedule| {
            check_schedule(
                s,
                &FeasibilityInput {
                    tasks: std::slice::from_ref(&task),
                    resources: &resources,
                    constraints: &[],
                },
            )
        };
        let mut s = Schedule::new();
        s.add_assignment(Assignment::new("O1", "J1", "M1", 0, 1000));
        // No span: the cure is not scheduled.
        assert!(check(&s).iter().any(
            |x| x.entity_id == "CURE" && x.violation_type == ViolationType::TimeWindowViolation
        ));
        // Before the machine work ends, too short and past its calendar.
        s.time_only.push(TimeOnlySpan::new("CURE", "J1", 500, 1000));
        let kinds: Vec<ViolationType> = check(&s).into_iter().map(|x| x.violation_type).collect();
        assert!(
            kinds.contains(&ViolationType::PrecedenceViolation),
            "{kinds:?}"
        );
        assert!(
            kinds.contains(&ViolationType::DurationTooShort),
            "{kinds:?}"
        );
        s.time_only[0] = TimeOnlySpan::new("CURE", "J1", 9000, 11_000);
        let kinds: Vec<ViolationType> = check(&s).into_iter().map(|x| x.violation_type).collect();
        assert_eq!(kinds, [ViolationType::TimeWindowViolation]);
        s.time_only[0] = TimeOnlySpan::new("CURE", "J1", 1000, 3000);
        assert!(check(&s).is_empty());
        // A span of an activity that holds a resource names nothing.
        s.time_only.push(TimeOnlySpan::new("O1", "J1", 0, 1000));
        assert!(check(&s)
            .iter()
            .any(|x| x.violation_type == ViolationType::UnknownActivity));
    }

    #[test]
    fn test_detects_deadline_miss() {
        let task = Task::new("J1")
            .with_deadline(500)
            .with_activity(machine_activity("O1", "J1", vec!["M1".into()]));
        let resources = vec![Resource::new("M1", "Machine")];
        let mut s = Schedule::new();
        s.add_assignment(Assignment::new("O1", "J1", "M1", 0, 1000));
        let v = check_schedule(
            &s,
            &FeasibilityInput {
                tasks: &[task],
                resources: &resources,
                constraints: &[],
            },
        );
        assert!(v
            .iter()
            .any(|x| x.violation_type == ViolationType::DeadlineMiss));
    }

    #[test]
    fn test_detects_time_window_and_synchronize() {
        let t1 = Task::new("J1").with_activity(machine_activity("O1", "J1", vec!["M1".into()]));
        let t2 = Task::new("J2").with_activity(machine_activity("O2", "J2", vec!["M2".into()]));
        let resources = vec![
            Resource::new("M1", "Machine"),
            Resource::new("M2", "Machine"),
        ];
        let mut s = Schedule::new();
        s.add_assignment(Assignment::new("O1", "J1", "M1", 0, 1000));
        s.add_assignment(Assignment::new("O2", "J2", "M2", 500, 1500));
        let constraints = vec![
            Constraint::time_window("O1", 5000, 8000),
            Constraint::synchronize(vec!["O1".into(), "O2".into()]),
        ];
        let v = check_schedule(
            &s,
            &FeasibilityInput {
                tasks: &[t1, t2],
                resources: &resources,
                constraints: &constraints,
            },
        );
        assert!(v
            .iter()
            .any(|x| x.violation_type == ViolationType::TimeWindowViolation));
        assert!(v
            .iter()
            .any(|x| x.violation_type == ViolationType::SynchronizeViolation));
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

    fn overlapped(share: f64, lag: i64) -> Vec<Task> {
        vec![Task::new("J")
            .with_activity(
                Activity::new("cut", "J", 1)
                    .with_process_time(100)
                    .with_requirement(ResourceRequirement::new("M")),
            )
            .with_activity(
                Activity::new("bend", "J", 2)
                    .with_process_time(100)
                    .with_requirement(ResourceRequirement::new("M"))
                    .with_overlap(crate::models::Overlap::new(share).with_finish_after(lag)),
            )]
    }

    fn two_steps(bend_start: i64, bend_end: i64) -> Schedule {
        let mut s = Schedule::new();
        s.add_assignment(Assignment::new("cut", "J", "M1", 0, 100));
        s.add_assignment(Assignment::new("bend", "J", "M2", bend_start, bend_end));
        s
    }

    #[test]
    fn an_overlapping_step_may_start_once_its_share_is_done_but_not_end_first() {
        let tasks = overlapped(0.3, 10);
        let resources = vec![Resource::new("M1", "M"), Resource::new("M2", "M")];
        let input = FeasibilityInput {
            tasks: &tasks,
            resources: &resources,
            constraints: &[],
        };
        // From 30 (0.3 of 0..100) on, ending at 110 (100 + 10) or later: clean.
        assert!(check_schedule(&two_steps(30, 130), &input).is_empty());
        let early_start = check_schedule(&two_steps(10, 110), &input);
        assert_eq!(early_start.len(), 1, "{early_start:?}");
        assert!(early_start[0].message.contains("starts at 10"));
        // Ends at 105: the last batch is not through yet.
        let mut tasks = tasks.clone();
        tasks[0].activities[1].duration = crate::models::ActivityDuration::fixed(75);
        let input = FeasibilityInput {
            tasks: &tasks,
            ..input
        };
        let early_end = check_schedule(&two_steps(30, 105), &input);
        assert_eq!(early_end.len(), 1, "{early_end:?}");
        assert_eq!(
            early_end[0].violation_type,
            ViolationType::PrecedenceViolation
        );
        assert!(
            early_end[0].message.contains("ends at 105"),
            "{early_end:?}"
        );
    }

    fn split_task(split: crate::models::Split) -> Vec<Task> {
        vec![Task::new("J").with_activity(
            Activity::new("cut", "J", 1)
                .with_process_time(1_000)
                .with_requirement(ResourceRequirement::new("M"))
                .with_split(split),
        )]
    }

    fn parts(spans: &[(i32, i64, &str, i64, i64)]) -> Schedule {
        let mut s = Schedule::new();
        for &(index, work_ms, machine, start, end) in spans {
            s.add_assignment(
                Assignment::new("cut", "J", machine, start, end)
                    .with_part(crate::models::Part { index, work_ms }),
            );
        }
        s
    }

    fn kinds_of(tasks: &[Task], schedule: &Schedule) -> Vec<ViolationType> {
        let resources = vec![
            Resource::new("M1", "M"),
            Resource::new("M2", "M"),
            Resource::new("M3", "M"),
        ];
        let input = FeasibilityInput {
            tasks,
            resources: &resources,
            constraints: &[],
        };
        check_schedule(schedule, &input)
            .into_iter()
            .map(|v| v.violation_type)
            .collect()
    }

    #[test]
    fn the_parts_of_a_split_activity_are_each_judged_and_do_its_work_together() {
        use crate::models::Split;
        let tasks = split_task(Split::new(3).with_min_part(200).with_part_overhead(50));
        // 600 on M1 from 0; 400 on M2 at once, with the part overhead.
        let clean = parts(&[(0, 600, "M1", 0, 600), (1, 400, "M2", 0, 450)]);
        assert!(kinds_of(&tasks, &clean).is_empty());
        // The second part without its overhead is too short.
        let short = parts(&[(0, 600, "M1", 0, 600), (1, 400, "M2", 0, 400)]);
        assert_eq!(kinds_of(&tasks, &short), [ViolationType::DurationTooShort]);
        // Together short of the work; a part below the least; too many parts.
        let missing = parts(&[(0, 600, "M1", 0, 600), (1, 300, "M2", 0, 350)]);
        assert_eq!(
            kinds_of(&tasks, &missing),
            [ViolationType::DurationTooShort]
        );
        let small = parts(&[(0, 900, "M1", 0, 900), (1, 100, "M2", 0, 150)]);
        assert_eq!(kinds_of(&tasks, &small), [ViolationType::DurationTooShort]);
        let many = parts(&[
            (0, 250, "M1", 0, 250),
            (1, 250, "M2", 0, 300),
            (2, 250, "M3", 0, 300),
            (3, 250, "M1", 300, 600),
        ]);
        assert_eq!(kinds_of(&tasks, &many), [ViolationType::UnknownActivity]);
        // Whole and in parts at once.
        let mut both = parts(&[(0, 600, "M1", 0, 600), (1, 400, "M2", 0, 450)]);
        both.add_assignment(Assignment::new("cut", "J", "M3", 0, 1_000));
        assert!(kinds_of(&tasks, &both).contains(&ViolationType::UnknownActivity));
        // Whole is fine too: splitting is allowed, not required.
        let mut whole = Schedule::new();
        whole.add_assignment(Assignment::new("cut", "J", "M1", 0, 1_000));
        assert!(kinds_of(&tasks, &whole).is_empty());
    }

    #[test]
    fn a_part_of_an_activity_that_is_not_split_is_unknown() {
        let tasks = vec![Task::new("J").with_activity(
            Activity::new("cut", "J", 1)
                .with_process_time(1_000)
                .with_requirement(ResourceRequirement::new("M")),
        )];
        let s = parts(&[(0, 500, "M1", 0, 500), (1, 500, "M2", 0, 500)]);
        let kinds = kinds_of(&tasks, &s);
        assert!(kinds.contains(&ViolationType::UnknownActivity), "{kinds:?}");
    }

    #[test]
    fn starting_before_the_work_arrives_is_a_precedence_violation() {
        let tasks = [moved("A", &["B"])];
        let resources = [
            Resource::new("A", "Machine").with_transport_to("B", 500),
            Resource::new("B", "Machine"),
        ];
        let input = FeasibilityInput {
            tasks: &tasks,
            resources: &resources,
            constraints: &[],
        };
        let at = |start: i64| {
            let mut s = Schedule::new();
            s.add_assignment(Assignment::new("J-1", "J", "A", 0, 1_000));
            s.add_assignment(Assignment::new("J-2", "J", "B", start, start + 1_000));
            check_schedule(&s, &input)
        };
        let early = at(1_200);
        assert_eq!(early.len(), 1, "{early:?}");
        assert_eq!(early[0].violation_type, ViolationType::PrecedenceViolation);
        assert!(at(1_500).is_empty());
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
    fn the_usages_at_once_are_held_to_the_capacity() {
        let tasks = [shared("A", 5), shared("B", 6)];
        let resources = operator_and_machines(&["A", "B"]);
        let input = FeasibilityInput {
            tasks: &tasks,
            resources: &resources,
            constraints: &[],
        };
        let at = |b_start: i64| {
            let mut s = Schedule::new();
            s.add_assignment(Assignment::new("A-1", "A", "MA", 0, 1_000));
            s.add_assignment(Assignment::new("A-1", "A", "W1", 0, 1_000));
            s.add_assignment(Assignment::new("B-1", "B", "MB", b_start, b_start + 1_000));
            s.add_assignment(Assignment::new("B-1", "B", "W1", b_start, b_start + 1_000));
            check_schedule(&s, &input)
        };
        let together = at(0);
        assert_eq!(together.len(), 1, "{together:?}");
        assert_eq!(together[0].violation_type, ViolationType::CapacityExceeded);
        assert!(at(1_000).is_empty());
    }

    #[test]
    fn capacity_violations_come_out_in_resource_order() {
        let resources: Vec<Resource> = (0..8)
            .map(|k| Resource::new(format!("R{k}"), "Machine"))
            .collect();
        let input = FeasibilityInput {
            tasks: &[],
            resources: &resources,
            constraints: &[],
        };
        let mut schedule = Schedule::new();
        for r in &resources {
            schedule.add_assignment(Assignment::new("A", "T", &r.id, 0, 1_000));
            schedule.add_assignment(Assignment::new("B", "T", &r.id, 500, 1_500));
        }
        let ids: Vec<String> = check_schedule(&schedule, &input)
            .into_iter()
            .filter(|v| v.violation_type == ViolationType::CapacityExceeded)
            .map(|v| v.entity_id)
            .collect();
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(ids.len(), 8);
        assert_eq!(
            ids, sorted,
            "the same input reports its violations in one order"
        );
    }

    /// What is found of `plan` -- (task, start, end) on an oven of capacity 4,
    /// each task taking 2 of it and named by its category.
    fn in_the_oven(loads: Loads, plan: &[(&str, i64, i64)]) -> Vec<(ViolationType, String)> {
        let tasks: Vec<Task> = plan
            .iter()
            .filter(|(id, _, _)| *id != "PIN")
            .map(|(id, _, _)| {
                Task::new(*id).with_category(&id[..1]).with_activity(
                    Activity::new(format!("{id}-1"), *id, 0)
                        .with_process_time(100)
                        .with_requirement(ResourceRequirement::new("Oven").with_usage(2)),
                )
            })
            .collect();
        let resources = [Resource::new("OVEN", "Oven")
            .with_capacity(4)
            .with_loads(loads)];
        let mut schedule = Schedule::new();
        for &(id, start, end) in plan {
            schedule.add_assignment(Assignment::new(format!("{id}-1"), id, "OVEN", start, end));
        }
        check_schedule(
            &schedule,
            &FeasibilityInput {
                tasks: &tasks,
                resources: &resources,
                constraints: &[],
            },
        )
        .into_iter()
        .map(|v| (v.violation_type, v.entity_id))
        .collect()
    }

    #[test]
    fn a_load_starts_and_ends_together_within_the_capacity() {
        let any = Loads::default();
        let joined = |id: &str| (ViolationType::JoinedRunningLoad, format!("{id}-1"));
        let none: [(ViolationType, String); 0] = [];
        // Together, and one load right after the other.
        assert_eq!(in_the_oven(any, &[("A1", 0, 100), ("B1", 0, 100)]), none);
        assert_eq!(in_the_oven(any, &[("A1", 0, 100), ("B1", 100, 200)]), none);
        // Room for both, and still not while the first runs.
        assert_eq!(
            in_the_oven(any, &[("B1", 50, 150), ("A1", 0, 100)]),
            [joined("B1")]
        );
        // One start and two ends are two loads.
        assert_eq!(
            in_the_oven(any, &[("A1", 0, 100), ("B1", 0, 150)]),
            [joined("B1")]
        );
        // The load that runs on is the long one, not the last before.
        assert_eq!(
            in_the_oven(any, &[("A1", 0, 900), ("B1", 100, 200), ("C1", 300, 400)]),
            [joined("B1"), joined("C1")]
        );
        // An external booking is a load too, of one unit.
        assert_eq!(
            in_the_oven(any, &[("PIN", 0, 100), ("B1", 50, 150)]),
            [joined("B1")]
        );
        assert_eq!(
            in_the_oven(any, &[("A1", 0, 100), ("B1", 0, 100), ("C1", 0, 100)]),
            [(ViolationType::CapacityExceeded, "OVEN".to_string())]
        );
    }

    #[test]
    fn a_load_of_one_category_takes_no_other() {
        let apart = Loads {
            same_category: true,
            ..Loads::default()
        };
        let none: [(ViolationType, String); 0] = [];
        assert_eq!(in_the_oven(apart, &[("A1", 0, 100), ("A2", 0, 100)]), none);
        assert_eq!(in_the_oven(apart, &[("A1", 0, 100), ("PIN", 0, 100)]), none);
        assert_eq!(
            in_the_oven(apart, &[("A1", 0, 100), ("B1", 0, 100)]),
            [(ViolationType::MixedLoad, "OVEN".to_string())]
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
    fn starting_before_the_activity_release_is_an_early_start() {
        let tasks = [released_second()];
        let resources = [Resource::new("A", "Machine"), Resource::new("B", "Machine")];
        let input = FeasibilityInput {
            tasks: &tasks,
            resources: &resources,
            constraints: &[],
        };
        let mut s = Schedule::new();
        s.add_assignment(Assignment::new("J1-1", "J1", "A", 0, 1_000));
        s.add_assignment(Assignment::new("J1-2", "J1", "B", 1_000, 2_000));
        let v = check_schedule(&s, &input);
        assert_eq!(v.len(), 1, "{v:?}");
        assert_eq!(v[0].violation_type, ViolationType::EarlyStart);
    }

    /// How long [`check_schedule`] takes on `n` jobs of two steps on twenty machines, laid one
    /// after the other: the time should grow with `n`, not with its square. A measurement:
    /// `cargo test --release --lib check_at_scale -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement: run it in release"]
    fn check_at_scale() {
        use crate::models::{Activity, ResourceRequirement};
        for n in [2_000usize, 4_000, 8_000, 16_000] {
            let resources: Vec<Resource> = (0..20)
                .map(|k| Resource::new(format!("M{k}"), "Machine"))
                .collect();
            let tasks: Vec<Task> = (0..n)
                .map(|i| {
                    let mut task = Task::new(format!("J{i}")).with_deadline(50_000_000);
                    for s in 0..2 {
                        task = task.with_activity(
                            Activity::new(format!("J{i}-{s}"), format!("J{i}"), s)
                                .with_process_time(1_000)
                                .with_requirement(ResourceRequirement::new("Machine")),
                        );
                    }
                    task
                })
                .collect();
            let mut schedule = Schedule::new();
            for (k, task) in tasks.iter().enumerate() {
                for (s, activity) in task.activities.iter().enumerate() {
                    // The second steps all after the first ones.
                    let slot = (s * n + k) as i64;
                    let at = slot / 20 * 1_000;
                    schedule.add_assignment(Assignment::new(
                        &activity.id,
                        &task.id,
                        format!("M{}", slot % 20),
                        at,
                        at + 1_000,
                    ));
                }
            }
            let input = FeasibilityInput {
                tasks: &tasks,
                resources: &resources,
                constraints: &[],
            };
            let started = std::time::Instant::now();
            let violations = check_schedule(&schedule, &input);
            eprintln!(
                "n={n:>6} assignments={:>6} check {:>7.3} s  ({} violations)",
                schedule.assignments.len(),
                started.elapsed().as_secs_f64(),
                violations.len()
            );
        }
    }
}
