//! Reads from and writes to database servers. What a server sends is taken as text, which
//! is read as the text of a file is: the declared type of a column says what it means.
//!
//! With PostgreSQL, rows cross the connection as CSV, with `COPY`: it is the fastest way in
//! and out of the server, and it does not hold a result in memory twice. MySQL has no such
//! way that servers allow by default, so rows are read from an ordinary query and written
//! with `INSERT`.

use std::io;
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, RecordBatch};
use arrow::csv::WriterBuilder;
use arrow::datatypes::DataType as ArrowType;
use biggo_plan::read::{self, Unread};
use biggo_plan::source::Server;
use biggo_plan::{BinaryOp, DataType, Expr, ExprKind, Format, Plan, Scalar, Scan, Schema, Zone};
use mysql::prelude::Queryable;
use postgres::types::Type;

use crate::connect::{self, mysql_reason, postgres_reason as reason};
use crate::csv::Table;
use crate::fields::{Nulls, checked};
use crate::scan::{Batches, Gathered, Piece, Pieces, Shape};
use crate::write::for_text_file;
use crate::{Error, Result, collect, expr, lacking, sql_name};

/// How a null is written in the CSV that crosses the connection, so that it is not taken
/// for an empty string: a text that no value is likely to be, between two characters that
/// are not written by hand.
const NULL: &str = "\u{1f}null\u{1f}";

/// The name of a table as it is written in a statement, with the schema it is in when the
/// name has one: `sales.daily` is the table `daily` of the schema `sales`.
fn table_name(name: &str) -> String {
    let parts: Vec<String> = name.split('.').map(sql_name).collect();
    parts.join(".")
}

/// The zone as PostgreSQL takes it in `SET TIME ZONE`.
fn postgres_zone(zone: Zone) -> String {
    match zone {
        Zone::Place(place) => format!("'{}'", place.name()),
        // In a string, PostgreSQL would take a plus sign for west of Greenwich.
        Zone::Fixed(offset) => format!("INTERVAL '{offset}' HOUR TO MINUTE"),
    }
}

/// Only integers and booleans compare as they do here regardless of the server's
/// collation, time zone and numeric precision. Never copy a literal string into SQL.
fn postgres_condition(filter: &Expr) -> Option<String> {
    let operand = |expr: &Expr| match &expr.kind {
        ExprKind::Column(name) if matches!(expr.ty.dtype, DataType::Int | DataType::Bool) => {
            Some(sql_name(name))
        }
        ExprKind::Literal(Scalar::Int(n)) => Some(format!("'{n}'::bigint")),
        ExprKind::Literal(Scalar::Bool(value)) => Some(value.to_string()),
        _ => None,
    };
    if filter.as_column().is_some() && filter.ty.dtype == DataType::Bool {
        return operand(filter);
    }
    let ExprKind::Binary(op, left, right) = &filter.kind else {
        return None;
    };
    let sql = match op {
        BinaryOp::Eq => "=",
        BinaryOp::Ne => "<>",
        BinaryOp::Lt => "<",
        BinaryOp::Le => "<=",
        BinaryOp::Gt => ">",
        BinaryOp::Ge => ">=",
        _ => return None,
    };
    if left.as_column().is_some() == right.as_column().is_some() || left.ty.dtype != right.ty.dtype
    {
        return None;
    }
    Some(format!("{} {sql} {}", operand(left)?, operand(right)?))
}

