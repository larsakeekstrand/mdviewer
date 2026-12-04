# Parquet viewer

## Intent

Open `.parquet` files from the tree (and via MCP `open_document`) and see them
as a table, the way `.xlsx` files show today. Today a `.parquet` file falls to
the `code` view kind and renders "Can't preview this file type".

The immediate use is reading AWS Cost and Usage Report (CUR) exports, which AWS
delivers as Parquet. The feature itself stays general: nothing in it is
CUR-specific.

## Goals

- A `.parquet` tab shows a summary line, the column names with their types, and
  the first rows of the file as an HTML table.
- Opening a file costs about the same whether it is 5 MB or 5 GB: only the
  footer and the pages needed for the shown rows are read.
- It is always visible how much of the file is shown ("Showing first 1,333 of
  4,812,907 rows").
- Values read as people expect: timestamps, dates and decimals in readable
  form, strings without quotes, nulls as empty cells, nested values (maps,
  lists, structs) as compact text.
- Everything that works on a spreadsheet tab works here: find (⌘F), render
  cache, retained DOM on tab switch, live reload, HTML and PDF export.

## Non-goals

- Searching or filtering the whole file. Agreed in brainstorming as a possible
  follow-up ("B"); this design must not block it, but does not build it.
- Showing every row, paging through the file, sorting, or aggregating.
- Reading a *dataset* (a folder of Parquet parts, as CUR exports are) as one
  table. Each file opens on its own.
- Editing or writing Parquet.
- A file-type association (`.xlsx` has none either).
- Encrypted Parquet (shows an error, see Errors).

## Anti-goals

- Opening a large file must never read it whole. A design that `std::fs::read`s
  the file, or decompresses whole row groups up front, fails the feature even if
  it renders correctly on small files.
- No confirm-before-open warning for large files. It was considered and dropped:
  because opening is cheap regardless of size, a warning would only add a click.
- No silent truncation. Any cut (rows, cells, cell text) shows a notice — the
  same rule `xlsx.rs` follows.

## Decisions (made during brainstorming)

- **Scope A:** a preview (schema + first rows), not whole-file search.
- **No large-file warning** (see Anti-goals).
- **Approach 1** (below): the `parquet` crate's row API, without Arrow.
- **Decompression check: a high backstop, not a strict limit** (chosen after
  brainstorming, option "b"). See Security for the check and the risk it leaves.
- **Shared view kind:** Parquet joins the existing `sheet` view kind in the
  frontend, so it inherits every spreadsheet capability with no new row in the
  capability table.

## Approaches

1. **`parquet` crate's row reader, no Arrow — chosen.** A new backend module,
   the counterpart of `xlsx.rs`, reads rows one at a time with
   `SerializedFileReader` + `get_row_iter` until the cell budget runs out and
   renders an HTML table. Few dependencies (the compression codecs; `zstd`
   compiles a small C library). The crate's `Field` type already formats
   timestamps, decimals and maps well.
2. **The same crate with Arrow.** Column-batch reading and Arrow's value
   formatting. Faster for scanning a lot of data, which a ~1,000-row preview
   doesn't need; pulls in six `arrow-*` crates and longer builds. The natural
   choice if whole-file search (B) is built later.
3. **A JavaScript Parquet reader in the frontend.** Ruled out: bytes cross IPC
   as a JSON number array (the CSP has no `connect-src ipc:`, see the
   `read_model` gotcha in CLAUDE.md), so a large file would have to travel whole.

Also ruled out: shelling out to DuckDB or Python (not installed for most users).

## Evidence from the spike

A throwaway probe (not committed) against `parquet` 60.2.0 with
`default-features = false`:

- A 2,000,000-row, 17.7 MB zstd file (2 row groups): the footer read took 3 KB;
  reading the first 1,300 rows took 10 ms and **read 0.9 MB of the 17.7 MB** —
  roughly one data page per column. Cost follows page size, not file size.
- `Field`'s `Display`:
  - `TimestampMillis` → `2023-11-14 22:13:21.000 +00:00` (good, keep)
  - `Decimal` (38,10) → `0.0000012345` (good, keep)
  - map → `{"Team" -> "t1", "Env" -> "prod"}` (acceptable, but see Formatting)
  - `Str` → `"AmazonEC2-0"` (**quoted** — must be formatted ourselves)
  - `Double` 0.0 → `0E0` (**scientific** — must be formatted ourselves)
  - `Null` → `null` (we show an empty cell)
- API names have moved in v60 (`logical_type_ref`, not `logical_type`; no
  `set_max_row_group_size` on the writer builder). Check names against the
  pinned version, not older docs.

## Design

### Backend: `src-tauri/src/parquet_view.rs` (new)

Named `parquet_view` so it doesn't shadow the `parquet` crate.

**Dependency:**

```toml
parquet = { version = "60", default-features = false,
            features = ["snap", "zstd", "flate2-zlib-rs", "lz4", "brotli"] }
```

No `arrow`. `parquet` 60 needs Rust 1.88, which matches `rust-version` in
`src-tauri/Cargo.toml`; CLAUDE.md's "MSRV 1.80" line is stale and gets fixed
with this feature's docs. These codecs cover what Parquet writers emit in practice (Snappy,
zstd, gzip, LZ4, Brotli). LZO is not supported by the crate; such a file shows
an error. Test fixtures are written in-test (like `rust_xlsxwriter` for xlsx),
so no binary blobs land in the repo; if writing fixtures with the non-Arrow
writer API is too awkward, enabling `arrow` as a **dev-dependency feature only**
is acceptable — the shipped binary must not depend on Arrow.

