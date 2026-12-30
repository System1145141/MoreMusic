//! Kugou Music provider: search, stream resolution, lyrics, albums, playlists and charts.

use std::collections::HashMap;
use std::sync::Mutex;

use mm_core::account::{AuthMaterial, now_millis};
use mm_core::config::ProviderSettings;
use mm_core::provider::{
    AlbumDetail, AlbumSummary, ArtistDetail, ArtistSummary, AudioQuality, CategorySearchPage,
    CategorySearchRequest, CommentPage, CommentReplyRequest, CommentSort, FmFeedback, LyricRequest,
    LyricSearchCandidate, MusicProvider, MvDetail, MvSummary, PlaylistDetail, ProviderAccount,
    ProviderError, RankList, RemoteLyric, RemoteTrack, SearchCategory, SearchHit, SearchPage,
    SearchRequest, StreamInfo,
};
use serde_json::{Value, json};

use crate::auth::LoginClient;
use crate::client::{
    DEFAULT_MID, HOST_GATEWAY, HOST_KRCS, HOST_OPENAPI, HOST_SEARCH, KugouClient, REFERER,
    USER_AGENT, map_api_error, now_secs, write_ack_error,
};
use crate::lyric_codec;
use crate::lyric_match::pick_candidate as pick_lyric_candidate;
use crate::models::{
    AlbumItem, AlbumSearchData, AlbumSong, AlbumSongsData, AllSearchSlice, ArtistAlbumItem,
    ArtistDetailItem, ArtistListData, ArtistSearchData, CloudPlaylistRef, CloudSong,
    CloudSongsData, DirectList, Envelope, FmData, LyricCandidate, LyricDownload, LyricSearch,
    MvDetailItem, MvForSongItem, MvSearchData, PlaylistItem, PlaylistSearchData, PlaylistSong,
    PlaylistSongsData, QualityCandidate, RankAudioData, RankListData, RawCommentPage, SearchData,
    SongListData, TopAlbumData, TopPlaylistData, TrackId, UrlItem, UserPlaylistsData, WebSong,
    merge_all_search_page, quality_rank, resolve_cover_url, search_page,
};
use crate::signing;

/// Router header the search host expects.
const ROUTER_SEARCH: &str = "complexsearch.kugou.com";
/// Router header for the tracker CDN that signs playable URLs.
const ROUTER_TRACKER: &str = "trackercdn.kugou.com";
/// Router header for the OpenAPI host (albums, charts).
const ROUTER_OPENAPI: &str = "openapi.kugou.com";
/// Router header for the playlist (pubsongs) endpoints.
const ROUTER_PUBSONGS: &str = "pubsongs.kugou.com";
/// Router header for the concept-version cloud playlist endpoint.
const ROUTER_CLOUDLIST: &str = "cloudlist.service.kugou.com";
/// Router header for recommended playlists.
const ROUTER_SPECIAL_REC: &str = "specialrec.service.kugou.com";
/// Router header for daily recommendations.
const ROUTER_EVERYDAY: &str = "everydayrec.service.kugou.com";
/// Router header for personal FM.
const ROUTER_PERSNFM: &str = "persnfm.service.kugou.com";
/// Router header for MV detail.
const ROUTER_KMR_VIDEO: &str = "kmr.service.kugou.com";
/// Plaintext fallback host for the newest-comment rank endpoint. HTTPS is
/// always tried first (see [`newest_comment_hosts`]).
const HOST_COMMENT_SERVICE: &str = "http://m.comment.service.kugou.com";
/// Fixed comment pool code the web/app clients send.
const MUSIC_COMMENT_CODE: &str = "fc4be23b4e972707f36b8a828a93ba8a";
/// Static device token the official client sends with personal FM requests.
const FM_FAKEM: &str = "ca981cfc583a4c37f28d2d49000013c16a0a";
/// Page size used when a comment page request leaves it unspecified.
const COMMENT_PAGE_SIZE: u32 = 30;
/// How many hits each category contributes to the 综合 (All) view.
const ALL_SEARCH_PER_CATEGORY: usize = 4;
/// `total_ver` the concept build sends with `/v7/get_all_list`.
const USER_PLAYLIST_TOTAL_VER: u64 = 979;
/// Page size used when walking the account's playlists.
const USER_PLAYLIST_PAGE_SIZE: u32 = 30;
/// Hard cap on that walk (10 x 30 = 300 playlists): a server that keeps
/// claiming another page must not hang the provider worker.
const USER_PLAYLIST_MAX_PAGES: u32 = 10;
/// Page size of the playlist track walks; the cloud endpoint caps at 300.
const PLAYLIST_TRACK_PAGE_SIZE: u32 = 300;
/// Hard cap on a track walk (20 x 300 = 6000 songs).
const PLAYLIST_TRACK_MAX_PAGES: u32 = 20;
/// KG-TID required by the OpenAPI album endpoints.
const KG_TID_ALBUM: &str = "255";
/// KG-TID required by the OpenAPI chart endpoint.
const KG_TID_RANK: &str = "369";
/// How far a lyric candidate's length may drift from the track's own before it
/// is rejected as a different rendition.
const LYRIC_TOLERANCE_MS: u64 = 5_000;

/// Cover fields requested when loading an album.
const ALBUM_FIELDS: &str = "album_id,album_name,publish_date,sizable_cover,intro,language,is_publish,heat,type,quality,authors,exclusive,author_name,trans_param";

/// Default search platform filter understood by the search endpoint.
pub const PLATFORM_ANDROID: &str = "AndroidFilter";

/// Body of one `/v7/get_all_list` page.
///
/// Field for field what the concept build sends; the token also travels in the
/// query, which the reference client does as well.
fn user_playlist_body(userid: u64, token: &str, page: u32) -> Value {
    json!({
        "userid": userid,
        "token": token,
        "total_ver": USER_PLAYLIST_TOTAL_VER,
        "type": 2,
        "page": page,
        "pagesize": USER_PLAYLIST_PAGE_SIZE,
    })
}

/// A resolved URL kept until its cache window elapses.
#[derive(Debug, Clone)]
struct CachedStream {
    info: StreamInfo,
    fetched_at: i64,
}

/// Cursor echoed across personal-FM requests of one session.
#[derive(Debug, Clone, Default)]
struct FmCursor {
    cur_mark: String,
}

/// Kugou Music client implementing MusicProvider.
#[derive(Debug)]
pub struct KugouProvider {
    client: KugouClient,
    cache: Mutex<HashMap<String, CachedStream>>,
    /// Serialises token refreshes so concurrent callers refresh at most once.
    refresh_lock: Mutex<()>,
    /// Personal-FM session cursor (reset by [`MusicProvider::fm_reset`]).
    fm: Mutex<FmCursor>,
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
            refresh_lock: Mutex::new(()),
            fm: Mutex::new(FmCursor::default()),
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

    /// Query parameters of one /v5/url request.
    ///
    /// The base parameters (appid/clientver/device/session) are added by the
    /// signer; everything here is endpoint-specific. `clientver` and `version`
    /// deliberately come from the platform: a literal here would override the
    /// platform value (extra parameters win over base ones) and silently turn a
    /// `platform = "standard"` install back into the concept build.
    fn url_query(
        &self,
        hash: &str,
        album_audio_id: &str,
        album_id: &str,
        quality: AudioQuality,
        free_part: bool,
    ) -> Vec<(String, String)> {
        let platform = self.client.platform();
        let page_id = platform.page_id().to_string();
        let ppage_id = platform.ppage_ids().to_string();
        let pid = platform.pid().to_string();
        let clientver = platform.clientver().to_string();
        let device = self.client.device();
        let mid = if device.mid.is_empty() {
            DEFAULT_MID
        } else {
            device.mid.as_str()
        };
        let userid = self.client.auth().map(|auth| auth.userid).unwrap_or(0);
        let key = signing::sign_key_with_salt(
            hash,
            mid,
            userid,
            platform.appid(),
            platform.sign_key_salt(),
        );
        let free = if free_part { "1" } else { "0" };
        vec![
            ("album_id".to_string(), album_id.to_string()),
            ("area_code".to_string(), "1".to_string()),
            ("hash".to_string(), hash.to_string()),
            ("ssa_flag".to_string(), "is_fromtrack".to_string()),
            ("version".to_string(), clientver.clone()),
            ("page_id".to_string(), page_id),
            ("quality".to_string(), wire_quality(quality).to_string()),
            ("album_audio_id".to_string(), album_audio_id.to_string()),
            ("behavior".to_string(), "play".to_string()),
            ("pid".to_string(), pid),
            ("cmd".to_string(), "26".to_string()),
            ("pidversion".to_string(), "3001".to_string()),
            ("IsFreePart".to_string(), free.to_string()),
            ("ppage_id".to_string(), ppage_id),
            ("cdnBackup".to_string(), "1".to_string()),
            ("module".to_string(), String::new()),
            ("clientver".to_string(), clientver),
            ("key".to_string(), key),
        ]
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
        let query = self.url_query(hash, album_audio_id, album_id, quality, free_part);
        let pairs: Vec<(&str, &str)> = query
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        let url = self
            .client
            .signed_url(&format!("{HOST_GATEWAY}/v5/url"), &pairs, b"");
        let value = self.client.get_json(&url, Some(ROUTER_TRACKER))?;
        serde_json::from_value(value).map_err(decode_error)
    }

    /// Resolve one rendition into a playable stream.
    fn resolve_stream(
        &self,
        id: &TrackId,
        candidate: &QualityCandidate,
        requested: AudioQuality,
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
        let mut free_part = false;
        for (aaid, aid, trial) in attempts {
            item = self.request_url(&hash, aaid, aid, candidate.quality, trial)?;
            if item.is_playable() {
                free_part = trial;
                break;
            }
        }
        if !item.is_playable() {
            return Err(url_item_error(&item, candidate.quality));
        }
        stream_from_item(&item, candidate, requested, free_part)
    }

    /// Renditions to try, in order.
    ///
    /// Guests keep the client order (the requested tier, then cheaper tiers) so
    /// a trial 128k rendition is used before a lossless one the account cannot
    /// play. A signed-in account gets the real tiers, so a failed request
    /// escalates to a better rendition before it degrades.
    fn ordered_candidates(&self, track: &TrackId, quality: AudioQuality) -> Vec<QualityCandidate> {
        let candidates = track.candidates(quality);
        if self.client.auth().is_none() || candidates.len() < 2 {
            return candidates;
        }
        let mut rest: Vec<QualityCandidate> = candidates[1..].to_vec();
        rest.sort_by_key(|candidate| std::cmp::Reverse(quality_rank(candidate.quality)));
        let mut ordered = vec![candidates[0].clone()];
        ordered.extend(rest);
        ordered
    }

    /// The `appid` / `clientver` pair every lyric request carries.
    fn lyric_search_base(&self) -> Vec<(String, String)> {
        let platform = self.client.platform();
        vec![
            ("appid".to_string(), platform.appid().to_string()),
            ("clientver".to_string(), platform.clientver().to_string()),
        ]
    }

    /// Query parameters for a lyric search by rendition hash.
    ///
    /// `album_audio_id` sharpens the match when the caller has it; an empty
    /// string leaves the parameter out.
    fn lyric_hash_pairs(&self, hash: &str, album_audio_id: &str) -> Vec<(String, String)> {
        let mut pairs = self.lyric_search_base();
        pairs.push(("hash".to_string(), hash.to_ascii_lowercase()));
        pairs.push(("lrctxt".to_string(), "1".to_string()));
        pairs.push(("man".to_string(), "no".to_string()));
        if !album_audio_id.is_empty() {
            pairs.push(("album_audio_id".to_string(), album_audio_id.to_string()));
        }
        pairs
    }

    /// Query parameters for a free-form manual lyric search (title/artist keyword).
    fn lyric_text_search_pairs(&self, keyword: &str, duration_ms: u64) -> Vec<(String, String)> {
        let mut pairs = self.lyric_search_base();
        pairs.push(("keyword".to_string(), keyword.trim().to_string()));
        if duration_ms > 0 {
            pairs.push(("duration".to_string(), duration_ms.to_string()));
        }
        pairs.push(("lrctxt".to_string(), "1".to_string()));
        pairs.push(("man".to_string(), "no".to_string()));
        pairs
    }

    /// Query parameters for a lyric search by title/artist.
    fn lyric_text_pairs(
        &self,
        request: &LyricRequest,
    ) -> Result<Vec<(String, String)>, ProviderError> {
        let keyword = lyric_keyword(&request.title, &request.artist);
        if keyword.is_empty() {
            return Err(ProviderError::Unsupported(
                "歌曲缺少标题，无法搜索歌词".to_string(),
            ));
        }
        let mut pairs = self.lyric_search_base();
        pairs.push(("keyword".to_string(), keyword));
        if request.duration_ms > 0 {
            pairs.push(("duration".to_string(), request.duration_ms.to_string()));
        }
        pairs.push(("lrctxt".to_string(), "1".to_string()));
        pairs.push(("man".to_string(), "no".to_string()));
        Ok(pairs)
    }

    /// Run one lyric search and return its candidates.
    fn lyric_search(
        &self,
        pairs: &[(String, String)],
    ) -> Result<Vec<LyricCandidate>, ProviderError> {
        let url = format!("{HOST_KRCS}/search?{}", crate::client::encode_pairs(pairs));
        let value = self.client.get_json(&url, None)?;
        let search: LyricSearch = serde_json::from_value(value).map_err(decode_error)?;
        if search.status.get() != 200 {
            return Err(ProviderError::NotFound);
        }
        Ok(search.candidates)
    }

    /// Fetch one lyric payload, treating blank text as a miss.
    fn lyric_payload(
        &self,
        candidate: &LyricCandidate,
        fmt: &str,
    ) -> Result<String, ProviderError> {
        let text =
            self.fetch_lyric_payload(candidate.id.as_str(), candidate.accesskey.as_str(), fmt)?;
        if text.trim().is_empty() {
            Err(ProviderError::NotFound)
        } else {
            Ok(text)
        }
    }

    /// Fetch both formats for one candidate.
    ///
    /// KRC carries word-level timings but is not published for every song, so
    /// both are requested and whichever arrives is kept. When neither does,
    /// the KRC failure is reported unless LRC failed for its own reason.
    fn fetch_both(&self, candidate: &LyricCandidate) -> Result<RemoteLyric, ProviderError> {
        let krc = self.lyric_payload(candidate, "krc");
        let lrc = self.lyric_payload(candidate, "lrc");
        match (krc, lrc) {
            (Ok(krc), Ok(lrc)) => Ok(RemoteLyric {
                krc: Some(krc),
                lrc: Some(lrc),
                ..RemoteLyric::default()
            }),
            (Ok(krc), Err(_)) => Ok(RemoteLyric {
                krc: Some(krc),
                ..RemoteLyric::default()
            }),
            (Err(_), Ok(lrc)) => Ok(RemoteLyric {
                lrc: Some(lrc),
                ..RemoteLyric::default()
            }),
            (Err(krc_error), Err(lrc_error)) => {
                Err(if matches!(lrc_error, ProviderError::NotFound) {
                    krc_error
                } else {
                    lrc_error
                })
            }
        }
    }

    /// Fetch one format, falling back to LRC when KRC is unavailable.
    ///
    /// This is the look-up a caller already keyed by hash wants: a single
    /// document, KRC preferred, and no second request once KRC answers.
    fn fetch_preferred(&self, candidate: &LyricCandidate) -> Result<RemoteLyric, ProviderError> {
        let krc_error = match self.lyric_payload(candidate, "krc") {
            Ok(krc) => {
                return Ok(RemoteLyric {
                    krc: Some(krc),
                    ..RemoteLyric::default()
                });
            }
            Err(err) => err,
        };
        match self.lyric_payload(candidate, "lrc") {
            Ok(lrc) => Ok(RemoteLyric {
                lrc: Some(lrc),
                ..RemoteLyric::default()
            }),
            Err(err) => Err(if matches!(err, ProviderError::NotFound) {
                krc_error
            } else {
                err
            }),
        }
    }

