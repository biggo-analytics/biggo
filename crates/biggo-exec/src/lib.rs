//! Runs query plans on Arrow record batches: column vectors, vectorized expressions, and the
//! operators of the plan.

mod aggregate;
mod columns;
mod compare;
mod connect;
mod convert;
mod csv;
mod cuts;
mod database;
mod dates;
mod draft;
mod excel;
mod expects;
mod expr;
mod fields;
pub mod gpu;
mod guard;
mod held;
mod histogram;
pub mod infer;
mod join;
mod json;
mod json_get;
mod keys;
mod lookups;
mod mapped;
mod markup;
mod math;
mod ops;
mod outline;
mod packed;
mod partition;
mod parts;
mod print;
mod replay;
mod report;
mod row_groups;
mod rows;
mod scan;
mod shared;
mod spill;
mod stdin;
mod stop;
mod text;
mod timings;
mod wanted;
mod window;
mod workbook;
mod write;
mod written;

pub use compare::{Difference, difference};
pub use database::write_server;
pub use draft::{Target, remove_unfinished, write_file};
pub use excel::write_excel;
pub use expects::{check_no_nulls, check_unique};
pub use histogram::histogram;
pub use print::format_table;
pub use report::{to_html, to_markdown, write_html, write_markdown};
pub use scan::{list_files, read_text};
pub use stdin::take_stdin;
pub use stop::{go_on, stop, stopped};
pub use timings::{Timings, enable_profile, timed};
pub use write::{
    Unwritten, add_csv, add_json, csv_to, json_to, text_to, write_csv, write_json, write_text,
};

use std::fmt;
use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use arrow::array::{RecordBatch, RecordBatchOptions};
use arrow::datatypes::Schema as ArrowSchema;
use arrow::error::ArrowError;
use biggo_plan::{
    AggCall, AggFn, ColType, DataType, Expr, ExprKind, Field, Memory, Origin, Plan, Scalar,
    ScalarFn, Schema, describe_schema,
};
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::errors::ParquetError;
use parquet::file::properties::WriterProperties;

use crate::draft::Draft;

/// An error that stops a query.
#[derive(Clone, Debug, PartialEq)]
pub struct Error {
    pub message: String,
    /// The part of the program that asks for what cannot be done, where one is to blame.
    pub origin: Origin,
    /// What else helps to find the cause, such as the row.
    pub notes: Vec<String>,
    /// Whether it is about many rows together, so that no one of them is to blame.
    pub(crate) of_many: bool,
}

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            origin: Origin::default(),
            notes: Vec::new(),
            of_many: false,
        }
    }

    /// The texts of a column are held in one piece for each batch of rows, up to 2 GB.
    pub(crate) fn too_much_text() -> Self {
        let message = format!(
            "the texts of a column take more than 2 GB in a few rows ({} at most), which is too \
             much to hold together",
            scan::BATCH_ROWS
        );
        Self {
            of_many: true,
            ..Self::new(message)
        }
    }

    /// Lays the error to what is written at `origin`, unless something inside it is to blame.
    pub(crate) fn at(self, origin: Origin) -> Self {
        match self.origin.span {
            Some(_) => self,
            None => Self { origin, ..self },
        }
    }
}

/// Stack for each of the threads that work on the rows of a query. They recurse along the
/// nesting of an expression, and a sum of many terms or a `match` with many arms nests deeply.
/// Only what is used takes memory.
const WORKER_STACK: usize = 64 << 20;

/// Sets up the threads that queries run on: as many as `threads` says, or else as the variable
/// `RAYON_NUM_THREADS`, or else one for each core. It does nothing after the first time, or when
/// the program that uses this library has set up its own.
pub fn start_workers(threads: Option<usize>) {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        let workers = rayon::ThreadPoolBuilder::new().stack_size(WORKER_STACK);
        let _ = workers.num_threads(threads.unwrap_or(0)).build_global();
    });
}

/// Opens a file to read. `shown` is its name in messages. That there is no such file is
/// said in the same words on every system, and not in those of the system.
pub(crate) fn open(path: &Path, shown: &str) -> Result<File> {
    File::open(path).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => no_such_file(path, shown),
        _ => Error::new(format!("cannot open {shown}: {err}")),
    })
}

pub(crate) fn no_such_file(path: &Path, shown: &str) -> Error {
    let place = looked_in(path, shown);
    Error::new(format!("cannot open {shown}: there is no such file{place}"))
}

