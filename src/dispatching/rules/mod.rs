//! Built-in dispatching rules.
//!
//! # Categories
//!
//! - **Time-based**: SPT, LPT, LWKR, MWKR, WSPT
//! - **Due-date**: EDD, MST, CR, SRO, ATC
//! - **Queue/Load**: FIFO, WINQ, LPUL
//! - **Priority**: PRIORITY
//!
//! # Score Convention
//! All rules return lower scores for higher priority tasks.
//!
//! # References
//! - Pinedo (2016), "Scheduling: Theory, Algorithms, and Systems", Ch. 4
//! - Haupt (1989), "A Survey of Priority Rule-Based Scheduling"

use super::{ContextFields, DispatchingRule, RuleScore, SchedulingContext};
use crate::models::Task;

// ======================== Time-based rules ========================

/// Shortest Processing Time.
///
/// Prioritizes the shorter imminent operation
/// ([`SchedulingContext::processing_time_ms`] — the whole task when the
/// context names no imminent activity).
/// Minimizes average flow time and WIP (Work-In-Process).
///
/// # Reference
/// Smith (1956), optimal for minimizing mean flow time on single machine.
#[derive(Debug, Clone, Copy)]
pub struct Spt;

impl DispatchingRule for Spt {
    fn name(&self) -> &'static str {
        "SPT"
    }

    fn reads(&self) -> ContextFields {
        ContextFields::IMMINENT_ACTIVITY
    }

    fn evaluate(&self, task: &Task, context: &SchedulingContext) -> RuleScore {
        context.processing_time_ms(task) as f64
    }

    fn description(&self) -> &'static str {
        "Shortest Processing Time"
    }
}

/// Longest Processing Time.
///
/// Prioritizes the longer imminent operation.
/// Useful for load balancing in parallel machine environments.
#[derive(Debug, Clone, Copy)]
pub struct Lpt;

impl DispatchingRule for Lpt {
    fn name(&self) -> &'static str {
        "LPT"
    }

    fn reads(&self) -> ContextFields {
        ContextFields::IMMINENT_ACTIVITY
    }

    fn evaluate(&self, task: &Task, context: &SchedulingContext) -> RuleScore {
        -(context.processing_time_ms(task) as f64)
    }

    fn description(&self) -> &'static str {
        "Longest Processing Time"
    }
}

/// Least Work Remaining.
///
/// Prioritizes tasks closer to completion. Uses `context.remaining_work`
/// if available, falls back to total duration.
#[derive(Debug, Clone, Copy)]
pub struct Lwkr;

impl DispatchingRule for Lwkr {
    fn name(&self) -> &'static str {
        "LWKR"
    }

    fn reads(&self) -> ContextFields {
        ContextFields::REMAINING_WORK
    }

    fn evaluate(&self, task: &Task, context: &SchedulingContext) -> RuleScore {
        context.remaining_work_ms(task) as f64
    }

    fn description(&self) -> &'static str {
        "Least Work Remaining"
    }
}

/// Most Work Remaining.
///
/// Prioritizes tasks with the most remaining work.
/// Prevents starvation of long tasks.
#[derive(Debug, Clone, Copy)]
pub struct Mwkr;

impl DispatchingRule for Mwkr {
    fn name(&self) -> &'static str {
        "MWKR"
    }

    fn reads(&self) -> ContextFields {
        ContextFields::REMAINING_WORK
    }

    fn evaluate(&self, task: &Task, context: &SchedulingContext) -> RuleScore {
        let remaining = context.remaining_work_ms(task);
        -(remaining as f64)
    }

    fn description(&self) -> &'static str {
        "Most Work Remaining"
    }
}

/// The processing time a ratio `w / p` is taken with when `p` is 0: short
/// enough that such a job comes before every job that takes time, and those
/// among themselves by weight, with the score still finite.
const NO_TIME: f64 = 1e-300;

/// Weighted Shortest Processing Time.
///
/// Prioritizes by the ratio of weight to processing time, `w_j / p_j`,
/// reading `w_j` from [`Task::weight`] and `p_j` from the imminent operation. Doubling a task's weight never moves
/// it later, and neither does shortening its operation: one that takes no time
/// goes first.
///
/// # Reference
/// Smith (1956), optimal for minimizing weighted mean flow time.
#[derive(Debug, Clone, Copy)]
pub struct Wspt;

