//! Capacity- and calendar-aware booking ledger for a single resource.
//!
//! A resource that runs [loads](Resource::loads) is booked whole: the
//! dispatcher puts a load together before it books it.
//!
//! Backbone of the enforcing scheduler: answers "when can a duration-d
//! interval start on this resource, at or after t?" honoring the
//! resource's availability calendar and unit capacity.
//!
//! # Algorithm
//! From the time asked about, on past whatever is in the way until nothing is:
//! the calendar moves the start to the next stretch of working time long
//! enough (binary search over the stretches, laid out once), a booking to
//! where the units it holds come free. Both only move it later, over starts
//! that cannot work, so where it stays is the earliest. A resource of capacity
//! 1 — the common case — answers in O(log K) whether an interval is free
//! (bookings kept by start, with the latest end so far) and finds a gap in one
//! pass over the bookings after `from`; more units cost O(log K + H²) for each
//! booking passed, with H the bookings that overlap the interval. Verified against trying every candidate start.
//!
//! # Reference
//! Kolisch & Hartmann (1999), "Heuristic algorithms for solving the
//! resource-constrained project scheduling problem" — serial schedule
//! generation scheme (SGS) resource feasibility check.

use std::sync::Arc;

use crate::models::{joint_resumable, Calendar, Resource, TimeWindow, WorkingTime};

/// Booking ledger for one resource.
#[derive(Debug, Clone)]
pub struct ResourceTimeline {
    /// Resource this timeline tracks.
    pub resource_id: String,
    /// The resource's capacity: the most units one booking may ask for.
    capacity: i32,
    /// Units that can be booked at once: the capacity, or 1 on a resource
    /// booked whole.
    at_once: i32,
    /// Shared by the copies of the timeline, as `working` is: nothing changes either.
    calendar: Option<Arc<Calendar>>,
    /// `calendar`, laid out to be searched.
    working: Option<Arc<WorkingTime>>,
    /// Each booking and the units it takes, by start.
    bookings: Vec<(TimeWindow, i32)>,
    /// The latest end among `bookings[..=i]`.
    latest_end_to: Vec<i64>,
    /// How many of the first `bookings` run on without a gap: each starts no later than the
    /// latest end before it. Where a span of positive length can start is past that run.
    gapless: usize,
    /// Booked time × units, over every booking.
    booked: i64,
}

impl ResourceTimeline {
    /// Creates a timeline from a resource (capacity floor of 1).
    pub fn new(resource: &Resource) -> Self {
        Self {
            resource_id: resource.id.clone(),
            at_once: match resource.loads {
                Some(_) => 1,
                None => resource.capacity.max(1),
            },
            capacity: resource.capacity.max(1),
            calendar: resource.calendar.clone().map(Arc::new),
            working: resource
                .calendar
                .as_ref()
                .map(|c| Arc::new(WorkingTime::new(c))),
            bookings: Vec::new(),
            latest_end_to: Vec::new(),
            gapless: 0,
            booked: 0,
        }
    }

    /// Whether `units` more fit over [start, start+duration): inside working
    /// time, with the units booked at once staying within capacity.
    pub fn fits(&self, start_ms: i64, duration_ms: i64, units: i32) -> bool {
        // A span past the end of time fits nowhere: a period blocked for good
        // ends there, and its end is a candidate to start from.
        let Some(end_ms) = start_ms.checked_add(duration_ms) else {
            return false;
        };
        let cal_ok = self
            .calendar
            .as_ref()
            .is_none_or(|c| c.interval_fits(start_ms, end_ms));
        cal_ok && self.capacity_ok(start_ms, end_ms, units)
    }

    /// What a booking asking for `units` takes: all of a resource booked whole.
    fn taken(&self, units: i32) -> i32 {
        if self.capacity > self.at_once {
            units.min(self.at_once)
        } else {
            units
        }
    }

    /// Earliest start >= from_ms where duration_ms of `units` fits, or None
    /// if the calendar can never contain the duration or `units` exceeds the
    /// capacity.
    pub fn earliest_fit(&self, from_ms: i64, duration_ms: i64, units: i32) -> Option<i64> {
        if units > self.capacity {
            return None; // never fits — no need to search
        }
        let mut t = from_ms;
        loop {
            if let Some(working) = &self.working {
                t = working.earliest(t, duration_ms)?;
            }
            if self.at_once == 1 {
                let gap = self.earliest_gap(t, duration_ms);
                if gap == t || self.working.is_none() {
                    return Some(gap);
                }
                t = gap;
            } else {
                match self.held_until(t, t.checked_add(duration_ms)?, units) {
                    None => return Some(t),
                    Some(later) => t = later,
                }
            }
        }
    }

