# Parquet Viewer Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `.parquet` tabs show a summary line, typed column headers and the first rows of the file as a table, reading only the footer and the pages those rows need.

**Architecture:** A new backend module `src-tauri/src/parquet_view.rs` (the counterpart of `xlsx.rs`) turns a Parquet file into the same kind of HTML table `xlsx.rs` produces. `commands::render_file_sync` calls it *before* its whole-file `std::fs::read`. The frontend adds `parquet` to the existing `sheet` view kind, so find, render cache, retained DOM and export work unchanged.

**Tech Stack:** Rust, `parquet` 60 record API (no Arrow in the shipped binary), vanilla JS/CSS.

**Spec:** `docs/superpowers/specs/2026-12-02-parquet-viewer-design.md`

## Global Constraints

- Dependency, exactly: `parquet = { version = "60", default-features = false, features = ["snap", "zstd", "flate2-zlib-rs", "lz4", "brotli"] }`. No `arrow` in `[dependencies]`.
- Arrow is allowed **only** as a dev-dependency (test fixtures). The shipped build must not contain it (checked in Task 1).
- `rust-version = "1.88"` in `src-tauri/Cargo.toml` stays as is.
- Never read a Parquet file whole. The hook sits before `std::fs::read` in `render_file_sync`.
- No silent truncation: any cut of rows or cell text renders a visible notice.
- All column names, values and type labels go through `crate::code::escape_html`.
- No new IPC commands.
- Caps (`parquet_view::Caps::default()`): `max_total_cells` 200,000; `max_rows` 5,000; `max_cell_chars` 32,767; `max_footer_bytes` 64 MiB; `max_column_chunk_bytes` 2 GiB.
- Error text from `render_parquet` starts with `Can't read this Parquet file: `.
- Gate before every commit, from `src-tauri/`: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`; from the repo root: `node --test ui/*.test.js`.
- Commit messages: imperative subject, **no `Co-Authored-By` trailer**.
- API names moved in `parquet` 60 (`logical_type_ref`, not `logical_type`; no `set_max_row_group_size`). Check names against the pinned crate source in `~/.cargo/registry/src/*/parquet-60.2.0/`, not older docs.

## Review Focus

1. **Strings without a UTF8 annotation** (older Hive/Spark writers store text as plain `BYTE_ARRAY`). The record API yields `Field::Bytes`; a person expects text, not `<12 bytes>`. Pinned by `format_field_shows_utf8_bytes_as_text` (Task 2).
2. **A file with no rows** (an empty CUR month). Expect the header row and "No rows.", no panic. Pinned by `renders_empty_file_with_header_and_no_rows` (Task 6).
3. **A file still being written** (no `PAR1` footer yet, or cut mid-footer). Expect a clear error, not a panic or a huge allocation. Pinned by `check_footer_rejects_truncated_and_non_parquet` (Task 5) and `render_from_reader_rejects_a_cut_off_file` (Task 6).
4. **Many small row groups** (100 rows each). The preview must keep reading across row groups up to the shown row count. Pinned by `preview_spans_small_row_groups` (Task 6).
5. **Legacy INT96 timestamps** (Spark's old default). Expect the type label `timestamp`, not `int96`. Pinned by `type_label_covers_logical_converted_and_physical_types` (Task 3).

---

### Task 1: Module skeleton, dependency, caps and row budget

**Files:**
- Modify: `src-tauri/Cargo.toml` (`[dependencies]`, `[dev-dependencies]`)
- Create: `src-tauri/src/parquet_view.rs`
- Modify: `src-tauri/src/lib.rs` (add `mod parquet_view;` in the alphabetical module list)

**Interfaces:**
- Produces:
  - `pub struct Caps { pub max_total_cells: usize, pub max_rows: usize, pub max_cell_chars: usize, pub max_footer_bytes: u64, pub max_column_chunk_bytes: u64 }` with `impl Default` using the Global Constraints values; derive `Debug, Clone`.
  - `pub fn is_parquet_path(p: &Path) -> bool` (extension `parquet`, case-insensitive).
  - `pub fn rows_to_show(total_rows: u64, columns: usize, caps: &Caps) -> usize`.

- [ ] **Step 1: Add the dependencies.** `[dependencies]`: the line from Global Constraints. `[dev-dependencies]`: `parquet = { version = "60", default-features = false, features = ["arrow", "snap", "zstd"] }`, `arrow-array = "60"`, `arrow-schema = "60"`, `bytes = "1"`.

- [ ] **Step 2: Write the failing tests** in a `#[cfg(test)] mod tests` in `parquet_view.rs`:

