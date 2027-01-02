//! WASM bindings for u-schedule.
//!
//! # Functions
//!
//! - [`run_schedule`]: Priority dispatching on a flat job list (single or
//!   parallel machines).
//! - [`solve_jobshop`]: GA-based job-shop scheduling with multi-machine
//!   routing and precedence constraints.
//!
//! # Supported Dispatching Rules
//!
//! | Rule | Description |
//! |------|-------------|
//! | `"SPT"` | Shortest Processing Time |
//! | `"LPT"` | Longest Processing Time |
//! | `"EDD"` | Earliest Due Date |
//! | `"FCFS"` | First Come First Served |
//! | `"CR"` | Critical Ratio |
//! | `"WSPT"` | Weighted Shortest Processing Time |
//! | `"MST"` | Minimum Slack Time |
//! | `"S/RO"` | Slack per Remaining Operations |
//! | `"ATC"` | Apparent Tardiness Cost |
//! | `"LWKR"` | Least Work Remaining |
//! | `"MWKR"` | Most Work Remaining |
//! | `"PRIORITY"` | Task Priority |
//!
//! # Time Convention
//! JSON uses seconds (f64). Internally, the scheduling model uses
//! milliseconds (i64), converted by multiplying/dividing by 1000.

use std::ops::{Bound, RangeBounds};

use serde::{Deserialize, Serialize};
use serde_json::json;
use wasm_bindgen::prelude::*;

use crate::dispatching::rules;
use crate::dispatching::RuleEngine;
use crate::ga::operators::{CrossoverType, GeneticOperators, MutationType};
use crate::ga::SchedulingGaProblem;
use crate::models::{
    Activity, ActivityDuration, Assignment, Resource, ResourceRequirement, Schedule, Task,
    Violation, ViolationType,
};
use crate::scheduler::feasibility::{check_schedule, FeasibilityInput};

mod tasks;
use crate::validation::{ValidationError, ValidationErrorKind};
use crate::Problem;
use u_metaheur::ga::{GaConfig, GaRunner};
use u_metaheur::{ConfigError, StopReason};

// ── helpers ──────────────────────────────────────────────────────────────────

/// Every reason a function of this binding refuses with: the `code` an
/// `Error` carries, and the fields that can stand beside it. A refusal is
/// built from one of these ([`WireError::new`]), so [`codes`] -- the list a
/// caller reads -- is the list the binding refuses from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Code {
    MalformedInput,
    UnknownOption,
    ParameterOutOfRange,
    InvalidOption,
    ValueNotFinite,
    EmptyInput,
    DuplicateId,
    MissingMachine,
    NoMachines,
    InvalidResourceReference,
    CyclicDependency,
    InvalidPredecessor,
    InvalidCalendarPeriod,
    Internal,
}

impl Code {
    const ALL: [Code; 14] = [
        Code::MalformedInput,
        Code::UnknownOption,
        Code::ParameterOutOfRange,
        Code::InvalidOption,
        Code::ValueNotFinite,
        Code::EmptyInput,
        Code::DuplicateId,
        Code::MissingMachine,
        Code::NoMachines,
        Code::InvalidResourceReference,
        Code::CyclicDependency,
        Code::InvalidPredecessor,
        Code::InvalidCalendarPeriod,
        Code::Internal,
    ];

    fn name(self) -> &'static str {
        match self {
            Code::MalformedInput => "malformed_input",
            Code::UnknownOption => "unknown_option",
            Code::ParameterOutOfRange => "parameter_out_of_range",
            Code::InvalidOption => "invalid_option",
            Code::ValueNotFinite => "value_not_finite",
            Code::EmptyInput => "empty_input",
            Code::DuplicateId => "duplicate_id",
            Code::MissingMachine => "missing_machine",
            Code::NoMachines => "no_machines",
            Code::InvalidResourceReference => "invalid_resource_reference",
            Code::CyclicDependency => "cyclic_dependency",
            Code::InvalidPredecessor => "invalid_predecessor",
            Code::InvalidCalendarPeriod => "invalid_calendar_period",
            Code::Internal => "internal",
        }
    }

    /// The fields a refusal with this code can carry besides `code`. A
    /// refusal from the problem check also carries `errors`, every finding.
    fn fields(self) -> &'static [&'static str] {
        match self {
            Code::MalformedInput | Code::ValueNotFinite => &["parameter", "index"],
            Code::UnknownOption => &["parameter", "got", "expected"],
            Code::ParameterOutOfRange => &[
                "parameter",
                "min",
                "max",
                "exclusive_min",
                "exclusive_max",
                "got",
                "index",
                "id",
                "task",
                "activity",
                "resource",
                "to",
                "errors",
            ],
            Code::InvalidOption => &["parameter", "rule", "activity", "errors"],
            Code::EmptyInput => &["parameter", "task", "errors"],
            Code::DuplicateId => &["entity", "id", "task", "first", "second", "errors"],
            Code::MissingMachine => &["job", "operation"],
            Code::NoMachines | Code::Internal => &[],
            Code::InvalidResourceReference => {
                &["activity", "resource", "companion", "to", "errors"]
            }
            Code::CyclicDependency => &["activity", "errors"],
            Code::InvalidPredecessor => &["activity", "predecessor", "errors"],
            Code::InvalidCalendarPeriod => &[
                "parameter",
                "resource",
                "activity",
                "index",
                "start",
                "end",
                "errors",
            ],
        }
    }

    /// The code the problem check names a finding with.
    fn of(kind: &ValidationErrorKind) -> Self {
        let name = kind.code();
        Code::ALL
            .into_iter()
            .find(|c| c.name() == name)
            .expect("every problem-check reason is a code of this binding")
    }
}

/// A refusal on its way to JavaScript: the text for `Error.message`, and the
/// fields -- `code` first among them -- copied onto the `Error`.
#[derive(Debug)]
struct WireError {
    message: String,
    fields: serde_json::Value,
}

impl WireError {
    fn new(code: Code, message: String, mut extra: serde_json::Value) -> Self {
        if let Some(extra) = extra.as_object() {
            debug_assert!(
                extra.keys().all(|k| code.fields().contains(&k.as_str())),
                "{} refusal with undeclared fields: {:?}",
                code.name(),
                extra.keys().collect::<Vec<_>>()
            );
        }
        let mut fields = serde_json::Map::new();
        fields.insert("code".into(), json!(code.name()));
        if let Some(extra) = extra.as_object_mut() {
            fields.append(extra);
        }
        WireError {
            message,
            fields: serde_json::Value::Object(fields),
        }
    }

    /// The package failed, not the input: a result it could not hand back.
    fn internal(message: String) -> Self {
        Self::new(Code::Internal, message, json!({}))
    }

    /// An argument that is not the shape the function takes: a JSON string
    /// instead of a value, a wrong type, a missing or unknown key.
    fn malformed_input(parameter: &str, message: String) -> Self {
        Self::new(
            Code::MalformedInput,
            message,
            json!({ "parameter": parameter }),
        )
    }

    /// A string option that names none of the values the function knows.
    fn unknown_option(parameter: &str, got: &str, expected: &[&str]) -> Self {
        Self::new(
            Code::UnknownOption,
            format!(
                "Unknown {parameter} '{got}'. Supported: {}",
                expected.join(", ")
            ),
            json!({ "parameter": parameter, "got": got, "expected": expected }),
        )
    }

    /// A numeric option outside the range the solver accepts, each end open or
    /// closed as it is (`1.0..`, `0.0..=1.0`, `(Excluded(0.0), Unbounded)`).
    fn out_of_range(parameter: &str, accepted: impl RangeBounds<f64>, got: f64) -> Self {
        let bounds = Bounds::of(accepted);
        let mut fields = json!({ "parameter": parameter, "got": got });
        bounds.insert_into(&mut fields);
        Self::new(
            Code::ParameterOutOfRange,
            format!("{parameter} must be {}, got {got}", bounds.describe()),
            fields,
        )
    }

    /// The stable reason, as the `code` field carries it.
    #[cfg(test)]
    fn code(&self) -> &str {
        self.fields["code"]
            .as_str()
            .expect("every refusal carries a code")
    }
}

/// The bounds a `parameter_out_of_range` refusal reports. A closed (included)
/// end is `min` / `max`, an open (excluded) end `exclusive_min` /
/// `exclusive_max`; a side holds at most one of its two.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Bounds {
    min: Option<f64>,
    max: Option<f64>,
    exclusive_min: Option<f64>,
    exclusive_max: Option<f64>,
}

impl Bounds {
    /// Reads a range's ends: `1.0..` is ">= 1", `(Excluded(0.0), Unbounded)`
    /// is "> 0".
    fn of(range: impl RangeBounds<f64>) -> Self {
        let split = |bound: Bound<&f64>| match bound {
            Bound::Included(&v) => (Some(v), None),
            Bound::Excluded(&v) => (None, Some(v)),
            Bound::Unbounded => (None, None),
        };
        let (min, exclusive_min) = split(range.start_bound());
        let (max, exclusive_max) = split(range.end_bound());
        Self {
            min,
            max,
            exclusive_min,
            exclusive_max,
        }
    }

    /// Writes the bounds into a refusal's fields: `min` and `max` always
    /// (`null` on a side that is open or unbounded), `exclusive_min` and
    /// `exclusive_max` only when that end is open.
    fn insert_into(self, fields: &mut serde_json::Value) {
        fields["min"] = json!(self.min);
        fields["max"] = json!(self.max);
        for (key, open) in [
            ("exclusive_min", self.exclusive_min),
            ("exclusive_max", self.exclusive_max),
        ] {
            if let Some(value) = open {
                fields[key] = json!(value);
            }
        }
    }

    /// The range in words, for the message: `in 0..=1`, `>= 1`, `> 0`.
    fn describe(self) -> String {
        let lower = match (self.min, self.exclusive_min) {
            (Some(v), _) => Some(format!(">= {v}")),
            (None, Some(v)) => Some(format!("> {v}")),
            (None, None) => None,
        };
        let upper = match (self.max, self.exclusive_max) {
            (Some(v), _) => Some(format!("<= {v}")),
            (None, Some(v)) => Some(format!("< {v}")),
            (None, None) => None,
        };
        match (self.min, self.max, lower, upper) {
            (Some(min), Some(max), _, _) => format!("in {min}..={max}"),
            (_, _, Some(lower), Some(upper)) => format!("{lower} and {upper}"),
            (_, _, Some(side), None) | (_, _, None, Some(side)) => side,
            (_, _, None, None) => "a number".to_string(),
        }
    }
}

/// Search settings the runner refused, named by the field of `object`
/// (`ga_config`, `search`) it checked:
/// a number outside its range is `parameter_out_of_range` with the bounds as
/// the runner reported them (open ends as `exclusive_min` / `exclusive_max`),
/// a setting wrong only beside the others is `invalid_option`.
fn settings_refused(object: &str, e: ConfigError) -> WireError {
    let parameter = format!("{object}.{}", e.parameter());
    let message = format!("{object}.{e}");
    match e {
        ConfigError::OutOfRange {
            min,
            max,
            exclusive_min,
            exclusive_max,
            got,
            ..
        } => {
            let mut fields = json!({ "parameter": parameter, "got": got });
            Bounds {
                min,
                max,
                exclusive_min,
                exclusive_max,
            }
            .insert_into(&mut fields);
            WireError::new(Code::ParameterOutOfRange, message, fields)
        }
        _ => WireError::new(
            Code::InvalidOption,
            message,
            json!({ "parameter": parameter }),
        ),
    }
}

// ── whole numbers ───────────────────────────────────────────────────────────

/// A whole number exactly as the caller wrote it: any integer, or a number
/// with no fractional part.
///
/// Counts and seeds are read through this rather than straight into an
/// unsigned type. As a `usize`, `num_machines: -1` failed as a type mismatch
/// ("invalid value: integer `-1`, expected usize", `malformed_input`) while
/// `0` was refused by the range check -- two answers to one mistake. Read
/// signed and wide, every whole number reaches the range check, which names
/// the accepted range ([`whole_in`]). A fractional part is refused here:
/// whether a count is whole is a matter of its type, so `2.5` is
/// `malformed_input`.
struct Whole(i128);

impl<'de> Deserialize<'de> for Whole {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct WholeVisitor;

        impl serde::de::Visitor<'_> for WholeVisitor {
            type Value = Whole;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a whole number")
            }

            fn visit_i64<E>(self, v: i64) -> Result<Whole, E> {
                Ok(Whole(v.into()))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Whole, E> {
                Ok(Whole(v.into()))
            }

            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Whole, E> {
                if v.fract() == 0.0 {
                    // `as` saturates only past ±1.7e38, far outside every
                    // range a setting accepts.
                    Ok(Whole(v as i128))
                } else {
                    Err(E::custom(format_args!("must be a whole number, got {v}")))
                }
            }
        }

        deserializer.deserialize_any(WholeVisitor)
    }
}

/// Reads a whole-number field (`#[serde(deserialize_with = "whole")]`); see
/// [`Whole`].
fn whole<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<i128, D::Error> {
    Whole::deserialize(deserializer).map(|w| w.0)
}

/// Reads an optional whole-number field: `null` is no value.
fn optional_whole<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<i128>, D::Error> {
    Option::<Whole>::deserialize(deserializer).map(|w| w.map(|w| w.0))
}

/// A whole number from the request as the `T` the engine takes.
///
/// Below `min` -- a negative count as much as a too-small one -- it is
/// refused as `parameter_out_of_range` with `min` and no upper bound; above
/// the largest `T` (`max`, the type's own limit) with both bounds.
fn whole_in<T: TryFrom<i128>>(
    parameter: &str,
    value: i128,
    min: i128,
    max: i128,
) -> Result<T, WireError> {
    if value < min {
        return Err(WireError::out_of_range(
            parameter,
            min as f64..,
            value as f64,
        ));
    }
    T::try_from(value)
        .map_err(|_| WireError::out_of_range(parameter, min as f64..=max as f64, value as f64))
}

/// A count of at least `min`, as a `usize`; see [`whole_in`].
fn count(parameter: &str, value: i128, min: i128) -> Result<usize, WireError> {
    whole_in(parameter, value, min, usize::MAX as i128)
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// The checked problem's findings. The code and fields are the first one's:
/// they name one thing to fix, which is what a program branching on them can
/// act on. `errors` lists every finding the same way -- `code`, `message` and
/// its fields -- so a caller can point at all of them at once instead of
/// fixing one and re-running; the message joins their texts.
impl From<Vec<ValidationError>> for WireError {
    fn from(errors: Vec<ValidationError>) -> Self {
        let message = errors
            .iter()
            .map(|e| e.message.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        let Some(first) = errors.first() else {
            return WireError::new(
                Code::Internal,
                "internal: a problem refused with no finding".to_string(),
                json!({}),
            );
        };
        let findings: Vec<serde_json::Value> = errors
            .iter()
            .map(|e| {
                let mut finding = json!({ "code": e.kind.code(), "message": e.message });
                if let (Some(into), serde_json::Value::Object(from)) =
                    (finding.as_object_mut(), finding_fields(&e.kind))
                {
                    into.extend(from);
                }
                finding
            })
            .collect();
        let mut fields = finding_fields(&first.kind);
        if let Some(object) = fields.as_object_mut() {
            object.insert("errors".into(), serde_json::Value::Array(findings));
        }
        WireError::new(Code::of(&first.kind), message, fields)
    }
}

/// The values behind one finding: which entity, which setting, and the
/// numbers a range check compared.
fn finding_fields(kind: &ValidationErrorKind) -> serde_json::Value {
    match kind {
        ValidationErrorKind::DuplicateId { entity, id } => {
            json!({ "entity": entity.name(), "id": id })
        }
        ValidationErrorKind::InvalidResourceReference { activity, resource } => {
            json!({ "activity": activity, "resource": resource })
        }
        ValidationErrorKind::InvalidCompanion {
            resource,
            companion,
        } => json!({ "resource": resource, "companion": companion }),
        ValidationErrorKind::InvalidTransportTarget { resource, to } => {
            json!({ "resource": resource, "to": to })
        }
        ValidationErrorKind::NegativeTransport {
            resource,
            to,
            time_ms,
        } => json!({
            "parameter": "transport_times", "resource": resource, "to": to, "min": 0.0,
            "max": null, "got": ms_to_sec(*time_ms),
        }),
        // Two steps of one task with one sequence: the id repeated is the step number.
        ValidationErrorKind::DuplicateSequence { task, sequence } => {
            json!({ "entity": "sequence", "task": task, "id": sequence })
        }
        ValidationErrorKind::OverlapWithoutPreviousStep { activity } => {
            json!({ "parameter": "overlap", "activity": activity })
        }
        ValidationErrorKind::NotInALoad {
            activity,
            resource: _,
            parameter,
        } => json!({ "parameter": parameter, "activity": activity }),
        ValidationErrorKind::OverlapShareOutOfRange {
            activity,
            start_after,
        } => json!({
            "parameter": "overlap.start_after", "activity": activity, "min": 0.0, "max": 1.0,
            "got": start_after,
        }),
        ValidationErrorKind::NegativeOverlapLag {
            activity,
            finish_after_ms,
        } => json!({
            "parameter": "overlap.finish_after", "activity": activity, "min": 0.0, "max": null,
            "got": ms_to_sec(*finish_after_ms),
        }),
        ValidationErrorKind::LagWithoutPredecessor { activity, .. } => {
            json!({ "parameter": "min_lag", "activity": activity })
        }
        ValidationErrorKind::NegativePredecessorLag {
            activity, lag_ms, ..
        } => json!({
            "parameter": "min_lag", "activity": activity, "min": 0.0, "max": null,
            "got": ms_to_sec(*lag_ms),
        }),
        ValidationErrorKind::SplitOutOfRange {
            activity,
            parameter,
            min,
            got,
        } => {
            let (parameter, got) = wire_setting(parameter, *got);
            json!({
                "parameter": format!("split.{parameter}"), "activity": activity,
                "min": *min as f64, "max": null, "got": got,
            })
        }
        ValidationErrorKind::CyclicDependency { activity } => json!({ "activity": activity }),
        ValidationErrorKind::EmptyTask { task } => {
            json!({ "parameter": "operations", "task": task })
        }
        ValidationErrorKind::InvalidPredecessor {
            activity,
            predecessor,
        } => json!({ "activity": activity, "predecessor": predecessor }),
        // A weight must be > 0: zero itself is refused, so the bound is open.
        ValidationErrorKind::WeightOutOfRange { task, weight } => json!({
            "parameter": "weight", "task": task, "min": null, "max": null,
            "exclusive_min": 0.0, "got": weight
        }),
        ValidationErrorKind::NegativeDuration {
            activity,
            duration_ms,
        } => json!({
            "parameter": "processing_time", "activity": activity, "min": 0.0, "max": null,
            "got": ms_to_sec(*duration_ms),
        }),
        // A speed must be > 0: zero itself is refused, so the bound is open.
        ValidationErrorKind::SpeedOutOfRange {
            activity,
            resource,
            speed,
        } => json!({
            "parameter": "resource_speeds", "activity": activity, "resource": resource, "min": null,
            "max": null, "exclusive_min": 0.0, "got": speed,
        }),
        ValidationErrorKind::UsageOutOfRange { activity, usage } => json!({
            "parameter": "usage", "activity": activity, "min": 1.0, "max": null, "got": usage,
        }),
        ValidationErrorKind::CapacityOutOfRange { resource, capacity } => json!({
            "parameter": "capacity", "resource": resource, "min": 1.0, "max": null,
            "got": capacity,
        }),
        // The wait is a time, the other two are units.
        ValidationErrorKind::LoadWaitOutOfRange {
            resource,
            parameter,
            got,
            min,
            max,
        } => {
            let (parameter, got) = wire_setting(parameter, *got);
            json!({
                "parameter": format!("loads.{parameter}"), "resource": resource, "min": min,
                "max": max, "got": got,
            })
        }
        ValidationErrorKind::TardinessWeightOutOfRange { weight } => json!({
            "parameter": "ga_config.tardiness_weight", "min": 0.0, "max": 1.0, "got": weight,
        }),
        ValidationErrorKind::ReversedCalendarPeriod {
            resource,
            period,
            index,
            start_ms,
            end_ms,
        } => json!({
            "parameter": format!("calendar.{}", period.name()), "resource": resource,
            "index": index, "start": ms_to_sec(*start_ms), "end": ms_to_sec(*end_ms),
        }),
        ValidationErrorKind::ReversedActivityCalendarPeriod {
            activity,
            period,
            index,
            start_ms,
            end_ms,
        } => json!({
            "parameter": format!("calendar.{}", period.name()), "activity": activity,
            "index": index, "start": ms_to_sec(*start_ms), "end": ms_to_sec(*end_ms),
        }),
    }
}

/// A setting of the model as the wire spells it: a time (`max_wait_ms`) is
/// there in seconds and without the unit in its name.
fn wire_setting(parameter: &str, got: i64) -> (&str, f64) {
    match parameter.strip_suffix("_ms") {
        Some(time) => (time, ms_to_sec(got)),
        None => (parameter, got as f64),
    }
}

/// Every refusal crosses into JavaScript as an `Error` whose `message` is the
/// readable text and which carries `code` -- a stable reason -- and the values
/// behind it as further properties (`id`, `parameter`, `got`, ...). A program
/// branches on `err.code` and reads the fields; `err.message` reads as it
/// always did.
fn js_err(error: impl Into<WireError>) -> JsValue {
    let error = error.into();
    let js = js_sys::Error::new(&error.message);
    // `json_compatible` turns the map into a plain object; the default would
    // produce a JavaScript `Map`, which `Object.assign` does not read.
    if let Ok(fields) = error
        .fields
        .serialize(&serde_wasm_bindgen::Serializer::json_compatible())
    {
        js_sys::Object::assign(&js, &fields.into());
    }
    js.into()
}

/// Serializes a response; a failure is reported rather than unwrapped.
///
/// A map becomes a plain object. The serializer's default is a JavaScript
/// `Map`, and serde sees a map wherever a struct flattens another
/// (`SearchOutput`): the answer would arrive with no `cost` property to read.
fn to_js<T: Serialize>(value: &T) -> Result<JsValue, JsValue> {
    value
        .serialize(&serde_wasm_bindgen::Serializer::new().serialize_maps_as_objects(true))
        .map_err(|e| js_err(WireError::internal(e.to_string())))
}

/// What an argument is to the request, which decides how a refusal names a
/// place inside it. Every reason names one place the same way.
#[derive(Clone, Copy)]
enum Arg {
    /// An object whose fields are the request's own: a place is named from the
    /// field down (`jobs[0].id`).
    Request(&'static str),
    /// One part of the request -- an array, a record beside the others: a place
    /// is named from the argument down (`design[1]`, `reference.m`).
    Part(&'static str),
}

impl Arg {
    fn name(self) -> &'static str {
        match self {
            Arg::Request(name) | Arg::Part(name) => name,
        }
    }

    /// What the path to a place inside the argument starts from.
    fn root(self) -> &'static str {
        match self {
            Arg::Request(_) => "",
            Arg::Part(name) => name,
        }
    }
}

/// A NaN or ±Infinity found in a JS argument, and where it sits.
///
/// JSON has no non-finite numbers, so on the way to the wire schema
/// `serde_json` turns one into `null` and the caller would be told a value has
/// the wrong type. [`find_non_finite`] looks before that happens, so the
/// refusal names the real reason and the place.
struct NonFinite {
    /// Where the number sits: `.key` and `[i]` steps down from [`Arg::root`] to
    /// the array or field that holds it.
    parameter: String,
    /// The number's position, when it is an array element.
    index: Option<usize>,
    value: f64,
}

impl NonFinite {
    fn message(&self) -> String {
        let at = match self.index {
            Some(i) => format!("{}[{i}]", self.parameter),
            None => self.parameter.clone(),
        };
        let got = if self.value.is_nan() {
            "NaN"
        } else if self.value > 0.0 {
            "Infinity"
        } else {
            "-Infinity"
        };
        format!("{at}: expected a finite number, got {got}")
    }

    /// `parameter` and `index` (`null` when the number is not an array element).
    fn fields(&self) -> serde_json::Value {
        serde_json::json!({ "parameter": self.parameter, "index": self.index })
    }
}

/// The name of the field `key` of the object at `path`.
fn field_path(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

/// The first NaN or ±Infinity in `value`, searching arrays, iterables and
/// plain objects. `allow_nan` lets NaN through for an input that reads it as a
/// missing value; it then arrives as `null`.
fn find_non_finite(value: &JsValue, parameter: &str, allow_nan: bool) -> Option<NonFinite> {
    let refused = |n: f64| !n.is_finite() && !(allow_nan && n.is_nan());
    let found = |index: Option<usize>, value: f64| NonFinite {
        parameter: parameter.to_string(),
        index,
        value,
    };
    if let Some(n) = value.as_f64() {
        return refused(n).then(|| found(None, n));
    }
    if !value.is_object() {
        return None;
    }
    if let Ok(Some(items)) = js_sys::try_iter(value) {
        for (i, item) in items.enumerate() {
            // An iterator that throws is left for serde to report.
            let item = item.ok()?;
            match item.as_f64() {
                Some(n) if refused(n) => return Some(found(Some(i), n)),
                Some(_) => {}
                None => {
                    let inner = find_non_finite(&item, &format!("{parameter}[{i}]"), allow_nan);
                    if inner.is_some() {
                        return inner;
                    }
                }
            }
        }
        return None;
    }
    let object: &js_sys::Object = wasm_bindgen::JsCast::unchecked_ref(value);
    for entry in js_sys::Object::entries(object).iter() {
        let pair: js_sys::Array = wasm_bindgen::JsCast::unchecked_into(entry);
        let key = pair.get(0).as_string().unwrap_or_default();
        let inner = find_non_finite(&pair.get(1), &field_path(parameter, &key), allow_nan);
        if inner.is_some() {
            return inner;
        }
    }
    None
}

/// Deserialize a native JS value, rejecting JSON strings with an actionable
/// message and prefixing the offending parameter name to any serde error.
fn from_js<T: serde::de::DeserializeOwned>(value: JsValue, arg: Arg) -> Result<T, JsValue> {
    let param = arg.name();
    let refuse = |message: String| js_err(WireError::malformed_input(param, message));
    if value.as_string().is_some() {
        return Err(refuse(format!(
            "{param}: expected a native JS object/array, got a string — \
             pass the value directly, not JSON.stringify(...)"
        )));
    }
    if let Some(mut found) = find_non_finite(&value, arg.root(), false) {
        if found.parameter.is_empty() {
            found.parameter.push_str(param);
        }
        return Err(js_err(WireError::new(
            Code::ValueNotFinite,
            found.message(),
            found.fields(),
        )));
    }
    // serde-wasm-bindgen reads only a struct's declared fields from a JS
    // object, so `deny_unknown_fields` never sees extra keys. Round-trip
    // through serde_json::Value so the strict wire schema is enforced.
    let json: serde_json::Value =
        serde_wasm_bindgen::from_value(value).map_err(|e| refuse(format!("{param}: {e}")))?;
    from_json(json, arg).map_err(js_err)
}

/// The half of [`from_js`] that enforces the wire schema, apart from the
/// `JsValue` (which cannot be built off `wasm32`) so tests walk the same path a
/// JS caller does. A refusal names where it stopped: see [`failure_site`].
fn from_json<T: serde::de::DeserializeOwned>(
    json: serde_json::Value,
    arg: Arg,
) -> Result<T, WireError> {
    let param = arg.name();
    serde_path_to_error::deserialize(crate::objects_only::ObjectsOnly(json)).map_err(|e| {
        let (parameter, index) = failure_site(arg, e.path());
        let mut err =
            WireError::malformed_input(&parameter, format!("{param}: {}: {}", e.path(), e.inner()));
        if let Some(i) = index {
            err.fields["index"] = serde_json::json!(i);
        }
        err
    })
}

/// Where in the argument `arg` a request stopped deserializing, as the
/// refusal reports it: the field (`design[1]`, `points[0].y`) and, when the
/// failure sits in an array, its position there -- the same `parameter` /
/// `index` a number array read element by element reports. Without it a
/// `null` three levels down was "invalid type: null, expected f64" with no
/// way to say which row (the gap `read_numbers` closed for bare arrays).
fn failure_site(arg: Arg, path: &serde_path_to_error::Path) -> (String, Option<usize>) {
    use serde_path_to_error::Segment;
    let segments: Vec<&Segment> = path.iter().collect();
    let index = segments.iter().rev().find_map(|s| match s {
        Segment::Seq { index } => Some(*index),
        _ => None,
    });
    // A trailing `[i]` is the index, not part of the name.
    let named = match segments.last() {
        Some(Segment::Seq { .. }) => &segments[..segments.len() - 1],
        _ => &segments[..],
    };
    let mut name = arg.root().to_string();
    for segment in named {
        match segment {
            Segment::Seq { index } => name.push_str(&format!("[{index}]")),
            Segment::Map { key } | Segment::Enum { variant: key } => {
                name = field_path(&name, key);
            }
            Segment::Unknown => name.push_str(".?"),
        }
    }
    // A failure at the root (a missing field) is named by the argument itself.
    if name.is_empty() {
        name.push_str(arg.name());
    }
    (name, index)
}

// ══════════════════════════════════════════════════════════════════════════════
// run_schedule — dispatching rules (single / parallel machines)
// ══════════════════════════════════════════════════════════════════════════════

// ── input schema ─────────────────────────────────────────────────────────────

#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct InputJob {
    id: String,
    processing_time: f64,
    #[serde(default)]
    #[tsify(optional)]
    #[tsify(type = "number | null")]
    due_date: Option<f64>,
    #[serde(default)]
    #[tsify(optional)]
    #[tsify(type = "number | null")]
    release_time: Option<f64>,
    /// WSPT/ATC weight `w_j` (> 0, default 1): a heavier job goes earlier.
    #[serde(default = "default_weight")]
    #[tsify(optional)]
    weight: f64,
    /// Read by the `PRIORITY` rule only (higher goes first, default 0).
    #[serde(default)]
    #[tsify(optional)]
    priority: i32,
}

fn default_weight() -> f64 {
    1.0
}

fn default_rule() -> String {
    "SPT".to_string()
}

fn default_num_machines() -> i128 {
    1
}

/// What an omitted `config` means: the same values an empty `config: {}`
/// gets field by field. A derived `Default` would ignore the serde defaults
/// and give `rule: ""` and `num_machines: 0`.
impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            rule: default_rule(),
            num_machines: default_num_machines(),
            atc_k: None,
        }
    }
}

