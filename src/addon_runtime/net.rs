//! Host-side fetcher for widget data channels.
//!
//! Rules (all enforced here, per hop):
//! * HTTPS only; the URL's host and port must equal the ones the signed manifest
//!   declared (the template's host is literal), so a widget can never choose a destination.
//! * DNS is resolved by the host, **every** returned address must be public
//!   (one private address rejects the lookup) and the connection is pinned to a
//!   validated address, so the name cannot rebind between check and connect.
//! * Redirects are off, or followed only to the same host:port, re-validated and
//!   re-resolved at every hop, at most 3, never with secrets attached.
//! * Response size, content type, status and total time are bounded.
//! * Secrets are applied by the caller to the first hop only and never returned.

use crate::addon_pkg::channels::Redirects;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

pub const MAX_REDIRECTS: usize = 3;
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// Rejected by policy before any connection (bad scheme/host/port, private address...).
    Blocked(&'static str),
    Dns,
    Timeout,
    Connect,
    TooLarge,
    Status(u16),
    ContentType,
    Redirect(&'static str),
}

impl FetchError {
    pub fn code(&self) -> &'static str {
        match self {
            FetchError::Blocked(_) => "blocked",
            FetchError::Dns => "dns_failed",
            FetchError::Timeout => "timeout",
            FetchError::Connect => "upstream_unavailable",
            FetchError::TooLarge => "too_large",
            FetchError::Status(_) => "upstream_status",
            FetchError::ContentType => "bad_content_type",
            FetchError::Redirect(_) => "redirect_denied",
        }
    }
}

/// Extra IPv4/IPv6 ranges on top of the server's existing `disallowed_proxy_ip`
/// (loopback, private, link-local, CGNAT, documentation, benchmarking, multicast,
/// reserved, ULA, v4-mapped).
pub fn ip_disallowed(ip: IpAddr) -> bool {
    if crate::api::disallowed_proxy_ip(ip) {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            // 6to4 relay anycast, AS112, 192.31.196/24, 192.52.193/24, 192.175.48/24
            (o[0] == 192 && o[1] == 88 && o[2] == 99)
                || (o[0] == 192 && o[1] == 31 && o[2] == 196)
                || (o[0] == 192 && o[1] == 52 && o[2] == 193)
                || (o[0] == 192 && o[1] == 175 && o[2] == 48)
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            let embedded = |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
            // NAT64 well-known prefix: judge the embedded IPv4; the local-use prefix is never public.
            if s[0] == 0x0064 && s[1] == 0xff9b {
                if s[2] == 0x0001 {
                    return true;
                }
                if s[2..6].iter().all(|x| *x == 0) {
                    return ip_disallowed(IpAddr::V4(embedded(s[6], s[7])));
                }
                return true;
            }
            // 6to4: judge the embedded IPv4.
            if s[0] == 0x2002 {
                return ip_disallowed(IpAddr::V4(embedded(s[1], s[2])));
            }
            // IETF protocol assignments 2001::/23 (Teredo, ORCHID...), documentation, site-local,
            // discard, SRv6 SIDs, reserved.
            (s[0] == 0x2001 && s[1] < 0x0200)
                || (s[0] == 0x2001 && s[1] == 0x0db8)
                || (s[0] == 0x3fff && s[1] < 0x1000)
                || (s[0] & 0xffc0) == 0xfec0
                || (s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0)
                || s[0] == 0x5f00
                || s[0] == 0x0000
        }
    }
}

pub trait Resolver: Send + Sync {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> BoxFut<'a, Result<Vec<IpAddr>, FetchError>>;
}

pub struct PinnedRequest<'a> {
    pub url: &'a str,
    pub host: &'a str,
    pub port: u16,
    /// The only address the connection may use (already validated).
    pub ip: IpAddr,
    pub headers: &'a [(String, String)],
    pub max_bytes: usize,
    pub timeout: Duration,
    /// Phase 4: `Some(json)` = POST this fixed JSON body (from the signed manifest), `None` = GET.
    pub post_json: Option<&'a str>,
}

