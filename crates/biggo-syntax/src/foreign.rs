//! Words of other languages, and what to write for them here. People come from SQL, Python,
//! spreadsheets and the libraries for data in them, and type what they know first.

/// Functions, by their name in small letters, with what does the same.
const FUNCTIONS: &[(&[&str], &str)] = &[
    // Aggregates.
    (&["avg", "average"], "the average is `mean(x)`"),
    (
        &["std", "stdev", "sd", "stddev_samp"],
        "the standard deviation is `stddev(x)`",
    ),
    (&["var", "var_samp"], "the variance is `variance(x)`"),
    (
        &[
            "nunique",
            "n_unique",
            "n_distinct",
            "approx_count_distinct",
            "countd",
        ],
        "`count_distinct(x)` counts the different values",
    ),
    (&["size", "nrow", "n"], "`count()` counts rows"),
    (
        &["value_counts"],
        "`count_by(x)` counts the rows of each value",
    ),
    (
        &[
            "percentile",
            "percentile_cont",
            "percentile_disc",
            "approx_quantile",
        ],
        "`quantile(x, 0.9)` is the value that 90% of the others do not exceed",
    ),
    (
        &["group_concat", "listagg", "array_agg", "collect_list"],
        "`string_agg(x, \", \")` joins the values of a group",
    ),
    (
        &["sumif", "sumifs", "averageif", "averageifs"],
        "write the condition inside, as in `sum(if ok { x } else { 0 })`",
    ),
    (
        &["countif", "countifs"],
        "`count_if(x > 5)` counts the rows where a condition is true",
    ),
    // Nulls and choices.
    (
        &["coalesce", "ifnull", "nvl"],
        "`a ?? b` is `b` where `a` is null",
    ),
    (&["isnull", "isna", "is_na"], "`is_null(x)` tests for null"),
    (
        &["notnull", "notna", "isnotnull", "is_not_null"],
        "`not is_null(x)` tests for a value",
    ),
    (
        &["fillna", "fill_null", "replace_na"],
        "`x ?? 0` is 0 where `x` is null",
    ),
    (
        &["dropna", "drop_na"],
        "`drop_nulls()` leaves out the rows with a null",
    ),
    (
        &["iif", "ifelse", "if_else", "case_when", "decode"],
        "`if a { b } else { c }` chooses a value, and so does `match`",
    ),
    // Operations on tables.
    (
        &["order_by", "orderby", "arrange", "sort_values", "order"],
        "`sort(x)` orders the rows, and `sort(desc(x))` puts the largest first",
    ),
    (
        &["limit", "head", "top", "fetch", "slice_head"],
        "`take(5)` keeps the first 5 rows",
    ),
    (&["offset"], "`skip(5)` leaves out the first 5 rows"),
    (&["group_by", "groupby"], "`group(x)` groups the rows"),
    (
        &["having"],
        "a `where` after `agg` keeps some of the groups",
    ),
    (
        &["summarize", "summarise", "aggregate"],
        "`agg(total = sum(x))` computes a value for each group",
    ),
    (
        &[
            "mutate",
            "assign",
            "with_column",
            "with_columns",
            "extend",
            "transmute",
        ],
        "`derive(y = x * 2)` adds a column",
    ),
    (
        &["melt", "pivot_longer", "gather", "stack"],
        "`unpivot(a, b)` turns columns into rows",
    ),
    (
        &[
            "pivot_table",
            "pivot_wider",
            "spread",
            "unstack",
            "crosstab",
        ],
        "`pivot(x, [\"a\", \"b\"], sum(y))` turns values into columns",
    ),
    (
        &[
            "inner_join",
            "left_join",
            "full_join",
            "outer_join",
            "anti_join",
            "semi_join",
        ],
        "the kind of a `join` is given with `how`, as in `join(other, on = id, how = \"left\")`",
    ),
    (
        &["vlookup", "xlookup"],
        "`join(other, on = id)` looks rows up in another table",
    ),
    (
        &["union_all", "rbind", "bind_rows", "vstack"],
        "`union(other)` puts the rows of another table below",
    ),
    (
        &["drop_duplicates", "unique", "dedup"],
        "`distinct()` leaves out rows that repeat",
    ),
    (
        &["unnest", "string_split", "split_to_table"],
        "`explode(x)` splits a value into rows",
    ),
    (
        &["shift"],
        "`lag(x)` is the value of the row before, and `lead(x)` of the one after",
    ),
    (
        &["rolling", "rolling_mean", "rolling_avg", "rolling_sum"],
        "`moving_avg(x, 7)` and `moving_sum(x, 7)` work on the last 7 rows",
    ),
    (&["ffill"], "`fill_forward(x)` repeats the last value"),
    (&["bfill"], "`fill_backward(x)` takes the next value"),
    (
        &["qcut"],
        "`ntile(4)` splits the rows into 4 groups of one size",
    ),
    (&["first_value"], "`first(x)` is the value of the first row"),
    (&["last_value"], "`last(x)` is the value of the last row"),
    // Dates.
    (
        &["date_trunc", "datetrunc", "floor_date"],
        "`start_of_month(d)`, and the like for a week, a quarter and a year, give the first day",
    ),
    (
        &["strftime", "to_char", "date_format"],
        "`format_date(d, \"%Y-%m\")` writes a date in a pattern",
    ),
    (
        &["strptime", "str_to_date", "to_timestamp"],
        "`parse_date(s, \"%d/%m/%Y\")` and `parse_datetime` read a date in a pattern",
    ),
    (
        &["datediff", "date_diff", "timestampdiff"],
        "`days_between(a, b)` counts days",
    ),
    (
        &["dateadd", "date_add", "date_sub", "edate"],
        "`add_days(d, 7)`, `add_months(d, 1)` and `add_years(d, 1)` move a date",
    ),
    (
        &["extract", "date_part", "datepart"],
        "`year(d)`, `month(d)`, `day(d)` and `hour(t)` are the parts of a date",
    ),
    (
        &["dayofweek", "dow"],
        "`weekday(d)` is 1 for Monday to 7 for Sunday",
    ),
    (
        &["eomonth", "last_day"],
        "`end_of_month(d)` is the last day of a month",
    ),
    (
        &["getdate", "current_date", "curdate"],
        "the day is `today()`",
    ),
    (
        &["current_timestamp", "sysdate", "utcnow"],
        "the moment is `now()`",
    ),
    // Text and numbers.
    (
        &["strlen", "char_length", "character_length", "nchar"],
        "`length(s)` counts characters",
    ),
    (
        &["lcase", "tolower", "lowercase"],
        "`lower(s)` is the text in small letters",
    ),
    (
        &["ucase", "toupper", "uppercase"],
        "`upper(s)` is the text in capitals",
    ),
    (
        &["proper", "initcap", "capitalize"],
        "`title(s)` starts each word with a capital",
    ),
    (
        &["substr", "mid"],
        "`substring(s, start, length)` is a part of a text, counted from 0",
    ),
    (
        &["strpos", "instr", "charindex", "locate", "position"],
        "`index_of(s, part)` is the place of a part, counted from 0",
    ),
    (&["strip"], "`trim(s)` leaves out the space around a text"),
    (
        &["ltrim", "lstrip"],
        "`trim_left(s)` leaves out the space before a text",
    ),
    (
        &["rtrim", "rstrip"],
        "`trim_right(s)` leaves out the space after a text",
    ),
    (
        &["lpad", "zfill"],
        "`pad_left(s, 5, \"0\")` fills a text up from the left",
    ),
    (
        &["rpad"],
        "`pad_right(s, 5, \" \")` fills a text up to the right",
    ),
    (
        &["regexp_replace", "gsub"],
        "`regex_replace(s, pattern, new)` replaces what fits a pattern",
    ),
    (
        &["regexp_extract", "regexp_substr"],
        "`regex_extract(s, pattern)` is what fits a pattern",
    ),
    (
        &["regexp_like", "regexp_matches", "rlike", "str_detect"],
        "`regex_match(s, pattern)` tests for a pattern",
    ),
    (
        &["ilike"],
        "`like(lower(s), \"%text%\")` compares without regard to capitals",
    ),
    (
        &["str", "string", "to_varchar", "as_string", "repr"],
        "`to_string(x)` makes a string",
    ),
    (
        &["int", "integer", "bigint", "parseint", "parse_int"],
        "`to_int(x)` makes an int, and `try_to_int(s)` gives null where it cannot",
    ),
    (
        &[
            "float",
            "double",
            "real",
            "numeric",
            "to_number",
            "parsefloat",
            "parse_float",
        ],
        "`to_float(x)` makes a float, and `parse_number(\"1,234.50\")` reads one from a report",
    ),
    (&["bool", "boolean"], "`to_bool(s)` makes a bool"),
    (
        &["date", "to_day"],
        "`to_date(s)` makes a date, and `@2026-01-31` is one written out",
    ),
    (
        &["datetime", "timestamp"],
        "`to_datetime(s)` makes a datetime",
    ),
    (
        &["cast", "convert", "try_cast", "safe_cast", "astype"],
        "the functions `to_int`, `to_float`, `to_string` and `to_date` convert, and those that \
         begin with `try_` give null where they cannot",
    ),
    (&["ceiling"], "`ceil(x)` rounds up"),
    (&["power"], "`pow(x, 2)` is `x` to the power of 2"),
    (&["mod", "fmod"], "`a % b` is what is left of dividing"),
    (
        &["rand", "random", "runif"],
        "`sample(100)` picks rows at random",
    ),
    // What a program does.
    (
        &["println", "printf", "echo", "puts", "display", "show"],
        "`print(x)` shows a value or a table",
    ),
    (
        &["append", "push"],
        "`xs + [x]` is the list with one more item",
    ),
    (
        &["reduce", "accumulate"],
        "`fold(xs, 0, fn(total, x) { total + x })` combines a list",
    ),
    (
        &["foreach", "for_each"],
        "`each(xs, f)` calls a function with each item",
    ),
    (
        &["some"],
        "`any(xs, f)` tests whether a function is true of an item",
    ),
    (
        &["every"],
        "`all(xs, f)` tests whether a function is true of each item",
    ),
    (
        &["enumerate"],
        "`range(0, len(xs))` gives the positions of a list",
    ),
    (
        &["to_csv", "to_parquet", "to_excel", "to_json", "to_sql"],
        "`write_csv(t, \"file.csv\")` writes a table, and there is one for each kind of file",
    ),
    (&["read_xlsx", "read_xls"], "`read_excel` reads a workbook"),
    (
        &["read_tsv", "read_table"],
        "`read_csv` reads any character between columns, with `delimiter = \"\\t\"`",
    ),
    (
        &["exit", "quit", "panic", "throw", "raise", "error"],
        "`fail(\"why\")` stops the program",
    ),
];

