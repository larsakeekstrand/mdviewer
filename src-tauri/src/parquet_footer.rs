#[derive(Debug, Clone)]
pub struct SchemaLimits {
    pub max_schema_depth: usize,
    pub max_schema_elements: usize,
    pub max_leaf_path_total: u64,
}

const TOO_DEEP: &str = "its schema is nested too deeply to preview";
const TOO_LARGE: &str = "its schema is too large to preview";
const CORRUPT: &str = "its metadata is corrupt";

const MAX_SKIP_NESTING: usize = 64;

const BOOL_TRUE: u8 = 1;
const BOOL_FALSE: u8 = 2;
const BYTE: u8 = 3;
const I16: u8 = 4;
const I32: u8 = 5;
const I64: u8 = 6;
const DOUBLE: u8 = 7;
const BINARY: u8 = 8;
const LIST: u8 = 9;
const SET: u8 = 10;
const MAP: u8 = 11;
const STRUCT: u8 = 12;
const UUID: u8 = 13;

const SCHEMA_FIELD: i16 = 2;
const NUM_CHILDREN_FIELD: i16 = 5;

fn corrupt<T>(_: T) -> String {
    CORRUPT.to_string()
}

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl Cursor<'_> {
    fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn byte(&mut self) -> Result<u8, String> {
        let b = *self.buf.get(self.pos).ok_or_else(|| corrupt(()))?;
        self.pos += 1;
        Ok(b)
    }

    fn skip(&mut self, n: u64) -> Result<(), String> {
        let n = usize::try_from(n).map_err(corrupt)?;
        if n > self.remaining() {
            return Err(corrupt(()));
        }
        self.pos += n;
        Ok(())
    }

    fn varint(&mut self) -> Result<u64, String> {
        let mut value = 0u64;
        for i in 0..10 {
            let b = self.byte()?;
            value |= u64::from(b & 0x7f) << (7 * i);
            if b & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(corrupt(()))
    }

    fn zigzag(&mut self) -> Result<i64, String> {
        let v = self.varint()?;
        Ok((v >> 1) as i64 ^ -((v & 1) as i64))
    }

    fn field_header(&mut self, last_id: &mut i16) -> Result<Option<(i16, u8)>, String> {
        let b = self.byte()?;
        let kind = b & 0x0f;
        if kind == 0 {
            return Ok(None);
        }
        let delta = b >> 4;
        let id = if delta == 0 {
            i16::try_from(self.zigzag()?).map_err(corrupt)?
        } else {
            last_id
                .checked_add(i16::from(delta))
                .ok_or_else(|| corrupt(()))?
        };
        *last_id = id;
        Ok(Some((id, kind)))
    }

    fn list_header(&mut self) -> Result<(u8, u64), String> {
        let b = self.byte()?;
        if b == 0 {
            return Ok((BYTE, 0));
        }
        let elem = b & 0x0f;
        let size = match b >> 4 {
            15 => self.varint()?,
            n => u64::from(n),
        };
        if size > 0 && !(BOOL_TRUE..=UUID).contains(&elem) {
            return Err(corrupt(()));
        }
        if size > self.remaining() as u64 {
            return Err(corrupt(()));
        }
        Ok((elem, size))
    }
}

enum Frame {
    Struct,
    Items { elem: u8, left: u64 },
    Entries { key: u8, val: u8, left: u64 },
}

fn open(stack: &mut Vec<Frame>, frame: Frame) -> Result<(), String> {
    if stack.len() >= MAX_SKIP_NESTING {
        return Err(corrupt(()));
    }
    stack.push(frame);
    Ok(())
}

