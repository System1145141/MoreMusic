//! External playlist URL / plain-text parsing and Kugou matching (M6-04).
//!
//! Pure parsers and matchers are separated from HTTP / search side effects so
//! default unit tests run offline against `fixtures/external_playlists/`.
//! Network calls honour `provider.timeout_secs` and `provider.proxy` and never
//! print proxy credentials. Spotify / Apple Music public share pages are not
//! reliably available without credentials, so per the milestone degradation rule
//! they return an explicit `不支持/需要凭据` message instead of silently failing.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use mm_core::RemoteTrack;
use serde_json::Value;
use url::Url;

const BROWSER_UA: &str = "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Mobile Safari/537.36";
/// Maximum tracks extracted/matched per import to bound work and API load.
pub(crate) const MAX_EXTERNAL_TRACKS: usize = 2_000;
const MAX_MATCH_CONSECUTIVE_ERRORS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExternalPlatform {
    NetEase,
    QqMusic,
    Kugou,
    Kuwo,
    Qishui,
    Spotify,
    AppleMusic,
    PlainText,
}

impl ExternalPlatform {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::NetEase => "网易云音乐",
            Self::QqMusic => "QQ 音乐",
            Self::Kugou => "酷狗音乐",
            Self::Kuwo => "酷我音乐",
            Self::Qishui => "汽水音乐",
            Self::Spotify => "Spotify",
            Self::AppleMusic => "Apple Music",
            Self::PlainText => "纯文本",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedTrackQuery {
    pub title: String,
    pub artist: String,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub(crate) struct ExternalSource {
    pub platform: ExternalPlatform,
    pub playlist_name: Option<String>,
    pub items: Vec<ParsedTrackQuery>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct ExternalMatchItem {
    pub source: ParsedTrackQuery,
    pub matched: Option<RemoteTrack>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct MatchProgress {
    pub done: usize,
    pub total: usize,
    pub matched: usize,
    pub unmatched: usize,
    pub current_title: String,
    pub items: Vec<ExternalMatchItem>,
}

/// Extract the first valid `http(s)` URL from pasted share text (which often
/// mixes Chinese promo copy with the URL). Returns the trimmed URL string.
pub(crate) fn extract_source_url(input: &str) -> Option<String> {
    for token in input.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| {
            matches!(
                c,
                '"' | '\''
                    | '<'
                    | '>'
                    | '('
                    | ')'
                    | '（'
                    | '）'
                    | '【'
                    | '】'
                    | '，'
                    | '。'
                    | ','
                    | '；'
                    | ';'
            )
        });
        let lower = cleaned.to_ascii_lowercase();
        if (lower.starts_with("http://") || lower.starts_with("https://"))
            && Url::parse(cleaned).is_ok_and(|u| u.host_str().is_some())
        {
            return Some(cleaned.to_string());
        }
    }
    None
}

pub(crate) fn detect_platform(url_str: &str) -> ExternalPlatform {
    let Ok(url) = Url::parse(url_str) else {
        return ExternalPlatform::PlainText;
    };
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let path = url.path().to_ascii_lowercase();
    if host.contains("music.163.com") || host.ends_with("163cn.tv") {
        ExternalPlatform::NetEase
    } else if host == "y.qq.com"
        || host.ends_with(".y.qq.com")
        || host == "i.y.qq.com"
        || (host.ends_with("qq.com") && (path.contains("playlist") || path.contains("taoge")))
    {
        ExternalPlatform::QqMusic
    } else if host.contains("kugou.com") {
        ExternalPlatform::Kugou
    } else if host.contains("kuwo.cn") {
        ExternalPlatform::Kuwo
    } else if host.contains("qishui") || host == "music.douyin.com" {
        ExternalPlatform::Qishui
    } else if host.contains("spotify.com") {
        ExternalPlatform::Spotify
    } else if host.contains("music.apple.com") || host.contains("itunes.apple.com") {
        ExternalPlatform::AppleMusic
    } else {
        ExternalPlatform::PlainText
    }
}

fn query_param(url: &Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

fn last_numeric_segment(url: &Url) -> Option<String> {
    url.path_segments()
        .into_iter()
        .flatten()
        .filter(|seg| !seg.is_empty())
        .rev()
        .find_map(|seg| {
            let digits: String = seg.chars().filter(char::is_ascii_digit).collect();
            if digits.is_empty() {
                None
            } else {
                Some(digits)
            }
        })
}

fn extract_numeric_id(url: &Url, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(val) = query_param(url, key) {
            let digits: String = val.chars().filter(char::is_ascii_digit).collect();
            if !digits.is_empty() {
                return Some(digits);
            }
        }
    }
    last_numeric_segment(url)
}

/// Extract a platform playlist ID from URL (pure; hash-fragment `#/playlist?id=`
/// URLs supported).
pub(crate) fn playlist_id_from_url(platform: ExternalPlatform, url_str: &str) -> Option<String> {
    let url = Url::parse(url_str).ok()?;
    if let Some(fragment) = url.fragment().map(str::to_string)
        && fragment.contains('?')
    {
        let fake = format!("https://local/{fragment}");
        if let Ok(parsed) = Url::parse(&fake)
            && let Some(id) = extract_numeric_id(&parsed, &["id", "disstid", "pid", "specialid"])
        {
            return Some(id);
        }
    }
    if matches!(platform, ExternalPlatform::Kugou) {
        // Kugou special single URLs may end in `{id}.html`.
        for seg in url.path_segments().into_iter().flatten().rev() {
            let stem = seg.strip_suffix(".html").unwrap_or(seg);
            if !stem.is_empty() && stem.chars().all(|c| c.is_ascii_digit()) {
                return Some(stem.to_string());
            }
        }
    }
    extract_numeric_id(&url, &["id", "disstid", "pid", "specialid", "playlist_id"])
}

/// Parse `"歌名 - 歌手"` plain-text lines (also tolerates tabs / em-dash and
/// leading track numbers). Lines without a separator become title-only queries.
pub(crate) fn parse_plain_track_lines(text: &str) -> Vec<ParsedTrackQuery> {
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let line = strip_line_number(raw_line.trim());
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let parts = split_title_artist(line);
        let title = parts.0.trim().trim_matches('《').trim_matches('》').trim();
        let artist = parts.1.trim();
        if title.is_empty() {
            continue;
        }
        out.push(ParsedTrackQuery {
            title: title.to_string(),
            artist: artist.to_string(),
            duration_ms: None,
        });
        if out.len() >= MAX_EXTERNAL_TRACKS {
            break;
        }
    }
    out
}

fn strip_line_number(line: &str) -> &str {
    let trimmed = line.trim_start();
    let digit_len = trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
    if digit_len > 0 && digit_len <= 4 {
        let rest = &trimmed[digit_len..];
        let rest_trim = rest.trim_start();
        if let Some(after) = rest_trim
            .strip_prefix('.')
            .or_else(|| rest_trim.strip_prefix('、'))
            .or_else(|| rest_trim.strip_prefix(')'))
        {
            return after.trim_start();
        }
    }
    trimmed
}

fn split_title_artist(line: &str) -> (&str, &str) {
    for sep in [" - ", "\t", " — ", " – ", "-"] {
        if let Some((left, right)) = line.split_once(sep)
            && !left.trim().is_empty()
        {
            // For bare "-" avoid splitting hyphenated Latin titles like
            // "part-a" unless whitespace surrounds the dash or artist exists.
            if sep == "-" && !line.contains(" - ") && !line.contains('\t') {
                continue;
            }
            return (left, right);
        }
    }
    (line, "")
}

fn build_agent(timeout_secs: u64, proxy: Option<&str>) -> Result<ureq::Agent, String> {
    let timeout = Duration::from_secs(timeout_secs.clamp(3, 60));
    let mut builder = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .user_agent(BROWSER_UA)
        .timeout_global(Some(timeout));
    if let Some(proxy) = proxy.map(str::trim).filter(|p| !p.is_empty()) {
        match ureq::Proxy::new(proxy) {
            Ok(parsed) => builder = builder.proxy(Some(parsed)),
            Err(_) => return Err("代理配置无效（请检查 provider.proxy）".to_string()),
        }
    }
    Ok(builder.build().into())
}

fn send_text(
    agent: &ureq::Agent,
    _method: &str,
    url: &str,
    headers: &[(&str, &str)],
) -> Result<(String, Vec<String>), String> {
    let mut req = agent.get(url);
    req = req.header("Accept-Language", "zh-CN,zh;q=0.9");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut resp = req.call().map_err(|err| format!("网络请求失败：{err}"))?;
    let status = resp.status().as_u16();
    if status >= 400 {
        return Err(format!(
            "来源服务返回 HTTP {status}（可能需要客户端打开或触发风控）"
        ));
    }
    // Collect Set-Cookie values before consuming body.
    let cookies: Vec<String> = resp
        .headers()
        .get_all("set-cookie")
        .into_iter()
        .map(|v| v.to_str().unwrap_or_default().to_string())
        .collect();
    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("读取响应失败：{err}"))?;
    Ok((text, cookies))
}

