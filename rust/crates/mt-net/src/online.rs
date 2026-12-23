use std::error::Error;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;

use bytes::BytesMut;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tokio::time::{timeout, timeout_at, Instant};
use url::Host;

use crate::client::host_of;
use crate::{
    is_allowed_for_third_party, Hop, NetError, Proxy, Response, SendFuture, Source, Transport,
    Unanswered,
};

type Lookup = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send>>
        + Send
        + Sync,
>;

/// The real network, over rustls with bundled roots, so no system certificates are needed.
#[derive(Debug, Clone)]
pub struct Online {
    builtin: reqwest::Client,
    third_party: reqwest::Client,
    proxy_set: bool,
}

impl Online {
    /// # Errors
    ///
    /// When the TLS backend cannot be initialized.
    pub fn new() -> Result<Self, NetError> {
        let lookup: Lookup = Arc::new(|host| {
            Box::pin(async move { Ok(tokio::net::lookup_host((host, 0)).await?.collect()) })
        });
        Self::with_lookup(lookup, proxy_is_set())
    }

    fn with_lookup(lookup: Lookup, proxy_set: bool) -> Result<Self, NetError> {
        let base = || reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
        let build = |builder: reqwest::ClientBuilder| {
            builder.build().map_err(|error| {
                tracing::error!(cause = root_cause(&error), "no HTTP client");
                NetError::Upstream("无法初始化网络组件".to_string())
            })
        };
        Ok(Self {
            builtin: build(base().dns_resolver(Arc::new(Names {
                lookup: Arc::clone(&lookup),
                source: Source::Builtin,
            })))?,
            // A proxy would resolve the name itself, out of reach of the address check.
            third_party: build(base().no_proxy().dns_resolver(Arc::new(Names {
                lookup,
                source: Source::ThirdParty,
            })))?,
            proxy_set,
        })
    }

