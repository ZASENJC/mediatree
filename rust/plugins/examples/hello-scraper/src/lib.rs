//! Reference `mediatree:scraper@1` plugin (task card E6).
//!
//! This component is a **test fixture with a personality**. It exists so the
//! host's acceptance cases can drive every import the contract grants, in both
//! the happy and the abusive direction:
//!
//! | Scenario | How the caller reaches it |
//! |---|---|
//! | search / detail / episodes / extras happy path | any ordinary argument |
//! | `scrape-error` mapping | a query starting with `err:` |
//! | `http-fetch` allowlist | `search("http:<url>")` |
//! | `cache-get` / `cache-put` / `config-get` / `log` / `now-unix` | `search("io:<key>")` |
//! | memory limit | `search("hog")`, `search("hog-hard")` |
//! | fuel / epoch deadline | `search("spin")` |
//! | concurrency ceiling | `search("slow")` (sleeps 1 s) |
//! | single-flight | `search("id:<n>")` (echoes a call counter) |
//!
//! The scenarios are selected by the query string because the WIT contract is
//! frozen (`rust/plugins/wit/` is the contract owner's file): a test hook must not
//! add a parameter to `search`. Every scenario is documented in the crate README,
//! and the host's tests name the string they use.

// `wit_bindgen::generate!` and `export!` emit `unsafe` plumbing (`#[export_name]`,
// `unsafe fn` shims) that a plugin author does not control and cannot review, so
// the two generated items carry a narrow `#[allow(unsafe_code)]` each. Everything
// written by hand in this crate is still covered by `deny`. (`forbid` cannot be
// lifted for a single item, which is why the guest uses `deny` — a host crate has
// no generated code and keeps `forbid`.)
#![deny(unsafe_code)]

#[allow(unsafe_code)]
mod bindings;

use bindings::exports::mediatree::scraper::scraper::{
    ApplyFields, Candidate, Episode, Guest, ResolveInput, Resolved, ScrapeContext, ScrapeError,
};
use bindings::mediatree::scraper::host;
use bindings::mediatree::scraper::types::ResolveMode;

/// The component entry point.
struct Component;

impl Guest for Component {
    fn search(
        ctx: ScrapeContext,
        query: String,
        media_type: Option<String>,
        limit: u32,
    ) -> Result<Vec<Candidate>, ScrapeError> {
        host::log(
            2,
            &format!("hello-scraper: search({query:?}) limit={limit}"),
        );

        if let Some(rest) = query.strip_prefix("err:") {
            return Err(generate_error(rest));
        }
        if let Some(url) = query.strip_prefix("http:") {
            return Err(fetch_and_describe(url, 0));
        }
        if let Some((ms, url)) = query
            .strip_prefix("wait:")
            .and_then(|it| it.split_once(':'))
        {
            return Err(fetch_and_describe(url, ms.parse().unwrap_or(0)));
        }
        if let Some(key) = query.strip_prefix("io:") {
            return Err(exercise_cache_and_config(&ctx, key));
        }
        if let Some(rest) = query.strip_prefix("put:") {
            let (key, value) = rest.split_once('=').unwrap_or((rest, ""));
            return Err(cache_put_once(key, value));
        }
        if let Some(rest) = query.strip_prefix("ttl:") {
            let (key, ttl) = rest.split_once('=').unwrap_or((rest, "0"));
            return Err(cache_put_ttl(key, ttl));
        }
        if let Some(key) = query.strip_prefix("cfg:") {
            return Err(config_get_once(key));
        }
        if let Some(key) = query.strip_prefix("get:") {
            return Err(cache_get_once(key));
        }
        for (prefix, payload) in [("probe:", "false"), ("probe0:", "0"), ("probeq:", "\"\"")] {
            if let Some(key) = query.strip_prefix(prefix) {
                return Err(cache_probe(key, payload));
            }
        }
        if let Some(mib) = query.strip_prefix("hog:") {
            return Err(allocate_until_the_limit(mib.parse().unwrap_or(1)));
        }
        if let Some(rest) = query.strip_prefix("slow:") {
            // `slow:<millis>` or `slow:<millis>:<tag>`; distinct keys keep the
            // single-flight entries apart so the calls really do overlap and
            // exercise the concurrency limit.
            let millis = rest.split(':').next().unwrap_or("600");
            busy_wait_millis(millis.parse().unwrap_or(600));
            return Ok(vec![candidate("slow", "slow", "slow")]);
        }
        match query.as_str() {
            "hog" => return Err(allocate_until_the_limit(4)),
            "hog-hard" => return Err(allocate_abortive()),
            "mem" => return Err(allocate_and_report()),
            "spin" => return Err(spin_forever()),
            "slow" => {
                busy_wait_millis(600);
                return Ok(vec![candidate("slow", "slow", "slow")]);
            }
            _ => {}
        }
        if let Some(tag) = query.strip_prefix("id:") {
            // Echoes a per-call counter so a test can prove single-flight merged
            // two concurrent callers into one computation.
            let call = next_counter();
            return Ok(vec![Candidate {
                source: "hello".to_string(),
                source_id: format!("{tag}#{call}"),
                title: format!("{tag}#{call}"),
                original_title: None,
                year: Some(2024),
                media_type: media_type.or_else(|| Some("movie".to_string())),
                poster_url: None,
                backdrop_url: None,
                overview: Some(format!("call {call}")),
                score: Some(f64::from(call)),
                raw_json: None,
            }]);
        }

        // Ordinary search: a deterministic list, capped by `limit`.
        let safe_limit = limit.clamp(1, 20);
        Ok((0..safe_limit)
            .map(|index| candidate("hello", &index.to_string(), &format!("{query} #{index}")))
            .collect())
    }

