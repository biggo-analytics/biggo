//! Files that are packed with gzip or Zstandard. One that is read is known by its first bytes,
//! whatever it is called, and is unpacked part by part, so that no more of it is in memory than
//! what is being worked on. One that is written is packed if its name ends in `.gz` or `.zst`.

use std::fs::File;
use std::io::{self, BufRead, ErrorKind, Read, Write};
use std::path::Path;
use std::sync::Arc;

use flate2::Compression;
use flate2::bufread::MultiGzDecoder;
use flate2::write::GzEncoder;

use crate::csv::line_of;
use crate::draft::Target;
use crate::scan::{PIECE_BYTES, Text, changed};
use crate::{Error, Result, stop};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Packing {
    Gzip,
    Zstd,
}

impl Packing {
    /// How a file is packed that starts with these bytes. No text does.
    pub(crate) fn of(start: &[u8]) -> Option<Packing> {
        match start {
            [0x1f, 0x8b, 8, ..] => Some(Packing::Gzip),
            [0x28, 0xb5, 0x2f, 0xfd, ..] => Some(Packing::Zstd),
            // A frame to be skipped, which some programs put before those with something in it.
            [0x50..=0x5f, 0x2a, 0x4d, 0x18, ..] => Some(Packing::Zstd),
            _ => None,
        }
    }

    /// How to pack a file that is to be called this.
    pub(crate) fn named(path: &Path) -> Option<Packing> {
        let ending = path.extension()?.to_str()?.to_ascii_lowercase();
        match ending.as_str() {
            "gz" => Some(Packing::Gzip),
            "zst" => Some(Packing::Zstd),
            _ => None,
        }
    }
}

/// An error if a file is packed that is not text. Its library would only say that it cannot make
/// anything of it.
pub(crate) fn not_packed(path: &Path, shown: &str) -> Result<()> {
    let mut start = Vec::new();
    let read = crate::open(path, shown)?.take(4).read_to_end(&mut start);
    match read.is_ok() && Packing::of(&start).is_some() {
        true => Err(Error::new(format!(
            "{shown} is packed; only CSV and JSON files are read without unpacking them first"
        ))),
        false => Ok(()),
    }
}

/// An error if a file that is not text is to have a name that says it is packed.
pub(crate) fn not_named_packed(target: &Target) -> Result<()> {
    match Packing::named(&target.path) {
        Some(_) => Err(target.refuse(
            "its name says that it is packed, which only a file of text can be; end the name \
             without `.gz` or `.zst`",
        )),
        None => Ok(()),
    }
}

/// The bytes of a packed file, from which the libraries take what they unpack.
struct Bytes {
    text: Arc<Text>,
    at: usize,
}

impl BufRead for Bytes {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        Ok(&self.text[self.at..])
    }

    fn consume(&mut self, count: usize) {
        self.at += count;
    }
}

impl Read for Bytes {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        let count = self.fill_buf()?.read(to)?;
        self.consume(count);
        Ok(count)
    }
}

/// What is in a packed file, from its start to its end.
pub(crate) struct Unpacked {
    source: Arc<Text>,
    reader: Box<dyn Read + Send>,
    shown: String,
    ended: bool,
}

impl Unpacked {
    /// Starts to unpack `source`, the text of the file that messages call `shown`.
    pub(crate) fn new(source: &Arc<Text>, packing: Packing, shown: &str) -> Result<Unpacked> {
        let bytes = Bytes {
            text: source.clone(),
            at: 0,
        };
        let reader: Box<dyn Read + Send> = match packing {
            Packing::Gzip => Box::new(MultiGzDecoder::new(bytes)),
            Packing::Zstd => {
                let reader = zstd::stream::read::Decoder::with_buffer(bytes);
                Box::new(reader.map_err(|err| cannot_unpack(shown, err))?)
            }
        };
        Ok(Unpacked {
            source: source.clone(),
            reader,
            shown: shown.to_string(),
            ended: false,
        })
    }

