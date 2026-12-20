//! Minimal strict JSON reader/writer.
//!
//! Supports exactly the value shapes the lab needs: `null`, booleans,
//! unsigned integers (`u32`/`u64`), strings, arrays and objects. There are
//! deliberately no floats, no negative numbers and no duplicate object
//! keys: real JSON quirks are reported as errors instead of guessed away.
//!
//! Restrictions:
//! - trailing bytes after the top-level value are rejected;
//! - nesting deeper than [`MAX_DEPTH`] is rejected;
//! - numbers must be unsigned integers that fit in `u64`.
//!
//! Objects keep their key order, so parsing and writing are byte-stable
//! for the same document. No external dependencies.

use core::fmt;

/// Maximum allowed nesting depth of arrays and objects.
pub const MAX_DEPTH: usize = 32;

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

/// Why a document could not be parsed, and where it failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JsonError {
    message: String,
    offset: usize,
}

impl JsonError {
    fn new(message: impl Into<String>, offset: usize) -> JsonError {
        JsonError {
            message: message.into(),
            offset,
        }
    }

    /// Human-readable reason for the failure.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Byte offset into the input at which parsing failed.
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
            Json::U32(v) => push_uint(*v as u64, out),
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

fn push_uint(v: u64, out: &mut String) {
    let mut buf = [0u8; 20];
    let mut len = 0;
    let mut rest = v;
    loop {
        buf[len] = b'0' + (rest % 10) as u8;
        len += 1;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    for i in (0..len).rev() {
        out.push(buf[i] as char);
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
            c if (c as u32) < 0x20 => {
                out.push_str("\\u");
                let hex = b"0123456789abcdef";
                out.push(hex[((c as u32) >> 12) as usize] as char);
                out.push(hex[((c as u32) >> 8 & 0xf) as usize] as char);
                out.push(hex[((c as u32) >> 4 & 0xf) as usize] as char);
                out.push(hex[((c as u32) & 0xf) as usize] as char);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Parses one complete JSON document. Whitespace before or after the value
/// is allowed; any other trailing byte is rejected.
pub fn parse(input: &str) -> Result<Json, JsonError> {
    let mut p = Parser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    p.skip_ws();
    let value = p.value(0)?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err(p.err("trailing bytes after JSON value"));
    }
    Ok(value)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn err(&self, message: impl Into<String>) -> JsonError {
        JsonError::new(message, self.pos)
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
            _ => Err(self.err(what)),
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json, JsonError> {
        match self.peek() {
            Some(b'n') => self.literal("null", Json::Null),
            Some(b't') => self.literal("true", Json::Bool(true)),
            Some(b'f') => self.literal("false", Json::Bool(false)),
            Some(b'"') => self.string().map(Json::Str),
            Some(b'[') => self.array(depth),
            Some(b'{') => self.object(depth),
            Some(b'0'..=b'9') => self.number(),
            Some(_) => Err(self.err("unexpected character")),
            None => Err(self.err("unexpected end of input")),
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> Result<Json, JsonError> {
        let end = self.pos + word.len();
        if self.bytes.len() >= end && &self.bytes[self.pos..end] == word.as_bytes() {
            self.pos = end;
            Ok(value)
        } else {
            Err(self.err(format!("expected `{word}`")))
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
            let item = self.nested_value(depth)?;
            items.push(item);
            self.skip_ws();
            match self.bump() {
                Some(b',') => {
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        return Err(self.err("trailing comma in array"));
                    }
                }
                Some(b']') => return Ok(Json::Array(items)),
                _ => return Err(self.err("expected `,` or `]`")),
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
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(self.err("expected object key"));
            }
            let key = self.string()?;
            self.skip_ws();
            self.expect(b':', "expected `:` after object key")?;
            let value = self.nested_value(depth)?;
            if pairs.iter().any(|(k, _)| *k == key) {
                return Err(self.err(format!("duplicate object key `{key}`")));
            }
            pairs.push((key, value));
            self.skip_ws();
            match self.bump() {
                Some(b',') => {
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        return Err(self.err("trailing comma in object"));
                    }
                }
                Some(b'}') => return Ok(Json::Object(pairs)),
                _ => return Err(self.err("expected `,` or `}`")),
            }
        }
    }

    /// Parses a child value one level deeper, enforcing [`MAX_DEPTH`].
    fn nested_value(&mut self, depth: usize) -> Result<Json, JsonError> {
        if depth + 1 > MAX_DEPTH {
            return Err(self.err(format!(
                "nesting deeper than {MAX_DEPTH} levels is not allowed"
            )));
        }
        self.skip_ws();
        self.value(depth + 1)
    }

    fn number(&mut self) -> Result<Json, JsonError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            return Err(self.err("negative numbers are not supported"));
        }
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == start {
            return Err(self.err("expected a number"));
        }
        let digits = &self.bytes[start..self.pos];
        if digits.len() > 1 && digits[0] == b'0' {
            return Err(self.err("leading zeros are not allowed"));
        }
        if matches!(self.peek(), Some(b'.' | b'e' | b'E')) {
            return Err(self.err("only unsigned integers are supported"));
        }
        let text = core::str::from_utf8(digits)
            .map_err(|_| JsonError::new("digits are not ASCII", start))?;
        match text.parse::<u64>() {
            Ok(v) => Ok(Json::number(v)),
            Err(_) => Err(JsonError::new("number does not fit in u64", start)),
        }
    }

    fn string(&mut self) -> Result<String, JsonError> {
        self.pos += 1; // opening quote
        let mut out: Vec<u8> = Vec::new();
        loop {
            let b = self.bump().ok_or_else(|| self.err("unterminated string"))?;
            match b {
                b'"' => {
                    return String::from_utf8(out)
                        .map_err(|_| JsonError::new("invalid UTF-8 in string", self.pos));
                }
                b'\\' => self.escape(&mut out)?,
                0x00..=0x1f => {
                    return Err(self.err("unescaped control character in string"));
                }
                _ => out.push(b),
            }
        }
    }

    fn escape(&mut self, out: &mut Vec<u8>) -> Result<(), JsonError> {
        let at = self.pos;
        let b = self.bump().ok_or_else(|| self.err("unterminated string"))?;
        match b {
            b'"' => out.push(b'"'),
            b'\\' => out.push(b'\\'),
            b'/' => out.push(b'/'),
            b'b' => out.push(0x08),
            b'f' => out.push(0x0c),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'u' => {
                let first = self.hex4()?;
                let scalar = match first {
                    0xd800..=0xdbff => {
                        // High surrogate: must be followed by its low half.
                        self.expect(b'\\', "expected low surrogate")?;
                        self.expect(b'u', "expected low surrogate")?;
                        let second = self.hex4()?;
                        if !(0xdc00..=0xdfff).contains(&second) {
                            return Err(JsonError::new("invalid low surrogate", at));
                        }
                        let combined = 0x10000
                            + ((u32::from(first) - 0xd800) << 10)
                            + (u32::from(second) - 0xdc00);
                        char::from_u32(combined)
                            .ok_or_else(|| JsonError::new("invalid escape sequence", at))?
                    }
                    0xdc00..=0xdfff => {
                        return Err(JsonError::new("lone low surrogate", at));
                    }
                    _ => char::from_u32(u32::from(first))
                        .ok_or_else(|| JsonError::new("invalid escape sequence", at))?,
                };
                let mut buf = [0u8; 4];
                out.extend_from_slice(scalar.encode_utf8(&mut buf).as_bytes());
            }
            _ => return Err(self.err("invalid escape sequence")),
        }
        Ok(())
    }

    /// Reads exactly four hexadecimal digits.
    fn hex4(&mut self) -> Result<u16, JsonError> {
        let at = self.pos;
        let mut value: u16 = 0;
        for _ in 0..4 {
            let b = self
                .bump()
                .ok_or_else(|| self.err("unterminated \\u escape"))?;
            let digit = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => {
                    return Err(self.err("expected 4 hex digits in \\u escape"));
                }
            };
            value = value
                .checked_mul(16)
                .and_then(|v| v.checked_add(u16::from(digit)))
                .ok_or_else(|| JsonError::new("\\u escape overflow", at))?;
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
        assert!(parse(r#"{"a":1,"a":2}"#).is_err());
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
        assert!(err.message().contains("nesting deeper"));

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
        assert!(parse(&deep_obj).is_err());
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
}