/// Fetch and parse an external share URL. `kugou_tracks` resolves Kugou playlist
/// IDs through the already-authenticated Kugou provider (respects auth refresh).
pub(crate) fn fetch_url_source(
    url_str: &str,
    timeout_secs: u64,
    proxy: Option<&str>,
    kugou_tracks: &dyn Fn(&str) -> Result<Vec<RemoteTrack>, String>,
) -> Result<ExternalSource, String> {
    let platform = detect_platform(url_str);
    match platform {
        ExternalPlatform::Spotify | ExternalPlatform::AppleMusic => {
            return Err(format!(
                "{} 分享歌单公开解析：不支持/需要凭据（可改用“歌名 - 歌手”纯文本导入）",
                platform.label()
            ));
        }
        ExternalPlatform::PlainText => {
            let items = parse_plain_track_lines(url_str);
            if items.is_empty() {
                return Err("未识别到有效的歌单链接或“歌名 - 歌手”文本行".to_string());
            }
            return Ok(ExternalSource {
                platform: ExternalPlatform::PlainText,
                playlist_name: None,
                items,
                warnings: Vec::new(),
            });
        }
        _ => {}
    }

    let agent = build_agent(timeout_secs, proxy)?;
    // Resolve short share links (e.g. 163cn.tv, c.y.qq.com/u?__=) to their
    // canonical playlist URL by following redirects with ureq's default policy.
    let mut effective_url = url_str.to_string();
    if url_str.len() < 160
        && (url_str.contains("163cn.tv")
            || url_str.contains("/u?__=")
            || url_str.contains("t1.kugou.com")
            || url_str.contains("m.kuwo.cn")
            || url_str.contains("qishui.douyin.com/s/"))
        && let Ok((html, _)) = send_text(&agent, "GET", url_str, &[])
        // ureq default follows redirects; if short link returned HTML without
        // redirect (JS meta-refresh), try meta-refresh URL once.
        && let Some(meta) = extract_meta_refresh(&html)
    {
        effective_url = meta;
    }

    match platform {
        ExternalPlatform::Kugou => {
            let id = playlist_id_from_url(platform, &effective_url)
                .ok_or_else(|| "无法从酷狗分享链接中提取歌单 ID".to_string())?;
            let tracks = kugou_tracks(&id).map_err(|err| format!("读取酷狗歌单失败：{err}"))?;
            let items: Vec<ParsedTrackQuery> = tracks
                .into_iter()
                .take(MAX_EXTERNAL_TRACKS)
                .map(|track| ParsedTrackQuery {
                    title: track.title,
                    artist: track.artist,
                    duration_ms: (track.duration_ms > 0).then_some(track.duration_ms),
                })
                .collect();
            if items.is_empty() {
                return Err("该酷狗歌单为空或公开接口不可读".to_string());
            }
            Ok(ExternalSource {
                platform,
                playlist_name: None,
                items,
                warnings: Vec::new(),
            })
        }
        ExternalPlatform::NetEase => {
            let id = playlist_id_from_url(platform, &effective_url)
                .or_else(|| extract_numeric_id_from_text(url_str, "id"))
                .ok_or_else(|| "无法从网易云分享链接中提取歌单 ID".to_string())?;
            let api = format!("https://music.163.com/api/playlist/detail?id={id}");
            let (body, _) = send_text(
                &agent,
                "GET",
                &api,
                &[("Referer", "https://music.163.com/")],
            )?;
            parse_netease_json(&body)
        }
        ExternalPlatform::QqMusic => {
            let id = playlist_id_from_url(platform, &effective_url)
                .or_else(|| extract_numeric_id_from_text(url_str, "id"))
                .ok_or_else(|| "无法从 QQ 音乐分享链接中提取歌单 ID".to_string())?;
            let api = format!(
                "https://c.y.qq.com/qzone/fcg-bin/fcg_ucc_getcdinfo_byids_cp.fcg?type=1&json=1&utf8=1&onlysong=0&disstid={id}&format=json&loginUin=0&hostUin=0&inCharset=utf8&outCharset=utf-8&notice=0&platform=yqq.json&needNewCode=0"
            );
            let (body, _) = send_text(&agent, "GET", &api, &[("Referer", "https://y.qq.com/")])?;
            parse_qq_json(&body)
        }
        ExternalPlatform::Kuwo => {
            let id = playlist_id_from_url(platform, &effective_url)
                .ok_or_else(|| "无法从酷我分享链接中提取歌单 ID".to_string())?;
            let referer = format!("https://www.kuwo.cn/playlist_detail/{id}");
            // Kuwo public API checks csrf header against the kw_token cookie.
            let mut token = String::new();
            if let Ok((_, cookies)) = send_text(&agent, "GET", "https://www.kuwo.cn/", &[]) {
                for cookie in cookies {
                    if let Some(val) = cookie
                        .split(';')
                        .next()
                        .and_then(|pair| pair.trim().strip_prefix("kw_token="))
                    {
                        token = val.to_string();
                    }
                }
            }
            let api =
                format!("https://www.kuwo.cn/api/www/playlist/playListInfo?pid={id}&pn=1&rn=500");
            let cookie_header = format!("kw_token={token}");
            let mut headers: Vec<(&str, &str)> = vec![
                ("Referer", referer.as_str()),
                ("Cookie", cookie_header.as_str()),
            ];
            if !token.is_empty() {
                headers.push(("csrf", token.as_str()));
            }
            let (body, _) = send_text(&agent, "GET", &api, &headers)?;
            parse_kuwo_json(&body)
        }
        ExternalPlatform::Qishui => {
            let (html, _) = send_text(
                &agent,
                "GET",
                &effective_url,
                &[("Referer", "https://qishui.douyin.com/")],
            )?;
            parse_qishui_html(&html)
        }
        ExternalPlatform::Spotify | ExternalPlatform::AppleMusic | ExternalPlatform::PlainText => {
            unreachable!()
        }
    }
}