    /// Adds what comes next to `held`, until that has `enough` bytes or there is no more.
    pub(crate) fn fill(&mut self, held: &mut Vec<u8>, enough: usize) -> Result<()> {
        // One step is not so large that nobody could stop it.
        const STEP: usize = 32 * PIECE_BYTES;
        while !self.ended && held.len() < enough {
            stop::check()?;
            let wanted = (enough - held.len()).min(STEP);
            held.reserve(wanted);
            let read = (&mut self.reader).take(wanted as u64).read_to_end(held);
            // What another program wrote to meanwhile is worth nothing, and neither is what
            // is wrong with it.
            if self.source.changed() {
                return Err(changed(&self.shown));
            }
            self.ended = read.map_err(|err| cannot_unpack(&self.shown, err))? < wanted;
        }
        Ok(())
    }

    /// The same for `held` in which no row has ended yet.
    pub(crate) fn fill_row(&mut self, held: &mut Vec<u8>, enough: usize) -> Result<()> {
        // A small file can be packed so that there is no end to what is in it.
        if held.len() > LONGEST_ROW {
            let shown = &self.shown;
            return Err(Error::new(format!("{shown} has a row of more than 2 GB")));
        }
        self.fill(held, enough)
    }

    /// All that there still is, after `held`.
    pub(crate) fn rest(mut self, mut held: Vec<u8>) -> Result<Vec<u8>> {
        self.fill(&mut held, usize::MAX)?;
        Ok(held)
    }

    /// Whether everything has been read.
    pub(crate) fn ended(&self) -> bool {
        self.ended
    }
}

fn cannot_unpack(shown: &str, err: io::Error) -> Error {
    Error::new(match err.kind() {
        ErrorKind::UnexpectedEof => {
            format!("{shown} is not whole: it ends in the middle of what is packed in it")
        }
        _ => format!("cannot unpack {shown}: {err}"),
    })
}

/// A part of what is in a packed file, with whole rows in it.
pub(crate) struct Part {
    pub(crate) text: Arc<Text>,
    /// How many lines there are before it.
    pub(crate) lines: usize,
    /// Whether nothing follows it.
    pub(crate) last: bool,
}

/// Where a part ends of which some bytes are known.
pub(crate) enum Cut {
    /// There, and more bytes than those before it are known.
    At(usize),
    /// Not among these bytes, or that cannot be told yet: this many have to be known.
    Beyond(usize),
}

/// No column holds a longer text.
const LONGEST_ROW: usize = i32::MAX as usize;

/// Cuts what is in a packed file into parts. `cut` says where one ends, given the bytes from its
/// start on; what follows the last cut is the last part.
pub(crate) struct Parts<F> {
    unpacked: Unpacked,
    /// What was unpacked from the start of the next part on, and the lines before it.
    held: Vec<u8>,
    lines: usize,
    cut: F,
    over: bool,
}

impl<F: FnMut(&[u8]) -> Cut> Parts<F> {
    /// The parts of what is in `held`, which has `lines` lines before it, and in `unpacked` after
    /// that.
    pub(crate) fn new(unpacked: Unpacked, held: Vec<u8>, lines: usize, cut: F) -> Self {
        Parts {
            unpacked,
            held,
            lines,
            cut,
            over: false,
        }
    }
}

impl<F: FnMut(&[u8]) -> Cut> Iterator for Parts<F> {
    type Item = Result<Part>;

    fn next(&mut self) -> Option<Result<Part>> {
        while !self.over {
            let rest = match (self.cut)(&self.held) {
                Cut::At(end) => self.held.split_off(end),
                Cut::Beyond(_) if self.unpacked.ended() => {
                    self.over = true;
                    Vec::new()
                }
                Cut::Beyond(enough) => {
                    let enough = enough.max(self.held.len() + 1);
                    if let Err(err) = self.unpacked.fill_row(&mut self.held, enough) {
                        self.over = true;
                        return Some(Err(err));
                    }
                    continue;
                }
            };
            let part = std::mem::replace(&mut self.held, rest);
            if part.is_empty() {
                break;
            }
            let lines = self.lines;
            self.lines += line_of(&part, part.len()) - 1;
            return Some(Ok(Part {
                text: Arc::new(Text::Held(part)),
                lines,
                last: self.over,
            }));
        }
        None
    }
}