impl DispatchingRule for Wspt {
    fn name(&self) -> &'static str {
        "WSPT"
    }

    fn reads(&self) -> ContextFields {
        ContextFields::IMMINENT_ACTIVITY
    }

    fn evaluate(&self, task: &Task, context: &SchedulingContext) -> RuleScore {
        let processing_time = (context.processing_time_ms(task) as f64).max(NO_TIME);
        -(task.weight / processing_time) // Higher ratio = higher priority → negate
    }

    fn description(&self) -> &'static str {
        "Weighted Shortest Processing Time"
    }
}

// ======================== Due-date rules ========================

/// Earliest Due Date.
///
/// Prioritizes tasks with earlier deadlines. Tasks without deadlines
/// are assigned lowest priority.
///
/// # Reference
/// Jackson (1955), optimal for minimizing maximum lateness on single machine.
#[derive(Debug, Clone, Copy)]
pub struct Edd;

impl DispatchingRule for Edd {
    fn name(&self) -> &'static str {
        "EDD"
    }

    fn reads(&self) -> ContextFields {
        ContextFields::NONE
    }

    fn evaluate(&self, task: &Task, _context: &SchedulingContext) -> RuleScore {
        task.deadline.map(|d| d as f64).unwrap_or(f64::MAX)
    }

    fn description(&self) -> &'static str {
        "Earliest Due Date"
    }
}

/// Minimum Slack Time.
///
/// Slack = (deadline - current_time) - remaining_work.
/// Prioritizes tasks with least slack (most urgent).
///
/// Tasks without deadlines get maximum slack (lowest priority).
#[derive(Debug, Clone, Copy)]
pub struct Mst;

impl DispatchingRule for Mst {
    fn name(&self) -> &'static str {
        "MST"
    }

    fn reads(&self) -> ContextFields {
        ContextFields::REMAINING_WORK
    }

    fn evaluate(&self, task: &Task, context: &SchedulingContext) -> RuleScore {
        let deadline = match task.deadline {
            Some(d) => d,
            None => return f64::MAX,
        };

        let remaining = context.remaining_work_ms(task);

        let time_until_deadline = deadline - context.current_time_ms;
        (time_until_deadline - remaining) as f64
    }

    fn description(&self) -> &'static str {
        "Minimum Slack Time"
    }
}

/// Critical Ratio.
///
/// CR = (deadline - current_time) / remaining_work.
/// - CR < 1.0: behind schedule
/// - CR = 1.0: on track
/// - CR > 1.0: ahead of schedule
///
/// Prioritizes tasks with lowest CR (most behind). A task with no work left to
/// time takes the ratio's limit: first once its deadline has passed, 0 at the
/// deadline, last before it.
#[derive(Debug, Clone, Copy)]
pub struct Cr;

impl DispatchingRule for Cr {
    fn name(&self) -> &'static str {
        "CR"
    }

    fn reads(&self) -> ContextFields {
        ContextFields::REMAINING_WORK
    }

    fn evaluate(&self, task: &Task, context: &SchedulingContext) -> RuleScore {
        let deadline = match task.deadline {
            Some(d) => d,
            None => return f64::MAX,
        };

        let remaining = context.remaining_work_ms(task);

        let time_until_deadline = (deadline - context.current_time_ms) as f64;
        if remaining <= 0 {
            return match time_until_deadline {
                t if t > 0.0 => f64::MAX,
                t if t < 0.0 => f64::MIN,
                _ => 0.0,
            };
        }
        time_until_deadline / remaining as f64
    }

    fn description(&self) -> &'static str {
        "Critical Ratio"
    }
}

/// Slack per Remaining Operations.
///
/// S/RO = slack / remaining_operation_count.
/// Accounts for the number of remaining steps, not just total work.
#[derive(Debug, Clone, Copy)]
pub struct Sro;

impl DispatchingRule for Sro {
    fn name(&self) -> &'static str {
        "S/RO"
    }

    fn reads(&self) -> ContextFields {
        ContextFields::REMAINING_WORK.union(ContextFields::IMMINENT_ACTIVITY)
    }

    fn evaluate(&self, task: &Task, context: &SchedulingContext) -> RuleScore {
        let deadline = match task.deadline {
            Some(d) => d,
            None => return f64::MAX,
        };

        let remaining_work = context.remaining_work_ms(task);

        let op_count = context.remaining_operations(task).max(1);
        let slack = (deadline - context.current_time_ms - remaining_work) as f64;
        slack / op_count as f64
    }

    fn description(&self) -> &'static str {
        "Slack per Remaining Operations"
    }
}

