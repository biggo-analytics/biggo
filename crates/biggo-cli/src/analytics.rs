//! Single-pass summaries and fixed-duration time buckets for CSV files.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};

use biggo_plan::{Zone, read};
use csv::{Reader, StringRecord};
use serde_json::{Value, json};

use crate::quality::batches;

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

pub fn command(args: &[&str]) -> Result<(), String> {
    run(args, io::stdout().lock()).map_err(|err| err.to_string())
}

fn run(args: &[&str], mut out: impl Write) -> Outcome<()> {
    let open = |path: &str| Reader::from_path(path).map_err(|e| format!("{path}: {e}"));
    match *args {
        ["stats", file, column] => writeln!(out, "{}", stats(open(file)?, column)?)?,
        ["resample", file, time, metric, seconds] => {
            let step = read::ascii_digits(seconds)
                .parse::<i64>()
                .ok()
                .filter(|v| *v > 0)
                .ok_or("seconds must be a positive integer")?;
            resample(open(file)?, time, metric, step, out)?;
        }
        ["stats", ..] => return Err("usage: biggo stats <csv> <column>".into()),
        _ => return Err("usage: biggo resample <csv> <time> <metric> <seconds>".into()),
    }
    Ok(())
}

fn index(names: &StringRecord, name: &str) -> Outcome<usize> {
    let mut places = names.iter().enumerate().filter(|(_, field)| *field == name);
    let (at, _) = places
        .next()
        .ok_or_else(|| format!("missing column {name:?}"))?;
    if places.next().is_some() {
        return Err(format!("repeated column {name:?}").into());
    }
    Ok(at)
}

fn number(text: &str, row: usize, name: &str) -> Result<Option<f64>, String> {
    if biggo_exec::stopped() {
        return Err("stopped".into());
    }
    if text.trim().is_empty() {
        return Ok(None);
    }
    let n = read::ascii_digits(text.trim())
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("row {row}, column {name:?} needs a finite number"))?;
    Ok(Some(n))
}

#[derive(Default)]
struct Summary {
    count: u64,
    min: f64,
    max: f64,
    mean: f64,
    sum: f64,
    correction: f64,
}

impl Summary {
    fn add(&mut self, x: f64) {
        self.count += 1;
        if self.count == 1 {
            self.min = x;
            self.max = x;
            self.mean = x;
            self.sum = x;
        } else {
            self.min = self.min.min(x);
            self.max = self.max.max(x);
            let n = self.count as f64;
            // Neumaier summation retains small terms across cancellation. When the
            // sum overflows, keep updating the mean directly, which can still fit.
            let sum = self.sum + x;
            if sum.is_finite() {
                self.correction += if self.sum.abs() >= x.abs() {
                    (self.sum - sum) + x
                } else {
                    (x - sum) + self.sum
                };
            }
            self.sum = sum;
            let total = sum + self.correction;
            let delta = x - self.mean;
            self.mean = if total.is_finite() {
                total / n
            } else if delta.is_finite() {
                self.mean + delta / n
            } else {
                self.mean * ((n - 1.0) / n) + x / n
            };
        }
    }
}

/// One-pass central moments. Rescale by powers of two so that taking a
/// fourth power does not overflow when the variance still fits.
#[derive(Default)]
struct Moments {
    scale: f64,
    origin: f64,
    offset: f64,
    m2: f64,
    m3: f64,
    m4: f64,
}

impl Moments {
    fn add(&mut self, previous: &Summary, x: f64) {
        if x != 0.0 && x.abs() >= self.scale * 2.0 {
            let scale = f64::from_bits((x.abs().to_bits() & (0x7ff << 52)).max(1 << 52));
            let ratio = self.scale / scale;
            self.offset *= ratio;
            self.m2 *= ratio.powi(2);
            self.m3 *= ratio.powi(3);
            self.m4 *= ratio.powi(4);
            self.scale = scale;
        }
        if previous.count == 0 {
            self.origin = x;
        }
        if self.scale == 0.0 || previous.count == 0 {
            return;
        }
        // Work relative to the first value. Rounding an absolute running mean
        // would erase small changes in a column with a large common offset.
        let n = (previous.count + 1) as f64;
        let delta = (x / self.scale - self.origin / self.scale) - self.offset;
        let step = delta / n;
        self.offset += step;
        let term = delta * step * (n - 1.0);
        self.m4 += term * step * step * (n * n - 3.0 * n + 3.0) + 6.0 * step * step * self.m2
            - 4.0 * step * self.m3;
        self.m3 += term * step * (n - 2.0) - 3.0 * step * self.m2;
        self.m2 += term;
    }
}

