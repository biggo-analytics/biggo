//! The reference entry of a built-in function, for `biggo help <name>` and `:help <name>` in
//! the REPL. The entries are the rows of the tables in `docs/06-builtins.md`, which is built
//! into the executable, so the terminal and the documentation say the same thing.

use biggo_lsp::Entry;
use biggo_syntax::TokenKind;

const REFERENCE: &str = include_str!("../../../docs/06-builtins.md");

const MORE: &str = "https://github.com/biggo-analytics/biggo/blob/main/docs/06-builtins.md";

/// The cells of a line that is a row of a table.
fn cells(line: &str) -> Option<Vec<String>> {
    let row = line.trim().strip_prefix('|')?.strip_suffix('|')?;
    let mut cells = vec![String::new()];
    let mut chars = row.chars().peekable();
    while let Some(ch) = chars.next() {
        let cell = cells.last_mut().expect("there is always a cell being read");
        match ch {
            // A bar that belongs to the text of a cell is written `\|`.
            '\\' if chars.peek() == Some(&'|') => {
                cell.push('|');
                chars.next();
            }
            '|' => cells.push(String::new()),
            _ => cell.push(ch),
        }
    }
    Some(cells.iter().map(|cell| cell.trim().to_string()).collect())
}

/// The functions that the first cell of a row describes, as in "`trim(s)`, `trim(s, chars)`".
fn names(signatures: &str) -> impl Iterator<Item = &str> {
    let code = signatures.split('`').skip(1).step_by(2);
    code.filter_map(|code| {
        let word = |ch: char| ch.is_ascii_alphanumeric() || ch == '_';
        let end = code.find(|ch| !word(ch)).unwrap_or(code.len());
        // Not an operator such as `a ?? b`, nor an index such as `xs[i]`.
        let call = matches!(code[end..].chars().next(), None | Some('(' | '<'));
        (end > 0 && call).then(|| &code[..end])
    })
}

/// The section whose rows are about the words and signs of the language, not functions.
const SYNTAX: &str = "Keywords and operators";

/// The keywords, the operators and the quotes in the first cell of a row of `SYNTAX`.
fn symbols(forms: &str) -> impl Iterator<Item = &str> {
    let code = forms.split('`').skip(1).step_by(2);
    code.flat_map(|code| code.split([' ', '(', ',']))
        .filter_map(|word| {
            // `f"{x}` begins with the quotes of a string, `f"`.
            let letter = usize::from(word.starts_with(['f', 'r']));
            let quotes = word[letter..].chars().take_while(|ch| *ch == '"').count();
            if quotes > 0 {
                return Some(&word[..letter + quotes]);
            }
            let known = TokenKind::of_word(word) != TokenKind::Ident;
            let sign = !word.is_empty() && !word.contains(|ch: char| ch.is_alphanumeric());
            (known || sign).then_some(word)
        })
}

/// The rows of the reference that describe functions, or the words and signs of the language:
/// the section each is in, the headings of its table, and its cells.
fn rows() -> impl Iterator<Item = (&'static str, Vec<String>, Vec<String>)> {
    let mut section = "";
    let mut headings: Vec<String> = Vec::new();
    REFERENCE.lines().filter_map(move |line| {
        if let Some(title) = line.strip_prefix("## ").or(line.strip_prefix("### ")) {
            section = title;
        }
        let Some(row) = cells(line) else {
            headings.clear();
            return None;
        };
        if headings.is_empty() {
            headings = row;
            return None;
        }
        let described = section == SYNTAX || names(&row[0]).next().is_some();
        described.then(|| (section, headings.clone(), row))
    })
}

/// A cell with only the text of its links.
fn unlinked(cell: &str) -> String {
    let mut text = String::new();
    let mut rest = cell;
    while let Some((before, link)) = rest.split_once('[') {
        let Some((label, after)) = link.split_once("](") else {
            break;
        };
        // An index such as `xs[i]` is no link.
        let Some((_, after)) = after
            .split_once(')')
            .filter(|_| !label.contains(['[', '`']))
        else {
            break;
        };
        text.push_str(before);
        text.push_str(label);
        rest = after;
    }
    text.push_str(rest);
    text
}

/// A cell as it is shown on a terminal: without the marks of code, and of a link only its text.
fn plain(cell: &str) -> String {
    unlinked(cell).replace('`', "")
}

/// What the reference says about the built-in function `name`, for an editor.
pub fn entries(name: &str) -> Vec<Entry> {
    let rows = rows().filter(|(section, _, row)| {
        *section != SYNTAX && names(&row[0]).any(|found| found == name)
    });
    let entries = rows.map(|(_, headings, row)| {
        let forms = row[0].split('`').skip(1).step_by(2);
        let meaning = headings.iter().zip(&row).skip(1).map(|(heading, cell)| {
            let cell = unlinked(cell);
            match heading.as_str() {
                "Takes" | "Returns" => format!("{heading}: {cell}"),
                _ => cell,
            }
        });
        Entry {
            forms: forms.map(str::to_string).collect(),
            meaning: meaning.collect::<Vec<_>>().join("\n\n"),
        }
    });
    entries.collect()
}

