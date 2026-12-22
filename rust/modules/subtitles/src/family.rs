use std::io::{Read, Seek, SeekFrom};
use std::sync::LazyLock;

use encoding_rs::{Encoding, BIG5, EUC_KR, GBK, MACINTOSH, SHIFT_JIS, UTF_16BE};
use regex::Regex;

/// 字体里的数字都来自文件，读取前先限制大小。
const MAX_TABLE: usize = 1024 * 1024;
const MAX_FACES: usize = 256;

/// 首选族名与旧式族名在 `name` 表中的编号。
const FAMILY_NAMES: [u16; 2] = [16, 1];

/// 字体集里优先选这些地区的字形，顺序与 Python 相同。
static REGIONS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let regions = ["SC", "CN", "GB", "TC", "HK", "JP", "KR"].into_iter();
    let pattern = |region| format!(r"(?i)(?:\b|CJK\s*){region}\b");
    let compiled = regions.map(|region| Regex::new(&pattern(region)));
    compiled
        .map(|regex| regex.expect("a valid built-in pattern"))
        .collect()
});

/// 文件开头四个字节是否属于字体（DIFF-016）。
pub(crate) fn is_font(head: &[u8]) -> bool {
    let magic: [&[u8]; 6] = [&[0, 1, 0, 0], b"OTTO", b"true", b"ttcf", b"wOFF", b"wOF2"];
    magic.iter().any(|magic| head.starts_with(magic))
}

/// 字体的族名。损坏、没有名字，或者是 WOFF2（名字在 Brotli 压缩里，Python 同样读不到）时为 `None`。
pub(crate) fn read(font: &mut (impl Read + Seek)) -> Option<String> {
    let head = bytes(font, 0, 12)?;
    match &head[..4] {
        b"ttcf" => {
            let faces = (u32_at(&head, 8)? as usize).min(MAX_FACES);
            let offsets = bytes(font, 12, faces * 4)?;
            let families: Vec<String> = (0..faces)
                .filter_map(|face| sfnt(font, u32_at(&offsets, face * 4)?.into()))
                .collect();
            let regional = REGIONS
                .iter()
                .find_map(|region| families.iter().find(|family| region.is_match(family)));
            regional.or(families.first()).cloned()
        }
        b"wOFF" => woff(font),
        b"wOF2" => None,
        _ => sfnt(font, 0),
    }
}

/// `start` 处的 TrueType / OpenType 字体。
fn sfnt(font: &mut (impl Read + Seek), start: u64) -> Option<String> {
    let tables = usize::from(u16_at(&bytes(font, start, 6)?, 4)?);
    let directory = bytes(font, start + 12, tables * 16)?;
    let entry = directory
        .as_chunks::<16>()
        .0
        .iter()
        .find(|e| e.starts_with(b"name"))?;
    let (offset, length) = (u32_at(entry, 8)?, u32_at(entry, 12)? as usize);
    family(&bytes(font, offset.into(), length)?)
}

fn woff(font: &mut (impl Read + Seek)) -> Option<String> {
    let tables = usize::from(u16_at(&bytes(font, 0, 44)?, 12)?);
    let directory = bytes(font, 44, tables * 20)?;
    let entry = directory
        .as_chunks::<20>()
        .0
        .iter()
        .find(|e| e.starts_with(b"name"))?;
    let (offset, stored) = (u32_at(entry, 4)?, u32_at(entry, 8)? as usize);
    let table = bytes(font, offset.into(), stored)?;
    if stored >= u32_at(entry, 12)? as usize {
        return family(&table);
    }
    let mut inflated = Vec::new();
    let decoder = flate2::read::ZlibDecoder::new(&table[..]);
    decoder
        .take(MAX_TABLE as u64)
        .read_to_end(&mut inflated)
        .ok()?;
    family(&inflated)
}

/// 从 `name` 表取第一个能解码的族名。
fn family(table: &[u8]) -> Option<String> {
    let count = usize::from(u16_at(table, 2)?);
    let strings = table.get(usize::from(u16_at(table, 4)?)..)?;
    let records = table.get(6..)?.as_chunks::<12>().0.iter().take(count);
    FAMILY_NAMES.iter().find_map(|wanted| {
        records.clone().find_map(|record| {
            if u16_at(record, 6)? != *wanted {
                return None;
            }
            let start = usize::from(u16_at(record, 10)?);
            let end = start + usize::from(u16_at(record, 8)?);
            let encoding = encoding(u16_at(record, 0)?, u16_at(record, 2)?)?;
            let text = strings.get(start..end)?;
            let text = encoding.decode_without_bom_handling_and_without_replacement(text)?;
            (!text.is_empty()).then(|| text.into_owned())
        })
    })
}

fn encoding(platform: u16, encoding: u16) -> Option<&'static Encoding> {
    Some(match (platform, encoding) {
        (0, _) | (3, 0 | 1 | 10) => UTF_16BE,
        (1, 0) => MACINTOSH,
        (1, 1) | (3, 2) => SHIFT_JIS,
        (1, 25) | (3, 3) => GBK,
        (1, 2) | (3, 4) => BIG5,
        (1, 3) | (3, 5) => EUC_KR,
        _ => return None,
    })
}

fn bytes(font: &mut (impl Read + Seek), start: u64, length: usize) -> Option<Vec<u8>> {
    if length > MAX_TABLE {
        return None;
    }
    let mut bytes = vec![0; length];
    font.seek(SeekFrom::Start(start)).ok()?;
    font.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let bytes = bytes.get(at..at + 2)?;
    Some(u16::from_be_bytes(bytes.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..at + 4)?;
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Cursor;
    use std::path::Path;

    use super::*;

    fn sample(name: &str) -> Vec<u8> {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        fs::read(data.join(name)).unwrap()
    }

    /// 样本由 fontTools 生成，期望值是 Python `_read_font_family` 的结果。
    #[test]
    fn matches_font_tools() {
        let woff = format!("Sample Woff {}", "x".repeat(200));
        for (name, family) in [
            ("typographic.ttf", "Sample Han"),
            ("chinese.ttf", "示例黑体"),
            ("sample.ttc", "Sample CJK SC"),
            ("sample.woff", &woff),
        ] {
            let font = sample(name);
            assert!(is_font(&font), "{name}");
            assert_eq!(read(&mut Cursor::new(font)).as_deref(), Some(family));
        }
    }

    #[test]
    fn damaged_fonts_have_no_family() {
        for name in ["typographic.ttf", "sample.ttc", "sample.woff"] {
            let font = sample(name);
            for length in 0..font.len() {
                let mut truncated = Cursor::new(&font[..length]);
                let _ = read(&mut truncated);
            }
            let mut wild = font.clone();
            wild[4..].fill(0xff);
            assert_eq!(read(&mut Cursor::new(wild)), None, "{name}");
        }
        assert_eq!(read(&mut Cursor::new(b"wOF2 and more bytes")), None);
        assert!(!is_font(b"") && !is_font(&[0, 1, 0]) && !is_font(b"<html>"));
    }
}
