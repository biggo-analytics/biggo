//! Which values the patterns of a `match` take: whether each value has an arm, whether an arm
//! has a value left, and whether a name can stand for null.
//!
//! The values of a type that a pattern can name are in an order, that of `<`. Here they are
//! whole numbers in the same order, so that what a pattern takes is a range of numbers.

use std::sync::Arc;

use biggo_plan::{BinaryOp, Date, Name, Quoted, scalar};

use crate::hir::ExprKind;
use crate::ty::Type;

/// Of how many regions what is left may consist. It takes many arms that each name several
/// fields of a record to get there. Then nothing is known of what is left.
const MOST_REGIONS: usize = 4096;

const MICROS_PER_DAY: i128 = 86_400_000_000;
const DECIMAL_ONE: i128 = 10i128.pow(scalar::DECIMAL_SCALE);
/// A decimal has 38 digits.
const DECIMAL_LAST: i128 = 10i128.pow(38) - 1;

/// Some of the values of a type.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Region {
    /// The numbers of the values, as ranges from the lowest to the highest. A range holds its
    /// ends, and does not touch the next one.
    Line {
        null: bool,
        ranges: Vec<(i128, i128)>,
    },
    /// The records with each combination of the values of their fields. There is none of them
    /// without `fields`.
    Record {
        null: bool,
        fields: Option<Vec<Region>>,
    },
}

impl Region {
    /// Puts `region` among `regions`, as part of one of them if it can be.
    pub(crate) fn add(regions: &mut Vec<Region>, region: Region) {
        if let [Region::Line { null, ranges }] = &mut regions[..]
            && let Region::Line {
                null: other_null,
                ranges: others,
            } = &region
        {
            *null |= other_null;
            for other in others {
                join(ranges, *other);
            }
            return;
        }
        regions.push(region);
    }

    pub(crate) fn is_empty(&self) -> bool {
        match self {
            Region::Line { null, ranges } => !null && ranges.is_empty(),
            Region::Record { null, fields } => !null && fields.is_none(),
        }
    }

    /// The null among the values.
    pub(crate) fn only_null(&self) -> Region {
        match self {
            Region::Line { null, .. } => Region::Line {
                null: *null,
                ranges: Vec::new(),
            },
            Region::Record { null, .. } => Region::Record {
                null: *null,
                fields: None,
            },
        }
    }

    /// The values that are in both regions, which are of one type.
    pub(crate) fn and(&self, other: &Region) -> Region {
        match (self, other) {
            (
                Region::Line { null, ranges },
                Region::Line {
                    null: other_null,
                    ranges: others,
                },
            ) => {
                let mut both = Vec::new();
                let from = others
                    .first()
                    .map_or(0, |(low, _)| ranges.partition_point(|(_, high)| high < low));
                let mut left = ranges[from..].iter().peekable();
                let mut right = others.iter().peekable();
                while let (Some(a), Some(b)) = (left.peek(), right.peek()) {
                    let (low, high) = (a.0.max(b.0), a.1.min(b.1));
                    if low <= high {
                        both.push((low, high));
                    }
                    if a.1 < b.1 {
                        left.next();
                    } else {
                        right.next();
                    }
                }
                Region::Line {
                    null: *null && *other_null,
                    ranges: both,
                }
            }
            (
                Region::Record { null, fields },
                Region::Record {
                    null: other_null,
                    fields: others,
                },
            ) => {
                let fields = fields.as_ref().zip(others.as_ref());
                let fields = fields.map(|(fields, others)| {
                    let both = fields.iter().zip(others);
                    both.map(|(a, b)| a.and(b)).collect::<Vec<Region>>()
                });
                Region::Record {
                    null: *null && *other_null,
                    fields: fields.filter(|fields| !fields.iter().any(Region::is_empty)),
                }
            }
            _ => unreachable!("both regions are of one type"),
        }
    }

