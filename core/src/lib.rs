//! Offline ranking/search logic for Beth's file + content index.
//!
//! This is a line-for-line behavioural port of the owner's `search.py`:
//! two JSONL indexes (`beth-file-index.jsonl`, `beth-content-index.jsonl`)
//! are loaded, filtered by extension/age, and scored so that a filename
//! match outranks a path match which outranks a body match; ties break by
//! most-recently-modified first. No network access, no LLM calls.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{Duration, NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};

pub const FILE_INDEX_NAME: &str = "beth-file-index.jsonl";
pub const CONTENT_INDEX_NAME: &str = "beth-content-index.jsonl";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileRow {
    pub path: String,
    pub name: String,
    pub extension: String,
    pub size_bytes: u64,
    pub modified: String,
    #[serde(default)]
    pub created: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContentRow {
    pub path: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub extension: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub modified: String,
    #[serde(default)]
    pub text: String,
}

/// Mirrors `where = {3: "name", 2: "path", 1: "content"}` in search.py.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchKind {
    Content = 1,
    Path = 2,
    Name = 3,
    Recent = 0,
}

impl MatchKind {
    pub fn label(self) -> &'static str {
        match self {
            MatchKind::Name => "name",
            MatchKind::Path => "path",
            MatchKind::Content => "content",
            MatchKind::Recent => "recent",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub terms: Vec<String>,
    pub extensions: HashSet<String>,
    pub days: Option<i64>,
    pub use_content: bool,
    pub recent: bool,
    pub limit: usize,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            terms: Vec::new(),
            extensions: HashSet::new(),
            days: None,
            use_content: false,
            recent: false,
            limit: 20,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Hit {
    pub score: MatchKind,
    pub modified: NaiveDateTime,
    pub row: FileRow,
    pub excerpt: String,
}

/// Parse an `path.stat()`-derived ISO timestamp the way search.py's
/// `parse_dt` does: fall back to the minimum representable datetime
/// (so unparsable/missing timestamps sort last) rather than erroring.
pub fn parse_dt(value: &str) -> NaiveDateTime {
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S"] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(value, fmt) {
            return dt;
        }
    }
    datetime_min()
}

pub fn datetime_min() -> NaiveDateTime {
    NaiveDate::from_ymd_opt(1, 1, 1)
        .expect("valid date")
        .and_hms_opt(0, 0, 0)
        .expect("valid time")
}

/// `human_size` from search.py: B with no decimals, KB/MB/GB with one.
pub fn human_size(bytes: u64) -> String {
    let mut n = bytes as f64;
    for unit in ["B", "KB", "MB"] {
        if n < 1024.0 {
            return if unit == "B" {
                format!("{:.0}{}", n, unit)
            } else {
                format!("{:.1}{}", n, unit)
            };
        }
        n /= 1024.0;
    }
    format!("{:.1}GB", n)
}

/// `folder` display from search.py: parent dir with the home prefix
/// collapsed to `~`.
///
/// Deliberately parses `path` as a string (splitting on either `/` or `\`)
/// rather than via `std::path::Path`: the indexes are produced on Windows
/// and store backslash paths, but this crate's tests (and CI) also run on
/// Linux/macOS, where `Path` treats a whole backslash path as one opaque
/// component and `parent()` degenerates to "".
pub fn display_folder(path: &str, home: &Path) -> String {
    let parent = match path.rfind(['/', '\\']) {
        Some(idx) => &path[..idx],
        None => "",
    };
    let home_s = home.to_string_lossy();
    if !home_s.is_empty() && parent.starts_with(home_s.as_ref()) {
        format!("~{}", &parent[home_s.len()..])
    } else {
        parent.to_string()
    }
}

fn normalize_extensions(raw: &str) -> HashSet<String> {
    raw.split(',')
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty())
        .map(|e| {
            if e.starts_with('.') {
                e
            } else {
                format!(".{e}")
            }
        })
        .collect()
}

/// Parse a comma-separated extension list the way `--ext` is parsed in
/// search.py, exposed for the GUI layer.
pub fn parse_ext_filter(raw: &str) -> HashSet<String> {
    normalize_extensions(raw)
}

