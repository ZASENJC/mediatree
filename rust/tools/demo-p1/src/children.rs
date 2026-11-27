//! Concrete launchers for the real components the demo supervises.
//!
//! # Why this file has "thin shells" in it
//!
//! Three of the four components under test are **libraries with no `[[bin]]`**:
//! `gateway`, `storaged` and `modules/catalog` all expose `build_router`/`serve`
//! entry points, but only `mt-host` and `plugin-runner` ship an executable. That is
//! a real gap in the vertical slice — `07-workstreams.md` §2 asks for "host 启动网关、
//! storaged、catalog" and a host can only start what has an executable — and it is
//! recorded as such in the P1 report.
//!
//! To measure the *platform* behaviour the P1 gate asks about (503 latency, hot
//! swap under load, drain, rollback), the demo needs those processes to exist. It
//! therefore ships the minimum possible shells:
//!
//! * [`serve_gateway`] — `gateway::service::build_router` + `axum::serve` on a TCP
//!   port. No auth logic, no routing logic, no static-file logic of its own: it
//!   calls `Gateway::new` with `GatewayConfig`/`AuthConfig` and hands the router to
//!   hyper.
//! * [`serve_storaged`] — `storaged::Writer::open` + `storaged::Service::new` +
//!   `storaged::http::serve_uds`, which is exactly what `storaged/examples/serve.rs`
//!   does (`cargo run -p storaged --example serve`).
//! * [`serve_catalog`] — `catalog::CatalogModule::from_context` +
//!   `sdk::Sdk::new` + `Sdk::serve_uds`.
//!
//! Each is a `--role` subcommand of **this** binary rather than a separate crate,
//! so `rust/services/**` and `rust/modules/**` stay untouched (C9 is a verifier).
//! The shells are counted as demo scaffolding, not as delivered implementation, and
//! the P1 report says so.

use std::path::PathBuf;
use std::sync::Arc;

/// Which shell to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Serve the gateway on a TCP port.
    Gateway,
    /// Serve `storaged` on its UDS.
    Storaged,
    /// Serve `mod-catalog` on its generation's UDS.
    Catalog,
    /// Serve the playback prototype on its generation's UDS.
    Playback,
}

impl Role {
    /// Parses the `--role` argument.
    ///
    /// # Errors
    ///
    /// For an unknown role name.
    pub fn parse(text: &str) -> Result<Self, String> {
        match text {
            "gateway" => Ok(Self::Gateway),
            "storaged" => Ok(Self::Storaged),
            "catalog" => Ok(Self::Catalog),
            "playback" => Ok(Self::Playback),
            other => Err(format!(
                "unknown role {other:?}; expected gateway | storaged | catalog | playback"
            )),
        }
    }

    /// The `MT_MODULE_ID` a supervisor would set, for a hand run.
    #[must_use]
    pub fn module_id(self) -> &'static str {
        match self {
            Self::Gateway => "gateway",
            Self::Storaged => "storaged",
            Self::Catalog => "catalog",
            Self::Playback => "playback",
        }
    }
}

/// Everything the shells read from the command line.
#[derive(Debug, Clone)]
pub struct ShellArgs {
    /// Which component.
    pub role: Role,
    /// `MT_GEN` for a module shell; `0` for the core services.
    pub generation: u64,
    /// `MT_SOCKET` for a UDS shell.
    pub socket: Option<PathBuf>,
    /// TCP port for the gateway.
    pub port: Option<u16>,
    /// `data/browser.db`.
    pub db_path: PathBuf,
    /// `data` (the gateway's writable directory, the storaged writer's root).
    pub data_dir: PathBuf,
    /// `MT_MEDIA_ROOT`.
    pub media_root: PathBuf,
    /// `MT_INTERNAL_TOKEN`.
    pub internal_token: String,
    /// The gateway's storaged socket, for `/api/health`.
    pub storaged_socket: Option<PathBuf>,
    /// `frontend/dist`, when it exists.
    pub dist_dir: Option<PathBuf>,
    /// `auth_user` / `auth_password_hash` for the gateway.
    pub auth_user: String,
    /// The `pbkdf2:` hash matching `auth_user`.
    pub auth_password_hash: String,
    /// `MT_MODULE_ID` (for a module shell).
    pub module_id: String,
}

