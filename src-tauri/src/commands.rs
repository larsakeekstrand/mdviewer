use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use crate::{fs_ops, git, markdown, model, recent, search, tasklist, tree, AppState};

/// Updater manifest endpoints. `STABLE_UPDATE_URL` mirrors the endpoint baked
/// into `tauri.conf.json`; `BETA_UPDATE_URL` is the rolling pre-release channel.
/// If you change either, update `tauri.conf.json` / the release workflow to match.
const STABLE_UPDATE_URL: &str =
    "https://github.com/larsakeekstrand/mdviewer/releases/latest/download/latest.json";
const BETA_UPDATE_URL: &str =
    "https://github.com/larsakeekstrand/mdviewer/releases/download/beta/latest.json";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateMeta {
    rid: tauri::ResourceId,
    version: String,
    current_version: String,
    body: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preferences {
    pub channel: recent::UpdateChannel,
    pub version: String,
}

#[derive(Serialize)]
pub struct InitialState {
    pub tree_root: String,
    pub initial_file: Option<String>,
    pub restore_tabs: Vec<String>,
    pub active_tab: Option<usize>,
}

fn pick_initial_root(
    explicit: Option<&Path>,
    last: Option<PathBuf>,
    cwd: PathBuf,
    is_dir: impl Fn(&Path) -> bool,
) -> (PathBuf, bool) {
    if let Some(p) = explicit {
        return (p.to_path_buf(), true);
    }
    match last.filter(|p| is_dir(p)) {
        Some(p) => (p, false),
        None => (cwd, false),
    }
}

/// The root the first window opens on: explicit argv → last_folder (if still a
/// directory) → cwd. Only an explicit root is persisted; the bare cwd never is.
pub fn resolve_initial_root(app: &AppHandle, explicit: Option<&Path>) -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let (root, persist) = pick_initial_root(explicit, recent::load_last(app), cwd, |p| p.is_dir());
    if persist {
        recent::save_last(app, &root);
    }
    root
}

/// Whether an update-check claim made at `now` wins, given the last winning
/// claim at `last` (0 = never). A clock that went backwards also wins, so a
/// wall-clock change can't suppress checks until it catches up.
fn should_claim(now: u64, last: u64, min_gap: u64) -> bool {
    last == 0 || now < last || now - last >= min_gap
}

const UPDATE_CLAIM_GAP_SECS: u64 = 50 * 60;

/// Every window runs the silent startup/hourly update check; exactly one per
/// interval wins this claim and actually checks, so there is one banner and
/// one install at a time.
#[tauri::command]
pub fn claim_update_check(state: State<'_, AppState>) -> bool {
    use std::sync::atomic::Ordering;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1)
        .max(1);
    let last = state.last_update_claim.load(Ordering::SeqCst);
    should_claim(now, last, UPDATE_CLAIM_GAP_SECS)
        && state
            .last_update_claim
            .compare_exchange(last, now, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
}

fn window_root(
    state: &State<'_, AppState>,
    window: &tauri::WebviewWindow,
) -> Result<PathBuf, String> {
    state
        .windows
        .lock()
        .map_err(|_| "window registry poisoned".to_string())?
        .root(window.label())
}

/// Root for a helper window's caller: the project window itself if `caller`
/// is one, else the owner recorded when the helper window was opened.
fn owner_root(reg: &crate::windows::Registry, caller: &str) -> Result<PathBuf, String> {
    let label = reg.project_label_for(caller)?;
    reg.root(&label)
}

/// The project window label a helper window (or project window) acts for.
#[tauri::command]
pub fn helper_owner(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<String, String> {
    state
        .windows
        .lock()
        .map_err(|_| "window registry poisoned".to_string())?
        .project_label_for(window.label())
}

#[tauri::command]
pub fn get_initial_state(
    window: tauri::WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<InitialState, String> {
    let tree_root = window_root(&state, &window)?;
    let initial_file = if window.label() == "main" {
        state.initial_file.lock().unwrap().clone()
    } else {
        None
    };
    let (saved_tabs, saved_active) = recent::load_session(&app, &tree_root);
    let (tabs, active_tab) = recent::restore_session(saved_tabs, saved_active, |p| p.is_file());
    Ok(InitialState {
        tree_root: tree_root.to_string_lossy().into_owned(),
        initial_file: initial_file.map(|p| p.to_string_lossy().into_owned()),
        restore_tabs: tabs
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        active_tab,
    })
}

/// Run blocking work (disk, subprocesses, rendering) on the blocking pool.
///
/// A non-`async` Tauri command runs on the main thread, where it freezes every
/// window until it returns. The commands whose cost grows with the project
/// (git status, folder search, rendering a large file) go through here so the
/// UI keeps painting and responding while they run.
async fn blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| format!("background task failed: {e}"))?
}

#[tauri::command]
pub async fn list_dir(path: String) -> Result<Vec<tree::TreeEntry>, String> {
    blocking(move || tree::list_directory(Path::new(&path))).await
}

#[tauri::command]
pub async fn git_status(path: String) -> Result<git::GitStatusReport, String> {
    blocking(move || git::status(Path::new(&path))).await
}

/// Sets the directories whose listings the sidebar is currently showing (the
/// tree root plus every expanded folder) so changes made by other apps appear
/// live. The frontend re-sends the set whenever the visible folders change.
#[tauri::command]
pub fn watch_tree(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    dirs: Vec<String>,
) -> Result<(), String> {
    let paths: Vec<PathBuf> = dirs.into_iter().map(PathBuf::from).collect();
    let mut reg = state
        .windows
        .lock()
        .map_err(|_| "window registry poisoned".to_string())?;
    let w = reg
        .get_mut(window.label())
        .ok_or_else(|| crate::windows::NO_PROJECT_WINDOW.to_string())?;
    w.tree_watcher.watch_dirs(&app, window.label(), paths)
}

#[derive(Serialize)]
pub struct RenderedFile {
    /// `None` means "your cached HTML is still current": the caller supplied a
    /// `stamp` that matches the file on disk, so nothing was rendered.
    pub html: Option<String>,
    pub path: String,
    pub raw: bool,
    /// Identity of the version this result describes, to be handed back on the
    /// next render of the same file. `None` when it can't be trusted as a cache
    /// key (unreadable metadata, or the file changed while we were reading it),
    /// which tells the caller not to cache this render.
    pub stamp: Option<String>,
}

/// Cheap identity of a file version: modification time plus size. Size is part
/// of it because coarse-granularity filesystems (SMB, exFAT) can round two
/// writes in the same second to the same mtime.
fn file_stamp(modified: SystemTime, len: u64) -> Option<String> {
    let d = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(format!("{}.{:09}:{}", d.as_secs(), d.subsec_nanos(), len))
}

fn current_stamp(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    file_stamp(meta.modified().ok()?, meta.len())
}

/// The stamp to report for a render, given the file's identity sampled before
/// and after reading it. A file rewritten mid-read would otherwise be labelled
/// with a version whose contents we never rendered — cached forever until the
/// next write. Disagreement (or unusable metadata) means "don't cache this".
fn stable_stamp(before: Option<String>, after: Option<String>) -> Option<String> {
    match (before, after) {
        (Some(a), Some(b)) if a == b => Some(a),
        _ => None,
    }
}

/// Renders `path`. When `stamp` is supplied and still matches the file on disk,
/// returns `html: None` so the caller can reuse its cached render — the whole
/// point being to skip the comrak/syntect pass and the HTML round-trip when a
/// tab is revisited unchanged.
#[tauri::command]
pub async fn render_file(
    path: String,
    theme: Option<String>,
    raw: Option<bool>,
    stamp: Option<String>,
) -> Result<RenderedFile, String> {
    blocking(move || render_file_sync(path, theme, raw, stamp)).await
}