/// A file that is being written, packed or as it is.
pub(crate) enum Output {
    Plain(File),
    Gzip(GzEncoder<File>),
    Zstd(zstd::stream::write::Encoder<'static, File>),
}

impl Output {
    /// Writes to `file`, which will be called `path`.
    pub(crate) fn new(file: File, path: &Path) -> io::Result<Output> {
        Ok(match Packing::named(path) {
            None => Output::Plain(file),
            Some(Packing::Gzip) => Output::Gzip(GzEncoder::new(file, Compression::default())),
            Some(Packing::Zstd) => {
                let mut encoder = zstd::stream::write::Encoder::new(file, 0)?;
                // With its checksum, damage to the file is noticed, as it is with gzip.
                encoder.include_checksum(true)?;
                Output::Zstd(encoder)
            }
        })
    }

    /// Writes what is still held back. A packed file is not whole before that.
    pub(crate) fn finish(self) -> io::Result<()> {
        match self {
            Output::Plain(mut file) => file.flush(),
            Output::Gzip(encoder) => encoder.finish().map(drop),
            Output::Zstd(encoder) => encoder.finish().map(drop),
        }
    }
}

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Output::Plain(file) => file.write(bytes),
            Output::Gzip(encoder) => encoder.write(bytes),
            Output::Zstd(encoder) => encoder.write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Output::Plain(file) => file.flush(),
            // What was given so far would be packed on its own, and take more room.
            Output::Gzip(_) | Output::Zstd(_) => Ok(()),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn gzip(text: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(text).unwrap();
        encoder.finish().unwrap()
    }

    fn unpacked(packed: Vec<u8>) -> Result<String> {
        let packing = Packing::of(&packed).expect("it is packed");
        let source = Arc::new(Text::Held(packed));
        let text = Unpacked::new(&source, packing, "x.csv.gz")?.rest(Vec::new())?;
        Ok(String::from_utf8_lossy(&text).into_owned())
    }

    #[test]
    fn a_packed_file_is_known_by_its_first_bytes() {
        let text = b"a,b\n1,2\n";
        let zstd = zstd::encode_all(&text[..], 0).unwrap();
        assert_eq!(Packing::of(text), None);
        assert_eq!(Packing::of(b""), None);
        assert_eq!(Packing::of(&gzip(text)), Some(Packing::Gzip));
        assert_eq!(Packing::of(&zstd), Some(Packing::Zstd));
        assert_eq!(unpacked(gzip(text)).unwrap(), "a,b\n1,2\n");
        assert_eq!(unpacked(zstd.clone()).unwrap(), "a,b\n1,2\n");
        // Files that were packed one by one and then put together.
        assert_eq!(
            unpacked([gzip(text), gzip(b"3,4\n")].concat()).unwrap(),
            "a,b\n1,2\n3,4\n"
        );
        assert_eq!(
            unpacked([zstd.clone(), zstd].concat()).unwrap(),
            "a,b\n1,2\na,b\n1,2\n"
        );
        let skipped = [
            &[0x50, 0x2a, 0x4d, 0x18, 1, 0, 0, 0, 7][..],
            &zstd::encode_all(&b"x"[..], 0).unwrap(),
        ];
        assert_eq!(unpacked(skipped.concat()).unwrap(), "x");
    }

    #[test]
    fn a_packed_file_that_is_damaged_is_an_error() {
        let text = "a,b\n1,2\n".repeat(1000);
        // Without the sum of its bytes, damage to a file goes unnoticed.
        let mut zstd = zstd::stream::write::Encoder::new(Vec::new(), 0).unwrap();
        zstd.include_checksum(true).unwrap();
        zstd.write_all(text.as_bytes()).unwrap();
        for packed in [gzip(text.as_bytes()), zstd.finish().unwrap()] {
            let half = packed[..packed.len() / 2].to_vec();
            assert_eq!(
                unpacked(half).unwrap_err().message,
                "x.csv.gz is not whole: it ends in the middle of what is packed in it"
            );
            let mut wrong = packed;
            let middle = wrong.len() / 2;
            wrong[middle] ^= 0xff;
            assert!(unpacked(wrong).is_err());
        }
    }

    #[test]
    fn the_name_of_a_file_says_how_to_pack_it() {
        assert_eq!(Packing::named(Path::new("a/x.csv.gz")), Some(Packing::Gzip));
        assert_eq!(Packing::named(Path::new("x.CSV.ZST")), Some(Packing::Zstd));
        assert_eq!(Packing::named(Path::new("x.csv")), None);
        assert_eq!(Packing::named(Path::new("gz")), None);
    }
}
