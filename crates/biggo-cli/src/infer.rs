//! `biggo infer`: prints the row type of a file, worked out from what is in it, and the
//! call that reads the file with it, to copy into a program.

use std::path::Path;

use biggo_exec::infer::{Guess, Known, format_of, infer, unpacked_path};
use biggo_plan::dates::Era;
use biggo_plan::{CsvOptions, Format, Name, Quoted, shown_path, visible};
use biggo_syntax::Interner;
use biggo_syntax::ast::StmtKind;

const USAGE: &str = "\
usage: biggo infer <file> [<table>] [options]

  <file>            a file, or a pattern in quotes, such as \"data/*.csv\", for all that match it
  <table>           for a SQLite database, the table to describe; for a workbook, the sheet;
                    for a JSON file, the list in its objects that holds the rows
  --delimiter <d>   the delimiter of a CSV file, when it is not to be found out
  --encoding <e>    the encoding of a CSV file that is not UTF-8, such as tis-620
  --skip <n>        the lines before the header of a CSV file or a sheet
  --no-header       the first line is a row, not the names of the columns
  --nulls <texts>   the texts that stand for a missing value, with commas between them
";

/// What the command line asks for: the file, and what is known of it.
fn request<'a>(args: &[&'a str]) -> Result<(&'a str, Known), String> {
    let mut known = Known::default();
    let mut names = Vec::new();
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        let mut value = |what: &str| args.next().ok_or(format!("`{arg}` needs {what} after it"));
        match arg {
            "--delimiter" => {
                // A tab is hard to type on a command line.
                let delimiter = match value("a delimiter")? {
                    "\\t" | "tab" => "\t",
                    other => other,
                };
                known.delimiter = Some(CsvOptions::delimiter(delimiter)?);
            }
            "--encoding" => known.encoding = CsvOptions::encoding(value("an encoding")?)?,
            "--skip" => {
                let lines = value("a number of lines")?;
                let lines = lines.parse();
                known.skip = lines.map_err(|_| "`--skip` needs a number of lines after it")?;
            }
            "--no-header" => known.no_header = true,
            "--nulls" => {
                let texts = value("the texts that stand for a missing value")?;
                let texts = texts.split(',').map(str::trim);
                let texts = texts.filter(|text| !text.is_empty()).map(str::to_string);
                known.nulls.extend(texts);
            }
            option if option.starts_with("--") => return Err(format!("unknown option `{option}`")),
            name => names.push(name),
        }
    }
    match names[..] {
        [file] => Ok((file, known)),
        [file, table]
            if matches!(
                format_of(Path::new(file)),
                Some(Format::Sqlite | Format::Excel | Format::Json)
            ) =>
        {
            known.table = Some(table.to_string());
            Ok((file, known))
        }
        [] => Err("expected a file".to_string()),
        // A shell puts the names of the files in the place of a pattern.
        _ => Err(
            "expected one file; several are looked at together by a pattern in quotes, \
             such as \"data/*.csv\""
                .to_string(),
        ),
    }
}

