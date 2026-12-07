# Changelog

User-facing notes for each release. The release workflow extracts the section
matching the tag into the GitHub release page and the in-app "What's new" modal.

## [1.27.0] - 2026-12-07

Open HTML files in your web browser.

### Added
- **Open HTML files in your browser.** HTML files still show as source in
  MDViewer. Click **Open in Browser** in the toolbar, or right-click an HTML
  file in the file tree, to see the rendered page in your default web browser.

## [1.27.0-rc.1] - 2026-12-07

Beta: open HTML files in your web browser.

### Added
- **Open HTML files in your browser.** HTML files still show as source in
  MDViewer; an **Open in Browser** toolbar button, and the same item when you
  right-click an HTML file in the file tree, open the page rendered in your
  default web browser.

## [1.26.0] - 2026-12-04

View Parquet files, such as AWS Cost and Usage Report exports.

### Added
- **Parquet files open as tables.** Opening a `.parquet` file shows a summary
  (rows, columns, compression), each column's name and type, and the first
  rows. Only what is shown is read from disk, so even multi-gigabyte files open
  quickly. A notice always says how many of the file's rows are shown. Find,
  HTML and PDF export work as they do for spreadsheets, and Claude Code can
  open Parquet files too.

## [1.26.0-rc.1] - 2026-12-04

Beta: view Parquet files, such as AWS Cost and Usage Report exports.

### Added
- **Parquet files open as tables.** Opening a `.parquet` file shows a summary
  (rows, columns, compression), each column's name and type, and the first
  rows. Only what is shown is read from disk, so even multi-gigabyte files open
  quickly. A notice always says how many of the file's rows are shown. Find,
  HTML and PDF export work as they do for spreadsheets, and Claude Code can
  open Parquet files too.

## [1.25.1] - 2026-12-02

MDViewer stays responsive in large projects.

### Changed
- **No more freezes while large projects load.** Reading the folder tree,
  checking git status, searching, and rendering big files now run in the
  background, so windows keep responding while that work finishes.
- **Faster folder search.** Search in Folder reads files in parallel and is
  about three times faster on big trees. Results are always listed in path
  order, and starting a new search stops the old one.
- **Lighter git badges.** A folder full of untracked files (a build output, for
  example) is now checked once instead of once per file, and only the open
  folder is checked rather than the whole repository. Files inside an untracked
  folder still show the untracked badge.
- **Quicker tree refresh.** Expanded folders are re-listed in parallel, and
  bursts of file changes no longer trigger overlapping refreshes.

### Fixed
- Searching for text that contains non-English characters (for example
  accented letters or `İ`) could crash the search. It now finds those matches.

## [1.25.1-rc.1] - 2026-12-02

Beta: MDViewer stays responsive in large projects.

### Changed
- **No more freezes while large projects load.** Reading the folder tree,
  checking git status, searching, and rendering big files now run in the
  background, so windows keep responding while that work finishes.
- **Faster folder search.** Search in Folder reads files in parallel and is
  about three times faster on big trees. Results are always listed in path
  order, and starting a new search stops the old one.
- **Lighter git badges.** A folder full of untracked files (a build output, for
  example) is now checked once instead of once per file, and only the open
  folder is checked rather than the whole repository. Files inside an untracked
  folder still show the untracked badge.
- **Quicker tree refresh.** Expanded folders are re-listed in parallel, and
  bursts of file changes no longer trigger overlapping refreshes.

### Fixed
- Searching for text that contains non-English characters (for example
  accented letters or `İ`) could crash the search. It now finds those matches.

## [1.25.0] - 2026-10-16

Open several projects at once, one per window, and view 3D-printing models
(STL, 3MF, OBJ) in a rotatable 3D view.

### Added
- **View 3D models.** STL, 3MF and OBJ files open in a tab you can rotate
  (drag), zoom (scroll/pinch) and pan (right-drag or Shift-drag), with a Reset
  view button and the model's size in millimetres. When the file changes on
  disk (for example when Claude regenerates a part), the model reloads in
  place and keeps your view. Bambu Studio project files aren't supported; open
  plain exported 3MFs instead.
