//! Connections to database servers: how long making one may take, how it is encrypted, and
//! whether the server has to prove who it is.
//!
//! A connection to another machine is encrypted, and the certificate of the server is
//! checked, unless the address says otherwise. On the way to this machine there is nobody
//! who could listen.

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use postgres::config::{Host, SslMode};
use postgres::{Client, Config};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::{Error, Result};

/// How long connecting and logging in may take, unless the address says it with
/// `connect_timeout`, in seconds.
const LIMIT: Duration = Duration::from_secs(30);

/// How long a connection may be silent before the machine of the server is asked whether it
/// is still there. A query that takes longer goes on, as the machine answers.
const SILENCE: Duration = Duration::from_secs(60);

/// How a connection is protected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Protection {
    /// Nothing is encrypted.
    Open,
    /// Encrypted if the server can do that, and otherwise plain.
    Preferred,
    /// Encrypted, and the server is not asked to prove who it is.
    Encrypted,
    /// Encrypted, and the certificate of the server has to be from an authority that is
    /// trusted; with `host`, it also has to be made out for the host of the address.
    Verified { host: bool },
}

/// The settings of an address that are read here and not by the driver, in the words that
/// the tools of the server use.
struct Words {
    server: &'static str,
    /// How an address of it begins.
    scheme: &'static str,
    /// The name of the setting for the protection, and its values.
    mode: &'static str,
    modes: &'static [(&'static str, Protection)],
    /// The name of the setting for the file with the certificates of the authorities.
    authorities: &'static str,
}

const POSTGRES: Words = Words {
    server: "PostgreSQL",
    scheme: "postgres",
    mode: "sslmode",
    modes: &[
        ("disable", Protection::Open),
        ("prefer", Protection::Preferred),
        ("require", Protection::Encrypted),
        ("verify-ca", Protection::Verified { host: true }),
        ("verify-full", Protection::Verified { host: true }),
    ],
    authorities: "sslrootcert",
};

const MYSQL: Words = Words {
    server: "MySQL",
    scheme: "mysql",
    mode: "ssl-mode",
    modes: &[
        ("DISABLED", Protection::Open),
        ("PREFERRED", Protection::Preferred),
        ("REQUIRED", Protection::Encrypted),
        ("VERIFY_CA", Protection::Verified { host: false }),
        ("VERIFY_IDENTITY", Protection::Verified { host: true }),
    ],
    authorities: "ssl-ca",
};

impl Words {
    /// The error for an address that the driver cannot read. Its own words are not repeated,
    /// since they might hold a part of the password.
    fn unreadable(&self, shown: &str) -> Error {
        Error::new(format!(
            "{shown} is not the address of a {} server, which is written \
             {}://user:password@host:port/database",
            self.server, self.scheme
        ))
    }

    /// How the address asks for a protection, as in `sslmode=require`.
    fn asks_for(&self, wanted: Protection) -> String {
        let mode = self.modes.iter().find(|(_, mode)| *mode == wanted);
        format!("{}={}", self.mode, mode.map_or("", |(name, _)| name))
    }

    /// What to say when a connection failed because of `why`. Where the protection is what
    /// this module asks for, and not the address, it also says how to ask for less.
    fn advice(&self, why: String, asked: bool) -> String {
        if asked {
            return why;
        }
        if why.contains("does not support TLS") {
            let open = self.asks_for(Protection::Open);
            return format!(
                "the server does not encrypt connections, and it is not this machine; if \
                 nobody can listen on the way there, say so with `{open}` after a `?` at the \
                 end of the address"
            );
        }
        if why.contains("certificate") {
            let (file, less) = (self.authorities, self.asks_for(Protection::Encrypted));
            return format!(
                "{why}; name the file with the certificate of the authority that vouches for \
                 the server with `{file}=FILE` after a `?` at the end of the address, or \
                 connect without knowing who answers, with `{less}`"
            );
        }
        why
    }
}

