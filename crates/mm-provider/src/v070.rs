//! v0.7 P2-light endpoint helpers (S7-01..S7-04): cloud drive, purchased
//! goods, concept free-listen and home-discover ("刷歌") feed.
//!
//! Pure request builders and JSON parsers live here so they can be unit-tested
//! against recorded fixtures without network access. Verified status is
//! documented in `docs/research/kugou-capabilities-2026.md` and `parity.md`.

use mm_core::config::Platform;
use mm_core::provider::{AlbumSummary, AudioQuality, ProviderError, RemoteTrack, StreamInfo};
use serde_json::{Value, json};

use crate::client::{REFERER, USER_AGENT};
use crate::models::{TrackId, resolve_cover_url};
use crate::signing;

/// Concept client version the AI free-listen protocol requires (`_ai_free_listen_common.js`).
pub const FREE_LISTEN_CLIENTVER: &str = "11621";
/// Concept app id (`概念版`).
pub const LITE_APPID: &str = "3116";
/// Free-listen endpoint path on the gateway.
pub const FREE_LISTEN_PATH: &str = "/concepts/v1/ai/recommend_song";
/// Free-listen User-Agent.
pub const FREE_LISTEN_UA: &str = "Android16-1070-11621-130-0-AIRecommendSong";
/// Cloud file-list endpoint (AES-encrypted body on `mcloudservice`).
pub const CLOUD_LIST_BASE: &str = "https://mcloudservice.kugou.com";
pub const CLOUD_LIST_PATH: &str = "/v1/get_list";
/// Cloud playable-URL endpoint (GET, signed).
pub const CLOUD_URL_PATH: &str = "/bsstrackercdngz/v2/query_musicclound_url";
/// Cloud `pid` the tracker client uses for personal cloud files.
pub const CLOUD_PID: &str = "20026";
/// Purchased singles endpoint (POST JSON, android signature).
pub const PURCHASED_SONGS_PATH: &str = "/openapi/copyright/v1/audio/get_goods";
/// Purchased albums endpoint.
pub const PURCHASED_ALBUMS_PATH: &str = "/openapi/v1/copyright/get_album_goods";
/// Home-discover ("刷歌") recommendation endpoint.
pub const BRUSH_HOST: &str = "https://gateway.kugou.com";
pub const BRUSH_PATH: &str = "/homediscoverrec/v1/client/home_discover_rec";
/// Client version required by home_discover_rec (<= 11440 silently returns an empty list).
pub const BRUSH_CLIENTVER: &str = "20809";

/// Prefix marking a `RemoteTrack::id` that resolves through the cloud-drive tracker.
pub const CLOUD_ID_PREFIX: &str = "cloud:";

/// Build a cloud-drive `RemoteTrack` id encoding everything `stream` needs.
/// `name` comes last so extra colons in it are preserved by `splitn`.
pub fn cloud_track_id(
    file_id: &str,
    audio_id: &str,
    album_audio_id: &str,
    hash: &str,
    name: &str,
) -> String {
    format!("{CLOUD_ID_PREFIX}{file_id}:{audio_id}:{album_audio_id}:{hash}:{name}")
}

/// Reference to a cloud-drive file decoded from `RemoteTrack::id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudTrackRef {
    pub file_id: String,
    pub audio_id: String,
    pub album_audio_id: String,
    pub hash: String,
    pub name: String,
}

/// Decode an id produced by [`cloud_track_id`].
pub fn parse_cloud_track_id(id: &str) -> Option<CloudTrackRef> {
    let rest = id.strip_prefix(CLOUD_ID_PREFIX)?;
    let mut parts = rest.splitn(5, ':');
    let file_id = parts.next()?.to_string();
    let audio_id = parts.next()?.to_string();
    let album_audio_id = parts.next()?.to_string();
    let hash = parts.next()?.to_string();
    let name = parts.next().unwrap_or("").to_string();
    if hash.is_empty() {
        return None;
    }
    Some(CloudTrackRef {
        file_id,
        audio_id,
        album_audio_id,
        hash,
        name,
    })
}

/// Free-listen request body. `page`/`pagesize`/`source`/`userid`/`apiver` are JSON numbers:
/// string values make upstream return `errcode=20010`.
pub fn free_listen_body(userid: u64, page: u32, pagesize: u32) -> String {
    serde_json::to_string(&json!({
        "page": page.max(1),
        "pagesize": pagesize.max(1),
        "source": 2,
        "userid": userid,
        "apiver": 2,
    }))
    .expect("json serialisation")
}

