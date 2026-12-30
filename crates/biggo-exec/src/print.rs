//! Tables as text for a terminal or a file, with a line for each row.

use std::iter::repeat_n;
use std::sync::Arc;

use arrow::array::{Array, AsArray, RecordBatch};
use biggo_plan::{Plan, visible};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::report::numeric;
use crate::{Result, collect, expr};

/// How narrow a column of texts may become so that a table fits the terminal: as narrow as its
/// name, but within these bounds.
const NARROWEST: std::ops::RangeInclusive<usize> = 12..=24;

/// The number of rows from which on a terminal shows how many there are. It also says so when
/// there is none.
const COUNTED: usize = 11;

struct Column {
    name: String,
    /// The text of each cell. Those of a column of numbers have blanks after them where that
    /// makes their points stand in one line.
    cells: Vec<String>,
    numeric: bool,
    /// How wide it is in the terminal, without the blank on either side.
    width: usize,
}

impl Column {
    fn new(name: &str, cells: Vec<String>, numeric: bool) -> Column {
        let name = visible(name).into_owned();
        let widest = cells.iter().map(|cell| cell.width()).max();
        let width = name.width().max(widest.unwrap_or(0));
        Column {
            name,
            cells,
            numeric,
            width,
        }
    }

    /// The width that the column keeps, whatever that does to the table. A number with some
    /// of its digits left out would be another one.
    fn least(&self) -> usize {
        match self.numeric {
            true => self.width,
            false => {
                let name = self
                    .name
                    .width()
                    .clamp(*NARROWEST.start(), *NARROWEST.end());
                self.width.min(name)
            }
        }
    }
}

/// Gives each number as many characters after its point, some of them blanks, so that the
/// points stand in one line when the numbers are set to the right.
fn line_up(cells: &mut [String]) {
    let after = |cell: &str| cell.find('.').map_or(0, |point| cell.len() - point);
    let most = cells.iter().map(|cell| after(cell)).max().unwrap_or(0);
    for cell in cells {
        // That a value is missing, or is no number, stands at the edge.
        if cell.ends_with(|c: char| c.is_ascii_digit()) {
            let missing = most - after(cell);
            cell.extend(repeat_n(' ', missing));
        }
    }
}

/// The start of a text that is as wide as `width`, with a sign that it goes on.
fn cut(text: &str, width: usize) -> String {
    let mut shown = String::new();
    let mut left = width.saturating_sub(1);
    for c in text.chars() {
        // The marks above and below a letter take no room, and stay with it.
        let wide = c.width().unwrap_or(0);
        if wide > left {
            break;
        }
        left -= wide;
        shown.push(c);
    }
    shown.push('…');
    shown
}

/// How wide a table with columns of these widths is.
fn total(widths: impl Iterator<Item = usize>) -> usize {
    1 + widths.map(|width| width + 3).sum::<usize>()
}

/// Makes the widest texts narrower until the table is no wider than `limit`, or until each
/// is as narrow as it may be.
fn narrow(columns: &mut [Column], limit: usize) {
    for column in columns.iter_mut().filter(|column| !column.numeric) {
        column.width = column.width.min(limit.max(column.least()));
    }
    while total(columns.iter().map(|column| column.width)) > limit {
        let texts = columns
            .iter_mut()
            .filter(|column| column.width > column.least());
        let Some(widest) = texts.max_by_key(|column| column.width) else {
            return;
        };
        widest.width -= 1;
    }
}

/// Makes a table fit into `limit`: texts are cut, and if that is not enough, columns in the
/// middle are left out. Returns the names of those.
fn fit(columns: &mut Vec<Column>, limit: usize) -> Vec<String> {
    let whole: Vec<usize> = columns.iter().map(|column| column.width).collect();
    if total(whole.iter().copied()) <= limit {
        return Vec::new();
    }
    let least: Vec<usize> = columns.iter().map(Column::least).collect();
    if total(least.iter().copied()) <= limit {
        narrow(columns, limit);
        return Vec::new();
    }
    // The first columns say what a row is, and the last ones what was computed of it. The
    // column that stands for the others has a width of 1.
    let (mut first, mut last, mut room) = (1, 0, limit.saturating_sub(5 + least[0] + 3));
    loop {
        let from_left = first <= last;
        let next = match from_left {
            true => least[first],
            false => least[least.len() - 1 - last],
        };
        if next + 3 > room || first + last + 1 == least.len() {
            break;
        }
        room -= next + 3;
        match from_left {
            true => first += 1,
            false => last += 1,
        }
    }
    let rows = columns[0].cells.len();
    let gap = Column::new("…", vec!["…".to_string(); rows], false);
    let middle = first..columns.len() - last;
    let hidden: Vec<Column> = columns.splice(middle, [gap]).collect();
    narrow(columns, limit);
    hidden.into_iter().map(|column| column.name).collect()
}