/// Names of values.
const NAMES: &[(&[&str], &str)] = &[
    (
        &["none", "nil", "undefined", "na"],
        "the missing value is `null`",
    ),
    (&["true"], "write `true`, in small letters"),
    (&["false"], "write `false`, in small letters"),
    (&["null"], "write `null`, in small letters"),
    (&["current_date"], "the day is `today()`"),
    (&["current_timestamp"], "the moment is `now()`"),
];

/// Words that another language puts after a value, where an operator belongs here.
const AFTER_VALUE: &[(&[&str], &str)] = &[
    (
        &["is"],
        "`is_null(x)` tests for null, and `not is_null(x)` for a value",
    ),
    (&["isnull"], "`is_null(x)` tests for null"),
    (&["like", "ilike"], "`like(s, \"%text%\")` tests a text"),
    (&["between"], "`between(x, 1, 10)` tests a range"),
    (
        &["as"],
        "a column gets its name in front, as in `total = sum(x)`",
    ),
    (
        &["asc", "desc"],
        "the largest come first with `sort(desc(x))`",
    ),
    (&["and"], "write `and`, in small letters"),
    (&["or"], "write `or`, in small letters"),
    (&["not"], "write `not`, in small letters"),
    (&["in"], "write `in`, in small letters"),
    (
        &["mod", "div"],
        "`a % b` is what is left of dividing, and `div(a, b)` the whole part",
    ),
    (
        &["over"],
        "`window(by = a, order = b, n = row_number())` works on neighbouring rows",
    ),
    (&["if"], "`if a { b } else { c }` chooses a value"),
    (
        &["for"],
        "`map(xs, fn(x) { x + 1 })` makes a list from another",
    ),
];

