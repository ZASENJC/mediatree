use std::borrow::Cow;

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{Encoding, BIG5, EUC_JP, EUC_KR, GBK, ISO_2022_JP, SHIFT_JIS, UTF_8};

/// 解码字幕文件，换行统一为 LF，去掉 BOM。`language` 是从文件名看出的语言。
pub(crate) fn decode(bytes: &[u8], language: &str) -> (String, &'static Encoding) {
    let encoding = detect(bytes, language);
    let (text, encoding, _) = encoding.decode(bytes);
    (unix_newlines(text), encoding)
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

fn unix_newlines(text: Cow<'_, str>) -> String {
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text.into_owned()
    }
}

#[cfg(test)]
mod tests {
    use encoding_rs::{GB18030, WINDOWS_1252};

    use super::*;

    fn cue(text: &str) -> String {
        format!("1\n00:00:00,100 --> 00:00:01,900\n{text}\n")
    }

    #[test]
    fn legacy_encodings_are_recognised_whatever_their_length() {
        for (text, encoding) in [
            ("简体中文字幕 GBK 偶数长度", GBK),
            ("简体中文字幕 GBK 奇数长度结尾X", GBK),
            ("简体中文字幕 GB18030 扩展字符 𠀋", GB18030),
            ("繁體中文字幕 Big5 外掛", BIG5),
            ("繁體中文字幕，以 GBK 保存", GBK),
            ("UTF-8 无 BOM 字幕", UTF_8),
            ("pure ascii subtitle", UTF_8),
            ("café latin-1 subtitle", WINDOWS_1252),
            ("日本語字幕 テスト", SHIFT_JIS),
            ("日本語字幕 テスト", EUC_JP),
            ("한국어 자막", EUC_KR),
        ] {
            let text = cue(text);
            let (bytes, _, lossy) = encoding.encode(&text);
            assert!(!lossy, "{text}");
            for language in ["und", "zh-tw"] {
                // 语言标错时，非中文编码无从分辨。
                if language == "zh-tw" && ![GBK, GB18030, BIG5, UTF_8].contains(&encoding) {
                    continue;
                }
                let (decoded, _) = decode(&bytes, language);
                assert_eq!(decoded, text, "{} {language}", encoding.name());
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
            assert_eq!(decode(&bytes, language).0, text);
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
            assert_eq!(decode(&bytes, "zh-cn").0, "字幕\n二\n");
        }
        assert_eq!(decode("\u{feff}字幕".as_bytes(), "und").0, "字幕");
    }

    #[test]
    fn damaged_utf8_stays_utf8() {
        let mut bytes = cue("这一行字幕的末尾被截断了一个字节").into_bytes();
        let cut = bytes.len() - 2;
        bytes.remove(cut);
        let (text, encoding) = decode(&bytes, "zh-cn");
        assert_eq!(encoding, UTF_8);
        assert!(text.contains("这一行字幕的末尾被截断了一个字\u{fffd}"));
    }
}