- **Multiple windows, one project each.** **File ▸ New Window** (⌘⇧N) opens a
  folder picker and gives that project its own window, with its own tree, tabs,
  editor buffers, search and Review Mode. **Open Folder…** still re-roots the
  window you are in; if the folder is already open elsewhere, that window comes
  to the front instead of opening a duplicate.
- **Files land in the right window.** A file opened from Finder, the command
  line, the Claude Code hook or the MCP tools goes to the window whose project
  contains it — and opens a new window rooted at that file's project when no
  open window does. Menu actions apply to the window you are working in.
- **Every window comes back.** Quitting and relaunching restores each window
  with its size, position and tabs. Tabs are remembered per project folder, so
  switching a window to another folder and back brings its tabs with it.
- **Closing a window with unsaved edits asks first**, and switching light/dark
  in one window switches all of them.

### Changed
- **A second launch reaches the running app.** `mdviewer <file-or-folder>` from
  a terminal, and the file-open path Claude Code uses, now hand the path to the
  already-running MDViewer instead of starting a second copy.
- **Claude Code's `generate_pdf` only works inside a project you have open.**
  It no longer opens a window for a file from somewhere else, so a document that
  steers Claude cannot make it write a PDF outside your workspace.

## [1.25.0-rc.1] - 2026-09-19

Beta: open several projects at once, one per window — and files open in the
window of the project they belong to.

### Added
- **Multiple windows, one project each.** **File ▸ New Window** (⌘⇧N) opens a
  folder picker and gives that project its own window, with its own tree, tabs,
  editor buffers, search and Review Mode. **Open Folder…** still re-roots the
  window you are in; if the folder is already open elsewhere, that window comes
  to the front instead of opening a duplicate.
- **Files land in the right window.** A file opened from Finder, the command
  line, the Claude Code hook or the MCP tools goes to the window whose project
  contains it — and opens a new window rooted at that file's project when no
  open window does. Menu actions apply to the window you are working in.
- **Every window comes back.** Quitting and relaunching restores each window
  with its size, position and tabs. Tabs are remembered per project folder, so
  switching a window to another folder and back brings its tabs with it.
- **Closing a window with unsaved edits asks first**, and switching light/dark
  in one window switches all of them.

### Changed
- **A second launch reaches the running app.** `mdviewer <file-or-folder>` from
  a terminal, and the file-open path Claude Code uses, now hand the path to the
  already-running MDViewer instead of starting a second copy.
- **Claude Code's `generate_pdf` only works inside a project you have open.**
  It no longer opens a window for a file from somewhere else, so a document that
  steers Claude cannot make it write a PDF outside your workspace.

## [1.24.1] - 2026-08-24

A security fix for links in untrusted documents, and much faster folder search.

### Fixed
- **Cmd-clicking a link can no longer run a program.** A Markdown document can
  come from anywhere — a cloned repository, a downloaded archive — and a
  relative link in one could point at a file that the system *runs* instead of
  opening. MDViewer already refused known-launchable types by extension, but a
  file with **no extension** and the executable bit set slipped through: macOS
  hands those to Terminal, which executes them. Such files are now refused, as
  are `.jar`, `.jnlp`, `.pyw`, `.sct`, `.msix`, `.chm`, `.gadget` and `.xip`.
  Ordinary extensionless files like `LICENSE` and `Makefile` still open
  normally, and folders still reveal in Finder.
- A link MDViewer refuses to open now says so in a banner. Previously the click
  simply did nothing, which was indistinguishable from a broken link.

### Changed
- **Folder search is roughly three times faster** and no longer returns results
  from a repository's own `.git` directory. Searching a git repository used to
  wade through git's internal object database — on this project that was 1497
  of the 1806 files visited — and surfaced hits from commit-message drafts,
  config and hook samples, in files you cannot usefully open. Dotfiles such as
  `.github/workflows` remain searchable.

## [1.24.0] - 2026-08-24

Preview PDFs and spreadsheets alongside your markdown.

