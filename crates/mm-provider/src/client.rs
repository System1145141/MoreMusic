//! HTTP plumbing for the Kugou endpoints: signed queries, retries, error mapping.

use std::io::Read;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use mm_core::account::{AuthMaterial, DeviceIdentity};
use mm_core::config::{Platform, ProviderSettings};
use mm_core::provider::ProviderError;
use serde_json::Value;

use crate::signing::{self, Param};

/// User agent the shipped client sends; some endpoints gate on it.
pub const USER_AGENT: &str = "Android15-1070-11083-46-0-DiscoveryDRADProtocol-wifi";
/// Referer required by the tracker CDNs.
pub const REFERER: &str = "https://www.kugou.com/";

/// Default API gateway (`gateway.kugou.com`).
pub const HOST_GATEWAY: &str = "https://gateway.kugou.com";
/// Search host (`complexsearch.kugou.com`).
pub const HOST_SEARCH: &str = "https://complexsearch.kugou.com";
/// Media metadata host (`mobilecdn.kugou.com`).
pub const HOST_MOBILE_CDN: &str = "https://mobilecdn.kugou.com";
/// Legacy API host (`wwwapi.kugou.com`).
pub const HOST_WWWAPI: &str = "https://wwwapi.kugou.com";
/// Public site host (`www.kugou.com`).
pub const HOST_WWW: &str = "https://www.kugou.com";
/// Lyrics host (`lyrics.kugou.com`).
pub const HOST_LYRICS: &str = "https://lyrics.kugou.com";
/// Lyric search/download host (`krcs.kugou.com`).
pub const HOST_KRCS: &str = "https://krcs.kugou.com";
/// OpenAPI host serving albums and charts (`openapi.kugou.com`).
pub const HOST_OPENAPI: &str = "https://openapi.kugou.com";
/// Device id of the reference client: the decimal big-integer form of md5(guid).
pub const DEFAULT_MID: &str = "308741372901437977228425563242293240765";

/// Device fingerprint reported in every request.
const DEVICE_DFID: &str = "-";

/// Which signature flavour an endpoint expects.
///
/// The 概念版 app signs with the lite android salt, the login web endpoints with
/// the web salt; both hash the same parameter list, only the salt differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignMode {
    /// Mobile signature (platform salt) over the parameters plus the JSON body.
    Android,
    /// Web signature over the parameters only; the body never takes part.
    Web,
}

/// A thin, reusable HTTP client for the Kugou endpoints.
///
/// The client owns the platform (which appid/clientver sign every request) and
/// the current login. Both live behind an Arc, so cloning a client shares the
/// session with the clone instead of forking it.
#[derive(Debug, Clone)]
pub struct KugouClient {
    #[cfg(test)]
    pub(crate) mock_response: Option<fn(&str, &str) -> Value>,
    agent: ureq::Agent,
    cfg: ProviderSettings,
    platform: Platform,
    device: DeviceIdentity,
    auth: Arc<RwLock<Option<AuthMaterial>>>,
}