/// Apparent Tardiness Cost.
///
/// Combines WSPT with deadline urgency using an exponential function:
/// `(w / p) · exp(−max(0, d − t − W) / (k · p̄))`, where `p` is the imminent
/// operation, `W` the work left on the task (the imminent operation
/// included) and `p̄` the average imminent operation of the tasks competing
/// at this decision. Without those in the context, `p` = `W` = the whole
/// task and `p̄` = `p`. An operation that takes no time goes first, as in WSPT.
/// The parameter `k` controls the balance:
/// - k > 2: more SPT-like (processing time dominates)
/// - k < 2: more EDD-like (deadline dominates)
///
/// # Reference
/// Vepsalainen & Morton (1987), "Priority Rules for Job Shops with
/// Weighted Tardiness Costs"
#[derive(Debug, Clone, Copy)]
pub struct Atc {
    /// Lookahead parameter (default: 2.0).
    pub k: f64,
}

impl Default for Atc {
    fn default() -> Self {
        Self { k: 2.0 }
    }
}

impl Atc {
    /// Creates an ATC rule with custom k parameter.
    pub fn with_k(k: f64) -> Self {
        Self { k }
    }
}

impl DispatchingRule for Atc {
    fn name(&self) -> &'static str {
        "ATC"
    }

    fn reads(&self) -> ContextFields {
        ContextFields::IMMINENT_ACTIVITY
            .union(ContextFields::REMAINING_WORK)
            .union(ContextFields::AVERAGE_PROCESSING_TIME)
    }

    fn evaluate(&self, task: &Task, context: &SchedulingContext) -> RuleScore {
        let processing_time = (context.processing_time_ms(task) as f64).max(NO_TIME);

        let weight = task.weight;

        let deadline = match task.deadline {
            Some(d) => d as f64,
            None => return -(weight / processing_time), // Fallback to WSPT
        };

        let slack =
            deadline - context.remaining_work_ms(task) as f64 - context.current_time_ms as f64;
        let p_avg = context
            .average_processing_time
            .unwrap_or(processing_time)
            .max(1.0);

        let urgency = if slack <= 0.0 {
            1.0
        } else {
            (-slack / (self.k * p_avg)).exp()
        };

        -(weight / processing_time * urgency) // Higher ATC = higher priority → negate
    }

    fn description(&self) -> &'static str {
        "Apparent Tardiness Cost"
    }
}

// ======================== Queue/Load rules ========================

/// First In First Out.
///
/// Prioritizes tasks by arrival time. Uses `context.arrival_times`
/// or falls back to `task.release_time`.
#[derive(Debug, Clone, Copy)]
pub struct Fifo;

impl DispatchingRule for Fifo {
    fn name(&self) -> &'static str {
        "FIFO"
    }

    fn reads(&self) -> ContextFields {
        ContextFields::ARRIVALS
    }

    fn evaluate(&self, task: &Task, context: &SchedulingContext) -> RuleScore {
        context
            .arrival_times
            .get(&task.id)
            .copied()
            .unwrap_or_else(|| task.release_time.unwrap_or(0)) as f64
    }

    fn description(&self) -> &'static str {
        "First In First Out"
    }
}

/// Work In Next Queue.
///
/// Prioritizes tasks whose next resource has the shortest queue.
/// Uses `context.next_queue_length` (0 when absent — the last operation has
/// no next queue).
#[derive(Debug, Clone, Copy)]
pub struct Winq;

impl DispatchingRule for Winq {
    fn name(&self) -> &'static str {
        "WINQ"
    }

    fn reads(&self) -> ContextFields {
        ContextFields::NEXT_QUEUE
    }

    fn evaluate(&self, task: &Task, context: &SchedulingContext) -> RuleScore {
        context
            .next_queue_length
            .get(&task.id)
            .copied()
            .unwrap_or(0) as f64
    }

    fn description(&self) -> &'static str {
        "Work In Next Queue"
    }
}

