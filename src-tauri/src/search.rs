//! Folder content search engine.
//!
//! The walk and per-file scan live in [`search_in_folder_cancellable`]; the pure helpers
//! [`match_folded`], [`is_binary`], and [`is_word_char`] are split out
//! so they can be unit-tested without any filesystem (via the `match_line`
//! test wrapper, which folds the needle the way a real search does once). Semantics mirror
//! `ui/search.js::findMatches` so the in-document find bar and the folder
//! search behave identically on the same inputs.

use std::io::Read;
use std::path::Path;
use std::sync::Mutex;

use ignore::WalkState;

use serde::Serialize;

/// `Default` is "least filtering" (all bools false). The IPC layer always
/// supplies an explicit value for every field, and tests use `Default` to
/// get predictable behaviour regardless of any host's global gitignore. The
/// user-facing default of "respect .gitignore" is set in the frontend
/// (`ui/folder_search.js`), not here.
#[derive(Clone, Copy, Debug, Default)]
pub struct SearchOpts {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub respect_gitignore: bool,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct Match {
    pub path: String,
    /// 1-based line number, matching comrak `data-sourcepos`.
    pub line: u32,
    /// 1-based column number (start of the match within the line, in chars).
    pub column: u32,
    pub line_text: String,
    pub match_start: u32,
    pub match_end: u32,
}

#[derive(Serialize, Debug, Default)]
pub struct SearchResults {
    pub matches: Vec<Match>,
    pub truncated: bool,
    pub files_scanned: usize,
    pub files_skipped_binary: usize,
    pub files_skipped_too_large: usize,
    pub files_unreadable: usize,
    /// The walk stopped early because a newer search superseded this one.
    pub cancelled: bool,
}

/// Mirrors `isWordChar` in `ui/search.js`: Unicode letter, number, or
/// underscore.
pub fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// True if the sample looks binary. Sniffs the first 8 KB for a NUL byte —
/// the same heuristic GNU grep and git use.
pub fn is_binary(sample: &[u8]) -> bool {
    let window = if sample.len() > 8192 {
        &sample[..8192]
    } else {
        sample
    };
    window.contains(&0)
}

/// Find every occurrence of `query` in `line`. Returns `[start, end)` byte
/// offsets, in order, non-overlapping. Mirrors `findMatches` in
/// `ui/search.js`.
/// Test-facing wrapper: folds the needle and scans one line in a single call.
/// Production goes through [`prepare_needle`] once per search and then
/// [`match_line_prepared`] per line; this keeps the unit tests expressed in
/// terms of a raw query, so they still cover the folding step.
#[cfg(test)]
pub fn match_line(line: &str, query: &str, opts: SearchOpts) -> Vec<(usize, usize)> {
    match_line_prepared(line, &prepare_needle(query, opts), opts)
}

/// Case-fold `query` once per search rather than once per line. Folding it
/// inside `match_line` made it loop-invariant work repeated for every line of
/// every file, which is the bulk of what a case-insensitive scan costs.
fn prepare_needle(query: &str, opts: SearchOpts) -> String {
    if opts.case_sensitive {
        query.to_string()
    } else {
        query.to_lowercase()
    }
}

/// `match_line` with the needle already folded by [`prepare_needle`].
#[cfg(test)]
fn match_line_prepared(line: &str, needle: &str, opts: SearchOpts) -> Vec<(usize, usize)> {
    match_folded(line, &fold(line, opts), needle, opts)
}

/// The haystack a search compares against: `text` itself, or lowercased.
fn fold(text: &str, opts: SearchOpts) -> std::borrow::Cow<'_, str> {
    if opts.case_sensitive {
        std::borrow::Cow::Borrowed(text)
    } else {
        std::borrow::Cow::Owned(text.to_lowercase())
    }
}