impl KugouClient {
    /// Build a client honouring the configured timeout and proxy.
    pub fn new(cfg: &ProviderSettings) -> Self {
        let mut builder = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .user_agent(USER_AGENT)
            .timeout_global(Some(Duration::from_secs(cfg.timeout_secs.max(1))));
        if let Some(proxy) = cfg
            .proxy
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            match ureq::Proxy::new(proxy) {
                Ok(parsed) => builder = builder.proxy(Some(parsed)),
                // Do not log the proxy URL itself: it may embed user:password.
                Err(err) => tracing::warn!(%err, "ignoring invalid proxy"),
            }
        }
        Self {
            #[cfg(test)]
            mock_response: None,
            agent: builder.build().new_agent(),
            cfg: cfg.clone(),
            platform: cfg.platform,
            device: DeviceIdentity::default(),
            auth: Arc::new(RwLock::new(None)),
        }
    }

    /// The settings this client was built from.
    pub fn settings(&self) -> &ProviderSettings {
        &self.cfg
    }

    /// The platform whose appid/clientver sign this client's requests.
    pub fn platform(&self) -> Platform {
        self.platform
    }

    /// A copy of the stored login, if any.
    pub fn auth(&self) -> Option<AuthMaterial> {
        self.auth
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Replace or clear the login used for signing and for the Cookie header.
    pub fn set_auth(&self, auth: Option<AuthMaterial>) {
        *self
            .auth
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = auth;
    }

    /// Builder-style form of set_auth.
    pub fn with_auth(self, auth: AuthMaterial) -> Self {
        self.set_auth(Some(auth));
        self
    }

    /// The device identity requests are stamped with: the login's device when
    /// signed in, otherwise the identity this client was built with.
    pub fn device(&self) -> DeviceIdentity {
        self.auth()
            .map(|auth| auth.device)
            .unwrap_or_else(|| self.device.clone())
    }

    /// Builder-style device identity, used before a login exists (e.g. sending a
    /// login code, which must carry the real MID).
    pub fn with_device(mut self, device: DeviceIdentity) -> Self {
        self.device = device;
        self
    }

    /// The Cookie header: the session cookies when signed in, else the configured
    /// cookie string.
    pub fn cookie(&self) -> Option<String> {
        if let Some(auth) = self.auth() {
            let header = auth.cookie_header();
            if !header.is_empty() {
                return Some(header);
            }
        }
        self.cfg
            .cookie
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_string)
    }

    /// Base parameters with an explicit clienttime, so tests stay deterministic.
    ///
    /// The platform decides appid/clientver, and a stored login contributes its
    /// device identity plus token/userid so every endpoint sees the session.
    pub fn base_params_at(&self, now: i64) -> Vec<(String, String)> {
        let auth = self.auth();
        let device = Some(self.device());
        let mid = device
            .as_ref()
            .map(|device| device.mid.as_str())
            .filter(|mid| !mid.is_empty())
            .unwrap_or(DEFAULT_MID)
            .to_string();
        let dfid = device
            .as_ref()
            .map(|device| device.dfid.as_str())
            .filter(|dfid| !dfid.is_empty())
            .unwrap_or(DEVICE_DFID)
            .to_string();
        let mut params = vec![
            ("dfid".to_string(), dfid.clone()),
            ("mid".to_string(), mid),
            ("uuid".to_string(), dfid),
            ("appid".to_string(), self.platform.appid().to_string()),
            (
                "clientver".to_string(),
                self.platform.clientver().to_string(),
            ),
            ("clienttime".to_string(), now.to_string()),
        ];
        if let Some(auth) = auth {
            params.push(("token".to_string(), auth.token));
            if auth.userid != 0 {
                params.push(("userid".to_string(), auth.userid.to_string()));
            }
        }
        params
    }

    /// Base parameters stamped with the current time.
    pub fn base_params(&self) -> Vec<(String, String)> {
        self.base_params_at(now_secs())
    }

    /// Sign the extra parameters together with the base ones and percent-encode them.
    pub fn signed_query_at(&self, extra: &[(&str, &str)], data: &[u8], now: i64) -> String {
        self.signed_query_at_with(SignMode::Android, extra, data, now)
    }

    /// Sign with an explicit flavour: the platform android salt or the web salt.
    ///
    /// Extra parameters override the base ones (and a login token), exactly like
    /// Object.assign in the reference client.
    pub fn signed_query_at_with(
        &self,
        sign: SignMode,
        extra: &[(&str, &str)],
        data: &[u8],
        now: i64,
    ) -> String {
        let mut params = self.base_params_at(now);
        for (key, value) in extra {
            params.retain(|(k, _)| k != key);
            params.push(((*key).to_string(), (*value).to_string()));
        }
        let pairs: Vec<Param<'_>> = params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let signature = match sign {
            SignMode::Android => {
                // One source of truth: the salt lives on `Platform` so the
                // config table and the signer can never disagree.
                let salt = self.platform.android_salt();
                signing::signature_android_with_salt(&pairs, data, salt)
            }
            SignMode::Web => signing::signature_web(&pairs, data),
        };
        params.push(("signature".to_string(), signature));
        encode_pairs(&params)
    }

    /// signed_query_at with the current time.
    pub fn signed_query(&self, extra: &[(&str, &str)], data: &[u8]) -> String {
        self.signed_query_at(extra, data, now_secs())
    }

    /// Append a signed query to a URL, choosing ? or & automatically.
    pub fn signed_url(&self, url: &str, extra: &[(&str, &str)], data: &[u8]) -> String {
        self.signed_url_with(SignMode::Android, url, extra, data, now_secs())
    }

    /// Append a web-signed GET query to a URL (the login endpoints use this).
    pub fn signed_url_web(&self, url: &str, params: &[(&str, &str)]) -> String {
        self.signed_url_web_at(url, params, now_secs())
    }

    /// signed_url_web with an explicit clienttime, so tests stay deterministic.
    pub fn signed_url_web_at(&self, url: &str, params: &[(&str, &str)], now: i64) -> String {
        self.signed_url_with(SignMode::Web, url, params, b"", now)
    }

    fn signed_url_with(
        &self,
        sign: SignMode,
        url: &str,
        extra: &[(&str, &str)],
        data: &[u8],
        now: i64,
    ) -> String {
        let sep = if url.contains('?') { '&' } else { '?' };
        let query = self.signed_query_at_with(sign, extra, data, now);
        format!("{url}{sep}{query}")
    }

    /// GET a URL and return the decoded body.
    pub fn get_text(&self, url: &str, router: Option<&str>) -> Result<String, ProviderError> {
        self.get_text_with(url, router, &[])
    }

    /// GET a URL with extra headers and return the decoded body.
    pub fn get_text_with(
        &self,
        url: &str,
        router: Option<&str>,
        headers: &[(&str, &str)],
    ) -> Result<String, ProviderError> {
        let (status, body) = self.request(url, router, None, headers)?;
        if (200..300).contains(&status) {
            Ok(body)
        } else {
            Err(map_http_status(status, &body))
        }
    }

    /// GET a URL and parse the body as JSON.
    pub fn get_json(&self, url: &str, router: Option<&str>) -> Result<Value, ProviderError> {
        parse_json(&self.get_text(url, router)?)
    }

    /// GET a binary URL (cover images) and return the raw bytes.
    pub fn get_bytes(&self, url: &str) -> Result<Vec<u8>, ProviderError> {
        let mut response = self
            .agent
            .get(url)
            .header("Referer", REFERER)
            .call()
            .map_err(|e| map_transport(&e))?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(map_http_status(status, ""));
        }
        // A cover is a small image; refuse an endless body instead of buffering it.
        const MAX_BYTES: u64 = 8 * 1024 * 1024;
        let mut bytes = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| ProviderError::Network(format!("读取响应失败: {e}")))?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(ProviderError::Network("封面图片过大".to_string()));
        }
        Ok(bytes)
    }

    /// GET a URL with extra headers and parse the body as JSON.
    pub fn get_json_with(
        &self,
        url: &str,
        router: Option<&str>,
        headers: &[(&str, &str)],
    ) -> Result<Value, ProviderError> {
        parse_json(&self.get_text_with(url, router, headers)?)
    }

    /// POST raw binary bytes (e.g. the AES ciphertext of a cloud-list request)
    /// and return the raw response bytes without UTF-8 loss.
    pub fn post_raw_bytes(
        &self,
        url: &str,
        body: &[u8],
        content_type: &str,
    ) -> Result<Vec<u8>, ProviderError> {
        self.post_raw_bytes_with(url, body, content_type, &[])
    }

    /// [`post_raw_bytes`] with extra request headers (cloud list needs the
    /// device and `kg-*` headers the upstream mcloudservice client sends).
    pub fn post_raw_bytes_with(
        &self,
        url: &str,
        body: &[u8],
        content_type: &str,
        headers: &[(&str, &str)],
    ) -> Result<Vec<u8>, ProviderError> {
        let mut req = self.agent.post(url).header("Referer", REFERER);
        req = req.header("Content-Type", content_type);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        if let Some(cookie) = self.cookie() {
            req = req.header("Cookie", cookie.as_str());
        }
        let mut response = req.send(body).map_err(|e| map_transport(&e))?;
        let status = response.status().as_u16();
        let mut buf = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(16 * 1024 * 1024 + 1)
            .read_to_end(&mut buf)
            .map_err(|e| ProviderError::Network(format!("读取响应失败: {e}")))?;
        if !(200..300).contains(&status) {
            return Err(map_http_status(
                status,
                &String::from_utf8_lossy(&buf[..buf.len().min(512)]),
            ));
        }
        Ok(buf)
    }

    /// POST a JSON body to an already signed URL.
    pub fn post_json(
        &self,
        url: &str,
        router: Option<&str>,
        body: &Value,
    ) -> Result<Value, ProviderError> {
        let text = serde_json::to_string(body)
            .map_err(|e| ProviderError::Decode(format!("请求序列化失败: {e}")))?;
        self.post_json_body(url, router, &text)
    }

    /// POST an already serialized JSON body.
    ///
    /// Callers that sign the request body must serialize once and send the very
    /// same bytes, otherwise the server recomputes a different signature.
    pub fn post_json_body(
        &self,
        url: &str,
        router: Option<&str>,
        body: &str,
    ) -> Result<Value, ProviderError> {
        self.post_json_body_with(url, router, body, &[])
    }

    /// POST an already serialized JSON body with extra headers.
    pub fn post_json_body_with(
        &self,
        url: &str,
        router: Option<&str>,
        body: &str,
        headers: &[(&str, &str)],
    ) -> Result<Value, ProviderError> {
        let (status, resp) = self.request(url, router, Some(body), headers)?;
        if !(200..300).contains(&status) {
            return Err(map_http_status(status, &resp));
        }
        parse_json(&resp)
    }

    /// POST a JSON body to an endpoint that expects a signed URL.
    ///
    /// The body is serialized once, signed byte-for-byte and sent unchanged,
    /// which is what the login endpoints verify.
    pub fn post_json_signed(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        sign: SignMode,
        body: &Value,
    ) -> Result<Value, ProviderError> {
        self.post_json_signed_at(url, headers, sign, body, now_secs())
    }

    /// post_json_signed with extra query parameters (for example appid).
    pub fn post_json_signed_with(
        &self,
        url: &str,
        extra: &[(&str, &str)],
        headers: &[(&str, &str)],
        sign: SignMode,
        body: &Value,
    ) -> Result<Value, ProviderError> {
        self.post_json_signed_with_at(url, extra, headers, sign, body, now_secs())
    }

    /// post_json_signed with an explicit clienttime.
    pub fn post_json_signed_at(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        sign: SignMode,
        body: &Value,
        now: i64,
    ) -> Result<Value, ProviderError> {
        self.post_json_signed_with_at(url, &[], headers, sign, body, now)
    }

    /// post_json_signed_with with an explicit clienttime.
    pub fn post_json_signed_with_at(
        &self,
        url: &str,
        extra: &[(&str, &str)],
        headers: &[(&str, &str)],
        sign: SignMode,
        body: &Value,
        now: i64,
    ) -> Result<Value, ProviderError> {
        let text = serde_json::to_string(body)
            .map_err(|e| ProviderError::Decode(format!("请求序列化失败: {e}")))?;
        let signed = self.signed_url_with(sign, url, extra, text.as_bytes(), now);
        let (status, resp) = self.request(&signed, None, Some(&text), headers)?;
        if !(200..300).contains(&status) {
            return Err(map_http_status(status, &resp));
        }
        parse_json(&resp)
    }

    /// One request with a single retry on 5xx or a transport error.
    fn request(
        &self,
        url: &str,
        router: Option<&str>,
        body: Option<&str>,
        headers: &[(&str, &str)],
    ) -> Result<(u16, String), ProviderError> {
        #[cfg(test)]
        if let Some(mock) = self.mock_response {
            return Ok((200, mock(url, body.unwrap_or_default()).to_string()));
        }
        let mut last: Option<ProviderError> = None;
        for attempt in 0..2 {
            match self.request_once(url, router, body, headers) {
                Ok((status, text)) => {
                    if status >= 500 && attempt == 0 {
                        last = Some(map_http_status(status, &text));
                        std::thread::sleep(RETRY_DELAY);
                        continue;
                    }
                    return Ok((status, text));
                }
                Err(err) => {
                    let transient = is_transient(&err);
                    last = Some(err);
                    if transient && attempt == 0 {
                        std::thread::sleep(RETRY_DELAY);
                        continue;
                    }
                    break;
                }
            }
        }
        Err(last.unwrap_or_else(|| ProviderError::Network("请求失败".to_string())))
    }

    fn request_once(
        &self,
        url: &str,
        router: Option<&str>,
        body: Option<&str>,
        headers: &[(&str, &str)],
    ) -> Result<(u16, String), ProviderError> {
        let resp = match body {
            Some(body) => {
                let mut req = self.agent.post(url).header("Referer", REFERER);
                if let Some(router) = router {
                    req = req.header("x-router", router);
                }
                for (name, value) in headers {
                    req = req.header(*name, *value);
                }
                if let Some(cookie) = self.cookie() {
                    req = req.header("Cookie", cookie.as_str());
                }
                req.header("Content-Type", "application/json")
                    .send(body)
                    .map_err(|e| map_transport(&e))?
            }
            None => {
                let mut req = self.agent.get(url).header("Referer", REFERER);
                if let Some(router) = router {
                    req = req.header("x-router", router);
                }
                for (name, value) in headers {
                    req = req.header(*name, *value);
                }
                if let Some(cookie) = self.cookie() {
                    req = req.header("Cookie", cookie.as_str());
                }
                req.call().map_err(|e| map_transport(&e))?
            }
        };
        let status = resp.status().as_u16();
        let mut resp = resp;
        let text = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| ProviderError::Network(format!("读取响应失败: {e}")))?;
        Ok((status, text))
    }
}

