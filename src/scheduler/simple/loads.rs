//! Loads put together by the dispatcher on a resource that runs them
//! ([`Resource::loads`]).
//!
//! The activity a decision picks opens a load on the resource it takes. The
//! others that could start there at the same instant join in the order the rule
//! picks them, as long as there is room and every resource the load holds is
//! free for as long as its longest activity: the load is complete before it is
//! booked, so nothing that was decided is changed by who joins. A load smaller
//! than [`Loads::min_load`] is not booked while more work may come: its
//! activities are held ([`Hold`]) and the decision is taken again.

use super::{LastRun, Placement, Timelines};
use crate::fast_map::FastMap;
use crate::models::{
    transport_between, Activity, Loads, Resource, Task, TransitionMatrixCollection,
};
use crate::scheduler::timeline::ResourceTimeline;

/// An activity that could start and waits.
pub(super) struct Hold {
    /// The resource whose load it waits for, by position; `None` when it only
    /// cannot start before `not_before`.
    pub(super) resource: Option<usize>,
    /// When it has waited as long as the load may.
    pub(super) until: i64,
    pub(super) not_before: i64,
}

/// What came of an activity asking to join.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Joined {
    Yes,
    /// It would take more units than are left.
    NoRoom,
    /// It cannot run with the others: another category, not there yet, or a
    /// resource it needs is not free for as long as the load runs.
    No,
}

/// The activity asking: what the dispatcher knows of it.
pub(super) struct Asking<'a, 'p> {
    pub(super) index: usize,
    pub(super) task: &'a Task,
    pub(super) activity: &'a Activity,
    /// The resources each of its requirements accepts, by position.
    pub(super) pools: &'p [Vec<usize>],
    /// Its own working time.
    pub(super) own: Option<&'a ResourceTimeline>,
    /// When its work is there, before any transport.
    pub(super) ready: i64,
    pub(super) came_from: &'a [&'p str],
}

/// A load as it runs: where each of its activities is placed, by index, and the
/// units each resource gives it, by position.
pub(super) type Started<'p> = (Vec<(usize, Placement<'p>)>, Vec<(usize, i32)>);

/// A load being put together.
pub(super) struct Load<'a, 'p> {
    resources: &'p [Resource],
    timelines: &'a Timelines,
    position: &'a FastMap<&'a str, usize>,
    matrices: &'a TransitionMatrixCollection,
    last_run: &'a LastRun,
    /// The resource that runs it, by position.
    on: usize,
    rules: Loads,
    /// The units it is filled up to.
    most: i32,
    category: &'a str,
    start_ms: i64,
    span_ms: i64,
    /// The units each resource gives the load, the one that runs it first. A
    /// companion of that one is held once, however many activities join.
    held: Vec<(usize, i32)>,
    own: Vec<&'a ResourceTimeline>,
    members: Vec<(usize, Placement<'p>)>,
}

impl<'a, 'p> Load<'a, 'p> {
    /// The load `placement` opens, filled as `rules` say: `None` unless the activity runs on exactly
    /// one resource that runs loads and holds no other as a companion.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn open(
        first: &Asking<'a, 'p>,
        placement: &Placement<'p>,
        resources: &'p [Resource],
        timelines: &'a Timelines,
        position: &'a FastMap<&'a str, usize>,
        matrices: &'a TransitionMatrixCollection,
        last_run: &'a LastRun,
        rules: Loads,
    ) -> Option<Self> {
        let on = Self::runs_on(placement, resources, position)?;
        let places = resources[on].capacity;
        let mut load = Self {
            resources,
            timelines,
            position,
            matrices,
            last_run,
            on,
            rules,
            most: rules.max_load.map_or(places, |most| most.min(places)),
            category: &first.task.category,
            start_ms: placement.start_ms,
            span_ms: placement.end_ms - placement.start_ms,
            held: vec![(on, 0)],
            own: first.own.into_iter().collect(),
            members: vec![(first.index, placement.clone())],
        };
        for (rid, _, usage) in &placement.selections {
            hold(&mut load.held, position[rid], *usage);
        }
        Some(load)
    }

    /// The one resource of `placement` that runs loads, by position.
    pub(super) fn runs_on(
        placement: &Placement,
        resources: &[Resource],
        position: &FastMap<&str, usize>,
    ) -> Option<usize> {
        let mut with_loads = placement
            .selections
            .iter()
            .map(|(rid, _, _)| position[rid])
            .filter(|&r| resources[r].loads.is_some());
        let on = with_loads.next()?;
        let alone = with_loads.all(|r| r == on);
        (alone && !placement.companions.contains(&resources[on].id.as_str())).then_some(on)
    }

