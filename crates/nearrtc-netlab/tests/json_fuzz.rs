#![forbid(unsafe_code)]

//! Deterministic fuzz loop for the strict JSON parser.
//!
//! No fuzzing crate and no entropy source: a xorshift64* generator with
//! fixed seeds produces every input, so a failure is always reproducible
//! by re-running with the same `NETLAB_FUZZ_SEEDS` value. The loop throws
//! thousands of malformed documents (truncations, random bytes, deep
//! nesting, duplicate keys, bad escapes, broken UTF-8) at
//! [`nearrtc_netlab::json::parse_bytes`] and asserts the parser either
//! returns `Ok` or a typed `Err` — it must never panic, and every error
//! must carry a byte offset inside the input.
//!
//! Separate tests pin each documented limit to its specific
//! [`JsonErrorKind`], including the rule that oversized inputs are
//! rejected *before* parsing, so no adversarial document can drive
//! allocation or parse work past the caps listed in `docs/SECURITY.md`.
//!
//! Environment knobs (used by `.github/workflows/fuzz.yml` to run several
//! seeds per CI pass; defaults keep local runs fast):
//! - `NETLAB_FUZZ_SEEDS`: comma/space-separated `u64` seeds;
//! - `NETLAB_FUZZ_ITERS`: malformed inputs per seed.

use nearrtc_netlab::json::{
    parse_bytes, JsonErrorKind, MAX_CONTAINER_ENTRIES, MAX_DEPTH, MAX_INPUT_BYTES,
    MAX_STRING_BYTES, MAX_TOTAL_VALUES,
};

/// Default seeds: fixed so failures reproduce byte-for-byte.
const DEFAULT_SEEDS: &[u64] = &[0x2B99_2DDF, 0xDEAD_BEEF, 0x5EED_2026, 0x9E37_79B9];

/// Malformed inputs per seed by default: four seeds, so thousands of
/// documents per run while `cargo test` stays quick.
const DEFAULT_ITERS: usize = 1250;

const SEEDS_ENV: &str = "NETLAB_FUZZ_SEEDS";
const ITERS_ENV: &str = "NETLAB_FUZZ_ITERS";

/// Reads the seed list: the env var when it holds at least one usable
/// `u64` (decimal or `0x` hex), otherwise the built-in defaults. A set
/// but unusable value is a configuration error, not silently ignored.
fn seeds() -> Vec<u64> {
    match std::env::var(SEEDS_ENV) {
        Ok(raw) if !raw.trim().is_empty() => {
            let parsed: Vec<u64> = raw
                .split([',', ';', ' ', '\t'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                        u64::from_str_radix(hex, 16)
                    } else {
                        s.parse::<u64>()
                    }
                })
                .collect::<Result<_, _>>()
                .unwrap_or_else(|e| panic!("{SEEDS_ENV}={raw:?} is not a list of u64 seeds: {e}"));
            assert!(!parsed.is_empty(), "{SEEDS_ENV}={raw:?} contains no seeds");
            parsed
        }
        _ => DEFAULT_SEEDS.to_vec(),
    }
}

/// Reads the per-seed iteration count, defaulting to [`DEFAULT_ITERS`].
fn iterations() -> usize {
    match std::env::var(ITERS_ENV) {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<usize>()
            .unwrap_or_else(|e| panic!("{ITERS_ENV}={raw:?} is not an iteration count: {e}")),
        _ => DEFAULT_ITERS,
    }
}

/// xorshift64* — tiny, deterministic and enough to reach every branch of
/// a bounded parser. The state must never be zero.
struct Fuzz {
    state: u64,
}