    /// The earliest `[start, end)` from `from_ms` on in which `work_ms` of work
    /// fits when it pauses outside the calendar and the resource stays held
    /// across the pauses ([`Activity::resumable`](crate::models::Activity::resumable)),
    /// or `None` if the calendar never offers that much work.
    pub fn earliest_resumable(&self, from_ms: i64, work_ms: i64, units: i32) -> Option<(i64, i64)> {
        if units > self.capacity {
            return None;
        }
        if self.calendar.is_none() {
            // No pause: the work runs straight through.
            return self
                .earliest_fit(from_ms, work_ms, units)
                .map(|t| (t, t + work_ms));
        }
        let working: Vec<&WorkingTime> = self.working.as_deref().into_iter().collect();
        let mut from = from_ms;
        loop {
            let (start, end) = joint_resumable(&working, from, work_ms)?;
            match self.held_until(start, end, units) {
                None => return Some((start, end)),
                Some(later) => from = later,
            }
        }
    }

    /// `None` when `units` (no more than the capacity) are free over
    /// `[start_ms, end_ms)`; otherwise a later instant, before which no span
    /// starting after `start_ms` and ending no earlier than `end_ms` is free
    /// either.
    pub(crate) fn held_until(&self, start_ms: i64, end_ms: i64, units: i32) -> Option<i64> {
        if self.capacity_ok(start_ms, end_ms, units) {
            return None;
        }
        if self.at_once == 1 {
            // Every booking that starts before the span's end starts before a later one's.
            let before_end = self.bookings.partition_point(|(b, _)| b.start_ms < end_ms);
            return Some(self.latest_end_to[before_end - 1]);
        }
        // Until one of the bookings in the way ends, starting later only meets more of them.
        let next_end = self
            .overlapping(start_ms, end_ms)
            .map(|(b, _)| b.end_ms)
            .min();
        Some(next_end.expect("a span within the capacity is held up by a booking"))
    }

    /// The working time of the resource's calendar, if it has one.
    pub(crate) fn working(&self) -> Option<&WorkingTime> {
        self.working.as_deref()
    }

    /// The resource's calendar, if it has one.
    pub fn calendar(&self) -> Option<&Calendar> {
        self.calendar.as_deref()
    }

    /// Whether `units` more fit over `[start_ms, end_ms)` (the units booked
    /// at once stay within capacity), working time or not.
    pub fn is_free(&self, start_ms: i64, end_ms: i64, units: i32) -> bool {
        self.capacity_ok(start_ms, end_ms, units)
    }

    /// Records a booking of `units`. Does not itself validate feasibility —
    /// callers query `earliest_fit`/`fits` first.
    pub fn book(&mut self, start_ms: i64, end_ms: i64, units: i32) {
        let at = self
            .bookings
            .partition_point(|(b, _)| b.start_ms <= start_ms);
        self.bookings
            .insert(at, (TimeWindow::new(start_ms, end_ms), self.taken(units)));
        // Booked whole, the resource is as busy as with all of its units taken.
        let busy = if self.capacity > self.at_once {
            self.capacity
        } else {
            units
        };
        self.booked += (end_ms - start_ms) * i64::from(busy);
        self.latest_end_to.truncate(at);
        let mut latest = at
            .checked_sub(1)
            .map_or(i64::MIN, |i| self.latest_end_to[i]);
        for (b, _) in &self.bookings[at..] {
            latest = latest.max(b.end_ms);
            self.latest_end_to.push(latest);
        }
        // The run before `at` is as it was; carry on from there.
        let mut run = at.min(self.gapless).max(1);
        while run < self.bookings.len()
            && self.bookings[run].0.start_ms <= self.latest_end_to[run - 1]
        {
            run += 1;
        }
        self.gapless = run;
    }

    /// The bookings that overlap `[start_ms, end_ms)`: looked for among the ones that start
    /// before its end, from the first that some booking up to it still runs past its start.
    fn overlapping(&self, start_ms: i64, end_ms: i64) -> impl Iterator<Item = &(TimeWindow, i32)> {
        let before_end = self.bookings.partition_point(|(b, _)| b.start_ms < end_ms);
        let over = self.latest_end_to[..before_end].partition_point(|&end| end <= start_ms);
        self.bookings[over..before_end]
            .iter()
            .filter(move |(b, _)| start_ms < b.end_ms)
    }