/// Split a raw query string into lowercase terms (whitespace-separated),
/// matching how argv terms arrive in search.py.
pub fn parse_terms(raw: &str) -> Vec<String> {
    raw.split_whitespace().map(|t| t.to_lowercase()).collect()
}

/// Build a excerpt the way search.py does for a content (score==1) hit:
/// `(... if start else "") + full[start:pos+170].strip() + "..."`.
/// Operates on chars (not bytes) so multi-byte UTF-8 text never panics;
/// this is the one deliberate deviation from the byte-indexed Python.
fn build_excerpt(full_text: &str, body_lower: &str, term: &str) -> String {
    let chars: Vec<char> = full_text.chars().collect();
    let lower_chars: Vec<char> = body_lower.chars().collect();
    let term_chars: Vec<char> = term.chars().collect();
    if term_chars.is_empty() {
        return String::new();
    }
    let pos = lower_chars
        .windows(term_chars.len())
        .position(|w| w == term_chars.as_slice());
    let Some(pos) = pos else {
        return String::new();
    };
    let start = pos.saturating_sub(70);
    let end = (pos + 170).min(chars.len());
    let slice: String = chars[start..end].iter().collect();
    let prefix = if start > 0 { "..." } else { "" };
    format!("{}{}...", prefix, slice.trim())
}

/// Core ranking pass: port of the scoring/filtering loop in search.py's
/// `main()`. `content_by_path` should map `FileRow.path` to extracted text
/// (lowercased lookups are done internally).
pub fn search(
    files: &[FileRow],
    content_by_path: &HashMap<String, String>,
    opts: &SearchOptions,
) -> Vec<Hit> {
    let cutoff = opts
        .days
        .map(|d| chrono::Local::now().naive_local() - Duration::days(d));

    let mut hits: Vec<Hit> = Vec::new();

    for row in files {
        if !opts.extensions.is_empty() && !opts.extensions.contains(&row.extension) {
            continue;
        }
        let mtime = parse_dt(&row.modified);
        if let Some(cutoff) = cutoff {
            if mtime < cutoff {
                continue;
            }
        }

        if opts.recent {
            hits.push(Hit {
                score: MatchKind::Recent,
                modified: mtime,
                row: row.clone(),
                excerpt: String::new(),
            });
            continue;
        }

        let name_l = row.name.to_lowercase();
        let path_l = row.path.to_lowercase();
        let body_owned;
        let body: &str = if opts.use_content {
            body_owned = content_by_path
                .get(&row.path)
                .map(|t| t.to_lowercase())
                .unwrap_or_default();
            &body_owned
        } else {
            ""
        };

        let score = if !opts.terms.is_empty()
            && opts.terms.iter().all(|t| name_l.contains(t.as_str()))
        {
            MatchKind::Name
        } else if !opts.terms.is_empty() && opts.terms.iter().all(|t| path_l.contains(t.as_str())) {
            MatchKind::Path
        } else if !body.is_empty()
            && !opts.terms.is_empty()
            && opts.terms.iter().all(|t| body.contains(t.as_str()))
        {
            MatchKind::Content
        } else {
            continue;
        };

        let excerpt = if score == MatchKind::Content {
            let full = content_by_path
                .get(&row.path)
                .map(String::as_str)
                .unwrap_or("");
            build_excerpt(full, body, &opts.terms[0])
        } else {
            String::new()
        };

        hits.push(Hit {
            score,
            modified: mtime,
            row: row.clone(),
            excerpt,
        });
    }

    hits.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.modified.cmp(&a.modified))
    });

    if hits.len() > opts.limit {
        hits.truncate(opts.limit);
    }
    hits
}

fn load_jsonl_lines(path: &Path) -> std::io::Result<Vec<String>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content = std::fs::read_to_string(path)?;
    Ok(content.lines().map(|l| l.to_string()).collect())
}

/// Load `beth-file-index.jsonl`-shaped rows, skipping any line that fails
/// to parse (mirrors `load()`'s `except json.JSONDecodeError: continue`).
pub fn load_file_index(path: &Path) -> std::io::Result<Vec<FileRow>> {
    let lines = load_jsonl_lines(path)?;
    Ok(lines
        .iter()
        .filter_map(|l| serde_json::from_str::<FileRow>(l).ok())
        .collect())
}

