//! A scheduling framework.
//!
//! Provides domain models, constraints, validation, dispatching rules,
//! and a greedy scheduler for scheduling problems. This crate defines
//! the scheduling domain language — metaheuristic algorithms (GA, SA, CP)
//! are provided by `u-metaheur` at a lower layer.
//!
//! # Modules
//!
//! - **`models`**: Domain types — `Task`, `Activity`, `Resource`, `Schedule`,
//!   `Assignment`, `Calendar`, `Constraint`, `TransitionMatrix`
//! - **`validation`**: Input integrity checks (duplicate IDs, DAG cycles, resource refs)
//! - **`dispatching`**: Priority dispatching rules (SPT, EDD, ATC, etc.) and rule engine
//! - **`scheduler`**: Greedy scheduler and KPI evaluation
//! - **`ga`**: GA-based scheduling with OSV/MAV encoding
//! - **`cp`**: CP-based scheduling formulation
//!
//! # Architecture
//!
//! This crate depends on `u-metaheur` and `u-numflow`, and contains only scheduling
//! domain logic — no nesting, packing, or manufacturing concepts.
//!
//! # Solver enforcement matrix
//!
//! Model expressiveness and solver enforcement are distinct. What each
//! execution path actually enforces:
//!
//! | Feature | `SimpleScheduler` | GA decode | CP builder |
//! |---|---|---|---|
//! | Fixed-assignment seeding (pin) [^pin-setup] | ✅ | ❌ | ❌ |
//! | Resource eligibility (listed candidates, else requirement type; required skills) | ✅ | ✅ | ✅ |
//! | Multi-requirement simultaneous hold | ✅ | ❌ (single resource per activity) | refused |
//! | Resource calendar | ✅ | ❌ | refused |
//! | Capacity > 1 | ✅ | ❌ | one at a time, never `Optimal` |
//! | Setup/teardown duration components | ✅ | ✅ | ✅ |
//! | `TransitionMatrix` sequence-dependent setup | ✅ | ✅ | refused |
//! | `Constraint::TimeWindow` | validated only | validated only | ✅ |
//! | `Constraint::Synchronize` | validated only | validated only | refused |
//! | `Constraint::TransitionCost` | ❌ (unsupported) | ❌ | refused |
//!
//! *Refused*: [`cp::ScheduleCpBuilder::solve`] returns no schedule and the
//! status `Unknown`, and [`cp::ScheduleCpBuilder::unstated`] names the input.
//!
//! Every [`scheduler::SimpleScheduler`] result self-annotates via
//! [`scheduler::check_schedule`], so `Schedule::is_valid()` is
//! meaningful on that path. Run the checker manually on GA/CP output to
//! obtain honest violation reports.
//!
//! [^pin-setup]: Pins are **opaque reservations** — they never update
//! `last_category`, so the next `TransitionMatrix`-governed activity
//! placed on the same resource computes its changeover against the
//! category that was current *before* the pin, understating the true
//! setup from the pin's task. See
//! [`scheduler::SimpleScheduler::with_fixed_assignments`] for the full
//! writeup. **Known limitation, not yet addressed**:
//! changeover-aware pin accounting — treat a pin as a `last_category`
//! update so the following activity's setup reflects a transition *from*
//! the pinned task's category.
//!
//! # References
//!
//! - Pinedo (2016), "Scheduling: Theory, Algorithms, and Systems"
//! - Brucker (2007), "Scheduling Algorithms"
//! - Blazewicz et al. (2019), "Handbook on Scheduling"
//! - Haupt (1989), "A Survey of Priority Rule-Based Scheduling"
//! - Kolisch & Hartmann (1999), "Heuristic algorithms for the RCPSP" (serial SGS)

/// This crate's version, as published (`CARGO_PKG_VERSION`) — for a consumer
/// that reports what it was built against without reading a lock file.
///
/// ```
/// assert!(!u_schedule::VERSION.is_empty());
/// ```
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod cp;
pub mod dispatching;
pub mod ga;
pub mod models;
pub mod problem;
pub mod scheduler;
pub mod validation;

pub use problem::Problem;

#[cfg(feature = "wasm")]
pub mod wasm;

#[cfg(all(test, feature = "wasm"))]
mod engine_card;

// The README's Rust examples are the first code most users copy, so they are
// compiled and run with the doc-tests. Without this they were checked by
// nothing.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;