const RETRY_DELAY: Duration = Duration::from_millis(200);

/// Maximum body size buffered by [`raw_http_request`] (16 MiB).
const MAX_RAW_BODY_BYTES: u64 = 16 * 1024 * 1024;

/// Response of an external (non-Kugou) HTTP call.
#[derive(Debug, Clone)]
pub struct RawHttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// All response headers as `(lowercase_name, value)` pairs, in wire order.
    pub headers: Vec<(String, String)>,
    /// Raw response body bytes.
    pub body: Vec<u8>,
}

impl RawHttpResponse {
    /// First value of a header (case-insensitive name).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// All values of a header (for repeated `Set-Cookie` headers).
    pub fn header_values<'a>(&'a self, name: &str) -> Vec<&'a str> {
        self.headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
            .collect()
    }

    /// All `Set-Cookie` header values.
    pub fn set_cookies(&self) -> Vec<String> {
        self.header_values("set-cookie")
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    /// Body decoded as UTF-8 (lossy for non-text payloads).
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Build a dedicated ureq agent for external OAuth endpoints.
///
/// Unlike [`KugouClient`]'s agent, this sets no Kugou `User-Agent` and honours
/// `max_redirects` (0 for manual redirect chains) and the configured proxy.
pub fn external_agent(
    cfg: &ProviderSettings,
    timeout: Duration,
    max_redirects: u32,
) -> ureq::Agent {
    let mut builder = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(max_redirects)
        .timeout_global(Some(timeout));
    if let Some(proxy) = cfg
        .proxy
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        match ureq::Proxy::new(proxy) {
            Ok(parsed) => builder = builder.proxy(Some(parsed)),
            Err(err) => tracing::warn!(%err, "ignoring invalid proxy"),
        }
    }
    builder.build().new_agent()
}

