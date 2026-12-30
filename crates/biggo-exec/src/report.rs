//! Tables as text for people: Markdown for a document or a message, HTML for a page.

use std::borrow::Cow;
use std::io::{self, BufWriter, Write};
use std::sync::Arc;

use arrow::array::{Array, AsArray};
use biggo_plan::{DataType, Plan, Schema};

use crate::draft::{Draft, Target};
use crate::infer::unpacked_path;
use crate::ops::parallel;
use crate::packed::Output;
use crate::{Result, execute, expr, optimize};

/// Where the text of a table goes, piece by piece.
type Out<'a> = &'a mut dyn FnMut(&str) -> Result<()>;

/// Runs `plan` and gives `out` the text of its rows, those of a batch at once. `row` adds the
/// text of one row, whose cells it gets as they print: empty for a null, and with as many
/// `decimals` as are asked for in a number with a fraction.
fn rows(
    plan: &Arc<Plan>,
    decimals: Option<i64>,
    row: impl Fn(&mut String, &[&str]) + Send + Sync + 'static,
    out: Out,
) -> Result<()> {
    let texts = parallel(execute(&optimize(plan))?, move |batch| {
        let columns = batch.columns().iter();
        let columns: Result<Vec<_>> = columns
            .map(|column| expr::shown(column, decimals))
            .collect();
        let columns = columns?;
        let mut text = String::new();
        for index in 0..batch.num_rows() {
            let cells = columns.iter().map(|column| {
                let texts = column.as_string::<i32>();
                match texts.is_valid(index) {
                    true => texts.value(index),
                    false => "",
                }
            });
            row(&mut text, &cells.collect::<Vec<_>>());
        }
        Ok(text)
    });
    for text in texts {
        out(&text?)?;
    }
    Ok(())
}

/// The text of a table as a whole.
fn whole(write: impl FnOnce(Out) -> Result<()>) -> Result<String> {
    let mut whole = String::new();
    write(&mut |text| {
        whole.push_str(text);
        Ok(())
    })?;
    Ok(whole)
}

/// Writes a file whose text comes piece by piece. It is packed if its name says so.
fn file(target: &Target, write: impl FnOnce(Out) -> Result<()>) -> Result<()> {
    let refuse = |err: io::Error| target.refuse(err);
    let (file, draft) = Draft::create(target)?;
    let mut file = BufWriter::new(Output::new(file, &target.path).map_err(refuse)?);
    write(&mut |text| file.write_all(text.as_bytes()).map_err(refuse))?;
    let output = file.into_inner().map_err(|err| refuse(err.into_error()))?;
    output.finish().map_err(refuse)?;
    draft.keep()
}

/// Whether the values of a column are set to the right, as numbers are.
pub(crate) fn numeric(dtype: DataType) -> bool {
    matches!(dtype, DataType::Int | DataType::Float | DataType::Decimal)
}

/// Text without the characters that no document may hold, such as those that control a
/// terminal.
fn printed(text: &str) -> Cow<'_, str> {
    let bad = |c: char| c.is_control() && !matches!(c, '\n' | '\r' | '\t');
    match text.contains(bad) {
        true => text.replace(bad, "\u{fffd}").into(),
        false => text.into(),
    }
}

/// Text as a cell of a Markdown table, where a bar would end the cell and a line break the
/// row, and where `<` and `&` mean what they do in HTML.
fn markdown_cell(text: &str) -> String {
    printed(text)
        .replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace("\r\n", "<br>")
        .replace(['\n', '\r'], "<br>")
}

fn markdown_row(text: &mut String, cells: &[&str]) {
    text.push('|');
    for cell in cells {
        text.push(' ');
        text.push_str(&markdown_cell(cell));
        text.push_str(" |");
    }
    text.push('\n');
}

fn markdown_table(plan: &Arc<Plan>, decimals: Option<i64>, out: Out) -> Result<()> {
    let schema = plan.schema();
    let names: Vec<&str> = schema.names().map(|name| &**name).collect();
    let mut head = String::new();
    markdown_row(&mut head, &names);
    let rule = |numeric: bool| if numeric { "---:" } else { "---" };
    let rules = schema.fields.iter();
    let rules: Vec<&str> = rules.map(|field| rule(numeric(field.ty.dtype))).collect();
    markdown_row(&mut head, &rules);
    out(&head)?;
    rows(plan, decimals, markdown_row, out)
}

