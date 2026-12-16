//! Serde models for the Kugou JSON responses, tolerant of missing or stringy fields.

use mm_core::provider::{AlbumDetail, AudioQuality, PlaylistDetail, RankList, RemoteTrack};
use serde::{Deserialize, Deserializer};

/// A number that Kugou sometimes encodes as a string (or omits entirely).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Num(pub u64);

impl Num {
    /// The wrapped value.
    pub fn get(self) -> u64 {
        self.0
    }
}

impl From<Num> for u64 {
    fn from(value: Num) -> Self {
        value.0
    }
}

/// A string that Kugou sometimes encodes as a number.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Text(pub String);

impl Text {
    /// Borrow the text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// True when the field was absent or empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The text as an owned option, empty treated as absent.
    pub fn option(&self) -> Option<String> {
        if self.0.is_empty() {
            None
        } else {
            Some(self.0.clone())
        }
    }
}

impl std::fmt::Display for Text {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Loose {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Any(serde_json::Value),
}

impl<'de> Deserialize<'de> for Num {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let loose = Option::<Loose>::deserialize(deserializer)?;
        Ok(Num(match loose {
            Some(Loose::Bool(b)) => u64::from(b),
            Some(Loose::Int(i)) => i.max(0) as u64,
            Some(Loose::Float(f)) if f.is_finite() && f > 0.0 => f as u64,
            Some(Loose::Str(s)) => s.trim().parse::<u64>().unwrap_or(0),
            Some(Loose::Float(_)) | Some(Loose::Any(_)) | None => 0,
        }))
    }
}

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let loose = Option::<Loose>::deserialize(deserializer)?;
        Ok(Text(match loose {
            Some(Loose::Str(s)) => s,
            Some(Loose::Int(i)) => i.to_string(),
            Some(Loose::Float(f)) => f.to_string(),
            Some(Loose::Bool(b)) => b.to_string(),
            Some(Loose::Any(value)) => value.to_string(),
            None => String::new(),
        }))
    }
}

/// The shared response envelope; both success and failure shapes fit it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Envelope<T> {
    /// 1 or 200 on success, 0 on a business failure.
    pub status: Option<i64>,
    /// 0 on success, a provider error code otherwise.
    pub error_code: Option<i64>,
    /// Human readable error text.
    pub errmsg: Option<String>,
    /// Human readable error text (legacy spelling).
    pub error: Option<String>,
    /// The payload.
    pub data: Option<T>,
}

/// Search results payload.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct SearchData {
    /// Total hits across all pages.
    pub total: Num,
    /// Current page.
    pub page: Num,
    /// Page size.
    pub pagesize: Num,
    /// The hits.
    pub lists: Vec<SearchItem>,
}

/// One search hit.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct SearchItem {
    /// 128 kbps file hash.
    pub file_hash: Text,
    /// 320 kbps file hash.
    #[serde(rename = "HQFileHash")]
    pub hq_file_hash: Text,
    /// FLAC file hash.
    #[serde(rename = "SQFileHash")]
    pub sq_file_hash: Text,
    /// Hi-Res file hash.
    pub super_file_hash: Text,
    /// Display title.
    pub song_name: Text,
    /// Display artist.
    pub singer_name: Text,
    /// Album name.
    pub album_name: Text,
    /// Album id.
    #[serde(rename = "AlbumID")]
    pub album_id: Text,
    /// Mix-song id (album_audio_id).
    #[serde(rename = "MixSongID")]
    pub mix_song_id: Text,
    /// Cover template, with a {size} placeholder.
    #[serde(rename = "Image")]
    pub image: Text,
    /// Length in seconds.
    pub duration: Num,
    /// Extra mix metadata.
    pub trans_param: Option<TransParam>,
}

/// The trans_param block of a search hit.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct TransParam {
    /// Cover image shared by all renditions.
    pub union_cover: Text,
}

/// One rendition returned by the privilege endpoint.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PrivUrlItem {
    /// Mix-song id.
    pub album_audio_id: Text,
    /// File hash.
    pub hash: Text,
    /// Quality label from the server.
    pub quality: Text,
    /// 0 = free, otherwise paid-only.
    pub privilege: Num,
    /// 1 = playable.
    pub status: Num,
    /// URL block.
    pub info: Option<PrivUrlInfo>,
}