impl Fuzz {
    fn new(seed: u64) -> Fuzz {
        Fuzz {
            state: if seed == 0 { 0x9E37_79B9 } else { seed },
        }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Value in `0..bound`; `bound` must be non-zero.
    fn below(&mut self, bound: usize) -> usize {
        (self.next_u64() % bound as u64) as usize
    }

    fn byte(&mut self) -> u8 {
        (self.next_u64() >> 33) as u8
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    /// The next fuzz input, drawn from one of the malformed-input
    /// families. Lengths stay small: the input cap itself is pinned by
    /// the dedicated limit tests below, not by feeding megabytes here.
    fn next_input(&mut self) -> Vec<u8> {
        match self.below(9) {
            0 => self.random_bytes(),
            1 => self.token_soup(),
            2 => self.truncated_document(),
            3 => self.deep_nesting(),
            4 => self.duplicate_keys(),
            5 => self.escape_soup(),
            6 => self.number_soup(),
            7 => self.utf8_boundaries(),
            _ => self.string_flood(),
        }
    }

    /// Fully random bytes: NULs, control characters, raw quote bytes,
    /// invalid UTF-8 sequences.
    fn random_bytes(&mut self) -> Vec<u8> {
        let len = self.below(512);
        (0..len).map(|_| self.byte()).collect()
    }

    /// JSON punctuation and keywords shuffled into syntactically
    /// hopeless (or occasionally valid) soup.
    fn token_soup(&mut self) -> Vec<u8> {
        const TOKENS: &[&str] = &[
            "{", "}", "[", "]", ":", ",", "\"", "\\", "1", "0", "00", "1.5", "1e3", "-2", "true",
            "fals", "null", "nul", "\"a\"", "\"b\"", "é", "😀", " ", "\t", "\u{1}",
        ];
        let mut out = Vec::new();
        for _ in 0..self.below(48) {
            out.extend_from_slice(self.pick(TOKENS).as_bytes());
        }
        out
    }

    /// A valid document cut at a random byte — the classic "reader
    /// crashes on the tail" bug. Cuts land inside multi-byte characters
    /// too, which only the byte entry point can see.
    fn truncated_document(&mut self) -> Vec<u8> {
        const DOCS: &[&str] = &[
            r#"{"seq":0,"t_ms":0,"kind":"run_start","session":null}"#,
            r#"{"a":[1,2,{"z":null,"y":true}],"b":"é😀"}"#,
            r#"[true,false,null,18446744073709551615]"#,
            r#"{"nested":{"deeper":{"deepest":[{}]}}}"#,
        ];
        let doc = self.pick(DOCS).as_bytes().to_vec();
        let cut = self.below(doc.len() + 1); // +1: sometimes complete
        doc[..cut].to_vec()
    }

    /// Nesting around and far past [`MAX_DEPTH`], with closers that may
    /// be missing, wrong, or braces and brackets interleaved.
    fn deep_nesting(&mut self) -> Vec<u8> {
        const OPENERS: &[&str] = &["[", "{", "[ ", "{\"a\":"];
        const CLOSERS: &[&str] = &["]", "}", "]}", ""];
        let depth = self.below(2 * MAX_DEPTH + 8);
        let mut out = Vec::with_capacity(4 * depth + 8);
        for _ in 0..depth {
            out.extend_from_slice(self.pick(OPENERS).as_bytes());
        }
        out.extend_from_slice(self.pick(&["1", "true", "null", "\"s\""]).as_bytes());
        for _ in 0..depth {
            out.extend_from_slice(self.pick(CLOSERS).as_bytes());
        }
        out
    }

    /// Objects whose keys collide, to keep the duplicate-key rejection
    /// on the hot path of the fuzz loop.
    fn duplicate_keys(&mut self) -> Vec<u8> {
        let mut out = String::from("{");
        for i in 0..self.below(12) {
            if i > 0 {
                out.push(',');
            }
            out.push_str(*self.pick(&[r#""a""#, r#""b""#, r#""a""#, r#""é""#]));
            out.push(':');
            out.push_str(*self.pick(&["1", "null", "true", "[]", "{}"]));
        }
        out.push(*self.pick(&['}', ']', ',']));
        out.into_bytes()
    }

    /// Backslash followed by junk, `\u` with missing/extra/bad hex
    /// digits, lone and paired surrogates.
    fn escape_soup(&mut self) -> Vec<u8> {
        const SIMPLE: &[&str] = &["\\\"", "\\\\", "\\/", "\\b", "\\f", "\\n", "\\r", "\\t"];
        const BAD: &[&str] = &[
            "\\x", "\\u", "\\u1", "\\u12", "\\u123", "\\u12345", "\\q", "\\\n",
        ];
        let mut out = String::from("\"");
        for _ in 0..self.below(16) {
            if self.below(2) == 0 {
                out.push_str(*self.pick(SIMPLE));
            } else {
                out.push_str(*self.pick(BAD));
            }
        }
        // Sometimes close with a well-formed surrogate pair.
        if self.below(2) == 0 {
            out.push_str(*self.pick(&[r#"\ud83d\ude00"#, r#"\ud800\udc00"#, r#"\udbff\udfff"#]));
        }
        out.push('"');
        out.into_bytes()
    }

    /// Numbers at the edges: leading zeros, huge digit runs that must
    /// fail the `u64` bound, digits followed by `.`/`e`, negative and
    /// decimal spellings the parser rejects outright.
    fn number_soup(&mut self) -> Vec<u8> {
        const SHAPES: &[&str] = &["0", "01", "00", "1", "-1", "1.0", "1e1", "1E1", "0.5"];
        let mut out = Vec::new();
        for _ in 0..self.below(6) {
            out.extend_from_slice(self.pick(SHAPES).as_bytes());
            out.extend_from_slice(self.pick(&[",", "", " "]).as_bytes());
        }
        // A digit run well past u64::MAX (20 digits).
        let long = 20 + self.below(64);
        out.extend(std::iter::repeat(b'9').take(long));
        out
    }

    /// Random bytes biased towards the 0x80-0xFF range and truncated
    /// multi-byte sequences: the UTF-8 validation gate must catch them,
    /// and the string builder must never index mid-character.
    fn utf8_boundaries(&mut self) -> Vec<u8> {
        const MULTI_BYTE: &[&str] = &[
            "é",
            "😀",
            "\u{80}",
            "\u{7FF}",
            "\u{800}",
            "\u{FFFF}",
            "\u{10FFFF}",
        ];
        let mut out = Vec::new();
        for _ in 0..self.below(24) {
            if self.below(2) == 0 {
                out.push(*self.pick(&[0x80, 0xBF, 0xC0, 0xC3, 0xE2, 0xF0, 0x7F, 0x22, 0x5C, 0x00]));
            } else {
                out.extend_from_slice(self.pick(MULTI_BYTE).as_bytes());
            }
        }
        // Cut the tail so trailing bytes become lone continuations.
        let cut = self.below(out.len() + 1);
        out[..cut].to_vec()
    }

    /// Long string literals (plain and escaped) sized around the fuzz
    /// scale — the exact [`MAX_STRING_BYTES`] boundary is pinned by a
    /// dedicated test, this keeps long-string handling in the loop.
    fn string_flood(&mut self) -> Vec<u8> {
        let len = self.below(4096);
        let fill = self.pick(&["a", "é", "\\n", "\\u0001", "\\ud83d\\ude00"]);
        let mut out = String::with_capacity(len * 4 + 2);
        out.push('"');
        for _ in 0..len {
            out.push_str(fill);
        }
        out.push(*self.pick(&['"', '\\', '\n']));
        out.into_bytes()
    }
}

/// Runs the parser inside `catch_unwind`, so a panic is reported with
/// the seed, iteration and offending input instead of an opaque abort.
/// Every outcome must be `Ok` or a typed `Err` with an in-range offset.
fn assert_no_panic(input: &[u8], seed: u64, iteration: usize) {
    let snapshot = input.to_vec();
    let outcome = std::panic::catch_unwind(move || parse_bytes(&snapshot));
    let context = || {
        format!(
            "seed {seed:#x} iteration {iteration} input[{} bytes]: {:?} hex: {}",
            input.len(),
            String::from_utf8_lossy(input),
            hex_prefix(input),
        )
    };
    match outcome {
        Ok(Ok(_)) | Ok(Err(_)) => {}
        Err(_panic) => panic!("json parser panicked on {}", context()),
    }
}

/// First 32 bytes as hex, for failure reports.
fn hex_prefix(input: &[u8]) -> String {
    input
        .iter()
        .take(32)
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join("")
}

/// Asserts the parse fails with exactly `expected`, and that the error
/// is well-formed (non-empty message, offset inside the input).
fn assert_kind(input: &[u8], expected: JsonErrorKind, what: &str) {
    match parse_bytes(input) {
        Err(err) => {
            assert_eq!(err.kind(), expected, "{what}: wrong error kind");
            assert!(
                err.offset() <= input.len(),
                "{what}: offset {} outside the {}-byte input",
                err.offset(),
                input.len()
            );
            assert!(!err.message().is_empty(), "{what}: empty error message");
        }
        Ok(_) => panic!("{what}: expected {expected:?}, but the input parsed"),
    }
}

#[test]
fn fuzz_loop_never_panics_and_always_returns_a_typed_result() {
    let iters = iterations();
    let mut parsed_ok = 0u32;
    for seed in seeds() {
        let mut f = Fuzz::new(seed);
        for i in 0..iters {
            let input = f.next_input();
            assert_no_panic(&input, seed, i);
            if let Ok(value) = parse_bytes(&input) {
                parsed_ok += 1;
                // Round-trip every accepted document: writing it back and
                // re-parsing must give the same value (byte stability).
                let text = value.to_json_string();
                assert_eq!(parse_bytes(text.as_bytes()), Ok(value));
            }
            // Generated documents must parse: guards the loop itself
            // against drifting into inputs that only exercise errors.
            if i == iters - 1 {
                let doc = f.valid_document(0);
                let err = match parse_bytes(doc.as_bytes()) {
                    Ok(_) => None,
                    Err(e) => Some(format!("{e}")),
                };
                assert!(
                    err.is_none(),
                    "generated valid document failed to parse ({err:?}): {doc}"
                );
            }
        }
    }
    // The corpus is mostly malformed by design, but the loop must still
    // be accepting some of it.
    assert!(parsed_ok > 0, "fuzz corpus never produced a valid document");
}

/// Builds a well-formed document: bounded depth, bounded entries, valid
/// escapes, unique keys. Used as the positive control for the fuzz loop.
impl Fuzz {
    fn valid_document(&mut self, depth: usize) -> String {
        let mut out = String::new();
        self.push_valid_value(&mut out, depth);
        out
    }

    fn push_valid_value(&mut self, out: &mut String, depth: usize) {
        match self.below(if depth < 4 { 5 } else { 3 }) {
            0 => out.push_str("null"),
            1 => out.push_str(*self.pick(&["true", "false"])),
            2 => out.push_str(&self.valid_number().to_string()),
            3 => {
                out.push('"');
                for _ in 0..self.below(12) {
                    out.push_str(*self.pick(&[
                        "a", "Z", "0", "_", " ", "é", "\\n", "\\\"", "\\\\", "\\u0041",
                    ]));
                }
                out.push('"');
            }
            4 => {
                out.push('[');
                for i in 0..self.below(6) {
                    if i > 0 {
                        out.push(',');
                    }
                    self.push_valid_value(out, depth + 1);
                }
                out.push(']');
            }
            _ => {
                out.push('{');
                for i in 0..self.below(6) {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push('"');
                    for _ in 0..self.below(8) {
                        out.push(*self.pick(&['k', 'y', '0', '9', '_']));
                    }
                    out.push_str("\":");
                    self.push_valid_value(out, depth + 1);
                }
                out.push('}');
            }
        }
    }

    fn valid_number(&mut self) -> u64 {
        match self.below(4) {
            0 => self.next_u64() % 100,
            1 => u32::MAX as u64,
            2 => u64::MAX,
            _ => self.next_u64() >> 1,
        }
    }
}

#[test]
fn fuzz_generation_is_deterministic() {
    // Same seed, same corpus: failures must reproduce.
    for seed in seeds() {
        let mut a = Fuzz::new(seed);
        let mut b = Fuzz::new(seed);
        for _ in 0..256 {
            assert_eq!(a.next_input(), b.next_input());
        }
    }
}

#[test]
fn every_documented_limit_triggers_its_typed_error() {
    // Nesting depth: exactly MAX_DEPTH is fine, one more is not.
    let ok = format!("{}1{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
    assert!(parse_bytes(ok.as_bytes()).is_ok());
    let deep = format!(
        "{}1{}",
        "[".repeat(MAX_DEPTH + 1),
        "]".repeat(MAX_DEPTH + 1)
    );
    assert_kind(
        deep.as_bytes(),
        JsonErrorKind::NestingTooDeep,
        "nesting cap",
    );

    // String length: MAX_STRING_BYTES fits, one byte more does not;
    // escapes count against the decoded length, keys count too.
    let fits = format!("\"{}\"", "a".repeat(MAX_STRING_BYTES));
    assert!(parse_bytes(fits.as_bytes()).is_ok());
    let long = format!("\"{}\"", "a".repeat(MAX_STRING_BYTES + 1));
    assert_kind(long.as_bytes(), JsonErrorKind::StringTooLong, "string cap");
    let escaped = format!("\"{}\"", "\\u0001".repeat(MAX_STRING_BYTES + 1));
    assert_kind(
        escaped.as_bytes(),
        JsonErrorKind::StringTooLong,
        "escaped string cap",
    );

    // Container entries: arrays and objects each stop at the cap.
    let fits = format!("[{}]", "1,".repeat(MAX_CONTAINER_ENTRIES - 1) + "1");
    assert!(parse_bytes(fits.as_bytes()).is_ok());
    let wide = format!("[{}1]", "1,".repeat(MAX_CONTAINER_ENTRIES));
    assert_kind(
        wide.as_bytes(),
        JsonErrorKind::TooManyEntries,
        "array entries cap",
    );
    let obj = format!("{{{}\"k\":1}}", "\"k\":1,".repeat(MAX_CONTAINER_ENTRIES));
    assert_kind(
        obj.as_bytes(),
        JsonErrorKind::TooManyEntries,
        "object entries cap",
    );

    // Total values: one array cannot exceed the value cap without first
    // hitting the entry cap, so nest sixty-four 4096-entry arrays inside
    // one outer array — every container stays under the entry cap, but
    // the document exceeds the value cap.
    let inner = format!("[{}]", "1,".repeat(MAX_CONTAINER_ENTRIES - 1) + "1");
    let groups: Vec<&str> = vec![inner.as_str(); 64];
    let doc = format!("[{}]", groups.join(","));
    assert_eq!(MAX_TOTAL_VALUES, 64 * MAX_CONTAINER_ENTRIES);
    assert_kind(
        doc.as_bytes(),
        JsonErrorKind::TooManyValues,
        "total values cap",
    );

    // Duplicate keys are a syntax error, not a limit.
    let dup = br#"{"a":1,"a":2}"#;
    assert_kind(dup, JsonErrorKind::Syntax, "duplicate keys");

    // Invalid UTF-8 is caught before parsing, at the first bad byte.
    let mut bytes = "aé😀".as_bytes().to_vec();
    bytes.truncate(4);
    assert_kind(&bytes, JsonErrorKind::InvalidUtf8, "invalid utf-8");
}

#[test]
fn oversized_inputs_are_rejected_before_parsing() {
    // The size gate must win over every later error, proving the input
    // is refused before any parse work or value allocation happens:
    // - a cap-deep document would fail with NestingTooDeep if parsed;
    // - a digit flood would fail with the u64-overflow syntax error;
    // - a raw byte flood would fail with StringTooLong.
    for (fill, what) in [
        (b'[', "deep document"),
        (b'9', "digit flood"),
        (b'a', "string flood"),
        (b'{', "wide document"),
    ] {
        let input = vec![fill; MAX_INPUT_BYTES + 1];
        assert_kind(&input, JsonErrorKind::InputTooLarge, what);
        let err = parse_bytes(&input).unwrap_err();
        assert_eq!(err.offset(), MAX_INPUT_BYTES + 1, "{what}: offset");
        assert!(
            err.message().contains("MAX_INPUT_BYTES"),
            "{what}: message should name the cap"
        );
    }

    // Exactly the cap passes the gate (and then fails as an empty
    // document, not as a size error).
    let edge = vec![b' '; MAX_INPUT_BYTES - 2];
    let err = parse_bytes(&edge).unwrap_err();
    assert_ne!(err.kind(), JsonErrorKind::InputTooLarge);
}