impl ShellArgs {
    /// Parses `demo-p1 --role <role> [flags]`.
    ///
    /// # Errors
    ///
    /// For a missing required flag or an unparsable value.
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let mut role: Option<Role> = None;
        let mut generation = 0_u64;
        let mut socket = None;
        let mut port = None;
        let mut db_path = None;
        let mut data_dir = None;
        let mut media_root = PathBuf::from("/media");
        let mut internal_token = String::new();
        let mut storaged_socket = None;
        let mut dist_dir = None;
        let mut auth_user = String::new();
        let mut auth_password_hash = String::new();
        let mut module_id = String::new();
        let mut index = 0;
        while index < args.len() {
            let key = args[index].as_str();
            let take = |index: usize| -> Result<String, String> {
                args.get(index + 1)
                    .cloned()
                    .ok_or_else(|| format!("{key} needs a value"))
            };
            match key {
                "--role" => {
                    role = Some(Role::parse(&take(index)?)?);
                    index += 2;
                }
                "--gen" => {
                    generation = take(index)?
                        .parse()
                        .map_err(|error| format!("--gen: {error}"))?;
                    index += 2;
                }
                "--socket" => {
                    socket = Some(PathBuf::from(take(index)?));
                    index += 2;
                }
                "--port" => {
                    port = Some(
                        take(index)?
                            .parse()
                            .map_err(|error| format!("--port: {error}"))?,
                    );
                    index += 2;
                }
                "--db" => {
                    db_path = Some(PathBuf::from(take(index)?));
                    index += 2;
                }
                "--data-dir" => {
                    data_dir = Some(PathBuf::from(take(index)?));
                    index += 2;
                }
                "--media-root" => {
                    media_root = PathBuf::from(take(index)?);
                    index += 2;
                }
                "--token" => {
                    internal_token = take(index)?;
                    index += 2;
                }
                "--storaged-socket" => {
                    storaged_socket = Some(PathBuf::from(take(index)?));
                    index += 2;
                }
                "--dist" => {
                    dist_dir = Some(PathBuf::from(take(index)?));
                    index += 2;
                }
                "--auth-user" => {
                    auth_user = take(index)?;
                    index += 2;
                }
                "--auth-hash" => {
                    auth_password_hash = take(index)?;
                    index += 2;
                }
                "--module-id" => {
                    module_id = take(index)?;
                    index += 2;
                }
                other => return Err(format!("unknown shell argument {other:?}")),
            }
        }
        let role = role.ok_or_else(|| "--role is required".to_string())?;
        // `Engine` gives a module its data directory as `MT_DATA_DIR` and its media root
        // as `MT_MEDIA_ROOT` (`HotSwap`'s `03 §3.1` environment), and passes no
        // arguments at all; so the environment is a first-class source here, not a
        // convenience.
        let data_dir = match data_dir {
            Some(path) => path,
            None => std::env::var_os("MT_DATA_DIR")
                .map(PathBuf::from)
                .ok_or_else(|| "--data-dir (or MT_DATA_DIR) is required".to_string())?,
        };
        // `03 §3.1` gives a supervised module `MT_SOCKET` / `MT_GEN` /
        // `MT_MODULE_ID` through the environment, and `SpawnPlan::for_module` puts
        // them there. The command-line flags win when both are present (a hand run),
        // and the environment is the fallback (a supervisor run), so the exact same
        // shell serves `cargo run -- --role catalog ...` and a swap's
        // `gen N+1` spawn.
        if socket.is_none() {
            socket = std::env::var_os("MT_SOCKET").map(PathBuf::from);
        }
        if generation == 0 {
            if let Ok(raw) = std::env::var("MT_GEN") {
                generation = raw.parse().unwrap_or(0);
            }
        }
        if internal_token.is_empty() {
            internal_token = std::env::var("MT_INTERNAL_TOKEN").unwrap_or_default();
        }
        if module_id.is_empty() {
            module_id = std::env::var("MT_MODULE_ID").unwrap_or_default();
        }
        if storaged_socket.is_none() {
            storaged_socket = std::env::var_os("MT_STORAGED_SOCKET").map(PathBuf::from);
        }
        if let Ok(value) = std::env::var("MT_MEDIA_ROOT") {
            if media_root == *"/media" {
                media_root = PathBuf::from(value);
            }
        }
        if let Ok(value) = std::env::var("MT_DB_PATH") {
            if db_path.is_none() {
                db_path = Some(PathBuf::from(value));
            }
        }
        if module_id.is_empty() {
            module_id = role.module_id().to_string();
        }
        Ok(Self {
            role,
            generation,
            socket,
            port,
            db_path: db_path.unwrap_or_else(|| data_dir.join("browser.db")),
            data_dir,
            media_root,
            internal_token,
            storaged_socket,
            dist_dir,
            auth_user,
            auth_password_hash,
            module_id,
        })
    }
}

