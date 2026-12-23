//! The frozen public allowlist.
//!
//! `backend/app/security.py:37-44` is the source of truth, and this file is its
//! line-by-line port. Two properties make it a *security* artifact rather than a
//! convenience list:
//!
//! * **It cannot be extended from outside.** 03-contracts.md section 1 and
//!   ADR-007 say a module manifest may never declare a route public; the only way
//!   a path becomes public is a row in [`PREDICATES`]. `cargo xtask check-public`
//!   cross-checks this table against `contracts/routes.yaml`, so the two cannot
//!   drift in either direction.
//! * **It is evaluated before any credential check** (spec section 1). A request
//!   matching a predicate is forwarded without looking at `Authorization` at all,
//!   which is exactly why the predicates have to be enumerated rather than
//!   pattern-matched loosely.
//!
//! # The seven predicates, and the three traps
//!
//! | # | Python | shape here |
//! |---|---|---|
//! | 1 | `path.startswith("/assets")` | [`MatchKind::SegmentPrefix`] on `/assets` |
//! | 2 | `path in PUBLIC_FRONTEND_PATHS` | exact, two values |
//! | 3 | five fixed paths | exact, five values |
//! | 4 | `path.startswith("/api/cached-cover/")` | [`MatchKind::Prefix`] |
//! | 5 | `path.startswith("/fonts/")` | [`MatchKind::Prefix`] |
//! | 6 | `path == "/api/subtitle-fonts"` + GET/HEAD | exact + method |
//! | 7 | `path.startswith("/api/subtitle-fonts/")` + GET/HEAD | prefix + method |
//!
//! Predicates 6 and 7 both exist because the list path and the catch-all are
//! separate `startswith`/`==` tests in Python; collapsing them would make
//! `POST /api/subtitle-fonts` public (spec section 14 note 7).
//!
//! The three traps:
//!
//! 1. **GET/HEAD is expressed twice.** Dropping either row changes the answer for
//!    `GET /api/subtitle-fonts` or `GET /api/subtitle-fonts/<name>`.
//! 2. **The path is normalised before matching, and `/assets` needs a separator
//!    boundary** (DIFF-068). Python matches the *raw decoded* path, so
//!    `/assets%2f..%2fapi%2ffolders` decodes to `/assets/../api/folders`, hits
//!    `startswith("/assets")` and skips authentication entirely. The gateway
//!    normalises first and matches `/assets` only on a segment boundary, so that
//!    path is no longer public and `/assetsfoo` stops being public too. Neither
//!    is exploitable today (the static layer answers 404), but "public" must not
//!    be the reason a traversal path is unauthenticated.
//! 3. **Prefix predicates keep their trailing slash** (rows 4 and 5). `/fonts` is
//!    *not* public; only `/fonts/…` is. That asymmetry is measured (`GET /fonts`
//!    is 401 in Python, `/fonts/x.woff2` is public-then-404).

/// How a [`Predicate`] matches a normalised path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchKind {
    /// `path == value`.
    Exact,
    /// `path.starts_with(value)`, dots and all. Used where Python wrote a prefix
    /// that already ends in `/`, so no boundary check is needed.
    Prefix,
    /// `path == value` or `path.starts_with("<value>/")`. This is what
    /// `str.startswith` *should* have meant for a path segment, and it is the
    /// DIFF-068 correction for `/assets`.
    SegmentPrefix,
}

/// Methods a method-limited predicate accepts; `None` means every method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Methods {
    /// Every method, including `OPTIONS` and `TRACE`.
    Any,
    /// `GET` and `HEAD` only (predicates 6 and 7).
    GetOrHead,
}

impl Methods {
    /// Does `method` satisfy this restriction?
    #[must_use]
    pub fn allows(self, method: &str) -> bool {
        match self {
            Self::Any => true,
            Self::GetOrHead => {
                method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD")
            }
        }
    }
}

/// One row of the allowlist.
#[derive(Debug, Clone, Copy)]
pub struct Predicate {
    /// `index` in spec section 1's table, kept so a log line or a failing test can
    /// name the row instead of describing it.
    pub index: u8,
    /// The `security.py` line this row came from.
    pub source: &'static str,
    /// Match shape.
    pub kind: MatchKind,
    /// Literal path (prefix or exact, plus whatever trailing slash Python wrote).
    pub value: &'static str,
    /// Method restriction.
    pub methods: Methods,
}

impl Predicate {
    /// Does this row match `path` under `method`?
    #[must_use]
    pub fn matches(self, path: &str, method: &str) -> bool {
        if !self.methods.allows(method) {
            return false;
        }
        match self.kind {
            MatchKind::Exact => path == self.value,
            MatchKind::Prefix => path.starts_with(self.value),
            MatchKind::SegmentPrefix => {
                path == self.value
                    || (path.len() > self.value.len()
                        && path.starts_with(self.value)
                        && path.as_bytes().get(self.value.len()) == Some(&b'/'))
            }
        }
    }
}