    async fn exchange(&self, hop: Hop) -> Result<Response, NetError> {
        let client = match hop.source {
            Source::Builtin => &self.builtin,
            Source::ThirdParty => {
                refuse_local_literal(&hop)?;
                &self.third_party
            }
        };
        let method = reqwest::Method::from_bytes(hop.method.as_bytes())
            .map_err(|_| NetError::InvalidRequest("方法名无效".to_string()))?;
        let mut request = client.request(method, hop.url.clone());
        for (name, value) in &hop.headers {
            request = request.header(name, value);
        }
        if let Some(body) = hop.body.clone() {
            request = request.body(body);
        }
        let answer_by = hop.deadline.min(Instant::now() + hop.timeout);
        let mut response = timeout_at(answer_by, request.send())
            .await
            .map_err(|_| self.unanswered(&hop, Unanswered::Late))?
            .map_err(|error| self.failed(&hop, &error))?;
        if response
            .content_length()
            .is_some_and(|it| it > hop.max_body)
        {
            return Err(NetError::TooLarge(hop.max_body));
        }
        let mut body = BytesMut::new();
        while let Some(chunk) = timeout(hop.timeout, response.chunk())
            .await
            .map_err(|_| NetError::Timeout)?
            .map_err(|error| {
                log(&hop, &error);
                NetError::Interrupted(host_of(&hop.url))
            })?
        {
            if (body.len() + chunk.len()) as u64 > hop.max_body {
                return Err(NetError::TooLarge(hop.max_body));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Response {
            status: response.status().as_u16(),
            headers: response
                .headers()
                .iter()
                .map(|(name, value)| {
                    let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
                    (name.as_str().to_string(), value)
                })
                .collect(),
            body: body.freeze(),
        })
    }

    /// Explains why `hop` got no response. The original error goes to the log.
    fn failed(&self, hop: &Hop, error: &reqwest::Error) -> NetError {
        log(hop, error);
        if error.is_builder() {
            return NetError::InvalidRequest("请求头无效".to_string());
        }
        let why = match causes(error).find_map(|cause| cause.downcast_ref()) {
            Some(NoAddress::Local) => {
                return NetError::AddressNotAllowed {
                    host: host_of(&hop.url),
                    doubtful: self.proxy_set,
                }
            }
            // With a proxy in use, the name that failed may be the proxy's.
            Some(NoAddress::Unresolved(_)) if self.proxy(hop) != Proxy::Used => {
                Unanswered::Unresolved
            }
            _ if error.is_connect() => Unanswered::Unconnected,
            _ => Unanswered::Closed,
        };
        self.unanswered(hop, why)
    }

    fn unanswered(&self, hop: &Hop, why: Unanswered) -> NetError {
        NetError::Unanswered {
            host: host_of(&hop.url),
            why,
            proxy: self.proxy(hop),
        }
    }

    fn proxy(&self, hop: &Hop) -> Proxy {
        match hop.source {
            _ if !self.proxy_set => Proxy::Unset,
            Source::Builtin => Proxy::Used,
            Source::ThirdParty => Proxy::Skipped,
        }
    }
}

/// Whether the environment names a proxy, in the variables `reqwest` reads.
fn proxy_is_set() -> bool {
    ["http_proxy", "https_proxy", "all_proxy"]
        .into_iter()
        .flat_map(|name| [name.to_string(), name.to_uppercase()])
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

impl Transport for Online {
    fn send(&self, hop: Hop) -> SendFuture<'_> {
        Box::pin(self.exchange(hop))
    }
}

/// An address in the URL never reaches the resolver.
fn refuse_local_literal(hop: &Hop) -> Result<(), NetError> {
    let address = match hop.url.host() {
        Some(Host::Ipv4(address)) => address.into(),
        Some(Host::Ipv6(address)) => address.into(),
        _ => return Ok(()),
    };
    if is_allowed_for_third_party(address) {
        Ok(())
    } else {
        Err(NetError::AddressNotAllowed {
            host: host_of(&hop.url),
            doubtful: false,
        })
    }
}

/// The connector dials exactly what this returns, so a name cannot change its answer
/// between the check and the connection.
struct Names {
    lookup: Lookup,
    source: Source,
}

impl Resolve for Names {
    fn resolve(&self, name: Name) -> Resolving {
        let addresses = (self.lookup)(name.as_str().to_string());
        let source = self.source;
        Box::pin(async move {
            let addresses = addresses.await.map_err(NoAddress::Unresolved)?;
            if source == Source::ThirdParty
                && !addresses
                    .iter()
                    .all(|it| is_allowed_for_third_party(it.ip()))
            {
                return Err(NoAddress::Local.into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// Why [`Names`] offered no address, found again in the causes of `reqwest`'s error.
#[derive(Debug)]
enum NoAddress {
    Unresolved(io::Error),
    Local,
}

impl std::fmt::Display for NoAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unresolved(_) => "the name did not resolve",
            Self::Local => "the name resolved to a local address",
        })
    }
}

impl Error for NoAddress {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Unresolved(error) => Some(error),
            Self::Local => None,
        }
    }
}

fn causes(error: &reqwest::Error) -> impl Iterator<Item = &(dyn Error + 'static)> {
    std::iter::successors(error.source(), |&cause| cause.source())
}

/// The original error. `reqwest`'s own message is left out because it contains the URL.
fn root_cause(error: &reqwest::Error) -> String {
    causes(error)
        .last()
        .map_or_else(|| "unknown".to_string(), ToString::to_string)
}

fn log(hop: &Hop, error: &reqwest::Error) {
    let (host, cause) = (host_of(&hop.url), root_cause(error));
    tracing::warn!(host, cause, "upstream request failed");
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;
    use url::Url;

    use super::*;

    /// Resolves every name to `answers[n]` on the n-th lookup, repeating the last.
    fn resolving(answers: &[&str]) -> Lookup {
        let answers: Vec<IpAddr> = answers.iter().map(|it| it.parse().unwrap()).collect();
        let lookups = AtomicUsize::new(0);
        Arc::new(move |_| {
            let lookup = lookups.fetch_add(1, Ordering::SeqCst);
            let answer = answers[lookup.min(answers.len() - 1)];
            Box::pin(async move { Ok(vec![SocketAddr::new(answer, 0)]) })
        })
    }

    /// Serves `reply` once per connection and reports each request head.
    async fn serve(reply: &'static [u8]) -> (u16, mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (heads, received) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut head = vec![0; 4096];
                let read = stream.read(&mut head).await.unwrap();
                head.truncate(read);
                let _ = heads.send(String::from_utf8(head).unwrap());
                stream.write_all(reply).await.unwrap();
                // Holding the connection open turns a short reply into a stalled one.
                tokio::spawn(async move { stream.read(&mut [0]).await });
            }
        });
        (port, received)
    }

    fn hop(url: &str, source: Source) -> Hop {
        Hop {
            method: "GET".to_string(),
            url: Url::parse(url).unwrap(),
            headers: vec![("accept".to_string(), "text/plain".to_string())],
            body: None,
            source,
            timeout: Duration::from_millis(500),
            deadline: Instant::now() + Duration::from_secs(30),
            max_body: 16,
        }
    }

    const OK: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nx-a: b\r\n\r\nhi";

    // DIFF-091
    #[tokio::test]
    async fn a_builtin_source_may_resolve_to_this_machine() {
        let (port, mut heads) = serve(OK).await;
        let online = online("127.0.0.1", false);
        let url = format!("http://api.example:{port}/x?y=1");
        let response = online.send(hop(&url, Source::Builtin)).await.unwrap();
        assert_eq!((response.status, &response.body[..]), (200, &b"hi"[..]));
        assert_eq!(response.header("X-A"), Some("b"));
        let head = heads.recv().await.unwrap();
        assert!(head.starts_with("GET /x?y=1 HTTP/1.1\r\n"), "{head}");
        assert!(
            head.contains(&format!("host: api.example:{port}\r\n")),
            "{head}"
        );
    }

    // DIFF-091
    #[tokio::test]
    async fn a_third_party_source_never_reaches_a_local_address() {
        let (port, mut heads) = serve(OK).await;
        for (host, answer) in [
            ("api.example", "127.0.0.1"),
            ("api.example", "::ffff:127.0.0.1"),
            ("127.0.0.1", "1.1.1.1"),
            ("[::ffff:127.0.0.1]", "1.1.1.1"),
            ("2130706433", "1.1.1.1"),
        ] {
            let online = Online::with_lookup(resolving(&[answer]), false).unwrap();
            let url = format!("http://{host}:{port}/");
            let refused = online.send(hop(&url, Source::ThirdParty)).await;
            assert!(
                matches!(refused, Err(NetError::AddressNotAllowed { .. })),
                "{host}: {refused:?}"
            );
        }
        assert!(heads.try_recv().is_err());
    }

    // DIFF-140
    #[tokio::test]
    async fn an_image_host_of_an_uploaded_plugin_never_leads_to_a_local_address() {
        let (port, mut heads) = serve(OK).await;
        let online = online("127.0.0.1", false);
        let plugins = crate::Hosts::new([format!("covers.example:{port}")]).unwrap();
        let url = format!("http://covers.example:{port}/a.jpg");
        let wait = Duration::from_secs(5);
        let refused = crate::fetch_image(&online, &plugins, &url, &[], wait).await;
        assert!(
            matches!(refused, Err(NetError::AddressNotAllowed { .. })),
            "{refused:?}"
        );
        assert!(heads.try_recv().is_err());
    }

    // DIFF-091
    #[tokio::test]
    async fn every_lookup_is_checked_and_only_checked_addresses_are_returned() {
        let names = Names {
            lookup: resolving(&["1.1.1.1", "127.0.0.1"]),
            source: Source::ThirdParty,
        };
        let resolve = || names.resolve("api.example".parse().unwrap());
        let first: Vec<SocketAddr> = resolve().await.unwrap().collect();
        assert_eq!(first, ["1.1.1.1:0".parse().unwrap()]);
        let second = resolve().await.map(|_| ()).unwrap_err();
        assert!(matches!(second.downcast_ref(), Some(NoAddress::Local)));
    }

    #[tokio::test]
    async fn an_oversized_or_stalled_body_is_abandoned() {
        let online = online("127.0.0.1", false);
        for (reply, expected) in [
            (
                &b"HTTP/1.1 200 OK\r\ncontent-length: 17\r\n\r\n"[..],
                NetError::TooLarge(16),
            ),
            (
                b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n12345678901234567",
                NetError::TooLarge(16),
            ),
            (
                b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nh",
                NetError::Timeout,
            ),
        ] {
            let (port, _heads) = serve(reply).await;
            let url = format!("http://api.example:{port}/");
            let refused = online.send(hop(&url, Source::Builtin)).await;
            assert_eq!(refused.unwrap_err(), expected);
        }
    }

    fn online(answer: &str, proxy_set: bool) -> Online {
        Online::with_lookup(resolving(&[answer]), proxy_set).unwrap()
    }

    /// The error of a request that got no response, caused for real on this machine.
    async fn failure(lookup: Lookup, port: u16) -> reqwest::Error {
        let online = Online::with_lookup(lookup, false).unwrap();
        let url = format!("http://api.example:{port}/?key=secret");
        online.builtin.get(url).send().await.unwrap_err()
    }

    // DIFF-103
    #[tokio::test]
    async fn an_uploaded_plugin_is_told_that_the_proxy_is_not_used() {
        let nowhere: Lookup =
            Arc::new(|_| Box::pin(async { Err(io::Error::other("Name or service not known")) }));
        let unbound = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let refusing = unbound.local_addr().unwrap().port();
        drop(unbound);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closing = listener.local_addr().unwrap().port();
        tokio::spawn(async move { while listener.accept().await.is_ok() {} });
        let here = || resolving(&["127.0.0.1"]);

        let unresolved = "无法解析主机 `api.example` 的地址，请检查网络连接";
        let unconnected = "无法连接主机 `api.example`，请检查网络连接";
        let closed = "主机 `api.example` 没有响应就断开了连接，请检查网络连接";
        for (error, direct, proxied) in [
            // The name that did not resolve may have been the proxy's.
            (failure(nowhere, 80).await, unresolved, unconnected),
            (failure(here(), refusing).await, unconnected, unconnected),
            (failure(here(), closing).await, closed, closed),
        ] {
            let explain = |source, proxy_set| {
                let hop = hop("http://api.example/?key=secret", source);
                online("127.0.0.1", proxy_set)
                    .failed(&hop, &error)
                    .to_string()
            };
            assert_eq!(explain(Source::Builtin, false), direct);
            assert_eq!(explain(Source::ThirdParty, false), direct);
            let hint = "。上传的插件不使用系统代理，请改用透明代理（TUN）";
            assert_eq!(explain(Source::ThirdParty, true), format!("{direct}{hint}"));
            assert_eq!(
                explain(Source::Builtin, true),
                format!("{proxied}和代理设置")
            );
        }
    }

    #[tokio::test]
    async fn a_late_answer_names_the_host() {
        let (port, _heads) = serve(b"").await;
        let mut hop = hop(&format!("http://api.example:{port}/"), Source::Builtin);
        let expected = format!("主机 `api.example:{port}` 没有及时响应，请检查网络连接");
        let online = online("127.0.0.1", false);
        let late = online.send(hop.clone()).await.unwrap_err();
        assert_eq!(late.to_string(), expected);

        hop.timeout = Duration::from_secs(30);
        hop.deadline = Instant::now() + Duration::from_millis(100);
        let late = online.send(hop).await.unwrap_err();
        assert_eq!(late.to_string(), expected);
    }

    // DIFF-103
    #[tokio::test]
    async fn a_refused_address_may_be_a_wrong_answer_when_a_proxy_is_set() {
        let refusal = |url: &'static str, proxy_set| async move {
            let online = online("127.0.0.1", proxy_set);
            let refused = online.send(hop(url, Source::ThirdParty)).await;
            refused.unwrap_err().to_string()
        };
        let named = "主机 `api.example` 指向本机或局域网地址，上传的插件不允许访问";
        assert_eq!(refusal("http://api.example/", false).await, named);
        assert_eq!(
            refusal("http://api.example/", true).await,
            format!("{named}。也可能是域名解析结果不正确")
        );
        assert_eq!(
            refusal("http://127.0.0.1/", true).await,
            "主机 `127.0.0.1` 指向本机或局域网地址，上传的插件不允许访问"
        );
    }

    #[tokio::test]
    async fn an_unusable_header_is_not_blamed_on_the_network() {
        let mut hop = hop("http://api.example/", Source::Builtin);
        hop.headers = vec![("x".to_string(), "a\nb".to_string())];
        let refused = online("127.0.0.1", false).send(hop).await.unwrap_err();
        assert_eq!(refused.to_string(), "请求无效：请求头无效");
    }
}
