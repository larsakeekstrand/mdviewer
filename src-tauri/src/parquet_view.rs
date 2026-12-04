use crate::code::escape_html;
use crate::parquet_footer::{check_schema, SchemaLimits};
use parquet::basic::{ConvertedType, LogicalType, TimeUnit, Type as PhysicalType};
use parquet::file::reader::{ChunkReader, FileReader, SerializedFileReader};
use parquet::record::Field;
use parquet::schema::types::Type;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct Caps {
    pub max_total_cells: usize,
    pub max_rows: usize,
    pub max_cell_chars: usize,
    pub max_footer_bytes: u64,
    pub max_column_chunk_bytes: u64,
    pub max_schema_depth: usize,
    pub max_schema_elements: usize,
    pub max_leaf_path_total: u64,
}

impl Default for Caps {
    fn default() -> Self {
        Self {
            max_total_cells: 200_000,
            max_rows: 5_000,
            max_cell_chars: 32_767,
            max_footer_bytes: 64 * 1024 * 1024,
            max_column_chunk_bytes: 2 * 1024 * 1024 * 1024,
            max_schema_depth: 64,
            max_schema_elements: 100_000,
            max_leaf_path_total: 1_000_000,
        }
    }
}

impl Caps {
    fn schema_limits(&self) -> SchemaLimits {
        SchemaLimits {
            max_schema_depth: self.max_schema_depth,
            max_schema_elements: self.max_schema_elements,
            max_leaf_path_total: self.max_leaf_path_total,
        }
    }
}

pub fn is_parquet_path(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("parquet"))
}

pub fn rows_to_show(total_rows: u64, columns: usize, caps: &Caps) -> usize {
    if total_rows == 0 {
        return 0;
    }
    let by_cells = caps.max_total_cells / columns.max(1);
    let budget = caps.max_rows.min(by_cells).max(1);
    usize::try_from(total_rows).map_or(budget, |t| budget.min(t))
}

pub fn format_field(f: &Field) -> String {
    match f {
        Field::Null => String::new(),
        Field::Str(s) => s.clone(),
        Field::Bytes(b) => bytes_text(b).map_or_else(|| bytes_label(b), str::to_string),
        other => format_nested(other),
    }
}

fn bytes_text(b: &parquet::data_type::ByteArray) -> Option<&str> {
    let s = std::str::from_utf8(b.data()).ok()?;
    s.chars()
        .all(|c| !c.is_control() || c == '\t' || c == '\n')
        .then_some(s)
}