```rust
#[test]
fn is_parquet_path_matches_extension_case_insensitively() {
    assert!(is_parquet_path(Path::new("/x/cur-00001.snappy.parquet")));
    assert!(is_parquet_path(Path::new("A.PARQUET")));
    assert!(!is_parquet_path(Path::new("a.parquet.md")));
    assert!(!is_parquet_path(Path::new("parquet")));
}

#[test]
fn rows_to_show_follows_cell_and_row_budgets() {
    let c = Caps::default();
    assert_eq!(rows_to_show(1_000_000, 3, &c), 5_000);     // narrow: row cap
    assert_eq!(rows_to_show(4_812_907, 150, &c), 1_333);   // wide: cell cap
    assert_eq!(rows_to_show(10, 150, &c), 10);             // small file
    assert_eq!(rows_to_show(0, 150, &c), 0);               // empty
    assert_eq!(rows_to_show(50, 300_000, &c), 1);          // at least one row
    assert_eq!(rows_to_show(50, 0, &c), 50);               // no columns: rows only
}
```

- [ ] **Step 3: Run** `cargo test parquet_view` — Expected: FAIL (functions not defined).

- [ ] **Step 4: Implement** `Caps`, `is_parquet_path`, `rows_to_show`. Rule: 0 when `total_rows == 0`; otherwise `min(max_rows, max_total_cells / max(columns, 1))`, at least 1, at most `total_rows`.

- [ ] **Step 5: Run** `cargo test parquet_view` — Expected: PASS.

- [ ] **Step 6: Prove Arrow stays out of the shipped build.** Run `cargo tree -e no-dev | grep -c arrow` — Expected: `0`.

- [ ] **Step 7: Gate, then commit** `Add parquet_view module with caps and row budget`.

---

### Task 2: Value formatting

**Files:**
- Modify: `src-tauri/src/parquet_view.rs`

**Interfaces:**
- Produces:
  - `pub fn format_field(f: &parquet::record::Field) -> String` (top-level cell text).
  - `pub fn truncate_cell(s: String, max_chars: usize) -> (String, bool)` (`true` when cut).

- [ ] **Step 1: Write the failing tests:**

```rust
use parquet::data_type::{ByteArray, Decimal};
use parquet::record::{Field, Row};

#[test]
fn format_field_scalars() {
    assert_eq!(format_field(&Field::Null), "");
    assert_eq!(format_field(&Field::Str("AmazonEC2".into())), "AmazonEC2");
    assert_eq!(format_field(&Field::Bool(true)), "true");
    assert_eq!(format_field(&Field::Long(-42)), "-42");
    assert_eq!(format_field(&Field::ULong(u64::MAX)), "18446744073709551615");
    assert_eq!(format_field(&Field::Double(0.0)), "0");
    assert_eq!(format_field(&Field::Double(0.25)), "0.25");
    assert_eq!(format_field(&Field::Float(1.5)), "1.5");
    assert_eq!(format_field(&Field::Double(f64::NAN)), "NaN");
    assert_eq!(format_field(&Field::Decimal(Decimal::from_i64(12345, 38, 10))), "0.0000012345");
    assert_eq!(format_field(&Field::TimestampMillis(1_700_000_001_000)), "2023-11-14 22:13:21.000 +00:00");
    assert_eq!(format_field(&Field::Date(19_675)), Field::Date(19_675).to_string());
}

#[test]
fn format_field_shows_utf8_bytes_as_text() {
    assert_eq!(format_field(&Field::Bytes(ByteArray::from("us-east-1"))), "us-east-1");
    assert_eq!(format_field(&Field::Bytes(ByteArray::from(vec![0u8, 159, 146, 150]))), "<4 bytes>");
}

#[test]
fn format_field_renders_groups_as_compact_json_like_text() {
    let row = Row::new(vec![
        ("Team".into(), Field::Str("web".into())),
        ("Count".into(), Field::Int(3)),
        ("Note".into(), Field::Null),
        ("Q".into(), Field::Str("a\"b\\c".into())),
    ]);
    assert_eq!(format_field(&Field::Group(row)),
        r#"{"Team": "web", "Count": 3, "Note": null, "Q": "a\"b\\c"}"#);
}

#[test]
fn truncate_cell_cuts_on_char_boundaries() {
    assert_eq!(truncate_cell("abc".into(), 5), ("abc".into(), false));
    assert_eq!(truncate_cell("åäöü".into(), 2), ("åä".into(), true));
    assert_eq!(truncate_cell("😀😀".into(), 1), ("😀".into(), true));
}
```