fn draw(columns: &[Column], rows: usize) -> String {
    let mut text = String::new();
    let rule = |text: &mut String| {
        for column in columns {
            text.push('+');
            text.extend(repeat_n('-', column.width + 2));
        }
        text.push_str("+\n");
    };
    let line = |text: &mut String, cell: &dyn Fn(&Column) -> &str| {
        for column in columns {
            let shown = cell(column);
            let shown = match shown.width() > column.width {
                true => &cut(shown, column.width),
                false => shown,
            };
            let blanks = repeat_n(' ', column.width - shown.width());
            text.push_str("| ");
            if column.numeric {
                text.extend(blanks);
                text.push_str(shown);
            } else {
                text.push_str(shown);
                text.extend(blanks);
            }
            text.push(' ');
        }
        text.push_str("|\n");
    };
    rule(&mut text);
    line(&mut text, &|column| &column.name);
    rule(&mut text);
    for row in 0..rows {
        line(&mut text, &|column| &column.cells[row]);
    }
    if rows > 0 {
        rule(&mut text);
    }
    text
}

/// The number of rows of a table, if that is known without running anything.
fn known_rows(plan: &Plan) -> Option<usize> {
    match plan {
        Plan::Memory(memory) => Some(memory.rows),
        Plan::Project { input, .. }
        | Plan::Window { input, .. }
        | Plan::Sort {
            input, fetch: None, ..
        } => known_rows(input),
        Plan::Limit { input, skip, fetch } => {
            let left = known_rows(input)?.saturating_sub(*skip);
            Some(fetch.map_or(left, |fetch| left.min(fetch)))
        }
        _ => None,
    }
}