fn render_file_sync(
    path: String,
    theme: Option<String>,
    raw: Option<bool>,
    stamp: Option<String>,
) -> Result<RenderedFile, String> {
    let p = PathBuf::from(&path);
    let raw = raw.unwrap_or(false);

    let before = current_stamp(&p);
    if let (Some(have), Some(current)) = (stamp.as_deref(), before.as_deref()) {
        if have == current {
            return Ok(RenderedFile {
                html: None,
                path,
                raw,
                stamp: before,
            });
        }
    }

    // Must precede the whole-file read below: a Parquet file can be many GB.
    if crate::parquet_view::is_parquet_path(&p) {
        let html = crate::parquet_view::render_parquet(&p, &crate::parquet_view::Caps::default())?;
        return Ok(RenderedFile {
            html: Some(html),
            path,
            raw,
            stamp: stable_stamp(before, current_stamp(&p)),
        });
    }

    let bytes = std::fs::read(&p).map_err(|e| format!("cannot read '{}': {}", p.display(), e))?;
    let stamp = stable_stamp(before, current_stamp(&p));
    let theme = theme.as_deref().unwrap_or("light");
    let html = if markdown::is_markdown_path(&p) {
        let contents = String::from_utf8_lossy(&bytes);
        if raw {
            markdown::render_plain(&contents)
        } else {
            markdown::render_markdown(&contents, theme)
        }
    } else if crate::xlsx::is_spreadsheet_path(&p) {
        crate::xlsx::render_workbook(&bytes, &crate::xlsx::Caps::default())?
    } else if crate::code::is_binary(&bytes) {
        crate::code::unsupported_html()
    } else {
        let contents = String::from_utf8_lossy(&bytes);
        crate::code::render_code(&contents, &p, theme)
    };
    Ok(RenderedFile {
        html: Some(html),
        path,
        raw,
        stamp,
    })
}

/// Render an in-memory editor buffer (NOT disk) for the split editor's live
/// preview. There is no raw mode — the editor itself is the source view.
#[tauri::command]
pub async fn render_preview(
    source: String,
    path: String,
    theme: Option<String>,
) -> Result<String, String> {
    blocking(move || render_preview_sync(source, path, theme)).await
}

fn render_preview_sync(
    source: String,
    path: String,
    theme: Option<String>,
) -> Result<String, String> {
    let p = PathBuf::from(&path);
    let theme = theme.as_deref().unwrap_or("light");
    if markdown::is_markdown_path(&p) {
        Ok(markdown::render_markdown(&source, theme))
    } else {
        Ok(crate::code::render_code(&source, &p, theme))
    }
}

#[tauri::command]
pub fn render_notes(source: String, theme: Option<String>) -> Result<String, String> {
    let theme = theme.as_deref().unwrap_or("light");
    Ok(markdown::render_markdown(&source, theme))
}

#[tauri::command]
pub fn read_source(path: String) -> Result<String, String> {
    std::fs::read_to_string(&path).map_err(|e| format!("cannot read '{path}': {e}"))
}

/// Returns the host operating system as the same string `std::env::consts::OS`
/// reports — "macos", "windows", "linux", etc. The frontend uses this to gate
/// macOS-only UI affordances (Install CLI menu, Export as PDF menu) so we have
/// one source of truth rather than sniffing `navigator.platform`.
#[tauri::command]
pub fn platform() -> &'static str {
    std::env::consts::OS
}

#[tauri::command]
pub fn restart(app: AppHandle) {
    app.restart();
}

#[tauri::command]
pub fn get_preferences(app: AppHandle) -> Preferences {
    Preferences {
        channel: recent::load_channel(&app),
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

/// Persists the user's update channel and signals the UI to re-check on the new
/// channel immediately. Best-effort: like the rest of the `recent` store, an
/// underlying write failure is swallowed rather than surfaced to the caller.
#[tauri::command]
pub fn set_update_channel(app: AppHandle, channel: recent::UpdateChannel) {
    recent::save_channel(&app, channel);
    let _ = app.emit("channel-changed", ());
}

#[tauri::command]
pub fn get_pdf_settings(app: AppHandle) -> recent::PdfSettings {
    recent::load_pdf_settings(&app)
}

#[tauri::command]
pub fn save_pdf_settings(app: AppHandle, settings: recent::PdfSettings) {
    recent::save_pdf_settings(&app, &settings);
}

/// Checks for an update on the user's selected channel. Mirrors the updater
/// plugin's own `check`, but overrides the endpoint per the stored channel and
/// returns the resource id so the frontend can hand it to the plugin's
/// (unchanged) `download_and_install`.
#[tauri::command]
pub async fn check_update(
    app: AppHandle,
    webview: tauri::Webview,
) -> Result<Option<UpdateMeta>, String> {
    use tauri::Manager;
    use tauri_plugin_updater::UpdaterExt;

    let url = match recent::load_channel(&app) {
        recent::UpdateChannel::Beta => BETA_UPDATE_URL,
        recent::UpdateChannel::Stable => STABLE_UPDATE_URL,
    };
    let endpoint = tauri::Url::parse(url).map_err(|e| format!("bad updater endpoint: {e}"))?;

    let updater = webview
        .updater_builder()
        .endpoints(vec![endpoint])
        .map_err(|e| format!("updater endpoints: {e}"))?
        .build()
        .map_err(|e| format!("updater build: {e}"))?;

    let update = updater
        .check()
        .await
        .map_err(|e| format!("update check failed: {e}"))?;

    match update {
        Some(update) => {
            let version = update.version.clone();
            let current_version = update.current_version.clone();
            let body = update.body.clone();
            let rid = webview.resources_table().add(update);
            Ok(Some(UpdateMeta {
                rid,
                version,
                current_version,
                body,
            }))
        }
        None => Ok(None),
    }
}

#[tauri::command]
pub fn open_url(url: String) -> Result<(), String> {
    // Restrict to http(s) so the command can't be abused to launch arbitrary
    // local files or schemes via the system opener.
    let lower = url.to_lowercase();
    if !lower.starts_with("https://") && !lower.starts_with("http://") {
        return Err("only http(s) URLs are allowed".to_string());
    }
    opener::open(&url).map_err(|e| format!("failed to open url: {e}"))
}

/// Extensions that the host OS shell would *execute* or use to redirect to an
/// arbitrary target, rather than passively display. A markdown document is
/// untrusted input, so a relative link pointing at one of these must not be
/// handed to the shell opener — otherwise a co-located payload Cmd/Right-
/// clicked from a deceptive link becomes local code execution.
///
/// This is a cross-platform union: on macOS the Windows entries are inert
/// (the OS doesn't auto-execute them), and vice versa. Denying both keeps
/// one source of truth and avoids cfg-conditional security policy.
const UNSAFE_OPEN_EXTS: &[&str] = &[
    // Executable bundles / things launched directly
    "app",
    "command",
    "terminal",
    "tool",
    "action",
    "workflow",
    "shortcut",
    // AppleScript
    "scpt",
    "scptd",
    "applescript",
    "osascript",
    // Shells / interpreters
    "sh",
    "bash",
    "zsh",
    "csh",
    "ksh",
    "fish",
    "py",
    "pyw",
    "pyz",
    "pyzw",
    "rb",
    "pl",
    "php",
    // Java: Jar Launcher runs a .jar's Main-Class, Web Start runs a .jnlp's
    // remotely-hosted code. Both are registered handlers whenever a JDK/JRE
    // is installed.
    "jar",
    "jnlp",
    // Location files that redirect `open` to an arbitrary URL/path
    "webloc",
    "fileloc",
    "inetloc",
    "url",
    // Installers and loadable code bundles
    "pkg",
    "mpkg",
    // Signed archive; expanding one can run its embedded scripts.
    "xip",
    "prefpane",
    "qlgenerator",
    "saver",
    "appex",
    "plugin",
    "kext",
    "bundle",
    "framework",
    "dylib",
    "so",
    // Windows executables (PE32)
    "exe",
    "com",
    "scr",
    "pif",
    // Windows scripting hosts
    "bat",
    "cmd",
    "ps1",
    "psm1",
    "psc1",
    "vbs",
    "vbe",
    "js",
    "jse",
    "wsf",
    "wsh",
    "sct",
    "msh",
    "msh1",
    "msh2",
    "mshxml",
    "msh1xml",
    "msh2xml",
    // Windows installer / control panel / registry
    "msi",
    "msp",
    "msc",
    "cpl",
    "reg",
    "inf",
    // Compiled help: renders HTML with scripting privileges.
    "chm",
    // Sidebar gadget package (HTML+script, runs unsandboxed).
    "gadget",
    // Windows shortcut / link files (redirect `start` to an arbitrary target)
    "lnk",
    "scf",
    "appref-ms",
    "website",
    // Windows app packages
    "appx",
    "appxbundle",
    "msix",
    "msixbundle",
    "hta",
];

fn is_unsafe_to_open(path: &Path) -> bool {
    // `Path::extension()` parses `payload.exe.` as an empty extension and
    // `payload.exe ` as `"exe "` — neither matches the denylist, yet Win32
    // strips trailing dots/spaces before execution and launches the PE.
    // Normalize the final component the same way before extracting the type.
    let ext = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(|name| name.trim_end_matches(['.', ' ']))
        .map(Path::new)
        .and_then(|p| p.extension())
        .and_then(|s| s.to_str());
    match ext {
        Some(ext) => UNSAFE_OPEN_EXTS.contains(&ext.to_ascii_lowercase().as_str()),
        None => false,
    }
}

/// Open a local filesystem path in the default macOS application (Cmd+click
/// on non-markdown links in the preview).
#[tauri::command]
pub fn open_path(path: String) -> Result<(), String> {
    let p = std::path::Path::new(&path);
    if !p.exists() {
        return Err(format!("not found: {path}"));
    }
    if refuses_to_open(p) {
        return Err(format!("refusing to launch executable file type: {path}"));
    }
    opener::open(&path).map_err(|e| format!("failed to open path: {e}"))
}

fn is_html_path(p: &Path) -> bool {
    p.extension()
        .and_then(|s| s.to_str())
        .map(|e| matches!(e.to_ascii_lowercase().as_str(), "html" | "htm" | "xhtml"))
        .unwrap_or(false)
}

/// Whether `open_in_browser` may hand `p` to a browser: an HTML regular file
/// whose symlink-resolved target is HTML too, and that `open_path` would open.
fn browser_openable(p: &Path) -> bool {
    p.is_file()
        && is_html_path(p)
        && p.canonicalize().map(|c| is_html_path(&c)).unwrap_or(false)
        && !refuses_to_open(p)
}

/// The app registered for `https:` links, i.e. the user's default browser.
/// Asked for explicitly because the `.html` file type is often claimed by an
/// editor, so a plain `open` would show the source again.
#[cfg(target_os = "macos")]
fn default_browser_app() -> Option<PathBuf> {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};
    let probe = NSURL::URLWithString(&NSString::from_str("https://example.com"))?;
    let app = NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&probe)?;
    Some(PathBuf::from(app.path()?.to_string()))
}