    pub(super) fn units(&self) -> i32 {
        self.held[0].1
    }

    pub(super) fn has_room(&self) -> bool {
        self.units() < self.most
    }

    pub(super) fn members(&self) -> impl Iterator<Item = usize> + '_ {
        self.members.iter().map(|&(i, _)| i)
    }

    /// Whether every resource in `held` is free, and every calendar in `own`
    /// open, for `span_ms` from the start of the load.
    fn fits(&self, held: &[(usize, i32)], own: &[&ResourceTimeline], span_ms: i64) -> bool {
        held.iter()
            .all(|&(r, units)| self.timelines.ledgers[r].fits(self.start_ms, span_ms, units))
            && own.iter().all(|own| own.fits(self.start_ms, span_ms, 1))
    }

    /// The time `activity` takes on `chosen`, and the setup on each of them.
    fn time_on(&self, asking: &Asking, chosen: &[(usize, i32)]) -> (i64, Vec<i64>) {
        let id = |r: usize| self.resources[r].id.as_str();
        let d = asking
            .activity
            .duration_on(chosen.iter().map(|&(r, _)| id(r)));
        let setups: Vec<i64> = chosen
            .iter()
            .map(|&(r, _)| {
                self.matrices.setup_ms(
                    id(r),
                    self.last_run.before(id(r), self.start_ms),
                    &asking.task.category,
                    d.setup_ms,
                )
            })
            .collect();
        let setup = setups.iter().copied().max().unwrap_or(0);
        (setup + d.process_ms + d.teardown_ms, setups)
    }

    /// Takes the activity in, if it can start with the load and run as long.
    /// Of the other resources it needs it takes the first declared that are free.
    pub(super) fn join(&mut self, asking: &Asking<'a, 'p>) -> Joined {
        if self.rules.same_category && asking.task.category != self.category {
            return Joined::No;
        }
        let with_it = &self.resources[self.on].companions;
        let mut chosen: Vec<(usize, i32)> = Vec::new();
        for (req, pool) in asking
            .activity
            .resource_requirements
            .iter()
            .zip(asking.pools)
        {
            let mut wanted = req.quantity.max(0) as usize;
            let on_it = chosen.iter().any(|&(r, _)| r == self.on);
            if wanted > 0 && !on_it && pool.contains(&self.on) {
                if self.units() + req.usage > self.most {
                    return Joined::NoRoom;
                }
                chosen.push((self.on, req.usage));
                wanted -= 1;
            }
            for &r in pool {
                if wanted == 0 {
                    break;
                }
                let other = &self.resources[r];
                if other.loads.is_some()
                    || with_it.contains(&other.id)
                    || chosen.iter().any(|&(c, _)| c == r)
                {
                    continue;
                }
                let mut held = vec![(r, req.usage)];
                held.extend(self.companions_of(r));
                for (at, units) in &mut held {
                    let now = self.held.iter().find(|(h, _)| h == at);
                    *units += now.map_or(0, |&(_, units)| units);
                }
                let (span, _) = self.time_on(asking, &[(r, req.usage)]);
                if self.fits(&held, &[], self.span_ms.max(span)) {
                    chosen.push((r, req.usage));
                    wanted -= 1;
                }
            }
            if wanted > 0 {
                return Joined::No;
            }
        }
        if !chosen.iter().any(|&(r, _)| r == self.on) {
            return Joined::No;
        }

        let ids: Vec<&str> = chosen
            .iter()
            .map(|&(r, _)| self.resources[r].id.as_str())
            .collect();
        let lookup = |id: &str| self.position.get(id).map(|&r| &self.resources[r]);
        let from = asking.came_from.iter().copied();
        if asking.ready + transport_between(lookup, from, &ids) > self.start_ms {
            return Joined::No;
        }

        let (span, setups) = self.time_on(asking, &chosen);
        let span_ms = self.span_ms.max(span);
        let mut held = self.held.clone();
        for &(r, units) in &chosen {
            hold(&mut held, r, units);
        }
        // What the others it runs on hold with them; what the load holds with the resource it
        // runs on is held already.
        let mut companions: Vec<usize> = Vec::new();
        for (c, units) in chosen
            .iter()
            .filter(|&&(r, _)| r != self.on)
            .flat_map(|&(r, _)| self.companions_of(r))
        {
            if self.resources[c].loads.is_some() {
                return Joined::No;
            }
            let taken = chosen.iter().any(|&(r, _)| r == c) || companions.contains(&c);
            if !taken && !with_it.contains(&self.resources[c].id) {
                hold(&mut held, c, units);
                companions.push(c);
            }
        }
        let own: Vec<&ResourceTimeline> = self.own.iter().copied().chain(asking.own).collect();
        if !self.fits(&held, &own, span_ms) {
            return Joined::No;
        }

        companions.extend(self.companions_of(self.on).map(|(c, _)| c));
        let resources = self.resources;
        let id = |r: usize| resources[r].id.as_str();
        let mut selections: Vec<(&'p str, i64, i32)> = chosen
            .iter()
            .zip(setups)
            .map(|(&(r, usage), setup)| (id(r), setup, usage))
            .collect();
        selections.extend(companions.iter().map(|&c| (id(c), 0, 1)));
        self.members.push((
            asking.index,
            Placement {
                start_ms: self.start_ms,
                end_ms: self.start_ms + span_ms,
                selections,
                companions: companions.into_iter().map(id).collect(),
                parts: Vec::new(),
            },
        ));
        (self.held, self.own, self.span_ms) = (held, own, span_ms);
        Joined::Yes
    }

    /// The companions of the resource at `r`, a unit each.
    fn companions_of(&self, r: usize) -> impl Iterator<Item = (usize, i32)> + use<'a, 'p> {
        let position = self.position;
        self.resources[r]
            .companions
            .iter()
            .filter_map(move |c| position.get(c.as_str()).map(|&c| (c, 1)))
    }

    /// The activities in the load, each placed over its whole span, and what
    /// to book for them together.
    pub(super) fn close(self) -> Started<'p> {
        let end_ms = self.start_ms + self.span_ms;
        let mut members = self.members;
        for (_, placement) in &mut members {
            placement.end_ms = end_ms;
        }
        (members, self.held)
    }
}

