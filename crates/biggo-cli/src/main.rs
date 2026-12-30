#[macro_use]
mod out;

mod build;
mod files;
mod help;
mod infer;
mod repl;
mod signals;
mod test;

use std::io::{self, BufReader, BufWriter, IsTerminal, Read, Write};
use std::path::Path;
use std::process::ExitCode;

use biggo_eval::{Failure, Outcome, Session, StaticErrors};
use biggo_exec::{Target, write_file};
use biggo_syntax::{Interner, SourceFile, shown_path, visible};

const USAGE: &str = "\
usage: biggo <command> [args]

commands:
  run <file> [<arg>...]    run a program; `args()` gives it the arguments
  run -e <code> [<arg>...] run a program given on the command line
  repl                     evaluate code interactively
  check <path>...          report the syntax and type errors of programs
  explain <file> [<arg>...]  show the query plans of a program
  test [<path>...]         run the tests in the `*_test.bgo` files under the paths
  fmt [--check] <path>...  format programs in place, or list those that need it
  infer <file>             print the row type of a data file, to copy into a program
  help <name>              describe a built-in function, a keyword or an operator
  help --list [group]      list the built-in functions by group, or describe those of one
  build <file> [-o <out>]  make a standalone executable of a program
  lsp                      serve an editor over the Language Server Protocol
  parse <file>             print the syntax tree of a program
  version                  print the version

A path is a file or a folder, which stands for the programs in it and in the folders below it.
`-` in place of a file is standard input. `fmt -` writes the formatted program to standard
output.
";

/// Stack for the thread that does the work. The parser and the type checker recurse along
/// the nesting of a program; this leaves room for programs far deeper than people write.
const STACK_SIZE: usize = 256 << 20;

/// Says that biggo itself has a mistake, where a program that is wrong gets an error.
fn report_panic(info: &std::panic::PanicHookInfo) {
    let place = info.location().map_or(String::new(), |place| {
        format!(" ({}:{})", place.file(), place.line())
    });
    let message = info.payload_as_str().unwrap_or("no reason is known");
    let version = env!("CARGO_PKG_VERSION");
    // Where nobody reads what is said here, a panic within the panic would hide the first.
    let _ = writeln!(
        io::stderr(),
        "biggo {version} made a mistake{place}: {message}\n\
         It is not the fault of your program. Please report it, with the program if you can: \
         {}/issues",
        env!("CARGO_PKG_REPOSITORY")
    );
}

fn main() -> ExitCode {
    signals::watch();
    std::panic::set_hook(Box::new(report_panic));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let code = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn_scoped(scope, || command(&args))
            .expect("cannot start the main thread")
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    });
    ExitCode::from(code)
}

