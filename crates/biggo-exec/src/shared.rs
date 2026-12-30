//! A file that is read at many places at once, by all cores. It is opened once: when another
//! program puts a new file in its place, the query still reads the old one to its end. That
//! another program wrote into the file itself is noticed, as it is for a file that is mapped.

use std::fs::{File, Metadata};
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use parquet::errors::ParquetError;
use parquet::file::reader::{ChunkReader, Length};

use crate::mapped::written_between;
use crate::{Error, Result};

#[derive(Clone)]
pub(crate) struct Shared {
    file: Arc<File>,
    /// What the system said of the file when it was opened.
    before: Metadata,
}

impl Shared {
    pub(crate) fn open(path: &Path, shown: &str) -> Result<Shared> {
        let file = crate::open(path, shown)?;
        let before = file.metadata();
        let before = before.map_err(|err| Error::new(format!("cannot read {shown}: {err}")))?;
        Ok(Shared {
            file: Arc::new(file),
            before,
        })
    }

    /// Whether another program wrote to the file since it was opened.
    pub(crate) fn changed(&self) -> bool {
        let now = self.file.metadata();
        now.map_or(true, |now| written_between(&self.before, &now))
    }

    fn read_from(&self, place: u64) -> ReadFrom {
        ReadFrom {
            file: self.file.clone(),
            place,
        }
    }
}

impl Length for Shared {
    fn len(&self) -> u64 {
        self.before.len()
    }
}

impl ChunkReader for Shared {
    type T = BufReader<ReadFrom>;

    fn get_read(&self, start: u64) -> std::result::Result<Self::T, ParquetError> {
        Ok(BufReader::new(self.read_from(start)))
    }

    fn get_bytes(&self, start: u64, length: usize) -> std::result::Result<Bytes, ParquetError> {
        // A damaged file may ask for more than there is, which need not fit into memory.
        let there = self.len().saturating_sub(start);
        if length as u64 > there {
            return Err(ParquetError::EOF(format!(
                "Expected to read {length} bytes, read only {there}"
            )));
        }
        let mut bytes = vec![0; length];
        self.read_from(start).read_exact(&mut bytes)?;
        Ok(bytes.into())
    }
}

/// Reads a file from a place on. The file itself has only one place at which it is read, which
/// all who read it would move.
pub(crate) struct ReadFrom {
    file: Arc<File>,
    place: u64,
}

impl Read for ReadFrom {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let read = read_at(&self.file, bytes, self.place)?;
        self.place += read as u64;
        Ok(read)
    }
}

#[cfg(unix)]
fn read_at(file: &File, bytes: &mut [u8], place: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, bytes, place)
}

#[cfg(windows)]
fn read_at(file: &File, bytes: &mut [u8], place: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, bytes, place)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_file_in_its_place_changes_nothing() {
        let path = std::env::temp_dir().join(format!("biggo-shared-{}.txt", std::process::id()));
        std::fs::write(&path, "0123456789").unwrap();
        let shared = Shared::open(&path, "x.txt").unwrap();
        let bytes = |start, length| shared.get_bytes(start, length);
        assert_eq!(bytes(3, 4).unwrap(), "3456");

        let new = path.with_extension("new");
        std::fs::write(&new, "abcdefghij").unwrap();
        // Windows does not let a file be replaced while it is open.
        if std::fs::rename(&new, &path).is_ok() {
            assert_eq!(bytes(3, 4).unwrap(), "3456");
            assert!(!shared.changed());
        }
        assert_eq!(bytes(10, 0).unwrap(), "");
        for (start, length) in [(8, 3), (11, 1), (0, usize::MAX), (u64::MAX, 1)] {
            assert!(matches!(bytes(start, length), Err(ParquetError::EOF(_))));
        }
        std::fs::remove_file(&path).unwrap();
    }
}