/// Find `needle` in `hay` (= `fold(line)`) and return `[start, end)` byte
/// offsets into `line`, in order and non-overlapping.
fn match_folded(line: &str, hay: &str, needle: &str, opts: SearchOpts) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    // Lowercasing can change a character's byte length ('İ' → "i̇"), and then
    // hay offsets no longer index `line`. Equal lengths is the common case
    // (all of ASCII) and needs no mapping.
    let same_len = hay.len() == line.len();

    let mut out = Vec::new();
    let mut from = 0usize;
    let mut last_end = 0usize;
    let mut first = true;
    while let Some(i) = hay[from..].find(needle) {
        let start = from + i;
        let end = start + needle.len();
        let overlap = !first && start < last_end;
        let (ls, le) = if same_len {
            (start, end)
        } else {
            (
                line_offset(line, start, false),
                line_offset(line, end, true),
            )
        };
        let on_boundaries = line.is_char_boundary(ls) && line.is_char_boundary(le);
        if !overlap && on_boundaries && (!opts.whole_word || is_whole_word(line, ls, le)) {
            out.push((ls, le));
            last_end = end;
            first = false;
        }
        // Step over the whole first character of the match: `start + 1` lands
        // inside a multi-byte character and slicing there panics.
        from = start + hay[start..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

/// Map a byte offset in `line.to_lowercase()` back to `line`. An offset inside
/// the lowercased form of one character maps to that character's start, or
/// with `round_up` to its end, so a match covers whole characters.
fn line_offset(line: &str, folded: usize, round_up: bool) -> usize {
    let mut at = 0usize;
    for (byte, c) in line.char_indices() {
        let width: usize = c.to_lowercase().map(char::len_utf8).sum();
        if folded < at + width {
            return if round_up && folded > at {
                byte + c.len_utf8()
            } else {
                byte
            };
        }
        at += width;
    }
    line.len()
}

fn is_whole_word(text: &str, start: usize, end: usize) -> bool {
    let before = text[..start].chars().next_back();
    let after = text[end..].chars().next();
    let before_word = before.map(is_word_char).unwrap_or(false);
    let after_word = after.map(is_word_char).unwrap_or(false);
    !before_word && !after_word
}

const PER_FILE_MATCH_CAP: usize = 200;
const TOTAL_MATCH_CAP: usize = 5000;
const PER_FILE_SIZE_CAP: u64 = 10 * 1024 * 1024;
const BINARY_SNIFF_BYTES: usize = 8192;
const LINE_TEXT_MAX_CHARS: usize = 300;

/// Walk `root` recursively, scanning every text file for `query`. See module
/// docs and the design spec for limits / skip rules.
#[cfg(test)]
pub fn search_in_folder(
    root: &Path,
    query: &str,
    opts: SearchOpts,
) -> Result<SearchResults, String> {
    search_in_folder_cancellable(root, query, opts, &|| false)
}

/// [`search_in_folder`] that polls `is_cancelled` before each file and returns
/// the partial results as soon as it answers true. Typing in the search box
/// starts a new walk per keystroke; without this the superseded walks kept
/// reading the whole tree to completion, competing with the one that matters.
/// Matches come back sorted by path, then line, then column.
pub fn search_in_folder_cancellable(
    root: &Path,
    query: &str,
    opts: SearchOpts,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<SearchResults, String> {
    if !root.is_dir() {
        return Err(format!("not a directory: {}", root.display()));
    }

    let needle = prepare_needle(query, opts);

    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .standard_filters(false)
        .hidden(false)
        .follow_links(false)
        // `.hidden(false)` keeps dotfiles searchable on purpose (.github
        // workflows, .gitignore itself). That also opens `.git`, which is
        // git's object database, not the user's content: on this repo it was
        // 1497 of the 1806 files visited and contributed 12% of the hits, all
        // from COMMIT_EDITMSG / config / hooks samples. Excluded regardless of
        // `respect_gitignore` — that toggle is about ignored *user* files.
        .filter_entry(|e| e.file_name() != std::ffi::OsStr::new(".git"));
    if opts.respect_gitignore {
        builder
            .git_ignore(true)
            .git_exclude(true)
            .git_global(true)
            .ignore(true)
            .require_git(false)
            .parents(true);
    }

    // Reading files is the cost of a search: opening and reading each one is
    // syscall-bound, and a single thread ran no faster than `cat` over the
    // same tree. The parallel walker overlaps those reads across threads.
    let results = Mutex::new(SearchResults::default());
    builder.threads(0).build_parallel().run(|| {
        let results = &results;
        let needle = needle.as_str();
        Box::new(move |entry| {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => {
                    results.lock().unwrap().files_unreadable += 1;
                    return WalkState::Continue;
                }
            };
            if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                return WalkState::Continue;
            }
            if is_cancelled() {
                results.lock().unwrap().cancelled = true;
                return WalkState::Quit;
            }
            let outcome = scan_file(entry.path(), needle, opts);
            let mut r = results.lock().unwrap();
            if r.truncated {
                return WalkState::Quit;
            }
            match outcome {
                Scan::Unreadable => r.files_unreadable += 1,
                Scan::TooLarge => r.files_skipped_too_large += 1,
                Scan::Binary => r.files_skipped_binary += 1,
                Scan::Text(found) => {
                    r.files_scanned += 1;
                    let room = TOTAL_MATCH_CAP - r.matches.len();
                    if found.len() > room {
                        r.truncated = true;
                    }
                    r.matches.extend(found.into_iter().take(room));
                    if r.matches.len() >= TOTAL_MATCH_CAP {
                        r.truncated = true;
                        return WalkState::Quit;
                    }
                }
            }
            if r.cancelled {
                WalkState::Quit
            } else {
                WalkState::Continue
            }
        })
    });

    let mut results = results.into_inner().unwrap();
    // Threads finish files in no particular order; present them by path.
    results
        .matches
        .sort_by(|a, b| (&a.path, a.line, a.column).cmp(&(&b.path, b.line, b.column)));
    Ok(results)
}

/// What scanning one file produced.
enum Scan {
    Unreadable,
    TooLarge,
    Binary,
    /// A text file, with its matches (at most `PER_FILE_MATCH_CAP`).
    Text(Vec<Match>),
}

fn scan_file(path: &Path, needle: &str, opts: SearchOpts) -> Scan {
    let Ok(metadata) = std::fs::metadata(path) else {
        return Scan::Unreadable;
    };
    if metadata.len() > PER_FILE_SIZE_CAP {
        return Scan::TooLarge;
    }
    // Read only the sniff window first. A binary is then rejected having
    // touched 8 KB instead of its whole (up to 10 MB) length, which is the
    // difference between skipping a file and paying to load it.
    let Ok(mut file) = std::fs::File::open(path) else {
        return Scan::Unreadable;
    };
    let mut bytes = Vec::with_capacity(metadata.len().min(BINARY_SNIFF_BYTES as u64) as usize);
    if (&mut file)
        .take(BINARY_SNIFF_BYTES as u64)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return Scan::Unreadable;
    }
    if is_binary(&bytes) {
        return Scan::Binary;
    }
    if file.read_to_end(&mut bytes).is_err() {
        return Scan::Unreadable;
    }
    // Invalid UTF-8: treat as binary for this feature.
    let Ok(contents) = String::from_utf8(bytes) else {
        return Scan::Binary;
    };

    // Fold the whole file once and rule it out with one scan before splitting
    // it into lines. Lowercasing never adds or removes a '\n', so the folded
    // lines pair up with the original ones.
    let folded = fold(&contents, opts);
    if needle.is_empty() || !folded.contains(needle) {
        return Scan::Text(Vec::new());
    }

    let path_str = path.to_string_lossy().into_owned();
    let mut found = Vec::new();
    'lines: for (line_idx, (line, hay)) in contents.split('\n').zip(folded.split('\n')).enumerate()
    {
        for (start, end) in match_folded(line, hay, needle, opts) {
            let column = line[..start].chars().count() as u32 + 1;
            let (display, display_start, display_end) =
                truncate_around(line, start, end, LINE_TEXT_MAX_CHARS);
            found.push(Match {
                path: path_str.clone(),
                line: (line_idx as u32) + 1,
                column,
                line_text: display,
                match_start: display_start as u32,
                match_end: display_end as u32,
            });
            if found.len() >= PER_FILE_MATCH_CAP {
                break 'lines;
            }
        }
    }
    Scan::Text(found)
}

