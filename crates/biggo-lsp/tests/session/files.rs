//! The files that the server looks into: which they are, and what is in them now.

use std::path::PathBuf;

use serde_json::{Value, json};

use super::names::{SHOP, place};
use super::{exchange, open_as, reports, request, talk, uri_of, wait};

/// A folder of its own for a test, which is gone after it.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let folder = std::env::temp_dir().join(format!("biggo-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        Folder(folder)
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // A running language server must see a complete save, including on a busy machine.
        let next = path.with_extension("bgo.tmp");
        std::fs::write(&next, text).unwrap();
        std::fs::rename(next, path).unwrap();
    }

    fn uri(&self, name: &str) -> String {
        uri_of(&self.0.join(name))
    }

    fn open(&self, name: &str, text: &str) -> Value {
        open_as(&self.uri(name), text)
    }

    /// Asks for another name for what stands at a line and a character of a file.
    fn rename(&self, name: &str, at: (u32, u32), wanted: &str) -> Value {
        let params = json!({
            "textDocument": { "uri": self.uri(name) },
            "position": { "line": at.0, "character": at.1 },
            "newName": wanted,
        });
        request(9, "textDocument/rename", params)
    }

    /// What the server answers last: the files that change, each with the places as in `3:5`,
    /// counted from 1, or the reason why there are none.
    fn changes(&self, messages: Vec<Value>) -> Result<Vec<(String, Vec<String>)>, String> {
        let answer = exchange(messages).pop().unwrap();
        if let Some(message) = answer["error"]["message"].as_str() {
            return Err(message.to_string());
        }
        let changes = answer["result"]["changes"].as_object().unwrap().iter();
        let folder = format!("{}/", uri_of(&self.0));
        let changes = changes.map(|(uri, edits)| {
            let file = uri.strip_prefix(&folder).unwrap_or(uri);
            let edits = edits.as_array().unwrap().iter();
            (file.to_string(), edits.map(place).collect())
        });
        Ok(changes.collect())
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

/// Files with the places that change in them, as `Folder::changes` gives them.
fn at(files: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
    let files = files.iter().map(|(file, places)| {
        let places = places.iter().map(|place| format!(":{place}"));
        (file.to_string(), places.collect())
    });
    files.collect()
}

/// Files that the editor does not have open are looked for in its folders, and it is told
/// about them by paths that it can open.
#[test]
fn files_that_are_not_open_change_too() {
    let folder = Folder::new("names");
    folder.write("lib/shop.bgo", SHOP);
    folder.write("a b/report.bgo", "import \"../lib/shop.bgo\"\nprint(rate)");
    folder.write("target/old.bgo", "import \"../lib/shop.bgo\"\nprint(rate)");
    folder.write("other.bgo", "let rate = 1");
    // The editor has a newer text of this one, which no longer uses the name.
    folder.write("main.bgo", "import \"lib/shop.bgo\"\nprint(rate)");
    let asked = |folders: Value| {
        let changes = folder.changes(vec![
            request(1, "initialize", folders),
            folder.open("lib/shop.bgo", SHOP),
            folder.open("main.bgo", "import \"lib/shop.bgo\"\n"),
            folder.rename("lib/shop.bgo", (2, 4), "share"),
        ]);
        changes.unwrap()
    };
    let root = uri_of(&folder.0);
    let both = at(&[("a%20b/report.bgo", &["2:7"]), ("lib/shop.bgo", &["3:5"])]);
    let folders = json!([{ "uri": root, "name": "work" }]);
    assert_eq!(asked(json!({ "workspaceFolders": folders })), both);
    assert_eq!(asked(json!({ "rootUri": root })), both);
    assert_eq!(asked(json!({ "rootUri": null })), both[1..]);
}

/// A program can use a name through a file that the editor does not know of.
#[test]
fn files_in_between_are_found() {
    let folder = Folder::new("between");
    folder.write("lib/shop.bgo", "let rate = 7\n");
    folder.write(
        "lib/near.bgo",
        "import \"shop.bgo\"\nlet double = rate * 2\n",
    );
    folder.write("work/main.bgo", "import \"../lib/near.bgo\"\nprint(rate)\n");
    let main = "import \"../lib/near.bgo\"\nprint(rate)\n";
    let all = at(&[
        ("lib/near.bgo", &["2:14"]),
        ("lib/shop.bgo", &["1:5"]),
        ("work/main.bgo", &["2:7"]),
    ]);
    let open = folder.open("work/main.bgo", main);
    let rename = folder.rename("work/main.bgo", (1, 8), "share");
    assert_eq!(folder.changes(vec![open.clone(), rename]).unwrap(), all);
    let shop = folder.open("lib/shop.bgo", "let rate = 7\n");
    let rename = folder.rename("lib/shop.bgo", (0, 5), "share");
    let changes = folder.changes(vec![open.clone(), shop.clone(), rename]);
    assert_eq!(changes.unwrap(), all);

    // A name that no other file can use does not depend on what is wrong with one.
    let broken = "import \"../lib/shop.bgo\" as\nprint(part + double)";
    let rename = folder.rename("lib/shop.bgo", (0, 18), "half");
    let changes = folder.changes(vec![
        open,
        folder.open("work/new.bgo", broken),
        folder.open("lib/shop.bgo", "let rate = { let part = 3\n part + 4 }\n"),
        rename,
    ]);
    let own = at(&[("lib/shop.bgo", &["1:18", "2:2"])]);
    assert_eq!(changes.unwrap(), own);
}

/// The mistake can be in the import itself, so that nobody knows what the names stand for.
#[test]
fn an_import_with_a_mistake_is_not_passed_over() {
    let folder = Folder::new("imports");
    let refused = |line: u32| {
        Err(format!(
            "`main.bgo` has mistakes, and `rate` in line {line} may be this name too; mend them \
             first"
        ))
    };
    let only_shop = Ok(at(&[("shop.bgo", &["1:5"])]));
    let cases = [
        (
            "import \"shop.bgo\" as shop x\nprint(shop.rate)",
            refused(2),
        ),
        ("import \"shop.bgo\" as\nprint(shop.rate)", refused(2)),
        ("import shop.bgo\"\nprint(rate)", refused(2)),
        ("import \"shop.bgo\nprint(rate)", refused(2)),
        ("imprt \"shop.bgo\"\nprint(1 + rate)", refused(2)),
        (
            "let a = \"\"\"\nimport \"shop.bgo\"\n\"\" + 1\nprint(rate)",
            refused(4),
        ),
        // These cannot mean the name in the other file.
        (
            "import \"shop.bgo\" as shop x\nlet rate = 2\nprint(rate)",
            only_shop.clone(),
        ),
        (
            "import \"shop.bgo\" as shop x\nlet r = { rate: 2 }\nprint(r.rate)",
            only_shop.clone(),
        ),
        ("let a = (1\nprint(rate)", only_shop.clone()),
    ];
    for (main, expected) in cases {
        let changes = folder.changes(vec![
            folder.open("shop.bgo", "let rate = 7\n"),
            folder.open("main.bgo", main),
            folder.rename("shop.bgo", (0, 5), "share"),
        ]);
        assert_eq!(changes, expected, "{main}");
    }
}

/// Nobody tells the server when a file changes that is not open. What it says is about the text
/// that there is now, and so it is where the program that uses the file has a mistake.
#[test]
fn a_file_that_changes_is_read_again() {
    let folder = Folder::new("disk");
    let versions = [
        ("let rate = 7\nlet cost = 100\n", ":1:5"),
        ("let cost = 100\nlet rate = 7\n", ":2:5"),
        ("let rate = 1", ":1:5"),
    ];
    let programs = [
        "import \"shop.bgo\"\nprint(rate)\n",
        "import \"shop.bgo\"\nprint(rate)\nprint(\n",
        "import \"shop.bgo\"\nprint(rate)\nimport \"no.bgo\"\n",
        "import \"shop.bgo\"\nprint(rate)\nlet share = no\n",
    ];
    for (main, open) in programs
        .iter()
        .flat_map(|main| [(main, false), (main, true)])
    {
        folder.write("shop.bgo", versions[0].0);
        talk(|server| {
            server.tell(folder.open("main.bgo", main));
            for (shop, place_of_rate) in versions {
                match open {
                    true => server.tell(folder.open("shop.bgo", shop)),
                    false => folder.write("shop.bgo", shop),
                }
                let mut request = folder.rename("main.bgo", (1, 8), "price");
                let answer = server.ask(request.clone()).pop().unwrap();
                let changes = &answer["result"]["changes"][folder.uri("shop.bgo")];
                let changed: Vec<String> = changes.as_array().unwrap().iter().map(place).collect();
                assert_eq!(changed, [place_of_rate], "{main}");
                request["method"] = json!("textDocument/definition");
                let answer = server.ask(request).pop().unwrap();
                let declared = folder.uri("shop.bgo") + place_of_rate;
                assert_eq!(place(&answer["result"]), declared, "{main}");
            }
        });
    }
}

/// The errors of an open program are those that it has with the files as they are now.
#[test]
fn errors_follow_the_files_on_the_disk() {
    let folder = Folder::new("errors");
    folder.write("lib/rates.bgo", "let rate = 7");
    folder.write("shop.bgo", "import \"lib/rates.bgo\"\nlet cost = rate * 2");
    talk(|server| {
        server.tell(folder.open("main.bgo", "import \"shop.bgo\"\nprint(cost + rate)"));
        // What the server has said of the errors since it was asked the last time.
        let mut errors = || {
            let replies = server.ask(wait());
            let reports = reports(&replies).into_iter();
            reports
                .map(|(_, errors)| errors.join(", "))
                .collect::<Vec<_>>()
        };
        assert_eq!(errors(), [""]);
        assert_eq!(errors(), [""; 0]);
        folder.write("lib/rates.bgo", "let rates = 7");
        let shop = folder.0.join("shop.bgo");
        let shop = biggo_syntax::shown_path(shop);
        assert_eq!(
            errors(),
            [format!(
                "`{shop}` has errors: undefined name `rate`; did you mean `rates`?"
            )]
        );
        folder.write("lib/rates.bgo", "let rate = 70");
        assert_eq!(errors(), [""]);
        std::fs::remove_file(folder.0.join("shop.bgo")).unwrap();
        assert_eq!(errors(), [format!("there is no file `{shop}`")]);
        folder.write("shop.bgo", "let cost = 1\nlet rate = 2");
        assert_eq!(errors(), [""]);
    });
}

/// The byte order mark that a file begins with is no part of its first line for an editor.
#[test]
fn a_file_with_a_byte_order_mark_has_the_same_places() {
    let folder = Folder::new("mark");
    folder.write("shop.bgo", "\u{feff}let rate = 7");
    let main = "import \"shop.bgo\"\nprint(rate)\n";
    let changes = folder.changes(vec![
        folder.open("main.bgo", main),
        folder.rename("main.bgo", (1, 8), "share"),
    ]);
    let both = at(&[("main.bgo", &["2:7"]), ("shop.bgo", &["1:5"])]);
    assert_eq!(changes.unwrap(), both);
}

/// Some systems find a file by more than one name, and there can be links to it.
#[test]
fn a_file_is_one_however_its_path_is_written() {
    let folder = Folder::new("one");
    folder.write("shop é.bgo", "let rate = 7\n");
    let mut names = vec!["shop é.bgo", "SHOP é.bgo", "shop e\u{301}.bgo"];
    #[cfg(unix)]
    {
        let link = folder.0.join("link.bgo");
        std::os::unix::fs::symlink(folder.0.join("shop é.bgo"), link).unwrap();
        names.push("link.bgo");
    }
    names.retain(|name| folder.0.join(name).exists());
    let import = |name: &str| format!("import \"{name}\"\nprint(rate)\n");
    for (number, name) in names.iter().enumerate() {
        folder.write(&format!("use {number}.bgo"), &import(name));
    }
    let shown = json!([{ "uri": uri_of(&folder.0), "name": "work" }]);
    let show = || request(1, "initialize", json!({ "workspaceFolders": shown }));
    let asked = |messages: Vec<Value>| {
        let changes = folder.changes(messages).unwrap();
        let used = changes
            .iter()
            .filter(|(file, _)| file.starts_with("use"))
            .count();
        assert_eq!(used, names.len(), "{changes:?}");
        // The edits of the file itself are there once.
        assert_eq!(changes.len(), names.len() + 1, "{changes:?}");
        let mut changes = changes.into_iter();
        changes.find(|(file, _)| !file.starts_with("use")).unwrap()
    };
    for (number, name) in names.iter().enumerate() {
        // From a program that names the file so, and from the file, opened under that name.
        let main = format!("use {number}.bgo");
        let messages = vec![
            show(),
            folder.open(&main, &import(name)),
            folder.rename(&main, (1, 8), "share"),
        ];
        assert_eq!(asked(messages).1, [":1:5"]);
        let messages = vec![
            show(),
            // The editor has a newer text.
            folder.open(name, "let cost = 1\nlet rate = 7\n"),
            folder.rename(name, (1, 5), "share"),
        ];
        let (file, places) = asked(messages);
        assert_eq!(places, [":2:5"]);
        assert_eq!(format!("{}/{file}", uri_of(&folder.0)), folder.uri(name));
    }
}

/// A text that is not in a file yet can use a name too. Nothing can use one of its own.
#[test]
fn a_text_without_a_file_changes_too() {
    let folder = Folder::new("untitled");
    folder.write("shop.bgo", "let rate = 7\n");
    let shop = biggo_syntax::shown_path(folder.0.join("shop.bgo"));
    let new = "untitled:Untitled-1";
    let text = format!("import \"{shop}\"\nlet own = rate\nprint(own)\n");
    let messages = |rename: Value| {
        vec![
            open_as(new, &text),
            open_as("untitled:Untitled-2", "let own = 2\nprint(own)"),
            folder.open("shop.bgo", "let rate = 7\n"),
            rename,
        ]
    };
    let changes = folder.changes(messages(folder.rename("shop.bgo", (0, 5), "share")));
    assert_eq!(
        changes.unwrap(),
        at(&[("shop.bgo", &["1:5"]), (new, &["2:11"])])
    );
    let mut rename = folder.rename("shop.bgo", (1, 5), "mine");
    rename["params"]["textDocument"]["uri"] = json!(new);
    let changes = folder.changes(messages(rename));
    assert_eq!(changes.unwrap(), at(&[(new, &["2:5", "3:7"])]));
}