**Entry point:** `pub fn render_parquet(path: &Path, caps: &Caps) -> Result<String, String>`.
It opens the file itself. It is **not** handed bytes, because of the next point.

**Hook point — before the whole-file read.** `commands::render_file_sync` today
does `let bytes = std::fs::read(&p)?` *before* dispatching on file type. The
Parquet arm must come before that read, or a 5 GB file is read into memory in
full. It must keep the existing stamp protocol intact:

```rust
let before = current_stamp(&p);
// … existing "stamp unchanged → html: None" early return, unchanged …
if crate::parquet_view::is_parquet_path(&p) {
    let html = crate::parquet_view::render_parquet(&p, &Caps::default())?;
    let stamp = stable_stamp(before, current_stamp(&p));
    return Ok(RenderedFile { html: Some(html), path, raw, stamp });
}
let bytes = std::fs::read(&p)…   // existing path for everything else
```

`render_file` already runs off the main thread (`commands::blocking`, from the
`perf-large-projects` work), so a slow read never freezes the UI.

**Caps** (a `Caps` struct like `xlsx::Caps`, with `Default`):

| Cap | Default | Why |
|-----|---------|-----|
| `max_total_cells` | 200,000 | Same as xlsx: the webview gets slow beyond this. With 150 columns that is ~1,333 rows. |
| `max_rows` | 5,000 | Same as xlsx's per-sheet cap; applies to narrow files. |
| `max_cell_chars` | 32,767 | Same as xlsx; truncated on a char boundary (`char_indices`). |
| `max_footer_bytes` | 64 MiB | See Security. |
| `max_column_chunk_bytes` | 2 GiB | Uncompressed backstop. See Security. |

Rows shown = `min(max_rows, max_total_cells / column_count)`, at least 1 when
the file has any rows. "Columns" means top-level fields (one table column per
top-level field, including nested ones), not leaf columns.

**Output HTML** (inside `#preview.sheet-body`, so existing sheet styling, find
and print rules apply):

```html
<p class="sheet-summary">4,812,907 rows · 125 columns · zstd</p>
<p class="sheet-truncated">Showing first 1,333 of 4,812,907 rows.</p>
<table>
  <thead><tr>
    <th>line_item_usage_start_date<span class="col-type">timestamp(ms, UTC)</span></th>
    …
  </tr></thead>
  <tbody><tr><td>2023-11-14 22:13:21.000 +00:00</td>…</tr>…</tbody>
</table>
```

- Summary line: total rows from the footer, top-level column count, and the
  compression codec(s) used. Exact wording is the builder's call.
- Truncation notice: reuses `.sheet-truncated` (from `xlsx.rs`) and appears
  whenever fewer rows are shown than the file has. Cell-text truncation gets its
  own short notice.
- An empty file (0 rows) shows the header row and "No rows." (reuse
  `.sheet-empty`).
- Column type label: a short human form of the logical type (e.g. `string`,
  `int64`, `decimal(38,10)`, `timestamp(ms, UTC)`, `date`, `map`, `list`,
  `struct`), falling back to the physical type. Exact spelling is the builder's
  call; it must be deterministic and unit-tested.
- All text — column names, values, type labels — goes through
  `code::escape_html`. Column names and values are untrusted.

**Formatting values** — a pure `format_field(&Field) -> String`, unit-tested:

