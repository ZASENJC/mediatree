//! 媒体库用哪个刮削器，以及它失败之后依次试谁。

use mt_store::queries::library::stored_library_scrapers;
use mt_store::queries::metadata::{scraper_plugins, ScraperPlugin};
use mt_store::queries::{get_library_settings, valid_scraper, QueryError, ScraperAvailability};
use mt_store::ReadOnlyStore;

pub const NONE: &str = "none";
pub const JAVDATABASE: &str = "javdatabase";
pub const COLLECTION: &str = "tmdb_collection";
/// 回退链里的两步，只按标题搜索，不是可以选择的刮削器。
pub const TV_SEARCH: &str = "tmdb_tv_search";
pub const MOVIE_SEARCH: &str = "tmdb_movie_search";

/// 当前可用的刮削器。
#[derive(Debug, Clone)]
pub struct Scrapers {
    available: ScraperAvailability,
    /// 启用着却不能运行的旧 Python 插件：名字和显示名。
    retired: Vec<(String, String)>,
}

/// 媒体库的刮削设置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Library {
    pub scraper: String,
    pub enabled: bool,
    /// 没有保存过设置的库按 `auto` 处理，但不算启用了 javdatabase。
    pub configured: bool,
    /// 原来选的旧 Python 插件的显示名。它不能用了，`scraper` 是代替它的默认刮削器。
    pub retired: Option<String>,
}

/// 旧的 Python 插件不能运行（DIFF-014）。
#[must_use]
pub fn is_legacy(plugin: &ScraperPlugin) -> bool {
    !plugin.builtin && plugin.entrypoint.ends_with(".py")
}

impl Scrapers {
    pub fn load(store: &ReadOnlyStore, builtin_enabled: bool) -> Result<Self, QueryError> {
        let connection = store.connection();
        let plugins = scraper_plugins(connection)?.into_iter();
        let retired = plugins.filter(|plugin| is_legacy(plugin) && plugin.enabled);
        Ok(Self {
            available: ScraperAvailability::load(connection, builtin_enabled)?,
            retired: retired
                .map(|plugin| match plugin.label.is_empty() {
                    true => (plugin.name.clone(), plugin.name),
                    false => (plugin.name, plugin.label),
                })
                .collect(),
        })
    }

    pub fn library(&self, store: &ReadOnlyStore, media_root: &str) -> Result<Library, QueryError> {
        let row = get_library_settings(store.connection(), media_root, &self.available)?;
        let retired = self.retired_in(store, media_root)?;
        Ok(match row {
            Some(row) => Library {
                scraper: row.text("scraper").unwrap_or("auto").to_owned(),
                enabled: row.integer("enabled").unwrap_or(1) != 0,
                configured: true,
                retired,
            },
            None => Library {
                scraper: "auto".to_owned(),
                enabled: true,
                configured: false,
                retired: None,
            },
        })
    }

    fn retired_in(
        &self,
        store: &ReadOnlyStore,
        media_root: &str,
    ) -> Result<Option<String>, QueryError> {
        if self.retired.is_empty() {
            return Ok(None);
        }
        let stored = stored_library_scrapers(store.connection())?.into_iter();
        let mut stored = stored.filter(|(root, _)| root == media_root);
        let stored = stored.find_map(|(_, name)| Some(name?.trim().to_lowercase()));
        let mut retired = self.retired.iter();
        let retired = retired.find(|(name, _)| stored.as_ref() == Some(name));
        Ok(retired.map(|(_, label)| label.clone()))
    }

    /// 可用的内置刮削器。
    #[must_use]
    pub fn has_builtin(&self, name: &str) -> bool {
        self.available.builtin_enabled
            && self
                .available
                .builtin_names
                .iter()
                .any(|known| known == name)
            && !self
                .available
                .disabled_builtins
                .iter()
                .any(|off| off == name)
    }

    /// 已启用的上传插件。
    #[must_use]
    pub fn has_plugin(&self, name: &str) -> bool {
        self.available
            .enabled_plugins
            .iter()
            .any(|known| known == name)
    }

    /// 按番号刮削的库。
    #[must_use]
    pub fn uses_codes(&self, library: &Library) -> bool {
        library.scraper == JAVDATABASE || self.has_plugin(&library.scraper)
    }

    /// 不可用的名字换成默认刮削器。
    #[must_use]
    pub fn normalize(&self, name: Option<&str>) -> String {
        valid_scraper(name, &self.available)
    }