/// What an address says about the connection.
#[derive(Debug)]
struct Settings {
    protection: Option<Protection>,
    authorities: Option<PathBuf>,
    limit: Duration,
    /// The address without what is read here, for the driver.
    address: String,
}

impl Settings {
    fn of(address: &str, words: &Words) -> std::result::Result<Settings, String> {
        let (place, given) = address.split_once('?').unwrap_or((address, ""));
        let mut settings = Settings {
            protection: None,
            authorities: None,
            limit: LIMIT,
            address: String::new(),
        };
        let mut kept = Vec::new();
        for setting in given.split('&').filter(|setting| !setting.is_empty()) {
            let (name, value) = setting.split_once('=').unwrap_or((setting, ""));
            if name.eq_ignore_ascii_case(words.mode) {
                let mut modes = words.modes.iter();
                let mode = modes.find(|(name, _)| name.eq_ignore_ascii_case(value));
                let Some((_, protection)) = mode else {
                    let names: Vec<_> = words.modes.iter().map(|(name, _)| *name).collect();
                    let names = names.join(", ");
                    return Err(format!("`{}` is one of {names}", words.mode));
                };
                settings.protection = Some(*protection);
            } else if name.eq_ignore_ascii_case(words.authorities) {
                settings.authorities = Some(unescaped(value).into());
            } else if name.eq_ignore_ascii_case("connect_timeout") {
                let seconds: u32 = value
                    .parse()
                    .map_err(|_| "`connect_timeout` is a number of seconds".to_string())?;
                settings.limit = Duration::from_secs(seconds.max(1).into());
            } else {
                kept.push(setting);
            }
        }
        settings.address = match kept.is_empty() {
            true => place.to_string(),
            false => format!("{place}?{}", kept.join("&")),
        };
        Ok(settings)
    }

    /// The protection of the connection, where `here` says whether the server is this
    /// machine.
    fn protection(&self, here: bool) -> Protection {
        let checked = Protection::Verified { host: true };
        match self.protection {
            Some(asked) => asked,
            None if self.authorities.is_some() || !here => checked,
            None => Protection::Preferred,
        }
    }
}

