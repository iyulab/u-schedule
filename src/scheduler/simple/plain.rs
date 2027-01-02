//! Placing by key where every activity takes one unit of one resource.
//!
//! Most of what the dispatcher looks up at a decision -- several requirements, setups by
//! sequence, transport, companions, pins, loads, overlapping steps -- is not there in many
//! problems. Then an activity starts on the accepted resource that is free and working first,
//! and because decisions are taken at the earliest start there is, that start never goes back:
//! no gap before the last booking can be used again, and a resource is known by when it is
//! free. What is left are a few numbers for each task, laid out once for a problem that is
//! placed many times. The decisions are those of [`SimpleScheduler::place_prepared`]; where
//! this cannot tell ([`Plain::of`] or [`Plain::place`] gives `None`) that one places.

use super::{pools_of, Ends, FastMap};
use crate::dispatching::{comes_before, DEFAULT_EPSILON};
use crate::models::{Activity, Resource, Task};

/// A resource an activity may run on, and its time there.
struct Seat {
    resource: u32,
    /// Setup, processing and teardown.
    span: i64,
    process: i64,
}

struct Step {
    /// Its [`Seat`]s, in the order the resources are declared.
    seats: std::ops::Range<u32>,
    resumable: bool,
    /// Not before this.
    release: i64,
    /// Not before this long after the step before ends.
    lag: i64,
}

/// A problem laid out for [`place`](Self::place).
pub(crate) struct Plain {
    /// Where each task's steps begin, and where the last one's end.
    first: Vec<usize>,
    steps: Vec<Step>,
    seats: Vec<Seat>,
    release: Vec<i64>,
    /// Per resource: its stretches of working time, joined where they meet (what resumable
    /// work runs in), and one by one (what other work has to fit into).
    pieces: Vec<Vec<(i64, i64)>>,
    spans: Vec<Vec<(i64, i64)>>,
}

/// An offer: when the next step of a task would start, and where.
#[derive(Clone, Copy)]
struct Offer {
    start: i64,
    seat: u32,
    resource: u32,
}

impl Plain {
    /// The layout, or `None` for a problem with anything this does not know.
    pub(super) fn of(
        tasks: &[Task],
        resources: &[Resource],
        position: &FastMap<&str, usize>,
    ) -> Option<Self> {
        let known = |r: &Resource| {
            r.capacity <= 1
                && r.loads.is_none()
                && r.companions.is_empty()
                && r.transport_ms.is_empty()
        };
        if !resources.iter().all(known) {
            return None;
        }
        let mut plain = Self {
            first: vec![0],
            steps: Vec::new(),
            seats: Vec::new(),
            release: tasks
                .iter()
                .map(|t| t.release_time.unwrap_or(i64::MIN))
                .collect(),
            pieces: Vec::with_capacity(resources.len()),
            spans: Vec::with_capacity(resources.len()),
        };
        for resource in resources {
            let [pieces, spans] = match &resource.calendar {
                Some(calendar) => crate::models::WorkingTime::new(calendar).into_parts(),
                None => [vec![(i64::MIN, i64::MAX)], vec![(i64::MIN, i64::MAX)]],
            };
            plain.pieces.push(pieces);
            plain.spans.push(spans);
        }
        for task in tasks {
            let mut before: Option<&Activity> = None;
            for activity in &task.activities {
                plain.add(activity, before, resources, position)?;
                before = Some(activity);
            }
            plain.first.push(plain.steps.len());
        }
        Some(plain)
    }