(Lists and maps can't be built outside the crate, since `make_list` and `make_map` aren't re-exported. Task 6's fixture round trip pins `[1, 2, 3]` and `{"Team": "web", "Env": "prod"}`.)

- [ ] **Step 2: Run** `cargo test parquet_view` — Expected: FAIL.

- [ ] **Step 3: Implement** `format_field`, plus a private `format_nested(&Field) -> String` for values inside groups, lists and maps. Rules:
  - Top level: `Null` → `""`; `Str` → unquoted.
  - Bool and integers → `{}`.
  - `Float`, `Double`, `Float16` (via `f32::from`) → Rust `{}` (shortest round trip, no scientific notation).
  - `Decimal`, `Date`, `TimeMillis`, `TimeMicros`, `TimestampMillis`, `TimestampMicros` → the crate's `Field` `Display`.
  - `Bytes` → its text if it is valid UTF-8 with no control characters other than `\t` and `\n`, else `<N bytes>`.
  - `Group` → `{"k": v, …}`; `ListInternal` → `[v, …]`; `MapInternal` → `{k: v, …}` (via `.entries()`).
  - Inside nested values: `Null` → `null`; strings and UTF-8 bytes quoted with `"`, escaping only `\` and `"`; everything else as at the top level.
  - Implement `truncate_cell` with `char_indices`.

- [ ] **Step 4: Run** `cargo test parquet_view` — Expected: PASS.

- [ ] **Step 5: Gate, then commit** `Format Parquet values for the preview`.

---

### Task 3: Column type labels

**Files:**
- Modify: `src-tauri/src/parquet_view.rs`

**Interfaces:**
- Produces: `pub fn type_label(t: &parquet::schema::types::Type) -> String`.

- [ ] **Step 1: Write the failing test.** Parse one schema and check the label of each top-level field:

```rust
#[test]
fn type_label_covers_logical_converted_and_physical_types() {
    let schema = parquet::schema::parser::parse_message_type("
        message m {
          optional binary s (STRING);
          optional binary legacy_s (UTF8);
          optional binary raw;
          optional int64 big;
          optional int32 small (INTEGER(8, true));
          optional int64 unsigned (INTEGER(64, false));
          optional fixed_len_byte_array(16) cost (DECIMAL(38, 10));
          optional int32 d (DATE);
          optional int64 ts (TIMESTAMP(MILLIS, true));
          optional int64 local_ts (TIMESTAMP(MICROS, false));
          optional int96 legacy_ts;
          optional double amount;
          optional boolean flag;
          optional fixed_len_byte_array(4) fx;
          optional group tags (MAP) { repeated group key_value { required binary key (STRING); optional binary value (STRING); } }
          optional group ids (LIST) { repeated group list { optional int64 element; } }
          optional group product { optional binary name (STRING); }
        }").unwrap();
    let labels: Vec<String> = schema.get_fields().iter().map(|f| type_label(f)).collect();
    assert_eq!(labels, [
        "string", "string", "binary", "int64", "int8", "uint64", "decimal(38,10)", "date",
        "timestamp(ms, UTC)", "timestamp(us)", "timestamp", "double", "bool", "fixed(4)",
        "map", "list", "struct",
    ]);
}
```

- [ ] **Step 2: Run** `cargo test parquet_view` — Expected: FAIL.

- [ ] **Step 3: Implement `type_label`.**
  - Groups: logical `List` or converted `LIST` → `list`; logical `Map`, converted `MAP` or `MAP_KEY_VALUE` → `map`; any other group → `struct`.
  - Primitives, in order:
    1. `get_basic_info().logical_type_ref()`, if set:
       - `String`, `Enum` → `string`; `Json` → `json`; `Uuid` → `uuid`; `Float16` → `float16`; `Date` → `date`.
       - `Decimal` → `decimal(P,S)`.
       - `Integer{bit_width, is_signed}` → `int8`…`int64` / `uint8`…`uint64`.
       - `Time` → `time(ms|us|ns)`.
       - `Timestamp` → `timestamp(ms|us|ns)`, with `, UTC` when `is_adjusted_to_u_t_c`.
    2. Else the converted type: `UTF8` → `string`; `DECIMAL` → `decimal(P,S)` from the type's precision and scale; `DATE` → `date`; `TIMESTAMP_MILLIS` / `TIMESTAMP_MICROS` → `timestamp(ms)` / `timestamp(us)`.
    3. Else the physical type: `BOOLEAN` → `bool`; `INT32` / `INT64` → `int32` / `int64`; `INT96` → `timestamp`; `FLOAT` → `float`; `DOUBLE` → `double`; `BYTE_ARRAY` → `binary`; `FIXED_LEN_BYTE_ARRAY` → `fixed(N)`.

- [ ] **Step 4: Run** `cargo test parquet_view` — Expected: PASS.

- [ ] **Step 5: Gate, then commit** `Label Parquet column types`.

---

### Task 4: Table HTML

**Files:**
- Modify: `src-tauri/src/parquet_view.rs`

**Interfaces:**
- Produces:
  - `pub struct Preview { pub total_rows: u64, pub codecs: Vec<String>, pub columns: Vec<(String, String)>, pub rows: Vec<Vec<String>>, pub cells_truncated: bool, pub read_error: Option<String> }`. `columns` holds `(name, type_label)`; `rows` holds already-formatted, already-truncated cell text.
  - `pub fn preview_html(p: &Preview) -> String`.
  - `pub fn group_digits(n: u64) -> String` (`4812907` → `4,812,907`).

- [ ] **Step 1: Write the failing tests:**

```rust
fn preview(total: u64, rows: usize) -> Preview {
    Preview {
        total_rows: total,
        codecs: vec!["zstd".into()],
        columns: vec![("service".into(), "string".into()), ("cost".into(), "decimal(38,10)".into())],
        rows: (0..rows).map(|i| vec![format!("svc{i}"), "1.5".into()]).collect(),
        cells_truncated: false,
        read_error: None,
    }
}

#[test]
fn group_digits_inserts_thousands_separators() {
    assert_eq!(group_digits(0), "0");
    assert_eq!(group_digits(999), "999");
    assert_eq!(group_digits(4_812_907), "4,812,907");
}

#[test]
fn preview_html_shows_summary_types_and_rows() {
    let html = preview_html(&preview(2, 2));
    assert!(html.contains(r#"<p class="sheet-summary">2 rows · 2 columns · zstd</p>"#), "{html}");
    assert!(html.contains(r#"<th>service<span class="col-type">string</span></th>"#), "{html}");
    assert!(html.contains("<td>svc1</td>"), "{html}");
    assert!(!html.contains("sheet-truncated"), "{html}");
}

#[test]
fn preview_html_notices_every_cut() {
    let mut p = preview(4_812_907, 3);
    p.cells_truncated = true;
    p.read_error = Some("corrupt page".into());
    let html = preview_html(&p);
    assert!(html.contains("Showing first 3 of 4,812,907 rows."), "{html}");
    assert!(html.contains("Some long values are cut short."), "{html}");
    assert!(html.contains("Stopped after 3 rows: corrupt page"), "{html}");
    assert_eq!(html.matches("sheet-truncated").count(), 3, "{html}");
}

#[test]
fn preview_html_empty_file() {
    let html = preview_html(&preview(0, 0));
    assert!(html.contains("<thead>"), "{html}");
    assert!(html.contains(r#"<p class="sheet-empty">No rows.</p>"#), "{html}");
}

#[test]
fn preview_html_escapes_untrusted_text() {
    let mut p = preview(1, 1);
    p.columns[0].0 = "<img src=x onerror=alert(1)>".into();
    p.rows[0][0] = "<script>x</script>".into();
    let html = preview_html(&p);
    assert!(!html.contains("<img") && !html.contains("<script>"), "{html}");
    assert!(html.contains("&lt;script&gt;"), "{html}");
}
```

- [ ] **Step 2: Run** `cargo test parquet_view` — Expected: FAIL.

- [ ] **Step 3: Implement.**
  - Element order: summary `<p>`, then the notices, then `<table><thead>…</thead><tbody>…</tbody></table>`, then the `sheet-empty` paragraph when there are no rows.
  - Summary: `{rows} rows · {cols} columns · {codecs joined by ", "}`. Singular "row" / "column" for 1. Leave out the codec part when `codecs` is empty.
  - Each notice is its own `<p class="sheet-truncated">`. Wording exactly as in the tests. The row notice appears only when `rows.len() < total_rows` and there is no `read_error`; the error notice says how far reading got.
  - Escape every name, type and value with `escape_html`.

- [ ] **Step 4: Run** `cargo test parquet_view` — Expected: PASS.

- [ ] **Step 5: Gate, then commit** `Render a Parquet preview as an HTML table`.

---

### Task 5: Footer and column-size guards

**Files:**
- Modify: `src-tauri/src/parquet_view.rs`

**Interfaces:**
- Produces:
  - `pub fn check_footer(file_len: u64, tail: &[u8; 8], caps: &Caps) -> Result<(), String>`.
  - `pub fn check_column_chunks(uncompressed_sizes: &[i64], caps: &Caps) -> Result<(), String>`.
  - `pub fn codec_name(c: parquet::basic::Compression) -> &'static str`.

- [ ] **Step 1: Write the failing tests:**

```rust
fn tail(len: u32, magic: &[u8; 4]) -> [u8; 8] {
    let mut t = [0u8; 8];
    t[..4].copy_from_slice(&len.to_le_bytes());
    t[4..].copy_from_slice(magic);
    t
}

#[test]
fn check_footer_rejects_truncated_and_non_parquet() {
    let c = Caps::default();
    assert!(check_footer(1_000, &tail(100, b"PAR1"), &c).is_ok());
    assert!(check_footer(1_000, &tail(100, b"PK\x03\x04"), &c).unwrap_err().contains("not a Parquet file"));
    assert!(check_footer(1_000, &tail(100, b"PARE"), &c).unwrap_err().contains("encrypted"));
    assert!(check_footer(50, &tail(100, b"PAR1"), &c).unwrap_err().contains("cut off or corrupt"));
    assert!(check_footer(u64::MAX, &tail(u32::MAX, b"PAR1"), &c).unwrap_err().contains("too large"));
}

#[test]
fn check_column_chunks_refuses_oversized_columns_only() {
    let c = Caps::default();
    assert!(check_column_chunks(&[1 << 20, 900 << 20, 2 << 30], &c).is_ok());
    let err = check_column_chunks(&[1 << 20, (2 << 30) + 1], &c).unwrap_err();
    assert!(err.contains("declares a column larger than MDViewer will preview"), "{err}");
    assert!(check_column_chunks(&[-1], &c).is_err());
}

#[test]
fn codec_name_is_short_and_lowercase() {
    use parquet::basic::{Compression, ZstdLevel};
    assert_eq!(codec_name(Compression::ZSTD(ZstdLevel::default())), "zstd");
    assert_eq!(codec_name(Compression::SNAPPY), "snappy");
    assert_eq!(codec_name(Compression::UNCOMPRESSED), "uncompressed");
}
```

- [ ] **Step 2: Run** `cargo test parquet_view` — Expected: FAIL.

- [ ] **Step 3: Implement.**
  - `check_footer` order:
    1. `tail[4..]` must be `PAR1`; `PARE` → "encrypted Parquet files are not supported"; anything else → "not a Parquet file".
    2. footer length + 8 > `file_len` → "the file is cut off or corrupt".
    3. footer length > `max_footer_bytes` → "its metadata is too large to preview".
  - `check_column_chunks`: a negative size, or one > `max_column_chunk_bytes`, → "This Parquet file declares a column larger than MDViewer will preview".
  - `codec_name` maps every `Compression` variant (`gzip`, `brotli`, `lz4` for both LZ4 variants, `lzo`).

- [ ] **Step 4: Run** `cargo test parquet_view` — Expected: PASS.

- [ ] **Step 5: Gate, then commit** `Guard Parquet footer and column sizes before reading`.

---

### Task 6: Reading the file

**Files:**
- Modify: `src-tauri/src/parquet_view.rs`

**Interfaces:**
- Consumes: everything from Tasks 1–5.
- Produces:
  - `pub fn render_parquet(path: &Path, caps: &Caps) -> Result<String, String>`.
  - `fn render_from_reader<R: parquet::file::reader::ChunkReader + 'static>(reader: R, caps: &Caps) -> Result<String, String>` (the test seam).
  - `#[cfg(test)] pub(crate) mod fixtures` with `pub fn write_fixture(path: &Path, rows: usize, rows_per_group: usize)`. Task 7 reuses it.

- [ ] **Step 1: Write the fixture helper.**
  - Use `parquet::arrow::ArrowWriter` with zstd.
  - Columns: `line_item_usage_start_date` (timestamp ms, UTC), `line_item_unblended_cost` (decimal 38,10), `product_servicecode` (string, null on every 7th row), `ids` (list of int64 `[1, 2, 3]`), `resource_tags` (map string→string with `Team`→`web`, `Env`→`prod`).
  - Call `writer.flush()` every `rows_per_group` rows to cut a row group.
  - Small data pages: set the writer's data-page size limit to 64 KiB (check the setter's name in v60).
  - Bounded-read test helper: a byte-counting `ChunkReader` wrapper around `std::fs::File` with a shared `Arc<AtomicU64>`. The spike's version counts both `get_bytes` and the `Read` returned by `get_read`.