/// Run one raw GET (when `body` is `None`) or POST (when `Some`) with only the
/// caller-supplied headers. Kugou cookies and Referer are never injected.
pub fn raw_http_request(
    agent: &ureq::Agent,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Result<RawHttpResponse, ProviderError> {
    let mut response = match body {
        Some(bytes) => {
            let mut req = agent.post(url);
            for (name, value) in headers {
                req = req.header(*name, *value);
            }
            req.send(bytes).map_err(|e| map_transport(&e))?
        }
        None => {
            let mut req = agent.get(url);
            for (name, value) in headers {
                req = req.header(*name, *value);
            }
            req.call().map_err(|e| map_transport(&e))?
        }
    };
    let status = response.status().as_u16();
    let mut pairs = Vec::with_capacity(response.headers().len());
    for (name, value) in response.headers() {
        if let Ok(text) = value.to_str() {
            pairs.push((name.as_str().to_ascii_lowercase(), text.to_string()));
        }
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_RAW_BODY_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| ProviderError::Network(format!("读取响应失败: {e}")))?;
    if bytes.len() as u64 > MAX_RAW_BODY_BYTES {
        return Err(ProviderError::Network("响应内容过大".to_string()));
    }
    Ok(RawHttpResponse {
        status,
        headers: pairs,
        body: bytes,
    })
}

/// Seconds since the Unix epoch.
pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Percent-encode k=v pairs the way URLSearchParams would.
pub fn encode_pairs(params: &[(String, String)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in params {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

/// Parse a JSON body, mapping serde failures to ProviderError::Decode.
pub fn parse_json(text: &str) -> Result<Value, ProviderError> {
    serde_json::from_str(text).map_err(|e| ProviderError::Decode(format!("解析响应失败: {e}")))
}

/// Only timeouts and connection failures are worth a second attempt.
pub fn is_transient(err: &ProviderError) -> bool {
    matches!(err, ProviderError::Network(msg) if msg.starts_with("请求超时") || msg.contains("timed out") || msg.contains("连接失败"))
}

fn map_transport(err: &ureq::Error) -> ProviderError {
    match err {
        ureq::Error::Timeout(_) => ProviderError::Network("请求超时".to_string()),
        ureq::Error::Io(io) => ProviderError::Network(format!("连接失败: {io}")),
        ureq::Error::HostNotFound => ProviderError::Network("域名解析失败".to_string()),
        ureq::Error::StatusCode(code) => ProviderError::Api {
            code: i64::from(*code),
            message: "HTTP 错误".to_string(),
        },
        other => ProviderError::Network(other.to_string()),
    }
}

/// Map a non-2xx response onto an error, keeping the server text as evidence.
pub fn map_http_status(status: u16, body: &str) -> ProviderError {
    if status == 429 {
        return ProviderError::RateLimited;
    }
    if status == 401 || status == 403 {
        return ProviderError::Auth(format!("HTTP {status}"));
    }
    if let Ok(value) = serde_json::from_str::<Value>(body)
        && let Some(err) = map_api_error(&value)
    {
        return err;
    }
    ProviderError::Api {
        code: i64::from(status),
        message: body.chars().take(200).collect(),
    }
}

/// Inspect a Kugou envelope and turn its failure markers into an error.
///
/// Success is status 1 (or 200 for the lyric service); failures keep the server
/// errcode and msg verbatim so the UI can show the original wording.
pub fn map_api_error(value: &Value) -> Option<ProviderError> {
    if let Some(code) = integer_field(value, &["error_code", "errcode"])
        && code != 0
    {
        let msg = string_field(value, &["error", "errmsg", "msg", "message"])
            .unwrap_or_else(|| "未知错误".to_string());
        return Some(ProviderError::Api { code, message: msg });
    }
    match integer_field(value, &["status"]) {
        Some(1) | Some(200) => None,
        Some(code) => {
            let msg = string_field(value, &["errmsg", "msg", "message", "error"])
                .unwrap_or_else(|| "接口返回失败".to_string());
            Some(ProviderError::Api { code, message: msg })
        }
        None => None,
    }
}

/// Validate the business status of a write acknowledgement (like / FM
/// feedback).
///
/// Unlike read endpoints, write endpoints can answer HTTP 200 with a failure
/// marker such as `status: 0`, a non-zero `error_code`/`errcode`, a non-empty
/// `error` text (even alongside `status: 1`), or no success marker at all.
/// Any of those becomes an error so callers roll back their optimistic state
/// instead of reporting a false success.
pub fn write_ack_error(value: &Value) -> Option<ProviderError> {
    if let Some(err) = map_api_error(value) {
        return Some(err);
    }
    if !value.is_object() {
        return Some(ProviderError::Decode("写操作响应格式无效".to_string()));
    }
    let status = integer_field(value, &["status"]);
    let code = integer_field(value, &["error_code", "errcode"]);
    let success_marker = matches!(status, Some(1) | Some(200)) || matches!(code, Some(0));
    if success_marker {
        // Some endpoints answer status 1 with a non-empty `error` text on a
        // business rejection; never treat that as success.
        if let Some(message) = string_field(value, &["error"]) {
            return Some(ProviderError::Api {
                code: code.or(status).unwrap_or(-1),
                message,
            });
        }
        return None;
    }
    let message = string_field(value, &["error", "errmsg", "message", "msg"])
        .unwrap_or_else(|| "接口返回失败".to_string());
    Some(ProviderError::Api {
        code: code.or(status).unwrap_or(-1),
        message,
    })
}

fn integer_field(value: &Value, keys: &[&str]) -> Option<i64> {
    let obj = value.as_object()?;
    for key in keys {
        match obj.get(*key) {
            Some(Value::Number(n)) => {
                if let Some(i) = n.as_i64() {
                    return Some(i);
                }
                if let Some(f) = n.as_f64() {
                    return Some(f as i64);
                }
            }
            Some(Value::String(s)) => {
                if let Ok(i) = s.trim().parse::<i64>() {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn string_field(value: &Value, keys: &[&str]) -> Option<String> {
    let obj = value.as_object()?;
    for key in keys {
        match obj.get(*key) {
            Some(Value::String(s)) if !s.is_empty() => return Some(s.clone()),
            Some(Value::Number(n)) => return Some(n.to_string()),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_http_request_preserves_custom_headers_and_manual_redirects() {
        use std::io::Write as _;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 4096];
            let read = std::io::Read::read(&mut stream, &mut buf).expect("read req");
            let req = String::from_utf8_lossy(&buf[..read]).into_owned();
            let lower = req.to_ascii_lowercase();
            assert!(lower.contains("user-agent: customua/1.0"), "{req}");
            assert!(
                lower.contains("referer: https://xui.ptlogin2.qq.com/"),
                "{req}"
            );
            assert!(lower.contains("cookie: pt_login_sig=sig"), "{req}");
            assert!(!lower.contains("kugou"), "kugou header leaked: {req}");
            let head = "HTTP/1.1 302 Found\r\nLocation: auth://tauth.qq.com/?access_token=abc\r\nSet-Cookie: a=1; Path=/\r\nSet-Cookie: qrsig=xyz; Path=/\r\nContent-Length: 4\r\nConnection: close\r\n\r\nPNG!";
            stream.write_all(head.as_bytes()).expect("write head");
        });

        let agent = external_agent(&ProviderSettings::default(), Duration::from_secs(5), 0);
        let url = format!("http://{addr}/qr");
        let resp = raw_http_request(
            &agent,
            &url,
            &[
                ("User-Agent", "CustomUA/1.0"),
                ("Referer", "https://xui.ptlogin2.qq.com/"),
                ("Cookie", "pt_login_sig=sig"),
            ],
            None,
        )
        .expect("request");
        server.join().expect("server thread");

        assert_eq!(resp.status, 302);
        assert_eq!(
            resp.header("location"),
            Some("auth://tauth.qq.com/?access_token=abc")
        );
        assert_eq!(resp.header_values("Set-Cookie").len(), 2);
        assert_eq!(resp.body, b"PNG!");
    }

    #[test]
    fn post_raw_bytes_with_sends_extra_headers_and_preserves_binary_body() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut header_end = None;
            loop {
                let n = stream.read(&mut tmp).expect("read req");
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if header_end.is_none() {
                    header_end = buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4);
                }
                if let Some(end) = header_end
                    && buf.len() >= end + 4
                {
                    break;
                }
            }
            let end = header_end.expect("request headers");
            let req = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
            assert!(
                req.contains("content-type: application/x-www-form-urlencoded"),
                "{req}"
            );
            assert!(req.contains("dfid: -"), "{req}");
            assert!(req.contains("kg-rc: 1"), "{req}");
            assert!(
                req.contains("kg-rf: b9eda08a64250deffbcaddee00f8f25f"),
                "{req}"
            );
            assert!(req.contains("mid: m123"), "{req}");
            assert!(req.contains("content-length: 4"), "{req}");
            assert_eq!(&buf[end..], &[0xde, 0xad, 0xbe, 0xef]);
            let body = [0x00u8, 0xff, 0x10, 0x20];
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).expect("head");
            stream.write_all(&body).expect("body");
        });

        let client = KugouClient::new(&ProviderSettings::default());
        let resp = client
            .post_raw_bytes_with(
                &format!("http://{addr}/v1/get_list"),
                &[0xde, 0xad, 0xbe, 0xef],
                "application/x-www-form-urlencoded",
                &[
                    ("dfid", "-"),
                    ("mid", "m123"),
                    ("kg-rc", "1"),
                    ("kg-rf", "B9EDA08A64250DEFFBCADDEE00F8F25F"),
                ],
            )
            .expect("raw response");
        server.join().expect("server thread");
        assert_eq!(resp, vec![0x00, 0xff, 0x10, 0x20]);
    }

    #[test]
    fn api_error_reads_errcode_and_msg_verbatim() {
        let value: Value =
            serde_json::from_str(r#"{"errcode":20028,"msg":"本次请求需要验证"}"#).expect("json");
        match map_api_error(&value) {
            Some(ProviderError::Api { code, message }) => {
                assert_eq!(code, 20028);
                assert_eq!(message, "本次请求需要验证");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn api_error_accepts_success_envelopes() {
        let value = serde_json::from_str::<Value>(r#"{"status":1,"error_code":0}"#).expect("json");
        assert!(map_api_error(&value).is_none());
        let lyric =
            serde_json::from_str::<Value>(r#"{"status":200,"candidates":[]}"#).expect("json");
        assert!(map_api_error(&lyric).is_none());
    }

    #[test]
    fn api_error_maps_status_failure() {
        let value =
            serde_json::from_str::<Value>(r#"{"status":0,"errmsg":"参数错误"}"#).expect("json");
        match map_api_error(&value) {
            Some(ProviderError::Api { code, message }) => {
                assert_eq!(code, 0);
                assert_eq!(message, "参数错误");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn write_ack_error_accepts_success_and_rejects_failure_shapes() {
        let ok: Value = serde_json::from_str(r#"{"status":1,"error_code":0,"data":{}}"#).unwrap();
        assert!(write_ack_error(&ok).is_none());
        let ok_no_status: Value = serde_json::from_str(r#"{"error_code":0,"error":""}"#).unwrap();
        assert!(write_ack_error(&ok_no_status).is_none());

        let status_fail: Value =
            serde_json::from_str(r#"{"status":0,"error_code":20010,"error":"歌单不存在"}"#)
                .unwrap();
        match write_ack_error(&status_fail) {
            Some(ProviderError::Api { code, message }) => {
                assert_eq!(code, 20010);
                assert_eq!(message, "歌单不存在");
            }
            other => panic!("unexpected: {other:?}"),
        }

        let status_one_error: Value =
            serde_json::from_str(r#"{"status":1,"error":"反馈过于频繁"}"#).unwrap();
        match write_ack_error(&status_one_error) {
            Some(ProviderError::Api { message, .. }) => {
                assert!(message.contains("反馈过于频繁"), "{message}");
            }
            other => panic!("unexpected: {other:?}"),
        }

        for raw in [
            r#"{}"#,
            r#"{"errmsg":"未登录"}"#,
            r#"{"error":"token 已过期"}"#,
            r#""ok""#,
        ] {
            let value: Value = serde_json::from_str(raw).unwrap();
            assert!(write_ack_error(&value).is_some(), "{raw} must be rejected");
        }
    }

    #[test]
    fn http_status_maps_to_typed_errors() {
        assert!(matches!(
            map_http_status(429, ""),
            ProviderError::RateLimited
        ));
        assert!(matches!(map_http_status(403, ""), ProviderError::Auth(_)));
        assert!(matches!(
            map_http_status(500, "boom"),
            ProviderError::Api { code: 500, .. }
        ));
    }

    #[test]
    fn signed_query_is_percent_encoded_and_sorted_by_signature_rules() {
        let cfg = ProviderSettings::default();
        let client = KugouClient::new(&cfg);
        let query =
            client.signed_query_at(&[("keyword", "周杰伦"), ("page", "1")], b"", 1_700_000_000);
        assert!(query.contains("signature="));
        assert!(query.contains("clienttime=1700000000"));
        assert!(query.contains("keyword=%E5%91%A8%E6%9D%B0%E4%BC%A6"));
        assert_eq!(query.matches("signature=").count(), 1);
    }

    #[test]
    fn signed_url_picks_separator() {
        let client = KugouClient::new(&ProviderSettings::default());
        let plain = client.signed_url("https://example.test/a", &[], b"");
        assert!(plain.starts_with("https://example.test/a?"));
        let nested = client.signed_url("https://example.test/a?x=1", &[], b"");
        assert!(nested.starts_with("https://example.test/a?x=1&"));
    }

    #[test]
    fn base_params_follow_the_platform() {
        let lite = KugouClient::new(&ProviderSettings::default());
        let params = lite.base_params_at(1_700_000_000);
        assert_eq!(param(&params, "appid"), Some("3116"));
        assert_eq!(param(&params, "clientver"), Some("11440"));

        let standard_cfg = ProviderSettings {
            platform: Platform::Standard,
            ..ProviderSettings::default()
        };
        let standard = KugouClient::new(&standard_cfg);
        let params = standard.base_params_at(1_700_000_000);
        assert_eq!(param(&params, "appid"), Some("1005"));
        assert_eq!(param(&params, "clientver"), Some("20489"));
    }

    #[test]
    fn auth_injects_token_userid_device_and_cookie() {
        let client = KugouClient::new(&ProviderSettings::default());
        assert!(client.cookie().is_none());
        assert!(param(&client.base_params_at(1_700_000_000), "token").is_none());

        let device = DeviceIdentity {
            mid: "99001122".to_string(),
            ..DeviceIdentity::default()
        };
        let auth = AuthMaterial::new(Platform::Lite, 42, "tok-abc", device);
        let client = client.with_auth(auth.clone());

        let params = client.base_params_at(1_700_000_000);
        assert_eq!(param(&params, "token"), Some("tok-abc"));
        assert_eq!(param(&params, "userid"), Some("42"));
        assert_eq!(param(&params, "mid"), Some("99001122"));
        assert_eq!(
            client.cookie().as_deref(),
            Some(auth.cookie_header().as_str())
        );
        assert!(
            client
                .signed_query_at(&[], b"", 1_700_000_000)
                .contains("token=tok-abc")
        );

        client.set_auth(None);
        assert!(client.auth().is_none());
        assert!(param(&client.base_params_at(1_700_000_000), "token").is_none());
    }

    #[test]
    fn configured_cookie_is_the_fallback() {
        let cfg = ProviderSettings {
            cookie: Some("  token=manual; userid=7  ".to_string()),
            ..ProviderSettings::default()
        };
        let client = KugouClient::new(&cfg);
        assert_eq!(client.cookie().as_deref(), Some("token=manual; userid=7"));
    }

    #[test]
    fn extra_params_override_the_login_token() {
        let client = KugouClient::new(&ProviderSettings::default());
        let device = DeviceIdentity::default();
        let auth = AuthMaterial::new(Platform::Lite, 42, "stored", device);
        let client = client.with_auth(auth);
        let query = client.signed_query_at(&[("token", "caller")], b"", 1_700_000_000);
        assert!(query.contains("token=caller"));
        assert!(!query.contains("token=stored"));
        assert_eq!(query.matches("token=").count(), 1);
    }

    #[test]
    fn web_and_android_signatures_differ() {
        let client = KugouClient::new(&ProviderSettings::default());
        let params = [("plat", "4")];
        let web = client.signed_url_web_at("https://login.test/q", &params, 1_700_000_000);
        let android = client.signed_url("https://login.test/q", &params, b"");
        assert!(web.starts_with("https://login.test/q?"));
        let web_sign = signature_of(&web);
        let android_sign = signature_of(&android);
        assert_eq!(web_sign.len(), 32);
        assert_ne!(web_sign, android_sign);
    }

    fn param<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
        params
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    fn signature_of(url: &str) -> String {
        url.split('&')
            .find_map(|part| part.strip_prefix("signature="))
            .or_else(|| {
                url.split('?')
                    .nth(1)
                    .and_then(|q| q.strip_prefix("signature="))
            })
            .unwrap_or_default()
            .to_string()
    }

    #[test]
    fn transient_errors_are_retryable() {
        assert!(is_transient(&ProviderError::Network(
            "请求超时".to_string()
        )));
        assert!(is_transient(&ProviderError::Network(
            "连接失败: reset".to_string()
        )));
        assert!(!is_transient(&ProviderError::Api {
            code: 2,
            message: "x".to_string()
        }));
        assert!(!is_transient(&ProviderError::NotFound));
    }
}
