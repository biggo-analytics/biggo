# Working with multilingual text

Use `biggo text <operation> <locale> <input.csv> <column> <output.csv>` to
transform one column or sort complete rows by that column. The input is a
comma-separated UTF-8 CSV with a header. Names must be unique and nonblank.
Choose a new output file. Biggo checks the record widths, quotes the results
as CSV and publishes the file only when the operation succeeds.

For a file from a legacy system, select its original encoding explicitly.
For example, `biggo transcode tis-620 legacy.csv people.csv` decodes a Thai
CSV to UTF-8. Use `shift_jis` for a Japanese file in Shift JIS or `gbk`
for a Chinese file in GBK. A decoding error stops the command.

## A Thai delivery

Save this as `people.csv`.

```csv
id,ชื่อ,ข้อความ
1,ขวัญ,ทุกสองสัปดาห์
2,เกด,こんにちは世界
3,กิตติ,Hello 42!
```

```sh
biggo text sort th-TH people.csv ชื่อ names.csv
biggo text --threads 4 words th people.csv ข้อความ words.csv
biggo text length th people.csv ชื่อ lengths.csv
```

The Thai sort treats the preposed vowel in เกด according to the following
consonant ก. Both กิตติ and เกด come before ขวัญ. The word list in the first
row of `words.csv` is the JSON array `["ทุก","สอง","สัปดาห์"]` inside one
CSV field. Read it with a CSV reader before decoding the JSON.

## Operations

| Operation | Effect |
| --- | --- |
| `sort` | Sorts the complete rows in ascending locale order. Ties retain their input order. |
| `words` | Replaces the field with a JSON array of word-like segments, including numbers. Skips spaces and punctuation. |
| `length` | Counts extended grapheme clusters. Empty text has length zero. |
| `reverse` | Reverses the order of grapheme clusters, keeping combining marks and joined emoji together. |
| `nfc` | Applies Unicode canonical composition. For instance, e followed by a combining acute accent becomes é. |
| `nfkc` | Also applies compatibility mappings. For instance, Ａ１２ becomes A12. This can remove meaningful distinctions. |
| `lower`, `upper` | Applies language-sensitive case mapping. For example, Turkish uppercase maps istanbul to İSTANBUL. |
| `fold` | Applies full case folding for caseless matching, including Turkic handling for tr and az. German Straße becomes strasse. |

Except for `sort`, each operation replaces only the selected field. The
header, other field values and original row order are preserved. CSV quoting
and line endings can change. To retain both native and normalized spellings,
make a copy of the column first.

## Choosing a locale

Supply a BCP 47 language tag such as `th-TH`, `en`, `zh-Hans`, `ja`, `ko`,
`ar`, `hi`, `tr`, `es` or `sv`. Use `und` for unspecified language.
One locale applies to the entire column. ICU4X uses its compiled data and
locale fallback rules. Normalization and grapheme boundaries are independent
of the locale. The language's existing string functions keep their
code-point semantics.

Word boundaries use ICU4X segmentation, including models for Thai, Lao,
Khmer and Myanmar and dictionary data for Chinese and Japanese. Names,
compounds and specialized terminology can have several plausible boundaries.
Check a sample from your domain before aggregating tokens. A grapheme cluster
is a Unicode text unit and can be smaller than a syllable or a word.

The row transforms operate on bounded batches. A very large cell must still
fit in memory. Sorting holds all rows in RAM. Like other CSV exports, the
result preserves data that spreadsheet applications could interpret as
formulas. Import untrusted fields as text with formula evaluation disabled.
