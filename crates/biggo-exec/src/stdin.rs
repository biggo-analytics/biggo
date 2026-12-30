//! What comes in through standard input. It can be read only once, and a program may use a table
//! more than once, so everything is kept from the first time on until the program ends.

use std::io::{self, Read};
use std::sync::OnceLock;

use crate::{Error, Result};

/// Why a program cannot read standard input, if it cannot.
static TAKEN: OnceLock<&'static str> = OnceLock::new();

/// Keeps programs from reading standard input, which something else is read from. A message
/// says so with `why`, as in "the program itself comes from there".
pub fn take_stdin(why: &'static str) {
    let _ = TAKEN.set(why);
}

/// Everything that came in through standard input.
pub(crate) fn given() -> Result<&'static [u8]> {
    static GIVEN: OnceLock<std::result::Result<Vec<u8>, String>> = OnceLock::new();
    let refuse = |why: &str| Error::new(format!("cannot read standard input: {why}"));
    if let Some(why) = TAKEN.get() {
        return Err(refuse(why));
    }
    let given = GIVEN.get_or_init(|| {
        let mut bytes = Vec::new();
        let read = io::stdin().lock().read_to_end(&mut bytes);
        read.map(|_| bytes).map_err(|err| err.to_string())
    });
    given.as_deref().map_err(|why| refuse(why))
}
