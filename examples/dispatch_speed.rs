//! Measures how many schedules a second `DispatchSearch` places, on generated
//! problems of several kinds, and prints the cost it ends with: a change meant
//! to make it faster must leave that the same.
//!
//! ```text
//! cargo run --release --example dispatch_speed -- [generations]
//! ```

use std::time::Instant;

use u_metaheur::brkga::BrkgaConfig;
use u_schedule::models::{
    Activity, ActivityDuration, Calendar, Loads, Resource, ResourceRequirement, Task,
};
use u_schedule::scheduler::{DispatchSearch, SimpleScheduler};
use u_schedule::Problem;

const POPULATION: usize = 50;

struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// One machine per step.
    Shop,
    /// Three machines to choose from per step, and an operator beside it.
    Flexible,
    /// As flexible, in shifts.
    Shifts,
    /// The last step in an oven that takes several at once.
    Loads,
}

fn problem(kind: Kind, jobs: usize, steps: usize, seed: u64) -> Problem {
    let mut rng = Lcg(seed * 2 + 1);
    let machines = 10usize;
    let mut resources: Vec<Resource> = (0..machines)
        .map(|m| {
            let r = Resource::new(format!("machine-{m}"), "Machine");
            if kind == Kind::Shifts {
                let day = (0..60).fold(Calendar::new("day"), |c, d| {
                    c.with_window(d * 86_400_000, d * 86_400_000 + 36_000_000)
                });
                r.with_calendar(day)
            } else {
                r
            }
        })
        .collect();
    resources.extend((0..6).map(|o| Resource::new(format!("operator-{o}"), "Operator")));
    if kind == Kind::Loads {
        resources.push(
            Resource::new("oven", "Oven")
                .with_capacity(6)
                .with_loads(Loads {
                    same_category: false,
                    min_load: 1,
                    max_wait_ms: None,
                    ..Loads::default()
                }),
        );
    }
    let tasks = (0..jobs)
        .map(|j| {
            let id = format!("job-{j}");
            let mut task = Task::new(&id);
            for s in 0..steps {
                let first = rng.below(machines as u64) as usize;
                let choices = if kind == Kind::Shop { 1 } else { 3 };
                let ms = (10 + rng.below(90) as i64) * 60_000;
                let mut a = Activity::new(format!("{id}-step-{s}"), &id, s as i32)
                    .with_duration(ActivityDuration::fixed(ms));
                if kind == Kind::Loads && s + 1 == steps {
                    a = a.with_requirement(ResourceRequirement::new("Oven"));
                } else {
                    a = a.with_requirement(
                        ResourceRequirement::new("Machine").with_candidates(
                            (0..choices)
                                .map(|c| format!("machine-{}", (first + c) % machines))
                                .collect(),
                        ),
                    );
                    if kind != Kind::Shop {
                        a = a.with_requirement(ResourceRequirement::new("Operator"));
                    }
                }
                task = task.with_activity(a);
            }
            task.deadline = Some((10 + rng.below(60) as i64) * 3_600_000);
            task
        })
        .collect();
    Problem::new(tasks, resources).expect("a valid problem")
}

fn main() {
    let generations: usize = std::env::args()
        .nth(1)
        .map_or(20, |n| n.parse().expect("a number of generations"));
    println!("kind,jobs,scenarios,placed,us_each,cost");
    for (name, kind) in [
        ("shop", Kind::Shop),
        ("flexible", Kind::Flexible),
        ("shifts", Kind::Shifts),
        ("loads", Kind::Loads),
    ] {
        for jobs in [15, 60] {
            // The same work with other times: four of it.
            let of = |seed| problem(kind, jobs, 6, seed);
            let scenarios: Vec<Problem> = (1..=4).map(of).collect();
            let config = BrkgaConfig::new(1)
                .with_population_size(POPULATION)
                .with_max_generations(generations)
                .with_seed(1);
            let search =
                DispatchSearch::new(SimpleScheduler::new(), config).with_tardiness_weight(0.5);
            let started = Instant::now();
            let found = search
                .search_across(&scenarios[0], &scenarios, 0)
                .expect("a valid search");
            let took = started.elapsed();
            let placed = scenarios.len() * POPULATION * (found.generations + 1);
            println!(
                "{name},{jobs},{},{placed},{:.1},{}",
                scenarios.len(),
                took.as_secs_f64() * 1e6 / placed as f64,
                found.cost
            );
        }
    }
}
