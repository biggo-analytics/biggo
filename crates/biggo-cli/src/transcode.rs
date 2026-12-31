//! Stream legacy text into UTF-8 before processing it with the CSV tools.
use encoding_rs::{DecoderResult, Encoding};
use std::io::{Read, Write};
use std::path::Path;

pub fn command(args: &[&str]) -> Result<(), String> {
    let &[label, source, out] = args else {
        return Err("usage: biggo transcode <encoding> <input> <output>".into());
    };
    convert(label, Path::new(source), Path::new(out)).map_err(|err| err.to_string())
}

fn convert(label: &str, source: &Path, out: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let encoding =
        Encoding::for_label_no_replacement(label.as_bytes()).ok_or("unknown text encoding")?;
    let mut reader = std::fs::File::open(source)?;
    let mut tmp = tempfile::NamedTempFile::new_in(out.parent().unwrap_or(Path::new(".")))?;
    let mut decoder = encoding.new_decoder_with_bom_removal();
    let mut buffer = [0; 65536];
    let mut decoded = [0; 65536];
    loop {
        if biggo_exec::stopped() {
            return Err("stopped".into());
        }
        let n = reader.read(&mut buffer)?;
        let mut input = &buffer[..n];
        loop {
            let (result, used, written) =
                decoder.decode_to_utf8_without_replacement(input, &mut decoded, n == 0);
            input = &input[used..];
            tmp.write_all(&decoded[..written])?;
            match result {
                DecoderResult::InputEmpty => break,
                DecoderResult::OutputFull => (),
                DecoderResult::Malformed(..) => {
                    return Err(format!(
                        "malformed {} text in {}",
                        encoding.name(),
                        source.display()
                    )
                    .into());
                }
            }
        }
        if n == 0 {
            break;
        }
    }
    tmp.flush()?;
    tmp.persist_noclobber(out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn whole_codepoints_across_chunks_and_errors_without_partial_files() {
        let d = tempfile::tempdir().unwrap();
        let input = d.path().join("in");
        let output = d.path().join("out");
        for (label, text) in [
            ("tis-620", "ภาษาไทย"),
            ("shift_jis", "日本語"),
            ("gbk", "简体中文"),
            ("utf-8", "हिंदी 😁 العربية 한국어"),
        ] {
            let original = "x".repeat(65535) + &text.repeat(8000);
            let (bytes, _, errors) = Encoding::for_label(label.as_bytes())
                .unwrap()
                .encode(&original);
            assert!(!errors);
            std::fs::write(&input, &bytes).unwrap();
            convert(label, &input, &output).unwrap();
            assert_eq!(std::fs::read_to_string(&output).unwrap(), original);
            assert!(convert(label, &input, &output).is_err());
            std::fs::remove_file(&output).unwrap();
        }
        std::fs::write(&input, [0x41, 0xe0, 0xb8]).unwrap();
        assert!(convert("utf-8", &input, &output).is_err());
        assert!(!output.exists());
    }
}