/// The url block of a privilege response.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PrivUrlInfo {
    /// Candidate playback URLs, best first.
    pub tracker_url: Vec<String>,
    /// Encrypted (mgg) variants, unusable by this player.
    pub en_tracker_url: Vec<String>,
    /// File extension.
    pub extname: Text,
    /// Bitrate in kbps.
    pub bitrate: Num,
    /// File size in bytes.
    pub filesize: Num,
    /// Length in seconds.
    pub duration: Num,
    /// Cover image.
    pub image: Text,
}

/// One quality rendition from the lite privilege endpoint.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RelateGood {
    /// Quality label, e.g. "128".
    pub quality: Text,
    /// File hash for this rendition.
    pub hash: Text,
    /// 2 = 128, 4 = 320, 5 = FLAC, 6 = Hi-Res, 7 = DSD.
    pub level: Num,
    /// 0 = free.
    pub privilege: Num,
    /// 1 = playable.
    pub status: Num,
    /// Size and format block.
    pub info: Option<RelateInfo>,
}

/// Size/format details of a relate_good entry.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RelateInfo {
    /// Bitrate in kbps.
    pub bitrate: Num,
    /// File size in bytes.
    pub filesize: Num,
    /// File extension.
    pub extname: Text,
}

/// One entry of the lite privilege payload.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PrivilegeEntry {
    /// Mix-song id.
    pub album_audio_id: Text,
    /// Every available rendition.
    pub relate_goods: Vec<RelateGood>,
}

/// Lyric search response (top-level, no data envelope).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct LyricSearch {
    /// 200 on success.
    pub status: Num,
    /// Matching lyric files.
    pub candidates: Vec<LyricCandidate>,
}

/// One lyric candidate.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct LyricCandidate {
    /// Lyric id used by the download endpoint.
    pub id: Text,
    /// Access key paired with the id.
    pub accesskey: Text,
    /// Song title.
    pub song: Text,
    /// Artist.
    pub singer: Text,
    /// Length in milliseconds.
    pub duration: Num,
}

/// Lyric download response.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct LyricDownload {
    /// 200 on success.
    pub status: Num,
    /// "krc" or "lrc".
    pub fmt: Text,
    /// base64 (KRC) or plain (LRC) text.
    pub content: Text,
}

/// One album search hit.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AlbumItem {
    /// Album id.
    pub album_id: Text,
    /// Album title.
    pub album_name: Text,
    /// Release date, "YYYY-MM-DD".
    pub publish_date: Text,
    /// Cover image.
    pub cover: Text,
    /// Smaller cover variant.
    pub sizable_cover: Text,
    /// Description.
    pub intro: Text,
    /// Language label.
    pub language: Text,
    /// Performing artists.
    pub authors: Vec<Author>,
}

/// A performing artist.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Author {
    /// Display name.
    pub author_name: Text,
}

/// Album track payload.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AlbumSongsData {
    /// Total tracks.
    pub total: Num,
    /// The tracks.
    pub songs: Vec<AlbumSong>,
}

/// One track of an album.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AlbumSong {
    /// Title and identifiers.
    pub base: SongBase,
    /// Album metadata.
    pub album_info: AlbumInfo,
    /// Audio renditions.
    pub audio_info: AudioInfo,
    /// Performing artists.
    pub authors: Vec<Author>,
}

/// Base block of a catalogue song.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct SongBase {
    /// Album id.
    pub album_id: Text,
    /// Title.
    pub audio_name: Text,
    /// Mix-song id.
    pub album_audio_id: Text,
    /// Display artist.
    pub author_name: Text,
}

/// Album block of a catalogue song.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AlbumInfo {
    /// Album title.
    pub album_name: Text,
    /// Cover image.
    pub cover: Text,
}

/// Every rendition hash of a catalogue song.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AudioInfo {
    /// 128 kbps hash.
    pub hash: Text,
    /// 128 kbps hash (explicit).
    pub hash_128: Text,
    /// 320 kbps hash.
    pub hash_320: Text,
    /// 320 kbps hash (explicit).
    pub hash_high: Text,
    /// FLAC hash.
    pub hash_flac: Text,
    /// Hi-Res hash.
    pub hash_super: Text,
    /// Length in seconds.
    pub duration: Num,
    /// File extension.
    pub extname: Text,
    /// Bitrate in kbps.
    pub bitrate: Num,
}

