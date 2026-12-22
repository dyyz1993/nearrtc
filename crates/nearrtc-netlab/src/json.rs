//! Minimal strict JSON reader/writer with resource limits.
//!
//! Supports exactly the value shapes the lab needs: `null`, booleans,
//! unsigned integers (`u32`/`u64`), strings, arrays and objects. There are
//! deliberately no floats, no negative numbers and no duplicate object
//! keys: real JSON quirks are reported as errors instead of guessed away.
//!
//! Every input is untrusted (fixture files, recorded events, relay
//! metadata), so parsing is bounded by fixed constants no caller can
//! raise: input size, nesting depth, string length, entries per
//! container and total values per document (see the `MAX_*` constants
//! below and `docs/SECURITY.md`). Exceeding any of them is a typed
//! [`JsonErrorKind`] carrying a byte offset — never a panic.
//!
//! Restrictions:
//! - inputs larger than [`MAX_INPUT_BYTES`] are rejected before parsing;
//! - inputs that are not valid UTF-8 are rejected before parsing;
//! - trailing bytes after the top-level value are rejected;
//! - nesting deeper than [`MAX_DEPTH`] is rejected;
//! - strings longer than [`MAX_STRING_BYTES`] are rejected;
//! - arrays/objects with more than [`MAX_CONTAINER_ENTRIES`] entries are
//!   rejected;
//! - documents with more than [`MAX_TOTAL_VALUES`] values are rejected;
//! - numbers must be unsigned integers that fit in `u64`.
//!
//! Objects keep their key order, so parsing and writing are byte-stable
//! for the same document. Duplicate keys are rejected with an
//! `O(n log n)` sort-based check, so a flat wide object cannot be used
//! for a quadratic-time attack. No external dependencies, no `unsafe`.

use core::fmt;

/// Maximum accepted input size, in bytes. Inputs above this cap are
/// rejected before any parsing work or allocation happens. Sized with
/// headroom above the largest document the lab itself writes — the full
/// 240-cell `bench.json`, measured at 873 031 bytes.
pub const MAX_INPUT_BYTES: usize = 4 * 1024 * 1024;

/// Maximum allowed nesting depth of arrays and objects.
pub const MAX_DEPTH: usize = 32;

/// Maximum decoded byte length of any single string, keys included.
pub const MAX_STRING_BYTES: usize = 64 * 1024;

/// Maximum number of entries in a single array or object.
pub const MAX_CONTAINER_ENTRIES: usize = 4096;

/// Maximum total number of values in one document, the root included
/// (object keys do not count as values). Sized with headroom above the
/// largest document the lab itself writes: the full 240-cell `bench.json`
/// stays under 100 000 values.
pub const MAX_TOTAL_VALUES: usize = 256 * 1024;

/// Which rule a parse failure corresponds to: one variant per hardening
/// limit, plus the two pre-parse input checks and a catch-all for
/// ordinary malformed syntax.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum JsonErrorKind {
    /// Input exceeded [`MAX_INPUT_BYTES`]; rejected before parsing.
    InputTooLarge,
    /// Input is not valid UTF-8; rejected before parsing.
    InvalidUtf8,
    /// Nesting exceeded [`MAX_DEPTH`].
    NestingTooDeep,
    /// A string exceeded [`MAX_STRING_BYTES`].
    StringTooLong,
    /// An array or object exceeded [`MAX_CONTAINER_ENTRIES`] entries.
    TooManyEntries,
    /// The document exceeded [`MAX_TOTAL_VALUES`] values.
    TooManyValues,
    /// Malformed syntax: bad tokens, bad escapes, duplicate keys,
    /// trailing bytes, and every other non-limit error.
    Syntax,
}

/// A parsed JSON value. Object keys are kept in document order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    U32(u32),
    U64(u64),
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

/// Why a document could not be parsed: a typed [`JsonErrorKind`], a
/// human-readable message and the byte offset at which parsing failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JsonError {
    kind: JsonErrorKind,
    message: String,
    offset: usize,
}

impl JsonError {
    fn new(kind: JsonErrorKind, message: impl Into<String>, offset: usize) -> JsonError {
        JsonError {
            kind,
            message: message.into(),
            offset,
        }
    }

