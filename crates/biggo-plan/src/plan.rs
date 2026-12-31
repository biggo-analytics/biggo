use std::any::Any;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use biggo_syntax::ast::BinaryOp;

use crate::csv::{CsvOptions, ReadOptions};
use crate::dates::{Era, Pattern};
use crate::expr::{AggCall, Expr, Origin, SortKey, WindowCall};
use crate::schema::{ColType, Field, Scalar, Schema};
use crate::zone::Zone;
use crate::{JsonPath, Name, Quoted, shown_path, source, text};

/// A query: a tree of relational operators, each producing a table from its inputs. Plans are
/// immutable and shared, so one table value can feed several pipelines.
#[derive(Debug)]
pub enum Plan {
    Scan(Scan),
    Memory(Memory),
    Filter {
        input: Arc<Plan>,
        predicate: Expr,
    },
    /// Computes each output column from the input row.
    Project {
        input: Arc<Plan>,
        columns: Vec<(Arc<str>, Expr)>,
        schema: Arc<Schema>,
    },
    /// Sorts by `keys`, nulls last. With `fetch`, only the first rows are produced.
    Sort {
        input: Arc<Plan>,
        keys: Vec<SortKey>,
        fetch: Option<usize>,
    },
    Limit {
        input: Arc<Plan>,
        skip: usize,
        fetch: Option<usize>,
    },
    /// The result of `group`. It cannot run on its own; `agg` turns it into an `Aggregate`.
    Group {
        input: Arc<Plan>,
        keys: Vec<(Arc<str>, Expr)>,
    },
    /// One row per distinct combination of `keys`, in order of first appearance. Without keys,
    /// exactly one row.
    ///
    /// With `totals`, these rows are followed by those that leave out the last key, then the
    /// last two, and so on, and at the end by one for all rows of the input, unless it is empty.
    /// The keys left out are null.
    Aggregate {
        input: Arc<Plan>,
        keys: Vec<(Arc<str>, Expr)>,
        aggs: Vec<(Arc<str>, AggCall)>,
        totals: bool,
        schema: Arc<Schema>,
    },
    Join(Join),
    /// Appends one column per function; rows keep their order.
    Window {
        input: Arc<Plan>,
        partition: Vec<Expr>,
        order: Vec<SortKey>,
        funcs: Vec<(Arc<str>, WindowCall)>,
        schema: Arc<Schema>,
    },
    /// The rows of each input in turn. All inputs have the same columns.
    Union {
        inputs: Vec<Arc<Plan>>,
    },
    /// Turns `columns` into rows: each input row gives one row per column, holding the
    /// column's name in `name` and its value in `value`, after the other columns.
    Unpivot {
        input: Arc<Plan>,
        columns: Vec<Arc<str>>,
        name: Arc<str>,
        value: Arc<str>,
        schema: Arc<Schema>,
    },
    /// Takes the string in `column` apart and gives one row per part.
    Explode {
        input: Arc<Plan>,
        column: Arc<str>,
        parts: Parts,
    },
}

/// How a string holds several values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parts {
    /// With this text between them.
    Between(Arc<str>),
    /// As the items of a JSON list, which can be null.
    Json,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Csv,
    Parquet,
    /// One JSON object per line.
    Json,
    /// The rows of a query on a SQLite database.
    Sqlite,
    /// One sheet of an Excel workbook.
    Excel,
    /// The rows of a query on a PostgreSQL server.
    Postgres,
    /// The rows of a query on a MySQL or MariaDB server.
    Mysql,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::Parquet => "parquet",
            Format::Json => "json",
            Format::Sqlite => "sqlite",
            Format::Excel => "excel",
            Format::Postgres => "postgres",
            Format::Mysql => "mysql",
        }
    }

    /// The function that reads it.
    pub fn reader(self) -> &'static str {
        match self {
            Format::Csv => "read_csv",
            Format::Parquet => "read_parquet",
            Format::Json => "read_json",
            Format::Excel => "read_excel",
            Format::Sqlite | Format::Postgres | Format::Mysql => "read_sql",
        }
    }

    /// Whether a file of this format is text, which is read from its start to its end.
    pub fn is_text(self) -> bool {
        matches!(self, Format::Csv | Format::Json)
    }
}

