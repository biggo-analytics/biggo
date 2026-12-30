//! Files that are read by mapping them into memory, which saves a copy of them. What another
//! program does to such a file shows in the mapping. When it cuts the file off, reading what
//! is gone ends the process with a signal (SIGBUS). Here such a read gives zeros instead, and
//! the file counts as changed: whoever reads it asks that once they are done, before they use
//! what they have read.

use std::fs::{File, Metadata};
use std::io;
use std::ops::Deref;

use memmap2::Mmap;

pub(crate) struct Mapped {
    /// The fields are dropped in this order: the watch ends before the mapping.
    watch: Watch,
    bytes: Mmap,
    file: File,
    /// What the system said of the file when it was mapped.
    before: Metadata,
    /// What stood at its end then.
    end: Vec<u8>,
}

/// How much of the end of a file is looked at to tell whether lines were added after it.
const END_BYTES: usize = 4096;

impl Mapped {
    /// Maps a file that is not empty. `None` when so many are mapped that this one could not
    /// be watched; it is to be read in another way.
    pub(crate) fn of(file: &File, before: Metadata) -> io::Result<Option<Mapped>> {
        let file = file.try_clone()?;
        // SAFETY: the bytes are only read. That another program changes them meanwhile is
        // noticed by `changed`, and that it takes them away by `Watch`.
        let bytes = unsafe { Mmap::map(&file) }?;
        let Some(watch) = Watch::over(&bytes) else {
            return Ok(None);
        };
        let end = bytes[bytes.len().saturating_sub(END_BYTES)..].to_vec();
        Ok(Some(Mapped {
            watch,
            bytes,
            file,
            before,
            end,
        }))
    }

    /// Whether another program wrote to the file since it was mapped. One that became longer
    /// may be one that lines are added to, such as a log. What was there at first is read then.
    /// But if something else stands now where it ended, a longer text was written over it. And
    /// if it ended within a line, that line was not whole yet.
    pub(crate) fn changed(&self) -> bool {
        let longer = |now: &Metadata| now.len() > self.before.len();
        let added = || self.end.ends_with(b"\n") && self.bytes.ends_with(&self.end);
        let changed = match self.file.metadata() {
            Ok(now) if longer(&now) => !added(),
            Ok(now) => written_between(&self.before, &now),
            Err(_) => true,
        };
        changed || self.watch.cut()
    }
}

/// Whether a file was written to between the times when the system said the one and the other
/// of it.
pub(crate) fn written_between(before: &Metadata, now: &Metadata) -> bool {
    before.len() != now.len() || before.modified().ok() != now.modified().ok()
}

impl Deref for Mapped {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(unix)]
use unix::Watch;

/// Other systems do not let a program cut off a file that another has mapped.
#[cfg(not(unix))]
struct Watch;

#[cfg(not(unix))]
impl Watch {
    fn over(_: &[u8]) -> Option<Watch> {
        Some(Watch)
    }

    fn cut(&self) -> bool {
        false
    }
}

#[cfg(unix)]
mod unix {
    use std::ops::Range;
    use std::ptr;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

    /// Where a mapped file is in memory. All of them are in a table of a fixed size, since
    /// the handler of a signal may not wait for anybody, nor ask for memory.
    struct Place {
        /// How often a change of the place was begun or finished. While it is odd, one is
        /// going on. If it is the same before and after a look at the place, nothing changed
        /// in between.
        changes: AtomicUsize,
        start: AtomicUsize,
        /// The end of its last page; 0 while the place is free.
        end: AtomicUsize,
        /// Whether a part was read that is not there any more.
        cut: AtomicBool,
    }

    impl Place {
        /// Where the file is, unless the place is free or is changing.
        fn range(&self) -> Option<Range<usize>> {
            let changes = self.changes.load(SeqCst);
            let range = self.start.load(SeqCst)..self.end.load(SeqCst);
            let stable = changes.is_multiple_of(2) && self.changes.load(SeqCst) == changes;
            (stable && range.end > 0).then_some(range)
        }

        /// Takes the place if it is free.
        fn take(&self, range: &Range<usize>) -> bool {
            let changes = self.changes.load(SeqCst);
            let free = changes.is_multiple_of(2) && self.end.load(SeqCst) == 0;
            let taken = free
                && self
                    .changes
                    .compare_exchange(changes, changes + 1, SeqCst, SeqCst)
                    .is_ok();
            if taken {
                self.cut.store(false, SeqCst);
                self.start.store(range.start, SeqCst);
                self.end.store(range.end, SeqCst);
                self.changes.fetch_add(1, SeqCst);
            }
            taken
        }

        fn free(&self) {
            self.changes.fetch_add(1, SeqCst);
            self.end.store(0, SeqCst);
            self.changes.fetch_add(1, SeqCst);
        }
    }