- [ ] **Step 2: Write the failing tests:**

```rust
#[test]
fn fixture_round_trip_renders_types_and_values() {
    // 10 rows, one row group
    // html contains: "10 rows · 5 columns · zstd",
    //   `<th>line_item_usage_start_date<span class="col-type">timestamp(ms, UTC)</span></th>`,
    //   "decimal(38,10)", "<td>[1, 2, 3]</td>",
    //   `{&quot;Team&quot;: &quot;web&quot;, &quot;Env&quot;: &quot;prod&quot;}` (escaped quotes),
    //   an empty cell `<td></td>` for the null string, and no "sheet-truncated".
}

#[test]
fn renders_empty_file_with_header_and_no_rows() {
    // write_fixture(.., 0, 1000) → html contains "0 rows", "<thead>", "No rows."
}

#[test]
fn preview_spans_small_row_groups() {
    // write_fixture(.., 1_000, 100) → 10 row groups; html has 1,000 `<tr>` in <tbody>
    // and no truncation notice.
}

#[test]
fn preview_stops_at_the_row_budget() {
    // write_fixture(.., 6_000, 6_000), caps with max_rows 50 → 50 body rows and
    // "Showing first 50 of 6,000 rows."
}

#[test]
fn render_from_reader_reads_a_small_part_of_a_large_file() {
    // write_fixture(.., 300_000, 300_000); counting reader; render with Caps::default()
    // (5 columns → 5,000 rows); assert bytes_read < file_len / 4.
}

#[test]
fn render_from_reader_rejects_a_cut_off_file() {
    // copy a fixture's first half to a new file → render_parquet Err contains
    // "Can't read this Parquet file:"
}

#[test]
fn render_parquet_refuses_oversized_column_chunks() {
    // fixture with 1,000 rows; caps with max_column_chunk_bytes = 1 → Err contains
    // "declares a column larger than MDViewer will preview"
}
```

