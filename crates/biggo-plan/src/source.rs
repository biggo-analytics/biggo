//! Where a call such as `read_sql` reads from: a file, or a database server named by a URL.

use std::path::Path;

use crate::plan::Format;

/// What a program writes in place of the path of a file for standard input, where it reads, and
/// for standard output, where it writes. A file of this name is `./-`.
pub const STANDARD: &str = "-";

/// What is wrong with standard input as what the function `name` reads, unless that is text.
pub fn not_from_stdin(name: &str) -> String {
    format!(
        "`{name}` cannot read from standard input, which can only be read from its start to its \
         end; it needs a file"
    )
}

/// What is wrong with standard output as the place that the function `name` writes to, unless that
/// writes text.
pub fn not_to_stdout(name: &str) -> String {
    format!("`{name}` cannot write to standard output, which is for text; it needs a file")
}

/// A database server.
#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub format: Format,
    /// The address as the drivers take it.
    pub address: String,
    /// The address as it is safe to show, without the password.
    pub shown: String,
}

/// The server that `source` is the address of, or `None` if it is the path of a file. The
/// error is about an address that means neither, and does not repeat it, as it may hold a
/// password.
pub fn server(source: &str) -> Result<Option<Server>, String> {
    // An address that comes from the environment may have a line break at its end.
    let trimmed = source.trim();
    let Some((scheme, rest)) = with_scheme(trimmed) else {
        if meant_as_address(trimmed) {
            return Err(format!("this is not the path of a file. {ADDRESSES}"));
        }
        return Ok(None);
    };
    let format = match scheme.to_ascii_lowercase().as_str() {
        "postgres" | "postgresql" => Format::Postgres,
        "mysql" | "mariadb" => Format::Mysql,
        "sqlite" | "sqlite3" | "file" => {
            return Err(format!(
                "a SQLite file is named by its path alone, without `{scheme}://`"
            ));
        }
        _ => return Err(format!("biggo cannot read from `{scheme}://`. {ADDRESSES}")),
    };
    Ok(Some(Server {
        format,
        address: format!("{scheme}://{}", escaped(rest)),
        shown: format!("{scheme}://{}", hidden(rest)),
    }))
}

/// Whether a text without `://` is an address that somebody wrote in another way, or not to the
/// end: `host=db user=app password=...`, `postgres:app:secret@db/shop`, `app:secret@db/shop`.
fn meant_as_address(text: &str) -> bool {
    let small = text.to_ascii_lowercase();
    let holds = |names: &[&str]| names.iter().any(|name| small.contains(name));
    let begins = |names: &[&str]| names.iter().any(|name| small.starts_with(name));
    // A single letter is the drive of a path.
    let login = |(user, rest): (&str, &str)| user.len() > 1 && rest.contains('@');
    holds(&["password=", "passwd=", "pwd="])
        || begins(&["postgres:", "postgresql:", "mysql:", "mariadb:"])
        || text.split_once(':').is_some_and(login) && !Path::new(text).exists()
}

const ADDRESSES: &str = "The address of a server is written \
                         `postgres://user:password@host:port/database`, or with `mysql://`";

/// What is wrong with `path` as the path of a file, if it is the address of something else.
pub fn not_a_file(path: &str) -> Option<String> {
    let (scheme, _) = with_scheme(path.trim())?;
    Some(match scheme.to_ascii_lowercase().as_str() {
        "file" => format!("a file is named by its path alone, without `{scheme}://`"),
        "postgres" | "postgresql" | "mysql" | "mariadb" => {
            "tables of a database are read with `read_sql` and written with `write_sql`".to_string()
        }
        _ => format!(
            "biggo reads and writes files of this machine, and not `{scheme}://`; copy the file \
             here first"
        ),
    })
}

/// The scheme of an address and what follows it. A single letter is the drive of a path.
fn with_scheme(source: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = source.split_once("://")?;
    let named = scheme
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.' | ':'));
    (scheme.len() > 1 && named).then_some((scheme, rest))
}

