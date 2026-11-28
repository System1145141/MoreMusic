//! Kugou Music provider: search, stream resolution, lyrics, albums, playlists and charts.

use std::collections::HashMap;
use std::sync::Mutex;

use mm_core::config::ProviderSettings;
use mm_core::provider::{
    AlbumDetail, AudioQuality, MusicProvider, PlaylistDetail, ProviderAccount, ProviderError,
    RankList, RemoteLyric, RemoteTrack, SearchPage, SearchRequest, StreamInfo,
};
use serde_json::{Value, json};

use crate::client::{
    DEFAULT_MID, HOST_GATEWAY, HOST_KRCS, HOST_OPENAPI, HOST_SEARCH, KugouClient, REFERER,
    USER_AGENT, map_api_error, now_secs,
};
use crate::lyric_codec;
use crate::models::{
    AlbumItem, AlbumSong, AlbumSongsData, Envelope, LyricDownload, LyricSearch, PlaylistItem,
    PlaylistSong, PlaylistSongsData, QualityCandidate, RankAudioData, RankListData, SearchData,
    TrackId, UrlItem,
};
use crate::signing::{self, APPID};

/// Router header the search host expects.
const ROUTER_SEARCH: &str = "complexsearch.kugou.com";
/// Router header for the tracker CDN that signs playable URLs.
const ROUTER_TRACKER: &str = "trackercdn.kugou.com";
/// Router header for the OpenAPI host (albums, charts).
const ROUTER_OPENAPI: &str = "openapi.kugou.com";
/// Router header for the playlist (pubsongs) endpoints.
const ROUTER_PUBSONGS: &str = "pubsongs.kugou.com";
/// Router header for the user center.
const ROUTER_USER: &str = "usercenter.kugou.com";

/// KG-TID required by the OpenAPI album endpoints.
const KG_TID_ALBUM: &str = "255";
/// KG-TID required by the OpenAPI chart endpoint.
const KG_TID_RANK: &str = "369";

/// Cover fields requested when loading an album.
const ALBUM_FIELDS: &str = "album_id,album_name,publish_date,sizable_cover,intro,language,is_publish,heat,type,quality,authors,exclusive,author_name,trans_param";

/// Page id the shipped client sends when resolving URLs.
const URL_PAGE_ID: &str = "151369488";
/// Page ids of the shipped client, sent verbatim.
const URL_PPAGE_ID: &str = "463467626,350369493,788954147";

/// Default search platform filter understood by the search endpoint.
pub const PLATFORM_ANDROID: &str = "AndroidFilter";

/// A resolved URL kept until its cache window elapses.
#[derive(Debug, Clone)]
struct CachedStream {
    info: StreamInfo,
    fetched_at: i64,
}

/// Kugou Music client implementing MusicProvider.
#[derive(Debug)]
pub struct KugouProvider {
    client: KugouClient,
    cache: Mutex<HashMap<String, CachedStream>>,
    page_size: u32,
    cache_secs: i64,
    platform: String,
}

impl KugouProvider {
    /// Build a provider from user settings.
    pub fn new(cfg: &ProviderSettings) -> Self {
        Self {
            client: KugouClient::new(cfg),
            cache: Mutex::new(HashMap::new()),
            page_size: cfg.page_size.max(1),
            cache_secs: cfg.stream_cache_secs.min(i64::MAX as u64) as i64,
            platform: PLATFORM_ANDROID.to_string(),
        }
    }

    /// Replace the platform filter used by search (AndroidFilter by default).
    pub fn with_platform(mut self, platform: &str) -> Self {
        if !platform.is_empty() {
            self.platform = platform.to_string();
        }
        self
    }

    /// The underlying HTTP client (useful for diagnostics).
    pub fn client(&self) -> &KugouClient {
        &self.client
    }

    fn page_size_for(&self, requested: u32) -> u32 {
        if requested == 0 {
            self.page_size
        } else {
            requested
        }
    }

