//! Kodi-style NFO files.

use mt_naming::py::{parse_int, strip};
use mt_naming::{extract_imdb_id, py_regex};
use roxmltree::{Document, Node};

use crate::fs::MediaFs;

/// NFO files are a few kilobytes; anything beyond this is not one.
const MAX_NFO_BYTES: u64 = 4 * 1024 * 1024;

py_regex! {
    ISO_DATE = r"\d{4}-\d{2}-\d{2}";
    DECLARED_ENCODING = r#"^<\?xml[^>]*?encoding\s*=\s*["']([A-Za-z0-9._\-]+)["']"#;
}

/// The fields read from an NFO; absent and unusable ones are `None`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Nfo {
    /// The lower-cased root element, such as `movie` or `tvshow`.
    pub nfo_type: String,
    pub title: Option<String>,
    pub original_title: Option<String>,
    pub plot: Option<String>,
    pub year: Option<i64>,
    pub premiered: Option<String>,
    pub rating: Option<f64>,
    pub runtime: Option<i64>,
    /// All genres joined with `, `.
    pub genre: Option<String>,
    pub actors: Vec<String>,
    pub director: Option<String>,
    pub studio: Option<String>,
    /// The entry at TMDB. Its kind follows from `nfo_type`.
    pub tmdb_id: Option<i64>,
    pub imdb_id: Option<String>,
}

/// Reads an NFO file; an unreadable or malformed one gives `None`.
#[must_use]
pub fn parse_nfo(fs: &dyn MediaFs, path: &str) -> Option<Nfo> {
    let parsed = fs
        .read_file(path, MAX_NFO_BYTES)
        .map_err(|error| error.to_string())
        .and_then(|bytes| parse_nfo_bytes(&bytes));
    match parsed {
        Ok(nfo) => Some(nfo),
        Err(reason) => {
            tracing::warn!("无法解析 NFO {path}: {reason}");
            None
        }
    }
}

fn parse_nfo_bytes(bytes: &[u8]) -> Result<Nfo, String> {
    let text = decode(bytes)?;
    // DTDs stay disabled, so entity expansion and external entities cannot occur.
    let document = Document::parse(&text).map_err(|error| error.to_string())?;
    let root = document.root_element();
    let field = |name: &str| children(root, name).next().and_then(text_of);
    let genres: Vec<_> = children(root, "genre").filter_map(text_of).collect();
    let (tmdb_id, imdb_id) = source_ids(root);
    Ok(Nfo {
        nfo_type: root.tag_name().name().to_lowercase(),
        title: field("title"),
        original_title: field("originaltitle"),
        plot: field("plot"),
        year: field("year").and_then(|year| parse_int(&year)),
        premiered: field("premiered")
            .or_else(|| field("release_date"))
            .and_then(|date| ISO_DATE.find(&date).map(|span| date[span].to_owned())),
        rating: field("rating")
            .and_then(|rating| rating.parse().ok())
            .filter(|rating: &f64| rating.is_finite()),
        runtime: field("runtime").and_then(|runtime| parse_int(&runtime)),
        genre: (!genres.is_empty()).then(|| genres.join(", ")),
        actors: children(root, "actor")
            .filter_map(|actor| children(actor, "name").next())
            .filter_map(text_of)
            .collect(),
        director: field("director"),
        studio: field("studio"),
        tmdb_id,
        imdb_id,
    })
}

/// The ids as Kodi, Emby and Jellyfin write them: `<uniqueid type="tmdb">`, `<tmdbid>` or
/// `<id TMDB="…">`. The text of `<id>` counts only when it is an IMDb id, because the
/// number there is the one at TVDB for a series and may be anything for a film.
fn source_ids(root: Node<'_, '_>) -> (Option<i64>, Option<String>) {
    let unique = |source: &'static str| {
        let ids = children(root, "uniqueid");
        ids.filter(move |id| {
            let kind = id.attribute("type").unwrap_or("");
            strip(kind).eq_ignore_ascii_case(source)
        })
        .filter_map(text_of)
    };
    let attribute = |name: &'static str| {
        children(root, "id").filter_map(move |id| id.attribute(name).map(str::to_owned))
    };
    let field = |name| children(root, name).filter_map(text_of);
    let tmdb = unique("tmdb")
        .chain(field("tmdbid"))
        .chain(attribute("TMDB"));
    let imdb = unique("imdb")
        .chain(field("imdbid"))
        .chain(field("imdb_id"))
        .chain(attribute("IMDB"))
        .chain(field("id"));
    (
        tmdb.filter_map(|id| parse_int(&id)).find(|id| *id > 0),
        imdb.filter_map(|id| extract_imdb_id(&id)).next(),
    )
}

fn children<'a, 'input>(
    node: Node<'a, 'input>,
    name: &'a str,
) -> impl Iterator<Item = Node<'a, 'input>> {
    node.children()
        .filter(move |child| child.has_tag_name(name))
}

/// The stripped text before an element's first child element.
fn text_of(node: Node<'_, '_>) -> Option<String> {
    let text: String = node
        .children()
        .take_while(|child| !child.is_element())
        .filter(Node::is_text)
        .filter_map(|child| child.text())
        .collect();
    let text = strip(&text);
    (!text.is_empty()).then(|| text.to_owned())
}

fn decode(bytes: &[u8]) -> Result<String, String> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(256)]);
    let declared = DECLARED_ENCODING
        .first_group(&head)
        .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()));
    // A byte-order mark wins over the declared encoding.
    let (text, encoding, malformed) = declared.unwrap_or(encoding_rs::UTF_8).decode(bytes);
    if malformed {
        return Err(format!("not valid {}", encoding.name()));
    }
    Ok(text.into_owned())
}
