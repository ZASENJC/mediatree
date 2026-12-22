//! 透传能力：图片、视频、人物、评论、关键词、分级，以及搜索结果的背景图。
//!
//! 返回 Python 对应函数的字典；上游没有、未配置凭据或 `media_type` 非法时返回 `null`，
//! 上游失败时返回错误。

use crate::api::{image, objects, Api, LANGUAGE};
use crate::detail::{fetch, Kind};
use crate::season::{fetch_episode, fetch_season};
use plugin_support::error::Error;
use plugin_support::json::{parse, Json};
use plugin_support::types::Host;
use std::collections::BTreeSet;

struct Args(Json);

impl Args {
    fn number(&self, key: &str) -> Result<i64, Error> {
        match self.0.get(key) {
            Some(Json::Int(number)) => Ok(*number),
            Some(Json::String(text)) => text.parse().map_err(|_| Self::invalid(key)),
            _ => Err(Self::invalid(key)),
        }
    }

    /// 语言与缓存键。Python 的键不含语言；覆写语言时加后缀，免得读到默认语言的结果。
    fn lang(&self, default: &str, key: String) -> (String, String) {
        match self.0.non_empty_str("lang") {
            Some(lang) if lang != default => (lang.to_string(), format!("{key}:{lang}")),
            _ => (default.to_string(), key),
        }
    }

    /// 类型与 `tmdb_id`。类型缺省 `movie`；电影、剧集以外返回 `None`，结果为 `null`。
    fn title(&self) -> Result<Option<(&'static str, i64)>, Error> {
        let id = self.number("tmdb_id")?;
        let value = self.0.non_empty_str("media_type").unwrap_or("movie");
        Ok(match value.to_lowercase().as_str() {
            "movie" => Some(("movie", id)),
            "tv" => Some(("tv", id)),
            _ => None,
        })
    }

    fn invalid(key: &str) -> Error {
        Error::InvalidInput(format!("参数 {key} 缺失或不是整数"))
    }
}

type Payload = Result<Option<Json>, Error>;

pub fn extras<H: Host>(api: &mut Api<'_, H>, kind: &str, args_json: &str) -> Result<String, Error> {
    let args = Args(parse(args_json).map_err(Error::InvalidInput)?);
    let payload = match kind {
        "images" => images(api, &args),
        "videos" => videos(api, &args),
        "reviews" => reviews(api, &args),
        "keywords" => keywords(api, &args),
        "release-dates" => release_dates(api, &args),
        "person" => person(api, &args),
        "person-credits" => person_credits(api, &args),
        "person-images" => person_images(api, &args),
        "season-images" => season_images(api, &args),
        "episode-images" => episode_images(api, &args),
        "season" => {
            let series = args.number("series_id")?.to_string();
            Ok(fetch_season(api, &series, args.number("season_num")?))
        }
        "episode" => {
            let series = args.number("series_id")?.to_string();
            let (season, episode) = (args.number("season_num")?, args.number("ep_num")?);
            Ok(fetch_episode(api, &series, season, episode))
        }
        "search-backdrops" => search_backdrops(api, &args.0),
        _ => Err(Error::InvalidInput(format!("不支持的能力：{kind}"))),
    }?;
    let payload = api.failures.finish(payload)?;
    Ok(payload.unwrap_or(Json::Null).dumps())
}

fn images<H: Host>(api: &mut Api<'_, H>, args: &Args) -> Payload {
    let Some((media_type, id)) = args.title()? else {
        return Ok(None);
    };
    let lang = args.0.non_empty_str("lang").unwrap_or("zh,en,null");
    let key = format!("images:v2:{media_type}:{id}:{lang}");
    let path = format!("/{media_type}/{id}/images");
    Ok(
        api.fetch(&key, &path, &[("include_image_language", lang)], |data| {
            Ok(Json::object([
                ("posters", pictures(&data, "posters", "w500", RATED)?),
                ("backdrops", pictures(&data, "backdrops", "w1280", RATED)?),
                ("logos", pictures(&data, "logos", "w500", &RATED[..3])?),
            ]))
        }),
    )
}

fn videos<H: Host>(api: &mut Api<'_, H>, args: &Args) -> Payload {
    let Some((media_type, id)) = args.title()? else {
        return Ok(None);
    };
    let (lang, key) = args.lang(LANGUAGE, format!("videos:{media_type}:{id}"));
    let path = format!("/{media_type}/{id}/videos");
    Ok(api.fetch(&key, &path, &[("language", &lang)], |data| {
        let fields = [
            "key",
            "name",
            "site",
            "type",
            "size",
            "official",
            "published_at",
        ];
        let videos = rows(&data, "results", Some("key"), &fields)?;
        Ok(Json::object([("results", videos)]))
    }))
}

