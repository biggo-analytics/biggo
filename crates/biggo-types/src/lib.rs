//! Name resolution, type checking, and table schema inference. A module that passes is
//! lowered to HIR, the form the bytecode compiler works from.

mod broken;
mod builtins;
mod check;
mod cover;
mod expects;
mod generics;
mod guards;
pub mod hir;
mod inline;
mod joins;
mod lists;
mod lookups;
mod matches;
mod modules;
mod names;
mod tables;
mod texts;
mod ty;
mod unused;
mod uses;
mod verbs;

pub use check::{Checked, Checker, Input, Mark, NameKind, Named, Names, Place};
pub use modules::{Modules, Namespace};
pub use ty::{FnType, Grouped, Param, Type};
pub use uses::{Declared, Index, Use};
pub use verbs::builtin_names;