fn extract_meta_refresh(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let pos = lower.find("url=")?;
    let rest = html[pos + 4..].trim_start_matches(['\'', '"']);
    let end = rest.find(['\'', '"', '>', ' ']).unwrap_or(rest.len());
    let candidate = rest[..end].trim();
    Url::parse(candidate).ok().map(|u| u.to_string())
}

fn extract_numeric_id_from_text(text: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=");
    let pos = text.find(&needle)?;
    let digits: String = text[pos + needle.len()..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    (!digits.is_empty()).then_some(digits)
}

fn value_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse::<f64>().ok().map(|n| n as u64),
        _ => None,
    }
}

fn first_string<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| obj.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn artist_from_value(obj: &Value) -> String {
    for key in [
        "artist",
        "singer",
        "artists",
        "singers",
        "ar",
        "author",
        "artist_info",
    ] {
        if let Some(v) = obj.get(key) {
            match v {
                Value::String(s) if !s.trim().is_empty() => return s.trim().to_string(),
                Value::Array(arr) => {
                    let names: Vec<&str> = arr
                        .iter()
                        .filter_map(|item| match item {
                            Value::String(s) => Some(s.as_str()),
                            Value::Object(map) => map
                                .get("name")
                                .or_else(|| map.get("artist_name"))
                                .and_then(Value::as_str),
                            _ => None,
                        })
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !names.is_empty() {
                        return names.join(" / ");
                    }
                }
                _ => {}
            }
        }
    }
    String::new()
}

