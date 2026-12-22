use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{Encoding, BIG5, EUC_JP, EUC_KR, GBK, ISO_2022_JP, SHIFT_JIS, UTF_8};

/// 解码字幕文件，换行统一为 LF，去掉 BOM。`language` 是从文件名看出的语言。
/// 大字幕几乎都是 UTF-8，就地处理，不另外复制一份。
pub(crate) fn decode(mut bytes: Vec<u8>, language: &str) -> (String, &'static Encoding) {
    let encoding = detect(&bytes, language);
    if encoding != UTF_8 {
        let text = encoding.decode(&bytes).0.into_owned();
        return (unix_newlines(text), encoding);
    }
    if bytes.starts_with("\u{feff}".as_bytes()) {
        bytes.drain(..3);
    }
    (unix_newlines(utf8(bytes)), encoding)
}

/// 损坏的字节换成 U+FFFD。
pub(crate) fn utf8(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

/// DIFF-046：先认 BOM，再试 UTF-8，最后按字符频次判断。
/// 没有 BOM 的 UTF-16 无法可靠识别，不考虑。
pub(crate) fn detect(bytes: &[u8], language: &str) -> &'static Encoding {
    if let Some((encoding, _)) = Encoding::for_bom(bytes) {
        return encoding;
    }
    if is_utf8(bytes) {
        return UTF_8;
    }
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Allow);
    detector.feed(bytes, true);
    let guess = detector.guess(None, Utf8Detection::Deny);
    // 文件名只在判断结果与它矛盾时采用：`.cht` 的字幕也常用 GBK 保存。
    let chinese = guess == GBK || guess == BIG5;
    let (country, consistent): (&[u8], bool) = match language {
        "zh" | "zh-cn" => (b"cn", chinese),
        "zh-tw" => (b"tw", chinese),
        "jpn" => (b"jp", [SHIFT_JIS, EUC_JP, ISO_2022_JP].contains(&guess)),
        "kor" => (b"kr", guess == EUC_KR),
        _ => return guess,
    };
    if consistent {
        guess
    } else {
        detector.guess(Some(country), Utf8Detection::Deny)
    }
}

/// 个别字节损坏的 UTF-8 仍按 UTF-8 读；其他编码的文字当作 UTF-8 时几乎处处出错。
fn is_utf8(bytes: &[u8]) -> bool {
    let (mut characters, mut errors) = (0_usize, 0_usize);
    for chunk in bytes.utf8_chunks() {
        characters += chunk.valid().chars().filter(|c| !c.is_ascii()).count();
        errors += usize::from(!chunk.invalid().is_empty());
    }
    errors * 10 <= characters
}

fn unix_newlines(text: String) -> String {
    if !text.contains('\r') {
        return text;
    }
    let mut bytes = text.into_bytes();
    let mut kept = 0;
    for index in 0..bytes.len() {
        let byte = match bytes[index] {
            b'\r' if bytes.get(index + 1) == Some(&b'\n') => continue,
            b'\r' => b'\n',
            byte => byte,
        };
        bytes[kept] = byte;
        kept += 1;
    }
    bytes.truncate(kept);
    utf8(bytes)
}

#[cfg(test)]
mod tests {
    use encoding_rs::{GB18030, WINDOWS_1252};

    use super::*;

    fn cue(text: &str) -> String {
        format!("1\n00:00:00,100 --> 00:00:01,900\n{text}\n")
    }

