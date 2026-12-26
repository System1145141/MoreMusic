//! Online music provider contract (Kugou today, others possible later).

use crate::types::{SourceKind, Track};
use serde::{Deserialize, Serialize};

/// Failure modes shared by all providers.
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    /// Transport/HTTP failure.
    #[error("network error: {0}")]
    Network(String),
    /// Login required or expired.
    #[error("authentication required: {0}")]
    Auth(String),
    /// The provider answered with an error code.
    #[error("provider error {code}: {message}")]
    Api {
        /// Provider error code.
        code: i64,
        /// Provider message.
        message: String,
    },
    /// Resource does not exist.
    #[error("not found")]
    NotFound,
    /// The provider cannot serve this request (e.g. region locked, VIP only).
    #[error("暂不支持：{0}")]
    Unsupported(String),
    /// Rate limited; try later.
    #[error("rate limited")]
    RateLimited,
    /// Response could not be parsed.
    #[error("decode error: {0}")]
    Decode(String),
}

/// Audio quality tiers, ordered from lowest to highest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum AudioQuality {
    /// 128 kbit/s MP3.
    #[default]
    Standard,
    /// 320 kbit/s MP3.
    High,
    /// FLAC.
    Lossless,
    /// 24-bit / >48 kHz FLAC.
    HiRes,
}

impl AudioQuality {
    /// Provider-side key.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::High => "high",
            Self::Lossless => "lossless",
            Self::HiRes => "hires",
        }
    }

    /// Chinese label used in the quality picker.
    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => "标准",
            Self::High => "高品",
            Self::Lossless => "无损",
            Self::HiRes => "Hi-Res",
        }
    }
}

/// A track as the provider describes it (no local identity yet).
#[derive(Debug, Clone, Default)]
pub struct RemoteTrack {
    /// Provider hash/id.
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_id: Option<String>,
    pub duration_ms: u64,
    pub cover_url: Option<String>,
    /// Qualities the provider claims to have.
    pub qualities: Vec<AudioQuality>,
}

/// One page of search results.
#[derive(Debug, Clone, Default)]
pub struct SearchPage {
    pub items: Vec<RemoteTrack>,
    pub total: u64,
    pub page: u32,
    pub has_more: bool,
}

/// Search parameters.
#[derive(Debug, Clone)]
pub struct SearchRequest {
    pub query: String,
    /// 1-based page.
    pub page: u32,
    pub page_size: u32,
}

impl SearchRequest {
    /// A first page request for `query`.
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            page: 1,
            page_size: 30,
        }
    }
}

/// A resolved, playable stream.
#[derive(Debug, Clone, Default)]
pub struct StreamInfo {
    pub url: String,
    /// Quality actually delivered, derived from the container and bitrate.
    pub quality: AudioQuality,
    /// Quality that was asked for, so the UI can say "requested X, got Y".
    pub requested: Option<AudioQuality>,
    pub bitrate_kbps: u32,
    /// Container/codec hint ("mp3", "flac").
    pub format: String,
    /// Length of the audio behind `url`, in seconds, when the provider reports it.
    pub duration_secs: Option<u32>,
    /// Seconds of trial audio in `url`; `None` means the full track.
    ///
    /// Providers only hand out a clip to accounts that may not play the whole
    /// song, so this is the number the "试听片段" hint must show.
    pub audition_secs: Option<u32>,
    /// Unix expiry timestamp when the provider signs its URLs.
    pub expires_at: Option<i64>,
    /// Headers the HTTP client must send (Referer, UA, ...).
    pub headers: Vec<(String, String)>,
}

impl StreamInfo {
    /// True when the provider only returned a trial clip.
    pub fn is_audition(&self) -> bool {
        self.audition_secs.unwrap_or(0) > 0
    }

    /// One line describing what was asked for and what arrived, for the TUI
    /// status bar and the `--play-online` report.
    pub fn describe_quality(&self) -> String {
        let delivered = format!(
            "{} {} kbps {}",
            self.quality.label(),
            self.bitrate_kbps,
            self.format
        );
        let head = match self.requested {
            Some(requested) if requested != self.quality => {
                format!("请求 {} · 实得 {delivered}", requested.label())
            }
            Some(_) => delivered,
            None => delivered,
        };
        match (self.audition_secs, self.duration_secs) {
            (Some(secs), _) => format!("{head} · 试听 {secs} 秒"),
            (None, Some(secs)) => format!("{head} · {secs} 秒"),
            (None, None) => head,
        }
    }
}

