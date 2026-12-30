//! The ranges that `cut` puts numbers into. The checker looks at those that are written out in
//! a program, the virtual machine and the engine at the others.

use std::sync::Arc;

use biggo_syntax::scalar::{decimal_from_int, float_trunc, format_decimal};

use crate::{DataType, Scalar};

/// Ranges of numbers. Each goes from its edge up to the next one, which it does not hold, and
/// the last has no end.
pub struct Ranges {
    edges: Edges,
    /// What each range is called.
    pub labels: Vec<Arc<str>>,
}

/// The edges, in the type of the numbers that are looked up.
enum Edges {
    Int(Vec<i64>),
    Float(Vec<f64>),
    Decimal(Vec<i128>),
}

/// An edge as people write it: a whole number without a point.
fn shown(edge: &Scalar) -> String {
    match edge {
        Scalar::Float(edge) if float_trunc(*edge, 0) == *edge && edge.abs() < 1e15 => {
            format!("{edge:.0}")
        }
        Scalar::Decimal(edge) => {
            let text = format_decimal(*edge);
            match text.contains('.') {
                true => text.trim_end_matches('0').trim_end_matches('.').to_string(),
                false => text,
            }
        }
        edge => edge.to_string(),
    }
}

impl Ranges {
    /// Ranges for numbers of the type `of`, with `labels` or, without them, with names that say
    /// what they hold. An error says what is wrong with the edges or the labels.
    pub fn new(
        edges: &[Scalar],
        labels: Option<&[Scalar]>,
        of: DataType,
    ) -> Result<Ranges, String> {
        let float = |edge: &Scalar| match edge {
            Scalar::Int(edge) => *edge as f64,
            Scalar::Float(edge) => *edge,
            Scalar::Decimal(edge) => biggo_syntax::scalar::decimal_to_float(*edge),
            _ => f64::NAN,
        };
        let numbers = match of {
            DataType::Int => {
                let whole = edges.iter().map(|edge| match edge {
                    Scalar::Int(edge) => Some(*edge),
                    _ => None,
                });
                whole.collect::<Option<_>>().map(Edges::Int)
            }
            DataType::Decimal => {
                let exact = edges.iter().map(|edge| match edge {
                    Scalar::Int(edge) => Some(decimal_from_int(*edge)),
                    Scalar::Decimal(edge) => Some(*edge),
                    _ => None,
                });
                exact.collect::<Option<_>>().map(Edges::Decimal)
            }
            _ => Some(Edges::Float(edges.iter().map(float).collect())),
        };
        let Some(numbers) = numbers else {
            return Err("internal error: `cut` with edges of another type".into());
        };
        let unordered = match &numbers {
            Edges::Int(edges) => edges.windows(2).position(|two| two[0] >= two[1]),
            Edges::Decimal(edges) => edges.windows(2).position(|two| two[0] >= two[1]),
            Edges::Float(edges) => {
                if edges.iter().any(|edge| edge.is_nan()) {
                    return Err("an edge of `cut` is not a number".into());
                }
                edges.windows(2).position(|two| two[0] >= two[1])
            }
        };
        if let Some(at) = unordered {
            return Err(format!(
                "the edges of `cut` go up, and {} does not come before {}",
                shown(&edges[at]),
                shown(&edges[at + 1])
            ));
        }
        let labels = match labels {
            Some(labels) => {
                if labels.len() != edges.len() {
                    return Err(miscounted(edges, labels.len()));
                }
                let text = |label: &Scalar| match label {
                    Scalar::Str(label) => label.clone(),
                    other => other.to_string().into(),
                };
                labels.iter().map(text).collect()
            }
            None => named(edges, of),
        };
        Ok(Ranges {
            edges: numbers,
            labels,
        })
    }

    pub fn of_int(&self, value: i64) -> Option<usize> {
        match &self.edges {
            Edges::Int(edges) => edges.partition_point(|edge| *edge <= value).checked_sub(1),
            _ => None,
        }
    }

    /// The range of a float. One that is not a number is in none.
    pub fn of_float(&self, value: f64) -> Option<usize> {
        match &self.edges {
            Edges::Float(edges) => edges.partition_point(|edge| *edge <= value).checked_sub(1),
            _ => None,
        }
    }

    pub fn of_decimal(&self, value: i128) -> Option<usize> {
        match &self.edges {
            Edges::Decimal(edges) => edges.partition_point(|edge| *edge <= value).checked_sub(1),
            _ => None,
        }
    }
}

fn miscounted(edges: &[Scalar], labels: usize) -> String {
    let (count, last) = match edges {
        [] => return format!("`cut` has no edges, and {labels} labels"),
        [last] => ("one edge makes one range".to_string(), last),
        [.., last] => {
            let count = edges.len();
            (format!("{count} edges make {count} ranges"), last)
        }
    };
    let there = match labels {
        1 => "there is 1 label".to_string(),
        labels => format!("there are {labels} labels"),
    };
    format!(
        "{count}, the last of which is {} or more, and {there}",
        shown(last)
    )
}