    /// The values that are not in `other`, as regions that have none in common.
    fn without(&self, other: &Region) -> Vec<Region> {
        let mut rest = Vec::new();
        match (self, other) {
            (
                Region::Line { null, ranges },
                Region::Line {
                    null: other_null,
                    ranges: others,
                },
            ) => {
                let mut ranges = ranges.clone();
                for other in others {
                    cut(&mut ranges, *other);
                }
                rest.push(Region::Line {
                    null: *null && !other_null,
                    ranges,
                });
            }
            (
                Region::Record { null, fields },
                Region::Record {
                    null: other_null,
                    fields: others,
                },
            ) => {
                rest.push(Region::Record {
                    null: *null && !other_null,
                    fields: fields.clone().filter(|_| others.is_none()),
                });
                if let (Some(fields), Some(others)) = (fields, others) {
                    // For each field, the records that have a value of their own there, and
                    // one that `other` has too in every field before.
                    let mut shared = fields.clone();
                    for (index, other) in others.iter().enumerate() {
                        for part in fields[index].without(other) {
                            let mut fields = shared.clone();
                            fields[index] = part;
                            rest.push(Region::Record {
                                null: false,
                                fields: Some(fields),
                            });
                        }
                        shared[index] = fields[index].and(other);
                        if shared[index].is_empty() {
                            break;
                        }
                    }
                }
            }
            _ => unreachable!("both regions are of one type"),
        }
        rest.retain(|region| !region.is_empty());
        rest
    }

    /// Whether null is among the values of the part that is found at `path`, by the positions
    /// of the fields that lead to it.
    fn null_at(&self, path: &[u32]) -> bool {
        match (self, path) {
            (Region::Line { null, .. } | Region::Record { null, .. }, []) => *null,
            (
                Region::Record {
                    fields: Some(fields),
                    ..
                },
                [field, rest @ ..],
            ) => fields[*field as usize].null_at(rest),
            _ => false,
        }
    }
}

/// Puts the numbers from `low` to `high` among those of `ranges`.
fn join(ranges: &mut Vec<(i128, i128)>, (mut low, mut high): (i128, i128)) {
    // The ranges that the new one meets or touches become one with it.
    let first = ranges.partition_point(|range| range.1 + 1 < low);
    let met = ranges[first..].partition_point(|range| range.0 <= high + 1);
    if met > 0 {
        low = low.min(ranges[first].0);
        high = high.max(ranges[first + met - 1].1);
    }
    ranges.splice(first..first + met, [(low, high)]);
}

/// Takes the numbers from `low` to `high` away from those of `ranges`.
fn cut(ranges: &mut Vec<(i128, i128)>, (low, high): (i128, i128)) {
    let first = ranges.partition_point(|range| range.1 < low);
    let met = ranges[first..].partition_point(|range| range.0 <= high);
    if met == 0 {
        return;
    }
    // What the first and the last of the ranges it meets have beside it.
    let below = (ranges[first].0, low - 1);
    let above = (high + 1, ranges[first + met - 1].1);
    let rest = [below, above].into_iter().filter(|(low, high)| low <= high);
    ranges.splice(first..first + met, rest);
}

/// The numbers of the values of each type.
#[derive(Default)]
pub(crate) struct Numbers {
    /// The strings that the patterns of the `match` name, in order. Each has a number, and
    /// those between two of them share one, as no pattern tells them apart.
    strings: Vec<Arc<str>>,
}

impl Numbers {
    pub(crate) fn new(mut strings: Vec<Arc<str>>) -> Self {
        strings.sort_unstable();
        strings.dedup();
        Self { strings }
    }

    /// The first and the last number of the values of a type that has no `?`.
    fn ends(&self, ty: &Type) -> (i128, i128) {
        match ty {
            Type::Bool => (0, 1),
            Type::Int | Type::DateTime | Type::Duration => (i64::MIN.into(), i64::MAX.into()),
            Type::Date => (i32::MIN.into(), i32::MAX.into()),
            Type::Decimal => (-DECIMAL_LAST, DECIMAL_LAST),
            Type::Float => (number(f64::NEG_INFINITY), number(f64::NAN)),
            Type::Str => {
                // No string comes before the empty one.
                let from_start = self.strings.first().is_some_and(|text| text.is_empty());
                let last = 2 * self.strings.len() as i128;
                (if from_start { 1 } else { 0 }, last)
            }
            // No pattern names a value of the others.
            _ => (0, 0),
        }
    }

