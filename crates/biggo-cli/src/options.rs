//! The options that commands have in common: words that begin with `--`, some with a value after
//! them.

/// What the options of a command say.
#[derive(Debug, Default, PartialEq)]
pub struct Options<'a> {
    pub threads: Option<usize>,
    pub timings: bool,
    pub json: bool,
    pub filter: Option<&'a str>,
    pub jobs: Option<usize>,
}

/// The most threads, or files at a time, that can be asked for.
const MOST: usize = 1024;

/// Takes the options out of `args`, and gives what is left. `known` are the options that the
/// command has. With `program`, the first word that is no option names a program, and all that
/// comes after it is for that.
pub fn take<'a>(
    args: &[&'a str],
    known: &[&str],
    program: bool,
) -> Result<(Options<'a>, Vec<&'a str>), String> {
    let mut options = Options::default();
    let mut rest = Vec::new();
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        if !arg.starts_with("--") {
            rest.push(arg);
            if program {
                rest.extend(args.by_ref());
            }
            continue;
        }
        if !known.contains(&arg) {
            return Err(match known.is_empty() {
                true => format!("unknown option `{arg}`"),
                false => format!("unknown option `{arg}`; there is {}", known.join(", ")),
            });
        }
        let mut value = |what: &str| args.next().ok_or(format!("`{arg}` needs {what} after it"));
        let mut number = |what: &str| {
            let given = value("a number")?.parse();
            let given = given.ok().filter(|number| (1..=MOST).contains(number));
            given.ok_or(format!("`{arg}` needs {what} from 1 to {MOST} after it"))
        };
        match arg {
            "--threads" => options.threads = Some(number("a number of threads")?),
            "--jobs" => options.jobs = Some(number("a number of files")?),
            "--timings" => options.timings = true,
            "--filter" => options.filter = Some(value("a part of the name of a test")?),
            "--format" => match value("`json`")? {
                "json" => options.json = true,
                other => return Err(format!("`--format` can only be `json`, not `{other}`")),
            },
            _ => unreachable!("`{arg}` is an option of a command"),
        }
    }
    Ok((options, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_stand_before_the_program_and_its_arguments() {
        let known = ["--threads", "--timings"];
        let args = ["--threads", "4", "a.bgo", "--threads", "x", "--other"];
        let (options, rest) = take(&args, &known, true).unwrap();
        assert_eq!((options.threads, options.timings), (Some(4), false));
        assert_eq!(rest, args[2..]);
        // Among paths they can stand anywhere.
        let args = ["a", "--filter", "--x", "b", "--jobs", "2"];
        let (options, rest) = take(&args, &["--filter", "--jobs"], false).unwrap();
        assert_eq!((options.filter, options.jobs), (Some("--x"), Some(2)));
        assert_eq!(rest, ["a", "b"]);
    }

    #[test]
    fn a_wrong_option_is_explained() {
        let known = ["--threads", "--format"];
        let cases: [(&[&str], &str); 6] = [
            (
                &["--thread", "4"],
                "unknown option `--thread`; there is --threads, --format",
            ),
            (&["--threads"], "`--threads` needs a number after it"),
            (
                &["--threads", "0"],
                "`--threads` needs a number of threads from 1 to 1024 after it",
            ),
            (
                &["--threads", "many"],
                "`--threads` needs a number of threads from 1 to 1024 after it",
            ),
            (&["--format"], "`--format` needs `json` after it"),
            (
                &["--format", "xml"],
                "`--format` can only be `json`, not `xml`",
            ),
        ];
        for (args, message) in cases {
            assert_eq!(take(args, &known, false).unwrap_err(), message);
        }
    }
}
