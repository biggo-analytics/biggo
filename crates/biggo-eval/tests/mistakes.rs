//! What an editor is told of the names in a program with a mistake: every name that is said to be
//! certain stands for what it stands for in the program without it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use biggo_eval::Session;
use biggo_syntax::ast::StmtKind;
use biggo_syntax::{Name, Span, TokenKind};
use biggo_types::{Index, NameKind, Use, builtin_names};

/// Numbers that look like chance, the same in every run.
fn chance(mut seed: u64) -> impl FnMut(usize) -> usize {
    move |limit| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize % limit
    }
}

/// How many mistakes are tried in each program. `BIGGO_MISTAKES=1000` tries more of them than
/// there is time for every day.
fn rounds() -> usize {
    let rounds = std::env::var("BIGGO_MISTAKES").ok();
    rounds.map_or(12, |rounds| rounds.parse().expect("a number of mistakes"))
}

fn index(folder: &Path, text: &str) -> Index {
    let mut session = Session::new(Vec::new());
    session.vm().set_base_dir(folder);
    session.index(text)
}

/// The program with a function for each of its columns that has the name of the column. It is
/// what a name stands for where it is wrongly taken for something else than a column.
fn with_functions(folder: &Path, text: &str) -> String {
    let whole = index(folder, text);
    let names = |column: bool| {
        let uses = whole.uses.iter();
        let uses = uses.filter(move |name| (name.kind == NameKind::Column) == column);
        uses.map(|name| &*name.name).collect::<BTreeSet<_>>()
    };
    let (columns, others) = (names(true), names(false));
    let mut free: Vec<&str> = columns.difference(&others).copied().collect();
    free.retain(|name| !builtin_names().contains(name));
    let functions = free.iter();
    let functions = functions.map(|name| format!("fn {}() {{ 0 }}\n", Name(name)));
    let imports = whole.input.ast.stmts.iter();
    let imports = imports.filter(|stmt| matches!(stmt.kind, StmtKind::Import { .. }));
    let at = imports.map(|stmt| stmt.span.end as usize).max();
    let (before, after) = text.split_at(at.unwrap_or(0));
    format!("{before}\n{}{after}", functions.collect::<String>())
}

/// The places in the program that a mistake can take. Without a declaration it would be another
/// program: a name stays where it is declared, and so does what is before a `=` or a `:`, which
/// gives a column or a field its name.
fn places(whole: &Index, text: &str) -> Vec<(TokenKind, Span)> {
    let declares = |name: &&Use| {
        let declared = name.declared.as_ref();
        declared.is_some_and(|at| at.input.name.is_empty() && at.span == name.span)
    };
    let declared = whole.uses.iter().filter(declares);
    let declared: BTreeSet<u32> = declared.map(|name| name.span.start).collect();
    let tokens = biggo_syntax::lex(text).tokens;
    let pairs = tokens.windows(2).filter(|pair| {
        use TokenKind::{Colon, Date, Decimal, Eq, Float, Ident, Int, Str};
        match pair[0].kind {
            Ident => !matches!(pair[1].kind, Eq | Colon) && !declared.contains(&pair[0].span.start),
            Int | Float | Decimal | Str | Date => true,
            _ => false,
        }
    });
    pairs.map(|pair| (pair[0].kind, pair[0].span)).collect()
}

/// The programs in the folders that pass, each with its folder and its name.
fn programs() -> Vec<(PathBuf, String, String)> {
    let mut above = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors();
    let root = above.nth(2).unwrap();
    let mut programs = Vec::new();
    for folder in ["testdata/run", "bench/tpch"] {
        let folder = root.join(folder);
        for entry in std::fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "bgo") {
                let text = std::fs::read_to_string(&path).unwrap();
                if index(&folder, &text).errors.is_empty() {
                    let name = path.file_name().unwrap().to_string_lossy();
                    programs.push((folder.clone(), name.to_string(), text));
                }
            }
        }
    }
    programs.sort();
    programs
}

#[test]
fn a_mistake_does_not_change_what_other_names_are() {
    // How many names there were beside a mistake, and how many of them were certain.
    let (mut all, mut certain) = (0, 0);
    let mut wrong = Vec::new();
    for (number, (folder, file, text)) in programs().into_iter().enumerate() {
        let text = with_functions(&folder, &text);
        let whole = index(&folder, &text);
        assert!(whole.errors.is_empty(), "{file}: {:?}", whole.errors);
        let places = places(&whole, &text);
        if places.is_empty() {
            continue;
        }
        let mut below = chance(number as u64);
        for _ in 0..rounds() {
            let (kind, place) = places[below(places.len())];
            // A name that nothing has, or a value that is of no use there.
            let mistake = match kind != TokenKind::Ident && below(2) == 0 {
                true => "{ no: 1 }",
                false => "nothing_at_all",
            };
            let (before, after) = (&text[..place.start as usize], &text[place.end as usize..]);
            let broken = index(&folder, &format!("{before}{mistake}{after}"));
            let end = place.start + mistake.len() as u32;
            // Where something is in the program without the mistake.
            let there = |span: Span| {
                let at = |at: u32| match at >= end {
                    true => at - end + place.end,
                    false => at,
                };
                Span::new(at(span.start), at(span.end))
            };
            let declared = |name: &Use, broken: bool| {
                let at = name.declared.as_ref()?;
                let moved = broken && at.input.name.is_empty();
                let span = if moved { there(at.span) } else { at.span };
                Some((at.input.name.clone(), span))
            };
            for name in &broken.uses {
                let itself = (place.start..end).contains(&name.span.start);
                all += usize::from(!itself);
                if itself || !name.sure {
                    continue;
                }
                certain += 1;
                let start = there(name.span).start;
                let known = whole
                    .uses
                    .binary_search_by_key(&start, |name| name.span.start);
                let known = known.ok().map(|at| &whole.uses[at]);
                let same = known.is_some_and(|known| {
                    known.kind == name.kind && declared(known, false) == declared(name, true)
                });
                if !same {
                    let line = text[..place.start as usize].matches('\n').count();
                    wrong.push(format!(
                        "{file}: `{}` is a {:?} with `{mistake}` for `{}` in line {}: {}",
                        name.name,
                        name.kind,
                        &text[place.range()],
                        line + 1,
                        text.lines().nth(line).unwrap_or("").trim()
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(certain * 10 > all * 9, "{certain} of {all}");
}