    /// All values of a type.
    pub(crate) fn all(&self, ty: &Type) -> Region {
        let (inner, null) = ty.split_null();
        match inner {
            Type::Record(fields) => Region::Record {
                null,
                fields: Some(fields.iter().map(|(_, ty)| self.all(ty)).collect()),
            },
            inner => Region::Line {
                null,
                ranges: vec![self.ends(inner)],
            },
        }
    }

    /// The values of type `ty`, null not among them, of which `value op literal` is true.
    pub(crate) fn passing(&self, ty: &Type, op: BinaryOp, literal: &ExprKind) -> Region {
        let ty = ty.split_null().0;
        let (first, last) = self.ends(ty);
        // The number of the literal, or the one before the place where it would stand.
        let (at, exact) = self.place(ty, literal);
        let next = if exact { at } else { at + 1 };
        let (low, high) = match op {
            BinaryOp::Eq => (next, at),
            BinaryOp::Lt => (first, next - 1),
            BinaryOp::Le => (first, at),
            BinaryOp::Gt => (at + 1, last),
            BinaryOp::Ge => (next, last),
            other => unreachable!("no pattern compares with {other:?}"),
        };
        let (low, high) = (low.max(first), high.min(last));
        let ranges = if low <= high {
            vec![(low, high)]
        } else {
            Vec::new()
        };
        Region::Line {
            null: false,
            ranges,
        }
    }

    /// The number of a literal among the values of type `ty`, which it is compared with, and
    /// whether it is one of them. If it is not, as 1.5 among the ints, the number is that of
    /// the last value before it.
    fn place(&self, ty: &Type, literal: &ExprKind) -> (i128, bool) {
        let whole = |value: f64| (value.floor() as i128, value.floor() == value);
        let part = |value: i128, of: i128| (value.div_euclid(of), value.rem_euclid(of) == 0);
        let number = match (ty, literal) {
            (Type::Int, ExprKind::Float(value)) => return whole(*value),
            (Type::Int, ExprKind::Decimal(value)) => return part(*value, DECIMAL_ONE),
            (Type::Decimal, ExprKind::Float(value)) => return whole(*value * DECIMAL_ONE as f64),
            (Type::Date, ExprKind::DateTime(value)) => {
                return part((*value).into(), MICROS_PER_DAY);
            }
            (Type::Float, ExprKind::Int(value)) => number(*value as f64),
            (Type::Float, ExprKind::Decimal(value)) => number(scalar::decimal_to_float(*value)),
            (Type::Decimal, ExprKind::Int(value)) => scalar::decimal_from_int(*value),
            (Type::DateTime, ExprKind::Date(days)) => i128::from(*days) * MICROS_PER_DAY,
            (_, ExprKind::Bool(value)) => (*value).into(),
            (_, ExprKind::Int(value) | ExprKind::DateTime(value)) => (*value).into(),
            (_, ExprKind::Date(days)) => (*days).into(),
            (_, ExprKind::Decimal(value)) => *value,
            (_, ExprKind::Float(value)) => number(*value),
            (_, ExprKind::Str(text)) => {
                let before = self.strings.partition_point(|other| other < text);
                2 * before as i128 + 1
            }
            other => unreachable!("not a literal of a pattern: {other:?}"),
        };
        (number, true)
    }

    /// One of the values of `region`, which are of type `ty`, as a program writes it. `None` if
    /// it takes no thought to name one, or none can be named.
    fn example(&self, ty: &Type, region: &Region) -> Option<String> {
        let inner = ty.split_null().0;
        match (region, inner) {
            (Region::Line { null, ranges }, _) => {
                let (first, last) = self.ends(inner);
                // A gap between two patterns is what is overlooked most easily, then null.
                let gap = ranges
                    .iter()
                    .find(|(low, high)| *low > first && *high < last);
                let gap = gap.and_then(|&(low, high)| self.written(inner, low, high));
                let null = null.then(|| "null".to_string());
                gap.or(null).or_else(|| {
                    let mut ends = ranges.iter().rev();
                    ends.find_map(|&(low, high)| match (low > first, high < last) {
                        (true, _) => self.written(inner, low, high),
                        (false, true) => self.written(inner, high, low),
                        (false, false) => None,
                    })
                })
            }
            (Region::Record { fields: None, .. }, _) => Some("null".to_string()),
            (
                Region::Record {
                    fields: Some(regions),
                    ..
                },
                Type::Record(fields),
            ) => {
                let mut named = Vec::new();
                for ((name, ty), region) in fields.iter().zip(regions) {
                    if *region != self.all(ty)
                        && let Some(value) = self.example(ty, region)
                    {
                        named.push(format!("{}: {value}", Name(name)));
                    }
                }
                (!named.is_empty()).then(|| format!("{{ {} }}", named.join(", ")))
            }
            _ => None,
        }
    }

