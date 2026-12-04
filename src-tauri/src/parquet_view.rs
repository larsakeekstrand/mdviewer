use crate::code::escape_html;
use parquet::basic::{ConvertedType, LogicalType, TimeUnit, Type as PhysicalType};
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
}

impl Default for Caps {
    fn default() -> Self {
        Self {
            max_total_cells: 200_000,
            max_rows: 5_000,
            max_cell_chars: 32_767,
            max_footer_bytes: 64 * 1024 * 1024,
            max_column_chunk_bytes: 2 * 1024 * 1024 * 1024,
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

#[cfg(test)]
mod tests {
    use super::*;
    use parquet::data_type::{ByteArray, Decimal};
    use parquet::record::{Field, Row};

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
}