// SplitMix64's mixing function. Fixed seeds keep repeated runs reproducible.
fn mix(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e3779b97f4a7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
    value ^ (value >> 31)
}

const BITS: u32 = 12;
const REGISTERS: usize = 1 << BITS;
const SAMPLE: usize = 8192;

fn distinct(registers: &[u8; REGISTERS]) -> u64 {
    let m = REGISTERS as f64;
    let harmonic = registers
        .iter()
        .map(|&v| 2.0f64.powi(-i32::from(v)))
        .sum::<f64>();
    let estimate = (0.7213 / (1.0 + 1.079 / m)) * m * m / harmonic;
    let empty = registers.iter().filter(|&&r| r == 0).count();
    let estimate = if estimate <= 2.5 * m && empty > 0 {
        m * (m / empty as f64).ln()
    } else {
        estimate
    };
    estimate.round() as u64
}

fn stats(mut input: Reader<impl Read>, name: &str) -> Outcome<Value> {
    let column = index(input.headers()?, name)?;
    let mut summary = Summary::default();
    let mut moments = Moments::default();
    let mut missing = 0u64;
    let mut registers = [0u8; REGISTERS];
    let mut sample = Vec::with_capacity(SAMPLE);
    let parse = |first: usize, rows: &[StringRecord]| -> Result<_, String> {
        let mut observations = Vec::with_capacity(rows.len());
        for (i, row) in rows.iter().enumerate() {
            if let Some(x) = number(&row[column], first + i, name)? {
                // HyperLogLog. Both spellings of signed zero denote the same number.
                let hash = mix(if x == 0.0 { 0 } else { x.to_bits() });
                let slot = (hash >> (64 - BITS)) as usize;
                let rank = ((hash << BITS).leading_zeros().min(64 - BITS) + 1) as u8;
                observations.push((x, slot, rank));
            }
        }
        Ok(observations)
    };
    // Keep numerical updates in input order, even when conversion and hashing
    // finish out of order. The reservoir draw uses the global nonblank index.
    batches(&mut input, 0, parse, |_, rows, observations| {
        let observations = observations?;
        missing += (rows.len() - observations.len()) as u64;
        for (x, slot, rank) in observations {
            moments.add(&summary, x);
            summary.add(x);
            registers[slot] = registers[slot].max(rank);
            if sample.len() < SAMPLE {
                sample.push(x);
            } else {
                let slot = (u128::from(mix(summary.count)) * u128::from(summary.count)) >> 64;
                if slot < SAMPLE as u128 {
                    sample[slot as usize] = x;
                }
            }
        }
        Ok(())
    })?;
    sample.sort_unstable_by(f64::total_cmp);
    let quantile = |p: f64| {
        if sample.is_empty() {
            return None;
        }
        let index = (sample.len() - 1) as f64 * p;
        let weight = index.fract();
        Some(
            sample[index.floor() as usize] * (1.0 - weight)
                + sample[index.ceil() as usize] * weight,
        )
    };
    let n = summary.count as f64;
    let any = summary.count != 0;
    let variance = any.then_some(moments.m2 / n.max(1.0) * moments.scale * moments.scale);
    if variance.is_some_and(|v| !v.is_finite()) {
        return Err("population variance exceeds the range of float".into());
    }
    let skewness = (moments.m2 > 0.0).then(|| n.sqrt() * moments.m3 / moments.m2.powf(1.5));
    let kurtosis = (moments.m2 > 0.0).then(|| n * moments.m4 / moments.m2.powi(2) - 3.0);
    Ok(json!({
        "count":summary.count, "missing":missing,
        "min":any.then_some(summary.min), "max":any.then_some(summary.max),
        "mean":any.then_some(summary.mean), "variance":variance,
        "skewness":skewness, "excess_kurtosis":kurtosis,
        "approx_distinct":distinct(&registers).min(summary.count),
        "sample_size":sample.len(),
        "approx_p50":quantile(0.50), "approx_p90":quantile(0.90), "approx_p99":quantile(0.99),
    }))
}