    fn detail(
        _ctx: ScrapeContext,
        source_id: String,
        media_type: Option<String>,
    ) -> Result<Option<ApplyFields>, ScrapeError> {
        host::log(2, &format!("hello-scraper: detail({source_id:?})"));
        if source_id == "missing" {
            return Ok(None);
        }
        if let Some(rest) = source_id.strip_prefix("err:") {
            return Err(generate_error(rest));
        }
        Ok(Some(ApplyFields {
            title: Some(format!("hello detail {source_id}")),
            original_title: Some(format!("original {source_id}")),
            overview: Some("an overview".to_string()),
            actress: None,
            release_date: Some("2024-01-02".to_string()),
            duration: Some(95),
            javdb_url: None,
            javdb_score: Some(4.25),
            javdb_likes: Some(7),
            javdb_thumbnails: Some("[]".to_string()),
            cover_remote: Some("https://image.tmdb.org/t/p/w500/a.jpg".to_string()),
            backdrop_url: None,
            tmdb_id: Some(603),
            tmdb_type: media_type.or_else(|| Some("movie".to_string())),
            tmdb_season: None,
            tmdb_episode: None,
            episode_title: None,
            episode_still: None,
            scraper_source: Some("hello".to_string()),
            source_id: Some(source_id),
            bangumi_id: None,
            javdb_id: None,
            scraper_raw: Some("{\"k\": \"v\"}".to_string()),
            cast: Vec::new(),
            crew: Vec::new(),
            genre: Some("Drama".to_string()),
            keywords: None,
            studios: vec!["Hello Studio".to_string()],
            tagline: Some("hi".to_string()),
            status: Some("Released".to_string()),
            content_rating: Some("PG".to_string()),
        }))
    }

    fn resolve(_ctx: ScrapeContext, input: ResolveInput) -> Result<Option<Resolved>, ScrapeError> {
        host::log(
            1,
            &format!("hello-scraper: resolve({:?})", input.search_name),
        );
        if input.search_name == "none" {
            return Ok(None);
        }
        if let Some(rest) = input.search_name.strip_prefix("err:") {
            return Err(generate_error(rest));
        }
        // The two acceptance flags are metadata's input, so the fixture sets them
        // in the shapes B5 documented: `full` behaves like a Javdatabase-style
        // exact match, `title-search` like a Bangumi-style search match.
        let (exact_match, search_match_passed) = match input.mode {
            ResolveMode::Full => (true, false),
            ResolveMode::TitleSearch => (false, true),
        };
        Ok(Some(Resolved {
            fields: empty_fields(input.search_name.clone(), input.code.clone()),
            exact_match,
            search_match_passed,
        }))
    }