fn thousands(number: usize) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// Runs `plan` and draws its first `most` rows as a text table, in which numbers with a
/// fraction have as many `decimals` as are asked for. With the width of a terminal, it is made
/// to fit there, and larger ones say how many rows they have.
pub fn format_table(
    plan: &Arc<Plan>,
    most: usize,
    decimals: Option<i64>,
    screen: Option<usize>,
) -> Result<String> {
    let batches = collect(&Arc::new(Plan::Limit {
        input: plan.clone(),
        skip: 0,
        fetch: Some(most.saturating_add(1)),
    }))?;
    let found: usize = batches.iter().map(RecordBatch::num_rows).sum();
    let rows = found.min(most);
    let mut columns = Vec::new();
    for (index, field) in plan.schema().fields.iter().enumerate() {
        let mut cells = Vec::with_capacity(rows);
        for batch in &batches {
            let count = batch.num_rows().min(rows - cells.len());
            let texts = expr::shown(&batch.column(index).slice(0, count), decimals)?;
            let texts = texts.as_string::<i32>().iter();
            cells.extend(texts.map(|text| visible(text.unwrap_or("null")).into_owned()));
        }
        let numeric = numeric(field.ty.dtype);
        if numeric {
            line_up(&mut cells);
        }
        columns.push(Column::new(&field.name, cells, numeric));
    }

    let all = columns.len();
    let hidden = screen.map_or(Vec::new(), |limit| fit(&mut columns, limit));
    let mut text = draw(&columns, rows);
    if found > most {
        text.push_str(&match (known_rows(plan), most) {
            (Some(total), _) => {
                let (shown, total) = (thousands(most), thousands(total));
                let are = if most == 1 { "is" } else { "are" };
                format!("... {shown} of {total} rows {are} shown\n")
            }
            (None, 0) => "... its rows are not shown\n".to_string(),
            (None, 1) => "... only the first row is shown\n".to_string(),
            (None, _) => format!("... only the first {} rows are shown\n", thousands(most)),
        });
    } else if screen.is_some() && (rows == 0 || rows >= COUNTED) {
        text.push_str(&format!("{} rows\n", thousands(rows)));
    }
    if !hidden.is_empty() {
        let count = hidden.len();
        let names = match count > 8 {
            true => format!("{}, ...", hidden[..7].join(", ")),
            false => hidden.join(", "),
        };
        text.push_str(&format!(
            "... {count} of {all} columns do not fit here: {names}\n"
        ));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use biggo_plan::{ColType, DataType, Field, Scalar, Schema};

    use super::*;

    fn table(columns: &[(&str, DataType, &[Scalar])]) -> Arc<Plan> {
        let field =
            |(name, dtype, _): &(&str, DataType, _)| Field::new(*name, ColType::nullable(*dtype));
        let schema = Arc::new(Schema::new(columns.iter().map(field).collect()));
        let rows: Vec<Vec<Scalar>> = (0..columns[0].2.len())
            .map(|row| columns.iter().map(|column| column.2[row].clone()).collect())
            .collect();
        Arc::new(crate::from_rows(&schema, &rows).unwrap())
    }

    fn text(text: &str) -> Scalar {
        Scalar::Str(text.into())
    }

    #[test]
    fn numbers_stand_with_their_points_in_a_line() {
        use DataType::*;
        let shares = [Scalar::Float(0.25), Scalar::Null, Scalar::Float(1234.5)];
        let names = [text("ที่นี่"), text("a\nb"), text("\u{1b}[2J")];
        let counts = [Scalar::Int(5), Scalar::Int(-12), Scalar::Null];
        let plan = table(&[
            ("share", Float, &shares),
            ("name", Str, &names),
            ("n", Int, &counts),
        ]);
        assert_eq!(
            format_table(&plan, 5, None, None).unwrap(),
            "\
+---------+-----------+------+
|   share | name      |    n |
+---------+-----------+------+
|    0.25 | ที่นี่        |    5 |
|    null | a\\nb      |  -12 |
| 1234.5  | \\u{1b}[2J | null |
+---------+-----------+------+
"
        );
        let shown = format_table(&plan, 5, Some(1), None).unwrap();
        assert!(
            shown.contains("|    0.3 | ที่นี่        |    5 |\n|   null |"),
            "{shown}"
        );
        assert!(shown.contains("| 1234.5 |"), "{shown}");
        let whole = format_table(&plan, 5, Some(0), None).unwrap();
        assert!(whole.contains("|     0 | ที่นี่ "), "{whole}");
        assert!(whole.contains("|  1235 | "), "{whole}");
    }

    #[test]
    fn a_table_fits_the_terminal() {
        use DataType::*;
        let long = [
            text("a text that goes on for quite some time"),
            text("short"),
        ];
        let numbers = [Scalar::Int(1_000_000), Scalar::Int(2)];
        let plan = table(&[
            ("id", Int, &numbers),
            ("note", Str, &long),
            ("price", Int, &numbers),
            ("remark", Str, &long),
        ]);
        let wide = format_table(&plan, 5, None, None).unwrap();
        assert!(wide.contains("for quite some time"));
        assert_eq!(format_table(&plan, 5, None, Some(200)).unwrap(), wide);
        assert_eq!(
            format_table(&plan, 5, None, Some(60)).unwrap(),
            "\
+---------+-------------------+---------+------------------+
|      id | note              |   price | remark           |
+---------+-------------------+---------+------------------+
| 1000000 | a text that goes… | 1000000 | a text that goe… |
|       2 | short             |       2 | short            |
+---------+-------------------+---------+------------------+
"
        );
        assert_eq!(
            format_table(&plan, 5, None, Some(40)).unwrap(),
            "\
+---------+---+------------------------+
|      id | … | remark                 |
+---------+---+------------------------+
| 1000000 | … | a text that goes on f… |
|       2 | … | short                  |
+---------+---+------------------------+
... 2 of 4 columns do not fit here: note, price
"
        );
        // However narrow the terminal is, the first column is there.
        let narrow = format_table(&plan, 5, None, Some(5)).unwrap();
        assert!(
            narrow.starts_with("+---------+---+\n|      id | … |"),
            "{narrow}"
        );
        assert!(narrow.contains("3 of 4 columns"), "{narrow}");
    }

    #[test]
    fn a_table_says_how_much_of_it_is_shown() {
        let many: Vec<Scalar> = (0..1200).map(Scalar::Int).collect();
        let plan = table(&[("n", DataType::Int, &many)]);
        let last = |plan: &Arc<Plan>, most, screen| {
            let text = format_table(plan, most, None, screen).unwrap();
            text.lines().last().unwrap().to_string()
        };
        assert_eq!(last(&plan, 50, None), "... 50 of 1,200 rows are shown");
        let few = |count| {
            Arc::new(Plan::Limit {
                input: plan.clone(),
                skip: 0,
                fetch: Some(count),
            })
        };
        assert_eq!(last(&few(20), 50, Some(80)), "20 rows");
        assert_eq!(last(&few(20), 50, None), "+----+");
        assert_eq!(last(&few(5), 50, Some(80)), "+---+");
        assert_eq!(last(&few(0), 50, Some(80)), "0 rows");
        assert_eq!(last(&few(5), 1, None), "... 1 of 5 rows is shown");
        assert_eq!(last(&few(5), 0, None), "... 0 of 5 rows are shown");
    }
}