/// Words that begin a statement in another language.
const FIRST: &[(&[&str], &str)] = &[
    (
        &["def", "function", "func", "fun", "sub", "proc"],
        "a function is declared as in `fn double(x: int) -> int { x * 2 }`",
    ),
    (
        &["var", "const", "val", "set", "dim"],
        "a name gets its value as in `let x = 1`",
    ),
    (
        &["return"],
        "the value of a function is that of its last line, without a word before it",
    ),
    (
        &["for", "foreach", "while", "loop"],
        "there are no loops: `each(xs, f)` calls a function with each item, `map` and `fold` \
         compute with a list, and a table is worked on as a whole",
    ),
    (&["elif", "elsif", "elseif"], "write `else if`"),
    (
        &["case", "switch", "when"],
        "`match x { 1 => \"one\", _ => \"more\" }` chooses by value",
    ),
    (
        &["try"],
        "an error stops the program; `try_to_int` and the like give null instead",
    ),
    (
        &["class", "struct", "record", "interface"],
        "a type is declared as in `type T = { id: int }`",
    ),
    (
        &["from", "require", "include", "using", "source"],
        "a file is brought in as in `import \"lib.bgo\"`",
    ),
    (
        &["select", "with"],
        "a query starts from a table, as in `sales |> where(qty > 5) |> select(region, qty)`",
    ),
    (&["lambda"], "a function is written as in `fn(x) { x + 1 }`"),
];

fn find(table: &[(&[&str], &'static str)], word: &str) -> Option<&'static str> {
    let word = word.to_lowercase();
    let known = table.iter().find(|(words, _)| words.contains(&&*word));
    known.map(|(_, advice)| *advice)
}

/// What to use in place of a function of another language.
pub fn function(name: &str) -> Option<&'static str> {
    find(FUNCTIONS, name)
}

/// What to write in place of a name that has a value in another language.
pub fn name(name: &str) -> Option<&'static str> {
    find(NAMES, name)
}

/// What to write in place of a word that follows a value in another language.
pub(crate) fn after_value(word: &str) -> Option<&'static str> {
    find(AFTER_VALUE, word)
}

/// What to write in place of a word that begins a statement in another language.
pub(crate) fn first(word: &str) -> Option<&'static str> {
    find(FIRST, word)
}

/// Every piece of advice, for the test that it names functions that there are.
#[doc(hidden)]
pub fn all() -> impl Iterator<Item = &'static str> {
    let tables = [FUNCTIONS, NAMES, AFTER_VALUE, FIRST];
    tables.into_iter().flatten().map(|(_, advice)| *advice)
}