/// The server may discard rows only if reading them cannot fail locally. Check the
/// actual result type of every projected column, including those outside the predicate.
/// Keep missing required values to let the ordinary reader report the same error.
fn postgres_where(shape: &Shape, columns: &[(&str, &Type)]) -> Option<String> {
    let tests: Vec<_> = shape.filters.iter().map_while(postgres_condition).collect();
    if tests.is_empty() || shape.spelling.is_some() {
        return None;
    }
    let mut alternatives = vec![format!("({})", tests.join(" AND "))];
    for field in &shape.read.fields {
        let mut matching = columns.iter().filter(|(name, _)| *name == &*field.name);
        let (_, ty) = matching.next()?;
        if matching.next().is_some()
            || !matches!(
                (field.ty.dtype, *ty),
                (DataType::Int, &Type::INT2 | &Type::INT4 | &Type::INT8)
                    | (DataType::Bool, &Type::BOOL)
                    | (DataType::Str, &Type::TEXT | &Type::VARCHAR)
            )
        {
            return None;
        }
        if !field.ty.nullable {
            let name = sql_name(&field.name);
            alternatives.push(format!("{name} IS NULL"));
            if field.ty.dtype == DataType::Str {
                // This text is reserved for CSV nulls even if sent as a literal.
                alternatives.push(format!("{name} COLLATE \"C\" = '{NULL}'"));
            }
        }
    }
    Some(alternatives.join(" OR "))
}

pub(crate) fn pieces(scan: &Scan, shape: &Arc<Shape>) -> Result<Pieces> {
    let Some(query) = scan.query.clone() else {
        return Err(Error::new(
            "internal error: a database scan without a query",
        ));
    };
    let address = scan.path.to_string_lossy().into_owned();
    // The server can stop early only if no row is dropped here after it.
    let limit = scan.limit.filter(|_| scan.filters.is_empty());
    let shape = shape.clone();
    let piece = move |batches: &mut Batches| {
        let shown = &shape.file;
        let fail = |err: postgres::Error| Error::new(format!("{shown}: {}", reason(&err)));
        let mut client = connect::postgres(&address, shown)?;
        // The times in the query are then those of the zone too, as in `date_trunc`.
        if let Some(zone) = shape.zone {
            let set = format!("SET TIME ZONE {}", postgres_zone(zone));
            client.batch_execute(&set).map_err(fail)?;
        }
        // Preparing the query tells the names of its columns without running it.
        let query = query.trim().trim_end_matches(';');
        let prepared = client.prepare(query).map_err(fail)?;
        let available = prepared.columns().iter().map(|column| column.name().into());
        shape.places(&available.collect::<Vec<String>>())?;
        // The server sends only the columns that are read, and no more rows than wanted.
        // The query stands on lines of its own, so a comment at its end ends there.
        let columns = shape.read.fields.iter().map(|field| sql_name(&field.name));
        let mut columns: Vec<String> = columns.collect();
        let places: Vec<usize> = (0..columns.len()).collect();
        if columns.len() == 1 {
            // An empty text in a row of its own would be a line with nothing on it, which is
            // no row.
            columns.push("1".to_string());
        }
        let typed: Vec<_> = prepared
            .columns()
            .iter()
            .map(|column| (column.name(), column.type_()))
            .collect();
        let mut source = format!("(\n{query}\n) AS biggo_source");
        // Opt in because changing which rows cross the wire can affect batch
        // boundaries, and SQL without ORDER BY does not guarantee row order.
        if std::env::var("BIGGO_POSTGRES_PUSHDOWN").as_deref() == Ok("1")
            && let Some(condition) = postgres_where(&shape, &typed)
        {
            // Keep the user's ordering, limits and expressions inside a separate
            // subquery. OFFSET 0 prevents flattening its filters into the source.
            // Biggo still checks every condition on the rows the server returns.
            source = format!("(SELECT * FROM {source} OFFSET 0) AS filtered WHERE {condition}");
        }
        let mut select = format!("SELECT {} FROM {source}", columns.join(", "));
        if let Some(limit) = limit {
            select.push_str(&format!(" LIMIT {limit}"));
        }
        let copy = format!("COPY ({select}) TO STDOUT (FORMAT CSV, NULL '{NULL}')");
        let table = Table {
            shape: &shape,
            delimiter: b',',
            width: columns.len(),
            places: &places,
            nulls: Nulls::Only(NULL),
            place: &|_| shown.clone(),
        };
        let lost = |err: io::Error| match err.get_ref().and_then(|err| err.downcast_ref()) {
            Some(err) => Error::new(format!("{shown}: {}", reason(err))),
            None => Error::new(format!("{shown}: {err}")),
        };
        let rows = client.copy_out(&copy).map_err(fail)?;
        table.receive(rows, lost, batches)
    };
    Ok(Box::new(std::iter::once(Box::new(piece) as Piece)))
}