    fn golden() -> serde_json::Value {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../fixtures/golden/playback_subtitles/encoding_detection.json"
        );
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    /// 金标探针的原文，与 `tools/golden/playback_subtitles.py` 相同。
    fn probe(name: &str) -> (String, Vec<u8>) {
        let encoded = |text: String, encoding: &'static Encoding| {
            let (bytes, _, lossy) = encoding.encode(&text);
            assert!(!lossy, "{text}");
            let bytes = bytes.into_owned();
            (text, bytes)
        };
        let utf16 = |bom: &[u8], unit: fn(u16) -> [u8; 2]| {
            let text = cue("UTF-16 BOM 字幕");
            let bytes = [bom, &text.encode_utf16().flat_map(unit).collect::<Vec<_>>()].concat();
            (text, bytes)
        };
        match name {
            "gbk_even" => encoded(cue("简体中文字幕 GBK 偶数长度"), GBK),
            "gbk_odd" => encoded(cue("简体中文字幕 GBK 奇数长度结尾X"), GBK),
            "gb18030" => encoded(cue("简体中文字幕 GB18030 扩展字符 𠀋"), GB18030),
            "big5" => encoded(cue("繁體中文字幕 Big5 外掛"), BIG5),
            "gbk_big5_ambiguous" => encoded("繁體中文字幕".to_owned(), BIG5),
            "utf8" => encoded(cue("UTF-8 无 BOM 字幕"), UTF_8),
            "utf8_bom" => {
                let text = cue("UTF-8 BOM 字幕");
                let bytes = [b"\xef\xbb\xbf", text.as_bytes()].concat();
                (text, bytes)
            }
            "ascii" => encoded(cue("pure ascii subtitle"), UTF_8),
            "latin1" => encoded(cue("café latin-1 subtitle"), WINDOWS_1252),
            "shift_jis" => encoded(cue("日本語字幕 テスト"), SHIFT_JIS),
            "euc_jp" => encoded(cue("日本語字幕 テスト"), EUC_JP),
            "cp949" => encoded(cue("한국어 자막"), EUC_KR),
            "utf16_bom_le" => utf16(b"\xff\xfe", u16::to_le_bytes),
            "utf16_bom_be" => utf16(b"\xfe\xff", u16::to_be_bytes),
            "utf16le_nobom" => utf16(b"", u16::to_le_bytes),
            "utf16be_nobom" => utf16(b"", u16::to_be_bytes),
            _ => panic!("unknown probe {name}"),
        }
    }

    /// DIFF-046：Python 只读对其中七份；现在除了没有 BOM 的 UTF-16，都得到原文。
    #[test]
    fn every_golden_probe_is_decoded_to_its_source() {
        let golden = golden();
        let rows = golden["probes"].as_array().unwrap();
        for row in rows {
            let name = row["probe"].as_str().unwrap();
            let (text, bytes) = probe(name);
            assert_eq!(bytes.len(), row["size"], "{name}");
            let (decoded, _) = decode(bytes.clone(), "und");
            if name.ends_with("_nobom") {
                // 内容恰好也是合法的 UTF-8，与 Python 一样原样读出。
                assert_eq!(row["detected_encoding"], "utf-8-sig");
                assert_eq!(decoded.as_bytes(), bytes, "{name}");
            } else {
                assert_eq!(decoded, text, "{name}");
            }
        }
        let correct = rows
            .iter()
            .filter(|row| row["content_matches_source"] == true);
        assert_eq!((rows.len(), correct.count()), (16, 7));
    }

    /// 夹具里的外挂字幕：Python 读对的逐字相同，读错的（DIFF-046）得到原文。
    #[test]
    fn golden_fixture_files_are_decoded() {
        use sha2::{Digest as _, Sha256};
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        for row in golden()["fixtures"].as_array().unwrap() {
            let path = row["path"].as_str().unwrap();
            let bytes = std::fs::read(root.join(path)).unwrap();
            let (text, encoding) = decode(bytes.clone(), "und");
            if path.ends_with("S01E01.chs.srt") {
                assert_eq!((encoding, row["content_is_none"] == true), (GBK, true));
                assert!(text.contains("\n简体中文 GBK 外挂字幕\n"), "{text}");
            } else if path.ends_with(".cht.srt") {
                assert_eq!(encoding, BIG5);
                assert!(text.contains("\n繁體中文 Big5 外掛字幕\n"), "{text}");
            } else {
                let digest = Sha256::digest(text.as_bytes());
                let digest: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
                assert_eq!(digest, row["content_sha256"], "{path}");
            }
        }
    }

    #[test]
    fn a_wrong_language_in_the_file_name_does_not_mislead() {
        for (text, encoding) in [
            ("简体中文字幕 GBK 偶数长度", GBK),
            ("简体中文字幕 GB18030 扩展字符 𠀋", GB18030),
            ("繁體中文字幕 Big5 外掛", BIG5),
            ("繁體中文字幕，以 GBK 保存", GBK),
        ] {
            let text = cue(text);
            let bytes = encoding.encode(&text).0;
            for language in ["und", "zh-cn", "zh-tw"] {
                assert_eq!(decode(bytes.to_vec(), language).0, text, "{language}");
            }
        }
    }

    #[test]
    fn the_file_name_decides_when_the_text_is_too_short() {
        for (text, encoding, language) in [
            ("你好", GBK, "zh-cn"),
            ("嗯", GBK, "zh"),
            ("謝謝", BIG5, "zh-tw"),
            ("うん", SHIFT_JIS, "jpn"),
            ("네", EUC_KR, "kor"),
        ] {
            let bytes = encoding.encode(text).0;
            assert_eq!(decode(bytes.to_vec(), language).0, text);
        }
    }

    #[test]
    fn a_byte_order_mark_wins_and_is_removed() {
        for (bom, encode) in [
            (&[0xff, 0xfe], u16::to_le_bytes as fn(u16) -> [u8; 2]),
            (&[0xfe, 0xff], u16::to_be_bytes),
        ] {
            let mut bytes = bom.to_vec();
            bytes.extend("字幕\r\n二\r".encode_utf16().flat_map(encode));
            assert_eq!(decode(bytes, "zh-cn").0, "字幕\n二\n");
        }
        assert_eq!(decode("\u{feff}字幕".into(), "und").0, "字幕");
    }

    #[test]
    fn damaged_utf8_stays_utf8() {
        let mut bytes = cue("这一行字幕的末尾被截断了一个字节").into_bytes();
        let cut = bytes.len() - 2;
        bytes.remove(cut);
        let (text, encoding) = decode(bytes, "zh-cn");
        assert_eq!(encoding, UTF_8);
        assert!(text.contains("这一行字幕的末尾被截断了一个字\u{fffd}"));
    }
}
