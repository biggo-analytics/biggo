//! Add recovery advice without changing the established check --format json protocol.
use serde_json::{Value, json};

const ADVICE: &[(&str, &str)] = &[
    (
        "BG0001",
        "Check that the file exists, is readable, and contains UTF-8 text.",
    ),
    (
        "BG0100",
        "Check the marked expression and the notes. Fix the earliest diagnostic first.",
    ),
    (
        "BG0101",
        "Check delimiters and quotes around the marked token, including the previous line.",
    ),
    (
        "BG0201",
        "Check spelling and scope. Declare the name before use or import its module.",
    ),
    (
        "BG0202",
        "Check the input schema at this step. Select or rename the column before using it.",
    ),
    (
        "BG0203",
        "Check both operand types and the function signature. Convert explicitly if necessary.",
    ),
    (
        "BG0204",
        "Handle missing values with ?? or use a nullable type where allowed.",
    ),
    (
        "BG0205",
        "Check the import path relative to its module and remove circular imports.",
    ),
    (
        "BG1001",
        "Use a positive byte count for BIGGO_MEMORY_LIMIT and a nonnegative integer for RAYON_NUM_THREADS.",
    ),
    (
        "BG1002",
        "Choose a writable temporary directory with room for query spill files.",
    ),
];

pub fn advice(code: &str) -> Option<&'static str> {
    ADVICE
        .iter()
        .find(|(key, _)| *key == code)
        .map(|(_, hint)| *hint)
}

// The compiler currently produces messages, so unknown wording keeps its
// original details and the generic code. Never discard the original notes.
fn category(message: &str) -> &'static str {
    if message.starts_with("undefined name") {
        "BG0201"
    } else if message.contains("no column") || message.starts_with("unknown column") {
        "BG0202"
    } else if message.contains("never closed")
        || message.starts_with("expected ")
        || message.starts_with("unexpected ")
    {
        "BG0101"
    } else if message.starts_with("cannot import") || message.contains("circular import") {
        "BG0205"
    } else if message.contains("nullable") || message.contains("can be null") {
        "BG0204"
    } else if message.contains(" expects ")
        || message.contains("cannot add")
        || message.contains("cannot compare")
        || message.contains("type mismatch")
    {
        "BG0203"
    } else {
        "BG0100"
    }
}

pub fn emit(mut error: Value, coded: bool) {
    if coded {
        let code = if error.get("line").is_some() {
            category(error["message"].as_str().unwrap_or_default())
        } else {
            "BG0001"
        };
        error["code"] = json!(code);
        error["hint"] = json!(advice(code));
    }
    println!("{error}");
}