/// Writes the rows of `plan` as a table of the database at `address`. If there is one of that
/// name, they are added to it if `adding`, and take its place otherwise. The table changes all at
/// once, when every row is in it, or not at all. A decimal is stored as `numeric`, and a duration
/// as its seconds.
fn write_postgres(plan: &Arc<Plan>, server: &Server, table: &str, adding: bool) -> Result<()> {
    let shown = &server.shown;
    let fail = |err: postgres::Error| Error::new(format!("{shown}: {}", reason(&err)));
    let schema = plan.schema();
    let columns = schema.fields.iter().map(|field| {
        let kind = match field.ty.dtype {
            DataType::Int => "BIGINT",
            DataType::Float | DataType::Duration => "DOUBLE PRECISION",
            DataType::Bool => "BOOLEAN",
            DataType::Str => "TEXT",
            DataType::Date => "DATE",
            DataType::DateTime => "TIMESTAMP",
            DataType::Decimal => "NUMERIC(38, 6)",
        };
        format!("{} {kind}", sql_name(&field.name))
    });
    let columns: Vec<String> = columns.collect();
    let name = table_name(table);
    // The query may read the very table it replaces, so it runs to its end first.
    let batches = collect(plan)?;

    let mut client = connect::postgres(&server.address, shown)?;
    let mut change = client.transaction().map_err(fail)?;
    // The columns of the table of that name, if there is one.
    let there = "SELECT attname::text FROM pg_attribute \
                 WHERE attrelid = to_regclass($1::text) AND attnum > 0 AND NOT attisdropped \
                 ORDER BY attnum";
    let there: Vec<String> = match adding {
        true => {
            let rows = change.query(there, &[&name]).map_err(fail)?;
            rows.iter().map(|row| row.get(0)).collect()
        }
        false => Vec::new(),
    };
    match there.is_empty() {
        true => {
            let create = format!(
                "DROP TABLE IF EXISTS {name}; CREATE TABLE {name} ({})",
                columns.join(", ")
            );
            change.batch_execute(&create).map_err(fail)?;
        }
        false => {
            if let Some(message) = lacking(&there, &schema, table) {
                return Err(Error::new(format!("{shown}: {message}")));
            }
        }
    }
    let names = schema.fields.iter().map(|field| sql_name(&field.name));
    let names: Vec<String> = names.collect();
    let copy = format!(
        "COPY {name} ({}) FROM STDIN (FORMAT CSV, NULL '{NULL}')",
        names.join(", ")
    );
    let mut rows = change.copy_in(&copy).map_err(fail)?;
    {
        let mut writer = WriterBuilder::new()
            .with_header(false)
            .with_null(NULL.to_string())
            .build(&mut rows);
        for batch in &batches {
            writer.write(&for_text_file(batch)?)?;
        }
    }
    rows.finish().map_err(fail)?;
    change.commit().map_err(fail)
}

/// The number of the error with which a MySQL server says that it does not know a time zone.
const UNKNOWN_ZONE: u16 = 1298;

/// The rows of one `INSERT`: enough that a table is not written a row at a time, and few
/// enough that a statement stays far below what a server takes at once.
const INSERT_ROWS: usize = 500;