#[derive(Debug, Clone, Default)]
pub struct RawResponse {
    pub status: u16,
    pub location: Option<String>,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

pub trait Transport: Send + Sync {
    fn get<'a>(&'a self, request: &'a PinnedRequest<'a>) -> BoxFut<'a, Result<RawResponse, FetchError>>;
}

pub struct SystemResolver;

impl Resolver for SystemResolver {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> BoxFut<'a, Result<Vec<IpAddr>, FetchError>> {
        Box::pin(async move {
            let lookup = tokio::net::lookup_host((host, port));
            match tokio::time::timeout(Duration::from_secs(5), lookup).await {
                Ok(Ok(addrs)) => Ok(addrs.map(|a: SocketAddr| a.ip()).collect()),
                Ok(Err(_)) => Err(FetchError::Dns),
                Err(_) => Err(FetchError::Timeout),
            }
        })
    }
}

/// Real transport: reqwest/rustls, certificate verification on, no proxy (a proxy
/// would bypass the pinning), no redirects, identity encoding, streamed and capped body.
pub struct ReqwestTransport;

impl Transport for ReqwestTransport {
    fn get<'a>(&'a self, request: &'a PinnedRequest<'a>) -> BoxFut<'a, Result<RawResponse, FetchError>> {
        Box::pin(async move {
            use futures_util::StreamExt;
            let client = reqwest::Client::builder()
                .timeout(request.timeout)
                .connect_timeout(Duration::from_secs(5))
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .https_only(true)
                .user_agent("ScreentraCast-AddonHost/1")
                .resolve(request.host, SocketAddr::new(request.ip, request.port))
                .build()
                .map_err(|_| FetchError::Connect)?;
            let mut builder = match request.post_json {
                Some(body) => client
                    .post(request.url)
                    .header("Content-Type", "application/json")
                    .body(body.to_string()),
                None => client.get(request.url),
            }
            .header("Accept-Encoding", "identity");
            for (name, value) in request.headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            let response = builder.send().await.map_err(|e| if e.is_timeout() { FetchError::Timeout } else { FetchError::Connect })?;
            let status = response.status().as_u16();
            let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
            let location = header("location");
            let content_type = header("content-type");
            if response.content_length().is_some_and(|n| n > request.max_bytes as u64) {
                return Err(FetchError::TooLarge);
            }
            let mut body = Vec::new();
            let mut stream = response.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| if e.is_timeout() { FetchError::Timeout } else { FetchError::Connect })?;
                if body.len().saturating_add(chunk.len()) > request.max_bytes {
                    return Err(FetchError::TooLarge);
                }
                body.extend_from_slice(&chunk);
            }
            Ok(RawResponse { status, location, content_type, body })
        })
    }
}

/// What the gateway asks the fetcher to do.  `url` is the fully rendered first-hop
/// URL (secret query value included); `headers` apply to the first hop only.
pub struct FetchPlan {
    pub url: String,
    pub host: String,
    pub port: u16,
    pub headers: Vec<(String, String)>,
    pub max_bytes: usize,
    pub content_types: Vec<String>,
    pub redirects: Redirects,
    pub timeout: Duration,
    /// Phase 4: fixed JSON body for a POST channel (redirects are refused for POST at parse time).
    pub post_json: Option<String>,
}

#[derive(Debug)]
pub struct Fetched {
    pub body: Vec<u8>,
    pub content_type: String,
}

pub struct Fetcher {
    resolver: Arc<dyn Resolver>,
    transport: Arc<dyn Transport>,
}

impl Fetcher {
    pub fn new(resolver: Arc<dyn Resolver>, transport: Arc<dyn Transport>) -> Fetcher {
        Fetcher { resolver, transport }
    }

    pub fn system() -> Fetcher {
        Fetcher::new(Arc::new(SystemResolver), Arc::new(ReqwestTransport))
    }