    /// Whether a booking overlaps `[start_ms, end_ms)`.
    fn overlapped(&self, start_ms: i64, end_ms: i64) -> bool {
        let before_end = self.bookings.partition_point(|(b, _)| b.start_ms < end_ms);
        before_end > 0 && self.latest_end_to[before_end - 1] > start_ms
    }

    /// The earliest start from `from_ms` of a gap `duration_ms` long, at
    /// capacity 1 and with no calendar.
    fn earliest_gap(&self, from_ms: i64, duration_ms: i64) -> i64 {
        // Asked from before the first booking, or after the last one starts, is the usual question
        // of a dispatcher: the search for where `from_ms` falls is not needed.
        let first = match (self.bookings.first(), self.bookings.last()) {
            (Some((b, _)), _) if b.start_ms >= from_ms => 0,
            (_, Some((b, _))) if b.start_ms < from_ms => self.bookings.len(),
            _ => self.bookings.partition_point(|(b, _)| b.start_ms < from_ms),
        };
        let mut t = first
            .checked_sub(1)
            .map_or(from_ms, |i| from_ms.max(self.latest_end_to[i]));
        let mut at = first;
        if at == 0 {
            // Room before the first booking is the one gap the run does not rule out.
            let Some((b, _)) = self.bookings.first() else {
                return t;
            };
            if b.start_ms >= t + duration_ms {
                return t;
            }
            t = t.max(b.end_ms);
            at = 1;
        }
        if duration_ms > 0 && at < self.gapless {
            // Each booking in the run starts by the time the ones before it have ended, so
            // no span of positive length fits between them: on to where the run ends.
            t = t.max(self.latest_end_to[self.gapless - 1]);
            at = self.gapless;
        }
        for (b, _) in &self.bookings[at..] {
            if b.start_ms >= t + duration_ms {
                break;
            }
            t = t.max(b.end_ms);
        }
        t
    }

    /// Booked unit-time: each booking's length times its units (a capacity-2
    /// resource with two concurrent one-unit bookings counts both).
    pub fn booked_ms(&self) -> i64 {
        self.booked
    }

    /// End of the latest booking, if any.
    pub fn latest_end(&self) -> Option<i64> {
        self.latest_end_to.last().copied()
    }

    /// Start of the booking that starts last, if any.
    pub(crate) fn latest_start(&self) -> Option<i64> {
        self.bookings.last().map(|(b, _)| b.start_ms)
    }

    /// How many bookings the ledger holds.
    pub(crate) fn booking_count(&self) -> usize {
        self.bookings.len()
    }

    /// Whether this is a resource of one unit working round the clock -- the kind whose
    /// earliest fit past the start of its last booking is the end of its latest one
    /// (see [`earliest_fit`](Self::earliest_fit)).
    pub(crate) fn is_plain_unit(&self) -> bool {
        self.capacity == 1 && self.calendar.is_none()
    }

    /// The resource's capacity: the most units one booking can ask for, and,
    /// unless the resource runs loads, the most booked at once.
    pub fn capacity(&self) -> i32 {
        self.capacity
    }

