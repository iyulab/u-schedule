//! Searching the order dispatching takes the tasks in by small moves.
//!
//! Every activity is ranked by its slack -- its task's deadline less a multiple of the work the
//! task has left -- plus a number of ms for its task. The numbers are searched one move at a
//! time: a few tasks are moved, and the move is kept unless it costs more over the scenarios.
//! A move that looks worse on the first scenarios is dropped without placing the others (a
//! race, as in Birattari et al. 2002), so most of the placements go to moves that may be kept.
//! The numbers mean the same tomorrow as today: a search may begin from the last one's.
//! The README shows it in use.
//!
//! # Reference
//! Birattari, Stützle, Paquete & Varrentrapp (2002), "A racing algorithm for configuring
//! metaheuristics", GECCO.

use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use u_metaheur::ConfigError;

use super::search::same_work;
use super::simple::Laid;
use super::SimpleScheduler;
use crate::models::Activity;
use crate::Problem;

/// How tasks are ranked: by slack, and how far each is moved from there.
#[derive(Debug, Clone, PartialEq)]
pub struct Ranking {
    /// The multiple of the work left that is taken off the deadline. Below 0 the least work left
    /// comes first: what is best where most of the work is late whatever is done.
    pub work_weight: f64,
    /// By task, in the problem's order: later by this many ms (earlier if negative). A task
    /// without a deadline comes after all that have one, wherever it is moved.
    ///
    /// To begin the next search where tasks have since been finished, leave their numbers out,
    /// so that there is again one for each task of that problem, in its order.
    pub moved_ms: Vec<f64>,
}

/// What a [`MoveSearch`] found.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct MoveResult {
    /// The best ranking: what the next search of the same work may begin from.
    pub ranking: Ranking,
    /// Every activity by that ranking, the one to take first first: what
    /// [`SimpleScheduler::with_decision_order`] follows.
    pub order: Vec<String>,
    /// The mean total tardiness (ms) of following `order` in the scenarios kept back, over those
    /// in which every activity found a place (0 if there is none).
    pub cost: f64,
    /// In how many of the scenarios kept back an activity found no place. A ranking that leaves
    /// something out in fewer of them is better, whatever it costs in the others.
    pub left_out: usize,
    /// Moves tried, and how many of them were kept.
    pub moves_tried: usize,
    pub moves_kept: usize,
}

/// Searches the order a [`SimpleScheduler`] takes the tasks in for the least mean total
/// tardiness over scenarios, by moving a few tasks at a time.
#[derive(Debug, Clone)]
pub struct MoveSearch {
    scheduler: SimpleScheduler,
    placements: usize,
    reach_ms: f64,
    most: usize,
    runs: usize,
    race: Option<f64>,
    shared: bool,
    seed: u64,
}

impl MoveSearch {
    /// A search that places `placements` schedules, over all scenarios and runs, and moves a task
    /// by up to `reach_ms` at once. `scheduler` gives the setups and pins; its rules are not asked.
    pub fn new(scheduler: SimpleScheduler, placements: usize, reach_ms: f64) -> Self {
        Self {
            scheduler,
            placements,
            reach_ms,
            most: 4,
            runs: 4,
            race: Some(1.0),
            shared: false,
            seed: 0,
        }
    }

    /// The most tasks moved at once. 4 unless set.
    pub fn with_most_moved(mut self, tasks: usize) -> Self {
        self.most = tasks;
        self
    }

    /// Searches `runs` times from the same ranking, each with its part of the placements; the one
    /// that does best on the scenarios kept back wins. 4 unless set.
    pub fn with_runs(mut self, runs: usize) -> Self {
        self.runs = runs;
        self
    }

    /// Drops a move that, after 4, 8, 16, … scenarios, costs more than what it would replace by
    /// this many standard errors. `None`: only once it cannot win any more. 1 unless set.
    pub fn with_race(mut self, standard_errors: Option<f64>) -> Self {
        self.race = standard_errors;
        self
    }