### Added
- **PDF preview.** `.pdf` files open in the PDF viewer built into the app's web
  engine — the same one your browser uses — with its own page navigation and
  zoom. Search inside a PDF using that viewer's own controls; MDViewer's ⌘F
  cannot reach inside it.
- **Spreadsheet preview.** `.xlsx`, `.xlsm`, `.xlsb`, `.xls` and `.ods` files
  open as data tables, one per sheet, in workbook order. **This shows the data,
  not the document.** You get cell values and cached formula results only — no
  fonts, colors, cell borders, column widths, merged cells, charts or pivot
  tables — so it will not resemble the original spreadsheet, and is meant for
  reading what a workbook contains rather than reviewing how it looks. Dates and
  numbers display as values (a date cell reads `2023-03-15`, not `45000`).
  Very large workbooks are truncated for preview, and every place that happens
  is marked in the output.
- Both types open from the file tree like any other file and can be exported to
  HTML and PDF. Neither supports Raw view, in-app editing, or Review Mode.

### Known limitations
- Spreadsheets saved in the older 1904 date system (Mac Excel 2008 and earlier)
  show every date about four years early.
- A formula cell shows whatever value the writing application cached with it; a
  file produced by a tool that caches nothing shows `0`.

### Changed
- Building from source now requires Rust 1.88 or later, up from 1.80.

## [1.23.0] - 2026-08-21

Instant tab switching, and tabs that remember where you were reading.

### Changed
- **Switching tabs is instant.** A tab you return to is restored as it was
  instead of being rendered again, so Mermaid diagrams, math and syntax
  highlighting no longer redraw and there is no pause between the click and
  the document. If the file changed while the tab was in the background, the
  view refreshes a moment after it appears.
- **Tabs remember their scroll position.** Switching away from a document and
  back returns you to where you were reading rather than to the top.
- **Faster git decorations in the file tree.** Badge roll-up no longer rescans
  every changed file for each folder row, which is most noticeable in large
  repositories with many modified files.

## [1.22.0] - 2026-06-29

Syntax-highlighted viewing and in-place editing for code and text files.

### Added
- **Syntax-highlighted code & text files.** Opening any non-markdown text file
  (source code, JSON, YAML, config, …) now renders it with syntax highlighting
  and a line-number gutter instead of flat plain text. Unrecognized text is
  shown line-numbered; binary files get a friendly "can't preview" notice.
- **In-place code editing.** Editing a code or text file now happens in a
  single-pane editor in the same spot (with per-language highlighting for a
  dozen common languages) rather than the markdown side-by-side split. Markdown
  still opens the split with live preview.
- **Tab edit indicators.** A tab being edited shows an accent-colored name, so
  you can tell which tabs are in edit mode even when another tab is active.

## [1.21.0] - 2026-06-29

Clearer Claude Code integration and command-line setup.

### Changed
- **Consolidated Claude Code setup.** The standalone Install Claude Code Hook…
  and Install MCP Server… menu items are gone — install and update both from
  MDViewer ▸ Claude Code Integration…, which also shows whether each is
  already installed.
- **Clearer integration explanations.** The Integration window now describes
  what the hook and MCP server do and which file each edits.
- **Command-line install explains itself.** Install Command Line Tool… now
  shows what it does, and that macOS will ask for your password, before it runs.

## [1.20.0] - 2026-06-17

Customizable PDF export with presets, live preview, and page numbers.

### Added
- **Customizable PDF export.** **File ▸ Export as PDF…** now opens a dedicated
  Export to PDF window with three presets — **Clean** (default), **Report**
  (serif body, justified), and **Compact** (denser) — plus adjustable base font
  size, paper size (A4 / Letter / Legal), margins (Narrow / Normal / Wide), and
  page numbers (None / Bottom center / Bottom right).
- **Live preview and Exact PDF preview.** The window shows a live preview that
  updates as you tune the settings; switch to the **Exact PDF** tab to render
  the real file — correct page breaks, margins, and footers — before you save.
- **Page numbers and custom margins** rendered via a native Core Graphics
  post-processing pass after WebKit's print pipeline.

### Changed
- HTML export and the MCP `generate_pdf` tool now use your saved PDF look
  (preset, font size, paper, margins, and page numbers).