/// An address as it may be shown: `***` stands in place of everything that may be a part of
/// its password.
fn hidden(address: &str) -> String {
    let address = without_settings(address);
    // A password may hold the characters that end a part of an address. So all that is
    // between the first colon and the last `@` counts as one.
    match address.rsplit_once('@') {
        Some((login, place)) => match login.split_once(':') {
            Some((user, _)) => format!("{user}:***@{place}"),
            None => address,
        },
        None => address,
    }
}

/// An address with `***` for the value of each setting that is a password.
fn without_settings(address: &str) -> String {
    let mut shown = String::with_capacity(address.len());
    let mut rest = address;
    while let Some(start) = rest.find(['?', '&']) {
        let (before, setting) = rest.split_at(start + 1);
        shown.push_str(before);
        rest = setting;
        let Some((name, value)) = setting.split_once('=') else {
            continue;
        };
        let secret = name.to_ascii_lowercase();
        if !(is_name(name) && (secret.contains("pass") || secret.contains("pwd"))) {
            continue;
        }
        // The value goes on to the next setting: an `&` may be a part of the password.
        let mut end = value.len();
        for (at, _) in value.match_indices('&') {
            let next = value[at + 1..].split_once('=');
            if next.is_some_and(|(name, _)| is_name(name)) {
                end = at;
                break;
            }
        }
        shown.push_str(&format!("{name}=***"));
        rest = &value[end..];
    }
    shown + rest
}

fn is_name(text: &str) -> bool {
    let named = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    !text.is_empty() && text.chars().all(named)
}

/// Whether what follows the first `?` of an address reads as its settings.
fn has_settings(place: &str) -> bool {
    let Some((_, settings)) = place.split_once('?') else {
        return true;
    };
    let plain = |setting: &str| match setting.split_once('=') {
        Some((name, _)) => is_name(name),
        None => setting.is_empty(),
    };
    settings.split('&').all(plain)
}

/// The login of an address, and what follows its `@`.
fn split_login(address: &str) -> Option<(&str, &str)> {
    let before = address.split('?').next().unwrap_or(address);
    match before.rfind('@') {
        Some(at) if has_settings(&address[at + 1..]) => Some((&address[..at], &address[at + 1..])),
        // The `@` belongs to a setting, as in `?user=me@example.com`.
        None if has_settings(address) => None,
        _ => address.rsplit_once('@'),
    }
}