/// A name as MySQL writes it in a statement.
fn mysql_name(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

pub(crate) fn mysql_pieces(scan: &Scan, shape: &Arc<Shape>) -> Result<Pieces> {
    let Some(query) = scan.query.clone() else {
        return Err(Error::new(
            "internal error: a database scan without a query",
        ));
    };
    let address = scan.path.to_string_lossy().into_owned();
    let shape = shape.clone();
    let piece = move |batches: &mut Batches| {
        let shown = &shape.file;
        let fail = |err: mysql::Error| Error::new(format!("{shown}: {}", mysql_reason(&err)));
        let mut connection = connect::mysql(&address, shown)?;
        // A server sends the moment that a `TIMESTAMP` holds as the clocks show it in the
        // zone of the connection, without a word of which that is.
        if let Some(zone) = shape.zone {
            let set = format!("SET time_zone = '{zone}'");
            connection.query_drop(set).map_err(|err| match &err {
                // Many servers have not been given the names of the zones.
                mysql::Error::MySqlError(said) if said.code == UNKNOWN_ZONE => Error::new(format!(
                    "{shown} does not know the time zone \"{zone}\"; give its distance from \
                     UTC, as in \"+07:00\", or load the tables of time zones into the server"
                )),
                _ => fail(err),
            })?;
        }
        // The query runs as it is written. Inside another query, these servers may give
        // its rows in another order than the one it asks for.
        let mut result = connection
            .query_iter(query.trim().trim_end_matches(';'))
            .map_err(fail)?;
        let available: Vec<String> = {
            let columns = result.columns();
            let names = columns.as_ref().iter();
            names.map(|column| column.name_str().into_owned()).collect()
        };
        let places = shape.places(&available)?;
        let mut gathered = Gathered::new(&shape);
        for row in result.by_ref() {
            let row = match row {
                Ok(row) => row,
                Err(err) => {
                    gathered.flush(batches)?;
                    return Err(fail(err));
                }
            };
            gathered.row(batches, |index, field| {
                // Without a prepared statement, a server sends every value as text.
                let bytes = match row.as_ref(places[index]) {
                    Some(mysql::Value::Bytes(bytes)) => Some(&bytes[..]),
                    _ => None,
                };
                let value = match bytes.map(std::str::from_utf8) {
                    None => Ok(Scalar::Null),
                    Some(Ok(text)) => read::value(text, field.ty.dtype, shape.zone),
                    Some(Err(_)) => Err(Unread::Form),
                };
                let text = || String::from_utf8_lossy(bytes.unwrap_or_default()).into_owned();
                checked(value, field, text).map_err(|fault| {
                    Error::new(format!("{shown}: {}", fault.message(field, "column")))
                })
            })?;
            if !gathered.wants_more() {
                // The rest of the rows are not wanted. Letting go of the result would read
                // them all first; closing the connection tells the server to stop.
                std::mem::forget(result);
                break;
            }
        }
        gathered.flush(batches)
    };
    Ok(Box::new(std::iter::once(Box::new(piece) as Piece)))
}

/// A value of a column as MySQL reads it in a statement. In a server that takes a backslash
/// for a character like any other, `plain_backslash`, one before a quote does not keep the
/// quote from ending the text.
fn mysql_literal(
    column: &ArrayRef,
    texts: &ArrayRef,
    row: usize,
    name: &str,
    plain_backslash: bool,
) -> Result<String> {
    if column.is_null(row) {
        return Ok("NULL".to_string());
    }
    let text = texts.as_string::<i32>().value(row);
    Ok(match column.data_type() {
        ArrowType::Int64 | ArrowType::Decimal128(..) => text.to_string(),
        ArrowType::Boolean => (if text == "true" { "1" } else { "0" }).to_string(),
        ArrowType::Float64 => {
            let value: f64 = text.parse().unwrap_or(f64::NAN);
            if !value.is_finite() {
                return Err(Error::new(format!(
                    "column `{name}` holds {text}, which a MySQL table cannot"
                )));
            }
            text.to_string()
        }
        _ => mysql_text(text, plain_backslash),
    })
}

/// A text as MySQL reads it in a statement.
fn mysql_text(text: &str, plain_backslash: bool) -> String {
    mysql::Value::Bytes(text.as_bytes().to_vec()).as_sql(plain_backslash)
}

/// Puts the rows of `batches` into a table of a MySQL database, whose name is written `name`.
fn insert_mysql(
    connection: &mut mysql::Conn,
    name: &str,
    schema: &Schema,
    batches: &[RecordBatch],
    fail: impl Fn(mysql::Error) -> Error,
) -> Result<()> {
    // The server says with each answer how it reads a backslash.
    let plain_backslash = connection.no_backslash_escape();
    let names = schema.fields.iter().map(|field| mysql_name(&field.name));
    let names: Vec<String> = names.collect();
    for batch in batches {
        // A duration goes as its seconds, and everything else as it is written in text.
        let batch = for_text_file(batch)?;
        let texts: Result<Vec<ArrayRef>> = batch.columns().iter().map(expr::to_strings).collect();
        let texts = texts?;
        for start in (0..batch.num_rows()).step_by(INSERT_ROWS) {
            let end = (start + INSERT_ROWS).min(batch.num_rows());
            let mut insert = format!("INSERT INTO {name} ({}) VALUES ", names.join(", "));
            for row in start..end {
                insert.push_str(if row == start { "(" } else { ", (" });
                for (index, column) in batch.columns().iter().enumerate() {
                    if index > 0 {
                        insert.push_str(", ");
                    }
                    let name = &schema.fields[index].name;
                    let text = &texts[index];
                    insert.push_str(&mysql_literal(column, text, row, name, plain_backslash)?);
                }
                insert.push(')');
            }
            connection.query_drop(&insert).map_err(&fail)?;
        }
    }
    Ok(())
}

/// Writes the rows of `plan` as a table of a MySQL database. If there is one of that name, they
/// are added to it if `adding`: all of them, or none, where the table takes part in transactions.
/// Otherwise they take its place. They go into a new table then, which takes the name when every
/// row is in it: MySQL cannot undo the making of a table, but it can swap two names at once.
fn write_mysql(plan: &Arc<Plan>, server: &Server, table: &str, adding: bool) -> Result<()> {
    let shown = &server.shown;
    let fail = |err: mysql::Error| Error::new(format!("{shown}: {}", mysql_reason(&err)));
    let schema = plan.schema();
    let columns = schema.fields.iter().map(|field| {
        let kind = match field.ty.dtype {
            DataType::Int => "BIGINT",
            DataType::Float | DataType::Duration => "DOUBLE",
            DataType::Bool => "BOOLEAN",
            DataType::Str => "LONGTEXT",
            DataType::Date => "DATE",
            DataType::DateTime => "DATETIME(6)",
            DataType::Decimal => "DECIMAL(38, 6)",
        };
        format!("{} {kind}", mysql_name(&field.name))
    });
    let columns: Vec<String> = columns.collect();
    let (name, next, last) = (
        mysql_name(table),
        mysql_name(&format!("{table}__biggo_new")),
        mysql_name(&format!("{table}__biggo_old")),
    );
    let batches = collect(plan)?;

    let mut connection = connect::mysql(&server.address, shown)?;
    let find = format!(
        "SELECT column_name FROM information_schema.columns \
         WHERE table_schema = DATABASE() AND table_name = {} ORDER BY ordinal_position",
        mysql_text(table, connection.no_backslash_escape())
    );
    let there: Vec<String> = connection.query(&find).map_err(fail)?;
    if adding && !there.is_empty() {
        if let Some(message) = lacking(&there, &schema, table) {
            return Err(Error::new(format!("{shown}: {message}")));
        }
        // If a row is refused, the connection ends without saying that all are in.
        connection.query_drop("START TRANSACTION").map_err(fail)?;
        insert_mysql(&mut connection, &name, &schema, &batches, fail)?;
        return connection.query_drop("COMMIT").map_err(fail);
    }
    let drop = format!("DROP TABLE IF EXISTS {next}, {last}");
    connection.query_drop(drop).map_err(fail)?;
    let create = format!("CREATE TABLE {next} ({})", columns.join(", "));
    connection.query_drop(create).map_err(fail)?;
    insert_mysql(&mut connection, &next, &schema, &batches, fail)?;
    // The table of that name, if there is one, steps aside in the same moment.
    let there: Vec<String> = connection.query(&find).map_err(fail)?;
    let swap = match there.is_empty() {
        false => format!("RENAME TABLE {name} TO {last}, {next} TO {name}"),
        true => format!("RENAME TABLE {next} TO {name}"),
    };
    connection.query_drop(swap).map_err(fail)?;
    connection
        .query_drop(format!("DROP TABLE IF EXISTS {last}"))
        .map_err(fail)
}

/// Writes the rows of `plan` as a table of a database `server`. If it has one of that name, they
/// are added to it if `adding`, and take its place otherwise.
pub fn write_server(plan: &Arc<Plan>, server: &Server, table: &str, adding: bool) -> Result<()> {
    match server.format {
        Format::Mysql => write_mysql(plan, server, table, adding),
        _ => write_postgres(plan, server, table, adding),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postgres_pushes_only_a_safe_prefix_and_keeps_missing_values() {
        use biggo_plan::{ColType, Field};
        let int = ColType::required(DataType::Int);
        let boolean = ColType::nullable(DataType::Bool);
        let field = Field::new("r\"ow", int);
        let mut shape = Shape::plain("database", vec![field, Field::new("ok", boolean)]);
        let column = Expr::column("r\"ow", int);
        let value = Expr::literal(Scalar::Int(i64::MIN), int);
        let compare = |op| {
            Expr::new(
                ExprKind::Binary(op, Box::new(value.clone()), Box::new(column.clone())),
                boolean,
            )
        };
        let actual = [("ok", &Type::BOOL), ("r\"ow", &Type::INT4)];
        shape.filters = vec![compare(BinaryOp::Lt), Expr::column("ok", boolean)];
        assert_eq!(
            postgres_where(&shape, &actual).unwrap(),
            "('-9223372036854775808'::bigint < \"r\"\"ow\" AND \"ok\") OR \"r\"\"ow\" IS NULL"
        );
        // A risky operation must run before any later condition that might hide an error.
        shape.filters.insert(0, compare(BinaryOp::Rem));
        assert!(postgres_where(&shape, &actual).is_none());
        shape.filters.remove(0);
        for bad in [
            [("ok", &Type::TEXT), ("r\"ow", &Type::INT4)],
            [("ok", &Type::BOOL), ("r\"ow", &Type::NUMERIC)],
        ] {
            assert!(postgres_where(&shape, &bad).is_none());
        }
    }

    #[test]
    fn a_text_cannot_end_its_literal() {
        assert_eq!(mysql_name("odd`name"), "`odd``name`");
        assert_eq!(mysql_text("O'Brien", false), r"'O\'Brien'");
        // Where a backslash is a character like any other, a quote is written twice.
        let hostile = r"x\'); DROP TABLE payments; -- ";
        assert_eq!(
            mysql_text(hostile, true),
            r"'x\''); DROP TABLE payments; -- '"
        );
        assert_eq!(mysql_text(r"back\slash", true), r"'back\slash'");
        assert_eq!(mysql_text(r"back\slash", false), r"'back\\slash'");
    }

    #[test]
    fn a_table_can_be_in_a_schema() {
        assert_eq!(table_name("daily"), "\"daily\"");
        assert_eq!(table_name("sales.daily"), "\"sales\".\"daily\"");
        assert_eq!(table_name("odd\"name"), "\"odd\"\"name\"");
    }
}