    /// Search by hash or by tags, then download the best matching lyric.
    ///
    /// `album_audio_id` only sharpens the hash search; it is empty when the
    /// caller knows nothing but the hash.
    fn resolve_lyric(
        &self,
        request: &LyricRequest,
        album_audio_id: &str,
        formats: LyricFormats,
    ) -> Result<RemoteLyric, ProviderError> {
        let hash = request.hash.as_deref().unwrap_or_default().trim();
        let pairs = if hash.is_empty() {
            self.lyric_text_pairs(request)?
        } else {
            self.lyric_hash_pairs(hash, album_audio_id)
        };
        let usable = match self.search_usable_lyrics(&pairs) {
            Ok(usable) => usable,
            // The rendition hash may not be indexed by the lyric service;
            // retry by title/artist when the caller supplied those tags.
            Err(ProviderError::NotFound) if !hash.is_empty() => {
                match self.lyric_text_pairs(request) {
                    Ok(text_pairs) => self.search_usable_lyrics(&text_pairs)?,
                    Err(ProviderError::Unsupported(_)) => return Err(ProviderError::NotFound),
                    Err(err) => return Err(err),
                }
            }
            Err(err) => return Err(err),
        };
        let candidate = pick_lyric_candidate(&usable, request.duration_ms, LYRIC_TOLERANCE_MS)
            .ok_or(ProviderError::NotFound)?;
        let fetched = match formats {
            LyricFormats::Both => self.fetch_both(candidate)?,
            LyricFormats::Preferred => self.fetch_preferred(candidate)?,
        };
        let matched_duration_ms = match candidate.duration.get() {
            0 => None,
            ms => Some(ms),
        };
        Ok(RemoteLyric {
            matched_title: candidate.song.option(),
            matched_artist: candidate.singer.option(),
            matched_duration_ms,
            ..fetched
        })
    }