#[cfg(test)]
impl ScheduleConfig {
    fn default_for(rule: &str) -> Self {
        Self {
            rule: rule.to_string(),
            ..Self::default()
        }
    }
}

#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct ScheduleConfig {
    #[serde(default = "default_rule")]
    #[tsify(optional)]
    #[tsify(
        type = "\"SPT\" | \"LPT\" | \"EDD\" | \"FCFS\" | \"CR\" | \"WSPT\" | \"MST\" | \"S/RO\" | \"SRO\" | \"ATC\" | \"LWKR\" | \"MWKR\" | \"PRIORITY\""
    )]
    #[cfg_attr(test, schemars(schema_with = "card_schema::rule"))]
    rule: String,
    /// Number of identical parallel machines, at least 1 (default: 1 = single
    /// machine). Read signed so a negative count is a range refusal: [`Whole`].
    #[serde(default = "default_num_machines", deserialize_with = "whole")]
    #[tsify(optional, type = "number")]
    num_machines: i128,
    /// Lookahead parameter `k` of the ATC rule (> 0; default 2). Read by
    /// `ATC` only: given with any other rule it is refused (`invalid_option`)
    /// rather than ignored.
    #[serde(default)]
    #[tsify(optional)]
    #[tsify(type = "number | null")]
    atc_k: Option<f64>,
}

#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct ScheduleInput {
    jobs: Vec<InputJob>,
    #[serde(default)]
    #[tsify(optional)]
    config: ScheduleConfig,
}

// ── output schema ────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
struct OutputJob {
    id: String,
    start: f64,
    end: f64,
    tardiness: f64,
    /// Machine index (0-based). Always 0 for single-machine mode.
    machine: usize,
}

#[derive(Debug, Serialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
struct MachineUtilization {
    machine: usize,
    busy_time: f64,
    utilization: f64,
}

#[derive(Debug, Serialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
struct ScheduleOutput {
    schedule: Vec<OutputJob>,
    makespan: f64,
    total_tardiness: f64,
    /// Busy time and utilization (busy time over makespan) of every machine,
    /// one entry per `config.num_machines` -- one machine included.
    machine_utilization: Vec<MachineUtilization>,
}

// ── conversion helpers ──────────────────────────────────────────────────────

/// Seconds -> milliseconds (i64), rounded to the nearest millisecond -- the
/// engine's time unit, so 0.0004 s is 0 ms and 0.0005 s is 1 ms (README).
fn sec_to_ms(secs: f64) -> i64 {
    (secs * 1_000.0).round() as i64
}

/// Milliseconds -> seconds (f64).
fn ms_to_sec(ms: i64) -> f64 {
    ms as f64 / 1_000.0
}

/// Build a `Task` with a single activity from an `InputJob`.
///
/// - `processing_time` (seconds) -> `ActivityDuration::fixed` (ms)
/// - `due_date` (seconds) -> `Task::deadline` (ms)
/// - `release_time` (seconds) -> `Task::release_time` (ms)
/// - `weight` -> `Task::weight`, `priority` -> `Task::priority`
fn build_task(job: &InputJob) -> Task {
    let duration_ms = sec_to_ms(job.processing_time);
    let activity = Activity::new(format!("{}_O1", job.id), &job.id, 0)
        .with_duration(ActivityDuration::fixed(duration_ms))
        .with_requirement(ResourceRequirement::new(MACHINE));

    let mut task = Task::new(&job.id)
        .with_priority(job.priority)
        .with_weight(job.weight)
        .with_activity(activity);

    if let Some(dd) = job.due_date {
        task.deadline = Some(sec_to_ms(dd));
    }
    if let Some(rt) = job.release_time {
        task.release_time = Some(sec_to_ms(rt));
    }

    task
}

/// Refuses a job `id` given to two jobs.
///
/// The output names jobs by `id` alone. A dispatching schedule would list two
/// entries under one name that the caller cannot tell apart, and the job-shop
/// solver keys its problem by task id, so one of the two jobs silently left
/// the schedule.
fn refuse_repeated_ids<'a>(ids: impl IntoIterator<Item = &'a str>) -> Result<(), WireError> {
    let mut first_at: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (position, id) in ids.into_iter().enumerate() {
        if let Some(first) = first_at.insert(id, position) {
            return Err(WireError::new(
                Code::DuplicateId,
                format!(
                    "job {id:?}: the id is given twice, at positions {first} and {position} \
                     of jobs (counting from 0); the schedule names jobs by id, so every \
                     job needs its own"
                ),
                json!({ "entity": "job", "id": id, "first": first, "second": position }),
            ));
        }
    }
    Ok(())
}

/// Refuses a job value the schedule would otherwise use silently wrong: a
/// negative or non-finite processing time, or a weight that is not finite and
/// `> 0` (WSPT and ATC rank by `w / p`, so a zero or negative weight would
/// put the job where no weight puts it). Fields name the job by `index` and
/// `id`.
fn refuse_job_values(jobs: &[InputJob]) -> Result<(), WireError> {
    for (index, job) in jobs.iter().enumerate() {
        // A processing time of 0 is accepted (closed bound), a weight of 0 is
        // not (open bound).
        let (parameter, got, rule, bounds) =
            if !(job.processing_time.is_finite() && job.processing_time >= 0.0) {
                (
                    "processing_time",
                    job.processing_time,
                    "finite and >= 0",
                    Bounds::of(0.0..),
                )
            } else if !(job.weight.is_finite() && job.weight > 0.0) {
                (
                    "weight",
                    job.weight,
                    "finite and > 0",
                    Bounds::of((Bound::Excluded(0.0), Bound::Unbounded)),
                )
            } else {
                continue;
            };
        let mut fields = json!({
            "parameter": parameter, "got": got, "index": index, "id": job.id,
        });
        bounds.insert_into(&mut fields);
        return Err(WireError::new(
            Code::ParameterOutOfRange,
            format!(
                "job {:?} (position {index} of jobs, counting from 0): {parameter} must be {rule}, got {got}",
                job.id
            ),
            fields,
        ));
    }
    let latest_release = jobs
        .iter()
        .map(|j| j.release_time.unwrap_or(0.0))
        .fold(0.0, f64::max);
    refuse_time_span(jobs.iter().map(|j| j.processing_time).sum::<f64>() + latest_release)
}

/// The most time, in seconds, a schedule may add up to. The engine counts
/// milliseconds in 64 bits and adds durations, waits and moves, so what the
/// times of a request can add up to is held to a quarter of what 64 bits hold
/// (about 73 million years): a larger sum would overflow -- a panic in a debug
/// build, a wrapped negative time in one without overflow checks.
const MAX_SPAN_S: f64 = (i64::MAX / 4) as f64 / 1_000.0;

/// Refuses a request whose times add up to more than [`MAX_SPAN_S`]: every
/// processing time, plus the latest release, plus (for a job shop) the
/// longest move between machines once per operation.
fn refuse_time_span(span: f64) -> Result<(), WireError> {
    if span <= MAX_SPAN_S {
        return Ok(());
    }
    let mut fields = json!({ "parameter": "total_time", "got": span });
    Bounds::of(0.0..=MAX_SPAN_S).insert_into(&mut fields);
    Err(WireError::new(
        Code::ParameterOutOfRange,
        format!(
            "the times given add up to {span} seconds; the engine counts milliseconds in 64 bits, so they must add up to at most {MAX_SPAN_S}"
        ),
        fields,
    ))
}

// ── rule selection ──────────────────────────────────────────────────────────

/// The rule names `build_engine` accepts, in the order the README lists them.
const RULES: [&str; 13] = [
    "SPT", "LPT", "EDD", "FCFS", "CR", "WSPT", "MST", "S/RO", "SRO", "ATC", "LWKR", "MWKR",
    "PRIORITY",
];

/// The settings a `run_schedule` request's `config` can carry besides `rule`.
/// Which of them a rule reads is [`rule_reads`].
const RULE_SETTINGS: [&str; 2] = ["num_machines", "atc_k"];

/// Whether `rule` reads `setting` (one of [`RULE_SETTINGS`]): the one table
/// both the refusal of a setting the rule does not read and the published
/// catalog ([`available_rules`]) come from. `num_machines` is read by every
/// rule, `atc_k` by `ATC` only.
fn rule_reads(rule: &str, setting: &str) -> bool {
    match setting {
        "num_machines" => true,
        "atc_k" => rule == "ATC",
        _ => false,
    }
}

/// One dispatching rule and the `config` settings it reads; a request giving
/// any other setting with this rule is refused (`invalid_option`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct RuleInfo {
    /// The rule, as a request's `config.rule` names it.
    #[tsify(
        type = "\"SPT\" | \"LPT\" | \"EDD\" | \"FCFS\" | \"CR\" | \"WSPT\" | \"MST\" | \"S/RO\" | \"ATC\" | \"LWKR\" | \"MWKR\" | \"PRIORITY\""
    )]
    #[cfg_attr(test, schemars(schema_with = "card_schema::rule_name"))]
    name: String,
    /// The settings it reads, in [`RULE_SETTINGS`] order.
    #[tsify(type = "(\"num_machines\" | \"atc_k\")[]")]
    #[cfg_attr(test, schemars(schema_with = "card_schema::rule_settings"))]
    reads: Vec<String>,
}

/// Every rule, once each (`"SRO"` is another spelling of `"S/RO"`), with the
/// settings it reads.
fn rule_catalog() -> Vec<RuleInfo> {
    RULES
        .into_iter()
        .filter(|r| *r != "SRO")
        .map(|rule| RuleInfo {
            name: rule.to_string(),
            reads: RULE_SETTINGS
                .into_iter()
                .filter(|s| rule_reads(rule, s))
                .map(String::from)
                .collect(),
        })
        .collect()
}

/// Every dispatching rule `run_schedule` takes, with the `config` settings
/// each reads: `[{ name: "SPT", reads: ["num_machines"] }, ..., { name: "ATC",
/// reads: ["num_machines", "atc_k"] }, ...]`.
///
/// It is the table `run_schedule`'s refusal of a setting the rule does not
/// read (`invalid_option`) comes from, so a form can show only the settings
/// that change the chosen rule's run.
#[wasm_bindgen(unchecked_return_type = "RuleInfo[]")]
pub fn available_rules() -> Result<JsValue, JsValue> {
    serde_wasm_bindgen::to_value(&rule_catalog())
        .map_err(|e| js_err(WireError::internal(e.to_string())))
}

// ── vocabularies ────────────────────────────────────────────────────────────

/// A refusal reason: the `code` an `Error` carries and the fields that can
/// stand beside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct RefusalCode {
    code: String,
    fields: Vec<String>,
}

/// A violation a checker reports: its `code`, the fields beside it, and the
/// functions that report it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct ViolationCode {
    code: String,
    fields: Vec<String>,
    #[tsify(type = "(\"check_jobshop\" | \"check_tasks\")[]")]
    #[cfg_attr(test, schemars(schema_with = "card_schema::checkers"))]
    checkers: Vec<String>,
}

/// What this package can answer with besides a result: every refusal `code`
/// and every checker violation `code`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct Codes {
    refusals: Vec<RefusalCode>,
    violations: Vec<ViolationCode>,
}

/// The vocabularies, from the tables the refusals and violations are built
/// from: [`Code`] and [`ScheduleViolation::examples`].
fn code_catalog() -> Codes {
    let names = |fields: &[&str]| fields.iter().map(|f| f.to_string()).collect();
    Codes {
        refusals: Code::ALL
            .into_iter()
            .map(|c| RefusalCode {
                code: c.name().to_string(),
                fields: names(c.fields()),
            })
            .collect(),
        violations: ScheduleViolation::examples()
            .iter()
            .map(|v| {
                let value = serde_json::to_value(v).expect("a violation serializes");
                let object = value.as_object().expect("a violation is an object");
                ViolationCode {
                    code: object["code"].as_str().expect("tagged").to_string(),
                    fields: object.keys().filter(|k| *k != "code").cloned().collect(),
                    checkers: v.checkers(),
                }
            })
            .collect(),
    }
}

/// Every refusal `code` the functions of this package throw, with the fields
/// that can come with it, and every violation `code` `check_jobshop` and
/// `check_tasks` report:
/// `{ refusals: [{ code, fields }], violations: [{ code, fields, checkers }] }`.
///
/// It is built from the tables the refusals and violations come from, so a
/// caller that translates codes can check its list against the package's.
#[wasm_bindgen(unchecked_return_type = "Codes")]
pub fn codes() -> Result<JsValue, JsValue> {
    serde_wasm_bindgen::to_value(&code_catalog())
        .map_err(|e| js_err(WireError::internal(e.to_string())))
}

/// Builds the rule engine `rule` names. A setting only some rules read
/// (`atc_k`) is refused when the chosen rule does not read it -- it used to
/// be ignored, so a caller tuning `k` under another rule saw no effect and
/// no error.
///
/// `at` is where the request keeps the two settings (`"config."`, or nothing).
fn build_engine(rule: &str, atc_k: Option<f64>, at: &str) -> Result<RuleEngine, WireError> {
    let engine = RuleEngine::new();
    let engine = match rule {
        "SPT" => engine.with_rule(rules::Spt),
        "LPT" => engine.with_rule(rules::Lpt),
        "EDD" => engine.with_rule(rules::Edd),
        "FCFS" => engine.with_rule(rules::Fifo),
        "CR" => engine.with_rule(rules::Cr),
        "WSPT" => engine.with_rule(rules::Wspt),
        "MST" => engine.with_rule(rules::Mst),
        "S/RO" | "SRO" => engine.with_rule(rules::Sro),
        "ATC" => engine.with_rule(atc_rule(atc_k, at)?),
        "LWKR" => engine.with_rule(rules::Lwkr),
        "MWKR" => engine.with_rule(rules::Mwkr),
        "PRIORITY" => engine.with_rule(rules::Priority),
        other => {
            return Err(WireError::unknown_option(
                &format!("{at}rule"),
                other,
                &RULES,
            ))
        }
    };
    if atc_k.is_some() && !rule_reads(rule, "atc_k") {
        let readers: Vec<&str> = RULES
            .into_iter()
            .filter(|r| *r != "SRO" && rule_reads(r, "atc_k"))
            .collect();
        return Err(WireError::new(
            Code::InvalidOption,
            format!(
                "{at}atc_k is read by {} -- rule \"{rule}\" does not read it; leave it out",
                readers.join(", ")
            ),
            json!({ "parameter": format!("{at}atc_k"), "rule": rule }),
        ));
    }
    Ok(engine)
}

/// The ATC rule with the given lookahead `k`, or the rule's default when it
/// is left out. `k` divides the slack, so it must be finite and `> 0`.
fn atc_rule(atc_k: Option<f64>, at: &str) -> Result<rules::Atc, WireError> {
    match atc_k {
        None => Ok(rules::Atc::default()),
        Some(k) if k.is_finite() && k > 0.0 => Ok(rules::Atc::with_k(k)),
        Some(k) => Err(WireError::out_of_range(
            &format!("{at}atc_k"),
            (Bound::Excluded(0.0), Bound::Unbounded),
            k,
        )),
    }
}

// ── simulation ──────────────────────────────────────────────────────────────

/// Resource type of the identical machines `run_schedule` dispatches on.
const MACHINE: &str = "Machine";

/// Dispatches the jobs on `num_machines` identical machines with the
/// scheduler every other path uses ([`SimpleScheduler`]): at each decision
/// the rule judges the jobs waiting then, on a context filled for that
/// moment, so a rule that reads the clock (CR, MST, S/RO, ATC) or the queue
/// (ATC's average) sees the state it is about.
///
/// [`SimpleScheduler`]: crate::scheduler::SimpleScheduler
fn dispatch(
    tasks: Vec<Task>,
    engine: RuleEngine,
    num_machines: usize,
) -> Result<Vec<OutputJob>, WireError> {
    let problem = machines_problem(tasks, num_machines)?;
    let schedule = crate::scheduler::SimpleScheduler::new()
        .with_rule_engine(engine)
        .schedule(&problem, 0);
    output_jobs(&problem, &schedule)
}

/// The problem of `tasks` on `num_machines` identical machines `M0`, `M1`, …
fn machines_problem(tasks: Vec<Task>, num_machines: usize) -> Result<Problem, WireError> {
    let machines: Vec<Resource> = (0..num_machines)
        .map(|m| Resource::new(format!("M{m}"), MACHINE))
        .collect();
    Problem::new(tasks, machines).map_err(|e| WireError::internal(format!("{e:?}")))
}

/// A schedule of a [`machines_problem`] as the jobs `run_schedule` reports.
fn output_jobs(
    problem: &Problem,
    schedule: &crate::models::Schedule,
) -> Result<Vec<OutputJob>, WireError> {
    let tasks: std::collections::HashMap<&str, &Task> =
        problem.tasks().iter().map(|t| (t.id.as_str(), t)).collect();
    schedule
        .assignments
        .iter()
        .map(|a| {
            let task = tasks
                .get(a.task_id.as_str())
                .expect("an assignment names a task of the problem");
            let machine = a.resource_id[1..]
                .parse()
                .expect("machines are named M<index>");
            Ok(OutputJob {
                id: task.id.clone(),
                start: ms_to_sec(a.start_ms),
                end: ms_to_sec(a.end_ms),
                tardiness: ms_to_sec(task.tardiness_ms(a.end_ms)),
                machine,
            })
        })
        .collect()
}

/// Compute per-machine utilization from a schedule and makespan.
fn compute_utilization(
    schedule: &[OutputJob],
    num_machines: usize,
    makespan: f64,
) -> Vec<MachineUtilization> {
    let mut busy = vec![0.0_f64; num_machines];
    for job in schedule {
        busy[job.machine] += job.end - job.start;
    }
    busy.iter()
        .enumerate()
        .map(|(i, &b)| MachineUtilization {
            machine: i,
            busy_time: b,
            // A schedule of zero length keeps no machine busy.
            utilization: if makespan > 0.0 { b / makespan } else { 0.0 },
        })
        .collect()
}

// ── public API: run_schedule ────────────────────────────────────────────────

/// Run a dispatching schedule on single or parallel identical machines.
///
/// # Arguments
/// `jobs` -- A native JS object matching `ScheduleInput`.
///
/// # Returns
/// A JS object matching `ScheduleOutput` on success. A refusal throws an
/// `Error` carrying `code` (see the README's *Errors*).
///
/// # Backward Compatibility
/// When `config.num_machines` is omitted (defaults to 1), behavior is
/// identical to the original single-machine implementation.
#[wasm_bindgen(unchecked_return_type = "ScheduleOutput")]
pub fn run_schedule(
    #[wasm_bindgen(unchecked_param_type = "ScheduleInput")] input: JsValue,
) -> Result<JsValue, JsValue> {
    let input: ScheduleInput = from_js(input, Arg::Request("input"))?;
    to_js(&schedule_jobs(&input).map_err(js_err)?)
}

/// The whole of `run_schedule` past the JS boundary: validate, then dispatch.
/// Tests call this, so they walk the path a JS caller does.
fn schedule_jobs(input: &ScheduleInput) -> Result<ScheduleOutput, WireError> {
    let num_machines = count("config.num_machines", input.config.num_machines, 1)?;
    let engine = build_engine(&input.config.rule, input.config.atc_k, "config.")?;
    if input.jobs.is_empty() {
        return Ok(ScheduleOutput {
            schedule: vec![],
            makespan: 0.0,
            total_tardiness: 0.0,
            machine_utilization: compute_utilization(&[], num_machines, 0.0),
        });
    }

    refuse_repeated_ids(input.jobs.iter().map(|j| j.id.as_str()))?;
    refuse_job_values(&input.jobs)?;
    let tasks: Vec<Task> = input.jobs.iter().map(build_task).collect();

    let schedule = dispatch(tasks, engine, num_machines)?;
    Ok(schedule_output(schedule, num_machines))
}

/// The jobs of a schedule with its makespan, total tardiness and machine
/// utilization.
fn schedule_output(schedule: Vec<OutputJob>, num_machines: usize) -> ScheduleOutput {
    let makespan = schedule.iter().map(|j| j.end).fold(0.0_f64, f64::max);
    let total_tardiness: f64 = schedule.iter().map(|j| j.tardiness).sum();
    let machine_utilization = compute_utilization(&schedule, num_machines, makespan);
    ScheduleOutput {
        schedule,
        makespan,
        total_tardiness,
        machine_utilization,
    }
}

// ── public API: search_schedule ─────────────────────────────────────────────

