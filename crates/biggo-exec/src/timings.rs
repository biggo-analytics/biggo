//! How long each step of a query takes, and how many rows come out of it.
//!
//! The steps pull rows from one another, so the time of a step has that of the steps below it in
//! it. What is left without them is its own.

use std::cell::RefCell;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use arrow::array::RecordBatch;
use biggo_plan::Plan;

use crate::{BatchIter, Result};

/// A step of a query, in the order in which the plan lists them.
struct Step {
    text: String,
    depth: usize,
    /// The places of the steps that it takes its rows from, and how many of them it has started.
    inputs: Vec<usize>,
    started: AtomicUsize,
    rows: AtomicU64,
    /// Its time in nanoseconds, with that of its inputs.
    time: AtomicU64,
    /// Whether anything asked for its rows.
    ran: AtomicBool,
}

/// A query that is timed.
struct Query {
    steps: Vec<Step>,
    threads: usize,
    began: Instant,
}

impl Query {
    fn new(plan: &Plan) -> Query {
        fn list(plan: &Plan, depth: usize, steps: &mut Vec<Step>) -> usize {
            let place = steps.len();
            steps.push(Step {
                text: plan.step().to_string(),
                depth,
                inputs: Vec::new(),
                started: AtomicUsize::new(0),
                rows: AtomicU64::new(0),
                time: AtomicU64::new(0),
                ran: AtomicBool::new(false),
            });
            for input in plan.inputs() {
                let input = list(input, depth + 1, steps);
                steps[place].inputs.push(input);
            }
            place
        }
        let mut steps = Vec::new();
        list(plan, 0, &mut steps);
        Query {
            steps,
            threads: rayon::current_num_threads(),
            began: Instant::now(),
        }
    }

    /// The time of the step at `place` without that of its inputs.
    fn own_time(&self, place: usize) -> Duration {
        let step = &self.steps[place];
        let inputs = step.inputs.iter().map(|&input| &self.steps[input]);
        let inputs: u64 = inputs.map(|input| input.time.load(Relaxed)).sum();
        Duration::from_nanos(step.time.load(Relaxed).saturating_sub(inputs))
    }
}

/// The step of a query that a thread works for.
type Place = (Arc<Query>, usize);

thread_local! {
    /// The queries that began since this thread was asked to time them.
    static TIMED: RefCell<Option<Vec<Arc<Query>>>> = const { RefCell::new(None) };
    static AT: RefCell<Option<Place>> = const { RefCell::new(None) };
}

/// Work for one step, which ends when this is dropped.
struct Work<'p> {
    place: &'p Place,
    before: Option<Place>,
    began: Instant,
}

impl Work<'_> {
    fn on(place: &Place) -> Work<'_> {
        let before = AT.with_borrow_mut(|at| at.replace(place.clone()));
        Work {
            place,
            before,
            began: Instant::now(),
        }
    }
}

impl Drop for Work<'_> {
    fn drop(&mut self) {
        let (query, place) = self.place;
        let time = self.began.elapsed().as_nanos() as u64;
        query.steps[*place].time.fetch_add(time, Relaxed);
        AT.with_borrow_mut(|at| *at = self.before.take());
    }
}

struct Timed {
    rows: BatchIter,
    place: Place,
}

impl Iterator for Timed {
    type Item = Result<RecordBatch>;

    fn next(&mut self) -> Option<Self::Item> {
        let work = Work::on(&self.place);
        let batch = self.rows.next();
        if let Some(Ok(batch)) = &batch {
            let (query, place) = &self.place;
            let rows = batch.num_rows() as u64;
            query.steps[*place].rows.fetch_add(rows, Relaxed);
        }
        drop(work);
        batch
    }
}