- [ ] **Step 3: Run** `cargo test parquet_view` — Expected: FAIL.

- [ ] **Step 4: Implement `render_from_reader`.**
  1. `reader.len()` below 12 → error. Otherwise `get_bytes(len - 8, 8)` → `check_footer`.
  2. `SerializedFileReader::new(reader)`.
  3. From metadata:
     - `total_rows = file_metadata().num_rows()`.
     - Columns: `(name, type_label)` for each top-level field of `schema_descr().root_schema().get_fields()`.
     - `codecs`: the distinct `codec_name` values in row group 0, in column order.
     - `check_column_chunks` over every row group's `columns()[i].uncompressed_size()`. My call: check every row group, not just the first. It is still metadata only, so it costs nothing, and it also covers previews that span row groups.
  4. `n = rows_to_show(..)`. Iterate `get_row_iter(None)` up to `n` rows, map each `row.get_column_iter()` value through `format_field` then `truncate_cell`. On an `Err` row, record `read_error` and stop, keeping the rows read so far.
  5. Return `preview_html`.
  
  `render_parquet` opens the file with `File::open` and prefixes every error with `Can't read this Parquet file: `.

- [ ] **Step 5: Run** `cargo test parquet_view` — Expected: PASS. Note the bounded-read ratio in the commit body.

