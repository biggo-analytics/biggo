//! The path to a value inside a JSON value: `user.name`, `items[0].price`.

/// The way from a JSON value to one inside it.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonPath {
    pub steps: Vec<Step>,
}

/// One step: to a field of an object, or to an item of an array, counted from 0.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Field(Box<str>),
    Item(usize),
}

impl JsonPath {
    /// Reads a path. An error says what is wrong with it.
    pub fn new(path: &str) -> Result<JsonPath, String> {
        let wrong = |what: &str| {
            Err(format!(
                "`{path}` is no path into a JSON value: {what}; a path looks like `user.name` or \
                 `items[0].price`"
            ))
        };
        if path.is_empty() {
            let message = "an empty string is no path into a JSON value; `$` is the whole value, \
                           and a path looks like `user.name` or `items[0].price`";
            return Err(message.to_string());
        }
        let mut steps = Vec::new();
        // Other programs write a `$` for the value as a whole.
        let mut rest = match path.strip_prefix('$') {
            Some(rest) if rest.is_empty() || rest.starts_with(['.', '[']) => {
                rest.strip_prefix('.').unwrap_or(rest)
            }
            _ => path,
        };
        if path == "$" {
            return Ok(JsonPath { steps });
        }
        if rest.is_empty() {
            return wrong("a name is missing");
        }
        loop {
            if let Some(bracket) = rest.strip_prefix('[') {
                let quote = bracket.chars().next().filter(|c| matches!(c, '"' | '\''));
                let (step, after) = match quote {
                    // A name that has a point or a bracket in it.
                    Some(quote) => match bracket[1..].split_once(quote) {
                        Some((name, after)) => (Step::Field(name.into()), after),
                        None => return wrong("a quote is not closed"),
                    },
                    None => {
                        let digits = bracket.find(|c: char| !c.is_ascii_digit());
                        let (number, after) = bracket.split_at(digits.unwrap_or(bracket.len()));
                        match number.parse() {
                            Ok(number) => (Step::Item(number), after),
                            Err(_) => {
                                return wrong(
                                    "brackets hold the place of an item, counted from 0, or a name \
                                     in quotes",
                                );
                            }
                        }
                    }
                };
                let Some(after) = after.strip_prefix(']') else {
                    return wrong("a bracket is not closed");
                };
                steps.push(step);
                rest = after;
            } else {
                let end = rest.find(['.', '[']).unwrap_or(rest.len());
                if end == 0 {
                    return wrong("a name is missing");
                }
                steps.push(Step::Field(rest[..end].into()));
                rest = &rest[end..];
            }
            // After a step comes a point and a name, a bracket, or nothing.
            match rest.strip_prefix('.') {
                Some(name) if name.is_empty() || name.starts_with(['.', '[']) => {
                    return wrong("a name is missing");
                }
                Some(name) => rest = name,
                None if rest.is_empty() => return Ok(JsonPath { steps }),
                None if rest.starts_with('[') => {}
                None => return wrong("a point is missing"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_read() {
        let field = |name: &str| Step::Field(name.into());
        let steps = |path: &str| JsonPath::new(path).unwrap().steps;
        assert_eq!(steps("name"), [field("name")]);
        assert_eq!(
            steps("user.first name"),
            [field("user"), field("first name")]
        );
        assert_eq!(
            steps("items[0].tags[12]"),
            [field("items"), Step::Item(0), field("tags"), Step::Item(12)]
        );
        assert_eq!(steps("[2][0]"), [Step::Item(2), Step::Item(0)]);
        assert_eq!(steps("$.a"), [field("a")]);
        assert_eq!(steps("$[1]"), [Step::Item(1)]);
        assert_eq!(steps("$"), []);
        assert_eq!(steps("$price"), [field("$price")]);
        assert_eq!(
            steps("a[\"b.c\"]['d[0]'].ที่อยู่"),
            [field("a"), field("b.c"), field("d[0]"), field("ที่อยู่")]
        );
    }

    #[test]
    fn what_is_no_path_is_refused() {
        for path in [
            "",
            "$.",
            ".",
            "a.",
            ".a",
            "a..b",
            "a.[0]",
            "a[",
            "a[x]",
            "a[-1]",
            "a[0",
            "a[0]b",
            "a[\"b]",
            "a[\"b\"",
            "a[*]",
            "a[]",
            "a[99999999999999999999]",
        ] {
            let message = JsonPath::new(path).unwrap_err();
            assert!(message.contains("is no path"), "{path}: {message}");
        }
    }
}
