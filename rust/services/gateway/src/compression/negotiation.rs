//! Accept-Encoding weights from all field lines (RFC 9110 §12.5.3).

use axum::http::{header, HeaderMap};
use std::collections::HashMap;

pub(super) struct Offers {
    present: bool,
    weights: HashMap<String, u16>,
}

impl Offers {
    pub(super) fn from_headers(headers: &HeaderMap) -> Self {
        let mut weights = HashMap::new();
        for field in headers.get_all(header::ACCEPT_ENCODING) {
            for item in field.as_bytes().split(|&byte| byte == b',') {
                let Ok(item) = std::str::from_utf8(item) else {
                    continue;
                };
                let (coding, weight) =
                    item.split_once(';')
                        .map_or((item, 1000), |(coding, params)| {
                            let q = params
                                .trim()
                                .split_once('=')
                                .filter(|(name, _)| name.trim().eq_ignore_ascii_case("q"))
                                .and_then(|(_, value)| qvalue(value.trim()));
                            (coding, q.unwrap_or(0))
                        });
                let coding = coding.trim();
                if !coding.is_empty() {
                    // Conflicting duplicates: an explicit refusal is never lost.
                    weights
                        .entry(coding.to_ascii_lowercase())
                        .and_modify(|q: &mut u16| *q = (*q).min(weight))
                        .or_insert(weight);
                }
            }
        }
        Self {
            present: headers.contains_key(header::ACCEPT_ENCODING),
            weights,
        }
    }

    fn quality(&self, coding: &str) -> u16 {
        let explicit = self.weights.get(coding).copied();
        let wildcard = self.weights.get("*").copied();
        if coding == "identity" {
            explicit.unwrap_or(if wildcard == Some(0) { 0 } else { 1000 })
        } else {
            explicit
                .or(wildcard)
                .unwrap_or(if self.present { 0 } else { 1000 })
        }
    }

    pub(super) fn allows_identity(&self) -> bool {
        self.quality("identity") != 0
    }

    pub(super) fn offers_gzip(&self) -> bool {
        self.present && self.quality("gzip") > 0
    }

    pub(super) fn prefers_gzip(&self) -> bool {
        // An unmentioned identity is the fallback. For equal explicit weights use gzip.
        self.offers_gzip()
            && self.quality("gzip") >= self.weights.get("identity").copied().unwrap_or(0)
    }

    pub(super) fn allows_encoded(&self, headers: &HeaderMap) -> bool {
        !self.present
            || headers
                .get_all(header::CONTENT_ENCODING)
                .iter()
                .all(|field| {
                    field.to_str().is_ok_and(|s| {
                        s.split(',')
                            .all(|coding| self.quality(&coding.trim().to_ascii_lowercase()) > 0)
                    })
                })
    }
}

/// RFC 9110 §12.4.2 permits zero to three digits after the decimal point.
fn qvalue(value: &str) -> Option<u16> {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if fraction.len() > 3 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let thousandths = fraction
        .bytes()
        .zip([100, 10, 1])
        .map(|(b, place)| u16::from(b - b'0') * place)
        .sum::<u16>();
    match whole {
        "0" => Some(thousandths),
        "1" if thousandths == 0 => Some(1000),
        _ => None,
    }
}
