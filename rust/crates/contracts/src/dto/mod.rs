//! Route DTOs (03-contracts.md §1).
//!
//! [`generated`] holds one type per response shape, generated from the A6 corpus
//! by `tools/generate_dtos.py`. This module adds the two things a generator
//! cannot express on its own: [`Number`] (Python's `int` vs `float`) and the
//! documented reading order for the annotations the generator emits.
//!
//! # Reading the generated code
//!
//! | annotation | meaning |
//! |---|---|
//! | `pub x: T` | always present, never `null` |
//! | `pub x: Option<T>` | present, sometimes `null` |
//! | `#[serde(default, skip_serializing_if = "Option::is_none")] pub x: Option<T>` | present or absent, never `null` |
//! | `#[serde(default, skip_serializing_if = "Option::is_none")] pub x: Option<Option<T>>` | present, absent, **or** `null` |
//! | `pub x: crate::dto::Number` | `int` in some rows, `float` in others |
//! | `#[serde(untagged)] enum` | the handler returns more than one key set |
//! | `pub x: serde_json::Value` | genuinely dynamic (`scraper_raw.raw`, a TMDB passthrough) |
//!
//! The `Option<Option<T>>` form is the only one that round-trips all three states
//! — see `tests/corpus_roundtrip.rs`, which asserts this against the corpus.

/// The generated response DTOs.
///
/// Every struct here corresponds to a JSON shape recorded in
/// `fixtures/http-corpus/`, and its field order is the recorded key order. See the
/// module-level table in [`crate::dto`] for how to read the annotations.
///
/// Field documentation is deliberately absent: the corpus is the documentation,
/// and a per-field doc comment would be a second, hand-maintained description of
/// the same field that could disagree with it. The struct-level doc names the
/// route(s) that return the shape, which is what a reader needs to look it up.
#[allow(missing_docs)]
pub mod generated;

use std::fmt;

use serde::{Deserialize, Serialize};

/// A JSON number whose Python type is not stable across rows.
///
/// `docs/rust-refactor/03-contracts.md` §1.2: "数字类型（`int` 还是 `float`，例如
/// `duration`、`position`）" must be reproduced exactly, and the A6 corpus shows
/// the same field being both. The clearest case is `GET /api/progress/{id}`:
///
/// ```text
/// {"position":1800.0,"played":false,"progress_percent":22.058823529411764}
/// {"position":0,"played":false,"progress_percent":0}
/// ```
///
/// The first row comes from `position = playback_position_ticks / 10_000_000`
/// (a `float`), the second from the early-return `{"position": 0, …}` (an `int`).
/// Coercing either way would change the serialized bytes, and the frontend's
/// `progress_percent` is rendered as an integer in one place and a fraction in
/// another.
///
/// The variant is chosen at **deserialize** time from the JSON token itself:
/// `0` becomes [`Number::Int`], `0.0` becomes [`Number::Float`]. Serialization
/// writes the variant back unchanged, which is what makes the round-trip
/// byte-identical.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Number {
    /// A JSON integer (Python `int`).
    Int(i64),
    /// A JSON float (Python `float`), including `0.0` and negative zero.
    Float(f64),
}

impl Number {
    /// The value as `f64`, for arithmetic that does not care about the form.
    #[must_use]
    pub fn as_f64(self) -> f64 {
        match self {
            Number::Int(value) => {
                #[allow(clippy::cast_precision_loss)]
                let converted = value as f64;
                converted
            }
            Number::Float(value) => value,
        }
    }

    /// The value as `i64` when it is integral, matching Python's `int(x)`.
    #[must_use]
    pub fn as_i64(self) -> Option<i64> {
        match self {
            Number::Int(value) => Some(value),
            Number::Float(value) if value.fract() == 0.0 && value.is_finite() => {
                #[allow(clippy::cast_possible_truncation)]
                let converted = value as i64;
                Some(converted)
            }
            Number::Float(_) => None,
        }
    }