/// What the caller knows about a track when asking for its lyrics.
///
/// Online tracks carry the rendition hash, which lets a provider answer
/// without searching; local tracks only have tags, so the provider has to
/// match on title/artist and disambiguate by length.
#[derive(Debug, Clone, Default)]
pub struct LyricRequest {
    /// Known rendition hash (online tracks only).
    pub hash: Option<String>,
    /// Track title, as stored locally.
    pub title: String,
    /// Track artist, as stored locally.
    pub artist: String,
    /// Duration in milliseconds; 0 means unknown.
    pub duration_ms: u64,
}

/// Lyrics as delivered by a provider (raw text; parsing lives in `mm-lyrics`).
#[derive(Debug, Clone, Default)]
pub struct RemoteLyric {
    /// Plain LRC.
    pub lrc: Option<String>,
    /// Kugou word-level KRC (already decrypted).
    pub krc: Option<String>,
    /// Chinese translation, if any.
    pub translation: Option<String>,
    /// Title of the rendition actually matched, when the provider had to search.
    pub matched_title: Option<String>,
    /// Artist of the rendition actually matched, when the provider had to search.
    pub matched_artist: Option<String>,
    /// Duration of the rendition actually matched, in milliseconds.
    pub matched_duration_ms: Option<u64>,
}

/// Category tabs of the online search.
///
/// The provider contract treats each category as its own request; `All` is a
/// merged view (a provider may answer it with a dedicated endpoint or by
/// merging the per-category answers). Categories accepted by EchoMusic that
/// are deliberately out of v0.4.0 scope (歌词/译名/有声) are not listed here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SearchCategory {
    /// Merged view across every supported category.
    #[default]
    All,
    /// Single tracks.
    Song,
    /// Playlists.
    Playlist,
    /// Albums.
    Album,
    /// Artists.
    Artist,
    /// Music videos.
    Mv,
}

impl SearchCategory {
    /// Every category in display order.
    pub const ALL: [Self; 6] = [
        Self::All,
        Self::Song,
        Self::Playlist,
        Self::Album,
        Self::Artist,
        Self::Mv,
    ];

    /// Short Chinese label used by the category strip and headers.
    pub const fn title(self) -> &'static str {
        match self {
            Self::All => "综合",
            Self::Song => "单曲",
            Self::Playlist => "歌单",
            Self::Album => "专辑",
            Self::Artist => "歌手",
            Self::Mv => "MV",
        }
    }

    /// Stable config/diagnostic key.
    pub const fn key(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Song => "song",
            Self::Playlist => "playlist",
            Self::Album => "album",
            Self::Artist => "artist",
            Self::Mv => "mv",
        }
    }

    /// Next category (wraps).
    pub fn next(self) -> Self {
        let index = Self::ALL.iter().position(|c| *c == self).unwrap_or(0);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }

    /// Previous category (wraps).
    pub fn prev(self) -> Self {
        let index = Self::ALL.iter().position(|c| *c == self).unwrap_or(0);
        Self::ALL[(index + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// One categorized online search request.
#[derive(Debug, Clone)]
pub struct CategorySearchRequest {
    /// Search keywords.
    pub query: String,
    /// Requested category.
    pub category: SearchCategory,
    /// 1-based page number.
    pub page: u32,
    /// Page size hint.
    pub page_size: u32,
}

impl CategorySearchRequest {
    /// First-page request for `query`.
    pub fn new(query: impl Into<String>, category: SearchCategory) -> Self {
        Self {
            query: query.into(),
            category,
            page: 1,
            page_size: 30,
        }
    }
}

/// Album summary used by album listings and search results.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumSummary {
    /// Provider album id.
    pub id: String,
    /// Album title.
    pub name: String,
    /// Performing artist(s).
    pub artist: String,
    /// Cover image URL.
    pub cover_url: Option<String>,
    /// Release date text.
    pub release_date: Option<String>,
    /// Short description/intro.
    pub description: String,
    /// Advertised number of tracks (0 when unknown).
    pub track_count: u64,
}

/// Artist summary used by artist listings, search results and detail headers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtistSummary {
    /// Provider artist id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Avatar image URL.
    pub avatar: Option<String>,
    /// Advertised song count (0 when unknown).
    pub song_count: u64,
    /// Advertised album count (0 when unknown).
    pub album_count: u64,
    /// Advertised MV count (0 when unknown).
    pub mv_count: u64,
    /// Follower count.
    pub fans_count: u64,
    /// Biography / description.
    pub description: String,
}

/// Artist detail page: profile plus hot songs and album list.
#[derive(Debug, Clone, Default)]
pub struct ArtistDetail {
    /// Basic profile.
    pub info: ArtistSummary,
    /// Hot songs (provider order).
    pub hot_songs: Vec<RemoteTrack>,
    /// Albums by this artist.
    pub albums: Vec<AlbumSummary>,
}

/// Music-video summary (search hit or a song's associated MVs).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MvSummary {
    /// Provider MV id.
    pub id: String,
    /// MV title.
    pub title: String,
    /// Performing artist.
    pub artist: String,
    /// Duration in milliseconds (0 when unknown).
    pub duration_ms: u64,
    /// Cover image URL.
    pub cover_url: Option<String>,
    /// Publish date text.
    pub publish_date: Option<String>,
    /// Description / remark.
    pub description: String,
}