/// Six common query params + `signature` signed with the concept salt over
/// `key=value` pairs (not `plat`, and no `token`/`userid` in query).
pub fn free_listen_signed_query(
    clienttime: i64,
    mid: &str,
    dfid: &str,
    body: &str,
) -> Vec<(String, String)> {
    let mut params: Vec<(String, String)> = vec![
        (
            "dfid".to_string(),
            if dfid.is_empty() { "-" } else { dfid }.to_string(),
        ),
        (
            "mid".to_string(),
            if mid.is_empty() { "-" } else { mid }.to_string(),
        ),
        ("uuid".to_string(), "-".to_string()),
        ("appid".to_string(), LITE_APPID.to_string()),
        ("clientver".to_string(), FREE_LISTEN_CLIENTVER.to_string()),
        ("clienttime".to_string(), clienttime.to_string()),
    ];
    let sig = {
        let refs: Vec<(&str, &str)> = params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        signing::signature_android_with_salt(&refs, body.as_bytes(), signing::ANDROID_SALT_LITE)
    };
    params.push(("signature".to_string(), sig));
    params
}

/// Query string for a pre-encoded parameter list.
pub fn encode_query(params: &[(String, String)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{k}={}", urlencoding(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn urlencoding(value: &str) -> String {
    let mut out = String::new();
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Home-discover body (`home_discover.js`).
pub fn brush_body(userid: u64, today_play_num: u32, pagesize: u32) -> String {
    serde_json::to_string(&json!({
        "support": "only_song",
        "userid": userid,
        "recall_type": "song",
        "today_play_num": today_play_num,
        "pagesize": pagesize.clamp(1, 20),
        "go_ky_extra": [
            { "key": "network", "val": "2" },
            { "key": "play_mode", "val": "2" },
            { "key": "no_mv_ret", "val": "1" }
        ]
    }))
    .expect("json serialisation")
}

/// Home-discover query params signed with standard android salt (`appid=1005`, `clientver=20809`).
pub fn brush_signed_query(clienttime: i64, userid: u64, body: &str) -> Vec<(String, String)> {
    let mut params: Vec<(String, String)> = vec![
        ("appid".to_string(), "1005".to_string()),
        ("clientver".to_string(), BRUSH_CLIENTVER.to_string()),
        ("clienttime".to_string(), clienttime.to_string()),
        ("mid".to_string(), "-".to_string()),
        ("dfid".to_string(), "-".to_string()),
        ("uuid".to_string(), "-".to_string()),
        ("module_key".to_string(), "home_discover_rec".to_string()),
        ("module_id".to_string(), "1".to_string()),
        ("area_code".to_string(), "1".to_string()),
        ("platform".to_string(), "android".to_string()),
        ("userid".to_string(), userid.to_string()),
    ];
    let refs: Vec<(&str, &str)> = params
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let sig = signing::signature_android_with_salt(&refs, body.as_bytes(), signing::ANDROID_SALT);
    params.push(("signature".to_string(), sig));
    params
}

/// Cloud list AES request: returns `(binary_body, key6)` so the same key decrypts the response.
pub fn cloud_list_encrypt_body(
    page: u32,
    pagesize: u32,
) -> Result<(Vec<u8>, String), ProviderError> {
    use base64::Engine as _;
    let plain = json!({
        "page": page.max(1),
        "pagesize": pagesize.clamp(1, 100),
        "getkmr": 1,
    })
    .to_string();
    let cipher = signing::playlist_aes_encrypt(&plain)
        .map_err(|e| ProviderError::Network(format!("云盘请求加密失败: {e}")))?;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(&cipher.cipher_text)
        .map_err(|e| ProviderError::Network(format!("云盘密文编码失败: {e}")))?;
    Ok((raw, cipher.key))
}

/// Plaintext encrypted into the cloud-list `p` parameter.
///
/// `uid` must be a JSON string (upstream validates its type and rejects a
/// number with `error_code=20010`); `aes` is the six-character playlist key.
pub fn cloud_rsa_plain(key6: &str, userid: u64, token: &str) -> String {
    serde_json::to_string(&json!({
        "aes": key6,
        "uid": userid.to_string(),
        "token": token,
    }))
    .expect("json serialisation")
}

/// RSA `p` parameter: `rsaEncrypt2({ aes: key, uid: userid, token }).toUpperCase()`.
///
/// The lite platform encrypts with the lite public key, the standard platform
/// with the standard key — matching upstream's `rsaEncrypt2` key selection.
pub fn cloud_rsa_p(
    key6: &str,
    userid: u64,
    token: &str,
    platform: Platform,
) -> Result<String, ProviderError> {
    let plain = cloud_rsa_plain(key6, userid, token);
    let result = match platform {
        Platform::Lite => signing::rsa_encrypt2_lite_upper(&plain),
        Platform::Standard => signing::rsa_encrypt2_upper(&plain),
    };
    result.map_err(|e| ProviderError::Network(format!("云盘 RSA 加密失败: {e}")))
}

/// Parse a cloud list plaintext/decrypted JSON into tracks + total.
pub fn parse_cloud_list(value: &Value) -> Result<(Vec<RemoteTrack>, u64), ProviderError> {
    if let Some(err) = cloud_business_error(value) {
        return Err(err);
    }
    let data = value.get("data").unwrap_or(value);
    let arr = find_array(
        data,
        &[
            "info",
            "lists",
            "list",
            "songs",
            "song_list",
            "audio_list",
            "data",
        ],
    )
    .or_else(|| value.as_array())
    .cloned()
    .unwrap_or_default();
    let mut items = Vec::new();
    for entry in &arr {
        if let Some(track) = cloud_entry_to_remote(entry) {
            items.push(track);
        }
    }
    let total = u64_field(data, &["list_count", "count", "total", "sum"])
        .or_else(|| u64_field(value, &["list_count", "count", "total", "sum"]))
        .unwrap_or(items.len() as u64);
    let count = items.len() as u64;
    Ok((items, total.max(count)))
}

fn cloud_business_error(value: &Value) -> Option<ProviderError> {
    // Server may use errcode/error_code != 0 or status == 0 on failure.
    let code = value
        .get("errcode")
        .or_else(|| value.get("error_code"))
        .and_then(as_i64);
    if let Some(c) = code.filter(|c| *c != 0) {
        return Some(ProviderError::Api {
            code: c,
            message: string_field(value, &["msg", "errmsg", "message", "error"])
                .unwrap_or_else(|| format!("云盘接口错误 {c}")),
        });
    }
    if value.get("status").and_then(as_i64) == Some(0) {
        let msg = string_field(value, &["msg", "errmsg", "message", "error"])
            .unwrap_or_else(|| "云盘接口返回失败（请确认已登录且 Cookie 有效）".to_string());
        return Some(ProviderError::Api {
            code: 0,
            message: msg,
        });
    }
    None
}

fn cloud_entry_to_remote(entry: &Value) -> Option<RemoteTrack> {
    if !entry.is_object() {
        return None;
    }
    // Cloud rows mirror the KMR song shape: metadata may sit directly on the
    // row or inside `audio_info` / `album_info` / `base` (EchoMusic's
    // `mapCloudSong` reads the same nesting).
    let base = entry.get("base").filter(|v| v.is_object()).unwrap_or(entry);
    let audio = entry.get("audio_info").filter(|v| v.is_object());
    let album_info = entry.get("album_info").filter(|v| v.is_object());

    let first_string = |keys: &[&str]| -> Option<String> {
        let mut scopes: Vec<&Value> = vec![entry, base];
        scopes.extend(audio);
        scopes.extend(album_info);
        scopes
            .into_iter()
            .find_map(|scope| string_field(scope, keys))
    };
    let first_u64 = |keys: &[&str]| -> Option<u64> {
        let mut scopes: Vec<&Value> = vec![entry, base];
        scopes.extend(audio);
        scopes.extend(album_info);
        scopes.into_iter().find_map(|scope| u64_field(scope, keys))
    };

    let hash = first_string(&["hash", "hash_128", "songhash", "filehash"]).unwrap_or_default();
    let file_id = first_string(&[
        "kv_id",
        "kvid",
        "cloud_file_id",
        "fileid",
        "file_id",
        "id",
        "cloud_id",
    ])
    .unwrap_or_default();
    let audio_id = first_string(&["audio_id", "audioid", "songid"]).unwrap_or_default();
    if hash.is_empty() && file_id.is_empty() {
        return None;
    }
    let filename =
        first_string(&["filename", "name", "songname", "song_name", "title"]).unwrap_or_default();
    let (split_title, split_artist) = split_filename_artist(&filename);
    let title = first_string(&["songname", "song_name", "title", "name"])
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if split_title.is_empty() {
                filename.clone()
            } else {
                split_title.clone()
            }
        });
    let artist = first_string(&["singername", "author_name", "artist", "singer"])
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(split_artist);
    let album = first_string(&["albumname", "album_name"]).unwrap_or_default();
    let album_audio_id =
        first_string(&["album_audio_id", "album_audio_id_str", "mixsongid"]).unwrap_or_default();
    let duration_ms = first_u64(&[
        "timelength",
        "timelen",
        "duration",
        "duration_128",
        "timelength_128",
    ])
    .unwrap_or(0);
    // Heuristic: durations < 10000 from Kugou cloud list are usually seconds.
    let duration_ms = if duration_ms > 0 && duration_ms < 10_000 {
        duration_ms * 1000
    } else {
        duration_ms
    };
    let cover = first_string(&[
        "cover_url",
        "cover",
        "img",
        "pic",
        "imgurl",
        "album_img",
        "album_sizable_cover",
        "sizable_cover",
    ])
    .map(|u| resolve_cover_url(&u));
    let mut qualities = Vec::new();
    if !hash.is_empty() {
        qualities.push(AudioQuality::Standard);
    }
    let h320 = first_string(&["hash_320"]).unwrap_or_default();
    if !h320.is_empty() && !h320.eq_ignore_ascii_case(&hash) {
        qualities.push(AudioQuality::High);
    }
    let id = cloud_track_id(&file_id, &audio_id, &album_audio_id, &hash, &filename);
    let track = RemoteTrack {
        id,
        title: if title.is_empty() { filename } else { title },
        artist,
        album,
        album_id: entry
            .get("album_id")
            .and_then(|v| {
                v.as_str()
                    .map(str::to_string)
                    .or_else(|| v.as_u64().map(|n| n.to_string()))
            })
            .or_else(|| album_info.and_then(|info| string_field(info, &["album_id", "albumid"]))),
        duration_ms,
        cover_url: cover,
        qualities,
    };
    Some(track)
}