/// What the reference says about the built-in function `name`, or about a keyword or an
/// operator, as text for a terminal. `None` if there is no such thing.
pub fn entry(name: &str) -> Option<String> {
    let mut text = String::new();
    let mut last = "";
    for (section, headings, row) in rows() {
        let found = match section {
            SYNTAX => symbols(&row[0]).any(|symbol| symbol == name),
            _ => names(&row[0]).any(|found| found == name),
        };
        if !found {
            continue;
        }
        if section != last {
            text.push_str(&format!("{section}:\n"));
            last = section;
        }
        text.push_str(&format!("  {}\n", row[0].replace('`', "")));
        for (heading, cell) in headings.iter().zip(&row).skip(1) {
            match heading.as_str() {
                "Takes" | "Returns" => {
                    text.push_str(&format!("    {heading}: {}\n", plain(cell)));
                }
                _ if section == SYNTAX => text.push_str(&format!("    {}\n", plain(cell))),
                _ => text.push_str(&format!("    {cell}\n")),
            }
        }
    }
    if text.is_empty() {
        return None;
    }
    text.push_str(&format!("\nThe full reference, with examples: {MORE}\n"));
    Some(text)
}

/// The sections of the reference in its order, each with its rows.
fn groups() -> Vec<(&'static str, Vec<Vec<String>>)> {
    let mut groups: Vec<(&str, Vec<Vec<String>>)> = Vec::new();
    for (section, _, row) in rows() {
        match groups.last_mut() {
            Some((last, rows)) if *last == section => rows.push(row),
            _ => groups.push((section, vec![row])),
        }
    }
    groups
}

/// The names of all built-in functions by group.
pub fn list() -> String {
    const WIDTH: usize = 80;
    let mut text = String::new();
    for (section, rows) in groups() {
        let mut found: Vec<&str> = Vec::new();
        for row in &rows {
            let filler = ["=", "{", "}", "...", "=>", "->", ")", "|", "_", "\""];
            let words: Vec<&str> = match section {
                SYNTAX => symbols(&row[0])
                    .filter(|symbol| !filler.contains(symbol))
                    .collect(),
                _ => names(&row[0]).collect(),
            };
            for name in words {
                if !found.contains(&name) {
                    found.push(name);
                }
            }
        }
        text.push_str(&format!("{section}:\n"));
        let mut line = String::from(" ");
        for name in found {
            if line.len() + 1 + name.len() > WIDTH {
                text.push_str(&format!("{line}\n"));
                line = String::from(" ");
            }
            line.push_str(&format!(" {name}"));
        }
        text.push_str(&format!("{line}\n"));
    }
    text.push_str(
        "\n`biggo help <name>` describes one of them, `biggo help --list <group>` those of a group.\n",
    );
    text
}

/// What each function does of the groups that have `wanted` in their names. The error names the
/// groups.
pub fn list_of(wanted: &str) -> Result<String, String> {
    let wanted = wanted.to_lowercase();
    let groups = groups();
    let mut text = String::new();
    for (section, rows) in &groups {
        if !section.to_lowercase().contains(&wanted) {
            continue;
        }
        text.push_str(&format!("{section}:\n"));
        for row in rows {
            let meaning = row.last().expect("a row has cells");
            text.push_str(&format!("  {}\n    {}\n", plain(&row[0]), plain(meaning)));
        }
    }
    if text.is_empty() {
        let names: Vec<&str> = groups.iter().map(|(section, _)| *section).collect();
        return Err(format!(
            "there is no group `{wanted}`; the groups are {}",
            names.join(", ")
        ));
    }
    Ok(text)
}