- `Null` → empty string.
- `Str` → the string, unquoted.
- `Bool`, integer types → plain decimal.
- `Float`/`Double` → shortest round-trip decimal (Rust's `{}` on `f64`), never
  scientific for ordinary magnitudes; `NaN`/`inf` as-is.
- `Decimal`, `Date`, timestamps → the crate's `Display` (verified above).
- `Bytes` → hex or a `<N bytes>` placeholder (builder's call), never raw bytes.
- Nested (map, list, group/struct) → compact JSON-like text, recursing through
  `format_field` for the leaves but quoting nested strings:
  `{"Team": "web", "Env": "prod"}`, `[1, 2, 3]`. Builder's call whether to keep
  the crate's `->` map form instead; JSON-like is the preference.

**Errors** render as a short message in the preview through the existing
`render_file` error path (`showError`), e.g. "Can't read this Parquet file:
<reason>". Cases: not Parquet (bad magic), encrypted, unsupported codec (LZO),
corrupt pages. A failure *after* some rows were read renders the rows read so
far plus a notice, rather than discarding them — builder's call if this proves
awkward with the row iterator.

The crate's record reader has some `panic!` paths. A panic is not a crash:
`render_file` runs inside `commands::blocking`, so it reaches the frontend as a
"background task failed" error. Acceptable; no `catch_unwind` needed.

**Pure/IO split** (mirroring `xlsx.rs`): `is_parquet_path`, `rows_to_show`,
`format_field`, `type_label`, and the table-to-HTML step are pure and unit-tested
on hand-built inputs. Only `render_parquet` touches the file.

### Frontend

- `ui/filetype.js`: add `parquet` to `SHEET_EXT`
  (`/\.(xlsx|xlsm|xlsb|xls|ods|parquet)$/i`) so `viewKind` returns `sheet`. Add a
  test case in `ui/filetype.test.js`.
- `ui/styles.css`: style `.col-type` (small, muted, on its own line under the
  column name) and `.sheet-summary`, theme-aware via existing CSS variables, and
  make sure the print rules cover them.
- Nothing else: `sheet` already gates Edit/Raw/Review off and find/export on.
- Frontend edits need `cargo build` (Tauri bundles `frontendDist` at compile
  time).

### MCP

The `open_document` allowlist lives in `src-tauri/src/mcp.rs`: add `parquet` to
`SHEET_EXTS` (used by `viewable_path`) and extend its unit test. Update the
`open_document` tool description and its `path` description in the same file to
mention Parquet. `mcp_server.rs`'s rejection text says "spreadsheet", which
already covers it. `request_review` and `generate_pdf` are markdown-only and
unchanged.

### Tab model

No new tab state. A Parquet tab is an ordinary `sheet` tab; it restores in
sessions like an `.xlsx` tab.

## Security

The file is untrusted.

- **No new IPC commands.** The feature is a new branch in `render_file`, whose
  path handling is unchanged.
- **Footer size.** A Parquet file ends with a 4-byte footer length; a crafted
  file can claim up to ~4 GB of metadata, which the reader would allocate.
  `render_parquet` reads the last 8 bytes itself and refuses a footer longer
  than `max_footer_bytes` (or longer than the file) before calling the crate.
- **Decompression bombs: a backstop, with the remaining risk written down.**
  A page header declares its uncompressed size and the crate allocates it. The
  preview reads few pages, which bounds how many such allocations happen, but
  not how big one is.
  - *The check.* Before reading rows, `render_parquet` looks at the first row
    group's column chunks in the footer and refuses the file if any chunk
    declares a `total_uncompressed_size` above `max_column_chunk_bytes`
    (2 GiB), with a clear message ("Can't read this Parquet file: it declares
    a column larger than MDViewer will preview"). The limit is per column chunk, not per row
    group, because one page never exceeds its chunk, and summing a 125-column
    CUR row group could trip a legitimate file. 2 GiB is far above anything a
    real writer produces for one column of one row group (pages are ~1 MB,
    row groups typically 128 MB to 1 GB in total), so no real file should hit
    it. It is a pure function over the metadata, unit-tested.
  - *What it does not stop.* The footer and the page headers are both written
    by the file's author and nothing makes them agree. A crafted file can
    declare small chunks in the footer and a huge page in a page header; the
    crate then allocates the page's declared size. A strict bound would need
    our own page reader (option "c", rejected as too much code for the risk).
    As with xlsx (see "Spreadsheet caps must be enforced in the read loop" in
    CLAUDE.md), the worst case is the app running out of memory on a file the
    user chose to open, not code execution.
  - *Documentation.* Add a CLAUDE.md "Things that took hours" entry next to the
    xlsx one, stating the check, the gap above, and that the check is
    defense in depth, not a bound.
- **Output escaping** as above; nothing reaches the DOM except through
  `escape_html`-ed HTML set by the existing render path.
- Plan a `security-reviewer` pass before merge.

### Decisions after the security review

The `security-reviewer` pass found ways to take down the whole app, not just
the tab. These were decided after it:

- **Schema pre-check (added).** The crate builds the schema tree recursively
  with no depth limit. A ~32 KB footer with a chain of ~4,000 nested groups
  overflows the stack; that is a process abort, which `commands::blocking`
  cannot catch, so the app dies. A depth around 1,000 also overflows inside
  the row reader, and depth × leaf count is quadratic in memory (a 168 KB file
  reached 862 MB inside `SerializedFileReader::new`). The crate's thrift
  module is private in v60, so a new pure module, `parquet_footer.rs`, walks
  the Thrift compact encoding of `FileMetaData` itself, reading only each
  `SchemaElement`'s `num_children`. It never recurses: explicit stacks track
  both the schema tree and skipped containers (nesting cap 64). After
  `check_footer`, `render_from_reader` reads the footer bytes and refuses a
  schema deeper than 64, with more than 100,000 elements, whose leaf depths
  sum past 1,000,000, or that is malformed, before calling the crate.
  A re-review found the walker could be bypassed by declaring a field with a
  different wire type than the crate reads it as (the crate decodes known
  field ids by their schema type, not the declared one). The walker now
  requires the crate's own wire type for every field id the crate decodes up
  to and including the schema (FileMetaData fields 1-7, SchemaElement 1-10,
  LogicalType and its member structs, TimeUnit, KeyValue, ColumnOrder) and
  refuses a mismatch as corrupt metadata. Row-group contents (field 4) are
  skipped generically: the crate refuses field 4 before the schema and
  ignores any later field 2, so nothing inside a row group can change the
  schema it builds.
- **Decimal byte length (added).** A `DECIMAL` value with more than 32 bytes
  of data (76 digits fit in 32) also shows the label: the crate's conversion
  is quadratic in the byte length, and such values compress to almost
  nothing.
- **Bounded formatting (added).** Huge `DECIMAL` precision or scale (> 76)
  shows a `<decimal(P,S)>` label instead of the crate's quadratic `to_string`;
  cell formatting stops appending at `max_cell_chars`; crate error text is cut
  to 300 characters; the cell budget counts leaf columns, not top-level fields.
- **One row with a list of millions of elements (accepted risk).** Repetition
  and definition levels are run-length encoded, so a small file can make the
  record API build a giant `Vec<Field>` for a single row, and the record API
  offers no way to bound it. The user accepted this as the same class as the
  decompression-bomb gap above: the app can run out of memory on a file the
  user chose to open, not run code. Note that a crash on open can repeat at
  the next launch, because session restore reopens the tab.

## Cross-platform

Pure Rust except `zstd` (C, built with `cc`), which builds on both CI targets
(macos-15, windows-latest). No platform-specific code. PDF export stays
macOS-only, as for every view kind.

## Verification

- Unit tests (Rust): `is_parquet_path`; `rows_to_show` across narrow/wide/empty;
  `format_cell` for every `Field` variant used; `type_label`; HTML escaping of
  hostile column names and values; footer-size refusal; column-chunk-size refusal; truncation notices; a
  fixture round-trip (write a small file in-test with timestamps, decimals, a
  map column and nulls, render it, check the HTML).
- A **bounded-read test**: write a large-ish fixture (enough rows for several
  pages per column), render it through a byte-counting reader (the crate's
  `ChunkReader` trait, as the spike did), and assert that well under the file's
  size was read. This pins the anti-goal; `render_parquet` may need an internal
  `render_from_reader<R: ChunkReader>` seam to allow it.
- JS: `ui/filetype.test.js` case for `.parquet`.
- Gate: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test`, `node --test ui/*.test.js`.
- Manual: open a real CUR export (or a public Parquet sample) in the built app;
  check find, tab switch, live reload, HTML export, PDF export.
- Docs: README (Features, file types), CHANGELOG entry, CLAUDE.md file layout +
  a short architecture bullet + the residual-risk note.

## Left to the builder

Exact summary/notice wording; type-label spelling; `Bytes` display; whether
nested maps use JSON-like or `->` form (JSON-like preferred); whether partial
rows survive a mid-read error; test fixture mechanics.