/// Runs one shell until `SIGTERM`/`SIGINT`.
///
/// # Errors
///
/// When the component refuses to start (a missing database, an occupied socket).
pub async fn run_shell(args: ShellArgs) -> Result<(), String> {
    match args.role {
        Role::Gateway => serve_gateway(args).await,
        Role::Storaged => serve_storaged(args).await,
        Role::Catalog => serve_catalog(args).await,
        Role::Playback => serve_playback(args).await,
    }
}

async fn serve_gateway(args: ShellArgs) -> Result<(), String> {
    let port = args
        .port
        .ok_or_else(|| "--port is required for the gateway".to_string())?;
    let mut config = gateway::GatewayConfig::api_only(&args.data_dir, args.internal_token);
    config.dist_dir = args.dist_dir;
    config.storaged_socket = args
        .storaged_socket
        .as_ref()
        .map(|path| path.display().to_string());
    // The port is what `/api/external-play` renders into an m3u, so it has to be
    // the real listening port rather than the container default.
    config.default_port = port.to_string();
    let auth = if args.auth_user.is_empty() || args.auth_password_hash.is_empty() {
        gateway::AuthConfig::uninitialized()
    } else {
        gateway::AuthConfig::with_hash(args.auth_user.clone(), args.auth_password_hash.clone())
    };
    let gateway = Arc::new(gateway::Gateway::new(
        config,
        auth,
        gateway::routing::RoutingTable::empty(),
    ));
    let router = gateway::build_router(gateway);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|error| format!("cannot bind 127.0.0.1:{port}: {error}"))?;
    eprintln!("shell: gateway listening on 127.0.0.1:{port}");
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|error| format!("gateway serve error: {error}"))
}

async fn serve_storaged(args: ShellArgs) -> Result<(), String> {
    let socket = args
        .socket
        .clone()
        .ok_or_else(|| "--socket is required for storaged".to_string())?;
    std::fs::create_dir_all(&args.data_dir)
        .map_err(|error| format!("cannot create {}: {error}", args.data_dir.display()))?;
    let writer =
        storaged::Writer::open(args.data_dir.join(storaged::DATABASE_FILE), &args.data_dir)
            .map_err(|error| format!("cannot open the writer: {error}"))?;
    let service = Arc::new(storaged::Service::new(
        writer,
        storaged::service::ServiceConfig::default(),
    ));
    let state = storaged::http::AppState::new(
        service,
        storaged::http::HttpConfig::production(args.internal_token),
    );
    eprintln!("shell: storaged listening on {}", socket.display());
    storaged::http::serve_uds(&socket, state, shutdown_signal())
        .await
        .map_err(|error| format!("storaged serve error: {error}"))
}