    fn episodes(
        _ctx: ScrapeContext,
        source_id: String,
        season: i32,
    ) -> Result<Vec<Episode>, ScrapeError> {
        host::log(
            2,
            &format!("hello-scraper: episodes({source_id:?}, {season})"),
        );
        if let Some(rest) = source_id.strip_prefix("err:") {
            return Err(generate_error(rest));
        }
        if source_id == "empty" {
            return Ok(Vec::new());
        }
        Ok((1..=3)
            .map(|episode| Episode {
                season,
                episode,
                title: Some(format!("S{season:02}E{episode:02}")),
                overview: Some(format!("episode {episode}")),
                still_url: Some(format!("https://image.tmdb.org/still/{episode}.jpg")),
                cast: Vec::new(),
                crew: Vec::new(),
            })
            .collect())
    }

    fn extras(_ctx: ScrapeContext, kind: String, args_json: String) -> Result<String, ScrapeError> {
        host::log(2, &format!("hello-scraper: extras({kind:?}, {args_json})"));
        if let Some(rest) = kind.strip_prefix("err:") {
            return Err(generate_error(rest));
        }
        Ok(format!("{{\"kind\": \"{kind}\", \"args\": {args_json}}}"))
    }
}

#[allow(unsafe_code)]
mod export {
    // The `export!` macro emits the component's canonical ABI shims.
    use super::Component;
    super::bindings::export!(Component with_types_in super::bindings);
}

// --------------------------------------------------------------------------- //
// scenarios
// --------------------------------------------------------------------------- //

/// `apply-fields` has 31 fields and the generated type has no `Default`, so the
/// fixture spells out the empty value once.
fn empty_fields(title: String, source_id: String) -> ApplyFields {
    ApplyFields {
        title: Some(title),
        original_title: None,
        overview: None,
        actress: None,
        release_date: None,
        duration: None,
        javdb_url: None,
        javdb_score: None,
        javdb_likes: None,
        javdb_thumbnails: None,
        cover_remote: None,
        backdrop_url: None,
        tmdb_id: None,
        tmdb_type: None,
        tmdb_season: None,
        tmdb_episode: None,
        episode_title: None,
        episode_still: None,
        scraper_source: Some("hello".to_string()),
        source_id: Some(source_id),
        bangumi_id: None,
        javdb_id: None,
        scraper_raw: None,
        cast: Vec::new(),
        crew: Vec::new(),
        genre: None,
        keywords: None,
        studios: Vec::new(),
        tagline: None,
        status: None,
        content_rating: None,
    }
}

fn candidate(source: &str, source_id: &str, title: &str) -> Candidate {
    Candidate {
        source: source.to_string(),
        source_id: source_id.to_string(),
        title: title.to_string(),
        original_title: None,
        year: Some(2024),
        media_type: Some("movie".to_string()),
        poster_url: None,
        backdrop_url: None,
        overview: None,
        score: None,
        raw_json: None,
    }
}

fn generate_error(rest: &str) -> ScrapeError {
    match rest {
        "not-found" => ScrapeError::NotFound,
        "rate-limited" => ScrapeError::RateLimited(7),
        "unauthorized" => ScrapeError::Unauthorized,
        "invalid" => ScrapeError::InvalidInput("bad input".to_string()),
        other => ScrapeError::Upstream(format!("upstream says {other}")),
    }
}