    /// Signed GET returning a JSON value, with business failures mapped.
    fn get_signed(
        &self,
        base: &str,
        path: &str,
        router: Option<&str>,
        extra: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> Result<Value, ProviderError> {
        let url = self.client.signed_url(&format!("{base}{path}"), extra, b"");
        let value = self.client.get_json_with(&url, router, headers)?;
        match map_api_error(&value) {
            Some(err) => Err(err),
            None => Ok(value),
        }
    }

    /// Signed POST of one JSON value, serialized once so signature and body match.
    fn post_signed(
        &self,
        base: &str,
        path: &str,
        router: Option<&str>,
        extra: &[(&str, &str)],
        headers: &[(&str, &str)],
        body: &Value,
    ) -> Result<Value, ProviderError> {
        let text = serde_json::to_string(body)
            .map_err(|err| ProviderError::Decode(format!("请求序列化失败: {err}")))?;
        let url = self
            .client
            .signed_url(&format!("{base}{path}"), extra, text.as_bytes());
        let value = self
            .client
            .post_json_body_with(&url, router, &text, headers)?;
        match map_api_error(&value) {
            Some(err) => Err(err),
            None => Ok(value),
        }
    }

    /// Signed /v5/url call for one rendition hash.
    fn request_url(
        &self,
        hash: &str,
        album_audio_id: &str,
        album_id: &str,
        quality: AudioQuality,
        free_part: bool,
    ) -> Result<UrlItem, ProviderError> {
        let key = signing::sign_key(hash, DEFAULT_MID, 0, APPID);
        let free = if free_part { "1" } else { "0" };
        let wire = wire_quality(quality);
        let extra = [
            ("album_id", album_id),
            ("area_code", "1"),
            ("hash", hash),
            ("ssa_flag", "is_fromtrack"),
            ("version", "11430"),
            ("page_id", URL_PAGE_ID),
            ("quality", wire),
            ("album_audio_id", album_audio_id),
            ("behavior", "play"),
            ("pid", "2"),
            ("cmd", "26"),
            ("pidversion", "3001"),
            ("IsFreePart", free),
            ("ppage_id", URL_PPAGE_ID),
            ("cdnBackup", "1"),
            ("module", ""),
            ("clientver", "11430"),
            ("key", key.as_str()),
        ];
        let url = self
            .client
            .signed_url(&format!("{HOST_GATEWAY}/v5/url"), &extra, b"");
        let value = self.client.get_json(&url, Some(ROUTER_TRACKER))?;
        serde_json::from_value(value).map_err(decode_error)
    }

    /// Resolve one rendition into a playable stream.
    fn resolve_stream(
        &self,
        id: &TrackId,
        candidate: &QualityCandidate,
    ) -> Result<StreamInfo, ProviderError> {
        let hash = candidate.hash.to_ascii_lowercase();
        let album_audio_id = if id.album_audio_id.is_empty() {
            "0"
        } else {
            id.album_audio_id.as_str()
        };
        let album_id = if id.album_id.is_empty() {
            "0"
        } else {
            id.album_id.as_str()
        };
        // A free account often only receives the trial rendition: walk the
        // request shapes the official client uses until one yields a URL.
        let attempts = [
            (album_audio_id, album_id, false),
            (album_audio_id, album_id, true),
            ("0", "0", false),
            ("0", "0", true),
        ];
        let mut item = UrlItem::default();
        for (aaid, aid, free_part) in attempts {
            item = self.request_url(&hash, aaid, aid, candidate.quality, free_part)?;
            if item.is_playable() {
                break;
            }
        }
        if !item.is_playable() {
            return Err(url_item_error(&item, candidate.quality));
        }
        // The URLs endpoint reports bits per second while StreamInfo wants kbps.
        let reported = item.bit_rate.get();
        let bitrate = if reported == 0 {
            candidate.bitrate_kbps
        } else if reported >= 1000 {
            (reported / 1000).min(u64::from(u32::MAX)) as u32
        } else {
            reported.min(u64::from(u32::MAX)) as u32
        };
        let format = if item.ext_name.is_empty() {
            "mp3".to_string()
        } else {
            item.ext_name.as_str().to_ascii_lowercase()
        };
        if format == "mgg" {
            return Err(ProviderError::Unsupported(
                "该音质为加密格式 (mgg)，暂无法播放".to_string(),
            ));
        }
        let quality = actual_quality(&format, bitrate, candidate.quality);
        Ok(StreamInfo {
            url: item.url.to_string(),
            quality,
            bitrate_kbps: bitrate,
            format,
            expires_at: item.expires_at(),
            headers: vec![
                ("User-Agent".to_string(), USER_AGENT.to_string()),
                ("Referer".to_string(), REFERER.to_string()),
            ],
        })
    }

    /// Fetch one lyric payload by format.
    fn fetch_lyric_payload(
        &self,
        id: &str,
        accesskey: &str,
        fmt: &str,
    ) -> Result<String, ProviderError> {
        let extra = [
            ("ver", "1"),
            ("client", "android"),
            ("id", id),
            ("accesskey", accesskey),
            ("fmt", fmt),
            ("charset", "utf8"),
        ];
        let value = self.get_signed(HOST_KRCS, "/download", None, &extra, &[])?;
        let item: LyricDownload = serde_json::from_value(value).map_err(decode_error)?;
        if item.content.is_empty() {
            return Err(ProviderError::NotFound);
        }
        if fmt == "krc" {
            lyric_codec::decode_krc_b64(item.content.as_str())
        } else {
            lyric_codec::decode_lrc_b64(item.content.as_str())
        }
    }

    fn album_tracks(&self, album_id: &str) -> Result<Vec<RemoteTrack>, ProviderError> {
        let body = json!({
            "album_id": json_id(album_id),
            "is_buy": "",
            "page": 1,
            "pagesize": self.page_size,
        });
        let headers = [("kg-tid", KG_TID_ALBUM)];
        let value = self.post_signed(
            HOST_OPENAPI,
            "/v1/album_audio/lite",
            Some(ROUTER_OPENAPI),
            &[],
            &headers,
            &body,
        )?;
        let env: Envelope<AlbumSongsData> = serde_json::from_value(value).map_err(decode_error)?;
        Ok(env
            .data
            .unwrap_or_default()
            .songs
            .iter()
            .map(AlbumSong::to_remote)
            .collect())
    }

    fn playlist_tracks(&self, collection_id: &str) -> Result<Vec<RemoteTrack>, ProviderError> {
        let pagesize = self.page_size.to_string();
        let extra = [
            ("area_code", "1"),
            ("begin_idx", "0"),
            ("plat", "1"),
            ("type", "1"),
            ("mode", "1"),
            ("personal_switch", "1"),
            ("extend_fields", "abtags,hot_cmt,popularization"),
            ("pagesize", pagesize.as_str()),
            ("global_collection_id", collection_id),
        ];
        let value = self.get_signed(
            HOST_GATEWAY,
            "/pubsongs/v2/get_other_list_file_nofilt",
            Some(ROUTER_PUBSONGS),
            &extra,
            &[],
        )?;
        let env: Envelope<PlaylistSongsData> =
            serde_json::from_value(value).map_err(decode_error)?;
        Ok(env
            .data
            .unwrap_or_default()
            .songs
            .iter()
            .map(PlaylistSong::to_remote)
            .collect())
    }
}
impl MusicProvider for KugouProvider {
    fn id(&self) -> &'static str {
        "kugou"
    }