async fn serve_catalog(args: ShellArgs) -> Result<(), String> {
    let socket = args
        .socket
        .clone()
        .ok_or_else(|| "--socket is required for catalog".to_string())?;
    let context = module_context(&args)?;
    let module = catalog::CatalogModule::from_context(&context);
    let ready = module.has_db();
    let sdk = sdk::Sdk::new(Arc::new(module), context).map_err(|error| {
        format!(
            "catalog refused to mount (03 §1 route verification): {error}\n\
             this is the SDK's own check, not a demo assumption"
        )
    })?;
    if !ready {
        return Err(format!(
            "catalog has no readable database at {} — readiness would stay `starting` and every \
             route would answer 500",
            args.db_path.display()
        ));
    }
    sdk.handle().mark_ready();
    let signals = sdk.handle().watch_os_signals();
    eprintln!(
        "shell: mod-catalog gen {} listening on {}",
        args.generation,
        socket.display()
    );
    let exit = sdk
        .serve_uds(sdk::ServeOptions::new(socket))
        .await
        .map_err(|error| format!("catalog serve error: {error}"))?;
    let _ = signals.await;
    eprintln!("shell: mod-catalog stopped ({})", exit.as_str());
    Ok(())
}

async fn serve_playback(args: ShellArgs) -> Result<(), String> {
    let socket = args
        .socket
        .clone()
        .ok_or_else(|| "--socket is required for playback".to_string())?;
    let context = module_context(&args)?;
    let module = Arc::new(playback::PlaybackModule::new(
        args.db_path.clone(),
        args.media_root.clone(),
        args.generation,
    ));
    let sdk = sdk::Sdk::new(module, context).map_err(|error| {
        format!(
            "playback refused to mount (03 §1 route verification): {error}\n\
             this is the SDK's own check against the three contract rows, not a demo assumption"
        )
    })?;
    sdk.handle().mark_ready();
    let signals = sdk.handle().watch_os_signals();
    eprintln!(
        "shell: mod-playback gen {} listening on {}",
        args.generation,
        socket.display()
    );
    let exit = sdk
        .serve_uds(sdk::ServeOptions::new(socket))
        .await
        .map_err(|error| format!("playback serve error: {error}"))?;
    let _ = signals.await;
    eprintln!("shell: mod-playback stopped ({})", exit.as_str());
    Ok(())
}

fn module_context(args: &ShellArgs) -> Result<sdk::ModuleContext, String> {
    let token = sdk::InternalToken::parse(&args.internal_token)
        .map_err(|error| format!("MT_INTERNAL_TOKEN: {error}"))?;
    let mut context = sdk::ModuleContext::new(args.module_id.clone(), args.generation, token);
    context.socket = args.socket.clone();
    context.data_dir = Some(args.data_dir.clone());
    context.media_root = Some(args.media_root.clone());
    context.db_path = Some(args.db_path.clone());
    Ok(context)
}