    /// 自动刮削依次尝试的步骤。
    #[must_use]
    pub fn chain(&self, preferred: Option<&str>) -> Vec<String> {
        let name = self.normalize(preferred);
        let mut chain = Vec::new();
        match name.as_str() {
            NONE | COLLECTION => {}
            "bangumi" => {
                chain.push(name);
                if self.has_builtin("tmdb_tv") {
                    chain.push(TV_SEARCH.to_owned());
                }
                if self.has_builtin("tmdb_movie") {
                    chain.push(MOVIE_SEARCH.to_owned());
                }
            }
            _ => chain.push(self.known_or_auto(name)),
        }
        chain
    }

    /// 这一步的来源没有结果时，会不会改用 Bangumi。
    #[must_use]
    pub fn falls_back(&self, step: &str) -> bool {
        matches!(step, "auto" | "tmdb_movie" | "tmdb_tv") && self.has_builtin("bangumi")
    }

    /// 用户要求重刮时只用媒体库自己的刮削器。
    #[must_use]
    pub fn rescrape_chain(&self, preferred: Option<&str>) -> Vec<String> {
        let name = self.normalize(preferred);
        if name == NONE {
            return Vec::new();
        }
        vec![self.known_or_auto(name)]
    }

    /// 手动刮削的步骤：选了刮削器就只用它，否则按媒体库的设置。
    #[must_use]
    pub fn manual_chain(&self, chosen: Option<&str>, library: &Library) -> Vec<String> {
        if chosen.is_some_and(|name| !name.is_empty()) {
            let name = self.normalize(chosen);
            if name != NONE {
                return vec![self.known_or_auto(name)];
            }
        }
        if library.scraper == NONE {
            return vec!["tmdb_movie".to_owned(), "bangumi".to_owned()];
        }
        self.chain(Some(&library.scraper))
    }

    fn known_or_auto(&self, name: String) -> String {
        let builtin = self.available.builtin_names.contains(&name);
        if builtin || self.has_plugin(&name) {
            name
        } else {
            "auto".to_owned()
        }
    }
}

impl Library {
    /// Javdatabase 只能用在明确选了它的库。
    #[must_use]
    pub fn allows_javdatabase(&self) -> bool {
        self.configured && self.enabled && self.scraper == JAVDATABASE
    }

    /// 刮削时告诉用户，他选的插件没有用上。
    #[must_use]
    pub fn notice(&self) -> Option<String> {
        let label = self.retired.as_ref()?;
        Some(format!(
            "“{label}”是旧的 Python 插件，需要按新格式重写后才能使用，这个媒体库已改用默认的刮削器"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn golden(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    fn scrapers(available: ScraperAvailability) -> Scrapers {
        Scrapers {
            available,
            retired: Vec::new(),
        }
    }

    #[test]
    fn chains_match_python() {
        let golden = golden(include_str!(
            "../../../../fixtures/golden/metadata_orchestration/chain_structure.json"
        ));
        let scrapers = scrapers(ScraperAvailability::default());
        for row in golden["rows"].as_array().unwrap() {
            let input = row["input"].as_str();
            assert_eq!(row["normalized"], scrapers.normalize(input), "{row}");
            assert_eq!(row["chain"], Value::from(scrapers.chain(input)), "{row}");
            let rescrape = scrapers.rescrape_chain(input);
            assert_eq!(row["rescrape_chain"], Value::from(rescrape), "{row}");
        }
    }

    #[test]
    fn disabled_scrapers_leave_the_chain() {
        let golden = golden(include_str!(
            "../../../../fixtures/golden/metadata_orchestration/chain_under_plugin_states.json"
        ));
        for state in golden["states"].as_array().unwrap() {
            let mut found = ScraperAvailability::default();
            for (name, row) in state["control_rows"].as_object().unwrap() {
                if row["enabled"] == false || row["deleted"] == true {
                    found.disabled_builtins.push(name.clone());
                }
            }
            found.default_scraper = found.default_excluding(None);
            let scrapers = scrapers(found);
            let label = &state["state"];
            for (name, available) in state["available"].as_object().unwrap() {
                assert_eq!(*available, scrapers.has_builtin(name), "{label}: {name}");
            }
            for (name, expected) in state["chains"].as_object().unwrap() {
                let chain = scrapers.chain(Some(name));
                assert_eq!(expected["chain"], Value::from(chain), "{label}: {name}");
                let normalized = scrapers.normalize(Some(name));
                assert_eq!(expected["normalized"], normalized, "{label}: {name}");
            }
        }
    }
}
