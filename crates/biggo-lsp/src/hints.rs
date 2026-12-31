//! What the stages of a pipeline give, shown at the ends of their lines.

use std::collections::HashSet;

use biggo_plan::{Field, Name, Schema};
use biggo_syntax::Span;
use biggo_syntax::ast::{Ast, Expr, ExprId};
use biggo_types::{Index, Type};
use serde_json::{Value, json};

use crate::document::Text;

/// How long a hint can be. What there is no room for is shown when the pointer rests on it.
const LONGEST: usize = 80;

/// The stages of the pipeline that ends with `last`, from its source on.
fn stages(ast: &Ast, last: ExprId) -> Vec<ExprId> {
    let mut stages = vec![last];
    let mut id = last;
    while let Expr::Pipe { lhs, .. } = ast.expr(id) {
        id = *lhs;
        stages.push(id);
    }
    stages.reverse();
    stages
}

/// The columns of `schema`, or if it has all of those of `before`, only the ones that are new
/// or have another type, as in `{..., total: float}`.
fn columns(before: Option<&Schema>, schema: &Schema) -> Vec<String> {
    let written = |field: &Field| format!("{}: {}", Name(&field.name), field.ty);
    if let Some(before) = before
        && before.names().all(|name| schema.field(name).is_some())
    {
        let known = |field: &&Field| {
            before
                .field(&field.name)
                .is_some_and(|old| old.ty == field.ty)
        };
        let new = schema.fields.iter().filter(|field| !known(field));
        let new: Vec<String> = new.map(written).collect();
        if !new.is_empty() {
            return [vec!["...".to_string()], new].concat();
        }
    }
    schema.fields.iter().map(written).collect()
}

/// As many of `parts` as there is room for, in braces.
fn shortened(parts: &[String]) -> String {
    let mut text = String::from("{");
    for (index, part) in parts.iter().enumerate() {
        let comma = if index > 0 { ", " } else { "" };
        if index > 0 && text.chars().count() + comma.len() + part.chars().count() > LONGEST {
            text.push_str(&format!(", … {} more", parts.len() - index));
            break;
        }
        text.push_str(comma);
        text.push_str(part);
    }
    text.push('}');
    text
}

/// A hint for each line in `range` at whose end a stage of a pipeline ends that gives something
/// else than the lines before.
pub fn hints(text: &Text, index: &Index, range: Span) -> Vec<Value> {
    let ast = &index.input.ast;
    let mut hints = Vec::new();
    let inner = ast.expr_ids().filter_map(|id| match ast.expr(id) {
        Expr::Pipe { lhs, .. } => Some(lhs.index()),
        _ => None,
    });
    let inner: HashSet<usize> = inner.collect();
    let last =
        |id: &ExprId| matches!(ast.expr(*id), Expr::Pipe { .. }) && !inner.contains(&id.index());
    for id in ast.expr_ids().filter(last) {
        let mut shown: Option<&Type> = None;
        for stage in stages(ast, id) {
            let Some(ty) = &index.types[stage.index()] else {
                continue;
            };
            let end = ast.span(stage).end;
            let rest = text[end as usize..]
                .lines()
                .next()
                .unwrap_or("")
                .trim_start();
            let at_end = rest.is_empty() || rest.starts_with("//");
            let before = shown;
            if before.is_none() {
                shown = Some(ty);
                continue;
            }
            // A grouped table has the columns of the one before it.
            let says = !matches!(
                ty,
                Type::Unit | Type::Never | Type::Null | Type::Error | Type::Grouped(_)
            );
            if !at_end || !says || before == Some(ty) {
                continue;
            }
            shown = Some(ty);
            if end < range.start || end > range.end {
                continue;
            }
            let label = match (ty, before) {
                (Type::Table(schema), Some(Type::Table(before))) => {
                    shortened(&columns(Some(before), schema))
                }
                (Type::Table(schema), _) => shortened(&columns(None, schema)),
                _ => {
                    let whole = ty.to_string();
                    match whole.char_indices().nth(LONGEST) {
                        Some((end, _)) => format!("{}…", &whole[..end]),
                        None => whole,
                    }
                }
            };
            hints.push(json!({
                "position": text.position(end),
                "label": label,
                "kind": 1,
                "paddingLeft": true,
                "tooltip": { "kind": "markdown", "value": format!("```biggo\n{ty}\n```") },
            }));
        }
    }
    hints
}