impl AudioInfo {
    /// Hash that can actually be requested for one tier.
    ///
    /// The catalogue endpoints split the 320 kbps rendition across `hash_320`
    /// and `hash_high` (and the 128 kbps one across `hash` and `hash_128`), and
    /// either side can be empty or differ between endpoints. Every consumer must
    /// therefore ask this method rather than picking a field itself: `hash_320`
    /// wins over `hash_high`, which keeps the "this tier exists" decision and
    /// the hash written into the track id on the same field.
    pub fn hash_for(&self, quality: AudioQuality) -> &str {
        match quality {
            AudioQuality::Standard => first_non_empty([&self.hash, &self.hash_128]),
            AudioQuality::High => first_non_empty([&self.hash_320, &self.hash_high]),
            AudioQuality::Lossless => &self.hash_flac.0,
            AudioQuality::HiRes => &self.hash_super.0,
        }
    }

    /// Tiers this song really has a hash for, lowest first.
    pub fn qualities(&self) -> Vec<AudioQuality> {
        [
            AudioQuality::Standard,
            AudioQuality::High,
            AudioQuality::Lossless,
            AudioQuality::HiRes,
        ]
        .into_iter()
        .filter(|quality| !self.hash_for(*quality).is_empty())
        .collect()
    }

    /// Track id bundle carrying exactly `qualities()`.
    pub fn track_id(&self, album_audio_id: &str, album_id: &str) -> TrackId {
        let mut id = TrackId::new(album_audio_id, album_id);
        for quality in self.qualities() {
            id = id.with(quality, self.hash_for(quality));
        }
        id
    }
}

/// First non-empty candidate, so a tier can have two spellings.
fn first_non_empty(candidates: [&Text; 2]) -> &str {
    candidates
        .into_iter()
        .map(Text::as_str)
        .find(|hash| !hash.is_empty())
        .unwrap_or("")
}

/// One playlist hit.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PlaylistItem {
    /// Stable collection id.
    pub global_collection_id: Text,
    /// Playlist title.
    pub name: Text,
    /// Creator display name.
    pub list_create_username: Text,
    /// Creator user id.
    pub list_create_userid: Text,
    /// Cover image.
    pub pic: Text,
    /// Description.
    pub intro: Text,
    /// Comma separated tags.
    pub tags: Text,
    /// Track count.
    pub count: Num,
    /// Alternate id.
    pub specialid: Text,
}

/// Playlist track payload.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PlaylistSongsData {
    /// Tracks.
    pub songs: Vec<PlaylistSong>,
    /// Total tracks in the playlist.
    pub count: Num,
}

/// One track of a playlist.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PlaylistSong {
    /// 128 kbps hash.
    pub hash: Text,
    /// Title.
    pub name: Text,
    /// Album id.
    pub album_id: Text,
    /// Mix-song id.
    pub mixsongid: Text,
    /// Length in milliseconds.
    pub timelen: Num,
    /// Bitrate in kbps.
    pub bitrate: Num,
    /// 1 = playable.
    pub privilege: Num,
    /// Every rendition.
    pub relate_goods: Vec<RelateGood>,
    /// Mix metadata with the cover.
    pub trans_param: Option<TransParam>,
    /// Artist names.
    pub singerinfo: Vec<Author>,
    /// Cover image.
    pub cover: Text,
    /// Album block.
    pub albuminfo: Option<AlbumInfo>,
}

/// Rank list payload.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RankListData {
    /// Total ranks.
    pub total: Num,
    /// The ranks.
    pub info: Vec<RankItem>,
}

/// One chart.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RankItem {
    /// Rank id.
    pub rankid: Text,
    /// Alternate rank id used by the song endpoint.
    pub rank_cid: Text,
    /// Chart title.
    pub rankname: Text,
    /// Human readable update cadence.
    pub update_frequency_type: Text,
    /// Cover image.
    pub img_9: Text,
    /// Cover image (legacy).
    pub imgurl: Text,
    /// Cover image (fallback).
    pub base_img: Text,
    /// Description.
    pub intro: Text,
}

/// Chart song payload.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RankAudioData {
    /// The chart tracks.
    pub songlist: Vec<RankSong>,
}

