//! The messages of the protocol: JSON, each after a header that says how long it is.

use std::io::{self, BufRead, Read, Write};
use std::sync::mpsc::Sender;

use serde_json::Value;

/// What comes from the editor.
pub enum Incoming {
    Message(Value),
    /// The body of a message that is not JSON, with the reason.
    Malformed(String),
    /// Nothing after this can be read: where the next message starts is not known.
    Lost(io::Error),
}

/// Reads the next message; none at the end of the input.
fn read_message(input: &mut impl BufRead) -> io::Result<Option<Incoming>> {
    let mut length = None;
    loop {
        let mut header = String::new();
        if input.read_line(&mut header)? == 0 {
            return Ok(None);
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("Content-Length")
        {
            length = value.trim().parse::<u64>().ok();
        }
    }
    let Some(length) = length else {
        return Err(io::Error::other("message without Content-Length"));
    };
    // The memory grows with what arrives, not with what the header says.
    let mut body = Vec::new();
    if input.take(length).read_to_end(&mut body)? < length as usize {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(match serde_json::from_slice(&body) {
        Ok(message) => Incoming::Message(message),
        Err(err) => Incoming::Malformed(err.to_string()),
    }))
}

/// Hands on every message as it arrives, so that the server knows what is still to come.
pub fn read_messages(mut input: impl BufRead, messages: &Sender<Incoming>) {
    loop {
        let incoming = match read_message(&mut input) {
            Ok(Some(incoming)) => incoming,
            Ok(None) => return,
            Err(err) => Incoming::Lost(err),
        };
        // An editor may wait for the server to end before it closes the input.
        let last = match &incoming {
            Incoming::Message(message) => message["method"] == "exit",
            Incoming::Malformed(_) => false,
            Incoming::Lost(_) => true,
        };
        if messages.send(incoming).is_err() || last {
            return;
        }
    }
}

pub fn write_message(output: &mut impl Write, message: &Value) -> io::Result<()> {
    let body = message.to_string();
    write!(output, "Content-Length: {}\r\n\r\n{body}", body.len())?;
    output.flush()
}
