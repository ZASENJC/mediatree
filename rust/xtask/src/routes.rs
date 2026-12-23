//! Model of `contracts/routes.yaml` (task card A1) plus the expected counts
//! that `check-routes` and `check-public` hold it to.
//!
//! The contract is the source of truth for "which module owns which public
//! path" (`docs/rust-refactor/03-contracts.md` section 1). It is hand-written in
//! a YAML subset, parsed here by [`crate::yaml`].
//!
//! What this module does *not* do: it does not re-run A1's Python-side checks
//! (AST extraction, frontend caller inventory). Those stay in
//! `tools/golden/validate_routes.py`, which compares with the recorded routes of the
//! Python version. `check-routes` re-verifies the parts a Rust implementation is
//! responsible for - structure, ownership, the per-owner route set declared by
//! `module.json` manifests, and the ADR-013 counts - so a module cannot quietly
//! add or reinterpret a route.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::support::{self, Finding};
use crate::yaml::{self, Map, Value};

/// Route rows in `routes.yaml`. ADR-013: one row per (method, path) decorator.
pub const EXPECTED_ROUTE_ROWS: usize = 103;
/// Distinct Python handler functions. The two GET+HEAD handlers contribute two
/// rows each, so `103 - 2 = 101`.
pub const EXPECTED_HANDLER_FUNCTIONS: usize = 101;
/// `auth: public` rows (03-contracts.md section 1 / security.py allowlist).
pub const EXPECTED_PUBLIC_ROWS: usize = 11;

/// The two public paths that are static mounts or `add_api_route` endpoints
/// rather than decorated handlers (`routes.yaml` `static_public_paths`).
pub const EXPECTED_STATIC_PUBLIC: &[(&str, &str)] = &[
    ("/assets", "prefix"),
    ("/fonts", "prefix"),
    ("/login-logo.png", "exact"),
    ("/site-logo.png", "exact"),
];

/// Module ids from `02-architecture.md` section 2, with the number of route rows
/// each owns and the number of handler functions (`subtitles` carries 11 rows for
/// 9 handlers because of its two GET+HEAD endpoints).
pub const OWNER_ROWS: &[(&str, usize, usize)] = &[
    ("gateway", 6, 6),
    ("host", 3, 3),
    ("catalog", 29, 29),
    ("user-state", 3, 3),
    ("scan", 3, 3),
    ("metadata", 27, 27),
    ("artwork", 9, 9),
    ("media-probe", 1, 1),
    ("playback", 3, 3),
    ("subtitles", 11, 9),
    ("backup", 3, 3),
    ("updater", 5, 5),
];