    /// Run a lyric search and keep only the candidates the download endpoint
    /// can actually be asked for.
    fn search_usable_lyrics(
        &self,
        pairs: &[(String, String)],
    ) -> Result<Vec<LyricCandidate>, ProviderError> {
        let candidates = self.lyric_search(pairs)?;
        let usable = usable_lyric_candidates(candidates);
        if usable.is_empty() {
            return Err(ProviderError::NotFound);
        }
        Ok(usable)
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

    /// Every track of one album, walking pages until the reported `total` is
    /// reached (an album with more tracks than the configured page size used
    /// to stop at page 1).
    fn album_tracks(&self, album_id: &str) -> Result<Vec<RemoteTrack>, ProviderError> {
        let page_size = self.page_size.clamp(1, 100);
        let headers = [("kg-tid", KG_TID_ALBUM)];
        let mut tracks = Vec::new();
        let mut fetched = 0usize;
        for page in 1..=PLAYLIST_TRACK_MAX_PAGES {
            let body = json!({
                "album_id": json_id(album_id),
                "is_buy": "",
                "page": page,
                "pagesize": page_size,
            });
            let value = self.post_signed(
                HOST_OPENAPI,
                "/v1/album_audio/lite",
                Some(ROUTER_OPENAPI),
                &[],
                &headers,
                &body,
            )?;
            let env: Envelope<AlbumSongsData> =
                serde_json::from_value(value).map_err(decode_error)?;
            let data = env.data.unwrap_or_default();
            let total = data.total.get();
            let len = data.songs.len();
            fetched += len;
            tracks.extend(data.songs.iter().map(AlbumSong::to_remote));
            if len == 0 || len < page_size as usize || (total > 0 && fetched >= total as usize) {
                break;
            }
        }
        Ok(tracks)
    }

    /// Public playlist tracks (any playlist `/v3/get_list_info` can describe).
    ///
    /// `pubsongs` answers a 404 when the `x-router` header is present and serves
    /// the request without one, so no router is passed here; every page is
    /// walked because a 900-song list would otherwise stop at the first page.
    fn playlist_tracks(&self, collection_id: &str) -> Result<Vec<RemoteTrack>, ProviderError> {
        let mut tracks = Vec::new();
        let mut fetched = 0usize;
        for page in 0..PLAYLIST_TRACK_MAX_PAGES {
            let begin_idx = (page * PLAYLIST_TRACK_PAGE_SIZE).to_string();
            let pagesize = PLAYLIST_TRACK_PAGE_SIZE.to_string();
            let extra = [
                ("area_code", "1"),
                ("begin_idx", begin_idx.as_str()),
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
                None,
                &extra,
                &[],
            )?;
            let env: Envelope<PlaylistSongsData> =
                serde_json::from_value(value).map_err(decode_error)?;
            let data = env.data.unwrap_or_default();
            let count = data.count.get();
            let len = data.songs.len();
            fetched += len;
            tracks.extend(
                data.songs
                    .iter()
                    .map(PlaylistSong::to_remote)
                    .filter(|track| !track.qualities.is_empty()),
            );
            if len == 0
                || len < PLAYLIST_TRACK_PAGE_SIZE as usize
                || (count > 0 && fetched >= count as usize)
            {
                break;
            }
        }
        Ok(tracks)
    }

    /// Account cloud playlist tracks.
    ///
    /// The public list file endpoint answers with an empty list for these ids;
    /// the App fetches them from the cloud list service by the account-scoped
    /// `listid` instead.
    fn cloud_playlist_tracks(
        &self,
        reference: &CloudPlaylistRef,
    ) -> Result<Vec<RemoteTrack>, ProviderError> {
        let Some(auth) = self.client.auth() else {
            return Err(ProviderError::Auth("尚未登录酷狗账号".to_string()));
        };
        let mut tracks = Vec::new();
        let mut fetched = 0usize;
        for page in 1..=PLAYLIST_TRACK_MAX_PAGES {
            let body = json!({
                "listid": reference.listid,
                "userid": auth.userid,
                "type": 0,
                "page": page,
                "pagesize": PLAYLIST_TRACK_PAGE_SIZE,
                "area_code": 1,
                "allplatform": 1,
                "show_cover": 1,
                "token": auth.token,
            });
            let value = self.post_signed(
                HOST_GATEWAY,
                "/v4/get_list_all_file_v3",
                Some(ROUTER_CLOUDLIST),
                &[],
                &[],
                &body,
            )?;
            let env: Envelope<CloudSongsData> =
                serde_json::from_value(value).map_err(decode_error)?;
            let data = env.data.unwrap_or_default();
            let count = data.count.get();
            let songs = data.info.unwrap_or_default();
            let len = songs.len();
            fetched += len;
            tracks.extend(
                songs
                    .iter()
                    .map(CloudSong::to_remote)
                    .filter(|track| !track.qualities.is_empty()),
            );
            if len == 0
                || len < PLAYLIST_TRACK_PAGE_SIZE as usize
                || (count > 0 && fetched >= count as usize)
            {
                break;
            }
        }
        Ok(tracks)
    }

    /// Metadata of one public playlist.
    fn playlist_info(&self, collection_id: &str) -> Result<PlaylistDetail, ProviderError> {
        let body = json!({
            "data": [{ "global_collection_id": collection_id }],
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
        env.data
            .unwrap_or_default()
            .into_iter()
            .next()
            .map(|item| item.to_detail(Vec::new()))
            .ok_or(ProviderError::NotFound)
    }

    /// Detail plus songs of one account cloud playlist.
    ///
    /// A collected row can point at the original public playlist, which carries
    /// songs the account's copy may not (the copy is sometimes an empty shell);
    /// when that original is absent or unreadable the account copy is used.
    fn cloud_playlist(
        &self,
        reference: &CloudPlaylistRef,
    ) -> Result<PlaylistDetail, ProviderError> {
        let mut detail = self.playlist_info(&reference.gcid)?;
        // The account copy and the original public list can disagree: a copy is
        // sometimes an empty shell, and an original can list tracks the copy no
        // longer carries. Keep the original's order and append copy-only songs.
        let cloud = self.cloud_playlist_tracks(reference);
        let original = if reference.has_original() {
            Some(self.playlist_tracks(&reference.create_gid))
        } else {
            None
        };
        let tracks = match (original, cloud) {
            (Some(Ok(original)), Ok(cloud)) => merge_tracks(original, cloud),
            (Some(Ok(original)), Err(_)) => original,
            (Some(Err(_)), Ok(cloud)) => cloud,
            (None, Ok(cloud)) => cloud,
            (Some(Err(_)), Err(err)) | (None, Err(err)) => return Err(err),
        };
        detail.id = reference.encode();
        detail.count = tracks.len() as u64;
        detail.tracks = tracks;
        Ok(detail)
    }

    /// Signed POST whose parameters all travel in the query string (empty body).
    fn post_query_signed(
        &self,
        base: &str,
        path: &str,
        router: Option<&str>,
        extra: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> Result<Value, ProviderError> {
        let url = self.client.signed_url(&format!("{base}{path}"), extra, b"");
        let value = self.client.post_json_body_with(&url, router, "", headers)?;
        match map_api_error(&value) {
            Some(err) => Err(err),
            None => Ok(value),
        }
    }

    /// Fetch one single-category search page.
    fn search_category_one(
        &self,
        query: &str,
        category: SearchCategory,
        page: u32,
        page_size: u32,
    ) -> Result<CategorySearchPage, ProviderError> {
        let page = page.max(1);
        let page_size = page_size.max(1);
        let page_text = page.to_string();
        let pagesize_text = page_size.to_string();
        if category == SearchCategory::Song {
            let items = self.search(&SearchRequest {
                query: query.to_string(),
                page,
                page_size,
            })?;
            return Ok(CategorySearchPage {
                category,
                has_more: items.has_more,
                total: items.total,
                category_totals: vec![(category, items.total)],
                page: items.page,
                items: items.items.into_iter().map(SearchHit::Track).collect(),
            });
        }
        let value = match category {
            SearchCategory::Playlist => self.get_signed(
                HOST_SEARCH,
                "/v1/search/special",
                Some(ROUTER_SEARCH),
                &[
                    ("albumhide", "0"),
                    ("iscorrection", "1"),
                    ("keyword", query),
                    ("nocollect", "0"),
                    ("page", page_text.as_str()),
                    ("pagesize", pagesize_text.as_str()),
                    ("platform", self.platform.as_str()),
                ],
                &[],
            )?,
            SearchCategory::Album => self.get_signed(
                HOST_SEARCH,
                "/v1/search/album",
                Some(ROUTER_SEARCH),
                &[
                    ("keyword", query),
                    ("page", page_text.as_str()),
                    ("pagesize", pagesize_text.as_str()),
                    ("platform", self.platform.as_str()),
                    ("iscorrection", "1"),
                    ("category", "1"),
                    ("sorttype", "0"),
                    ("searchsong", "0"),
                ],
                &[],
            )?,
            SearchCategory::Artist => self.get_signed(
                HOST_SEARCH,
                "/v1/search/author",
                Some(ROUTER_SEARCH),
                &[
                    ("albumhide", "0"),
                    ("iscorrection", "1"),
                    ("keyword", query),
                    ("nocollect", "0"),
                    ("page", page_text.as_str()),
                    ("pagesize", pagesize_text.as_str()),
                    ("platform", self.platform.as_str()),
                ],
                &[],
            )?,
            SearchCategory::Mv => self.get_signed(
                HOST_SEARCH,
                "/v1/search/mv",
                Some(ROUTER_SEARCH),
                &[
                    ("albumhide", "0"),
                    ("iscorrection", "1"),
                    ("keyword", query),
                    ("nocollect", "0"),
                    ("page", page_text.as_str()),
                    ("pagesize", pagesize_text.as_str()),
                    ("platform", self.platform.as_str()),
                ],
                &[],
            )?,
            SearchCategory::Song | SearchCategory::All => unreachable!("handled above"),
        };
        match category {
            SearchCategory::Playlist => {
                let env: Envelope<PlaylistSearchData> =
                    serde_json::from_value(value).map_err(decode_error)?;
                let data = env.data.unwrap_or_default();
                let hits = data
                    .lists
                    .iter()
                    .map(|item| SearchHit::Playlist(item.to_detail()))
                    .collect();
                Ok(search_page(
                    category,
                    hits,
                    data.total.get(),
                    data.page.get(),
                    data.pagesize.get(),
                    page,
                    page_size,
                ))
            }
            SearchCategory::Album => {
                let env: Envelope<AlbumSearchData> =
                    serde_json::from_value(value).map_err(decode_error)?;
                let data = env.data.unwrap_or_default();
                let hits = data
                    .lists
                    .iter()
                    .map(|item| SearchHit::Album(item.to_summary()))
                    .collect();
                Ok(search_page(
                    category,
                    hits,
                    data.total.get(),
                    data.page.get(),
                    data.pagesize.get(),
                    page,
                    page_size,
                ))
            }
            SearchCategory::Artist => {
                let env: Envelope<ArtistSearchData> =
                    serde_json::from_value(value).map_err(decode_error)?;
                let data = env.data.unwrap_or_default();
                let hits = data
                    .lists
                    .iter()
                    .map(|item| SearchHit::Artist(item.to_summary()))
                    .collect();
                Ok(search_page(
                    category,
                    hits,
                    data.total.get(),
                    data.page.get(),
                    data.pagesize.get(),
                    page,
                    page_size,
                ))
            }
            SearchCategory::Mv => {
                let env: Envelope<MvSearchData> =
                    serde_json::from_value(value).map_err(decode_error)?;
                let data = env.data.unwrap_or_default();
                let hits = data
                    .lists
                    .iter()
                    .map(|item| SearchHit::Mv(item.to_summary()))
                    .collect();
                Ok(search_page(
                    category,
                    hits,
                    data.total.get(),
                    data.page.get(),
                    data.pagesize.get(),
                    page,
                    page_size,
                ))
            }
            SearchCategory::Song | SearchCategory::All => unreachable!("handled above"),
        }
    }

    /// Fetch one category for the merged 综合 view.
    fn search_all_one(&self, query: &str, page: u32) -> Result<CategorySearchPage, ProviderError> {
        let page = page.max(1);
        let page_size = ALL_SEARCH_PER_CATEGORY as u32;
        let mut slices: Vec<AllSearchSlice> = Vec::new();
        let mut succeeded = 0usize;
        let mut last_error = None;
        for category in [
            SearchCategory::Song,
            SearchCategory::Playlist,
            SearchCategory::Album,
            SearchCategory::Artist,
            SearchCategory::Mv,
        ] {
            match self.search_category_one(query, category, page, page_size) {
                Ok(result) => {
                    succeeded += 1;
                    slices.push(AllSearchSlice {
                        category,
                        items: result.items,
                        total: result.total,
                        has_more: result.has_more,
                    });
                }
                Err(err) => last_error = Some(err),
            }
        }
        if succeeded == 0 {
            return Err(last_error.unwrap_or(ProviderError::NotFound));
        }
        Ok(merge_all_search_page(slices, ALL_SEARCH_PER_CATEGORY, page))
    }

    /// Daily-recommendation request body (guest userid 0, account userid when signed in).
    fn daily_body(&self) -> Value {
        let userid = self
            .client
            .auth()
            .map(|auth| auth.userid.to_string())
            .unwrap_or_else(|| "0".to_string());
        json!({
            "platform": "android",
            "userid": userid,
        })
    }

    /// Shared body builder for personal-FM play/feedback requests.
    fn fm_body(&self, action: &str, track: Option<&RemoteTrack>) -> Value {
        let platform = self.client.platform();
        let device = self.client.device();
        let auth = self.client.auth();
        let now_ms = now_millis();
        let key = signing::sign_params_key_with_salt(
            &now_ms.to_string(),
            platform.appid(),
            platform.clientver(),
            platform.android_salt(),
        );
        let mid = if device.mid.is_empty() {
            DEFAULT_MID.to_string()
        } else {
            device.mid.clone()
        };
        let mut body = json!({
            "appid": platform.appid(),
            "clienttime": now_ms,
            "mid": mid,
            "action": action,
            "recommend_source_locked": 0,
            "song_pool_id": 0,
            "callerid": 0,
            "m_type": 1,
            "platform": "ios",
            "area_code": 1,
            "remain_songcnt": 0,
            "clientver": platform.clientver(),
            "is_overplay": 0,
            "mode": "normal",
            "fakem": FM_FAKEM,
            "key": key,
        });
        if let Some(auth) = &auth {
            body["userid"] = json!(auth.userid);
            body["kguid"] = json!(auth.userid);
            if !auth.token.is_empty() {
                body["token"] = json!(auth.token);
            }
            if auth.vip_type > 0 {
                body["vip_type"] = json!(auth.vip_type);
            }
        }
        let cur_mark = self
            .fm
            .lock()
            .map(|state| state.cur_mark.clone())
            .unwrap_or_default();
        if !cur_mark.is_empty() {
            body["cur_mark"] = json!(cur_mark);
        }
        if let Some(track) = track
            && let Some(id) = TrackId::decode(&track.id)
        {
            if let Some(hash) = id.playback_hash() {
                body["hash"] = json!(hash);
            }
            if !id.album_audio_id.is_empty() {
                body["songid"] = json_id(&id.album_audio_id);
            }
        }
        body
    }

    /// Resolve the account's 「我喜欢」 playlist reference.
    fn liked_playlist_reference(&self) -> Result<CloudPlaylistRef, ProviderError> {
        let lists = MusicProvider::user_playlists(self)?;
        let liked = lists
            .iter()
            .find(|list| {
                list.is_default || list.name.trim() == "我喜欢" || list.name.trim() == "我喜歡"
            })
            .ok_or(ProviderError::NotFound)?;
        CloudPlaylistRef::decode(&liked.id)
            .ok_or_else(|| ProviderError::Unsupported("我喜欢歌单缺少云歌单标识".to_string()))
    }
}

const CLOUD_LIST_AUTH_MSG: &str = "云盘需要登录酷狗账号后查看（请在账号页登录或导入 token）";
const PURCHASED_AUTH_MSG: &str = "已购歌曲/专辑需要登录酷狗账号后查看";
const PURCHASED_SONGS_PAGE_SIZE: u32 = 50;
const PURCHASED_ALBUMS_PAGE_SIZE: u32 = 15;

impl KugouProvider {
    fn require_auth(&self, message: &str) -> Result<AuthMaterial, ProviderError> {
        match self.client.auth() {
            Some(auth) if auth.userid != 0 && !auth.token.is_empty() => Ok(auth),
            _ => Err(ProviderError::Auth(message.to_string())),
        }
    }

    fn resolve_cloud_stream(
        &self,
        ct: &crate::v070::CloudTrackRef,
        quality: AudioQuality,
    ) -> Result<StreamInfo, ProviderError> {
        let key = cache_key(&cloud_cache_id(ct), quality);
        let now = now_secs();
        if let Ok(map) = self.cache.lock()
            && let Some(entry) = map.get(&key)
            && is_fresh(entry.fetched_at, now, self.cache_secs)
        {
            return Ok(entry.info.clone());
        }
        let extra = crate::v070::cloud_url_extra_params(ct);
        let refs: Vec<(&str, &str)> = extra
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let value = self.get_signed(HOST_GATEWAY, crate::v070::CLOUD_URL_PATH, None, &refs, &[])?;
        let info = crate::v070::parse_cloud_url(&value, quality)?;
        self.remember(&key, &info, now);
        Ok(info)
    }
}

fn cloud_cache_id(ct: &crate::v070::CloudTrackRef) -> String {
    crate::v070::cloud_track_id(
        &ct.file_id,
        &ct.audio_id,
        &ct.album_audio_id,
        &ct.hash,
        &ct.name,
    )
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
        // The server may clamp the page size it actually serves (the fixture
        // asks for a size the answer does not match), so compute the offset
        // from what the server reports rather than what was requested.
        let served_page_size = if data.pagesize.get() == 0 {
            u64::from(pagesize)
        } else {
            data.pagesize.get()
        };
        let has_more = reported_page.saturating_mul(served_page_size) < total;
        Ok(SearchPage {
            items,
            total,
            page: reported_page.min(u64::from(u32::MAX)) as u32,
            has_more,
        })
    }

    fn cover(&self, url: &str) -> Result<Vec<u8>, ProviderError> {
        self.client.get_bytes(&resolve_cover_url(url))
    }

    fn stream_fresh(&self, id: &str, quality: AudioQuality) -> Result<StreamInfo, ProviderError> {
        self.invalidate_stream_cache(id, quality);
        self.stream(id, quality)
    }

    fn stream(&self, id: &str, quality: AudioQuality) -> Result<StreamInfo, ProviderError> {
        if let Some(ct) = crate::v070::parse_cloud_track_id(id) {
            return self.resolve_cloud_stream(&ct, quality);
        }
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
        let candidates = self.ordered_candidates(&track, quality);
        if candidates.is_empty() {
            return Err(ProviderError::Unsupported(format!(
                "该歌曲没有 {} 音质资源",
                quality.label()
            )));
        }
        let mut last_error = None;
        for candidate in &candidates {
            match self.resolve_stream(&track, candidate, quality) {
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
        let request = LyricRequest {
            hash: Some(hash),
            title: String::new(),
            artist: String::new(),
            duration_ms: 0,
        };
        self.resolve_lyric(&request, &track.album_audio_id, LyricFormats::Preferred)
    }

    fn lyric_for(&self, request: &LyricRequest) -> Result<RemoteLyric, ProviderError> {
        self.resolve_lyric(request, "", LyricFormats::Both)
    }

    fn search_lyrics(
        &self,
        keyword: &str,
        duration_ms: u64,
    ) -> Result<Vec<LyricSearchCandidate>, ProviderError> {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Err(ProviderError::Unsupported(
                "歌词搜索关键词不能为空".to_string(),
            ));
        }
        let pairs = self.lyric_text_search_pairs(keyword, duration_ms);
        let candidates = self.lyric_search(&pairs)?;
        Ok(usable_lyric_candidates(candidates)
            .into_iter()
            .map(|c| lyric_candidate_to_search(&c))
            .collect())
    }

    fn lyric_by_candidate(
        &self,
        id: &str,
        accesskey: &str,
        format: &str,
    ) -> Result<RemoteLyric, ProviderError> {
        let id = id.trim();
        let accesskey = accesskey.trim();
        if id.is_empty() || accesskey.is_empty() {
            return Err(ProviderError::Unsupported(
                "歌词候选缺少 id 或 accesskey".to_string(),
            ));
        }
        let prefer_krc = format.to_ascii_lowercase().contains("krc");
        let first = if prefer_krc { "krc" } else { "lrc" };
        let second = if prefer_krc { "lrc" } else { "krc" };
        let mut first_error = match self.fetch_lyric_payload(id, accesskey, first) {
            Ok(text) => {
                return Ok(candidate_remote_lyric(first, text));
            }
            Err(err) => err,
        };
        // KRC is not published for every song; fall back to the other format so
        // a manually picked candidate still yields a usable lyric document.
        match self.fetch_lyric_payload(id, accesskey, second) {
            Ok(text) => Ok(candidate_remote_lyric(second, text)),
            Err(second_error) => {
                if matches!(second_error, ProviderError::NotFound) {
                    // Prefer reporting the requested format's error.
                    if matches!(first_error, ProviderError::NotFound) {
                        first_error = second_error;
                    }
                } else {
                    first_error = second_error;
                }
                Err(first_error)
            }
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
        let tracks = self.album_tracks(id)?;
        Ok(item.to_detail(tracks))
    }

    fn playlist(&self, id: &str) -> Result<PlaylistDetail, ProviderError> {
        if let Some(reference) = CloudPlaylistRef::decode(id) {
            return self.cloud_playlist(&reference);
        }
        let mut detail = self.playlist_info(id)?;
        let tracks = self.playlist_tracks(id)?;
        detail.count = tracks.len() as u64;
        detail.tracks = tracks;
        Ok(detail)
    }

    fn user_playlists(&self) -> Result<Vec<PlaylistDetail>, ProviderError> {
        let Some(auth) = self.client.auth() else {
            return Err(ProviderError::Auth("尚未登录酷狗账号".to_string()));
        };
        let userid = auth.userid;
        let token = auth.token.clone();
        let userid_text = userid.to_string();
        let extra = [
            ("plat", "1"),
            ("userid", userid_text.as_str()),
            ("token", token.as_str()),
        ];
        let mut playlists: Vec<PlaylistDetail> = Vec::new();
        for page in 1..=USER_PLAYLIST_MAX_PAGES {
            let body = user_playlist_body(userid, &token, page);
            let value = self.post_signed(
                HOST_GATEWAY,
                "/v7/get_all_list",
                Some(ROUTER_CLOUDLIST),
                &extra,
                &[],
                &body,
            )?;
            let env: Envelope<UserPlaylistsData> =
                serde_json::from_value(value).map_err(decode_error)?;
            let data = env.data.unwrap_or_default();
            let total = data.total.get();
            let page_len = data.info.len();
            playlists.extend(data.info.into_iter().map(|item| item.to_detail()));
            // A short page is the last one; `total` only stops the walk when the
            // server actually reported it (absent becomes 0).
            if page_len < USER_PLAYLIST_PAGE_SIZE as usize {
                break;
            }
            if total > 0 && playlists.len() as u64 >= total {
                break;
            }
        }
        Ok(playlists)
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

    /// Every song of one ranking board, walking pages until the reported
    /// `total` is reached (a TOP500 chart reports 500 while a page holds
    /// `page_size`, so page 1 alone truncated it to 30 entries).
    fn rank_songs(&self, id: &str) -> Result<Vec<RemoteTrack>, ProviderError> {
        let (rank_id, rank_cid) = split_rank_id(id);
        let page_size = self.page_size.clamp(1, 100);
        let headers = [("kg-tid", KG_TID_RANK)];
        let extra = [("plat", "2")];
        let mut tracks = Vec::new();
        let mut fetched = 0usize;
        for page in 1..=PLAYLIST_TRACK_MAX_PAGES {
            let body = json!({
                "show_portrait_mv": 1,
                "show_type_total": 1,
                "filter_original_remarks": 1,
                "area_code": 1,
                "pagesize": page_size,
                "rank_cid": json_id(&rank_cid),
                "type": 1,
                "page": page,
                "rank_id": json_id(&rank_id),
            });
            let value = self.post_signed(
                HOST_OPENAPI,
                "/kmr/v2/rank/audio",
                Some(ROUTER_OPENAPI),
                &extra,
                &headers,
                &body,
            )?;
            let env: Envelope<RankAudioData> =
                serde_json::from_value(value).map_err(decode_error)?;
            let data = env.data.unwrap_or_default();
            let total = data.total.get();
            let len = data.songlist.len();
            fetched += len;
            tracks.extend(data.songlist.iter().map(|song| song.to_remote()));
            if len == 0 || len < page_size as usize || (total > 0 && fetched >= total as usize) {
                break;
            }
        }
        Ok(tracks)
    }

    fn account(&self) -> Result<ProviderAccount, ProviderError> {
        // Anonymous users stay offline: only a stored login touches the network.
        let Some(auth) = self.client.auth() else {
            return Ok(ProviderAccount::anonymous());
        };
        let login = LoginClient::new(self.client.settings(), auth.device.clone());
        let account = login.profile(&auth)?;
        let mut refreshed = auth;
        if account.nickname.is_some() {
            refreshed.nickname = account.nickname.clone();
        }
        if account.avatar.is_some() {
            refreshed.avatar = account.avatar.clone();
        }
        refreshed.vip_type = account.vip_type;
        self.client.set_auth(Some(refreshed));
        Ok(account)
    }

    fn search_category(
        &self,
        request: &CategorySearchRequest,
    ) -> Result<CategorySearchPage, ProviderError> {
        let query = request.query.trim();
        if query.is_empty() {
            return Err(ProviderError::Unsupported("搜索关键词为空".to_string()));
        }
        let page = request.page.max(1);
        let page_size = self.page_size_for(request.page_size);
        if request.category == SearchCategory::All {
            self.search_all_one(query, page)
        } else {
            self.search_category_one(query, request.category, page, page_size)
        }
    }

    fn artist(&self, id: &str) -> Result<ArtistDetail, ProviderError> {
        let body = json!({ "author_id": json_id(id) });
        let headers = [("kg-tid", "36")];
        let value = self.post_signed(
            HOST_OPENAPI,
            "/kmr/v3/author",
            Some(ROUTER_OPENAPI),
            &[],
            &headers,
            &body,
        )?;
        let env: Envelope<ArtistDetailItem> =
            serde_json::from_value(value).map_err(decode_error)?;
        let info = env.data.ok_or(ProviderError::NotFound)?.to_summary();
        let platform = self.client.platform();
        let device = self.client.device();
        let clienttime = now_secs();
        let key = signing::sign_params_key_with_salt(
            &clienttime.to_string(),
            platform.appid(),
            platform.clientver(),
            platform.android_salt(),
        );
        let mid = if device.mid.is_empty() {
            DEFAULT_MID.to_string()
        } else {
            device.mid.clone()
        };
        let audio_body = json!({
            "appid": platform.appid(),
            "clientver": platform.clientver(),
            "mid": mid,
            "clienttime": clienttime,
            "key": key,
            "author_id": json_id(id),
            "pagesize": 50,
            "page": 1,
            "sort": 1,
            "area_code": "all",
        });
        let audio_value = self.post_signed(
            HOST_OPENAPI,
            "/kmr/v1/audio_group/author",
            Some(ROUTER_OPENAPI),
            &[],
            &[("kg-tid", "220")],
            &audio_body,
        )?;
        let audios: DirectList<WebSong> =
            serde_json::from_value(audio_value).map_err(decode_error)?;
        let hot_songs = audios
            .data
            .iter()
            .map(WebSong::to_remote)
            .filter(|track| !track.title.is_empty() || !track.id.is_empty())
            .collect();
        let mut albums: Vec<AlbumSummary> = Vec::new();
        let mut fetched = 0usize;
        let album_page_size = 30u32;
        for page in 1..=10u32 {
            let album_body = json!({
                "author_id": json_id(id),
                "pagesize": album_page_size,
                "page": page,
                "sort": 1,
                "category": 1,
                "area_code": "all",
            });
            let album_value = self.post_signed(
                HOST_OPENAPI,
                "/kmr/v1/author/albums",
                Some(ROUTER_OPENAPI),
                &[],
                &[("kg-tid", "36")],
                &album_body,
            )?;
            let list: DirectList<ArtistAlbumItem> =
                serde_json::from_value(album_value).map_err(decode_error)?;
            let total = list.total.get();
            let len = list.data.len();
            fetched += len;
            albums.extend(
                list.data
                    .iter()
                    .map(ArtistAlbumItem::to_summary)
                    .filter(|album| !album.id.is_empty()),
            );
            if len == 0
                || len < album_page_size as usize
                || (total > 0 && fetched >= total as usize)
            {
                break;
            }
        }
        Ok(ArtistDetail {
            info,
            hot_songs,
            albums,
        })
    }

    fn artists(&self) -> Result<Vec<ArtistSummary>, ProviderError> {
        let extra = [
            ("musician", "0"),
            ("sextype", "0"),
            ("showtype", "2"),
            ("type", "0"),
            ("hotsize", "60"),
        ];
        let value = self.get_signed(HOST_GATEWAY, "/ocean/v6/singer/list", None, &extra, &[])?;
        let env: Envelope<ArtistListData> = serde_json::from_value(value).map_err(decode_error)?;
        let mut out: Vec<ArtistSummary> = Vec::new();
        for group in env.data.unwrap_or_default().info {
            for singer in group.singer {
                let summary = singer.to_summary();
                if !summary.id.is_empty() && !out.iter().any(|known| known.id == summary.id) {
                    out.push(summary);
                }
            }
        }
        Ok(out)
    }

    fn recommended_albums(&self) -> Result<Vec<AlbumSummary>, ProviderError> {
        let auth = self.client.auth();
        let token = auth.map(|auth| auth.token).unwrap_or_default();
        let body = json!({
            "apiver": 20,
            "token": token,
            "page": 1,
            "pagesize": 10,
            "withpriv": 1,
        });
        let value = self.post_signed(
            HOST_GATEWAY,
            "/musicadservice/v1/mobile_newalbum_sp",
            None,
            &[],
            &[],
            &body,
        )?;
        let env: Envelope<TopAlbumData> = serde_json::from_value(value).map_err(decode_error)?;
        let data = env.data.unwrap_or_default();
        let mut out: Vec<AlbumSummary> = Vec::new();
        for list in [data.chn, data.eur, data.jpn, data.kor] {
            for item in list {
                let summary = item.to_summary();
                if !summary.id.is_empty() && !out.iter().any(|known| known.id == summary.id) {
                    out.push(summary);
                }
            }
        }
        Ok(out)
    }

    fn recommended_playlists(&self) -> Result<Vec<PlaylistDetail>, ProviderError> {
        let platform = self.client.platform();
        let device = self.client.device();
        let auth = self.client.auth();
        let now = now_secs();
        let now_text = now.to_string();
        let key = signing::sign_params_key_with_salt(
            &now_text,
            platform.appid(),
            platform.clientver(),
            platform.android_salt(),
        );
        let mid = if device.mid.is_empty() {
            DEFAULT_MID.to_string()
        } else {
            device.mid.clone()
        };
        let userid = auth.as_ref().map(|auth| auth.userid).unwrap_or(0);
        let body = json!({
            "appid": platform.appid(),
            "mid": mid,
            "clientver": platform.clientver(),
            "platform": "android",
            "clienttime": now_text,
            "userid": userid,
            "module_id": 1,
            "page": 1,
            "pagesize": 30,
            "key": key,
            "special_recommend": {
                "withtag": 1,
                "withsong": 1,
                "sort": 1,
                "ugc": 1,
                "is_selected": 0,
                "withrecommend": 1,
                "area_code": 1,
                "categoryid": 0,
            },
            "req_multi": 1,
            "retrun_min": 5,
            "return_special_falg": 1,
        });
        let value = self.post_signed(
            HOST_GATEWAY,
            "/v2/special_recommend",
            Some(ROUTER_SPECIAL_REC),
            &[],
            &[],
            &body,
        )?;
        let env: Envelope<TopPlaylistData> = serde_json::from_value(value).map_err(decode_error)?;
        Ok(env
            .data
            .unwrap_or_default()
            .special_list
            .iter()
            .map(|item| item.to_detail())
            .filter(|list| !list.id.is_empty())
            .collect())
    }

    fn recommended_songs(&self) -> Result<Vec<RemoteTrack>, ProviderError> {
        let userid = self.client.auth().map(|auth| auth.userid).unwrap_or(0);
        let body = json!({
            "show_video": 1,
            "filter_original_remarks": 1,
            "user_id": userid,
            "page": 1,
            "pagesize": 50,
            "rank_id": 0,
            "area_code": "1",
        });
        let value = self.post_signed(
            HOST_GATEWAY,
            "/musicadservice/container/v1/newsong_publish",
            None,
            &[],
            &[],
            &body,
        )?;
        let list: DirectList<WebSong> = serde_json::from_value(value).map_err(decode_error)?;
        Ok(list
            .data
            .iter()
            .map(WebSong::to_remote)
            .filter(|track| !track.title.is_empty() || !track.id.is_empty())
            .collect())
    }

    fn daily_songs(&self) -> Result<Vec<RemoteTrack>, ProviderError> {
        let body = self.daily_body();
        let value = self.post_signed(
            HOST_GATEWAY,
            "/everyday_song_recommend",
            Some(ROUTER_EVERYDAY),
            &[],
            &[],
            &body,
        )?;
        let env: Envelope<SongListData> = serde_json::from_value(value).map_err(decode_error)?;
        Ok(env
            .data
            .unwrap_or_default()
            .song_list
            .iter()
            .map(WebSong::to_remote)
            .filter(|track| !track.title.is_empty() || !track.id.is_empty())
            .collect())
    }

    fn fm_reset(&self) {
        if let Ok(mut state) = self.fm.lock() {
            state.cur_mark.clear();
        }
    }

    fn fm_next(&self, current: Option<&RemoteTrack>) -> Result<Vec<RemoteTrack>, ProviderError> {
        let body = self.fm_body("play", current);
        let value = self.post_signed(
            HOST_GATEWAY,
            "/v2/personal_recommend",
            Some(ROUTER_PERSNFM),
            &[],
            &[],
            &body,
        )?;
        let env: Envelope<FmData> = serde_json::from_value(value).map_err(decode_error)?;
        let data = env.data.unwrap_or_default();
        if !data.cur_mark.is_empty()
            && let Ok(mut state) = self.fm.lock()
        {
            state.cur_mark = data.cur_mark.to_string();
        }
        Ok(data
            .song_list
            .iter()
            .map(WebSong::to_remote)
            .filter(|track| !track.id.is_empty())
            .collect())
    }

    fn cloud_songs(&self, page: u32, page_size: u32) -> Result<SearchPage, ProviderError> {
        use base64::Engine as _;
        let auth = self.require_auth(CLOUD_LIST_AUTH_MSG)?;
        let page = page.max(1);
        let page_size = page_size.clamp(1, 100);
        let (raw_body, key6) = crate::v070::cloud_list_encrypt_body(page, page_size)?;
        let platform = self.client.platform();
        let p = crate::v070::cloud_rsa_p(&key6, auth.userid, &auth.token, platform)?;
        let appid = platform.appid();
        let clientver = platform.clientver();
        let clienttime = now_secs().to_string();
        let device = self.client.device();
        let mid = if device.mid.is_empty() {
            DEFAULT_MID.to_string()
        } else {
            device.mid
        };
        let dfid = if device.dfid.is_empty() {
            "-".to_string()
        } else {
            device.dfid
        };
        let key = signing::sign_params_key_with_salt(
            &clienttime,
            appid,
            clientver,
            platform.android_salt(),
        );
        let url = format!(
            "{}{}?clienttime={clienttime}&mid={mid}&key={key}&clientver={clientver}&appid={appid}&p={p}",
            crate::v070::CLOUD_LIST_BASE,
            crate::v070::CLOUD_LIST_PATH,
        );
        let headers = [
            ("dfid", dfid.as_str()),
            ("clienttime", clienttime.as_str()),
            ("mid", mid.as_str()),
            ("kg-rc", "1"),
            ("kg-thash", "5d816a0"),
            ("kg-rec", "1"),
            ("kg-rf", "B9EDA08A64250DEFFBCADDEE00F8F25F"),
        ];
        let resp = self.client.post_raw_bytes_with(
            &url,
            &raw_body,
            "application/x-www-form-urlencoded",
            &headers,
        )?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&resp);
        let plain = signing::playlist_aes_decrypt(&key6, &b64)
            .ok()
            .or_else(|| String::from_utf8(resp.clone()).ok());
        let text = plain.ok_or_else(|| {
            ProviderError::Decode("云盘列表响应既不是有效密文也不是 UTF-8 JSON".to_string())
        })?;
        let value: Value = serde_json::from_str(&text)
            .map_err(|e| ProviderError::Decode(format!("云盘列表 JSON 解析失败: {e}")))?;
        let (items, total) = crate::v070::parse_cloud_list(&value)?;
        let has_more = (u64::from(page) * u64::from(page_size)) < total;
        Ok(SearchPage {
            items,
            total,
            page,
            has_more,
        })
    }

    fn purchased_songs(&self, page: u32, page_size: u32) -> Result<SearchPage, ProviderError> {
        let auth = self.require_auth(PURCHASED_AUTH_MSG)?;
        let page = page.max(1);
        let page_size = if page_size == 0 {
            PURCHASED_SONGS_PAGE_SIZE
        } else {
            page_size.clamp(1, 100)
        };
        let platform = self.client.platform();
        let body = json!({
            "appid": platform.appid(),
            "userid": auth.userid,
            "token": auth.token,
            "page": page,
            "pagesize": page_size,
            "clientver": platform.clientver().to_string(),
            "deleted": 0,
            "need_audio_info": 1,
            "area_code": "1",
        });
        let value = self.post_signed(
            HOST_GATEWAY,
            crate::v070::PURCHASED_SONGS_PATH,
            None,
            &[],
            &[],
            &body,
        )?;
        let (items, total) = crate::v070::parse_purchased_songs(&value)?;
        Ok(SearchPage {
            items,
            total,
            page,
            has_more: (u64::from(page) * u64::from(page_size)) < total,
        })
    }

    fn purchased_albums(
        &self,
        page: u32,
        page_size: u32,
    ) -> Result<Vec<AlbumSummary>, ProviderError> {
        let auth = self.require_auth(PURCHASED_AUTH_MSG)?;
        let page = page.max(1);
        let page_size = if page_size == 0 {
            PURCHASED_ALBUMS_PAGE_SIZE
        } else {
            page_size.clamp(1, 100)
        };
        let platform = self.client.platform();
        let body = json!({
            "appid": platform.appid(),
            "userid": auth.userid,
            "token": auth.token,
            "page": page,
            "pagesize": page_size,
            "clientver": platform.clientver().to_string(),
            "deleted": 0,
        });
        let value = self.post_signed(
            HOST_GATEWAY,
            crate::v070::PURCHASED_ALBUMS_PATH,
            None,
            &[],
            &[],
            &body,
        )?;
        crate::v070::parse_purchased_albums(&value)
    }

    fn free_listen_songs(
        &self,
        page: u32,
        page_size: u32,
    ) -> Result<Vec<RemoteTrack>, ProviderError> {
        let page = page.max(1);
        let page_size = if page_size == 0 {
            6
        } else {
            page_size.clamp(1, 50)
        };
        let auth = self.client.auth();
        let userid = auth.as_ref().map(|a| a.userid).unwrap_or(0);
        let (mid, dfid) = {
            let d = self.client.device();
            (d.mid.clone(), d.dfid.clone())
        };
        let body = crate::v070::free_listen_body(userid, page, page_size);
        let query = crate::v070::free_listen_signed_query(now_secs(), &mid, &dfid, &body);
        let url = format!(
            "{}{}?{}",
            HOST_GATEWAY,
            crate::v070::FREE_LISTEN_PATH,
            crate::v070::encode_query(&query)
        );
        let value = self.client.post_json_body_with(
            &url,
            None,
            &body,
            &[("User-Agent", crate::v070::FREE_LISTEN_UA)],
        )?;
        crate::v070::parse_free_listen(&value)
    }

    fn brush_discover(
        &self,
        today_play_num: u32,
        page_size: u32,
    ) -> Result<Vec<RemoteTrack>, ProviderError> {
        let auth = self.client.auth();
        let userid = auth.as_ref().map(|a| a.userid).unwrap_or(0);
        let body = crate::v070::brush_body(userid, today_play_num, page_size);
        let query = crate::v070::brush_signed_query(now_secs(), userid, &body);
        let url = format!(
            "{}{}?{}",
            crate::v070::BRUSH_HOST,
            crate::v070::BRUSH_PATH,
            crate::v070::encode_query(&query)
        );
        let value = self.client.post_json_body(&url, None, &body)?;
        crate::v070::parse_brush(&value)
    }

    fn fm_feedback(&self, track: &RemoteTrack, feedback: FmFeedback) -> Result<(), ProviderError> {
        let body = self.fm_body(feedback.action(), Some(track));
        let value = self.post_signed(
            HOST_GATEWAY,
            "/v2/personal_recommend",
            Some(ROUTER_PERSNFM),
            &[],
            &[],
            &body,
        )?;
        if let Some(err) = write_ack_error(&value) {
            return Err(err);
        }
        Ok(())
    }

    fn comments(
        &self,
        track_id: &str,
        sort: CommentSort,
        page: u32,
        page_size: u32,
    ) -> Result<CommentPage, ProviderError> {
        let track = TrackId::decode(track_id)
            .ok_or_else(|| ProviderError::Unsupported(format!("无法识别的歌曲 id: {track_id}")))?;
        let mixsongid = track.album_audio_id.clone();
        if mixsongid.is_empty() {
            return Err(ProviderError::Unsupported("歌曲缺少评论 id".to_string()));
        }
        let page = page.max(1);
        let pagesize = if page_size == 0 {
            COMMENT_PAGE_SIZE
        } else {
            page_size
        };
        let page_text = page.to_string();
        let pagesize_text = pagesize.to_string();
        let mut unencrypted = false;
        let value = match sort {
            CommentSort::Hot => {
                let extra = [
                    ("ver", "6"),
                    ("mixsongid", mixsongid.as_str()),
                    ("need_show_image", "0"),
                    ("p", page_text.as_str()),
                    ("pagesize", pagesize_text.as_str()),
                    ("show_classify", "0"),
                    ("show_hotword_list", "0"),
                    ("extdata", "0"),
                    ("code", MUSIC_COMMENT_CODE),
                ];
                self.post_query_signed(HOST_GATEWAY, "/mcomment/v1/cmtlist", None, &extra, &[])?
            }
            CommentSort::Newest => {
                let hash = track
                    .playback_hash()
                    .map(str::to_string)
                    .unwrap_or_default();
                if hash.is_empty() {
                    return Err(ProviderError::Unsupported(
                        "歌曲缺少 hash，无法获取最新评论".to_string(),
                    ));
                }
                let mut extra: Vec<(String, String)> = vec![
                    ("ver".to_string(), "10".to_string()),
                    ("code".to_string(), MUSIC_COMMENT_CODE.to_string()),
                    ("mixsongid".to_string(), mixsongid.clone()),
                    ("extdata".to_string(), hash.clone()),
                    ("schash".to_string(), hash),
                    ("p".to_string(), page_text),
                    ("pagesize".to_string(), pagesize_text),
                    ("ret_relativity_label".to_string(), "1".to_string()),
                    ("ret_images".to_string(), "0".to_string()),
                    ("hidden_cmt".to_string(), "1".to_string()),
                    ("reply_version".to_string(), "3".to_string()),
                ];
                if let Some(auth) = self.client.auth() {
                    extra.push(("clienttoken".to_string(), auth.token));
                    extra.push(("kugouid".to_string(), auth.userid.to_string()));
                }
                let pairs: Vec<(&str, &str)> = extra
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str()))
                    .collect();
                let mut fetched: Option<(Value, bool)> = None;
                let mut last_error: Option<ProviderError> = None;
                for (base, plaintext) in newest_comment_hosts() {
                    let url =
                        self.client
                            .signed_url(&format!("{base}/r/v1/rank/newest"), &pairs, b"");
                    match self.client.get_json(&url, None) {
                        Ok(value) => match map_api_error(&value) {
                            Some(err) => return Err(err),
                            None => {
                                fetched = Some((value, plaintext));
                                break;
                            }
                        },
                        Err(ProviderError::Network(message)) => {
                            tracing::warn!(
                                host = base,
                                error = %message,
                                "newest comments request failed; trying next host"
                            );
                            last_error = Some(ProviderError::Network(message));
                        }
                        Err(err) => return Err(err),
                    }
                }
                let Some((value, plaintext)) = fetched else {
                    return Err(last_error.unwrap_or_else(|| {
                        ProviderError::Network("最新评论请求失败".to_string())
                    }));
                };
                if plaintext {
                    tracing::warn!("newest comments used the plaintext HTTP fallback host");
                }
                unencrypted = plaintext;
                value
            }
        };
        let raw: RawCommentPage = serde_json::from_value(value).map_err(decode_error)?;
        if raw.is_failure() {
            return Err(ProviderError::Api {
                code: raw.err_code.unwrap_or(0),
                message: raw.msg.to_string(),
            });
        }
        let mut page = raw.to_page(page, pagesize);
        page.unencrypted = unencrypted;
        Ok(page)
    }

    fn comment_replies(&self, request: &CommentReplyRequest) -> Result<CommentPage, ProviderError> {
        if request.tid.is_empty() || request.special_id.is_empty() || request.mixsongid.is_empty() {
            return Err(ProviderError::Unsupported("评论缺少楼层参数".to_string()));
        }
        let page = request.page.max(1);
        let pagesize = if request.page_size == 0 {
            COMMENT_PAGE_SIZE
        } else {
            request.page_size
        };
        let page_text = page.to_string();
        let pagesize_text = pagesize.to_string();
        let extra = [
            ("childrenid", request.special_id.as_str()),
            ("need_show_image", "0"),
            ("p", page_text.as_str()),
            ("pagesize", pagesize_text.as_str()),
            ("show_classify", "0"),
            ("show_hotword_list", "0"),
            ("code", MUSIC_COMMENT_CODE),
            ("tid", request.tid.as_str()),
            ("mixsongid", request.mixsongid.as_str()),
        ];
        let value = self.post_query_signed(
            HOST_GATEWAY,
            "/mcomment/v1/hot_replylist",
            None,
            &extra,
            &[],
        )?;
        let raw: RawCommentPage = serde_json::from_value(value).map_err(decode_error)?;
        if raw.status == Some(0) {
            return Err(ProviderError::Api {
                code: raw.err_code.unwrap_or(0),
                message: raw.msg.to_string(),
            });
        }
        Ok(raw.to_page(page, pagesize))
    }

    fn track_mvs(&self, track_id: &str) -> Result<Vec<MvSummary>, ProviderError> {
        let track = TrackId::decode(track_id)
            .ok_or_else(|| ProviderError::Unsupported(format!("无法识别的歌曲 id: {track_id}")))?;
        if track.album_audio_id.is_empty() {
            return Err(ProviderError::Unsupported(
                "歌曲缺少 MV 查询 id".to_string(),
            ));
        }
        let body = json!({
            "data": [{ "album_audio_id": track.album_audio_id }],
            "fields": "mkv,tags,h264,h265,authors",
        });
        let value = self.post_signed(
            HOST_GATEWAY,
            "/kmr/v1/audio/mv",
            Some(ROUTER_OPENAPI),
            &[],
            &[("kg-tid", "38")],
            &body,
        )?;
        let env: Envelope<Vec<Vec<MvForSongItem>>> =
            serde_json::from_value(value).map_err(decode_error)?;
        Ok(env
            .data
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .map(|item| item.to_summary())
            .filter(|mv| !mv.id.is_empty() && mv.id != "0" && !mv.title.is_empty())
            .collect())
    }

    fn mv_detail(&self, id: &str) -> Result<MvDetail, ProviderError> {
        let id = id.trim();
        if id.is_empty() {
            return Err(ProviderError::Unsupported("MV id 为空".to_string()));
        }
        let platform = self.client.platform();
        let device = self.client.device();
        let auth = self.client.auth();
        let token = auth
            .as_ref()
            .map(|auth| auth.token.clone())
            .unwrap_or_default();
        let mid = if device.mid.is_empty() {
            DEFAULT_MID.to_string()
        } else {
            device.mid.clone()
        };
        let dfid = if device.dfid.is_empty() {
            "-".to_string()
        } else {
            device.dfid.clone()
        };
        let uuid = signing::md5_hex(format!("{dfid}{mid}"));
        let clienttime = now_secs();
        let key = signing::sign_params_key_with_salt(
            &clienttime.to_string(),
            platform.appid(),
            platform.clientver(),
            platform.android_salt(),
        );
        let body = json!({
            "appid": platform.appid(),
            "clientver": platform.clientver(),
            "clienttime": clienttime,
            "mid": mid,
            "uuid": uuid,
            "dfid": dfid,
            "token": token,
            "key": key,
            "show_resolution": 1,
            "data": [{ "video_id": id }],
        });
        let value = self.post_signed(
            HOST_GATEWAY,
            "/v1/video",
            Some(ROUTER_KMR_VIDEO),
            &[],
            &[],
            &body,
        )?;
        let env: Envelope<Vec<MvDetailItem>> =
            serde_json::from_value(value).map_err(decode_error)?;
        env.data
            .unwrap_or_default()
            .into_iter()
            .next()
            .map(|item| item.to_detail())
            .ok_or(ProviderError::NotFound)
    }

    fn set_track_liked(&self, track: &RemoteTrack, liked: bool) -> Result<(), ProviderError> {
        let Some(auth) = self.client.auth() else {
            return Err(ProviderError::Auth("尚未登录酷狗账号".to_string()));
        };
        let reference = self.liked_playlist_reference()?;
        let Some(track_id) = TrackId::decode(&track.id) else {
            return Err(ProviderError::Unsupported(format!(
                "无法识别的歌曲 id: {}",
                track.id
            )));
        };
        let hash = if !track_id.h128.is_empty() {
            track_id.h128.clone()
        } else {
            track_id.playback_hash().unwrap_or("").to_string()
        };
        if track_id.album_audio_id.is_empty() || hash.is_empty() {
            return Err(ProviderError::Unsupported(
                "歌曲缺少红心同步标识".to_string(),
            ));
        }
        let userid_text = auth.userid.to_string();
        if liked {
            let clienttime = now_secs().to_string();
            let body = liked_add_body(&auth, reference.listid, track, &track_id, &hash);
            let extra = [
                ("last_time", clienttime.as_str()),
                ("last_area", "gztx"),
                ("userid", userid_text.as_str()),
                ("token", auth.token.as_str()),
            ];
            let value = self.post_signed(
                HOST_GATEWAY,
                "/cloudlist.service/v6/add_song",
                None,
                &extra,
                &[],
                &body,
            )?;
            if let Some(err) = write_ack_error(&value) {
                return Err(err);
            }
        } else {
            let body = liked_remove_body(&auth, reference.listid, &track_id);
            let value = self.post_signed(
                HOST_GATEWAY,
                "/v4/delete_songs",
                Some(ROUTER_CLOUDLIST),
                &[],
                &[],
                &body,
            )?;
            if let Some(err) = write_ack_error(&value) {
                return Err(err);
            }
        }
        Ok(())
    }

    fn liked(&self, track: &RemoteTrack) -> Result<bool, ProviderError> {
        let reference = self.liked_playlist_reference()?;
        let detail = self.cloud_playlist(&reference)?;
        let Some(want) = TrackId::decode(&track.id) else {
            return Ok(false);
        };
        Ok(detail.tracks.iter().any(|candidate| {
            let Some(have) = TrackId::decode(&candidate.id) else {
                return false;
            };
            if !want.album_audio_id.is_empty() && !have.album_audio_id.is_empty() {
                return want.album_audio_id == have.album_audio_id;
            }
            match (want.playback_hash(), have.playback_hash()) {
                (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
                _ => false,
            }
        }))
    }
}

impl KugouProvider {
    /// Install (or clear) the account session used by authenticated calls.
    ///
    /// Cached stream URLs are scoped to the account that resolved them, so a
    /// login, logout or account switch must drop them: an anonymous 60-second
    /// trial URL must not be served after signing in to a member account.
    pub fn set_auth(&self, auth: Option<AuthMaterial>) {
        self.client.set_auth(auth);
        self.clear_stream_cache();
        // Never carry account A's personal-FM cursor into account B's session.
        if let Ok(mut state) = self.fm.lock() {
            state.cur_mark.clear();
        }
    }

    /// Drop every cached stream URL resolution.
    fn clear_stream_cache(&self) {
        if let Ok(mut map) = self.cache.lock() {
            map.clear();
        }
    }

    /// The account session currently in use, if any.
    pub fn auth(&self) -> Option<AuthMaterial> {
        self.client.auth()
    }

    /// Exchange the stored token for a fresh one and keep the result.
    ///
    /// Safe to call repeatedly and safe to call concurrently: the session is
    /// only replaced after a successful exchange, so a failed refresh (offline,
    /// server rejection) leaves the existing token in place and the caller keeps
    /// working with it.
    pub fn refresh_auth(&self) -> Result<AuthMaterial, ProviderError> {
        let _guard = self
            .refresh_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.exchange_token(|auth| {
            let login = LoginClient::new(self.client.settings(), auth.device.clone());
            login.refresh(auth)
        })
    }

    /// Whether the stored session is past its expiry and should be refreshed.
    ///
    /// Anonymous providers and sessions of unknown age report `false`/`true`
    /// respectively; see [`AuthMaterial::is_expired`].
    pub fn auth_needs_refresh(&self) -> bool {
        self.auth_needs_refresh_at(now_millis())
    }

    /// `auth_needs_refresh` against an explicit clock (tests, offline callers).
    pub fn auth_needs_refresh_at(&self, now_ms: u64) -> bool {
        self.client
            .auth()
            .map(|auth| auth.is_expired_at(now_ms))
            .unwrap_or(false)
    }

    /// Refresh the session if (and only if) it has expired.
    ///
    /// * `Ok(None)` — the stored token is still fresh; no network was used.
    /// * `Ok(Some(material))` — a new token was obtained and installed.
    /// * `Err(ProviderError::Auth(..))` — nobody is logged in.
    /// * `Err(other)` — the refresh failed; **the old token is still installed**
    ///   and remains usable, so callers should keep playing and retry later.
    ///
    /// Idempotent: calling it twice in a row performs one refresh at most.
    pub fn ensure_fresh(&self) -> Result<Option<AuthMaterial>, ProviderError> {
        self.ensure_fresh_at(now_millis())
    }

    /// `ensure_fresh` against an explicit clock.
    pub fn ensure_fresh_at(&self, now_ms: u64) -> Result<Option<AuthMaterial>, ProviderError> {
        self.ensure_fresh_with(now_ms, |auth| {
            let login = LoginClient::new(self.client.settings(), auth.device.clone());
            login.refresh(auth)
        })
    }

    /// `ensure_fresh` with an injected refresh implementation.
    ///
    /// The seam exists so the retry/expiry logic can be exercised offline; the
    /// production path passes `LoginClient::refresh`.
    pub fn ensure_fresh_with<F>(
        &self,
        now_ms: u64,
        refresh: F,
    ) -> Result<Option<AuthMaterial>, ProviderError>
    where
        F: FnOnce(&AuthMaterial) -> Result<AuthMaterial, ProviderError>,
    {
        let Some(auth) = self.client.auth() else {
            return Err(ProviderError::Auth("尚未登录酷狗账号".to_string()));
        };
        if !auth.is_expired_at(now_ms) {
            return Ok(None);
        }
        let _guard = self
            .refresh_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Another caller may have refreshed or switched accounts while we
        // waited for the lock; always exchange the session installed *now*.
        let Some(auth) = self.client.auth() else {
            return Err(ProviderError::Auth("尚未登录酷狗账号".to_string()));
        };
        if !auth.is_expired_at(now_ms) {
            return Ok(None);
        }
        let fresh = refresh(&auth)?;
        let current = self.client.auth();
        if should_install_refreshed_auth(current.as_ref(), auth.userid, &auth.token) {
            self.client.set_auth(Some(fresh.clone()));
            self.clear_stream_cache();
            return Ok(Some(fresh));
        }
        // A concurrent set_auth (switch/logout) superseded this exchange.
        Ok(None)
    }

    /// Run `op`, and if it fails with [`ProviderError::Auth`] refresh once and
    /// run it again.
    ///
    /// This is the 401/403 path: [`crate::client::map_http_status`] turns those
    /// statuses into `Auth`, so a caller only has to wrap the request. If the
    /// refresh fails or nobody is logged in, the original error is returned
    /// unchanged and the stored token is left alone.
    pub fn with_auth_retry<T>(
        &self,
        op: impl FnMut() -> Result<T, ProviderError>,
    ) -> Result<T, ProviderError> {
        self.with_auth_retry_using(op, |auth| {
            let login = LoginClient::new(self.client.settings(), auth.device.clone());
            login.refresh(auth)
        })
    }

    /// `with_auth_retry` with an injected refresh implementation.
    ///
    /// The seam exists so the 401 → refresh → retry sequence can be exercised
    /// offline; the production path passes `LoginClient::refresh`.
    pub fn with_auth_retry_using<T, F>(
        &self,
        mut op: impl FnMut() -> Result<T, ProviderError>,
        refresh: F,
    ) -> Result<T, ProviderError>
    where
        F: FnOnce(&AuthMaterial) -> Result<AuthMaterial, ProviderError>,
    {
        match op() {
            Ok(value) => Ok(value),
            Err(err @ ProviderError::Auth(_)) if self.client.auth().is_some() => {
                // Serialise refreshes like `refresh_auth` / `ensure_fresh`: two
                // concurrent 401s used to exchange the same old token twice, and
                // the second install could overwrite the first fresh token.
                // When another caller already replaced the token we failed
                // with, just retry with the fresh one instead of refreshing
                // again (and possibly invalidating the first new token).
                let failed_token = self.client.auth().map(|auth| auth.token);
                let refreshed = {
                    let _guard = self
                        .refresh_lock
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let current_token = self.client.auth().map(|auth| auth.token);
                    if current_token.is_some() && current_token != failed_token {
                        Ok(())
                    } else {
                        self.exchange_token(refresh).map(|_| ())
                    }
                };
                match refreshed {
                    Ok(()) => op(),
                    Err(refresh_err) => {
                        tracing::warn!(
                            %refresh_err,
                            "token refresh failed; keeping the stored session"
                        );
                        Err(err)
                    }
                }
            }
            Err(other) => Err(other),
        }
    }

    /// Shared tail of every refresh path: exchange, then install on success.
    ///
    /// Callers hold [`Self::refresh_lock`] so only one exchange runs at a time;
    /// the token here is read *inside* the lock, so a caller queued behind a
    /// finished refresh exchanges the new token rather than the stale one.
    fn exchange_token<F>(&self, refresh: F) -> Result<AuthMaterial, ProviderError>
    where
        F: FnOnce(&AuthMaterial) -> Result<AuthMaterial, ProviderError>,
    {
        let Some(auth) = self.client.auth() else {
            return Err(ProviderError::Auth("尚未登录酷狗账号".to_string()));
        };
        let fresh = refresh(&auth)?.with_renewed_expiry();
        let current = self.client.auth();
        if should_install_refreshed_auth(current.as_ref(), auth.userid, &auth.token) {
            self.client.set_auth(Some(fresh.clone()));
            self.clear_stream_cache();
            return Ok(fresh);
        }
        // Account B (or logout) replaced account A mid-exchange: keep B intact.
        current.ok_or_else(|| ProviderError::Auth("登录状态已变更，请重试".to_string()))
    }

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

    /// Drop cached stream URLs for one track/quality pair (M5-07 recovery).
    ///
    /// The next [`MusicProvider::stream`] call re-resolves a fresh signed URL
    /// instead of returning a possibly expired cached one. Other tracks and
    /// qualities keep their cache entries.
    pub fn invalidate_stream_cache(&self, id: &str, quality: AudioQuality) {
        let key = cache_key(id, quality);
        if let Ok(mut map) = self.cache.lock() {
            map.remove(&key);
        }
    }

    /// Number of cached stream URL entries (diagnostics/tests).
    pub fn cached_stream_count(&self) -> usize {
        self.cache.lock().map(|map| map.len()).unwrap_or(0)
    }
}

/// Which lyric documents a look-up should download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LyricFormats {
    /// One document: KRC when published, LRC otherwise (hash look-ups).
    Preferred,
    /// Every format that exists, so the caller can pick (tag look-ups).
    Both,
}

/// Drop candidates the download endpoint cannot be asked for.
///
/// A lyric id without its access key is a candidate the server will refuse, so
/// it must not win the duration comparison and hide a usable one.
/// Map one provider lyric candidate onto the public manual-search entry.
fn lyric_candidate_to_search(candidate: &LyricCandidate) -> LyricSearchCandidate {
    LyricSearchCandidate {
        id: candidate.id.as_str().to_string(),
        accesskey: candidate.accesskey.as_str().to_string(),
        title: candidate.song.as_str().to_string(),
        artist: candidate.singer.as_str().to_string(),
        duration_ms: candidate.duration.get(),
        // The KRC search endpoint exposes candidates that can be downloaded as
        // either word-level KRC or plain LRC; the picker shows this token and
        // `lyric_by_candidate` accepts either explicit format.
        format: "krc+lrc".to_string(),
    }
}

/// Wrap one downloaded payload in [RemoteLyric] for the requested format.
fn candidate_remote_lyric(format: &str, text: String) -> RemoteLyric {
    if format == "krc" {
        RemoteLyric {
            krc: Some(text),
            ..RemoteLyric::default()
        }
    } else {
        RemoteLyric {
            lrc: Some(text),
            ..RemoteLyric::default()
        }
    }
}

fn usable_lyric_candidates(candidates: Vec<LyricCandidate>) -> Vec<LyricCandidate> {
    candidates
        .into_iter()
        .filter(|item| !item.id.is_empty() && !item.accesskey.is_empty())
        .collect()
}

/// Search keyword for a tag-based lyric look-up.
///
/// The lyric endpoint wants "artist - title"; without an artist the title alone
/// is the whole keyword.
fn lyric_keyword(title: &str, artist: &str) -> String {
    let title = title.trim();
    let artist = artist.trim();
    if artist.is_empty() {
        title.to_string()
    } else if title.is_empty() {
        artist.to_string()
    } else {
        format!("{artist} - {title}")
    }
}

/// Quality token the URL endpoint understands.
/// Request body for adding one track to the account's 「我喜欢」 playlist
/// (`/cloudlist.service/v6/add_song`).
fn liked_add_body(
    auth: &AuthMaterial,
    listid: u64,
    track: &RemoteTrack,
    track_id: &TrackId,
    hash: &str,
) -> Value {
    json!({
        "userid": auth.userid,
        "token": auth.token,
        "listid": listid,
        "list_ver": 0,
        "type": 0,
        "slow_upload": 1,
        "scene": "false;null",
        "data": [{
            "number": 1,
            "name": track.title,
            "hash": hash,
            "size": 0,
            "sort": 0,
            "timelen": 0,
            "bitrate": 0,
            "album_id": json_id(&track_id.album_id),
            "mixsongid": json_id(&track_id.album_audio_id),
        }],
    })
}

/// Request body for removing one track from 「我喜欢」 (`/v4/delete_songs`).
fn liked_remove_body(auth: &AuthMaterial, listid: u64, track_id: &TrackId) -> Value {
    json!({
        "listid": listid,
        "userid": auth.userid,
        "data": [{ "fileid": json_id(&track_id.album_audio_id) }],
        "type": 0,
        "token": auth.token,
        "list_ver": 0,
    })
}

/// Ordered hosts for the newest-comments endpoint: HTTPS first, plaintext
/// HTTP only as a fallback when the upstream host has no working TLS. The
/// bool marks a plaintext response so the UI can label it.
fn newest_comment_hosts() -> [(&'static str, bool); 2] {
    [
        ("https://m.comment.service.kugou.com", false),
        (HOST_COMMENT_SERVICE, true),
    ]
}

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

/// Guard against an in-flight token exchange overwriting a newer session.
///
/// Only install when a session is still installed and both `userid` and the
/// old `token` match the exchange's starting credentials. A `None` session
/// means logout happened mid-exchange and must not be resurrected.
fn should_install_refreshed_auth(
    current: Option<&AuthMaterial>,
    expected_userid: u64,
    expected_token: &str,
) -> bool {
    match current {
        Some(current) => current.userid == expected_userid && current.token == expected_token,
        None => false,
    }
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

/// Turn one playable /v5/url answer into a stream description.
///
/// `requested` is what the caller asked for (kept so the UI can explain a
/// downgrade) and `free_part` records whether the winning request asked for the
/// free excerpt, which is the only reliable trial signal the endpoint gives.
fn stream_from_item(
    item: &UrlItem,
    candidate: &QualityCandidate,
    requested: AudioQuality,
    free_part: bool,
) -> Result<StreamInfo, ProviderError> {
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
    let duration_secs = seconds_of(item.time_length.get());
    Ok(StreamInfo {
        url: item.url.to_string(),
        quality,
        requested: Some(requested),
        bitrate_kbps: bitrate,
        format,
        duration_secs,
        audition_secs: if free_part { duration_secs } else { None },
        expires_at: item.expires_at(),
        headers: vec![
            ("User-Agent".to_string(), USER_AGENT.to_string()),
            ("Referer".to_string(), REFERER.to_string()),
        ],
    })
}

/// A non-zero second count as u32.
fn seconds_of(secs: u64) -> Option<u32> {
    if secs == 0 {
        None
    } else {
        Some(secs.min(u64::from(u32::MAX)) as u32)
    }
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

/// Keep the primary order and append tracks only the extra source has.
///
/// The original public playlist is the authority for order; a cloud copy can
/// still hold a song the public list dropped, so those are appended instead of
/// discarded, keyed by the mix-song id both sources share.
fn merge_tracks(mut primary: Vec<RemoteTrack>, extra: Vec<RemoteTrack>) -> Vec<RemoteTrack> {
    let mut seen: std::collections::HashSet<String> = primary.iter().map(track_identity).collect();
    for track in extra {
        if seen.insert(track_identity(&track)) {
            primary.push(track);
        }
    }
    primary
}

/// Identity shared by the public and cloud spellings of one song.
///
/// Both sources encode the same mix-song id in the first field of the track id,
/// but their rendition hash sets differ, so the full id is not stable across
/// sources.
fn track_identity(track: &RemoteTrack) -> String {
    let mix = track.id.split('|').next().unwrap_or("").trim();
    if !mix.is_empty() && mix != "0" {
        return format!("mix:{mix}");
    }
    format!(
        "meta:{}|{}|{}",
        track.title, track.artist, track.duration_ms
    )
}

/// Split a chart id of the form rankid|rank_cid.
fn split_rank_id(id: &str) -> (String, String) {
    match id.split_once('|') {
        Some((rank, cid)) if !cid.is_empty() => (rank.to_string(), cid.to_string()),
        Some((rank, _)) => (rank.to_string(), "0".to_string()),
        None => (id.to_string(), "0".to_string()),
    }
}

/// Read one value out of a Cookie header (tests only).
#[cfg(test)]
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
    use crate::models::Text;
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

    /// Read one value out of a query pair list.
    fn param(pairs: &[(String, String)], key: &str) -> Option<String> {
        pairs
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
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
        assert!(
            track
                .cover_url
                .as_deref()
                .is_some_and(|url| url.contains("/400/") && !url.contains("{size}")),
            "cover template must be resolved: {:?}",
            track.cover_url
        );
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
    fn cover_downloads_bytes_and_resolves_the_size_template() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        assert_eq!(
            resolve_cover_url("http://imge.kugou.com/stdmusic/{size}/a.jpg"),
            "http://imge.kugou.com/stdmusic/400/a.jpg"
        );
        assert_eq!(
            resolve_cover_url("https://img.test/cover.jpg"),
            "https://img.test/cover.jpg"
        );

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let body = b"\xFF\xD8\xFF\xE0fake-cover".to_vec();
        let served = body.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: image/jpeg\r\n\r\n",
                served.len()
            );
            stream.write_all(header.as_bytes()).expect("header");
            stream.write_all(&served).expect("body");
        });

        let bytes = provider()
            .cover(&format!("http://{addr}/stdmusic/{{size}}/cover.jpg"))
            .expect("cover bytes");
        assert_eq!(bytes, body);
        server.join().expect("server thread");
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
    fn stream_fresh_invalidation_only_drops_the_target_key() {
        let provider = provider();
        provider.remember("abc#high", &StreamInfo::default(), 1_000);
        provider.remember("zzz#lossless", &StreamInfo::default(), 1_000);
        assert_eq!(provider.cached_stream_count(), 2);
        provider.invalidate_stream_cache("abc", AudioQuality::High);
        assert_eq!(provider.cached_stream_count(), 1);
        let map = provider.cache.lock().expect("cache");
        assert!(!map.contains_key("abc#high"));
        assert!(
            map.contains_key("zzz#lossless"),
            "other cache keys must stay"
        );
    }

    #[test]
    fn cache_window_is_respected() {
        assert!(is_fresh(100, 200, 600));
        assert!(!is_fresh(100, 800, 600));
        assert!(!is_fresh(100, 100, 0));
        assert_eq!(cache_key("abc", AudioQuality::High), "abc#high");
    }

    #[test]
    fn changing_the_account_drops_cached_stream_urls() {
        let provider = provider();
        provider.remember("abc#high", &StreamInfo::default(), 1_000);
        assert!(
            provider
                .cache
                .lock()
                .expect("cache")
                .contains_key("abc#high")
        );
        provider.set_auth(None);
        assert!(
            provider.cache.lock().expect("cache").is_empty(),
            "cached stream URLs must not survive an account change"
        );
    }

    #[test]
    fn guest_account_needs_no_network() {
        let account = provider().account().expect("account");
        assert!(!account.logged_in);
        assert!(account.nickname.is_none());
        assert!(!account.vip);
    }

    #[test]
    fn merge_tracks_keeps_the_original_order_and_appends_only_new_songs() {
        fn track(mix: &str, title: &str) -> RemoteTrack {
            RemoteTrack {
                id: format!("{mix}|aaaa|bbbb|cccc|dddd|123"),
                title: title.to_string(),
                ..RemoteTrack::default()
            }
        }
        let primary = vec![track("101", "第一"), track("102", "第二")];
        let extra = vec![track("102", "第二（云端）"), track("103", "第三")];
        let merged = merge_tracks(primary, extra);
        assert_eq!(
            merged.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(),
            vec!["第一", "第二", "第三"],
            "the original order wins and only new mix ids are appended"
        );
        assert_eq!(merged[1].id.split('|').next(), Some("102"));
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
    fn album_and_rank_durations_are_already_milliseconds() {
        // album-songs.json audio_info.duration is 226873 (3:47), already ms.
        let env: Envelope<AlbumSongsData> =
            serde_json::from_value(fixture!("album-songs.json")).expect("envelope");
        let songs = env.data.expect("data").songs;
        assert_eq!(
            songs[0].to_remote().duration_ms,
            226_873,
            "album duration must not be multiplied by 1000 again"
        );
        // The chart payload carries audio_info.duration in ms when present.
        let song: crate::models::RankSong = serde_json::from_value(json!({
            "songname": "x", "author_name": "a", "album_id": 1, "album_audio_id": 2,
            "audio_info": {"hash": "aa".repeat(16), "duration": 240_500},
            "album_info": {"album_name": "al"}
        }))
        .expect("rank song");
        assert_eq!(song.to_remote().duration_ms, 240_500);
    }

    #[test]
    fn search_trans_param_deserializes_from_the_lowercase_key() {
        let env: Envelope<SearchData> =
            serde_json::from_value(fixture!("search-song.json")).expect("envelope");
        let first = &env.data.expect("data").lists[0];
        assert!(
            first.trans_param.is_some(),
            "trans_param must not be dropped by the PascalCase rename"
        );
    }

    #[test]
    fn search_has_more_uses_the_servers_served_page_size() {
        // The fixture answers page 1 with pagesize 2 and total 480 while the
        // caller requested a different size; 1 * 2 < 480 is true either way,
        // but for a server that clamps to 20 with total 100 and requested 30,
        // page 4 must still report more (4 * 30 = 120 >= 100 would stop early).
        let env: Envelope<SearchData> =
            serde_json::from_value(fixture!("search-song.json")).expect("envelope");
        let data = env.data.expect("data");
        assert_eq!(data.pagesize.get(), 2);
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
    fn search_lyrics_maps_candidates_to_public_entries() {
        let search: LyricSearch =
            serde_json::from_value(fixture!("lyric-search.json")).expect("lyric search");
        let mapped: Vec<_> = search
            .candidates
            .iter()
            .map(lyric_candidate_to_search)
            .collect();
        assert!(!mapped.is_empty());
        assert!(
            mapped
                .iter()
                .all(|c| !c.id.is_empty() && !c.accesskey.is_empty())
        );
        assert!(mapped.iter().all(|c| c.format == "krc+lrc"));
        assert!(mapped[0].duration_ms > 0);
        assert!(!mapped[0].title.is_empty());
    }

    #[test]
    fn lyric_text_search_pairs_carry_keyword_and_optional_duration() {
        let provider = provider();
        let pairs = provider.lyric_text_search_pairs("周杰伦 晴天", 269_000);
        assert_eq!(param(&pairs, "keyword").as_deref(), Some("周杰伦 晴天"));
        assert_eq!(param(&pairs, "duration").as_deref(), Some("269000"));
        assert_eq!(param(&pairs, "lrctxt").as_deref(), Some("1"));
        let bare = provider.lyric_text_search_pairs("晴天", 0);
        assert_eq!(param(&bare, "keyword").as_deref(), Some("晴天"));
        assert_eq!(param(&bare, "duration"), None);
        let empty = provider
            .search_lyrics("   ", 0)
            .expect_err("blank keyword is rejected");
        assert!(matches!(empty, ProviderError::Unsupported(_)), "{empty:?}");
    }

    #[test]
    fn lyric_by_candidate_rejects_blank_fields_and_wraps_remote_lyrics() {
        let provider = provider();
        let missing = provider
            .lyric_by_candidate("", "key", "krc")
            .expect_err("blank id");
        assert!(
            matches!(missing, ProviderError::Unsupported(_)),
            "{missing:?}"
        );
        let missing_key = provider
            .lyric_by_candidate("42", "  ", "lrc")
            .expect_err("blank accesskey");
        assert!(
            matches!(missing_key, ProviderError::Unsupported(_)),
            "{missing_key:?}"
        );
        let krc = candidate_remote_lyric("krc", "[0,100]krc".to_string());
        assert_eq!(krc.krc.as_deref(), Some("[0,100]krc"));
        assert!(krc.lrc.is_none());
        let lrc = candidate_remote_lyric("lrc", "[00:01.00]x".to_string());
        assert_eq!(lrc.lrc.as_deref(), Some("[00:01.00]x"));
        assert!(lrc.krc.is_none());
    }

    #[test]
    #[ignore = "hits the live Kugou lyric search API"]
    fn live_lyric_search_and_candidate_download_smoke() {
        let provider = provider();
        let candidates = provider
            .search_lyrics("周杰伦 晴天", 269_000)
            .expect("lyric search");
        let first = candidates.first().expect("at least one lyric candidate");
        let lyric = provider
            .lyric_by_candidate(&first.id, &first.accesskey, &first.format)
            .expect("candidate download");
        assert!(lyric.lrc.is_some() || lyric.krc.is_some());
    }

    #[test]
    fn lyric_keyword_joins_artist_and_title() {
        assert_eq!(lyric_keyword("发如雪", "周杰伦"), "周杰伦 - 发如雪");
        assert_eq!(lyric_keyword("发如雪", ""), "发如雪");
        assert_eq!(lyric_keyword("发如雪", "   "), "发如雪");
        assert_eq!(lyric_keyword(" 发如雪 ", " 周杰伦 "), "周杰伦 - 发如雪");
        assert_eq!(lyric_keyword("", ""), "");
    }

    #[test]
    fn lyric_hash_pairs_lowercase_the_hash_and_add_the_mix_id() {
        let provider = provider();
        let pairs = provider.lyric_hash_pairs("ABCDEF", "32029513");
        assert_eq!(param(&pairs, "hash").as_deref(), Some("abcdef"));
        assert_eq!(param(&pairs, "album_audio_id").as_deref(), Some("32029513"));
        assert_eq!(param(&pairs, "lrctxt").as_deref(), Some("1"));
        assert_eq!(param(&pairs, "man").as_deref(), Some("no"));
        assert_eq!(param(&pairs, "keyword"), None);
        assert!(param(&pairs, "appid").is_some());
        assert!(param(&pairs, "clientver").is_some());
        let bare = provider.lyric_hash_pairs("abcdef", "");
        assert_eq!(param(&bare, "album_audio_id"), None);
    }

    #[test]
    fn lyric_text_pairs_build_a_keyword_query() {
        let provider = provider();
        let request = LyricRequest {
            hash: None,
            title: "发如雪".to_string(),
            artist: "周杰伦".to_string(),
            duration_ms: 299_000,
        };
        let pairs = provider.lyric_text_pairs(&request).expect("pairs");
        assert_eq!(param(&pairs, "keyword").as_deref(), Some("周杰伦 - 发如雪"));
        assert_eq!(param(&pairs, "duration").as_deref(), Some("299000"));
        assert_eq!(param(&pairs, "lrctxt").as_deref(), Some("1"));
        assert_eq!(param(&pairs, "man").as_deref(), Some("no"));
        assert_eq!(param(&pairs, "hash"), None);
        assert!(param(&pairs, "appid").is_some());
        assert!(param(&pairs, "clientver").is_some());
    }

    #[test]
    fn lyric_text_pairs_omit_an_unknown_duration() {
        let provider = provider();
        let request = LyricRequest {
            hash: None,
            title: "发如雪".to_string(),
            artist: String::new(),
            duration_ms: 0,
        };
        let pairs = provider.lyric_text_pairs(&request).expect("pairs");
        assert_eq!(param(&pairs, "keyword").as_deref(), Some("发如雪"));
        assert_eq!(param(&pairs, "duration"), None);
    }

    #[test]
    fn lyric_text_pairs_need_a_title_or_artist() {
        let provider = provider();
        let request = LyricRequest {
            hash: None,
            title: "  ".to_string(),
            artist: String::new(),
            duration_ms: 0,
        };
        assert!(matches!(
            provider.lyric_text_pairs(&request),
            Err(ProviderError::Unsupported(_))
        ));
    }

    #[test]
    fn lyric_candidates_without_a_download_key_are_dropped() {
        let search: LyricSearch =
            serde_json::from_value(fixture!("lyric-search.json")).expect("lyric search");
        let usable = usable_lyric_candidates(search.candidates);
        assert_eq!(usable.len(), 1);
        assert_eq!(
            pick_lyric_candidate(&usable, 299_000, LYRIC_TOLERANCE_MS).map(|item| item.id.as_str()),
            Some("164610279")
        );
        assert!(
            pick_lyric_candidate(&usable, 180_000, LYRIC_TOLERANCE_MS).is_none(),
            "a two-minute track must not take the five-minute rendition's lyrics"
        );
    }

    #[test]
    fn a_candidate_without_a_key_is_never_downloaded() {
        let broken = LyricCandidate {
            id: Text("1234".to_string()),
            ..LyricCandidate::default()
        };
        let no_id = LyricCandidate {
            accesskey: Text("KEY".to_string()),
            ..LyricCandidate::default()
        };
        assert!(usable_lyric_candidates(vec![broken, no_id]).is_empty());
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

    #[test]
    fn stream_from_item_separates_requested_and_delivered() {
        let item: UrlItem = serde_json::from_value(fixture!("url-128.json")).expect("url item");
        let candidate = QualityCandidate {
            quality: AudioQuality::Standard,
            hash: "b529ac4852b0262f39e2a3332e3be436".to_string(),
            bitrate_kbps: 128,
        };
        let info =
            stream_from_item(&item, &candidate, AudioQuality::Lossless, false).expect("stream");
        assert_eq!(info.quality, AudioQuality::Standard);
        assert_eq!(info.requested, Some(AudioQuality::Lossless));
        assert_eq!(info.bitrate_kbps, 128);
        assert_eq!(info.format, "mp3");
        assert_eq!(info.duration_secs, Some(255));
        assert_eq!(info.audition_secs, None);
        assert!(!info.is_audition());
        let line = info.describe_quality();
        assert!(line.contains("请求 无损"), "{line}");
        assert!(line.contains("实得 标准"), "{line}");
        assert!(!line.contains("试听"), "{line}");

        // The IsFreePart=1 request is the endpoint's trial channel.
        let trial =
            stream_from_item(&item, &candidate, AudioQuality::Lossless, true).expect("trial");
        assert_eq!(trial.audition_secs, Some(255));
        assert!(trial.is_audition());
        assert!(trial.describe_quality().contains("试听 255 秒"));
    }

    #[test]
    fn stream_description_omits_the_request_when_it_matches() {
        let mut info = StreamInfo {
            quality: AudioQuality::High,
            bitrate_kbps: 320,
            format: "mp3".to_string(),
            requested: Some(AudioQuality::High),
            ..Default::default()
        };
        assert_eq!(info.describe_quality(), "高品 320 kbps mp3");
        info.requested = None;
        info.duration_secs = Some(200);
        assert_eq!(info.describe_quality(), "高品 320 kbps mp3 · 200 秒");
    }

    /// Every tier a track advertises must have its hash in the id, and every
    /// hash in the id must be advertised.
    fn assert_qualities_match_hashes(track: &RemoteTrack) {
        let id = TrackId::decode(&track.id).expect("track id");
        let pairs = [
            (AudioQuality::Standard, id.h128.as_str()),
            (AudioQuality::High, id.h320.as_str()),
            (AudioQuality::Lossless, id.hflac.as_str()),
            (AudioQuality::HiRes, id.hsuper.as_str()),
        ];
        for (quality, hash) in pairs {
            assert_eq!(
                track.qualities.contains(&quality),
                !hash.is_empty(),
                "{quality:?} advertised={} hash={hash:?} in {:?}",
                track.qualities.contains(&quality),
                track.qualities
            );
        }
    }

    #[test]
    fn album_fixture_uses_one_hash_per_tier() {
        let env: Envelope<AlbumSongsData> =
            serde_json::from_value(fixture!("album-songs.json")).expect("envelope");
        let songs = env.data.expect("data").songs;
        let first = songs[0].to_remote();
        assert_eq!(
            first.qualities,
            vec![
                AudioQuality::Standard,
                AudioQuality::High,
                AudioQuality::Lossless
            ]
        );
        let id = TrackId::decode(&first.id).expect("id");
        assert_eq!(id.h128, "16C8AB298231370293D16BCF9E5FF9B6");
        // hash_high is empty here; the 320 tier must come from hash_320.
        assert_eq!(id.h320, "9A8AAD4E01CC443812DC48B7DA5BA101");
        assert_eq!(id.hflac, "A527C2F783886AFBEF99640F8A28A3C2");
        assert!(id.hsuper.is_empty());

        // Second song carries both 320 spellings with different values: the
        // one used for the tier decision and the id must be hash_320.
        let second = songs[1].to_remote();
        let id = TrackId::decode(&second.id).expect("id");
        assert_eq!(id.h320, "FF4D2EE0427E2BB64B712D0EFC6CFDB0");
        assert_ne!(id.h320, "9A83DEDF41C9A59C1774D80A7775053F");
        for song in &songs {
            assert_qualities_match_hashes(&song.to_remote());
        }
    }

    #[test]
    fn rank_fixture_uses_one_hash_per_tier() {
        let env: Envelope<RankAudioData> =
            serde_json::from_value(fixture!("rank-audio.json")).expect("envelope");
        let songs = env.data.expect("data").songlist;
        let first = songs[0].to_remote();
        assert_eq!(
            first.qualities,
            vec![AudioQuality::High, AudioQuality::Lossless]
        );
        let id = TrackId::decode(&first.id).expect("id");
        assert_eq!(id.h320, "582D91DA7660049133AB9BFE73E29F46");
        assert_ne!(id.h320, "3AE90492A99FF908448C226FE4AE05FD");
        assert_eq!(id.hflac, "54F67DC7084DE3525E02D5B7986F6D59");
        assert!(id.h128.is_empty(), "the chart payload has no 128 hash");
        for song in &songs {
            assert_qualities_match_hashes(&song.to_remote());
        }
    }
}
#[cfg(test)]
mod login_tests {
    use super::*;
    use mm_core::account::DeviceIdentity;
    use mm_core::config::Platform;

    fn settings() -> ProviderSettings {
        ProviderSettings::default()
    }

    fn device() -> DeviceIdentity {
        DeviceIdentity {
            guid: "550e8400-e29b-41d4-a716-446655440000".to_string(),
            mid: "308741372901437977228425563242293240765".to_string(),
            dfid: "-".to_string(),
            dev: "MoreMusic".to_string(),
            mac: "02:00:00:00:00:01".to_string(),
            webgl: "12345".to_string(),
        }
    }

    fn auth() -> AuthMaterial {
        AuthMaterial::new(Platform::Lite, 7, "token-abc", device())
    }

    #[test]
    fn guest_provider_has_no_session() {
        let provider = KugouProvider::new(&settings());
        assert!(provider.auth().is_none());
        assert!(provider.client().auth().is_none());
        match provider.refresh_auth() {
            Err(ProviderError::Auth(message)) => assert!(message.contains("登录")),
            other => panic!("expected auth error, got {other:?}"),
        }
    }

    #[test]
    fn auth_can_be_installed_and_cleared() {
        let provider = KugouProvider::new(&settings());
        provider.set_auth(Some(auth()));
        assert_eq!(provider.auth().map(|item| item.userid), Some(7));
        let cookie = provider.client().cookie().expect("session cookie");
        assert!(cookie.contains("token=token-abc"));
        assert!(cookie.contains("userid=7"));
        provider.set_auth(None);
        assert!(provider.auth().is_none());
    }

    #[test]
    fn logged_in_candidates_escalate_before_degrading() {
        let provider = KugouProvider::new(&settings());
        let mut track = TrackId::new("100", "9");
        track.h128 = "aa".repeat(16);
        track.h320 = "bb".repeat(16);
        track.hflac = "cc".repeat(16);
        let tiers = |candidates: Vec<QualityCandidate>| {
            candidates
                .iter()
                .map(|candidate| candidate.quality)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            tiers(provider.ordered_candidates(&track, AudioQuality::High)),
            vec![
                AudioQuality::High,
                AudioQuality::Standard,
                AudioQuality::Lossless
            ]
        );
        provider.set_auth(Some(auth()));
        assert_eq!(
            tiers(provider.ordered_candidates(&track, AudioQuality::High)),
            vec![
                AudioQuality::High,
                AudioQuality::Lossless,
                AudioQuality::Standard
            ]
        );
    }

    fn expired_auth() -> AuthMaterial {
        auth().with_expiry_ms(1_000)
    }

    fn fresh_auth(token: &str) -> AuthMaterial {
        let mut material = AuthMaterial::new(Platform::Lite, 7, token, device());
        material.t1 = "t1-new".to_string();
        material
    }

    #[test]
    fn url_query_takes_clientver_from_the_platform() {
        for platform in [Platform::Lite, Platform::Standard] {
            let mut cfg = settings();
            cfg.platform = platform;
            let provider = KugouProvider::new(&cfg);
            let query = provider.url_query("HASH", "aa", "alb", AudioQuality::Standard, false);
            let value = |key: &str| {
                query
                    .iter()
                    .find(|(name, _)| name == key)
                    .map(|(_, item)| item.clone())
            };
            let clientver = platform.clientver().to_string();
            assert_eq!(value("clientver").as_deref(), Some(clientver.as_str()));
            assert_eq!(value("version").as_deref(), Some(clientver.as_str()));
            let pid = platform.pid().to_string();
            assert_eq!(value("pid").as_deref(), Some(pid.as_str()));

            // The signed request keeps exactly one clientver and one version:
            // the platform value, never the old hard-coded 11430.
            let pairs: Vec<(&str, &str)> = query
                .iter()
                .map(|(key, item)| (key.as_str(), item.as_str()))
                .collect();
            let signed =
                provider
                    .client()
                    .signed_url(&format!("{HOST_GATEWAY}/v5/url"), &pairs, b"");
            assert_eq!(signed.matches("clientver=").count(), 1, "{signed}");
            assert!(
                signed.contains(&format!("clientver={clientver}")),
                "{signed}"
            );
            assert!(signed.contains(&format!("version={clientver}")), "{signed}");
            assert!(
                signed.contains(&format!("appid={}", platform.appid())),
                "{signed}"
            );
            assert!(!signed.contains("clientver=11430"), "{signed}");
            assert!(!signed.contains("version=11430"), "{signed}");
        }
    }

    #[test]
    fn user_playlist_request_carries_the_reference_fields() {
        let body = user_playlist_body(42, "tok", 3);
        assert_eq!(body["userid"], serde_json::json!(42));
        assert_eq!(body["token"], serde_json::json!("tok"));
        assert_eq!(
            body["total_ver"],
            serde_json::json!(USER_PLAYLIST_TOTAL_VER)
        );
        assert_eq!(body["type"], serde_json::json!(2));
        assert_eq!(body["page"], serde_json::json!(3));
        assert_eq!(body["pagesize"], serde_json::json!(USER_PLAYLIST_PAGE_SIZE));
    }

    #[test]
    fn ensure_fresh_leaves_a_live_session_alone() {
        let provider = KugouProvider::new(&settings());
        provider.set_auth(Some(auth().with_expiry_ms(now_millis() + 60_000)));
        let result = provider.ensure_fresh_with(now_millis(), |_| {
            panic!("a live token must not be refreshed");
        });
        assert!(matches!(result, Ok(None)));
    }

    #[test]
    fn ensure_fresh_is_idempotent() {
        let provider = KugouProvider::new(&settings());
        provider.set_auth(Some(expired_auth()));
        let first = provider
            .ensure_fresh_with(now_millis(), |old| {
                assert_eq!(old.token, "token-abc");
                Ok(fresh_auth("token-new"))
            })
            .expect("refresh");
        let installed = first.expect("a refresh happened");
        assert_eq!(installed.token, "token-new");
        assert_eq!(
            provider.auth().map(|item| item.token),
            Some("token-new".to_string())
        );
        assert!(!provider.auth_needs_refresh());

        // Second call: nothing to do, no refresh.
        let second = provider.ensure_fresh_with(now_millis(), |_| {
            panic!("a refreshed token must not be refreshed again");
        });
        assert!(matches!(second, Ok(None)));
    }

    #[test]
    fn a_failed_refresh_keeps_the_stored_token() {
        let provider = KugouProvider::new(&settings());
        provider.set_auth(Some(expired_auth()));
        let result = provider.ensure_fresh_with(now_millis(), |_| {
            Err(ProviderError::Network("offline".to_string()))
        });
        assert!(matches!(result, Err(ProviderError::Network(_))));
        let kept = provider.auth().expect("session kept");
        assert_eq!(kept.token, "token-abc");
        assert_eq!(kept.userid, 7);
        assert!(
            provider.auth_needs_refresh(),
            "still expired, retried later"
        );
    }

    #[test]
    fn ensure_fresh_needs_a_session() {
        let provider = KugouProvider::new(&settings());
        assert!(!provider.auth_needs_refresh());
        match provider.ensure_fresh() {
            Err(ProviderError::Auth(message)) => assert!(message.contains("登录")),
            other => panic!("expected auth error, got {other:?}"),
        }
    }

    #[test]
    fn auth_errors_refresh_once_and_retry() {
        let provider = KugouProvider::new(&settings());
        provider.set_auth(Some(expired_auth()));
        let mut attempts = 0;
        let result = provider.with_auth_retry_using(
            || {
                attempts += 1;
                if attempts == 1 {
                    Err(ProviderError::Auth("HTTP 401".to_string()))
                } else {
                    Ok("payload")
                }
            },
            |old| {
                assert_eq!(old.token, "token-abc");
                Ok(fresh_auth("token-new"))
            },
        );
        assert_eq!(result.expect("retried"), "payload");
        assert_eq!(attempts, 2);
        assert_eq!(
            provider.auth().map(|item| item.token),
            Some("token-new".to_string())
        );
    }

    #[test]
    fn auth_retry_returns_the_original_error_when_refresh_fails() {
        let provider = KugouProvider::new(&settings());
        provider.set_auth(Some(expired_auth()));
        let mut attempts = 0;
        let result: Result<(), ProviderError> = provider.with_auth_retry_using(
            || {
                attempts += 1;
                Err(ProviderError::Auth("HTTP 403".to_string()))
            },
            |_| Err(ProviderError::Network("offline".to_string())),
        );
        match result {
            Err(ProviderError::Auth(message)) => assert_eq!(message, "HTTP 403"),
            other => panic!("expected the original auth error, got {other:?}"),
        }
        assert_eq!(attempts, 1, "a failed refresh must not retry the request");
        assert_eq!(
            provider.auth().map(|item| item.token),
            Some("token-abc".to_string())
        );
    }

    #[test]
    fn refreshed_auth_install_guard_checks_userid_and_old_token() {
        let current = fresh_auth("tok-current");
        assert!(should_install_refreshed_auth(
            Some(&current),
            current.userid,
            "tok-current"
        ));
        assert!(!should_install_refreshed_auth(
            Some(&current),
            current.userid,
            "tok-old"
        ));
        assert!(!should_install_refreshed_auth(
            Some(&current),
            current.userid + 1,
            "tok-current"
        ));
        assert!(!should_install_refreshed_auth(None, 7, "tok-current"));
    }

    #[test]
    fn concurrent_account_switch_during_exchange_is_not_overwritten() {
        let account_b = AuthMaterial::new(
            Platform::Lite,
            99,
            "token-of-account-b".to_string(),
            device(),
        )
        .with_expiry_ms(now_millis() + 3_600_000);

        // 1) exchange_token path (via with_auth_retry_using).
        let provider = KugouProvider::new(&settings());
        provider.set_auth(Some(expired_auth()));
        let result: Result<(), ProviderError> = provider.with_auth_retry_using(
            || Err(ProviderError::Auth("HTTP 401".to_string())),
            |_| {
                // Simulate the user switching to account B while HTTP refresh runs.
                provider.set_auth(Some(account_b.clone()));
                Ok(fresh_auth("refreshed-token-of-a"))
            },
        );
        assert!(
            result.is_err(),
            "retry ran with B's auth and returned 401 again"
        );
        let active = provider.auth().expect("B still installed");
        assert_eq!(active.userid, 99);
        assert_eq!(active.token, "token-of-account-b");

        // 2) ensure_fresh_with path.
        let provider2 = KugouProvider::new(&settings());
        provider2.set_auth(Some(expired_auth()));
        let outcome = provider2
            .ensure_fresh_with(now_millis(), |_| {
                provider2.set_auth(Some(account_b.clone()));
                Ok(fresh_auth("refreshed-token-of-a"))
            })
            .expect("ensure_fresh_with");
        assert!(outcome.is_none());
        let active2 = provider2.auth().expect("B still installed");
        assert_eq!(active2.userid, 99);
        assert_eq!(active2.token, "token-of-account-b");

        // 3) Logout during refresh must not resurrect account A.
        let provider3 = KugouProvider::new(&settings());
        provider3.set_auth(Some(expired_auth()));
        let outcome3 = provider3
            .ensure_fresh_with(now_millis(), |_| {
                provider3.set_auth(None);
                Ok(fresh_auth("refreshed-token-of-a"))
            })
            .expect("ensure_fresh_with logout");
        assert!(outcome3.is_none());
        assert!(provider3.auth().is_none(), "logout stays logged out");
    }

    #[test]
    fn set_auth_resets_personal_fm_cursor() {
        let provider = KugouProvider::new(&settings());
        provider.set_auth(Some(auth()));
        if let Ok(mut cursor) = provider.fm.lock() {
            cursor.cur_mark = "account-a-cursor".to_string();
        }
        assert_eq!(
            provider
                .fm
                .lock()
                .map(|c| c.cur_mark.clone())
                .unwrap_or_default(),
            "account-a-cursor"
        );
        let mut next = auth();
        next.userid = 99;
        next.token = "other-token".to_string();
        provider.set_auth(Some(next));
        assert!(
            provider
                .fm
                .lock()
                .map(|c| c.cur_mark.is_empty())
                .unwrap_or(false),
            "FM cursor cleared on account switch"
        );
    }

    #[test]
    fn anonymous_requests_do_not_refresh() {
        let provider = KugouProvider::new(&settings());
        let result: Result<(), ProviderError> = provider.with_auth_retry_using(
            || Err(ProviderError::Auth("nobody".to_string())),
            |_| panic!("anonymous providers have nothing to refresh"),
        );
        assert!(matches!(result, Err(ProviderError::Auth(_))));
    }

    fn provider() -> KugouProvider {
        KugouProvider::new(&settings())
    }

    #[test]
    fn fm_body_carries_platform_key_track_hash_and_cursor() {
        let provider = provider();
        let track = RemoteTrack {
            id: "571077544|29294B7326C96E05706E02D6979E82FB|BBB112675FE99E09B59C90AB4B0BDEDC|||80495694"
                .to_string(),
            title: "你的泪滴像倾盆大雨".to_string(),
            artist: "Zy".to_string(),
            ..RemoteTrack::default()
        };
        provider.fm.lock().expect("fm").cur_mark = "cursor-9".to_string();
        let body = provider.fm_body("play", Some(&track));
        assert_eq!(body["action"], "play");
        assert_eq!(body["cur_mark"], "cursor-9");
        assert_eq!(body["hash"], "29294B7326C96E05706E02D6979E82FB");
        assert_eq!(body["songid"], 571077544);
        assert_eq!(body["platform"], "ios");
        assert_eq!(body["fakem"], FM_FAKEM);
        assert_eq!(body["key"].as_str().map(str::len), Some(32));
        assert_eq!(body["appid"], 3116);

        let trash = provider.fm_body("garbage", Some(&track));
        assert_eq!(trash["action"], "garbage");
        assert_eq!(trash["hash"], "29294B7326C96E05706E02D6979E82FB");
    }

    #[test]
    fn guest_and_logged_in_request_bodies_pick_the_right_account_fields() {
        let provider = provider();
        assert_eq!(provider.daily_body()["userid"], "0");
        assert!(provider.fm_body("play", None).get("userid").is_none());

        provider.set_auth(Some(auth()));
        assert_eq!(provider.daily_body()["userid"], "7");
        let body = provider.fm_body("play", None);
        assert_eq!(body["userid"], 7);
        assert_eq!(body["kguid"], 7);
        assert_eq!(body["token"], "token-abc");
    }

    #[test]
    fn cloud_metadata_routes_comments_mv_and_likes_without_changing_the_stream_id() {
        let mut provider = provider();
        provider.set_auth(Some(auth()));
        provider.client.mock_response = Some(|url, body| {
            if url.contains("/mcomment/v1/cmtlist?") {
                assert!(url.contains("mixsongid=789"));
                return json!({"status":1,"list":[]});
            }
            let body: Value = serde_json::from_str(body).unwrap();
            if url.contains("/kmr/v1/audio/mv?") {
                assert_eq!(body["data"][0]["album_audio_id"], "789");
                return json!({"status":1,"data":[]});
            }
            if url.contains("/v7/get_all_list?") {
                return json!({"status":1,"data":{"info":[{"listid":2,"collection_id":"test","name":"我喜欢","is_def":2}]}});
            }
            assert!(url.contains("/cloudlist.service/v6/add_song?"));
            assert_eq!(body["data"][0]["mixsongid"], 789);
            assert_eq!(body["data"][0]["hash"], "abc123");
            json!({"status":1})
        });
        let id = "cloud:123:456:789:abc123:artist: title.mp3";
        let track = RemoteTrack {
            id: id.into(),
            ..Default::default()
        };
        provider.comments(id, CommentSort::Hot, 1, 30).unwrap();
        provider.track_mvs(id).unwrap();
        provider.set_track_liked(&track, true).unwrap();
        assert_eq!(provider.to_track(&track).remote_id.as_deref(), Some(id));
        assert!(
            provider
                .comments("cloud:1:2::abc123:name", CommentSort::Hot, 1, 30)
                .is_err()
        );
        assert_eq!(
            TrackId::decode("789|abc123||||55").unwrap().album_audio_id,
            "789"
        );
    }

    #[test]
    fn like_request_bodies_match_the_cloudlist_contract() {
        let account = auth();
        let track = RemoteTrack {
            id: "32100650|B3A52A7A958BF0AED0EBFBA2E9A818B7|1B56126A8A03924F1DD066259C095CBC|||966846"
                .to_string(),
            title: "晴天".to_string(),
            ..RemoteTrack::default()
        };
        let track_id = TrackId::decode(&track.id).expect("track id");
        let add = liked_add_body(
            &account,
            2,
            &track,
            &track_id,
            "B3A52A7A958BF0AED0EBFBA2E9A818B7",
        );
        assert_eq!(add["listid"], 2);
        assert_eq!(add["userid"], 7);
        assert_eq!(add["token"], "token-abc");
        assert_eq!(add["type"], 0);
        assert_eq!(add["slow_upload"], 1);
        let item = &add["data"][0];
        assert_eq!(item["number"], 1);
        assert_eq!(item["name"], "晴天");
        assert_eq!(item["hash"], "B3A52A7A958BF0AED0EBFBA2E9A818B7");
        assert_eq!(item["album_id"], 966846);
        assert_eq!(item["mixsongid"], 32100650);

        let remove = liked_remove_body(&account, 2, &track_id);
        assert_eq!(remove["listid"], 2);
        assert_eq!(remove["token"], "token-abc");
        assert_eq!(remove["data"][0]["fileid"], 32100650);
    }

    #[test]
    fn cloudlist_remove_fixture_accepts_the_like_response_contract() {
        let value: Value =
            serde_json::from_str(include_str!("../../../fixtures/kugou/like-success.json"))
                .expect("like fixture");
        assert!(map_api_error(&value).is_none());
    }

    #[test]
    fn write_failure_envelopes_are_rejected() {
        let like_failure: Value =
            serde_json::from_str(include_str!("../../../fixtures/kugou/like-failure.json"))
                .expect("like failure fixture");
        match write_ack_error(&like_failure) {
            Some(ProviderError::Api { code, message }) => {
                assert_eq!(code, 20010);
                assert!(message.contains("歌单"), "{message}");
            }
            other => panic!("expected api error, got {other:?}"),
        }
        let fm_failure: Value = serde_json::from_str(include_str!(
            "../../../fixtures/kugou/fm-feedback-failure.json"
        ))
        .expect("fm failure fixture");
        match write_ack_error(&fm_failure) {
            Some(ProviderError::Api { message, .. }) => {
                assert!(message.contains("反馈过于频繁"), "{message}");
            }
            other => panic!("expected api error, got {other:?}"),
        }
        let like_success: Value =
            serde_json::from_str(include_str!("../../../fixtures/kugou/like-success.json"))
                .expect("like success fixture");
        assert!(write_ack_error(&like_success).is_none());
    }

    #[test]
    fn write_failure_envelope_over_mock_http_is_rejected() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let body = include_str!("../../../fixtures/kugou/like-failure.json").to_string();
        let served = body.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                served.len()
            );
            stream.write_all(header.as_bytes()).expect("header");
            stream.write_all(served.as_bytes()).expect("body");
        });

        let client = provider().client().clone();
        let value = client
            .post_json_body_with(
                &format!("http://{addr}/cloudlist.service/v6/add_song"),
                None,
                "{}",
                &[],
            )
            .expect("mock HTTP 200 envelope");
        match write_ack_error(&value) {
            Some(ProviderError::Api { code, message }) => {
                assert_eq!(code, 20010);
                assert!(message.contains("歌单"), "{message}");
            }
            other => panic!("expected api error, got {other:?}"),
        }
        server.join().expect("server thread");
    }

    #[test]
    fn newest_comment_hosts_prefer_https_and_mark_plaintext_fallback() {
        let hosts = newest_comment_hosts();
        assert!(hosts[0].0.starts_with("https://"), "{:?}", hosts[0]);
        assert!(!hosts[0].1);
        assert!(hosts[1].0.starts_with("http://"), "{:?}", hosts[1]);
        assert!(hosts[1].1);
    }

    #[test]
    fn live_like_write_roundtrip_when_account_env_is_set() {
        let Ok(token) = std::env::var("MOREMUSIC_KUGOU_TOKEN") else {
            return;
        };
        let userid = std::env::var("MOREMUSIC_KUGOU_USERID")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(0);
        if token.trim().is_empty() || userid == 0 {
            return;
        }
        let provider = provider();
        let mut material = AuthMaterial::new(Platform::Lite, userid, token.trim(), device());
        material.saved_at = now_secs().max(0) as u64;
        provider.set_auth(Some(material));
        let track = RemoteTrack {
            id: "32100650|B3A52A7A958BF0AED0EBFBA2E9A818B7|1B56126A8A03924F1DD066259C095CBC|||966846"
                .to_string(),
            title: "晴天".to_string(),
            ..RemoteTrack::default()
        };
        let before = provider.liked(&track).expect("liked state");
        provider.set_track_liked(&track, true).expect("add like");
        assert!(provider.liked(&track).expect("liked after add"));
        if !before {
            provider
                .set_track_liked(&track, false)
                .expect("restore unlike");
        }
        let _ = provider.fm_feedback(&track, FmFeedback::CancelLike);
    }

    #[test]
    fn like_requires_a_stored_login_before_any_network_call() {
        let provider = provider();
        let track = RemoteTrack {
            id: "1|a|b|||2".to_string(),
            ..RemoteTrack::default()
        };
        assert!(matches!(
            provider.set_track_liked(&track, true),
            Err(ProviderError::Auth(_))
        ));
        assert!(matches!(
            provider.set_track_liked(&track, false),
            Err(ProviderError::Auth(_))
        ));
    }

    #[test]
    #[ignore = "hits the live Kugou API"]
    fn live_discovery_and_comments_smoke() {
        let provider = provider();
        for category in [
            SearchCategory::All,
            SearchCategory::Song,
            SearchCategory::Playlist,
            SearchCategory::Album,
            SearchCategory::Artist,
            SearchCategory::Mv,
        ] {
            let page = provider
                .search_category(&CategorySearchRequest {
                    query: "周杰伦".to_string(),
                    category,
                    page: 1,
                    page_size: 2,
                })
                .unwrap_or_else(|err| panic!("category {category:?}: {err}"));
            assert!(
                !page.items.is_empty(),
                "category {category:?} returned no hits"
            );
        }
        assert!(!provider.artists().expect("artists").is_empty());
        assert!(!provider.recommended_albums().expect("albums").is_empty());
        assert!(
            !provider
                .recommended_playlists()
                .expect("playlists")
                .is_empty()
        );
        assert!(
            !provider
                .recommended_songs()
                .expect("recommended songs")
                .is_empty()
        );
        assert!(!provider.daily_songs().expect("daily songs").is_empty());

        let artist = provider.artist("3520").expect("artist");
        assert_eq!(artist.info.name, "周杰伦");
        assert!(!artist.hot_songs.is_empty());
        assert!(!artist.albums.is_empty());

        let songs = provider
            .search_category(&CategorySearchRequest {
                query: "周杰伦 晴天".to_string(),
                category: SearchCategory::Song,
                page: 1,
                page_size: 2,
            })
            .expect("song search");
        let track = songs
            .items
            .iter()
            .find_map(|hit| hit.track().cloned())
            .expect("track hit");

        let mvs = provider.track_mvs(&track.id).expect("track mvs");
        let mv = mvs.first().expect("song has an MV");
        let detail = provider.mv_detail(&mv.id).expect("mv detail");
        assert_eq!(detail.id, mv.id);

        let hot = provider
            .comments(&track.id, CommentSort::Hot, 1, 5)
            .expect("hot comments");
        assert!(!hot.items.is_empty());
        let newest = provider
            .comments(&track.id, CommentSort::Newest, 1, 5)
            .expect("newest comments");
        assert!(!newest.items.is_empty());
        let top = &hot.items[0];
        let track_id = TrackId::decode(&track.id).expect("track id");
        if !top.special_id.is_empty() {
            let replies = provider
                .comment_replies(&CommentReplyRequest {
                    mixsongid: track_id.album_audio_id.clone(),
                    special_id: top.special_id.clone(),
                    tid: top.id.clone(),
                    page: 1,
                    page_size: 5,
                })
                .expect("comment replies");
            assert!(replies.items.len() <= 5);
        }
    }

    #[test]
    #[ignore = "hits the live Kugou API"]
    fn live_personal_fm_smoke() {
        let provider = provider();
        provider.fm_reset();
        let tracks = provider.fm_next(None).expect("fm start");
        assert!(!tracks.is_empty());
        let second = provider.fm_next(Some(&tracks[0])).expect("fm next");
        assert!(!second.is_empty());
        // Guest feedback is best-effort; the request must still be signed and
        // reach the provider without a transport/signing failure.
        let _ = provider.fm_feedback(&second[0], FmFeedback::Trash);
    }

    #[test]
    #[ignore = "live network spike for v0.7 endpoints"]
    fn live_v070_free_listen_and_brush_resolve_and_playable_urls() {
        let provider = KugouProvider::new(&ProviderSettings::default());
        let free = provider.free_listen_songs(1, 6).expect("free listen live");
        assert!(!free.is_empty(), "free listen returned no songs");
        let info = provider.stream(&free[0].id, AudioQuality::Standard);
        match &info {
            Ok(si) => assert!(si.url.starts_with("http")),
            Err(e) => println!("free listen stream err (may be trial-only): {e}"),
        }

        let brush = provider.brush_discover(0, 4).expect("brush live");
        assert!(!brush.is_empty(), "brush returned no songs");
        let info = provider.stream(&brush[0].id, AudioQuality::Standard);
        match &info {
            Ok(si) => assert!(si.url.starts_with("http")),
            Err(e) => println!("brush stream err: {e}"),
        }
    }

    #[test]
    #[ignore = "live network spike for v0.7 auth-gated endpoints"]
    fn live_v070_guest_auth_gates_and_cloud_url_signature() {
        let provider = KugouProvider::new(&ProviderSettings::default());
        assert!(matches!(
            provider.cloud_songs(1, 30),
            Err(ProviderError::Auth(_))
        ));
        assert!(matches!(
            provider.purchased_songs(1, 30),
            Err(ProviderError::Auth(_))
        ));
        assert!(matches!(
            provider.purchased_albums(1, 15),
            Err(ProviderError::Auth(_))
        ));

        // Verify the cloud tracker URL endpoint accepts our signature on a public hash.
        let extra = vec![
            (
                "hash".to_string(),
                "0f7a79adaaeeb6ea1da3e19dd637fd73".to_string(),
            ),
            ("ssa_flag".to_string(), "is_fromtrack".to_string()),
            ("version".to_string(), "20102".to_string()),
            ("ssl".to_string(), "0".to_string()),
            ("album_audio_id".to_string(), "0".to_string()),
            ("pid".to_string(), crate::v070::CLOUD_PID.to_string()),
            ("audio_id".to_string(), "0".to_string()),
            ("kv_id".to_string(), "2".to_string()),
            (
                "key".to_string(),
                signing::sign_cloud_key("0f7a79adaaeeb6ea1da3e19dd637fd73", crate::v070::CLOUD_PID),
            ),
            ("bucket".to_string(), "musicclound".to_string()),
            ("name".to_string(), "test.mp3".to_string()),
            ("with_res_tag".to_string(), "0".to_string()),
        ];
        let refs: Vec<(&str, &str)> = extra
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        match provider.get_signed(HOST_GATEWAY, crate::v070::CLOUD_URL_PATH, None, &refs, &[]) {
            Ok(v) => println!(
                "CLOUD_URL_GUEST_OK: {}",
                serde_json::to_string(&v)
                    .unwrap_or_default()
                    .chars()
                    .take(400)
                    .collect::<String>()
            ),
            Err(e) => println!("CLOUD_URL_GUEST_ERR: {e}"),
        }
    }
}