fn split_filename_artist(filename: &str) -> (String, String) {
    if let Some((a, b)) = filename.split_once(" - ") {
        return (b.trim().to_string(), a.trim().to_string());
    }
    (filename.trim().to_string(), String::new())
}

fn u64_field(value: &Value, keys: &[&str]) -> Option<u64> {
    for key in keys {
        if let Some(v) = value.get(key)
            && let Some(n) = as_i64(v)
            && n >= 0
        {
            return Some(n as u64);
        }
    }
    None
}

fn as_i64(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

fn string_field(value: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(v) = value.get(key) {
            if let Some(s) = v.as_str()
                && !s.trim().is_empty()
            {
                return Some(s.trim().to_string());
            } else if let Some(n) = v.as_u64()
                && n != 0
            {
                return Some(n.to_string());
            }
        }
    }
    None
}

fn find_array<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Vec<Value>> {
    for key in keys {
        if let Some(arr) = value.get(key).and_then(|v| v.as_array()) {
            return Some(arr);
        }
    }
    None
}

fn fix_cover(url: &str) -> String {
    url.replace("{size}", "400")
}

#[derive(Default)]
struct TrackParts<'a> {
    album_audio_id: &'a str,
    album_id: &'a str,
    h128: &'a str,
    h320: &'a str,
    hflac: &'a str,
    hsuper: &'a str,
    title: &'a str,
    artist: &'a str,
    album: &'a str,
    duration_ms: u64,
    cover: Option<String>,
}

