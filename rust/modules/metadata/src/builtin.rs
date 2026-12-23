//! 内置刮削器的清单。内容与 Python 的 `builtin_plugins/scrapers/*/plugin.json` 逐字相同，
//! 换回 Python 版时它不用改写这些行。

use mt_store::queries::metadata::ScraperPlugin;
use storage_api::args::PluginManifest;

use crate::scrapers::{COLLECTION, JAVDATABASE, NONE};

pub struct Builtin {
    pub name: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    class_name: &'static str,
    media_types: &'static [&'static str],
    pub requires_api_key: bool,
}

pub const BUILTINS: [Builtin; 7] = [
    Builtin {
        name: "auto",
        label: "Auto",
        description: "MediaTree fallback chain: IMDB/TMDB ID, TMDB title, then Bangumi",
        class_name: "BuiltinAutoScraper",
        media_types: &["movie", "tv", "anime", "jav"],
        requires_api_key: false,
    },
    Builtin {
        name: "bangumi",
        label: "Bangumi",
        description: "Bangumi anime and TV scraper",
        class_name: "BuiltinBangumiScraper",
        media_types: &["tv", "anime"],
        requires_api_key: false,
    },
    Builtin {
        name: JAVDATABASE,
        label: "Javdatabase",
        description: "Javdatabase movie scraper",
        class_name: "BuiltinJavdatabaseScraper",
        media_types: &["movie", "jav"],
        requires_api_key: false,
    },
    Builtin {
        name: NONE,
        label: "None",
        description: "Disable network scraping",
        class_name: "BuiltinNoneScraper",
        media_types: &[],
        requires_api_key: false,
    },
    Builtin {
        name: COLLECTION,
        label: "TMDB Collection",
        description: "The Movie Database collection scraper",
        class_name: "BuiltinTMDBCollectionScraper",
        media_types: &["collection"],
        requires_api_key: true,
    },
    Builtin {
        name: "tmdb_movie",
        label: "TMDB Movie",
        description: "The Movie Database movie scraper",
        class_name: "BuiltinTMDBMovieScraper",
        media_types: &["movie"],
        requires_api_key: true,
    },
    Builtin {
        name: "tmdb_tv",
        label: "TMDB TV",
        description: "The Movie Database TV scraper",
        class_name: "BuiltinTMDBTVScraper",
        media_types: &["tv"],
        requires_api_key: true,
    },
];

impl Builtin {
    #[must_use]
    pub fn sorted_media_types(&self) -> Vec<&'static str> {
        let mut types = self.media_types.to_vec();
        types.sort_unstable();
        types
    }

    #[must_use]
    pub fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.name.to_owned(),
            version: "1.0.0".to_owned(),
            label: self.label.to_owned(),
            description: self.description.to_owned(),
            supported_media_types: self.media_types.iter().map(ToString::to_string).collect(),
            entrypoint: "plugin.py".to_owned(),
            class_name: self.class_name.to_owned(),
        }
    }

    /// 数据库里这一行是否已经是最新的。
    fn matches(&self, row: &ScraperPlugin) -> bool {
        let wanted = self.manifest();
        let types: Option<Vec<String>> = serde_json::from_str(&row.supported_media_types).ok();
        row.name == wanted.name
            && row.version == wanted.version
            && row.label == wanted.label
            && row.description == wanted.description
            && row.entrypoint == wanted.entrypoint
            && row.class_name == wanted.class_name
            && types == Some(wanted.supported_media_types)
    }
}

/// 七个内置行是否都在，并且是最新的。
#[must_use]
pub fn is_current(rows: &[ScraperPlugin]) -> bool {
    let is_there = |builtin: &Builtin| rows.iter().any(|row| builtin.matches(row));
    BUILTINS.iter().all(is_there)
}