    /// The first number that there is on the way from the value `from` to the value `to`, or
    /// the first whole one, as a program writes it.
    fn written(&self, ty: &Type, from: i128, to: i128) -> Option<String> {
        let date = |days: i128| Date::from_days(i32::try_from(days).ok()?);
        let on_the_way = |number: i128| from.min(to) <= number && number <= from.max(to);
        Some(match ty {
            Type::Bool => (from != 0).to_string(),
            Type::Int => from.to_string(),
            Type::Float => {
                let exact = value(from);
                let whole = if from <= to {
                    exact.ceil()
                } else {
                    exact.floor()
                };
                let shown = match on_the_way(number(whole)) {
                    true => whole,
                    false => exact,
                };
                if !shown.is_finite() {
                    return None;
                }
                scalar::format_float(shown)
            }
            Type::Decimal => {
                let below = from.div_euclid(DECIMAL_ONE) * DECIMAL_ONE;
                let whole = match from <= to && below < from {
                    true => below + DECIMAL_ONE,
                    false => below,
                };
                let shown = if on_the_way(whole) { whole } else { from };
                format!("{}d", scalar::format_decimal(shown))
            }
            Type::Str => {
                let index = usize::try_from(from.div_euclid(2)).ok()?;
                let named = from.rem_euclid(2) == 1;
                Quoted(self.strings.get(index).filter(|_| named)?).to_string()
            }
            Type::Date => format!("@{}", date(from)?),
            Type::DateTime => {
                date(from.div_euclid(MICROS_PER_DAY))?;
                format!("@{}", scalar::format_datetime(i64::try_from(from).ok()?))
            }
            _ => return None,
        })
    }
}

/// The number of a float. NaN comes last, as in every comparison, and both zeros are one.
fn number(value: f64) -> i128 {
    if value.is_nan() {
        number(f64::INFINITY) + 1
    } else if value < 0.0 {
        -i128::from((-value).to_bits())
    } else {
        i128::from(value.abs().to_bits())
    }
}

/// The float that has this number.
fn value(number: i128) -> f64 {
    let bits = u64::try_from(number.unsigned_abs()).expect("the number of a float");
    let value = f64::from_bits(bits);
    if number < 0 { -value } else { value }
}

/// The values for which the arms of a `match` that came so far have no pattern.
#[derive(Clone, Debug)]
pub(crate) struct Left {
    /// `None` once it takes too many regions to say.
    regions: Option<Vec<Region>>,
}