/// Music-video metadata detail.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MvDetail {
    /// Provider MV id.
    pub id: String,
    /// MV title.
    pub title: String,
    /// Performing artist.
    pub artist: String,
    /// Duration in milliseconds (0 when unknown).
    pub duration_ms: u64,
    /// Cover image URL.
    pub cover_url: Option<String>,
    /// Publish date text.
    pub publish_date: Option<String>,
    /// Description / remark.
    pub description: String,
}

impl MvDetail {
    /// Public Kugou web page for this MV. The terminal never plays video; the
    /// application opens this link in the system browser/player or copies it.
    pub fn web_url(&self) -> String {
        mv_web_url(&self.id)
    }
}

/// Public Kugou web URL for an MV id.
pub fn mv_web_url(id: &str) -> String {
    format!("https://www.kugou.com/mv/{}.html", id.trim())
}

/// One item in a categorized search result.
#[derive(Debug, Clone)]
pub enum SearchHit {
    /// A single track (playable).
    Track(RemoteTrack),
    /// A playlist (open detail or play).
    Playlist(PlaylistDetail),
    /// An album (open detail).
    Album(AlbumSummary),
    /// An artist (open detail).
    Artist(ArtistSummary),
    /// A music video (open MV detail / external link).
    Mv(MvSummary),
}

impl SearchHit {
    /// Stable type label for rows and headers.
    pub const fn kind_label(&self) -> &'static str {
        match self {
            Self::Track(_) => "单曲",
            Self::Playlist(_) => "歌单",
            Self::Album(_) => "专辑",
            Self::Artist(_) => "歌手",
            Self::Mv(_) => "MV",
        }
    }

    /// Stable identity `(kind, id)` used to dedupe hits across categories.
    /// Returns None when the provider left the id empty so such hits are kept.
    pub fn dedupe_key(&self) -> Option<(&'static str, &str)> {
        let (kind, id) = match self {
            Self::Track(track) => ("track", track.id.as_str()),
            Self::Playlist(list) => ("playlist", list.id.as_str()),
            Self::Album(album) => ("album", album.id.as_str()),
            Self::Artist(artist) => ("artist", artist.id.as_str()),
            Self::Mv(mv) => ("mv", mv.id.as_str()),
        };
        (!id.trim().is_empty()).then_some((kind, id))
    }

    /// Main title of the hit.
    pub fn title(&self) -> &str {
        match self {
            Self::Track(track) => &track.title,
            Self::Playlist(list) => &list.name,
            Self::Album(album) => &album.name,
            Self::Artist(artist) => &artist.name,
            Self::Mv(mv) => &mv.title,
        }
    }

    /// Secondary line shown next to the title.
    pub fn subtitle(&self) -> String {
        match self {
            Self::Track(track) => {
                if track.artist.is_empty() {
                    track.album.clone()
                } else {
                    format!("{} · {}", track.artist, track.album)
                }
            }
            Self::Playlist(list) => {
                if list.creator.is_empty() {
                    format!("{} 首", list.count)
                } else {
                    format!("{} · {} 首", list.creator, list.count)
                }
            }
            Self::Album(album) => {
                if album.track_count > 0 {
                    format!("{} · {} 首", album.artist, album.track_count)
                } else {
                    album.artist.clone()
                }
            }
            Self::Artist(artist) => {
                if artist.song_count > 0 || artist.album_count > 0 {
                    format!("{} 首 · {} 专辑", artist.song_count, artist.album_count)
                } else {
                    format!("粉丝 {}", artist.fans_count)
                }
            }
            Self::Mv(mv) => {
                if mv.duration_ms > 0 {
                    format!(
                        "{} · {}",
                        mv.artist,
                        crate::types::format_duration_ms(mv.duration_ms)
                    )
                } else {
                    mv.artist.clone()
                }
            }
        }
    }

    /// Borrow the payload when this hit is a playable track.
    pub fn track(&self) -> Option<&RemoteTrack> {
        match self {
            Self::Track(track) => Some(track),
            _ => None,
        }
    }
}