fn command(args: &[&str]) -> u8 {
    // An executable made by `biggo build` runs its program, and all of its arguments are
    // the program's.
    if let Some(files) = build::embedded() {
        let (name, source) = files[0];
        return run_source(name, source, Path::new(""), false, &files[1..], args);
    }
    match *args {
        ["version" | "--version" | "-V"] => {
            println!("biggo {}", env!("CARGO_PKG_VERSION"));
            0
        }
        ["help" | "--help" | "-h"] => {
            print!("{USAGE}");
            0
        }
        [command, "--help" | "-h"] if commands().any(|known| known == command) => {
            print!("{USAGE}");
            0
        }
        ["infer", ref rest @ ..] => infer::command(rest),
        ["help", "--list"] => {
            print!("{}", help::list());
            0
        }
        ["help", "--list", group] => match help::list_of(group) {
            Ok(list) => {
                print!("{list}");
                0
            }
            Err(message) => {
                eprintln!("biggo help: {message}");
                1
            }
        },
        ["help", name] => match help::entry(name) {
            Some(entry) => {
                print!("{entry}");
                0
            }
            None if commands().any(|command| command == name) => {
                print!("{USAGE}");
                0
            }
            None => {
                eprintln!("biggo help: {}", help::unknown(name));
                1
            }
        },
        [command @ ("run" | "explain"), "-e", code, ref rest @ ..] => {
            let explain = command == "explain";
            run_source("<command line>", code, Path::new(""), explain, &[], rest)
        }
        [command @ ("run" | "explain"), "-e"] => {
            eprintln!("biggo {command}: expected a program after `-e`\n\n{USAGE}");
            2
        }
        ["run", path, ref rest @ ..] => run(path, false, rest),
        ["explain", path, ref rest @ ..] => run(path, true, rest),
        ["repl"] => repl::repl(),
        ["check", ref paths @ ..] if !paths.is_empty() => check(paths),
        ["test", ref paths @ ..] => test::test(paths),
        ["parse", path] => parse(path),
        ["fmt", "--check", ref paths @ ..] if !paths.is_empty() => fmt(paths, true),
        ["fmt", ref paths @ ..] if !paths.is_empty() => fmt(paths, false),
        [command @ ("check" | "fmt"), ..] => {
            eprintln!("biggo {command}: expected at least one file\n\n{USAGE}");
            2
        }
        ["build", path] => build(path, None),
        ["build", path, "-o", output] | ["build", "-o", output, path] => build(path, Some(output)),
        ["build", ..] => {
            eprintln!("biggo build: expected a file and optionally `-o <output>`\n\n{USAGE}");
            2
        }
        // Editors say by which channel they speak; there is one.
        ["lsp"] | ["lsp", "--stdio"] => match serve_editor() {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("biggo lsp: {err}");
                1
            }
        },
        [command @ ("run" | "explain")] => {
            eprintln!("biggo {command}: expected a file\n\n{USAGE}");
            2
        }
        ["parse", ..] => {
            eprintln!("biggo parse: expected exactly one file\n\n{USAGE}");
            2
        }
        ["lsp", ..] => {
            eprintln!("biggo lsp: takes no arguments but `--stdio`\n\n{USAGE}");
            2
        }
        ["repl", ..] => {
            eprintln!("biggo repl: takes no arguments\n\n{USAGE}");
            2
        }
        [command, ..] => {
            eprintln!("biggo: unknown command `{command}`{}", instead(command));
            2
        }
        [] => {
            eprint!("{USAGE}");
            2
        }
    }
}

/// The names of the commands, as the usage lists them.
fn commands() -> impl Iterator<Item = &'static str> {
    let lines = USAGE.lines().filter_map(|line| line.strip_prefix("  "));
    lines.filter_map(|line| line.split(' ').next())
}

/// What to say after the name of a command that there is not.
fn instead(command: &str) -> String {
    if Path::new(command).is_file() {
        return format!(
            "; a program is run with `biggo run {}`",
            shown_path(command)
        );
    }
    match biggo_plan::nearest(command, commands()) {
        Some(near) => format!("; did you mean `{near}`?"),
        None => format!("\n\n{USAGE}"),
    }
}

fn serve_editor() -> io::Result<()> {
    let input = BufReader::new(io::stdin());
    biggo_lsp::serve(input, io::stdout().lock(), help::markdown)
}

/// The name that stands for standard input where a file is expected.
const STDIN: &str = "-";

/// The name of a source in messages.
fn shown(path: &str) -> String {
    if path == STDIN {
        "<stdin>".into()
    } else {
        shown_path(path)
    }
}

fn read(path: &str) -> Option<String> {
    let text = match path {
        STDIN => {
            biggo_exec::take_stdin("the program itself comes from there");
            let mut text = String::new();
            io::stdin().read_to_string(&mut text).map(|_| text)
        }
        _ => std::fs::read_to_string(path),
    };
    match text {
        Ok(source) => Some(source),
        Err(err) => {
            eprintln!("biggo: cannot read {}: {err}", shown(path));
            None
        }
    }
}

fn report(errors: &StaticErrors) {
    eprintln!("{}", errors.render());
    let count = errors.diagnostics.len();
    let plural = if count == 1 { "" } else { "s" };
    eprintln!("{count} error{plural} in {}", errors.name);
}

/// The programs that `paths` name for `command`, or the exit code if there are none.
fn programs(command: &str, paths: &[&str]) -> Result<Vec<String>, u8> {
    let files = files::named(paths, ".bgo");
    if files.is_empty() {
        let folders: Vec<String> = paths.iter().map(shown_path).collect();
        eprintln!("biggo {command}: no `.bgo` file in {}", folders.join(", "));
        return Err(0);
    }
    Ok(files)
}

fn check(paths: &[&str]) -> u8 {
    match programs("check", paths) {
        Ok(files) => files.iter().map(|file| check_file(file)).max().unwrap_or(0),
        Err(code) => code,
    }
}

fn check_file(path: &str) -> u8 {
    let Some(source) = read(path) else {
        return 1;
    };
    let mut session = Session::new(io::sink());
    session.vm().set_base_dir(base_dir(path));
    match session.check(&shown(path), &source) {
        Ok(_) => 0,
        Err(errors) => {
            report(&errors);
            1
        }
    }
}