/// One chart track.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RankSong {
    /// Title.
    pub songname: Text,
    /// Display artist.
    pub author_name: Text,
    /// Album id.
    pub album_id: Text,
    /// Mix-song id.
    pub album_audio_id: Text,
    /// Renditions.
    pub audio_info: AudioInfo,
    /// Album block.
    pub album_info: AlbumInfo,
    /// 1 = playable.
    pub privilege: Num,
}

/// A stream candidate: one hash at one quality.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityCandidate {
    /// Quality tier of this rendition.
    pub quality: AudioQuality,
    /// File hash to resolve.
    pub hash: String,
    /// Bitrate in kbps.
    pub bitrate_kbps: u32,
}

/// Order tiers from worst (0) to best (3).
pub fn quality_rank(quality: AudioQuality) -> u8 {
    match quality {
        AudioQuality::Standard => 0,
        AudioQuality::High => 1,
        AudioQuality::Lossless => 2,
        AudioQuality::HiRes => 3,
    }
}

/// Map a server level (2/4/5/6/7) onto a quality tier.
pub fn quality_from_level(level: u64) -> Option<AudioQuality> {
    match level {
        2 => Some(AudioQuality::Standard),
        4 => Some(AudioQuality::High),
        5 => Some(AudioQuality::Lossless),
        6 | 7 => Some(AudioQuality::HiRes),
        _ => None,
    }
}

/// Pick the renditions to try for a requested quality.
///
/// The exact tier wins; then progressively lower tiers (closest first); then
/// higher tiers (closest first) as a last resort. Duplicates are dropped.
pub fn pick_candidate(
    candidates: &[QualityCandidate],
    want: AudioQuality,
) -> Vec<QualityCandidate> {
    let mut ranked: Vec<(u8, usize, &QualityCandidate)> = Vec::new();
    for (idx, cand) in candidates.iter().enumerate() {
        let diff = i16::from(quality_rank(cand.quality)) - i16::from(quality_rank(want));
        let bucket: i16 = if diff == 0 {
            0
        } else if diff < 0 {
            100 + diff
        } else {
            200 + diff
        };
        ranked.push((bucket as u8, idx, cand));
    }
    ranked.sort_by_key(|(bucket, idx, _)| (*bucket, *idx));
    let mut out: Vec<QualityCandidate> = Vec::new();
    for (_, _, cand) in ranked {
        if !out
            .iter()
            .any(|seen| seen.hash == cand.hash && seen.quality == cand.quality)
        {
            out.push(cand.clone());
        }
    }
    out
}

/// Collect the renditions known for a search hit.
impl SearchItem {
    /// Convert into a provider-neutral track.
    pub fn to_remote(&self) -> RemoteTrack {
        let mut qualities = Vec::new();
        if !self.file_hash.is_empty() {
            qualities.push(AudioQuality::Standard);
        }
        if !self.hq_file_hash.is_empty() {
            qualities.push(AudioQuality::High);
        }
        if !self.sq_file_hash.is_empty() {
            qualities.push(AudioQuality::Lossless);
        }
        if !self.super_file_hash.is_empty() {
            qualities.push(AudioQuality::HiRes);
        }
        RemoteTrack {
            id: self.track_id().encode(),
            title: self.song_name.to_string(),
            artist: self.singer_name.to_string(),
            album: self.album_name.to_string(),
            album_id: self.album_id.option(),
            duration_ms: self.duration.get().saturating_mul(1000),
            cover_url: self
                .trans_param
                .as_ref()
                .and_then(|param| param.union_cover.option())
                .or_else(|| self.image.option()),
            qualities,
        }
    }
}

/// Best hash plus the tier it represents.
pub fn best_rendition(info: &AudioInfo) -> Option<(AudioQuality, &str)> {
    for quality in [
        AudioQuality::HiRes,
        AudioQuality::Lossless,
        AudioQuality::High,
        AudioQuality::Standard,
    ] {
        let hash = info.hash_for(quality);
        if !hash.is_empty() {
            return Some((quality, hash));
        }
    }
    None
}