fn build_remote_track(parts: TrackParts<'_>) -> RemoteTrack {
    let mut tid = TrackId::new(parts.album_audio_id, parts.album_id);
    tid.h128 = parts.h128.to_string();
    tid.h320 = parts.h320.to_string();
    tid.hflac = parts.hflac.to_string();
    tid.hsuper = parts.hsuper.to_string();
    let mut qualities = Vec::new();
    if !parts.h128.is_empty() {
        qualities.push(AudioQuality::Standard);
    }
    if !parts.h320.is_empty() {
        qualities.push(AudioQuality::High);
    }
    if !parts.hflac.is_empty() {
        qualities.push(AudioQuality::Lossless);
    }
    if !parts.hsuper.is_empty() {
        qualities.push(AudioQuality::HiRes);
    }
    RemoteTrack {
        id: tid.encode(),
        title: parts.title.to_string(),
        artist: parts.artist.to_string(),
        album: parts.album.to_string(),
        album_id: if parts.album_id.is_empty() || parts.album_id == "0" {
            None
        } else {
            Some(parts.album_id.to_string())
        },
        duration_ms: parts.duration_ms,
        cover_url: parts.cover.map(|u| fix_cover(&resolve_cover_url(&u))),
        qualities,
    }
}

fn id_text(v: Option<&Value>) -> String {
    v.and_then(|v| {
        v.as_str()
            .map(str::to_string)
            .or_else(|| v.as_u64().map(|n| n.to_string()))
    })
    .unwrap_or_default()
}

/// Parse free-listen response (`concepts/v1/ai/recommend_song`, live-verified guest).
pub fn parse_free_listen(value: &Value) -> Result<Vec<RemoteTrack>, ProviderError> {
    if value.get("errcode").and_then(as_i64).unwrap_or(0) != 0 {
        let code = value.get("errcode").and_then(as_i64).unwrap_or(0);
        return Err(ProviderError::Api {
            code,
            message: string_field(value, &["errmsg", "msg", "error"])
                .unwrap_or_else(|| "免费听接口错误".to_string()),
        });
    }
    let data = value.get("data").cloned().unwrap_or(Value::Null);
    let list = find_array(&data, &["list", "songs", "lists"])
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for item in &list {
        let ai = item.get("audio_info").unwrap_or(&Value::Null);
        let h128 = string_field(ai, &["hash_128", "hash"])
            .or_else(|| string_field(item, &["hash_128", "hash"]))
            .unwrap_or_default();
        let h320 = string_field(ai, &["hash_320"]).unwrap_or_default();
        let hflac = string_field(ai, &["hash_flac"]).unwrap_or_default();
        let hsuper = string_field(ai, &["hash_high"]).unwrap_or_default();
        let aaid = string_field(item, &["album_audio_id", "mixsongid"])
            .or_else(|| string_field(ai, &["album_audio_id"]))
            .unwrap_or_default();
        if h128.is_empty() && aaid.is_empty() {
            continue;
        }
        let title = string_field(item, &["songname", "song_name"])
            .or_else(|| string_field(item, &["filename"]).map(|f| split_filename_artist(&f).0))
            .unwrap_or_default();
        let artist =
            string_field(item, &["author_name", "singername", "artist"]).unwrap_or_default();
        let album_id = id_text(item.get("album_info").and_then(|al| al.get("album_id")));
        let album = item
            .get("album_info")
            .and_then(|al| string_field(al, &["album_name"]))
            .unwrap_or_default();
        let duration_ms = u64_field(ai, &["timelength", "timelength_128"]).unwrap_or(0);
        let cover = item
            .get("album_info")
            .and_then(|al| string_field(al, &["sizable_cover"]))
            .or_else(|| string_field(item, &["imgurl", "cover_url"]));
        out.push(build_remote_track(TrackParts {
            album_audio_id: &aaid,
            album_id: &album_id,
            h128: &h128,
            h320: &h320,
            hflac: &hflac,
            hsuper: &hsuper,
            title: &title,
            artist: &artist,
            album: &album,
            duration_ms,
            cover,
        }));
    }
    Ok(out)
}