- [ ] **Step 6: Gate, then commit** `Read Parquet previews row by row without loading the file`.

---

### Task 7: Hook into `render_file`

**Files:**
- Modify: `src-tauri/src/commands.rs` (`render_file_sync`, ~line 250; tests module near the xlsx `render_file` test, ~line 1840)

**Interfaces:**
- Consumes: `parquet_view::{is_parquet_path, render_parquet, Caps}`, `parquet_view::fixtures::write_fixture`.

- [ ] **Step 1: Write the failing tests** in `commands.rs` tests:

```rust
#[test]
fn render_file_renders_parquet_as_a_table() {
    // write_fixture(dir/"cur.parquet", 10, 10); render_file_sync(path, None, None, None)
    // html contains `class="sheet-summary"` and "line_item_unblended_cost";
    // html does not contain "Can't preview"; out.stamp.is_some()
}

#[test]
fn render_file_parquet_honors_the_stamp() {
    // first = render_file_sync(path, ..None); second = render_file_sync(path, .., first.stamp)
    // second.html.is_none()
}
```

- [ ] **Step 2: Run** `cargo test render_file_` — Expected: the first test FAILS ("Can't preview this file type").

- [ ] **Step 3: Implement.** Insert the Parquet arm after the stamp early return and before `let bytes = std::fs::read(&p)…`, exactly as in the spec:
  - It renders with `render_parquet(&p, &Caps::default())?`.
  - It computes `stable_stamp(before, current_stamp(&p))`.
  - It returns `RenderedFile { html: Some(html), path, raw, stamp }`.
  
  Add a one-line comment saying why it must precede the whole-file read.