fn keywords<H: Host>(api: &mut Api<'_, H>, args: &Args) -> Payload {
    let Some((media_type, id)) = args.title()? else {
        return Ok(None);
    };
    let key = format!("keywords:{media_type}:{id}");
    let path = format!("/{media_type}/{id}/keywords");
    Ok(api.fetch(&key, &path, &[], |data| {
        // 电影用 `keywords`，剧集用 `results`。
        let lists = ["keywords", "results"];
        let list = lists.iter().find(|list| data.truthy(list).is_some());
        let keywords = match list {
            Some(list) => rows(&data, list, Some("name"), &["id", "name"])?,
            None => Json::Array(Vec::new()),
        };
        Ok(Json::object([("keywords", keywords)]))
    }))
}

/// 图片条目在 `url` 之外的字段：（输出名，上游名）。
type Fields = [(&'static str, &'static str)];

const RATED: &Fields = &[
    ("width", "width"),
    ("height", "height"),
    ("language", "iso_639_1"),
    ("vote_count", "vote_count"),
    ("vote_average", "vote_average"),
];

fn pictures(data: &Json, list: &str, size: &str, fields: &Fields) -> Result<Json, String> {
    let mut out = Vec::new();
    for item in objects(data, list)? {
        let url = image(item, "file_path", size);
        if url == Json::Null {
            continue;
        }
        let mut entry = vec![("url".to_string(), url)];
        entry.extend(
            fields
                .iter()
                .map(|(name, source)| (name.to_string(), item.field(source))),
        );
        out.push(Json::Object(entry));
    }
    Ok(Json::Array(out))
}

/// 逐条挑选字段；`required` 为假值的条目丢弃。
fn rows(data: &Json, list: &str, required: Option<&str>, fields: &[&str]) -> Result<Json, String> {
    Ok(Json::Array(
        objects(data, list)?
            .iter()
            .filter(|item| required.is_none_or(|key| item.truthy(key).is_some()))
            .map(|item| pick(item, fields))
            .collect(),
    ))
}

fn pick(item: &Json, fields: &[&str]) -> Json {
    Json::Object(
        fields
            .iter()
            .map(|key| (key.to_string(), item.field(key)))
            .collect(),
    )
}

fn reviews<H: Host>(api: &mut Api<'_, H>, args: &Args) -> Payload {
    let page = match args.0.get("page") {
        None | Some(Json::Null) => 1,
        Some(_) => args.number("page")?,
    };
    let Some((media_type, id)) = args.title()? else {
        return Ok(None);
    };
    let (lang, key) = args.lang("en-US", format!("reviews:{media_type}:{id}:{page}"));
    let path = format!("/{media_type}/{id}/reviews");
    let params = [("language", lang.as_str()), ("page", &page.to_string())];
    Ok(api.fetch(&key, &path, &params, |data| {
        let fields = [
            "id",
            "author",
            "author_details",
            "content",
            "created_at",
            "url",
        ];
        Ok(Json::object([
            ("page", data.field("page")),
            ("total_pages", data.field("total_pages")),
            ("total_results", data.field("total_results")),
            ("results", rows(&data, "results", None, &fields)?),
        ]))
    }))
}

fn release_dates<H: Host>(api: &mut Api<'_, H>, args: &Args) -> Payload {
    let id = args.number("tmdb_id")?;
    let path = format!("/movie/{id}/release_dates");
    Ok(
        api.fetch(&format!("release_dates:{id}"), &path, &[], |data| {
            let fields = ["certification", "release_date", "type", "note"];
            let mut countries = Vec::new();
            for country in objects(&data, "results")? {
                let dates = rows(country, "release_dates", None, &fields)?;
                countries.push(Json::object([
                    ("iso_3166_1", country.field("iso_3166_1")),
                    ("release_dates", dates),
                ]));
            }
            Ok(Json::object([("results", Json::Array(countries))]))
        }),
    )
}

fn person<H: Host>(api: &mut Api<'_, H>, args: &Args) -> Payload {
    let id = args.number("person_id")?;
    let (lang, key) = args.lang(LANGUAGE, format!("person:{id}"));
    let params = [
        ("language", lang.as_str()),
        ("append_to_response", "external_ids"),
    ];
    Ok(api.fetch(&key, &format!("/person/{id}"), &params, |data| {
        let external = data.truthy("external_ids").cloned().unwrap_or(Json::Null);
        Ok(Json::object([
            ("id", data.field("id")),
            ("name", data.text_field("name")),
            ("biography", data.text_field("biography")),
            ("birthday", data.field("birthday")),
            ("deathday", data.field("deathday")),
            ("place_of_birth", data.field("place_of_birth")),
            ("homepage", data.field("homepage")),
            ("profile_path", image(&data, "profile_path", "w300")),
            ("known_for_department", data.field("known_for_department")),
            ("imdb_id", external.field("imdb_id")),
            ("facebook_id", external.field("facebook_id")),
            ("instagram_id", external.field("instagram_id")),
            ("twitter_id", external.field("twitter_id")),
        ]))
    }))
}