/// The words of a file name: `2026 sales-north.csv` has `2026`, `sales` and `north`. A pattern
/// that has none, such as `sales/*.csv`, has those of its folder.
fn words(path: &str) -> Vec<String> {
    // The marks above and below the letters of a script such as Thai are part of its words.
    let part = |c: char| {
        let name = format!("x{c}");
        c != '_' && Name(&name).to_string() == name
    };
    let words = |name: Option<&std::ffi::OsStr>| -> Vec<String> {
        let name = name.and_then(|name| name.to_str()).unwrap_or("");
        let words = name.split(|c: char| !part(c));
        words
            .filter(|word| !word.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let path = unpacked_path(Path::new(path));
    match words(path.file_stem()) {
        none if none.is_empty() => words(path.parent().and_then(Path::file_name)),
        words => words,
    }
}

/// A name for the row type and one for the table, from the name of the file or of the
/// table of a database: `Sales` and `sales`.
fn names(source: &str) -> (String, String) {
    let words = words(source);
    let starts_plain = words
        .first()
        .and_then(|word| word.chars().next())
        .is_some_and(char::is_alphabetic);
    if !starts_plain {
        return ("Row".to_string(), "data".to_string());
    }
    let capital = |word: &String| {
        let mut letters = word.chars();
        let first = letters
            .next()
            .map(|first| first.to_uppercase().collect::<String>());
        first.unwrap_or_default() + letters.as_str()
    };
    let ty: String = words.iter().map(capital).collect();
    // A table named as a keyword or a built-in function would get in its way.
    let table = words.join("_");
    let taken = Name(&table).to_string() != table || crate::help::entry(&table).is_some();
    match taken {
        true => (ty, "data".to_string()),
        false => (ty, table),
    }
}

/// The program text for a guess: notes, the row type, and the call that reads the file.
fn render(file: &str, known: &Known, guess: &Guess) -> String {
    let source = match known.table.as_deref() {
        // Of the way to a list, the last name says what is in it.
        Some(list) if guess.format == Format::Json => {
            let mut names = list.rsplit(['.', '[', ']', '"', '\'']);
            names.find(|name| !name.is_empty()).unwrap_or(list)
        }
        Some(table) => table,
        None => file,
    };
    let (ty, table) = names(source);
    let mut text = String::new();
    if let Some(rows) = guess.sampled {
        text.push_str(&format!(
            "// The types are those of the first {rows} rows of a file; later rows may not fit \
             them.\n"
        ));
    }
    for note in &guess.notes {
        text.push_str(&format!("// {}\n", visible(note)));
    }
    if !guess.sheets.is_empty() {
        let sheets: Vec<String> = guess
            .sheets
            .iter()
            .map(|sheet| Quoted(sheet).to_string())
            .collect();
        text.push_str(&format!(
            "// The other sheets of the workbook: {}\n",
            sheets.join(", ")
        ));
    }
    text.push_str(&format!("type {ty} = {{\n"));
    for field in &guess.fields {
        text.push_str(&format!("  {}: {},\n", Name(&field.name), field.ty));
    }
    text.push_str("}\n\n");

    let mut call = Quoted(file).to_string();
    if let Some(query) = &guess.query {
        call.push_str(&format!(", {}", Quoted(query)));
    }
    let mut option = |name: &str, value: &dyn std::fmt::Display| {
        call.push_str(&format!(", {name} = {value}"));
    };
    if guess.format == Format::Excel
        && let Some(sheet) = &known.table
    {
        option("sheet", &Quoted(sheet));
    }
    if let Some(rows) = &guess.rows {
        option("rows", &Quoted(rows));
    }
    if guess.format == Format::Csv {
        if guess.delimiter != b',' {
            option(
                "delimiter",
                &Quoted(&char::from(guess.delimiter).to_string()),
            );
        }
        if let Some(encoding) = known.encoding.or(guess.encoding) {
            option("encoding", &Quoted(&encoding.name().to_ascii_lowercase()));
        }
    }
    if matches!(guess.format, Format::Csv | Format::Excel) {
        if known.no_header {
            option("header", &false);
        }
        if known.skip > 0 {
            option("skip", &known.skip);
        }
        if !guess.nulls.is_empty() {
            let nulls = guess.nulls.iter().map(|null| Quoted(null).to_string());
            let nulls: Vec<String> = nulls.collect();
            option("nulls", &format!("[{}]", nulls.join(", ")));
        }
    }
    let spelling = &guess.spelling;
    if let Some(mark) = spelling.decimal {
        option("decimal", &Quoted(&mark.to_string()));
    }
    let forms = [&spelling.date, &spelling.datetime];
    for (form, name) in forms.iter().zip(["date_format", "datetime_format"]) {
        if let Some(form) = form {
            option(name, &Quoted(form.text()));
        }
    }
    if forms.iter().any(|form| {
        form.as_ref()
            .is_some_and(|form| form.era() == Era::Buddhist)
    }) {
        option("era", &Quoted("buddhist"));
    }
    if let Some(zone) = &guess.zone {
        option("zone", &Quoted(zone));
    }
    let read = guess.format.reader();
    text.push_str(&format!("let {table} = {read}<{ty}>({call})\n"));
    text
}

/// Whether a text is a program of one type and one variable. The names in it come from a file
/// that anyone may have written, and must not become any other part of a program.
fn is_one_table(program: &str) -> bool {
    let parsed = biggo_syntax::parse(program, &mut Interner::new());
    let statements = parsed.ast.stmts.iter().map(|stmt| &stmt.kind);
    let statements: Vec<_> = statements.collect();
    parsed.diagnostics.is_empty()
        && matches!(
            statements[..],
            [StmtKind::Type { .. }, StmtKind::Let { .. }]
        )
}

pub fn command(args: &[&str]) -> u8 {
    let (file, known) = match request(args) {
        Ok(request) => request,
        Err(message) => {
            eprintln!("biggo infer: {message}\n\n{USAGE}");
            return 2;
        }
    };
    // The path is shown with `/`, which is also how a program can name it on every system.
    let shown = shown_path(file);
    match infer(Path::new(file), &shown, &known) {
        Ok(guess) => {
            let program = render(&shown, &known, &guess);
            if !is_one_table(&program) {
                eprintln!("biggo infer: the names in {shown} cannot be written in a program");
                return 1;
            }
            print!("{program}");
            0
        }
        Err(err) => {
            eprintln!("biggo infer: {}", visible(&err.message));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_from_the_file() {
        let named = |path| names(path);
        assert_eq!(named("data/sales.csv"), ("Sales".into(), "sales".into()));
        assert_eq!(
            named("monthly-sales 2026.tsv"),
            ("MonthlySales2026".into(), "monthly_sales_2026".into())
        );
        assert_eq!(named("2026.csv"), ("Row".into(), "data".into()));
        // `count` and `type` mean something already.
        assert_eq!(named("type.csv"), ("Type".into(), "data".into()));
        assert_eq!(named("count.csv"), ("Count".into(), "data".into()));
        assert_eq!(named("ยอดขาย.csv"), ("ยอดขาย".into(), "ยอดขาย".into()));
        assert_eq!(named("sales/*.csv"), ("Sales".into(), "sales".into()));
        assert_eq!(named("*.csv"), ("Row".into(), "data".into()));
        assert_eq!(named("sales.csv.gz"), ("Sales".into(), "sales".into()));
        assert_eq!(named("sales/*.csv.zst"), ("Sales".into(), "sales".into()));
    }

    #[test]
    fn the_command_line_says_what_is_known() {
        let (file, known) =
            request(&["a.csv", "--delimiter", "tab", "--skip", "2", "--no-header"]).unwrap();
        assert_eq!(
            (file, known.delimiter, known.skip, known.no_header),
            ("a.csv", Some(b'\t'), 2, true)
        );
        let (file, known) = request(&["shop.db", "orders"]).unwrap();
        assert_eq!((file, known.table.as_deref()), ("shop.db", Some("orders")));
        assert_eq!(request(&[]).err().unwrap(), "expected a file");
        let several = request(&["a.csv", "b.csv"]).err().unwrap();
        assert!(several.contains("by a pattern in quotes"), "{several}");
        let (_, known) = request(&["a.csv", "--nulls", "n/k, TBD"]).unwrap();
        assert_eq!(known.nulls, ["n/k", "TBD"]);
        assert_eq!(
            request(&["a.csv", "--skip"]).err().unwrap(),
            "`--skip` needs a number of lines after it"
        );
        assert_eq!(
            request(&["a.csv", "--wat"]).err().unwrap(),
            "unknown option `--wat`"
        );
        assert!(request(&["a.csv", "--encoding", "klingon"]).is_err());
    }
}