    /// Which limit (or syntax rule) was violated.
    pub fn kind(&self) -> JsonErrorKind {
        self.kind
    }

    /// Human-readable reason for the failure.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Byte offset into the input at which parsing failed. For
    /// [`JsonErrorKind::InputTooLarge`] this is the input length.
    pub fn offset(&self) -> usize {
        self.offset
    }
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid JSON at byte {}: {}", self.offset, self.message)
    }
}

impl std::error::Error for JsonError {}

impl From<bool> for Json {
    fn from(v: bool) -> Json {
        Json::Bool(v)
    }
}

impl From<u32> for Json {
    fn from(v: u32) -> Json {
        Json::U32(v)
    }
}

impl From<u64> for Json {
    fn from(v: u64) -> Json {
        Json::number(v)
    }
}

impl From<&str> for Json {
    fn from(v: &str) -> Json {
        Json::Str(v.to_string())
    }
}

impl From<String> for Json {
    fn from(v: String) -> Json {
        Json::Str(v)
    }
}

impl From<Vec<Json>> for Json {
    fn from(v: Vec<Json>) -> Json {
        Json::Array(v)
    }
}

impl Json {
    /// Builds an object from key/value pairs, keeping the given order.
    pub fn object(pairs: Vec<(&str, Json)>) -> Json {
        Json::Object(
            pairs
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect(),
        )
    }

    /// Smallest representation of an unsigned value: [`Json::U32`] when it
    /// fits, [`Json::U64`] otherwise.
    pub fn number(v: u64) -> Json {
        match u32::try_from(v) {
            Ok(small) => Json::U32(small),
            Err(_) => Json::U64(v),
        }
    }

    /// The value stored under `key`, if this is an object holding it.
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(v) => Some(*v),
            _ => None,
        }
    }

    /// The value as `u32`, narrowing a [`Json::U64`] that fits.
    pub fn as_u32(&self) -> Option<u32> {
        match self {
            Json::U32(v) => Some(*v),
            Json::U64(v) => u32::try_from(*v).ok(),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Json::U32(v) => Some(u64::from(*v)),
            Json::U64(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(items) => Some(items),
            _ => None,
        }
    }

    /// The object pairs in document order.
    pub fn as_object(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Object(pairs) => Some(pairs),
            _ => None,
        }
    }

    /// Appends the compact JSON form to `out`, preserving object order.
    pub fn write_to(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(true) => out.push_str("true"),
            Json::Bool(false) => out.push_str("false"),
            Json::U32(v) => push_uint(u64::from(*v), out),
            Json::U64(v) => push_uint(*v, out),
            Json::Str(v) => escape_string(v, out),
            Json::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_to(out);
                }
                out.push(']');
            }
            Json::Object(pairs) => {
                out.push('{');
                for (i, (key, value)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    escape_string(key, out);
                    out.push(':');
                    value.write_to(out);
                }
                out.push('}');
            }
        }
    }

    /// Compact JSON form of this value.
    pub fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_to(&mut out);
        out
    }
}

impl fmt::Display for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_json_string())
    }
}