    static PLACES: [Place; 256] = [const {
        Place {
            changes: AtomicUsize::new(0),
            start: AtomicUsize::new(0),
            end: AtomicUsize::new(0),
            cut: AtomicBool::new(false),
        }
    }; 256];

    /// What is needed in the handler: what the process did with the signal before, and the
    /// size of a page.
    static BEFORE: OnceLock<(libc::sigaction, usize)> = OnceLock::new();

    /// Takes care of reads from a mapped file, for as long as it lives.
    pub(super) struct Watch(&'static Place);

    impl Watch {
        pub(super) fn over(bytes: &[u8]) -> Option<Watch> {
            let (_, page) = BEFORE.get_or_init(install);
            let start = bytes.as_ptr() as usize;
            let range = start..(start + bytes.len()).next_multiple_of(*page);
            PLACES.iter().find(|place| place.take(&range)).map(Watch)
        }

        pub(super) fn cut(&self) -> bool {
            self.0.cut.load(SeqCst)
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            self.0.free();
        }
    }

    fn install() -> (libc::sigaction, usize) {
        // SAFETY: the structures are filled in as the calls ask for, and `handle` does only
        // what the handler of a signal may.
        unsafe {
            let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
            let mut action: libc::sigaction = std::mem::zeroed();
            let mut before: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = handle as *const () as usize;
            // Rust gives every thread a second stack for signals, since the first may be full.
            action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(libc::SIGBUS, &action, &mut before);
            (before, page)
        }
    }

    /// Puts pages of zeros in the place of those that are gone. The read that failed is then
    /// tried again by the system.
    extern "C" fn handle(_: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
        // SAFETY: the system passes on what it knows of the signal. Only pages of a mapping
        // of `PLACES` are replaced, and `munmap` takes those back with the others.
        unsafe {
            let Some((before, page)) = BEFORE.get() else {
                return;
            };
            let address = (*info).si_addr() as usize;
            for place in &PLACES {
                let Some(range) = place.range().filter(|range| range.contains(&address)) else {
                    continue;
                };
                // Whoever reads there has the file in use, so that it stays in its place.
                place.cut.store(true, SeqCst);
                let from = address / page * page;
                let zeros = libc::mmap(
                    from as *mut libc::c_void,
                    range.end - from,
                    libc::PROT_READ,
                    libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED,
                    -1,
                    0,
                );
                if zeros != libc::MAP_FAILED {
                    return;
                }
            }
            // The signal is about something else. What was done with it before is done when
            // it comes again, as it does right after this.
            libc::sigaction(libc::SIGBUS, before, ptr::null_mut());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    use super::*;

    fn path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("biggo-mapped-{name}-{}", std::process::id()))
    }

    fn mapped(path: &PathBuf) -> Mapped {
        let file = File::open(path).unwrap();
        let before = file.metadata().unwrap();
        Mapped::of(&file, before).unwrap().unwrap()
    }

    #[test]
    #[cfg(unix)]
    fn a_file_that_is_cut_off_is_noticed() {
        let path = path("cut");
        std::fs::write(&path, vec![b'x'; 1 << 20]).unwrap();
        let (one, other) = (mapped(&path), mapped(&path));
        assert!(!one.changed());
        assert_eq!(one[500_000], b'x');
        let file = File::options().write(true).open(&path).unwrap();
        file.set_len(10).unwrap();
        // Without the watch, this would end the process.
        let read = one.iter().filter(|byte| **byte == b'x').count();
        assert!(read < 1 << 20, "{read}");
        assert!(one.watch.cut() && one.changed());
        // It is noticed without having read what is gone, too.
        assert!(!other.watch.cut() && other.changed());
        assert_eq!(other[1_000_000], 0);
        assert!(other.watch.cut());
        drop((one, other));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_file_may_be_added_to_but_not_changed() {
        let path = path("added");
        std::fs::write(&path, "one\n").unwrap();
        let file = mapped(&path);
        let mut added = File::options().append(true).open(&path).unwrap();
        added.write_all(b"two\n").unwrap();
        assert!(!file.changed());
        assert_eq!(&*file, b"one\n");
        // A longer text over what was there. Windows does not let it be cut off before.
        let mut over = File::options().write(true).open(&path).unwrap();
        over.write_all(b"zero\none\ntwo\n").unwrap();
        assert!(file.changed());
        drop(file);
        // A line that was not whole yet.
        std::fs::write(&path, "one\ntw").unwrap();
        let file = mapped(&path);
        added.write_all(b"o\n").unwrap();
        assert!(file.changed());
        drop(file);
        let file = mapped(&path);
        // The length is the same, but the time is not.
        let later = SystemTime::now() + Duration::from_secs(5);
        added.set_modified(later).unwrap();
        assert!(file.changed());
        drop(file);
        std::fs::remove_file(&path).unwrap();
    }
}
