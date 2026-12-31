//! What a program declares, for an editor to list.

use biggo_syntax::ast::{Stmt, StmtKind, TypeExpr, TypeKind};
use biggo_syntax::{Interner, Span};
use serde_json::{Value, json};

use crate::document::Text;

/// The numbers that the protocol gives the kinds of things.
const MODULE: u8 = 2;
const FIELD: u8 = 8;
const FUNCTION: u8 = 12;
const VARIABLE: u8 = 13;
const STRUCT: u8 = 23;

/// The functions, types, variables and named imports of a program, in its order. What stands in
/// a statement with a syntax error is not among them.
pub fn outline(text: &Text) -> Vec<Value> {
    let mut interner = Interner::new();
    let parsed = biggo_syntax::parse(text, &mut interner);
    let one_line = |from: u32, to: u32| {
        let text = &text[from as usize..to as usize];
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let symbol = |name: Span, kind: u8, detail: String, whole: Span| {
        json!({
            "name": text[name.range()].trim_matches('`'),
            "kind": kind,
            "detail": detail,
            "range": text.range(whole),
            "selectionRange": text.range(name),
        })
    };
    let of = |stmt: &Stmt| match &stmt.kind {
        StmtKind::Fn {
            name,
            type_params,
            ret,
            body,
            ..
        } => {
            // From the bracket after the name, and after the names for types, to the block.
            let last = type_params.last().map_or(name.span, |name| name.span);
            let open = text[last.end as usize..].find('(')?;
            let end = match ret {
                Some(ret) => ret.span.end,
                None => parsed.ast.span(*body).start,
            };
            let detail = one_line(last.end + open as u32, end);
            Some(symbol(name.span, FUNCTION, detail, stmt.span))
        }
        StmtKind::Let { name, ty, .. } => {
            let detail = ty
                .as_ref()
                .map(|ty| one_line(ty.span.start, ty.span.end))
                .unwrap_or_default();
            Some(symbol(name.span, VARIABLE, detail, stmt.span))
        }
        StmtKind::Type { name, ty } => {
            let mut item = symbol(name.span, STRUCT, String::new(), stmt.span);
            if let TypeKind::Record(fields) = &ty.kind {
                let field = |name: Span, ty: &TypeExpr| {
                    let detail = one_line(ty.span.start, ty.span.end);
                    symbol(name, FIELD, detail, name.to(ty.span))
                };
                let fields = fields.iter().map(|part| field(part.name.span, &part.ty));
                item["children"] = fields.collect();
            }
            Some(item)
        }
        StmtKind::Import {
            alias: Some(name),
            path,
            ..
        } => Some(symbol(name.span, MODULE, path.to_string(), stmt.span)),
        StmtKind::Import { .. } | StmtKind::Expr(_) => None,
    };
    parsed.ast.stmts.iter().filter_map(of).collect()
}