    /// Lets every run see all the scenarios, instead of each an equal part of them.
    pub fn with_shared_scenarios(mut self) -> Self {
        self.shared = true;
        self
    }

    /// The seed of the moves. 0 unless set.
    pub fn with_seed(mut self, seed: u64) -> Self {
        self.seed = seed;
        self
    }

    /// Searches `problem` from `start_time_ms`.
    ///
    /// `scenarios` and `kept_back` are the same work with other times, calendars or resources. They
    /// are taken one at a time, and of each only what placing it needs is kept. The moves are
    /// judged on `scenarios`; the choice of where to begin -- the best of `begin` and of slack
    /// alone at nine weights -- and the choice between the runs are made on `kept_back`.
    /// Deadlines are the problem's.
    ///
    /// # Errors
    /// Either set is empty, or a scenario does not have the problem's tasks and activities in the
    /// same order; a ranking to begin from does not have one finite number per task; or a setting
    /// is out of range.
    pub fn search_across(
        &self,
        problem: &Problem,
        scenarios: impl IntoIterator<Item = Problem>,
        kept_back: impl IntoIterator<Item = Problem>,
        start_time_ms: i64,
        begin: &[Ranking],
    ) -> Result<MoveResult, ConfigError> {
        self.check()?;
        let tasks = problem.tasks();
        let finite =
            |r: &Ranking| r.work_weight.is_finite() && r.moved_ms.iter().all(|m| m.is_finite());
        if let Some(k) = (begin.iter()).position(|r| r.moved_ms.len() != tasks.len() || !finite(r))
        {
            return Err(ConfigError::Invalid {
                parameter: "begin",
                reason: format!("ranking {k} does not have one finite number for each task"),
            });
        }
        let seen = self.lay(problem, "scenarios", scenarios)?;
        let judge = self.lay(problem, "kept_back", kept_back)?;
        let floor = Floor::new(&self.scheduler, problem, start_time_ms);

        let weights = (0..9).map(|k| f64::from(k) * 0.5).chain([-0.5, -2.0]);
        let slack = weights.map(|work_weight| Ranking {
            work_weight,
            moved_ms: vec![0.0; tasks.len()],
        });
        let (from_cost, from) = (begin.iter().cloned().chain(slack))
            .map(|r| (floor.cost(&r, &judge), r))
            .min_by_key(|(cost, _)| *cost)
            .expect("the slack rankings at least");
        let (mut best, mut tried, mut kept) = ((from_cost, from.clone()), 0, 0);
        if from_cost > Cost::default() && !floor.dated.is_empty() {
            let share = (seen.len() / self.runs).max(1);
            for run in 0..self.runs {
                let sees = match self.shared {
                    true => &seen[..],
                    false => &seen[(run * share) % seen.len()..][..share],
                };
                let (ranking, t, k) = self.climb(&floor, sees, from.clone(), run);
                (tried, kept) = (tried + t, kept + k);
                let cost = floor.cost(&ranking, &judge);
                if cost < best.0 {
                    best = (cost, ranking);
                }
            }
        }

        let (cost, ranking) = best;
        let placed = judge.len() - cost.left_out;
        Ok(MoveResult {
            order: floor.order(&ranking),
            ranking,
            cost: cost.late as f64 / placed.max(1) as f64,
            left_out: cost.left_out,
            moves_tried: tried,
            moves_kept: kept,
        })
    }

    fn check(&self) -> Result<(), ConfigError> {
        let out_of_range = |parameter, got, range, min, exclusive_min| ConfigError::OutOfRange {
            parameter,
            min,
            max: None,
            exclusive_min,
            exclusive_max: None,
            got,
            range,
        };
        for (parameter, got) in [("runs", self.runs), ("most_moved", self.most)] {
            if got == 0 {
                return Err(out_of_range(parameter, 0.0, "at least 1", Some(1.0), None));
            }
        }
        if !(self.reach_ms.is_finite() && self.reach_ms > 0.0) {
            let (got, range) = (self.reach_ms, "a finite number above 0");
            return Err(out_of_range("reach_ms", got, range, None, Some(0.0)));
        }
        match self.race {
            Some(z) if z.is_nan() || z < 0.0 => {
                Err(out_of_range("race", z, "at least 0", Some(0.0), None))
            }
            _ => Ok(()),
        }
    }