/// The address with percent signs for the characters of its login that would end it, such as
/// the `/` in a password. A program reads the password from the environment, and does not know
/// what is in it.
fn escaped(address: &str) -> String {
    let Some((login, place)) = split_login(address) else {
        return address.to_string();
    };
    let escape = |text: &str| {
        let mut written = String::with_capacity(text.len());
        for (at, c) in text.char_indices() {
            let escape_follows = || {
                let digits = text.as_bytes().get(at + 1..at + 3);
                digits.is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit))
            };
            if c.is_ascii_alphanumeric()
                || "-._~!$&'()*+,;=:".contains(c)
                || (c == '%' && escape_follows())
            {
                written.push(c);
                continue;
            }
            for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                written.push_str(&format!("%{byte:02X}"));
            }
        }
        written
    };
    match login.split_once(':') {
        Some((user, password)) => format!("{}:{}@{place}", escape(user), escape(password)),
        None => format!("{}@{place}", escape(login)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(source: &str) -> Server {
        server(source).unwrap().unwrap()
    }

    #[test]
    fn a_server_is_told_from_a_file() {
        assert_eq!(server("data/shop.db"), Ok(None));
        assert_eq!(server("C://data/shop.db"), Ok(None));
        assert_eq!(server("C:\\me@work\\shop.db"), Ok(None));
        assert_eq!(server("me@work/shop.db"), Ok(None));
        let found = known("postgres://db.example.com/shop");
        assert_eq!(found.format, Format::Postgres);
        assert_eq!(found.address, "postgres://db.example.com/shop");
        assert_eq!(found.shown, "postgres://db.example.com/shop");
        assert_eq!(known("PostgreSQL://h/d").format, Format::Postgres);
        assert_eq!(known("mysql://h/d").format, Format::Mysql);
        let found = known("mariadb://app:pw@h:3306/d\n");
        assert_eq!(found.format, Format::Mysql);
        assert_eq!(found.shown, "mariadb://app:***@h:3306/d");
    }

    #[test]
    fn an_address_that_means_nothing_is_not_repeated() {
        for source in [
            "postgresql+psycopg2://app:s3cret@db/shop",
            "jdbc:postgresql://db/shop?user=app&password=s3cret",
            "sqlserver://app:s3cret@db/shop",
            "sqlite:///data/s3cret.db",
            "host=db user=app password=s3cret",
            "Server=db;Uid=app;Pwd=s3cret",
            "postgres:app:s3cret@db/shop",
            "MySQL:/app:s3cret@db/shop",
            "app:s3cret@db/shop",
        ] {
            let message = server(source).unwrap_err();
            assert!(!message.contains("s3cret"), "{message}");
        }
        assert_eq!(not_a_file("data/sales.csv"), None);
        assert!(not_a_file("https://example.com/x.csv?key=1").is_some());
        assert!(
            not_a_file("postgres://db/shop")
                .unwrap()
                .contains("read_sql")
        );
    }

    #[test]
    fn a_password_is_never_shown() {
        let shown = |address: &str| known(address).shown;
        assert_eq!(
            shown("postgres://app:s3cret@db:5432/shop"),
            "postgres://app:***@db:5432/shop"
        );
        assert_eq!(shown("postgres://app@db/shop"), "postgres://app@db/shop");
        // A password may hold the characters that otherwise end a part.
        for password in [
            "p@ss:w0rd",
            "a/b+c==",
            "what?",
            "a?b=c",
            "#1",
            "a b",
            "x@y?z=1&w=2",
        ] {
            assert_eq!(
                shown(&format!("postgres://app:{password}@db/shop")),
                "postgres://app:***@db/shop"
            );
        }
        assert_eq!(
            shown("postgres://app:pw@db/shop?sslmode=require"),
            "postgres://app:***@db/shop?sslmode=require"
        );
        assert_eq!(
            shown("postgres://db/shop?user=app&password=s3cret&sslmode=disable"),
            "postgres://db/shop?user=app&password=***&sslmode=disable"
        );
        assert_eq!(
            shown("postgres://db:5432/shop?Password=a&b@c&sslmode=disable&sslpassword=x"),
            "postgres://db:5432/shop?Password=***&sslmode=disable&sslpassword=***"
        );
        assert_eq!(shown("postgres://app:pw@db"), "postgres://app:***@db");
    }

    #[test]
    fn a_password_may_hold_any_character() {
        let address = |address: &str| known(address).address;
        assert_eq!(
            address("postgres://app:mZ0k/Qv9+T4uXw==@db/shop"),
            "postgres://app:mZ0k%2FQv9+T4uXw==@db/shop"
        );
        assert_eq!(
            address("postgres://me@corp:p@ss?w#rd@db:5432/shop?sslmode=require"),
            "postgres://me%40corp:p%40ss%3Fw%23rd@db:5432/shop?sslmode=require"
        );
        // What is escaped already stays as it is.
        assert_eq!(
            address("mysql://app:p%40ss%25@db/shop"),
            "mysql://app:p%40ss%25@db/shop"
        );
        assert_eq!(
            address("mysql://app:100%sure@db/shop"),
            "mysql://app:100%25sure@db/shop"
        );
        for plain in [
            "postgres://db:5432/shop?user=me@example.com&password=x",
            "postgres://app:pw@db/shop?options=a@b",
            "postgres://app@db/shop",
            "postgres://db/shop",
        ] {
            assert_eq!(address(plain), plain);
        }
    }
}