/// Writes `v` in decimal. `v` is a `u64`, so at most 20 digits: the
/// buffer is sized for that and indexing is checked anyway.
fn push_uint(v: u64, out: &mut String) {
    let mut digits = [0u8; 20];
    let mut len = 0usize;
    let mut rest = v;
    while let Some(slot) = digits.get_mut(len) {
        *slot = b'0' + (rest % 10) as u8;
        len += 1;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    debug_assert_eq!(rest, 0, "a u64 always fits in 20 digits");
    for &d in digits[..len].iter().rev() {
        out.push(d as char);
    }
}

/// Appends `s` as a JSON string literal, escaping what must be escaped and
/// passing all other characters (including non-ASCII) through unchanged.
pub fn escape_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            // Control characters are < 0x20, so every shift below stays
            // inside the 16-entry hex table.
            c if (c as u32) < 0x20 => {
                out.push_str("\\u");
                let v = c as u32;
                let hex = |nibble: u32| -> char {
                    let digits = b"0123456789abcdef";
                    // nibble < 16 by construction; fall back to `0`
                    // rather than indexing unchecked.
                    char::from(digits.get(nibble as usize).copied().unwrap_or(b'0'))
                };
                out.push(hex(v >> 12));
                out.push(hex((v >> 8) & 0xf));
                out.push(hex((v >> 4) & 0xf));
                out.push(hex(v & 0xf));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Parses one complete JSON document. Whitespace before or after the value
/// is allowed; any other trailing byte is rejected.
///
/// Same as [`parse_bytes`] on already-valid UTF-8 input.
pub fn parse(input: &str) -> Result<Json, JsonError> {
    parse_bytes(input.as_bytes())
}

/// Parses one complete JSON document from raw bytes. The input is size-
/// capped and UTF-8-checked before any parsing work happens, so an
/// oversized or non-UTF-8 payload costs nothing beyond the check.
pub fn parse_bytes(input: &[u8]) -> Result<Json, JsonError> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(JsonError::new(
            JsonErrorKind::InputTooLarge,
            format!(
                "input of {} bytes exceeds MAX_INPUT_BYTES ({MAX_INPUT_BYTES})",
                input.len()
            ),
            input.len(),
        ));
    }
    let valid_up_to = match core::str::from_utf8(input) {
        Ok(_) => input.len(),
        Err(e) => e.valid_up_to(),
    };
    if valid_up_to != input.len() {
        return Err(JsonError::new(
            JsonErrorKind::InvalidUtf8,
            "input is not valid UTF-8",
            valid_up_to,
        ));
    }
    let mut p = Parser {
        bytes: input,
        pos: 0,
        values: 0,
    };
    p.skip_ws();
    let value = p.value(0)?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err(p.err(JsonErrorKind::Syntax, "trailing bytes after JSON value"));
    }
    Ok(value)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    values: usize,
}

impl<'a> Parser<'a> {
    fn err(&self, kind: JsonErrorKind, message: impl Into<String>) -> JsonError {
        JsonError::new(kind, message, self.pos)
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.peek();
        if b.is_some() {
            self.pos += 1;
        }
        b
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8, what: &str) -> Result<(), JsonError> {
        match self.bump() {
            Some(b) if b == byte => Ok(()),
            _ => Err(self.err(JsonErrorKind::Syntax, what)),
        }
    }

    /// Counts a value against [`MAX_TOTAL_VALUES`] before parsing it.
    fn count_value(&mut self) -> Result<(), JsonError> {
        self.values += 1;
        if self.values > MAX_TOTAL_VALUES {
            return Err(self.err(
                JsonErrorKind::TooManyValues,
                format!("more than {MAX_TOTAL_VALUES} values in one document"),
            ));
        }
        Ok(())
    }