impl AlbumSong {
    /// Convert into a provider-neutral track.
    pub fn to_remote(&self) -> RemoteTrack {
        let qualities = self.audio_info.qualities();
        let id = self
            .audio_info
            .track_id(
                self.base.album_audio_id.as_str(),
                self.base.album_id.as_str(),
            )
            .encode();
        RemoteTrack {
            id,
            title: self.base.audio_name.to_string(),
            artist: self.base.author_name.to_string(),
            album: self.album_info.album_name.to_string(),
            album_id: self.base.album_id.option(),
            duration_ms: self.audio_info.duration.get().saturating_mul(1000),
            cover_url: self.album_info.cover.option(),
            qualities,
        }
    }
}

impl PlaylistSong {
    /// Convert into a provider-neutral track.
    pub fn to_remote(&self) -> RemoteTrack {
        let mut qualities: Vec<AudioQuality> = Vec::new();
        for good in &self.relate_goods {
            if let Some(quality) = quality_from_level(good.level.get())
                && !qualities.contains(&quality)
            {
                qualities.push(quality);
            }
        }
        if qualities.is_empty() && !self.hash.is_empty() {
            qualities.push(AudioQuality::Standard);
        }
        let artist = if self.singerinfo.is_empty() {
            String::new()
        } else {
            self.singerinfo
                .iter()
                .map(|a| a.author_name.to_string())
                .collect::<Vec<_>>()
                .join("、")
        };
        let mut id = TrackId::new(self.mixsongid.as_str(), self.album_id.as_str());
        if !self.hash.is_empty() {
            id = id.with(AudioQuality::Standard, self.hash.as_str());
        }
        for good in &self.relate_goods {
            if good.hash.is_empty() {
                continue;
            }
            match good.quality.as_str() {
                "128" => id = id.with(AudioQuality::Standard, good.hash.as_str()),
                "320" => id = id.with(AudioQuality::High, good.hash.as_str()),
                "flac" => id = id.with(AudioQuality::Lossless, good.hash.as_str()),
                "high" | "super" => id = id.with(AudioQuality::HiRes, good.hash.as_str()),
                _ => {}
            }
        }
        RemoteTrack {
            id: id.encode(),
            title: self.name.to_string(),
            artist,
            album: self
                .albuminfo
                .as_ref()
                .map(|a| a.album_name.to_string())
                .unwrap_or_default(),
            album_id: self.album_id.option(),
            duration_ms: self.timelen.get(),
            cover_url: self
                .cover
                .option()
                .or_else(|| self.albuminfo.as_ref().and_then(|a| a.cover.option()))
                .or_else(|| {
                    self.trans_param
                        .as_ref()
                        .and_then(|t| t.union_cover.option())
                }),
            qualities,
        }
    }
}

impl RankSong {
    /// Convert into a provider-neutral track.
    pub fn to_remote(&self) -> RemoteTrack {
        let qualities = self.audio_info.qualities();
        let id = self
            .audio_info
            .track_id(self.album_audio_id.as_str(), self.album_id.as_str())
            .encode();
        RemoteTrack {
            id,
            title: self.songname.to_string(),
            artist: self.author_name.to_string(),
            album: self.album_info.album_name.to_string(),
            album_id: self.album_id.option(),
            duration_ms: self.audio_info.duration.get().saturating_mul(1000),
            cover_url: self.album_info.cover.option(),
            qualities,
        }
    }
}

impl AlbumItem {
    /// Convert into a provider-neutral album.
    pub fn to_detail(&self, tracks: Vec<RemoteTrack>) -> AlbumDetail {
        AlbumDetail {
            id: self.album_id.to_string(),
            name: self.album_name.to_string(),
            artist: self
                .authors
                .iter()
                .map(|a| a.author_name.to_string())
                .collect::<Vec<_>>()
                .join("、"),
            cover_url: self.cover.option().or_else(|| self.sizable_cover.option()),
            release_date: self.publish_date.option(),
            tracks,
        }
    }
}

impl PlaylistItem {
    /// Convert into a provider-neutral playlist.
    pub fn to_detail(&self, tracks: Vec<RemoteTrack>) -> PlaylistDetail {
        PlaylistDetail {
            id: if self.global_collection_id.is_empty() {
                self.specialid.to_string()
            } else {
                self.global_collection_id.to_string()
            },
            name: self.name.to_string(),
            creator: self.list_create_username.to_string(),
            cover_url: self.pic.option(),
            description: self.intro.to_string(),
            count: tracks.len() as u64,
            tracks,
        }
    }
}

