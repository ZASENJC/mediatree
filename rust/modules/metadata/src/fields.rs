//! 插件返回的 `apply-fields` 转成 storaged 认识的字段（Python 的键名）。

use mt_store::pyjson::Value as PyValue;
use serde_json::{json, Map, Value};
use storage_api::args::JavdbCache;

use crate::scrapers::JAVDATABASE;

/// 演职员的键，顺序与 Python 存进数据库的相同，空值存空字符串。
const STAFF: [&str; 7] = [
    "name",
    "role",
    "job",
    "department",
    "person_id",
    "profile_path",
    "source",
];

/// 插件返回的原始数据里的一个键。
pub fn member<'a>(value: &'a PyValue, key: &str) -> Option<&'a PyValue> {
    match value {
        PyValue::Object(pairs) => pairs.iter().find(|(name, _)| name == key).map(|(_, v)| v),
        _ => None,
    }
}

/// 一份刮削结果，一定有标题。
#[derive(Debug, Clone, PartialEq)]
pub struct Scraped {
    pub fields: Map<String, Value>,
    /// 按 ID 精确命中。
    pub exact: bool,
    /// 插件搜索时已经比对过标题。
    pub matched: bool,
}

impl Scraped {
    /// 插件的 `apply-fields`。没有标题时返回 `None`，结构不对时返回 `Err`。
    pub fn from_wire(value: Value, exact: bool, matched: bool) -> Result<Option<Self>, ()> {
        let Value::Object(wire) = value else {
            return if value.is_null() { Ok(None) } else { Err(()) };
        };
        let mut fields = Map::new();
        for (key, value) in wire {
            let value = match key.as_str() {
                "cast" | "crew" => people(&value)?,
                "studios" if !value.is_array() => return Err(()),
                "title" | "cover-remote" if !value.is_string() && !value.is_null() => {
                    return Err(());
                }
                _ => value,
            };
            fields.insert(key.replace('-', "_"), value);
        }
        let scraped = Self {
            fields,
            exact,
            matched,
        };
        Ok(Some(scraped).filter(|scraped| !scraped.title().is_empty()))
    }

    #[must_use]
    pub fn text(&self, key: &str) -> &str {
        self.fields.get(key).and_then(Value::as_str).unwrap_or("")
    }

    #[must_use]
    pub fn title(&self) -> &str {
        self.text("title")
    }

    #[must_use]
    pub fn source(&self) -> &str {
        self.text("scraper_source")
    }

    #[must_use]
    pub fn tmdb_id(&self) -> Option<i64> {
        let id = self.fields.get("tmdb_id")?.as_i64()?;
        (id != 0).then_some(id)
    }

    /// `source_id`，没有时用 TMDB ID。
    #[must_use]
    pub fn source_id(&self) -> String {
        match self.text("source_id") {
            "" => self.tmdb_id().map(|id| id.to_string()).unwrap_or_default(),
            id => id.to_owned(),
        }
    }

    /// 匹配到的是 TMDB 剧集时，它的 ID。
    #[must_use]
    pub fn series(&self) -> Option<i64> {
        let tv = self.source() == "tmdb" && self.text("tmdb_type") == "tv";
        self.tmdb_id().filter(|_| tv)
    }

    /// 剧集有哪些季，只在原始数据里有。
    #[must_use]
    pub fn seasons(&self) -> Vec<i64> {
        self.raw()
            .get("seasons")
            .and_then(Value::as_array)
            .map(|seasons| {
                let number = |season: &Value| season.get("season_number")?.as_i64();
                seasons.iter().filter_map(number).collect()
            })
            .unwrap_or_default()
    }

    /// 详情页从 `javdb_cache` 补系列、片商、评论等字段。
    #[must_use]
    pub fn javdb_cache(&self, code: &str) -> Option<JavdbCache> {
        let data = self.raw();
        let usable = self.source() == JAVDATABASE && !code.is_empty() && !data.is_empty();
        usable.then(|| JavdbCache {
            code: code.to_owned(),
            data,
        })
    }

    #[must_use]
    pub fn raw(&self) -> Map<String, Value> {
        match serde_json::from_str(self.text("scraper_raw")) {
            Ok(Value::Object(raw)) => raw,
            _ => Map::new(),
        }
    }
}

fn people(value: &Value) -> Result<Value, ()> {
    let person = |person: &Value| {
        let person = person.as_object()?;
        let member = |key: &str| {
            let value = person.get(&key.replace('_', "-")).filter(|v| v.is_string());
            (key.to_owned(), value.cloned().unwrap_or(json!("")))
        };
        Some(Value::Object(STAFF.into_iter().map(member).collect()))
    };
    let people = value.as_array().ok_or(())?.iter().map(person);
    people
        .collect::<Option<Vec<_>>>()
        .map(Value::Array)
        .ok_or(())
}
