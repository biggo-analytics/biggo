# Partition a CSV dataset

Use these commands on UTF-8, comma-separated files with a header. The destination's parent directory must exist. Both commands refuse existing output paths.

```sh
biggo partition docs/data/sales.csv region by-region
biggo combine by-region grouped.csv
```

The first command creates a directory containing one CSV per distinct value of the specified column. Each file includes the original header and every column. Keys are compared as text, including empty strings, whitespace and leading zeros. File names use consecutive numbers starting with `part-00000000.csv`. Each entry in the `parts` array of `manifest.json` gives the key and row count for the file at that position. The first entry corresponds to the first value encountered in the input. A header-only file produces an empty dataset with its schema.

The second command combines the listed files in that order, checking each header, key and row count. It rejects duplicate keys in the manifest and missing or unlisted part files. Rows keep their order **within** each group. An input with keys A, B, A comes back as A, A, B. CSV quoting and line endings can change. If a part fails validation, no combined file is published.

Both commands stream the rows. Partitioning keeps at most 32 part writers open and tracks each distinct key in memory. Choose a column such as region or month with a manageable number of values, since each distinct value creates a file. Let a writer finish before reading the directory and avoid concurrent changes to its contents.

## Opening CSV results in a spreadsheet

CSV exports preserve cell text, including values beginning with a formula sign.
For data from other people, import the file with all columns set to text and
automatic formula evaluation disabled. CSV quoting alone does not prevent
spreadsheet applications from interpreting formulas.