fn skip_one(
    cur: &mut Cursor,
    kind: u8,
    in_collection: bool,
    stack: &mut Vec<Frame>,
) -> Result<(), String> {
    match kind {
        BOOL_TRUE | BOOL_FALSE if in_collection => cur.skip(1),
        BOOL_TRUE | BOOL_FALSE => Ok(()),
        BYTE => cur.skip(1),
        I16 | I32 | I64 => cur.varint().map(drop),
        DOUBLE => cur.skip(8),
        UUID => cur.skip(16),
        BINARY => {
            let n = cur.varint()?;
            cur.skip(n)
        }
        LIST | SET => {
            let (elem, left) = cur.list_header()?;
            open(stack, Frame::Items { elem, left })
        }
        MAP => {
            let size = cur.varint()?;
            if size == 0 {
                return Ok(());
            }
            let kv = cur.byte()?;
            let (key, val) = (kv >> 4, kv & 0x0f);
            let valid = |t: u8| (BOOL_TRUE..=UUID).contains(&t);
            let left = size.checked_mul(2).ok_or_else(|| corrupt(()))?;
            if !valid(key) || !valid(val) || left > cur.remaining() as u64 {
                return Err(corrupt(()));
            }
            open(stack, Frame::Entries { key, val, left })
        }
        STRUCT => open(stack, Frame::Struct),
        _ => Err(corrupt(())),
    }
}

fn skip(cur: &mut Cursor, kind: u8) -> Result<(), String> {
    let mut stack = Vec::new();
    skip_one(cur, kind, false, &mut stack)?;
    while let Some(top) = stack.last_mut() {
        let next = match top {
            Frame::Struct => cur.field_header(&mut 0)?.map(|(_, k)| (k, false)),
            Frame::Items { left: 0, .. } | Frame::Entries { left: 0, .. } => None,
            Frame::Items { elem, left } => {
                *left -= 1;
                Some((*elem, true))
            }
            Frame::Entries { key, val, left } => {
                *left -= 1;
                Some((if *left % 2 == 1 { *key } else { *val }, true))
            }
        };
        match next {
            Some((k, in_collection)) => skip_one(cur, k, in_collection, &mut stack)?,
            None => {
                stack.pop();
            }
        }
    }
    Ok(())
}

struct Tree<'a> {
    limits: &'a SchemaLimits,
    open_children: Vec<u64>,
    elements: u64,
    leaf_path_total: u64,
}

impl Tree<'_> {
    fn declare(&mut self, count: u64) -> Result<(), String> {
        self.elements = self.elements.saturating_add(count);
        if self.elements > self.limits.max_schema_elements as u64 {
            return Err(TOO_LARGE.to_string());
        }
        Ok(())
    }

    fn visit(&mut self, num_children: i64) -> Result<(), String> {
        let depth = self.open_children.len();
        if depth > self.limits.max_schema_depth {
            return Err(TOO_DEEP.to_string());
        }
        let children =
            u64::try_from(i32::try_from(num_children).map_err(corrupt)?).map_err(corrupt)?;
        if let Some(parent) = self.open_children.last_mut() {
            *parent -= 1;
        }
        if children > 0 {
            self.open_children.push(children);
        } else {
            self.leaf_path_total += depth as u64;
            if self.leaf_path_total > self.limits.max_leaf_path_total {
                return Err(TOO_LARGE.to_string());
            }
        }
        while self.open_children.last() == Some(&0) {
            self.open_children.pop();
        }
        Ok(())
    }
}

fn schema_element_children(cur: &mut Cursor) -> Result<i64, String> {
    let mut last_id = 0;
    let mut num_children = 0;
    while let Some((id, kind)) = cur.field_header(&mut last_id)? {
        if id == NUM_CHILDREN_FIELD && kind == I32 {
            num_children = cur.zigzag()?;
        } else {
            skip(cur, kind)?;
        }
    }
    Ok(num_children)
}