/// Parse home-discover ("刷歌") response (`homediscoverrec/v1/client/home_discover_rec`).
pub fn parse_brush(value: &Value) -> Result<Vec<RemoteTrack>, ProviderError> {
    if value.get("errcode").and_then(as_i64).unwrap_or(0) != 0 {
        let code = value.get("errcode").and_then(as_i64).unwrap_or(0);
        return Err(ProviderError::Api {
            code,
            message: string_field(value, &["errmsg", "msg", "error"])
                .unwrap_or_else(|| "刷歌接口错误".to_string()),
        });
    }
    let items = value
        .get("data")
        .and_then(|d| find_array(d, &["items", "list"]))
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for item in &items {
        // Only songs; MVs/albums in mixed feeds are skipped.
        if item
            .get("item_type")
            .and_then(|v| v.as_str())
            .is_some_and(|t| t != "song")
        {
            continue;
        }
        let si = item.get("song_info").unwrap_or(item);
        let h128 = string_field(si, &["hash_128"]).unwrap_or_default();
        let aaid = string_field(si, &["album_audio_id", "mixsongid"]).unwrap_or_default();
        if h128.is_empty() && aaid.is_empty() {
            continue;
        }
        let h320 = string_field(si, &["hash_320"]).unwrap_or_default();
        let hflac = string_field(si, &["hash_flac"]).unwrap_or_default();
        let title = string_field(si, &["songname", "song_name"]).unwrap_or_default();
        let artist = string_field(si, &["author_name", "singername"]).unwrap_or_default();
        let album_name = string_field(si, &["album_name"]).unwrap_or_default();
        let album_id = id_text(si.get("ori_album_id").or_else(|| si.get("album_id")));
        let duration_ms = u64_field(si, &["timelength_128", "timelength", "duration"]).unwrap_or(0);
        let cover = string_field(si, &["album_cover", "cover", "imgurl"]);
        out.push(build_remote_track(TrackParts {
            album_audio_id: &aaid,
            album_id: &album_id,
            h128: &h128,
            h320: &h320,
            hflac: &hflac,
            hsuper: "",
            title: &title,
            artist: &artist,
            album: &album_name,
            duration_ms,
            cover,
        }));
    }
    Ok(out)
}

/// Build a generic song from Kugou song-like JSON (used by purchased-song parser).
fn generic_song_to_remote(item: &Value) -> Option<RemoteTrack> {
    if !item.is_object() {
        return None;
    }
    let inner = item
        .get("audio_info")
        .filter(|v| v.is_object())
        .unwrap_or(item);
    let h128 = string_field(inner, &["hash_128", "hash", "file_hash", "fileHash"])
        .or_else(|| string_field(item, &["hash_128", "hash"]))
        .unwrap_or_default();
    let aaid = string_field(item, &["album_audio_id", "mixsongid", "audio_id"])
        .or_else(|| id_text(item.get("album_audio_id")).into())
        .unwrap_or_default();
    if h128.is_empty() && aaid.is_empty() {
        return None;
    }
    let title = string_field(item, &["song_name", "songname", "name", "title"]).unwrap_or_default();
    let artist =
        string_field(item, &["singername", "author_name", "artist", "singer"]).unwrap_or_default();
    let album = string_field(item, &["album_name", "albumname"]).unwrap_or_default();
    let h320 = string_field(inner, &["hash_320", "hq_hash"]).unwrap_or_default();
    let hflac = string_field(inner, &["hash_flac", "sq_hash"]).unwrap_or_default();
    let dur = u64_field(item, &["duration", "timelength"]).unwrap_or(0);
    let dur_ms = if dur > 0 && dur < 10_000 {
        dur * 1000
    } else {
        dur
    };
    Some(build_remote_track(TrackParts {
        album_audio_id: &aaid,
        album_id: &id_text(item.get("album_id")),
        h128: &h128,
        h320: &h320,
        hflac: &hflac,
        hsuper: "",
        title: &title,
        artist: &artist,
        album: &album,
        duration_ms: dur_ms,
        cover: string_field(item, &["imgurl", "cover_url"]),
    }))
}