/// The text that a value in an address stands for, with its percent signs read.
fn unescaped(value: &str) -> String {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.as_bytes();
    while let [first, after @ ..] = rest {
        let digits = after.get(..2).and_then(|two| std::str::from_utf8(two).ok());
        let escaped = digits.and_then(|two| u8::from_str_radix(two, 16).ok());
        match escaped {
            Some(byte) if *first == b'%' => {
                bytes.push(byte);
                rest = &after[2..];
            }
            _ => {
                bytes.push(*first);
                rest = after;
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Whether a host is this machine.
fn is_here(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
    host == "localhost"
        || host.ends_with(".localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// What `connect` gives, or `None` if it takes longer than `limit`, as with a server that
/// takes a connection and then says nothing.
fn within<T: Send + 'static>(
    limit: Duration,
    connect: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (sender, receiver) = mpsc::channel();
    // A thread that is still waiting ends with the process.
    thread::spawn(move || drop(sender.send(connect())));
    receiver.recv_timeout(limit).ok()
}

fn silent(limit: Duration) -> String {
    let seconds = limit.as_secs();
    let plural = if seconds == 1 { "" } else { "s" };
    format!("the server did not answer within {seconds} second{plural}")
}

/// Takes the certificate of any server: the connection is encrypted, but not known to
/// reach the server it was meant for.
#[derive(Debug)]
struct AnyServer(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyServer {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let known = &self.0.signature_verification_algorithms;
        rustls::crypto::verify_tls12_signature(message, certificate, signature, known)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let known = &self.0.signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(message, certificate, signature, known)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// The authorities whose word is taken for who a server is: those in the file that the
/// address names, or those that the system trusts, or, on a system that has none, the public
/// ones.
fn authorities(file: Option<&PathBuf>) -> std::result::Result<rustls::RootCertStore, String> {
    let mut trusted = rustls::RootCertStore::empty();
    if let Some(file) = file {
        let cannot =
            |why: String| format!("cannot read certificates from {}: {why}", file.display());
        let found = CertificateDer::pem_file_iter(file).map_err(|err| cannot(err.to_string()))?;
        for certificate in found {
            let certificate = certificate.map_err(|err| cannot(err.to_string()))?;
            trusted
                .add(certificate)
                .map_err(|err| cannot(err.to_string()))?;
        }
        if trusted.is_empty() {
            return Err(cannot(
                "there is none in the file, in the form of PEM".into(),
            ));
        }
        return Ok(trusted);
    }
    for certificate in rustls_native_certs::load_native_certs().certs {
        // A certificate that cannot be read is one the system should not have had.
        let _ = trusted.add(certificate);
    }
    if trusted.is_empty() {
        trusted.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }
    Ok(trusted)
}

/// How the connection is encrypted, for a server that is `verified` or not.
fn encryption(
    verified: bool,
    file: Option<&PathBuf>,
) -> std::result::Result<MakeRustlsConnect, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|err| format!("cannot set up an encrypted connection: {err}"))?;
    let config = match verified {
        true => config.with_root_certificates(authorities(file)?),
        false => config
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyServer(provider))),
    };
    Ok(MakeRustlsConnect::new(config.with_no_client_auth()))
}

/// What went wrong with a PostgreSQL server: what it said, without the words of the driver
/// around it, or what the driver found, with the cause that it keeps underneath.
pub(crate) fn postgres_reason(err: &postgres::Error) -> String {
    if let Some(said) = err.as_db_error() {
        return said.message().to_string();
    }
    let mut reason = err.to_string();
    let mut cause = std::error::Error::source(err);
    while let Some(under) = cause {
        reason.push_str(&format!(": {under}"));
        cause = under.source();
    }
    reason
}

/// What a MySQL server or the driver says is wrong.
pub(crate) fn mysql_reason(err: &mysql::Error) -> String {
    match err {
        mysql::Error::MySqlError(said) => said.message.clone(),
        // The driver writes its own errors as `Kind { what happened }`.
        other => {
            let written = other.to_string();
            let inner = written
                .split_once(" { ")
                .and_then(|(_, rest)| rest.strip_suffix(" }"));
            inner.unwrap_or(&written).to_string()
        }
    }
}

/// Connects to the PostgreSQL server at `address`, which messages call `shown`: the address
/// without its password.
pub(crate) fn postgres(address: &str, shown: &str) -> Result<Client> {
    let refuse = |why: String| Error::new(format!("cannot connect to {shown}: {why}"));
    let settings = Settings::of(address, &POSTGRES).map_err(refuse)?;
    let mut config: Config = settings
        .address
        .parse()
        .map_err(|_| POSTGRES.unreadable(shown))?;
    let here = config.get_hosts().iter().all(|host| match host {
        Host::Tcp(name) => is_here(name),
        #[cfg(unix)]
        Host::Unix(_) => true,
    }) && config.get_hostaddrs().iter().all(IpAddr::is_loopback);
    let protection = settings.protection(here);
    config.ssl_mode(match protection {
        Protection::Open => SslMode::Disable,
        Protection::Preferred => SslMode::Prefer,
        Protection::Encrypted | Protection::Verified { .. } => SslMode::Require,
    });
    config.connect_timeout(settings.limit);
    if config.get_keepalives_idle() > SILENCE {
        config.keepalives_idle(SILENCE);
        config
            .keepalives_interval(SILENCE / 4)
            .keepalives_retries(4);
    }
    let encryption = match protection {
        Protection::Open => None,
        other => {
            let verified = matches!(other, Protection::Verified { .. });
            let file = settings.authorities.as_ref();
            Some(encryption(verified, file).map_err(refuse)?)
        }
    };
    let connected = within(settings.limit, move || match encryption {
        None => config.connect(postgres::NoTls),
        Some(encryption) => config.connect(encryption),
    });
    match connected {
        Some(Ok(client)) => Ok(client),
        Some(Err(err)) => {
            let asked = settings.protection.is_some();
            Err(refuse(POSTGRES.advice(postgres_reason(&err), asked)))
        }
        None => Err(refuse(silent(settings.limit))),
    }
}

/// Connects to the MySQL server at `address`, which messages call `shown`.
pub(crate) fn mysql(address: &str, shown: &str) -> Result<mysql::Conn> {
    let refuse = |why: String| Error::new(format!("cannot connect to {shown}: {why}"));
    let settings = Settings::of(address, &MYSQL).map_err(refuse)?;
    // The driver knows one name for the scheme.
    let (_, place) = settings.address.split_once("://").unwrap_or_default();
    let options = match mysql::Opts::from_url(&format!("mysql://{place}")) {
        Ok(options) => options,
        Err(mysql::UrlError::UnknownParameter(name)) => {
            return Err(refuse(format!("`{name}` is not a setting that is known")));
        }
        Err(_) => return Err(MYSQL.unreadable(shown)),
    };
    let protection = settings.protection(is_here(&options.get_ip_or_hostname()));
    let file = settings.authorities.clone();
    let limit = settings.limit;
    let connected = within(limit, move || {
        let with = |encryption: Option<mysql::SslOpts>| {
            let options = mysql::OptsBuilder::from_opts(options.clone())
                .tcp_connect_timeout(Some(limit))
                .tcp_keepalive_time_ms(Some(SILENCE.as_millis() as u32))
                .ssl_opts(encryption);
            mysql::Conn::new(options)
        };
        let unchecked = || {
            mysql::SslOpts::default()
                .with_danger_accept_invalid_certs(true)
                .with_danger_skip_domain_validation(true)
        };
        match protection {
            Protection::Open => with(None),
            Protection::Encrypted => with(Some(unchecked())),
            Protection::Verified { host } => with(Some(
                mysql::SslOpts::default()
                    .with_root_cert_path(file)
                    .with_danger_skip_domain_validation(!host),
            )),
            Protection::Preferred => match with(Some(unchecked())) {
                Err(mysql::Error::DriverError(mysql::DriverError::TlsNotSupported)) => with(None),
                other => other,
            },
        }
    });
    let why = match connected {
        Some(Ok(connection)) => return Ok(connection),
        Some(Err(mysql::Error::DriverError(mysql::DriverError::TlsNotSupported))) => {
            "the server does not support TLS".to_string()
        }
        Some(Err(err)) => mysql_reason(&err),
        None => silent(limit),
    };
    Err(refuse(MYSQL.advice(why, settings.protection.is_some())))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn an_address_says_how_it_is_protected() {
        let of = |address: &str, words: &Words| {
            let settings = Settings::of(address, words).unwrap();
            (settings.protection, settings.address)
        };
        let plain = "postgres://app:pw@db/shop";
        assert_eq!(of(plain, &POSTGRES), (None, plain.to_string()));
        let checked = Some(Protection::Verified { host: true });
        for (mode, protection) in [
            ("disable", Some(Protection::Open)),
            ("prefer", Some(Protection::Preferred)),
            ("require", Some(Protection::Encrypted)),
            ("verify-ca", checked),
            ("verify-full", checked),
        ] {
            let address = format!("{plain}?application_name=x&sslmode={mode}");
            let taken = format!("{plain}?application_name=x");
            assert_eq!(of(&address, &POSTGRES), (protection, taken));
        }
        let address = "mysql://app:pw@db:3306/shop?compress=1&ssl-mode=verify_identity";
        let taken = "mysql://app:pw@db:3306/shop?compress=1".to_string();
        assert_eq!(of(address, &MYSQL), (checked, taken));
        assert_eq!(
            Settings::of("mysql://db/shop?ssl-mode=maybe", &MYSQL).unwrap_err(),
            "`ssl-mode` is one of DISABLED, PREFERRED, REQUIRED, VERIFY_CA, VERIFY_IDENTITY"
        );
        let settings = Settings::of(
            "postgres://db/shop?sslrootcert=/etc/my%20ca.pem&connect_timeout=5",
            &POSTGRES,
        );
        let settings = settings.unwrap();
        assert_eq!(settings.authorities, Some("/etc/my ca.pem".into()));
        assert_eq!(settings.limit, Duration::from_secs(5));
        assert_eq!(settings.address, "postgres://db/shop");
        assert_eq!(
            settings.protection(true),
            Protection::Verified { host: true }
        );
    }

    #[test]
    fn another_machine_has_to_prove_who_it_is() {
        let settings = Settings::of("postgres://db/shop", &POSTGRES).unwrap();
        for host in [
            "localhost",
            "LOCALHOST",
            "db.localhost",
            "127.0.0.1",
            "::1",
            "[::1]",
        ] {
            assert_eq!(settings.protection(is_here(host)), Protection::Preferred);
        }
        for host in [
            "db.example.com",
            "localhost.example.com",
            "10.0.0.5",
            "0.0.0.0",
        ] {
            let checked = Protection::Verified { host: true };
            assert_eq!(settings.protection(is_here(host)), checked);
        }
    }

    /// A server that takes one connection and answers the first message with `answer`. What
    /// it gives at the end is everything that it was sent.
    #[cfg(unix)]
    fn server(answer: &'static [u8]) -> (u16, thread::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("0.0.0.0:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut sent = vec![0; 8];
            stream.read_exact(&mut sent).unwrap();
            stream.write_all(answer).unwrap();
            let limit = Some(Duration::from_millis(500));
            stream.set_read_timeout(limit).unwrap();
            let mut chunk = [0; 1024];
            while let Ok(read @ 1..) = stream.read(&mut chunk) {
                sent.extend_from_slice(&chunk[..read]);
            }
            sent
        });
        (port, served)
    }

    #[test]
    #[cfg(unix)]
    fn a_password_does_not_go_to_a_server_that_does_not_encrypt() {
        // To the system, 0.0.0.0 is this machine. Here it stands for another one.
        let (port, served) = server(b"N");
        let address = format!("postgres://app:s3cret@0.0.0.0:{port}/shop");
        let err = postgres(&address, "the server").err().unwrap().message;
        assert!(err.contains("does not encrypt"), "{err}");
        assert!(err.contains("`sslmode=disable`"), "{err}");
        assert_eq!(served.join().unwrap().len(), 8);

        let (port, served) = server(b"N");
        let address = format!("postgres://app@127.0.0.1:{port}/shop?connect_timeout=1");
        assert!(postgres(&address, "the server").is_err());
        let sent = String::from_utf8_lossy(&served.join().unwrap()).into_owned();
        assert!(sent.contains("shop"), "{sent}");
    }

    #[test]
    fn a_server_that_says_nothing_is_given_up() {
        for scheme in ["postgres", "mysql"] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let address = format!("{scheme}://app:pw@127.0.0.1:{port}/shop?connect_timeout=1");
            let err = match scheme {
                "mysql" => mysql(&address, "the server").err(),
                _ => postgres(&address, "the server").err(),
            };
            assert_eq!(
                err.unwrap().message,
                "cannot connect to the server: the server did not answer within 1 second"
            );
        }
    }

    #[test]
    fn what_an_address_escapes_is_read() {
        assert_eq!(unescaped("a%20b%E0%B8%81"), "a bก");
        assert_eq!(unescaped("100%"), "100%");
        assert_eq!(unescaped("%zz%4"), "%zz%4");
    }
}