/// What queries have to say besides their rows, for the person who runs the program.
#[derive(Clone, Debug, Default)]
pub struct Notes(Arc<Mutex<Vec<String>>>);

impl Notes {
    fn list(&self) -> MutexGuard<'_, Vec<String>> {
        // Whoever failed while holding the list left it whole.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a note, unless it is there already: a program may use a table more than once.
    pub fn add(&self, note: String) {
        let mut notes = self.list();
        if !notes.contains(&note) {
            notes.push(note);
        }
    }

    /// The notes since this was last asked.
    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.list())
    }
}

/// Reads a file. Rows that fail `filters` are dropped, and only the columns of `schema` are
/// produced.
#[derive(Clone, Debug)]
pub struct Scan {
    pub format: Format,
    pub path: PathBuf,
    /// The path as written in the program, with `/` between its parts whatever the system.
    pub display_path: Arc<str>,
    /// For a database, the query whose rows are read.
    pub query: Option<Arc<str>>,
    /// For a CSV file, how it is laid out.
    pub csv: CsvOptions,
    pub read: ReadOptions,
    /// The columns the program declared for the file.
    pub declared: Arc<Schema>,
    pub schema: Arc<Schema>,
    /// Whether the rows are only counted. Nobody looks at what the column of `schema` holds
    /// then, and it is not read.
    pub counted: bool,
    pub filters: Vec<Expr>,
    /// Stop after producing this many rows.
    pub limit: Option<usize>,
    /// Takes note of the values that were not read.
    pub notes: Notes,
}

impl Scan {
    /// The names of the declared columns that are in the file, in the order they are
    /// declared: all but the one that takes the name of the file.
    pub fn names_in_file(&self) -> Vec<String> {
        let names = self.declared.fields.iter().map(|field| &field.name);
        let names = names.filter(|name| self.read.file_column.as_ref() != Some(*name));
        names.map(|name| name.to_string()).collect()
    }
}

/// A table held in memory. The engine that created `data` knows its concrete type.
#[derive(Clone)]
pub struct Memory {
    pub schema: Arc<Schema>,
    pub rows: usize,
    pub data: Arc<dyn Any + Send + Sync>,
}

impl fmt::Debug for Memory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Memory({} rows)", self.rows)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    /// Every left row, with nulls where no right row matches.
    Left,
    /// Every row of both sides.
    Full,
    /// Left rows that have a match.
    Semi,
    /// Left rows that have no match.
    Anti,
}

impl JoinKind {
    pub fn name(self) -> &'static str {
        match self {
            JoinKind::Inner => "inner",
            JoinKind::Left => "left",
            JoinKind::Full => "full",
            JoinKind::Semi => "semi",
            JoinKind::Anti => "anti",
        }
    }
}

/// Where a column of a join's output comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum JoinColumn {
    Left(Arc<str>),
    Right(Arc<str>),
    /// A shared key: the left column, or the right one in rows that have no left side.
    Key(Arc<str>, Arc<str>),
}

/// Pairs each left row with the right rows whose keys are equal. Null keys match nothing.
#[derive(Clone, Debug)]
pub struct Join {
    pub left: Arc<Plan>,
    pub right: Arc<Plan>,
    pub kind: JoinKind,
    /// Left and right key expressions, compared pairwise.
    pub on: Vec<(Expr, Expr)>,
    /// If given, only the nearest of the right rows with equal keys is a partner.
    pub asof: Option<AsOf>,
    /// Where the program asks that each left row gives one row of the result, if it does.
    pub once: Option<Origin>,
    pub columns: Vec<(Arc<str>, JoinColumn)>,
    pub schema: Arc<Schema>,
}