/// The seven predicates, in `security.py` order.
///
/// `xtask check-public` extracts `("<METHOD>", "<path>")` pairs from this file, so
/// the two fixed-path rows and the two GET/HEAD rows below carry their methods
/// literally even though [`Methods`] already expresses them: that is what lets the
/// checker prove each `auth: public` row of `contracts/routes.yaml` is present.
pub const PREDICATES: &[Predicate] = &[
    // 1. `path.startswith("/assets")` (security.py:37). DIFF-068 adds the
    //    segment boundary: `/assetsfoo` used to be public and must not be.
    Predicate {
        index: 1,
        source: "security.py:37",
        kind: MatchKind::SegmentPrefix,
        value: "/assets",
        methods: Methods::Any,
    },
    // 2. `path in PUBLIC_FRONTEND_PATHS` (security.py:38). Case sensitive, so
    //    `/Login-logo.png` is *not* public and falls through to the Auth 401
    //    that the SPA fallback then rewrites (spec section 8.2, last row).
    Predicate {
        index: 2,
        source: "security.py:38",
        kind: MatchKind::Exact,
        value: "/login-logo.png",
        methods: Methods::Any,
    },
    Predicate {
        index: 2,
        source: "security.py:38",
        kind: MatchKind::Exact,
        value: "/site-logo.png",
        methods: Methods::Any,
    },
    // 3. The five fixed API paths (security.py:39). All methods are public, which
    //    is why `POST /api/health` reaches routing and answers 405 rather than 401.
    Predicate {
        index: 3,
        source: "security.py:39",
        kind: MatchKind::Exact,
        value: "/api/auth/login",
        methods: Methods::Any,
    },
    Predicate {
        index: 3,
        source: "security.py:39",
        kind: MatchKind::Exact,
        value: "/api/auth/setup",
        methods: Methods::Any,
    },
    Predicate {
        index: 3,
        source: "security.py:39",
        kind: MatchKind::Exact,
        value: "/api/auth/status",
        methods: Methods::Any,
    },
    Predicate {
        index: 3,
        source: "security.py:39",
        kind: MatchKind::Exact,
        value: "/api/health",
        methods: Methods::Any,
    },
    Predicate {
        index: 3,
        source: "security.py:39",
        kind: MatchKind::Exact,
        value: "/api/version",
        methods: Methods::Any,
    },
    // 4. `path.startswith("/api/cached-cover/")` (security.py:40). The trailing
    //    slash is part of the predicate: bare `/api/cached-cover` is 401.
    Predicate {
        index: 4,
        source: "security.py:40",
        kind: MatchKind::Prefix,
        value: "/api/cached-cover/",
        methods: Methods::Any,
    },
    // 5. `path.startswith("/fonts/")` (security.py:41) - again with the slash.
    Predicate {
        index: 5,
        source: "security.py:41",
        kind: MatchKind::Prefix,
        value: "/fonts/",
        methods: Methods::Any,
    },
    // 6. `path == "/api/subtitle-fonts" and method in ("GET", "HEAD")`
    //    (security.py:42). `POST /api/subtitle-fonts` is 401.
    Predicate {
        index: 6,
        source: "security.py:42",
        kind: MatchKind::Exact,
        value: "/api/subtitle-fonts",
        methods: Methods::GetOrHead,
    },
    // 7. `path.startswith("/api/subtitle-fonts/") and method in ("GET", "HEAD")`
    //    (security.py:43). This is why the font *upload* POST is not public.
    Predicate {
        index: 7,
        source: "security.py:43",
        kind: MatchKind::Prefix,
        value: "/api/subtitle-fonts/",
        methods: Methods::GetOrHead,
    },
];

/// The eleven `auth: public` rows of `contracts/routes.yaml`, in axum path syntax.
///
/// This table is the **bridge between the predicates above and the contract**: a predicate
/// is expressed as a prefix (`/fonts/`), whereas the contract names a concrete route
/// (`GET /api/subtitle-fonts/{*name}`). `cargo xtask check-public` reads this file, extracts
/// every `("<METHOD>", "<path>")` pair, and fails if the set differs from the contract's
/// `auth: public` rows in either direction - so a path can be made public *only* by adding a
/// predicate **and** a row here, and the checker refuses a row the contract does not have
/// (ADR-007: a module may never declare its own route public).
///
/// The two shapes that make the count 11 rather than 7 are the ones the spec warns about:
/// `GET+HEAD /api/subtitle-fonts/default` and `GET+HEAD /api/subtitle-fonts/{*name}` are four
/// rows served by two Python handlers, and `/api/subtitle-fonts` (the list) is a fifth.
pub const PUBLIC_ROUTE_ROWS: &[(&str, &str)] = &[
    ("GET", "/api/health"),
    ("POST", "/api/auth/login"),
    ("POST", "/api/auth/setup"),
    ("GET", "/api/auth/status"),
    ("GET", "/api/cached-cover/{cache_key}"),
    ("GET", "/api/subtitle-fonts"),
    ("GET", "/api/subtitle-fonts/default"),
    ("HEAD", "/api/subtitle-fonts/default"),
    ("GET", "/api/subtitle-fonts/{*name}"),
    ("HEAD", "/api/subtitle-fonts/{*name}"),
    ("GET", "/api/version"),
];