    fn add(
        &mut self,
        activity: &Activity,
        before: Option<&Activity>,
        resources: &[Resource],
        position: &FastMap<&str, usize>,
    ) -> Option<()> {
        let [requirement] = activity.resource_requirements.as_slice() else {
            return None;
        };
        // It may wait for the step before it, as it does anyway.
        let waits_known =
            (activity.predecessors.iter()).all(|p| before.is_some_and(|b| b.id == *p));
        if requirement.quantity != 1
            || requirement.usage != 1
            || activity.calendar.is_some()
            || activity.overlap.is_some()
            || activity.split.is_some()
            || !waits_known
        {
            return None;
        }
        let from = self.seats.len() as u32;
        for at in pools_of(activity, resources, position).swap_remove(0) {
            let time = activity.duration_on([resources[at].id.as_str()]);
            let span = time.total_ms();
            if span <= 0 || time.setup_ms < 0 || time.process_ms < 0 || time.teardown_ms < 0 {
                return None; // no time at all fits between two bookings
            }
            self.seats.push(Seat {
                resource: at as u32,
                span,
                process: time.process_ms,
            });
        }
        let seats = from..self.seats.len() as u32;
        if seats.is_empty() {
            return None;
        }
        self.steps.push(Step {
            seats,
            resumable: activity.resumable,
            release: activity.release_time.unwrap_or(i64::MIN),
            lag: before.map_or(0, |b| match activity.predecessors.is_empty() {
                true => 0,
                false => activity.lag_after(&b.id).max(0),
            }),
        });
        Some(())
    }

    /// When the work of each task ends, decided by `keys` (see
    /// [`SimpleScheduler::with_decision_keys`](super::SimpleScheduler::with_decision_keys)),
    /// or `None` if something finds no place in the working time.
    pub(super) fn place<'t>(
        &self,
        tasks: &'t [Task],
        keys: &[Vec<f64>],
        start_time_ms: i64,
    ) -> Option<Ends<'t>> {
        let mut ends = Ends::of(tasks);
        // Per resource: when it is free, and its first stretches that end after that.
        let mut free = vec![i64::MIN; self.pieces.len()];
        let mut piece = vec![0usize; self.pieces.len()];
        let mut span = vec![0usize; self.pieces.len()];
        let key_of = |i: usize, k: usize| {
            let key = keys.get(i).and_then(|task| task.get(k));
            key.copied().unwrap_or(f64::INFINITY)
        };
        let mut cursor: Vec<usize> = self.first[..tasks.len()].to_vec();
        let mut ready: Vec<i64> = self.release.iter().map(|&r| r.max(start_time_ms)).collect();
        let mut key: Vec<f64> = (0..tasks.len()).map(|i| key_of(i, 0)).collect();
        // The tasks with work left, in order.
        let mut open: Vec<usize> = (0..tasks.len())
            .filter(|&i| self.first[i] < self.first[i + 1])
            .collect();
        let mut offers = vec![
            Offer {
                start: 0,
                seat: 0,
                resource: 0
            };
            tasks.len()
        ];
        for &i in &open {
            offers[i] = self.offer(&self.steps[cursor[i]], ready[i], &free, &piece, &span)?;
        }
        let mut booked = u32::MAX;
        while !open.is_empty() {
            // The earliest start, and among the tasks that can start then the lowest key. An
            // offer on the resource just booked is made again; the others stand, as a booking
            // only takes time from the resources they passed over.
            let (mut now, mut best, mut best_key) = (i64::MAX, usize::MAX, f64::INFINITY);
            for &i in &open {
                if offers[i].resource == booked {
                    offers[i] =
                        self.offer(&self.steps[cursor[i]], ready[i], &free, &piece, &span)?;
                }
                let start = offers[i].start;
                if start > now {
                    continue;
                }
                if start < now || best == usize::MAX {
                    (now, best, best_key) = (start, i, key[i]);
                } else if comes_before(key[i], best_key, DEFAULT_EPSILON) {
                    (best, best_key) = (i, key[i]);
                }
            }
            let i = best;
            let Offer {
                start,
                seat,
                resource,
            } = offers[i];
            let (r, work) = (resource as usize, self.seats[seat as usize].span);
            let end = match self.steps[cursor[i]].resumable {
                true => self.worked(r, piece[r], start, work)?,
                false => start.checked_add(work)?,
            };
            free[r] = end;
            piece[r] += skip(&self.pieces[r][piece[r]..], |e| e <= end);
            span[r] += skip(&self.spans[r][span[r]..], |e| e < end);
            booked = resource;
            cursor[i] += 1;
            ends.ends(Some(i), end);
            if cursor[i] == self.first[i + 1] {
                open.retain(|&j| j != i);
                continue;
            }
            let step = &self.steps[cursor[i]];
            ready[i] = end.saturating_add(step.lag);
            key[i] = key_of(i, cursor[i] - self.first[i]);
            offers[i] = self.offer(step, ready[i], &free, &piece, &span)?;
        }
        Some(ends)
    }

    /// Where the step starts first: at the same start where it is processed faster, then on
    /// the resource declared first.
    #[inline]
    fn offer(
        &self,
        step: &Step,
        ready: i64,
        free: &[i64],
        piece: &[usize],
        span: &[usize],
    ) -> Option<Offer> {
        let ready = ready.max(step.release);
        let mut best: Option<(i64, i64, u32)> = None;
        for at in step.seats.clone() {
            let seat = &self.seats[at as usize];
            let r = seat.resource as usize;
            let from = ready.max(free[r]);
            let start = if step.resumable {
                let left = &self.pieces[r][piece[r]..];
                let Some(&(s, _)) = left.get(skip(left, |e| e <= from)) else {
                    continue;
                };
                s.max(from)
            } else {
                let Some(end) = from.checked_add(seat.span) else {
                    continue;
                };
                let left = &self.spans[r][span[r]..];
                let fits = |&&(s, e): &&(i64, i64)| e.saturating_sub(s.max(from)) >= seat.span;
                let Some(&(s, _)) = left[skip(left, |e| e < end)..].iter().find(fits) else {
                    continue;
                };
                s.max(from)
            };
            if best.is_none_or(|(s, p, _)| (start, seat.process) < (s, p)) {
                best = Some((start, seat.process, at));
            }
        }
        best.map(|(start, _, seat)| Offer {
            start,
            seat,
            resource: self.seats[seat as usize].resource,
        })
    }

    /// When `work` begun at `start` ends on `r`, pausing outside its working time.
    fn worked(&self, r: usize, from: usize, start: i64, work: i64) -> Option<i64> {
        let left = &self.pieces[r][from..];
        let (mut at, mut work) = (start, work);
        for &(s, e) in &left[skip(left, |e| e <= start)..] {
            at = at.max(s);
            let room = e.saturating_sub(at);
            if room >= work {
                return Some(at + work);
            }
            work -= room;
        }
        None
    }
}