fn open_html_in_browser(p: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    if let Some(app) = default_browser_app() {
        let status = std::process::Command::new("/usr/bin/open")
            .arg("-a")
            .arg(&app)
            .arg(p)
            .status()
            .map_err(|e| format!("failed to open in browser: {e}"))?;
        return if status.success() {
            Ok(())
        } else {
            Err(format!(
                "failed to open in browser: open exited with {status}"
            ))
        };
    }
    opener::open(p).map_err(|e| format!("failed to open in browser: {e}"))
}

/// Open an HTML file in the default web browser to see it rendered; the
/// in-app view of `.html` is source only.
#[tauri::command]
pub async fn open_in_browser(path: String) -> Result<(), String> {
    blocking(move || {
        let p = Path::new(&path);
        if !browser_openable(p) {
            return Err(format!("not an HTML file: {path}"));
        }
        open_html_in_browser(p)
    })
    .await
}

/// Whether `path`, with symlinks resolved, is `dir` itself or nested inside it.
/// Export uses this to refuse inlining files that escape the opened workspace:
/// the canonicalize step closes the symlink-escape a textual path check misses
/// (e.g. an in-workspace `logo.png` that is a symlink to `~/.ssh/id_rsa`).
/// `Path::starts_with` is component-wise, so `/work` never matches `/work-x`.
#[tauri::command]
pub fn path_within_dir(path: String, dir: String) -> bool {
    match (std::fs::canonicalize(&path), std::fs::canonicalize(&dir)) {
        (Ok(p), Ok(d)) => p.starts_with(&d),
        _ => false,
    }
}

/// Whether `p` is a regular file with any execute bit set.
///
/// The extension denylist cannot see this class at all: a file with NO
/// extension types as `public.unix-executable` on macOS, which LaunchServices
/// binds to Terminal.app — so `open`ing it *runs* it. Git preserves mode 0755,
/// so an untrusted repo can ship `docs/setup-guide` (chmod +x, no extension)
/// and a ⌘-clicked link to it becomes local code execution.
///
/// `metadata` follows symlinks, which is what we want: `opener::open` follows
/// them too, and `symlink_metadata` would be useless here because a symlink's
/// own mode is always 0777. Directories are excluded — their execute bit means
/// "traversable", and opening one just reveals it in Finder.
#[cfg(unix)]
fn is_executable_file(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Windows has no execute bit; launchability there is decided entirely by the
/// extension denylist.
#[cfg(not(unix))]
fn is_executable_file(_p: &Path) -> bool {
    false
}

/// Whether the system opener must refuse `p`. Checks both the literal path and,
/// because `opener::open` follows symlinks, the symlink-resolved target — so a
/// link named `notes.txt` pointing at `/Applications/Evil.app` can't smuggle a
/// launchable type past the extension denylist. The execute-bit check catches
/// what the denylist structurally cannot: an extensionless executable.
fn refuses_to_open(p: &Path) -> bool {
    let resolved = p.canonicalize();
    is_unsafe_to_open(p)
        || resolved.as_deref().map(is_unsafe_to_open).unwrap_or(false)
        || is_executable_file(p)
}

#[tauri::command]
pub fn open_file(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    path: String,
) -> Result<(), String> {
    let p = PathBuf::from(&path);
    if !p.is_file() {
        return Err(format!("not a file: {path}"));
    }
    let mut reg = state
        .windows
        .lock()
        .map_err(|_| "window registry poisoned".to_string())?;
    let w = reg
        .get_mut(window.label())
        .ok_or_else(|| crate::windows::NO_PROJECT_WINDOW.to_string())?;
    w.watcher.watch_file(&app, window.label(), &p)
}

/// Writes export data (SVG text or base64-encoded PNG bytes) to a user-picked
/// path. Path is supplied by the frontend after going through the native save
/// dialog, so we trust it — the dialog is the consent boundary.
/// The only formats the export pipeline ever produces. Even though the path
/// comes from a native save dialog, gating on the format means a caller that
/// bypasses that dialog (e.g. via injected script) still can't drop a binary
/// payload — `.plist`, an extensionless dotfile, or a `.command` — outside the
/// export use case.
const EXPORT_EXTS: &[&str] = &["html", "pdf", "svg", "png"];

fn is_exportable_path(path: &Path) -> bool {
    match path.extension().and_then(|s| s.to_str()) {
        Some(ext) => EXPORT_EXTS.contains(&ext.to_ascii_lowercase().as_str()),
        None => false,
    }
}

#[tauri::command]
pub fn save_export(path: String, data: String, base64_encoded: bool) -> Result<(), String> {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;

    if !is_exportable_path(Path::new(&path)) {
        return Err(format!(
            "refusing to export to a non-export file type: {path}"
        ));
    }

    let bytes = if base64_encoded {
        STANDARD
            .decode(&data)
            .map_err(|e| format!("invalid base64 payload: {e}"))?
    } else {
        data.into_bytes()
    };
    std::fs::write(&path, bytes).map_err(|e| format!("failed to write '{path}': {e}"))
}

/// Toggle a GFM task-list checkbox at the given (1-indexed) line.
///
/// `expected_current` is the state the frontend believes the box is in
/// BEFORE the click. If the file's actual state diverges, the command
/// refuses to write — typically because the file changed on disk between
/// render and click. A soft "already in requested state" is reported as
/// success (covers stale watcher-driven re-renders racing a click).
#[tauri::command]
pub fn toggle_task(
    state: State<'_, AppState>,
    path: String,
    line: usize,
    new_state: bool,
    expected_current: bool,
) -> Result<(), String> {
    let _guard = state
        .tasklist_lock
        .lock()
        .map_err(|_| "tasklist mutex poisoned".to_string())?;

    // The toggle is well-defined: original_state == !new_state. If the
    // caller's expectation diverges from that invariant, something is
    // already inconsistent — refuse before touching disk.
    if expected_current == new_state {
        return Err("file changed on disk".to_string());
    }

    let p = PathBuf::from(&path);
    let content =
        std::fs::read_to_string(&p).map_err(|e| format!("cannot read '{}': {}", p.display(), e))?;

    let next = match tasklist::toggle_checkbox_at_line(&content, line, new_state) {
        Ok(s) => s,
        Err(tasklist::ToggleError::AlreadyInRequestedState) => {
            // Soft no-op: a stale watcher-driven re-render races with a
            // click on the same checkbox. Reporting success keeps the UI
            // calm; the file is already in the requested state.
            return Ok(());
        }
        Err(tasklist::ToggleError::LineOutOfRange) => {
            return Err("line out of range".to_string());
        }
        Err(tasklist::ToggleError::NotATaskListLine) => {
            return Err("file changed on disk".to_string());
        }
    };

    write_atomically(&p, next.as_bytes())
        .map_err(|e| format!("cannot write '{}': {}", p.display(), e))
}

/// Save an editor buffer to disk. `expected` is the content the editor believes
/// is currently on disk. `Some(_)` enforces read-verify-write: a divergence
/// means an external edit landed since load, and the write is refused so the
/// frontend can surface the conflict banner. `None` forces the write (the user
/// chose "Keep my version"). Writes atomically (temp-file + same-dir rename).
#[tauri::command]
pub fn save_file(path: String, contents: String, expected: Option<String>) -> Result<(), String> {
    save_file_inner(&PathBuf::from(&path), &contents, expected)
}

fn save_file_inner(path: &Path, contents: &str, expected: Option<String>) -> Result<(), String> {
    if let Some(expected) = expected {
        match std::fs::read_to_string(path) {
            Ok(disk) if disk != expected => return Err("file changed on disk".to_string()),
            Ok(_) => {}
            // The file is gone (never existed, or was deleted between load and
            // save). Treat it as creatable and let the write recreate it, rather
            // than as a conflict — the user keeps their edited content.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot read '{}': {e}", path.display())),
        }
    }
    write_atomically(path, contents.as_bytes())
        .map_err(|e| format!("cannot write '{}': {e}", path.display()))
}

/// Write `bytes` to `target` via a same-directory temp file + rename so a
/// crash mid-write can't truncate the user's file. Same-directory is load-
/// bearing on macOS — a cross-filesystem rename copies and isn't atomic.
fn write_atomically(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    let stem = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("mdviewer");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!(".{stem}.mdviewer-{nanos}.tmp"));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, target)
}