/// The two brand files the SPA fallback refuses to rewrite (`main.py:1129`).
pub const PUBLIC_FRONTEND_PATHS: &[&str] = &["/login-logo.png", "/site-logo.png"];

/// `MEDIA_ROUTE_PREFIXES` (security.py:18-31), twelve rows, order preserved.
///
/// `has_media_access` is only consulted on these prefixes, and a media route can
/// never be satisfied by anything else: the Python `if/else` on `_is_media_route`
/// means an app credential does not help a media route that the media token
/// failed to open (`security.py:45-48`). Order matters only for readability, but
/// it is kept so a diff against `security.py` is trivial.
pub const MEDIA_ROUTE_PREFIXES: &[&str] = &[
    "/api/stream/",
    "/api/cover/",
    "/api/continue-cover/",
    "/api/episode-still/",
    "/api/thumbnail/",
    "/api/subtitle-tracks/",
    "/api/subtitle/",
    "/api/subtitle-content/",
    "/api/subtitle-file/",
    "/api/external-play/",
    "/api/media-info/",
    "/api/media/",
];

/// The allowlist's answer for one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// A predicate matched; no credential is examined.
    Public {
        /// Which row matched, for the log line.
        predicate: u8,
    },
    /// The path is a media route (`MEDIA_ROUTE_PREFIXES`).
    MediaRoute,
    /// Everything else: an app session is required.
    AppRoute,
}

/// Is `path` a media route?
#[must_use]
pub fn is_media_route(path: &str) -> bool {
    MEDIA_ROUTE_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(prefix))
}

/// The first matching predicate, if any.
///
/// Python's `or` chain short-circuits in table order, so the first match wins;
/// no two rows can disagree about the *verdict*, but the reported `index` is the
/// one Python would have taken.
#[must_use]
pub fn matching_predicate(path: &str, method: &str) -> Option<&'static Predicate> {
    PREDICATES.iter().find(|row| row.matches(path, method))
}