/// Load `beth-content-index.jsonl`-shaped rows, same skip-on-error policy.
pub fn load_content_index(path: &Path) -> std::io::Result<Vec<ContentRow>> {
    let lines = load_jsonl_lines(path)?;
    Ok(lines
        .iter()
        .filter_map(|l| serde_json::from_str::<ContentRow>(l).ok())
        .collect())
}

pub fn content_map(rows: &[ContentRow]) -> HashMap<String, String> {
    rows.iter()
        .map(|r| (r.path.clone(), r.text.clone()))
        .collect()
}

/// Resolve the owner's home directory the way search.py does
/// (`USERPROFILE` on Windows, falling back to the platform home).
pub fn user_home() -> PathBuf {
    if let Ok(p) = std::env::var("USERPROFILE") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    dirs_home().unwrap_or_else(|| PathBuf::from("."))
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var("HOME").ok().map(PathBuf::from)
}

pub fn default_index_paths() -> (PathBuf, PathBuf) {
    let home = user_home();
    (home.join(FILE_INDEX_NAME), home.join(CONTENT_INDEX_NAME))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn row(path: &str, name: &str, ext: &str, modified: &str) -> FileRow {
        FileRow {
            path: path.to_string(),
            name: name.to_string(),
            extension: ext.to_string(),
            size_bytes: 1234,
            modified: modified.to_string(),
            created: modified.to_string(),
        }
    }

    #[test]
    fn name_match_outranks_path_and_content() {
        let files = vec![
            row(
                r"C:\Users\beth\Docs\invoice_march.pdf",
                "invoice_march.pdf",
                ".pdf",
                "2026-03-01T10:00:00",
            ),
            row(
                r"C:\Users\beth\invoice\report.pdf",
                "report.pdf",
                ".pdf",
                "2026-03-02T10:00:00",
            ),
            row(
                r"C:\Users\beth\Docs\random.txt",
                "random.txt",
                ".txt",
                "2026-03-03T10:00:00",
            ),
        ];
        let mut content = HashMap::new();
        content.insert(
            r"C:\Users\beth\Docs\random.txt".to_string(),
            "this file mentions an invoice somewhere in the body".to_string(),
        );

        let opts = SearchOptions {
            terms: vec!["invoice".to_string()],
            use_content: true,
            ..Default::default()
        };
        let hits = search(&files, &content, &opts);
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].row.name, "invoice_march.pdf");
        assert_eq!(hits[0].score, MatchKind::Name);
        assert_eq!(hits[1].row.name, "report.pdf");
        assert_eq!(hits[1].score, MatchKind::Path);
        assert_eq!(hits[2].row.name, "random.txt");
        assert_eq!(hits[2].score, MatchKind::Content);
        assert!(hits[2].excerpt.contains("invoice"));
    }

    #[test]
    fn content_search_requires_flag() {
        let files = vec![row(
            r"C:\x\random.txt",
            "random.txt",
            ".txt",
            "2026-01-01T00:00:00",
        )];
        let mut content = HashMap::new();
        content.insert(
            r"C:\x\random.txt".to_string(),
            "contains needle word".to_string(),
        );

        let opts = SearchOptions {
            terms: vec!["needle".to_string()],
            use_content: false,
            ..Default::default()
        };
        assert!(search(&files, &content, &opts).is_empty());

        let opts_with_content = SearchOptions {
            use_content: true,
            ..opts
        };
        assert_eq!(search(&files, &content, &opts_with_content).len(), 1);
    }

    #[test]
    fn all_terms_required() {
        let files = vec![row(
            r"C:\x\alpha_beta.txt",
            "alpha_beta.txt",
            ".txt",
            "2026-01-01T00:00:00",
        )];
        let content = HashMap::new();
        let opts = SearchOptions {
            terms: vec!["alpha".to_string(), "gamma".to_string()],
            ..Default::default()
        };
        assert!(search(&files, &content, &opts).is_empty());

        let opts2 = SearchOptions {
            terms: vec!["alpha".to_string(), "beta".to_string()],
            ..Default::default()
        };
        assert_eq!(search(&files, &content, &opts2).len(), 1);
    }

    #[test]
    fn extension_filter_applies() {
        let files = vec![
            row(
                r"C:\x\report.pdf",
                "report.pdf",
                ".pdf",
                "2026-01-01T00:00:00",
            ),
            row(
                r"C:\x\report.docx",
                "report.docx",
                ".docx",
                "2026-01-01T00:00:00",
            ),
        ];
        let content = HashMap::new();
        let opts = SearchOptions {
            terms: vec!["report".to_string()],
            extensions: parse_ext_filter(".pdf"),
            ..Default::default()
        };
        let hits = search(&files, &content, &opts);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].row.extension, ".pdf");
    }

    #[test]
    fn days_cutoff_excludes_old_files() {
        let old = chrono::Local::now().naive_local() - Duration::days(400);
        let fresh = chrono::Local::now().naive_local() - Duration::days(1);
        let files = vec![
            row(
                r"C:\x\old_report.txt",
                "old_report.txt",
                ".txt",
                &old.format("%Y-%m-%dT%H:%M:%S").to_string(),
            ),
            row(
                r"C:\x\new_report.txt",
                "new_report.txt",
                ".txt",
                &fresh.format("%Y-%m-%dT%H:%M:%S").to_string(),
            ),
        ];
        let content = HashMap::new();
        let opts = SearchOptions {
            terms: vec!["report".to_string()],
            days: Some(30),
            ..Default::default()
        };
        let hits = search(&files, &content, &opts);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].row.name, "new_report.txt");
    }

    #[test]
    fn recent_mode_ignores_terms_and_sorts_by_mtime_desc() {
        let files = vec![
            row(r"C:\x\a.txt", "a.txt", ".txt", "2026-01-01T00:00:00"),
            row(r"C:\x\b.txt", "b.txt", ".txt", "2026-06-01T00:00:00"),
        ];
        let content = HashMap::new();
        let opts = SearchOptions {
            recent: true,
            ..Default::default()
        };
        let hits = search(&files, &content, &opts);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].row.name, "b.txt");
        assert_eq!(hits[1].row.name, "a.txt");
    }

    #[test]
    fn limit_truncates_results() {
        let files: Vec<FileRow> = (0..5)
            .map(|i| {
                row(
                    &format!(r"C:\x\report{i}.txt"),
                    &format!("report{i}.txt"),
                    ".txt",
                    "2026-01-01T00:00:00",
                )
            })
            .collect();
        let content = HashMap::new();
        let opts = SearchOptions {
            terms: vec!["report".to_string()],
            limit: 2,
            ..Default::default()
        };
        assert_eq!(search(&files, &content, &opts).len(), 2);
    }

    #[test]
    fn unparsable_jsonl_lines_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_INDEX_NAME);
        std::fs::write(
            &path,
            "{\"path\":\"C:\\\\x\\\\a.txt\",\"name\":\"a.txt\",\"extension\":\".txt\",\"size_bytes\":1,\"modified\":\"2026-01-01T00:00:00\"}\nnot json\n",
        )
        .unwrap();
        let rows = load_file_index(&path).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "a.txt");
    }

    #[test]
    fn missing_index_file_loads_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("does-not-exist.jsonl");
        assert!(load_file_index(&path).unwrap().is_empty());
    }

    #[test]
    fn human_size_matches_python_formatting() {
        assert_eq!(human_size(0), "0B");
        assert_eq!(human_size(512), "512B");
        assert_eq!(human_size(2048), "2.0KB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0MB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.0GB");
    }

    #[test]
    fn display_folder_collapses_home() {
        let home = Path::new(r"C:\Users\beth");
        assert_eq!(display_folder(r"C:\Users\beth\Docs\a.txt", home), r"~\Docs");
    }

    #[test]
    fn excerpt_is_built_around_first_term_hit() {
        let full = "intro text ".to_string()
            + &"x".repeat(80)
            + " the needle is here "
            + &"y".repeat(80)
            + " outro";
        let lower = full.to_lowercase();
        let excerpt = build_excerpt(&full, &lower, "needle");
        assert!(excerpt.contains("needle"));
        assert!(excerpt.starts_with("..."));
        assert!(excerpt.ends_with("..."));
    }
}