/// Payload of `/v7/get_all_list`: the signed-in account's playlists.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct UserPlaylistsData {
    /// Playlists on this page.
    pub info: Vec<UserPlaylistItem>,
    /// Total playlists across every page; 0 when the server omits it.
    pub total: Num,
}

/// One playlist owned by the signed-in account.
///
/// The concept-version endpoint answers with the cloud-list shape; the keys are
/// accepted under the spellings both cloud-list and public-playlist responses use
/// (see `fixtures/kugou/user-playlists.json`, a fixture built from the reference
/// client's request/response contract rather than a live capture).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct UserPlaylistItem {
    /// Collection id `/v3/get_list_info` understands.
    #[serde(alias = "global_collection_id")]
    pub collection_id: Text,
    /// Fallback id when no collection id was sent.
    #[serde(alias = "listid", alias = "list_id", alias = "id")]
    pub specialid: Text,
    /// Playlist title.
    #[serde(alias = "listname", alias = "list_name")]
    pub name: Text,
    /// Creator display name.
    #[serde(alias = "nickname", alias = "username")]
    pub list_create_username: Text,
    /// Cover image.
    #[serde(alias = "cover")]
    pub pic: Text,
    /// Description.
    #[serde(alias = "description")]
    pub intro: Text,
    /// Track count.
    #[serde(alias = "songcount", alias = "song_count")]
    pub count: Num,
}

impl UserPlaylistItem {
    /// Convert into a provider-neutral playlist summary with no tracks loaded.
    pub fn to_detail(&self) -> PlaylistDetail {
        PlaylistDetail {
            id: if self.collection_id.is_empty() {
                self.specialid.to_string()
            } else {
                self.collection_id.to_string()
            },
            name: self.name.to_string(),
            creator: self.list_create_username.to_string(),
            cover_url: self.pic.option(),
            description: self.intro.to_string(),
            count: self.count.get(),
            tracks: Vec::new(),
        }
    }
}

/// Chart cadence label, accepting either a numeric type or explicit text.
pub fn frequency_of(value: &Text) -> String {
    match value.as_str().trim().parse::<u64>() {
        Ok(kind) => frequency_label(kind),
        Err(_) => {
            if value.is_empty() {
                frequency_label(0)
            } else {
                value.to_string()
            }
        }
    }
}

/// Human label for the chart refresh cadence reported by the service.
pub fn frequency_label(kind: u64) -> String {
    match kind {
        1 => "每日更新".to_string(),
        2 => "每周更新".to_string(),
        3 => "每月更新".to_string(),
        0 => "不定期更新".to_string(),
        other => other.to_string(),
    }
}

impl RankItem {
    /// Composite id understood by the rank song endpoint.
    pub fn composite_id(&self) -> String {
        format!("{}|{}", self.rankid, self.rank_cid)
    }

    /// Convert into a provider-neutral chart description.
    pub fn to_rank_list(&self) -> RankList {
        RankList {
            id: self.composite_id(),
            name: self.rankname.to_string(),
            update_frequency: frequency_of(&self.update_frequency_type),
            cover_url: self
                .img_9
                .option()
                .or_else(|| self.imgurl.option())
                .or_else(|| self.base_img.option()),
        }
    }
}

/// Separator between the fields of a provider track id.
pub const ID_SEP: char = '|';

/// Everything needed to resolve a playable URL: the mix-song id plus the hash
/// of each rendition, and the album id (all optional except the mix-song id).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackId {
    /// Mix-song id (album_audio_id).
    pub album_audio_id: String,
    /// Hash of the 128 kbps rendition.
    pub h128: String,
    /// Hash of the 320 kbps rendition.
    pub h320: String,
    /// Hash of the FLAC rendition.
    pub hflac: String,
    /// Hash of the Hi-Res rendition.
    pub hsuper: String,
    /// Album id, when the endpoint supplied one.
    pub album_id: String,
}

impl TrackId {
    /// Start an id bundle.
    pub fn new(album_audio_id: &str, album_id: &str) -> Self {
        Self {
            album_audio_id: album_audio_id.to_string(),
            album_id: album_id.to_string(),
            ..Self::default()
        }
    }