pub(crate) fn parse_netease_json(body: &str) -> Result<ExternalSource, String> {
    let value: Value =
        serde_json::from_str(body).map_err(|err| format!("网易云响应不是有效 JSON：{err}"))?;
    let code = value.get("code").and_then(value_u64).unwrap_or(200);
    if code != 200 {
        let msg = value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("接口拒绝访问");
        return Err(format!("网易云歌单读取失败（code={code}）：{msg}"));
    }
    let root = value.get("playlist").or_else(|| value.get("result"));
    let Some(root) = root else {
        return Err("网易云响应缺少歌单数据（可能为私密歌单或风控限制）".to_string());
    };
    let name = root
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let tracks = root
        .get("tracks")
        .and_then(Value::as_array)
        .ok_or_else(|| "网易云响应缺少曲目列表（tracks）".to_string())?;
    let items: Vec<ParsedTrackQuery> = tracks
        .iter()
        .take(MAX_EXTERNAL_TRACKS)
        .filter_map(|t| {
            let title = first_string(t, &["name"])?;
            Some(ParsedTrackQuery {
                title: title.to_string(),
                artist: artist_from_value(t),
                duration_ms: t.get("dt").and_then(value_u64).filter(|d| *d > 0),
            })
        })
        .collect();
    let mut warnings = Vec::new();
    if let Some(ids_len) = root.get("trackIds").and_then(Value::as_array).map(Vec::len)
        && ids_len > items.len()
    {
        warnings.push(format!(
            "公开接口返回 {} 首，歌单共标记 {} 首，超出部分未包含",
            items.len(),
            ids_len
        ));
    }
    if items.is_empty() {
        return Err("网易云歌单解析结果为空".to_string());
    }
    Ok(ExternalSource {
        platform: ExternalPlatform::NetEase,
        playlist_name: name,
        items,
        warnings,
    })
}