/// How many of the first stretches have an end that is `over`.
#[inline]
fn skip(stretches: &[(i64, i64)], over: impl Fn(i64) -> bool) -> usize {
    stretches.iter().take_while(|&&(_, e)| over(e)).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ActivityDuration, Calendar, ResourceRequirement};
    use crate::scheduler::simple::{Prepared, SimpleScheduler};
    use crate::Problem;

    struct Draw(u64);
    impl Draw {
        fn next(&mut self, n: u64) -> i64 {
            self.0 = (self.0)
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) % n) as i64
        }
        fn one_in(&mut self, n: u64) -> bool {
            self.next(n) == 0
        }
    }

    fn calendar(d: &mut Draw) -> Calendar {
        let mut c = Calendar::new("c");
        let mut at = d.next(60);
        for _ in 0..if d.one_in(4) { 0 } else { 400 } {
            let to = at + 20 + d.next(80);
            c = c.with_window(at, to);
            at = to + if d.one_in(3) { 0 } else { d.next(50) }; // some meet
        }
        for _ in 0..d.next(4) {
            let from = d.next(500);
            c = c.with_blocked(from, from + d.next(120));
        }
        c
    }

    fn problem(d: &mut Draw) -> Problem {
        let machines = 2 + d.next(5) as u64;
        let resources = (0..machines)
            .map(|k| {
                let r = Resource::new(format!("M{k}"), format!("K{}", k % 2));
                if d.one_in(3) {
                    r
                } else {
                    r.with_calendar(calendar(d))
                }
            })
            .collect();
        let tasks = (0..1 + d.next(25))
            .map(|i| {
                let id = format!("T{i}");
                let mut task = Task::new(&id).with_deadline(d.next(900));
                if d.one_in(2) {
                    task = task.with_release_time(d.next(300));
                }
                for k in 0..1 + d.next(6) {
                    let time = ActivityDuration::new(d.next(3), 1 + d.next(18), d.next(3));
                    let mut a =
                        Activity::new(format!("{id}.{k}"), &id, k as i32).with_duration(time);
                    a = a.with_requirement(if d.one_in(3) {
                        ResourceRequirement::new(format!("K{}", d.next(2)))
                    } else {
                        let named = (0..1 + d.next(3)).map(|_| format!("M{}", d.next(machines)));
                        ResourceRequirement::new("any").with_candidates(named.collect())
                    });
                    if d.one_in(2) {
                        a = a.resumable();
                    }
                    if d.one_in(4) {
                        a = a.with_release_time(d.next(400));
                    }
                    if d.one_in(4) {
                        a = a.with_speed_on(format!("M{}", d.next(machines)), 1.5);
                    }
                    if d.one_in(6) {
                        let own = ActivityDuration::fixed(1 + d.next(15));
                        a = a.with_duration_on(format!("M{}", d.next(machines)), own);
                    }
                    if k > 0 && d.one_in(2) {
                        a = a.with_predecessor_lag(format!("{id}.{}", k - 1), d.next(30));
                    }
                    task = task.with_activity(a);
                }
                task
            })
            .collect();
        Problem::new(tasks, resources).expect("a valid problem")
    }

    /// The numbers alone give the ends the full placing gives, ties among keys included.
    #[test]
    fn a_plain_problem_is_placed_as_in_full() {
        let mut d = Draw(20_270_102);
        let mut placed = 0;
        for _ in 0..3_000 {
            let problem = problem(&mut d);
            let prepared = Prepared::new(&problem);
            let plain = prepared.plain.as_ref().expect("nothing but plain steps");
            for spread in [3, 1_000_000] {
                let keys: Vec<Vec<f64>> = (problem.tasks().iter())
                    .map(|t| t.activities.iter().map(|_| d.next(spread) as f64).collect())
                    .collect();
                let from = d.next(100);
                let scheduler = SimpleScheduler::new().with_decision_keys(keys.clone());
                let full = scheduler.place_prepared(&prepared, from, Ends::of(problem.tasks()));
                let Some(ends) = plain.place(problem.tasks(), &keys, from) else {
                    continue; // something never fits: placed in full
                };
                placed += 1;
                assert_eq!(ends.of_task, full.of_task);
                assert_eq!(ends.latest, full.latest);
            }
        }
        assert!(placed > 4_000, "only {placed} placed");
    }

    #[test]
    fn what_needs_more_than_numbers_is_left_to_the_full_placing() {
        let on = |a: Activity| Task::new("T").with_activity(a);
        let plain = |task: Task, machine: Resource| {
            let problem = Problem::new(vec![task], vec![machine, Resource::new("W", "Worker")]);
            Prepared::new(&problem.expect("a valid problem"))
                .plain
                .is_some()
        };
        let machine = || Resource::new("M", "Machine");
        let cut = || {
            Activity::new("A", "T", 0)
                .with_process_time(5)
                .with_requirement(ResourceRequirement::new("Machine"))
        };
        assert!(plain(on(cut()), machine()));
        let worker = ResourceRequirement::new("Worker");
        assert!(!plain(on(cut().with_requirement(worker)), machine()));
        assert!(!plain(on(cut()), machine().with_capacity(2)));
        assert!(!plain(on(cut()), machine().with_companion("W")));
        assert!(!plain(on(cut()), machine().with_transport_to("W", 1)));
        assert!(!plain(on(cut().with_process_time(0)), machine()));
        assert!(!plain(
            on(cut().with_calendar(Calendar::new("c"))),
            machine()
        ));
    }
}
