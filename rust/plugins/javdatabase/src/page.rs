//! 解析影片页与搜索页，正则与 `backend/app/javdb.py` 相同。

use plugin_support::html::unescape;
use plugin_support::json::Json;
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;

/// Python 的 `\s` 比 Rust 多 `\x1c`–`\x1f`。
fn python_regex(pattern: &str) -> Regex {
    Regex::new(&pattern.replace(r"\s", r"[\s\x1c-\x1f]")).expect("内置正则有效")
}

macro_rules! patterns {
    ($($name:ident = $pattern:expr;)*) => {
        $(static $name: LazyLock<Regex> = LazyLock::new(|| python_regex($pattern));)*
    };
}

patterns! {
    TAG = r"<[^>]+>";
    SPACES = r"\s+";
    BOLD = r"<b[^>]*>.*?</b>";
    LINE_BREAK = r"(?is)<br\s*/?>";
    ANCHOR = r"(?is)<a[^>]*>(.*?)</a>";
    HEADING = r"(?is)<h1[^>]*>(.*?)</h1>";
    DATE = r"\d{4}-\d{2}-\d{2}";
    DIGITS = r"[0-9]+";
    RATINGS = r#"(?is)<div[^>]*id="post-ratings[^"]*".*?</div>\s*</div>"#;
    VOTES = r"(?i)([0-9][0-9,]*)\s*(?:votes|vote)";
    POSTER = r#"(?is)<div[^>]+id="poster-container"[^>]*>(.*?)</div>"#;
    IMAGE = r#"(?i)<img[^>]+src="([^"]+)""#;
    POSTER_FALLBACK = r#"(?is)<div[^>]+class="[^"]*\bposter\b[^"]*"[^>]*>.*?<img[^>]+src="([^"]+)""#;
    PREVIEW = r#"(?is)<a([^>]*data-image-(?:src|href)="[^"]+"[^>]*)>"#;
    PREVIEW_URL = r#"(?i)data-image-(?:src|href)="([^"]+)""#;
    ABOUT = concat!(
        r"(?is)<h[1-6][^>]*>[^<]*About[^<]*JAV Movie[^<]*</h[1-6]>(.*?)",
        r#"(?:<h[1-6]|<div[^>]+class="[^"]*\bcomments\b)"#,
    );
    CARD = r#"(?is)<div[^>]+class="[^"]*\bcard\b[^"]*\bborderlesscard\b[^"]*"[^>]*>(.*?)</div>"#;
    // 站点现在输出绝对地址，只取其中的影片路径（DIFF-071）。
    CARD_LINK = r#"(?is)<a[^>]+href="(?:https?://[^"/]*)?(/movies/[^"]+)"[^>]*>(.*?)</a>"#;
    CARD_NUMBER = r"[0-9]{2,6}";
    SERIES = r"[A-Za-z]+";
}

fn collapse(text: &str) -> String {
    SPACES.replace_all(text, " ").trim().to_string()
}

/// 先去标签再反转义，`&lt;b&gt;` 因此会保留为文字。
pub fn clean_text(fragment: &str) -> String {
    collapse(&unescape(&TAG.replace_all(fragment, " ")))
}