/// One page of categorized search hits.
#[derive(Debug, Clone, Default)]
pub struct CategorySearchPage {
    /// Category the page answers.
    pub category: SearchCategory,
    /// The hits.
    pub items: Vec<SearchHit>,
    /// Total hits across all pages.
    ///
    /// For a single category this is the provider-reported total. For
    /// [SearchCategory::All] it is the sum of the per-category totals listed in
    /// [CategorySearchPage::category_totals]; the merged page itself only shows
    /// up to 4 hits per category per page, so `total` is not the number of rows
    /// reachable by paging through the merged view.
    pub total: u64,
    /// Per-category totals that make up [CategorySearchPage::total]. Single
    /// category pages carry one entry; merged pages list every category that
    /// answered successfully (in display order).
    pub category_totals: Vec<(SearchCategory, u64)>,
    /// 1-based page the server answered.
    pub page: u32,
    /// Whether another page exists. For [SearchCategory::All] this is true
    /// when at least one category reported more pages.
    pub has_more: bool,
}

/// Comment ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommentSort {
    /// Most liked comments first.
    #[default]
    Hot,
    /// Newest comments first.
    Newest,
}

impl CommentSort {
    /// Toggle between the two orders.
    pub fn toggle(self) -> Self {
        match self {
            Self::Hot => Self::Newest,
            Self::Newest => Self::Hot,
        }
    }

    /// Chinese label for headers/buttons.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Hot => "热门",
            Self::Newest => "最新",
        }
    }
}

/// One read-only comment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Comment {
    /// Comment id (`tid` for floor requests).
    pub id: String,
    /// Display name of the author.
    pub user: String,
    /// Comment text.
    pub content: String,
    /// Formatted time text.
    pub time: String,
    /// Like count.
    pub likes: u64,
    /// Reply count.
    pub replies: u64,
    /// Floor id expected by the replies endpoint (`special_child_id`).
    pub special_id: String,
}

/// One page of comments or floor replies.
#[derive(Debug, Clone, Default)]
pub struct CommentPage {
    /// Comments in provider order.
    pub items: Vec<Comment>,
    /// 1-based page answered.
    pub page: u32,
    /// Total count when reported (0 when unknown).
    pub total: u64,
    /// Whether another page exists.
    pub has_more: bool,
    /// True when the provider had to fall back to a plaintext HTTP endpoint
    /// (currently only the newest-comments host, when HTTPS is unavailable).
    pub unencrypted: bool,
}

/// Request for one comment's floor replies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommentReplyRequest {
    /// Mix-song id (`mixsongid`) of the track the comment belongs to.
    pub mixsongid: String,
    /// Floor id (`special_child_id`) from the parent comment.
    pub special_id: String,
    /// Parent comment id (`tid`).
    pub tid: String,
    /// 1-based page.
    pub page: u32,
    /// Page size hint.
    pub page_size: u32,
}

/// Personal-FM feedback actions sent to the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FmFeedback {
    /// Like the current FM track (`click_red`).
    Like,
    /// Cancel a like (`cancel_red`).
    CancelLike,
    /// Dislike / throw into the trash (`garbage`).
    Trash,
}

impl FmFeedback {
    /// Provider action token.
    pub const fn action(self) -> &'static str {
        match self {
            Self::Like => "click_red",
            Self::CancelLike => "cancel_red",
            Self::Trash => "garbage",
        }
    }
}

/// Album metadata plus its track list.
#[derive(Debug, Clone, Default)]
pub struct AlbumDetail {
    pub id: String,
    pub name: String,
    pub artist: String,
    pub cover_url: Option<String>,
    pub release_date: Option<String>,
    pub tracks: Vec<RemoteTrack>,
}