/// The frozen public allowlist, keyed by `"<METHOD> <axum path>"`, derived from
/// `backend/app/security.py::AuthMiddleware.dispatch` at the baseline commit.
/// `check-public` compares this against the contract *and* against the allowlist
/// table in `rust/crates/contracts/src/public_allowlist.rs` once C2 lands.
pub const EXPECTED_PUBLIC_ROUTES: &[(&str, &str)] = &[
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Auth {
    Public,
    App,
    Media,
    Download,
}

impl Auth {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "public" => Some(Self::Public),
            "app" => Some(Self::App),
            "media" => Some(Self::Media),
            "download" => Some(Self::Download),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::App => "app",
            Self::Media => "media",
            Self::Download => "download",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryParam {
    pub name: String,
    pub ty: String,
    pub required: bool,
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub id: String,
    pub method: String,
    pub path: String,
    pub owner: String,
    pub auth: Auth,
    pub timeout_ms: i64,
    pub stream: bool,
    pub python_handler: String,
    pub frontend_callers: Vec<String>,
    pub path_params: Vec<String>,
    pub query: Vec<QueryParam>,
    pub body: String,
    pub diffs: Vec<String>,
    /// `path_mapping.python`, present only when the axum path had to differ from
    /// FastAPI's template.
    pub python_path: Option<String>,
}

impl Route {
    /// `"GET /api/folders"`, used in reports and in `module.json` comparisons.
    pub fn signature(&self) -> String {
        format!("{} {}", self.method, self.path)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticPublic {
    pub path: String,
    pub match_kind: String,
}

#[derive(Debug, Clone)]
pub struct RouteContract {
    pub path: PathBuf,
    pub schema: Option<i64>,
    pub contract_version: Option<String>,
    pub baseline_commit: Option<String>,
    pub routes: Vec<Route>,
    pub static_public: Vec<StaticPublic>,
    /// Keys that appeared more than once in the same mapping. Both readers keep
    /// the last value, so this is a document defect rather than a parse error,
    /// and it is reported as a finding by `check-routes`.
    pub duplicate_keys: Vec<yaml::DuplicateKey>,
}

impl RouteContract {
    /// Load and parse the contract, returning findings instead of panicking so a
    /// malformed contract is reported next to the checks that did run.
    pub fn load(path: &Path) -> Result<Self, Vec<Finding>> {
        let text = std::fs::read_to_string(path).map_err(|error| {
            vec![Finding::in_file(
                path,
                format!("cannot read the route contract: {error}"),
            )]
        })?;
        let document = yaml::parse_document(&text).map_err(|error| {
            vec![Finding::in_file(
                path,
                format!(
                    "cannot parse the route contract (YAML subset): {error}. \
                     contracts/routes.yaml must stay inside the subset documented in \
                     tools/golden/yaml_subset.py so python3.11 -I without PyYAML can read it."
                ),
            )]
        })?;
        let duplicate_keys = document.duplicate_keys;
        let root = document.value.as_map().ok_or_else(|| {
            vec![Finding::in_file(
                path,
                format!(
                    "expected a mapping at the top level, got {}",
                    document.value.kind()
                ),
            )]
        })?;
        let mut findings = Vec::new();
        let routes_value = root.get("routes");
        let routes_items = match routes_value.and_then(Value::as_seq) {
            Some(items) => items,
            None => {
                findings.push(Finding::in_file(
                    path,
                    "the contract must contain a `routes:` sequence",
                ));
                &[][..]
            }
        };

        let mut routes = Vec::new();
        for (index, item) in routes_items.iter().enumerate() {
            match route_from_value(item) {
                Ok(route) => routes.push(route),
                Err(mut problems) => {
                    for problem in &mut problems {
                        problem.message = format!("routes[{index}]: {}", problem.message);
                    }
                    findings.extend(problems);
                }
            }
        }

        let mut static_public = Vec::new();
        if let Some(items) = root.get_seq("static_public_paths") {
            for item in items {
                let Some(map) = item.as_map() else { continue };
                let Some(path_value) = map.get_str("path") else {
                    continue;
                };
                let match_kind = map.get_str("match").unwrap_or("").to_string();
                static_public.push(StaticPublic {
                    path: path_value.to_string(),
                    match_kind,
                });
            }
        }

        let contract = Self {
            duplicate_keys,
            path: path.to_path_buf(),
            schema: root.get_i64("schema"),
            contract_version: root.get_str("contract_version").map(str::to_string),
            baseline_commit: root.get_str("baseline_commit").map(str::to_string),
            routes,
            static_public,
        };
        if findings.is_empty() {
            Ok(contract)
        } else {
            Err(findings)
        }
    }

    pub fn public_routes(&self) -> impl Iterator<Item = &Route> {
        self.routes
            .iter()
            .filter(|route| route.auth == Auth::Public)
    }

    /// Route rows grouped by owner, preserving the contract's order per owner.
    pub fn by_owner(&self) -> BTreeMap<&str, Vec<&Route>> {
        let mut map: BTreeMap<&str, Vec<&Route>> = BTreeMap::new();
        for route in &self.routes {
            map.entry(route.owner.as_str()).or_default().push(route);
        }
        map
    }

    /// Number of distinct handler functions, computed the way ADR-013 defines it.
    ///
    /// ADR-013 settled that a GET+HEAD pair is written as **two rows on one
    /// handler**, each row carrying its own decorator line. Every *other* row is
    /// its own handler, which is why the rule reduces to:
    ///
    ///     handler functions = rows - (HEAD rows that pair with a GET row)
    ///
    /// For this contract that is `103 - 2 = 101`. Using `python_handler` for the
    /// identity would be wrong twice over: the pair's two rows have different
    /// decorator lines, and unrelated handlers share one path with different
    /// methods (`GET`/`POST /api/categories`, `PUT`/`DELETE /api/movies/{id}`).
    pub fn handler_function_count(&self) -> usize {
        self.routes.len() - self.get_head_pairs().len()
    }

    /// `(file, path)` of every GET+HEAD pair: one handler carrying two decorators.
    ///
    /// A HEAD row pairs when the same file has a GET row on the same path. The
    /// contract has exactly two such pairs (`subtitles.fonts.default.*` and
    /// `subtitles.fonts.serve.*`), matching ADR-013 and the two "GET+HEAD
    /// handlers" `validate_routes.py` finds in the Python AST.
    pub fn get_head_pairs(&self) -> BTreeSet<(&str, &str)> {
        let headers: BTreeSet<(&str, &str)> = self
            .routes
            .iter()
            .filter(|route| route.method == "HEAD")
            .map(|route| (route.python_file(), route.path.as_str()))
            .collect();
        headers
            .into_iter()
            .filter(|(file, path)| {
                self.routes.iter().any(|route| {
                    route.method == "GET" && route.python_file() == *file && route.path == *path
                })
            })
            .collect()
    }

    /// Handler functions owned by one module (`rows - local GET+HEAD pairs`).
    pub fn handler_function_count_of(&self, owner: &str) -> usize {
        let rows: Vec<&Route> = self
            .routes
            .iter()
            .filter(|route| route.owner == owner)
            .collect();
        let pairs = rows
            .iter()
            .filter(|route| route.method == "HEAD")
            .filter(|head| {
                rows.iter().any(|other| {
                    other.method == "GET"
                        && other.python_file() == head.python_file()
                        && other.path == head.path
                })
            })
            .count();
        rows.len() - pairs
    }
}

impl Route {
    /// The `file` half of `python_handler` (`"backend/app/main.py:124"`).
    pub fn python_file(&self) -> &str {
        self.python_handler
            .rsplit_once(':')
            .map(|(file, _)| file)
            .unwrap_or(self.python_handler.as_str())
    }
}

/// A row of either route list: its owner, and what the owner's `module.json` must repeat.
#[derive(Debug, Clone)]
pub struct DeclaredRow {
    pub owner: String,
    pub method: String,
    pub path: String,
    /// `id`, `auth`, `timeout_ms` and `stream`, as JSON.
    pub fields: serde_json::Value,
}

impl From<&Route> for DeclaredRow {
    fn from(route: &Route) -> Self {
        Self {
            owner: route.owner.clone(),
            method: route.method.clone(),
            path: route.path.clone(),
            fields: serde_json::json!({
                "id": route.id,
                "auth": route.auth.as_str(),
                "timeout_ms": route.timeout_ms,
                "stream": route.stream,
            }),
        }
    }
}

/// Every row of `contracts/routes-native.yaml`; all of them are `auth: app`.
pub fn load_native(path: &Path) -> Result<Vec<DeclaredRow>, Vec<Finding>> {
    let text = support::read_text(path)
        .map_err(|error| vec![Finding::in_file(path, format!("cannot read: {error}"))])?;
    let document = yaml::parse_document(&text)
        .map_err(|error| vec![Finding::in_file(path, format!("invalid YAML: {error}"))])?;
    let mut findings = Vec::new();
    let mut rows = Vec::new();
    let routes = document
        .value
        .as_map()
        .and_then(|map| map.get_seq("routes"));
    for route in routes.unwrap_or_default() {
        let Some(map) = route.as_map() else { continue };
        let mut field = |key| required_str(map, key, &mut findings).unwrap_or_default();
        let (id, auth) = (field("id"), field("auth"));
        let (owner, method, path_text) = (field("owner"), field("method"), field("path"));
        let mut wrong = |reason: &str| {
            findings.push(Finding::in_file(path, format!("{path_text}: {reason}")));
        };
        if auth != "app" {
            wrong("auth must be app");
        }
        if let Err(reason) = check_axum_path(&path_text) {
            wrong(&reason);
        }
        let (Some(Value::Int(timeout_ms)), Some(Value::Bool(stream))) =
            (map.get("timeout_ms"), map.get("stream"))
        else {
            wrong("timeout_ms must be an integer and stream a boolean");
            continue;
        };
        rows.push(DeclaredRow {
            owner,
            method,
            path: path_text,
            fields: serde_json::json!({
                "id": id, "auth": auth, "timeout_ms": timeout_ms, "stream": stream,
            }),
        });
    }
    if findings.is_empty() {
        Ok(rows)
    } else {
        Err(findings)
    }
}

fn route_from_value(value: &Value) -> Result<Route, Vec<Finding>> {
    let mut findings = Vec::new();
    let Some(map) = value.as_map() else {
        return Err(vec![Finding::global(format!(
            "a route entry must be a mapping, got {}",
            value.kind()
        ))]);
    };

    let id = required_str(map, "id", &mut findings);
    let method = required_str(map, "method", &mut findings);
    let path = required_str(map, "path", &mut findings);
    let owner = required_str(map, "owner", &mut findings);
    let auth_text = required_str(map, "auth", &mut findings);
    let auth = auth_text.and_then(|text| Auth::parse(&text));

    let timeout_ms = match map.get("timeout_ms") {
        Some(Value::Int(value)) => *value,
        Some(other) => {
            findings.push(Finding::global(format!(
                "timeout_ms must be an integer, got {}",
                other.kind()
            )));
            -1
        }
        None => {
            findings.push(Finding::global("missing required field `timeout_ms`"));
            -1
        }
    };

    let stream = match map.get("stream") {
        Some(Value::Bool(value)) => *value,
        Some(other) => {
            findings.push(Finding::global(format!(
                "stream must be a boolean, got {}",
                other.kind()
            )));
            false
        }
        None => {
            findings.push(Finding::global("missing required field `stream`"));
            false
        }
    };

    let python_handler = required_str(map, "python_handler", &mut findings);

    let mut frontend_callers = Vec::new();
    if let Some(items) = map.get_seq("frontend_callers") {
        for item in items {
            match item.as_str() {
                Some(name) => frontend_callers.push(name.to_string()),
                None => findings.push(Finding::global(
                    "frontend_callers must be a list of method names",
                )),
            }
        }
    } else {
        findings.push(Finding::global("missing required field `frontend_callers`"));
    }

    let request = map.get_map("request");
    let mut path_params = Vec::new();
    let mut query = Vec::new();
    let mut body = String::new();
    if let Some(request) = request {
        if let Some(params) = request.get_map("path") {
            path_params.extend(params.keys().map(str::to_string));
        }
        if let Some(params) = request.get_map("query") {
            for (name, spec) in &params.0 {
                let spec = spec.as_map();
                query.push(QueryParam {
                    name: name.clone(),
                    ty: spec
                        .and_then(|s| s.get_str("type"))
                        .unwrap_or("")
                        .to_string(),
                    required: spec.and_then(|s| s.get_bool("required")).unwrap_or(false),
                    source: spec.and_then(|s| s.get_str("source")).map(str::to_string),
                });
            }
        }
        body = request.get_str("body").unwrap_or("").to_string();
    } else {
        findings.push(Finding::global("missing required field `request`"));
    }

    let mut diffs = Vec::new();
    match map.get_seq("diffs") {
        Some(items) => diffs.extend(items.iter().filter_map(|d| d.as_str().map(str::to_string))),
        None => findings.push(Finding::global("missing required field `diffs`")),
    }

    let python_path = map
        .get_map("path_mapping")
        .and_then(|mapping| mapping.get_str("python"))
        .map(str::to_string);

    if !findings.is_empty() {
        return Err(findings);
    }

    Ok(Route {
        id: id.unwrap_or_default(),
        method: method.unwrap_or_default(),
        path: path.unwrap_or_default(),
        owner: owner.unwrap_or_default(),
        auth: auth.unwrap_or(Auth::App),
        timeout_ms,
        stream,
        python_handler: python_handler.unwrap_or_default(),
        frontend_callers,
        path_params,
        query,
        body,
        diffs,
        python_path,
    })
}

fn required_str(map: &Map, key: &str, findings: &mut Vec<Finding>) -> Option<String> {
    match map.get(key) {
        Some(Value::Str(value)) => Some(value.clone()),
        Some(other) => {
            findings.push(Finding::global(format!(
                "field `{key}` must be a string, got {}",
                other.kind()
            )));
            None
        }
        None => {
            findings.push(Finding::global(format!("missing required field `{key}`")));
            None
        }
    }
}

/// Structural checks on the contract: ids, enums, axum paths, ownership table
/// and the ADR-013 counts. Mirrors `validate_routes.py` checks 1, 4 and 6 for the
/// part that does not need the Python tree.
pub fn validate(contract: &RouteContract) -> Vec<Finding> {
    let mut findings = Vec::new();

    let mut ids: BTreeMap<&str, usize> = BTreeMap::new();
    let mut signatures: BTreeMap<String, usize> = BTreeMap::new();
    let owners: BTreeSet<&str> = OWNER_ROWS.iter().map(|(id, _, _)| *id).collect();

    for (index, route) in contract.routes.iter().enumerate() {
        if let Some(first) = ids.insert(route.id.as_str(), index) {
            findings.push(Finding::global(format!(
                "duplicate route id `{}` (first at routes[{first}])",
                route.id
            )));
        }
        if !is_dotted_lower_snake(&route.id) {
            findings.push(Finding::global(format!(
                "`{}`: id must be dotted lower_snake, e.g. `catalog.folders`",
                route.id
            )));
        }
        if route.method != route.method.to_uppercase() || route.method.is_empty() {
            findings.push(Finding::global(format!(
                "`{}`: method must be upper-case, got `{}`",
                route.id, route.method
            )));
        }
        if !route.path.starts_with('/') {
            findings.push(Finding::global(format!(
                "`{}`: path must be absolute, got `{}`",
                route.id, route.path
            )));
        }
        if let Err(reason) = check_axum_path(&route.path) {
            findings.push(Finding::global(format!(
                "`{}`: invalid axum path `{}`: {reason}",
                route.id, route.path
            )));
        }
        if let Some(first) = signatures.insert(route.signature(), index) {
            findings.push(Finding::global(format!(
                "`{}`: duplicate `{}` (also routes[{first}])",
                route.id,
                route.signature()
            )));
        }
        if !owners.contains(route.owner.as_str()) {
            findings.push(Finding::global(format!(
                "`{}`: owner `{}` is not a module id from 02-architecture.md section 2",
                route.id, route.owner
            )));
        }
        if route.timeout_ms < 0 {
            findings.push(Finding::global(format!(
                "`{}`: timeout_ms must be >= 0 (0 = unlimited)",
                route.id
            )));
        }
        if route.body != "none" && route.body != "json-object" && route.body != "multipart" {
            findings.push(Finding::global(format!(
                "`{}`: request.body `{}` is not one of none/json-object/multipart",
                route.id, route.body
            )));
        }
        for param in &route.query {
            match param.source.as_deref() {
                Some("declared" | "implicit" | "new") => {
                    if param.source.as_deref() == Some("new") && route.diffs.is_empty() {
                        findings.push(Finding::global(format!(
                            "`{}`: query `{}` is marked new but the route lists no DIFF",
                            route.id, param.name
                        )));
                    }
                }
                other => findings.push(Finding::global(format!(
                    "`{}`: query `{}` needs source = declared | implicit | new, got {:?}",
                    route.id, param.name, other
                ))),
            }
        }
        // `path_mapping` may only appear when the axum path really differs.
        if let Some(python_path) = &route.python_path {
            if python_path == &route.path {
                findings.push(Finding::global(format!(
                    "`{}`: path_mapping given but the paths are identical",
                    route.id
                )));
            }
        }
    }

    // ADR-013 counts.
    let rows = contract.routes.len();
    if rows != EXPECTED_ROUTE_ROWS {
        findings.push(Finding::global(format!(
            "route rows: {rows}, expected {EXPECTED_ROUTE_ROWS}"
        )));
    }
    let handlers = contract.handler_function_count();
    if handlers != EXPECTED_HANDLER_FUNCTIONS {
        findings.push(Finding::global(format!(
            "handler functions: {handlers}, expected {EXPECTED_HANDLER_FUNCTIONS} \
             (103 rows - 2 extra HEAD rows / ADR-013)"
        )));
    }

    // Per-owner counts.
    let by_owner = contract.by_owner();
    for (owner, rows_expected, handlers_expected) in OWNER_ROWS {
        let actual_rows = by_owner.get(owner).map(|routes| routes.len()).unwrap_or(0);
        if actual_rows != *rows_expected {
            findings.push(Finding::global(format!(
                "owner `{owner}`: {actual_rows} route rows, expected {rows_expected} (02-architecture.md section 2)"
            )));
        }
        let actual_handlers = contract.handler_function_count_of(owner);
        if actual_handlers != *handlers_expected {
            findings.push(Finding::global(format!(
                "owner `{owner}`: {actual_handlers} handler functions, expected {handlers_expected}"
            )));
        }
    }
    for owner in by_owner.keys() {
        if !owners.contains(owner) {
            findings.push(Finding::global(format!(
                "owner `{owner}` is not in the 02-architecture.md table"
            )));
        }
    }

    // Static public paths: the non-handler half of the allowlist.
    let declared: BTreeMap<&str, &str> = contract
        .static_public
        .iter()
        .map(|entry| (entry.path.as_str(), entry.match_kind.as_str()))
        .collect();
    let expected: BTreeMap<&str, &str> = EXPECTED_STATIC_PUBLIC.iter().copied().collect();
    if declared != expected {
        findings.push(Finding::global(format!(
            "static_public_paths is {declared:?}, expected {expected:?}"
        )));
    }

    findings
}

/// The public allowlist must be exactly the 11 rows in
/// [`EXPECTED_PUBLIC_ROUTES`], and those rows must be the only `auth: public`
/// entries. `security.py::AuthMiddleware.dispatch` is the source of that list;
/// C5 freezes the same table in the gateway.
pub fn validate_public_allowlist(contract: &RouteContract) -> Vec<Finding> {
    let mut findings = Vec::new();
    let expected: BTreeSet<(String, String)> = EXPECTED_PUBLIC_ROUTES
        .iter()
        .map(|(method, path)| (method.to_string(), path.to_string()))
        .collect();
    let mut declared: BTreeSet<(String, String)> = BTreeSet::new();
    for route in contract.public_routes() {
        declared.insert((route.method.clone(), route.path.clone()));
    }
    for (method, path) in &declared {
        if !expected.contains(&(method.clone(), path.clone())) {
            findings.push(Finding::global(format!(
                "contract marks `{method} {path}` public, but security.py's allowlist does not cover it"
            )));
        }
    }
    for (method, path) in &expected {
        if !declared.contains(&(method.clone(), path.clone())) {
            findings.push(Finding::global(format!(
                "security.py bypasses `{method} {path}`, but the contract does not mark it public"
            )));
        }
    }
    if declared.len() != EXPECTED_PUBLIC_ROWS {
        findings.push(Finding::global(format!(
            "public rows: {}, expected {EXPECTED_PUBLIC_ROWS}",
            declared.len()
        )));
    }
    findings
}

/// Duplicate keys in the contract, as findings for whoever owns `contracts/`.
///
/// A duplicate key shadows the earlier value in both this reader and
/// `yaml_subset.py`, so the document says less than its author meant to say: for
/// four routes the `responses` mapping lists two different `200` shapes and only
/// the second survives. `check-routes` prints these as **warnings** (the contract
/// owner has to fix the file, which C1 may not edit) while reporting every other
/// structural problem as a blocking finding.
pub fn audit_duplicate_keys(contract: &RouteContract) -> Vec<Finding> {
    let mut seen: BTreeSet<(String, usize)> = BTreeSet::new();
    contract
        .duplicate_keys
        .iter()
        .filter(|duplicate| seen.insert((duplicate.key.clone(), duplicate.first_line)))
        .map(|duplicate| Finding {
            location: support::display_path(&contract.path),
            line: Some(duplicate.shadowing_line),
            message: format!(
                "duplicate key `{}` (first at line {}): the later value wins, so the earlier entry at \
                 line {} is unreachable. Merge them into one entry (e.g. `200: \"{{a}} | {{b}}\"`) and \
                 file it with the contract owner.",
                duplicate.key, duplicate.first_line, duplicate.first_line
            ),
        })
        .collect()
}

fn is_dotted_lower_snake(id: &str) -> bool {
    if id.is_empty() || id.split('.').count() < 2 {
        return false;
    }
    id.split('.').all(|segment| {
        !segment.is_empty()
            && segment
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    })
}

/// Reject FastAPI-only syntax and the parameter/literal mixing that axum panics
/// on (`ADR-013` notes three of these explicitly). Same rules as
/// `validate_routes.py::_validate_axum_path`.
pub fn check_axum_path(path: &str) -> Result<(), String> {
    for converter in [":path", ":int", ":float", ":str", ":uuid"] {
        if path.contains(converter) {
            return Err(format!(
                "FastAPI `{converter}` syntax is not axum syntax (use `{{name}}` / `{{*name}}`)"
            ));
        }
    }
    if path.contains('(') || path.contains(')') {
        return Err("axum 0.8 uses `{name}`, not `{:name}`".to_string());
    }
    if !path.contains('{') {
        return Ok(());
    }
    if path.matches('{').count() != path.matches('}').count() {
        return Err("unbalanced braces".to_string());
    }
    let mut cursor = 0;
    while let Some(open) = path[cursor..].find('{').map(|offset| cursor + offset) {
        let close = match path[open..].find('}') {
            Some(offset) => open + offset,
            None => return Err("unterminated parameter".to_string()),
        };
        let inner = &path[open + 1..close];
        let (star, name) = match inner.strip_prefix('*') {
            Some(rest) => (true, rest),
            None => (false, inner),
        };
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(format!("invalid parameter name in `{{{inner}}}`"));
        }
        if star && close + 1 != path.len() {
            return Err(format!("catch-all `{{*{name}}}` must be the last segment"));
        }
        // A parameter must own its whole segment: matchit rejects `{id}.json`.
        let segment_start = path[..open].rfind('/').map(|i| i + 1).unwrap_or(0);
        let segment_end = path[close..]
            .find('/')
            .map(|offset| close + offset)
            .unwrap_or(path.len());
        let segment = &path[segment_start..segment_end];
        if segment != &path[open..=close] {
            return Err(format!(
                "parameter `{inner}` shares its segment with literal text; axum rejects this with \
                 \"Only one parameter is allowed per path segment\""
            ));
        }
        cursor = close + 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axum_paths_accept_plain_parameter_and_catch_all() {
        assert!(check_axum_path("/api/folders").is_ok());
        assert!(check_axum_path("/api/movies/{movie_id}").is_ok());
        assert!(check_axum_path("/api/media/{*file_path}").is_ok());
    }

    #[test]
    fn axum_paths_reject_fastapi_converters_and_mixed_segments() {
        assert!(check_axum_path("/api/media/{file_path:path}").is_err());
        assert!(check_axum_path("/api/x/{id}.json").is_err());
        assert!(check_axum_path("/api/x/{*rest}/tail").is_err());
        assert!(check_axum_path("/api/x/{id").is_err());
        assert!(check_axum_path("/api/x/{:id}").is_err());
    }

    #[test]
    fn ids_must_be_dotted_lower_snake() {
        assert!(is_dotted_lower_snake("gateway.health"));
        assert!(is_dotted_lower_snake("subtitles.fonts.default.head"));
        assert!(!is_dotted_lower_snake("Health"));
        assert!(!is_dotted_lower_snake("nodots"));
    }

    #[test]
    fn expected_counts_match_the_architecture_table() {
        let rows: usize = OWNER_ROWS.iter().map(|(_, rows, _)| rows).sum();
        let handlers: usize = OWNER_ROWS.iter().map(|(_, _, handlers)| handlers).sum();
        assert_eq!(rows, EXPECTED_ROUTE_ROWS);
        assert_eq!(handlers, EXPECTED_HANDLER_FUNCTIONS);
        assert_eq!(EXPECTED_PUBLIC_ROUTES.len(), EXPECTED_PUBLIC_ROWS);
    }

    /// The nightly check that matters most: the contract in this repository must
    /// parse and satisfy every structural rule.
    #[test]
    fn repository_contract_is_structurally_valid() {
        let root = crate::support::repo_root().expect("repo root");
        let contract =
            RouteContract::load(&root.join("contracts/routes.yaml")).expect("contract parses");
        let findings = validate(&contract);
        assert!(
            findings.is_empty(),
            "contract findings: {}",
            crate::support::render_findings(&findings, 20)
        );
        let public = validate_public_allowlist(&contract);
        assert!(
            public.is_empty(),
            "public findings: {}",
            crate::support::render_findings(&public, 20)
        );
    }
}