- [ ] **Step 4: Run** `cargo test render_file_` — Expected: PASS.

- [ ] **Step 5: Gate, then commit** `Render Parquet files without reading them whole`.

---

### Task 8: Frontend and MCP allowlist

**Files:**
- Modify: `ui/filetype.js:7`, `ui/filetype.test.js` (~line 56)
- Modify: `ui/styles.css` (after `.sheet-body th`, ~line 1830; the `.sheet-truncated, .sheet-empty` rule ~line 1837)
- Modify: `src-tauri/src/mcp.rs` (`SHEET_EXTS` line 195, the tool descriptions lines 98 and 102, the `viewable_path_allowlists_…` test ~line 759)

- [ ] **Step 1: Write the failing tests.**
  - `ui/filetype.test.js`: `assert.equal(viewKind("cur-00001.snappy.parquet"), "sheet"); assert.equal(viewKind("A.PARQUET"), "sheet");`
  - `mcp.rs`: add `"s.parquet"` and `"S.PARQUET"` to the viewable list.

- [ ] **Step 2: Run** `node --test ui/filetype.test.js` and `cargo test viewable_path` — Expected: FAIL.

- [ ] **Step 3: Implement.**
  - `SHEET_EXT = /\.(xlsx|xlsm|xlsb|xls|ods|parquet)$/i`.
  - `SHEET_EXTS: [&str; 6]` adds `"parquet"`.
  - Tool description: "Open a markdown, image, PDF, spreadsheet, Parquet, or 3D model file…".
  - `path` description: "…spreadsheet (.xlsx/.xlsm/.xlsb/.xls/.ods), Parquet table (.parquet), or 3D model…".
  - CSS:
    - `.sheet-body .col-type { display: block; font-size: 0.8em; font-weight: 400; color: var(--sidebar-muted); }`.
    - Add `.sheet-summary` to the existing `.sheet-truncated, .sheet-empty` color rule, with `font-style: normal` and `margin: 0 0 8px`.

