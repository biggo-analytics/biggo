# Numeric summaries and time buckets

These commands read comma-separated UTF-8 files with a header. The named
columns must each occur once. Numeric cells are read as finite 64-bit
floating-point values. Empty and whitespace-only cells in a metric are
missing. Invalid numbers stop the command with a data record number.

## Summarize one numeric column

```sh
biggo stats orders.csv amount
```

The result is a JSON object. `count` excludes the `missing` cells. `min`,
`max`, `mean`, `variance`, `skewness` and `excess_kurtosis` use all observed
values. These are population moments, with 3 subtracted from kurtosis.
Skewness and kurtosis are null for constant data. If there are no numeric
values, all six fields and the quantiles are null.

The following estimates use fixed memory.

- `approx_distinct` estimates the number of different numeric values using
  HyperLogLog with 4,096 registers and a small-count correction. Its typical
  relative standard error is about 1.6%. It treats 0 and -0 as equal.
- `approx_p50`, `approx_p90` and `approx_p99` linearly interpolate between
  adjacent values in a sorted sample. Through 8,192 numbers the sample holds
  every number. After that the command uses deterministic reservoir sampling.
  `sample_size` says how many values were retained. A different input order
  can yield different estimates.

## Group measurements into fixed UTC intervals

```sh
biggo resample readings.csv recorded_at temperature 300 > five_minutes.csv
```

The final argument is a positive integer number of seconds. Times can be
integer Unix seconds or ISO dates and datetimes such as
`2026-01-01T07:02:00+07:00`. Offsets are converted to UTC. Times without an
offset use UTC. A digits-only value always means Unix seconds.

Each interval starts at a multiple of the duration from the Unix epoch and
excludes its end. The output CSV has columns `start_epoch,count,min,max,mean`.
The start is in Unix seconds. Only intervals containing a numeric value are
written, in chronological order. The input can be unsorted. The command
keeps a summary for each nonempty interval until it finishes reading.