/// Where a file was looked for, unless `shown`, its name in messages, says so already. The
/// paths in a program start at the folder of the program, wherever it is run from.
pub(crate) fn looked_in(path: &Path, shown: &str) -> String {
    let path = biggo_plan::shown_path(path);
    match path
        .strip_suffix(shown)
        .map(|path| path.trim_end_matches('/'))
    {
        None | Some("") => String::new(),
        Some(folder) => format!(" in `{folder}`, the folder of the program"),
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<ArrowError> for Error {
    fn from(err: ArrowError) -> Self {
        match err {
            ArrowError::DivideByZero => Error::new("division by zero"),
            ArrowError::ArithmeticOverflow(_) => Error::new("integer overflow"),
            ArrowError::ComputeError(message) => Error::new(message),
            ArrowError::OffsetOverflowError(_) => Error::too_much_text(),
            other => Error::new(other.to_string()),
        }
    }
}

impl From<ParquetError> for Error {
    fn from(err: ParquetError) -> Self {
        Error::new(err.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// The values of work that was done on several cores at once, or the error of the first part
/// that failed. A parallel `collect` into a `Result` would give whichever error came first in
/// time, so that a program could stop with another message on every run.
fn in_order<T>(parts: Vec<Result<T>>) -> Result<Vec<T>> {
    parts.into_iter().collect()
}

/// The output of an operator, a batch at a time.
pub type BatchIter = Box<dyn Iterator<Item = Result<RecordBatch>> + Send>;

/// Starts running `plan` as it is. Rows are produced as they are pulled, so a consumer that
/// stops early saves the work for the rest; sorts, joins, and aggregations do their work
/// before the first row.
pub fn execute(plan: &Plan) -> Result<BatchIter> {
    run(plan, &replay::Cache::new(plan))
}

fn run(plan: &Plan, cache: &Arc<replay::Cache>) -> Result<BatchIter> {
    timings::step(plan, || start(plan, cache))
}

fn start(plan: &Plan, cache: &Arc<replay::Cache>) -> Result<BatchIter> {
    Ok(match plan {
        Plan::Scan(scan) => cache.read(scan)?,
        Plan::Memory(memory) => {
            let batches = memory.data.downcast_ref::<Vec<RecordBatch>>();
            let batches =
                batches.ok_or_else(|| Error::new("internal error: foreign table data"))?;
            Box::new(batches.clone().into_iter().flat_map(ops::slices))
        }
        Plan::Filter { input, predicate } => {
            let rows = match &**input {
                Plan::Window { .. } => {
                    timings::step(input, || run_window(input, Some(predicate), cache))?
                }
                _ => run(input, cache)?,
            };
            ops::filter(rows, predicate.clone())
        }
        Plan::Project {
            input,
            columns,
            schema,
        } => ops::project(run(input, cache)?, columns.clone(), schema.clone()),
        Plan::Sort { input, keys, fetch } => {
            ops::sort(run(input, cache)?, keys, *fetch, &input.schema())?
        }
        Plan::Limit { input, skip, fetch } => ops::limit(run(input, cache)?, *skip, *fetch),
        Plan::Group { .. } => {
            return Err(Error::new(
                "a grouped table has no rows of its own; call `agg` on it",
            ));
        }
        Plan::Aggregate {
            input,
            keys,
            aggs,
            totals,
            schema,
        } => partition::grouped(run(input, cache)?, keys, aggs, *totals, schema)?,
        Plan::Join(join) => {
            partition::joined(run(&join.left, cache)?, run(&join.right, cache)?, join)?
        }
        Plan::Window { .. } => run_window(plan, None, cache)?,
        // Each input is run when the rows of those before it are used up, so that only one
        // of them is in memory at a time.
        Plan::Union { inputs } => {
            let cache = cache.clone();
            let inputs = inputs.clone().into_iter();
            Box::new(inputs.flat_map(move |input| {
                run(&input, &cache).unwrap_or_else(|err| Box::new(std::iter::once(Err(err))))
            }))
        }
        Plan::Unpivot {
            input,
            columns,
            schema,
            ..
        } => ops::unpivot(run(input, cache)?, columns.clone(), schema.clone()),
        Plan::Explode {
            input,
            column,
            parts,
        } => ops::explode(run(input, cache)?, column.clone(), parts.clone()),
    })
}

/// Runs a window operation, of whose rows only those that pass `condition` are wanted.
fn run_window(
    plan: &Plan,
    condition: Option<&Expr>,
    cache: &Arc<replay::Cache>,
) -> Result<BatchIter> {
    let Plan::Window {
        input,
        partition,
        order,
        funcs,
        schema,
    } = plan
    else {
        return Err(Error::new("internal error: not a window"));
    };
    let over = window::Over {
        partition: partition.clone(),
        order: order.clone(),
    };
    let input_schema = input.schema();
    let mut rows = run(input, cache)?;
    if let Some(condition) = condition {
        rows = window::first_of_each(rows, &over, funcs, condition)?;
    }
    partition::windowed(rows, &over, funcs, &input_schema, schema)
}

/// Rewrites `plan` into a cheaper equivalent.
pub fn optimize(plan: &Arc<Plan>) -> Arc<Plan> {
    biggo_plan::optimize(plan, &fold)
}

/// Optimizes and runs `plan`, and gathers its rows.
pub fn collect(plan: &Arc<Plan>) -> Result<Vec<RecordBatch>> {
    execute(&optimize(plan))?.collect()
}

fn memory(schema: Arc<Schema>, batches: Vec<RecordBatch>) -> Plan {
    Plan::Memory(Memory {
        schema,
        rows: batches.iter().map(RecordBatch::num_rows).sum(),
        data: Arc::new(batches),
    })
}

/// Runs `plan` and wraps its rows as a table held in memory.
pub fn materialize(plan: &Arc<Plan>) -> Result<Plan> {
    Ok(memory(plan.schema(), collect(plan)?))
}

/// The plan that counts the rows of `plan`. As it asks for no column of them, a file is read
/// only as far as the steps before the count need it.
pub fn count_plan(plan: &Arc<Plan>) -> Arc<Plan> {
    let count = agg(AggFn::Count, None, ColType::required(DataType::Int));
    aggregate_plan(plan, vec![("count".into(), count)])
}

pub fn count(plan: &Arc<Plan>) -> Result<i64> {
    match to_rows(&count_plan(plan))?.pop().as_deref() {
        Some([Scalar::Int(rows)]) => Ok(*rows),
        _ => Err(Error::new("internal error: no row count")),
    }
}

/// Runs `plan` and returns its rows as lists of values, in column order.
pub fn to_rows(plan: &Arc<Plan>) -> Result<Vec<Vec<Scalar>>> {
    let mut rows = Vec::new();
    for batch in collect(plan)? {
        for row in 0..batch.num_rows() {
            let values = batch
                .columns()
                .iter()
                .map(|column| convert::scalar_at(column, row));
            rows.push(values.collect::<Result<Vec<_>>>()?);
        }
    }
    Ok(rows)
}

/// Builds a table in memory of one column, whose name and type `schema` has.
pub fn from_column(schema: &Arc<Schema>, values: Vec<Scalar>) -> Result<Plan> {
    let count = values.len();
    let column = convert::scalars_to_array(values.into_iter(), schema.fields[0].ty.dtype)?;
    let batch = convert::batch(schema, vec![column], count)?;
    Ok(memory(schema.clone(), vec![batch]))
}

/// Builds a table in memory from rows of values, each in the column order of `schema`.
pub fn from_rows(schema: &Arc<Schema>, rows: &[Vec<Scalar>]) -> Result<Plan> {
    let mut columns = Vec::with_capacity(schema.fields.len());
    for (index, field) in schema.fields.iter().enumerate() {
        let values = rows.iter().map(|row| row[index].clone());
        columns.push(convert::scalars_to_array(values, field.ty.dtype)?);
    }
    let batch = convert::batch(schema, columns, rows.len())?;
    Ok(memory(schema.clone(), vec![batch]))
}

pub fn write_parquet(plan: &Arc<Plan>, target: &Target) -> Result<()> {
    packed::not_named_packed(target)?;
    let schema = convert::arrow_schema(&plan.schema());
    let properties = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        // Row groups are the units a reader can work on in parallel.
        .set_max_row_group_row_count(Some(128 << 10))
        .build();
    let (file, draft) = Draft::create(target)?;
    let mut writer = ArrowWriter::try_new(file, schema.clone(), Some(properties))?;
    for batch in execute(&optimize(plan))? {
        // The file declares which columns may hold nulls; batches are looser about it.
        let batch = batch?;
        writer.write(&RecordBatch::try_new(
            schema.clone(),
            batch.columns().to_vec(),
        )?)?;
    }
    writer.close()?;
    draft.keep()
}

fn sql_name(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// What to say when rows cannot be added to a table because it lacks a column that they have.
/// `None` if it has them all.
pub(crate) fn lacking(there: &[String], schema: &Schema, table: &str) -> Option<String> {
    let mut names = schema.fields.iter().map(|field| &*field.name);
    let missing = names.find(|name| !there.iter().any(|other| other == name))?;
    Some(format!(
        "the table `{table}` has no column `{missing}`; its columns are {}",
        there.join(", ")
    ))
}

/// Writes the rows of `plan` as a table of a SQLite database; the database is created if it does
/// not exist. If it has a table of that name, the rows are added to it where `adding` says so, and
/// it is replaced otherwise. Dates, datetimes, and decimals are stored as text, and durations as
/// seconds.
pub fn write_sqlite(plan: &Arc<Plan>, target: &Target, table: &str, adding: bool) -> Result<()> {
    use rusqlite::types::Value;
    packed::not_named_packed(target)?;
    let fail = |err: rusqlite::Error| target.refuse(err);
    let schema = plan.schema();
    let columns = schema.fields.iter().map(|field| {
        let kind = match field.ty.dtype {
            DataType::Int | DataType::Bool => "INTEGER",
            // A duration is stored as its length in seconds.
            DataType::Float | DataType::Duration => "REAL",
            _ => "TEXT",
        };
        format!("{} {kind}", sql_name(&field.name))
    });
    let columns: Vec<String> = columns.collect();
    // The query may read the very table it replaces, so it runs to its end first.
    let batches = collect(plan)?;
    let mut connection = rusqlite::Connection::open(&target.path).map_err(fail)?;
    let transaction = connection.transaction().map_err(fail)?;
    let there: Vec<String> = {
        let columns = format!("PRAGMA table_info({})", sql_name(table));
        let mut columns = transaction.prepare(&columns).map_err(fail)?;
        let names = columns.query_map([], |row| row.get(1)).map_err(fail)?;
        names.collect::<rusqlite::Result<_>>().map_err(fail)?
    };
    match adding && !there.is_empty() {
        true => {
            if let Some(message) = lacking(&there, &schema, table) {
                return Err(target.refuse(message));
            }
        }
        false => {
            let drop = format!("DROP TABLE IF EXISTS {}", sql_name(table));
            transaction.execute(&drop, []).map_err(fail)?;
            let create = format!("CREATE TABLE {} ({})", sql_name(table), columns.join(", "));
            transaction.execute(&create, []).map_err(fail)?;
        }
    }
    {
        let names = schema.fields.iter().map(|field| sql_name(&field.name));
        let names: Vec<String> = names.collect();
        let slots = vec!["?"; names.len()].join(", ");
        let insert = format!(
            "INSERT INTO {} ({}) VALUES ({slots})",
            sql_name(table),
            names.join(", ")
        );
        let mut insert = transaction.prepare(&insert).map_err(fail)?;
        for batch in batches {
            for row in 0..batch.num_rows() {
                let mut values = Vec::with_capacity(batch.num_columns());
                for column in batch.columns() {
                    values.push(match convert::scalar_at(column, row)? {
                        Scalar::Null => Value::Null,
                        Scalar::Bool(value) => Value::Integer(i64::from(value)),
                        Scalar::Int(value) => Value::Integer(value),
                        Scalar::Duration(micros) => Value::Real(micros as f64 / 1e6),
                        Scalar::Float(value) => Value::Real(value),
                        Scalar::Str(value) => Value::Text(value.to_string()),
                        other => Value::Text(other.to_string()),
                    });
                }
                insert
                    .execute(rusqlite::params_from_iter(values))
                    .map_err(fail)?;
            }
        }
    }
    transaction.commit().map_err(fail)
}

fn float_of(column: Expr) -> Expr {
    let nullable = ColType::nullable(DataType::Float);
    match column.ty.dtype {
        DataType::Float => column,
        _ => Expr::new(ExprKind::Cast(Box::new(column)), nullable),
    }
}

fn agg(func: AggFn, arg: Option<Expr>, ty: ColType) -> AggCall {
    AggCall {
        func,
        arg,
        arg2: None,
        ty,
        origin: Origin::default(),
    }
}

/// `aggs` over all of `plan` as one group.
fn aggregate_plan(plan: &Arc<Plan>, aggs: Vec<(Arc<str>, AggCall)>) -> Arc<Plan> {
    let fields = aggs
        .iter()
        .map(|(name, call)| Field::new(name.clone(), call.ty));
    let schema = Arc::new(Schema::new(fields.collect()));
    Arc::new(Plan::Aggregate {
        input: plan.clone(),
        keys: Vec::new(),
        aggs,
        totals: false,
        schema,
    })
}

/// Runs `aggs` over all of `plan` as one group and returns the single row of results.
fn aggregate_all(plan: &Arc<Plan>, aggs: Vec<(Arc<str>, AggCall)>) -> Result<Vec<Scalar>> {
    let mut rows = to_rows(&aggregate_plan(plan, aggs))?;
    rows.pop()
        .ok_or_else(|| Error::new("internal error: an aggregate without a row"))
}

/// Summarizes each column of `plan`: how many values and nulls it has and, for numbers, their
/// mean, spread, and range. One pass over the data computes all of it.
pub fn describe(plan: &Arc<Plan>) -> Result<Plan> {
    const STATS: [AggFn; 5] = [
        AggFn::Mean,
        AggFn::Stddev,
        AggFn::Min,
        AggFn::Median,
        AggFn::Max,
    ];
    let float = ColType::nullable(DataType::Float);
    let int = ColType::required(DataType::Int);
    let schema = plan.schema();
    let numeric = |field: &Field| {
        matches!(
            field.ty.dtype,
            DataType::Int | DataType::Float | DataType::Decimal
        )
    };
    let mut aggs: Vec<(Arc<str>, AggCall)> = vec![("rows".into(), agg(AggFn::Count, None, int))];
    for (index, field) in schema.fields.iter().enumerate() {
        let column = Expr::column(field.name.clone(), field.ty);
        let count = agg(AggFn::Count, Some(column.clone()), int);
        aggs.push((format!("count{index}").into(), count));
        if numeric(field) {
            for func in STATS {
                let name = format!("{}{index}", func.name());
                let call = agg(func, Some(float_of(column.clone())), float);
                aggs.push((name.into(), call));
            }
        }
    }
    let mut results = aggregate_all(plan, aggs)?.into_iter();
    let Some(Scalar::Int(total)) = results.next() else {
        return Err(Error::new("internal error: no row count"));
    };
    let mut rows = Vec::with_capacity(schema.fields.len());
    for field in &schema.fields {
        let Some(Scalar::Int(count)) = results.next() else {
            return Err(Error::new("internal error: no value count"));
        };
        let mut row = vec![
            Scalar::Str(field.name.clone()),
            Scalar::Str(field.ty.to_string().into()),
            Scalar::Int(count),
            Scalar::Int(total - count),
        ];
        match numeric(field) {
            true => row.extend(results.by_ref().take(STATS.len())),
            false => row.extend(std::iter::repeat_n(Scalar::Null, STATS.len())),
        }
        rows.push(row);
    }
    from_rows(&Arc::new(describe_schema()), &rows)
}

/// A batch of one row and no columns, to evaluate expressions that read no column.
fn unit_batch() -> RecordBatch {
    let options = RecordBatchOptions::new().with_row_count(Some(1));
    RecordBatch::try_new_with_options(Arc::new(ArrowSchema::empty()), Vec::new(), &options)
        .expect("a batch without columns is always valid")
}

/// The value of an expression that reads no column, or `None` if evaluating it fails.
pub fn fold(expr: &Expr) -> Option<Scalar> {
    match expr::eval(expr, &unit_batch()).ok()? {
        expr::Col::Scalar(value) => convert::scalar_at(&value, 0).ok(),
        expr::Col::Array(_) => None,
    }
}

/// Applies a scalar function to single values. `args` gives each argument with its type.
pub fn call_scalar(func: ScalarFn, args: &[(Scalar, ColType)], ty: ColType) -> Result<Scalar> {
    let args = args
        .iter()
        .map(|(value, ty)| Expr::literal(value.clone(), *ty));
    let call = Expr::new(ExprKind::Call(func, args.collect()), ty);
    let value = expr::eval(&call, &unit_batch())?.into_array(1)?;
    convert::scalar_at(&value, 0)
}