/// Centre an excerpt of `line` on `[start, end)` so the displayed substring is
/// no longer than `max` chars. Returns the excerpt and the adjusted match
/// offsets relative to that excerpt.
fn truncate_around(line: &str, start: usize, end: usize, max: usize) -> (String, usize, usize) {
    if line.chars().count() <= max {
        return (line.to_string(), start, end);
    }
    let char_indices: Vec<(usize, char)> = line.char_indices().collect();
    let start_char = char_indices
        .iter()
        .position(|(b, _)| *b >= start)
        .unwrap_or(char_indices.len());
    let end_char = char_indices
        .iter()
        .position(|(b, _)| *b >= end)
        .unwrap_or(char_indices.len());
    let match_len = end_char.saturating_sub(start_char);
    let context = max.saturating_sub(match_len) / 2;
    let win_start_char = start_char.saturating_sub(context);
    let win_end_char = (end_char + context).min(char_indices.len());
    let win_start_byte = char_indices
        .get(win_start_char)
        .map(|(b, _)| *b)
        .unwrap_or(line.len());
    let win_end_byte = char_indices
        .get(win_end_char)
        .map(|(b, _)| *b)
        .unwrap_or(line.len());
    let prefix = if win_start_char > 0 { "…" } else { "" };
    let suffix = if win_end_char < char_indices.len() {
        "…"
    } else {
        ""
    };
    let mut out = String::new();
    out.push_str(prefix);
    out.push_str(&line[win_start_byte..win_end_byte]);
    out.push_str(suffix);
    let new_start = prefix.len() + (start - win_start_byte);
    let new_end = prefix.len() + (end - win_start_byte);
    (out, new_start, new_end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(cs: bool, ww: bool) -> SearchOpts {
        SearchOpts {
            case_sensitive: cs,
            whole_word: ww,
            respect_gitignore: false,
        }
    }

    #[test]
    fn match_line_steps_over_multibyte_matches_without_panicking() {
        assert_eq!(
            match_line("éé é", "é", opts(true, false)),
            vec![(0, 2), (2, 4), (5, 7)]
        );
    }

    #[test]
    fn match_line_survives_lowercasing_that_changes_byte_length() {
        // 'İ' (2 bytes) lowercases to "i̇" (3 bytes), shifting every later
        // offset in the folded text. A match must never be reported at an
        // offset that would split a character of the original line.
        let line = "İİİ abc é";
        for (start, end) in match_line(line, "é", opts(false, false))
            .into_iter()
            .chain(match_line(line, "abc", opts(false, true)))
        {
            assert!(line.is_char_boundary(start) && line.is_char_boundary(end));
            assert!(end <= line.len());
        }
    }

    #[test]
    fn search_folds_case_across_lines_like_per_line_folding() {
        let dir = unique_temp_dir();
        fs::write(dir.join("g.md"), "ΟΔΟΣ\nΣΑΣ ΟΔΟΣ\nnothing\nodos ΟΔΟΣ\n").unwrap();

        let res = search_in_folder(&dir, "οδος", SearchOpts::default()).unwrap();
        let hits: Vec<(u32, u32)> = res.matches.iter().map(|m| (m.line, m.column)).collect();
        assert_eq!(hits, vec![(1, 1), (2, 5), (4, 6)]);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn match_line_returns_no_matches_for_empty_query() {
        assert!(match_line("hello", "", SearchOpts::default()).is_empty());
    }

    #[test]
    fn match_line_finds_multiple_occurrences_in_order() {
        assert_eq!(
            match_line("hello world hello", "hello", SearchOpts::default()),
            vec![(0, 5), (12, 17)],
        );
    }

    #[test]
    fn match_line_is_case_insensitive_by_default() {
        assert_eq!(
            match_line("Hello HELLO", "hello", SearchOpts::default()),
            vec![(0, 5), (6, 11)],
        );
    }

    #[test]
    fn match_line_respects_case_sensitive_option() {
        assert_eq!(
            match_line("Hello hello", "hello", opts(true, false)),
            vec![(6, 11)],
        );
    }

    #[test]
    fn match_line_whole_word_skips_substrings_inside_larger_words() {
        assert_eq!(
            match_line("cat category cat", "cat", opts(false, true)),
            vec![(0, 3), (13, 16)],
        );
    }

    #[test]
    fn match_line_whole_word_treats_punctuation_as_a_boundary() {
        assert_eq!(match_line("(cat)", "cat", opts(false, true)), vec![(1, 4)]);
    }

    #[test]
    fn match_line_whole_word_treats_underscore_as_part_of_the_word() {
        assert_eq!(
            match_line("cat_x cat", "cat", opts(false, true)),
            vec![(6, 9)],
        );
    }

    #[test]
    fn match_line_returns_non_overlapping_matches() {
        assert_eq!(
            match_line("aaaa", "aa", SearchOpts::default()),
            vec![(0, 2), (2, 4)],
        );
    }

    #[test]
    fn is_word_char_recognizes_letters_digits_and_underscore() {
        assert!(is_word_char('a'));
        assert!(is_word_char('7'));
        assert!(is_word_char('_'));
        assert!(is_word_char('é'));
        assert!(is_word_char('日'));
        assert!(!is_word_char(' '));
        assert!(!is_word_char('-'));
        assert!(!is_word_char('('));
    }

    #[test]
    fn is_binary_detects_nul_anywhere_in_window() {
        assert!(is_binary(b"\0"));
        let mut buf = vec![b'a'; 8000];
        buf.push(0);
        assert!(is_binary(&buf));
    }

    #[test]
    fn is_binary_ignores_nul_past_the_window() {
        let mut buf = vec![b'a'; 8192];
        buf.push(0);
        assert!(!is_binary(&buf));
    }

    #[test]
    fn is_binary_says_no_for_pure_text() {
        assert!(!is_binary(b"hello world"));
        assert!(!is_binary("café 日本語".as_bytes()));
    }

    use std::collections::HashSet;
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    fn unique_temp_dir() -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mdviewer_search_test_{}_{nanos}_{n}",
            std::process::id()
        ));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn search_finds_matches_across_nested_dirs() {
        let dir = unique_temp_dir();
        fs::write(dir.join("a.md"), "hello world\nfoo bar\nhello again\n").unwrap();
        fs::create_dir(dir.join("sub")).unwrap();
        fs::write(dir.join("sub").join("b.txt"), "no match here\n").unwrap();
        fs::write(dir.join("sub").join("c.md"), "second hello\n").unwrap();

        let res = search_in_folder(&dir, "hello", SearchOpts::default()).unwrap();

        let paths: HashSet<String> = res.matches.iter().map(|m| m.path.clone()).collect();
        assert!(paths.iter().any(|p| p.ends_with("a.md")));
        assert!(paths.iter().any(|p| p.ends_with("c.md")));
        assert!(!paths.iter().any(|p| p.ends_with("b.txt")));
        assert_eq!(res.matches.len(), 3);
        assert!(!res.truncated);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn search_returns_matches_sorted_by_path_then_line() {
        let dir = unique_temp_dir();
        for name in ["c.md", "a.md", "b.md"] {
            fs::write(dir.join(name), "x hit\nhit\n").unwrap();
        }
        fs::create_dir(dir.join("a")).unwrap();
        fs::write(dir.join("a").join("z.md"), "hit\n").unwrap();

        let res = search_in_folder(&dir, "hit", SearchOpts::default()).unwrap();
        let got: Vec<(String, u32)> = res
            .matches
            .iter()
            .map(|m| (m.path.clone(), m.line))
            .collect();
        let mut sorted = got.clone();
        sorted.sort();
        assert_eq!(got, sorted);
        assert_eq!(got.len(), 7);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancelled_search_stops_scanning() {
        let dir = unique_temp_dir();
        for i in 0..5 {
            fs::write(dir.join(format!("{i}.md")), "hello\n").unwrap();
        }

        let checks = std::sync::atomic::AtomicUsize::new(0);
        let res = search_in_folder_cancellable(&dir, "hello", SearchOpts::default(), &|| {
            checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 2
        })
        .unwrap();

        assert_eq!(res.files_scanned, 2);
        assert!(res.cancelled);

        let full = search_in_folder(&dir, "hello", SearchOpts::default()).unwrap();
        assert_eq!(full.files_scanned, 5);
        assert!(!full.cancelled);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn search_never_descends_into_dot_git() {
        // `.hidden(false)` keeps other dotfiles searchable, so `.git` has to be
        // excluded explicitly. Its text files (COMMIT_EDITMSG, config, hook
        // samples) otherwise dominate both the file count and the results.
        let dir = unique_temp_dir();
        fs::write(dir.join("notes.md"), "findme in real content\n").unwrap();
        fs::create_dir(dir.join(".git")).unwrap();
        fs::write(
            dir.join(".git").join("COMMIT_EDITMSG"),
            "findme in a commit message\n",
        )
        .unwrap();
        fs::create_dir(dir.join(".git").join("hooks")).unwrap();
        fs::write(
            dir.join(".git").join("hooks").join("pre-commit.sample"),
            "findme\n",
        )
        .unwrap();
        // A sibling dotfile proves we excluded `.git` specifically, not dotfiles.
        fs::create_dir(dir.join(".github")).unwrap();
        fs::write(dir.join(".github").join("ci.yml"), "findme in ci\n").unwrap();

        let res = search_in_folder(&dir, "findme", SearchOpts::default()).unwrap();

        let paths: HashSet<String> = res.matches.iter().map(|m| m.path.clone()).collect();
        assert!(paths.iter().any(|p| p.ends_with("notes.md")));
        assert!(
            paths.iter().any(|p| p.ends_with("ci.yml")),
            "dotfiles stay searchable"
        );
        assert!(
            !paths.iter().any(|p| p.contains("/.git/")),
            "nothing under .git may be searched, got: {paths:?}"
        );
        assert_eq!(res.matches.len(), 2);
        assert_eq!(res.files_scanned, 2);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn search_returns_one_based_line_and_column() {
        let dir = unique_temp_dir();
        fs::write(dir.join("x.md"), "alpha\nbeta\ngamma needle here\n").unwrap();

        let res = search_in_folder(&dir, "needle", SearchOpts::default()).unwrap();

        assert_eq!(res.matches.len(), 1);
        let m = &res.matches[0];
        assert_eq!(m.line, 3);
        assert_eq!(m.column, 7);
        assert_eq!(m.line_text, "gamma needle here");
        assert_eq!(m.match_start, 6);
        assert_eq!(m.match_end, 12);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn search_skips_binary_files() {
        let dir = unique_temp_dir();
        fs::write(dir.join("text.md"), "needle in text\n").unwrap();
        let mut blob = b"needle in binary\n".to_vec();
        blob.push(0);
        fs::write(dir.join("blob.bin"), &blob).unwrap();

        let res = search_in_folder(&dir, "needle", SearchOpts::default()).unwrap();

        assert_eq!(res.matches.len(), 1);
        assert!(res.matches[0].path.ends_with("text.md"));
        assert_eq!(res.files_skipped_binary, 1);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn search_skips_files_larger_than_10mb() {
        let dir = unique_temp_dir();
        let mut big = String::with_capacity(11 * 1024 * 1024);
        big.push_str("needle\n");
        while big.len() < 10 * 1024 * 1024 + 1 {
            big.push_str("padding line\n");
        }
        fs::write(dir.join("big.md"), &big).unwrap();
        fs::write(dir.join("small.md"), "needle\n").unwrap();

        let res = search_in_folder(&dir, "needle", SearchOpts::default()).unwrap();

        assert_eq!(res.matches.len(), 1);
        assert!(res.matches[0].path.ends_with("small.md"));
        assert_eq!(res.files_skipped_too_large, 1);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn search_enforces_per_file_cap() {
        let dir = unique_temp_dir();
        let mut s = String::new();
        for _ in 0..250 {
            s.push_str("needle\n");
        }
        fs::write(dir.join("many.md"), &s).unwrap();

        let res = search_in_folder(&dir, "needle", SearchOpts::default()).unwrap();

        assert_eq!(res.matches.len(), 200);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn search_enforces_total_cap_and_sets_truncated() {
        let dir = unique_temp_dir();
        for i in 0..30 {
            let mut s = String::new();
            for _ in 0..200 {
                s.push_str("needle\n");
            }
            fs::write(dir.join(format!("f{i:02}.md")), &s).unwrap();
        }

        let res = search_in_folder(&dir, "needle", SearchOpts::default()).unwrap();

        assert_eq!(res.matches.len(), 5000);
        assert!(res.truncated);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn search_returns_err_on_non_directory_root() {
        let dir = unique_temp_dir();
        let file = dir.join("a.md");
        fs::write(&file, "x").unwrap();
        assert!(search_in_folder(&file, "x", SearchOpts::default()).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    fn gitignore_opts() -> SearchOpts {
        SearchOpts {
            respect_gitignore: true,
            ..SearchOpts::default()
        }
    }

    #[test]
    fn search_respects_gitignore_when_enabled() {
        let dir = unique_temp_dir();
        fs::write(dir.join(".gitignore"), "ignored.md\nbuild/\n").unwrap();
        fs::write(dir.join("kept.md"), "needle here\n").unwrap();
        fs::write(dir.join("ignored.md"), "needle in ignored\n").unwrap();
        fs::create_dir(dir.join("build")).unwrap();
        fs::write(dir.join("build").join("artifact.md"), "needle in build\n").unwrap();

        let res = search_in_folder(&dir, "needle", gitignore_opts()).unwrap();

        let paths: HashSet<String> = res.matches.iter().map(|m| m.path.clone()).collect();
        assert!(paths.iter().any(|p| p.ends_with("kept.md")));
        assert!(
            !paths.iter().any(|p| p.ends_with("ignored.md")),
            "ignored.md should be skipped: {paths:?}"
        );
        assert!(
            !paths.iter().any(|p| p.contains("build/")),
            "build/ should be skipped: {paths:?}"
        );

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn search_includes_gitignored_files_when_option_off() {
        let dir = unique_temp_dir();
        fs::write(dir.join(".gitignore"), "ignored.md\n").unwrap();
        fs::write(dir.join("kept.md"), "needle here\n").unwrap();
        fs::write(dir.join("ignored.md"), "needle in ignored\n").unwrap();

        let res = search_in_folder(&dir, "needle", SearchOpts::default()).unwrap();

        let paths: HashSet<String> = res.matches.iter().map(|m| m.path.clone()).collect();
        assert!(paths.iter().any(|p| p.ends_with("kept.md")));
        assert!(
            paths.iter().any(|p| p.ends_with("ignored.md")),
            "ignored.md should be searched when respect_gitignore=false: {paths:?}"
        );

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn search_with_gitignore_finds_hidden_dotfiles() {
        // The ignore crate's `hidden` filter is OFF in our config; dotfiles
        // that aren't in .gitignore should still be searched.
        let dir = unique_temp_dir();
        fs::write(dir.join(".gitignore"), "build/\n").unwrap();
        fs::write(dir.join(".env"), "API_KEY=needle\n").unwrap();
        fs::write(dir.join("kept.md"), "needle here\n").unwrap();

        let res = search_in_folder(&dir, "needle", gitignore_opts()).unwrap();

        let paths: HashSet<String> = res.matches.iter().map(|m| m.path.clone()).collect();
        assert!(paths.iter().any(|p| p.ends_with(".env")));
        assert!(paths.iter().any(|p| p.ends_with("kept.md")));

        fs::remove_dir_all(&dir).unwrap();
    }
}
