use std::path::{Path, PathBuf};
use std::time::Duration;

use notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{new_debouncer, DebounceEventResult, Debouncer, RecommendedCache};
use tauri::{AppHandle, Emitter};

type DebouncerType = Debouncer<RecommendedWatcher, RecommendedCache>;

#[derive(Default)]
pub struct WatcherSlot {
    debouncer: Option<DebouncerType>,
    watched_file: Option<PathBuf>,
}

impl WatcherSlot {
    /// Replaces any active watcher with one watching the parent directory of `file`.
    /// Editor save patterns (atomic write-and-rename) can orphan path-level watchers,
    /// so we watch the directory and filter events down to the file we care about.
    pub fn watch_file(&mut self, app: &AppHandle, label: &str, file: &Path) -> Result<(), String> {
        // Drop any existing watcher first; some platforms refuse to re-watch.
        self.debouncer.take();
        self.watched_file = None;

        let canonical = file
            .canonicalize()
            .map_err(|e| format!("canonicalize failed: {e}"))?;
        let parent = canonical
            .parent()
            .ok_or_else(|| "file has no parent directory".to_string())?
            .to_path_buf();

        let watched_file = canonical.clone();
        // Emit the path exactly as the frontend handed it to us, NOT the
        // canonical form: the frontend gates its re-render on
        // `payload === tab.path` (string identity), and tab paths are kept
        // un-canonicalized. Emitting the canonical path silently drops live
        // reload whenever a symlink sits in the ancestry (e.g. macOS
        // /tmp → /private/tmp, iCloud/synced or symlinked project folders).
        let payload = file.to_string_lossy().into_owned();
        let app_handle = app.clone();
        let target = label.to_string();

        let mut debouncer = new_debouncer(
            Duration::from_millis(200),
            None,
            move |result: DebounceEventResult| {
                let events = match result {
                    Ok(events) => events,
                    Err(_errors) => return,
                };
                let touches_target = events
                    .iter()
                    .flat_map(|ev| ev.paths.iter())
                    .any(|p| paths_match(p, &watched_file));
                if touches_target {
                    let _ = app_handle.emit_to(target.as_str(), "file-changed", payload.clone());
                }
            },
        )
        .map_err(|e| format!("watcher init failed: {e}"))?;

        debouncer
            .watch(&parent, RecursiveMode::NonRecursive)
            .map_err(|e| format!("watch failed: {e}"))?;

        self.debouncer = Some(debouncer);
        self.watched_file = Some(canonical);
        Ok(())
    }
}

#[derive(Default)]
pub struct TreeWatcherSlot {
    debouncer: Option<DebouncerType>,
}

impl TreeWatcherSlot {
    /// Replaces any active tree watcher with one watching each directory in
    /// `dirs` non-recursively. Any event under a watched directory emits a
    /// single `tree-changed`; the frontend re-reads and reconciles the affected
    /// listings. Watching is best-effort per directory — a vanished or
    /// unreadable directory is skipped rather than failing the whole call, so a
    /// folder deleted out from under us doesn't break refresh for the rest.
    pub fn watch_dirs(
        &mut self,
        app: &AppHandle,
        label: &str,
        dirs: Vec<PathBuf>,
    ) -> Result<(), String> {
        // Drop the old watcher first; some platforms refuse to re-watch.
        self.debouncer.take();
        if dirs.is_empty() {
            return Ok(());
        }

        let app_handle = app.clone();
        let target = label.to_string();
        let mut debouncer = new_debouncer(
            Duration::from_millis(200),
            None,
            move |result: DebounceEventResult| {
                if let Ok(events) = result {
                    if !events.is_empty() {
                        let _ = app_handle.emit_to(target.as_str(), "tree-changed", ());
                    }
                }
            },
        )
        .map_err(|e| format!("tree watcher init failed: {e}"))?;

        for dir in &dirs {
            let _ = debouncer.watch(dir, RecursiveMode::NonRecursive);
        }

        self.debouncer = Some(debouncer);
        Ok(())
    }
}

/// True when an event `path` refers to the watched file. `watched` is already
/// canonical (see `watch_file`), so only the event side is ever resolved.
fn paths_match(path: &Path, watched: &Path) -> bool {
    if path == watched {
        return true;
    }
    let (Some(name), Some(want)) = (path.file_name(), watched.file_name()) else {
        return false;
    };
    // The parent directory is watched, so in a busy folder most events are for
    // other files. Rule those out by name without touching the disk. Case is
    // ignored because macOS volumes usually are case-insensitive; non-ASCII
    // names still go to disk, since they may differ only in Unicode
    // normalization.
    if name.is_ascii() && want.is_ascii() && !name.eq_ignore_ascii_case(want) {
        return false;
    }
    match path.canonicalize() {
        Ok(canonical) => canonical == watched,
        Err(_) => name == want && path.parent() == watched.parent(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "mdviewer_watch_test_{tag}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    #[test]
    fn same_path_matches() {
        let p = Path::new("/nowhere/doc.md");
        assert!(paths_match(p, p));
    }

    #[test]
    fn another_file_in_the_directory_does_not_match() {
        assert!(!paths_match(
            Path::new("/nowhere/other.md"),
            Path::new("/nowhere/doc.md")
        ));
    }

    #[test]
    fn a_vanished_path_with_the_same_name_and_parent_matches() {
        let dir = temp_dir("vanished");
        let watched = dir.join("doc.md");
        assert!(paths_match(&dir.join("doc.md"), &watched));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_path_through_a_symlinked_directory_matches_its_target() {
        let dir = temp_dir("symlink");
        fs::create_dir(dir.join("real")).unwrap();
        fs::write(dir.join("real").join("doc.md"), "x").unwrap();
        std::os::unix::fs::symlink(dir.join("real"), dir.join("link")).unwrap();
        let watched = dir.join("real").join("doc.md");
        assert!(paths_match(&dir.join("link").join("doc.md"), &watched));
        assert!(!paths_match(&dir.join("link").join("nope.md"), &watched));
        fs::remove_dir_all(&dir).unwrap();
    }
}
