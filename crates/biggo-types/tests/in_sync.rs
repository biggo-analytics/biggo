//! The editor support and the reference documentation repeat facts about the language; these
//! tests fail when they drift apart from it.

use std::fs;

fn project_file(path: &str) -> String {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../");
    fs::read_to_string(format!("{root}{path}")).unwrap()
}

/// The reference lists every built-in function, written as a call or as a name.
#[test]
fn the_reference_documents_every_builtin_function() {
    let reference = project_file("docs/06-builtins.md");
    for name in biggo_types::builtin_names() {
        let listed = [
            format!("`{name}("),
            format!("`{name}<"),
            format!("`{name}`"),
        ];
        assert!(
            listed.iter().any(|form| reference.contains(form)),
            "`{name}` is missing from docs/06-builtins.md"
        );
    }
}

/// The names of the functions in the table under a heading of the reference.
fn listed_under(reference: &str, heading: &str) -> Vec<String> {
    let (_, section) = reference.split_once(&format!("\n## {heading}\n")).unwrap();
    let section = section.split("\n## ").next().unwrap();
    let mut names = Vec::new();
    for row in section.lines().filter(|line| line.starts_with("| `")) {
        let calls = row.split('|').nth(1).unwrap();
        for call in calls.split('`').skip(1).step_by(2) {
            let end = call.find(|c: char| !c.is_alphanumeric() && c != '_');
            names.push(call[..end.unwrap_or(call.len())].to_string());
        }
    }
    names
}

/// The page on tables says that it covers every operation, so it names them all.
#[test]
fn the_page_on_tables_names_every_operation() {
    let reference = project_file("docs/06-builtins.md");
    let page = project_file("docs/04-tables.md");
    for (heading, least) in [
        ("Aggregate", 25),
        ("Window function", 25),
        ("Table operations", 28),
        ("Summaries and statistics", 3),
    ] {
        let names = listed_under(&reference, heading);
        assert!(names.len() >= least, "{heading}: only {names:?}");
        for name in names.iter().filter(|name| *name != "any aggregate") {
            let named = page.contains(&format!("{name}(")) || page.contains(&format!("`{name}`"));
            assert!(named, "`{name}` is missing from docs/04-tables.md");
        }
    }
}

/// The grammar highlights built-in functions by name, so it has to list them all.
#[test]
fn the_grammar_lists_every_builtin_function() {
    let grammar = project_file("editors/vscode/syntaxes/biggo.tmLanguage.json");
    let names = biggo_types::builtin_names();
    assert!(names.len() > 90, "only {} built-in functions", names.len());
    for name in names {
        let listed = [
            format!("({name}|"),
            format!("|{name}|"),
            format!("|{name})"),
        ];
        assert!(
            listed.iter().any(|form| grammar.contains(form)),
            "`{name}` is missing from the grammar"
        );
    }
    // The script that writes the list can also find too much, such as a hidden function.
    let list = grammar.split("support.function.biggo").nth(1).unwrap();
    let list = list.split_once("\\\\b(").unwrap().1;
    for name in list.split(')').next().unwrap().split('|') {
        let known = biggo_types::builtin_names().contains(&name);
        assert!(known, "the grammar takes `{name}` for a built-in function");
    }
}