    fn value(&mut self, depth: usize) -> Result<Json, JsonError> {
        self.count_value()?;
        match self.peek() {
            Some(b'n') => self.literal("null", Json::Null),
            Some(b't') => self.literal("true", Json::Bool(true)),
            Some(b'f') => self.literal("false", Json::Bool(false)),
            Some(b'"') => self.string().map(Json::Str),
            Some(b'[') => self.array(depth),
            Some(b'{') => self.object(depth),
            Some(b'0'..=b'9') => self.number(),
            Some(_) => Err(self.err(JsonErrorKind::Syntax, "unexpected character")),
            None => Err(self.err(JsonErrorKind::Syntax, "unexpected end of input")),
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> Result<Json, JsonError> {
        let end = match self.pos.checked_add(word.len()) {
            Some(end) => end,
            None => return Err(self.err(JsonErrorKind::Syntax, format!("expected `{word}`"))),
        };
        if self.bytes.get(self.pos..end) == Some(word.as_bytes()) {
            self.pos = end;
            Ok(value)
        } else {
            Err(self.err(JsonErrorKind::Syntax, format!("expected `{word}`")))
        }
    }

    fn array(&mut self, depth: usize) -> Result<Json, JsonError> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Array(items));
        }
        loop {
            if items.len() >= MAX_CONTAINER_ENTRIES {
                return Err(self.err(
                    JsonErrorKind::TooManyEntries,
                    format!("more than {MAX_CONTAINER_ENTRIES} entries in one array"),
                ));
            }
            let item = self.nested_value(depth)?;
            items.push(item);
            self.skip_ws();
            match self.bump() {
                Some(b',') => {
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        return Err(self.err(JsonErrorKind::Syntax, "trailing comma in array"));
                    }
                }
                Some(b']') => return Ok(Json::Array(items)),
                _ => return Err(self.err(JsonErrorKind::Syntax, "expected `,` or `]`")),
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<Json, JsonError> {
        self.pos += 1; // '{'
        let mut pairs: Vec<(String, Json)> = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Object(pairs));
        }
        loop {
            if pairs.len() >= MAX_CONTAINER_ENTRIES {
                return Err(self.err(
                    JsonErrorKind::TooManyEntries,
                    format!("more than {MAX_CONTAINER_ENTRIES} entries in one object"),
                ));
            }
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(self.err(JsonErrorKind::Syntax, "expected object key"));
            }
            let key = self.string()?;
            self.skip_ws();
            self.expect(b':', "expected `:` after object key")?;
            let value = self.nested_value(depth)?;
            pairs.push((key, value));
            self.skip_ws();
            match self.bump() {
                Some(b',') => {
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        return Err(self.err(JsonErrorKind::Syntax, "trailing comma in object"));
                    }
                }
                Some(b'}') => {
                    self.reject_duplicate_keys(&pairs)?;
                    return Ok(Json::Object(pairs));
                }
                _ => return Err(self.err(JsonErrorKind::Syntax, "expected `,` or `}`")),
            }
        }
    }

    /// Duplicate keys are rejected, but comparing every pair would be
    /// quadratic and a wide flat object is exactly what an attacker
    /// sends. Sorting key references once is `O(n log n)`.
    fn reject_duplicate_keys(&self, pairs: &[(String, Json)]) -> Result<(), JsonError> {
        let mut keys: Vec<&str> = pairs.iter().map(|(k, _)| k.as_str()).collect();
        keys.sort_unstable();
        for window in keys.windows(2) {
            if window[0] == window[1] {
                return Err(self.err(
                    JsonErrorKind::Syntax,
                    format!("duplicate object key `{}`", window[0]),
                ));
            }
        }
        Ok(())
    }

    /// Parses a child value one level deeper, enforcing [`MAX_DEPTH`].
    fn nested_value(&mut self, depth: usize) -> Result<Json, JsonError> {
        if depth + 1 > MAX_DEPTH {
            return Err(self.err(
                JsonErrorKind::NestingTooDeep,
                format!("nesting deeper than {MAX_DEPTH} levels is not allowed"),
            ));
        }
        self.skip_ws();
        self.value(depth + 1)
    }

    fn number(&mut self) -> Result<Json, JsonError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            return Err(self.err(JsonErrorKind::Syntax, "negative numbers are not supported"));
        }
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == start {
            return Err(self.err(JsonErrorKind::Syntax, "expected a number"));
        }
        let Some(digits) = self.bytes.get(start..self.pos) else {
            return Err(self.err(JsonErrorKind::Syntax, "number scan out of range"));
        };
        if digits.len() > 1 && digits[0] == b'0' {
            return Err(self.err(JsonErrorKind::Syntax, "leading zeros are not allowed"));
        }
        if matches!(self.peek(), Some(b'.' | b'e' | b'E')) {
            return Err(self.err(
                JsonErrorKind::Syntax,
                "only unsigned integers are supported",
            ));
        }
        let text = core::str::from_utf8(digits)
            .map_err(|_| JsonError::new(JsonErrorKind::Syntax, "digits are not ASCII", start))?;
        match text.parse::<u64>() {
            Ok(v) => Ok(Json::number(v)),
            Err(_) => Err(JsonError::new(
                JsonErrorKind::Syntax,
                "number does not fit in u64",
                start,
            )),
        }
    }

    fn string(&mut self) -> Result<String, JsonError> {
        self.pos += 1; // opening quote
        let mut out: Vec<u8> = Vec::new();
        loop {
            let b = match self.bump() {
                Some(b) => b,
                None => return Err(self.err(JsonErrorKind::Syntax, "unterminated string")),
            };
            match b {
                b'"' => {
                    return String::from_utf8(out).map_err(|_| {
                        self.err(JsonErrorKind::InvalidUtf8, "invalid UTF-8 in string")
                    });
                }
                b'\\' => self.escape(&mut out)?,
                0x00..=0x1f => {
                    return Err(self.err(
                        JsonErrorKind::Syntax,
                        "unescaped control character in string",
                    ))
                }
                _ => self.push_string_bytes(&mut out, &[b])?,
            }
        }
    }

    /// Appends decoded bytes to a string under construction, enforcing
    /// [`MAX_STRING_BYTES`]. All string growth goes through here.
    fn push_string_bytes(&self, out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), JsonError> {
        if out.len() + bytes.len() > MAX_STRING_BYTES {
            return Err(self.err(
                JsonErrorKind::StringTooLong,
                format!("string longer than {MAX_STRING_BYTES} bytes"),
            ));
        }
        out.extend_from_slice(bytes);
        Ok(())
    }

    fn escape(&mut self, out: &mut Vec<u8>) -> Result<(), JsonError> {
        let at = self.pos;
        let b = match self.bump() {
            Some(b) => b,
            None => return Err(self.err(JsonErrorKind::Syntax, "unterminated string")),
        };
        match b {
            b'"' => self.push_string_bytes(out, b"\"")?,
            b'\\' => self.push_string_bytes(out, b"\\")?,
            b'/' => self.push_string_bytes(out, b"/")?,
            b'b' => self.push_string_bytes(out, &[0x08])?,
            b'f' => self.push_string_bytes(out, &[0x0c])?,
            b'n' => self.push_string_bytes(out, b"\n")?,
            b'r' => self.push_string_bytes(out, b"\r")?,
            b't' => self.push_string_bytes(out, b"\t")?,
            b'u' => {
                let first = self.hex4()?;
                let scalar = match first {
                    0xd800..=0xdbff => {
                        // High surrogate: must be followed by its low half.
                        self.expect(b'\\', "expected low surrogate")?;
                        self.expect(b'u', "expected low surrogate")?;
                        let second = self.hex4()?;
                        if !(0xdc00..=0xdfff).contains(&second) {
                            return Err(JsonError::new(
                                JsonErrorKind::Syntax,
                                "invalid low surrogate",
                                at,
                            ));
                        }
                        let combined = 0x10000
                            + ((u32::from(first) - 0xd800) << 10)
                            + (u32::from(second) - 0xdc00);
                        match char::from_u32(combined) {
                            Some(c) => c,
                            None => {
                                return Err(JsonError::new(
                                    JsonErrorKind::Syntax,
                                    "invalid escape sequence",
                                    at,
                                ))
                            }
                        }
                    }
                    0xdc00..=0xdfff => {
                        return Err(JsonError::new(
                            JsonErrorKind::Syntax,
                            "lone low surrogate",
                            at,
                        ))
                    }
                    _ => match char::from_u32(u32::from(first)) {
                        Some(c) => c,
                        None => {
                            return Err(JsonError::new(
                                JsonErrorKind::Syntax,
                                "invalid escape sequence",
                                at,
                            ))
                        }
                    },
                };
                let mut buf = [0u8; 4];
                let encoded = scalar.encode_utf8(&mut buf);
                self.push_string_bytes(out, encoded.as_bytes())?;
            }
            _ => return Err(self.err(JsonErrorKind::Syntax, "invalid escape sequence")),
        }
        Ok(())
    }

    /// Reads exactly four hexadecimal digits.
    fn hex4(&mut self) -> Result<u16, JsonError> {
        let at = self.pos;
        let mut value: u16 = 0;
        for _ in 0..4 {
            let b = match self.bump() {
                Some(b) => b,
                None => return Err(self.err(JsonErrorKind::Syntax, "unterminated \\u escape")),
            };
            let digit = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => {
                    return Err(
                        self.err(JsonErrorKind::Syntax, "expected 4 hex digits in \\u escape")
                    )
                }
            };
            value = value
                .checked_mul(16)
                .and_then(|v| v.checked_add(u16::from(digit)))
                .ok_or_else(|| JsonError::new(JsonErrorKind::Syntax, "\\u escape overflow", at))?;
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_primitives() {
        assert_eq!(parse("null").unwrap(), Json::Null);
        assert_eq!(parse(" true ").unwrap(), Json::Bool(true));
        assert_eq!(parse("\nfalse\r").unwrap(), Json::Bool(false));
        assert_eq!(parse("0").unwrap(), Json::U32(0));
        assert_eq!(parse("42").unwrap(), Json::U32(42));
        assert_eq!(parse("4294967295").unwrap(), Json::U32(u32::MAX));
        assert_eq!(parse("4294967296").unwrap(), Json::U64(u32::MAX as u64 + 1));
        assert_eq!(parse("18446744073709551615").unwrap(), Json::U64(u64::MAX));
    }

    #[test]
    fn parses_strings_and_escapes() {
        assert_eq!(parse(r#""""#).unwrap(), Json::Str(String::new()));
        assert_eq!(
            parse(r#""a\"b\\c\/d\n\t\r\b\f""#).unwrap(),
            Json::Str("a\"b\\c/d\n\t\r\u{8}\u{c}".to_string())
        );
        assert_eq!(parse(r#""Aé😀""#).unwrap(), Json::Str("Aé😀".to_string()));
        // Surrogate pair decodes to the emoji, not to two code points.
        assert_eq!(parse(r#""😀""#).unwrap(), Json::Str("😀".to_string()));
    }

    #[test]
    fn parses_containers_and_keeps_order() {
        let v = parse(r#"{"b":1,"a":[1,2,{"z":null,"y":true}]}"#).unwrap();
        let pairs = v.as_object().unwrap();
        assert_eq!(
            pairs.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            ["b", "a"]
        );
        let inner = pairs[1].1.as_array().unwrap();
        assert_eq!(inner[0], Json::U32(1));
        assert_eq!(inner[2].as_object().unwrap()[0].0, "z");
        assert_eq!(parse("[]").unwrap(), Json::Array(vec![]));
        assert_eq!(parse("{}").unwrap(), Json::Object(vec![]));
        assert_eq!(
            parse(r#"{ "a" : 1 , "b" : 2 }"#).unwrap(),
            Json::object(vec![("a", 1u32.into()), ("b", 2u32.into())])
        );
    }

    #[test]
    fn rejects_trailing_bytes_and_garbage() {
        for bad in [
            "",
            "  ",
            "nullx",
            "{}{}",
            "[1] tail",
            "1 2",
            "tru",
            "nul",
            "\"unclosed",
            "[1,]",
            "{\"a\":1,}",
            "{,}",
            "{\"a\" 1}",
            "{a:1}",
            "[1 2]",
            "@",
            "null\n\tx",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn rejects_non_unsigned_numbers() {
        for bad in [
            "-1",
            "-0",
            "1.5",
            "1e3",
            "1E3",
            "0.0",
            "01",
            "00",
            "0123",
            "1_000",
            "18446744073709551616",
        ] {
            assert!(
                parse(bad).is_err(),
                "{bad:?} should be rejected as a number"
            );
        }
    }

    #[test]
    fn rejects_bad_strings() {
        for bad in [
            r#""\x""#,
            r#""\u12""#,
            r#""\u12G4""#,
            r#""\ud800""#,
            r#""\udc00""#,
            r#""\ud800x""#,
            "\"a\nb\"",
            "\"a\u{1}b\"",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} should not parse");
        }
        // A complete surrogate pair is fine.
        assert!(parse(r#""\ud83d\ude00""#).is_ok());
    }

    #[test]
    fn rejects_duplicate_object_keys() {
        let err = parse(r#"{"a":1,"a":2}"#).unwrap_err();
        assert_eq!(err.kind(), JsonErrorKind::Syntax);
        assert!(err.message().contains("duplicate object key `a`"));
        // Nested and later-in-the-document duplicates are caught too,
        // not just flat adjacent ones.
        assert!(parse(r#"{"a":{"b":1,"b":2}}"#).is_err());
        assert!(parse(r#"{"a":1,"b":2,"c":3,"a":4}"#).is_err());
        assert!(parse(r#"[{"a":1},{"a":2}]"#).is_ok());
    }

    #[test]
    fn accepts_nesting_at_the_limit_and_rejects_deeper() {
        let ok = format!("{}1{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
        assert!(parse(&ok).is_ok());

        let deep = format!(
            "{}1{}",
            "[".repeat(MAX_DEPTH + 1),
            "]".repeat(MAX_DEPTH + 1)
        );
        let err = parse(&deep).unwrap_err();
        assert_eq!(err.kind(), JsonErrorKind::NestingTooDeep);
        assert!(err.message().contains("nesting deeper"));
        // The offending opener has already been consumed when the child
        // check fires, so the offset is just past it.
        assert_eq!(err.offset(), MAX_DEPTH + 1);

        // Objects count too: 32 nested objects inside one array is too deep.
        let mut deep_obj = String::from("[");
        for _ in 0..MAX_DEPTH {
            deep_obj.push_str(r#"{"a":"#);
        }
        deep_obj.push('1');
        for _ in 0..MAX_DEPTH {
            deep_obj.push('}');
        }
        deep_obj.push(']');
        assert_eq!(
            parse(&deep_obj).unwrap_err().kind(),
            JsonErrorKind::NestingTooDeep
        );
    }

    #[test]
    fn writes_deterministic_compact_bytes() {
        let v = Json::object(vec![
            ("z", Json::Null),
            ("a", Json::Bool(true)),
            ("n", Json::U64(18446744073709551615)),
            ("s", Json::Str("q\"\\\n\t\u{1}é".to_string())),
            ("arr", Json::Array(vec![Json::U32(1), Json::Null])),
            ("obj", Json::object(vec![("k", Json::Str("v".to_string()))])),
        ]);
        let expected = concat!(
            r#"{"z":null,"a":true,"n":18446744073709551615,"#,
            r#""s":"q\"\\\n\t\u0001é","arr":[1,null],"obj":{"k":"v"}}"#
        );
        assert_eq!(v.to_json_string(), expected);
        assert_eq!(v.to_json_string(), v.to_json_string());
        assert_eq!(parse(&v.to_json_string()).unwrap(), v);
    }

    #[test]
    fn escapes_control_characters() {
        let mut out = String::new();
        escape_string("a\u{0}b\u{1f}c", &mut out);
        assert_eq!(out, r#""a\u0000b\u001fc""#);
        let mut out = String::new();
        escape_string("tab\there", &mut out);
        assert_eq!(out, r#""tab\there""#);
    }

    #[test]
    fn errors_carry_offsets() {
        let err = parse("[1,2] oops").unwrap_err();
        assert_eq!(err.offset(), 6);
        assert_eq!(err.kind(), JsonErrorKind::Syntax);
        assert!(err.message().contains("trailing bytes"));
        assert_eq!(
            format!("{err}"),
            "invalid JSON at byte 6: trailing bytes after JSON value"
        );
    }

    #[test]
    fn accessors_and_conversions() {
        assert!(Json::Null.is_null());
        assert!(!Json::Bool(false).is_null());
        assert_eq!(Json::U64(7).as_u32(), Some(7));
        assert_eq!(Json::U64(u64::MAX).as_u32(), None);
        assert_eq!(Json::U32(3).as_u64(), Some(3));
        assert_eq!(Json::Str("x".into()).as_str(), Some("x"));
        assert_eq!(Json::Bool(true).as_bool(), Some(true));
        assert_eq!(Json::number(5), Json::from(5u64));
        assert_eq!(Json::object(vec![]).get("a"), None);
    }

    #[test]
    fn rejects_oversized_input_before_parsing() {
        // Deeper than MAX_DEPTH and longer than the cap: the size cap must
        // win, proving it fires before any parsing work.
        let deep = "[".repeat(MAX_INPUT_BYTES + 1);
        let err = parse_bytes(deep.as_bytes()).unwrap_err();
        assert_eq!(err.kind(), JsonErrorKind::InputTooLarge);
        assert_eq!(err.offset(), MAX_INPUT_BYTES + 1);
        assert!(err.message().contains("MAX_INPUT_BYTES"));

        // Same for an otherwise-parsable prefix: a cap-sized digit flood
        // would fail with a u64 overflow error, not the size error, if the
        // cap were applied after parsing.
        let digits = vec![b'9'; MAX_INPUT_BYTES + 1];
        let err = parse_bytes(&digits).unwrap_err();
        assert_eq!(err.kind(), JsonErrorKind::InputTooLarge);

        // Exactly the cap is allowed through the size gate.
        let edge = vec![b' '; MAX_INPUT_BYTES - 2];
        assert!(parse_bytes(&edge).is_err()); // empty document, not a size error
        assert_ne!(
            parse_bytes(&edge).unwrap_err().kind(),
            JsonErrorKind::InputTooLarge
        );
    }

    #[test]
    fn rejects_non_utf8_input_with_an_offset() {
        let mut bytes = "\"aé😀\"".as_bytes().to_vec();
        let full = parse_bytes(&bytes).unwrap();
        assert_eq!(full, Json::Str("aé😀".to_string()));
        // Truncate inside the emoji, whose 4-byte sequence starts at
        // byte 3: not valid UTF-8 anymore, so it is rejected before any
        // parsing happens.
        bytes.truncate(3);
        let err = parse_bytes(&bytes).unwrap_err();
        assert_eq!(err.kind(), JsonErrorKind::InvalidUtf8);
        assert_eq!(err.offset(), 2); // `"a` is complete, the emoji is not
                                     // A lossy re-encode (replacement character in place of the cut
                                     // emoji) is valid UTF-8 again and parses once re-closed.
        let lossy = format!("{}\"", String::from_utf8_lossy(&bytes));
        assert_eq!(parse(&lossy).unwrap(), Json::Str("a\u{FFFD}".to_string()));
    }

    #[test]
    fn rejects_strings_over_the_limit() {
        let fits = format!("\"{}\"", "a".repeat(MAX_STRING_BYTES));
        assert!(parse(&fits).is_ok());

        let too_long = format!("\"{}\"", "a".repeat(MAX_STRING_BYTES + 1));
        let err = parse(&too_long).unwrap_err();
        assert_eq!(err.kind(), JsonErrorKind::StringTooLong);
        assert!(err.message().contains("string longer"));

        // Escapes expand into the same limit: each \u0001 decodes to one
        // byte, so enough of them overshoots.
        let escapes = format!("\"{}\"", "\\u0001".repeat(MAX_STRING_BYTES + 1));
        assert_eq!(
            parse(&escapes).unwrap_err().kind(),
            JsonErrorKind::StringTooLong
        );

        // Keys count as strings too.
        let key = format!("{{\"{}\":1}}", "k".repeat(MAX_STRING_BYTES + 1));
        assert_eq!(
            parse(&key).unwrap_err().kind(),
            JsonErrorKind::StringTooLong
        );
    }

    #[test]
    fn rejects_containers_over_the_entry_limit() {
        let fits = format!("[{}]", "1,".repeat(MAX_CONTAINER_ENTRIES - 1) + "1");
        assert!(parse(&fits).is_ok());

        let too_many = format!("[{}1]", "1,".repeat(MAX_CONTAINER_ENTRIES));
        let err = parse(&too_many).unwrap_err();
        assert_eq!(err.kind(), JsonErrorKind::TooManyEntries);
        assert!(err.message().contains("entries in one array"));

        let obj = format!("{{{}\"k\":1}}", "\"k\":1,".repeat(MAX_CONTAINER_ENTRIES));
        let err = parse(&obj).unwrap_err();
        assert_eq!(err.kind(), JsonErrorKind::TooManyEntries);
        assert!(err.message().contains("entries in one object"));
    }

    #[test]
    fn rejects_documents_over_the_value_limit() {
        // One flat array cannot exceed MAX_TOTAL_VALUES: it hits
        // MAX_CONTAINER_ENTRIES first. Sixty-four arrays of 4096 stay
        // under the entry limit everywhere but together exceed the value
        // limit.
        let inner = format!("[{}]", "1,".repeat(MAX_CONTAINER_ENTRIES - 1) + "1");
        let groups: Vec<&str> = vec![inner.as_str(); 64];
        let doc = format!("[{}]", groups.join(","));
        let err = parse(&doc).unwrap_err();
        assert_eq!(err.kind(), JsonErrorKind::TooManyValues);
        assert!(err.message().contains("values in one document"));

        // The value count is global: sixty-four 4096-value groups alone
        // sit exactly at the limit, and the sixty-five container values
        // around them push the document past it.
        assert_eq!(MAX_TOTAL_VALUES, 64 * MAX_CONTAINER_ENTRIES);
    }
}
