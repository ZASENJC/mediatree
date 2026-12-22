//! 番号比较。这个来源的结果不经审核直接写库，番号不同的影片一律不收（DIFF-100）。

use plugin_support::json::Json;

/// 拆成字母段与数字段，数字段去掉前导零：`abp-00123` → `ABP`、`123`。
fn parts(code: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut previous = None;
    for ch in code.chars() {
        let kind = ch.is_alphanumeric().then(|| ch.is_ascii_digit());
        if kind.is_some() {
            if kind != previous {
                parts.push(String::new());
            }
            if let Some(part) = parts.last_mut() {
                part.extend(ch.to_uppercase());
            }
        }
        previous = kind;
    }
    for part in &mut parts {
        let digits = part.trim_start_matches('0').len();
        part.drain(..part.len() - digits.max(1));
    }
    parts
}

pub fn same_code(left: &str, right: &str) -> bool {
    let (left, right) = (parts(left), parts(right));
    if left.is_empty() || right.is_empty() {
        return false;
    }
    // 段数不同时有一方没写分隔符（`T28123`）；段数相同就必须逐段相等，`T281-23` 不是 `T28-123`。
    left == right || (left.len() != right.len() && left.concat() == right.concat())
}

/// 影片页的番号：先看 `dvd_id`，页面没有这一项时才看标题。
pub fn is_movie_of(row: &Json, code: &str) -> bool {
    if let Some(dvd_id) = row.non_empty_str("dvd_id") {
        return same_code(dvd_id, code);
    }
    let title = row.non_empty_str("title").unwrap_or("");
    title
        .split(|ch: char| !ch.is_alphanumeric() && !matches!(ch, '-' | '_'))
        .any(|word| same_code(word, code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spelling_differences_are_the_same_code() {
        for (left, right) in [
            ("ABP-123", "abp123"),
            ("ABP-123", "ABP-00123"),
            ("ABP-123", "abp00123"),
            ("ABP-123", "abp_123"),
            ("ABP-100", "ABP100"),
            ("ABP-000", "ABP-0"),
            ("T28-123", "t28-00123"),
            ("T28-123", "T28123"),
            ("300MIUM-012", "300mium-12"),
            ("010120-001", "010120_001"),
        ] {
            assert!(same_code(left, right), "{left} {right}");
            assert!(same_code(right, left), "{right} {left}");
        }
    }

    #[test]
    fn different_codes_stay_different() {
        for (left, right) in [
            ("ABP-123", "ABP-124"),
            ("ABP-12", "ABP-123"),
            ("ABP-123", "ABP-1230"),
            ("ABP-123", "BP-123"),
            ("ABP-123", "ABP"),
            ("T28-123", "T-123"),
            ("T28-123", "T28-12"),
            ("T28-123", "T281-23"),
            ("MIUM-123", "300MIUM-123"),
            ("ABP-123", "ABP-123-2"),
            ("", ""),
            ("-", "_"),
        ] {
            assert!(!same_code(left, right), "{left} {right}");
            assert!(!same_code(right, left), "{right} {left}");
        }
    }

    #[test]
    fn the_title_only_counts_without_a_dvd_id() {
        let row = |dvd_id: Json, title: &str| {
            Json::object([("dvd_id", dvd_id), ("title", Json::str(title))])
        };
        assert!(is_movie_of(&row(Json::Null, "[abp123] 片名"), "ABP-123"));
        assert!(is_movie_of(&row(Json::str(""), "片名 ABP-123"), "ABP-123"));
        assert!(!is_movie_of(&row(Json::Null, "ABP-1234 片名"), "ABP-123"));
        assert!(!is_movie_of(&row(Json::Null, "T28-12 片名"), "T-28"));
        assert!(!is_movie_of(&row(Json::Null, "片名"), "ABP-123"));
        assert!(!is_movie_of(
            &row(Json::str("ABP-124"), "ABP-123"),
            "ABP-123"
        ));
    }
}