    fn lay(
        &self,
        problem: &Problem,
        parameter: &'static str,
        scenarios: impl IntoIterator<Item = Problem>,
    ) -> Result<Vec<Laid>, ConfigError> {
        let invalid = |reason| ConfigError::Invalid { parameter, reason };
        let mut laid = Vec::new();
        for (k, scenario) in scenarios.into_iter().enumerate() {
            if !same_work(problem, &scenario) {
                return Err(invalid(format!(
                    "scenario {k} does not have the problem's tasks and activities, in the same order"
                )));
            }
            laid.push(Laid::of(scenario, &self.scheduler));
        }
        match laid.is_empty() {
            true => Err(invalid("at least one scenario is needed".to_string())),
            false => Ok(laid),
        }
    }

    /// One run: the ranking it ends with, and the moves tried and kept.
    fn climb(
        &self,
        floor: &Floor,
        seen: &[Laid],
        from: Ranking,
        run: usize,
    ) -> (Ranking, usize, usize) {
        let mut rng = StdRng::seed_from_u64(self.seed.wrapping_mul(1_000_003) + run as u64);
        let mut at = from;
        let keys = floor.keys(&at);
        let mut lates: Vec<Option<i64>> = seen.iter().map(|p| floor.late(&keys, p)).collect();
        let mut left = (self.placements / self.runs).saturating_sub(seen.len());
        let (mut tried, mut kept) = (0, 0);
        while left > 0 {
            let mut next = at.clone();
            for _ in 0..rng.random_range(1..=self.most) {
                let task = floor.dated[rng.random_range(0..floor.dated.len())];
                next.moved_ms[task] += rng.random_range(-self.reach_ms..=self.reach_ms);
            }
            tried += 1;
            let keys = floor.keys(&next);
            let to_beat: Cost = lates.iter().copied().collect();
            let (mut so_far, mut race) = (Cost::default(), Race::default());
            let mut found = Vec::with_capacity(seen.len());
            let worse = seen.iter().zip(&lates).any(|(p, &before)| {
                let late = floor.late(&keys, p);
                left = left.saturating_sub(1);
                found.push(late);
                so_far.add(late);
                race.add(late, before);
                // What is added only makes it worse.
                so_far > to_beat
                    || (found.len() < seen.len() && self.race.is_some_and(|z| race.lost(z)))
            });
            if !worse {
                (at, lates) = (next, found);
                kept += 1;
            }
        }
        (at, tried, kept)
    }
}

/// What following a ranking costs over scenarios: first in how many an activity found no place,
/// then the total tardiness in the others.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Cost {
    left_out: usize,
    late: i64,
}

impl Cost {
    fn add(&mut self, late: Option<i64>) {
        match late {
            Some(late) => self.late = self.late.saturating_add(late),
            None => self.left_out += 1,
        }
    }
}

impl FromIterator<Option<i64>> for Cost {
    fn from_iter<I: IntoIterator<Item = Option<i64>>>(lates: I) -> Self {
        lates.into_iter().fold(Self::default(), |mut cost, late| {
            cost.add(late);
            cost
        })
    }
}

/// How much later a move is than what it would replace, scenario by scenario.
#[derive(Default)]
struct Race {
    n: usize,
    sum: f64,
    square: f64,
    /// Whether either left something out: then lateness does not decide it.
    left_out: bool,
}

impl Race {
    fn add(&mut self, late: Option<i64>, before: Option<i64>) {
        self.n += 1;
        match (late, before) {
            (Some(late), Some(before)) => {
                let d = (late - before) as f64;
                (self.sum, self.square) = (self.sum + d, self.square + d * d);
            }
            _ => self.left_out = true,
        }
    }

