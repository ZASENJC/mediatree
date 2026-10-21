//! `mt-ipc`: UDS client/server, `X-MT-*` internal headers, internal token, NDJSON
//! event streams.
//!
//! 03-contracts.md section 3 puts every internal call on HTTP/1.1 over a Unix domain
//! socket at `/run/mediatree/<id>/<gen>.sock`, with the gateway injecting `X-MT-*`
//! headers and the module re-checking them. The pieces are split so each can be
//! tested without a filesystem:
//!
//! * [`incoming`] - pure functions over header pairs: strip client `X-MT-*`, parse
//!   the injected set, verify the internal token, match the declared auth level.
//! * [`socket`] - endpoint parsing and connecting to a UDS.
//! * [`server`] - a minimal HTTP/1.1 server over a `UnixListener`, enough for the
//!   module endpoints in 03 section 3.3.
//! * [`client`] - the counterpart, so a module can call host or another module.
//! * [`ndjson`] - the line-delimited JSON framing the event stream uses.
//!
//! ## Why not axum/hyper for the server
//!
//! Both would work, but they bring a dependency set (`tower`, `http-body-util`,
//! `hyper-util`) into a crate that only needs to serve five fixed endpoints whose
//! bodies are JSON documents of at most a few kilobytes. The conformance suite in
//! 03 section 3.3 is small enough that a hand-written parser is cheaper to audit
//! than the dependency graph - and the one place where a hand-written parser is
//! *more* dangerous (request smuggling, header injection) is pinned by tests here.
//!
//! C4/C5 remain free to serve their public HTTP surface with axum; this crate is only
//! the internal wire.

#![forbid(unsafe_code)]

pub mod client;
pub mod incoming;
pub mod ndjson;
pub mod server;
pub mod socket;

pub use client::InternalClient;
pub use incoming::{
    authenticate, is_internal_header, parse, strip_client_headers, verify_internal_token,
    AuthLevel, IncomingError, InternalRequest,
};
pub use ndjson::{NdjsonReader, NdjsonWriter};
pub use server::{
    auth_error_response, read_request, write_response, Request, Response, Server, ServerConfig,
};
pub use socket::{connect, Endpoint, IpcError, IpcStream};
