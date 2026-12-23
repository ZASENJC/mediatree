//! Runs every public naming function over JSON names from stdin, for `tools/compare.py`.

use std::io::Read;

use mt_naming::*;
use serde_json::{json, Value};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let cases: Vec<[String; 2]> = serde_json::from_str(&input)?;
    let results: Vec<Value> = cases
        .iter()
        .map(|[name, other]| probe(name, other))
        .collect();
    println!("{}", Value::Array(results));
    Ok(())
}

fn probe(name: &str, other: &str) -> Value {
    let info = parse_anime_filename(name);
    let token = extract_tmdb_token(name, "").map(|token| {
        let kind = token.media_type.map(MediaType::as_str);
        json!([token.id, kind, token.raw, token.explicit])
    });
    let hints = MediaTypeHints {
        folder_levels: other,
        ..MediaTypeHints::default()
    };
    let media = infer_tmdb_media_type(&hints, &[name]);
    json!({
        "anime": [info.clean_title, info.episode, info.episode_label, info.display_title],
        "season_in_name": info.season,
        "title_key": normalize_title_key(name),
        "extension": strip_known_extension(name),
        "language_suffix": strip_language_suffix(name),
        "release_group": strip_release_group(name),
        "tags": [is_language_tag(name), is_technical_tag(name), is_year_token(name)],
        "loose_episode": extract_episode_number_loose(name),
        "code": extract_code(name, true),
        "code_no_clean": extract_code(name, false),
        "jav_code": extract_jav_code(name),
        "imdb": extract_imdb_id(name),
        "tmdb": token,
        "remove_tmdb": remove_tmdb_id_token(name),
        "clean_folder": clean_folder_name(name),
        "identifier": generate_folder_identifier(name),
        "scripts": [extract_cjk(name), extract_alpha(name), extract_romaji(name)],
        "matches": title_matches(name, other, extract_code(other, true).as_deref()),
        "queries": build_search_queries(&[name, other]),
        "specific": is_specific_search_query(name),
        "season": [
            json!(is_season_folder(name)),
            json!(infer_season_number(name, other, None, None)),
            json!(folder_season_sort_key(name)),
        ],
        "media_type": [
            json!(media.reasons),
            json!(media.inferred.map(MediaType::as_str)),
        ],
    })
}