    /// Whether this number was a Python `int`.
    #[must_use]
    pub fn is_int(self) -> bool {
        matches!(self, Number::Int(_))
    }

    /// Whether this number was a Python `float`.
    #[must_use]
    pub fn is_float(self) -> bool {
        matches!(self, Number::Float(_))
    }

    /// `true` when the value is zero in either form.
    #[must_use]
    pub fn is_zero(self) -> bool {
        self.as_f64() == 0.0
    }
}

impl fmt::Display for Number {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Number::Int(value) => write!(formatter, "{value}"),
            Number::Float(value) => write!(formatter, "{value}"),
        }
    }
}

impl From<i64> for Number {
    fn from(value: i64) -> Self {
        Number::Int(value)
    }
}

impl From<f64> for Number {
    fn from(value: f64) -> Self {
        Number::Float(value)
    }
}

/// A JSON object whose keys are data rather than field names, preserving order.
///
/// The corpus has exactly one such position: `GET /api/scan/status` returns
/// `{"roots": {"fixtures/upstream": {...}}}`, keyed by media root. A generated
/// struct per key would be wrong (the keys are library paths), and
/// `serde_json::Map` alone cannot carry a typed value, so this is a thin
/// order-preserving wrapper over `Vec<(String, V)>`.
///
/// Serialization writes the pairs in insertion order, which is what makes the
/// corpus round-trip byte-identical; a `BTreeMap` would sort the library roots.
/// Deserialization accepts a JSON *object* (a `Vec<(String, V)>` would require an
/// array), which is why [`Deserialize`] is implemented by hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderedMap<V>(Vec<(String, V)>);

impl<V: Serialize> Serialize for OrderedMap<V> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, value) in &self.0 {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

impl<'de, V: serde::Deserialize<'de>> serde::Deserialize<'de> for OrderedMap<V> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MapVisitor<V>(std::marker::PhantomData<V>);

        impl<'de, V: serde::Deserialize<'de>> serde::de::Visitor<'de> for MapVisitor<V> {
            type Value = OrderedMap<V>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut access: A,
            ) -> Result<Self::Value, A::Error> {
                let mut pairs = Vec::with_capacity(access.size_hint().unwrap_or(0));
                while let Some((key, value)) = access.next_entry::<String, V>()? {
                    pairs.push((key, value));
                }
                Ok(OrderedMap(pairs))
            }
        }

        deserializer.deserialize_map(MapVisitor(std::marker::PhantomData))
    }
}

impl<V> Default for OrderedMap<V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<V> OrderedMap<V> {
    /// Wraps existing pairs, preserving their order.
    #[must_use]
    pub fn new(pairs: Vec<(String, V)>) -> Self {
        Self(pairs)
    }

    /// The value for `key`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&V> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    /// The number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the map is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Iterates `(key, value)` pairs in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &V)> {
        self.0.iter().map(|(key, value)| (key.as_str(), value))
    }

    /// The keys in insertion order.
    #[must_use]
    pub fn keys(&self) -> Vec<&str> {
        self.0.iter().map(|(key, _)| key.as_str()).collect()
    }
}

impl<V> FromIterator<(String, V)> for OrderedMap<V> {
    fn from_iter<T: IntoIterator<Item = (String, V)>>(iter: T) -> Self {
        Self(iter.into_iter().collect())
    }
}