/// Least Planned Utilization Level.
///
/// Prioritizes tasks whose candidate resources have the lowest utilization.
/// Uses `context.resource_utilization` and the imminent activity's
/// requirements (the first activity when the context names none).
#[derive(Debug, Clone, Copy)]
pub struct Lpul;

impl DispatchingRule for Lpul {
    fn name(&self) -> &'static str {
        "LPUL"
    }

    fn reads(&self) -> ContextFields {
        ContextFields::IMMINENT_ACTIVITY.union(ContextFields::UTILIZATION)
    }

    fn evaluate(&self, task: &Task, context: &SchedulingContext) -> RuleScore {
        if let Some(activity) = context.imminent(task).or(task.activities.first()) {
            let min_util = activity
                .resource_requirements
                .iter()
                .flat_map(|req| req.candidates.iter())
                .filter_map(|res_id| context.resource_utilization.get(res_id))
                .copied()
                .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

            min_util.unwrap_or(0.0)
        } else {
            0.0
        }
    }

    fn description(&self) -> &'static str {
        "Least Planned Utilization Level"
    }
}

// ======================== Priority-based rule ========================

/// Simple priority rule.
///
/// Prioritizes tasks with higher `task.priority` values.
/// (Negated because lower score = higher priority in convention.)
#[derive(Debug, Clone, Copy)]
pub struct Priority;