    fn check_url(url: &url::Url, plan: &FetchPlan) -> Result<(), FetchError> {
        if url.scheme() != "https" {
            return Err(FetchError::Blocked("scheme"));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(FetchError::Blocked("credentials"));
        }
        if url.fragment().is_some() {
            return Err(FetchError::Blocked("fragment"));
        }
        // Only a DNS name, never an IP literal in any spelling (the url crate normalises
        // 2130706433 / 0x7f.1 to an IPv4 host, which `Host::Domain` excludes).
        match url.host() {
            Some(url::Host::Domain(host)) if host.eq_ignore_ascii_case(&plan.host) => {}
            Some(url::Host::Domain(_)) => return Err(FetchError::Blocked("host")),
            _ => return Err(FetchError::Blocked("host")),
        }
        if url.port_or_known_default() != Some(plan.port) {
            return Err(FetchError::Blocked("port"));
        }
        Ok(())
    }

    pub async fn fetch(&self, plan: &FetchPlan) -> Result<Fetched, FetchError> {
        match tokio::time::timeout(plan.timeout, self.fetch_inner(plan)).await {
            Ok(result) => result,
            Err(_) => Err(FetchError::Timeout),
        }
    }

    async fn fetch_inner(&self, plan: &FetchPlan) -> Result<Fetched, FetchError> {
        if plan.url.len() > 2048 || plan.url.chars().any(|c| c.is_control()) {
            return Err(FetchError::Blocked("url"));
        }
        let mut current = url::Url::parse(&plan.url).map_err(|_| FetchError::Blocked("url"))?;
        let mut hop = 0usize;
        loop {
            Self::check_url(&current, plan)?;
            let addrs = self.resolver.resolve(&plan.host, plan.port).await?;
            if addrs.is_empty() {
                return Err(FetchError::Dns);
            }
            // Reject the whole lookup if any address is non-public: a mixed answer is how rebinding starts.
            if addrs.iter().any(|ip| ip_disallowed(*ip)) {
                return Err(FetchError::Blocked("address"));
            }
            let no_headers: Vec<(String, String)> = Vec::new();
            let headers = if hop == 0 { &plan.headers } else { &no_headers };
            let request = PinnedRequest {
                url: current.as_str(),
                host: &plan.host,
                port: plan.port,
                ip: addrs[0],
                headers,
                max_bytes: plan.max_bytes,
                timeout: plan.timeout,
                post_json: if hop == 0 { plan.post_json.as_deref() } else { None },
            };
            let response = self.transport.get(&request).await?;
            match response.status {
                200..=299 => {
                    let content_type = response
                        .content_type
                        .as_deref()
                        .and_then(|v| v.split(';').next())
                        .map(|v| v.trim().to_ascii_lowercase())
                        .unwrap_or_default();
                    // `*/*` is only accepted by the manifest parser for provider-only raw channels.
                    let any = plan.content_types.len() == 1 && plan.content_types[0] == "*/*";
                    if !any && !plan.content_types.iter().any(|allowed| *allowed == content_type) {
                        return Err(FetchError::ContentType);
                    }
                    if response.body.len() > plan.max_bytes {
                        return Err(FetchError::TooLarge);
                    }
                    return Ok(Fetched { body: response.body, content_type });
                }
                301 | 302 | 303 | 307 | 308 => {
                    if plan.redirects == Redirects::None {
                        return Err(FetchError::Redirect("redirects are not allowed for this channel"));
                    }
                    hop += 1;
                    if hop > MAX_REDIRECTS {
                        return Err(FetchError::Redirect("too many redirects"));
                    }
                    let location = response.location.ok_or(FetchError::Redirect("missing location"))?;
                    if location.len() > 2048 || location.chars().any(|c| c.is_control()) {
                        return Err(FetchError::Redirect("bad location"));
                    }
                    current = current.join(&location).map_err(|_| FetchError::Redirect("bad location"))?;
                    // The loop head re-validates scheme/host/port against the plan and re-resolves.
                }
                other => return Err(FetchError::Status(other)),
            }
        }
    }
}
