//! Online music provider contract (Kugou today, others possible later).

use crate::types::{SourceKind, Track};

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
    #[error("unsupported: {0}")]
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
pub trait MusicProvider: Send + Sync {
    /// Stable provider key ("kugou").
    fn id(&self) -> &'static str;

    /// Human readable name.
    fn display_name(&self) -> &'static str;

    /// Search songs.
    fn search(&self, request: &SearchRequest) -> Result<SearchPage, ProviderError>;

    /// Resolve a playable URL.
    fn stream(&self, id: &str, quality: AudioQuality) -> Result<StreamInfo, ProviderError>;

    /// Fetch lyrics.
    fn lyric(&self, id: &str) -> Result<RemoteLyric, ProviderError>;

    /// Fetch lyrics, resolving by hash when known and by title/artist/duration otherwise.
    fn lyric_for(&self, request: &LyricRequest) -> Result<RemoteLyric, ProviderError> {
        let _ = request;
        Err(ProviderError::Unsupported("lyric_for".to_string()))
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
}