/// What to say when `name` is not a built-in function: the names that are close to it.
pub fn unknown(name: &str) -> String {
    if let Some(advice) = biggo_syntax::foreign::function(name) {
        return format!("there is no built-in function `{name}`; {advice}");
    }
    let mut close: Vec<String> = Vec::new();
    for (_, _, row) in rows() {
        for found in names(&row[0]) {
            // The same start, or one name inside the other.
            let start = name.len().min(found.len()).min(3);
            let alike = found.contains(name)
                || name.contains(found)
                || (start == 3 && found.as_bytes()[..3] == name.as_bytes()[..3]);
            if alike && !close.iter().any(|name| name == found) {
                close.push(found.to_string());
            }
        }
    }
    close.sort_unstable();
    match close.is_empty() {
        true => format!("there is no built-in function `{name}`"),
        false => format!(
            "there is no built-in function `{name}`; close to it: {}",
            close.join(", ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_split_into_cells() {
        let row = cells("| `a(x)` | `int` | one \\| two |").unwrap();
        assert_eq!(row, ["`a(x)`", "`int`", "one | two"]);
        assert_eq!(cells("not a row"), None);
    }

    #[test]
    fn an_editor_gets_the_forms_and_the_meaning() {
        let forms = ["substring(s, start)", "substring(s, start, length)"];
        let entry = &entries("substring")[0];
        assert_eq!(entry.forms, forms);
        assert!(entry.meaning.starts_with("Returns: `string`\n\nThe part"));
        // A row for each of its meanings, which can describe other functions with it.
        let forms: Vec<_> = entries("trim")
            .into_iter()
            .map(|entry| entry.forms)
            .collect();
        assert_eq!(forms.len(), 2);
        assert_eq!(forms[0], ["trim(s)", "trim_left(s)", "trim_right(s)"]);
        // No link leads anywhere from an editor.
        for name in biggo_types::builtin_names() {
            let entries = entries(name);
            assert!(!entries.is_empty(), "{name}");
            for Entry { forms, meaning } in entries {
                assert!(!forms.is_empty() && !meaning.contains("]("), "{meaning}");
                assert!(!meaning.contains("\\|"), "{meaning}");
            }
        }
        assert!(entries("match").is_empty());
        assert!(entries("nonesuch").is_empty());
    }

    #[test]
    fn a_cell_names_the_functions_it_describes() {
        let found: Vec<&str> = names("`trim(s)`, `trim(s, chars)`").collect();
        assert_eq!(found, ["trim", "trim"]);
        assert_eq!(
            names("`read_csv<T>(path)`").collect::<Vec<_>>(),
            ["read_csv"]
        );
        assert_eq!(names("`a ?? b`, `xs[i]`, `%Y`").count(), 0);
    }

    #[test]
    fn an_entry_has_the_signature_and_the_meaning() {
        let text = entry("substring").unwrap();
        let first = "string:\n  substring(s, start), substring(s, start, length)\n";
        assert!(text.starts_with(first), "{text}");
        assert!(text.contains("    Returns: string\n"), "{text}");
        // A name with several meanings has one entry for each.
        let text = entry("sum").unwrap();
        assert!(
            text.contains("Aggregate:\n") && text.contains("Lists and maps:\n"),
            "{text}"
        );
        assert_eq!(entry("nonesuch"), None);
    }

    #[test]
    fn the_words_and_signs_of_the_language_have_entries() {
        let signs = [
            "??", "|>", "+", "-", "*", "/", "%", "==", "!=", "<", "<=", ">", ">=", "f\"", "r\"",
            "\"\"\"", "f\"\"\"",
        ];
        let words = TokenKind::KEYWORDS.iter().map(|(word, _)| *word);
        for name in words.chain(signs) {
            let text = entry(name).unwrap_or_else(|| panic!("`{name}` has no entry"));
            assert!(text.starts_with(SYNTAX), "{name}: {text}");
        }
        assert!(
            entry("if")
                .unwrap()
                .contains("    a or b, by a condition. It works on columns too\n")
        );
        // A name that a form only takes as an example has none.
        assert_eq!(entry("condition"), None);
    }

    #[test]
    fn functions_are_listed_by_group() {
        let list = list();
        assert!(list.contains("\nstring:\n  length lower "), "{list}");
        assert!(list.contains("Keywords and operators:\n  let fn type import if else match"));
        assert!(list.lines().all(|line| line.len() <= 90), "{list}");
        let named = |name: &str| list.split_whitespace().any(|word| word == name);
        let missing = |name: &&str| !named(name);
        let missing: Vec<&str> = biggo_types::builtin_names()
            .into_iter()
            .filter(missing)
            .collect();
        assert!(missing.is_empty(), "{missing:?}");

        let dates = list_of("dates").unwrap();
        assert!(dates.starts_with("Dates and times:\n  "), "{dates}");
        assert!(dates.contains("\n  start_of_week(d)"), "{dates}");
        let wrong = list_of("colours").unwrap_err();
        assert!(
            wrong.contains("the groups are null, Numbers, Codes and ranges, string"),
            "{wrong}"
        );
    }

    #[test]
    fn an_unknown_name_gets_the_names_close_to_it() {
        assert!(unknown("substr").contains("substring"));
        assert!(unknown("months").contains("close to it: add_months, "));
        assert_eq!(
            unknown("group_by"),
            "there is no built-in function `group_by`; `group(x)` groups the rows"
        );
        assert_eq!(unknown("zzzz"), "there is no built-in function `zzzz`");
    }
}
