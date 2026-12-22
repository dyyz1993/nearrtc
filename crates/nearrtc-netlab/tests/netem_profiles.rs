#![forbid(unsafe_code)]

//! Conformance test for the N00-N07 impairment table.
//!
//! The table lives in three places that must stay identical:
//!
//! 1. `docs/NETWORK_TEST_MATRIX.md` — the source of truth;
//! 2. `network-lab/scripts/lib.sh` — `nearrtc_profile_table()`, the table
//!    the tc netem scripts actually configure;
//! 3. [`nearrtc_netlab::PROFILES`] — the Rust-side rows (N00-N04).
//!
//! lib.sh's comment already asks for this file: it must parse the shell
//! table as text and compare it with the matrix document row by row, so
//! that drift fails CI instead of silently impairing the wrong network.

use std::fs;
use std::path::PathBuf;

const DOC_PATH: &str = "docs/NETWORK_TEST_MATRIX.md";
const LIB_PATH: &str = "network-lab/scripts/lib.sh";

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("workspace root resolves")
}

/// One row of the profile table, cells normalized to lib.sh's spelling.
#[derive(Debug, PartialEq, Eq)]
struct ProfileRow {
    id: String,
    rtt: String,
    jitter: String,
    loss: String,
    rate: String,
    purpose: String,
}

impl ProfileRow {
    #[allow(dead_code)] // kept as a debugging aid for fixture diffs
    fn cells(&self) -> [&str; 6] {
        [
            &self.id,
            &self.rtt,
            &self.jitter,
            &self.loss,
            &self.rate,
            &self.purpose,
        ]
    }
}

/// Normalize one matrix cell to lib.sh's unit-less spelling: drop the
/// ms/%/Mbps units and render the arrow as ASCII.
fn normalize_cell(cell: &str) -> String {
    let mut c = cell.trim().replace('\u{2192}', "->"); // → ->
    for unit in ["ms", "Mbps", "%"] {
        if let Some(stripped) = c.strip_suffix(unit) {
            c = stripped.to_string();
        }
    }
    // The doc spells the N06 loss cell "burst loss"; lib.sh abbreviates
    // the cell to "burst" (the Purpose column carries the full phrase).
    if c.eq_ignore_ascii_case("burst loss") {
        c = "burst".to_string();
    }
    c
}

fn row_from_cells(cells: &[&str]) -> ProfileRow {
    assert_eq!(cells.len(), 6, "expected 6 cells, got {cells:?}");
    fn trim(c: &str) -> &str {
        c.trim()
    }
    ProfileRow {
        id: trim(cells[0]).to_string(),
        rtt: normalize_cell(cells[1]),
        jitter: normalize_cell(cells[2]),
        loss: normalize_cell(cells[3]),
        rate: normalize_cell(cells[4]),
        purpose: trim(cells[5]).to_string(),
    }
}

/// Parse the markdown rows `| Nxx | ... |` out of the matrix document.
fn doc_rows(doc: &str) -> Vec<ProfileRow> {
    let mut rows = Vec::new();
    for line in doc.lines() {
        let line = line.trim();
        if !line.starts_with("| N0") {
            continue;
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').collect();
        rows.push(row_from_cells(&cells));
    }
    rows
}

/// Parse the heredoc table out of lib.sh (`nearrtc_profile_table`).
fn lib_rows(lib_sh: &str) -> Vec<ProfileRow> {
    const OPEN: &str = "cat <<'NEARRTC_PROFILE_TABLE'";
    const CLOSE: &str = "NEARRTC_PROFILE_TABLE";
    let start = lib_sh
        .find(OPEN)
        .unwrap_or_else(|| panic!("lib.sh no longer contains {OPEN:?}"));
    let rest = &lib_sh[start + OPEN.len()..];
    let end = rest
        .find(CLOSE)
        .unwrap_or_else(|| panic!("lib.sh heredoc is not closed by {CLOSE:?}"));
    let mut rows = Vec::new();
    for line in rest[..end].lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("ID|") {
            continue; // header handled separately below
        }
        let cells: Vec<&str> = line.split('|').collect();
        rows.push(row_from_cells(&cells));
    }
    rows
}

fn assert_tables_match(doc_rows: &[ProfileRow], lib_rows: &[ProfileRow], what: &str) {
    assert_eq!(
        doc_rows.len(),
        8,
        "{what}: expected N00-N07 (8 rows) in the matrix document"
    );
    assert_eq!(
        lib_rows.len(),
        8,
        "{what}: expected N00-N07 (8 rows) in the lib.sh table"
    );
    for (i, (d, l)) in doc_rows.iter().zip(lib_rows.iter()).enumerate() {
        let expected_id = format!("N0{i}");
        assert_eq!(d.id, expected_id, "{what}: doc row {i} id out of order");
        assert_eq!(l.id, expected_id, "{what}: lib.sh row {i} id out of order");
        assert_eq!(
            d, l,
            "{what}: row {expected_id} differs between docs/NETWORK_TEST_MATRIX.md and network-lab/scripts/lib.sh"
        );
    }
}