/// Adds `units` of the resource at `r` to what is held.
fn hold(held: &mut Vec<(usize, i32)>, r: usize, units: i32) {
    match held.iter_mut().find(|(at, _)| *at == r) {
        Some((_, taken)) => *taken += units,
        None => held.push((r, units)),
    }
}

#[cfg(test)]
mod tests {
    use crate::dispatching::{rules, RuleEngine};
    use crate::models::{
        Activity, Assignment, Calendar, Loads, Resource, ResourceRequirement, Schedule, Task,
        TransitionMatrix, TransitionMatrixCollection,
    };
    use crate::scheduler::SimpleScheduler;
    use crate::Problem;

    /// A task of one spin of `ms` from `release` on, in the category of its id's first letter.
    fn tube(id: &str, release: i64, ms: i64) -> Task {
        Task::new(id)
            .with_category(&id[..1])
            .with_release_time(release)
            .with_activity(
                Activity::new(format!("{id}-1"), id, 0)
                    .with_process_time(ms)
                    .with_requirement(ResourceRequirement::new("Centrifuge")),
            )
    }

    fn centrifuge(capacity: i32, min_load: i32, max_wait_ms: Option<i64>) -> Resource {
        Resource::new("C1", "Centrifuge")
            .with_capacity(capacity)
            .with_loads(Loads {
                min_load,
                max_wait_ms,
                ..Loads::default()
            })
    }

    fn run(scheduler: SimpleScheduler, tasks: Vec<Task>, resources: Vec<Resource>) -> Schedule {
        let problem = Problem::new(tasks, resources).expect("a valid problem");
        let schedule = scheduler.schedule(&problem, 0);
        assert!(schedule.violations.is_empty(), "{:?}", schedule.violations);
        schedule
    }

