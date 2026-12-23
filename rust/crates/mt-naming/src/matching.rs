//! Comparing scraped titles with local names (Python: `title_match.py`).

use std::collections::HashSet;

use crate::clean::{
    clean_folder_name, clean_folder_name_without_numbers, extract_alpha, extract_cjk,
    extract_romaji,
};
use crate::py::split_whitespace;
use crate::query::is_useful_search_query;

const STOPWORDS: [&str; 8] = ["the", "a", "an", "of", "and", "or", "to", "in"];

/// Whether a scraped title plausibly names the same work as a folder or query.
#[must_use]
pub fn title_matches(scraped_title: &str, folder_name: &str, code: Option<&str>) -> bool {
    let scraped = clean_folder_name(scraped_title);
    let folder = clean_folder_name(folder_name);
    if scraped.is_empty() || folder.is_empty() {
        return false;
    }
    let without_numbers = || {
        // A leading release year (`2019 Up`) is kept as if it were a title number.
        let scraped = clean_folder_name_without_numbers(scraped_title);
        let folder = clean_folder_name_without_numbers(folder_name);
        !scraped.is_empty() && overlaps(&scraped, &folder, 4)
    };
    scraped == folder
        || overlaps(&scraped, &folder, 4)
        || without_numbers()
        || overlaps(&extract_cjk(scraped_title), &extract_cjk(folder_name), 2)
        || overlaps(
            &extract_romaji(scraped_title),
            &extract_romaji(folder_name),
            3,
        )
        || alpha_matches(&extract_alpha(scraped_title), &extract_alpha(folder_name))
        || code.is_some_and(|code| {
            !code.is_empty() && scraped_title.to_uppercase().contains(&code.to_uppercase())
        })
}

/// [`title_matches`] for either title of a candidate against the folder or the query.
#[must_use]
pub fn candidate_title_matches(
    title: &str,
    original_title: Option<&str>,
    folder_name: &str,
    query: &str,
    code: Option<&str>,
) -> bool {
    [title, original_title.unwrap_or_default()]
        .into_iter()
        .any(|title| title_matches(title, folder_name, code) || title_matches(title, query, code))
}

/// Whether `title` is all that `name` says, in one of its languages: `沙丘 Dune`.
#[must_use]
pub fn is_exact_title(title: &str, name: &str) -> bool {
    let (title, name) = (clean_folder_name(title), clean_folder_name(name));
    if title.is_empty() || title == name {
        return !title.is_empty();
    }
    // `F9` does not say `F`, and `她2` does not say `她`.
    let is_word = |word: &str| [extract_cjk(word), extract_alpha(word)].contains(&word.to_owned());
    (is_useful_search_query(&title) || split_whitespace(&name).all(is_word))
        && [extract_cjk(&name), extract_alpha(&name)].contains(&title)
}

fn overlaps(a: &str, b: &str, min_chars: usize) -> bool {
    a.chars().count() >= min_chars
        && b.chars().count() >= min_chars
        && (a.contains(b) || b.contains(a))
}

fn alpha_matches(scraped: &str, folder: &str) -> bool {
    if scraped.len() < 4 || folder.len() < 4 {
        return false;
    }
    if scraped.contains(folder) || folder.contains(scraped) {
        return true;
    }
    let scraped = significant_words(scraped);
    let folder = significant_words(folder);
    let smaller = scraped.len().min(folder.len());
    smaller >= 2 && scraped.intersection(&folder).count() * 4 >= smaller * 3
}

fn significant_words(text: &str) -> HashSet<&str> {
    split_whitespace(text)
        .filter(|word| word.len() > 1 && !STOPWORDS.contains(word))
        .collect()
}