    fn display_name(&self) -> &'static str {
        "酷狗音乐"
    }

    fn search(&self, request: &SearchRequest) -> Result<SearchPage, ProviderError> {
        let page = request.page.max(1);
        let pagesize = self.page_size_for(request.page_size);
        let page_text = page.to_string();
        let pagesize_text = pagesize.to_string();
        let extra = [
            ("keyword", request.query.as_str()),
            ("page", page_text.as_str()),
            ("pagesize", pagesize_text.as_str()),
            ("platform", self.platform.as_str()),
            ("iscorrection", "1"),
            ("privilegefilter", "0"),
            ("area_code", "1"),
            ("dopicfull", "1"),
        ];
        let value = self.get_signed(
            HOST_SEARCH,
            "/v2/search/song",
            Some(ROUTER_SEARCH),
            &extra,
            &[],
        )?;
        let env: Envelope<SearchData> = serde_json::from_value(value).map_err(decode_error)?;
        let data = env.data.unwrap_or_default();
        let items: Vec<RemoteTrack> = data
            .lists
            .iter()
            .filter(|item| !item.track_id().is_hashless())
            .map(|item| item.to_remote())
            .collect();
        let total = data.total.get();
        let reported_page = if data.page.get() == 0 {
            u64::from(page)
        } else {
            data.page.get()
        };
        let has_more = reported_page * u64::from(pagesize) < total;
        Ok(SearchPage {
            items,
            total,
            page: reported_page.min(u64::from(u32::MAX)) as u32,
            has_more,
        })
    }

    fn stream(&self, id: &str, quality: AudioQuality) -> Result<StreamInfo, ProviderError> {
        let key = cache_key(id, quality);
        let now = now_secs();
        if let Ok(map) = self.cache.lock()
            && let Some(entry) = map.get(&key)
            && is_fresh(entry.fetched_at, now, self.cache_secs)
        {
            return Ok(entry.info.clone());
        }
        let track = TrackId::decode(id)
            .ok_or_else(|| ProviderError::Unsupported(format!("无法识别的歌曲 id: {id}")))?;
        let candidates = track.candidates(quality);
        if candidates.is_empty() {
            return Err(ProviderError::Unsupported(format!(
                "该歌曲没有 {} 音质资源",
                quality.label()
            )));
        }
        let mut last_error = None;
        for candidate in &candidates {
            match self.resolve_stream(&track, candidate) {
                Ok(info) => {
                    self.remember(&key, &info, now);
                    return Ok(info);
                }
                Err(err) => last_error = Some(err),
            }
        }
        Err(last_error.unwrap_or(ProviderError::NotFound))
    }

    fn lyric(&self, id: &str) -> Result<RemoteLyric, ProviderError> {
        let track = TrackId::decode(id)
            .ok_or_else(|| ProviderError::Unsupported(format!("无法识别的歌曲 id: {id}")))?;
        let hash = track
            .playback_hash()
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if hash.is_empty() {
            return Err(ProviderError::Unsupported(
                "歌曲缺少 hash，无法搜索歌词".to_string(),
            ));
        }
        let mut pairs: Vec<(String, String)> = vec![
            ("appid".to_string(), APPID.to_string()),
            ("clientver".to_string(), signing::CLIENTVER.to_string()),
            ("hash".to_string(), hash),
            ("lrctxt".to_string(), "1".to_string()),
            ("man".to_string(), "no".to_string()),
        ];
        if !track.album_audio_id.is_empty() {
            pairs.push(("album_audio_id".to_string(), track.album_audio_id.clone()));
        }
        let url = format!("{HOST_KRCS}/search?{}", crate::client::encode_pairs(&pairs));
        let value = self.client.get_json(&url, None)?;
        let search: LyricSearch = serde_json::from_value(value).map_err(decode_error)?;
        if search.status.get() != 200 {
            return Err(ProviderError::NotFound);
        }
        let candidate = search
            .candidates
            .iter()
            .find(|item| !item.accesskey.is_empty() && !item.id.is_empty())
            .ok_or(ProviderError::NotFound)?;
        let lyric_id = candidate.id.to_string();
        let accesskey = candidate.accesskey.to_string();
        let krc_error = match self.fetch_lyric_payload(&lyric_id, &accesskey, "krc") {
            Ok(text) if !text.trim().is_empty() => {
                return Ok(RemoteLyric {
                    lrc: None,
                    krc: Some(text),
                    translation: None,
                });
            }
            Ok(_) => ProviderError::NotFound,
            Err(err) => err,
        };
        match self.fetch_lyric_payload(&lyric_id, &accesskey, "lrc") {
            Ok(text) if !text.trim().is_empty() => Ok(RemoteLyric {
                lrc: Some(text),
                krc: None,
                translation: None,
            }),
            Ok(_) => Err(krc_error),
            Err(err) => Err(err),
        }
    }

    fn album(&self, id: &str) -> Result<AlbumDetail, ProviderError> {
        let body = json!({
            "data": [{ "album_id": json_id(id) }],
            "is_buy": 0,
            "fields": ALBUM_FIELDS,
        });
        let headers = [("kg-tid", KG_TID_ALBUM)];
        let value = self.post_signed(
            HOST_OPENAPI,
            "/kmr/v2/albums",
            Some(ROUTER_OPENAPI),
            &[],
            &headers,
            &body,
        )?;
        let env: Envelope<Vec<AlbumItem>> = serde_json::from_value(value).map_err(decode_error)?;
        let item = env
            .data
            .unwrap_or_default()
            .into_iter()
            .next()
            .ok_or(ProviderError::NotFound)?;
        let tracks = self.album_tracks(id).unwrap_or_default();
        Ok(item.to_detail(tracks))
    }

    fn playlist(&self, id: &str) -> Result<PlaylistDetail, ProviderError> {
        let body = json!({
            "data": [{ "global_collection_id": id }],
            "userid": 0,
            "token": "",
        });
        let value = self.post_signed(
            HOST_GATEWAY,
            "/v3/get_list_info",
            Some(ROUTER_PUBSONGS),
            &[],
            &[],
            &body,
        )?;
        let env: Envelope<Vec<PlaylistItem>> =
            serde_json::from_value(value).map_err(decode_error)?;
        let item = env
            .data
            .unwrap_or_default()
            .into_iter()
            .next()
            .ok_or(ProviderError::NotFound)?;
        let tracks = self.playlist_tracks(id).unwrap_or_default();
        Ok(item.to_detail(tracks))
    }

    fn ranks(&self) -> Result<Vec<RankList>, ProviderError> {
        let extra = [("plat", "2"), ("withsong", "0"), ("parentid", "0")];
        let value = self.get_signed(HOST_GATEWAY, "/ocean/v6/rank/list", None, &extra, &[])?;
        let env: Envelope<RankListData> = serde_json::from_value(value).map_err(decode_error)?;
        Ok(env
            .data
            .unwrap_or_default()
            .info
            .iter()
            .map(|item| item.to_rank_list())
            .collect())
    }

    fn rank_songs(&self, id: &str) -> Result<Vec<RemoteTrack>, ProviderError> {
        let (rank_id, rank_cid) = split_rank_id(id);
        let body = json!({
            "show_portrait_mv": 1,
            "show_type_total": 1,
            "filter_original_remarks": 1,
            "area_code": 1,
            "pagesize": self.page_size,
            "rank_cid": json_id(&rank_cid),
            "type": 1,
            "page": 1,
            "rank_id": json_id(&rank_id),
        });
        let headers = [("kg-tid", KG_TID_RANK)];
        let extra = [("plat", "2")];
        let value = self.post_signed(
            HOST_OPENAPI,
            "/kmr/v2/rank/audio",
            Some(ROUTER_OPENAPI),
            &extra,
            &headers,
            &body,
        )?;
        let env: Envelope<RankAudioData> = serde_json::from_value(value).map_err(decode_error)?;
        Ok(env
            .data
            .unwrap_or_default()
            .songlist
            .iter()
            .map(|song| song.to_remote())
            .collect())
    }

    fn account(&self) -> Result<ProviderAccount, ProviderError> {
        let cookie = self.client.cookie().unwrap_or("").to_string();
        let userid = cookie_value(&cookie, "userid");
        let token = cookie_value(&cookie, "token");
        let (Some(userid), Some(token)) = (userid, token) else {
            return Ok(ProviderAccount {
                logged_in: false,
                nickname: None,
                vip: false,
            });
        };
        let now = now_secs();
        let plain = json!({ "token": token, "clienttime": now }).to_string();
        let sealed = signing::rsa_encrypt2_upper(&plain)
            .map_err(|err| ProviderError::Unsupported(format!("RSA 加密失败: {err}")))?;
        let body = json!({
            "visit_time": now,
            "usertype": 1,
            "p": sealed,
            "userid": json_id(&userid),
        });
        let value = self.post_signed(
            HOST_GATEWAY,
            "/v3/get_my_info",
            Some(ROUTER_USER),
            &[("plat", "1")],
            &[],
            &body,
        )?;
        let data = value.get("data").cloned().unwrap_or(Value::Null);
        if data.is_null() {
            return Err(ProviderError::Auth("酷狗登录状态无效或已过期".to_string()));
        }
        let nickname = data
            .get("nickname")
            .and_then(Value::as_str)
            .or_else(|| data.get("user_name").and_then(Value::as_str))
            .map(str::to_string);
        let vip = data
            .get("vip_type")
            .and_then(Value::as_i64)
            .map(|kind| kind > 0)
            .unwrap_or(false)
            || data.get("is_vip").and_then(Value::as_bool).unwrap_or(false);
        Ok(ProviderAccount {
            logged_in: true,
            nickname,
            vip,
        })
    }
}