    fn spans(schedule: &Schedule, resource: &str) -> Vec<(String, i64, i64)> {
        let mut spans: Vec<_> = schedule
            .assignments
            .iter()
            .filter(|a| a.resource_id == resource)
            .map(|a| (a.activity_id.clone(), a.start_ms, a.end_ms))
            .collect();
        spans.sort_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0)));
        spans
    }

    fn of(want: &[(&str, i64, i64)]) -> Vec<(String, i64, i64)> {
        want.iter()
            .map(|&(id, start, end)| (format!("{id}-1"), start, end))
            .collect()
    }

    #[test]
    fn a_load_starts_with_what_is_there_or_waits_for_more() {
        let two = || vec![tube("A", 0, 600), tube("B", 100, 600)];
        let on = |min_load, wait| {
            let s = run(
                SimpleScheduler::new(),
                two(),
                vec![centrifuge(2, min_load, wait)],
            );
            spans(&s, "C1")
        };
        assert_eq!(on(1, None), of(&[("A", 0, 600), ("B", 600, 1_200)]));
        assert_eq!(on(2, None), of(&[("A", 100, 700), ("B", 100, 700)]));
        assert_eq!(on(2, Some(100)), of(&[("A", 100, 700), ("B", 100, 700)]));
        // Not worth waiting that long for.
        assert_eq!(on(2, Some(50)), of(&[("A", 50, 650), ("B", 650, 1_250)]));
        assert_eq!(on(2, Some(0)), of(&[("A", 0, 600), ("B", 600, 1_200)]));
    }

    #[test]
    fn a_load_lasts_as_long_as_its_longest() {
        let s = run(
            SimpleScheduler::new(),
            vec![tube("A", 0, 300), tube("B", 0, 900), tube("C", 0, 100)],
            vec![centrifuge(2, 1, None)],
        );
        assert_eq!(
            spans(&s, "C1"),
            of(&[("A", 0, 900), ("B", 0, 900), ("C", 900, 1_000)])
        );
    }

    #[test]
    fn nothing_waits_once_nothing_can_come() {
        // Three places are asked for, and there are two tubes.
        let s = run(
            SimpleScheduler::new(),
            vec![tube("A", 0, 600), tube("B", 100, 600)],
            vec![centrifuge(4, 3, None)],
        );
        assert_eq!(spans(&s, "C1"), of(&[("A", 100, 700), ("B", 100, 700)]));
        // Two loads that wait for each other's work.
        let step = |id: &str, task: &str, sequence, kind: &str| {
            Activity::new(id, task, sequence)
                .with_process_time(100)
                .with_requirement(ResourceRequirement::new(kind))
        };
        let task = |id: &str, first: &str, then: &str| {
            Task::new(id)
                .with_activity(step(&format!("{id}-1"), id, 0, first))
                .with_activity(step(&format!("{id}-2"), id, 1, then))
        };
        let pair = |id: &str, kind: &str| {
            Resource::new(id, kind).with_capacity(2).with_loads(Loads {
                min_load: 2,
                ..Loads::default()
            })
        };
        let s = run(
            SimpleScheduler::new(),
            vec![task("A", "X", "Y"), task("B", "Y", "X")],
            vec![pair("X1", "X"), pair("Y1", "Y")],
        );
        // A goes alone on X; what it does next fills the load B waits for on Y.
        assert_eq!(s.assignments.len(), 4);
        assert_eq!(spans(&s, "X1")[0], ("A-1".into(), 0, 100));
        assert_eq!(
            spans(&s, "Y1"),
            [("A-2".into(), 100, 200), ("B-1".into(), 100, 200)]
        );
        assert_eq!(s.makespan_ms(), 300);
    }

    #[test]
    fn the_rule_says_who_is_in_the_load() {
        let tasks = || vec![tube("A", 0, 500), tube("B", 0, 300), tube("C", 0, 400)];
        let spt = SimpleScheduler::new().with_rule_engine(RuleEngine::new().with_rule(rules::Spt));
        let s = run(spt, tasks(), vec![centrifuge(2, 1, None)]);
        assert_eq!(
            spans(&s, "C1"),
            of(&[("B", 0, 400), ("C", 0, 400), ("A", 400, 900)])
        );
        // What waited is not passed over for what has just come.
        let urgent = |t: Task, priority| t.with_priority(priority);
        let s = run(
            SimpleScheduler::new(),
            vec![
                urgent(tube("A", 50, 100), 0),
                urgent(tube("B", 0, 100), 9),
                urgent(tube("C", 50, 100), 5),
            ],
            vec![centrifuge(2, 2, None)],
        );
        assert_eq!(
            spans(&s, "C1"),
            of(&[("B", 50, 150), ("C", 50, 150), ("A", 150, 250)])
        );
    }

    #[test]
    fn a_load_holds_one_category_where_it_has_to() {
        let mut machine = centrifuge(3, 1, None);
        machine.loads = Some(Loads {
            same_category: true,
            ..Loads::default()
        });
        let s = run(
            SimpleScheduler::new(),
            vec![tube("A1", 0, 100), tube("B1", 0, 100), tube("A2", 0, 100)],
            vec![machine],
        );
        assert_eq!(
            spans(&s, "C1"),
            of(&[("A1", 0, 100), ("A2", 0, 100), ("B1", 100, 200)])
        );
    }

    #[test]
    fn the_resources_an_activity_brings_are_held_as_long_as_the_load() {
        // One loader goes with the machine, and serves the whole load.
        let s = run(
            SimpleScheduler::new(),
            vec![tube("A", 0, 300), tube("B", 0, 900)],
            vec![
                centrifuge(2, 1, None).with_companion("LOADER"),
                Resource::new("LOADER", "Loader"),
            ],
        );
        let both = of(&[("A", 0, 900), ("B", 0, 900)]);
        assert_eq!(spans(&s, "C1"), both);
        assert_eq!(spans(&s, "LOADER"), both);
        // A rack for each tube: with one rack there is one tube a load.
        let racked = |racks: i32| {
            let tasks = ["A", "B"]
                .map(|id| {
                    let mut t = tube(id, 0, 100);
                    t.activities[0] = t.activities[0]
                        .clone()
                        .with_requirement(ResourceRequirement::new("Rack"));
                    t
                })
                .to_vec();
            let mut resources = vec![centrifuge(2, 1, None)];
            resources.extend((0..racks).map(|k| Resource::new(format!("R{k}"), "Rack")));
            run(SimpleScheduler::new(), tasks, resources).makespan_ms()
        };
        assert_eq!((racked(1), racked(2)), (200, 100));
        // The long tube would run past the end of the shift.
        let shift = Calendar::new("day")
            .with_window(0, 500)
            .with_window(1_000, 5_000);
        let s = run(
            SimpleScheduler::new(),
            vec![tube("A", 0, 300), tube("B", 0, 900)],
            vec![centrifuge(2, 1, None).with_calendar(shift)],
        );
        assert_eq!(spans(&s, "C1"), of(&[("A", 0, 300), ("B", 1_000, 1_900)]));
    }

    #[test]
    fn waiting_never_loses_the_last_time_there_is() {
        // B comes when the shift no longer holds a spin: A, which waited for it, still runs.
        let shift = Calendar::new("day").with_window(0, 500);
        let mut late = tube("B", 450, 100);
        late.activities[0].calendar = Some(Calendar::new("none").with_window(450, 550));
        let problem = Problem::new(
            vec![tube("A", 0, 400), tube("C", 200, 10), late],
            vec![centrifuge(3, 3, None).with_calendar(shift)],
        )
        .expect("a valid problem");
        let s = SimpleScheduler::new().schedule(&problem, 0);
        assert!(s.assignments.iter().any(|a| a.activity_id == "A-1"));
        assert!(s.assignments.iter().any(|a| a.activity_id == "C-1"));
    }

    #[test]
    fn a_load_changes_over_once() {
        let matrices = TransitionMatrixCollection::new()
            .with_matrix(TransitionMatrix::new("m", "C1").with_default(50));
        let mut machine = centrifuge(2, 1, None);
        machine.loads = Some(Loads {
            same_category: true,
            ..Loads::default()
        });
        let s = run(
            SimpleScheduler::new().with_transition_matrices(matrices),
            vec![
                tube("A1", 0, 100),
                tube("A2", 0, 100),
                tube("B1", 0, 100),
                tube("B2", 0, 100),
            ],
            vec![machine],
        );
        let ends: Vec<i64> = spans(&s, "C1").iter().map(|a| a.2).collect();
        assert_eq!(ends[0], ends[1]);
        assert_eq!(ends[2] - ends[1], 150);
    }

    struct Lcg(u64);

    impl Lcg {
        fn below(&mut self, n: u64) -> i64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) % n) as i64
        }
    }

    /// The rule written down directly, for one machine and work of one step: (release, time)
    /// in the order of their priority gives (start, end).
    fn by_the_rule(
        work: &[(i64, i64)],
        capacity: usize,
        min_load: usize,
        max_wait: Option<i64>,
    ) -> Vec<(i64, i64)> {
        let mut done = vec![None; work.len()];
        let mut free = 0;
        while done.iter().any(Option::is_none) {
            let left = || (0..work.len()).filter(|&i| done[i].is_none());
            let mut now = free.max(left().map(|i| work[i].0).min().expect("some left"));
            let load = loop {
                let here: Vec<usize> = left().filter(|&i| work[i].0 <= now).collect();
                let next = left().map(|i| work[i].0).filter(|&r| r > now).min();
                let over = max_wait
                    .and_then(|wait| here.iter().map(|&i| work[i].0 + wait).min())
                    .unwrap_or(i64::MAX);
                match next {
                    Some(next) if here.len() < min_load && over > now => now = next.min(over),
                    _ => break here.into_iter().take(capacity).collect::<Vec<_>>(),
                }
            };
            let end = now + load.iter().map(|&i| work[i].1).max().expect("not empty");
            for i in load {
                done[i] = Some((now, end));
            }
            free = end;
        }
        done.into_iter().flatten().collect()
    }

    #[test]
    fn one_machine_runs_as_the_rule_says() {
        let mut waited = 0;
        for seed in 0..600 {
            let mut rng = Lcg(seed);
            let n = 1 + rng.below(12);
            let work: Vec<(i64, i64)> = (0..n)
                .map(|_| (rng.below(40) * 10, 10 + rng.below(20) * 10))
                .collect();
            let capacity = 1 + rng.below(5);
            let min_load = 1 + rng.below(capacity as u64);
            let max_wait = (rng.below(2) == 0).then(|| rng.below(15) * 10);
            let over_least = rng.below((capacity - min_load + 1) as u64);
            let most = (rng.below(2) == 0).then(|| (min_load + over_least) as i32);
            let tasks = work
                .iter()
                .enumerate()
                .map(|(i, &(release, ms))| {
                    tube(&format!("T{i:02}"), release, ms).with_priority((n - i as i64) as i32)
                })
                .collect();
            let machine = Resource::new("C1", "Centrifuge").with_capacity(capacity as i32);
            let machine = machine.with_loads(Loads {
                min_load: min_load as i32,
                max_wait_ms: max_wait,
                max_load: most,
                ..Loads::default()
            });
            let s = run(SimpleScheduler::new(), tasks, vec![machine]);
            let mut got = spans(&s, "C1");
            got.sort();
            let got: Vec<(i64, i64)> = got.into_iter().map(|(_, a, b)| (a, b)).collect();
            let capacity = most.map_or(capacity as usize, |most| most as usize);
            let want = by_the_rule(&work, capacity, min_load as usize, max_wait);
            assert_eq!(
                got, want,
                "seed {seed}: {work:?} capacity {capacity} min {min_load} wait {max_wait:?}"
            );
            waited += usize::from(want != by_the_rule(&work, capacity, 1, None));
        }
        assert!(waited > 100, "waiting mattered in only {waited} of 600");
    }

    /// Work of more units than a load is filled up to still runs, alone.
    #[test]
    fn work_larger_than_the_most_load_runs_alone() {
        let machine = Resource::new("C1", "Centrifuge").with_capacity(4);
        let machine = machine.with_loads(Loads {
            max_load: Some(2),
            ..Loads::default()
        });
        let rack = Task::new("R").with_priority(1).with_activity(
            Activity::new("R-1", "R", 0)
                .with_process_time(600)
                .with_requirement(ResourceRequirement::new("Centrifuge").with_usage(3)),
        );
        let tasks = vec![
            rack,
            tube("A", 0, 600),
            tube("B", 0, 600),
            tube("C", 0, 600),
        ];
        let s = run(SimpleScheduler::new(), tasks, vec![machine]);
        let want = [
            ("A", 600, 1_200),
            ("B", 600, 1_200),
            ("C", 1_200, 1_800),
            ("R", 0, 600),
        ];
        let mut got = spans(&s, "C1");
        got.sort();
        assert_eq!(got, of(&want));
    }

    #[test]
    fn a_pinned_load_is_closed() {
        let pin = Assignment::new("A-1", "A", "C1", 0, 600);
        let s = run(
            SimpleScheduler::new().with_fixed_assignments(vec![pin]),
            vec![tube("A", 0, 600), tube("B", 0, 600)],
            vec![centrifuge(2, 1, None)],
        );
        assert_eq!(spans(&s, "C1"), of(&[("A", 0, 600), ("B", 600, 1_200)]));
    }
}