impl<V> IntoIterator for OrderedMap<V> {
    type Item = (String, V);
    type IntoIter = std::vec::IntoIter<(String, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

/// A field that Python can serialise as **absent**, **`null`**, or a value.
///
/// `03-contracts.md` §1.2 makes the three states distinct, and the A6 corpus
/// contains a field that uses all three: `metadata.alternative_covers`'
/// `covers[].language` is `"zh"` in 142 rows, `null` in 15 and absent in 6.
///
/// # Why not `Option<Option<T>>`
///
/// It looks like the obvious encoding, and it does not work: serde's
/// `Deserialize for Option<T>` maps a JSON `null` to `None`, so the inner `None`
/// is unreachable and an explicit `"key": null` silently becomes an absent key.
/// The first version of this crate used `Option<Option<T>>` and the corpus test
/// caught the collapse at byte 22111 of record 54.
///
/// # How this type works
///
/// Absence is handled by `#[serde(default)]` + `skip_serializing_if` on the field,
/// so [`Deserialize`] is only ever called when the key *is* present — which makes
/// "we are being asked to deserialize" mean "not absent". Within that call, a
/// `null` body means [`TriState::Null`] and anything else is [`TriState::Value`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum TriState<T> {
    /// The key is not serialised at all. This is the default because a missing
    /// key is what `#[serde(default)]` implies.
    #[default]
    Absent,
    /// The key is present with an explicit `null`.
    Null,
    /// The key is present with a value.
    Value(T),
}

impl<T> TriState<T> {
    /// Whether the key must be omitted.
    #[must_use]
    pub fn is_absent(&self) -> bool {
        matches!(self, TriState::Absent)
    }

    /// Whether the key is an explicit `null`.
    #[must_use]
    pub fn is_null(&self) -> bool {
        matches!(self, TriState::Null)
    }

    /// The value, when the key held one.
    #[must_use]
    pub fn value(&self) -> Option<&T> {
        match self {
            TriState::Value(value) => Some(value),
            _ => None,
        }
    }
}

impl<T: Serialize> Serialize for TriState<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            // Unreachable in practice (`skip_serializing_if` prevents it), but
            // serialising as `null` is the safest fallback: it never invents a
            // value.
            TriState::Absent | TriState::Null => serializer.serialize_none(),
            TriState::Value(value) => value.serialize(serializer),
        }
    }
}

impl<'de, T: serde::Deserialize<'de>> serde::Deserialize<'de> for TriState<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Collapse to `Option` first: `None` here means the JSON body was
        // `null`, because an absent key never reaches `deserialize`.
        let value: Option<T> = Option::deserialize(deserializer)?;
        Ok(match value {
            Some(value) => TriState::Value(value),
            None => TriState::Null,
        })
    }
}

impl<T> From<Option<T>> for TriState<T> {
    fn from(value: Option<T>) -> Self {
        match value {
            Some(value) => TriState::Value(value),
            None => TriState::Null,
        }
    }
}

/// Values of the `sort` query parameter, as the frozen backend accepts them.
///
/// `constants/sortOptions.ts` in the frontend is the client-side twin; the
/// backend falls back to `created_desc` for anything unrecognised
/// (`database.py` sort mapping), which is why [`SortOrder::parse`] returns
/// `None` rather than erroring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    /// `created_desc` — the default for `/api/movies` and `/api/favorites`.
    CreatedDesc,
    /// `created_asc`
    CreatedAsc,
    /// `title_asc`
    TitleAsc,
    /// `title_desc`
    TitleDesc,
    /// `release_desc`
    ReleaseDesc,
    /// `release_asc`
    ReleaseAsc,
    /// `score_desc`
    ScoreDesc,
    /// `updated_desc`
    UpdatedDesc,
}