/// Which right row is the nearest: of those for which `left op right` holds, where `op` is one
/// of `<`, `<=`, `>` and `>=`, the one whose value is the closest. Of several with that value
/// it is the last for `>` and `>=`, and the first for `<` and `<=`, as they stand in the table.
#[derive(Clone, Debug)]
pub struct AsOf {
    pub left: Expr,
    pub op: BinaryOp,
    pub right: Expr,
}

impl AsOf {
    pub fn map(&self, f: &mut impl FnMut(&Expr) -> Expr) -> Self {
        AsOf {
            left: f(&self.left),
            op: self.op,
            right: f(&self.right),
        }
    }
}

impl Plan {
    pub fn schema(&self) -> Arc<Schema> {
        match self {
            Plan::Scan(scan) => scan.schema.clone(),
            Plan::Memory(memory) => memory.schema.clone(),
            Plan::Filter { input, .. }
            | Plan::Sort { input, .. }
            | Plan::Limit { input, .. }
            | Plan::Group { input, .. } => input.schema(),
            Plan::Explode {
                input,
                column,
                parts,
            } => parts.schema(&input.schema(), column),
            Plan::Project { schema, .. }
            | Plan::Aggregate { schema, .. }
            | Plan::Window { schema, .. }
            | Plan::Unpivot { schema, .. } => schema.clone(),
            Plan::Join(join) => join.schema.clone(),
            // The names and types are the same in every input. A column can be null in the
            // union if it can be in one of them.
            Plan::Union { inputs } => {
                let mut schema = inputs[0].schema();
                for input in &inputs[1..] {
                    let other = input.schema();
                    let wider = schema.fields.iter().zip(&other.fields);
                    if wider.clone().any(|(a, b)| b.ty.nullable && !a.ty.nullable) {
                        let fields = wider.map(|(a, b)| {
                            let nullable = a.ty.nullable || b.ty.nullable;
                            Field::new(a.name.clone(), ColType::new(a.ty.dtype, nullable))
                        });
                        schema = Arc::new(Schema::new(fields.collect()));
                    }
                }
                schema
            }
        }
    }

    pub fn inputs(&self) -> Vec<&Arc<Plan>> {
        match self {
            Plan::Scan(_) | Plan::Memory(_) => Vec::new(),
            Plan::Filter { input, .. }
            | Plan::Project { input, .. }
            | Plan::Sort { input, .. }
            | Plan::Limit { input, .. }
            | Plan::Group { input, .. }
            | Plan::Aggregate { input, .. }
            | Plan::Window { input, .. }
            | Plan::Unpivot { input, .. }
            | Plan::Explode { input, .. } => vec![input],
            Plan::Join(join) => vec![&join.left, &join.right],
            Plan::Union { inputs } => inputs.iter().collect(),
        }
    }
}

/// A table operation as the type checker leaves it: everything about the plan node is known
/// except its inputs and the values of its parameters, which exist only when the program runs.
#[derive(Clone, Debug)]
pub enum TableOp {
    /// Parameter 0 is the path, which for a file can be a pattern that matches several. For
    /// a database, parameter 1 is the query. The parameters after them are the values of
    /// `options`, in the same order.
    Read {
        format: Format,
        schema: Arc<Schema>,
        /// The column that holds the path of the file each row came from, if one does.
        file_column: Option<Arc<str>>,
        /// The names of the options that the call gives, such as `skip`.
        options: Vec<&'static str>,
    },
    Filter {
        predicate: Expr,
    },
    Project {
        columns: Vec<(Arc<str>, Expr)>,
        schema: Arc<Schema>,
    },
    Sort {
        keys: Vec<SortKey>,
    },
    /// Parameter 0 is the number of rows to keep.
    Take,
    /// Parameter 0 is the number of rows to drop.
    Skip,
    Group {
        keys: Vec<(Arc<str>, Expr)>,
    },
    /// The input is a `Group`, or a table to aggregate as a single group.
    Aggregate {
        aggs: Vec<(Arc<str>, AggCall)>,
        totals: bool,
        schema: Arc<Schema>,
    },
    Join {
        kind: JoinKind,
        on: Vec<(Expr, Expr)>,
        asof: Option<AsOf>,
        once: Option<Origin>,
        columns: Vec<(Arc<str>, JoinColumn)>,
        schema: Arc<Schema>,
    },
    Window {
        partition: Vec<Expr>,
        order: Vec<SortKey>,
        funcs: Vec<(Arc<str>, WindowCall)>,
        schema: Arc<Schema>,
    },
    Union,
    Unpivot {
        columns: Vec<Arc<str>>,
        name: Arc<str>,
        value: Arc<str>,
        schema: Arc<Schema>,
    },
    Explode {
        column: Arc<str>,
        parts: Parts,
    },
}