fn resample(
    mut input: Reader<impl Read>,
    time: &str,
    metric: &str,
    step: i64,
    out: impl Write,
) -> Outcome<()> {
    let t = index(input.headers()?, time)?;
    let m = index(input.headers()?, metric)?;
    let utc = Zone::named("UTC")?;
    let mut buckets: BTreeMap<i64, Summary> = BTreeMap::new();
    let parse = |first: usize, rows: &[StringRecord]| -> Result<_, String> {
        let mut points = Vec::with_capacity(rows.len());
        for (i, row) in rows.iter().enumerate() {
            let text = read::ascii_digits(row[t].trim());
            let seconds = text
                .parse::<i64>()
                .ok()
                .or_else(|| {
                    read::datetime(&text, Some(utc))
                        .ok()
                        .map(|us| us.div_euclid(1_000_000))
                })
                .ok_or_else(|| {
                    format!(
                        "row {}, column {time:?} needs a datetime or Unix seconds",
                        first + i
                    )
                })?;
            let start = seconds
                .div_euclid(step)
                .checked_mul(step)
                .ok_or("bucket start out of range")?;
            if let Some(x) = number(&row[m], first + i, metric)? {
                points.push((start, x));
            }
        }
        Ok(points)
    };
    batches(&mut input, 0, parse, |_, _, points| {
        for (start, x) in points? {
            buckets.entry(start).or_default().add(x);
        }
        Ok(())
    })?;
    let mut writer = csv::Writer::from_writer(out);
    writer.write_record(["start_epoch", "count", "min", "max", "mean"])?;
    for (start, values) in buckets {
        writer.serialize((start, values.count, values.min, values.max, values.mean))?;
    }
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(csv: &str) -> Outcome<Value> {
        stats(Reader::from_reader(csv.as_bytes()), "x")
    }

    #[test]
    fn population_moments_and_interpolation() -> Outcome<()> {
        let values = summary("x\n1\n2\n3\n4\n5\n \n")?;
        assert_eq!(values["count"], 5);
        assert_eq!(values["missing"], 1);
        assert_eq!(values["mean"], 3.0);
        assert_eq!(values["variance"], 2.0);
        assert!(values["skewness"].as_f64().unwrap().abs() < 1e-12);
        assert!((values["excess_kurtosis"].as_f64().unwrap() + 1.3).abs() < 1e-12);
        assert!((values["approx_p90"].as_f64().unwrap() - 4.6).abs() < 1e-12);
        let large = summary("x\n-1e100\n1e100\n")?;
        assert_eq!(large["variance"], 1e200);
        assert!((large["excess_kurtosis"].as_f64().unwrap() + 2.0).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn small_differences_survive_a_large_common_offset() -> Outcome<()> {
        let values = summary("x\n10000000000000000\n10000000000000002\n10000000000000004\n")?;
        assert_eq!(values["variance"], 8.0 / 3.0);
        assert_eq!(values["skewness"], 0.0);
        let scaled = summary("x\n0\n1\n4\n7\n8\n")?;
        assert_eq!(scaled["variance"], 10.0);
        assert!(scaled["skewness"].as_f64().unwrap().abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn mean_survives_cancellation_and_sum_overflow() -> Outcome<()> {
        let values = summary("x\n1e16\n1\n-1e16\n")?;
        assert_eq!(values["mean"], 1.0 / 3.0);
        assert_eq!(summary("x\n1e308\n1e308\n")?["mean"], 1e308);
        let mut out = Vec::new();
        let input = "t,x\n0,1e16\n0,1\n0,-1e16\n";
        resample(
            Reader::from_reader(input.as_bytes()),
            "t",
            "x",
            60,
            &mut out,
        )?;
        assert!(String::from_utf8(out)?.ends_with(",0.3333333333333333\n"));
        Ok(())
    }

    #[test]
    fn blanks_constants_and_errors() -> Outcome<()> {
        let blank = summary("x\n \n")?;
        assert_eq!(blank["count"], 0);
        assert_eq!(blank["approx_distinct"], 0);
        assert!(blank["mean"].is_null() && blank["approx_p50"].is_null());
        let constant = summary("x\n-0.0\n0\n")?;
        assert!(constant["skewness"].is_null());
        assert_eq!(constant["approx_distinct"], 1);
        for invalid in ["x\ninf\n", "x\nNaN\n", "x\nabc\n", "x,x\n1,2\n", "y\n1\n"] {
            assert!(summary(invalid).is_err());
        }
        Ok(())
    }

    #[test]
    fn sketches_have_fixed_size_and_reproducible_estimates() -> Outcome<()> {
        let mut data = String::from("x\n");
        for n in 0..50000 {
            data.push_str(&format!("{}\n", n % 25000));
        }
        let result = summary(&data)?;
        assert_eq!(result, summary(&data)?);
        assert_eq!(result["sample_size"], SAMPLE);
        let estimate = result["approx_distinct"].as_u64().unwrap();
        assert!((23_750..=26_250).contains(&estimate));
        let median = result["approx_p50"].as_f64().unwrap();
        assert!((11_750.0..=13_250.0).contains(&median));
        Ok(())
    }

    #[test]
    fn parallel_numeric_and_time_parsing_keep_input_order() {
        let mut data = String::from("t,x\n");
        for i in 0..66_000 {
            let t = ["๑๙๗๐-๐๑-๐๑T๐๐:๐๑:๐๐Z", "۶۰", "-١"][i % 3];
            let x = ["๑e๑๖", "१", "-１e１６", "", "0.๕"][i % 5];
            data.push_str(&format!("{t},{x}\n"));
        }
        let run = |threads| {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            pool.install(|| {
                let values = summary(&data).unwrap();
                let mut csv = Vec::new();
                resample(Reader::from_reader(data.as_bytes()), "t", "x", 60, &mut csv).unwrap();
                let wrong = format!(
                    "x\n{}bad1\n{}bad2\ninvalid,row\n",
                    "1\n".repeat(777),
                    "2\n".repeat(900)
                );
                let err = summary(&wrong).unwrap_err().to_string();
                (values, String::from_utf8(csv).unwrap(), err)
            })
        };
        let actual = run(4);
        assert_eq!(actual, run(1));
        assert_eq!(actual.0["count"], 52_800);
        assert_eq!(actual.0["mean"], 0.375);
        assert!(actual.1.contains("\n-60,17600,") && actual.1.contains("\n60,35200,"));
        assert!(actual.2.starts_with("row 778,"));
    }

    #[test]
    fn unordered_timestamps_share_utc_buckets() -> Outcome<()> {
        let mut out = Vec::new();
        let input =
            "t,n\n60,8\n-1,4\n1970-01-01T07:00:59+07:00,6\n0,2\n1969-12-31T23:59:59.9Z,2\n123,\n";
        resample(
            Reader::from_reader(input.as_bytes()),
            "t",
            "n",
            60,
            &mut out,
        )?;
        assert_eq!(
            std::str::from_utf8(&out)?,
            "start_epoch,count,min,max,mean\n-60,2,2.0,4.0,3.0\n0,2,2.0,6.0,4.0\n60,1,8.0,8.0,8.0\n"
        );
        assert!(run(&["resample", "data", "t", "n", "0"], io::sink()).is_err());
        for bad in ["t,n\ninvalid,7\n", "t,n\n-9223372036854775808,1\n"] {
            assert!(
                resample(
                    Reader::from_reader(bad.as_bytes()),
                    "t",
                    "n",
                    60,
                    io::sink()
                )
                .is_err()
            );
        }
        Ok(())
    }
}
