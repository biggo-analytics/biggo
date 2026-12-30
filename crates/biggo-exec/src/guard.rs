//! Reading files that may be damaged, and writing where there may be no room. The libraries
//! for Parquet and Excel files panic at some of those. That must not end the program, nor a
//! session at the prompt.

use std::any::Any;
use std::cell::Cell;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Once;

use biggo_plan::shown_path;

use crate::draft::Target;
use crate::{Error, Result};

thread_local! {
    /// Whether this thread is at work on a file, so that a panic is about that file.
    static AT_WORK: Cell<bool> = const { Cell::new(false) };
}

/// Leaves out the message that a panic prints, for those that `caught` makes errors of.
fn keep_quiet() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let usual = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if !AT_WORK.get() {
                usual(info);
            }
        }));
    });
}

/// What `work` gives. `failed` makes an error of what a panic in it says.
fn caught<T>(work: impl FnOnce() -> Result<T>, failed: impl FnOnce(&str) -> Error) -> Result<T> {
    keep_quiet();
    let outer = AT_WORK.replace(true);
    let done = panic::catch_unwind(AssertUnwindSafe(work));
    AT_WORK.set(outer);
    done.unwrap_or_else(|panic| Err(failed(message(&*panic))))
}

/// What `read` gives, which reads the file that messages call `file`. A panic in it is an
/// error.
pub(crate) fn guarded<T>(file: &str, read: impl FnOnce() -> Result<T>) -> Result<T> {
    caught(read, |why| {
        Error::new(format!(
            "cannot read {file}: it is damaged, or holds something that biggo does not know \
             ({why})"
        ))
    })
}

/// What `write` gives, which puts together what `target` is to hold in files of its own. A
/// panic in it is an error.
pub(crate) fn guarded_write<T>(target: &Target, write: impl FnOnce() -> Result<T>) -> Result<T> {
    caught(write, |why| {
        let folder = std::env::temp_dir();
        target.refuse(format!(
            "that takes room in {}, the folder for temporary files ({why})",
            shown_path(folder)
        ))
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
        let target = Target::new("x.xlsx", "x.xlsx");
        let error = guarded_write(&target, read).unwrap_err().message;
        assert!(
            error.starts_with("cannot write x.xlsx: that takes room in"),
            "{error}"
        );
        assert!(error.contains("(index out of bounds"), "{error}");
        assert_eq!(
            guarded("x.parquet", read),
            Err(Error::new(
                "cannot read x.parquet: it is damaged, or holds something that biggo does not \
                 know (index out of bounds: the len is 0 but the index is 3)"
            ))
        );
        assert!(!AT_WORK.get());
        assert_eq!(guarded("x.parquet", || Ok(5)), Ok(5));
    }
}