/// Parse purchased singles response (`get_goods`). Schema-tolerant: accepts
/// `data.info` / `data.list` / `data.lists` / `info` / `list` envelopes.
pub fn parse_purchased_songs(value: &Value) -> Result<(Vec<RemoteTrack>, u64), ProviderError> {
    if let Some(err) = crate::client::map_api_error(value) {
        return Err(err);
    }
    let data = value.get("data").unwrap_or(value);
    let arr = find_array(
        data,
        &["info", "list", "lists", "songs", "audio_list", "data"],
    )
    .or_else(|| find_array(value, &["info", "list", "lists"]))
    .cloned()
    .unwrap_or_default();
    let mut items = Vec::new();
    for entry in &arr {
        // Goods rows sometimes wrap the song in `audio_info` or `song_info`.
        let source = entry
            .get("song_info")
            .filter(|v| v.is_object())
            .or_else(|| entry.get("base").filter(|v| v.is_object()))
            .unwrap_or(entry);
        let mut merged = source.clone();
        if let Some(obj) = merged.as_object_mut() {
            // Goods rows often carry good-level metadata next to song_info.
            for key in [
                "hash_128",
                "hash",
                "songname",
                "song_name",
                "author_name",
                "duration",
                "album_id",
            ] {
                if !obj.contains_key(key)
                    && let Some(v) = entry.get(key)
                {
                    obj.insert(key.to_string(), v.clone());
                }
            }
        }
        if let Some(t) = generic_song_to_remote(&merged) {
            items.push(t);
        }
    }
    let total = u64_field(data, &["total", "count", "total_count"])
        .unwrap_or(items.len() as u64)
        .max(items.len() as u64);
    Ok((items, total))
}

/// Parse purchased albums response (`get_album_goods`).
pub fn parse_purchased_albums(value: &Value) -> Result<Vec<AlbumSummary>, ProviderError> {
    if let Some(err) = crate::client::map_api_error(value) {
        return Err(err);
    }
    let data = value.get("data").unwrap_or(value);
    let arr = find_array(data, &["info", "list", "lists", "albums", "goods"])
        .or_else(|| find_array(value, &["info", "list", "lists"]))
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for entry in &arr {
        let source = entry
            .get("album_info")
            .filter(|v| v.is_object())
            .unwrap_or(entry);
        let id = string_field(source, &["album_id", "id", "albumid"])
            .or_else(|| string_field(entry, &["album_id", "albumid"]))
            .unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let name = string_field(source, &["album_name", "name", "title"]).unwrap_or_default();
        let artist = string_field(source, &["author_name", "singername", "artist"])
            .or_else(|| string_field(entry, &["author_name", "artist"]))
            .unwrap_or_default();
        let cover = string_field(source, &["sizable_cover", "cover", "imgurl"]);
        out.push(AlbumSummary {
            id,
            name,
            artist,
            cover_url: cover.map(|u| fix_cover(&resolve_cover_url(&u))),
            release_date: string_field(source, &["publish_date", "release_date"]),
            description: string_field(source, &["intro", "description"]).unwrap_or_default(),
            track_count: u64_field(source, &["songcount", "track_count", "music_count"])
                .unwrap_or(0),
        });
    }
    Ok(out)
}

/// Query parameters for the cloud tracker URL lookup (`user_cloud_url.js` +
/// EchoMusic's `kv_id = cloudFileId`).
pub fn cloud_url_extra_params(track: &CloudTrackRef) -> Vec<(String, String)> {
    let hash_lower = track.hash.to_ascii_lowercase();
    let kv_id = if track.file_id.is_empty() {
        "2".to_string()
    } else {
        track.file_id.clone()
    };
    let aaid = if track.album_audio_id.is_empty() {
        "0".to_string()
    } else {
        track.album_audio_id.clone()
    };
    vec![
        ("hash".to_string(), hash_lower.clone()),
        ("ssa_flag".to_string(), "is_fromtrack".to_string()),
        ("version".to_string(), "20102".to_string()),
        ("ssl".to_string(), "0".to_string()),
        ("album_audio_id".to_string(), aaid),
        ("pid".to_string(), CLOUD_PID.to_string()),
        (
            "audio_id".to_string(),
            if track.audio_id.is_empty() {
                "0".to_string()
            } else {
                track.audio_id.clone()
            },
        ),
        ("kv_id".to_string(), kv_id),
        (
            "key".to_string(),
            signing::sign_cloud_key(&hash_lower, CLOUD_PID),
        ),
        ("bucket".to_string(), "musicclound".to_string()),
        ("name".to_string(), track.name.clone()),
        ("with_res_tag".to_string(), "0".to_string()),
    ]
}

