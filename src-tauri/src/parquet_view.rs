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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Millis,
    Micros,
    Nanos,
}

impl Unit {
    fn from_parquet(u: &TimeUnit) -> Self {
        match u {
            TimeUnit::MILLIS => Unit::Millis,
            TimeUnit::MICROS => Unit::Micros,
            TimeUnit::NANOS => Unit::Nanos,
        }
    }

    fn per_second(self) -> i64 {
        match self {
            Unit::Millis => 1_000,
            Unit::Micros => 1_000_000,
            Unit::Nanos => 1_000_000_000,
        }
    }

    fn digits(self) -> usize {
        match self {
            Unit::Millis => 3,
            Unit::Micros => 6,
            Unit::Nanos => 9,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellFormat {
    Plain,
    Timestamp { unit: Unit, utc: bool },
    Time { unit: Unit },
    Uuid,
}

pub fn cell_format(t: &Type) -> CellFormat {
    if t.is_group() {
        return CellFormat::Plain;
    }
    match t.get_basic_info().logical_type_ref() {
        Some(LogicalType::Timestamp(ts)) => CellFormat::Timestamp {
            unit: Unit::from_parquet(&ts.unit),
            utc: ts.is_adjusted_to_u_t_c,
        },
        Some(LogicalType::Time(tm)) => CellFormat::Time {
            unit: Unit::from_parquet(&tm.unit),
        },
        Some(LogicalType::Uuid) => CellFormat::Uuid,
        _ => CellFormat::Plain,
    }
}

struct Out {
    text: String,
    left: usize,
    cut: bool,
}

impl Out {
    fn push(&mut self, s: &str) {
        if self.cut {
            return;
        }
        match s.char_indices().nth(self.left) {
            Some((i, _)) => {
                self.text.push_str(&s[..i]);
                self.left = 0;
                self.cut = true;
            }
            None => {
                self.left -= s.chars().count();
                self.text.push_str(s);
            }
        }
    }

    fn push_quoted(&mut self, s: &str) {
        self.push("\"");
        let mut from = 0;
        for (i, c) in s.char_indices() {
            if self.cut {
                return;
            }
            if c == '"' || c == '\\' {
                self.push(&s[from..i]);
                self.push("\\");
                from = i;
            }
        }
        self.push(&s[from..]);
        self.push("\"");
    }
}

pub fn format_cell(f: &Field, fmt: CellFormat, max_chars: usize) -> (String, bool) {
    let mut out = Out {
        text: String::new(),
        left: max_chars,
        cut: false,
    };
    match (fmt, f) {
        (_, Field::Null) => {}
        (_, Field::Str(s)) => out.push(s),
        (CellFormat::Uuid, Field::Bytes(b)) if b.len() == 16 => out.push(&uuid_text(b.data())),
        (_, Field::Bytes(b)) => match bytes_text(b) {
            Some(s) => out.push(s),
            None => out.push(&bytes_label(b)),
        },
        (CellFormat::Timestamp { unit, utc }, Field::Long(v)) => {
            out.push(&timestamp_text(*v, unit, utc));
        }
        (CellFormat::Timestamp { utc, .. }, Field::TimestampMillis(v)) => {
            out.push(&timestamp_text(*v, Unit::Millis, utc));
        }
        (CellFormat::Timestamp { utc, .. }, Field::TimestampMicros(v)) => {
            out.push(&timestamp_text(*v, Unit::Micros, utc));
        }
        (CellFormat::Time { unit }, Field::Long(v)) => out.push(&time_text(*v, unit)),
        (_, other) => format_nested(other, &mut out),
    }
    (out.text, out.cut)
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

fn uuid_text(b: &[u8]) -> String {
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

const MAX_DECIMAL_DIGITS: i32 = 76;
const MAX_DECIMAL_BYTES: usize = 32;

fn decimal_text(d: &parquet::data_type::Decimal) -> String {
    let (p, s) = (d.precision(), d.scale());
    if p > MAX_DECIMAL_DIGITS
        || !(0..=MAX_DECIMAL_DIGITS).contains(&s)
        || p < s
        || d.data().len() > MAX_DECIMAL_BYTES
    {
        return format!("<decimal({p},{s})>");
    }
    Field::Decimal(d.clone()).to_string()
}

const FIRST_DAY: i64 = -719_528;
const LAST_DAY: i64 = 2_932_896;

fn civil_date(days: i64) -> Option<String> {
    if !(FIRST_DAY..=LAST_DAY).contains(&days) {
        return None;
    }
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

fn clock(seconds_of_day: i64, fraction: i64, unit: Unit) -> String {
    format!(
        "{:02}:{:02}:{:02}.{fraction:0width$}",
        seconds_of_day / 3_600,
        seconds_of_day / 60 % 60,
        seconds_of_day % 60,
        width = unit.digits()
    )
}

fn timestamp_text(v: i64, unit: Unit, utc: bool) -> String {
    let seconds = v.div_euclid(unit.per_second());
    let fraction = v.rem_euclid(unit.per_second());
    let Some(date) = civil_date(seconds.div_euclid(86_400)) else {
        return v.to_string();
    };
    let offset = if utc { " +00:00" } else { "" };
    format!(
        "{date} {}{offset}",
        clock(seconds.rem_euclid(86_400), fraction, unit)
    )
}

fn time_text(v: i64, unit: Unit) -> String {
    if !(0..86_400 * unit.per_second()).contains(&v) {
        return v.to_string();
    }
    clock(v / unit.per_second(), v % unit.per_second(), unit)
}

fn format_nested(f: &Field, out: &mut Out) {
    match f {
        Field::Null => out.push("null"),
        Field::Bool(v) => out.push(&v.to_string()),
        Field::Byte(v) => out.push(&v.to_string()),
        Field::Short(v) => out.push(&v.to_string()),
        Field::Int(v) => out.push(&v.to_string()),
        Field::Long(v) => out.push(&v.to_string()),
        Field::UByte(v) => out.push(&v.to_string()),
        Field::UShort(v) => out.push(&v.to_string()),
        Field::UInt(v) => out.push(&v.to_string()),
        Field::ULong(v) => out.push(&v.to_string()),
        Field::Float16(v) => out.push(&f32::from(*v).to_string()),
        Field::Float(v) => out.push(&v.to_string()),
        Field::Double(v) => out.push(&v.to_string()),
        Field::Decimal(d) => out.push(&decimal_text(d)),
        Field::Date(d) => out.push(&civil_date(i64::from(*d)).unwrap_or_else(|| d.to_string())),
        Field::TimeMillis(v) => out.push(&time_text(i64::from(*v), Unit::Millis)),
        Field::TimeMicros(v) => out.push(&time_text(*v, Unit::Micros)),
        Field::TimestampMillis(v) => out.push(&timestamp_text(*v, Unit::Millis, true)),
        Field::TimestampMicros(v) => out.push(&timestamp_text(*v, Unit::Micros, true)),
        Field::Str(s) => out.push_quoted(s),
        Field::Bytes(b) => match bytes_text(b) {
            Some(s) => out.push_quoted(s),
            None => out.push(&bytes_label(b)),
        },
        Field::Group(row) => {
            out.push("{");
            for (i, (k, v)) in row.get_column_iter().enumerate() {
                if out.cut {
                    return;
                }
                if i > 0 {
                    out.push(", ");
                }
                out.push_quoted(k);
                out.push(": ");
                format_nested(v, out);
            }
            out.push("}");
        }
        Field::ListInternal(l) => {
            out.push("[");
            for (i, v) in l.elements().iter().enumerate() {
                if out.cut {
                    return;
                }
                if i > 0 {
                    out.push(", ");
                }
                format_nested(v, out);
            }
            out.push("]");
        }
        Field::MapInternal(m) => {
            out.push("{");
            for (i, (k, v)) in m.entries().iter().enumerate() {
                if out.cut {
                    return;
                }
                if i > 0 {
                    out.push(", ");
                }
                format_nested(k, out);
                out.push(": ");
                format_nested(v, out);
            }
            out.push("}");
        }
    }
}

const MAX_ERROR_CHARS: usize = 300;

pub fn short_error(e: String) -> String {
    match e.char_indices().nth(MAX_ERROR_CHARS) {
        Some(_) => {
            let keep: String = e.chars().take(MAX_ERROR_CHARS - 1).collect();
            format!("{keep}…")
        }
        None => e,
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
            "Stopped after {}: {e}",
            plural(p.rows.len() as u64, "row", "rows")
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
    if p.total_rows == 0 {
        out.push_str("<p class=\"sheet-empty\">No rows.</p>");
    }
    out
}

fn finish(p: Preview) -> Result<String, String> {
    match (&p.read_error, p.rows.is_empty()) {
        (Some(e), true) => Err(e.clone()),
        _ => Ok(preview_html(&p)),
    }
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
        return Err("it declares a column larger than MDViewer will preview".to_string());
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

    let file = SerializedFileReader::new(reader).map_err(|e| short_error(e.to_string()))?;
    let meta = file.metadata();
    let total_rows = u64::try_from(meta.file_metadata().num_rows()).unwrap_or(0);
    let schema = meta.file_metadata().schema_descr();
    let fields = schema.root_schema().get_fields();
    let columns: Vec<(String, String)> = fields
        .iter()
        .map(|f| (f.name().to_string(), type_label(f)))
        .collect();
    let formats: Vec<CellFormat> = fields.iter().map(|f| cell_format(f)).collect();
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

    let n = rows_to_show(total_rows, schema.num_columns(), caps);
    let mut rows = Vec::with_capacity(n);
    let mut cells_truncated = false;
    let mut read_error = None;
    for row in file
        .get_row_iter(None)
        .map_err(|e| short_error(e.to_string()))?
        .take(n)
    {
        match row {
            Ok(row) => rows.push(
                row.get_column_iter()
                    .zip(&formats)
                    .map(|((_, f), fmt)| {
                        let (text, cut) = format_cell(f, *fmt, caps.max_cell_chars);
                        cells_truncated |= cut;
                        text
                    })
                    .collect(),
            ),
            Err(e) => {
                read_error = Some(short_error(e.to_string()));
                break;
            }
        }
    }

    finish(Preview {
        total_rows,
        codecs,
        columns,
        rows,
        cells_truncated,
        read_error,
    })
}

#[cfg(test)]
pub(crate) mod fixtures {
    use arrow_array::builder::{Int64Builder, ListBuilder, MapBuilder, StringBuilder};
    use arrow_array::{
        ArrayRef, Decimal128Array, RecordBatch, StringArray, TimestampMillisecondArray,
        TimestampNanosecondArray,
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
        let ns = TimestampNanosecondArray::from(
            (start..start + n)
                .map(|i| 1_700_000_000_123_456_789 + i as i64 * 1_000_000_000)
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
            ("event_time", Arc::new(ns) as ArrayRef, true),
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

    fn plain(f: &Field) -> String {
        format_cell(f, CellFormat::Plain, usize::MAX).0
    }

    #[test]
    fn format_cell_scalars() {
        assert_eq!(plain(&Field::Null), "");
        assert_eq!(plain(&Field::Str("AmazonEC2".into())), "AmazonEC2");
        assert_eq!(plain(&Field::Bool(true)), "true");
        assert_eq!(plain(&Field::Long(-42)), "-42");
        assert_eq!(plain(&Field::ULong(u64::MAX)), "18446744073709551615");
        assert_eq!(plain(&Field::Double(0.0)), "0");
        assert_eq!(plain(&Field::Double(0.25)), "0.25");
        assert_eq!(plain(&Field::Float(1.5)), "1.5");
        assert_eq!(plain(&Field::Double(f64::NAN)), "NaN");
        assert_eq!(
            plain(&Field::Decimal(Decimal::from_i64(12345, 38, 10))),
            "0.0000012345"
        );
        assert_eq!(
            plain(&Field::TimestampMillis(1_700_000_001_000)),
            "2023-11-14 22:13:21.000 +00:00"
        );
        assert_eq!(plain(&Field::Date(19_675)), Field::Date(19_675).to_string());
    }

    #[test]
    fn format_cell_shows_utf8_bytes_as_text() {
        assert_eq!(
            plain(&Field::Bytes(ByteArray::from("us-east-1"))),
            "us-east-1"
        );
        assert_eq!(
            plain(&Field::Bytes(ByteArray::from(vec![0u8, 159, 146, 150]))),
            "<4 bytes>"
        );
    }

    #[test]
    fn format_cell_renders_groups_as_compact_json_like_text() {
        let row = Row::new(vec![
            ("Team".into(), Field::Str("web".into())),
            ("Count".into(), Field::Int(3)),
            ("Note".into(), Field::Null),
            ("Q".into(), Field::Str("a\"b\\c".into())),
        ]);
        assert_eq!(
            plain(&Field::Group(row)),
            r#"{"Team": "web", "Count": 3, "Note": null, "Q": "a\"b\\c"}"#
        );
    }

    #[test]
    fn format_cell_cuts_on_char_boundaries() {
        let cell = |s: &str, max| format_cell(&Field::Str(s.into()), CellFormat::Plain, max);
        assert_eq!(cell("abc", 5), ("abc".into(), false));
        assert_eq!(cell("abc", 3), ("abc".into(), false));
        assert_eq!(cell("åäöü", 2), ("åä".into(), true));
        assert_eq!(cell("😀😀", 1), ("😀".into(), true));
    }

    #[test]
    fn nested_formatting_stops_at_the_cell_limit() {
        let huge = "x".repeat(1_000_000);
        let row = Row::new(vec![
            ("big".into(), Field::Str(huge.clone())),
            ("n".into(), Field::Int(1)),
        ]);
        let (text, cut) = format_cell(&Field::Group(row), CellFormat::Plain, 100);
        assert!(cut);
        assert_eq!(text, format!(r#"{{"big": "{}"#, "x".repeat(91)));
        let many = Row::new(
            (0..100_000)
                .map(|i| (format!("k{i}"), Field::Int(i)))
                .collect(),
        );
        let (text, cut) = format_cell(&Field::Group(many), CellFormat::Plain, 20);
        assert_eq!((text.as_str(), cut), (r#"{"k0": 0, "k1": 1, ""#, true));
        let (text, cut) = format_cell(
            &Field::Bytes(ByteArray::from(huge.as_str())),
            CellFormat::Plain,
            10,
        );
        assert_eq!((text.as_str(), cut), ("xxxxxxxxxx", true));
    }

    #[test]
    fn nested_formatting_flags_a_value_exactly_at_the_limit_as_whole() {
        let group = || Field::Group(Row::new(vec![("a".into(), Field::Int(1))]));
        assert_eq!(
            format_cell(&group(), CellFormat::Plain, 8),
            (r#"{"a": 1}"#.into(), false)
        );
        assert_eq!(
            format_cell(&group(), CellFormat::Plain, 7),
            (r#"{"a": 1"#.into(), true)
        );
    }

    #[test]
    fn long_decimal_bytes_format_to_a_label() {
        let d = Decimal::from_bytes(ByteArray::from(vec![1u8; 1_000_000]), 10, 2);
        assert_eq!(plain(&Field::Decimal(d)), "<decimal(10,2)>");
        let mut at_limit = vec![0u8; 30];
        at_limit.extend([0x30, 0x39]);
        let d = Decimal::from_bytes(ByteArray::from(at_limit), 76, 2);
        assert_eq!(plain(&Field::Decimal(d)), "123.45");
    }

    #[test]
    fn huge_decimal_formats_to_a_label() {
        let d = Decimal::from_bytes(ByteArray::from(vec![1u8]), 1_000_000, 1_000_000);
        assert_eq!(plain(&Field::Decimal(d)), "<decimal(1000000,1000000)>");
        let d = Decimal::from_bytes(ByteArray::from(vec![1u8]), 76, 76);
        assert_eq!(plain(&Field::Decimal(d)), format!("0.{}1", "0".repeat(75)));
    }

    #[test]
    fn dates_and_times_match_the_crates_display_in_range() {
        for f in [
            Field::TimestampMillis(-1),
            Field::TimestampMillis(1_700_000_001_234),
            Field::TimestampMicros(1_700_000_000_123_456),
            Field::TimestampMicros(-62_135_596_800_000_000),
            Field::Date(0),
            Field::Date(-1),
            Field::Date(2_932_896),
            Field::TimeMillis(45_296_789),
            Field::TimeMicros(45_296_789_012),
        ] {
            assert_eq!(plain(&f), f.to_string(), "{f:?}");
        }
    }

    #[test]
    fn out_of_range_dates_and_times_fall_back_to_the_raw_integer() {
        assert_eq!(
            plain(&Field::TimestampMillis(i64::MAX)),
            "9223372036854775807"
        );
        assert_eq!(
            plain(&Field::TimestampMicros(i64::MIN)),
            "-9223372036854775808"
        );
        assert_eq!(plain(&Field::Date(i32::MAX)), "2147483647");
        assert_eq!(plain(&Field::Date(i32::MIN)), "-2147483648");
        assert_eq!(plain(&Field::TimeMillis(-1)), "-1");
        let time_ns = CellFormat::Time { unit: Unit::Nanos };
        assert_eq!(format_cell(&Field::Long(-1), time_ns, 99).0, "-1");
        assert_eq!(
            format_cell(&Field::Long(86_400_000_000_000), time_ns, 99).0,
            "86400000000000"
        );
    }

    fn formats(schema: &str) -> Vec<CellFormat> {
        parquet::schema::parser::parse_message_type(schema)
            .unwrap()
            .get_fields()
            .iter()
            .map(|f| cell_format(f))
            .collect()
    }

    #[test]
    fn cell_format_follows_the_logical_type() {
        assert_eq!(
            formats(
                "message m {
                  optional int64 ns (TIMESTAMP(NANOS, true));
                  optional int64 local_us (TIMESTAMP(MICROS, false));
                  optional int64 ms (TIMESTAMP(MILLIS, true));
                  optional int64 tod (TIME(NANOS, true));
                  optional fixed_len_byte_array(16) id (UUID);
                  optional int64 plain;
                  optional group g { optional int64 ts (TIMESTAMP(NANOS, true)); }
                }"
            ),
            [
                CellFormat::Timestamp {
                    unit: Unit::Nanos,
                    utc: true
                },
                CellFormat::Timestamp {
                    unit: Unit::Micros,
                    utc: false
                },
                CellFormat::Timestamp {
                    unit: Unit::Millis,
                    utc: true
                },
                CellFormat::Time { unit: Unit::Nanos },
                CellFormat::Uuid,
                CellFormat::Plain,
                CellFormat::Plain,
            ]
        );
    }

    #[test]
    fn nanosecond_timestamps_and_times_are_readable() {
        let ts = |utc| CellFormat::Timestamp {
            unit: Unit::Nanos,
            utc,
        };
        let v = Field::Long(1_700_000_000_123_456_789);
        assert_eq!(
            format_cell(&v, ts(true), 99).0,
            "2023-11-14 22:13:20.123456789 +00:00"
        );
        assert_eq!(
            format_cell(&v, ts(false), 99).0,
            "2023-11-14 22:13:20.123456789"
        );
        assert_eq!(
            format_cell(&Field::Long(-1), ts(true), 99).0,
            "1969-12-31 23:59:59.999999999 +00:00"
        );
        let tod = CellFormat::Time { unit: Unit::Nanos };
        assert_eq!(
            format_cell(&Field::Long(3_723_000_000_123), tod, 99).0,
            "01:02:03.000000123"
        );
    }

    #[test]
    fn local_timestamps_have_no_offset() {
        let local = |unit| CellFormat::Timestamp { unit, utc: false };
        assert_eq!(
            format_cell(
                &Field::TimestampMillis(1_700_000_001_000),
                local(Unit::Millis),
                99
            )
            .0,
            "2023-11-14 22:13:21.000"
        );
        assert_eq!(
            format_cell(
                &Field::TimestampMicros(1_700_000_001_000_002),
                local(Unit::Micros),
                99
            )
            .0,
            "2023-11-14 22:13:21.000002"
        );
        let utc = CellFormat::Timestamp {
            unit: Unit::Millis,
            utc: true,
        };
        assert_eq!(
            format_cell(&Field::TimestampMillis(1_700_000_001_000), utc, 99).0,
            "2023-11-14 22:13:21.000 +00:00"
        );
    }

    #[test]
    fn uuids_format_as_hyphenated_hex() {
        let bytes: Vec<u8> = (0u8..16).map(|b| b * 17).collect();
        assert_eq!(
            format_cell(&Field::Bytes(ByteArray::from(bytes)), CellFormat::Uuid, 99).0,
            "00112233-4455-6677-8899-aabbccddeeff"
        );
        assert_eq!(
            format_cell(
                &Field::Bytes(ByteArray::from(vec![0u8; 3])),
                CellFormat::Uuid,
                99
            )
            .0,
            "<3 bytes>"
        );
    }

    #[test]
    fn short_error_caps_crate_error_text() {
        assert_eq!(short_error("corrupt page".into()), "corrupt page");
        let cut = short_error("é".repeat(1_000));
        assert_eq!(cut.chars().count(), 300);
        assert!(cut.ends_with("é…"), "{cut}");
        assert_eq!(short_error("x".repeat(300)), "x".repeat(300));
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
    fn preview_html_says_row_for_a_single_row() {
        let mut p = preview(10, 1);
        p.read_error = Some("corrupt page".into());
        let html = preview_html(&p);
        assert!(html.contains("Stopped after 1 row: corrupt page"), "{html}");
    }

    #[test]
    fn a_failure_on_the_first_row_is_an_error_not_an_empty_table() {
        let mut p = preview(5, 0);
        p.read_error = Some("corrupt page".into());
        assert_eq!(finish(p), Err("corrupt page".to_string()));
        assert!(finish(preview(5, 2)).is_ok());
    }

    #[test]
    fn no_rows_notice_only_for_a_file_without_rows() {
        let html = preview_html(&preview(5, 0));
        assert!(!html.contains("No rows."), "{html}");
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
        assert_eq!(
            err,
            "it declares a column larger than MDViewer will preview"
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
        assert!(html.contains("10 rows · 6 columns · zstd"), "{html}");
        assert!(
            html.contains(r#"<th>event_time<span class="col-type">timestamp(ns, UTC)</span></th>"#),
            "{html}"
        );
        assert!(
            html.contains("<td>2023-11-14 22:13:21.123456789 +00:00</td>"),
            "{html}"
        );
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

    #[test]
    fn the_cell_budget_counts_leaf_columns() {
        use parquet::data_type::Int32Type;
        use parquet::file::properties::WriterProperties;
        use parquet::file::writer::SerializedFileWriter;
        let leaves: String = (0..50).map(|i| format!("required int32 c{i};")).collect();
        let schema = parquet::schema::parser::parse_message_type(&format!(
            "message m {{ required group s {{ {leaves} }} }}"
        ))
        .unwrap();
        let dir = TempDir::new("leaf_budget");
        let path = dir.0.join("wide_struct.parquet");
        let mut writer = SerializedFileWriter::new(
            std::fs::File::create(&path).unwrap(),
            Arc::new(schema),
            Arc::new(WriterProperties::builder().build()),
        )
        .unwrap();
        let mut group = writer.next_row_group().unwrap();
        while let Some(mut col) = group.next_column().unwrap() {
            col.typed::<Int32Type>()
                .write_batch(&(0..10).collect::<Vec<i32>>(), None, None)
                .unwrap();
            col.close().unwrap();
        }
        group.close().unwrap();
        writer.close().unwrap();
        let caps = Caps {
            max_total_cells: 100,
            ..Caps::default()
        };
        let html = render_parquet(&path, &caps).unwrap();
        assert!(html.contains("10 rows · 1 column"), "{html}");
        assert_eq!(body_rows(&html), 2);
        assert!(html.contains("Showing first 2 of 10 rows."), "{html}");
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
        assert_eq!(
            err,
            "Can't read this Parquet file: it declares a column larger than MDViewer will preview"
        );
    }
}