impl KugouProvider {
    /// Store one resolved URL when caching is enabled.
    fn remember(&self, key: &str, info: &StreamInfo, now: i64) {
        if self.cache_secs <= 0 {
            return;
        }
        if let Ok(mut map) = self.cache.lock() {
            map.retain(|_, entry| is_fresh(entry.fetched_at, now, self.cache_secs));
            map.insert(
                key.to_string(),
                CachedStream {
                    info: info.clone(),
                    fetched_at: now,
                },
            );
        }
    }
}

/// Quality token the URL endpoint understands.
fn wire_quality(quality: AudioQuality) -> &'static str {
    match quality {
        AudioQuality::Standard => "128",
        AudioQuality::High => "320",
        AudioQuality::Lossless => "flac",
        AudioQuality::HiRes => "high",
    }
}

/// Numeric JSON when the id is digits, string otherwise (the OpenAPI host mixes both).
fn json_id(id: &str) -> Value {
    match id.parse::<i64>() {
        Ok(number) => json!(number),
        Err(_) => json!(id),
    }
}

/// One cache key per (song, quality) pair.
fn cache_key(id: &str, quality: AudioQuality) -> String {
    format!("{id}#{}", quality.as_str())
}

/// Whether a cached stream is still inside its cache window.
fn is_fresh(fetched_at: i64, now: i64, ttl_secs: i64) -> bool {
    if ttl_secs <= 0 {
        return false;
    }
    now.saturating_sub(fetched_at) < ttl_secs
}