## [1.19.1] - 2026-06-17

Copy and paste now work everywhere.

- **Fixed copy and paste.** Cut, Copy, Paste, and Select All now work via the
  keyboard (⌘X/⌘C/⌘V/⌘A) and the menu across the rendered preview, raw view,
  and the source editor — including pasting into the editor and copying out to
  other apps. Right-clicking in the editor or any text field shows a compact
  Cut / Copy / Paste / Select All menu instead of macOS's full text menu.

## [1.19.0] - 2026-06-14

Claude Code integration, and much better PDFs.

- **MCP server for Claude Code.** Install with **MDViewer ▸ Install MCP
  Server…**. Claude Code can then open documents in the viewer, see what you're
  currently reading, and ask you for an in-app review — you comment on blocks
  and click **✓ Finish & Send** to deliver the review straight back to the
  waiting Claude session, no clipboard step. **Decline** (or closing the tab)
  tells Claude you're skipping it.
- **Generate PDFs from Claude Code.** The MCP server can also render a Markdown
  file in your project to a PDF (with all the fidelity below), written inside
  the open folder.
- **Claude Code Integration panel.** **MDViewer ▸ Claude Code Integration…**
  shows, for the current project, whether the auto-open hook and the MCP server
  are installed, each with a one-click Install/Update button. A first-run banner
  points you to it when neither is set up yet.
- **PDF export now matches what you see.** Backgrounds and colors (code blocks,
  table striping, blockquotes, Mermaid diagram fills) print as they appear on
  screen instead of dropping out, and Mermaid diagram labels render correctly.
- **Smarter page breaks.** Headings stay attached to the content that follows
  them, code blocks / tables / images / diagrams / math are never split across a
  page, paragraphs don't strand a single line, and a table too wide for the page
  is scaled down to fit whole rather than clipping off the right edge.
- HTML export now embeds Mermaid diagrams in a print-safe form too.

## [1.18.0] - 2026-06-10

Reviewing AI-generated documents — and always knowing which file you're on.

- **Review Mode.** Click **💬 Review** on any Markdown document to comment on it:
  hover a block for a **+**, attach a comment, and add a document-wide note. When
  you're done, click **✓ Finish & Copy** to put a structured review (the file
  path, your note, and each quoted block with its comment) on the clipboard —
  ready to paste back to an AI coding assistant like Claude Code. Comments follow
  their blocks as the document changes; ones whose text moved on are flagged.
- **Install Claude Code Hook.** **MDViewer ▸ Install Claude Code Hook…** sets up
  the open project so that plan, spec, and design Markdown files Claude Code
  writes there open automatically in MDViewer.
- **The active tab's file is revealed in the tree.** Switching tabs now expands
  the file's folders, scrolls its row into view, and highlights it with an accent
  bar — so you always know which file you're looking at.

## [1.17.1] - 2026-06-09

Security hardening.

- Hardened the "open in default app" check so a launchable file can't slip past
  it with a crafted name (a trailing dot or space, which the OS ignores when
  launching).
- Restricted document export to its actual output formats (HTML, PDF, SVG, PNG).

## [1.17.0] - 2026-06-02

MDViewer is now an editor, not just a viewer.

- **Edit files in the app.** Click **Edit** on any text or Markdown tab to open a
  side-by-side source editor with a live preview that updates as you type. Save
  with ⌘S; tabs with unsaved changes show a dot. If the file changes on disk
  while you have unsaved edits, a banner lets you reload from disk or keep your
  version. The editor matches the light/dark theme.
- **Create, rename, duplicate, and delete from the file tree.** Right-click a
  file, a folder, or empty sidebar space for **New File…**, **New Folder…**,
  **Rename…**, **Duplicate**, and **Delete**. Renaming happens inline (Enter to
  confirm, Esc to cancel), open tabs follow a rename, and deletes go to the
  system Trash so they're recoverable.

## [1.16.0] - 2026-06-02

- Hardened HTML/PDF export so it never inlines files from outside the workspace.
- Pinned CI's third-party GitHub Actions to exact commits for supply-chain safety.