    /// Mutable slot holding the hash for one quality tier.
    pub fn slot_mut(&mut self, quality: AudioQuality) -> &mut String {
        match quality {
            AudioQuality::Standard => &mut self.h128,
            AudioQuality::High => &mut self.h320,
            AudioQuality::Lossless => &mut self.hflac,
            AudioQuality::HiRes => &mut self.hsuper,
        }
    }

    /// First non-empty rendition hash, lowest tier first (the lyric search
    /// matches on any known hash and prefers the ubiquitous 128 kbps one).
    pub fn playback_hash(&self) -> Option<&str> {
        [
            self.h128.as_str(),
            self.h320.as_str(),
            self.hflac.as_str(),
            self.hsuper.as_str(),
        ]
        .into_iter()
        .find(|slot| !slot.is_empty())
    }

    /// Record the hash of one tier, ignoring empty hashes.
    pub fn with(mut self, quality: AudioQuality, hash: &str) -> Self {
        if !hash.is_empty() {
            let slot = self.slot_mut(quality);
            slot.clear();
            slot.push_str(hash);
        }
        self
    }

    /// Wire form: album_audio_id|h128|h320|hflac|hsuper|album_id.
    pub fn encode(&self) -> String {
        [
            self.album_audio_id.as_str(),
            self.h128.as_str(),
            self.h320.as_str(),
            self.hflac.as_str(),
            self.hsuper.as_str(),
            self.album_id.as_str(),
        ]
        .join("|")
    }

    /// Parse a wire form, or accept a bare file hash.
    pub fn decode(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        if raw.is_empty() {
            return None;
        }
        if raw.contains(ID_SEP) {
            let parts: Vec<&str> = raw.split(ID_SEP).collect();
            if parts.len() != 6 {
                return None;
            }
            return Some(Self {
                album_audio_id: parts[0].to_string(),
                h128: parts[1].to_string(),
                h320: parts[2].to_string(),
                hflac: parts[3].to_string(),
                hsuper: parts[4].to_string(),
                album_id: parts[5].to_string(),
            });
        }
        if raw.len() == 32 && raw.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(Self {
                h128: raw.to_string(),
                ..Self::default()
            });
        }
        if raw.chars().all(|c| c.is_ascii_digit()) {
            return Some(Self {
                album_audio_id: raw.to_string(),
                ..Self::default()
            });
        }
        None
    }

    /// True when no rendition hash is known.
    pub fn is_hashless(&self) -> bool {
        self.h128.is_empty()
            && self.h320.is_empty()
            && self.hflac.is_empty()
            && self.hsuper.is_empty()
    }

    /// Candidates in the order they should be requested for the wanted tier.
    pub fn candidates(&self, want: AudioQuality) -> Vec<QualityCandidate> {
        let mut all = Vec::new();
        for (quality, hash) in [
            (AudioQuality::Standard, &self.h128),
            (AudioQuality::High, &self.h320),
            (AudioQuality::Lossless, &self.hflac),
            (AudioQuality::HiRes, &self.hsuper),
        ] {
            if !hash.is_empty() {
                all.push(QualityCandidate {
                    quality,
                    hash: hash.clone(),
                    bitrate_kbps: default_bitrate(quality),
                });
            }
        }
        pick_candidate(&all, want)
    }
}

/// Nominal bitrate shown for a tier when the server omits one.
pub fn default_bitrate(quality: AudioQuality) -> u32 {
    match quality {
        AudioQuality::Standard => 128,
        AudioQuality::High => 320,
        AudioQuality::Lossless => 999,
        AudioQuality::HiRes => 1500,
    }
}

impl SearchItem {
    /// Id bundle carrying every rendition hash of this hit.
    pub fn track_id(&self) -> TrackId {
        TrackId::new(self.mix_song_id.as_str(), self.album_id.as_str())
            .with(AudioQuality::Standard, self.file_hash.as_str())
            .with(AudioQuality::High, self.hq_file_hash.as_str())
            .with(AudioQuality::Lossless, self.sq_file_hash.as_str())
            .with(AudioQuality::HiRes, self.super_file_hash.as_str())
    }
}

/// Treat an explicit null as an empty list.
fn empty_on_null<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match Option::<Vec<String>>::deserialize(deserializer)? {
        Some(list) => Ok(list),
        None => Ok(Vec::new()),
    }
}

