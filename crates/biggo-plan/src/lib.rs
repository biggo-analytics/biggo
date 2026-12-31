//! Table schemas, column expressions, logical plans, and the plan optimizer.

mod csv;
pub mod dates;
mod expr;
mod optimize;
mod path;
mod plan;
mod ranges;
pub mod read;
mod schema;
pub mod source;
mod spelling;
pub mod text;
mod zone;

pub use biggo_syntax::ast::{BinaryOp, Date};
pub use biggo_syntax::{Name, Quoted, scalar, shown_path, visible};
pub use csv::{CsvOptions, ReadOptions};
pub use expr::{
    AggCall, AggFn, Expr, ExprKind, Extra, Origin, Reach, ScalarFn, SortKey, WindowCall, WindowFn,
    variable, variable_name,
};
pub use optimize::{Fold, optimize};
pub use path::{JsonPath, Step};
pub use plan::{
    AsOf, Format, Join, JoinColumn, JoinKind, Memory, Notes, Parts, Plan, Scan, TableOp, schema_of,
};
pub use ranges::Ranges;
pub use schema::{ColType, DataType, Field, Scalar, Schema, describe_schema, histogram_schema};
pub use spelling::Spelling;
pub use text::nearest;
pub use zone::Zone;