impl Left {
    pub(crate) fn all(all: Region) -> Self {
        Self {
            regions: Some(vec![all]),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.regions.as_ref().is_some_and(Vec::is_empty)
    }

    /// Whether one of the values in `taken` is left.
    pub(crate) fn has(&self, taken: &[Region]) -> bool {
        let Some(regions) = &self.regions else {
            return true;
        };
        let mut pairs = regions
            .iter()
            .flat_map(|region| taken.iter().map(move |taken| region.and(taken)));
        pairs.any(|both| !both.is_empty())
    }

    pub(crate) fn remove(&mut self, taken: &[Region]) {
        for taken in taken {
            let Some(regions) = &mut self.regions else {
                return;
            };
            // Without a copy of all the ranges, of which there can be many.
            if let [Region::Line { null, ranges }] = &mut regions[..]
                && let Region::Line {
                    null: taken_null,
                    ranges: taken,
                } = taken
            {
                *null &= !taken_null;
                for taken in taken {
                    cut(ranges, *taken);
                }
                regions.retain(|region| !region.is_empty());
                continue;
            }
            let rest: Vec<Region> = regions
                .iter()
                .flat_map(|region| region.without(taken))
                .collect();
            self.regions = (rest.len() <= MOST_REGIONS).then_some(rest);
        }
    }

    /// Nothing is left: something took every value.
    pub(crate) fn clear(&mut self) {
        self.regions = Some(Vec::new());
    }

    /// Whether null is left for the part at `path` of a value that is in `taken`.
    pub(crate) fn null_at(&self, taken: &[Region], path: &[u32]) -> bool {
        let Some(regions) = &self.regions else {
            return true;
        };
        let mut pairs = regions
            .iter()
            .flat_map(|region| taken.iter().map(move |taken| region.and(taken)));
        pairs.any(|both| both.null_at(path))
    }

    /// A value of type `ty` that is left, as a program writes it, if there is one worth
    /// naming.
    pub(crate) fn example(&self, numbers: &Numbers, ty: &Type) -> Option<String> {
        let regions = self.regions.as_ref()?;
        regions
            .iter()
            .find_map(|region| numbers.example(ty, region))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A value of the record that the test matches, whose fields are an int, a bool and a
    /// string, the first and the last of which can be null.
    type Sample = (Option<i64>, bool, Option<&'static str>);

    /// Every int, bool and string that some pattern of the test tells from the others.
    fn samples() -> Vec<Sample> {
        let ints = [None].into_iter().chain((-1..=5).map(Some));
        let strings = [None].into_iter();
        let strings = strings.chain(["", "a", "b", "ba", "c", "d"].map(Some));
        ints.flat_map(|a| {
            let pairs = [false, true].into_iter();
            let strings = strings.clone();
            pairs.flat_map(move |b| strings.clone().map(move |c| (a, b, c)))
        })
        .collect()
    }

    /// A literal and the operator that a pattern compares it with.
    #[derive(Clone, Copy, Debug)]
    enum Test<T> {
        Any,
        Null,
        Is(BinaryOp, T),
    }

    impl<T: PartialOrd + Copy> Test<T> {
        fn passes(self, value: Option<T>) -> bool {
            match (self, value) {
                (Test::Any, _) | (Test::Null, None) => true,
                (Test::Null, Some(_)) | (Test::Is(..), None) => false,
                (Test::Is(op, literal), Some(value)) => match op {
                    BinaryOp::Eq => value == literal,
                    BinaryOp::Lt => value < literal,
                    BinaryOp::Le => value <= literal,
                    BinaryOp::Gt => value > literal,
                    _ => value >= literal,
                },
            }
        }

        fn region(self, numbers: &Numbers, ty: &Type, literal: impl Fn(T) -> ExprKind) -> Region {
            match self {
                Test::Any => numbers.all(ty),
                Test::Null => numbers.all(ty).only_null(),
                Test::Is(op, value) => numbers.passing(ty, op, &literal(value)),
            }
        }
    }

    /// Compares what is worked out with regions with what comes of trying every value.
    #[test]
    fn regions_agree_with_trying_every_value() {
        let mut state = 1u64;
        let mut random = |below: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) % below
        };
        let (int, bool, string) = (Type::Int.or_null(), Type::Bool, Type::Str.or_null());
        let ty = Type::Record(Arc::new(vec![
            ("a".into(), int.clone()),
            ("b".into(), bool.clone()),
            ("c".into(), string.clone()),
        ]));
        let ops = [
            BinaryOp::Eq,
            BinaryOp::Lt,
            BinaryOp::Le,
            BinaryOp::Gt,
            BinaryOp::Ge,
        ];
        let strings = ["", "b", "c"];
        let mut covered = 0;
        for _ in 0..3000 {
            let numbers = Numbers::new(strings.into_iter().map(Arc::from).collect());
            let mut left = Left::all(numbers.all(&ty));
            let mut samples = samples();
            for _ in 0..random(12) {
                let op = |n: u64| ops[n as usize];
                let a = match random(4) {
                    0 => Test::Null,
                    1 => Test::Is(op(random(5)), random(5) as i64),
                    2 => Test::Is(BinaryOp::Ge, random(5) as i64),
                    _ => Test::Any,
                };
                let b = match random(3) {
                    0 => Test::Is(BinaryOp::Eq, random(2) == 0),
                    _ => Test::Any,
                };
                let c = match random(4) {
                    0 => Test::Null,
                    1 | 2 => Test::Is(op(random(5)), strings[random(3) as usize]),
                    _ => Test::Any,
                };
                let taken = [Region::Record {
                    null: false,
                    fields: Some(vec![
                        a.region(&numbers, &int, ExprKind::Int),
                        b.region(&numbers, &bool, ExprKind::Bool),
                        c.region(&numbers, &string, |text| ExprKind::Str(text.into())),
                    ]),
                }];
                let passes = |sample: &Sample| {
                    a.passes(sample.0) && b.passes(Some(sample.1)) && c.passes(sample.2)
                };
                let shown = format!("{a:?} {b:?} {c:?} of {left:?}");
                let nothing = matches!(&taken[0], Region::Record { fields: Some(fields), .. }
                    if fields.iter().any(Region::is_empty));
                assert_eq!(
                    !nothing && left.has(&taken),
                    samples.iter().any(passes),
                    "{shown}"
                );
                assert_eq!(
                    !nothing && left.null_at(&taken, &[2]),
                    samples
                        .iter()
                        .any(|sample| passes(sample) && sample.2.is_none()),
                    "{shown}"
                );
                if !nothing {
                    left.remove(&taken);
                }
                samples.retain(|sample| !passes(sample));
                assert_eq!(left.is_empty(), samples.is_empty(), "{shown}");
                covered += usize::from(samples.is_empty());
            }
        }
        assert!(covered > 100, "{covered}");
    }

    #[test]
    fn floats_are_numbered_in_order() {
        let floats = [
            f64::NEG_INFINITY,
            -1.5,
            -f64::MIN_POSITIVE,
            0.0,
            5e-324,
            1.0,
            f64::INFINITY,
            f64::NAN,
        ];
        assert!(floats.is_sorted_by(|a, b| number(*a) < number(*b)));
        assert_eq!(number(-0.0), number(0.0));
        for float in &floats[..7] {
            assert_eq!(value(number(*float)), *float);
        }
        // No float is between two that follow each other.
        assert_eq!(number(1.0) + 1, number(1.0f64.next_up()));
        assert_eq!(number(-1.0) + 1, number((-1.0f64).next_up()));
    }

    #[test]
    fn literals_of_another_type_fall_between_two_values() {
        let numbers = Numbers::default();
        let ends = |ty: &Type, op, literal: ExprKind| match numbers.passing(ty, op, &literal) {
            Region::Line { ranges, .. } => ranges.first().copied(),
            other => panic!("{other:?}"),
        };
        let (min, max) = (i128::from(i64::MIN), i128::from(i64::MAX));
        let half = || ExprKind::Float(1.5);
        assert_eq!(ends(&Type::Int, BinaryOp::Lt, half()), Some((min, 1)));
        assert_eq!(ends(&Type::Int, BinaryOp::Le, half()), Some((min, 1)));
        assert_eq!(ends(&Type::Int, BinaryOp::Gt, half()), Some((2, max)));
        assert_eq!(ends(&Type::Int, BinaryOp::Ge, half()), Some((2, max)));
        assert_eq!(ends(&Type::Int, BinaryOp::Eq, half()), None);
        let whole = ExprKind::Decimal(2_000_000);
        assert_eq!(
            ends(&Type::Int, BinaryOp::Ge, whole.clone()),
            Some((2, max))
        );
        assert_eq!(ends(&Type::Int, BinaryOp::Eq, whole), Some((2, 2)));
        // The second day of 1970 begins in the middle of nothing, and a time in the day is
        // after the date and before the next one.
        let noon = ExprKind::DateTime(MICROS_PER_DAY as i64 * 3 / 2);
        assert_eq!(ends(&Type::Date, BinaryOp::Eq, noon.clone()), None);
        let from = i128::from(i32::MIN);
        assert_eq!(ends(&Type::Date, BinaryOp::Lt, noon), Some((from, 1)));
    }
}