/// How `search_schedule` searches: the random-key population, its budget,
/// the seed and the weight of tardiness against makespan in the cost.
#[derive(Debug, Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct SearchConfig {
    /// Keys per generation, at least 3 (default 40).
    #[serde(default = "default_search_population", deserialize_with = "whole")]
    #[tsify(optional, type = "number")]
    population_size: i128,
    /// Generations at most, at least 1 (default 100).
    #[serde(default = "default_search_generations", deserialize_with = "whole")]
    #[tsify(optional, type = "number")]
    max_generations: i128,
    /// Generations without a better schedule before the search stops, at
    /// least 0 (default 30); 0 never stops for a stall -- the search runs on
    /// to `max_generations` or `time_limit_ms`.
    #[serde(default = "default_search_stagnation", deserialize_with = "whole")]
    #[tsify(optional, type = "number")]
    stagnation_limit: i128,
    /// From 0 to 2^64 - 1: the same request and seed give the same schedule
    /// when the search ends on its own budget. Absent: fresh entropy.
    #[serde(default, deserialize_with = "optional_whole")]
    #[tsify(optional, type = "number | null")]
    seed: Option<i128>,
    /// Wall-clock budget in milliseconds, at least 1. Absent: none.
    #[serde(default, deserialize_with = "optional_whole")]
    #[tsify(optional, type = "number | null")]
    time_limit_ms: Option<i128>,
    /// In `[0, 1]`: the cost is `(1 - w)` × makespan + `w` × total tardiness
    /// (default 0, makespan only).
    #[serde(default)]
    #[tsify(optional)]
    tardiness_weight: f64,
}

fn default_search_population() -> i128 {
    40
}

fn default_search_generations() -> i128 {
    100
}

fn default_search_stagnation() -> i128 {
    30
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            population_size: default_search_population(),
            max_generations: default_search_generations(),
            stagnation_limit: default_search_stagnation(),
            seed: None,
            time_limit_ms: None,
            tardiness_weight: 0.0,
        }
    }
}

/// What `search_schedule` found: the schedule (as `run_schedule` reports
/// one), its cost and the cost of the rule's own schedule, and how the search
/// ended.
#[derive(Debug, Serialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
struct SearchOutput {
    #[serde(flatten)]
    result: ScheduleOutput,
    /// The schedule's cost in seconds: `(1 - w)` × makespan + `w` × total
    /// tardiness.
    cost: f64,
    /// The cost of the schedule `config.rule` gives by itself -- `cost` is
    /// never above it.
    dispatching_cost: f64,
    /// Generations the search ran (0 for fewer than two jobs).
    generations: usize,
    /// Why the search stopped: `"iteration_limit"` (it ran `max_generations`),
    /// `"no_improvement"` (`stagnation_limit` generations without a better
    /// schedule), `"time_limit"`, or `"completed"` for fewer than two jobs.
    #[tsify(
        type = "\"completed\" | \"optimal\" | \"target_reached\" | \"iteration_limit\" | \"no_improvement\" | \"time_limit\" | \"cancelled\""
    )]
    #[cfg_attr(test, schemars(schema_with = "card_schema::stop_reason"))]
    stop_reason: StopReason,
}

/// Search the order dispatching takes the jobs in: a biased random-key
/// genetic algorithm gives each job a key that moves it in a base order (the
/// one `config.rule` decides in, or the jobs' slack), and each set of keys is
/// decoded by the dispatcher with the places so moved deciding. Every
/// schedule it considers is one `run_schedule` could build, and the answer is
/// the better of the best keyed one and `config.rule`'s own -- never worse
/// than `run_schedule` on the same `jobs`.
///
/// # Arguments
/// `jobs` -- as `run_schedule` takes it; `config.rule` is the schedule the
/// search starts from and is measured against. `search` -- optional
/// `SearchConfig`.
///
/// # Returns
/// A JS object matching `SearchOutput`. A refusal throws an `Error` carrying
/// `code` (see the README's *Errors*).
#[wasm_bindgen(unchecked_return_type = "SearchOutput")]
pub fn search_schedule(
    #[wasm_bindgen(unchecked_param_type = "ScheduleInput")] input: JsValue,
    #[wasm_bindgen(unchecked_optional_param_type = "SearchConfig | null")] search: Option<JsValue>,
) -> Result<JsValue, JsValue> {
    let input: ScheduleInput = from_js(input, Arg::Request("input"))?;
    let config: SearchConfig = match search {
        Some(s) if !s.is_null() && !s.is_undefined() => from_js(s, Arg::Part("search"))?,
        _ => SearchConfig::default(),
    };
    to_js(&search_jobs(&input, &config).map_err(js_err)?)
}

/// The search's settings as its runner takes them, each refused by name when
/// it is out of range.
fn brkga_config(search: &SearchConfig) -> Result<u_metaheur::brkga::BrkgaConfig, WireError> {
    let mut brkga = u_metaheur::brkga::BrkgaConfig::new(1)
        .with_population_size(count("search.population_size", search.population_size, 3)?)
        .with_max_generations(count("search.max_generations", search.max_generations, 1)?)
        .with_stagnation_limit(count(
            "search.stagnation_limit",
            search.stagnation_limit,
            0,
        )?);
    if let Some(seed) = search.seed {
        brkga = brkga.with_seed(whole_in::<u64>("search.seed", seed, 0, u64::MAX.into())?);
    }
    if let Some(limit) = search.time_limit_ms {
        brkga = brkga.with_time_limit_ms(count("search.time_limit_ms", limit, 1)? as u64);
    }
    if !(0.0..=1.0).contains(&search.tardiness_weight) {
        return Err(WireError::out_of_range(
            "search.tardiness_weight",
            0.0..=1.0,
            search.tardiness_weight,
        ));
    }
    Ok(brkga)
}

/// The whole of `search_schedule` past the JS boundary.
fn search_jobs(input: &ScheduleInput, search: &SearchConfig) -> Result<SearchOutput, WireError> {
    let num_machines = count("config.num_machines", input.config.num_machines, 1)?;
    let engine = build_engine(&input.config.rule, input.config.atc_k, "config.")?;
    let brkga = brkga_config(search)?;
    if input.jobs.is_empty() {
        return Ok(SearchOutput {
            result: schedule_output(vec![], num_machines),
            cost: 0.0,
            dispatching_cost: 0.0,
            generations: 0,
            stop_reason: StopReason::Completed,
        });
    }
    refuse_repeated_ids(input.jobs.iter().map(|j| j.id.as_str()))?;
    refuse_job_values(&input.jobs)?;
    let tasks: Vec<Task> = input.jobs.iter().map(build_task).collect();
    let problem = machines_problem(tasks, num_machines)?;
    let scheduler = crate::scheduler::SimpleScheduler::new().with_rule_engine(engine);
    let found = crate::scheduler::DispatchSearch::new(scheduler, brkga)
        .with_tardiness_weight(search.tardiness_weight)
        .search(&problem, 0)
        .map_err(|e| settings_refused("search", e))?;
    Ok(SearchOutput {
        result: schedule_output(output_jobs(&problem, &found.schedule)?, num_machines),
        cost: found.cost / 1_000.0,
        dispatching_cost: found.dispatching_cost / 1_000.0,
        generations: found.generations,
        stop_reason: found.stop_reason,
    })
}

// ══════════════════════════════════════════════════════════════════════════════
// solve_jobshop — GA-based job-shop scheduling
// ══════════════════════════════════════════════════════════════════════════════

// ── input schema ────────────────────────────────────────────────────────────

#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct JobShopOperation {
    /// Machine ID (e.g., "M1", "M2"). If multiple candidates, use an array.
    #[serde(default)]
    #[tsify(optional)]
    #[tsify(type = "string | null")]
    machine: Option<String>,
    /// Candidate machine IDs. Takes precedence over `machine`.
    #[serde(default)]
    #[tsify(optional)]
    machines: Vec<String>,
    /// Processing time in seconds.
    processing_time: f64,
    /// Processing time (seconds) on particular candidate machines, in place of
    /// `processing_time` there — a flexible job shop's per-machine times.
    /// Each key must be one of the operation's machines.
    #[serde(default)]
    #[tsify(optional)]
    #[tsify(type = "Record<string, number>")]
    machine_times: std::collections::BTreeMap<String, f64>,
    /// The earliest this operation may start (seconds), on top of its job's
    /// `release_time`.
    #[serde(default)]
    #[tsify(optional)]
    #[tsify(type = "number | null")]
    release_time: Option<f64>,
    /// How this operation overlaps the job's previous one (transfer batches):
    /// it may start once `start_after` of the previous operation's span has
    /// passed and ends no earlier than `finish_after` seconds after it. Not
    /// on a job's first operation.
    #[serde(default)]
    #[tsify(optional)]
    overlap: Option<JobShopOverlap>,
    /// The least time (seconds, `>= 0`) between the end of the job's previous
    /// operation and the start of this one -- drying, cooling, a transfer that
    /// takes no machine. Not on a job's first operation, nor with `overlap`.
    #[serde(default)]
    #[tsify(optional)]
    #[tsify(type = "number | null")]
    min_lag: Option<f64>,
}

/// [`Overlap`](crate::models::Overlap) on the wire, in seconds.
#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct JobShopOverlap {
    /// The share of the previous operation's span that must have passed
    /// before this one starts, in `[0, 1]`.
    start_after: f64,
    /// The least time from the previous operation's end to this one's
    /// (seconds, `>= 0`, default 0).
    #[serde(default)]
    #[tsify(optional)]
    finish_after: f64,
}

impl JobShopOperation {
    /// Resolved candidate machine IDs.
    fn candidates(&self) -> Vec<String> {
        if !self.machines.is_empty() {
            self.machines.clone()
        } else if let Some(ref m) = self.machine {
            vec![m.clone()]
        } else {
            vec![]
        }
    }
}

#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct JobShopJob {
    id: String,
    operations: Vec<JobShopOperation>,
    #[serde(default)]
    #[tsify(optional)]
    #[tsify(type = "number | null")]
    due_date: Option<f64>,
    #[serde(default)]
    #[tsify(optional)]
    #[tsify(type = "number | null")]
    release_time: Option<f64>,
}

fn default_population_size() -> i128 {
    100
}

fn default_max_generations() -> i128 {
    200
}

fn default_local_search_steps() -> i128 {
    60
}

/// What the GA runner uses when nothing is said.
fn default_jobshop_stagnation() -> i128 {
    50
}

fn default_mutation_rate() -> f64 {
    0.1
}

fn default_tardiness_weight() -> f64 {
    0.5
}

fn default_crossover_type() -> String {
    "POX".to_string()
}

fn default_mutation_type() -> String {
    "Swap".to_string()
}

#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct JobShopGaConfig {
    /// At least 2. Counts and the seed are read signed so a negative one is a
    /// range refusal: [`Whole`].
    #[serde(default = "default_population_size", deserialize_with = "whole")]
    #[tsify(optional, type = "number")]
    population_size: i128,
    /// At least 1.
    #[serde(default = "default_max_generations", deserialize_with = "whole")]
    #[tsify(optional, type = "number")]
    max_generations: i128,
    /// From 0: the swaps the local search may make to improve each child and
    /// each mutated schedule, 0 turning it off. More swaps give a shorter
    /// schedule and a longer run.
    #[serde(default = "default_local_search_steps", deserialize_with = "whole")]
    #[tsify(optional, type = "number")]
    local_search_steps: i128,
    /// From 0: generations in a row without a better schedule after which the
    /// search stops (`stop_reason` `"no_improvement"`), 0 never stopping it for
    /// that. To spend a whole `time_limit_ms`, set 0 here and a
    /// `max_generations` the time does not reach.
    #[serde(default = "default_jobshop_stagnation", deserialize_with = "whole")]
    #[tsify(optional, type = "number")]
    stagnation_limit: i128,
    #[serde(default = "default_mutation_rate")]
    #[tsify(optional)]
    mutation_rate: f64,
    /// From 0 to 2^64 - 1.
    #[serde(default, deserialize_with = "optional_whole")]
    #[tsify(optional)]
    #[tsify(type = "number | null")]
    seed: Option<i128>,
    /// Wall-clock budget in milliseconds, at least 1. Absent: none. The search stops
    /// once it is spent, inside a child's local search too, and returns the best
    /// schedule it has (`stop_reason` `"time_limit"`).
    #[serde(default, deserialize_with = "optional_whole")]
    #[tsify(optional)]
    #[tsify(type = "number | null")]
    time_limit_ms: Option<i128>,
    #[serde(default = "default_tardiness_weight")]
    #[tsify(optional)]
    tardiness_weight: f64,
    #[serde(default = "default_crossover_type")]
    #[tsify(optional)]
    #[tsify(type = "\"POX\" | \"LOX\" | \"JOX\"")]
    #[cfg_attr(test, schemars(schema_with = "card_schema::crossover"))]
    crossover: String,
    #[serde(default = "default_mutation_type")]
    #[tsify(optional)]
    #[tsify(type = "\"Swap\" | \"Insert\" | \"Invert\"")]
    #[cfg_attr(test, schemars(schema_with = "card_schema::mutation"))]
    mutation: String,
}

impl Default for JobShopGaConfig {
    fn default() -> Self {
        Self {
            population_size: default_population_size(),
            max_generations: default_max_generations(),
            local_search_steps: default_local_search_steps(),
            stagnation_limit: default_jobshop_stagnation(),
            mutation_rate: default_mutation_rate(),
            seed: None,
            time_limit_ms: None,
            tardiness_weight: default_tardiness_weight(),
            crossover: default_crossover_type(),
            mutation: default_mutation_type(),
        }
    }
}

#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct JobShopInput {
    jobs: Vec<JobShopJob>,
    /// Number of machines. If omitted, inferred from operation machine IDs.
    #[serde(default, deserialize_with = "optional_whole")]
    #[tsify(optional)]
    #[tsify(type = "number | null")]
    num_machines: Option<i128>,
    #[serde(default)]
    #[tsify(optional)]
    ga_config: JobShopGaConfig,
    /// Time a job's work takes to move from one machine to another: when its
    /// next operation runs on `to`, it starts no earlier than the previous
    /// one's end on `from` plus `time`. A pair not listed takes none.
    #[serde(default)]
    #[tsify(optional)]
    transport_times: Vec<JobShopTransport>,
}

/// The time to move work from machine `from` to machine `to` (seconds).
#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct JobShopTransport {
    from: String,
    to: String,
    time: f64,
}

// ── output schema ───────────────────────────────────────────────────────────

#[derive(Debug, Serialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
struct JobShopAssignment {
    job_id: String,
    /// Which step of its job this is, counting from 1 in the order the job's
    /// `operations` array lists them -- not the order they run on the timeline.
    operation: usize,
    machine: String,
    start: f64,
    end: f64,
}

/// How a job ends: when its last step finishes and how late that is.
#[derive(Debug, Serialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
struct JobShopJobResult {
    id: String,
    /// When the job's last step ends (seconds).
    completion: f64,
    /// `max(0, completion − due_date)` in seconds; 0 without a `due_date`.
    tardiness: f64,
}

#[derive(Debug, Serialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
struct JobShopOutput {
    schedule: Vec<JobShopAssignment>,
    /// Every job, in the order the request lists them -- the tardiness the
    /// search weighed (`ga_config.tardiness_weight`), per job.
    jobs: Vec<JobShopJobResult>,
    makespan: f64,
    /// The sum of `jobs[].tardiness`.
    total_tardiness: f64,
    fitness: f64,
    generations: usize,
    fitness_history: Vec<f64>,
    /// Why the search stopped: `"iteration_limit"` when it ran its
    /// `max_generations`, `"no_improvement"` when it stalled first;
    /// `"completed"` for a problem with no jobs.
    #[tsify(
        type = "\"completed\" | \"optimal\" | \"target_reached\" | \"iteration_limit\" | \"no_improvement\" | \"time_limit\" | \"cancelled\""
    )]
    #[cfg_attr(test, schemars(schema_with = "card_schema::stop_reason"))]
    stop_reason: StopReason,
}

// ── conversion helpers ──────────────────────────────────────────────────────

/// `ga_config.crossover` names, as a request spells them.
const CROSSOVERS: [(&str, CrossoverType); 3] = [
    ("POX", CrossoverType::POX),
    ("LOX", CrossoverType::LOX),
    ("JOX", CrossoverType::JOX),
];

/// `ga_config.mutation` names, as a request spells them.
const MUTATIONS: [(&str, MutationType); 3] = [
    ("Swap", MutationType::Swap),
    ("Insert", MutationType::Insert),
    ("Invert", MutationType::Invert),
];

fn parse_crossover(s: &str) -> Result<CrossoverType, WireError> {
    CROSSOVERS
        .into_iter()
        .find(|(name, _)| *name == s)
        .map(|(_, c)| c)
        .ok_or_else(|| {
            let expected: Vec<&str> = CROSSOVERS.iter().map(|(n, _)| *n).collect();
            WireError::unknown_option("ga_config.crossover", s, &expected)
        })
}

fn parse_mutation(s: &str) -> Result<MutationType, WireError> {
    MUTATIONS
        .into_iter()
        .find(|(name, _)| *name == s)
        .map(|(_, m)| m)
        .ok_or_else(|| {
            let expected: Vec<&str> = MUTATIONS.iter().map(|(n, _)| *n).collect();
            WireError::unknown_option("ga_config.mutation", s, &expected)
        })
}

// ── GA config validation ────────────────────────────────────────────────────

/// The whole-number GA settings, once [`validate_ga_config`] has accepted
/// them, as the types `GaConfig` takes.
#[derive(Debug, PartialEq)]
struct GaCounts {
    population_size: usize,
    max_generations: usize,
    local_search_steps: usize,
    stagnation_limit: usize,
    seed: Option<u64>,
    time_limit_ms: Option<u64>,
}

/// Validates `JobShopGaConfig` fields before they are passed to `GaConfig`.
///
/// This catches invalid values at the WASM boundary with clear error messages,
/// preventing panics deeper in the GA runner.
fn validate_ga_config(cfg: &JobShopGaConfig) -> Result<GaCounts, WireError> {
    let counts = GaCounts {
        population_size: count("ga_config.population_size", cfg.population_size, 2)?,
        max_generations: count("ga_config.max_generations", cfg.max_generations, 1)?,
        local_search_steps: count("ga_config.local_search_steps", cfg.local_search_steps, 0)?,
        stagnation_limit: count("ga_config.stagnation_limit", cfg.stagnation_limit, 0)?,
        seed: cfg
            .seed
            .map(|seed| whole_in("ga_config.seed", seed, 0, u64::MAX.into()))
            .transpose()?,
        time_limit_ms: cfg
            .time_limit_ms
            .map(|limit| count("ga_config.time_limit_ms", limit, 1).map(|ms| ms as u64))
            .transpose()?,
    };
    if !(0.0..=1.0).contains(&cfg.mutation_rate) {
        return Err(WireError::out_of_range(
            "ga_config.mutation_rate",
            0.0..=1.0,
            cfg.mutation_rate,
        ));
    }
    if !(0.0..=1.0).contains(&cfg.tardiness_weight) {
        return Err(WireError::out_of_range(
            "ga_config.tardiness_weight",
            0.0..=1.0,
            cfg.tardiness_weight,
        ));
    }
    Ok(counts)
}

/// The checked scheduling problem a job-shop request describes: one task per
/// job, one activity per operation, one resource per machine id (named by the
/// operations, padded to `num_machines`).
fn jobshop_problem(input: &JobShopInput) -> Result<Problem, WireError> {
    refuse_repeated_ids(input.jobs.iter().map(|j| j.id.as_str()))?;

    // ── Collect all machine IDs ──
    let mut machine_ids: Vec<String> = Vec::new();
    for job in &input.jobs {
        for op in &job.operations {
            for m in op.candidates() {
                if !machine_ids.contains(&m) {
                    machine_ids.push(m);
                }
            }
        }
    }
    machine_ids.sort();

    // `num_machines` adds idle machines beyond the ones the operations name;
    // it cannot remove any of those.
    if let Some(n) = input.num_machines {
        let named = machine_ids.len().max(1);
        // A negative count is below the minimum like any other: one check.
        if n < named as i128 {
            return Err(WireError::new(
                Code::ParameterOutOfRange,
                format!(
                    "num_machines must be at least the {named} machine(s) the operations name, got {n}"
                ),
                json!({ "parameter": "num_machines", "min": named as f64, "max": null, "got": n as f64 }),
            ));
        }
        let n = count("num_machines", n, named as i128)?;
        let mut next = 1;
        while machine_ids.len() < n {
            let id = format!("M{next}");
            next += 1;
            if !machine_ids.contains(&id) {
                machine_ids.push(id);
            }
        }
    }

    if machine_ids.is_empty() {
        return Err(WireError::new(
            Code::NoMachines,
            "No machines specified in operations".to_string(),
            json!({}),
        ));
    }

    // ── Build domain Tasks ──
    let mut tasks = Vec::with_capacity(input.jobs.len());
    for job in &input.jobs {
        let mut task = Task::new(&job.id);

        if let Some(dd) = job.due_date {
            task.deadline = Some(sec_to_ms(dd));
        }
        if let Some(rt) = job.release_time {
            task.release_time = Some(sec_to_ms(rt));
        }

        for (i, op) in job.operations.iter().enumerate() {
            let candidates = op.candidates();
            if candidates.is_empty() {
                return Err(WireError::new(
                    Code::MissingMachine,
                    format!("Job '{}' operation {} has no machine specified", job.id, i),
                    json!({ "job": job.id, "operation": i }),
                ));
            }

            let activity_id = format!("{}_{}", job.id, i + 1);
            let mut activity = Activity::new(&activity_id, &job.id, i as i32)
                .with_duration(ActivityDuration::fixed(sec_to_ms(op.processing_time)));
            for (machine, &seconds) in &op.machine_times {
                if !candidates.contains(machine) {
                    return Err(WireError::new(
                        Code::InvalidResourceReference,
                        format!(
                            "Job '{}' operation {i}: machine_times names '{machine}', which is not one of its machines",
                            job.id
                        ),
                        json!({ "activity": activity_id, "resource": machine }),
                    ));
                }
                if seconds < 0.0 {
                    return Err(WireError::new(
                        Code::ParameterOutOfRange,
                        format!(
                            "Job '{}' operation {i}: machine_times.{machine} must be >= 0, got {seconds}",
                            job.id
                        ),
                        json!({
                            "parameter": "machine_times", "activity": activity_id, "resource": machine,
                            "min": 0.0, "max": null, "got": seconds,
                        }),
                    ));
                }
                activity =
                    activity.with_duration_on(machine, ActivityDuration::fixed(sec_to_ms(seconds)));
            }
            if let Some(release) = op.release_time {
                activity = activity.with_release_time(sec_to_ms(release));
            }
            if let Some(overlap) = &op.overlap {
                activity = activity.with_overlap(
                    crate::models::Overlap::new(overlap.start_after)
                        .with_finish_after(sec_to_ms(overlap.finish_after)),
                );
            }
            if let Some(lag) = op.min_lag {
                let refused = if i == 0 {
                    Some("it is the job's first operation, which follows none")
                } else if op.overlap.is_some() {
                    Some("it also has an overlap, which starts it before the previous one ends")
                } else {
                    None
                };
                if let Some(why) = refused {
                    return Err(WireError::new(
                        Code::InvalidOption,
                        format!("Job '{}' operation {i} has a min_lag, but {why}", job.id),
                        json!({ "parameter": "min_lag", "activity": activity_id }),
                    ));
                }
                activity = activity.with_predecessor_lag(format!("{}_{i}", job.id), sec_to_ms(lag));
            }
            let activity = activity
                .with_requirement(ResourceRequirement::new("Machine").with_candidates(candidates));

            task = task.with_activity(activity);
        }

        tasks.push(task);
    }

    // ── Build Resources ──
    let mut resources: Vec<Resource> = machine_ids
        .iter()
        .map(|id| Resource::new(id, "Machine"))
        .collect();
    let mut first_at: std::collections::HashMap<(&str, &str), usize> =
        std::collections::HashMap::new();
    for (position, t) in input.transport_times.iter().enumerate() {
        if let Some(first) = first_at.insert((t.from.as_str(), t.to.as_str()), position) {
            let id = format!("{}->{}", t.from, t.to);
            return Err(WireError::new(
                Code::DuplicateId,
                format!(
                    "transport_times: {id} is given twice, at positions {first} and {position} (counting from 0)"
                ),
                json!({ "entity": "transport_time", "id": id, "first": first, "second": position }),
            ));
        }
        let Some(from) = resources.iter_mut().find(|r| r.id == t.from) else {
            return Err(WireError::new(
                Code::InvalidResourceReference,
                format!(
                    "transport_times[{position}]: from names '{}', which no operation runs on",
                    t.from
                ),
                json!({ "resource": t.from, "to": t.to }),
            ));
        };
        // An unknown `to`, the machine itself or a negative time: the
        // problem check refuses them.
        from.transport_ms.insert(t.to.clone(), sec_to_ms(t.time));
    }

    let mut span = 0.0;
    let (mut latest_release, mut operations) = (0.0_f64, 0_usize);
    for job in &input.jobs {
        latest_release = latest_release.max(job.release_time.unwrap_or(0.0));
        for op in &job.operations {
            operations += 1;
            latest_release = latest_release.max(op.release_time.unwrap_or(0.0));
            span += op
                .machine_times
                .values()
                .copied()
                .fold(op.processing_time, f64::max);
            if let Some(overlap) = &op.overlap {
                span += overlap.finish_after.max(0.0);
            }
            span += op.min_lag.unwrap_or(0.0).max(0.0);
        }
    }
    let longest_move = input
        .transport_times
        .iter()
        .map(|t| t.time)
        .fold(0.0, f64::max);
    refuse_time_span(span + latest_release + longest_move * operations as f64)?;

    Ok(Problem::new(tasks, resources)?)
}

// ── public API: solve_jobshop ───────────────────────────────────────────────