fn bytes_label(b: &parquet::data_type::ByteArray) -> String {
    format!("<{} bytes>", b.len())
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn format_nested(f: &Field) -> String {
    match f {
        Field::Null => "null".to_string(),
        Field::Bool(v) => v.to_string(),
        Field::Byte(v) => v.to_string(),
        Field::Short(v) => v.to_string(),
        Field::Int(v) => v.to_string(),
        Field::Long(v) => v.to_string(),
        Field::UByte(v) => v.to_string(),
        Field::UShort(v) => v.to_string(),
        Field::UInt(v) => v.to_string(),
        Field::ULong(v) => v.to_string(),
        Field::Float16(v) => f32::from(*v).to_string(),
        Field::Float(v) => v.to_string(),
        Field::Double(v) => v.to_string(),
        Field::Decimal(_)
        | Field::Date(_)
        | Field::TimeMillis(_)
        | Field::TimeMicros(_)
        | Field::TimestampMillis(_)
        | Field::TimestampMicros(_) => f.to_string(),
        Field::Str(s) => quote(s),
        Field::Bytes(b) => match bytes_text(b) {
            Some(s) => quote(s),
            None => bytes_label(b),
        },
        Field::Group(row) => {
            let parts: Vec<String> = row
                .get_column_iter()
                .map(|(k, v)| format!("{}: {}", quote(k), format_nested(v)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
        Field::ListInternal(l) => {
            let parts: Vec<String> = l.elements().iter().map(format_nested).collect();
            format!("[{}]", parts.join(", "))
        }
        Field::MapInternal(m) => {
            let parts: Vec<String> = m
                .entries()
                .iter()
                .map(|(k, v)| format!("{}: {}", format_nested(k), format_nested(v)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

pub fn truncate_cell(s: String, max_chars: usize) -> (String, bool) {
    match s.char_indices().nth(max_chars) {
        Some((i, _)) => (s[..i].to_string(), true),
        None => (s, false),
    }
}

pub fn type_label(t: &Type) -> String {
    let info = t.get_basic_info();
    if t.is_group() {
        return match (info.logical_type_ref(), info.converted_type()) {
            (Some(LogicalType::List), _) | (_, ConvertedType::LIST) => "list",
            (Some(LogicalType::Map), _)
            | (_, ConvertedType::MAP)
            | (_, ConvertedType::MAP_KEY_VALUE) => "map",
            _ => "struct",
        }
        .to_string();
    }
    let unit = |u: &TimeUnit| match u {
        TimeUnit::MILLIS => "ms",
        TimeUnit::MICROS => "us",
        TimeUnit::NANOS => "ns",
    };
    if let Some(lt) = info.logical_type_ref() {
        match lt {
            LogicalType::String | LogicalType::Enum => return "string".into(),
            LogicalType::Json => return "json".into(),
            LogicalType::Uuid => return "uuid".into(),
            LogicalType::Float16 => return "float16".into(),
            LogicalType::Date => return "date".into(),
            LogicalType::Decimal(d) => return format!("decimal({},{})", d.precision, d.scale),
            LogicalType::Integer(i) => {
                let u = if i.is_signed { "" } else { "u" };
                return format!("{u}int{}", i.bit_width);
            }
            LogicalType::Time(t) => return format!("time({})", unit(&t.unit)),
            LogicalType::Timestamp(t) => {
                let utc = if t.is_adjusted_to_u_t_c { ", UTC" } else { "" };
                return format!("timestamp({}{utc})", unit(&t.unit));
            }
            _ => {}
        }
    }
    match info.converted_type() {
        ConvertedType::UTF8 => return "string".into(),
        ConvertedType::DECIMAL => {
            return format!("decimal({},{})", t.get_precision(), t.get_scale());
        }
        ConvertedType::DATE => return "date".into(),
        ConvertedType::TIMESTAMP_MILLIS => return "timestamp(ms)".into(),
        ConvertedType::TIMESTAMP_MICROS => return "timestamp(us)".into(),
        _ => {}
    }
    match t.get_physical_type() {
        PhysicalType::BOOLEAN => "bool".into(),
        PhysicalType::INT32 => "int32".into(),
        PhysicalType::INT64 => "int64".into(),
        PhysicalType::INT96 => "timestamp".into(),
        PhysicalType::FLOAT => "float".into(),
        PhysicalType::DOUBLE => "double".into(),
        PhysicalType::BYTE_ARRAY => "binary".into(),
        PhysicalType::FIXED_LEN_BYTE_ARRAY => match t {
            Type::PrimitiveType { type_length, .. } => format!("fixed({type_length})"),
            Type::GroupType { .. } => unreachable!(),
        },
    }
}

#[derive(Debug, Clone)]
pub struct Preview {
    pub total_rows: u64,
    pub codecs: Vec<String>,
    pub columns: Vec<(String, String)>,
    pub rows: Vec<Vec<String>>,
    pub cells_truncated: bool,
    pub read_error: Option<String>,
}

pub fn group_digits(n: u64) -> String {
    let digits = n.to_string().into_bytes();
    let first = digits.len() % 3;
    let mut groups: Vec<&[u8]> = Vec::new();
    if first > 0 {
        groups.push(&digits[..first]);
    }
    groups.extend(digits[first..].chunks(3));
    let groups: Vec<&str> = groups
        .into_iter()
        .map(|g| std::str::from_utf8(g).unwrap_or_default())
        .collect();
    groups.join(",")
}

fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", group_digits(n), if n == 1 { one } else { many })
}

fn notice(text: &str) -> String {
    format!("<p class=\"sheet-truncated\">{}</p>", escape_html(text))
}

pub fn preview_html(p: &Preview) -> String {
    let mut summary = format!(
        "{} · {}",
        plural(p.total_rows, "row", "rows"),
        plural(p.columns.len() as u64, "column", "columns")
    );
    if !p.codecs.is_empty() {
        summary.push_str(" · ");
        summary.push_str(&p.codecs.join(", "));
    }
    let mut out = format!("<p class=\"sheet-summary\">{}</p>", escape_html(&summary));

    if (p.rows.len() as u64) < p.total_rows {
        out.push_str(&notice(&format!(
            "Showing first {} of {} rows.",
            group_digits(p.rows.len() as u64),
            group_digits(p.total_rows)
        )));
    }
    if p.cells_truncated {
        out.push_str(&notice("Some long values are cut short."));
    }
    if let Some(e) = &p.read_error {
        out.push_str(&notice(&format!(
            "Stopped after {} rows: {e}",
            group_digits(p.rows.len() as u64)
        )));
    }

    out.push_str("<table><thead><tr>");
    for (name, ty) in &p.columns {
        out.push_str(&format!(
            "<th>{}<span class=\"col-type\">{}</span></th>",
            escape_html(name),
            escape_html(ty)
        ));
    }
    out.push_str("</tr></thead><tbody>");
    for row in &p.rows {
        out.push_str("<tr>");
        for cell in row {
            out.push_str(&format!("<td>{}</td>", escape_html(cell)));
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody></table>");
    if p.rows.is_empty() {
        out.push_str("<p class=\"sheet-empty\">No rows.</p>");
    }
    out
}

pub fn check_footer(file_len: u64, tail: &[u8; 8], caps: &Caps) -> Result<(), String> {
    match &tail[4..] {
        b"PAR1" => {}
        b"PARE" => return Err("encrypted Parquet files are not supported".to_string()),
        _ => return Err("not a Parquet file".to_string()),
    }
    let footer_len = u64::from(u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]));
    if footer_len + 8 > file_len {
        return Err("the file is cut off or corrupt".to_string());
    }
    if footer_len > caps.max_footer_bytes {
        return Err("its metadata is too large to preview".to_string());
    }
    Ok(())
}

pub fn check_column_chunks(uncompressed_sizes: &[i64], caps: &Caps) -> Result<(), String> {
    let too_big = |&s: &i64| u64::try_from(s).map_or(true, |s| s > caps.max_column_chunk_bytes);
    if uncompressed_sizes.iter().any(too_big) {
        return Err(
            "This Parquet file declares a column larger than MDViewer will preview".to_string(),
        );
    }
    Ok(())
}

pub fn codec_name(c: parquet::basic::Compression) -> &'static str {
    use parquet::basic::Compression as C;
    match c {
        C::UNCOMPRESSED => "uncompressed",
        C::SNAPPY => "snappy",
        C::GZIP(_) => "gzip",
        C::LZO => "lzo",
        C::BROTLI(_) => "brotli",
        C::LZ4 | C::LZ4_RAW => "lz4",
        C::ZSTD(_) => "zstd",
    }
}

pub fn render_parquet(path: &Path, caps: &Caps) -> Result<String, String> {
    let prefix = |e: String| format!("Can't read this Parquet file: {e}");
    let file = std::fs::File::open(path).map_err(|e| prefix(e.to_string()))?;
    render_from_reader(file, caps).map_err(prefix)
}

fn render_from_reader<R: ChunkReader + 'static>(reader: R, caps: &Caps) -> Result<String, String> {
    let len = reader.len();
    if len < 12 {
        return Err("not a Parquet file".to_string());
    }
    let tail: [u8; 8] = reader
        .get_bytes(len - 8, 8)
        .map_err(|e| e.to_string())?
        .as_ref()
        .try_into()
        .map_err(|_| "the file is cut off or corrupt".to_string())?;
    check_footer(len, &tail, caps)?;
    let footer_len = u64::from(u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]));
    let footer = reader
        .get_bytes(len - 8 - footer_len, footer_len as usize)
        .map_err(|e| e.to_string())?;
    check_schema(&footer, &caps.schema_limits())?;

    let file = SerializedFileReader::new(reader).map_err(|e| e.to_string())?;
    let meta = file.metadata();
    let total_rows = u64::try_from(meta.file_metadata().num_rows()).unwrap_or(0);
    let columns: Vec<(String, String)> = meta
        .file_metadata()
        .schema_descr()
        .root_schema()
        .get_fields()
        .iter()
        .map(|f| (f.name().to_string(), type_label(f)))
        .collect();
    let mut codecs: Vec<String> = Vec::new();
    if let Some(group) = meta.row_groups().first() {
        for c in group.columns() {
            let name = codec_name(c.compression()).to_string();
            if !codecs.contains(&name) {
                codecs.push(name);
            }
        }
    }
    let sizes: Vec<i64> = meta
        .row_groups()
        .iter()
        .flat_map(|g| g.columns().iter().map(|c| c.uncompressed_size()))
        .collect();
    check_column_chunks(&sizes, caps)?;

    let n = rows_to_show(total_rows, columns.len(), caps);
    let mut rows = Vec::with_capacity(n);
    let mut cells_truncated = false;
    let mut read_error = None;
    for row in file.get_row_iter(None).map_err(|e| e.to_string())?.take(n) {
        match row {
            Ok(row) => rows.push(
                row.get_column_iter()
                    .map(|(_, f)| {
                        let (text, cut) = truncate_cell(format_field(f), caps.max_cell_chars);
                        cells_truncated |= cut;
                        text
                    })
                    .collect(),
            ),
            Err(e) => {
                read_error = Some(e.to_string());
                break;
            }
        }
    }

    Ok(preview_html(&Preview {
        total_rows,
        codecs,
        columns,
        rows,
        cells_truncated,
        read_error,
    }))
}

#[cfg(test)]
pub(crate) mod fixtures {
    use arrow_array::builder::{Int64Builder, ListBuilder, MapBuilder, StringBuilder};
    use arrow_array::{
        ArrayRef, Decimal128Array, RecordBatch, StringArray, TimestampMillisecondArray,
    };
    use parquet::arrow::ArrowWriter;
    use parquet::basic::{Compression, ZstdLevel};
    use parquet::file::properties::WriterProperties;
    use std::fs::File;
    use std::path::Path;
    use std::sync::Arc;

    fn batch(start: usize, n: usize) -> RecordBatch {
        let ts = TimestampMillisecondArray::from(
            (start..start + n)
                .map(|i| 1_700_000_000_000 + i as i64 * 1000)
                .collect::<Vec<_>>(),
        )
        .with_timezone("UTC");
        let cost = Decimal128Array::from(
            (start..start + n)
                .map(|i| (i % 100_000) as i128 * 12345)
                .collect::<Vec<_>>(),
        )
        .with_precision_and_scale(38, 10)
        .unwrap();
        let svc = StringArray::from(
            (start..start + n)
                .map(|i| (i % 7 != 6).then(|| format!("AmazonEC2-{}", i % 37)))
                .collect::<Vec<_>>(),
        );
        let mut ids = ListBuilder::new(Int64Builder::new());
        let mut tags = MapBuilder::new(None, StringBuilder::new(), StringBuilder::new());
        for _ in 0..n {
            ids.append_value([Some(1), Some(2), Some(3)]);
            tags.keys().append_value("Team");
            tags.values().append_value("web");
            tags.keys().append_value("Env");
            tags.values().append_value("prod");
            tags.append(true).unwrap();
        }
        RecordBatch::try_from_iter_with_nullable(vec![
            ("line_item_usage_start_date", Arc::new(ts) as ArrayRef, true),
            ("line_item_unblended_cost", Arc::new(cost) as ArrayRef, true),
            ("product_servicecode", Arc::new(svc) as ArrayRef, true),
            ("ids", Arc::new(ids.finish()) as ArrayRef, true),
            ("resource_tags", Arc::new(tags.finish()) as ArrayRef, true),
        ])
        .unwrap()
    }

    pub fn write_fixture(path: &Path, rows: usize, rows_per_group: usize) {
        let props = WriterProperties::builder()
            .set_compression(Compression::ZSTD(ZstdLevel::default()))
            .set_data_page_size_limit(64 * 1024)
            .set_dictionary_page_size_limit(64 * 1024)
            .build();
        let mut writer = ArrowWriter::try_new(
            File::create(path).unwrap(),
            batch(0, 0).schema(),
            Some(props),
        )
        .unwrap();
        for start in (0..rows).step_by(rows_per_group.max(1)) {
            let n = rows_per_group.min(rows - start);
            writer.write(&batch(start, n)).unwrap();
            writer.flush().unwrap();
        }
        writer.close().unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parquet::data_type::{ByteArray, Decimal};
    use parquet::record::{Field, Row};
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
    use std::sync::Arc;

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
        assert_eq!(rows_to_show(1_000_000, 3, &c), 5_000);
        assert_eq!(rows_to_show(4_812_907, 150, &c), 1_333);
        assert_eq!(rows_to_show(10, 150, &c), 10);
        assert_eq!(rows_to_show(0, 150, &c), 0);
        assert_eq!(rows_to_show(50, 300_000, &c), 1);
        assert_eq!(rows_to_show(50, 0, &c), 50);
    }

    #[test]
    fn format_field_scalars() {
        assert_eq!(format_field(&Field::Null), "");
        assert_eq!(format_field(&Field::Str("AmazonEC2".into())), "AmazonEC2");
        assert_eq!(format_field(&Field::Bool(true)), "true");
        assert_eq!(format_field(&Field::Long(-42)), "-42");
        assert_eq!(
            format_field(&Field::ULong(u64::MAX)),
            "18446744073709551615"
        );
        assert_eq!(format_field(&Field::Double(0.0)), "0");
        assert_eq!(format_field(&Field::Double(0.25)), "0.25");
        assert_eq!(format_field(&Field::Float(1.5)), "1.5");
        assert_eq!(format_field(&Field::Double(f64::NAN)), "NaN");
        assert_eq!(
            format_field(&Field::Decimal(Decimal::from_i64(12345, 38, 10))),
            "0.0000012345"
        );
        assert_eq!(
            format_field(&Field::TimestampMillis(1_700_000_001_000)),
            "2023-11-14 22:13:21.000 +00:00"
        );
        assert_eq!(
            format_field(&Field::Date(19_675)),
            Field::Date(19_675).to_string()
        );
    }

    #[test]
    fn format_field_shows_utf8_bytes_as_text() {
        assert_eq!(
            format_field(&Field::Bytes(ByteArray::from("us-east-1"))),
            "us-east-1"
        );
        assert_eq!(
            format_field(&Field::Bytes(ByteArray::from(vec![0u8, 159, 146, 150]))),
            "<4 bytes>"
        );
    }

    #[test]
    fn format_field_renders_groups_as_compact_json_like_text() {
        let row = Row::new(vec![
            ("Team".into(), Field::Str("web".into())),
            ("Count".into(), Field::Int(3)),
            ("Note".into(), Field::Null),
            ("Q".into(), Field::Str("a\"b\\c".into())),
        ]);
        assert_eq!(
            format_field(&Field::Group(row)),
            r#"{"Team": "web", "Count": 3, "Note": null, "Q": "a\"b\\c"}"#
        );
    }

    #[test]
    fn truncate_cell_cuts_on_char_boundaries() {
        assert_eq!(truncate_cell("abc".into(), 5), ("abc".into(), false));
        assert_eq!(truncate_cell("åäöü".into(), 2), ("åä".into(), true));
        assert_eq!(truncate_cell("😀😀".into(), 1), ("😀".into(), true));
    }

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
        assert_eq!(
            labels,
            [
                "string",
                "string",
                "binary",
                "int64",
                "int8",
                "uint64",
                "decimal(38,10)",
                "date",
                "timestamp(ms, UTC)",
                "timestamp(us)",
                "timestamp",
                "double",
                "bool",
                "fixed(4)",
                "map",
                "list",
                "struct",
            ]
        );
    }

    fn preview(total: u64, rows: usize) -> Preview {
        Preview {
            total_rows: total,
            codecs: vec!["zstd".into()],
            columns: vec![
                ("service".into(), "string".into()),
                ("cost".into(), "decimal(38,10)".into()),
            ],
            rows: (0..rows)
                .map(|i| vec![format!("svc{i}"), "1.5".into()])
                .collect(),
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
        assert!(
            html.contains(r#"<p class="sheet-summary">2 rows · 2 columns · zstd</p>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<th>service<span class="col-type">string</span></th>"#),
            "{html}"
        );
        assert!(html.contains("<td>svc1</td>"), "{html}");
        assert!(!html.contains("sheet-truncated"), "{html}");
    }

    #[test]
    fn preview_html_notices_every_cut() {
        let mut p = preview(4_812_907, 3);
        p.cells_truncated = true;
        p.read_error = Some("corrupt page".into());
        let html = preview_html(&p);
        assert!(
            html.contains("Showing first 3 of 4,812,907 rows."),
            "{html}"
        );
        assert!(html.contains("Some long values are cut short."), "{html}");
        assert!(
            html.contains("Stopped after 3 rows: corrupt page"),
            "{html}"
        );
        assert_eq!(html.matches("sheet-truncated").count(), 3, "{html}");
    }

    #[test]
    fn preview_html_empty_file() {
        let html = preview_html(&preview(0, 0));
        assert!(html.contains("<thead>"), "{html}");
        assert!(
            html.contains(r#"<p class="sheet-empty">No rows.</p>"#),
            "{html}"
        );
    }

    #[test]
    fn preview_html_singular_summary_without_codecs() {
        let mut p = preview(1, 1);
        p.codecs.clear();
        p.columns.truncate(1);
        p.rows[0].truncate(1);
        let html = preview_html(&p);
        assert!(
            html.contains(r#"<p class="sheet-summary">1 row · 1 column</p>"#),
            "{html}"
        );
    }

    #[test]
    fn preview_html_escapes_untrusted_text() {
        let mut p = preview(1, 1);
        p.columns[0].0 = "<img src=x onerror=alert(1)>".into();
        p.rows[0][0] = "<script>x</script>".into();
        let html = preview_html(&p);
        assert!(
            !html.contains("<img") && !html.contains("<script>"),
            "{html}"
        );
        assert!(html.contains("&lt;script&gt;"), "{html}");
    }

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
        assert!(check_footer(1_000, &tail(100, b"PK\x03\x04"), &c)
            .unwrap_err()
            .contains("not a Parquet file"));
        assert!(check_footer(1_000, &tail(100, b"PARE"), &c)
            .unwrap_err()
            .contains("encrypted"));
        assert!(check_footer(50, &tail(100, b"PAR1"), &c)
            .unwrap_err()
            .contains("cut off or corrupt"));
        assert!(check_footer(u64::MAX, &tail(u32::MAX, b"PAR1"), &c)
            .unwrap_err()
            .contains("too large"));
    }

    #[test]
    fn check_column_chunks_refuses_oversized_columns_only() {
        let c = Caps::default();
        assert!(check_column_chunks(&[1 << 20, 900 << 20, 2 << 30], &c).is_ok());
        let err = check_column_chunks(&[1 << 20, (2 << 30) + 1], &c).unwrap_err();
        assert!(
            err.contains("declares a column larger than MDViewer will preview"),
            "{err}"
        );
        assert!(check_column_chunks(&[-1], &c).is_err());
    }

    #[test]
    fn codec_name_is_short_and_lowercase() {
        use parquet::basic::{Compression, ZstdLevel};
        assert_eq!(codec_name(Compression::ZSTD(ZstdLevel::default())), "zstd");
        assert_eq!(codec_name(Compression::SNAPPY), "snappy");
        assert_eq!(codec_name(Compression::UNCOMPRESSED), "uncompressed");
    }

    static TEMP_COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let n = TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "mdviewer_parquet_test_{}_{name}_{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn fixture(&self, rows: usize, rows_per_group: usize) -> std::path::PathBuf {
            let path = self.0.join("cur.parquet");
            fixtures::write_fixture(&path, rows, rows_per_group);
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn body_rows(html: &str) -> usize {
        let body = html.split("<tbody>").nth(1).unwrap();
        body.matches("<tr>").count()
    }

    #[test]
    fn fixture_round_trip_renders_types_and_values() {
        let dir = TempDir::new("round_trip");
        let html = render_parquet(&dir.fixture(10, 1_000), &Caps::default()).unwrap();
        assert!(html.contains("10 rows · 5 columns · zstd"), "{html}");
        assert!(
            html.contains(
                r#"<th>line_item_usage_start_date<span class="col-type">timestamp(ms, UTC)</span></th>"#
            ),
            "{html}"
        );
        assert!(html.contains("decimal(38,10)"), "{html}");
        assert!(html.contains("<td>[1, 2, 3]</td>"), "{html}");
        assert!(
            html.contains(r#"<td>{"Team": "web", "Env": "prod"}</td>"#),
            "{html}"
        );
        assert!(html.contains("<td></td>"), "{html}");
        assert!(!html.contains("sheet-truncated"), "{html}");
    }

    #[test]
    fn renders_empty_file_with_header_and_no_rows() {
        let dir = TempDir::new("empty");
        let html = render_parquet(&dir.fixture(0, 1_000), &Caps::default()).unwrap();
        assert!(html.contains("0 rows"), "{html}");
        assert!(html.contains("<thead>"), "{html}");
        assert!(html.contains("No rows."), "{html}");
    }

    #[test]
    fn preview_spans_small_row_groups() {
        let dir = TempDir::new("small_groups");
        let path = dir.fixture(1_000, 100);
        let reader =
            parquet::file::reader::SerializedFileReader::new(std::fs::File::open(&path).unwrap())
                .unwrap();
        use parquet::file::reader::FileReader;
        assert_eq!(reader.metadata().num_row_groups(), 10);
        let html = render_parquet(&path, &Caps::default()).unwrap();
        assert_eq!(body_rows(&html), 1_000);
        assert!(!html.contains("sheet-truncated"), "{html}");
    }

    #[test]
    fn preview_stops_at_the_row_budget() {
        let dir = TempDir::new("row_budget");
        let caps = Caps {
            max_rows: 50,
            ..Caps::default()
        };
        let html = render_parquet(&dir.fixture(6_000, 6_000), &caps).unwrap();
        assert_eq!(body_rows(&html), 50);
        assert!(html.contains("Showing first 50 of 6,000 rows."), "{html}");
    }

    struct Counting(std::fs::File, Arc<AtomicU64>);

    impl parquet::file::reader::Length for Counting {
        fn len(&self) -> u64 {
            self.0.len()
        }
    }

    impl parquet::file::reader::ChunkReader for Counting {
        type T = CountingRead;

        fn get_read(&self, start: u64) -> parquet::errors::Result<Self::T> {
            Ok(CountingRead(self.0.get_read(start)?, self.1.clone()))
        }

        fn get_bytes(&self, start: u64, length: usize) -> parquet::errors::Result<bytes::Bytes> {
            self.1.fetch_add(length as u64, AtomicOrdering::SeqCst);
            self.0.get_bytes(start, length)
        }
    }

    struct CountingRead(
        <std::fs::File as parquet::file::reader::ChunkReader>::T,
        Arc<AtomicU64>,
    );

    impl std::io::Read for CountingRead {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.0.read(buf)?;
            self.1.fetch_add(n as u64, AtomicOrdering::SeqCst);
            Ok(n)
        }
    }

    #[test]
    fn render_from_reader_reads_a_small_part_of_a_large_file() {
        let dir = TempDir::new("bounded_read");
        let path = dir.fixture(300_000, 300_000);
        let file_len = std::fs::metadata(&path).unwrap().len();
        let read = Arc::new(AtomicU64::new(0));
        let reader = Counting(std::fs::File::open(&path).unwrap(), read.clone());
        let html = render_from_reader(reader, &Caps::default()).unwrap();
        assert_eq!(body_rows(&html), 5_000);
        let bytes_read = read.load(AtomicOrdering::SeqCst);
        eprintln!("bounded read: {bytes_read} of {file_len} bytes");
        assert!(bytes_read < file_len / 4, "{bytes_read} of {file_len}");
    }

    #[test]
    fn render_from_reader_rejects_a_cut_off_file() {
        let dir = TempDir::new("cut_off");
        let bytes = std::fs::read(dir.fixture(1_000, 1_000)).unwrap();
        let cut = dir.0.join("cut.parquet");
        std::fs::write(&cut, &bytes[..bytes.len() / 2]).unwrap();
        let err = render_parquet(&cut, &Caps::default()).unwrap_err();
        assert!(err.contains("Can't read this Parquet file:"), "{err}");
    }

    fn write_nested_schema(path: &std::path::Path, depth: usize) {
        use parquet::file::properties::WriterProperties;
        use parquet::file::writer::SerializedFileWriter;
        let mut schema = String::from("required int32 leaf;");
        for i in (0..depth).rev() {
            schema = format!("required group g{i} {{ {schema} }}");
        }
        let schema =
            parquet::schema::parser::parse_message_type(&format!("message m {{ {schema} }}"))
                .unwrap();
        let writer = SerializedFileWriter::new(
            std::fs::File::create(path).unwrap(),
            Arc::new(schema),
            Arc::new(WriterProperties::builder().build()),
        )
        .unwrap();
        writer.close().unwrap();
    }

    fn crafted_file(path: &std::path::Path, depth: usize, leaves: usize) {
        fn varint(out: &mut Vec<u8>, mut v: u64) {
            while v >= 0x80 {
                out.push((v as u8 & 0x7f) | 0x80);
                v >>= 7;
            }
            out.push(v as u8);
        }
        let mut m = vec![0x15, 0x02, 0x19, 0xFC];
        varint(&mut m, (depth + leaves + 1) as u64);
        m.extend([0x48, 0x01, b'r', 0x15, 0x02, 0x00]);
        for i in 0..depth {
            let kids = if i + 1 == depth { leaves } else { 1 };
            m.extend([0x35, 0x00, 0x18, 0x01, b'a', 0x15]);
            varint(&mut m, (kids as u64) << 1);
            m.push(0x00);
        }
        for _ in 0..leaves {
            m.extend([0x15, 0x02, 0x25, 0x00, 0x18, 0x01, b'a', 0x00]);
        }
        m.extend([0x16, 0x00, 0x19, 0x0C, 0x00]);
        let mut f = b"PAR1".to_vec();
        f.extend(&m);
        f.extend((m.len() as u32).to_le_bytes());
        f.extend(b"PAR1");
        std::fs::write(path, f).unwrap();
    }

    #[test]
    fn render_parquet_refuses_a_stack_overflowing_schema_chain() {
        let dir = TempDir::new("crafted_chain");
        let path = dir.0.join("chain.parquet");
        crafted_file(&path, 4_000, 1);
        assert_eq!(
            render_parquet(&path, &Caps::default()).unwrap_err(),
            "Can't read this Parquet file: its schema is nested too deeply to preview"
        );
    }

    #[test]
    fn render_parquet_refuses_quadratic_leaf_paths() {
        let dir = TempDir::new("crafted_wide");
        let path = dir.0.join("wide.parquet");
        crafted_file(&path, 60, 20_000);
        assert_eq!(
            render_parquet(&path, &Caps::default()).unwrap_err(),
            "Can't read this Parquet file: its schema is too large to preview"
        );
        crafted_file(&path, 3, 2);
        assert!(render_parquet(&path, &Caps::default()).is_ok());
    }

    #[test]
    fn render_parquet_refuses_a_deeply_nested_schema() {
        let dir = TempDir::new("deep_schema");
        let path = dir.0.join("deep.parquet");
        write_nested_schema(&path, 100);
        let err = render_parquet(&path, &Caps::default()).unwrap_err();
        assert_eq!(
            err,
            "Can't read this Parquet file: its schema is nested too deeply to preview"
        );
    }

    #[test]
    fn render_parquet_accepts_a_schema_within_the_depth_limit() {
        let dir = TempDir::new("shallow_schema");
        let path = dir.0.join("shallow.parquet");
        write_nested_schema(&path, 10);
        let html = render_parquet(&path, &Caps::default()).unwrap();
        assert!(html.contains("0 rows"), "{html}");
    }

    #[test]
    fn render_parquet_refuses_oversized_column_chunks() {
        let dir = TempDir::new("oversized_chunks");
        let caps = Caps {
            max_column_chunk_bytes: 1,
            ..Caps::default()
        };
        let err = render_parquet(&dir.fixture(1_000, 1_000), &caps).unwrap_err();
        assert!(
            err.contains("declares a column larger than MDViewer will preview"),
            "{err}"
        );
    }
}
