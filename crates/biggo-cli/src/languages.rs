//! Locale-aware CSV operations. Only the selected field changes. These leave the
//! language's code-point indexing and binary comparisons untouched.

use std::io::Write;
use std::path::Path;

use icu_casemap::CaseMapper;
use icu_collator::Collator;
use icu_locale_core::Locale;
use icu_normalizer::ComposingNormalizer;
use icu_segmenter::{GraphemeClusterSegmenter, WordSegmenter, options::WordBreakOptions};
use rayon::prelude::*;

use crate::quality::{batches, open};

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;
const USAGE: &str = "usage: biggo text <sort|nfc|nfkc|length|reverse|words|lower|upper|fold> <locale> <input.csv> <column> <output.csv>";

pub fn command(args: &[&str]) -> Result<(), String> {
    let &[op, locale, input, column, output] = args else {
        return Err(USAGE.into());
    };
    run(op, locale, input, column, Path::new(output)).map_err(|err| err.to_string())
}

fn run(op: &str, locale: &str, input: &str, column: &str, output: &Path) -> Outcome<()> {
    let locale: Locale = locale
        .parse()
        .map_err(|_| format!("invalid locale {locale:?}, try th-TH, en or und"))?;
    let (mut reader, header) = open(input)?;
    let index = header
        .iter()
        .position(|name| name == column)
        .ok_or_else(|| format!("{input} has no column {column:?}"))?;
    let mut temp = tempfile::NamedTempFile::new_in(output.parent().unwrap_or(Path::new(".")))?;
    let mut writer = csv::Writer::from_writer(temp.as_file_mut());
    writer.write_record(&header)?;
    writer.flush()?;
    drop(writer);
    if op == "sort" {
        // Stable parallel sort preserves input order even for differently
        // encoded strings with equal collation weights.
        let collator = Collator::try_new(locale.into(), Default::default())?;
        let mut rows = Vec::new();
        for record in reader.records() {
            if biggo_exec::stopped() {
                return Err("stopped".into());
            }
            rows.push(record?);
        }
        rows.par_sort_by(|a, b| collator.compare(&a[index], &b[index]));
        let mut writer = csv::Writer::from_writer(temp.as_file_mut());
        for row in rows {
            if biggo_exec::stopped() {
                return Err("stopped".into());
            }
            writer.write_record(&row)?;
        }
        writer.flush()?;
    } else {
        // Chunks may finish in any order. Only the caller commits their bytes,
        // in input order, and only after CSV quoting has succeeded.
        let mut transform = |convert: &(dyn Fn(&str) -> String + Sync)| {
            batches(
                &mut reader,
                0,
                |_, rows| {
                    let mut out = csv::Writer::from_writer(Vec::new());
                    for row in rows {
                        if biggo_exec::stopped() {
                            return Err("stopped".to_string());
                        }
                        let value = convert(&row[index]);
                        let fields = row
                            .iter()
                            .enumerate()
                            .map(|(at, s)| if at == index { value.as_str() } else { s });
                        out.write_record(fields).map_err(|e| e.to_string())?;
                    }
                    out.into_inner().map_err(|e| e.to_string())
                },
                |_, _, data| {
                    temp.as_file_mut().write_all(&data?)?;
                    Ok(())
                },
            )
        };
        match op {
            "nfc" => transform(&|s| ComposingNormalizer::new_nfc().normalize(s).into_owned())?,
            "nfkc" => transform(&|s| ComposingNormalizer::new_nfkc().normalize(s).into_owned())?,
            "length" => transform(&|s| {
                (GraphemeClusterSegmenter::new().segment_str(s).count() - 1).to_string()
            })?,
            "reverse" => transform(&|s| {
                let breaks: Vec<_> = GraphemeClusterSegmenter::new().segment_str(s).collect();
                let mut result = String::with_capacity(s.len());
                for pair in breaks.windows(2).rev() {
                    result.push_str(&s[pair[0]..pair[1]]);
                }
                result
            })?,
            "lower" => transform(&|s| {
                CaseMapper::new()
                    .lowercase_to_string(s, &locale.id)
                    .into_owned()
            })?,
            "upper" => transform(&|s| {
                CaseMapper::new()
                    .uppercase_to_string(s, &locale.id)
                    .into_owned()
            })?,
            "fold" => {
                let turkic = matches!(locale.id.language.as_str(), "tr" | "az");
                transform(&|s| {
                    if turkic {
                        CaseMapper::new().fold_turkic_string(s)
                    } else {
                        CaseMapper::new().fold_string(s)
                    }
                    .into_owned()
                })?;
            }
            "words" => {
                let mut options = WordBreakOptions::default();
                options.content_locale = Some(&locale.id);
                let segmenter = WordSegmenter::try_new_auto(options)?;
                let segmenter = segmenter.as_borrowed();
                transform(&|s| {
                    let mut begin = 0;
                    let mut words = Vec::new();
                    for (end, kind) in segmenter.segment_str(s).iter_with_word_type() {
                        if kind.is_word_like() {
                            words.push(&s[begin..end]);
                        }
                        begin = end;
                    }
                    serde_json::to_string(&words).expect("a list of UTF-8 strings is valid JSON")
                })?;
            }
            _ => return Err(USAGE.into()),
        }
    }
    if biggo_exec::stopped() {
        return Err("stopped".into());
    }
    temp.persist_noclobber(output)
        .map_err(|e| format!("cannot create {}: {}", output.display(), e.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(op: &str, locale: &str, input: &str) -> Outcome<Vec<csv::StringRecord>> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("in.csv");
        let dest = dir.path().join("out.csv");
        std::fs::write(&source, format!("n,ชื่อ\n{input}"))?;
        command(&[
            op,
            locale,
            source.to_str().unwrap(),
            "ชื่อ",
            dest.to_str().unwrap(),
        ])?;
        let mut output = csv::Reader::from_path(dest)?;
        assert_eq!(output.headers()?, &csv::StringRecord::from(vec!["n", "ชื่อ"]));
        Ok(output.records().collect::<csv::Result<_>>()?)
    }

    #[test]
    fn cluster_boundaries_keep_marks_and_emoji_sequences() -> Outcome<()> {
        let text = "1,กิ้e\u{301}👩🏽‍💻🇹🇭\n2,\n";
        let rows = process("length", "th-TH", text)?;
        assert_eq!(&rows[0][1], "4");
        assert_eq!(&rows[1][1], "0");
        let rows = process("reverse", "th-TH", text)?;
        assert_eq!(&rows[0][1], "🇹🇭👩🏽‍💻e\u{301}กิ้");
        Ok(())
    }

    #[test]
    fn unicode_normalization_and_language_specific_case() -> Outcome<()> {
        for (op, locale, value, expected) in [
            ("nfc", "und", "e\u{301} Ａ", "é Ａ"),
            ("nfkc", "ja", "Ａ１２", "A12"),
            ("upper", "tr", "istanbul", "İSTANBUL"),
            ("lower", "tr", "Iİ", "ıi"),
            ("fold", "az", "Iİ", "ıi"),
            ("fold", "de-DE", "Straße", "strasse"),
            ("lower", "el", "ΚΟΣΜΟΣ", "κοσμος"),
            ("upper", "ru", "мир", "МИР"),
            ("nfc", "ar", "مرحبا नमस्ते ไทย", "مرحبا नमस्ते ไทย"),
        ] {
            let rows = process(op, locale, &format!("1,{value}\n"))?;
            assert_eq!(&rows[0][1], expected);
        }
        Ok(())
    }

    #[test]
    fn word_breaks_work_without_spaces() -> Outcome<()> {
        for (locale, value, expected) in [
            ("th", "ทุกสองสัปดาห์", vec!["ทุก", "สอง", "สัปดาห์"]),
            ("ja", "こんにちは世界", vec!["こんにちは", "世界"]),
            ("zh", "你好，世界", vec!["你好", "世界"]),
            ("en", "word 42!", vec!["word", "42"]),
            ("und", "", vec![]),
        ] {
            let rows = process("words", locale, &format!("1,{value}\n"))?;
            assert_eq!(serde_json::from_str::<Vec<String>>(&rows[0][1])?, expected);
        }
        Ok(())
    }

    #[test]
    fn sorting_obeys_locale_and_preserves_ties() -> Outcome<()> {
        let rows = process("sort", "th", "1,ข\n2,เก\n3,เก\n")?;
        assert_eq!(
            rows.iter().map(|r| &r[0]).collect::<Vec<_>>(),
            ["2", "3", "1"]
        );
        let rows = process("sort", "sv", "1,ä\n2,z\n3,å\n")?;
        assert_eq!(
            rows.iter().map(|r| &r[1]).collect::<Vec<_>>(),
            ["z", "å", "ä"]
        );
        Ok(())
    }

    #[test]
    fn parallel_chunks_preserve_other_columns_and_file_order() -> Outcome<()> {
        use std::fmt::Write;
        let mut input = String::new();
        for i in 0..2049 {
            writeln!(input, "\"{i},\nไทย\",abc")?;
        }
        let rows = process("upper", "en", &input)?;
        assert_eq!(rows.len(), 2049);
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(&row[0], format!("{i},\nไทย"));
            assert_eq!(&row[1], "ABC");
        }
        Ok(())
    }

    #[test]
    fn malformed_input_does_not_publish_or_replace_output() -> Outcome<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("in.csv");
        let output = dir.path().join("out.csv");
        let name = source.to_str().unwrap();
        for invalid in ["a,a\n", "a\ntext\nbad,row\n", "a,\n", "b\n"] {
            std::fs::write(&source, invalid)?;
            assert!(run("words", "en", name, "a", &output).is_err());
            assert!(!output.exists());
        }
        std::fs::write(&source, "a\nไทย\n")?;
        assert!(run("sort", "invalid locale!", name, "a", &output).is_err());
        assert!(run("unknown", "en", name, "a", &output).is_err());
        assert!(!output.exists());
        std::fs::write(&output, "keep")?;
        assert!(run("nfc", "th", name, "a", &output).is_err());
        assert_eq!(std::fs::read_to_string(output)?, "keep");
        Ok(())
    }
}
