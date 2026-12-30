//! `print!`, `println!`, `eprint!` and `eprintln!` for this crate. Those of the standard library
//! panic when nobody reads any more what they write, as in `biggo parse x.bgo | head`; with
//! these, biggo ends without a word, like other programs.

use std::fmt::Arguments;
use std::io::{self, ErrorKind, Write};

macro_rules! print {
    ($($arg:tt)*) => { $crate::out::write(std::io::stdout(), format_args!($($arg)*)) };
}
macro_rules! println {
    ($($arg:tt)*) => { $crate::out::write_line(std::io::stdout(), format_args!($($arg)*)) };
}
macro_rules! eprint {
    ($($arg:tt)*) => { $crate::out::write(std::io::stderr(), format_args!($($arg)*)) };
}
macro_rules! eprintln {
    ($($arg:tt)*) => { $crate::out::write_line(std::io::stderr(), format_args!($($arg)*)) };
}

pub fn write(mut to: impl Write, text: Arguments) {
    if let Err(err) = to.write_fmt(text).and_then(|()| to.flush()) {
        end(&err);
    }
}

pub fn write_line(to: impl Write, line: Arguments) {
    write(to, format_args!("{line}\n"));
}

/// Ends the process, whose output cannot be written.
pub fn end(err: &io::Error) -> ! {
    if err.kind() != ErrorKind::BrokenPipe {
        // If this cannot be written either, there is nowhere to say so.
        let _ = writeln!(io::stderr(), "biggo: cannot write the output: {err}");
    }
    std::process::exit(1)
}