impl Parts {
    /// The columns of a table of which `column` was taken apart.
    pub fn schema(&self, input: &Arc<Schema>, column: &str) -> Arc<Schema> {
        let mut schema = input.clone();
        if *self == Parts::Json {
            let fields = Arc::make_mut(&mut schema).fields.iter_mut();
            let parts = fields.filter(|field| *field.name == *column);
            parts.for_each(|field| field.ty.nullable = true);
        }
        schema
    }
}

impl TableOp {
    /// Builds the plan node. `base_dir` is the directory that relative file paths start from,
    /// and `source` the number that errors name the text by that the operation is written in.
    /// What the query has to say besides its rows goes to `notes`.
    pub fn build(
        &self,
        mut inputs: Vec<Arc<Plan>>,
        params: &[Scalar],
        base_dir: &Path,
        source: u32,
        notes: &Notes,
    ) -> Result<Plan, String> {
        let bind = |expr: &Expr| expr.bind(params, source);
        let bind_named = |columns: &[(Arc<str>, Expr)]| -> Vec<(Arc<str>, Expr)> {
            let bound = columns
                .iter()
                .map(|(name, expr)| (name.clone(), bind(expr)));
            bound.collect()
        };
        let bind_keys = |keys: &[SortKey]| -> Vec<SortKey> {
            let bound = keys.iter().map(|key| SortKey {
                expr: bind(&key.expr),
                ..key.clone()
            });
            bound.collect()
        };
        let count = |what: &str| match params.first() {
            Some(Scalar::Int(n)) => usize::try_from(*n)
                .map_err(|_| format!("`{what}` needs a count of zero or more, but got {n}")),
            other => Err(format!("`{what}` needs an int, but got {other:?}")),
        };
        let mut input = || inputs.remove(0);

        Ok(match self {
            TableOp::Read {
                format,
                schema,
                file_column,
                options,
            } => {
                let words = |index: usize, what: &str| match params.get(index) {
                    Some(Scalar::Str(text)) => Ok(text.clone()),
                    _ => Err(format!("{what} must be a string")),
                };
                let path = words(0, "the file path")?;
                let mut query = None;
                let mut csv = CsvOptions::default();
                let mut read = ReadOptions {
                    file_column: file_column.clone(),
                    ..ReadOptions::default()
                };
                let (mut date, mut datetime, mut era) = (None, None, Era::Common);
                let mut given = params.iter().skip(1);
                if *format == Format::Sqlite {
                    query = Some(words(1, "the query")?);
                    given.next();
                }
                for (name, value) in options.iter().zip(given) {
                    match (*name, value) {
                        ("delimiter", Scalar::Str(text)) => {
                            csv.delimiter = CsvOptions::delimiter(text)?;
                        }
                        ("encoding", Scalar::Str(label)) => {
                            csv.encoding = CsvOptions::encoding(label)?;
                        }
                        ("header", Scalar::Bool(header)) => read.header = *header,
                        ("skip", Scalar::Int(lines)) => {
                            read.skip = usize::try_from(*lines)
                                .map_err(|_| format!("`skip` cannot be negative, found {lines}"))?;
                        }
                        ("nulls", Scalar::List(texts)) => {
                            for text in texts.iter() {
                                match text {
                                    // An empty field is null whatever the list says.
                                    Scalar::Str(text) if text.is_empty() => {}
                                    Scalar::Str(text) => read.nulls.push(text.clone()),
                                    _ => return Err("`nulls` must be a list of strings".into()),
                                }
                            }
                        }
                        ("sheet", Scalar::Str(name)) => read.sheet = Some(name.clone()),
                        ("range", Scalar::Str(cells)) => read.range = Some(cells.clone()),
                        ("rows", Scalar::Str(path)) => {
                            read.rows = Some(JsonPath::to_rows(path)?);
                        }
                        ("zone", Scalar::Str(name)) => {
                            read.spelling.zone = Some(Zone::named(name)?);
                        }
                        ("decimal", Scalar::Str(mark)) => {
                            read.spelling.decimal = Some(text::decimal_mark(mark)?);
                        }
                        ("date_format", Scalar::Str(form)) => date = Some(form),
                        ("datetime_format", Scalar::Str(form)) => datetime = Some(form),
                        ("era", Scalar::Str(name)) => era = Era::named(name)?,
                        ("on_error", Scalar::Str(what)) => {
                            read.lenient = ReadOptions::lenient(what)?;
                        }
                        (name, _) => return Err(format!("internal error: the option `{name}`")),
                    }
                }
                let form = |form: Option<&Arc<str>>, time: bool| -> Result<_, String> {
                    let Some(form) = form else {
                        return Ok(None);
                    };
                    let form = Pattern::new(form, era)?;
                    form.reads(time).map(|()| Some(Arc::new(form)))
                };
                read.spelling.date = form(date, false)?;
                read.spelling.datetime = form(datetime, true)?;
                // `read_sql` reads a file, or a server when its source is the address of one.
                // The address is shown without its password.
                let server = match format {
                    Format::Sqlite => source::server(&path)?,
                    _ => match source::not_a_file(&path) {
                        Some(message) => return Err(message),
                        None => None,
                    },
                };
                let (format, file, shown) = match server {
                    Some(server) => (
                        server.format,
                        PathBuf::from(server.address),
                        server.shown.into(),
                    ),
                    None if *path == *source::STANDARD => {
                        if !format.is_text() {
                            return Err(source::not_from_stdin(format.reader()));
                        }
                        (*format, PathBuf::from(&*path), "standard input".into())
                    }
                    None => (*format, base_dir.join(&*path), shown_path(&*path).into()),
                };
                Plan::Scan(Scan {
                    format,
                    path: file,
                    display_path: shown,
                    query,
                    csv,
                    read,
                    declared: schema.clone(),
                    schema: schema.clone(),
                    counted: false,
                    filters: Vec::new(),
                    limit: None,
                    notes: notes.clone(),
                })
            }
            TableOp::Filter { predicate } => {
                let predicate = bind(predicate);
                let source = input();
                match &*source {
                    // The rows of the groups, of which none is left empty: `pivot` asks for
                    // it, and stops at a row that it has no column for.
                    Plan::Group { input, keys } => Plan::Group {
                        input: Arc::new(Plan::Filter {
                            input: input.clone(),
                            predicate,
                        }),
                        keys: keys.clone(),
                    },
                    _ => Plan::Filter {
                        input: source,
                        predicate,
                    },
                }
            }
            TableOp::Project { columns, schema } => Plan::Project {
                input: input(),
                columns: bind_named(columns),
                schema: schema.clone(),
            },
            TableOp::Sort { keys } => Plan::Sort {
                input: input(),
                keys: bind_keys(keys),
                fetch: None,
            },
            TableOp::Take => Plan::Limit {
                input: input(),
                skip: 0,
                fetch: Some(count("take")?),
            },
            TableOp::Skip => Plan::Limit {
                input: input(),
                skip: count("skip")?,
                fetch: None,
            },
            TableOp::Group { keys } => Plan::Group {
                input: input(),
                keys: bind_named(keys),
            },
            TableOp::Aggregate {
                aggs,
                totals,
                schema,
            } => {
                let aggs = aggs
                    .iter()
                    .map(|(name, call)| (name.clone(), call.bind(params, source)));
                let aggs = aggs.collect();
                let source = input();
                let (input, keys) = match &*source {
                    Plan::Group { input, keys } => (input.clone(), keys.clone()),
                    _ => (source.clone(), Vec::new()),
                };
                Plan::Aggregate {
                    input,
                    keys,
                    aggs,
                    totals: *totals,
                    schema: schema.clone(),
                }
            }
            TableOp::Join {
                kind,
                on,
                asof,
                once,
                columns,
                schema,
            } => {
                let left = input();
                let right = input();
                Plan::Join(Join {
                    left,
                    right,
                    kind: *kind,
                    on: on.iter().map(|(l, r)| (bind(l), bind(r))).collect(),
                    asof: asof.as_ref().map(|asof| asof.map(&mut |expr| bind(expr))),
                    once: once.map(|origin| origin.within(source)),
                    columns: columns.clone(),
                    schema: schema.clone(),
                })
            }
            TableOp::Window {
                partition,
                order,
                funcs,
                schema,
            } => {
                let funcs = funcs
                    .iter()
                    .map(|(name, call)| (name.clone(), call.bind(params, source)));
                Plan::Window {
                    funcs: funcs.collect(),
                    input: input(),
                    partition: partition.iter().map(bind).collect(),
                    order: bind_keys(order),
                    schema: schema.clone(),
                }
            }
            TableOp::Union => Plan::Union { inputs },
            TableOp::Unpivot {
                columns,
                name,
                value,
                schema,
            } => Plan::Unpivot {
                input: input(),
                columns: columns.clone(),
                name: name.clone(),
                value: value.clone(),
                schema: schema.clone(),
            },
            TableOp::Explode { column, parts } => Plan::Explode {
                input: input(),
                column: column.clone(),
                parts: parts.clone(),
            },
        })
    }
}