/// Solve a job-shop scheduling problem using Genetic Algorithm.
///
/// # Arguments
/// `problem_json` -- A JS object matching `JobShopInput`.
///
/// # Returns
/// A JS object matching `JobShopOutput` on success. A refusal throws an
/// `Error` carrying `code` (see the README's *Errors*).
///
/// # Input Format
/// ```json
/// {
///   "jobs": [
///     {
///       "id": "J1",
///       "operations": [
///         { "machine": "M1", "processing_time": 3.0 },
///         { "machines": ["M2", "M3"], "processing_time": 2.0, "machine_times": { "M3": 1.5 } }
///       ],
///       "due_date": 15.0,
///       "release_time": 0.0
///     }
///   ],
///   "num_machines": 3,
///   "ga_config": {
///     "population_size": 100,
///     "max_generations": 200,
///     "mutation_rate": 0.1,
///     "seed": 42,
///     "tardiness_weight": 0.5,
///     "crossover": "POX",
///     "mutation": "Swap"
///   }
/// }
/// ```
#[wasm_bindgen(unchecked_return_type = "JobShopOutput")]
pub fn solve_jobshop(
    #[wasm_bindgen(unchecked_param_type = "JobShopInput")] problem: JsValue,
) -> Result<JsValue, JsValue> {
    let input: JobShopInput = from_js(problem, Arg::Request("problem"))?;
    to_js(&jobshop(&input).map_err(js_err)?)
}

/// The whole of `solve_jobshop` past the JS boundary. Tests call this, so
/// they walk the path a JS caller does.
fn jobshop(input: &JobShopInput) -> Result<JobShopOutput, WireError> {
    // The settings are refused or accepted whether or not there are jobs.
    let counts = validate_ga_config(&input.ga_config)?;
    let crossover_type = parse_crossover(&input.ga_config.crossover)?;
    let mutation_type = parse_mutation(&input.ga_config.mutation)?;

    if input.jobs.is_empty() {
        let output = JobShopOutput {
            schedule: vec![],
            jobs: vec![],
            makespan: 0.0,
            total_tardiness: 0.0,
            fitness: 0.0,
            generations: 0,
            fitness_history: vec![],
            stop_reason: StopReason::Completed,
        };
        return Ok(output);
    }

    let problem = jobshop_problem(input)?;

    // ── Build GA problem ──
    let ga_problem = SchedulingGaProblem::new(&problem)
        .with_tardiness_weight(input.ga_config.tardiness_weight)
        .map_err(|e| WireError::from(vec![e]))?
        .with_local_search_steps(counts.local_search_steps)
        .with_operators(GeneticOperators {
            crossover_type,
            mutation_type,
        });

    // ── Configure GA ──
    // Compute a safe elite_ratio: ensure at least 1 elite for any population_size.
    // Default 0.1 gives elite_count=0 when population_size < 10.
    let elite_ratio = {
        let pop = counts.population_size;
        let default_ratio = 0.1_f64;
        let min_ratio = 1.0 / pop as f64; // guarantees at least 1 elite
        default_ratio.max(min_ratio)
    };

    let mut config = GaConfig::default()
        .with_population_size(counts.population_size)
        .with_max_generations(counts.max_generations)
        .with_stagnation_limit(counts.stagnation_limit)
        .with_mutation_rate(input.ga_config.mutation_rate)
        .with_elite_ratio(elite_ratio)
        // Many orders have the same total tardiness, and copies of one good
        // schedule would soon be the whole population.
        .with_distinct_fitness(
            input.ga_config.tardiness_weight > 0.0
                && input.jobs.iter().any(|j| j.due_date.is_some()),
        )
        .with_parallel(false); // WASM is single-threaded

    if let Some(seed) = counts.seed {
        config = config.with_seed(seed);
    }
    if let Some(ms) = counts.time_limit_ms {
        config = config.with_time_limit_ms(ms);
    }

    // Defence-in-depth: call GaConfig's own validation as well.
    config
        .validate()
        .map_err(|e| settings_refused("ga_config", e))?;

    // ── Run GA ──
    let result =
        GaRunner::run(&ga_problem, &config).map_err(|e| settings_refused("ga_config", e))?;

    // ── Decode best solution ──
    let best_schedule = ga_problem.decode(&result.best);

    let schedule: Vec<JobShopAssignment> = best_schedule
        .assignments
        .iter()
        .map(|a| {
            // The schedule says which step this is; it used to be recovered by
            // parsing the trailing number out of `activity_id`, with a fallback
            // of 1 -- so when the decoder stopped putting an activity id there,
            // every row silently read "operation 1".
            let operation = a.sequence.ok_or_else(|| {
                WireError::new(
                    Code::Internal,
                    format!(
                        "internal: assignment for job '{}' on '{}' carries no operation number",
                        a.task_id, a.resource_id
                    ),
                    json!({}),
                )
            })? as usize;

            Ok(JobShopAssignment {
                job_id: a.task_id.clone(),
                operation,
                machine: a.resource_id.clone(),
                start: ms_to_sec(a.start_ms),
                end: ms_to_sec(a.end_ms),
            })
        })
        .collect::<Result<_, WireError>>()?;

    let makespan = ms_to_sec(best_schedule.makespan_ms());

    // Completion and tardiness by the definition the fitness weighed.
    let mut total_tardiness_ms = 0;
    let completions = best_schedule.index();
    let jobs = problem
        .tasks()
        .iter()
        .map(|task| {
            let completion_ms = completions.task_completion_time(&task.id).ok_or_else(|| {
                WireError::new(
                    Code::Internal,
                    format!("internal: job '{}' has no step in the schedule", task.id),
                    json!({}),
                )
            })?;
            let tardiness_ms = task.tardiness_ms(completion_ms);
            total_tardiness_ms += tardiness_ms;
            Ok(JobShopJobResult {
                id: task.id.clone(),
                completion: ms_to_sec(completion_ms),
                tardiness: ms_to_sec(tardiness_ms),
            })
        })
        .collect::<Result<_, WireError>>()?;

    let output = JobShopOutput {
        schedule,
        jobs,
        makespan,
        total_tardiness: ms_to_sec(total_tardiness_ms),
        fitness: result.best_fitness,
        generations: result.generations,
        fitness_history: result.fitness_history,
        stop_reason: result.stop_reason,
    };

    Ok(output)
}

// ── checking a job-shop schedule ────────────────────────────────────────────

/// One placed step of a schedule to check -- an entry of a `solve_jobshop`
/// answer's `schedule`. `operation` is read as given: a number the job has no
/// step for (0, negative, past its last) is a violation, not a refusal.
#[derive(Debug, Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct JobShopStep {
    job_id: String,
    #[serde(deserialize_with = "whole")]
    #[tsify(type = "number")]
    operation: i128,
    machine: String,
    start: f64,
    end: f64,
}

/// A schedule to check: the `schedule` of a `solve_jobshop` answer, or one
/// built elsewhere in its shape, and the `makespan` it reports, if any.
#[derive(Debug, Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct JobShopPlan {
    schedule: Vec<JobShopStep>,
    /// The makespan the schedule claims, compared with its latest end.
    #[serde(default)]
    #[tsify(optional, type = "number | null")]
    makespan: Option<f64>,
}

/// The input of `check_jobshop`: the problem as given to `solve_jobshop`,
/// unchanged, and the schedule to check against it.
#[derive(Deserialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct JobShopCheckInput {
    problem: JobShopInput,
    solution: JobShopPlan,
}

/// One way a schedule breaks its problem, by `code`. `entity` is the step
/// (`"J1_2"` -- job and step number), job or machine it is about.
#[derive(Debug, Serialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "code", rename_all = "snake_case")]
enum ScheduleViolation {
    /// A job or step the problem does not have, or a step placed twice.
    UnknownActivity { entity: String, message: String },
    /// A step left out, or put on a machine it cannot run on.
    RequirementUnfilled { entity: String, message: String },
    /// Two steps on one machine at once.
    CapacityExceeded { entity: String, message: String },
    /// A step that starts before the step ahead of it ends.
    PrecedenceViolation { entity: String, message: String },
    /// A step shorter than its processing time.
    DurationTooShort { entity: String, message: String },
    /// A step that starts before its job's `release_time`.
    EarlyStart { entity: String, message: String },
    /// A job that ends after its `due_date`.
    DeadlineMiss { entity: String, message: String },
    /// A step on a machine while the machine is unavailable.
    ResourceUnavailable { entity: String, message: String },
    /// A step outside its time window.
    TimeWindowViolation { entity: String, message: String },
    /// A resource without a skill the step needs.
    MissingSkill { entity: String, message: String },
    /// A step that starts on a resource while a load it is not part of runs.
    JoinedRunningLoad { entity: String, message: String },
    /// A load of several categories on a resource that keeps them apart.
    MixedLoad { entity: String, message: String },
    /// A step that records less setup than its resource's changeover takes.
    SetupTooShort { entity: String, message: String },
    /// A reported `makespan` other than the schedule's latest end.
    MakespanMismatch { reported: f64, actual: f64 },
}

impl ScheduleViolation {
    /// One of each violation, for the published vocabulary ([`codes`]): its
    /// code and fields are read off these, so they are the structs'.
    fn examples() -> Vec<Self> {
        let (entity, message) = (String::new, String::new);
        vec![
            Self::UnknownActivity {
                entity: entity(),
                message: message(),
            },
            Self::RequirementUnfilled {
                entity: entity(),
                message: message(),
            },
            Self::CapacityExceeded {
                entity: entity(),
                message: message(),
            },
            Self::PrecedenceViolation {
                entity: entity(),
                message: message(),
            },
            Self::DurationTooShort {
                entity: entity(),
                message: message(),
            },
            Self::EarlyStart {
                entity: entity(),
                message: message(),
            },
            Self::DeadlineMiss {
                entity: entity(),
                message: message(),
            },
            Self::ResourceUnavailable {
                entity: entity(),
                message: message(),
            },
            Self::TimeWindowViolation {
                entity: entity(),
                message: message(),
            },
            Self::MissingSkill {
                entity: entity(),
                message: message(),
            },
            Self::JoinedRunningLoad {
                entity: entity(),
                message: message(),
            },
            Self::MixedLoad {
                entity: entity(),
                message: message(),
            },
            Self::SetupTooShort {
                entity: entity(),
                message: message(),
            },
            Self::MakespanMismatch {
                reported: 0.0,
                actual: 0.0,
            },
        ]
    }

    /// The wire violation for the library's own.
    fn of(v: Violation) -> Self {
        let (entity, message) = (v.entity_id, v.message);
        match v.violation_type {
            ViolationType::UnknownActivity => Self::UnknownActivity { entity, message },
            ViolationType::RequirementUnfilled => Self::RequirementUnfilled { entity, message },
            ViolationType::SkillMismatch => Self::MissingSkill { entity, message },
            ViolationType::CapacityExceeded => Self::CapacityExceeded { entity, message },
            ViolationType::JoinedRunningLoad => Self::JoinedRunningLoad { entity, message },
            ViolationType::MixedLoad => Self::MixedLoad { entity, message },
            ViolationType::SetupTooShort => Self::SetupTooShort { entity, message },
            // The wire has no synchronized steps.
            ViolationType::PrecedenceViolation | ViolationType::SynchronizeViolation => {
                Self::PrecedenceViolation { entity, message }
            }
            ViolationType::DurationTooShort => Self::DurationTooShort { entity, message },
            ViolationType::EarlyStart => Self::EarlyStart { entity, message },
            ViolationType::DeadlineMiss => Self::DeadlineMiss { entity, message },
            ViolationType::ResourceUnavailable | ViolationType::Custom(_) => {
                Self::ResourceUnavailable { entity, message }
            }
            ViolationType::TimeWindowViolation => Self::TimeWindowViolation { entity, message },
        }
    }

    /// The functions that report it: a job shop has no skills, loads or
    /// changeovers to break.
    fn checkers(&self) -> Vec<String> {
        let all = CHECKERS.iter().map(|c| c.to_string());
        match self {
            Self::MissingSkill { .. }
            | Self::JoinedRunningLoad { .. }
            | Self::MixedLoad { .. }
            | Self::SetupTooShort { .. } => all.skip(1).collect(),
            _ => all.collect(),
        }
    }
}

/// The functions that check a schedule.
const CHECKERS: [&str; 2] = ["check_jobshop", "check_tasks"];

/// Whether a schedule keeps its problem, and every way it does not.
#[derive(Debug, Serialize, tsify::Tsify)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
struct JobShopCheckOutput {
    feasible: bool,
    violations: Vec<ScheduleViolation>,
}

/// Checks a job-shop schedule against the problem it answers -- each step of
/// each job placed once, on a machine it can run on, for its processing time,
/// after the step ahead of it and the job's release, no two steps on one
/// machine at once, and the reported `makespan` equal to the latest end.
///
/// `problem` is read as `solve_jobshop` reads it (the same refusals);
/// `solution` is `{ schedule, makespan? }` -- the schedule of an answer, so a
/// caller passes `{ schedule: answer.schedule, makespan: answer.makespan }`.
/// A schedule that breaks the problem is a result, not an error.
#[wasm_bindgen(unchecked_return_type = "JobShopCheckOutput")]
pub fn check_jobshop(
    #[wasm_bindgen(unchecked_param_type = "JobShopCheckInput")] input: JsValue,
) -> Result<JsValue, JsValue> {
    let input: JobShopCheckInput = from_js(input, Arg::Request("input"))?;
    to_js(&check_jobshop_input(&input).map_err(js_err)?)
}

/// The whole of `check_jobshop` past the JS boundary.
fn check_jobshop_input(input: &JobShopCheckInput) -> Result<JobShopCheckOutput, WireError> {
    let problem = jobshop_problem(&input.problem)?;

    // Each (job, step) of the problem, by the activity it is.
    let mut activity_of: std::collections::HashMap<(&str, usize), &str> =
        std::collections::HashMap::new();
    for task in problem.tasks() {
        for activity in &task.activities {
            let step = usize::try_from(activity.sequence).unwrap_or(usize::MAX);
            activity_of.insert((task.id.as_str(), step + 1), activity.id.as_str());
        }
    }

    let mut violations = Vec::new();
    let mut schedule = Schedule::new();
    for a in &input.solution.schedule {
        let step = usize::try_from(a.operation).ok();
        let Some(activity_id) = step.and_then(|step| activity_of.get(&(a.job_id.as_str(), step)))
        else {
            violations.push(ScheduleViolation::UnknownActivity {
                entity: a.job_id.clone(),
                message: format!(
                    "job '{}' has no operation {} in the problem",
                    a.job_id, a.operation
                ),
            });
            continue;
        };
        let mut assignment = Assignment::new(
            *activity_id,
            &a.job_id,
            &a.machine,
            sec_to_ms(a.start),
            sec_to_ms(a.end),
        );
        assignment.sequence = i32::try_from(a.operation).ok();
        schedule.assignments.push(assignment);
    }

    let feasibility = FeasibilityInput {
        tasks: problem.tasks(),
        resources: problem.resources(),
        constraints: &[],
    };
    violations.extend(
        check_schedule(&schedule, &feasibility)
            .into_iter()
            .map(ScheduleViolation::of),
    );

    if let Some(reported) = input.solution.makespan {
        let latest = input
            .solution
            .schedule
            .iter()
            .map(|a| a.end)
            .fold(0.0_f64, f64::max);
        if sec_to_ms(reported) != sec_to_ms(latest) {
            violations.push(ScheduleViolation::MakespanMismatch {
                reported,
                actual: latest,
            });
        }
    }

    Ok(JobShopCheckOutput {
        feasible: violations.is_empty(),
        violations,
    })
}

// ── public API: schedule_tasks, check_tasks ─────────────────────────────────

/// Schedule tasks of several operations on machines, people and tools as they
/// are: working hours, changeovers between categories, skills, several
/// resources held at once, loads, splitting, overlaps and time lags. The
/// dispatcher decides by `rule`; with `search` a better order is searched from
/// there, and the answer is never worse than the rule's own.
///
/// # Arguments
/// `input` -- a JS object matching `TasksInput`; times in seconds.
///
/// # Returns
/// A JS object matching `TasksOutput`. An operation no time or resource was
/// found for is listed in `unplaced`. A refusal throws an `Error` carrying
/// `code` (see the README's *Errors*).
#[wasm_bindgen(unchecked_return_type = "TasksOutput")]
pub fn schedule_tasks(
    #[wasm_bindgen(unchecked_param_type = "TasksInput")] input: JsValue,
) -> Result<JsValue, JsValue> {
    let input: tasks::TasksInput = from_js(input, Arg::Request("input"))?;
    to_js(&tasks::schedule(&input).map_err(js_err)?)
}

/// Checks a schedule of a `schedule_tasks` problem -- its own answer, or one
/// built elsewhere in its shape: every operation placed on resources that fit,
/// within working hours and capacities, after what comes before it, for its
/// whole time with the changeover it needs, and the reported `makespan` equal
/// to the latest end.
///
/// `problem` is read as `schedule_tasks` reads it (the same refusals);
/// `solution` is `{ schedule, waits?, makespan? }`. A schedule that breaks the
/// problem is a result, not an error. Changeovers are checked on resources of
/// capacity 1.
#[wasm_bindgen(unchecked_return_type = "TasksCheckOutput")]
pub fn check_tasks(
    #[wasm_bindgen(unchecked_param_type = "TasksCheckInput")] input: JsValue,
) -> Result<JsValue, JsValue> {
    let input: tasks::TasksCheckInput = from_js(input, Arg::Request("input"))?;
    to_js(&tasks::check(&input).map_err(js_err)?)
}

// ── tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
#[allow(clippy::useless_vec)]
mod tests {
    use super::*;

    /// The published vocabulary is what the binding answers with: every
    /// violation has an example (a new variant fails to compile here until it
    /// has one), and the fields listed are the ones it serializes.
    #[test]
    fn the_code_catalog_covers_every_violation() {
        let examples = ScheduleViolation::examples();
        let mut seen = [false; 14];
        for v in &examples {
            let i = match v {
                ScheduleViolation::UnknownActivity { .. } => 0,
                ScheduleViolation::RequirementUnfilled { .. } => 1,
                ScheduleViolation::CapacityExceeded { .. } => 2,
                ScheduleViolation::PrecedenceViolation { .. } => 3,
                ScheduleViolation::DurationTooShort { .. } => 4,
                ScheduleViolation::EarlyStart { .. } => 5,
                ScheduleViolation::DeadlineMiss { .. } => 6,
                ScheduleViolation::ResourceUnavailable { .. } => 7,
                ScheduleViolation::TimeWindowViolation { .. } => 8,
                ScheduleViolation::MakespanMismatch { .. } => 9,
                ScheduleViolation::MissingSkill { .. } => 10,
                ScheduleViolation::JoinedRunningLoad { .. } => 11,
                ScheduleViolation::MixedLoad { .. } => 12,
                ScheduleViolation::SetupTooShort { .. } => 13,
            };
            assert!(!seen[i], "two examples of {v:?}");
            seen[i] = true;
        }
        assert!(seen.iter().all(|s| *s), "a violation without an example");

        let catalog = code_catalog();
        // The one violation about the report rather than an entity; serde_json
        // orders an object's keys by name.
        let tag = serde_json::to_value(ScheduleViolation::MakespanMismatch {
            reported: 0.0,
            actual: 0.0,
        })
        .expect("serializes")["code"]
            .clone();
        let mismatch = catalog
            .violations
            .iter()
            .find(|v| tag == v.code.as_str())
            .expect("listed");
        assert_eq!(mismatch.fields, ["actual", "reported"]);
        let late = catalog
            .violations
            .iter()
            .find(|v| v.code == "deadline_miss")
            .expect("listed");
        assert_eq!(late.fields, ["entity", "message"]);
        let by_tasks_alone = catalog.violations.iter().filter(|v| v.checkers.len() == 1);
        let by_tasks_alone: Vec<_> = by_tasks_alone.map(|v| v.code.as_str()).collect();
        assert_eq!(
            by_tasks_alone,
            [
                "missing_skill",
                "joined_running_load",
                "mixed_load",
                "setup_too_short"
            ]
        );
        let refusals: Vec<&str> = catalog.refusals.iter().map(|r| r.code.as_str()).collect();
        assert_eq!(refusals.len(), Code::ALL.len());
        assert!(refusals.contains(&"parameter_out_of_range"));
    }

    /// Every reason the problem check names is a code of this binding.
    #[test]
    fn every_problem_check_reason_is_a_listed_code() {
        use crate::validation::Entity;
        let kinds = [
            ValidationErrorKind::DuplicateId {
                entity: Entity::Task,
                id: String::new(),
            },
            ValidationErrorKind::EmptyTask {
                task: String::new(),
            },
            ValidationErrorKind::CyclicDependency {
                activity: String::new(),
            },
            ValidationErrorKind::InvalidResourceReference {
                activity: String::new(),
                resource: String::new(),
            },
            ValidationErrorKind::InvalidCompanion {
                resource: String::new(),
                companion: String::new(),
            },
            ValidationErrorKind::InvalidPredecessor {
                activity: String::new(),
                predecessor: String::new(),
            },
            ValidationErrorKind::TardinessWeightOutOfRange { weight: 2.0 },
            ValidationErrorKind::DuplicateSequence {
                task: String::new(),
                sequence: 1,
            },
            ValidationErrorKind::OverlapWithoutPreviousStep {
                activity: String::new(),
            },
            ValidationErrorKind::OverlapShareOutOfRange {
                activity: String::new(),
                start_after: 2.0,
            },
            ValidationErrorKind::NegativeOverlapLag {
                activity: String::new(),
                finish_after_ms: -1,
            },
            ValidationErrorKind::LagWithoutPredecessor {
                activity: String::new(),
                predecessor: String::new(),
            },
            ValidationErrorKind::NegativePredecessorLag {
                activity: String::new(),
                predecessor: String::new(),
                lag_ms: -1,
            },
            ValidationErrorKind::SplitOutOfRange {
                activity: String::new(),
                parameter: "max_parts",
                min: 1,
                got: 0,
            },
        ];
        for kind in &kinds {
            assert_eq!(Code::of(kind).name(), kind.code());
        }
    }

    /// The README's code tables list exactly the published vocabulary, so the
    /// tables and `codes()` cannot drift apart.
    #[test]
    fn the_readme_documents_every_code_and_no_other() {
        let readme = include_str!("../README.md");
        let mut documented = std::collections::BTreeSet::new();
        let mut in_table = false;
        for line in readme.lines() {
            if line.starts_with("| `code` |") {
                in_table = true;
                continue;
            }
            if !line.starts_with('|') {
                in_table = false;
                continue;
            }
            if in_table && !line.starts_with("|---") {
                let first = line.split('|').nth(1).expect("a cell");
                for code in first.split('·') {
                    documented.insert(code.trim().trim_matches('`').to_string());
                }
            }
        }
        let catalog = code_catalog();
        let published: std::collections::BTreeSet<String> = catalog
            .refusals
            .iter()
            .map(|r| r.code.clone())
            .chain(catalog.violations.iter().map(|v| v.code.clone()))
            .collect();
        assert_eq!(documented, published);
    }

    fn make_input_job(
        id: &str,
        pt: f64,
        due: Option<f64>,
        release: Option<f64>,
        weight: f64,
    ) -> InputJob {
        InputJob {
            id: id.to_string(),
            processing_time: pt,
            due_date: due,
            release_time: release,
            weight,
            priority: 0,
        }
    }

    fn run(jobs: Vec<InputJob>, rule: &str) -> (Vec<OutputJob>, f64, f64) {
        let input = ScheduleInput {
            jobs,
            config: ScheduleConfig::default_for(rule),
        };
        let out = schedule_jobs(&input).expect("valid input");
        (out.schedule, out.makespan, out.total_tardiness)
    }

    fn order(schedule: &[OutputJob]) -> Vec<&str> {
        schedule.iter().map(|j| j.id.as_str()).collect()
    }

    /// Smith's rule orders by p/w ascending. Before the fix the
    /// binding stored w as `priority = 1000w` and WSPT read `1000/(priority+1)`
    /// (about 1/w) back, so every unequal pair came out reversed.
    #[test]
    fn wspt_and_atc_follow_smiths_rule() {
        for rule in ["WSPT", "ATC"] {
            let heavy_a = vec![
                make_input_job("A", 4.0, None, Some(0.0), 10.0),
                make_input_job("B", 2.0, None, Some(0.0), 1.0),
            ];
            assert_eq!(order(&run(heavy_a, rule).0), ["A", "B"], "{rule}");
            let heavy_b = vec![
                make_input_job("A", 4.0, None, Some(0.0), 1.0),
                make_input_job("B", 2.0, None, Some(0.0), 10.0),
            ];
            assert_eq!(order(&run(heavy_b, rule).0), ["B", "A"], "{rule}");
            let equal = vec![
                make_input_job("A", 4.0, None, Some(0.0), 1.0),
                make_input_job("B", 2.0, None, Some(0.0), 1.0),
            ];
            assert_eq!(order(&run(equal, rule).0), ["B", "A"], "{rule} = SPT");
        }
        // A weight below 1/1000 used to round to priority 0, the most
        // important; it is now the least.
        let tiny = vec![
            make_input_job("A", 4.0, None, Some(0.0), 0.0001),
            make_input_job("B", 4.0, None, Some(0.0), 1.0),
        ];
        assert_eq!(order(&run(tiny, "WSPT").0), ["B", "A"]);
    }

    #[test]
    fn a_weight_that_is_not_positive_is_refused_with_its_job() {
        for bad in [0.0, -1.0] {
            let jobs = vec![
                make_input_job("A", 4.0, None, None, 1.0),
                make_input_job("B", 2.0, None, None, bad),
            ];
            let err = schedule_jobs(&ScheduleInput {
                jobs,
                config: ScheduleConfig::default_for("WSPT"),
            })
            .expect_err("weight must be > 0");
            assert_eq!(
                err.fields,
                json!({
                    "code": "parameter_out_of_range",
                    "parameter": "weight", "min": null, "max": null, "exclusive_min": 0.0,
                    "got": bad, "index": 1, "id": "B",
                })
            );
        }
    }