/// Runs `plan` and writes all its rows as a Markdown table. A null is an empty cell.
pub fn to_markdown(plan: &Arc<Plan>, decimals: Option<i64>) -> Result<String> {
    whole(|out| markdown_table(plan, decimals, out))
}

/// Text as it is written in HTML, where `<` and `&` would start something else.
fn html_text(text: &str) -> String {
    printed(text)
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn html_table(plan: &Arc<Plan>, decimals: Option<i64>, out: Out) -> Result<()> {
    let schema: Arc<Schema> = plan.schema();
    // What marks the cells of each column.
    let marks = schema
        .fields
        .iter()
        .map(|field| match numeric(field.ty.dtype) {
            true => " class=\"n\"",
            false => "",
        });
    let marks: Vec<&str> = marks.collect();
    let mut head = String::from("<table>\n<thead>\n<tr>");
    for (name, mark) in schema.names().zip(&marks) {
        head.push_str(&format!("<th{mark}>{}</th>", html_text(name)));
    }
    head.push_str("</tr>\n</thead>\n<tbody>\n");
    out(&head)?;
    let row = move |text: &mut String, cells: &[&str]| {
        text.push_str("<tr>");
        for (cell, mark) in cells.iter().zip(&marks) {
            let cell = html_text(cell).replace('\n', "<br>");
            text.push_str(&format!("<td{mark}>{cell}</td>"));
        }
        text.push_str("</tr>\n");
    };
    rows(plan, decimals, row, out)?;
    out("</tbody>\n</table>\n")
}

/// Runs `plan` and writes all its rows as an HTML `<table>`, to put inside a page. Cells of
/// numbers have the class `n`. A null is an empty cell.
pub fn to_html(plan: &Arc<Plan>, decimals: Option<i64>) -> Result<String> {
    whole(|out| html_table(plan, decimals, out))
}

/// How the page of `write_html` looks: a plain table that is easy to read, with numbers
/// set to the right in digits of one width.
const STYLE: &str = "\
body { font: 14px/1.4 system-ui, sans-serif; margin: 2rem; color: #1f2328; }
table { border-collapse: collapse; }
th, td { padding: 0.3rem 0.8rem; border-bottom: 1px solid #d8dee4; text-align: left; }
th { border-bottom: 2px solid #8c959f; }
.n { text-align: right; font-variant-numeric: tabular-nums; }
tbody tr:hover { background: #f6f8fa; }
";

pub fn write_markdown(plan: &Arc<Plan>, target: &Target, decimals: Option<i64>) -> Result<()> {
    file(target, |out| markdown_table(plan, decimals, out))
}

/// Writes a table as a page that a browser opens, titled with the name of the file.
pub fn write_html(plan: &Arc<Plan>, target: &Target, decimals: Option<i64>) -> Result<()> {
    let path = unpacked_path(&target.path);
    let title = html_text(&path.file_stem().unwrap_or_default().to_string_lossy());
    file(target, |out| {
        out(&format!(
            "<!doctype html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<title>{title}</title>\n\
             <style>\n{STYLE}</style>\n</head>\n<body>\n"
        ))?;
        html_table(plan, decimals, out)?;
        out("</body>\n</html>\n")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_made_safe_for_a_cell() {
        assert_eq!(markdown_cell("a|b"), "a\\|b");
        assert_eq!(markdown_cell("one\ntwo\r\nthree"), "one<br>two<br>three");
        assert_eq!(markdown_cell("back\\slash"), "back\\\\slash");
        assert_eq!(markdown_cell("<b> &lt;"), "&lt;b> &amp;lt;");
        assert_eq!(markdown_cell("\u{1b}[2J\tx"), "\u{fffd}[2J\tx");
        assert_eq!(
            html_text("a < b & \"c\" > d"),
            "a &lt; b &amp; &quot;c&quot; &gt; d"
        );
    }

    #[test]
    fn numbers_are_set_to_the_right() {
        assert!(numeric(DataType::Int) && numeric(DataType::Decimal));
        assert!(!numeric(DataType::Str) && !numeric(DataType::Date));
    }
}