/// Lists the fields that `columns` produce.
pub fn schema_of(columns: &[(Arc<str>, Expr)]) -> Schema {
    let fields = columns
        .iter()
        .map(|(name, expr)| Field::new(name.clone(), expr.ty));
    Schema::new(fields.collect())
}

fn write_list<T>(
    f: &mut fmt::Formatter<'_>,
    items: &[T],
    mut item: impl FnMut(&mut fmt::Formatter<'_>, &T) -> fmt::Result,
) -> fmt::Result {
    for (i, value) in items.iter().enumerate() {
        if i > 0 {
            f.write_str(", ")?;
        }
        item(f, value)?;
    }
    Ok(())
}

/// Writes `name = expr`, or just the name for a column passed through unchanged.
fn write_named(f: &mut fmt::Formatter<'_>, name: &str, expr: &Expr) -> fmt::Result {
    if expr.as_column().is_some_and(|column| &**column == name) {
        write!(f, "{}", Name(name))
    } else {
        write!(f, "{} = {expr}", Name(name))
    }
}

impl Plan {
    fn fmt_node(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Plan::Scan(scan) => {
                write!(
                    f,
                    "Scan {} {}",
                    scan.format.name(),
                    Quoted(&scan.display_path)
                )?;
                write!(f, "{}{}", scan.csv, scan.read)?;
                if let Some(query) = &scan.query {
                    write!(f, " {}", Quoted(query))?;
                }
                f.write_str(": ")?;
                match scan.counted {
                    true => f.write_str("no columns")?,
                    false => write_list(f, &scan.schema.fields, |f, field| {
                        write!(f, "{}", Name(&field.name))
                    })?,
                }
                if !scan.filters.is_empty() {
                    f.write_str(" where ")?;
                    write_list(f, &scan.filters, |f, filter| write!(f, "{filter}"))?;
                }
                if let Some(limit) = scan.limit {
                    write!(f, " limit {limit}")?;
                }
                Ok(())
            }
            Plan::Memory(memory) => write!(f, "Table: {} rows", memory.rows),
            Plan::Filter { predicate, .. } => write!(f, "Filter: {predicate}"),
            Plan::Project { columns, .. } => {
                f.write_str("Project: ")?;
                write_list(f, columns, |f, (name, expr)| write_named(f, name, expr))
            }
            Plan::Sort { keys, fetch, .. } => {
                f.write_str("Sort: ")?;
                write_list(f, keys, |f, key| write!(f, "{key}"))?;
                if let Some(fetch) = fetch {
                    write!(f, " (first {fetch})")?;
                }
                Ok(())
            }
            Plan::Limit { skip, fetch, .. } => {
                f.write_str("Limit:")?;
                if *skip > 0 {
                    write!(f, " skip {skip}")?;
                }
                if let Some(fetch) = fetch {
                    write!(f, " take {fetch}")?;
                }
                Ok(())
            }
            Plan::Group { keys, .. } => {
                f.write_str("Group: ")?;
                write_list(f, keys, |f, (name, expr)| write_named(f, name, expr))
            }
            Plan::Aggregate {
                keys, aggs, totals, ..
            } => {
                f.write_str("Aggregate: ")?;
                if !keys.is_empty() {
                    f.write_str("by ")?;
                    write_list(f, keys, |f, (name, expr)| write_named(f, name, expr))?;
                    f.write_str(if *totals { " with totals; " } else { "; " })?;
                }
                write_list(f, aggs, |f, (name, call)| {
                    write!(f, "{} = {call}", Name(name))
                })
            }
            Plan::Join(join) => {
                write!(f, "Join {}: ", join.kind.name())?;
                write_list(f, &join.on, |f, (left, right)| {
                    write!(f, "{left} == {right}")
                })?;
                if let Some(AsOf { left, op, right }) = &join.asof {
                    write!(f, ", nearest {left} {} {right}", op.symbol())?;
                }
                match join.once {
                    Some(_) => f.write_str(" (one row each)"),
                    None => Ok(()),
                }
            }
            Plan::Window {
                partition,
                order,
                funcs,
                ..
            } => {
                f.write_str("Window: ")?;
                if !partition.is_empty() {
                    f.write_str("by ")?;
                    write_list(f, partition, |f, expr| write!(f, "{expr}"))?;
                    f.write_str("; ")?;
                }
                if !order.is_empty() {
                    f.write_str("order ")?;
                    write_list(f, order, |f, key| write!(f, "{key}"))?;
                    f.write_str("; ")?;
                }
                write_list(f, funcs, |f, (name, call)| {
                    write!(f, "{} = {call}", Name(name))
                })
            }
            Plan::Union { .. } => f.write_str("Union"),
            Plan::Unpivot {
                columns,
                name,
                value,
                ..
            } => {
                f.write_str("Unpivot: ")?;
                write_list(f, columns, |f, column| write!(f, "{}", Name(column)))?;
                write!(f, " into {}, {}", Name(name), Name(value))
            }
            Plan::Explode { column, parts, .. } => {
                write!(f, "Explode: {}", Name(column))?;
                match parts {
                    Parts::Between(separator) => write!(f, " at {}", Quoted(separator)),
                    Parts::Json => f.write_str(" as JSON"),
                }
            }
        }
    }

    /// The operator at the top of the plan as it is written in the tree, without its inputs.
    pub fn step(&self) -> impl fmt::Display {
        struct Step<'p>(&'p Plan);
        impl fmt::Display for Step<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt_node(f)
            }
        }
        Step(self)
    }

    fn fmt_tree(&self, f: &mut fmt::Formatter<'_>, depth: usize) -> fmt::Result {
        write!(f, "{:width$}", "", width = depth * 2)?;
        self.fmt_node(f)?;
        writeln!(f)?;
        for input in self.inputs() {
            input.fmt_tree(f, depth + 1)?;
        }
        Ok(())
    }
}

/// Formats the plan as an indented tree, one operator per line, inputs below their consumer.
impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.fmt_tree(f, 0)
    }
}