- [ ] **Step 4: Run** both test commands — Expected: PASS. Confirm the `@media print` block's `.sheet-body, .sheet-body *` rule covers `.col-type` and `.sheet-summary` (no new print rule should be needed).

- [ ] **Step 5: Gate, then commit** `Open Parquet files as sheet tabs and allow them over MCP`. Frontend edits need `cargo build` before the app shows them.

---

### Task 9: Docs, security review and manual check

**Files:**
- Modify: `README.md` (Features list; the spreadsheets paragraph ~line 168)
- Modify: `CHANGELOG.md` (an `## [Unreleased]` section above `## [1.25.1]`)
- Modify: `CLAUDE.md`

- [ ] **Step 1: Docs.**
  - README: Parquet in Features and file types. Say that it shows a preview of the first rows with a row count, and that it doesn't search or page through the whole file.
  - CHANGELOG: one user-facing "Added" bullet.
  - CLAUDE.md:
    - Stack: "MSRV 1.80" → "MSRV 1.88"; add the `parquet` crate.
    - File layout: a `parquet_view.rs` line.
    - Architecture: a "Parquet files" bullet covering the pre-read hook, caps, the `sheet` view kind and the MCP allowlist.
    - "Things that took hours": an entry next to the xlsx one. It names the arm that must precede `std::fs::read`, the 2 GiB per-column-chunk backstop, and the gap (page headers can disagree with the footer, so the worst case is running out of memory on a file the user opened) as defense in depth, not a bound.

- [ ] **Step 2: Security review.** Dispatch the `security-reviewer` agent on `git diff main...HEAD`. Fix every confirmed finding in its own commit with a test.

- [ ] **Step 3: Manual check in the built app.**
  1. Ask the user to quit any installed MDViewer first (single-instance lock).
  2. Back up `~/Library/Application Support/com.mdviewer.app/recent.json` before launching, and restore it afterwards.
  3. `cargo build`, then `cargo run -- <folder with a real CUR export or a 300,000-row fixture>`.
  4. Confirm:
     - The table and summary render, and the window stays responsive while a large file opens.
     - ⌘F finds a value.
     - A tab switch and switching back repaints instantly.
     - Rewriting the file live-reloads it.
     - HTML export and PDF export produce readable output.
     - A text file renamed `.parquet` shows the error message.

- [ ] **Step 4: Full gate, then commit** `Document the Parquet viewer`.
