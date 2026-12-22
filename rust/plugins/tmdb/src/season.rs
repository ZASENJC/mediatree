//! 季与集。季合并的偏移计算依赖数据库，归 metadata。

use crate::api::{image, objects, Api, LANGUAGE};
use crate::detail::credit;
use crate::fields::staff;
use plugin_support::json::Json;
use plugin_support::types::{Episode, Host};
use std::collections::BTreeSet;

pub fn fetch_season<H: Host>(api: &mut Api<'_, H>, series_id: &str, season: i64) -> Option<Json> {
    let key = format!("season:{series_id}:{season}");
    let path = format!("/tv/{series_id}/season/{season}");
    api.fetch(&key, &path, &[("language", LANGUAGE)], |data| {
        let mut episodes = Vec::new();
        for episode in objects(&data, "episodes")? {
            episodes.push(Json::object([
                ("episode_number", episode.field("episode_number")),
                ("name", episode.text_field("name")),
                ("overview", episode.text_field("overview")),
                ("still_path", image(episode, "still_path", "w300")),
                ("air_date", episode.field("air_date")),
                ("vote_average", episode.field("vote_average")),
                ("vote_count", episode.field("vote_count")),
                ("runtime", episode.field("runtime")),
            ]));
        }
        Ok(Json::object([
            ("season_number", data.field("season_number")),
            ("name", data.text_field("name")),
            ("overview", data.text_field("overview")),
            ("poster_path", image(&data, "poster_path", "w500")),
            ("air_date", data.field("air_date")),
            ("episode_count", Json::Int(episodes.len() as i64)),
            ("episodes", Json::Array(episodes)),
        ]))
    })
}

pub fn fetch_episode<H: Host>(
    api: &mut Api<'_, H>,
    series_id: &str,
    season: i64,
    episode: i64,
) -> Option<Json> {
    let key = format!("episode:{series_id}:{season}:{episode}");
    let path = format!("/tv/{series_id}/season/{season}/episode/{episode}");
    let params = [("language", LANGUAGE), ("append_to_response", "credits")];
    api.fetch(&key, &path, &params, |data| {
        let credits = data.truthy("credits").cloned().unwrap_or(Json::Null);
        // 常驻演员在前、客串在后，同名只留第一个。
        let mut seen = BTreeSet::new();
        let mut cast = Vec::new();
        for section in ["cast", "guest_stars"] {
            for person in objects(&credits, section)? {
                if let Some(name) = person.non_empty_str("name") {
                    if seen.insert(name.to_string()) {
                        cast.push(credit(person, "character"));
                    }
                }
            }
        }
        let crew = objects(&credits, "crew")?
            .iter()
            .map(|person| credit(person, "job"))
            .collect();
        Ok(Json::object([
            ("episode_number", data.field("episode_number")),
            ("name", data.text_field("name")),
            ("overview", data.text_field("overview")),
            ("still_path", image(&data, "still_path", "w300")),
            ("air_date", data.field("air_date")),
            ("vote_average", data.field("vote_average")),
            ("vote_count", data.field("vote_count")),
            ("runtime", data.field("runtime")),
            ("season_number", data.field("season_number")),
            ("guest_stars", Json::Array(cast.clone())),
            ("cast", Json::Array(cast)),
            ("crew", Json::Array(crew)),
        ]))
    })
}

/// 整季列表加逐集演职员；某一集详情失败只影响那一集的演职员。
pub fn episodes<H: Host>(api: &mut Api<'_, H>, series_id: &str, season: i32) -> Vec<Episode> {
    let Some(listing) = fetch_season(api, series_id, season.into()) else {
        return Vec::new();
    };
    let rows = listing.get("episodes").and_then(Json::as_array);
    let mut episodes = Vec::new();
    for row in rows.unwrap_or_default() {
        let Some(number) = row.get("episode_number").and_then(Json::as_i64) else {
            continue;
        };
        let Ok(episode) = i32::try_from(number) else {
            continue;
        };
        let detail = fetch_episode(api, series_id, season.into(), number).unwrap_or(Json::Null);
        let text = |key: &str| row.non_empty_str(key).map(str::to_string);
        episodes.push(Episode {
            season,
            episode,
            title: text("name"),
            overview: text("overview"),
            still_url: text("still_path"),
            cast: staff(&detail, "cast"),
            crew: staff(&detail, "crew"),
        });
    }
    episodes
}