/// Classify `path` the way `AuthMiddleware.dispatch` does, **after** the caller
/// has normalised it (DIFF-068).
#[must_use]
pub fn classify(path: &str, method: &str) -> Verdict {
    if let Some(row) = matching_predicate(path, method) {
        return Verdict::Public {
            predicate: row.index,
        };
    }
    if is_media_route(path) {
        return Verdict::MediaRoute;
    }
    Verdict::AppRoute
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assets_requires_a_segment_boundary() {
        // Python's `startswith("/assets")` says yes to all three; DIFF-068 keeps
        // the first two and rejects the third (`/assetsfoo`).
        assert!(matches!(classify("/assets", "GET"), Verdict::Public { .. }));
        assert!(matches!(
            classify("/assets/index-abc.js", "GET"),
            Verdict::Public { .. }
        ));
        assert!(matches!(
            classify("/assetsfoo/api/folders", "GET"),
            Verdict::AppRoute
        ));
        // The traversal shape Python skipped over auth for. After normalisation it
        // is `/api/folders`, which either way is not public.
        assert!(matches!(
            classify(
                &crate::paths::normalize("/assets%2f..%2fapi%2ffolders"),
                "GET"
            ),
            Verdict::AppRoute
        ));
    }

    #[test]
    fn the_trailing_slash_is_part_of_the_prefix_rows() {
        // Bare `/fonts` and bare `/api/cached-cover` are 401 in Python.
        assert!(matches!(classify("/fonts", "GET"), Verdict::AppRoute));
        assert!(matches!(
            classify("/fonts/x.woff2", "GET"),
            Verdict::Public { .. }
        ));
        assert!(matches!(
            classify("/api/cached-cover", "GET"),
            Verdict::AppRoute
        ));
        assert!(matches!(
            classify("/api/cached-cover/abc", "GET"),
            Verdict::Public { .. }
        ));
    }

    #[test]
    fn subtitle_fonts_is_method_limited_in_two_rows() {
        // Predicate 6.
        assert!(matches!(
            classify("/api/subtitle-fonts", "GET"),
            Verdict::Public { predicate: 6 }
        ));
        assert!(matches!(
            classify("/api/subtitle-fonts", "HEAD"),
            Verdict::Public { predicate: 6 }
        ));
        // POST is not public: it falls through to app auth.
        assert!(matches!(
            classify("/api/subtitle-fonts", "POST"),
            Verdict::AppRoute
        ));
        // Predicate 7, which is what makes a single font public...
        assert!(matches!(
            classify("/api/subtitle-fonts/SourceHanSansCN-Bold.ttf", "GET"),
            Verdict::Public { predicate: 7 }
        ));
        // ...while the upload endpoint is not.
        assert!(matches!(
            classify("/api/subtitle-fonts/upload", "POST"),
            Verdict::AppRoute
        ));
        // DELETE of a font is app-authenticated (405/404 afterwards, but not public).
        assert!(matches!(
            classify("/api/subtitle-fonts/X.ttf", "DELETE"),
            Verdict::AppRoute
        ));
    }

    #[test]
    fn brand_files_are_exact_and_case_sensitive() {
        assert!(matches!(
            classify("/login-logo.png", "GET"),
            Verdict::Public { .. }
        ));
        // Measured: `/Login-logo.png` is 401 -> SPA-rewritten to index.html.
        assert!(matches!(
            classify("/Login-logo.png", "GET"),
            Verdict::AppRoute
        ));
    }

    #[test]
    fn nothing_under_api_is_public_by_accident() {
        // The three paths the Python comments call out by name (spec section 1.3).
        for path in ["/api/setup/status", "/api/setup/save", "/api/update/check"] {
            assert!(
                matches!(classify(path, "GET"), Verdict::AppRoute),
                "{path} must require an app session"
            );
        }
    }

    #[test]
    fn media_prefixes_are_the_twelve_from_security_py() {
        assert_eq!(MEDIA_ROUTE_PREFIXES.len(), 12);
        for path in [
            "/api/stream/5",
            "/api/cover/5",
            "/api/continue-cover/5",
            "/api/episode-still/5",
            "/api/thumbnail/5/0",
            "/api/subtitle-tracks/5",
            "/api/subtitle/5/0",
            "/api/subtitle-content/5/0",
            "/api/subtitle-file/5/0/a.ass",
            "/api/external-play/5.m3u",
            "/api/media-info/5",
            "/api/media/JAV/x.jpg",
        ] {
            assert!(
                matches!(classify(path, "GET"), Verdict::MediaRoute),
                "{path} must be a media route"
            );
        }
        // The prefix without the trailing slash is not a media route.
        assert!(!is_media_route("/api/media"));
        assert!(!is_media_route("/api/stream"));
    }

    #[test]
    fn the_public_rows_are_exactly_the_contracts_public_rows() {
        // `xtask check-public` compares the same two sets from the file text; doing it here
        // as well means a drift fails `cargo test` in the crate that owns the table, not
        // only in the workspace check.
        let declared: std::collections::BTreeSet<(&str, &str)> =
            PUBLIC_ROUTE_ROWS.iter().copied().collect();
        let contract: std::collections::BTreeSet<(&str, &str)> = contracts::routes::public_routes()
            .iter()
            .map(|route| (route.method, route.path))
            .collect();
        assert_eq!(
            declared, contract,
            "the gateway allowlist and the contract disagree"
        );
        assert_eq!(
            declared.len(),
            11,
            "contracts/routes.yaml has 11 public rows"
        );
    }

    #[test]
    fn every_public_row_is_actually_opened_by_a_predicate() {
        // A concrete instance of each contract row must satisfy `classify`. Without this a
        // row could be listed here while no predicate matches it, and the route would be
        // 401 despite being "public".
        for (method, path) in PUBLIC_ROUTE_ROWS {
            let concrete = path
                .replace("{cache_key}", "4bcf61ea241051a2")
                .replace("{*name}", "SourceHanSansCN-Bold.ttf");
            assert!(
                matches!(classify(&concrete, method), Verdict::Public { .. }),
                "{method} {path} is listed as public but no predicate matches {concrete}"
            );
        }
    }

    #[test]
    fn every_predicate_records_its_python_line() {
        for row in PREDICATES {
            // `security.py:37-43` is the seven-predicate chain. Each row cites the
            // exact line it came from, so a reader can diff this table against Python
            // one line at a time.
            let line: u32 = row
                .source
                .strip_prefix("security.py:")
                .and_then(|line| line.parse().ok())
                .unwrap_or(0);
            assert!(
                (37..=43).contains(&line),
                "row {} must cite a line in security.py:37-43, got {}",
                row.index,
                row.source
            );
            assert!((1..=7).contains(&row.index));
        }
    }
}
