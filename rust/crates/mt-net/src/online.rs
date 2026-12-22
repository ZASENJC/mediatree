use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;

use bytes::BytesMut;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tokio::time::timeout;
use url::Host;

use crate::client::host_of;
use crate::{is_allowed_for_third_party, Hop, NetError, Response, SendFuture, Source, Transport};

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
}

impl Online {
    /// # Errors
    ///
    /// When the TLS backend cannot be initialized.
    pub fn new() -> Result<Self, NetError> {
        Self::with_lookup(Arc::new(|host| {
            Box::pin(async move { Ok(tokio::net::lookup_host((host, 0)).await?.collect()) })
        }))
    }

    fn with_lookup(lookup: Lookup) -> Result<Self, NetError> {
        let base = || reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
        let build =
            |builder: reqwest::ClientBuilder| builder.build().map_err(|error| failed(&error));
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
        if let Some(body) = hop.body {
            request = request.body(body);
        }
        let silence = |_| NetError::Timeout;
        let mut response = timeout(hop.timeout, request.send())
            .await
            .map_err(silence)?
            .map_err(|error| failed(&error))?;
        if response
            .content_length()
            .is_some_and(|it| it > hop.max_body)
        {
            return Err(NetError::TooLarge(hop.max_body));
        }
        let mut body = BytesMut::new();
        while let Some(chunk) = timeout(hop.timeout, response.chunk())
            .await
            .map_err(silence)?
            .map_err(|error| failed(&error))?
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
        Err(NetError::AddressNotAllowed(host_of(&hop.url)))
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
        let host = name.as_str().to_string();
        let addresses = (self.lookup)(host.clone());
        let source = self.source;
        Box::pin(async move {
            let addresses = addresses.await?;
            if source == Source::ThirdParty
                && !addresses
                    .iter()
                    .all(|it| is_allowed_for_third_party(it.ip()))
            {
                return Err(NetError::AddressNotAllowed(host).into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// Recovers the resolver's refusal, and otherwise reports the cause without the URL.
fn failed(error: &reqwest::Error) -> NetError {
    let mut cause: &dyn std::error::Error = error;
    while let Some(source) = cause.source() {
        if let Some(refusal) = source.downcast_ref::<NetError>() {
            return refusal.clone();
        }
        cause = source;
    }
    let reason = if std::ptr::addr_eq(cause, error) {
        "连接失败".to_string()
    } else {
        cause.to_string().chars().take(200).collect()
    };
    NetError::Upstream(reason)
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
            max_body: 16,
        }
    }

    const OK: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nx-a: b\r\n\r\nhi";

    // DIFF-091
    #[tokio::test]
    async fn a_builtin_source_may_resolve_to_this_machine() {
        let (port, mut heads) = serve(OK).await;
        let online = Online::with_lookup(resolving(&["127.0.0.1"])).unwrap();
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
            let online = Online::with_lookup(resolving(&[answer])).unwrap();
            let url = format!("http://{host}:{port}/");
            let refused = online.send(hop(&url, Source::ThirdParty)).await;
            assert!(
                matches!(refused, Err(NetError::AddressNotAllowed(_))),
                "{host}: {refused:?}"
            );
        }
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
        assert!(matches!(
            second.downcast_ref(),
            Some(NetError::AddressNotAllowed(_))
        ));
    }

    #[tokio::test]
    async fn an_oversized_or_stalled_body_is_abandoned() {
        let online = Online::with_lookup(resolving(&["127.0.0.1"])).unwrap();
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
}
