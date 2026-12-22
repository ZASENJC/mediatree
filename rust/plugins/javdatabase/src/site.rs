//! 按番号查找影片：搜索页 → 直连地址 → 番号变体，以及 24 小时的两层缓存。

use crate::code::is_movie_of;
use crate::page::{card_for_code, parse_movie};
use plugin_support::json::Json;
use plugin_support::types::{cache_read, Host, HttpRequest, Level};

const DEFAULT_BASE: &str = "https://www.javdatabase.com";
const TIMEOUT_MS: u32 = 10_000;
const CACHE_TTL_SECS: u32 = 24 * 60 * 60;
/// 不存在的番号有时返回很短的 200 页面。
const MIN_MOVIE_PAGE_CHARS: usize = 5000;
const HEADERS: [(&str, &str); 3] = [
    (
        "User-Agent",
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36",
    ),
    ("Accept", "text/html,application/xhtml+xml"),
    ("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8"),
];

pub struct Site<'h, H: Host> {
    host: &'h mut H,
    base: String,
    bypass: bool,
}

impl<'h, H: Host> Site<'h, H> {
    pub fn new(host: &'h mut H, bypass: bool) -> Self {
        let base = host.config_get("javdb_base_url").unwrap_or_default();
        let base = base.trim().trim_end_matches('/');
        let base = if base.is_empty() { DEFAULT_BASE } else { base };
        Site {
            base: base.to_string(),
            host,
            bypass,
        }
    }

    /// 旧版本可能把别的番号存在这个键下，命中后也要核对，不符就删掉。
    fn cached(&mut self, key: &str, code: &str) -> Option<Json> {
        let row = cache_read(self.host, self.bypass, key)?;
        if is_movie_of(&row, code) {
            return Some(row);
        }
        self.store(key, &Json::Null);
        None
    }

    fn store(&mut self, key: &str, value: &Json) {
        self.host.cache_put(key, &value.dumps(), CACHE_TTL_SECS);
    }

    /// 番号对应的影片字典。失败只记日志；没有结果时写空值，等于删除旧缓存。
    pub fn movie(&mut self, code: &str) -> Option<Json> {
        let code = code.trim();
        if code.is_empty() {
            return None;
        }
        let key = format!("javdb_search:code:{code}");
        if let Some(row) = self.cached(&key, code) {
            return Some(row);
        }
        let mut row = self.row(code);
        if let Some(Json::Object(pairs)) = &mut row {
            for key in ["source_id", "dvd_id"] {
                if !pairs.iter().any(|(name, _)| name == key) {
                    pairs.push((key.to_string(), Json::str(code)));
                }
            }
        }
        self.store(&key, row.as_ref().unwrap_or(&Json::Null));
        row
    }

    /// 解析结果按番号单独缓存一份，对应数据库表 `javdb_cache`，影片详情接口也读它。
    fn row(&mut self, code: &str) -> Option<Json> {
        let key = format!("javdb_cache:{code}");
        if let Some(row) = self.cached(&key, code) {
            return Some(row);
        }
        match self.find(code) {
            Ok(row) => {
                let row = row?;
                self.store(&key, &row);
                Some(row)
            }
            Err(message) => {
                let message = format!("Javdatabase search error for '{code}': {message}");
                self.host.log(Level::Warn, &message);
                None
            }
        }
    }

    fn find(&mut self, code: &str) -> Result<Option<Json>, String> {
        if let Some(row) = self.search(code, code)? {
            return Ok(Some(row));
        }
        if let Some(row) = self.direct(code, code)? {
            return Ok(Some(row));
        }
        for variant in code_variants(code) {
            if let Some(row) = self.cached(&format!("javdb_cache:{variant}"), code) {
                return Ok(Some(row));
            }
            // 只有字母的变体直连会打开系列页，只用来搜索。
            if variant.contains(|ch: char| ch.is_ascii_digit()) {
                if let Some(row) = self.direct(&variant, code)? {
                    return Ok(Some(row));
                }
            }
            if let Some(row) = self.search(&variant, code)? {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }

    /// 用 `term` 搜索番号为 `code` 的影片。
    fn search(&mut self, term: &str, code: &str) -> Result<Option<Json>, String> {
        let html = self.page(&format!(
            "{}/?post_type=movies%2Cuncensored&s={}",
            self.base,
            encode(term)
        ))?;
        let Some(card) = card_for_code(&html, code) else {
            return Ok(None);
        };
        let url = format!("{}{}/", self.base, card.path.trim_end_matches('/'));
        let row = parse_movie(&self.page(&url)?, &url);
        Ok(Some(row).filter(|row| is_movie_of(row, code)))
    }

    fn direct(&mut self, slug: &str, code: &str) -> Result<Option<Json>, String> {
        let url = format!("{}/movies/{}/", self.base, encode(&slug.to_lowercase()));
        let (status, html) = self.get(&url)?;
        if status != 200 || html.chars().count() <= MIN_MOVIE_PAGE_CHARS {
            return Ok(None);
        }
        Ok(Some(parse_movie(&html, &url)).filter(|row| is_movie_of(row, code)))
    }

    fn page(&mut self, url: &str) -> Result<String, String> {
        let (status, html) = self.get(url)?;
        if (200..300).contains(&status) {
            Ok(html)
        } else {
            Err(format!("status={status}"))
        }
    }

    fn get(&mut self, url: &str) -> Result<(u16, String), String> {
        let headers = HEADERS.map(|(name, value)| (name.to_string(), value.to_string()));
        let response = self.host.http_get(HttpRequest {
            url: url.to_string(),
            headers: headers.to_vec(),
            timeout_ms: TIMEOUT_MS,
        })?;
        let html = String::from_utf8_lossy(&response.body).into_owned();
        Ok((response.status, html))
    }
}

/// 模糊搜索词：去掉连字符，再退到只剩字母前缀。
pub fn code_variants(code: &str) -> Vec<String> {
    let code = code.trim().to_uppercase();
    let compact = code.replace('-', "");
    let letters = code.bytes().take_while(u8::is_ascii_uppercase).count();
    let prefix = &code[..letters];
    let mut variants = Vec::new();
    if compact != code {
        variants.push(compact);
    }
    if letters >= 2 && prefix != code {
        variants.push(prefix.to_string());
    }
    variants
}

fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