/// The three playback rows' handlers over real files.
///
/// This is the "playback 原型" `07-workstreams.md` §2 sanctions for P1: it serves a
/// byte range exactly, which is what makes "a long Range read survives a catalog
/// swap" a real assertion. It is **not** E13 — no transcoding, no probing, no
/// subtitles, no m3u fidelity beyond a valid playlist.
pub mod playback {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use axum::body::Body;
    use axum::extract::{Path as AxumPath, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use contracts::manifest::ModuleManifest;
    use sdk::module::{Module, Readiness};
    use sdk::routes::ModuleRoutes;

    /// The prototype module.
    #[derive(Debug)]
    pub struct PlaybackModule {
        manifest: ModuleManifest,
        db_path: PathBuf,
        media_root: PathBuf,
        generation: u64,
    }

    impl PlaybackModule {
        /// Builds it.
        #[must_use]
        pub fn new(db_path: PathBuf, media_root: PathBuf, generation: u64) -> Self {
            Self {
                // The manifest is generated from the contract's own three rows, so
                // `sdk::verify_routes` compares this module against
                // `contracts/routes.yaml` and not against a second copy.
                manifest: crate::fixtures::playback_manifest("0.0.0"),
                db_path,
                media_root,
                generation,
            }
        }
    }

    impl Module for PlaybackModule {
        fn manifest(&self) -> &ModuleManifest {
            &self.manifest
        }

        fn routes(self: Arc<Self>) -> ModuleRoutes {
            // One `Arc` clone and one `.with_state` per route, the same shape
            // `catalog::module::handler_for` uses: `ModuleRoutes::route` wants a
            // `MethodRouter<()>`, so the state has to be closed over per route rather
            // than applied to the collection.
            let stream_module = Arc::clone(&self);
            let media_module = Arc::clone(&self);
            let playlist_module = Arc::clone(&self);
            ModuleRoutes::new()
                .route(
                    "playback.stream",
                    "GET",
                    "/api/stream/{movie_id}",
                    get(
                        move |State(module): State<Arc<PlaybackModule>>,
                              AxumPath(movie_id): AxumPath<i64>,
                              headers: HeaderMap| async move {
                            module.stream(movie_id, &headers).await
                        },
                    )
                    .with_state(stream_module),
                )
                .route(
                    "playback.media_file",
                    "GET",
                    "/api/media/{*file_path}",
                    get(
                        move |State(module): State<Arc<PlaybackModule>>,
                              AxumPath(file_path): AxumPath<String>,
                              headers: HeaderMap| async move {
                            module.media_file(&file_path, &headers).await
                        },
                    )
                    .with_state(media_module),
                )
                .route(
                    "playback.external_playlist",
                    "GET",
                    "/api/external-play/{filename}",
                    get(
                        move |State(module): State<Arc<PlaybackModule>>,
                              AxumPath(filename): AxumPath<String>| async move {
                            module.external_playlist(&filename)
                        },
                    )
                    .with_state(playlist_module),
                )
        }

        fn readiness(&self) -> Readiness {
            Readiness::Ready
        }

        fn state_summary(&self) -> sdk::module::StateSummary {
            sdk::module::StateSummary::with_checkpoint(serde_json::json!({
                "generation": self.generation,
                "db": self.db_path.display().to_string(),
            }))
        }
    }

    impl PlaybackModule {
        async fn stream(&self, movie_id: i64, headers: &HeaderMap) -> Response {
            // A real lookup: `movies.path` from the same database catalog reads.
            let path = match crate::world::resolve_movie_path(&self.db_path, movie_id) {
                Ok(Some(path)) => path,
                Ok(None) => return not_found(),
                Err(detail) => return internal(&detail),
            };
            let root = self.media_root.clone();
            // `settings.media_root` + `movies.path`, which is what `_resolve_media_path`
            // and `/api/stream` both do (`main.py:894`): the column is relative to
            // MEDIA_ROOT, not an absolute path.
            serve_file(&root, &root.join(&path), headers).await
        }

        async fn media_file(&self, file_path: &str, headers: &HeaderMap) -> Response {
            let root = self.media_root.clone();
            let relative = crate::world::media_relative(file_path);
            serve_file(&root, &root.join(relative), headers).await
        }

        fn external_playlist(&self, filename: &str) -> Response {
            let base = filename.trim_end_matches(".m3u");
            body_response(
                StatusCode::OK,
                "audio/x-mpegurl",
                format!("#EXTM3U\n#EXTINF:-1,{base}\n/api/media/{base}\n").into_bytes(),
            )
        }
    }

    fn not_found() -> Response {
        body_response(
            StatusCode::NOT_FOUND,
            "application/json",
            br#"{"detail":"Not Found"}"#.to_vec(),
        )
    }

    fn internal(detail: &str) -> Response {
        body_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "application/json",
            serde_json::json!({ "detail": detail })
                .to_string()
                .into_bytes(),
        )
    }

    fn body_response(status: StatusCode, content_type: &str, body: Vec<u8>) -> Response {
        let length = body.len();
        let mut response = Response::new(Body::from(body));
        *response.status_mut() = status;
        if let Ok(value) = axum::http::HeaderValue::from_str(content_type) {
            response
                .headers_mut()
                .insert(axum::http::header::CONTENT_TYPE, value);
        }
        if let Ok(value) = axum::http::HeaderValue::from_str(&length.to_string()) {
            response
                .headers_mut()
                .insert(axum::http::header::CONTENT_LENGTH, value);
        }
        if let Ok(value) = axum::http::HeaderValue::from_str("bytes") {
            response
                .headers_mut()
                .insert(axum::http::header::ACCEPT_RANGES, value);
        }
        response
    }