impl SortOrder {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SortOrder::CreatedDesc => "created_desc",
            SortOrder::CreatedAsc => "created_asc",
            SortOrder::TitleAsc => "title_asc",
            SortOrder::TitleDesc => "title_desc",
            SortOrder::ReleaseDesc => "release_desc",
            SortOrder::ReleaseAsc => "release_asc",
            SortOrder::ScoreDesc => "score_desc",
            SortOrder::UpdatedDesc => "updated_desc",
        }
    }

    /// Parses a wire value; `None` for anything the backend does not recognise
    /// (the caller then applies the Python default rather than rejecting).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|order| order.as_str() == text)
    }

    /// Every accepted value.
    pub const ALL: [SortOrder; 8] = [
        SortOrder::CreatedDesc,
        SortOrder::CreatedAsc,
        SortOrder::TitleAsc,
        SortOrder::TitleDesc,
        SortOrder::ReleaseDesc,
        SortOrder::ReleaseAsc,
        SortOrder::ScoreDesc,
        SortOrder::UpdatedDesc,
    ];

    /// The backend's default when the client sends nothing.
    #[must_use]
    pub fn default_sort() -> Self {
        SortOrder::CreatedDesc
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The distinction 03 §1.2 forbids collapsing.
    #[test]
    fn int_and_float_are_preserved_through_a_round_trip() {
        let int_text = r#"{"position":0,"played":false,"progress_percent":0}"#;
        let float_text =
            r#"{"position":1800.0,"played":false,"progress_percent":22.058823529411764}"#;

        let parsed: generated::UserStateProgressGetResponse =
            serde_json::from_str(int_text).expect("int form must parse");
        assert!(parsed.position.is_int());
        assert!(parsed.progress_percent.is_int());
        assert_eq!(serde_json::to_string(&parsed).unwrap(), int_text);

        let parsed: generated::UserStateProgressGetResponse =
            serde_json::from_str(float_text).expect("float form must parse");
        assert!(parsed.position.is_float());
        assert!(parsed.progress_percent.is_float());
        assert_eq!(serde_json::to_string(&parsed).unwrap(), float_text);
    }

    #[test]
    fn zero_keeps_its_form() {
        assert_eq!(serde_json::to_string(&Number::Int(0)).unwrap(), "0");
        assert_eq!(serde_json::to_string(&Number::Float(0.0)).unwrap(), "0.0");
        assert!(Number::Int(0).is_zero());
        assert!(Number::Float(0.0).is_zero());
    }

    #[test]
    fn conversions_follow_pythons_int() {
        assert_eq!(Number::Int(7).as_i64(), Some(7));
        assert_eq!(Number::Float(7.0).as_i64(), Some(7));
        assert_eq!(Number::Float(7.5).as_i64(), None);
        assert_eq!(Number::Int(3).as_f64(), 3.0);
        assert_eq!(Number::Float(3.25).as_f64(), 3.25);
    }

    /// `0/1` must stay an integer and `true/false` must stay a boolean, in both
    /// directions, on the real payload (corpus seq 28).
    #[test]
    fn zero_one_versus_boolean_is_not_normalised() {
        let recorded = r#"[{"media_root":"fixtures/media","scraper":"auto","tmdb_key":"","password_hash":null,"enabled":1}]"#;
        let parsed: generated::LibrarySetting =
            serde_json::from_str(recorded).expect("library settings must parse");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].enabled, 1);
        assert_eq!(serde_json::to_string(&parsed).unwrap(), recorded);

        // A booleans-that-look-like-ints field stays a bool (corpus seq 57).
        let recorded = r#"{"items":[{"path":"fixtures/media","label":"media","movie_count":21,"locked":false,"scraper":"auto"}]}"#;
        let parsed: generated::CatalogMediaRootsResponse =
            serde_json::from_str(recorded).expect("media roots must parse");
        assert!(!parsed.items[0].locked);
        assert_eq!(serde_json::to_string(&parsed).unwrap(), recorded);
    }

    #[test]
    fn sort_order_round_trips_and_rejects_unknown_values() {
        for order in SortOrder::ALL {
            assert_eq!(SortOrder::parse(order.as_str()), Some(order));
            assert_eq!(
                serde_json::to_string(&order).unwrap(),
                format!("\"{}\"", order.as_str())
            );
        }
        assert_eq!(SortOrder::parse("nonsense"), None);
        assert_eq!(SortOrder::default_sort(), SortOrder::CreatedDesc);
    }
}