/// Accept either a bare string or an array of strings, keeping the first entry.
fn one_or_many<'de, D>(deserializer: D) -> Result<Text, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    let value = Option::<OneOrMany>::deserialize(deserializer)?;
    Ok(match value {
        Some(OneOrMany::One(text)) => Text(text),
        Some(OneOrMany::Many(list)) => match list.into_iter().next() {
            Some(text) => Text(text),
            None => Text::default(),
        },
        None => Text::default(),
    })
}

/// One entry of a /v5/url (or /v6/priv_url) response.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct UrlItem {
    /// Playback status: 1 means the URL is usable.
    pub status: Num,
    /// Primary playable URL (the service sends a string or an array).
    #[serde(default, deserialize_with = "one_or_many")]
    pub url: Text,
    /// Backup CDN URLs (null tolerant).
    #[serde(rename = "backupUrl", default, deserialize_with = "empty_on_null")]
    pub backup_url: Vec<String>,
    /// Container extension (mp3, flac, ...).
    #[serde(rename = "extName")]
    pub ext_name: Text,
    /// Bitrate in kbps.
    #[serde(rename = "bitRate")]
    pub bit_rate: Num,
    /// Length in seconds.
    #[serde(rename = "timeLength")]
    pub time_length: Num,
    /// Size in bytes.
    #[serde(rename = "fileSize")]
    pub file_size: Num,
    /// Hash the URL belongs to.
    pub hash: Text,
    /// Error text of a failed resolution.
    pub error: Text,
    /// Numeric error code of a failed resolution.
    pub errcode: Text,
    /// Error message of a failed resolution.
    pub errmsg: Text,
    /// Purchase hint for paywalled tracks.
    pub fail_process: Num,
}

impl UrlItem {
    /// True when the response carries a playable URL.
    pub fn is_playable(&self) -> bool {
        self.status.get() == 1 && !self.url.is_empty()
    }

    /// Unix expiry parsed out of the URL, when it has a timestamp segment.
    pub fn expires_at(&self) -> Option<i64> {
        parse_expiry(self.url.as_str())
    }
}

/// Parse the YYYYMMDDHHMM CDN segment of a playable URL into Unix seconds.
///
/// Kugou signs CDN paths with Beijing time (UTC+8); the segment appears as
/// http://host/202611290025/<signature>/...
pub fn parse_expiry(url: &str) -> Option<i64> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    for segment in path.split('/') {
        if segment.len() == 12 && segment.chars().all(|c| c.is_ascii_digit()) {
            let year: i64 = segment[0..4].parse().ok()?;
            let month: u32 = segment[4..6].parse().ok()?;
            let day: u32 = segment[6..8].parse().ok()?;
            let hour: i64 = segment[8..10].parse().ok()?;
            let minute: i64 = segment[10..12].parse().ok()?;
            if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
                continue;
            }
            let days = days_from_civil(year, month, day);
            return Some(days * 86_400 + hour * 3_600 + minute * 60 - 8 * 3_600);
        }
    }
    None
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = i64::from((month + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod user_playlist_tests {
    use super::*;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!("../../../fixtures/kugou/user-playlists.json"))
            .expect("user playlist fixture")
    }

    #[test]
    fn account_playlists_decode_with_the_server_track_count() {
        let env: Envelope<UserPlaylistsData> = serde_json::from_value(fixture()).expect("envelope");
        let data = env.data.expect("data");
        assert_eq!(data.total.get(), 2);
        let lists: Vec<PlaylistDetail> =
            data.info.iter().map(UserPlaylistItem::to_detail).collect();
        assert_eq!(lists.len(), 2);
        assert_eq!(lists[0].id, "collection_5001");
        assert_eq!(lists[0].name, "我的收藏");
        assert_eq!(lists[0].creator, "乐迷");
        assert_eq!(lists[0].count, 12);
        assert!(lists[0].tracks.is_empty(), "a list response has no tracks");
        assert_eq!(
            lists[0].cover_url.as_deref(),
            Some("https://imge.kugou.com/stdmusic/20260101/cover.jpg")
        );
        // A missing collection id, creator and cover stay empty; count defaults.
        assert_eq!(lists[1].id, "5002");
        assert_eq!(lists[1].creator, "");
        assert_eq!(lists[1].count, 5);
        assert_eq!(lists[1].cover_url, None);
    }
}