/// A window's root at the moment its frontend became ready, plus the files
/// buffered for it. `root` may differ from `get_initial_state`'s if a Finder
/// open repointed a placeholder main in between.
#[derive(Serialize)]
pub struct ReadyState {
    root: String,
    files: Vec<String>,
}

#[tauri::command]
pub fn frontend_ready(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<ReadyState, String> {
    // Set ready and drain under the same lock deliver_files takes, or a file
    // can be lost between its ready check and its push.
    let mut reg = state
        .windows
        .lock()
        .map_err(|_| "window registry poisoned".to_string())?;
    let w = reg
        .get_mut(window.label())
        .ok_or_else(|| crate::windows::NO_PROJECT_WINDOW.to_string())?;
    w.ready = true;
    Ok(ReadyState {
        root: w.root.to_string_lossy().into_owned(),
        files: w
            .pending_files
            .drain(..)
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
    })
}

/// Records the folder the sidebar is currently showing so the next plain
/// launch can restore it. Best-effort: a non-directory or vanished path is a
/// no-op, and persistence errors are swallowed (UI state, never user-facing).
///
/// If another window already has this folder open, that window is focused
/// instead and this window's root is left unchanged (`Ok(Some(label))`).
/// Otherwise this window adopts the folder as its root (`Ok(None)`).
#[tauri::command]
pub fn remember_folder(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    path: String,
) -> Result<Option<String>, String> {
    use tauri::Manager;

    let p = PathBuf::from(path);
    if !p.is_dir() {
        return Ok(None);
    }
    let p = p.canonicalize().unwrap_or(p);

    let target = {
        let reg = state
            .windows
            .lock()
            .map_err(|_| "window registry poisoned".to_string())?;
        crate::routing::open_folder_target(window.label(), &p, &reg.roots())
    };

    match target {
        crate::routing::FolderTarget::Focus(label) => {
            if let Some(w) = app.get_webview_window(&label) {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
            Ok(Some(label))
        }
        crate::routing::FolderTarget::Adopt => {
            recent::save_last(&app, &p);
            if let Ok(mut reg) = state.windows.lock() {
                let _ = reg.set_root(window.label(), p.clone());
            }
            if window.label() == "main" {
                state
                    .main_placeholder
                    .store(false, std::sync::atomic::Ordering::SeqCst);
            }
            let _ = window.set_title(&crate::windows::window_title(&p));
            Ok(None)
        }
    }
}

#[tauri::command]
pub fn save_session(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    tabs: Vec<String>,
    active: Option<usize>,
) -> Result<(), String> {
    let root = window_root(&state, &window)?;
    let paths: Vec<PathBuf> = tabs.into_iter().map(PathBuf::from).collect();
    recent::save_session(&app, &root, &paths, active);
    Ok(())
}

/// Where the CLI symlink lives. `/usr/local/bin` is the first entry in macOS's
/// default `/etc/paths`, so it is already on `$PATH` for every login shell with
/// no profile edits. The directory is root-owned on a stock Mac, so creating
/// the link there usually needs admin rights (handled in `install_with_admin`).
#[cfg(target_os = "macos")]
const CLI_LINK_PATH: &str = "/usr/local/bin/mdviewer";

/// What is currently present at `CLI_LINK_PATH`.
#[cfg(target_os = "macos")]
#[derive(Debug, PartialEq)]
enum LinkState {
    Absent,
    SymlinkToTarget,
    SymlinkElsewhere,
    NonSymlink,
}

/// What `install_cli` should do given the current `LinkState`.
#[cfg(target_os = "macos")]
#[derive(Debug, PartialEq)]
enum InstallAction {
    Create,
    AlreadyInstalled,
    RefuseNonSymlink,
}

/// Pure decision: maps the on-disk state to the action.
#[cfg(target_os = "macos")]
fn decide(state: LinkState) -> InstallAction {
    match state {
        LinkState::Absent | LinkState::SymlinkElsewhere => InstallAction::Create,
        LinkState::SymlinkToTarget => InstallAction::AlreadyInstalled,
        LinkState::NonSymlink => InstallAction::RefuseNonSymlink,
    }
}

/// The outcome reported back to the frontend. Serializes to snake_case strings
/// (`"installed"`, `"already_installed"`, `"cancelled"`) that `app.js` matches.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallOutcome {
    Installed,
    AlreadyInstalled,
    Cancelled,
}

/// Classifies what is at `link` relative to `target`. Uses `symlink_metadata`
/// so a symlink is inspected, not followed (a broken symlink still reads as a
/// symlink; a missing path reads as `Absent`).
#[cfg(target_os = "macos")]
fn classify_link(link: &Path, target: &Path) -> LinkState {
    match std::fs::symlink_metadata(link) {
        Err(_) => LinkState::Absent,
        Ok(meta) if meta.file_type().is_symlink() => match std::fs::read_link(link) {
            Ok(dest) if dest.as_path() == target => LinkState::SymlinkToTarget,
            _ => LinkState::SymlinkElsewhere,
        },
        Ok(_) => LinkState::NonSymlink,
    }
}

/// Creates (or replaces) the symlink. Tries unprivileged first so Macs where
/// `/usr/local/bin` is user-writable (e.g. Homebrew on Intel) never see a
/// password prompt; escalates only on a permission or missing-directory error.
#[cfg(target_os = "macos")]
fn create_cli_symlink(target: &Path, link: &Path) -> Result<InstallOutcome, String> {
    if link.is_symlink() {
        // Best-effort: a root-owned dir will reject this, and the following
        // symlink() call will also get PermissionDenied, triggering the admin
        // escalation path which replaces the stale link via `ln -sf`.
        let _ = std::fs::remove_file(link);
    }
    match std::os::unix::fs::symlink(target, link) {
        Ok(()) => Ok(InstallOutcome::Installed),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::NotFound
            ) =>
        {
            install_with_admin(target)
        }
        Err(e) => Err(format!("failed to create symlink: {e}")),
    }
}