/// Playlist metadata plus its track list.
#[derive(Debug, Clone, Default)]
pub struct PlaylistDetail {
    pub id: String,
    pub name: String,
    pub creator: String,
    pub cover_url: Option<String>,
    pub description: String,
    /// Server-reported track count.
    ///
    /// A list response carries no `tracks`, so a row can still show "N 曲"
    /// without opening the playlist; a detail response sets it to the number of
    /// tracks it delivered.
    pub count: u64,
    /// True when the provider marks this as the account's default/liked list.
    /// Used to find 「我喜欢」 without relying only on its display name.
    pub is_default: bool,
    pub tracks: Vec<RemoteTrack>,
}

/// A ranking board descriptor.
#[derive(Debug, Clone, Default)]
pub struct RankList {
    pub id: String,
    pub name: String,
    pub update_frequency: String,
    pub cover_url: Option<String>,
}

/// Login state of the provider.
#[derive(Debug, Clone, Default)]
pub struct ProviderAccount {
    pub logged_in: bool,
    pub userid: Option<u64>,
    pub nickname: Option<String>,
    pub avatar: Option<String>,
    pub vip: bool,
    pub vip_type: i64,
    pub token_hint: Option<String>,
}

impl ProviderAccount {
    /// Nobody is logged in.
    pub fn anonymous() -> Self {
        Self::default()
    }

    /// Fill the fields known from stored credentials.
    pub fn from_auth(auth: &crate::account::AuthMaterial) -> Self {
        Self {
            logged_in: true,
            userid: Some(auth.userid),
            nickname: auth.nickname.clone(),
            avatar: auth.avatar.clone(),
            vip: auth.vip(),
            vip_type: auth.vip_type,
            token_hint: Some(auth.token_hint()),
        }
    }
}

/// An online music source.
/// One entry returned by [`MusicProvider::search_lyrics`] for manual lyric picking.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LyricSearchCandidate {
    pub id: String,
    pub accesskey: String,
    pub title: String,
    pub artist: String,
    pub duration_ms: u64,
    /// e.g. "krc", "lrc" or "krc+lrc".
    pub format: String,
}

pub trait MusicProvider: Send + Sync {
    /// Stable provider key ("kugou").
    fn id(&self) -> &'static str;

    /// Human readable name.
    fn display_name(&self) -> &'static str;

    /// Search songs.
    fn search(&self, request: &SearchRequest) -> Result<SearchPage, ProviderError>;

    /// Resolve a playable URL.
    fn stream(&self, id: &str, quality: AudioQuality) -> Result<StreamInfo, ProviderError>;

    /// Resolve a playable URL bypassing any provider-side URL cache (M5-07
    /// stream recovery). Providers without a URL cache use [`Self::stream`].
    fn stream_fresh(&self, id: &str, quality: AudioQuality) -> Result<StreamInfo, ProviderError> {
        self.stream(id, quality)
    }

    /// Fetch lyrics.
    fn lyric(&self, id: &str) -> Result<RemoteLyric, ProviderError>;

    /// Fetch lyrics, resolving by hash when known and by title/artist/duration otherwise.
    fn lyric_for(&self, request: &LyricRequest) -> Result<RemoteLyric, ProviderError> {
        let _ = request;
        Err(ProviderError::Unsupported("lyric_for".to_string()))
    }

    /// Search lyric candidates by free-form keyword ("title artist"), returning
    /// duration and identifiers for a manual picker. Default: Unsupported.
    fn search_lyrics(
        &self,
        keyword: &str,
        duration_ms: u64,
    ) -> Result<Vec<LyricSearchCandidate>, ProviderError> {
        let _ = (keyword, duration_ms);
        Err(ProviderError::Unsupported("search_lyrics".to_string()))
    }

    /// Download a specific lyric candidate chosen from [`MusicProvider::search_lyrics`].
    /// `format` is `"krc"` or `"lrc"`. Default: Unsupported.
    fn lyric_by_candidate(
        &self,
        id: &str,
        accesskey: &str,
        format: &str,
    ) -> Result<RemoteLyric, ProviderError> {
        let _ = (id, accesskey, format);
        Err(ProviderError::Unsupported("lyric_by_candidate".to_string()))
    }

    /// Album detail.
    fn album(&self, _id: &str) -> Result<AlbumDetail, ProviderError> {
        Err(ProviderError::Unsupported("album".to_string()))
    }

    /// Playlist detail.
    fn playlist(&self, _id: &str) -> Result<PlaylistDetail, ProviderError> {
        Err(ProviderError::Unsupported("playlist".to_string()))
    }