/// One `http-fetch`, then report the outcome as a `scrape-error` so the test can
/// read it back through the ordinary error path (the WIT `search` signature has
/// no other channel).
fn fetch_and_describe(url: &str, timeout_ms: u32) -> ScrapeError {
    let request = host::HttpRequest {
        method: "GET".to_string(),
        url: url.to_string(),
        headers: Vec::new(),
        body: None,
        timeout_ms,
    };
    match host::http_fetch(&request) {
        Ok(response) => {
            let body = String::from_utf8_lossy(&response.body).to_string();
            ScrapeError::Upstream(format!(
                "status={} body={body} headers={}",
                response.status,
                response.headers.len()
            ))
        }
        Err(error) => ScrapeError::Upstream(format!("fetch-error: {error}")),
    }
}

/// `io:<key>`: read the key, write it, read it back.
///
/// The reply is a one-line report so the test can assert each step; the `Debug`
/// form of `Option<String>` is what makes "hit vs miss" and the stored bytes
/// visible without a second WIT field.
fn exercise_cache_and_config(ctx: &ScrapeContext, key: &str) -> ScrapeError {
    let before = host::cache_get(key);
    // `bypass-cache` is forwarded to the guest, but the *host* is what enforces
    // it; the guest only observes the effect.
    let payload = match before {
        Some(ref value) => format!("{{\"hit\":true,\"value\":{value:?}}}"),
        None => "{\"hit\":false}".to_string(),
    };
    host::cache_put(key, payload.as_str(), 60);
    let after = host::cache_get(key);

    let config = host::config_get("hello.api_key");
    let missing = host::config_get("auth_secret");

    ScrapeError::Upstream(format!(
        "io: before={before:?} after={after:?} config={config:?} missing={missing:?} bypass={} now={}",
        ctx.bypass_cache,
        host::now_unix()
    ))
}

/// `get:<key>`: one `cache-get`, no write. The expiry test needs a read that does
/// not immediately re-seed the entry.
fn cache_get_once(key: &str) -> ScrapeError {
    ScrapeError::Upstream(format!("get: {key} -> {:?}", host::cache_get(key)))
}

/// `probe:<key>`, `probe0:<key>`, `probeq:<key>`: write `false` / `0` / `""` and
/// read it back, so the "not empty" half of B4's table is driven end to end.
fn cache_probe(key: &str, payload: &str) -> ScrapeError {
    host::cache_put(key, payload, 60);
    ScrapeError::Upstream(format!(
        "probe: payload={payload:?} readback={:?}",
        host::cache_get(key)
    ))
}

/// `put:<key>=<value>`: one `cache-put`, no read. Used to drive the
/// empty-payload DELETE rule through the real host import.
fn cache_put_once(key: &str, value: &str) -> ScrapeError {
    host::cache_put(key, value, 60);
    ScrapeError::Upstream(format!(
        "put: key={key} value={value:?} readback={:?}",
        host::cache_get(key)
    ))
}

/// `cfg:<key>`: one `config-get`, reported verbatim.
fn config_get_once(key: &str) -> ScrapeError {
    ScrapeError::Upstream(format!("cfg: {key} -> {:?}", host::config_get(key)))
}

/// `ttl:<key>=<ttl>`: write with an explicit TTL, no read. The test checks the
/// stored TTL is clamped by the manifest ceiling.
fn cache_put_ttl(key: &str, ttl: &str) -> ScrapeError {
    host::cache_put(key, "\"payload\"", ttl.parse().unwrap_or(0));
    ScrapeError::Upstream(format!(
        "ttl: key={key} ttl={ttl} readback={:?}",
        host::cache_get(key)
    ))
}