impl DispatchingRule for Priority {
    fn name(&self) -> &'static str {
        "PRIORITY"
    }

    fn reads(&self) -> ContextFields {
        ContextFields::NONE
    }

    fn evaluate(&self, task: &Task, _context: &SchedulingContext) -> RuleScore {
        -(task.priority as f64)
    }

    fn description(&self) -> &'static str {
        "Task Priority"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Activity, ActivityDuration, ResourceRequirement};

    /// A rule that says it reads some of the context scores the same on that part alone: what a
    /// scheduler builds for it is all it sees. Checked on random tasks and contexts for every
    /// rule here, since a rule reading what it did not declare would see an empty context and
    /// quietly rank by its fallback.
    #[test]
    fn a_rule_scores_the_same_on_the_part_of_the_context_it_declares() {
        let rules: Vec<Box<dyn DispatchingRule>> = vec![
            Box::new(Spt),
            Box::new(Lpt),
            Box::new(Lwkr),
            Box::new(Mwkr),
            Box::new(Wspt),
            Box::new(Edd),
            Box::new(Mst),
            Box::new(Cr),
            Box::new(Sro),
            Box::new(Atc::default()),
            Box::new(Fifo),
            Box::new(Winq),
            Box::new(Lpul),
            Box::new(Priority),
        ];
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        for _ in 0..400 {
            let activities = 1 + next(3) as usize;
            let mut task = Task::new("T")
                .with_priority(next(5) as i32)
                .with_weight(1.0 + next(4) as f64)
                .with_release_time(next(50) as i64 * 10);
            if next(4) != 0 {
                task = task.with_deadline(1_000 + next(5_000) as i64);
            }
            for s in 0..activities {
                task = task.with_activity(
                    Activity::new(format!("T-{s}"), "T", s as i32)
                        .with_process_time(50 + next(900) as i64)
                        .with_requirement(ResourceRequirement::new("Machine").with_candidates(
                            vec![format!("R{}", next(3)), format!("R{}", next(3))],
                        )),
                );
            }
            let mut context = SchedulingContext::at_time(next(2_000) as i64)
                .with_remaining_work("T", next(3_000) as i64)
                .with_next_queue("T", next(9) as usize)
                .with_arrival_time("T", next(1_500) as i64)
                .with_average_processing_time(50.0 + next(700) as f64)
                .with_imminent_activity("T", next(activities as u64) as usize);
            for r in 0..3 {
                context = context.with_utilization(format!("R{r}"), next(100) as f64 / 100.0);
            }
            for rule in &rules {
                let all = rule.evaluate(&task, &context);
                let part = rule.evaluate(&task, &context.restricted_to(rule.reads()));
                assert!(
                    all.to_bits() == part.to_bits(),
                    "{} scored {all} on the whole context and {part} on what it declares",
                    rule.name()
                );
            }
        }
    }

    fn make_task(id: &str, duration_ms: i64, deadline: Option<i64>, priority: i32) -> Task {
        let mut task = Task::new(id).with_priority(priority).with_activity(
            Activity::new(format!("{id}_O1"), id, 0)
                .with_duration(ActivityDuration::fixed(duration_ms)),
        );
        task.deadline = deadline;
        task
    }

    #[test]
    fn test_spt() {
        let ctx = SchedulingContext::at_time(0);
        let short = make_task("short", 1000, None, 0);
        let long = make_task("long", 5000, None, 0);
        assert!(Spt.evaluate(&short, &ctx) < Spt.evaluate(&long, &ctx));
    }

    #[test]
    fn test_lpt() {
        let ctx = SchedulingContext::at_time(0);
        let short = make_task("short", 1000, None, 0);
        let long = make_task("long", 5000, None, 0);
        assert!(Lpt.evaluate(&long, &ctx) < Lpt.evaluate(&short, &ctx));
    }

    #[test]
    fn test_lwkr_with_context() {
        let ctx = SchedulingContext::at_time(0)
            .with_remaining_work("almost_done", 100)
            .with_remaining_work("lots_left", 5000);

        let t1 = make_task("almost_done", 10000, None, 0);
        let t2 = make_task("lots_left", 10000, None, 0);
        assert!(Lwkr.evaluate(&t1, &ctx) < Lwkr.evaluate(&t2, &ctx));
    }

    #[test]
    fn test_lwkr_fallback() {
        let ctx = SchedulingContext::at_time(0); // No remaining_work data
        let t1 = make_task("short", 1000, None, 0);
        let t2 = make_task("long", 5000, None, 0);
        assert!(Lwkr.evaluate(&t1, &ctx) < Lwkr.evaluate(&t2, &ctx));
    }

    #[test]
    fn test_mwkr() {
        let ctx = SchedulingContext::at_time(0)
            .with_remaining_work("a", 100)
            .with_remaining_work("b", 5000);
        let t1 = make_task("a", 10000, None, 0);
        let t2 = make_task("b", 10000, None, 0);
        assert!(Mwkr.evaluate(&t2, &ctx) < Mwkr.evaluate(&t1, &ctx));
    }

    #[test]
    fn test_wspt() {
        let ctx = SchedulingContext::at_time(0);
        // Heavy + short → highest w/p; light + long → lowest
        let heavy_short = make_task("hs", 1000, None, 0).with_weight(10.0);
        let light_long = make_task("ll", 5000, None, 0).with_weight(1.0);
        assert!(Wspt.evaluate(&heavy_short, &ctx) < Wspt.evaluate(&light_long, &ctx));
    }

    #[test]
    fn wspt_follows_smiths_ratio_not_priority() {
        // Smith's rule: p/w ascending. A: 4/10 = 0.4, B: 2/1 = 2 → A first,
        // although B is shorter and carries the higher `priority`.
        let ctx = SchedulingContext::at_time(0);
        let a = make_task("A", 4000, None, 0).with_weight(10.0);
        let b = make_task("B", 2000, None, 100).with_weight(1.0);
        assert!(Wspt.evaluate(&a, &ctx) < Wspt.evaluate(&b, &ctx));
        // Swapping the weights swaps the order.
        let a = a.with_weight(1.0);
        let b = b.with_weight(10.0);
        assert!(Wspt.evaluate(&b, &ctx) < Wspt.evaluate(&a, &ctx));
    }

    #[test]
    fn atc_prefers_the_heavier_of_two_otherwise_equal_tasks() {
        let ctx = SchedulingContext::at_time(0).with_average_processing_time(2000.0);
        let atc = Atc::default();
        let heavy = make_task("heavy", 1000, Some(5000), 0).with_weight(3.0);
        let light = make_task("light", 1000, Some(5000), 0).with_weight(1.0);
        assert!(atc.evaluate(&heavy, &ctx) < atc.evaluate(&light, &ctx));
        // Without deadlines ATC falls back to WSPT, which also prefers weight.
        let heavy = make_task("heavy", 1000, None, 0).with_weight(3.0);
        let light = make_task("light", 1000, None, 0).with_weight(1.0);
        assert!(atc.evaluate(&heavy, &ctx) < atc.evaluate(&light, &ctx));
    }

    proptest::proptest! {
        /// Raising a task's weight never makes WSPT or ATC rank it later.
        #[test]
        fn more_weight_never_ranks_later(
            p in 1i64..100_000,
            w in 0.001f64..1_000.0,
            factor in 1.0f64..100.0,
            deadline in proptest::option::of(0i64..200_000),
            now in 0i64..100_000,
        ) {
            let ctx = SchedulingContext::at_time(now).with_average_processing_time(5000.0);
            let base = make_task("t", p, deadline, 0).with_weight(w);
            let heavier = make_task("t", p, deadline, 0).with_weight(w * factor);
            proptest::prop_assert!(Wspt.evaluate(&heavier, &ctx) <= Wspt.evaluate(&base, &ctx));
            let atc = Atc::default();
            proptest::prop_assert!(atc.evaluate(&heavier, &ctx) <= atc.evaluate(&base, &ctx));
        }
    }

    #[test]
    fn test_edd() {
        let ctx = SchedulingContext::at_time(0);
        let early = make_task("early", 1000, Some(10_000), 0);
        let late = make_task("late", 1000, Some(50_000), 0);
        let none = make_task("none", 1000, None, 0);
        assert!(Edd.evaluate(&early, &ctx) < Edd.evaluate(&late, &ctx));
        assert!(Edd.evaluate(&late, &ctx) < Edd.evaluate(&none, &ctx));
    }

    #[test]
    fn test_mst() {
        let ctx = SchedulingContext::at_time(1000);
        // Deadline 5000, remaining 3000 → slack = (5000-1000)-3000 = 1000
        let urgent = make_task("urgent", 3000, Some(5000), 0);
        // Deadline 50000, remaining 3000 → slack = (50000-1000)-3000 = 46000
        let relaxed = make_task("relaxed", 3000, Some(50000), 0);
        assert!(Mst.evaluate(&urgent, &ctx) < Mst.evaluate(&relaxed, &ctx));
    }

    #[test]
    fn test_cr() {
        let ctx = SchedulingContext::at_time(1000);
        // Deadline 4000, remaining 3000 → CR = (4000-1000)/3000 = 1.0
        let on_track = make_task("on_track", 3000, Some(4000), 0);
        // Deadline 10000, remaining 3000 → CR = (10000-1000)/3000 = 3.0
        let ahead = make_task("ahead", 3000, Some(10000), 0);
        assert!(Cr.evaluate(&on_track, &ctx) < Cr.evaluate(&ahead, &ctx));
    }

    #[test]
    fn test_cr_behind_schedule() {
        let ctx = SchedulingContext::at_time(5000);
        // Deadline 4000 at t=5000 → CR = (4000-5000)/3000 = -0.33 (negative = behind)
        let behind = make_task("behind", 3000, Some(4000), 0);
        let normal = make_task("normal", 3000, Some(20000), 0);
        assert!(Cr.evaluate(&behind, &ctx) < Cr.evaluate(&normal, &ctx));
    }

    #[test]
    fn test_sro() {
        let ctx = SchedulingContext::at_time(0);
        let few_ops = make_task("few", 1000, Some(5000), 0); // 1 op, slack=4000, S/RO=4000
                                                             // Task with 3 activities
        let mut many_ops = Task::new("many").with_priority(0);
        many_ops.deadline = Some(5000);
        for i in 0..3 {
            many_ops.activities.push(
                Activity::new(format!("many_O{i}"), "many", i)
                    .with_duration(ActivityDuration::fixed(333)),
            );
        }
        // slack = 5000-0-999 = 4001, S/RO = 4001/3 ≈ 1333
        assert!(Sro.evaluate(&many_ops, &ctx) < Sro.evaluate(&few_ops, &ctx));
    }

    #[test]
    fn test_atc() {
        let ctx = SchedulingContext::at_time(0).with_average_processing_time(2000.0);
        let atc = Atc::default();
        let urgent = make_task("urgent", 1000, Some(2000), 0); // Tight deadline
        let relaxed = make_task("relaxed", 1000, Some(100_000), 0); // Loose deadline
                                                                    // Urgent has higher ATC score → lower (more negative) return
        assert!(atc.evaluate(&urgent, &ctx) < atc.evaluate(&relaxed, &ctx));
    }

    #[test]
    fn test_atc_no_deadline() {
        let ctx = SchedulingContext::at_time(0);
        let atc = Atc::default();
        let no_dl = make_task("no_dl", 1000, None, 0);
        // Falls back to WSPT
        assert!(atc.evaluate(&no_dl, &ctx).is_finite());
    }

    #[test]
    fn test_fifo() {
        let ctx = SchedulingContext::at_time(5000)
            .with_arrival_time("first", 1000)
            .with_arrival_time("second", 3000);
        let t1 = make_task("first", 2000, None, 0);
        let t2 = make_task("second", 2000, None, 0);
        assert!(Fifo.evaluate(&t1, &ctx) < Fifo.evaluate(&t2, &ctx));
    }

    #[test]
    fn test_fifo_fallback() {
        let ctx = SchedulingContext::at_time(0);
        let mut t1 = make_task("t1", 1000, None, 0);
        t1.release_time = Some(500);
        let mut t2 = make_task("t2", 1000, None, 0);
        t2.release_time = Some(1000);
        assert!(Fifo.evaluate(&t1, &ctx) < Fifo.evaluate(&t2, &ctx));
    }

    #[test]
    fn test_winq() {
        let ctx = SchedulingContext::at_time(0)
            .with_next_queue("short_q", 2)
            .with_next_queue("long_q", 10);
        let t1 = make_task("short_q", 1000, None, 0);
        let t2 = make_task("long_q", 1000, None, 0);
        assert!(Winq.evaluate(&t1, &ctx) < Winq.evaluate(&t2, &ctx));
    }

    #[test]
    fn test_lpul() {
        let ctx = SchedulingContext::at_time(0)
            .with_utilization("M1", 0.3)
            .with_utilization("M2", 0.9);

        let t1 = Task::new("t1").with_activity(
            Activity::new("t1_O1", "t1", 0)
                .with_process_time(1000)
                .with_requirement(
                    ResourceRequirement::new("Machine").with_candidates(vec!["M1".into()]),
                ),
        );
        let t2 = Task::new("t2").with_activity(
            Activity::new("t2_O1", "t2", 0)
                .with_process_time(1000)
                .with_requirement(
                    ResourceRequirement::new("Machine").with_candidates(vec!["M2".into()]),
                ),
        );

        assert!(Lpul.evaluate(&t1, &ctx) < Lpul.evaluate(&t2, &ctx));
    }

    #[test]
    fn test_priority() {
        let ctx = SchedulingContext::at_time(0);
        let high = make_task("high", 1000, None, 100);
        let low = make_task("low", 1000, None, 1);
        assert!(Priority.evaluate(&high, &ctx) < Priority.evaluate(&low, &ctx));
    }

    /// Weighted by `w / p`, a job never moves back when its time shrinks, down
    /// to none; among jobs that take no time the heavier goes first.
    #[test]
    fn taking_less_time_never_moves_a_job_back() {
        let job = |ms: i64, weight: f64, deadline: Option<i64>| {
            let mut task = Task::new("T").with_weight(weight).with_activity(
                Activity::new("O", "T", 0).with_duration(ActivityDuration::fixed(ms)),
            );
            task.deadline = deadline;
            task
        };
        let rules: [Box<dyn DispatchingRule>; 3] =
            [Box::new(Spt), Box::new(Wspt), Box::new(Atc::default())];
        let context = SchedulingContext::at_time(1_000);
        for rule in &rules {
            for weight in [0.0, 0.5, 1.0, 1e6] {
                for deadline in [None, Some(500), Some(1_000)] {
                    let scores: Vec<f64> = [0, 1, 10, 1_000]
                        .map(|ms| rule.evaluate(&job(ms, weight, deadline), &context))
                        .to_vec();
                    assert!(
                        scores.windows(2).all(|s| s[0] <= s[1]) && scores[0].is_finite(),
                        "{} {weight} {deadline:?}: {scores:?}",
                        rule.name()
                    );
                }
            }
        }
        for rule in &rules[1..] {
            assert!(
                rule.evaluate(&job(0, 2.0, None), &context)
                    < rule.evaluate(&job(0, 1.0, None), &context)
            );
        }
    }

    #[test]
    fn a_task_with_no_work_left_takes_the_critical_ratios_limit() {
        let ratio = |deadline: i64, left: i64| {
            let context = SchedulingContext::at_time(1_000).with_remaining_work("T", left);
            Cr.evaluate(&Task::new("T").with_deadline(deadline), &context)
        };
        assert!(ratio(900, 0) < ratio(900, 1));
        assert_eq!(ratio(1_000, 0), ratio(1_000, 1));
        assert!(ratio(1_100, 0) > ratio(1_100, 1));
    }
}