/// Turn a failed URL response into a provider error, keeping the service text.
fn url_item_error(item: &UrlItem, want: AudioQuality) -> ProviderError {
    let message = if !item.errmsg.is_empty() {
        item.errmsg.to_string()
    } else if !item.error.is_empty() {
        item.error.to_string()
    } else if item.fail_process.get() != 0 {
        format!(
            "未能获取 {} 音质的播放地址 (fail_process={})",
            want.label(),
            item.fail_process.get()
        )
    } else {
        format!("未能获取 {} 音质的播放地址", want.label())
    };
    let code = item.errcode.as_str().trim().parse::<i64>().unwrap_or(0);
    if code != 0 {
        return ProviderError::Api { code, message };
    }
    ProviderError::Unsupported(message)
}

/// Quality actually delivered, which is often lower than the one requested
/// (free accounts receive the 128 kbps rendition or a trial clip).
fn actual_quality(format: &str, bitrate_kbps: u32, requested: AudioQuality) -> AudioQuality {
    match format {
        "flac" => match bitrate_kbps {
            0..=999 => AudioQuality::Lossless,
            _ => AudioQuality::HiRes,
        },
        "mp3" | "m4a" | "aac" | "ogg" => match bitrate_kbps {
            300.. => AudioQuality::High,
            _ => AudioQuality::Standard,
        },
        _ => requested,
    }
}

