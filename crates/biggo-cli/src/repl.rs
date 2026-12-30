use std::io::{self, BufRead, IsTerminal};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;

use biggo_eval::{Outcome, Session};
use biggo_types::Use;
use rustyline::DefaultEditor;
use rustyline::error::ReadlineError;

use crate::{help, signals};

const NAME: &str = "<repl>";

const COMMANDS: &str = "\
:help            this list
:help <name>     what a built-in function, a keyword or an operator does, or how the program
                 declares the name, with the comment above it
:type <expr>     the type of an expression, without running it; for a table, its columns
:reset           forget every variable, function and type, as in a new session
:quit            leave (also Ctrl-D)
";

/// What asking for a line gave.
enum Line {
    Text(String),
    /// Ctrl-C, which drops the entry being typed.
    Cancelled,
    End,
}

/// Where the lines of a session come from.
enum Input {
    /// A terminal, where a line can be edited and the arrow keys bring back earlier entries,
    /// those of earlier sessions too.
    Terminal(Box<DefaultEditor>),
    /// A pipe or a file. No prompt is shown, so piped input gives clean output.
    Piped(io::Lines<io::StdinLock<'static>>),
}

/// The file that keeps entries from one session to the next.
fn history_file() -> Option<PathBuf> {
    Some(std::env::home_dir()?.join(".biggo_history"))
}

impl Input {
    fn new() -> io::Result<Self> {
        let stdin = io::stdin();
        if !stdin.is_terminal() {
            return Ok(Input::Piped(stdin.lock().lines()));
        }
        let mut editor = DefaultEditor::new().map_err(io::Error::other)?;
        if let Some(file) = history_file() {
            // There is no file before the first session ends.
            let _ = editor.load_history(&file);
        }
        Ok(Input::Terminal(Box::new(editor)))
    }

    fn line(&mut self, prompt: &str) -> io::Result<Line> {
        match self {
            Input::Terminal(editor) => match editor.readline(prompt) {
                Ok(line) => Ok(Line::Text(line)),
                Err(ReadlineError::Interrupted) => Ok(Line::Cancelled),
                Err(ReadlineError::Eof) => Ok(Line::End),
                Err(ReadlineError::Io(err)) => Err(err),
                Err(err) => Err(io::Error::other(err)),
            },
            Input::Piped(lines) => match lines.next() {
                Some(line) => line.map(Line::Text),
                None => Ok(Line::End),
            },
        }
    }

    /// Keeps a finished entry for the arrow keys to bring back, in this session and in later
    /// ones, however this one ends. A session is no worse for failing to.
    fn remember(&mut self, entry: &str) {
        if let Input::Terminal(editor) = self
            && let Ok(true) = editor.add_history_entry(entry.trim_end())
            && let Some(file) = history_file()
        {
            let _ = editor.append_history(&file);
        }
    }
}

/// A session without any definitions, which prints to standard output.
fn new_session() -> Session<io::Stdout> {
    let mut session = Session::new(io::stdout());
    if io::stdout().is_terminal() {
        session.vm().set_screen(crate::screen_width);
    }
    session
}

/// The command that a line without a `:` stands for, as people write it in other languages.
/// A program that has given the word a meaning of its own keeps it.
fn meant(session: &mut Session<io::Stdout>, line: &str) -> Option<&'static str> {
    let command = match line {
        "exit" | "quit" | "exit()" | "quit()" => ":quit",
        "help" | "help()" | "?" => ":help",
        _ => return None,
    };
    session.type_of(NAME, line).is_err().then_some(command)
}

/// How a name is declared, with the comment above it and the place, if that is in a file.
fn declaration(name: &Use) -> String {
    let mut text = format!("{}\n", name.head().unwrap_or_default());
    let comment = name.comment().unwrap_or_default();
    for line in comment.lines() {
        text.push_str(format!("  {line}").trim_end());
        text.push('\n');
    }
    if let Some(declared) = name.declared.as_ref().filter(|at| &*at.input.name != NAME) {
        text.push_str(&format!(
            "  ({}:{})\n",
            declared.input.name,
            declared.line()
        ));
    }
    text
}