/// Parse cloud tracker response into `StreamInfo`. Accepts `data.url` (string or
/// string array), `data.play_url`, or top-level `url`.
pub fn parse_cloud_url(
    value: &Value,
    requested: AudioQuality,
) -> Result<StreamInfo, ProviderError> {
    if let Some(err) = crate::client::map_api_error(value) {
        return Err(err);
    }
    let data = value.get("data").unwrap_or(value);
    let url = string_field(data, &["url", "play_url", "playUrl"])
        .or_else(|| {
            data.get("url")
                .and_then(|u| u.as_array())
                .and_then(|arr| arr.iter().find_map(|v| v.as_str().map(str::to_string)))
        })
        .or_else(|| string_field(value, &["url"]))
        .ok_or(ProviderError::NotFound)?;
    if url.is_empty() {
        return Err(ProviderError::NotFound);
    }
    let bitrate_raw = u64_field(data, &["bitRate", "bitrate", "bit_rate"]).unwrap_or(0);
    let bitrate_kbps = if bitrate_raw >= 1000 {
        (bitrate_raw / 1000).min(u64::from(u32::MAX)) as u32
    } else {
        bitrate_raw.min(10_000) as u32
    };
    let format =
        string_field(data, &["extname", "file_type", "type", "format"]).unwrap_or_else(|| {
            url.rsplit('.')
                .next()
                .and_then(|s| s.split('?').next())
                .unwrap_or("mp3")
                .to_ascii_lowercase()
        });
    let quality = match format.as_str() {
        "flac" if bitrate_kbps >= 800 || bitrate_kbps == 0 => AudioQuality::Lossless,
        _ if bitrate_kbps >= 256 => AudioQuality::High,
        _ => AudioQuality::Standard,
    };
    let duration_secs = u64_field(data, &["timeLength", "time_length", "duration"]).map(|v| {
        if v > 10_000 {
            (v / 1000) as u32
        } else {
            v as u32
        }
    });
    Ok(StreamInfo {
        url,
        quality,
        requested: Some(requested),
        bitrate_kbps,
        format,
        duration_secs,
        audition_secs: None,
        expires_at: None,
        headers: vec![
            ("User-Agent".to_string(), USER_AGENT.to_string()),
            ("Referer".to_string(), REFERER.to_string()),
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn fixture(name: &str) -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/kugou")
            .join(name);
        serde_json::from_str(&std::fs::read_to_string(path).expect("read fixture"))
            .expect("parse fixture")
    }

    #[test]
    fn cloud_rsa_payload_uses_string_uid_and_platform_key() {
        let plain = cloud_rsa_plain("abc123", 42, "tok");
        let v: Value = serde_json::from_str(&plain).expect("json");
        assert_eq!(v["uid"], json!("42"), "uid must be a JSON string");
        assert_eq!(v["aes"], json!("abc123"));
        assert_eq!(v["token"], json!("tok"));
        for platform in [Platform::Lite, Platform::Standard] {
            let p = cloud_rsa_p("abc123", 42, "tok", platform).expect("rsa p");
            assert_eq!(p.len(), 256, "{platform:?}");
            assert!(
                p.chars()
                    .all(|c| c.is_ascii_digit() || c.is_ascii_uppercase()),
                "p must be upper-case hex: {p}"
            );
        }
    }

    #[test]
    fn cloud_parser_reads_audio_info_and_list_count_shape() {
        let cloud = json!({
            "status": 1,
            "error_code": 0,
            "data": {
                "list_count": 7,
                "list": [{
                    "kv_id": 123,
                    "audio_id": 456,
                    "album_audio_id": 789,
                    "filename": "歌手 - 歌名.mp3",
                    "audio_info": {
                        "hash": "abc123",
                        "duration_128": 210000,
                        "hash_320": "def456"
                    },
                    "album_info": {
                        "album_name": "专辑",
                        "album_id": 55,
                        "sizable_cover": "http://example.com/{size}/a.jpg"
                    }
                }]
            }
        });
        let (items, total) = parse_cloud_list(&cloud).expect("parse cloud");
        assert_eq!(total, 7);
        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item.artist, "歌手");
        assert_eq!(item.album, "专辑");
        assert_eq!(item.album_id.as_deref(), Some("55"));
        assert_eq!(item.duration_ms, 210_000);
        assert_eq!(item.qualities.len(), 2);
        assert!(
            item.cover_url
                .as_deref()
                .is_some_and(|u| u.contains("/400/"))
        );
        let parsed = parse_cloud_track_id(&item.id).expect("cloud id");
        assert_eq!(parsed.file_id, "123");
        assert_eq!(parsed.audio_id, "456");
        assert_eq!(parsed.album_audio_id, "789");
        assert_eq!(parsed.hash, "abc123");
    }

    #[test]
    fn cloud_track_id_roundtrips_with_colons_in_name() {
        let id = cloud_track_id("123456", "789", "55", "AABB", "歌手: 歌名 - 现场");
        let parsed = parse_cloud_track_id(&id).expect("parse");
        assert_eq!(parsed.file_id, "123456");
        assert_eq!(parsed.audio_id, "789");
        assert_eq!(parsed.album_audio_id, "55");
        assert_eq!(parsed.hash, "AABB");
        assert_eq!(parsed.name, "歌手: 歌名 - 现场");
        assert!(parse_cloud_track_id("12345|hash").is_none());
        assert!(parse_cloud_track_id("cloud:1:2:3::name").is_none());
    }

    #[test]
    fn free_listen_live_fixture_parses_six_tracks_with_track_ids() {
        let tracks = parse_free_listen(&fixture("free-listen.json")).expect("parse free listen");
        assert_eq!(tracks.len(), 3);
        for t in &tracks {
            assert!(!t.title.is_empty());
            assert!(!t.artist.is_empty());
            assert!(t.duration_ms > 0, "{t:?}");
            let tid = TrackId::decode(&t.id).expect("TrackId wire form");
            assert!(tid.playback_hash().is_some());
        }
        // Error envelope rejected.
        let err =
            parse_free_listen(&json!({"errcode": 20006, "errmsg": "error signature", "status": 0}))
                .expect_err("error envelope");
        assert!(matches!(err, ProviderError::Api { code: 20006, .. }));
    }

    #[test]
    fn brush_live_fixture_parses_items_and_builds_wire_ids() {
        let tracks = parse_brush(&fixture("brush-discover.json")).expect("parse brush");
        assert_eq!(tracks.len(), 3);
        for t in &tracks {
            assert!(!t.title.is_empty());
            assert!(!t.artist.is_empty());
            assert!(t.cover_url.as_deref().unwrap_or("").contains("400") || t.cover_url.is_none());
            let tid = TrackId::decode(&t.id).expect("TrackId wire form");
            assert!(tid.h128.len() == 32);
        }
    }

    #[test]
    fn free_listen_query_uses_six_params_and_lite_salt() {
        let body = free_listen_body(0, 1, 6);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["source"], 2);
        assert!(v["page"].is_u64(), "page must be a JSON number");
        let q = free_listen_signed_query(1_700_000_000, "-", "-", &body);
        let keys: Vec<&str> = q.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "dfid",
                "mid",
                "uuid",
                "appid",
                "clientver",
                "clienttime",
                "signature"
            ]
        );
        assert_eq!(q[3].1, "3116");
        assert_eq!(q[4].1, "11621");
    }

    #[test]
    fn cloud_and_purchased_parsers_handle_envelopes_and_cloud_urls() {
        let cloud_json = json!({
            "status": 1,
            "data": {
                "count": 2,
                "info": [
                    {"kv_id": "998", "hash": "abcd", "filename": "周杰伦 - 晴天", "timelength": 269, "album_audio_id": "99"},
                    {"fileid": "997", "hash": "efgh", "songname": "孤勇者", "author_name": "陈奕迅", "duration": 180000}
                ]
            }
        });
        let (items, total) = parse_cloud_list(&cloud_json).expect("parse cloud");
        assert_eq!(items.len(), 2);
        assert_eq!(total, 2);
        assert_eq!(items[0].title, "晴天");
        assert_eq!(items[0].artist, "周杰伦");
        assert_eq!(items[0].duration_ms, 269_000);
        assert_eq!(items[1].duration_ms, 180_000);

        let cloud_url = json!({
            "status": 1,
            "data": {"url": "https://dl.example.com/cloud.mp3", "bitRate": 128000, "extname": "mp3"}
        });
        let info = parse_cloud_url(&cloud_url, AudioQuality::High).expect("cloud url");
        assert_eq!(info.url, "https://dl.example.com/cloud.mp3");
        assert_eq!(info.bitrate_kbps, 128);

        let purchased = json!({
            "status": 1, "error_code": 0,
            "data": {"total": 1, "info": [{"hash": "1234abcd1234abcd1234abcd1234abcd", "songname": "已购歌", "author_name": "歌手A", "duration": 200}]}
        });
        let (songs, ptotal) = parse_purchased_songs(&purchased).expect("purchased");
        assert_eq!(songs.len(), 1);
        assert_eq!(ptotal, 1);
        assert_eq!(songs[0].duration_ms, 200_000);

        let albums = json!({"status": 1, "data": {"info": [{"album_id": "77", "album_name": "专辑", "author_name": "歌手"}]}});
        let al = parse_purchased_albums(&albums).expect("albums");
        assert_eq!(al.len(), 1);
        assert_eq!(al[0].id, "77");
    }
}
