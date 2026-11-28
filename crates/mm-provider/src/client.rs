//! HTTP plumbing for the Kugou endpoints: signed queries, retries, error mapping.

use std::time::Duration;

use mm_core::config::ProviderSettings;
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

/// A thin, reusable HTTP client for the Kugou endpoints.
#[derive(Debug, Clone)]
pub struct KugouClient {
    agent: ureq::Agent,
    cfg: ProviderSettings,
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
                Err(err) => tracing::warn!(proxy, %err, "ignoring invalid proxy"),
            }
        }
        Self {
            agent: builder.build().new_agent(),
            cfg: cfg.clone(),
        }
    }

    /// The settings this client was built from.
    pub fn settings(&self) -> &ProviderSettings {
        &self.cfg
    }

    /// The cookie header, when the user configured one.
    pub fn cookie(&self) -> Option<&str> {
        self.cfg
            .cookie
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
    }

    /// Base parameters with an explicit clienttime, so tests stay deterministic.
    pub fn base_params_at(&self, now: i64) -> Vec<(String, String)> {
        vec![
            ("dfid".to_string(), DEVICE_DFID.to_string()),
            ("mid".to_string(), DEFAULT_MID.to_string()),
            ("uuid".to_string(), DEVICE_DFID.to_string()),
            ("appid".to_string(), signing::APPID.to_string()),
            ("clientver".to_string(), signing::CLIENTVER.to_string()),
            ("clienttime".to_string(), now.to_string()),
        ]
    }

    /// Base parameters stamped with the current time.
    pub fn base_params(&self) -> Vec<(String, String)> {
        self.base_params_at(now_secs())
    }

    /// Sign the extra parameters together with the base ones and percent-encode them.
    pub fn signed_query_at(&self, extra: &[(&str, &str)], data: &[u8], now: i64) -> String {
        let mut params = self.base_params_at(now);
        for (key, value) in extra {
            params.retain(|(k, _)| k != key);
            params.push(((*key).to_string(), (*value).to_string()));
        }
        let pairs: Vec<Param<'_>> = params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let signature = signing::signature_android(&pairs, data);
        params.push(("signature".to_string(), signature));
        encode_pairs(&params)
    }

    /// signed_query_at with the current time.
    pub fn signed_query(&self, extra: &[(&str, &str)], data: &[u8]) -> String {
        self.signed_query_at(extra, data, now_secs())
    }

    /// Append a signed query to a URL, choosing ? or & automatically.
    pub fn signed_url(&self, url: &str, extra: &[(&str, &str)], data: &[u8]) -> String {
        let sep = if url.contains('?') { '&' } else { '?' };
        format!("{url}{sep}{}", self.signed_query(extra, data))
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

    /// GET a URL with extra headers and parse the body as JSON.
    pub fn get_json_with(
        &self,
        url: &str,
        router: Option<&str>,
        headers: &[(&str, &str)],
    ) -> Result<Value, ProviderError> {
        parse_json(&self.get_text_with(url, router, headers)?)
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

    /// One request with a single retry on 5xx or a transport error.
    fn request(
        &self,
        url: &str,
        router: Option<&str>,
        body: Option<&str>,
        headers: &[(&str, &str)],
    ) -> Result<(u16, String), ProviderError> {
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
                    req = req.header("Cookie", cookie);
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
                    req = req.header("Cookie", cookie);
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
        && let Some(err) = map_api_error(&value) {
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
        && code != 0 {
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