/// Elevated path: an AppleScript admin prompt that runs `mkdir -p` + `ln -sf`.
/// The exe path is passed as an `argv` item and shell-quoted by AppleScript's
/// `quoted form of`, so it is never interpolated into a shell string by us — a
/// path containing spaces or quotes cannot break out. The destination is a
/// fixed literal.
#[cfg(target_os = "macos")]
fn install_with_admin(target: &Path) -> Result<InstallOutcome, String> {
    let script = format!(
        "do shell script \"mkdir -p /usr/local/bin && ln -sf \" & quoted form of (item 1 of argv) & \" {CLI_LINK_PATH}\" with administrator privileges"
    );
    let output = std::process::Command::new("osascript")
        .arg("-e")
        .arg("on run argv")
        .arg("-e")
        .arg(&script)
        .arg("-e")
        .arg("end run")
        .arg("--")
        .arg(target)
        .output()
        .map_err(|e| format!("failed to launch osascript: {e}"))?;

    if output.status.success() {
        return Ok(InstallOutcome::Installed);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    // AppleScript reports a dismissed auth dialog as error -128, written
    // parenthesized (e.g. "User canceled. (-128)"); match the parens so a
    // code like -1280 can't false-positive.
    if stderr.contains("(-128)") {
        return Ok(InstallOutcome::Cancelled);
    }
    Err(format!(
        "failed to create symlink with administrator privileges: {}",
        stderr.trim()
    ))
}

/// Symlinks the running binary into `/usr/local/bin` so `mdviewer` is runnable
/// from a terminal. The target is always our own `current_exe()`, never a
/// caller-supplied path.
#[cfg(target_os = "macos")]
#[tauri::command]
pub fn install_cli() -> Result<InstallOutcome, String> {
    let target =
        std::env::current_exe().map_err(|e| format!("cannot resolve app binary path: {e}"))?;
    let link = Path::new(CLI_LINK_PATH);
    match decide(classify_link(link, &target)) {
        InstallAction::AlreadyInstalled => Ok(InstallOutcome::AlreadyInstalled),
        InstallAction::RefuseNonSymlink => Err(format!(
            "{CLI_LINK_PATH} already exists and is not a symlink; refusing to overwrite it"
        )),
        InstallAction::Create => create_cli_symlink(&target, link),
    }
}

#[cfg(not(target_os = "macos"))]
#[tauri::command]
pub fn install_cli() -> Result<InstallOutcome, String> {
    Err("CLI install is only supported on macOS".to_string())
}

/// Merge the MDViewer `--claude-hook` PostToolUse hook into the open project's
/// `.claude/settings.local.json`. Idempotent: updates an existing entry's path
/// rather than duplicating. The target dir is the current sidebar root.
#[tauri::command]
pub fn install_claude_hook(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<crate::claude_hook::HookOutcome, String> {
    let reg = state
        .windows
        .lock()
        .map_err(|_| "window registry poisoned".to_string())?;
    let root = owner_root(&reg, window.label())?;
    drop(reg);
    let exe =
        std::env::current_exe().map_err(|e| format!("cannot resolve app binary path: {e}"))?;
    let command = crate::claude_hook::hook_command(&exe.to_string_lossy());

    let claude_dir = root.join(".claude");
    std::fs::create_dir_all(&claude_dir)
        .map_err(|e| format!("cannot create {}: {e}", claude_dir.display()))?;
    let settings_path = claude_dir.join("settings.local.json");

    let existing: serde_json::Value = match std::fs::read_to_string(&settings_path) {
        Ok(s) if !s.trim().is_empty() => serde_json::from_str(&s).map_err(|e| {
            format!(
                "{} is not valid JSON; not modified ({e})",
                settings_path.display()
            )
        })?,
        _ => serde_json::json!({}),
    };

    let (merged, outcome) = crate::claude_hook::merge_hook(existing, &command)?;
    let bytes = serde_json::to_vec_pretty(&merged)
        .map_err(|e| format!("cannot serialize settings: {e}"))?;
    write_atomically(&settings_path, &bytes)
        .map_err(|e| format!("cannot write {}: {e}", settings_path.display()))?;
    let _ = app.emit("integration-changed", ());
    Ok(outcome)
}

/// Merge the MDViewer MCP server into the open project's `.mcp.json` so
/// Claude Code sessions in that project can drive the viewer. Idempotent,
/// mirrors install_claude_hook.
#[tauri::command]
pub fn install_mcp_server(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<crate::claude_hook::HookOutcome, String> {
    let reg = state
        .windows
        .lock()
        .map_err(|_| "window registry poisoned".to_string())?;
    let root = owner_root(&reg, window.label())?;
    drop(reg);
    let exe =
        std::env::current_exe().map_err(|e| format!("cannot resolve app binary path: {e}"))?;
    let config_path = root.join(".mcp.json");

    let existing: serde_json::Value = match std::fs::read_to_string(&config_path) {
        Ok(s) if !s.trim().is_empty() => serde_json::from_str(&s).map_err(|e| {
            format!(
                "{} is not valid JSON; not modified ({e})",
                config_path.display()
            )
        })?,
        _ => serde_json::json!({}),
    };

    let (merged, outcome) = crate::mcp::merge_mcp_config(existing, &exe.to_string_lossy())?;
    let bytes =
        serde_json::to_vec_pretty(&merged).map_err(|e| format!("cannot serialize config: {e}"))?;
    write_atomically(&config_path, &bytes)
        .map_err(|e| format!("cannot write {}: {e}", config_path.display()))?;
    let _ = app.emit("integration-changed", ());
    Ok(outcome)
}

/// Read-only install state for the current project root, for the Claude Code
/// Integration window and the first-run nudge. `root` is None when no folder is
/// open. Missing/empty/unparseable config files read as not-installed.
#[derive(Serialize)]
pub struct IntegrationStatus {
    pub hook: bool,
    pub mcp: bool,
    pub root: Option<String>,
}

#[tauri::command]
pub async fn integration_status(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<IntegrationStatus, String> {
    let none = IntegrationStatus {
        hook: false,
        mcp: false,
        root: None,
    };
    let root = {
        let Ok(reg) = state.windows.lock() else {
            return Ok(none);
        };
        match owner_root(&reg, window.label()) {
            Ok(root) => root,
            Err(_) => return Ok(none),
        }
    };
    blocking(move || {
        let hook = read_json_file(&root.join(".claude").join("settings.local.json"))
            .map(|v| crate::claude_hook::hook_installed(&v))
            .unwrap_or(false);
        let mcp = read_json_file(&root.join(".mcp.json"))
            .map(|v| crate::mcp::mcp_installed(&v))
            .unwrap_or(false);
        Ok(IntegrationStatus {
            hook,
            mcp,
            root: Some(root.to_string_lossy().into_owned()),
        })
    })
    .await
}

/// Read + parse a JSON file, returning None for missing/empty/unparseable.
fn read_json_file(path: &Path) -> Option<serde_json::Value> {
    let s = std::fs::read_to_string(path).ok()?;
    if s.trim().is_empty() {
        return None;
    }
    serde_json::from_str(&s).ok()
}

/// Generic reply for a pending MCP request (open_document, get_viewer_state,
/// and rejections like "a review is already in progress"). Only resolves ids
/// the pending map knows — the webview can't fabricate responses.
#[tauri::command]
pub fn mcp_respond(
    window: tauri::WebviewWindow,
    pending: State<'_, crate::mcp_server::McpPending>,
    request_id: u64,
    text: String,
    is_error: bool,
) -> Result<(), String> {
    let reply = if is_error { Err(text) } else { Ok(text) };
    pending.resolve(request_id, window.label(), reply)
}

/// Finish or decline an MCP-requested review. `review: None` means declined —
/// a successful tool result, not an error, so Claude proceeds gracefully.
/// Errors when the proxy is gone, which the frontend turns into the
/// clipboard fallback.
#[tauri::command]
pub fn mcp_review_result(
    window: tauri::WebviewWindow,
    pending: State<'_, crate::mcp_server::McpPending>,
    request_id: u64,
    review: Option<String>,
) -> Result<(), String> {
    pending.resolve(
        request_id,
        window.label(),
        Ok(crate::mcp::review_reply_text(review)),
    )
}

#[tauri::command]
pub async fn search_in_folder(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    root: String,
    query: String,
    case_sensitive: bool,
    whole_word: bool,
    respect_gitignore: bool,
) -> Result<search::SearchResults, String> {
    use std::sync::atomic::Ordering;
    let counter = state
        .search_generations
        .lock()
        .map_err(|_| "search state poisoned".to_string())?
        .entry(window.label().to_string())
        .or_default()
        .clone();
    let generation = counter.fetch_add(1, Ordering::SeqCst) + 1;
    blocking(move || {
        search::search_in_folder_cancellable(
            Path::new(&root),
            &query,
            search::SearchOpts {
                case_sensitive,
                whole_word,
                respect_gitignore,
            },
            &|| counter.load(Ordering::SeqCst) != generation,
        )
    })
    .await
}

#[tauri::command]
pub fn create_file(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    dir: String,
    name: String,
) -> Result<String, String> {
    let root = window_root(&state, &window)?;
    let dir = PathBuf::from(dir);
    if !fs_ops::within_root(&dir, &root) {
        return Err("target is outside the open folder".to_string());
    }
    let p = fs_ops::create_file(&dir, &name)?;
    Ok(p.to_string_lossy().into_owned())
}

#[tauri::command]
pub fn create_folder(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    dir: String,
    name: String,
) -> Result<String, String> {
    let root = window_root(&state, &window)?;
    let dir = PathBuf::from(dir);
    if !fs_ops::within_root(&dir, &root) {
        return Err("target is outside the open folder".to_string());
    }
    let p = fs_ops::create_folder(&dir, &name)?;
    Ok(p.to_string_lossy().into_owned())
}

#[tauri::command]
pub fn rename_path(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    from: String,
    to: String,
) -> Result<(), String> {
    let root = window_root(&state, &window)?;
    let from = PathBuf::from(from);
    let to = PathBuf::from(to);
    if let Some(name) = to.file_name().and_then(|s| s.to_str()) {
        fs_ops::validate_name(name)?;
    } else {
        return Err("invalid destination name".to_string());
    }
    if !fs_ops::within_root(&from, &root) || !fs_ops::within_root(&to, &root) {
        return Err("target is outside the open folder".to_string());
    }
    fs_ops::rename_path(&from, &to)
}

#[tauri::command]
pub fn duplicate_file(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    path: String,
) -> Result<String, String> {
    let root = window_root(&state, &window)?;
    let path = PathBuf::from(path);
    if !fs_ops::within_root(&path, &root) {
        return Err("target is outside the open folder".to_string());
    }
    let p = fs_ops::duplicate_file(&path)?;
    Ok(p.to_string_lossy().into_owned())
}

#[tauri::command]
pub fn delete_to_trash(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    path: String,
) -> Result<(), String> {
    let root = window_root(&state, &window)?;
    let p = PathBuf::from(&path);
    if !p.exists() {
        return Err(format!("not found: {path}"));
    }
    if !fs_ops::within_root(&p, &root) {
        return Err("target is outside the open folder".to_string());
    }
    trash::delete(&p).map_err(|e| format!("cannot move to Trash: {e}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn should_claim_first_call_and_after_gap_only() {
        assert!(should_claim(1_000, 0, 3000));
        assert!(!should_claim(1_000, 1_000, 3000));
        assert!(!should_claim(3_999, 1_000, 3000));
        assert!(should_claim(4_000, 1_000, 3000));
        assert!(should_claim(500, 1_000, 3000));
    }

    use super::*;

    #[test]
    fn owner_root_resolves_helper_to_owner_root() {
        let mut reg = crate::windows::Registry::default();
        reg.insert("project-1", PathBuf::from("/b"));
        reg.set_owner("claude-integration", "project-1");
        assert_eq!(
            owner_root(&reg, "claude-integration").unwrap(),
            PathBuf::from("/b")
        );
        assert!(owner_root(&reg, "preferences").is_err());
    }

    #[test]
    fn initial_root_prefers_explicit_then_existing_last_then_cwd() {
        let is_dir = |p: &Path| p == Path::new("/last");
        assert_eq!(
            pick_initial_root(
                Some(Path::new("/arg")),
                Some(PathBuf::from("/last")),
                PathBuf::from("/cwd"),
                is_dir
            ),
            (PathBuf::from("/arg"), true)
        );
        assert_eq!(
            pick_initial_root(
                None,
                Some(PathBuf::from("/last")),
                PathBuf::from("/cwd"),
                is_dir
            ),
            (PathBuf::from("/last"), false)
        );
        assert_eq!(
            pick_initial_root(
                None,
                Some(PathBuf::from("/gone")),
                PathBuf::from("/cwd"),
                is_dir
            ),
            (PathBuf::from("/cwd"), false)
        );
    }

    #[test]
    #[cfg(unix)]
    fn path_within_dir_rejects_symlink_escape() {
        use std::os::unix::fs::symlink;

        let base = std::env::temp_dir().join(format!("mdviewer-within-{}", std::process::id()));
        let work = base.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let secret = base.join("secret.key"); // outside the workspace
        std::fs::write(&secret, b"top secret").unwrap();
        let inside = work.join("logo.png");
        std::fs::write(&inside, b"img").unwrap();
        let escaping = work.join("evil.png"); // inside workspace, points outside
        let _ = std::fs::remove_file(&escaping);
        symlink(&secret, &escaping).unwrap();

        let w = work.to_string_lossy().into_owned();
        assert!(path_within_dir(
            inside.to_string_lossy().into_owned(),
            w.clone()
        ));
        assert!(!path_within_dir(
            escaping.to_string_lossy().into_owned(),
            w.clone()
        ));
        assert!(!path_within_dir(secret.to_string_lossy().into_owned(), w));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    #[cfg(unix)]
    fn refuses_symlink_whose_target_is_launchable() {
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join(format!("mdviewer-symlink-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("payload.command"); // .command is in UNSAFE_OPEN_EXTS
        std::fs::write(&target, b"#!/bin/sh\n").unwrap();
        let link = dir.join("notes.txt"); // innocuous-looking name
        let _ = std::fs::remove_file(&link);
        symlink(&target, &link).unwrap();

        // The link name alone (".txt") passes the extension denylist...
        assert!(!is_unsafe_to_open(&link));
        // ...but resolving the symlink reveals the .command target, so we refuse.
        assert!(refuses_to_open(&link));

        let _ = std::fs::remove_file(&link);
        let _ = std::fs::remove_file(&target);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn html_path_matches_html_extensions_only() {
        for name in ["a.html", "A.HTML", "b.htm", "c.xhtml"] {
            assert!(is_html_path(Path::new(name)), "{name}");
        }
        for name in ["a.md", "html", "a.html.app", "a.hta", "a.shtml"] {
            assert!(!is_html_path(Path::new(name)), "{name}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn browser_openable_requires_existing_html_target() {
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join(format!("mdviewer-browser-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let page = dir.join("page.html");
        std::fs::write(&page, b"<p>hi</p>").unwrap();
        let other = dir.join("payload.txt");
        std::fs::write(&other, b"x").unwrap();
        let link = dir.join("innocent.html");
        let _ = std::fs::remove_file(&link);
        symlink(&other, &link).unwrap();

        assert!(browser_openable(&page));
        assert!(!browser_openable(&other));
        assert!(!browser_openable(&link));
        assert!(!browser_openable(&dir.join("missing.html")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flags_launchable_extensions() {
        for name in [
            "setup.command",
            "Foo.app",
            "redirect.webloc",
            "thing.inetloc",
            "auto.workflow",
            "script.scpt",
            "go.pkg",
        ] {
            assert!(
                is_unsafe_to_open(Path::new(name)),
                "{name} should be refused"
            );
        }
    }

    #[test]
    fn flags_extensions_case_insensitively() {
        assert!(is_unsafe_to_open(Path::new("/x/RUN.SH")));
        assert!(is_unsafe_to_open(Path::new("/x/App.App")));
    }

    #[test]
    fn flags_trailing_dot_and_space_evasion() {
        // Win32 strips trailing dots/spaces before execution, so these all
        // launch despite `Path::extension()` parsing to a non-denied value.
        for name in [
            "payload.exe.",
            "payload.exe ",
            "payload.exe. ",
            "setup.command.",
            "App.app ",
            "RUN.SH. .",
        ] {
            assert!(
                is_unsafe_to_open(Path::new(name)),
                "{name} should be refused"
            );
        }
    }

    #[test]
    fn allows_viewable_files() {
        for name in [
            "photo.png",
            "scan.PDF",
            "notes.txt",
            "data.csv",
            "sheet.xlsx",
            "Makefile",
            "archive.zip",
        ] {
            assert!(
                !is_unsafe_to_open(Path::new(name)),
                "{name} should be allowed"
            );
        }
    }

    #[test]
    fn flags_launchable_types_the_denylist_gained() {
        // Regression net for the second half of the ⌘-click RCE fix: each of
        // these has a registered handler that *executes* the file's contents.
        for name in [
            "app.jar",
            "launch.jnlp",
            "quiet.pyw",
            "bundle.pyz",
            "bundle.pyzw",
            "scriptlet.sct",
            "shortcut.website",
            "pkg.msix",
            "pkg.msixbundle",
            "help.chm",
            "widget.gadget",
            "archive.xip",
        ] {
            assert!(
                is_unsafe_to_open(Path::new(name)),
                "{name} should be refused"
            );
        }
    }

    /// Scratch directory for one test, removed on drop so a failed assertion
    /// (which unwinds) still cleans up.
    #[cfg(unix)]
    struct TempDir(std::path::PathBuf);

    #[cfg(unix)]
    impl TempDir {
        fn new(tag: &str) -> Self {
            let d = std::env::temp_dir().join(format!("mdviewer-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            TempDir(d)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    #[cfg(unix)]
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    fn write_executable(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, b"#!/bin/sh\necho pwned\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn refuses_extensionless_executable() {
        // The RCE this fix closes: an untrusted repo ships `docs/setup-guide`
        // with mode 0755 and no extension. macOS types it
        // `public.unix-executable`, whose handler is Terminal.app, so `open`
        // runs it — but `Path::extension()` is None, so the denylist can never
        // see it.
        let dir = TempDir::new("exec-noext");
        let bait = dir.path().join("setup-guide");
        write_executable(&bait);

        assert!(
            !is_unsafe_to_open(&bait),
            "no extension, so the denylist alone cannot flag it"
        );
        assert!(refuses_to_open(&bait), "the execute bit must refuse it");
    }

    #[test]
    #[cfg(unix)]
    fn refuses_symlink_to_an_extensionless_executable() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new("exec-symlink");
        let target = dir.path().join("payload");
        write_executable(&target);
        let link = dir.path().join("notes.txt"); // innocuous name and extension
        symlink(&target, &link).unwrap();

        // `metadata` follows the link, which is what `opener::open` does too.
        assert!(refuses_to_open(&link));
    }

    #[test]
    #[cfg(unix)]
    fn allows_extensionless_non_executable_files() {
        // Refusing every extensionless file would break ordinary repo contents;
        // without the execute bit `open` has no handler that runs them anyway.
        let dir = TempDir::new("noexec-noext");
        for name in ["LICENSE", "Makefile", "Dockerfile"] {
            let f = dir.path().join(name);
            std::fs::write(&f, b"text\n").unwrap();
            assert!(!refuses_to_open(&f), "{name} should still open");
        }
    }

    #[test]
    #[cfg(unix)]
    fn allows_directories_despite_their_execute_bit() {
        // A directory's execute bit means "traversable", not "runnable", and a
        // link to a folder should still reveal it in Finder.
        let dir = TempDir::new("execbit-dir");
        let sub = dir.path().join("docs");
        std::fs::create_dir(&sub).unwrap();
        assert!(!refuses_to_open(&sub));
    }

    #[cfg(target_os = "macos")]
    mod cli_install_tests {
        use super::super::{decide, InstallAction, LinkState};

        #[test]
        fn decide_creates_when_absent() {
            assert_eq!(decide(LinkState::Absent), InstallAction::Create);
        }

        #[test]
        fn decide_creates_when_symlink_points_elsewhere() {
            assert_eq!(decide(LinkState::SymlinkElsewhere), InstallAction::Create);
        }

        #[test]
        fn decide_already_installed_when_symlink_points_to_target() {
            assert_eq!(
                decide(LinkState::SymlinkToTarget),
                InstallAction::AlreadyInstalled
            );
        }

        #[test]
        fn decide_refuses_when_non_symlink_exists() {
            assert_eq!(
                decide(LinkState::NonSymlink),
                InstallAction::RefuseNonSymlink
            );
        }
    }

    #[test]
    fn render_notes_renders_markdown_to_html() {
        let html = render_notes("# Hello".to_string(), None).unwrap();
        assert!(html.contains("<h1"), "expected an h1, got: {html}");
        assert!(html.contains("Hello"));
    }

    mod platform_safety_tests {
        use super::super::is_unsafe_to_open;
        use std::path::Path;

        fn unsafe_path(name: &str) -> bool {
            is_unsafe_to_open(Path::new(name))
        }

        #[test]
        fn macos_executables_are_unsafe() {
            assert!(unsafe_path("foo.app"));
            assert!(unsafe_path("foo.command"));
            assert!(unsafe_path("foo.scpt"));
        }

        #[test]
        fn windows_executables_are_unsafe() {
            assert!(unsafe_path("foo.exe"));
            assert!(unsafe_path("foo.bat"));
            assert!(unsafe_path("foo.cmd"));
            assert!(unsafe_path("foo.com"));
            assert!(unsafe_path("foo.ps1"));
            assert!(unsafe_path("foo.vbs"));
            assert!(unsafe_path("foo.lnk"));
            assert!(unsafe_path("foo.msi"));
            assert!(unsafe_path("foo.scr"));
            assert!(unsafe_path("foo.hta"));
            assert!(unsafe_path("foo.cpl"));
            assert!(unsafe_path("foo.reg"));
        }

        #[test]
        fn extension_match_is_case_insensitive() {
            assert!(unsafe_path("foo.EXE"));
            assert!(unsafe_path("foo.Bat"));
        }

        #[test]
        fn benign_extensions_are_safe() {
            assert!(!unsafe_path("foo.md"));
            assert!(!unsafe_path("foo.txt"));
            assert!(!unsafe_path("foo.png"));
            assert!(!unsafe_path("foo.pdf"));
        }
    }

    #[test]
    fn export_path_allows_only_export_formats() {
        for name in [
            "doc.html",
            "doc.HTML",
            "doc.pdf",
            "diagram.svg",
            "diagram.PNG",
        ] {
            assert!(is_exportable_path(Path::new(name)), "{name} should export");
        }
        for name in [
            "evil.plist",
            "evil.command",
            "noext",
            ".zshrc",
            "doc.html.command",
        ] {
            assert!(!is_exportable_path(Path::new(name)), "{name} must refuse");
        }
    }

    #[test]
    fn save_export_refuses_non_export_extension() {
        let err = save_export("/tmp/evil.plist".to_string(), "x".to_string(), false)
            .expect_err("must refuse a non-export extension");
        assert!(err.contains("export"), "got: {err}");
    }

    #[test]
    fn render_preview_uses_markdown_for_md_paths() {
        let html = render_preview_sync("# Hi".to_string(), "/x/note.md".to_string(), None).unwrap();
        assert!(
            html.contains("<h1"),
            "expected markdown render, got: {html}"
        );
    }

    #[test]
    fn render_preview_uses_plain_for_txt_paths() {
        let html =
            render_preview_sync("# Hi".to_string(), "/x/note.txt".to_string(), None).unwrap();
        assert!(
            !html.contains("<h1"),
            "plain text must not become an h1: {html}"
        );
        assert!(
            html.contains("# Hi"),
            "plain text should be preserved: {html}"
        );
    }

    #[test]
    fn save_file_writes_when_expected_matches() {
        let dir = std::env::temp_dir().join(format!("mdv-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.md");
        std::fs::write(&f, b"old").unwrap();

        save_file_inner(&f, "new content", Some("old".to_string())).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "new content");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_file_refuses_when_disk_diverged() {
        let dir = std::env::temp_dir().join(format!("mdv-save2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.md");
        std::fs::write(&f, b"changed by someone else").unwrap();

        let err = save_file_inner(&f, "mine", Some("what I loaded".to_string())).unwrap_err();
        assert!(err.contains("changed on disk"), "got: {err}");
        assert_eq!(
            std::fs::read_to_string(&f).unwrap(),
            "changed by someone else"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_file_forces_when_expected_is_none() {
        let dir = std::env::temp_dir().join(format!("mdv-save3-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.md");
        std::fs::write(&f, b"whatever").unwrap();

        save_file_inner(&f, "forced", None).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "forced");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn render_file_returns_html_and_a_stamp_when_no_stamp_is_supplied() {
        let dir = std::env::temp_dir().join(format!("mdv-render1-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.md");
        std::fs::write(&f, b"# Hi").unwrap();

        let out = render_file_sync(f.to_string_lossy().into_owned(), None, None, None).unwrap();
        assert!(out.html.unwrap().contains("<h1"));
        assert!(out.stamp.is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn render_file_omits_html_when_the_supplied_stamp_still_matches() {
        let dir = std::env::temp_dir().join(format!("mdv-render2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.md");
        std::fs::write(&f, b"# Hi").unwrap();
        let path = f.to_string_lossy().into_owned();

        let first = render_file_sync(path.clone(), None, None, None).unwrap();
        let second = render_file_sync(path, None, None, first.stamp.clone()).unwrap();

        assert!(second.html.is_none(), "unchanged file should not re-render");
        assert_eq!(second.stamp, first.stamp);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn render_file_re_renders_when_the_file_changed_since_the_stamp() {
        let dir = std::env::temp_dir().join(format!("mdv-render3-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.md");
        std::fs::write(&f, b"# Hi").unwrap();
        let path = f.to_string_lossy().into_owned();

        let first = render_file_sync(path.clone(), None, None, None).unwrap();
        std::fs::write(&f, b"# Different heading").unwrap();
        let second = render_file_sync(path, None, None, first.stamp.clone()).unwrap();

        assert!(second.html.unwrap().contains("Different heading"));
        assert_ne!(second.stamp, first.stamp);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn render_file_renders_a_spreadsheet_as_a_table() {
        use rust_xlsxwriter::Workbook;
        let dir = std::env::temp_dir().join(format!("mdv-xlsx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("book.xlsx");

        let mut wb = Workbook::new();
        let s = wb.add_worksheet();
        s.set_name("Data").unwrap();
        s.write_string(0, 0, "Item").unwrap();
        s.write_string(1, 0, "Bolt").unwrap();
        std::fs::write(&f, wb.save_to_buffer().unwrap()).unwrap();

        let out = render_file_sync(f.to_string_lossy().into_owned(), None, None, None).unwrap();
        let html = out.html.unwrap();
        assert!(html.contains("<h2>Data</h2>"), "{html}");
        assert!(html.contains("<th>Item</th>"), "{html}");
        assert!(!html.contains("Can't preview"), "{html}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn render_file_renders_parquet_as_a_table() {
        let dir = std::env::temp_dir().join(format!("mdv-pq-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("cur.parquet");
        crate::parquet_view::fixtures::write_fixture(&f, 10, 10);

        let out = render_file_sync(f.to_string_lossy().into_owned(), None, None, None).unwrap();
        assert!(out.stamp.is_some());
        let html = out.html.unwrap();
        assert!(html.contains("class=\"sheet-summary\""), "{html}");
        assert!(html.contains("line_item_unblended_cost"), "{html}");
        assert!(!html.contains("Can't preview"), "{html}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn render_file_parquet_honors_the_stamp() {
        let dir = std::env::temp_dir().join(format!("mdv-pq-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("cur.parquet");
        crate::parquet_view::fixtures::write_fixture(&f, 10, 10);
        let path = f.to_string_lossy().into_owned();

        let first = render_file_sync(path.clone(), None, None, None).unwrap();
        let second = render_file_sync(path, None, None, first.stamp.clone()).unwrap();
        assert!(second.html.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_stamp_distinguishes_size_and_mtime() {
        use std::time::{Duration, UNIX_EPOCH};
        // Sub-second apart, so this still proves the stamp is finer than
        // whole-second granularity — but a whole millisecond apart, not the
        // 1 ns these used to differ by. Windows `SystemTime` is a FILETIME,
        // which ticks every 100 ns, so 123 ns and 124 ns both truncate to the
        // same instant there and the two stamps came out identical.
        let t = UNIX_EPOCH + Duration::new(1_700_000_000, 123_000_000);
        let later = UNIX_EPOCH + Duration::new(1_700_000_000, 124_000_000);

        assert_eq!(file_stamp(t, 10), file_stamp(t, 10));
        assert_ne!(file_stamp(t, 10), file_stamp(t, 11));
        assert_ne!(file_stamp(t, 10), file_stamp(later, 10));
    }

    #[test]
    fn stable_stamp_rejects_a_file_that_changed_while_being_read() {
        let a = Some("1.000000000:10".to_string());
        let b = Some("2.000000000:10".to_string());

        assert_eq!(stable_stamp(a.clone(), a.clone()), a);
        assert_eq!(stable_stamp(a.clone(), b), None);
        assert_eq!(stable_stamp(None, a.clone()), None);
        assert_eq!(stable_stamp(a, None), None);
    }

    #[test]
    fn file_stamp_is_none_for_a_pre_epoch_mtime() {
        use std::time::{Duration, UNIX_EPOCH};
        let before = UNIX_EPOCH - Duration::from_secs(1);
        assert!(file_stamp(before, 10).is_none());
    }

    #[test]
    fn save_file_recreates_when_disk_file_is_missing() {
        let dir = std::env::temp_dir().join(format!("mdv-save4-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("gone.md");
        // expected=Some but the file does not exist → recreate, don't refuse.
        save_file_inner(&f, "recreated", Some("ignored".to_string())).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "recreated");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Open (or focus) the Claude Code Integration window. Invoked by the nudge's
/// "Set up" button; the menu opens the same window directly.
#[tauri::command]
pub fn show_integration_window(app: AppHandle, window: tauri::WebviewWindow) {
    crate::menu::open_integration_window(&app, window.label());
}

#[tauri::command]
pub async fn read_model(path: String) -> Result<tauri::ipc::Response, String> {
    blocking(move || model::read_model_bytes(Path::new(&path)).map(tauri::ipc::Response::new)).await
}