/// Runs a line that starts with `:`, which is for the REPL itself and not biggo code.
/// Returns whether the session goes on.
fn command(session: &mut Session<io::Stdout>, line: &str) -> bool {
    let (word, rest) = match line.split_once(char::is_whitespace) {
        Some((word, rest)) => (word, rest.trim()),
        None => (line, ""),
    };
    match (word, rest) {
        (":quit" | ":q", "") => return false,
        (":help", "") => print!("{COMMANDS}"),
        (":help", name) => match (session.look_up(name), help::entry(name)) {
            (None, None) => eprintln!("{}", help::unknown(name)),
            (own, entry) => {
                if let Some(own) = own {
                    print!("{}", declaration(&own));
                }
                print!("{}", entry.unwrap_or_default());
            }
        },
        (":reset", "") => *session = new_session(),
        (":type", "") => eprintln!("`:type` takes an expression, as in `:type 1 + 2`"),
        (":type", source) => match session.type_of(NAME, source) {
            Ok(Some(ty)) => println!("{ty}"),
            Ok(None) => eprintln!("`:type` takes one expression"),
            Err(errors) => eprintln!("{}", errors.render()),
        },
        _ => eprintln!("unknown command `{word}`; `:help` lists the commands"),
    }
    true
}

/// Reads entries from standard input and runs each one, printing its value. Definitions
/// stay available to later entries, and an error only ends the entry it happens in.
///
/// An entry is one line, or several when the line stops midway, as with an open `(` or `{`.
/// A line that starts with `:` is a command to the REPL; `:help` lists them.
pub fn repl() -> u8 {
    biggo_exec::take_stdin("what is typed here comes from there");
    let mut input = match Input::new() {
        Ok(input) => input,
        Err(err) => {
            eprintln!("biggo: cannot read input: {err}");
            return 1;
        }
    };
    let mut session = new_session();
    if matches!(input, Input::Terminal(_)) {
        signals::at_prompt();
        let version = env!("CARGO_PKG_VERSION");
        println!("biggo {version} (:help for commands, Ctrl-D to exit)");
    }

    let mut entry = String::new();
    loop {
        let prompt = if entry.is_empty() { ">> " } else { ".. " };
        let line = match input.line(prompt) {
            Ok(Line::Text(line)) => Some(line),
            Ok(Line::Cancelled) => {
                entry.clear();
                continue;
            }
            Ok(Line::End) => None,
            Err(err) => {
                eprintln!("biggo: cannot read input: {err}");
                return 1;
            }
        };
        if let Some(line) = line.as_deref().map(str::trim)
            && entry.is_empty()
            && let Some(line) = match line.starts_with(':') {
                true => Some(line),
                false => meant(&mut session, line),
            }
        {
            input.remember(line);
            // A mistake of biggo itself, which has been reported by now, only ends the entry.
            let goes_on = catch_unwind(AssertUnwindSafe(|| command(&mut session, line)));
            if !goes_on.unwrap_or(true) {
                return 0;
            }
            continue;
        }
        // A blank line, or the end of input, submits an unfinished entry as it is.
        let may_continue = line.as_deref().is_some_and(|line| !line.trim().is_empty());
        if let Some(line) = &line {
            entry.push_str(line);
            entry.push('\n');
        }

        if !entry.trim().is_empty() {
            // In a string of several lines, a blank one belongs to its text.
            let in_string = line.is_some() && biggo_syntax::lex(&entry).unfinished;
            if in_string || may_continue && session.incomplete(&entry) {
                continue;
            }
            input.remember(&entry);
            biggo_exec::go_on();
            let run = || session.run(NAME, &entry, Outcome::Shown);
            let ran = catch_unwind(AssertUnwindSafe(run));
            crate::print_notes(&session.vm().notes());
            if let Ok(Err(failure)) = ran {
                // Once standard output is gone there is no one left to talk to.
                if failure.io().is_some() {
                    return 0;
                }
                match biggo_exec::stopped() {
                    true => eprintln!("stopped"),
                    false => eprint!("{}", failure.render()),
                }
            }
        }
        entry.clear();
        if line.is_none() {
            return 0;
        }
    }
}