    /// Playlists of the signed-in account (云歌单).
    ///
    /// Providers without an account concept answer with an empty list; Kugou
    /// reports [`ProviderError::Auth`] when nobody is logged in, so a caller can
    /// tell "not signed in" from "no playlists".
    fn user_playlists(&self) -> Result<Vec<PlaylistDetail>, ProviderError> {
        Ok(Vec::new())
    }

    /// Available ranking boards.
    fn ranks(&self) -> Result<Vec<RankList>, ProviderError> {
        Ok(Vec::new())
    }

    /// Songs of a ranking board.
    fn rank_songs(&self, _id: &str) -> Result<Vec<RemoteTrack>, ProviderError> {
        Err(ProviderError::Unsupported("rank".to_string()))
    }

    /// Account info.
    fn account(&self) -> Result<ProviderAccount, ProviderError> {
        Ok(ProviderAccount::default())
    }

    /// Download the image behind a track's `cover_url`.
    fn cover(&self, _url: &str) -> Result<Vec<u8>, ProviderError> {
        Err(ProviderError::Unsupported("cover".to_string()))
    }

    /// Categorized search (综合/单曲/歌单/专辑/歌手/MV).
    ///
    /// The default returns `Unsupported` so a provider that only implements
    /// [`MusicProvider::search`] keeps compiling and reports the missing
    /// capability to the UI instead of failing silently.
    fn search_category(
        &self,
        _request: &CategorySearchRequest,
    ) -> Result<CategorySearchPage, ProviderError> {
        Err(ProviderError::Unsupported("search_category".to_string()))
    }

    /// Artist detail page (profile, hot songs, albums).
    fn artist(&self, _id: &str) -> Result<ArtistDetail, ProviderError> {
        Err(ProviderError::Unsupported("artist".to_string()))
    }

    /// A browsable list of popular artists.
    fn artists(&self) -> Result<Vec<ArtistSummary>, ProviderError> {
        Err(ProviderError::Unsupported("artists".to_string()))
    }

    /// A browsable list of new/recommended albums.
    fn recommended_albums(&self) -> Result<Vec<AlbumSummary>, ProviderError> {
        Err(ProviderError::Unsupported("recommended_albums".to_string()))
    }

    /// Recommended playlists.
    fn recommended_playlists(&self) -> Result<Vec<PlaylistDetail>, ProviderError> {
        Err(ProviderError::Unsupported(
            "recommended_playlists".to_string(),
        ))
    }

    /// Recommended songs.
    fn recommended_songs(&self) -> Result<Vec<RemoteTrack>, ProviderError> {
        Err(ProviderError::Unsupported("recommended_songs".to_string()))
    }

    /// Daily recommended songs.
    fn daily_songs(&self) -> Result<Vec<RemoteTrack>, ProviderError> {
        Err(ProviderError::Unsupported("daily_songs".to_string()))
    }

    /// Reset provider-side personal-FM session state (called when FM starts).
    fn fm_reset(&self) {}

    /// Fetch the next personal-FM track(s).
    ///
    /// `current` is the FM track the caller is leaving (used for feedback / the
    /// next recommendation); `None` starts a session. Providers usually return
    /// a small buffer (Kugou sends several songs per call).
    fn fm_next(&self, _current: Option<&RemoteTrack>) -> Result<Vec<RemoteTrack>, ProviderError> {
        Err(ProviderError::Unsupported("fm_next".to_string()))
    }

    /// Personal cloud-drive (云盘) song list, one page (S7-01, read-only).
    /// Default: Unsupported.
    fn cloud_songs(&self, _page: u32, _page_size: u32) -> Result<SearchPage, ProviderError> {
        Err(ProviderError::Unsupported("cloud_songs".to_string()))
    }

    /// Account purchased singles (已购单曲), one page (S7-02). Default: Unsupported.
    fn purchased_songs(&self, _page: u32, _page_size: u32) -> Result<SearchPage, ProviderError> {
        Err(ProviderError::Unsupported("purchased_songs".to_string()))
    }

    /// Account purchased albums (已购专辑), one page (S7-02). Default: Unsupported.
    fn purchased_albums(
        &self,
        _page: u32,
        _page_size: u32,
    ) -> Result<Vec<AlbumSummary>, ProviderError> {
        Err(ProviderError::Unsupported("purchased_albums".to_string()))
    }