    /// The model's own check reports a task weight the same way: `> 0` is an
    /// open bound.
    #[test]
    fn a_task_weight_finding_reports_its_bound_as_open() {
        let fields = finding_fields(&ValidationErrorKind::WeightOutOfRange {
            task: "T".to_string(),
            weight: 0.0,
        });
        assert_eq!(
            fields,
            json!({
                "parameter": "weight", "task": "T", "min": null, "max": null,
                "exclusive_min": 0.0, "got": 0.0,
            })
        );
    }

    /// A processing time of 0 is accepted, so its bound is closed: `min: 0`
    /// and no `exclusive_min`, unlike the weight beside it.
    #[test]
    fn a_negative_processing_time_is_refused() {
        let err = schedule_jobs(&ScheduleInput {
            jobs: vec![make_input_job("A", -1.0, None, None, 1.0)],
            config: ScheduleConfig::default_for("SPT"),
        })
        .expect_err("negative processing time");
        assert_eq!(
            err.fields,
            json!({
                "code": "parameter_out_of_range",
                "parameter": "processing_time", "min": 0.0, "max": null, "got": -1.0,
                "index": 0, "id": "A",
            })
        );
    }

    /// `num_machines: 0` used to become 1 without a word.
    #[test]
    fn zero_machines_is_refused_even_without_jobs() {
        for jobs in [vec![], vec![make_input_job("A", 1.0, None, None, 1.0)]] {
            let mut config = ScheduleConfig::default_for("SPT");
            config.num_machines = 0;
            let err = schedule_jobs(&ScheduleInput { jobs, config }).expect_err("0 machines");
            assert_eq!(
                err.fields,
                json!({
                    "code": "parameter_out_of_range",
                    "parameter": "config.num_machines", "min": 1.0, "max": null, "got": 0.0,
                })
            );
        }
    }

    /// The catalog and the refusal are one table: every rule once, and
    /// `atc_k` accepted exactly by the rules the catalog says read it.
    #[test]
    fn the_rule_catalog_is_what_run_schedule_accepts() {
        let catalog = rule_catalog();
        let mut names: Vec<&str> = catalog.iter().map(|r| r.name.as_str()).collect();
        names.push("SRO");
        names.sort_unstable();
        let mut rules = RULES.to_vec();
        rules.sort_unstable();
        assert_eq!(names, rules, "every rule once, SRO as a spelling of S/RO");
        let jobs = || vec![make_input_job("A", 2.0, Some(10.0), None, 1.0)];
        for info in &catalog {
            let mut config = ScheduleConfig::default_for(&info.name);
            config.num_machines = 2;
            config.atc_k = Some(3.0);
            let run = schedule_jobs(&ScheduleInput {
                jobs: jobs(),
                config,
            });
            if info.reads.iter().any(|r| r == "atc_k") {
                assert!(run.is_ok(), "{} refused atc_k it reads", info.name);
            } else {
                assert_eq!(run.expect_err(&info.name).code(), "invalid_option");
            }
            assert!(
                info.reads.iter().any(|r| r == "num_machines"),
                "{}",
                info.name
            );
        }
    }

    /// `atc_k` is read by ATC only. Under any other rule it used to be
    /// ignored without a word; now it is refused, naming the rule.
    #[test]
    fn atc_k_is_refused_by_a_rule_that_does_not_read_it() {
        let jobs = || vec![make_input_job("A", 2.0, Some(10.0), None, 1.0)];
        for rule in ["SPT", "EDD", "WSPT", "PRIORITY"] {
            let mut config = ScheduleConfig::default_for(rule);
            config.atc_k = Some(3.0);
            let err = schedule_jobs(&ScheduleInput {
                jobs: jobs(),
                config,
            })
            .expect_err("atc_k under a rule that does not read it");
            assert_eq!(
                err.fields,
                json!({ "code": "invalid_option", "parameter": "config.atc_k", "rule": rule }),
                "{rule}"
            );
            assert_eq!(
                err.message,
                format!(
                    "config.atc_k is read by ATC -- rule \"{rule}\" does not read it; leave it out"
                )
            );
        }
        // Refused even with no jobs: the setting is wrong whatever the input.
        let mut config = ScheduleConfig::default_for("SPT");
        config.atc_k = Some(3.0);
        let err = schedule_jobs(&ScheduleInput {
            jobs: vec![],
            config,
        })
        .expect_err("atc_k under SPT, no jobs");
        assert_eq!(err.code(), "invalid_option");
    }

    /// Under ATC the given `k` is used; left out, the default applies; a
    /// `k` that is not `> 0` is a range refusal with an open lower bound.
    #[test]
    fn atc_reads_atc_k_and_refuses_one_that_is_not_positive() {
        for atc_k in [None, Some(0.5), Some(4.0)] {
            let mut config = ScheduleConfig::default_for("ATC");
            config.atc_k = atc_k;
            let out = schedule_jobs(&ScheduleInput {
                jobs: vec![
                    make_input_job("A", 2.0, Some(10.0), None, 1.0),
                    make_input_job("B", 1.0, Some(3.0), None, 1.0),
                ],
                config,
            })
            .expect("ATC reads atc_k");
            assert_eq!(out.schedule.len(), 2, "{atc_k:?}");
        }
        let input: ScheduleInput = serde_json::from_value(json!({
            "jobs": [{ "id": "A", "processing_time": 1.0 }],
            "config": { "rule": "ATC", "atc_k": 1.5 },
        }))
        .expect("atc_k is an optional number");
        assert_eq!(input.config.atc_k, Some(1.5));

        for bad in [0.0, -1.0] {
            let mut config = ScheduleConfig::default_for("ATC");
            config.atc_k = Some(bad);
            let err = schedule_jobs(&ScheduleInput {
                jobs: vec![make_input_job("A", 1.0, None, None, 1.0)],
                config,
            })
            .expect_err("k must be > 0");
            assert_eq!(
                err.fields,
                json!({
                    "code": "parameter_out_of_range", "parameter": "config.atc_k",
                    "min": null, "max": null, "exclusive_min": 0.0, "got": bad,
                })
            );
        }
    }

    /// An omitted `config` and an empty one mean the same: SPT on one machine.
    #[test]
    fn an_omitted_config_is_the_documented_defaults() {
        for input in [
            json!({ "jobs": [{ "id": "A", "processing_time": 2.0 }, { "id": "B", "processing_time": 1.0 }] }),
            json!({ "jobs": [{ "id": "A", "processing_time": 2.0 }, { "id": "B", "processing_time": 1.0 }], "config": {} }),
        ] {
            let input: ScheduleInput = serde_json::from_value(input).expect("valid input");
            let out = schedule_jobs(&input).expect("defaults schedule");
            assert_eq!(order(&out.schedule), ["B", "A"]);
            assert_eq!(out.machine_utilization.len(), 1);
            assert!((out.machine_utilization[0].busy_time - 3.0).abs() < 1e-9);
            assert!((out.machine_utilization[0].utilization - 1.0).abs() < 1e-9);
        }
    }

    #[test]
    fn an_unknown_rule_is_refused_even_without_jobs() {
        let err = schedule_jobs(&ScheduleInput {
            jobs: vec![],
            config: ScheduleConfig::default_for("FIFO"),
        })
        .expect_err("FIFO is spelled FCFS");
        assert_eq!(err.code(), "unknown_option");
    }

    // ── existing tests (backward compatibility) ──

    #[test]
    fn test_spt_order() {
        let jobs = vec![
            make_input_job("A", 5.0, None, None, 1.0),
            make_input_job("B", 2.0, None, None, 1.0),
            make_input_job("C", 8.0, None, None, 1.0),
        ];
        let (schedule, makespan, _) = run(jobs, "SPT");
        // B(2) -> A(5) -> C(8)
        assert_eq!(schedule[0].id, "B");
        assert_eq!(schedule[1].id, "A");
        assert_eq!(schedule[2].id, "C");
        assert!((makespan - 15.0).abs() < 1e-9);
    }

    #[test]
    fn test_edd_order() {
        let jobs = vec![
            make_input_job("A", 3.0, Some(10.0), None, 1.0),
            make_input_job("B", 3.0, Some(5.0), None, 1.0),
            make_input_job("C", 3.0, None, None, 1.0),
        ];
        let (schedule, _, _) = run(jobs, "EDD");
        assert_eq!(schedule[0].id, "B");
        assert_eq!(schedule[1].id, "A");
        assert_eq!(schedule[2].id, "C");
    }

    #[test]
    fn test_lpt_order() {
        let jobs = vec![
            make_input_job("S", 1.0, None, None, 1.0),
            make_input_job("L", 9.0, None, None, 1.0),
        ];
        let (schedule, _, _) = run(jobs, "LPT");
        assert_eq!(schedule[0].id, "L");
    }

    #[test]
    fn test_tardiness_computed() {
        let jobs = vec![
            make_input_job("A", 3.0, Some(2.0), None, 1.0),
            make_input_job("B", 3.0, Some(10.0), None, 1.0),
        ];
        let (schedule, _, total_tardiness) = run(jobs, "SPT");
        let a = schedule.iter().find(|j| j.id == "A").expect("A");
        assert!((a.tardiness - 1.0).abs() < 1e-9);
        let b = schedule.iter().find(|j| j.id == "B").expect("B");
        assert!((b.tardiness - 0.0).abs() < 1e-9);
        assert!((total_tardiness - 1.0).abs() < 1e-9);
    }

    #[test]
    fn test_release_time_respected() {
        let jobs = vec![
            make_input_job("A", 2.0, None, Some(5.0), 1.0),
            make_input_job("B", 3.0, None, Some(0.0), 1.0),
        ];
        let (schedule, makespan, _) = run(jobs, "SPT");
        let a = schedule.iter().find(|j| j.id == "A").expect("A");
        assert!(
            (a.start - 5.0).abs() < 1e-9,
            "A start should be 5.0 (release respected)"
        );
        assert!((a.end - 7.0).abs() < 1e-9);
        // B waits from 0 and A is not released before B would finish, so the
        // machine runs B first instead of idling until 5 for the shorter A.
        let b = schedule.iter().find(|j| j.id == "B").expect("B");
        assert!((b.start - 0.0).abs() < 1e-9, "B start {}", b.start);
        assert!((makespan - 7.0).abs() < 1e-9, "makespan {makespan}");
    }

    #[test]
    fn test_empty_jobs() {
        let (schedule, makespan, tardiness) = run(vec![], "SPT");
        assert!(schedule.is_empty());
        assert!((makespan - 0.0).abs() < 1e-9);
        assert!((tardiness - 0.0).abs() < 1e-9);
    }

    #[test]
    fn test_unknown_rule_error() {
        let config = ScheduleConfig {
            rule: "UNKNOWN".to_string(),
            num_machines: 1,
            atc_k: None,
        };
        assert!(build_engine("UNKNOWN", config.atc_k, "config.").is_err());
    }

    #[test]
    fn test_wspt_weight() {
        let jobs = vec![
            make_input_job("A", 5.0, None, None, 1.0),
            make_input_job("B", 2.0, None, None, 1.0),
        ];
        let (schedule, _, _) = run(jobs, "WSPT");
        assert_eq!(
            schedule[0].id, "B",
            "equal weight: shorter job goes first (SPT-like)"
        );
    }

    // ── new rule tests ──

    #[test]
    fn test_mst_rule() {
        let jobs = vec![
            make_input_job("A", 3.0, Some(10.0), None, 1.0),
            make_input_job("B", 3.0, Some(5.0), None, 1.0),
        ];
        let (schedule, _, _) = run(jobs, "MST");
        // B has tighter deadline → less slack → higher priority
        assert_eq!(schedule[0].id, "B");
    }

    #[test]
    fn test_atc_rule() {
        let jobs = vec![
            make_input_job("A", 3.0, Some(20.0), None, 1.0),
            make_input_job("B", 3.0, Some(4.0), None, 1.0),
        ];
        let (schedule, _, _) = run(jobs, "ATC");
        // B has very tight deadline → urgency boost → scheduled first
        assert_eq!(schedule[0].id, "B");
    }

    #[test]
    fn test_lwkr_rule() {
        let jobs = vec![
            make_input_job("A", 5.0, None, None, 1.0),
            make_input_job("B", 2.0, None, None, 1.0),
        ];
        let (schedule, _, _) = run(jobs, "LWKR");
        // LWKR prefers least remaining work → B first (shorter)
        assert_eq!(schedule[0].id, "B");
    }

    #[test]
    fn test_mwkr_rule() {
        let jobs = vec![
            make_input_job("A", 5.0, None, None, 1.0),
            make_input_job("B", 2.0, None, None, 1.0),
        ];
        let (schedule, _, _) = run(jobs, "MWKR");
        // MWKR prefers most remaining work → A first (longer)
        assert_eq!(schedule[0].id, "A");
    }

    #[test]
    fn test_priority_rule() {
        // PRIORITY reads `priority` (higher first) and ignores `weight`.
        let mut a = make_input_job("A", 3.0, None, None, 10.0);
        let mut b = make_input_job("B", 3.0, None, None, 1.0);
        a.priority = 1;
        b.priority = 5;
        let (schedule, _, _) = run(vec![a, b], "PRIORITY");
        assert_eq!(schedule[0].id, "B");
    }

    #[test]
    fn test_sro_alias() {
        // "SRO" alias for "S/RO" should work
        let config = ScheduleConfig {
            rule: "SRO".to_string(),
            num_machines: 1,
            atc_k: None,
        };
        assert!(build_engine("SRO", config.atc_k, "config.").is_ok());
    }

    // ── parallel machine tests ──

    #[test]
    fn test_parallel_two_machines() {
        // Two identical jobs on 2 machines should run in parallel.
        let jobs = vec![
            make_input_job("A", 5.0, None, None, 1.0),
            make_input_job("B", 5.0, None, None, 1.0),
        ];
        let config = ScheduleConfig {
            rule: "SPT".to_string(),
            num_machines: 2,
            atc_k: None,
        };
        let tasks: Vec<Task> = jobs.iter().map(build_task).collect();
        let engine = build_engine(&config.rule, config.atc_k, "config.").expect("valid rule");
        let schedule = dispatch(tasks, engine, 2).expect("dispatches");

        let makespan = schedule.iter().map(|j| j.end).fold(0.0_f64, f64::max);
        // Both on separate machines → makespan = 5, not 10
        assert!((makespan - 5.0).abs() < 1e-9);
        // Jobs should be on different machines
        assert_ne!(schedule[0].machine, schedule[1].machine);
    }

    #[test]
    fn test_parallel_utilization() {
        let jobs = vec![
            make_input_job("A", 4.0, None, None, 1.0),
            make_input_job("B", 2.0, None, None, 1.0),
            make_input_job("C", 6.0, None, None, 1.0),
        ];
        let config = ScheduleConfig {
            rule: "LPT".to_string(),
            num_machines: 2,
            atc_k: None,
        };
        let tasks: Vec<Task> = jobs.iter().map(build_task).collect();
        let engine = build_engine(&config.rule, config.atc_k, "config.").expect("valid rule");
        let schedule = dispatch(tasks, engine, 2).expect("dispatches");

        let makespan = schedule.iter().map(|j| j.end).fold(0.0_f64, f64::max);
        let util = compute_utilization(&schedule, 2, makespan);

        assert_eq!(util.len(), 2);
        // Total busy time should equal sum of processing times (12s)
        let total_busy: f64 = util.iter().map(|u| u.busy_time).sum();
        assert!((total_busy - 12.0).abs() < 1e-9);
    }

    #[test]
    fn test_single_machine_utilization() {
        // num_machines=1 → one entry, not an absent field
        let jobs = vec![make_input_job("A", 3.0, None, None, 1.0)];
        let config = ScheduleConfig {
            rule: "SPT".to_string(),
            num_machines: 1,
            atc_k: None,
        };
        let tasks: Vec<Task> = jobs.iter().map(build_task).collect();
        let engine = build_engine(&config.rule, config.atc_k, "config.").expect("valid rule");
        let schedule = dispatch(tasks, engine, 1).expect("dispatches");

        let makespan = schedule.iter().map(|j| j.end).fold(0.0_f64, f64::max);
        let util = compute_utilization(&schedule, 1, makespan);
        assert_eq!(util.len(), 1);
        assert!((util[0].utilization - 1.0).abs() < 1e-9);
    }

    // ── jobshop tests ──

    #[test]
    fn a_repeated_job_id_is_refused_naming_both_positions() {
        let err = refuse_repeated_ids(["A", "B", "A"]).expect_err("A is given twice");
        assert!(err.message.contains("job \"A\""), "{err}");
        assert!(err.message.contains("positions 0 and 2"), "{err}");
        assert!(
            !err.message.contains("  "),
            "a wrapped literal left a run of spaces: {err}"
        );
        assert_eq!(err.code(), "duplicate_id");
        assert_eq!(
            err.fields,
            json!({ "code": "duplicate_id", "entity": "job", "id": "A", "first": 0, "second": 2 })
        );
        assert!(refuse_repeated_ids(["A", "B", "C"]).is_ok());
    }

    /// Every refusal on the job-shop path names its reason as a `code` and
    /// carries the values behind it -- through the function `solve_jobshop`
    /// itself calls, not a copy of it.
    /// The GA runner's own check names the `ga_config` field it refused, with
    /// the bounds when it is a range.
    #[test]
    fn ga_settings_the_runner_refuses_name_their_field() {
        let range = GaConfig::default()
            .with_population_size(1)
            .validate()
            .expect_err("a population of one");
        let err = settings_refused("ga_config", range);
        assert_eq!(
            err.fields,
            json!({ "code": "parameter_out_of_range", "parameter": "ga_config.population_size",
                    "min": 2.0, "max": null, "got": 1.0 })
        );

        // An open end the runner reports stays open on the wire: (0, 1] is
        // `exclusive_min` beside `max`, never `min: 0`.
        let open = u_metaheur::alns::AlnsConfig::default()
            .with_reaction_factor(0.0)
            .validate()
            .expect_err("a reaction factor of zero");
        let err = settings_refused("ga_config", open);
        assert_eq!(
            err.fields,
            json!({ "code": "parameter_out_of_range", "parameter": "ga_config.reaction_factor",
                    "min": null, "max": 1.0, "exclusive_min": 0.0, "got": 0.0 })
        );

        let together = GaConfig::default()
            .with_population_size(2)
            .with_elite_ratio(0.1)
            .validate()
            .expect_err("no elite in a population of two");
        let err = settings_refused("ga_config", together);
        assert_eq!(
            err.fields,
            json!({ "code": "invalid_option", "parameter": "ga_config.elite_ratio" })
        );
    }

    #[test]
    fn jobshop_refusals_carry_their_code_and_values() {
        let op = |machine: Option<&str>| JobShopOperation {
            machine: machine.map(str::to_string),
            machines: vec![],
            processing_time: 1.0,
            machine_times: Default::default(),
            release_time: None,
            overlap: None,
            min_lag: None,
        };
        let job = |id: &str, ops: Vec<JobShopOperation>| JobShopJob {
            id: id.to_string(),
            operations: ops,
            due_date: None,
            release_time: None,
        };
        let input = |jobs: Vec<JobShopJob>| JobShopInput {
            transport_times: Vec::new(),
            jobs,
            num_machines: None,
            ga_config: JobShopGaConfig::default(),
        };

        let missing = jobshop_problem(&input(vec![job("J1", vec![op(Some("M1")), op(None)])]))
            .expect_err("an operation without a machine");
        assert_eq!(
            missing.fields,
            json!({ "code": "missing_machine", "job": "J1", "operation": 1 })
        );

        let none = jobshop_problem(&input(vec![job("J1", vec![])])).expect_err("no machines");
        assert_eq!(none.code(), "no_machines");

        let empty = jobshop_problem(&input(vec![
            job("J1", vec![op(Some("M1"))]),
            job("J2", vec![]),
        ]))
        .expect_err("a job with no operations");
        assert_eq!(
            empty.fields,
            json!({ "code": "empty_input", "parameter": "operations", "task": "J2", "errors": [
                { "code": "empty_input", "message": empty.message, "parameter": "operations", "task": "J2" }
            ] })
        );

        // Every finding is listed with its own code and values, not only the
        // first: a caller can point at all of them in one pass.
        let both = jobshop_problem(&input(vec![
            job("J1", vec![op(Some("M1"))]),
            job("J2", vec![]),
            job("J3", vec![]),
        ]))
        .expect_err("two jobs with no operations");
        assert_eq!(both.code(), "empty_input");
        assert_eq!(both.fields["task"], "J2");
        let tasks: Vec<_> = both.fields["errors"]
            .as_array()
            .expect("errors is a list")
            .iter()
            .map(|e| (e["code"].clone(), e["task"].clone()))
            .collect();
        assert_eq!(
            tasks,
            vec![
                (json!("empty_input"), json!("J2")),
                (json!("empty_input"), json!("J3"))
            ]
        );

        // `num_machines` can add idle machines, never remove named ones.
        let mut few = input(vec![job("J1", vec![op(Some("M1")), op(Some("M2"))])]);
        few.num_machines = Some(1);
        let few = jobshop_problem(&few).expect_err("fewer machines than named");
        assert_eq!(
            few.fields,
            json!({ "code": "parameter_out_of_range", "parameter": "num_machines",
                    "min": 2.0, "max": null, "got": 1.0 })
        );
        // Padding never repeats a name the operations already use.
        let mut padded = input(vec![job("J1", vec![op(Some("M2"))])]);
        padded.num_machines = Some(3);
        let problem = jobshop_problem(&padded).expect("padded");
        let mut ids: Vec<&str> = problem.resources().iter().map(|r| r.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["M1", "M2", "M3"]);

        // Settings are refused with or without jobs.
        let mut no_jobs = input(vec![]);
        no_jobs.ga_config.crossover = "OX".to_string();
        let bad = jobshop(&no_jobs).expect_err("unknown crossover, no jobs");
        assert_eq!(bad.fields["parameter"], "ga_config.crossover");
        let mut no_jobs = input(vec![]);
        no_jobs.ga_config.population_size = 0;
        assert_eq!(
            jobshop(&no_jobs).expect_err("population 0, no jobs").code(),
            "parameter_out_of_range"
        );
        assert!(jobshop(&input(vec![]))
            .expect("defaults, no jobs")
            .schedule
            .is_empty());

        // A negative processing time is refused, not scheduled.
        let negative = JobShopOperation {
            processing_time: -1.0,
            ..op(Some("M1"))
        };
        let negative = jobshop_problem(&input(vec![job("J1", vec![negative])]))
            .expect_err("negative processing time");
        assert_eq!(negative.fields["code"], "parameter_out_of_range");
        assert_eq!(negative.fields["parameter"], "processing_time");
        assert_eq!(negative.fields["activity"], "J1_1");

        let rule = build_engine("FIFO", None, "config.").expect_err("FIFO is spelled FCFS here");
        assert_eq!(rule.code(), "unknown_option");
        assert_eq!(rule.fields["parameter"], "config.rule");
        assert_eq!(rule.fields["got"], "FIFO");

        let crossover = parse_crossover("OX").expect_err("unknown crossover");
        assert_eq!(crossover.fields["parameter"], "ga_config.crossover");

        let population = validate_ga_config(&JobShopGaConfig {
            population_size: 1,
            ..JobShopGaConfig::default()
        })
        .expect_err("population of one");
        assert_eq!(
            population.fields,
            json!({
                "code": "parameter_out_of_range",
                "parameter": "ga_config.population_size",
                "min": 2.0,
                "max": null,
                "got": 1.0,
            })
        );
    }

    /// A three-job, three-machine problem; `flexible` lets the second step
    /// of each job run on either of two machines.
    fn check_problem(seed: i128, flexible: bool) -> JobShopInput {
        let step = |machine: &str, alt: Option<&str>, t: f64| JobShopOperation {
            machine: if flexible && alt.is_some() {
                None
            } else {
                Some(machine.to_string())
            },
            machines: match (flexible, alt) {
                (true, Some(other)) => vec![machine.to_string(), other.to_string()],
                _ => vec![],
            },
            processing_time: t,
            machine_times: Default::default(),
            release_time: None,
            overlap: None,
            min_lag: None,
        };
        JobShopInput {
            transport_times: Vec::new(),
            jobs: vec![
                JobShopJob {
                    id: "J1".into(),
                    operations: vec![
                        step("M1", None, 3.0),
                        step("M2", Some("M3"), 2.0),
                        step("M3", None, 2.0),
                    ],
                    due_date: None,
                    release_time: None,
                },
                JobShopJob {
                    id: "J2".into(),
                    operations: vec![
                        step("M2", None, 4.0),
                        step("M1", Some("M3"), 1.0),
                        step("M3", None, 3.0),
                    ],
                    due_date: None,
                    release_time: Some(1.0),
                },
                JobShopJob {
                    id: "J3".into(),
                    operations: vec![
                        step("M3", None, 2.0),
                        step("M2", Some("M1"), 3.0),
                        step("M1", None, 2.0),
                    ],
                    due_date: None,
                    release_time: None,
                },
            ],
            num_machines: Some(3),
            ga_config: JobShopGaConfig {
                local_search_steps: 20,
                stagnation_limit: 50,
                population_size: 20,
                max_generations: 30,
                mutation_rate: 0.1,
                seed: Some(seed),
                time_limit_ms: None,
                tardiness_weight: 0.0,
                crossover: "POX".to_string(),
                mutation: "Swap".to_string(),
            },
        }
    }

    /// The answer's schedule as a schedule to check.
    fn steps(schedule: &[JobShopAssignment]) -> Vec<JobShopStep> {
        schedule
            .iter()
            .map(|a| JobShopStep {
                job_id: a.job_id.clone(),
                operation: a.operation as i128,
                machine: a.machine.clone(),
                start: a.start,
                end: a.end,
            })
            .collect()
    }