/// Split a chart id of the form rankid|rank_cid.
fn split_rank_id(id: &str) -> (String, String) {
    match id.split_once('|') {
        Some((rank, cid)) if !cid.is_empty() => (rank.to_string(), cid.to_string()),
        Some((rank, _)) => (rank.to_string(), "0".to_string()),
        None => (id.to_string(), "0".to_string()),
    }
}

/// Read one value out of a Cookie header.
fn cookie_value(cookie: &str, key: &str) -> Option<String> {
    cookie.split(';').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        let name = name.trim();
        if name == key {
            let value = value.trim();
            if value.is_empty() {
                None
            } else {
                Some(value.to_string())
            }
        } else {
            None
        }
    })
}

fn decode_error(err: serde_json::Error) -> ProviderError {
    ProviderError::Decode(format!("解析响应失败: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_core::provider::ProviderError;
    use serde_json::json;

    fn provider() -> KugouProvider {
        KugouProvider::new(&ProviderSettings::default())
    }

    macro_rules! fixture {
        ($name:literal) => {
            serde_json::from_str(include_str!(concat!("../../../fixtures/kugou/", $name)))
                .expect("fixture json")
        };
    }

    #[test]
    fn search_fixture_maps_to_remote_tracks() {
        let env: Envelope<SearchData> =
            serde_json::from_value(fixture!("search-song.json")).expect("envelope");
        let data = env.data.expect("data");
        assert_eq!(data.total.get(), 480);
        assert_eq!(data.lists.len(), 2);
        let track = data.lists[0].to_remote();
        assert_eq!(track.title, "发如雪");
        assert_eq!(track.artist, "周杰伦");
        assert_eq!(track.album, "十一月的萧邦");
        assert_eq!(track.album_id.as_deref(), Some("958909"));
        assert_eq!(track.duration_ms, 299_000);
        assert!(track.cover_url.is_some());
        assert!(track.qualities.contains(&AudioQuality::Standard));
        assert!(track.qualities.contains(&AudioQuality::High));
        assert!(track.qualities.contains(&AudioQuality::Lossless));
        assert!(!track.qualities.contains(&AudioQuality::HiRes));
        let decoded = TrackId::decode(&track.id).expect("track id");
        assert_eq!(decoded.album_audio_id, "32029513");
        assert_eq!(decoded.album_id, "958909");
        assert_eq!(
            decoded.h128.to_ascii_uppercase(),
            "1F7E7659B9FFF4FB6F71562A61BBC25F"
        );
    }

    #[test]
    fn search_page_marks_more_pages() {
        let env: Envelope<SearchData> =
            serde_json::from_value(fixture!("search-song.json")).expect("envelope");
        let data = env.data.expect("data");
        let reported = data.page.get();
        let has_more = reported * 2_u64 < data.total.get();
        assert!(has_more, "480 results over pages of 2 means more pages");
    }

    #[test]
    fn url_fixture_is_playable_with_expiry() {
        let item: UrlItem = serde_json::from_value(fixture!("url-128.json")).expect("url item");
        assert!(item.is_playable());
        assert_eq!(item.ext_name.as_str(), "mp3");
        assert!(item.url.as_str().starts_with("http://"));
        assert_eq!(item.backup_url.len(), 1);
        assert_eq!(item.expires_at(), Some(1_795_883_460));
    }

    #[test]
    fn paywalled_url_is_unsupported_with_service_text() {
        let item: UrlItem =
            serde_json::from_value(json!({ "status": 2, "error": "付费歌曲" })).expect("item");
        assert!(!item.is_playable());
        match url_item_error(&item, AudioQuality::Lossless) {
            ProviderError::Unsupported(message) => assert_eq!(message, "付费歌曲"),
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn url_signature_error_keeps_code_and_text() {
        let value = json!({ "errcode": "20006", "errmsg": "err signature" });
        match map_api_error(&value) {
            Some(ProviderError::Api { code, message }) => {
                assert_eq!(code, 20006);
                assert_eq!(message, "err signature");
            }
            other => panic!("unexpected mapping: {other:?}"),
        }
    }

    #[test]
    fn cache_window_is_respected() {
        assert!(is_fresh(100, 200, 600));
        assert!(!is_fresh(100, 800, 600));
        assert!(!is_fresh(100, 100, 0));
        assert_eq!(cache_key("abc", AudioQuality::High), "abc#high");
    }

    #[test]
    fn guest_account_needs_no_network() {
        let account = provider().account().expect("account");
        assert!(!account.logged_in);
        assert!(account.nickname.is_none());
        assert!(!account.vip);
    }

    #[test]
    fn rank_and_cookie_helpers_split_ids() {
        assert_eq!(
            split_rank_id("8888|196528"),
            ("8888".to_string(), "196528".to_string())
        );
        assert_eq!(split_rank_id("8888"), ("8888".to_string(), "0".to_string()));
        assert_eq!(
            cookie_value("userid=123456; token=abcdef; ", "token").as_deref(),
            Some("abcdef")
        );
        assert_eq!(cookie_value("token=;", "token"), None);
        assert_eq!(cookie_value("", "token"), None);
    }

    #[test]
    fn album_fixture_builds_detail() {
        let env: Envelope<Vec<AlbumItem>> =
            serde_json::from_value(fixture!("album.json")).expect("envelope");
        let item = env.data.expect("data").into_iter().next().expect("album");
        let detail = item.to_detail(Vec::new());
        assert_eq!(detail.id, "958909");
        assert!(detail.name.contains("萧邦"));
        assert!(detail.cover_url.is_some());
        assert!(detail.release_date.is_some());
    }

    #[test]
    fn album_songs_fixture_maps_to_tracks() {
        let env: Envelope<AlbumSongsData> =
            serde_json::from_value(fixture!("album-songs.json")).expect("envelope");
        let data = env.data.expect("data");
        assert_eq!(data.songs.len(), 2);
        let track = data.songs[0].to_remote();
        assert!(!track.title.is_empty());
        let decoded = TrackId::decode(&track.id).expect("id");
        assert!(!decoded.h128.is_empty());
        assert!(!decoded.album_audio_id.is_empty());
    }

    #[test]
    fn rank_list_fixture_yields_composite_ids() {
        let env: Envelope<RankListData> =
            serde_json::from_value(fixture!("rank-list.json")).expect("envelope");
        let data = env.data.expect("data");
        assert!(data.info.len() >= 2);
        let list = data.info[0].to_rank_list();
        assert!(list.id.contains('|'));
        assert!(!list.name.is_empty());
        assert!(list.cover_url.is_some());
        assert_eq!(list.update_frequency, "每日更新");
    }

    #[test]
    fn rank_audio_fixture_maps_to_tracks() {
        let env: Envelope<RankAudioData> =
            serde_json::from_value(fixture!("rank-audio.json")).expect("envelope");
        let songs = env.data.expect("data").songlist;
        assert!(!songs.is_empty());
        let track = songs[0].to_remote();
        assert!(!track.title.is_empty());
        assert!(!track.qualities.is_empty());
    }

    #[test]
    fn lyric_search_fixture_exposes_candidates() {
        let search: LyricSearch =
            serde_json::from_value(fixture!("lyric-search.json")).expect("lyric search");
        assert_eq!(search.status.get(), 200);
        let candidate = search.candidates.first().expect("candidate");
        assert!(!candidate.id.is_empty());
        assert!(!candidate.accesskey.is_empty());
    }

    #[test]
    fn wire_quality_matches_endpoint_tokens() {
        assert_eq!(wire_quality(AudioQuality::Standard), "128");
        assert_eq!(wire_quality(AudioQuality::High), "320");
        assert_eq!(wire_quality(AudioQuality::Lossless), "flac");
        assert_eq!(wire_quality(AudioQuality::HiRes), "high");
    }

    #[test]
    fn track_id_round_trips_through_provider_id() {
        let id = TrackId::new("32029513", "958909")
            .with(AudioQuality::Standard, "aaa")
            .with(AudioQuality::High, "bbb")
            .with(AudioQuality::Lossless, "ccc");
        let encoded = id.encode();
        assert_eq!(encoded.matches('|').count(), 5);
        let decoded = TrackId::decode(&encoded).expect("decode");
        assert_eq!(decoded.h320, "bbb");
        let picked = decoded.candidates(AudioQuality::High);
        assert_eq!(picked[0].quality, AudioQuality::High);
        assert_eq!(picked[0].hash, "bbb");
        assert!(TrackId::decode("zzz").is_none());
        assert!(TrackId::default().is_hashless());
    }

    #[test]
    #[ignore = "hits the live Kugou API"]
    fn live_search_and_stream_smoke() {
        let provider = provider();
        let page = player_search(&provider, "晴天");
        assert!(!page.items.is_empty(), "live search returned nothing");
        let first = &page.items[0];
        match provider.stream(&first.id, AudioQuality::Standard) {
            Ok(info) => {
                assert!(info.url.starts_with("http"));
                assert!(info.bitrate_kbps > 0);
                assert!(info.expires_at.is_some());
            }
            Err(err) => eprintln!("stream unavailable for {}: {err:?}", first.title),
        }
        let free = "b529ac4852b0262f39e2a3332e3be436";
        let info = provider
            .stream(free, AudioQuality::Standard)
            .expect("free rendition resolves");
        assert!(info.url.starts_with("http"));
        assert!(info.expires_at.is_some());
        assert!(
            (1..=2000).contains(&info.bitrate_kbps),
            "kbps value: {}",
            info.bitrate_kbps
        );
        eprintln!(
            "free stream: {} kbps {} {}",
            info.bitrate_kbps, info.format, info.url
        );
    }

    #[test]
    fn delivered_quality_follows_the_container() {
        assert_eq!(
            actual_quality("mp3", 128, AudioQuality::HiRes),
            AudioQuality::Standard
        );
        assert_eq!(
            actual_quality("mp3", 320, AudioQuality::Lossless),
            AudioQuality::High
        );
        assert_eq!(
            actual_quality("flac", 999, AudioQuality::Standard),
            AudioQuality::Lossless
        );
        assert_eq!(
            actual_quality("flac", 1500, AudioQuality::Standard),
            AudioQuality::HiRes
        );
        assert_eq!(
            actual_quality("mgg", 128, AudioQuality::High),
            AudioQuality::High
        );
    }

    fn player_search(provider: &KugouProvider, query: &str) -> SearchPage {
        let request = SearchRequest::new(query);
        provider.search(&request).expect("live search")
    }
}
