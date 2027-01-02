//! Greedy schedulers and KPI evaluation.
//!
//! Provides a simple priority-driven scheduler and schedule quality metrics.
//!
//! # Algorithm
//!
//! `SimpleScheduler` uses a greedy, priority-driven, earliest-available-resource
//! heuristic. It is not optimal, but provides fast baseline solutions.
//!
//! # KPI
//!
//! `ScheduleKpi` computes standard scheduling metrics: makespan, tardiness,
//! on-time rate, utilization, and flow time.
//!
//! # References
//!
//! - Pinedo (2016), "Scheduling: Theory, Algorithms, and Systems", Ch. 3-4
//! - Baker & Trietsch (2019), "Principles of Sequencing and Scheduling"

pub mod feasibility;
mod kpi;
mod moves;
mod search;
mod simple;
pub mod timeline;

pub use feasibility::{annotate_schedule, check_changeovers, check_schedule, FeasibilityInput};
pub use kpi::ScheduleKpi;
pub use moves::{MoveResult, MoveSearch, Ranking};
pub use search::{DispatchSearch, DispatchSearchResult, ScenarioSearchResult};
pub use simple::{ScheduleRequest, SimpleScheduler};
pub use timeline::ResourceTimeline;
