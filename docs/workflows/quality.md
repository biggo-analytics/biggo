# CSV deliveries

Both commands read comma-separated UTF-8 files with a header. Column names are
case sensitive. Empty or repeated names and records of the wrong width are errors.

## Append a delivery with additional columns

```sh
biggo evolve january.csv february.csv both.csv
```

The new delivery must retain every January column. The output contains the
January rows first, then the February rows, in the original column order.
Additional columns follow in their February order and are empty for January.
The command preserves cell text, including leading zeroes. It writes to a
temporary file in the output folder and refuses to replace an existing file.

Every baseline row contributes to type inference. For each original column the
first type that accepts every nonblank cell wins, in the order `int`, `float`,
`bool`, `date`, `datetime`, then `string`. An incompatible incoming value stops the
append. Blank or whitespace-only cells are allowed in existing columns only if
the baseline already had blanks or no data. An entirely blank column has no
type constraint. New columns have no constraints either. Numeric-looking
identifiers may therefore be inferred as integers. Use validation to enforce
a particular textual format.

## Check rows before appending

Save a JSON object in `rules.json` with one entry for each column to check.
Put all checks for a column in the same object. Repeated column or rule names are errors.

```json
{
  "id": {"required": true, "unique": true, "regex": "^[A-Z][0-9]+$"},
  "qty": {"min": 1, "max": 1000}
}
```

```sh
biggo validate rules.json february.csv > violations.jsonl
```

Each rule violation writes a JSON object to standard output. Row 1 is the
first data record after the header, even when a quoted cell spans several lines.

```json
{"row":2,"column":"id","rule":"unique"}
```

- `required` rejects empty and whitespace-only cells. Other checks skip them.
- `unique` reports each repeat after the first. It keeps distinct nonblank
  strings in memory. Spaces and letter case count.
- `regex` uses Rust regular expressions. Anchor the pattern to match a whole cell.
- `min` and `max` are inclusive bounds using finite 64-bit floating-point
  numbers. A value that cannot be read as one gives a `number` violation.

Success produces no output and exits with status 0. Violations, invalid
configuration and file errors exit with status 1 and a message on standard
error. Validation reports omit the cell contents.

## Opening CSV results in a spreadsheet

CSV exports preserve cell text, including values beginning with a formula sign.
For data from other people, import the file with all columns set to text and
automatic formula evaluation disabled. CSV quoting alone does not prevent
spreadsheet applications from interpreting formulas.