    /// Concept-version free-listen recommendation list (概念版免费听, S7-03).
    /// Guest-callable on Kugou. Default: Unsupported.
    fn free_listen_songs(
        &self,
        _page: u32,
        _page_size: u32,
    ) -> Result<Vec<RemoteTrack>, ProviderError> {
        Err(ProviderError::Unsupported("free_listen_songs".to_string()))
    }

    /// Home-discover immersive recommendation feed ("刷歌", S7-04).
    /// Guest-callable on Kugou. Default: Unsupported.
    fn brush_discover(
        &self,
        _today_play_num: u32,
        _page_size: u32,
    ) -> Result<Vec<RemoteTrack>, ProviderError> {
        Err(ProviderError::Unsupported("brush_discover".to_string()))
    }

    /// Report a personal-FM feedback action for `track`.
    fn fm_feedback(
        &self,
        _track: &RemoteTrack,
        _feedback: FmFeedback,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported("fm_feedback".to_string()))
    }

    /// Read-only comments of a track (hot or newest first).
    fn comments(
        &self,
        _track_id: &str,
        _sort: CommentSort,
        _page: u32,
        _page_size: u32,
    ) -> Result<CommentPage, ProviderError> {
        Err(ProviderError::Unsupported("comments".to_string()))
    }

    /// Floor replies of one comment.
    fn comment_replies(
        &self,
        _request: &CommentReplyRequest,
    ) -> Result<CommentPage, ProviderError> {
        Err(ProviderError::Unsupported("comment_replies".to_string()))
    }

    /// Music videos associated with a track.
    fn track_mvs(&self, _track_id: &str) -> Result<Vec<MvSummary>, ProviderError> {
        Err(ProviderError::Unsupported("track_mvs".to_string()))
    }

    /// Metadata detail of one music video.
    fn mv_detail(&self, _id: &str) -> Result<MvDetail, ProviderError> {
        Err(ProviderError::Unsupported("mv_detail".to_string()))
    }

    /// Like / unlike a track in the account's online 「我喜欢」 playlist.
    ///
    /// This is the only new write operation in v0.4.0; local favourites (`f`)
    /// stay a separate local-only action.
    fn set_track_liked(&self, _track: &RemoteTrack, _liked: bool) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported("like".to_string()))
    }

    /// Query whether a track is in the account's online 「我喜欢」 playlist.
    fn liked(&self, _track: &RemoteTrack) -> Result<bool, ProviderError> {
        Err(ProviderError::Unsupported("liked".to_string()))
    }

    /// Convert a provider track into the shared track model (remote source).
    fn to_track(&self, remote: &RemoteTrack) -> Track {
        Track {
            source: SourceKind::Remote,
            provider: Some(self.id().to_string()),
            remote_id: Some(remote.id.clone()),
            title: remote.title.clone(),
            artist: remote.artist.clone(),
            album: remote.album.clone(),
            duration_ms: remote.duration_ms,
            cover_url: remote.cover_url.clone(),
            ..Track::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal provider that implements only the required methods, so the
    /// defaulted trait methods can be exercised.
    struct StubProvider;

    impl MusicProvider for StubProvider {
        fn id(&self) -> &'static str {
            "stub"
        }

        fn display_name(&self) -> &'static str {
            "Stub"
        }

        fn search(&self, _request: &SearchRequest) -> Result<SearchPage, ProviderError> {
            Ok(SearchPage::default())
        }

        fn stream(&self, _id: &str, _quality: AudioQuality) -> Result<StreamInfo, ProviderError> {
            Err(ProviderError::NotFound)
        }

        fn lyric(&self, _id: &str) -> Result<RemoteLyric, ProviderError> {
            Ok(RemoteLyric::default())
        }
    }

    #[test]
    fn lyric_for_default_is_unsupported() {
        let provider = StubProvider;
        let request = LyricRequest {
            hash: Some("abc".to_string()),
            title: "夜曲".to_string(),
            artist: "周杰伦".to_string(),
            duration_ms: 227_000,
        };
        let error = provider.lyric_for(&request).unwrap_err();
        assert!(
            matches!(&error, ProviderError::Unsupported(method) if method == "lyric_for"),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn lyric_request_default_is_empty() {
        let request = LyricRequest::default();
        assert!(request.hash.is_none());
        assert!(request.title.is_empty());
        assert!(request.artist.is_empty());
        assert_eq!(request.duration_ms, 0);
    }

    #[test]
    fn remote_lyric_default_has_no_match_metadata() {
        let lyric = RemoteLyric::default();
        assert!(lyric.lrc.is_none());
        assert!(lyric.krc.is_none());
        assert!(lyric.translation.is_none());
        assert!(lyric.matched_title.is_none());
        assert!(lyric.matched_artist.is_none());
        assert!(lyric.matched_duration_ms.is_none());
    }

    #[test]
    fn to_track_keeps_the_cover_url_and_cover_defaults_unsupported() {
        let remote = RemoteTrack {
            id: "1|hash|".to_string(),
            title: "晴天".to_string(),
            artist: "周杰伦".to_string(),
            cover_url: Some("https://img.test/cover.jpg".to_string()),
            ..RemoteTrack::default()
        };
        let track = StubProvider.to_track(&remote);
        assert_eq!(track.source, SourceKind::Remote);
        assert_eq!(
            track.cover_url.as_deref(),
            Some("https://img.test/cover.jpg")
        );
        assert!(matches!(
            StubProvider.cover("https://img.test/cover.jpg"),
            Err(ProviderError::Unsupported(method)) if method == "cover"
        ));
    }

    #[test]
    fn new_online_capabilities_default_to_unsupported() {
        let provider = StubProvider;
        let request = CategorySearchRequest::new("晴天", SearchCategory::All);
        assert!(matches!(
            provider.search_category(&request),
            Err(ProviderError::Unsupported(method)) if method == "search_category"
        ));
        for (result, method) in [
            (provider.artist("1").map(|_| ()), "artist"),
            (provider.artists().map(|_| ()), "artists"),
            (
                provider.recommended_albums().map(|_| ()),
                "recommended_albums",
            ),
            (
                provider.recommended_playlists().map(|_| ()),
                "recommended_playlists",
            ),
            (
                provider.recommended_songs().map(|_| ()),
                "recommended_songs",
            ),
            (provider.daily_songs().map(|_| ()), "daily_songs"),
            (provider.fm_next(None).map(|_| ()), "fm_next"),
            (
                provider
                    .fm_feedback(&RemoteTrack::default(), FmFeedback::Trash)
                    .map(|_| ()),
                "fm_feedback",
            ),
            (
                provider.comments("id", CommentSort::Hot, 1, 20).map(|_| ()),
                "comments",
            ),
            (
                provider
                    .comment_replies(&CommentReplyRequest::default())
                    .map(|_| ()),
                "comment_replies",
            ),
            (provider.track_mvs("id").map(|_| ()), "track_mvs"),
            (provider.mv_detail("1").map(|_| ()), "mv_detail"),
            (
                provider
                    .set_track_liked(&RemoteTrack::default(), true)
                    .map(|_| ()),
                "like",
            ),
            (provider.liked(&RemoteTrack::default()).map(|_| ()), "liked"),
        ] {
            assert!(
                matches!(&result, Err(ProviderError::Unsupported(name)) if name == method),
                "{method}: {result:?}"
            );
        }
    }

    #[test]
    fn search_categories_cycle_and_have_labels() {
        assert_eq!(SearchCategory::default(), SearchCategory::All);
        assert_eq!(SearchCategory::All.title(), "综合");
        assert_eq!(SearchCategory::Mv.key(), "mv");
        assert_eq!(SearchCategory::All.prev(), SearchCategory::Mv);
        assert_eq!(SearchCategory::Mv.next(), SearchCategory::All);
        assert_eq!(SearchCategory::Song.next(), SearchCategory::Playlist);
    }

    #[test]
    fn search_hit_exposes_title_subtitle_and_track() {
        let hit = SearchHit::Track(RemoteTrack {
            title: "晴天".to_string(),
            artist: "周杰伦".to_string(),
            album: "叶惠美".to_string(),
            ..RemoteTrack::default()
        });
        assert_eq!(hit.kind_label(), "单曲");
        assert_eq!(hit.title(), "晴天");
        assert_eq!(hit.subtitle(), "周杰伦 · 叶惠美");
        assert!(hit.track().is_some());

        let mv = SearchHit::Mv(MvSummary {
            id: "117613".to_string(),
            title: "晴天".to_string(),
            artist: "周杰伦".to_string(),
            duration_ms: 317_400,
            ..MvSummary::default()
        });
        assert_eq!(mv.kind_label(), "MV");
        assert!(mv.subtitle().contains("5:17"));
        assert!(mv.track().is_none());
        let detail = MvDetail {
            id: "117613".to_string(),
            ..MvDetail::default()
        };
        assert_eq!(detail.web_url(), "https://www.kugou.com/mv/117613.html");
    }
}