    /// The units booked at once over [start, end), plus `units`, stay within
    /// capacity.
    fn capacity_ok(&self, start_ms: i64, end_ms: i64, units: i32) -> bool {
        if units > self.capacity {
            return false;
        }
        let room = self.at_once - self.taken(units);
        if self.at_once == 1 {
            return !self.overlapped(start_ms, end_ms);
        }
        let overlapping = || self.overlapping(start_ms, end_ms);
        if overlapping().map(|(_, u)| u).sum::<i32>() <= room {
            return true;
        }
        // The load only rises at booking starts: check each.
        overlapping().all(|(probe, _)| {
            let p = probe.start_ms.max(start_ms);
            let load: i32 = overlapping()
                .filter(|(b, _)| b.contains(p))
                .map(|(_, u)| u)
                .sum();
            load <= room
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Calendar, Resource};

    /// The earliest start from `from` of `duration` on a resource of capacity one with no
    /// calendar, by trying each instant a gap can open at.
    fn earliest_by_trying(bookings: &[(i64, i64)], from: i64, duration: i64) -> i64 {
        let mut candidates: Vec<i64> = vec![from];
        candidates.extend(bookings.iter().map(|&(_, end)| end).filter(|&e| e >= from));
        candidates.sort_unstable();
        candidates
            .into_iter()
            .find(|&t| {
                !bookings.iter().any(|&(start, end)| {
                    start < t + duration.max(0) && t < end && (start < t || duration > 0)
                })
            })
            .expect("the end of the last booking is free")
    }

    #[test]
    fn a_resource_that_runs_loads_is_booked_whole() {
        let oven = Resource::new("OVEN", "Oven")
            .with_capacity(4)
            .with_loads(crate::models::Loads::default());
        let mut tl = ResourceTimeline::new(&oven);
        assert_eq!(tl.capacity(), 4);
        assert_eq!(tl.earliest_fit(0, 100, 5), None);
        assert_eq!(tl.earliest_fit(0, 100, 4), Some(0));
        tl.book(0, 100, 1);
        assert!(!tl.is_free(50, 150, 1));
        assert_eq!(tl.earliest_fit(0, 100, 3), Some(100));
        assert_eq!(tl.booked_ms(), 400);
        assert!(!tl.is_plain_unit());
    }

    #[test]
    fn a_resource_blocked_for_good_never_fits() {
        let blocked = Calendar::new("C").with_blocked(100, i64::MAX);
        let tl = ResourceTimeline::new(&Resource::new("M1", "Machine").with_calendar(blocked));
        assert_eq!(tl.earliest_fit(0, 100, 1), Some(0));
        assert_eq!(tl.earliest_fit(0, 101, 1), None);
        assert_eq!(tl.earliest_resumable(0, 101, 1), None);
    }

    #[test]
    fn the_earliest_gap_is_the_first_instant_where_nothing_overlaps() {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = |n: i64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as i64
        };
        for _ in 0..3_000 {
            let mut tl = ResourceTimeline::new(&Resource::new("M1", "Machine"));
            let mut booked: Vec<(i64, i64)> = Vec::new();
            // Runs that touch or overlap, with the odd gap, laid in any order.
            let mut at = next(200);
            for _ in 0..next(14) {
                let len = 1 + next(400);
                let step = if next(5) == 0 {
                    len + next(600)
                } else {
                    next(len) + 1
                };
                booked.push((at, at + len));
                at += step;
            }
            for k in (1..booked.len()).rev() {
                booked.swap(k, next(k as i64 + 1) as usize);
            }
            for &(start, end) in &booked {
                tl.book(start, end, 1);
            }
            for _ in 0..12 {
                // Half the questions begin at a booking's start or end, or next to one.
                let from = match booked.is_empty() || next(2) == 0 {
                    true => next(3_000),
                    false => {
                        let (start, end) = booked[next(booked.len() as i64) as usize];
                        [start, end][next(2) as usize] + next(3) - 1
                    }
                };
                let duration = [0, 1, next(150), next(1_500)][next(4) as usize];
                assert_eq!(
                    tl.earliest_fit(from, duration, 1),
                    Some(earliest_by_trying(&booked, from, duration)),
                    "{booked:?} from {from} for {duration}"
                );
            }
        }
    }

    /// The answers are the first of the instants a start can open at — the time asked about,
    /// a window's start, a blocked period's end, a booking's end — that works, on calendars
    /// whose windows overlap, touch, nest or come in any order.
    #[test]
    fn with_a_calendar_the_earliest_start_is_the_first_candidate_that_works() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |n: i64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as i64
        };
        let (mut found, mut refused) = (0, 0);
        for _ in 0..4_000 {
            let mut cal = Calendar::new("C");
            let mut at = next(100);
            for _ in 0..next(9) {
                let len = next(300);
                cal = cal.with_window(at, at + len);
                at += match next(4) {
                    0 => len,           // touches the next
                    1 => next(len + 1), // overlaps it, or holds it
                    _ => len + next(200),
                };
            }
            for _ in 0..next(5) {
                let start = next(1_500);
                cal = cal.with_blocked(start, start + next(200));
            }
            for k in (1..cal.time_windows.len()).rev() {
                cal.time_windows.swap(k, next(k as i64 + 1) as usize);
            }
            let capacity = 1 + next(3) as i32;
            let mut tl = ResourceTimeline::new(
                &Resource::new("M1", "Machine")
                    .with_capacity(capacity)
                    .with_calendar(cal.clone()),
            );
            for _ in 0..next(10) {
                let start = next(1_500);
                tl.book(
                    start,
                    start + 1 + next(200),
                    1 + next(capacity as i64) as i32,
                );
            }
            for _ in 0..8 {
                let from = next(1_600);
                let units = 1 + next(capacity as i64) as i32;
                let duration = [0, 1, next(80), next(400)][next(4) as usize];
                let mut candidates: Vec<i64> = std::iter::once(from)
                    .chain(cal.time_windows.iter().map(|w| w.start_ms))
                    .chain(cal.blocked_periods.iter().map(|b| b.end_ms))
                    .chain(tl.bookings.iter().map(|(b, _)| b.end_ms))
                    .filter(|&t| t >= from)
                    .collect();
                candidates.sort_unstable();
                let fit = candidates
                    .iter()
                    .copied()
                    .find(|&t| tl.fits(t, duration, units));
                assert_eq!(
                    tl.earliest_fit(from, duration, units),
                    fit,
                    "{tl:?} from {from} for {duration} of {units}"
                );
                // Work that pauses, its end counted out instant by instant.
                let paused = candidates.iter().find_map(|&t| {
                    if !cal.is_working_time(t) {
                        return None;
                    }
                    let mut left = duration;
                    let mut end = t;
                    while left > 0 {
                        if end > 3_000 && !cal.time_windows.is_empty() {
                            return None;
                        }
                        left -= i64::from(cal.is_working_time(end));
                        end += 1;
                    }
                    tl.is_free(t, end, units).then_some((t, end))
                });
                assert_eq!(
                    tl.earliest_resumable(from, duration, units),
                    paused,
                    "{tl:?} from {from} for {duration} of {units}, pausing"
                );
                if fit.is_some() {
                    found += 1;
                } else {
                    refused += 1;
                }
            }
        }
        assert!(found > 5_000 && refused > 1_000, "{found} {refused}");
    }

    #[test]
    fn test_earliest_fit_empty() {
        let tl = ResourceTimeline::new(&Resource::new("M1", "Machine"));
        assert_eq!(tl.earliest_fit(0, 1000, 1), Some(0));
        assert_eq!(tl.earliest_fit(500, 1000, 1), Some(500));
    }

    #[test]
    fn test_earliest_fit_after_booking() {
        let mut tl = ResourceTimeline::new(&Resource::new("M1", "Machine"));
        tl.book(0, 1000, 1);
        assert_eq!(tl.earliest_fit(0, 500, 1), Some(1000));
        tl.book(1500, 2000, 1);
        // [1000,1500) 틈에 500 들어감
        assert_eq!(tl.earliest_fit(0, 500, 1), Some(1000));
        // 600은 틈에 안 들어가고 2000 이후로
        assert_eq!(tl.earliest_fit(0, 600, 1), Some(2000));
    }

    #[test]
    fn test_capacity_two_parallel() {
        let mut tl = ResourceTimeline::new(&Resource::new("M1", "Machine").with_capacity(2));
        tl.book(0, 1000, 1);
        assert_eq!(tl.earliest_fit(0, 1000, 1), Some(0)); // 두 번째 슬롯
        tl.book(0, 1000, 1);
        assert_eq!(tl.earliest_fit(0, 1000, 1), Some(1000)); // 꽉 참
    }

    #[test]
    fn usages_share_the_capacity() {
        let mut tl = ResourceTimeline::new(&Resource::new("W1", "Operator").with_capacity(10));
        tl.book(0, 1000, 5);
        assert_eq!(tl.earliest_fit(0, 1000, 5), Some(0));
        assert_eq!(tl.earliest_fit(0, 1000, 6), Some(1000));
        tl.book(0, 1000, 5);
        assert_eq!(tl.earliest_fit(0, 500, 1), Some(1000));
        assert_eq!(tl.earliest_fit(0, 500, 11), None);
        assert_eq!(tl.booked_ms(), 10_000);
    }

    #[test]
    fn test_calendar_respected() {
        let cal = Calendar::new("shift")
            .with_window(0, 5000)
            .with_window(10_000, 20_000);
        let mut tl = ResourceTimeline::new(&Resource::new("M1", "Machine").with_calendar(cal));
        tl.book(0, 3000, 1);
        // 3000ms 작업: [3000,6000)은 창 밖 → 다음 창 10000
        assert_eq!(tl.earliest_fit(0, 3000, 1), Some(10_000));
        // 2000ms 작업은 [3000,5000)에 들어감
        assert_eq!(tl.earliest_fit(0, 2000, 1), Some(3000));
    }

    #[test]
    fn test_calendar_never_fits() {
        let cal = Calendar::new("short").with_window(0, 1000);
        let tl = ResourceTimeline::new(&Resource::new("M1", "Machine").with_calendar(cal));
        assert_eq!(tl.earliest_fit(0, 2000, 1), None);
    }
}