pub fn check_schema(footer: &[u8], limits: &SchemaLimits) -> Result<(), String> {
    let mut cur = Cursor {
        buf: footer,
        pos: 0,
    };
    let mut tree = Tree {
        limits,
        open_children: Vec::new(),
        elements: 0,
        leaf_path_total: 0,
    };
    let mut last_id = 0;
    while let Some((id, kind)) = cur.field_header(&mut last_id)? {
        if id != SCHEMA_FIELD || kind != LIST {
            skip(&mut cur, kind)?;
            continue;
        }
        let (elem, size) = cur.list_header()?;
        if size > 0 && elem != STRUCT {
            return Err(corrupt(()));
        }
        tree.declare(size)?;
        for _ in 0..size {
            let num_children = schema_element_children(&mut cur)?;
            tree.visit(num_children)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEEP: &str = "its schema is nested too deeply to preview";
    const LARGE: &str = "its schema is too large to preview";
    const CORRUPT: &str = "its metadata is corrupt";

    fn limits() -> SchemaLimits {
        SchemaLimits {
            max_schema_depth: 64,
            max_schema_elements: 100_000,
            max_leaf_path_total: 1_000_000,
        }
    }

    fn varint(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return;
            }
            out.push(b | 0x80);
        }
    }

    fn zigzag(v: i64) -> u64 {
        ((v << 1) ^ (v >> 63)) as u64
    }

    fn list_header(out: &mut Vec<u8>, elem: u8, size: u64) {
        if size < 15 {
            out.push(((size as u8) << 4) | elem);
        } else {
            out.push(0xF0 | elem);
            varint(out, size);
        }
    }

    fn element(out: &mut Vec<u8>, num_children: Option<i64>, extra: &[u8]) {
        out.extend([0x48, 0x01, b'a']);
        if let Some(n) = num_children {
            out.push(0x15);
            varint(out, zigzag(n));
        }
        out.extend(extra);
        out.push(0x00);
    }

    fn file_meta_with(elements: &[Option<i64>], extra_on_first: &[u8]) -> Vec<u8> {
        let mut m = vec![0x15, 0x02, 0x19];
        list_header(&mut m, 12, elements.len() as u64);
        for (i, nc) in elements.iter().enumerate() {
            element(&mut m, *nc, if i == 0 { extra_on_first } else { &[] });
        }
        m.extend([0x16, 0x00, 0x19, 0x0C, 0x00]);
        m
    }

    fn file_meta(elements: &[Option<i64>]) -> Vec<u8> {
        file_meta_with(elements, &[])
    }

    fn chain(depth: usize) -> Vec<Option<i64>> {
        let mut e = vec![Some(1); depth];
        e.push(None);
        e
    }

    fn wide(leaves: usize) -> Vec<Option<i64>> {
        let mut e = vec![Some(leaves as i64)];
        e.extend(std::iter::repeat_n(None, leaves));
        e
    }

    fn nested_structs(levels: usize) -> Vec<u8> {
        let mut f = vec![0x0C];
        varint(&mut f, zigzag(99));
        f.extend(std::iter::repeat_n(0x1C, levels - 1));
        f.extend(std::iter::repeat_n(0x00, levels));
        f
    }

    fn nested_lists(levels: usize) -> Vec<u8> {
        let mut f = vec![0x09];
        varint(&mut f, zigzag(98));
        f.extend(std::iter::repeat_n(0x19, levels - 1));
        f.push(0x15);
        f.push(0x02);
        f
    }

    #[test]
    fn flat_schema_passes() {
        assert_eq!(check_schema(&file_meta(&wide(5)), &limits()), Ok(()));
    }

    #[test]
    fn schema_at_the_depth_limit_passes_and_one_deeper_is_refused() {
        assert_eq!(check_schema(&file_meta(&chain(64)), &limits()), Ok(()));
        assert_eq!(
            check_schema(&file_meta(&chain(65)), &limits()),
            Err(DEEP.to_string())
        );
    }

    #[test]
    fn a_very_deep_chain_is_refused_without_overflowing_the_stack() {
        assert_eq!(
            check_schema(&file_meta(&chain(50_000)), &limits()),
            Err(DEEP.to_string())
        );
    }

    #[test]
    fn too_many_elements_are_refused() {
        let l = SchemaLimits {
            max_schema_elements: 10,
            ..limits()
        };
        assert_eq!(check_schema(&file_meta(&wide(9)), &l), Ok(()));
        assert_eq!(
            check_schema(&file_meta(&wide(10)), &l),
            Err(LARGE.to_string())
        );
    }

    #[test]
    fn leaf_paths_summing_past_the_limit_are_refused() {
        let mut e = chain(3);
        e[3] = Some(10);
        e.extend(std::iter::repeat_n(None, 10));
        let at = |total| SchemaLimits {
            max_leaf_path_total: total,
            ..limits()
        };
        assert_eq!(check_schema(&file_meta(&e), &at(40)), Ok(()));
        assert_eq!(
            check_schema(&file_meta(&e), &at(39)),
            Err(LARGE.to_string())
        );
    }

    #[test]
    fn every_truncation_is_refused() {
        let full = file_meta(&chain(3));
        assert_eq!(check_schema(&full, &limits()), Ok(()));
        for cut in 0..full.len() {
            assert_eq!(
                check_schema(&full[..cut], &limits()),
                Err(CORRUPT.to_string()),
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn overlong_varint_is_refused() {
        let mut m = vec![0x15];
        m.extend([0x80; 10]);
        m.push(0x01);
        m.push(0x00);
        assert_eq!(check_schema(&m, &limits()), Err(CORRUPT.to_string()));
    }

    #[test]
    fn list_larger_than_the_remaining_bytes_is_refused() {
        let mut m = vec![0x15, 0x02, 0x19];
        list_header(&mut m, 12, 1_000_000);
        m.extend([0x00; 16]);
        assert_eq!(check_schema(&m, &limits()), Err(CORRUPT.to_string()));
    }

    #[test]
    fn negative_child_count_is_refused() {
        assert_eq!(
            check_schema(&file_meta(&[Some(-1)]), &limits()),
            Err(CORRUPT.to_string())
        );
    }

    #[test]
    fn unknown_nested_struct_is_skipped_up_to_the_nesting_limit() {
        let ok = file_meta_with(&wide(2), &nested_structs(64));
        assert_eq!(check_schema(&ok, &limits()), Ok(()));
        let too_deep = file_meta_with(&wide(2), &nested_structs(65));
        assert_eq!(check_schema(&too_deep, &limits()), Err(CORRUPT.to_string()));
        let huge = file_meta_with(&wide(2), &nested_structs(1_000_000));
        assert_eq!(check_schema(&huge, &limits()), Err(CORRUPT.to_string()));
    }

    #[test]
    fn unknown_nested_lists_are_skipped_up_to_the_nesting_limit() {
        let ok = file_meta_with(&wide(2), &nested_lists(64));
        assert_eq!(check_schema(&ok, &limits()), Ok(()));
        let too_deep = file_meta_with(&wide(2), &nested_lists(65));
        assert_eq!(check_schema(&too_deep, &limits()), Err(CORRUPT.to_string()));
    }

    #[test]
    fn skips_every_scalar_and_collection_type() {
        let mut f = vec![0x11, 0x12, 0x13, 0x7F, 0x14, 0x02, 0x16, 0x04, 0x17];
        f.extend([0u8; 8]);
        f.extend([0x18, 0x02, b'h', b'i']);
        f.extend([0x1A, 0x21, 0x01, 0x01]);
        f.extend([0x1B, 0x01, 0x85, 0x01, b'k', 0x02]);
        f.push(0x1D);
        f.extend([0u8; 16]);
        f.extend([0x1B, 0x00, 0x19, 0x00]);
        f.extend([0x1C, 0x19, 0x31, 0x01, 0x02, 0x01, 0x00]);
        f.push(0x05);
        varint(&mut f, zigzag(300));
        f.push(0x08);
        let m = file_meta_with(&wide(1), &f);
        assert_eq!(check_schema(&m, &limits()), Ok(()));
    }

    #[test]
    fn the_crates_own_file_metadata_passes() {
        let dir = std::env::temp_dir().join(format!("mdv-pq-footer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cur.parquet");
        crate::parquet_view::fixtures::write_fixture(&path, 1_000, 300);
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let n = bytes.len();
        let footer_len = u32::from_le_bytes(bytes[n - 8..n - 4].try_into().unwrap()) as usize;
        let footer = &bytes[n - 8 - footer_len..n - 8];
        assert_eq!(check_schema(footer, &limits()), Ok(()));
        let strict = SchemaLimits {
            max_schema_elements: 5,
            ..limits()
        };
        assert_eq!(check_schema(footer, &strict), Err(LARGE.to_string()));
    }
}