/// Starts a step of a query with `start`, and times it if this thread was asked to.
pub(crate) fn step(plan: &Plan, start: impl FnOnce() -> Result<BatchIter>) -> Result<BatchIter> {
    let at = AT.with_borrow(Option::clone);
    let place = match at {
        // The inputs of a step are started in the order in which the plan has them.
        Some((query, parent)) => {
            let step = &query.steps[parent];
            let input = step.inputs.get(step.started.fetch_add(1, Relaxed));
            input.map(|&input| (query.clone(), input))
        }
        None => TIMED.with_borrow_mut(|timed| {
            let query = Arc::new(Query::new(plan));
            timed.as_mut()?.push(query.clone());
            Some((query, 0))
        }),
    };
    let Some(place) = place else {
        return start();
    };
    place.0.steps[place.1].ran.store(true, Relaxed);
    let work = Work::on(&place);
    let rows = start();
    drop(work);
    Ok(Box::new(Timed { rows: rows?, place }))
}

/// Does `run`, and says how long the queries took that it ran on this thread.
pub fn timed<T>(run: impl FnOnce() -> T) -> (T, Vec<Timings>) {
    let before = TIMED.with_borrow_mut(|timed| timed.replace(Vec::new()));
    let result = run();
    let queries = TIMED.with_borrow_mut(|timed| std::mem::replace(timed, before));
    let queries = queries.unwrap_or_default();
    // What was done with the rows of a query lasts until the next one begins.
    let ends = queries.iter().skip(1).map(|query| query.began);
    let ends: Vec<Instant> = ends.chain([Instant::now()]).collect();
    let timings = queries.into_iter().zip(ends).map(|(query, end)| Timings {
        total: end - query.began,
        query,
    });
    (result, timings.collect())
}

/// How long a query took, step by step.
pub struct Timings {
    query: Arc<Query>,
    total: Duration,
}

/// A number with commas between its thousands.
fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (place, digit) in digits.chars().enumerate() {
        if place > 0 && (digits.len() - place).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// A time in milliseconds.
fn millis(time: Duration) -> String {
    let tenths = (time.as_secs_f64() * 10_000.0).round() as u64;
    format!("{}.{} ms", grouped(tenths / 10), tenths % 10)
}

/// Writes the steps as `Plan` does, with the rows and the time of each before it. What was done
/// with the rows is a step too, so that the times add up to the whole.
impl fmt::Display for Timings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let query = &self.query;
        let steps = Duration::from_nanos(query.steps[0].time.load(Relaxed));
        let output = self.total.saturating_sub(steps);
        let mut lines = vec![(String::new(), millis(output), 0, "Output")];
        for (place, step) in query.steps.iter().enumerate() {
            let (rows, time) = match step.ran.load(Relaxed) {
                false => ("not run".to_string(), String::new()),
                true => (
                    grouped(step.rows.load(Relaxed)),
                    millis(query.own_time(place)),
                ),
            };
            lines.push((rows, time, step.depth + 1, &step.text));
        }
        let width = |text: fn(&(String, String, usize, &str)) -> usize, least: usize| {
            lines.iter().map(text).max().unwrap_or(0).max(least)
        };
        let rows = width(|line| line.0.len(), "rows".len());
        let times = width(|line| line.1.len(), "time".len());
        let threads = match query.threads {
            1 => "1 thread".to_string(),
            count => format!("{count} threads"),
        };
        writeln!(f, "ran in {} on {threads}:", millis(self.total))?;
        writeln!(f, "  {:>rows$}  {:>times$}", "rows", "time")?;
        for (count, time, depth, text) in &lines {
            let indent = depth * 2;
            writeln!(f, "  {count:>rows$}  {time:>times$}  {:indent$}{text}", "")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_times_are_written_for_people() {
        let shown = [0, 7, 999, 1000, 12_345, 1_234_567].map(grouped);
        assert_eq!(shown, ["0", "7", "999", "1,000", "12,345", "1,234,567"]);
        let shown = [0, 49, 50, 1_250, 61_000_000].map(|micros| {
            let time = Duration::from_micros(micros);
            millis(time)
        });
        assert_eq!(
            shown,
            ["0.0 ms", "0.0 ms", "0.1 ms", "1.3 ms", "61,000.0 ms"]
        );
    }
}