fn is_line_break(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

/// `<b>标签:</b> 值` 中的值，只取第一个非空行。找不到标签返回 `None`，没有值返回空串。
fn labeled_text(html: &str, label: &str) -> Option<String> {
    let pattern = python_regex(&format!(
        r"(?is)<(?:p|div|li)[^>]*>\s*<b[^>]*>[^<]*{label}[^<]*</b>\s*[:\-–]?\s*(.*?)</(?:p|div|li)>"
    ));
    let found = pattern.captures(html)?;
    let block = found.get(1).map_or("", |block| block.as_str());
    let block = BOLD.splitn(block, 2).next().unwrap_or("");
    let block = LINE_BREAK.replace_all(block, "\n");
    let line = block
        .split(is_line_break)
        .find(|line| !line.trim().is_empty());
    Some(clean_text(line.unwrap_or("")))
}

/// 标签后的链接文字，去重排序后用逗号连接。
fn labeled_links(html: &str, label: &str) -> Option<String> {
    let pattern = python_regex(&format!(
        r"(?is)<(?:p|div|li)[^>]*>[^<]*<b[^>]*>[^<]*{label}[^<]*</b>(.*?)</(?:p|div|li)>"
    ));
    let links: BTreeSet<String> = pattern
        .captures_iter(html)
        .flat_map(|found| {
            let block = found.get(1).map_or("", |block| block.as_str());
            ANCHOR.captures_iter(block).map(|link| clean_text(&link[1]))
        })
        .filter(|text| !text.is_empty())
        .collect();
    let links: Vec<String> = links.into_iter().collect();
    (!links.is_empty()).then(|| links.join(", "))
}

/// 评分与票数。真实页面已不用这些标记，两项目前总是空（DIFF-070 暂缓）。
fn rating(html: &str) -> (Option<f64>, Option<i64>) {
    let full = html.matches("rating_on.png").count() as f64;
    let half = html.matches("rating_half.png").count() as f64;
    let score = full + half * 0.5;
    let votes = RATINGS.find(html).and_then(|block| {
        let text = collapse(&TAG.replace_all(block.as_str(), " "));
        VOTES.captures(&text)?[1].replace(',', "").parse().ok()
    });
    ((score > 0.0).then_some(score), votes)
}

fn cover(html: &str) -> Option<String> {
    let poster = POSTER.captures(html);
    let image = poster.and_then(|poster| Some(IMAGE.captures(&poster[1])?[1].to_string()));
    image.or_else(|| Some(POSTER_FALLBACK.captures(html)?[1].to_string()))
}

fn previews(html: &str) -> Option<String> {
    let urls: Vec<Json> = PREVIEW
        .captures_iter(html)
        .filter_map(|link| Some(Json::str(&PREVIEW_URL.captures(&link[1])?[1])))
        .take(16)
        .collect();
    (!urls.is_empty()).then(|| Json::Array(urls).dumps())
}

/// 影片页 → 字典，键顺序与 Python 相同（它会原样写进 `scraper_raw`）。
pub fn parse_movie(html: &str, url: &str) -> Json {
    let mut row: Vec<(String, Json)> = Vec::new();
    let mut put = |key: &str, value: Option<Json>| {
        if let Some(value) = value {
            row.push((key.to_string(), value));
        }
    };
    let single = |label: &str| Some(Json::from(labeled_text(html, label)));
    let found = |pattern: &Regex, label: &str| {
        let text = labeled_text(html, label)?;
        Some(pattern.find(&text)?.as_str().to_string())
    };
    put("javdb_url", Some(Json::str(url)));
    let title = HEADING.captures(html).map(|title| clean_text(&title[1]));
    put("title", title.map(Json::String));
    put("dvd_id", single("DVD ID"));
    put(
        "release_date",
        found(&DATE, "Release Date").map(Json::String),
    );
    let runtime = found(&DIGITS, "Runtime").and_then(|text| text.parse().ok());
    put("duration", runtime.map(Json::Int));
    put("studio", single("Studio"));
    put("genre", labeled_links(html, "Genre").map(Json::String));
    put("actress", labeled_links(html, "Idol").map(Json::String));
    put("director", single("Director"));
    put("series", single("Series"));
    let (score, votes) = rating(html);
    put("javdb_score", score.map(Json::Float));
    put("javdb_likes", votes.map(Json::Int));
    put("cover_remote", cover(html).map(Json::String));
    put("javdb_thumbnails", previews(html).map(Json::String));
    let about = ABOUT.captures(html).map(|about| clean_text(&about[1]));
    if let Some(about) = about.filter(|text| text.chars().count() > 10) {
        put("overview", Some(Json::str(&about)));
        put("javdb_comments", Some(Json::Array(vec![Json::str(about)])));
    }
    Json::Object(row)
}

pub struct Card {
    /// `/movies/…`
    pub path: String,
    pub text: String,
}

pub fn cards(html: &str) -> Vec<Card> {
    CARD.captures_iter(html)
        .filter_map(|card| {
            let link = CARD_LINK.captures(card.get(1)?.as_str())?;
            Some(Card {
                path: link[1].to_string(),
                text: clean_text(&link[2]),
            })
        })
        .collect()
}

/// 番号的系列字母，`SSIS-001` → `SSIS`。
fn series(code: &str) -> Option<String> {
    let found = SERIES.find(code)?;
    Some(found.as_str().to_uppercase())
}

/// 搜索不到时站点会返回别的系列，只在同系列里找相近的卡片，避免写入无关影片。
fn series_cards(html: &str, code: &str) -> impl Iterator<Item = Card> {
    let wanted = series(code);
    let cards = cards(html).into_iter();
    cards.filter(move |card| series(&card.text) == wanted)
}

/// 文字含番号的卡片，没有时取同系列的第一张。
pub fn card_for_code(html: &str, code: &str) -> Option<Card> {
    let wanted = code.to_uppercase();
    cards(html)
        .into_iter()
        .find(|card| card.text.to_uppercase().contains(&wanted))
        .or_else(|| series_cards(html, code).next())
}

/// 首个 2–6 位数字与番号最接近的同系列卡片，同样接近时取靠前的；没有数字的不参与。
pub fn closest_card(html: &str, code: &str) -> Option<Card> {
    let number = |text: &str| -> Option<i64> { CARD_NUMBER.find(text)?.as_str().parse().ok() };
    let wanted = number(code).unwrap_or(0);
    series_cards(html, code)
        .filter_map(|card| Some(((number(&card.text)? - wanted).abs(), card)))
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, card)| card)
}