/// Names that say what the ranges hold: `0 to 17` of whole numbers, and of others `0 to <18`.
fn named(edges: &[Scalar], of: DataType) -> Vec<Arc<str>> {
    let mut names = Vec::with_capacity(edges.len());
    for two in edges.windows(2) {
        let start = shown(&two[0]);
        names.push(match (of, &two[0], &two[1]) {
            (DataType::Int, Scalar::Int(first), Scalar::Int(next)) if *first == next - 1 => start,
            (DataType::Int, _, Scalar::Int(next)) => format!("{start} to {}", next - 1),
            (_, _, next) => format!("{start} to <{}", shown(next)),
        });
    }
    names.extend(edges.last().map(|last| format!("{} or more", shown(last))));
    names.into_iter().map(Arc::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ints(edges: &[i64]) -> Vec<Scalar> {
        edges.iter().map(|edge| Scalar::Int(*edge)).collect()
    }

    fn names(edges: &[Scalar], of: DataType) -> Vec<String> {
        let ranges = Ranges::new(edges, None, of).unwrap();
        ranges
            .labels
            .iter()
            .map(|label| label.to_string())
            .collect()
    }

    #[test]
    fn a_range_holds_its_edge_and_not_the_next() {
        let ranges = Ranges::new(&ints(&[0, 18, 65]), None, DataType::Int).unwrap();
        let found: Vec<_> = [-1, 0, 17, 18, 64, 65, i64::MAX]
            .map(|age| ranges.of_int(age))
            .into();
        let expected = [None, Some(0), Some(0), Some(1), Some(1), Some(2), Some(2)];
        assert_eq!(found, expected);
        let ranges = Ranges::new(&ints(&[0, 18]), None, DataType::Float).unwrap();
        let found: Vec<_> = [-0.5, -0.0, 17.99, 18.0, f64::INFINITY, f64::NAN]
            .map(|value| ranges.of_float(value))
            .into();
        assert_eq!(found, [None, Some(0), Some(0), Some(1), Some(1), None]);
        let ranges = Ranges::new(&ints(&[0, 2]), None, DataType::Decimal).unwrap();
        assert_eq!(ranges.of_decimal(1_999_999), Some(0));
        assert_eq!(ranges.of_decimal(2_000_000), Some(1));
        let none = Ranges::new(&[], None, DataType::Int).unwrap();
        assert_eq!(none.of_int(5), None);
    }

    #[test]
    fn names_say_what_a_range_holds() {
        use Scalar::{Decimal, Float};
        assert_eq!(
            names(&ints(&[-10, 0, 1, 18, 65]), DataType::Int),
            ["-10 to -1", "0", "1 to 17", "18 to 64", "65 or more"]
        );
        assert_eq!(
            names(&ints(&[0, 18]), DataType::Float),
            ["0 to <18", "18 or more"]
        );
        assert_eq!(
            names(&[Float(-0.5), Float(100.0), Float(1e20)], DataType::Float),
            ["-0.5 to <100", "100 to <1e20", "1e20 or more"]
        );
        assert_eq!(
            names(
                &[Decimal(1_500_000), Decimal(20_000_000)],
                DataType::Decimal
            ),
            ["1.5 to <20", "20 or more"]
        );
    }

    #[test]
    fn edges_go_up_and_have_a_label_each() {
        let wrong = |edges: &[Scalar], labels: Option<&[Scalar]>, of| {
            Ranges::new(edges, labels, of).err().unwrap()
        };
        assert_eq!(
            wrong(&ints(&[0, 65, 18]), None, DataType::Int),
            "the edges of `cut` go up, and 65 does not come before 18"
        );
        assert_eq!(
            wrong(&ints(&[5, 5]), None, DataType::Float),
            "the edges of `cut` go up, and 5 does not come before 5"
        );
        assert_eq!(
            wrong(&[Scalar::Float(f64::NAN)], None, DataType::Float),
            "an edge of `cut` is not a number"
        );
        let two = [Scalar::Str("low".into()), Scalar::Str("high".into())];
        assert_eq!(
            wrong(&ints(&[0, 18, 65]), Some(&two), DataType::Int),
            "3 edges make 3 ranges, the last of which is 65 or more, and there are 2 labels"
        );
        assert_eq!(
            wrong(&ints(&[0]), Some(&two), DataType::Int),
            "one edge makes one range, the last of which is 0 or more, and there are 2 labels"
        );
        assert!(Ranges::new(&ints(&[0, 9]), Some(&two), DataType::Int).is_ok());
    }
}