    /// Whether, looked at after 4, 8, 16, … scenarios, it is later by `z` standard errors.
    fn lost(&self, z: f64) -> bool {
        let n = self.n as f64;
        let spread = || ((self.square - self.sum * self.sum / n) * n / (n - 1.0)).max(0.0);
        self.n >= 4 && self.n.is_power_of_two() && !self.left_out && self.sum > z * spread().sqrt()
    }
}

/// What ranking the activities of a problem reads, looked up once.
struct Floor<'a> {
    scheduler: &'a SimpleScheduler,
    problem: &'a Problem,
    /// Per task and activity: the work left from there on.
    left: Vec<Vec<f64>>,
    /// Per task; infinite without a deadline.
    due: Vec<f64>,
    /// The tasks with a deadline: moving another changes nothing.
    dated: Vec<usize>,
    start_ms: i64,
}

impl<'a> Floor<'a> {
    fn new(scheduler: &'a SimpleScheduler, problem: &'a Problem, start_ms: i64) -> Self {
        let tasks = problem.tasks();
        let left = (tasks.iter())
            .map(|t| {
                let mut left = t.total_duration_ms();
                let from = |a: &Activity| {
                    let here = left as f64;
                    left -= a.duration.total_ms();
                    here
                };
                t.activities.iter().map(from).collect()
            })
            .collect();
        Self {
            scheduler,
            problem,
            left,
            due: (tasks.iter())
                .map(|t| t.deadline.map_or(f64::INFINITY, |d| d as f64))
                .collect(),
            dated: (0..tasks.len())
                .filter(|&i| tasks[i].deadline.is_some())
                .collect(),
            start_ms,
        }
    }

    fn keys(&self, ranking: &Ranking) -> Vec<Vec<f64>> {
        (self.due.iter().zip(&ranking.moved_ms))
            .zip(&self.left)
            .map(|((due, moved), left)| {
                let of = |left: &f64| due + moved - ranking.work_weight * left;
                left.iter().map(of).collect()
            })
            .collect()
    }

    fn late(&self, keys: &[Vec<f64>], on: &Laid) -> Option<i64> {
        on.tardiness_ms(self.problem.tasks(), self.scheduler, keys, self.start_ms)
    }

    fn cost(&self, ranking: &Ranking, on: &[Laid]) -> Cost {
        let keys = self.keys(ranking);
        on.iter().map(|p| self.late(&keys, p)).collect()
    }

