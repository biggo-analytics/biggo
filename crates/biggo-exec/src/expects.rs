//! What a program asks of a table before it goes on. Each of these runs a query that finds what
//! is wrong with the table, and an error says what that is.

use std::sync::Arc;

use arrow::array::RecordBatch;
use biggo_plan::{Name, Plan, Scalar};

use crate::convert::scalar_at;
use crate::expr::shown_row;
use crate::{Error, Result, execute, optimize};

/// How many columns the note about a row shows.
const SHOWN: usize = 8;

/// The first row of `plan`, if it has one, and how many it has. With `one`, it counts no
/// further.
fn first_row(plan: &Arc<Plan>, one: bool) -> Result<Option<(RecordBatch, usize)>> {
    let mut found: Option<(RecordBatch, usize)> = None;
    for batch in execute(&optimize(plan))? {
        let batch = batch?;
        match &mut found {
            Some((_, rows)) => *rows += batch.num_rows(),
            None if batch.num_rows() > 0 => {
                found = Some((batch.slice(0, 1), batch.num_rows()));
                if one {
                    break;
                }
            }
            None => {}
        }
    }
    Ok(found)
}

/// Names for a message: "`a`, `b` and `c`".
fn listed(names: &[Arc<str>]) -> String {
    let quoted = |name: &Arc<str>| match Name(name).to_string() {
        name if name.starts_with('`') => name,
        name => format!("`{name}`"),
    };
    let names: Vec<String> = names.iter().map(quoted).collect();
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.concat(),
    }
}

/// Stops the program if `repeated`, the values that several rows of a table have, has any. Its
/// last column is the number of rows with the values of the others.
pub fn check_unique(repeated: &Arc<Plan>) -> Result<()> {
    let Some((first, values)) = first_row(repeated, false)? else {
        return Ok(());
    };
    let mut names: Vec<Arc<str>> = repeated.schema().names().cloned().collect();
    let rows = names.pop().and_then(|rows| first.column_by_name(&rows));
    let rows = match rows.map(|rows| scalar_at(rows, 0)).transpose()? {
        Some(Scalar::Int(rows)) => rows,
        _ => return Err(Error::new("internal error: no number of rows")),
    };
    let same = match names.len() {
        1..=SHOWN => format!("have the same {}", listed(&names)),
        _ => "are the same".to_string(),
    };
    let mut err = Error::new(format!("{rows} rows {same}"));
    names.truncate(SHOWN);
    err.notes
        .extend(shown_row(&names, &first).map(|row| row.replacen("in the row", "the rows", 1)));
    match values - 1 {
        0 => {}
        1 => err.notes.push("there is one more such value".into()),
        more => err.notes.push(format!("there are {more} more such values")),
    }
    Err(err)
}

/// Stops the program if a column of a table lacks a value. `counts` has one row: the number of
/// rows of the table and, for each column to look at, that of its values. `missing` has the rows
/// that lack one.
pub fn check_no_nulls(counts: &Arc<Plan>, missing: &Arc<Plan>) -> Result<()> {
    let names: Vec<Arc<str>> = counts.schema().names().cloned().collect();
    // No column that is to be looked at can hold a null.
    if names.len() < 2 {
        return Ok(());
    }
    let internal = || Error::new("internal error: no number of values");
    let (row, _) = first_row(counts, true)?.ok_or_else(internal)?;
    let mut numbers = Vec::with_capacity(names.len());
    for column in row.columns() {
        match scalar_at(column, 0)? {
            Scalar::Int(number) => numbers.push(number),
            _ => return Err(internal()),
        }
    }
    let rows = numbers[0];
    let mut nulls = names[1..].iter().zip(&numbers[1..]);
    let mut lacking = Vec::new();
    for (name, values) in nulls.by_ref().filter(|(_, values)| **values < rows) {
        let shown = listed(std::slice::from_ref(name));
        lacking.push(match lacking.is_empty() {
            true => format!("{shown} is null in {} of {rows} rows", rows - values),
            false => format!("{shown} in {}", rows - values),
        });
    }
    if lacking.is_empty() {
        return Ok(());
    }
    let mut err = Error::new(lacking.join(", "));
    if let Some((first, _)) = first_row(missing, true)? {
        let mut shown: Vec<Arc<str>> = missing.schema().names().cloned().collect();
        shown.truncate(SHOWN);
        err.notes
            .extend(shown_row(&shown, &first).map(|row| format!("first {row}")));
    }
    Err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_listed_as_a_program_writes_them() {
        let names = ["a".into(), "unit price".into(), "c".into()];
        assert_eq!(listed(&names[..1]), "`a`");
        assert_eq!(listed(&names), "`a`, `unit price` and `c`");
    }
}