#[test]
fn lib_sh_table_matches_matrix_document() {
    let root = workspace_root();
    let read = |rel: &str| -> String {
        let path = root.join(rel);
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
    };
    let doc = read(DOC_PATH);
    let lib_sh = read(LIB_PATH);

    // Header columns must agree too (lib.sh names carry the units).
    let doc_header: Vec<String> = doc
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("| ID "))
        .next()
        .map(|l| {
            l.trim_matches('|')
                .split('|')
                .map(|c| c.trim().to_ascii_uppercase())
                .collect()
        })
        .expect("matrix document has an | ID | header row");
    assert_eq!(
        doc_header,
        ["ID", "RTT", "JITTER", "LOSS", "RATE", "PURPOSE"],
        "matrix document header columns changed — update lib.sh and this test"
    );
    assert!(
        lib_sh.contains("ID|RTT_MS|JITTER_MS|LOSS|RATE_MBPS|PURPOSE"),
        "lib.sh table header changed — update this test"
    );

    // The document's half-RTT rule is what netem-apply.sh implements.
    assert!(
        doc.contains("half the delay per direction"),
        "matrix document must keep stating that half the RTT is configured per direction"
    );

    let drows = doc_rows(&doc);
    let lrows = lib_rows(&lib_sh);
    assert_tables_match(&drows, &lrows, "profile table drift");
}

#[test]
fn rust_profiles_match_matrix_document() {
    let root = workspace_root();
    let doc_path = root.join(DOC_PATH);
    let doc = fs::read_to_string(&doc_path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", doc_path.display()));
    let rows = doc_rows(&doc);

    // PROFILES covers the five concrete rows; N05-N07 are symbolic.
    let numeric: Vec<&ProfileRow> = rows.iter().take(5).collect();
    assert_eq!(
        numeric.len(),
        nearrtc_netlab::PROFILES.len(),
        "PROFILES must cover exactly N00-N04 (the concrete matrix rows)"
    );

    for (row, profile) in numeric.iter().zip(nearrtc_netlab::PROFILES.iter()) {
        let id = profile.name.split('-').next().unwrap_or("");
        assert_eq!(
            id, row.id,
            "PROFILES entry {:?} is out of order or misnamed",
            profile.name
        );
        assert_eq!(
            profile.name,
            format!("{}-{}", row.id, row.purpose),
            "PROFILES name must be '<id>-<purpose>' as written in the matrix"
        );
        assert_eq!(
            profile.rtt_ms,
            row.rtt.parse::<u32>().unwrap_or_else(|_| panic!(
                "rtt {:?} of {} should be a plain number",
                row.rtt, row.id
            )),
            "{}: RTT differs between PROFILES and the matrix document",
            profile.name
        );
        assert_eq!(
            profile.jitter_ms,
            row.jitter.parse::<u32>().unwrap_or_else(|_| panic!(
                "jitter {:?} of {} should be a plain number",
                row.jitter, row.id
            )),
            "{}: jitter differs between PROFILES and the matrix document",
            profile.name
        );
        assert_eq!(
            profile.loss_percent,
            row.loss.parse::<f32>().unwrap_or_else(|_| panic!(
                "loss {:?} of {} should be a plain number",
                row.loss, row.id
            )),
            "{}: loss differs between PROFILES and the matrix document",
            profile.name
        );
        assert_eq!(
            profile.rate_mbps,
            row.rate.parse::<u32>().unwrap_or_else(|_| panic!(
                "rate {:?} of {} should be a plain number",
                row.rate, row.id
            )),
            "{}: rate differs between PROFILES and the matrix document",
            profile.name
        );
    }
}

#[test]
fn matrix_symbolic_rows_are_untouched_by_rust() {
    // N05/N06/N07 stay symbolic on the Rust side; netem-apply.sh and
    // verify-rtt.sh own their realisation (--phase legs, Gilbert-Elliot,
    // asymmetric halves). PROFILES must not pretend to model them.
    let root = workspace_root();
    let doc = fs::read_to_string(root.join(DOC_PATH)).expect("matrix document readable");
    let rows = doc_rows(&doc);
    for row in &rows[5..] {
        assert!(
            nearrtc_netlab::PROFILES
                .iter()
                .all(|p| !p.name.starts_with(&row.id)),
            "{} is symbolic in the matrix; PROFILES must not add a concrete row for it",
            row.id
        );
    }
}
