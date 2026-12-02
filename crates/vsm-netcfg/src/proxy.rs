//! Port of `internal/netcfg/proxy.go` (piece 1).

use crate::{
    automatic::{has_userinfo, is_loopback, resolve_proxy},
    logging::round_trip,
};
use anyhow::{anyhow, bail, Context, Result};
use reqwest::{
    blocking::{Body, Client as HttpClient, ClientBuilder, RequestBuilder as HttpRequestBuilder},
    header::{self, HeaderMap, HeaderName, HeaderValue},
    redirect::Policy,
    Proxy, StatusCode,
};
use std::{
    env, fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use url::Url;

pub use reqwest::{
    blocking::{Request, Response},
    Method,
};

pub fn proxy_file() -> PathBuf {
    let root = env::var("VSM_HOME").unwrap_or_default();
    let root = root.trim();
    if !root.is_empty() {
        return PathBuf::from(root).join("proxy");
    }
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env::var_os(key)
        .filter(|value| !value.is_empty())
        .map_or_else(PathBuf::new, |home| {
            PathBuf::from(home).join(".vsm").join("proxy")
        })
}

pub fn proxy_setting() -> String {
    describe().0
}

pub fn describe() -> (String, String) {
    let setting = env::var("VSM_PROXY").unwrap_or_default();
    if !setting.trim().is_empty() {
        return (setting.trim().to_owned(), "环境变量 VSM_PROXY".to_owned());
    }
    let path = proxy_file();
    if let Ok(bytes) = fs::read(&path) {
        let setting = String::from_utf8_lossy(&bytes);
        if !setting.trim().is_empty() {
            return (
                setting.trim().to_owned(),
                format!("配置文件 {}", path.display()),
            );
        }
    }
    (String::new(), String::new())
}

pub fn system_proxy_env() -> String {
    [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .into_iter()
    .filter_map(|key| env::var(key).ok())
    .find_map(|value| (!value.trim().is_empty()).then(|| value.trim().to_owned()))
    .unwrap_or_default()
}

pub fn normalize(value: &str) -> Result<String> {
    let value = value.trim();
    match value.to_ascii_lowercase().as_str() {
        "" | "system" | "default" | "-" | "env" | "follow" => return Ok(String::new()),
        "off" | "none" | "direct" | "no" => return Ok("off".to_owned()),
        _ => {}
    }
    let raw = if value.contains("://") {
        value.to_owned()
    } else {
        format!("http://{value}")
    };
    let (scheme, rest) = raw.split_once("://").unwrap();
    let scheme = scheme.to_ascii_lowercase();
    let authority = rest.split(['/', '?', '#']).next().unwrap();
    let parsed = Url::parse(&raw);
    if authority.is_empty()
        || authority
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '\\')
        || parsed.as_ref().map_or(true, |url| url.host().is_none())
    {
        bail!("非法代理地址 {value:?}（示例 http://127.0.0.1:7890 或 socks5://127.0.0.1:1080）");
    }
    if !matches!(scheme.as_str(), "http" | "https" | "socks5" | "socks5h") {
        bail!("不支持的代理协议 {scheme:?}（支持 http/https/socks5/socks5h）");
    }
    let suffix = &rest[authority.len()..];
    let (path, fragment) = suffix.split_once('#').unwrap_or((suffix, ""));
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    if !query.is_empty() || !fragment.is_empty() || !matches!(path, "" | "/") {
        bail!("代理地址只能包含协议、主机、端口和可选认证信息");
    }
    Ok(format!(
        "{scheme}://{}",
        rest.strip_suffix('#').unwrap_or(rest)
    ))
}

pub fn validate_url(raw: &str) -> Result<()> {
    let url = resource_url(raw)?;
    validate_target(&url)
}

pub(crate) fn resource_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| anyhow!("invalid resource URL"))?;
    if let Some((_, rest)) = raw.split_once("://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap();
        if authority.is_empty()
            || authority.contains('@')
            || authority.contains('\\')
            || authority
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            bail!("invalid resource URL");
        }
        let raw_host = if authority.starts_with('[') {
            authority
                .split_once(']')
                .map_or(authority, |(host, _)| host)
        } else {
            authority.split(':').next().unwrap()
        };
        if url.scheme() == "http"
            && url.host_str().is_some_and(is_loopback)
            && !is_loopback(raw_host)
            && env::var("VSM_ALLOW_INSECURE_HTTP").as_deref() != Ok("1")
        {
            bail!("resource downloads require HTTPS (local loopback HTTP is allowed)");
        }
    } else {
        bail!("invalid resource URL");
    }
    Ok(url)
}