    fn codes(
        problem: JobShopInput,
        schedule: Vec<JobShopStep>,
        makespan: Option<f64>,
    ) -> Vec<String> {
        let out = check_jobshop_input(&JobShopCheckInput {
            problem,
            solution: JobShopPlan { schedule, makespan },
        })
        .expect("a valid problem");
        assert_eq!(out.feasible, out.violations.is_empty());
        out.violations
            .iter()
            .map(|v| {
                serde_json::to_value(v).expect("serializes")["code"]
                    .as_str()
                    .expect("a code")
                    .to_string()
            })
            .collect()
    }

    /// Every schedule `solve_jobshop` returns checks clean.
    #[test]
    fn a_solved_schedule_has_no_violations() {
        for seed in 0..12 {
            for flexible in [false, true] {
                let answer = jobshop(&check_problem(seed, flexible)).expect("solved");
                let found = codes(
                    check_problem(seed, flexible),
                    steps(&answer.schedule),
                    Some(answer.makespan),
                );
                assert!(
                    found.is_empty(),
                    "seed {seed} flexible {flexible}: {found:?}"
                );
            }
        }
    }

    /// Each way of breaking a solved schedule is named.
    #[test]
    fn a_broken_schedule_names_each_violation() {
        let solved = || steps(&jobshop(&check_problem(3, false)).expect("solved").schedule);
        let find = |s: &[JobShopStep], job: &str, op: i128| {
            s.iter()
                .position(|a| a.job_id == job && a.operation == op)
                .expect("placed")
        };
        let run = |s: Vec<JobShopStep>, m: Option<f64>| codes(check_problem(3, false), s, m);
        let has = |found: Vec<String>, code: &str| found.iter().any(|c| c == code);

        // A step left out.
        let mut s = solved();
        s.remove(find(&s, "J1", 2));
        assert!(has(run(s, None), "requirement_unfilled"));
        // A job the problem does not have; a step number it does not have,
        // read as given (past the last, and negative).
        let mut s = solved();
        s[0].job_id = "J9".into();
        assert!(has(run(s, None), "unknown_activity"));
        for op in [4, -1] {
            let mut s = solved();
            let i = find(&s, "J2", 3);
            s[i].operation = op;
            assert!(has(run(s, None), "unknown_activity"), "operation {op}");
        }
        // A step placed twice.
        let mut s = solved();
        let i = find(&s, "J3", 1);
        let copy = JobShopStep {
            job_id: s[i].job_id.clone(),
            operation: s[i].operation,
            machine: s[i].machine.clone(),
            start: 100.0,
            end: 102.0,
        };
        s.push(copy);
        assert!(has(run(s, None), "unknown_activity"));
        // On a machine the step cannot run on.
        let mut s = solved();
        let i = find(&s, "J1", 1);
        s[i].machine = "M2".into();
        assert!(has(run(s, None), "requirement_unfilled"));
        // Shorter than its processing time.
        let mut s = solved();
        let i = find(&s, "J1", 1);
        s[i].end = s[i].start + 1.0;
        assert!(has(run(s, None), "duration_too_short"));
        // Before the job's release.
        let mut s = solved();
        let i = find(&s, "J2", 1);
        let length = s[i].end - s[i].start;
        s[i].start = 0.0;
        s[i].end = length;
        assert!(has(run(s, None), "early_start"));
        // Two steps on one machine at once, and a step before its predecessor.
        let mut s = solved();
        for a in &mut s {
            let length = a.end - a.start;
            a.start = 50.0;
            a.end = 50.0 + length;
        }
        let found = run(s, None);
        assert!(has(found.clone(), "capacity_exceeded"), "{found:?}");
        assert!(has(found.clone(), "precedence_violation"), "{found:?}");
        // A makespan that is not the latest end.
        let answer = jobshop(&check_problem(3, false)).expect("solved");
        let out = check_jobshop_input(&JobShopCheckInput {
            problem: check_problem(3, false),
            solution: JobShopPlan {
                schedule: steps(&answer.schedule),
                makespan: Some(answer.makespan + 1.0),
            },
        })
        .expect("a valid problem");
        assert!(
            matches!(
                out.violations[..],
                [ScheduleViolation::MakespanMismatch { reported, actual }]
                    if reported == answer.makespan + 1.0 && actual == answer.makespan
            ),
            "{:?}",
            out.violations
        );
    }

    /// The problem is read as `solve_jobshop` reads it: the same refusals.
    #[test]
    fn a_check_refuses_the_problems_a_solve_refuses() {
        let mut problem = check_problem(1, false);
        problem.jobs[0].operations[0].machine = None;
        let refused = check_jobshop_input(&JobShopCheckInput {
            problem,
            solution: JobShopPlan {
                schedule: vec![],
                makespan: None,
            },
        })
        .expect_err("no machine");
        assert_eq!(refused.code(), "missing_machine");
    }

    /// The answer says why the search stopped -- the reason the runner
    /// recorded, not one derived here.
    #[test]
    fn a_jobshop_answer_says_why_the_search_stopped() {
        let input = |jobs: usize, max_generations: i128| JobShopInput {
            transport_times: Vec::new(),
            jobs: (0..jobs)
                .map(|j| JobShopJob {
                    id: format!("J{j}"),
                    operations: vec![
                        JobShopOperation {
                            machine: Some("M1".to_string()),
                            machines: vec![],
                            processing_time: 3.0,
                            machine_times: Default::default(),
                            release_time: None,
                            overlap: None,
                            min_lag: None,
                        },
                        JobShopOperation {
                            machine: Some("M2".to_string()),
                            machines: vec![],
                            processing_time: 2.0,
                            machine_times: Default::default(),
                            release_time: None,
                            overlap: None,
                            min_lag: None,
                        },
                    ],
                    due_date: None,
                    release_time: None,
                })
                .collect(),
            num_machines: Some(2),
            ga_config: JobShopGaConfig {
                local_search_steps: 20,
                stagnation_limit: 50,
                population_size: 20,
                max_generations,
                mutation_rate: 0.1,
                seed: Some(42),
                time_limit_ms: None,
                tardiness_weight: 0.0,
                crossover: "POX".to_string(),
                mutation: "Swap".to_string(),
            },
        };
        let stop = |jobs, gens| jobshop(&input(jobs, gens)).expect("solved").stop_reason;
        assert_eq!(stop(2, 2), StopReason::IterationLimit);
        assert_eq!(stop(2, 100_000), StopReason::NoImprovement);
        assert_eq!(stop(0, 2), StopReason::Completed);
        // Without the stall rule the generation budget ends it, or the clock.
        let mut on = input(2, 200);
        on.ga_config.stagnation_limit = 0;
        let answer = jobshop(&on).expect("solved");
        assert_eq!(answer.stop_reason, StopReason::IterationLimit);
        assert_eq!(answer.generations, 200);
        on.ga_config.max_generations = i128::from(u32::MAX);
        on.ga_config.time_limit_ms = Some(50);
        let answer = jobshop(&on).expect("solved");
        assert_eq!(answer.stop_reason, StopReason::TimeLimit);
        on.ga_config.stagnation_limit = -1;
        let refused = jobshop(&on).expect_err("below 0");
        assert_eq!(refused.code(), "parameter_out_of_range");
        assert_eq!(refused.fields["parameter"], "ga_config.stagnation_limit");
    }

    #[test]
    fn test_jobshop_basic() {
        // Classic 2-job, 2-machine job-shop instance
        let input = JobShopInput {
            transport_times: Vec::new(),
            jobs: vec![
                JobShopJob {
                    id: "J1".to_string(),
                    operations: vec![
                        JobShopOperation {
                            machine: Some("M1".to_string()),
                            machines: vec![],
                            processing_time: 3.0,
                            machine_times: Default::default(),
                            release_time: None,
                            overlap: None,
                            min_lag: None,
                        },
                        JobShopOperation {
                            machine: Some("M2".to_string()),
                            machines: vec![],
                            processing_time: 2.0,
                            machine_times: Default::default(),
                            release_time: None,
                            overlap: None,
                            min_lag: None,
                        },
                    ],
                    due_date: None,
                    release_time: None,
                },
                JobShopJob {
                    id: "J2".to_string(),
                    operations: vec![
                        JobShopOperation {
                            machine: Some("M2".to_string()),
                            machines: vec![],
                            processing_time: 4.0,
                            machine_times: Default::default(),
                            release_time: None,
                            overlap: None,
                            min_lag: None,
                        },
                        JobShopOperation {
                            machine: Some("M1".to_string()),
                            machines: vec![],
                            processing_time: 1.0,
                            machine_times: Default::default(),
                            release_time: None,
                            overlap: None,
                            min_lag: None,
                        },
                    ],
                    due_date: None,
                    release_time: None,
                },
            ],
            num_machines: Some(2),
            ga_config: JobShopGaConfig {
                local_search_steps: 20,
                stagnation_limit: 50,
                population_size: 20,
                max_generations: 30,
                mutation_rate: 0.1,
                seed: Some(42),
                time_limit_ms: None,
                tardiness_weight: 0.0,
                crossover: "POX".to_string(),
                mutation: "Swap".to_string(),
            },
        };

        let checked = jobshop_problem(&input).expect("valid input");
        let problem = SchedulingGaProblem::new(&checked)
            .with_tardiness_weight(input.ga_config.tardiness_weight)
            .expect("weight in [0, 1]");

        let config = GaConfig::default()
            .with_population_size(20)
            .with_max_generations(30)
            .with_seed(42)
            .with_parallel(false);

        let result = GaRunner::run(&problem, &config).expect("GA should succeed");
        let schedule = problem.decode(&result.best);

        assert!(schedule.makespan_ms() > 0);
        assert_eq!(schedule.assignments.len(), 4); // 2 jobs * 2 ops
        assert!(result.best_fitness.is_finite());
    }

    /// The answer says how late each job is, by the definition the search
    /// weighed: with `tardiness_weight` 1 the fitness is the total tardiness.
    #[test]
    fn a_jobshop_answer_reports_each_jobs_completion_and_tardiness() {
        let op = |m: &str, pt: f64| JobShopOperation {
            machine: Some(m.to_string()),
            machines: vec![],
            processing_time: pt,
            machine_times: Default::default(),
            release_time: None,
            overlap: None,
            min_lag: None,
        };
        let job = |id: &str, ops: Vec<JobShopOperation>, due: Option<f64>| JobShopJob {
            id: id.to_string(),
            operations: ops,
            due_date: due,
            release_time: None,
        };
        let input = JobShopInput {
            transport_times: Vec::new(),
            jobs: vec![
                job("J1", vec![op("M1", 3.0), op("M2", 2.0)], Some(2.0)),
                job("J2", vec![op("M2", 4.0), op("M1", 1.0)], None),
                job("J3", vec![op("M1", 2.0)], Some(100.0)),
            ],
            num_machines: Some(2),
            ga_config: JobShopGaConfig {
                population_size: 20,
                max_generations: 20,
                seed: Some(7),
                time_limit_ms: None,
                tardiness_weight: 1.0,
                ..JobShopGaConfig::default()
            },
        };
        let out = jobshop(&input).expect("solved");

        let ids: Vec<&str> = out.jobs.iter().map(|j| j.id.as_str()).collect();
        assert_eq!(ids, ["J1", "J2", "J3"], "request order");
        for (j, due) in out.jobs.iter().zip([Some(2.0), None, Some(100.0)]) {
            let last_end = out
                .schedule
                .iter()
                .filter(|a| a.job_id == j.id)
                .map(|a| a.end)
                .fold(f64::MIN, f64::max);
            assert_eq!(j.completion, last_end, "{}", j.id);
            let expected = due.map_or(0.0, |d: f64| (last_end - d).max(0.0));
            assert_eq!(j.tardiness, expected, "{}", j.id);
        }
        // J1's two steps take 5 s against a due date of 2 s.
        assert!(out.jobs[0].tardiness >= 3.0);
        let total: f64 = out.jobs.iter().map(|j| j.tardiness).sum();
        assert_eq!(out.total_tardiness, total);
        assert_eq!(
            out.fitness,
            out.total_tardiness * 1000.0,
            "fitness is in ms"
        );
    }

    #[test]
    fn test_jobshop_flexible() {
        // Flexible job-shop: operations can go on multiple machines
        let input = JobShopInput {
            transport_times: Vec::new(),
            jobs: vec![JobShopJob {
                id: "J1".to_string(),
                operations: vec![JobShopOperation {
                    machine: None,
                    machines: vec!["M1".to_string(), "M2".to_string()],
                    processing_time: 5.0,
                    machine_times: Default::default(),
                    release_time: None,
                    overlap: None,
                    min_lag: None,
                }],
                due_date: None,
                release_time: None,
            }],
            num_machines: Some(2),
            ga_config: JobShopGaConfig::default(),
        };

        let tasks = build_jobshop_tasks(&input).expect("valid input");
        assert_eq!(tasks[0].activities.len(), 1);
        // Activity should have 2 candidate machines
        let candidates = &tasks[0].activities[0].resource_requirements[0].candidates;
        assert_eq!(candidates.len(), 2);
    }

    /// The tasks of a job-shop request, through the same path `solve_jobshop` takes.
    fn build_jobshop_tasks(input: &JobShopInput) -> Result<Vec<Task>, WireError> {
        jobshop_problem(input).map(|p| p.into_parts().0)
    }

    /// The reporter's job shop: two jobs of three operations each. Every row
    /// used to read `operation: 1`, while machines, times and makespan were
    /// all correct -- a silent wrong column.
    #[test]
    fn jobshop_numbers_each_operation_within_its_job() {
        use u_metaheur::ga::{GaConfig, GaRunner};

        let input = JobShopInput {
            transport_times: Vec::new(),
            jobs: vec![
                JobShopJob {
                    id: "J1".into(),
                    operations: vec![
                        JobShopOperation {
                            machine: Some("M1".into()),
                            machines: Vec::new(),
                            processing_time: 3.0,
                            machine_times: Default::default(),
                            release_time: None,
                            overlap: None,
                            min_lag: None,
                        },
                        JobShopOperation {
                            machine: Some("M2".into()),
                            machines: Vec::new(),
                            processing_time: 2.0,
                            machine_times: Default::default(),
                            release_time: None,
                            overlap: None,
                            min_lag: None,
                        },
                        JobShopOperation {
                            machine: Some("M3".into()),
                            machines: Vec::new(),
                            processing_time: 4.0,
                            machine_times: Default::default(),
                            release_time: None,
                            overlap: None,
                            min_lag: None,
                        },
                    ],
                    due_date: Some(20.0),
                    release_time: Some(0.0),
                },
                JobShopJob {
                    id: "J2".into(),
                    operations: vec![
                        JobShopOperation {
                            machine: Some("M2".into()),
                            machines: Vec::new(),
                            processing_time: 3.0,
                            machine_times: Default::default(),
                            release_time: None,
                            overlap: None,
                            min_lag: None,
                        },
                        JobShopOperation {
                            machine: Some("M3".into()),
                            machines: Vec::new(),
                            processing_time: 2.0,
                            machine_times: Default::default(),
                            release_time: None,
                            overlap: None,
                            min_lag: None,
                        },
                        JobShopOperation {
                            machine: Some("M1".into()),
                            machines: Vec::new(),
                            processing_time: 5.0,
                            machine_times: Default::default(),
                            release_time: None,
                            overlap: None,
                            min_lag: None,
                        },
                    ],
                    due_date: Some(18.0),
                    release_time: Some(0.0),
                },
            ],
            num_machines: Some(3),
            ga_config: JobShopGaConfig {
                population_size: 30,
                max_generations: 20,
                mutation_rate: 0.1,
                seed: Some(42),
                ..JobShopGaConfig::default()
            },
        };

        let checked = jobshop_problem(&input).expect("every operation names a machine");
        let problem = SchedulingGaProblem::new(&checked);
        let config = GaConfig::default()
            .with_population_size(30)
            .with_max_generations(20)
            .with_seed(42)
            .with_parallel(false);
        let result = GaRunner::run(&problem, &config).expect("a valid GA problem");
        let schedule = problem.decode(&result.best);

        assert_eq!(schedule.assignment_count(), 6, "two jobs of three steps");
        for job in ["J1", "J2"] {
            let mut steps: Vec<i32> = schedule
                .assignments
                .iter()
                .filter(|a| a.task_id == job)
                .map(|a| a.sequence.expect("the schedule says the step"))
                .collect();
            steps.sort_unstable();
            assert_eq!(steps, vec![1, 2, 3], "{job} must number its own steps");
        }

        // The step order is the order the job lists its machines, whatever
        // order the solver puts them in on the timeline.
        for (job, machines) in [("J1", ["M1", "M2", "M3"]), ("J2", ["M2", "M3", "M1"])] {
            for (idx, machine) in machines.iter().enumerate() {
                let a = schedule
                    .assignments
                    .iter()
                    .find(|a| a.task_id == job && a.sequence == Some(idx as i32 + 1))
                    .unwrap_or_else(|| panic!("{job} step {}", idx + 1));
                assert_eq!(&a.resource_id, machine, "{job} step {}", idx + 1);
            }
        }
    }

    // ── GA config validation tests ──

    #[test]
    fn test_validate_ga_config_defaults_ok() {
        let cfg = JobShopGaConfig::default();
        assert!(validate_ga_config(&cfg).is_ok());
    }

    #[test]
    fn test_validate_ga_config_population_size_zero() {
        let cfg = JobShopGaConfig {
            population_size: 0,
            ..Default::default()
        };
        let err = validate_ga_config(&cfg).unwrap_err();
        assert!(err.message.contains("population_size"), "got: {}", err);
    }

    #[test]
    fn the_local_search_steps_are_a_count_from_zero() {
        let cfg = JobShopGaConfig {
            local_search_steps: 0,
            ..Default::default()
        };
        assert_eq!(
            validate_ga_config(&cfg).expect("zero").local_search_steps,
            0
        );
        let cfg = JobShopGaConfig {
            local_search_steps: -1,
            ..Default::default()
        };
        let err = validate_ga_config(&cfg).unwrap_err();
        assert!(err.message.contains("local_search_steps"), "got: {}", err);
    }

    #[test]
    fn test_validate_ga_config_population_size_one() {
        let cfg = JobShopGaConfig {
            population_size: 1,
            ..Default::default()
        };
        let err = validate_ga_config(&cfg).unwrap_err();
        assert!(err.message.contains("population_size"), "got: {}", err);
    }

    #[test]
    fn test_validate_ga_config_population_size_two_ok() {
        let cfg = JobShopGaConfig {
            population_size: 2,
            ..Default::default()
        };
        assert!(validate_ga_config(&cfg).is_ok());
    }

    #[test]
    fn test_validate_ga_config_max_generations_zero() {
        let cfg = JobShopGaConfig {
            max_generations: 0,
            ..Default::default()
        };
        let err = validate_ga_config(&cfg).unwrap_err();
        assert!(err.message.contains("max_generations"), "got: {}", err);
    }

    #[test]
    fn test_validate_ga_config_mutation_rate_negative() {
        let cfg = JobShopGaConfig {
            mutation_rate: -0.1,
            ..Default::default()
        };
        let err = validate_ga_config(&cfg).unwrap_err();
        assert!(err.message.contains("mutation_rate"), "got: {}", err);
    }

    #[test]
    fn test_validate_ga_config_mutation_rate_above_one() {
        let cfg = JobShopGaConfig {
            mutation_rate: 1.5,
            ..Default::default()
        };
        let err = validate_ga_config(&cfg).unwrap_err();
        assert!(err.message.contains("mutation_rate"), "got: {}", err);
    }

    #[test]
    fn test_validate_ga_config_mutation_rate_boundary_ok() {
        // 0.0 and 1.0 are both valid
        let cfg0 = JobShopGaConfig {
            mutation_rate: 0.0,
            ..Default::default()
        };
        assert!(validate_ga_config(&cfg0).is_ok());

        let cfg1 = JobShopGaConfig {
            mutation_rate: 1.0,
            ..Default::default()
        };
        assert!(validate_ga_config(&cfg1).is_ok());
    }

    #[test]
    fn test_validate_ga_config_tardiness_weight_invalid() {
        let cfg = JobShopGaConfig {
            tardiness_weight: -0.5,
            ..Default::default()
        };
        let err = validate_ga_config(&cfg).unwrap_err();
        assert!(err.message.contains("tardiness_weight"), "got: {}", err);

        let cfg2 = JobShopGaConfig {
            tardiness_weight: 2.0,
            ..Default::default()
        };
        let err2 = validate_ga_config(&cfg2).unwrap_err();
        assert!(err2.message.contains("tardiness_weight"), "got: {}", err2);
    }

    #[test]
    fn test_jobshop_invalid_population_returns_error() {
        // Verify that invalid GA config is caught as an error, not a panic.
        // We test via validate_ga_config since solve_jobshop requires JsValue (WASM).
        let cfg = JobShopGaConfig {
            local_search_steps: 20,
            stagnation_limit: 50,
            population_size: 0,
            max_generations: 10,
            mutation_rate: 0.1,
            seed: Some(42),
            time_limit_ms: None,
            tardiness_weight: 0.0,
            crossover: "POX".to_string(),
            mutation: "Swap".to_string(),
        };
        assert!(validate_ga_config(&cfg).is_err());
    }

    #[test]
    fn test_jobshop_edge_case_single_job_single_op() {
        // Minimal valid jobshop: 1 job, 1 operation, 1 machine
        let input = JobShopInput {
            transport_times: Vec::new(),
            jobs: vec![JobShopJob {
                id: "J1".to_string(),
                operations: vec![JobShopOperation {
                    machine: Some("M1".to_string()),
                    machines: vec![],
                    processing_time: 5.0,
                    machine_times: Default::default(),
                    release_time: None,
                    overlap: None,
                    min_lag: None,
                }],
                due_date: None,
                release_time: None,
            }],
            num_machines: Some(1),
            ga_config: JobShopGaConfig {
                local_search_steps: 20,
                stagnation_limit: 50,
                population_size: 4,
                max_generations: 5,
                mutation_rate: 0.1,
                seed: Some(1),
                time_limit_ms: None,
                tardiness_weight: 0.0,
                crossover: "POX".to_string(),
                mutation: "Swap".to_string(),
            },
        };

        let checked = jobshop_problem(&input).expect("valid input");
        let problem = SchedulingGaProblem::new(&checked);
        let config = GaConfig::default()
            .with_population_size(4)
            .with_max_generations(5)
            // population 4 × default elite_ratio 0.1 floors to 0 elites, which
            // GaConfig::validate rejects; 0.25 keeps exactly 1 elite.
            .with_elite_ratio(0.25)
            .with_seed(1)
            .with_parallel(false);

        config.validate().expect("config should be valid");
        let result = GaRunner::run(&problem, &config).expect("GA should succeed");
        let schedule = problem.decode(&result.best);

        assert_eq!(schedule.assignments.len(), 1);
        assert!(schedule.makespan_ms() > 0);
    }
}

// ── Wire-schema strictness tests ─────────────────────────────────────

#[cfg(test)]
mod dto_strictness_tests {
    use serde_json::json;

    fn assert_rejects_unknown<T: serde::de::DeserializeOwned>(v: serde_json::Value) {
        match serde_json::from_value::<T>(v) {
            Ok(_) => panic!("unknown key must be rejected"),
            Err(e) => assert!(e.to_string().contains("unknown field"), "{e}"),
        }
    }

    #[test]
    fn schedule_input_rejects_unknown_keys() {
        assert_rejects_unknown::<super::ScheduleInput>(json!({
            "jobs": [{ "id": "j1", "processing_time": 1.0 }],
            "rule": "spt"
        }));
    }

    #[test]
    fn schedule_nested_job_and_config_reject_unknown_keys() {
        assert_rejects_unknown::<super::ScheduleInput>(json!({
            "jobs": [{ "id": "j1", "processing_time": 1.0, "importance": 2 }]
        }));
        assert_rejects_unknown::<super::ScheduleInput>(json!({
            "jobs": [{ "id": "j1", "processing_time": 1.0 }],
            "config": { "rule": "spt", "machines": 2 }
        }));
    }

    #[test]
    fn jobshop_input_rejects_unknown_keys() {
        assert_rejects_unknown::<super::JobShopInput>(json!({
            "jobs": [{ "id": "j1", "operations": [{ "machine": "M1", "processing_time": 1.0 }] }],
            "time_limit": 5
        }));
    }

    #[test]
    fn jobshop_machine_times_set_the_time_on_each_machine() {
        // One operation, two machines: 4 s by default, 1 s on M2. Every
        // schedule the search can return runs it for the time of its machine.
        let input: super::JobShopInput = serde_json::from_value(json!({
            "jobs": [{ "id": "J1", "operations": [
                { "machines": ["M1", "M2"], "processing_time": 4.0, "machine_times": { "M2": 1.0 } }
            ] }],
            "ga_config": { "population_size": 10, "max_generations": 5, "seed": 3 }
        }))
        .expect("valid input");
        let out = super::jobshop(&input).expect("solved");
        let a = &out.schedule[0];
        let want = if a.machine == "M2" { 1.0 } else { 4.0 };
        assert_eq!(a.end - a.start, want, "{a:?}");
        assert_eq!(out.makespan, 1.0, "the faster machine is taken");

        let refused = |machine_times: serde_json::Value| {
            let input: super::JobShopInput = serde_json::from_value(json!({
                "jobs": [{ "id": "J1", "operations": [
                    { "machines": ["M1", "M2"], "processing_time": 4.0, "machine_times": machine_times }
                ] }]
            }))
            .expect("valid shape");
            super::jobshop(&input).expect_err("refused").fields
        };
        let unknown = refused(json!({ "M9": 1.0 }));
        assert_eq!(
            (&unknown["code"], &unknown["activity"], &unknown["resource"]),
            (
                &json!("invalid_resource_reference"),
                &json!("J1_1"),
                &json!("M9")
            )
        );
        let negative = refused(json!({ "M1": -1.0 }));
        assert_eq!(
            (
                &negative["code"],
                &negative["parameter"],
                &negative["resource"],
                &negative["min"]
            ),
            (
                &json!("parameter_out_of_range"),
                &json!("machine_times"),
                &json!("M1"),
                &json!(0.0)
            )
        );
    }

