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
}