    fn order(&self, ranking: &Ranking) -> Vec<String> {
        let keys = self.keys(ranking);
        let mut order: Vec<(f64, &str)> = (self.problem.tasks().iter().zip(&keys))
            .flat_map(|(t, k)| t.activities.iter().zip(k).map(|(a, &k)| (k, a.id.as_str())))
            .collect();
        order.sort_by(|a, b| a.0.total_cmp(&b.0));
        order.into_iter().map(|(_, id)| id.to_string()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Activity, Calendar, Resource, ResourceRequirement, Task};

    /// Six machines in two shifts, tasks of four steps; `luck` stretches the times.
    fn shop(luck: u64) -> Problem {
        let draw = |k: u64| {
            let mut z = k.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            (z ^ (z >> 27)) >> 20
        };
        let shifts = |c: Calendar, day: i64| c.with_window(day * 100, day * 100 + 70);
        let machines = (0..6)
            .map(|m| {
                let calendar = (0..400).fold(Calendar::new("shifts"), shifts);
                Resource::new(format!("M{m}"), "Machine").with_calendar(calendar)
            })
            .collect();
        let tasks = (0..20u64)
            .map(|i| {
                let id = format!("T{i}");
                let task = Task::new(&id).with_deadline(100 + (draw(i + 1) % 500) as i64);
                (0..4u64).fold(task, |task, k| {
                    let time = 10 + draw(100 + 10 * i + k) % 40;
                    let time = time * (70 + draw(1_000 * luck + 10 * i + k) % 60) / 100;
                    let on = vec![format!("M{}", draw(7 * i + k) % 6)];
                    let on = ResourceRequirement::new("Machine").with_candidates(on);
                    let step = Activity::new(format!("{id}.{k}"), &id, k as i32);
                    task.with_activity(
                        step.with_process_time(time as i64)
                            .resumable()
                            .with_requirement(on),
                    )
                })
            })
            .collect();
        Problem::new(tasks, machines).expect("a valid problem")
    }

    fn search_of(placements: usize) -> MoveSearch {
        MoveSearch::new(SimpleScheduler::new(), placements, 200.0)
            .with_runs(2)
            .with_seed(3)
    }

    fn across(search: &MoveSearch, begin: &[Ranking], of: fn(u64) -> Problem) -> MoveResult {
        search
            .search_across(&of(0), (1..33).map(of), (900..916).map(of), 0, begin)
            .expect("a valid search")
    }

    /// With every task late from the start the least work first is best, and it is among the
    /// rankings a search begins from.
    #[test]
    fn a_search_begins_from_the_least_work_first_where_all_is_late() {
        let on = |i: i64| {
            let id = format!("T{i}");
            Task::new(&id).with_deadline(0).with_activity(
                Activity::new(format!("A{i}"), &id, 0)
                    .with_process_time(1 + i * 7 % 31)
                    .with_requirement(ResourceRequirement::new("Machine")),
            )
        };
        let machine = Resource::new("M", "Machine");
        let problem = Problem::new((0..30).map(on).collect(), vec![machine]).expect("valid");
        let found = search_of(0)
            .search_across(&problem, [problem.clone()], [problem.clone()], 0, &[])
            .expect("a valid search");
        let mut times: Vec<i64> = (0..30).map(|i| 1 + i * 7 % 31).collect();
        times.sort_unstable();
        let least: i64 = (1i64..).zip(times.iter().rev()).map(|(k, t)| k * t).sum();
        assert_eq!(found.cost, least as f64);
        assert!(found.ranking.work_weight < 0.0);
    }

    #[test]
    fn the_search_finds_less_lateness_than_slack_and_repeats_itself() {
        let none = across(&search_of(0), &[], shop);
        let found = across(&search_of(4_000), &[], shop);
        assert!(
            found.cost < none.cost,
            "{} is not below {}",
            found.cost,
            none.cost
        );
        assert_eq!((none.moves_tried, found.left_out), (0, 0));
        let again = across(&search_of(4_000), &[], shop);
        assert_eq!((found.cost, found.order), (again.cost, again.order));
    }

    #[test]
    fn a_race_tries_more_moves_for_the_same_placements() {
        let raced = across(&search_of(4_000), &[], shop);
        let whole = across(&search_of(4_000).with_race(None), &[], shop);
        assert!(raced.moves_tried > whole.moves_tried);
    }

    #[test]
    fn a_search_from_the_last_ranking_is_never_worse_than_it() {
        let first = across(&search_of(4_000), &[], shop);
        let second = across(&search_of(4_000), &[first.ranking], shop);
        assert!(second.cost <= first.cost);
    }

    /// Follows `order` in the scenarios kept back.
    fn followed(scheduler: SimpleScheduler, order: Vec<String>, of: fn(u64) -> Problem) -> f64 {
        let follow = scheduler.with_decision_order(order);
        let late = |p: Problem| {
            let plan = follow.place_all(&p, 0);
            let end = |t: &Task| plan.index().task_completion_time(&t.id).expect("placed");
            p.tasks()
                .iter()
                .map(|t| t.tardiness_ms(end(t)))
                .sum::<i64>()
        };
        (900..916).map(of).map(late).sum::<i64>() as f64 / 16.0
    }

    #[test]
    fn the_order_costs_what_the_search_says() {
        let found = across(&search_of(4_000), &[], shop);
        assert_eq!(
            found.cost,
            followed(SimpleScheduler::new(), found.order, shop)
        );
    }

    /// The setups and pins of the scheduler count, though the problem itself is a plain one.
    #[test]
    fn a_pinned_activity_stays_where_it_is() {
        let plan = SimpleScheduler::new().place_all(&shop(0), 0);
        let first = plan.assignments.iter().min_by_key(|a| a.start_ms).cloned();
        let mut pin = first.expect("a plan");
        pin.end_ms += 400;
        let pinned = SimpleScheduler::new().with_fixed_assignments(vec![pin]);
        let mut search = search_of(400);
        search.scheduler = pinned.clone();
        let found = across(&search, &[], shop);
        assert_eq!(found.cost, followed(pinned, found.order, shop));
        assert!(found.cost > across(&search_of(400), &[], shop).cost);
    }

    /// Two tasks on one machine that works for 100 ms: `LONG` only fits before the other.
    fn closing(_: u64) -> Problem {
        let on = |id: &str, ms: i64, due: Option<i64>| {
            let step = Activity::new(format!("{id}.0"), id, 0)
                .with_process_time(ms)
                .with_requirement(ResourceRequirement::new("Machine"));
            let task = Task::new(id).with_activity(step);
            match due {
                Some(due) => task.with_deadline(due),
                None => task,
            }
        };
        let hours = Calendar::new("day").with_window(0, 60).with_window(70, 110);
        let machine = Resource::new("M", "Machine").with_calendar(hours);
        let tasks = vec![on("SHORT", 30, Some(30)), on("LONG", 60, Some(250))];
        Problem::new(tasks, vec![machine]).expect("a valid problem")
    }

    /// Leaving a task out is not a way to be on time.
    #[test]
    fn an_order_that_leaves_something_out_is_worse_than_a_late_one() {
        let slack = across(&search_of(0), &[], closing);
        assert_eq!((slack.left_out, slack.cost), (16, 0.0));
        let found = across(&search_of(2_000), &[], closing);
        assert_eq!((found.left_out, found.cost), (0, 70.0));
        assert_eq!(found.order, ["LONG.0", "SHORT.0"]);
    }

    /// A task without a deadline is never late, and waits for those that may be.
    #[test]
    fn what_has_no_deadline_comes_last() {
        fn undated(luck: u64) -> Problem {
            let shop = shop(luck);
            let mut tasks = shop.tasks().to_vec();
            tasks[0].deadline = None;
            Problem::new(tasks, shop.resources().to_vec()).expect("a valid problem")
        }
        let found = across(&search_of(1_000), &[], undated);
        let last = &found.order[found.order.len() - 4..];
        assert_eq!(last, ["T0.0", "T0.1", "T0.2", "T0.3"]);
        assert_eq!(found.ranking.moved_ms[0], 0.0);
    }

    #[test]
    fn what_cannot_be_searched_is_refused() {
        let named = |search: MoveSearch, seen: Vec<Problem>, back: Vec<Problem>, moved: usize| {
            let begin = Ranking {
                work_weight: 1.0,
                moved_ms: vec![0.0; moved],
            };
            let found = search.search_across(&shop(0), seen, back, 0, &[begin]);
            found.expect_err("refused").parameter()
        };
        let (some, good) = (|| vec![shop(1)], || search_of(10));
        assert_eq!(named(good(), vec![], some(), 20), "scenarios");
        assert_eq!(named(good(), some(), vec![], 20), "kept_back");
        assert_eq!(named(good(), some(), vec![closing(0)], 20), "kept_back");
        assert_eq!(named(good(), some(), some(), 19), "begin");
        assert_eq!(named(good().with_runs(0), some(), some(), 20), "runs");
        assert_eq!(
            named(good().with_most_moved(0), some(), some(), 20),
            "most_moved"
        );
        assert_eq!(
            named(good().with_race(Some(-1.0)), some(), some(), 20),
            "race"
        );
        let still = MoveSearch::new(SimpleScheduler::new(), 10, 0.0);
        assert_eq!(named(still, some(), some(), 20), "reach_ms");
    }
}