fn person_credits<H: Host>(api: &mut Api<'_, H>, args: &Args) -> Payload {
    let id = args.number("person_id")?;
    let (lang, key) = args.lang(LANGUAGE, format!("person_credits:{id}"));
    let path = format!("/person/{id}/combined_credits");
    Ok(api.fetch(&key, &path, &[("language", &lang)], |data| {
        let credits = |section: &str| -> Result<Json, String> {
            let items = objects(&data, section)?;
            Ok(Json::Array(items.iter().map(person_credit).collect()))
        };
        Ok(Json::object([
            ("cast", credits("cast")?),
            ("crew", credits("crew")?),
        ]))
    }))
}

fn person_credit(item: &Json) -> Json {
    let title = item.truthy("title").cloned();
    let date = item.truthy("release_date").cloned();
    Json::object([
        ("id", item.field("id")),
        ("title", title.unwrap_or_else(|| item.text_field("name"))),
        ("media_type", item.field("media_type")),
        ("character", item.field("character")),
        ("job", item.field("job")),
        (
            "release_date",
            date.unwrap_or_else(|| item.field("first_air_date")),
        ),
        ("poster_url", image(item, "poster_path", "w300")),
        ("vote_average", item.field("vote_average")),
        ("overview", item.text_field("overview")),
    ])
}

fn person_images<H: Host>(api: &mut Api<'_, H>, args: &Args) -> Payload {
    let id = args.number("person_id")?;
    let path = format!("/person/{id}/images");
    Ok(
        api.fetch(&format!("person_images:{id}"), &path, &[], |data| {
            let fields = [RATED[0], RATED[1], RATED[3]];
            let profiles = pictures(&data, "profiles", "w300", &fields)?;
            Ok(Json::object([("profiles", profiles)]))
        }),
    )
}

fn season_images<H: Host>(api: &mut Api<'_, H>, args: &Args) -> Payload {
    let (series, season) = (args.number("series_id")?, args.number("season_num")?);
    let (lang, key) = args.lang("zh,null", format!("season_images:{series}:{season}"));
    let path = format!("/tv/{series}/season/{season}/images");
    let params = [("include_image_language", lang.as_str())];
    Ok(api.fetch(&key, &path, &params, |data| {
        let posters = pictures(&data, "posters", "w500", RATED)?;
        Ok(Json::object([("posters", posters)]))
    }))
}

fn episode_images<H: Host>(api: &mut Api<'_, H>, args: &Args) -> Payload {
    let (series, season) = (args.number("series_id")?, args.number("season_num")?);
    let episode = args.number("ep_num")?;
    let key = format!("episode_images:{series}:{season}:{episode}");
    let (lang, key) = args.lang("zh,null", key);
    let path = format!("/tv/{series}/season/{season}/episode/{episode}/images");
    let params = [("include_image_language", lang.as_str())];
    Ok(api.fetch(&key, &path, &params, |data| {
        let fields = [RATED[0], RATED[1], RATED[3], RATED[4]];
        let stills = pictures(&data, "stills", "w300", &fields)?;
        Ok(Json::object([("stills", stills)]))
    }))
}

/// 为搜索结果逐条补背景图。其他来源的行原样返回，`backdrop_url` 为 `null`。
fn search_backdrops<H: Host>(api: &mut Api<'_, H>, args: &Json) -> Payload {
    let results = objects(args, "results")
        .map_err(|_| Error::InvalidInput("results 必须是对象数组".into()))?;
    let mut seen = BTreeSet::new();
    let mut backdrops = Vec::new();
    let mut found = false;
    for row in results {
        let Some(id) = row.truthy("source_id") else {
            continue;
        };
        let source = row.text_field("source");
        let media_type = row
            .get("media_type")
            .cloned()
            .unwrap_or_else(|| Json::str("movie"));
        if !seen.insert((source.dumps(), media_type.dumps(), id.dumps())) {
            continue;
        }
        let kind = match (source.as_str(), media_type.as_str()) {
            (Some("tmdb"), Some("tv")) => Some(Kind::Tv),
            (Some("tmdb"), _) => Some(Kind::Movie),
            (Some("tmdb_collection"), _) => Some(Kind::Collection),
            _ => None,
        };
        let detail = kind
            .and_then(|kind| fetch(api, kind, &id.py_str()))
            .filter(|detail| detail.truthy("title").is_some());
        found |= detail.is_some();
        let backdrop = detail.map_or(Json::Null, |detail| {
            Json::str(detail.non_empty_str("backdrop_url").unwrap_or(""))
        });
        backdrops.push(Json::object([
            ("source_id", id.clone()),
            ("source", source),
            ("media_type", media_type),
            ("backdrop_url", backdrop),
            ("poster_url", row.field("poster_url")),
        ]));
    }
    // 一条都没查到而且出过错，交给上层报告；只缺几条时照常返回。
    Ok((found || !api.failures.any()).then_some(Json::Array(backdrops)))
}