pub(crate) fn validate_target(url: &Url) -> Result<()> {
    let Some(host) = url.host_str() else {
        bail!("invalid resource URL")
    };
    if has_userinfo(url) {
        bail!("invalid resource URL");
    }
    if url.scheme() == "https"
        || (url.scheme() == "http"
            && (is_loopback(host) || env::var("VSM_ALLOW_INSECURE_HTTP").as_deref() == Ok("1")))
    {
        return Ok(());
    }
    bail!("resource downloads require HTTPS (local loopback HTTP is allowed)");
}

fn check_redirect(from: &Url, to: &Url, count: usize) -> Result<()> {
    if count >= 10 {
        bail!("too many redirects");
    }
    validate_target(to)?;
    if from.scheme() == "https" && to.scheme() != "https" {
        bail!("HTTPS downgrade redirect refused");
    }
    Ok(())
}

type Configure = fn(ClientBuilder) -> ClientBuilder;

struct Transport {
    direct: Option<HttpClient>,
    proxy: Option<(String, HttpClient)>,
}

#[derive(Clone)]
pub struct Client {
    timeout: Duration,
    idle_timeout: Option<Duration>,
    direct: bool,
    configure: Configure,
    transport: Arc<Mutex<Transport>>,
}

pub fn transport() -> Client {
    client(Duration::ZERO)
}

pub fn client(timeout: Duration) -> Client {
    Client::new(timeout, false, |builder| builder)
}

pub fn direct_client(timeout: Duration) -> Client {
    Client::new(timeout, true, |builder| builder)
}

impl Client {
    /// Applies a timeout to the blocking wait for headers and each body read,
    /// without imposing an overall request deadline.
    pub fn with_idle_timeout(self, timeout: Duration) -> Self {
        let mut client = Self::new(Duration::ZERO, self.direct, self.configure);
        client.idle_timeout = Some(timeout);
        client
    }

    pub(crate) fn new(timeout: Duration, direct: bool, configure: Configure) -> Self {
        Self {
            timeout,
            idle_timeout: None,
            direct,
            configure,
            transport: Arc::new(Mutex::new(Transport {
                direct: None,
                proxy: None,
            })),
        }
    }

    fn inner(&self, proxy: Option<&str>) -> Result<HttpClient> {
        let mut transport = self
            .transport
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(proxy) = proxy {
            if let Some((current, client)) = &transport.proxy {
                if current == proxy {
                    return Ok(client.clone());
                }
            }
        } else if let Some(direct) = &transport.direct {
            return Ok(direct.clone());
        }
        let mut builder = HttpClient::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(self.idle_timeout)
            .connect_timeout(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(90));
        if let Some(proxy) = proxy {
            let proxy = proxy
                .strip_prefix("socks5://")
                .map_or_else(|| proxy.to_owned(), |rest| format!("socks5h://{rest}"));
            builder = builder.proxy(Proxy::all(proxy)?);
        }
        let client = (self.configure)(builder).build()?;
        if let Some(proxy) = proxy {
            transport.proxy = Some((proxy.to_owned(), client.clone()));
        } else {
            transport.direct = Some(client.clone());
        }
        Ok(client)
    }

    pub fn close_idle_connections(&self) {
        let mut transport = self
            .transport
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *transport = Transport {
            direct: None,
            proxy: None,
        };
    }

    pub fn get(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.request(Method::GET, url)
    }

    pub fn head(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.request(Method::HEAD, url)
    }

    pub fn post(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.request(Method::POST, url)
    }

    pub fn request(&self, method: Method, url: impl AsRef<str>) -> RequestBuilder {
        let request =
            resource_url(url.as_ref()).and_then(|url| Ok(self.inner(None)?.request(method, url)));
        RequestBuilder {
            client: self.clone(),
            request,
        }
    }