fn parse(path: &str) -> u8 {
    let Some(source) = read(path) else {
        return 1;
    };
    let mut interner = Interner::new();
    let parsed = biggo_syntax::parse(&source, &mut interner);
    if parsed.diagnostics.is_empty() {
        print!("{}", parsed.ast.dump(&interner));
        return 0;
    }
    let name = shown(path);
    let file = SourceFile::new(&name, &source);
    for diag in &parsed.diagnostics {
        eprintln!("{}", file.render(diag));
    }
    1
}

fn fmt(paths: &[&str], check: bool) -> u8 {
    let files = match programs("fmt", paths) {
        Ok(files) => files,
        Err(code) => return code,
    };
    let mut status = 0;
    for path in &files {
        let Some(source) = read(path) else {
            status = 1;
            continue;
        };
        match biggo_fmt::format(&source) {
            // Standard input has no file to write back to: the result goes to standard
            // output, which is how an editor formats text that is not saved yet.
            Ok(formatted) if *path == STDIN && !check => print!("{formatted}"),
            Ok(formatted) if formatted == source => {}
            // With `--check` nothing is written: the files that would change are listed.
            Ok(_) if check => {
                println!("{}", shown(path));
                status = 1;
            }
            Ok(formatted) => {
                let target = Target::new(path, path);
                let written =
                    write_file(&target, |mut file, _| file.write_all(formatted.as_bytes()));
                if let Err(err) = written {
                    eprintln!("biggo: {err}");
                    status = 1;
                }
            }
            Err(diagnostics) => {
                let name = shown(path);
                let file = SourceFile::new(&name, &source);
                for diag in &diagnostics {
                    eprintln!("{}", file.render(diag));
                }
                status = 1;
            }
        }
    }
    status
}

fn build(path: &str, output: Option<&str>) -> u8 {
    match build::build(path, output) {
        Ok(()) => 0,
        Err(message) => {
            eprintln!("biggo: {message}");
            1
        }
    }
}

/// The directory of a program. File paths in a program are relative to the program, wherever
/// it is run from.
fn base_dir(path: &str) -> &Path {
    Path::new(path).parent().unwrap_or(Path::new(""))
}

/// Runs the program in a file, which sees `args` as `args()`. With `explain`, its queries
/// print their plans instead of running.
fn run(path: &str, explain: bool, args: &[&str]) -> u8 {
    let Some(source) = read(path) else {
        return 1;
    };
    run_source(&shown(path), &source, base_dir(path), explain, &[], args)
}

/// The number of characters in a line of the terminal that shows the output.
fn screen_width() -> Option<usize> {
    let (width, _) = terminal_size::terminal_size_of(io::stdout())?;
    (width.0 > 0).then_some(width.0.into())
}

/// Shows what the queries of a program had to say besides their rows. It is not a part of the
/// output of the program.
fn print_notes(notes: &[String]) {
    for note in notes {
        eprintln!("note: {}", visible(note));
    }
}

/// Runs a program. `bundled` are the files it imports, when they come with it and are not
/// to be read from disk: their paths from `base_dir`, and their sources.
fn run_source(
    name: &str,
    source: &str,
    base_dir: &Path,
    explain: bool,
    bundled: &[(&str, &str)],
    args: &[&str],
) -> u8 {
    let mut session = Session::new(BufWriter::new(io::stdout().lock()));
    if io::stdout().is_terminal() {
        session.vm().set_screen(screen_width);
    }
    session.vm().set_base_dir(base_dir);
    session.vm().set_explain(explain);
    session
        .vm()
        .set_args(args.iter().map(|arg| arg.to_string()));
    for (path, source) in bundled {
        session.provide(&base_dir.join(path), source.to_string());
    }
    let result = session.run(name, source, Outcome::Unused);
    let flushed = session.vm().output().flush();
    print_notes(&session.vm().notes());
    match result {
        Ok(_) => match flushed {
            Ok(()) => 0,
            Err(err) => out::end(&err),
        },
        // The reader of our output has gone away, as in `biggo run x.bgo | head`.
        Err(failure) if failure.io() == Some(io::ErrorKind::BrokenPipe) => 1,
        Err(Failure::Static(errors)) => {
            report(&errors);
            1
        }
        Err(failure) => {
            eprint!("{}", failure.render());
            1
        }
    }
}