    /// Serves `file` honouring one `Range`, which is all the continuity scenario
    /// needs.
    ///
    /// `DIFF-001`'s full matrix (`bytes=-0`, `bytes=200-100`, multiple ranges…) is
    /// E13's acceptance criterion, not this prototype's; what is implemented here is
    /// `bytes=start-`, `bytes=start-end` and `bytes=-suffix`, plus a correct `416`
    /// for an unsatisfiable start. The report says so rather than implying parity.
    async fn serve_file(root: &Path, file: &Path, headers: &HeaderMap) -> Response {
        let canonical_root = match std::fs::canonicalize(root) {
            Ok(path) => path,
            Err(error) => return internal(&format!("MEDIA_ROOT unavailable: {error}")),
        };
        let canonical = match std::fs::canonicalize(file) {
            Ok(path) => path,
            Err(_) => return not_found(),
        };
        if !canonical.starts_with(&canonical_root) || !canonical.is_file() {
            // `mt-fs`'s containment rule, applied by hand because the prototype does
            // not depend on the storage layer.
            return not_found();
        }
        let bytes = match std::fs::read(&canonical) {
            Ok(bytes) => bytes,
            Err(error) => return internal(&format!("read failed: {error}")),
        };
        let total = bytes.len() as u64;
        let range = headers
            .get(axum::http::header::RANGE)
            .and_then(|value| value.to_str().ok());
        let Some(range) = range else {
            return body_response(StatusCode::OK, "application/octet-stream", bytes);
        };
        let Some(spec) = range.strip_prefix("bytes=") else {
            return range_not_satisfiable(total);
        };
        // One range only; a multi-range request is answered with the whole file,
        // which is legal and is what the prototype's caller exercises (one range).
        if spec.contains(',') {
            return body_response(StatusCode::OK, "application/octet-stream", bytes);
        }
        let Some((start, end)) = spec.split_once('-') else {
            return range_not_satisfiable(total);
        };
        let (first, last) = if start.is_empty() {
            let suffix: u64 = match end.parse() {
                Ok(value) => value,
                Err(_) => return range_not_satisfiable(total),
            };
            if suffix == 0 {
                return range_not_satisfiable(total);
            }
            (total.saturating_sub(suffix), total.saturating_sub(1))
        } else {
            let first: u64 = match start.parse() {
                Ok(value) => value,
                Err(_) => return range_not_satisfiable(total),
            };
            let last = if end.is_empty() {
                total.saturating_sub(1)
            } else {
                match end.parse::<u64>() {
                    Ok(value) if value >= first => value.min(total.saturating_sub(1)),
                    Ok(_) => return range_not_satisfiable(total),
                    Err(_) => return range_not_satisfiable(total),
                }
            };
            (first, last)
        };
        if first >= total {
            return range_not_satisfiable(total);
        }
        let slice = bytes[first as usize..=last as usize].to_vec();
        let length = slice.len();
        let mut response = body_response(
            StatusCode::PARTIAL_CONTENT,
            "application/octet-stream",
            slice,
        );
        if let Ok(value) =
            axum::http::HeaderValue::from_str(&format!("bytes {first}-{last}/{total}"))
        {
            response
                .headers_mut()
                .insert(axum::http::header::CONTENT_RANGE, value);
        }
        if let Ok(value) = axum::http::HeaderValue::from_str(&length.to_string()) {
            response
                .headers_mut()
                .insert(axum::http::header::CONTENT_LENGTH, value);
        }
        response
    }

    fn range_not_satisfiable(total: u64) -> Response {
        let mut response = body_response(
            StatusCode::RANGE_NOT_SATISFIABLE,
            "application/json",
            br#"{"detail":"Range Not Satisfiable"}"#.to_vec(),
        );
        if let Ok(value) = axum::http::HeaderValue::from_str(&format!("bytes */{total}")) {
            response
                .headers_mut()
                .insert(axum::http::header::CONTENT_RANGE, value);
        }
        response
    }

    /// The demo never needs `IntoResponse` for a whole module, only for one response.
    #[allow(dead_code)]
    fn assert_into_response(response: Response) -> axum::response::Response {
        response.into_response()
    }
}

/// Resolves `SIGTERM`/`SIGINT` into `()`.
pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let Ok(mut terminate) = signal(SignalKind::terminate()) else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        let Ok(mut interrupt) = signal(SignalKind::interrupt()) else {
            let _ = terminate.recv().await;
            return;
        };
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