    #[test]
    fn jobshop_an_operation_release_holds_it_back() {
        let input: super::JobShopInput = serde_json::from_value(json!({
            "jobs": [{ "id": "J1", "operations": [
                { "machine": "M1", "processing_time": 1.0 },
                { "machine": "M2", "processing_time": 1.0, "release_time": 5.0 }
            ] }],
            "ga_config": { "population_size": 10, "max_generations": 5, "seed": 3 }
        }))
        .expect("valid shape");
        let out = super::jobshop(&input).expect("solved");
        let second = out
            .schedule
            .iter()
            .find(|a| a.operation == 2)
            .expect("placed");
        assert_eq!((second.start, out.makespan), (5.0, 6.0));

        let checked: super::JobShopCheckInput = serde_json::from_value(json!({
            "problem": { "jobs": [{ "id": "J1", "operations": [
                { "machine": "M1", "processing_time": 1.0 },
                { "machine": "M2", "processing_time": 1.0, "release_time": 5.0 }
            ] }] },
            "solution": { "schedule": [
                { "job_id": "J1", "operation": 1, "machine": "M1", "start": 0.0, "end": 1.0 },
                { "job_id": "J1", "operation": 2, "machine": "M2", "start": 1.0, "end": 2.0 }
            ] }
        }))
        .expect("valid shape");
        let report = serde_json::to_value(super::check_jobshop_input(&checked).expect("checked"))
            .expect("serializes");
        assert_eq!(
            report["violations"][0]["code"],
            json!("early_start"),
            "{report}"
        );
    }

    #[test]
    fn jobshop_transport_times_hold_the_next_operation_back() {
        // J1 runs M1 then M2; the work takes 2 s to move between them.
        let problem = |transport: serde_json::Value| {
            serde_json::from_value::<super::JobShopInput>(json!({
                "jobs": [{ "id": "J1", "operations": [
                    { "machine": "M1", "processing_time": 1.0 },
                    { "machine": "M2", "processing_time": 1.0 }
                ] }],
                "transport_times": transport,
                "ga_config": { "population_size": 10, "max_generations": 5, "seed": 3 }
            }))
            .expect("valid shape")
        };
        let out = super::jobshop(&problem(json!([{ "from": "M1", "to": "M2", "time": 2.0 }])))
            .expect("solved");
        assert_eq!(out.makespan, 4.0, "{:?}", out.schedule);

        // A schedule that ignores the move breaks the step order.
        let checked: super::JobShopCheckInput = serde_json::from_value(json!({
            "problem": {
                "jobs": [{ "id": "J1", "operations": [
                    { "machine": "M1", "processing_time": 1.0 },
                    { "machine": "M2", "processing_time": 1.0 }
                ] }],
                "transport_times": [{ "from": "M1", "to": "M2", "time": 2.0 }]
            },
            "solution": { "schedule": [
                { "job_id": "J1", "operation": 1, "machine": "M1", "start": 0.0, "end": 1.0 },
                { "job_id": "J1", "operation": 2, "machine": "M2", "start": 1.0, "end": 2.0 }
            ] }
        }))
        .expect("valid shape");
        let report = serde_json::to_value(super::check_jobshop_input(&checked).expect("checked"))
            .expect("serializes");
        assert_eq!(
            report["violations"][0]["code"],
            json!("precedence_violation"),
            "{report}"
        );

        let refused = |transport: serde_json::Value| {
            super::jobshop(&problem(transport))
                .expect_err("refused")
                .fields
        };
        let unknown = refused(json!([{ "from": "M9", "to": "M2", "time": 1.0 }]));
        assert_eq!(
            (&unknown["code"], &unknown["resource"], &unknown["to"]),
            (
                &json!("invalid_resource_reference"),
                &json!("M9"),
                &json!("M2")
            )
        );
        let unknown_to = refused(json!([{ "from": "M1", "to": "M9", "time": 1.0 }]));
        assert_eq!(unknown_to["code"], json!("invalid_resource_reference"));
        assert_eq!(unknown_to["to"], json!("M9"));
        let negative = refused(json!([{ "from": "M1", "to": "M2", "time": -1.0 }]));
        assert_eq!(
            (&negative["code"], &negative["parameter"], &negative["got"]),
            (
                &json!("parameter_out_of_range"),
                &json!("transport_times"),
                &json!(-1.0)
            )
        );
        let twice = refused(json!([
            { "from": "M1", "to": "M2", "time": 1.0 },
            { "from": "M1", "to": "M2", "time": 2.0 }
        ]));
        assert_eq!(
            (&twice["code"], &twice["entity"], &twice["second"]),
            (&json!("duplicate_id"), &json!("transport_time"), &json!(1))
        );
    }

    #[test]
    fn jobshop_an_operation_starts_its_min_lag_after_the_one_before() {
        // Paint on M1 for 10 s, dry for 4 s, then pack on M2.
        let problem = |operations: serde_json::Value| {
            json!({
                "jobs": [{ "id": "J1", "operations": operations }],
                "ga_config": { "population_size": 10, "max_generations": 5, "seed": 3 }
            })
        };
        let dried = json!([
            { "machine": "M1", "processing_time": 10.0 },
            { "machine": "M2", "processing_time": 2.0, "min_lag": 4.0 }
        ]);
        let input: super::JobShopInput =
            serde_json::from_value(problem(dried.clone())).expect("valid shape");
        let out = super::jobshop(&input).expect("solved");
        let second = out.schedule.iter().find(|a| a.operation == 2);
        assert_eq!(second.map(|a| (a.start, a.end)), Some((14.0, 16.0)));

        // check_jobshop reads it: a start before the paint is dry is reported.
        let report = |start: f64| {
            let checked: super::JobShopCheckInput = serde_json::from_value(json!({
                "problem": problem(dried.clone()),
                "solution": { "schedule": [
                    { "job_id": "J1", "operation": 1, "machine": "M1", "start": 0.0, "end": 10.0 },
                    { "job_id": "J1", "operation": 2, "machine": "M2", "start": start, "end": start + 2.0 }
                ] }
            }))
            .expect("valid shape");
            serde_json::to_value(super::check_jobshop_input(&checked).expect("checked"))
                .expect("serializes")
        };
        assert_eq!(report(14.0)["violations"], json!([]));
        assert_eq!(
            report(13.0)["violations"][0]["code"],
            json!("precedence_violation")
        );

        let refused = |operations: serde_json::Value| {
            let input: super::JobShopInput =
                serde_json::from_value(problem(operations)).expect("valid shape");
            let f = super::jobshop(&input).expect_err("refused").fields;
            (
                f["code"].clone(),
                f["parameter"].clone(),
                f["activity"].clone(),
            )
        };
        let of = |code: &str, activity: &str| (json!(code), json!("min_lag"), json!(activity));
        assert_eq!(
            refused(json!([{ "machine": "M1", "processing_time": 1.0, "min_lag": 1.0 }])),
            of("invalid_option", "J1_1")
        );
        assert_eq!(
            refused(json!([
                { "machine": "M1", "processing_time": 1.0 },
                { "machine": "M2", "processing_time": 1.0, "min_lag": -1.0 }
            ])),
            of("parameter_out_of_range", "J1_2")
        );
        assert_eq!(
            refused(json!([
                { "machine": "M1", "processing_time": 1.0 },
                { "machine": "M2", "processing_time": 1.0, "min_lag": 1.0,
                  "overlap": { "start_after": 0.5 } }
            ])),
            of("invalid_option", "J1_2")
        );
    }

    #[test]
    fn jobshop_an_overlapping_operation_starts_at_its_share_and_ends_after_the_one_before() {
        // Cut on M1 for 10 s, then bend on M2 overlapping it.
        let problem = |bend: f64, overlap: serde_json::Value| {
            json!({
                "jobs": [{ "id": "J1", "operations": [
                    { "machine": "M1", "processing_time": 10.0 },
                    { "machine": "M2", "processing_time": bend, "overlap": overlap }
                ] }],
                "ga_config": { "population_size": 10, "max_generations": 5, "seed": 3 }
            })
        };
        let solved = |bend: f64, overlap: serde_json::Value| {
            let input: super::JobShopInput =
                serde_json::from_value(problem(bend, overlap)).expect("valid shape");
            let out = super::jobshop(&input).expect("solved");
            let second = out
                .schedule
                .iter()
                .find(|a| a.operation == 2)
                .expect("placed");
            (second.start, second.end)
        };
        assert_eq!(solved(10.0, json!({ "start_after": 0.3 })), (3.0, 13.0));
        // Short: held back to end with the cut, plus the lag.
        assert_eq!(
            solved(2.0, json!({ "start_after": 0.0, "finish_after": 0.5 })),
            (8.5, 10.5)
        );

        // check_jobshop reads it: ending before the cut is a precedence break.
        let checked: super::JobShopCheckInput = serde_json::from_value(json!({
            "problem": problem(2.0, json!({ "start_after": 0.0 })),
            "solution": { "schedule": [
                { "job_id": "J1", "operation": 1, "machine": "M1", "start": 0.0, "end": 10.0 },
                { "job_id": "J1", "operation": 2, "machine": "M2", "start": 0.0, "end": 2.0 }
            ] }
        }))
        .expect("valid shape");
        let report = serde_json::to_value(super::check_jobshop_input(&checked).expect("checked"))
            .expect("serializes");
        assert_eq!(
            report["violations"][0]["code"],
            json!("precedence_violation"),
            "{report}"
        );

        let refused = |input: serde_json::Value| {
            let input: super::JobShopInput = serde_json::from_value(input).expect("valid shape");
            super::jobshop(&input).expect_err("refused").fields
        };
        let share = refused(problem(1.0, json!({ "start_after": 1.5 })));
        assert_eq!(
            (
                &share["code"],
                &share["parameter"],
                &share["activity"],
                &share["max"]
            ),
            (
                &json!("parameter_out_of_range"),
                &json!("overlap.start_after"),
                &json!("J1_2"),
                &json!(1.0)
            )
        );
        let lag = refused(problem(
            1.0,
            json!({ "start_after": 0.5, "finish_after": -1.0 }),
        ));
        assert_eq!(
            (&lag["code"], &lag["parameter"], &lag["got"]),
            (
                &json!("parameter_out_of_range"),
                &json!("overlap.finish_after"),
                &json!(-1.0)
            )
        );
        let first = refused(json!({
            "jobs": [{ "id": "J1", "operations": [
                { "machine": "M1", "processing_time": 1.0, "overlap": { "start_after": 0.5 } }
            ] }]
        }));
        assert_eq!(
            (&first["code"], &first["parameter"], &first["activity"]),
            (&json!("invalid_option"), &json!("overlap"), &json!("J1_1"))
        );
        assert_rejects_unknown::<super::JobShopOverlap>(json!({
            "start_after": 0.5, "transfer_batch_size": 10
        }));
    }

    #[test]
    fn jobshop_nested_structs_reject_unknown_keys() {
        assert_rejects_unknown::<super::JobShopJob>(json!({
            "id": "j1", "operations": [], "priority": 1
        }));
        assert_rejects_unknown::<super::JobShopOperation>(json!({
            "machine": "M1", "processing_time": 1.0, "setup_time": 0.5
        }));
        assert_rejects_unknown::<super::JobShopGaConfig>(json!({
            "population_size": 10, "elitism": true
        }));
    }
}

#[cfg(test)]
mod path_tests {
    //! A value of the wrong type deep inside an argument is refused where it
    //! sits: `parameter` names the field, `index` its array position.

    #[test]
    fn a_bad_field_is_refused_at_its_job() {
        let err = super::from_json::<super::ScheduleInput>(
            serde_json::json!({ "jobs": [
                { "id": "a", "processing_time": 3.0 },
                { "id": "b", "processing_time": "three" }
            ] }),
            super::Arg::Request("input"),
        )
        .err()
        .expect("a string is not a number");
        assert_eq!(err.fields["code"], "malformed_input");
        assert_eq!(err.fields["parameter"], "jobs[1].processing_time");
        assert_eq!(err.fields["index"], 1);
    }
}

#[cfg(test)]
mod whole_number_tests {
    //! Counts and the seed are whole numbers read signed: a negative one is
    //! refused by the same range check as a too-small one, a fractional one
    //! as malformed.
    //!
    //! `from_json` is the half of `from_js` after serde-wasm-bindgen has read
    //! the JS value into JSON. That reader turns a JS number that is a safe
    //! integer (`3`, `-1`, `3.0` -- the same number in JS) into a JSON integer
    //! and any other number (`2.5`) into a JSON float, so these JSON values are
    //! what a JS caller's arguments arrive as.

    use super::*;

    fn schedule(config: serde_json::Value) -> Result<ScheduleOutput, WireError> {
        let input = json!({
            "jobs": [{ "id": "a", "processing_time": 1.0 }, { "id": "b", "processing_time": 2.0 }],
            "config": config,
        });
        schedule_jobs(&from_json::<ScheduleInput>(input, Arg::Request("input"))?)
    }

    fn jobshop_with(extra: serde_json::Value) -> Result<JobShopOutput, WireError> {
        let mut input = json!({
            "jobs": [{ "id": "J1", "operations": [{ "machine": "M1", "processing_time": 1.0 }] }],
            "ga_config": { "population_size": 4, "max_generations": 2, "seed": 1 },
        });
        for (key, value) in extra.as_object().expect("an object") {
            match (key.as_str(), value) {
                ("ga_config", serde_json::Value::Object(settings)) => input["ga_config"]
                    .as_object_mut()
                    .expect("an object")
                    .extend(settings.clone()),
                _ => input[key] = value.clone(),
            }
        }
        jobshop(&from_json::<JobShopInput>(input, Arg::Request("problem"))?)
    }

    /// `n` jobs of four steps on six machines: a run of many generations takes far longer than
    /// a few hundred milliseconds.
    fn busy_jobshop(n: usize, ga_config: serde_json::Value) -> serde_json::Value {
        let jobs: Vec<serde_json::Value> = (0..n)
            .map(|i| {
                let operations: Vec<serde_json::Value> = (0..4)
                    .map(|k| {
                        json!({
                            "machine": format!("M{}", (i * 3 + k * 5) % 6 + 1),
                            "processing_time": 1.0 + ((i + k) % 7) as f64,
                        })
                    })
                    .collect();
                json!({ "id": format!("J{i}"), "operations": operations })
            })
            .collect();
        json!({ "jobs": jobs, "ga_config": ga_config })
    }

    #[test]
    fn a_time_limit_below_one_is_refused() {
        for got in [-1, 0] {
            let err = jobshop_with(json!({ "ga_config": { "time_limit_ms": got } }))
                .expect_err("below 1");
            assert_eq!(
                err.fields,
                out_of_range("ga_config.time_limit_ms", 1.0, got as f64)
            );
        }
        assert!(jobshop_with(json!({ "ga_config": { "time_limit_ms": null } })).is_ok());
        assert!(jobshop_with(json!({ "ga_config": { "time_limit_ms": 5_000 } })).is_ok());
    }

    /// A search that would run for minutes stops at the limit with the best schedule it has, every
    /// step placed, and says why; without a limit the same search runs its generations.
    #[test]
    fn the_time_limit_stops_the_search_and_leaves_a_schedule() {
        let limited = busy_jobshop(
            80,
            json!({ "population_size": 30, "max_generations": 100_000, "seed": 1, "time_limit_ms": 300 }),
        );
        let started = std::time::Instant::now();
        let out =
            jobshop(&from_json::<JobShopInput>(limited, Arg::Request("problem")).expect("input"))
                .expect("solved");
        let took = started.elapsed();
        assert_eq!(out.stop_reason, StopReason::TimeLimit);
        assert!(
            took < std::time::Duration::from_secs(5),
            "300 ms limit, took {took:?}"
        );
        assert_eq!(out.schedule.len(), 320, "every step placed");
        assert!(out.makespan > 0.0);

        let unlimited = busy_jobshop(
            6,
            json!({ "population_size": 6, "max_generations": 3, "seed": 1 }),
        );
        let out =
            jobshop(&from_json::<JobShopInput>(unlimited, Arg::Request("problem")).expect("input"))
                .expect("solved");
        assert_eq!(out.stop_reason, StopReason::IterationLimit);
        assert_eq!(out.generations, 3);
    }

    fn out_of_range(parameter: &str, min: f64, got: f64) -> serde_json::Value {
        json!({ "code": "parameter_out_of_range", "parameter": parameter,
                "min": min, "max": null, "got": got })
    }

    #[test]
    fn a_negative_count_is_refused_like_a_too_small_one() {
        for got in [-1, 0] {
            let err = schedule(json!({ "num_machines": got })).expect_err("below 1");
            assert_eq!(
                err.fields,
                out_of_range("config.num_machines", 1.0, got as f64)
            );
        }
        let err = schedule(json!({ "num_machines": -1 })).expect_err("negative");
        assert_eq!(err.message, "config.num_machines must be >= 1, got -1");

        for got in [-1, 1] {
            let err = jobshop_with(json!({ "ga_config": { "population_size": got } }))
                .expect_err("below 2");
            assert_eq!(
                err.fields,
                out_of_range("ga_config.population_size", 2.0, got as f64)
            );
        }
        for got in [-1, 0] {
            let err = jobshop_with(json!({ "ga_config": { "max_generations": got } }))
                .expect_err("below 1");
            assert_eq!(
                err.fields,
                out_of_range("ga_config.max_generations", 1.0, got as f64)
            );
        }
        // The operations name one machine, so at least 1: -1 and 0 alike.
        for got in [-1, 0] {
            let err = jobshop_with(json!({ "num_machines": got })).expect_err("below 1");
            assert_eq!(err.fields, out_of_range("num_machines", 1.0, got as f64));
        }
    }

    #[test]
    fn a_negative_seed_is_out_of_range() {
        let err = jobshop_with(json!({ "ga_config": { "seed": -1 } })).expect_err("negative");
        assert_eq!(err.fields, out_of_range("ga_config.seed", 0.0, -1.0));
        // The whole 64-bit range is a seed; past it is refused with its top.
        assert!(jobshop_with(json!({ "ga_config": { "seed": u64::MAX } })).is_ok());
        let err = whole_in::<u64>(
            "ga_config.seed",
            i128::from(u64::MAX) + 1,
            0,
            u64::MAX.into(),
        )
        .expect_err("past u64");
        assert_eq!(err.fields["max"], json!(u64::MAX as f64));
        assert_eq!(err.fields["min"], json!(0.0));
    }

    #[test]
    fn a_fractional_count_is_malformed_at_its_field() {
        let err = schedule(json!({ "num_machines": 2.5 })).expect_err("not whole");
        assert_eq!(
            err.fields,
            json!({ "code": "malformed_input", "parameter": "config.num_machines" })
        );
        assert!(
            err.message.contains("must be a whole number, got 2.5"),
            "{}",
            err.message
        );
        for (extra, parameter) in [
            (
                json!({ "ga_config": { "population_size": 2.5 } }),
                "ga_config.population_size",
            ),
            (
                json!({ "ga_config": { "max_generations": 0.5 } }),
                "ga_config.max_generations",
            ),
            (json!({ "ga_config": { "seed": 1.5 } }), "ga_config.seed"),
            (json!({ "num_machines": 1.5 }), "num_machines"),
        ] {
            let err = jobshop_with(extra).expect_err("not whole");
            assert_eq!(err.fields["code"], "malformed_input", "{parameter}");
            assert_eq!(err.fields["parameter"], parameter);
        }
    }

    #[test]
    fn a_whole_count_reads_as_itself() {
        let out = schedule(json!({ "num_machines": 2 })).expect("two machines");
        assert_eq!(out.machine_utilization.len(), 2);
        // `2.0` is the number 2 in JS.
        let out = schedule(json!({ "num_machines": 2.0 })).expect("two machines");
        assert_eq!(out.machine_utilization.len(), 2);
        // Omitted: one machine, and it is reported like any other.
        let out = schedule(json!({})).expect("default");
        assert_eq!(out.machine_utilization.len(), 1);

        let config: JobShopGaConfig = from_json(
            json!({ "population_size": 3, "max_generations": 1, "seed": 42 }),
            Arg::Part("ga_config"),
        )
        .expect("whole numbers");
        assert_eq!(
            validate_ga_config(&config).expect("accepted"),
            GaCounts {
                population_size: 3,
                max_generations: 1,
                local_search_steps: 60,
                seed: Some(42),
                time_limit_ms: None,
                stagnation_limit: 50,
            }
        );
        assert_eq!(
            validate_ga_config(&JobShopGaConfig::default()).expect("defaults"),
            GaCounts {
                population_size: 100,
                max_generations: 200,
                local_search_steps: 60,
                seed: None,
                time_limit_ms: None,
                stagnation_limit: 50,
            }
        );
        assert!(jobshop_with(json!({ "num_machines": 3, "ga_config": { "seed": null } })).is_ok());
    }

    #[test]
    fn a_count_that_is_not_a_number_stays_malformed() {
        for bad in [json!(null), json!("2"), json!(true)] {
            let err = schedule(json!({ "num_machines": bad })).expect_err("not a number");
            assert_eq!(err.fields["code"], "malformed_input", "{bad}");
            assert_eq!(err.fields["parameter"], "config.num_machines", "{bad}");
        }
    }
}

/// The closed string vocabularies of the wire types, as JSON Schema built from
/// the tables the binding parses and prints them from (the engine card's
/// schemas; tests only).
#[cfg(test)]
mod card_schema {
    use schemars::{Schema, SchemaGenerator};

    use crate::engine_card::string_enum;

    fn array_of(item: Schema) -> Schema {
        Schema::try_from(serde_json::json!({ "type": "array", "items": item.to_value() }))
            .expect("an object is a schema")
    }

    pub(super) fn rule(_: &mut SchemaGenerator) -> Schema {
        string_enum(super::RULES)
    }

    pub(super) fn rule_name(_: &mut SchemaGenerator) -> Schema {
        let names: Vec<String> = super::rule_catalog().into_iter().map(|r| r.name).collect();
        string_enum(names.iter().map(String::as_str))
    }

    pub(super) fn rule_settings(_: &mut SchemaGenerator) -> Schema {
        array_of(string_enum(super::RULE_SETTINGS))
    }

    pub(super) fn checkers(_: &mut SchemaGenerator) -> Schema {
        array_of(string_enum(super::CHECKERS))
    }

    pub(super) fn crossover(_: &mut SchemaGenerator) -> Schema {
        string_enum(super::CROSSOVERS.iter().map(|(n, _)| *n))
    }

    pub(super) fn mutation(_: &mut SchemaGenerator) -> Schema {
        string_enum(super::MUTATIONS.iter().map(|(n, _)| *n))
    }

    pub(super) fn stop_reason(_: &mut SchemaGenerator) -> Schema {
        string_enum(super::StopReason::ALL.iter().map(|r| r.name()))
    }
}

#[cfg(test)]
mod engine_card_tests {
    //! The engine card's operations are this binding's exports, and the
    //! schemas it points at are generated from the types they read and return.

    use super::*;
    use crate::engine_card::{arg, optional, Schemas};

    fn schemas() -> Schemas {
        let s = Schemas::new();
        s.op(
            "run_schedule",
            vec![arg("input", s.of::<ScheduleInput>())],
            s.of::<ScheduleOutput>(),
        );
        s.op(
            "solve_jobshop",
            vec![arg("problem", s.of::<JobShopInput>())],
            s.of::<JobShopOutput>(),
        );
        s.op(
            "check_jobshop",
            vec![arg("input", s.of::<JobShopCheckInput>())],
            s.of::<JobShopCheckOutput>(),
        );
        s.op(
            "schedule_tasks",
            vec![arg("input", s.of::<tasks::TasksInput>())],
            s.of::<tasks::TasksOutput>(),
        );
        s.op(
            "check_tasks",
            vec![arg("input", s.of::<tasks::TasksCheckInput>())],
            s.of::<tasks::TasksCheckOutput>(),
        );
        s.op("available_rules", vec![], s.of::<Vec<RuleInfo>>());
        s.op(
            "search_schedule",
            vec![
                arg("input", s.of::<ScheduleInput>()),
                optional("search", s.of::<Option<SearchConfig>>()),
            ],
            s.of::<SearchOutput>(),
        );
        s
    }

    #[test]
    fn the_schemas_are_generated_from_the_binding_types() {
        schemas().check("u-schedule WebAssembly operations");
    }

    #[test]
    fn every_export_is_a_card_operation_with_its_arguments() {
        let s = schemas();
        s.check_exports(include_str!("wasm.rs"));
        s.check_card();
    }

    /// The crate reads no clock and draws no unseeded random number itself;
    /// the job-shop search's draw of a seed when none is given is in
    /// u-metaheur's runner, which the card declares on `solve_jobshop`.
    #[test]
    fn the_crate_reads_no_clock_and_no_unseeded_randomness() {
        assert_eq!(
            crate::engine_card::clock_and_entropy_uses(),
            Vec::<(String, &str)>::new()
        );
    }