/// Allocate `block_mib` blocks until the store refuses to grow linear memory, and
/// report how far it got.
///
/// `Vec::try_reserve_exact` is the point of this scenario: a plain `Vec::with_capacity`
/// would call Rust's allocation-error handler, which aborts the instance with a
/// `unreachable` trap and tells the test nothing. `try_reserve` turns the failed
/// `memory.grow` into an `Err`, so the number it reports is the *measured* ceiling
/// the host imposed — which is what the acceptance case asserts on.
fn allocate_until_the_limit(block_mib: usize) -> ScrapeError {
    let block_bytes = block_mib.clamp(1, 64) * 1024 * 1024;
    let mut blocks: Vec<Vec<u8>> = Vec::new();
    let mut allocated: usize = 0;
    loop {
        let mut block: Vec<u8> = Vec::new();
        if block.try_reserve_exact(block_bytes).is_err() {
            return ScrapeError::Upstream(format!(
                "alloc-failed after {allocated} bytes (block {block_bytes})"
            ));
        }
        block.resize(block_bytes, 0xAB);
        // Touch both ends so the pages are really committed.
        block[0] = 0xCD;
        let last = block.len() - 1;
        block[last] = 0xCD;
        allocated += block_bytes;
        blocks.push(block);
    }
}

/// Allocate until the store refuses, then report how far it got **and** the
/// linear memory size at the moment of refusal.
///
/// The page count is read before the blocks are dropped: after the `Vec`s go out
/// of scope the allocator returns the pages and the measurement would show the
/// original footprint, not the ceiling.
fn allocate_and_report() -> ScrapeError {
    let mut blocks: Vec<Vec<u8>> = Vec::new();
    let mut allocated = 0usize;
    loop {
        let mut block: Vec<u8> = Vec::new();
        if block.try_reserve_exact(4 * 1024 * 1024).is_err() {
            let pages = core::arch::wasm32::memory_size(0);
            return ScrapeError::Upstream(format!(
                "memory-size={pages} pages ({} bytes), allocated {allocated} bytes",
                pages * 65536
            ));
        }
        block.resize(4 * 1024 * 1024, 0xAB);
        allocated += block.len();
        blocks.push(block);
    }
}

/// Ask for one allocation beyond any limit, the way a plugin that never expects
/// allocation to fail would: the failed growth aborts the instance.
///
/// The block is filled and read back through `black_box`; otherwise the compiler
/// removes the allocation and the call succeeds.
fn allocate_abortive() -> ScrapeError {
    const BYTES: usize = 512 * 1024 * 1024;
    let block = vec![std::hint::black_box(0xABu8); BYTES];
    let last = std::hint::black_box(&block)[BYTES - 1];
    ScrapeError::Upstream(format!("unexpectedly allocated {BYTES} bytes of {last}"))
}

/// Burn fuel / wall clock until the host interrupts.
fn spin_forever() -> ScrapeError {
    let mut accumulator: u64 = 0;
    loop {
        accumulator = accumulator.wrapping_add(1);
        if accumulator == u64::MAX {
            // Unreachable, but it keeps the loop from being optimised out.
            std::hint::black_box(accumulator);
        }
    }
}

/// Keep the call busy for `millis` of wall clock, so the concurrency test has
/// several calls in flight at once.
///
/// A **busy** wait, not `thread::sleep`: the host builds the WASI context with
/// `allow_blocking_current_thread(false)`, so a blocking sleep inside a plugin
/// returns immediately instead of parking the thread. That is deliberate — E6's
/// rule is "a plugin must not sleep itself; request spacing is the host's job"
/// (B5 Q1) — and it keeps the epoch deadline meaningful, because a thread parked
/// in a host call cannot be interrupted by an epoch tick.
fn busy_wait_millis(millis: u64) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(millis);
    while std::time::Instant::now() < deadline {
        std::hint::black_box(std::time::Instant::now());
    }
}

/// A per-instance call counter, used to prove single-flight merged two callers
/// into one computation (the returned ids differ when it did not).
///
/// `thread_local` instead of `static mut`: the component model is not safe for
/// shared mutable statics across calls, and `Cell` keeps this crate free of
/// `unsafe` (the crate root declares `#![forbid(unsafe_code)]`).
fn next_counter() -> u32 {
    thread_local! {
        static COUNTER: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    COUNTER.with(|counter| {
        let next = counter.get().wrapping_add(1);
        counter.set(next);
        next
    })
}