pub(crate) fn parse_qq_json(body: &str) -> Result<ExternalSource, String> {
    let value: Value =
        serde_json::from_str(body).map_err(|err| format!("QQ 音乐响应不是有效 JSON：{err}"))?;
    let code = value.get("code").and_then(value_u64).unwrap_or(0);
    if code != 0 {
        return Err(format!(
            "QQ 音乐歌单读取失败（code={code}，可能为私密歌单或触发风控）"
        ));
    }
    let cd = value
        .get("cdlist")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .ok_or_else(|| "QQ 音乐响应缺少歌单列表（cdlist）".to_string())?;
    let name = cd
        .get("dissname")
        .or_else(|| cd.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let songs = cd
        .get("songlist")
        .and_then(Value::as_array)
        .ok_or_else(|| "QQ 音乐响应缺少 songlist".to_string())?;
    let items: Vec<ParsedTrackQuery> = songs
        .iter()
        .take(MAX_EXTERNAL_TRACKS)
        .filter_map(|t| {
            let title = first_string(t, &["songname", "name", "title"])?;
            let secs = t.get("interval").and_then(value_u64);
            Some(ParsedTrackQuery {
                title: title.to_string(),
                artist: artist_from_value(t),
                duration_ms: secs.map(|s| s.saturating_mul(1_000)),
            })
        })
        .collect();
    if items.is_empty() {
        return Err("QQ 音乐歌单解析结果为空".to_string());
    }
    Ok(ExternalSource {
        platform: ExternalPlatform::QqMusic,
        playlist_name: name,
        items,
        warnings: Vec::new(),
    })
}

pub(crate) fn parse_kuwo_json(body: &str) -> Result<ExternalSource, String> {
    let value: Value =
        serde_json::from_str(body).map_err(|err| format!("酷我响应不是有效 JSON：{err}"))?;
    if value.get("success").and_then(Value::as_bool) == Some(false)
        || value
            .get("code")
            .and_then(value_u64)
            .is_some_and(|c| c >= 400)
    {
        let msg = value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("接口拒绝访问");
        return Err(format!("酷我歌单读取失败：{msg}（可能需要客户端 Cookie）"));
    }
    let data = value.get("data").unwrap_or(&value);
    let name = data
        .get("name")
        .or_else(|| data.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let list = data
        .get("musicList")
        .or_else(|| data.get("musiclist"))
        .and_then(Value::as_array)
        .ok_or_else(|| "酷我响应缺少 musicList".to_string())?;
    let items: Vec<ParsedTrackQuery> = list
        .iter()
        .take(MAX_EXTERNAL_TRACKS)
        .filter_map(|t| {
            let title = first_string(t, &["name", "title", "songName"])?;
            let duration_ms = t.get("duration").and_then(value_u64).map(|s| {
                if s > 20_000 {
                    s
                } else {
                    s.saturating_mul(1_000)
                }
            });
            Some(ParsedTrackQuery {
                title: title.to_string(),
                artist: artist_from_value(t),
                duration_ms,
            })
        })
        .collect();
    if items.is_empty() {
        return Err("酷我歌单解析结果为空".to_string());
    }
    Ok(ExternalSource {
        platform: ExternalPlatform::Kuwo,
        playlist_name: name,
        items,
        warnings: Vec::new(),
    })
}

/// Parse Qishui share-page HTML with URL-encoded `RENDER_DATA` JSON. Anti-bot /
/// App-only landing pages return an explicit degraded Chinese message (M6-04
/// spike degradation rule).
pub(crate) fn parse_qishui_html(html: &str) -> Result<ExternalSource, String> {
    if let Some(pos) = html
        .find("id=\"RENDER_DATA\"")
        .or_else(|| html.find("id='RENDER_DATA'"))
    {
        let after = &html[pos..];
        if let Some(open) = after.find('>') {
            let inner = &after[open + 1..];
            if let Some(close) = inner.find("</script>") {
                let raw = inner[..close].trim();
                let decoded = percent_decode(raw);
                if let Ok(value) = serde_json::from_str::<Value>(&decoded)
                    && let Some(source) = extract_qishui_tracks(&value)
                {
                    return Ok(source);
                }
            }
        }
    }
    Err(
        "汽水音乐分享页未提供可公开解析的歌单数据（可能触发反爬或要求 App 打开，已降级；可改用“歌名 - 歌手”纯文本导入）"
            .to_string(),
    )
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
                && let Ok(b) = u8::from_str_radix(hex, 16)
            {
                out.push(b);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn extract_qishui_tracks(value: &Value) -> Option<ExternalSource> {
    fn find_tracks(v: &Value) -> Option<(&Vec<Value>, Option<String>)> {
        if let Some(map) = v.as_object() {
            for key in [
                "track_list",
                "trackList",
                "tracks",
                "music_list",
                "musicList",
                "song_list",
                "songList",
            ] {
                if let Some(arr) = map.get(key).and_then(Value::as_array)
                    && arr.iter().any(|item| {
                        item.is_object()
                            && first_string(item, &["title", "name", "song_name"]).is_some()
                    })
                {
                    let name = map
                        .get("playlistName")
                        .or_else(|| map.get("playlist_name"))
                        .or_else(|| map.get("name"))
                        .or_else(|| map.get("title"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    return Some((arr, name));
                }
            }
            for child in map.values() {
                if let Some(found) = find_tracks(child) {
                    return Some(found);
                }
            }
        } else if let Some(arr) = v.as_array() {
            for child in arr {
                if let Some(found) = find_tracks(child) {
                    return Some(found);
                }
            }
        }
        None
    }

    let (arr, name) = find_tracks(value)?;
    let items: Vec<ParsedTrackQuery> = arr
        .iter()
        .take(MAX_EXTERNAL_TRACKS)
        .filter_map(|t| {
            let title = first_string(t, &["title", "name", "song_name", "music_name"])?;
            let duration_ms = t.get("duration").and_then(value_u64).map(|d| {
                if d > 10_000 {
                    d
                } else {
                    d.saturating_mul(1_000)
                }
            });
            Some(ParsedTrackQuery {
                title: title.to_string(),
                artist: artist_from_value(t),
                duration_ms,
            })
        })
        .collect();
    (!items.is_empty()).then_some(ExternalSource {
        platform: ExternalPlatform::Qishui,
        playlist_name: name,
        items,
        warnings: Vec::new(),
    })
}

// ---------------------------------------------------------------------------
// Matching (pure scoring + cancellable background loop)
// ---------------------------------------------------------------------------

fn normalize_text(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && !c.is_ascii_punctuation() && !is_cjk_punctuation(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_cjk_punctuation(c: char) -> bool {
    matches!(
        c,
        '，' | '。'
            | '、'
            | '！'
            | '？'
            | '：'
            | '；'
            | '（'
            | '）'
            | '【'
            | '】'
            | '「'
            | '」'
            | '『'
            | '』'
            | '《'
            | '》'
            | '—'
            | '…'
    )
}

/// Strip trailing parenthetical/bracketed qualifiers like `(Live)` or `（伴奏）`
/// for an additional loose-title comparison signal (strict match still scored).
fn base_title(s: &str) -> String {
    let mut cut = s.len();
    for (open, close) in [('(', ')'), ('（', '）'), ('[', ']'), ('【', '】')] {
        if let Some(start) = s.rfind(open)
            && s[start..].contains(close)
        {
            cut = cut.min(start);
        }
    }
    normalize_text(&s[..cut])
}

fn artist_tokens(s: &str) -> Vec<String> {
    s.split(['/', '、', ',', '，', '&', ';', '；'])
        .map(normalize_text)
        .filter(|part| !part.is_empty())
        .collect()
}

/// Score a Kugou candidate against a parsed source item. Higher is better.
pub(crate) fn score_candidate(query: &ParsedTrackQuery, candidate: &RemoteTrack) -> i32 {
    let qt = normalize_text(&query.title);
    let ct = normalize_text(&candidate.title);
    if qt.is_empty() || ct.is_empty() {
        return i32::MIN / 2;
    }
    let mut score = if qt == ct {
        60
    } else if base_title(&query.title) == base_title(&candidate.title)
        && !base_title(&query.title).is_empty()
    {
        50
    } else if ct.contains(&qt) || qt.contains(&ct) {
        32
    } else {
        0
    };

    let qa = normalize_text(&query.artist);
    let ca = normalize_text(&candidate.artist);
    if !qa.is_empty() {
        if qa == ca {
            score += 32;
        } else {
            let q_tokens = artist_tokens(&query.artist);
            let c_tokens = artist_tokens(&candidate.artist);
            if q_tokens.iter().any(|a| c_tokens.contains(a)) {
                score += 28;
            } else if ca.contains(&qa) || qa.contains(&ca) {
                score += 14;
            } else {
                score -= 18;
            }
        }
    } else {
        // No artist in source text: do not over-penalize candidates.
        score += 8;
    }

    if let (Some(qd), cd) = (query.duration_ms, candidate.duration_ms)
        && qd > 0
        && cd > 0
    {
        let diff = qd.abs_diff(cd);
        if diff <= 2_000 {
            score += 12;
        } else if diff <= 5_000 {
            score += 6;
        } else if diff > 30_000 {
            score -= 30;
        } else if diff > 15_000 {
            score -= 12;
        }
    }
    score
}

/// Pick the best candidate with a conservative acceptance threshold so weak
/// fuzzy hits become "未匹配" rather than silently wrong songs.
pub(crate) fn pick_best_match(
    query: &ParsedTrackQuery,
    candidates: &[RemoteTrack],
) -> Option<RemoteTrack> {
    let has_title_base = |c: &RemoteTrack| {
        let qt = normalize_text(&query.title);
        let ct = normalize_text(&c.title);
        !qt.is_empty()
            && (qt == ct
                || base_title(&query.title) == base_title(&c.title)
                || (qt.len() >= 4 && (ct.contains(&qt) || qt.contains(&ct))))
    };
    candidates
        .iter()
        .filter(|c| has_title_base(c))
        .map(|c| (score_candidate(query, c), c))
        .filter(|(score, _)| *score >= 62)
        .max_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(_, c)| c.clone())
}

/// Run cancellable Kugou matching on the caller's background thread.
/// `progress` is called after each item with a cloned snapshot (kept small by
/// passing only the latest full item vector — App forwards it via channel).
pub(crate) fn run_matching<F, P>(
    source: &ExternalSource,
    search: &F,
    cancel: &Arc<AtomicBool>,
    progress: &P,
) -> Vec<ExternalMatchItem>
where
    F: Fn(&str) -> Result<Vec<RemoteTrack>, String> + Send + Sync,
    P: Fn(&MatchProgress) + Send + Sync,
{
    let total = source.items.len().min(MAX_EXTERNAL_TRACKS);
    let mut items = Vec::with_capacity(total);
    let mut matched_count = 0usize;
    let mut unmatched_count = 0usize;
    let mut consecutive_errors = 0usize;

    for (index, query) in source.items.iter().take(total).enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let q = if query.artist.is_empty() {
            query.title.clone()
        } else {
            format!("{} {}", query.title, query.artist)
        };
        let mut result = search(&q);
        if result.is_err() && !cancel.load(Ordering::Relaxed) {
            sleep_cancellable(Duration::from_millis(400), cancel);
            result = search(&q);
        }
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        match result {
            Ok(candidates) => {
                consecutive_errors = 0;
                match pick_best_match(query, &candidates) {
                    Some(remote) => {
                        matched_count += 1;
                        items.push(ExternalMatchItem {
                            source: query.clone(),
                            matched: Some(remote),
                            reason: None,
                        });
                    }
                    None => {
                        unmatched_count += 1;
                        items.push(ExternalMatchItem {
                            source: query.clone(),
                            matched: None,
                            reason: Some("未找到标题/歌手/时长足够接近的酷狗候选".to_string()),
                        });
                    }
                }
            }
            Err(err) => {
                consecutive_errors += 1;
                unmatched_count += 1;
                let short_err: String = err.chars().take(120).collect();
                items.push(ExternalMatchItem {
                    source: query.clone(),
                    matched: None,
                    reason: Some(format!("酷狗搜索失败：{short_err}")),
                });
                if consecutive_errors >= MAX_MATCH_CONSECUTIVE_ERRORS {
                    progress(&MatchProgress {
                        done: index + 1,
                        total,
                        matched: matched_count,
                        unmatched: unmatched_count,
                        current_title: format!(
                            "连续 {MAX_MATCH_CONSECUTIVE_ERRORS} 次搜索失败，已中止匹配"
                        ),
                        items: items.clone(),
                    });
                    break;
                }
            }
        }

        progress(&MatchProgress {
            done: index + 1,
            total,
            matched: matched_count,
            unmatched: unmatched_count,
            current_title: query.title.clone(),
            items: items.clone(),
        });
        // Polite pacing between Kugou searches (interruptible for fast cancel).
        if index + 1 < total {
            sleep_cancellable(Duration::from_millis(120), cancel);
        }
    }
    items
}

fn sleep_cancellable(total: Duration, cancel: &AtomicBool) {
    let mut remaining = total;
    let step = Duration::from_millis(25);
    while remaining > Duration::ZERO {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let slice = remaining.min(step);
        std::thread::sleep(slice);
        remaining = remaining.saturating_sub(slice);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn remote(title: &str, artist: &str, duration_ms: u64) -> RemoteTrack {
        RemoteTrack {
            id: format!("{title}-id"),
            title: title.to_string(),
            artist: artist.to_string(),
            album: "专辑".to_string(),
            album_id: None,
            duration_ms,
            cover_url: None,
            qualities: Vec::new(),
        }
    }

    #[test]
    fn extract_url_from_promo_share_text_and_detect_platform() {
        let text = "快来听我的歌单～ https://music.163.com/playlist?id=123456 分享给你";
        let url = extract_source_url(text).expect("url");
        assert_eq!(url, "https://music.163.com/playlist?id=123456");
        assert_eq!(detect_platform(&url), ExternalPlatform::NetEase);
        assert_eq!(
            playlist_id_from_url(ExternalPlatform::NetEase, &url).as_deref(),
            Some("123456")
        );
        assert_eq!(
            detect_platform("https://y.qq.com/n/ryqq/playlist/7654321"),
            ExternalPlatform::QqMusic
        );
        assert_eq!(
            playlist_id_from_url(
                ExternalPlatform::QqMusic,
                "https://y.qq.com/n/ryqq/playlist/7654321"
            )
            .as_deref(),
            Some("7654321")
        );
        assert_eq!(
            detect_platform("https://www.kugou.com/yy/special/single/998877.html"),
            ExternalPlatform::Kugou
        );
        assert_eq!(
            playlist_id_from_url(
                ExternalPlatform::Kugou,
                "https://www.kugou.com/yy/special/single/998877.html"
            )
            .as_deref(),
            Some("998877")
        );
        assert_eq!(
            detect_platform("https://music.douyin.com/qishui/playlist?id=123"),
            ExternalPlatform::Qishui
        );
        assert_eq!(
            detect_platform("https://open.spotify.com/playlist/abc"),
            ExternalPlatform::Spotify
        );
        assert_eq!(
            playlist_id_from_url(
                ExternalPlatform::NetEase,
                "https://music.163.com/#/playlist?id=445566"
            )
            .as_deref(),
            Some("445566")
        );
        assert_eq!(extract_source_url("没有链接，只有文本"), None);
    }

    #[test]
    fn plain_text_lines_support_dash_variants_and_numbering() {
        let text =
            "1. 晴天 - 周杰伦\n02、孤勇者 - 陈奕迅\n演员 - 薛之谦\n\n# 注释\n小幸运\npart-a\n";
        let items = parse_plain_track_lines(text);
        let found = |t: &str| {
            items
                .iter()
                .find(|q| q.title == t)
                .map(|q| q.artist.as_str())
        };
        assert_eq!(found("晴天"), Some("周杰伦"));
        assert_eq!(found("孤勇者"), Some("陈奕迅"));
        assert_eq!(found("演员"), Some("薛之谦"));
        assert_eq!(found("小幸运"), Some(""));
        assert_eq!(found("part-a"), Some(""));
    }

    #[test]
    fn fixture_parsers_parse_all_platform_formats() {
        let ne = parse_netease_json(include_str!(
            "../../../fixtures/external_playlists/netease_playlist.json"
        ))
        .expect("netease");
        assert_eq!(ne.playlist_name.as_deref(), Some("测试网易云歌单"));
        assert_eq!(ne.items.len(), 2);
        assert_eq!(ne.items[0].title, "晴天");
        assert_eq!(ne.items[0].artist, "周杰伦");
        assert_eq!(ne.items[0].duration_ms, Some(269_000));

        let qq = parse_qq_json(include_str!(
            "../../../fixtures/external_playlists/qq_playlist.json"
        ))
        .expect("qq");
        assert_eq!(qq.items.len(), 2);
        assert_eq!(qq.items[0].artist, "陈奕迅");
        assert_eq!(qq.items[0].duration_ms, Some(253_000));

        let kuwo = parse_kuwo_json(include_str!(
            "../../../fixtures/external_playlists/kuwo_playlist.json"
        ))
        .expect("kuwo");
        assert_eq!(kuwo.items.len(), 2);
        assert_eq!(kuwo.items[0].artist, "朴树");
        assert_eq!(kuwo.items[0].duration_ms, Some(302_000));

        let qishui = parse_qishui_html(include_str!(
            "../../../fixtures/external_playlists/qishui_render_data.html"
        ))
        .expect("qishui");
        assert_eq!(qishui.playlist_name.as_deref(), Some("测试汽水歌单"));
        assert_eq!(qishui.items.len(), 2);
        assert_eq!(qishui.items[0].title, "晚风心里吹");
    }

    #[test]
    fn business_errors_and_blocked_pages_degrade_clearly() {
        assert!(parse_qq_json(r#"{"code":-1100001}"#).is_err());
        assert!(parse_netease_json(r#"{"code":-462,"message":"需要登录"}"#).is_err());
        assert!(parse_kuwo_json(r#"{"success":false,"message":"csrf"}"#).is_err());
        let blocked = parse_qishui_html(include_str!(
            "../../../fixtures/external_playlists/qishui_blocked.html"
        ))
        .expect_err("blocked page");
        assert!(
            blocked.contains("降级") || blocked.contains("纯文本"),
            "{blocked}"
        );
    }

    #[test]
    fn spotify_and_apple_links_return_explicit_credential_boundary() {
        for url in [
            "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M",
            "https://music.apple.com/cn/playlist/test/pl.u-123",
        ] {
            let err = fetch_url_source(url, 5, None, &|_| unreachable!())
                .expect_err("unsupported without credentials");
            assert!(err.contains("不支持/需要凭据"), "{err}");
        }
    }

    #[test]
    fn scorer_prefers_matching_artist_and_duration_over_wrong_cover() {
        let query = ParsedTrackQuery {
            title: "晴天".to_string(),
            artist: "周杰伦".to_string(),
            duration_ms: Some(269_000),
        };
        let candidates = vec![
            remote("晴天 (翻唱)", "某网红", 195_000),
            remote("晴天", "周杰伦", 269_500),
            remote("晴天 (Live)", "其他歌手", 410_000),
        ];
        let best = pick_best_match(&query, &candidates).expect("best");
        assert_eq!(best.artist, "周杰伦");
        // Completely unrelated titles are never force-matched.
        assert!(pick_best_match(&query, &[remote("东京不太热", "洛天依", 200_000)]).is_none());
    }

    #[test]
    fn run_matching_reports_progress_and_cooperative_cancel() {
        let source = ExternalSource {
            platform: ExternalPlatform::PlainText,
            playlist_name: None,
            items: (0..10)
                .map(|i| ParsedTrackQuery {
                    title: format!("歌曲{i}"),
                    artist: "歌手".to_string(),
                    duration_ms: None,
                })
                .collect(),
            warnings: Vec::new(),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_flag = cancel.clone();
        let calls = Mutex::new(0usize);
        let search = move |q: &str| -> Result<Vec<RemoteTrack>, String> {
            let mut n = calls.lock().unwrap();
            *n += 1;
            if *n == 3 {
                cancel_flag.store(true, Ordering::Relaxed);
            }
            Ok(vec![remote(
                q.split_whitespace().next().unwrap_or(q),
                "歌手",
                180_000,
            )])
        };
        let progress_calls = Mutex::new(0usize);
        let items = run_matching(&source, &search, &cancel, &|p| {
            let mut n = progress_calls.lock().unwrap();
            *n += 1;
            assert_eq!(p.done, p.matched + p.unmatched);
        });
        assert!(
            items.len() < 10,
            "cancel should stop early: {}",
            items.len()
        );
        assert!(*progress_calls.lock().unwrap() >= 2);
    }
}