    /// The same request gives the same answer: a dispatching rule has no
    /// randomness, and the job-shop search given a seed repeats its run.
    #[test]
    fn the_same_request_gives_the_same_answer() {
        let jobs: ScheduleInput = serde_json::from_value(serde_json::json!({
            "jobs": [
                { "id": "a", "processing_time": 3.0, "due_date": 4.0 },
                { "id": "b", "processing_time": 1.0, "due_date": 9.0 },
                { "id": "c", "processing_time": 2.0, "due_date": 2.0 }
            ],
            "config": { "rule": "ATC", "num_machines": 2 }
        }))
        .expect("a valid request");
        let schedule =
            || serde_json::to_value(schedule_jobs(&jobs).expect("schedules")).expect("serializes");
        assert_eq!(schedule(), schedule());

        let problem: JobShopInput = serde_json::from_value(serde_json::json!({
            "jobs": [
                { "id": "j1", "operations": [
                    { "machine": "m1", "processing_time": 3.0 },
                    { "machine": "m2", "processing_time": 2.0 } ] },
                { "id": "j2", "operations": [
                    { "machine": "m2", "processing_time": 2.0 },
                    { "machine": "m1", "processing_time": 4.0 } ] },
                { "id": "j3", "operations": [
                    { "machine": "m1", "processing_time": 1.0 },
                    { "machine": "m2", "processing_time": 3.0 } ] }
            ],
            "ga_config": { "population_size": 12, "max_generations": 15, "seed": 7 }
        }))
        .expect("a valid problem");
        let solve =
            || serde_json::to_value(jobshop(&problem).expect("solves")).expect("serializes");
        assert_eq!(solve(), solve());

        let seeded = SearchConfig {
            population_size: 8,
            max_generations: 10,
            seed: Some(3),
            ..SearchConfig::default()
        };
        let search = || {
            serde_json::to_value(search_jobs(&jobs, &seeded).expect("searches"))
                .expect("serializes")
        };
        assert_eq!(search(), search());
    }
}

#[cfg(test)]
mod search_tests {
    //! `search_schedule` searches the order `run_schedule` dispatches in.

    use super::*;

    fn jobs() -> ScheduleInput {
        serde_json::from_value(serde_json::json!({
            "jobs": [
                { "id": "long", "processing_time": 10.0, "due_date": 30.0 },
                { "id": "mid", "processing_time": 6.0, "due_date": 8.0 },
                { "id": "urgent", "processing_time": 1.0, "due_date": 1.0 },
                { "id": "late", "processing_time": 4.0, "due_date": 40.0 }
            ],
            "config": { "rule": "FCFS" }
        }))
        .expect("a valid request")
    }

    fn seeded(tardiness_weight: f64) -> SearchConfig {
        SearchConfig {
            population_size: 12,
            max_generations: 20,
            seed: Some(5),
            tardiness_weight,
            ..SearchConfig::default()
        }
    }

    /// The answer is never worse than the rule alone, and the rule's own
    /// schedule is what `run_schedule` gives.
    #[test]
    fn the_search_is_never_worse_than_the_rule() {
        let input = jobs();
        let rule = schedule_jobs(&input).expect("dispatches");
        let found = search_jobs(&input, &seeded(1.0)).expect("searches");
        assert_eq!(found.dispatching_cost, rule.total_tardiness);
        assert!(found.cost <= found.dispatching_cost);
        // FCFS runs the urgent job third; the search finds an order with less
        // tardiness.
        assert!(found.cost < found.dispatching_cost, "{found:?}");
        assert_eq!(found.result.total_tardiness, found.cost);
        assert!(found.generations > 0);
    }

    #[test]
    fn search_settings_are_checked() {
        let input = jobs();
        let refused = |search: SearchConfig| search_jobs(&input, &search).expect_err("refused");
        let e = refused(SearchConfig {
            tardiness_weight: 1.5,
            ..SearchConfig::default()
        });
        assert_eq!(e.fields["code"], "parameter_out_of_range");
        assert_eq!(e.fields["parameter"], "search.tardiness_weight");
        let e = refused(SearchConfig {
            population_size: 2,
            ..SearchConfig::default()
        });
        assert_eq!(e.fields["parameter"], "search.population_size");
        assert_eq!(e.fields["min"], 3.0);
        let e = refused(SearchConfig {
            time_limit_ms: Some(0),
            ..SearchConfig::default()
        });
        assert_eq!(e.fields["parameter"], "search.time_limit_ms");
        let e = refused(SearchConfig {
            stagnation_limit: -1,
            ..SearchConfig::default()
        });
        assert_eq!(e.fields["parameter"], "search.stagnation_limit");
        assert_eq!(e.fields["min"], 0.0);
    }

    /// `stagnation_limit` 0 never stops the search for a stall: it runs to
    /// its generation budget; a small limit stops it on the stall.
    #[test]
    fn a_stagnation_limit_of_zero_runs_to_the_generation_budget() {
        let input = jobs();
        let stop = |stagnation_limit: i128| {
            let out = search_jobs(
                &input,
                &SearchConfig {
                    max_generations: 60,
                    stagnation_limit,
                    seed: Some(5),
                    ..SearchConfig::default()
                },
            )
            .expect("searched");
            serde_json::to_value(&out).expect("serialize")["stop_reason"].clone()
        };
        assert_eq!(stop(0), "iteration_limit");
        assert_eq!(stop(2), "no_improvement");
    }

    /// One job leaves nothing to search: the rule's schedule, no generations.
    #[test]
    fn a_single_job_is_not_searched() {
        let input: ScheduleInput = serde_json::from_value(serde_json::json!({
            "jobs": [{ "id": "only", "processing_time": 2.0 }]
        }))
        .expect("a valid request");
        let found = search_jobs(&input, &SearchConfig::default()).expect("searches");
        assert_eq!(found.generations, 0);
        assert_eq!(found.stop_reason, StopReason::Completed);
        assert_eq!(found.cost, 2.0);
    }

    #[test]
    fn an_unknown_search_setting_is_refused() {
        let e = serde_json::from_value::<SearchConfig>(serde_json::json!({ "generations": 5 }))
            .expect_err("unknown key");
        assert!(e.to_string().contains("generations"), "{e}");
    }
}

/// The schedules `run_schedule` and `solve_jobshop` return, held against what
/// scheduling theory defines: a dispatched schedule is feasible and its
/// figures are the ones its entries add up to; on one machine the classic
/// rules are optimal for their objective (Smith 1956, Jackson 1955), found by
/// trying every order; a job shop's makespan is never below the best of all
/// semi-active schedules and the search reaches it on small instances; and the
/// unit of time does not change a schedule.
#[cfg(test)]
mod schedule_oracle_tests {
    use super::*;
    use serde_json::json;

    const RULES: [&str; 13] = [
        "SPT", "LPT", "EDD", "FCFS", "CR", "WSPT", "MST", "S/RO", "SRO", "ATC", "LWKR", "MWKR",
        "PRIORITY",
    ];

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    fn rng(seed: u64) -> Rng {
        Rng(seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407)
            | 1)
    }

    /// `n` jobs with generic (tie-free) times on the millisecond grid the
    /// engine schedules in (it rounds every time to a whole millisecond),
    /// scaled by `unit`.
    fn jobs(n: usize, seed: u64, releases: bool, unit: f64) -> Vec<serde_json::Value> {
        let mut r = rng(seed);
        let ms = |x: f64| (x * 1000.0).round() / 1000.0;
        (0..n)
            .map(|i| {
                let p = ms(1.0 + 9.0 * r.next());
                let release = if releases { ms(6.0 * r.next()) } else { 0.0 };
                let due = ms(release + p + 12.0 * r.next());
                json!({
                    "id": format!("J{i}"),
                    "processing_time": p * unit,
                    "due_date": due * unit,
                    "release_time": release * unit,
                    "weight": 0.5 + 3.0 * r.next(),
                    "priority": (r.next() * 5.0) as i32,
                })
            })
            .collect()
    }

    fn dispatch(jobs: &[serde_json::Value], rule: &str, machines: i64) -> ScheduleOutput {
        schedule_jobs(
            &serde_json::from_value(json!({
                "jobs": jobs,
                "config": { "rule": rule, "num_machines": machines },
            }))
            .expect("request"),
        )
        .unwrap_or_else(|e| panic!("{rule}: {}", e.fields))
    }

    fn field(job: &serde_json::Value, name: &str) -> f64 {
        job[name].as_f64().expect("number")
    }

    fn by_id<'a>(jobs: &'a [serde_json::Value], id: &str) -> &'a serde_json::Value {
        jobs.iter().find(|j| j["id"] == id).expect("job")
    }

    /// Every figure of a dispatched schedule recomputed from its entries.
    fn assert_feasible(
        jobs: &[serde_json::Value],
        out: &ScheduleOutput,
        machines: usize,
        what: &str,
    ) {
        let mut ids: Vec<&str> = out.schedule.iter().map(|j| j.id.as_str()).collect();
        ids.sort_unstable();
        let mut want: Vec<&str> = jobs.iter().map(|j| j["id"].as_str().expect("id")).collect();
        want.sort_unstable();
        assert_eq!(ids, want, "{what}: every job once");
        let eps = 1e-9;
        let mut busy = vec![0.0; machines];
        let (mut makespan, mut tardiness) = (0.0_f64, 0.0);
        for e in &out.schedule {
            let j = by_id(jobs, &e.id);
            assert!(e.machine < machines, "{what}: machine {}", e.machine);
            assert!(
                e.start >= field(j, "release_time") - eps,
                "{what}: {} early",
                e.id
            );
            let p = field(j, "processing_time");
            assert!(
                (e.end - e.start - p).abs() <= eps * p.max(1.0),
                "{what}: {} duration",
                e.id
            );
            let late = (e.end - field(j, "due_date")).max(0.0);
            assert!(
                (e.tardiness - late).abs() <= eps * late.max(1.0),
                "{what}: {} tardiness",
                e.id
            );
            busy[e.machine] += p;
            makespan = makespan.max(e.end);
            tardiness += late;
        }
        for a in &out.schedule {
            for b in &out.schedule {
                if a.id < b.id && a.machine == b.machine {
                    assert!(
                        a.end <= b.start + eps || b.end <= a.start + eps,
                        "{what}: {} and {} overlap on machine {}",
                        a.id,
                        b.id,
                        a.machine
                    );
                }
            }
        }
        assert!(
            (out.makespan - makespan).abs() <= eps * makespan.max(1.0),
            "{what}: makespan"
        );
        assert!(
            (out.total_tardiness - tardiness).abs() <= 1e-8 * tardiness.max(1.0),
            "{what}: tardiness"
        );
        assert_eq!(
            out.machine_utilization.len(),
            machines,
            "{what}: one entry per machine"
        );
        for u in &out.machine_utilization {
            assert!(
                (u.busy_time - busy[u.machine]).abs() <= 1e-8 * busy[u.machine].max(1.0),
                "{what}: busy"
            );
            let share = if makespan > 0.0 {
                busy[u.machine] / makespan
            } else {
                0.0
            };
            assert!((u.utilization - share).abs() <= 1e-8, "{what}: utilization");
        }
    }

    #[test]
    fn every_rule_returns_a_feasible_schedule_with_true_figures() {
        for rule in RULES {
            for machines in [1_i64, 2, 3] {
                for seed in 0..3 {
                    let js = jobs(8, seed, seed % 2 == 0, 1.0);
                    let out = dispatch(&js, rule, machines);
                    assert_feasible(
                        &js,
                        &out,
                        machines as usize,
                        &format!("{rule} m={machines} seed={seed}"),
                    );
                }
            }
        }
    }

    /// All orders of `0..n`.
    fn permutations(n: usize) -> Vec<Vec<usize>> {
        fn go(cur: &mut Vec<usize>, left: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
            if left.is_empty() {
                out.push(cur.clone());
                return;
            }
            for i in 0..left.len() {
                let v = left.remove(i);
                cur.push(v);
                go(cur, left, out);
                cur.pop();
                left.insert(i, v);
            }
        }
        let mut out = Vec::new();
        go(&mut Vec::new(), &mut (0..n).collect(), &mut out);
        out
    }

    /// Smith (1956): SPT minimises total completion time, WSPT total weighted
    /// completion time; Jackson (1955): EDD minimises maximum lateness -- on
    /// one machine with every job ready at 0, against every order.
    #[test]
    fn on_one_machine_the_classic_rules_are_optimal_for_their_objective() {
        let n = 6;
        for seed in 0..5 {
            let js = jobs(n, seed, false, 1.0);
            let p: Vec<f64> = js.iter().map(|j| field(j, "processing_time")).collect();
            let w: Vec<f64> = js.iter().map(|j| field(j, "weight")).collect();
            let d: Vec<f64> = js.iter().map(|j| field(j, "due_date")).collect();
            let (mut sum_c, mut sum_wc, mut max_l) = (f64::INFINITY, f64::INFINITY, f64::INFINITY);
            for order in permutations(n) {
                let (mut t, mut c, mut wc, mut l) = (0.0, 0.0, 0.0, f64::NEG_INFINITY);
                for &j in &order {
                    t += p[j];
                    c += t;
                    wc += w[j] * t;
                    l = l.max(t - d[j]);
                }
                sum_c = sum_c.min(c);
                sum_wc = sum_wc.min(wc);
                max_l = max_l.min(l);
            }
            let ends = |rule: &str| dispatch(&js, rule, 1).schedule;
            let rel = |a: f64, b: f64| (a - b).abs() <= 1e-9 * b.abs().max(1.0);
            let spt: f64 = ends("SPT").iter().map(|e| e.end).sum();
            assert!(rel(spt, sum_c), "SPT seed {seed}: {spt} vs {sum_c}");
            let wspt: f64 = ends("WSPT")
                .iter()
                .map(|e| field(by_id(&js, &e.id), "weight") * e.end)
                .sum();
            assert!(rel(wspt, sum_wc), "WSPT seed {seed}: {wspt} vs {sum_wc}");
            let edd = ends("EDD")
                .iter()
                .map(|e| e.end - field(by_id(&js, &e.id), "due_date"))
                .fold(f64::NEG_INFINITY, f64::max);
            assert!(rel(edd, max_l), "EDD seed {seed}: {edd} vs {max_l}");
        }
    }

    /// The same shop in other units of time is the same schedule: every rule
    /// puts the jobs in the same order on the same machines, the times scaled.
    /// (Scaled up only: a time below a millisecond is rounded, as documented.)
    #[test]
    fn the_unit_of_time_does_not_change_a_schedule() {
        for rule in RULES {
            for machines in [1_i64, 2] {
                for seed in 0..3 {
                    let base = dispatch(&jobs(9, seed, true, 1.0), rule, machines);
                    for unit in [10.0, 1e3, 1e5] {
                        let out = dispatch(&jobs(9, seed, true, unit), rule, machines);
                        for (a, b) in base.schedule.iter().zip(&out.schedule) {
                            assert_eq!(
                                (a.id.as_str(), a.machine),
                                (b.id.as_str(), b.machine),
                                "{rule} m={machines} seed={seed} unit={unit}"
                            );
                            assert!(
                                (b.start - a.start * unit).abs()
                                    <= 1e-9 * (a.start * unit).abs().max(unit)
                            );
                        }
                    }
                }
            }
        }
    }
    /// Times that add up past what the engine's 64-bit milliseconds hold are
    /// refused with a structured error on every operation that takes them --
    /// not summed into an overflow (a panic in a debug build, a wrapped
    /// negative time in one without overflow checks) -- and the largest span
    /// the engine accepts is scheduled exactly.
    #[test]
    fn times_that_overflow_the_engine_are_refused_not_summed() {
        let refused = |e: WireError, what: &str| {
            assert_eq!(
                e.fields["code"], "parameter_out_of_range",
                "{what}: {}",
                e.fields
            );
            assert_eq!(e.fields["parameter"], "total_time", "{what}");
            assert_eq!(e.fields["max"], MAX_SPAN_S, "{what}");
        };
        let shop = |p: f64| {
            json!({
                "jobs": [
                    { "id": "a", "operations": [{ "machine": "M1", "processing_time": p }, { "machine": "M2", "processing_time": 1.0 }] },
                    { "id": "b", "operations": [{ "machine": "M1", "processing_time": p }] },
                ],
                "transport_times": [{ "from": "M1", "to": "M2", "time": p }],
                "ga_config": { "seed": 1, "population_size": 4, "max_generations": 2 },
            })
        };
        for p in [1.2e15, 5e15, 1e16, 1e18, 1e300] {
            let js = vec![
                json!({"id": "a", "processing_time": p}),
                json!({"id": "b", "processing_time": p}),
            ];
            let input: ScheduleInput =
                serde_json::from_value(json!({ "jobs": js })).expect("request");
            refused(
                schedule_jobs(&input).expect_err("run_schedule"),
                "run_schedule",
            );
            refused(
                search_jobs(&input, &SearchConfig::default()).expect_err("search_schedule"),
                "search_schedule",
            );
            let problem: JobShopInput = serde_json::from_value(shop(p)).expect("request");
            refused(
                jobshop(&problem).expect_err("solve_jobshop"),
                "solve_jobshop",
            );
            let check: JobShopCheckInput = serde_json::from_value(json!({
                "problem": shop(p), "solution": { "schedule": [] },
            }))
            .expect("request");
            refused(
                check_jobshop_input(&check).expect_err("check_jobshop"),
                "check_jobshop",
            );
        }
        // Up to the bound the schedule is exact: two jobs of 1.1e15 s.
        let js = vec![
            json!({"id": "a", "processing_time": 1.1e15}),
            json!({"id": "b", "processing_time": 1.1e15}),
        ];
        let ok = dispatch(&js, "SPT", 1);
        assert_eq!(ok.makespan, 2.2e15);
        assert_eq!(ok.schedule[1].start, 1.1e15);
    }

    /// The search keeps its promise on random shops: the schedule is feasible,
    /// its cost is the cost its entries add up to, `dispatching_cost` is the
    /// rule's own schedule's, and the search is never above it.
    #[test]
    fn the_search_is_feasible_never_above_the_rule_and_reports_true_costs() {
        for (rule, machines, weight) in [
            ("FCFS", 1_i64, 0.0),
            ("SPT", 2, 0.5),
            ("EDD", 3, 1.0),
            ("LPT", 2, 0.0),
        ] {
            for seed in 0..3u64 {
                let js = jobs(8, seed + 20, true, 1.0);
                let out = search_jobs(
                    &serde_json::from_value(json!({
                        "jobs": js,
                        "config": { "rule": rule, "num_machines": machines },
                    }))
                    .expect("request"),
                    &serde_json::from_value(json!({
                        "seed": seed, "population_size": 12, "max_generations": 25,
                        "tardiness_weight": weight,
                    }))
                    .expect("search"),
                )
                .expect("search");
                let what = format!("{rule} m={machines} w={weight} seed={seed}");
                assert_feasible(&js, &out.result, machines as usize, &what);
                let cost =
                    |o: &ScheduleOutput| (1.0 - weight) * o.makespan + weight * o.total_tardiness;
                let rule_cost = cost(&dispatch(&js, rule, machines));
                assert!(
                    (out.cost - cost(&out.result)).abs() <= 1e-8 * out.cost.max(1.0),
                    "{what}: cost"
                );
                assert!(
                    (out.dispatching_cost - rule_cost).abs() <= 1e-8 * rule_cost.max(1.0),
                    "{what}: dispatching_cost"
                );
                assert!(
                    out.cost <= out.dispatching_cost + 1e-9,
                    "{what}: {} above the rule's {}",
                    out.cost,
                    out.dispatching_cost
                );
            }
        }
    }
}

/// `solve_jobshop` against the definition of the job-shop makespan: the best of
/// every semi-active schedule (every order of the operations that keeps each
/// job's own order), found by trying them all on instances small enough.
#[cfg(test)]
mod jobshop_oracle_tests {
    use super::*;
    use serde_json::json;

    /// `jobs` jobs of `steps` operations each, one per machine in a random
    /// order, whole-second times from 1 to 9 scaled by `unit`.
    fn shop(jobs: usize, steps: usize, seed: u64, unit: f64) -> Vec<Vec<(usize, f64)>> {
        let mut state = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407)
            | 1;
        let mut next = move |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as usize % n
        };
        (0..jobs)
            .map(|_| {
                let mut machines: Vec<usize> = (0..steps).collect();
                for i in (1..steps).rev() {
                    machines.swap(i, next(i + 1));
                }
                machines
                    .into_iter()
                    .map(|m| (m, (1 + next(9)) as f64 * unit))
                    .collect()
            })
            .collect()
    }

    fn request(shop: &[Vec<(usize, f64)>], seed: u64) -> serde_json::Value {
        json!({
            "jobs": shop.iter().enumerate().map(|(j, ops)| json!({
                "id": format!("J{j}"),
                "operations": ops.iter().map(|(m, p)| json!({
                    "machine": format!("M{m}"),
                    "processing_time": p,
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "ga_config": { "seed": seed, "population_size": 40, "max_generations": 60 },
        })
    }

    /// The best makespan over every order of the operations (a sequence of job
    /// numbers, each appearing once per operation of the job).
    fn optimum(shop: &[Vec<(usize, f64)>]) -> f64 {
        fn go(
            shop: &[Vec<(usize, f64)>],
            next: &mut Vec<usize>,
            job_ready: &mut Vec<f64>,
            machine_ready: &mut Vec<f64>,
            left: usize,
            best: &mut f64,
        ) {
            if left == 0 {
                *best = best.min(job_ready.iter().cloned().fold(0.0, f64::max));
                return;
            }
            for j in 0..shop.len() {
                if next[j] == shop[j].len() {
                    continue;
                }
                let (m, p) = shop[j][next[j]];
                let (old_job, old_machine) = (job_ready[j], machine_ready[m]);
                let end = old_job.max(old_machine) + p;
                job_ready[j] = end;
                machine_ready[m] = end;
                next[j] += 1;
                go(shop, next, job_ready, machine_ready, left - 1, best);
                next[j] -= 1;
                job_ready[j] = old_job;
                machine_ready[m] = old_machine;
            }
        }
        let machines = shop.iter().flatten().map(|(m, _)| m + 1).max().unwrap_or(0);
        let mut best = f64::INFINITY;
        go(
            shop,
            &mut vec![0; shop.len()],
            &mut vec![0.0; shop.len()],
            &mut vec![0.0; machines],
            shop.iter().map(Vec::len).sum(),
            &mut best,
        );
        best
    }

    /// The answer's own entries, checked against the problem without the
    /// crate's checker: each operation once, on its machine, for its time, in
    /// its job's order, no two at once on a machine, makespan = latest end.
    fn assert_feasible(shop: &[Vec<(usize, f64)>], out: &JobShopOutput, what: &str) {
        let eps = 1e-9;
        let mut latest = 0.0_f64;
        for (j, ops) in shop.iter().enumerate() {
            let mut previous_end = 0.0;
            for (k, (m, p)) in ops.iter().enumerate() {
                let entries: Vec<&JobShopAssignment> = out
                    .schedule
                    .iter()
                    .filter(|a| a.job_id == format!("J{j}") && a.operation == k + 1)
                    .collect();
                assert_eq!(entries.len(), 1, "{what}: J{j} step {} once", k + 1);
                let a = entries[0];
                assert_eq!(a.machine, format!("M{m}"), "{what}: machine");
                assert!((a.end - a.start - p).abs() <= eps, "{what}: duration");
                assert!(
                    a.start >= previous_end - eps,
                    "{what}: J{j} step {} before its predecessor",
                    k + 1
                );
                previous_end = a.end;
                latest = latest.max(a.end);
            }
        }
        for a in &out.schedule {
            for b in &out.schedule {
                if (&a.job_id, a.operation) < (&b.job_id, b.operation) && a.machine == b.machine {
                    assert!(
                        a.end <= b.start + eps || b.end <= a.start + eps,
                        "{what}: overlap on {}",
                        a.machine
                    );
                }
            }
        }
        assert!(
            (out.makespan - latest).abs() <= eps * latest.max(1.0),
            "{what}: makespan"
        );
    }

    #[test]
    fn the_search_reaches_the_best_of_all_semi_active_schedules() {
        for seed in 0..6 {
            let s = shop(3, 3, seed, 1.0);
            let best = optimum(&s);
            let input: JobShopInput = serde_json::from_value(request(&s, seed)).expect("request");
            let out = jobshop(&input).expect("solve");
            assert_feasible(&s, &out, &format!("seed {seed}"));
            assert!(
                out.makespan >= best - 1e-9,
                "seed {seed}: {} beats the optimum {best}",
                out.makespan
            );
            assert!(
                out.makespan <= best + 1e-9,
                "seed {seed}: makespan {} vs optimum {best}",
                out.makespan
            );
            let check: JobShopCheckInput = serde_json::from_value(json!({
                "problem": request(&s, seed),
                "solution": {
                    "schedule": out.schedule.iter().map(|a| json!({
                        "job_id": a.job_id, "operation": a.operation,
                        "machine": a.machine, "start": a.start, "end": a.end,
                    })).collect::<Vec<_>>(),
                    "makespan": out.makespan,
                },
            }))
            .expect("check request");
            let checked = check_jobshop_input(&check).expect("check");
            assert!(
                checked.feasible,
                "seed {seed}: the checker refuses the solver's own answer"
            );
        }
    }

    /// The same shop in seconds or in thousands of seconds has the same shape.
    #[test]
    fn the_unit_of_time_does_not_change_the_makespan_the_search_reaches() {
        for seed in 0..3 {
            for unit in [1e3, 1e5] {
                let s = shop(3, 3, seed + 10, unit);
                let out = jobshop(&serde_json::from_value(request(&s, seed)).expect("request"))
                    .expect("solve");
                assert_feasible(&s, &out, &format!("seed {seed} unit {unit}"));
                let best = optimum(&s);
                assert!(
                    (out.makespan - best).abs() <= 1e-9 * best,
                    "seed {seed} unit {unit}: makespan {} vs optimum {best}",
                    out.makespan
                );
            }
        }
    }
}
