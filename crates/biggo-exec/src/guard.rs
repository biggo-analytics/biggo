//! Reading files that may be damaged. The libraries that read Parquet and Excel files panic
//! at some of those. That must not end the program, nor a session at the prompt.

use std::any::Any;
use std::cell::Cell;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Once;

use crate::{Error, Result};

thread_local! {
    /// Whether this thread is reading a file, so that a panic is about what is in it.
    static READING: Cell<bool> = const { Cell::new(false) };
}

/// Leaves out the message that a panic prints, for those that `guarded` makes errors of.
fn keep_quiet() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let usual = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if !READING.get() {
                usual(info);
            }
        }));
    });
}

/// What `read` gives, which reads the file that messages call `file`. A panic in it is an
/// error.
pub(crate) fn guarded<T>(file: &str, read: impl FnOnce() -> Result<T>) -> Result<T> {
    keep_quiet();
    let outer = READING.replace(true);
    let done = panic::catch_unwind(AssertUnwindSafe(read));
    READING.set(outer);
    done.unwrap_or_else(|panic| {
        Err(Error(format!(
            "cannot read {file}: it is damaged, or holds something that biggo does not know \
             ({})",
            message(&*panic)
        )))
    })
}

fn message(panic: &(dyn Any + Send)) -> &str {
    let text = panic.downcast_ref::<String>().map(String::as_str);
    text.or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("no reason is known")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_is_an_error() {
        let bytes: Vec<u8> = Vec::new();
        let read = || Ok(bytes[3]);
        assert_eq!(
            guarded("x.parquet", read),
            Err(Error(
                "cannot read x.parquet: it is damaged, or holds something that biggo does not \
                 know (index out of bounds: the len is 0 but the index is 3)"
                    .into()
            ))
        );
        assert!(!READING.get());
        assert_eq!(guarded("x.parquet", || Ok(5)), Ok(5));
    }
}