    pub fn execute(&self, mut request: Request) -> Result<Response> {
        let timeout = request.timeout().copied().unwrap_or(self.timeout);
        let deadline = (!timeout.is_zero())
            .then(|| Instant::now().checked_add(timeout))
            .flatten();
        for redirects in 1..=10 {
            let target = request.url().clone();
            let replay = request.try_clone();
            let mut headers = request.headers().clone();
            let method = request.method().clone();
            let response = round_trip(
                &method,
                &target,
                || -> Result<Response> {
                    let proxy = if self.direct {
                        validate_target(&target)?;
                        None
                    } else {
                        resolve_proxy(&target, deadline)?.0
                    };
                    let client = self.inner(proxy.as_deref())?;
                    if let Some(deadline) = deadline {
                        let remaining = deadline
                            .checked_duration_since(Instant::now())
                            .filter(|value| !value.is_zero())
                            .context("request timed out")?;
                        *request.timeout_mut() = Some(remaining);
                    }
                    Ok(client.execute(request)?)
                },
                Response::status,
            )?;
            let status = response.status();
            let change_method = matches!(status.as_u16(), 301..=303);
            let preserve_method = matches!(
                status,
                StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT
            );
            let Some(location) = response
                .headers()
                .get(header::LOCATION)
                .filter(|value| !value.is_empty())
            else {
                return Ok(response);
            };
            if !change_method && (!preserve_method || replay.is_none()) {
                return Ok(response);
            }
            let location = location.to_str()?;
            let next = if location.contains("://") && Url::parse(location).is_ok() {
                resource_url(location)?
            } else {
                if let Some(raw) = location.strip_prefix("//") {
                    resource_url(&format!("{}://{raw}", target.scheme()))?
                } else {
                    target.join(location)?
                }
            };
            check_redirect(&target, &next, redirects)?;
            if !same_domain(&target, &next) {
                for name in [
                    header::AUTHORIZATION,
                    header::COOKIE,
                    header::PROXY_AUTHORIZATION,
                    header::HeaderName::from_static("cookie2"),
                    header::HeaderName::from_static("www-authenticate"),
                ] {
                    headers.remove(name);
                }
            }
            if target.host_str() != next.host_str()
                || target.port_or_known_default() != next.port_or_known_default()
            {
                headers.remove(header::HOST);
            }
            set_redirect_referer(&mut headers, &target, &next)?;
            request = if change_method {
                headers.remove(header::CONTENT_LENGTH);
                headers.remove(header::TRANSFER_ENCODING);
                Request::new(
                    if method == Method::HEAD {
                        Method::HEAD
                    } else {
                        Method::GET
                    },
                    next,
                )
            } else {
                let mut replay = replay.context("cannot replay request body")?;
                *replay.url_mut() = next;
                replay
            };
            *request.headers_mut() = headers;
        }
        Err(anyhow!("too many redirects"))
    }
}

fn set_redirect_referer(headers: &mut HeaderMap, from: &Url, to: &Url) -> Result<()> {
    if from.origin() == to.origin() {
        let mut referer = from.clone();
        referer.set_fragment(None);
        headers.insert(header::REFERER, HeaderValue::from_str(referer.as_str())?);
    } else {
        headers.remove(header::REFERER);
    }
    Ok(())
}

fn same_domain(from: &Url, to: &Url) -> bool {
    match (from.host_str(), to.host_str()) {
        (Some(from), Some(to)) => {
            from == to
                || to
                    .strip_suffix(from)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        }
        _ => false,
    }
}

pub struct RequestBuilder {
    client: Client,
    request: Result<HttpRequestBuilder>,
}

impl RequestBuilder {
    pub fn header<K, V>(mut self, key: K, value: V) -> Self
    where
        HeaderName: TryFrom<K>,
        <HeaderName as TryFrom<K>>::Error: std::fmt::Display,
        HeaderValue: TryFrom<V>,
        <HeaderValue as TryFrom<V>>::Error: std::fmt::Display,
    {
        self.request = self.request.and_then(|request| {
            let key = HeaderName::try_from(key).map_err(|error| anyhow!("{error}"))?;
            let value = HeaderValue::try_from(value).map_err(|error| anyhow!("{error}"))?;
            Ok(request.header::<HeaderName, HeaderValue>(key, value))
        });
        self
    }

    pub fn headers(mut self, headers: HeaderMap) -> Self {
        self.request = self.request.map(|request| request.headers(headers));
        self
    }

