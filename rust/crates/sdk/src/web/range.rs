/// 一个 `Range` 请求头针对给定大小的文件的含义（DIFF-001）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRange {
    /// 没有 `Range`、写法不合规范或含多段：返回完整内容。
    Whole,
    /// 一段，首尾都包含在内，不超出文件。
    Part {
        /// 第一个字节的位置。
        start: u64,
        /// 最后一个字节的位置。
        end: u64,
    },
    /// 范围在文件之外，应答 416。
    Unsatisfiable,
}

impl ByteRange {
    /// 解析请求头；多段请求与不合规范的写法都按没有 `Range` 处理。
    #[must_use]
    pub fn parse(header: Option<&str>, size: u64) -> Self {
        let Some((first, last)) = header.and_then(split) else {
            return Self::Whole;
        };
        let (start, end) = match (first, last) {
            (Some(first), Some(last)) if first > last => return Self::Unsatisfiable,
            (Some(first), last) => (first, last.unwrap_or(u64::MAX)),
            (None, Some(0)) => return Self::Unsatisfiable,
            (None, Some(length)) => (size.saturating_sub(length), u64::MAX),
            (None, None) => return Self::Whole,
        };
        if start >= size {
            return Self::Unsatisfiable;
        }
        Self::Part {
            start,
            end: end.min(size - 1),
        }
    }
}

/// `bytes=首-尾`，两端可以各缺一个。
fn split(header: &str) -> Option<(Option<u64>, Option<u64>)> {
    let (unit, range) = header.split_once('=')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (first, last) = range.split_once('-')?;
    Some((position(first)?, position(last)?))
}

/// 空串是 `Some(None)`，不全是数字是 `None`；大到放不下的数必然超出文件末尾。
fn position(text: &str) -> Option<Option<u64>> {
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((!text.is_empty()).then(|| text.parse().unwrap_or(u64::MAX)))
}

#[cfg(test)]
mod tests {
    use super::ByteRange::{self, Part, Unsatisfiable, Whole};

    #[test]
    fn follows_the_specification() {
        for (header, expected) in [
            ("bytes=0-", Part { start: 0, end: 99 }),
            ("bytes=0-0", Part { start: 0, end: 0 }),
            ("bytes=10-19", Part { start: 10, end: 19 }),
            ("bytes=99-99", Part { start: 99, end: 99 }),
            ("bytes=90-1000", Part { start: 90, end: 99 }),
            (
                "bytes=0-99999999999999999999999",
                Part { start: 0, end: 99 },
            ),
            ("bytes=-5", Part { start: 95, end: 99 }),
            ("bytes=-100", Part { start: 0, end: 99 }),
            ("bytes=-101", Part { start: 0, end: 99 }),
            ("Bytes=0-9", Part { start: 0, end: 9 }),
            ("bytes=-0", Unsatisfiable),
            ("bytes=100-", Unsatisfiable),
            ("bytes=99999999999999999999999-", Unsatisfiable),
            ("bytes=20-10", Unsatisfiable),
            ("bytes=0-1,5-6", Whole),
            ("bytes=", Whole),
            ("bytes=-", Whole),
            ("bytes=abc", Whole),
            ("bytes=0-abc", Whole),
            ("bytes=5-5-5", Whole),
            ("bytes= 0-9", Whole),
            ("bytes=0 - 9", Whole),
            ("bytes=+5-10", Whole),
            ("bytes =0-9", Whole),
            ("items=0-5", Whole),
            ("", Whole),
        ] {
            assert_eq!(ByteRange::parse(Some(header), 100), expected, "{header}");
        }
        assert_eq!(ByteRange::parse(None, 100), Whole);
    }

    #[test]
    fn an_empty_file_has_no_satisfiable_range() {
        assert_eq!(ByteRange::parse(Some("bytes=0-"), 0), Unsatisfiable);
        assert_eq!(ByteRange::parse(Some("bytes=-1"), 0), Unsatisfiable);
        assert_eq!(ByteRange::parse(None, 0), Whole);
    }
}