    pub fn body(mut self, body: impl Into<Body>) -> Self {
        self.request = self.request.map(|request| request.body(body));
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.request = self.request.map(|request| request.timeout(timeout));
        self
    }

    pub fn build(self) -> Result<Request> {
        Ok(self.request?.build()?)
    }

    pub fn send(self) -> Result<Response> {
        self.client.execute(self.request?.build()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{route_for_url, test_env::TestEnv};

    #[test]
    fn cross_origin_redirect_drops_referer() {
        let from =
            Url::parse("https://example.test/private/path?signature=private#fragment").unwrap();
        for to in [
            "https://different.test/payload",
            "https://downloads.example.test/payload",
            "https://example.test:8443/payload",
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::REFERER,
                HeaderValue::from_str(from.as_str()).unwrap(),
            );
            set_redirect_referer(&mut headers, &from, &Url::parse(to).unwrap()).unwrap();
            assert!(!headers.contains_key(header::REFERER), "{to}");
        }

        let mut headers = HeaderMap::new();
        let to = Url::parse("https://example.test:443/payload").unwrap();
        set_redirect_referer(&mut headers, &from, &to).unwrap();
        assert_eq!(
            headers[header::REFERER],
            "https://example.test/private/path?signature=private"
        );
    }

    #[test]
    fn normalize() {
        for (input, output) in [
            ("", ""),
            ("  ", ""),
            ("system", ""),
            ("default", ""),
            ("-", ""),
            ("env", ""),
            ("follow", ""),
            ("off", "off"),
            ("OFF", "off"),
            ("none", "off"),
            ("direct", "off"),
            ("127.0.0.1:7890", "http://127.0.0.1:7890"),
            ("http://127.0.0.1:7890", "http://127.0.0.1:7890"),
            ("socks5://127.0.0.1:1080", "socks5://127.0.0.1:1080"),
            ("https://127.0.0.1:8443", "https://127.0.0.1:8443"),
            ("socks5h://127.0.0.1:1080", "socks5h://127.0.0.1:1080"),
            ("http://user:pass@host:3128", "http://user:pass@host:3128"),
        ] {
            assert_eq!(super::normalize(input).unwrap(), output);
        }
        for input in ["ftp://host:21", "http://host/path", "http://", "://nohost"] {
            assert!(super::normalize(input).is_err(), "{input}");
        }
    }

    #[test]
    fn proxy_setting_env_wins() {
        let fixture = TestEnv::new();
        fs::write(fixture.home.path().join("proxy"), "http://file-proxy:1\n").unwrap();
        env::set_var("VSM_PROXY", "http://env-proxy:2");
        assert_eq!(proxy_setting(), "http://env-proxy:2");
    }

    #[test]
    fn proxy_setting_from_file() {
        let fixture = TestEnv::new();
        fs::write(
            fixture.home.path().join("proxy"),
            "socks5://127.0.0.1:1080\n",
        )
        .unwrap();
        assert_eq!(proxy_setting(), "socks5://127.0.0.1:1080");
    }

    #[test]
    fn proxy_for_request() {
        let fixture = TestEnv::new();
        let proxy = fixture.home.path().join("proxy");
        fs::write(&proxy, "http://127.0.0.1:7890\n").unwrap();
        let url = "https://example.com";
        assert_eq!(route_for_url(url).unwrap().proxy, "http://127.0.0.1:7890");
        fs::write(&proxy, "off\n").unwrap();
        assert_eq!(route_for_url(url).unwrap().source, "direct");
    }

    #[test]
    fn resource_url_policy() {
        let _env = TestEnv::new();
        for url in [
            "file:///etc/passwd",
            "http://example.com/tool.zip",
            "https://user:secret@example.com/file",
        ] {
            assert!(validate_url(url).is_err(), "{url}");
        }
        for url in [
            "https://example.com/tool.zip",
            "http://127.0.0.1/test",
            "http://[::1]/test",
        ] {
            validate_url(url).unwrap();
        }
        let from = Url::parse("https://example.com/file").unwrap();
        let to = Url::parse("http://127.0.0.1/file").unwrap();
        assert_eq!(
            check_redirect(&from, &to, 1).unwrap_err().to_string(),
            "HTTPS downgrade redirect refused"
        );
    }
}
