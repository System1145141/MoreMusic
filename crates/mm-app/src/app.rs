//! Application wiring: the event loop, action dispatch and background tasks.
//!
//! Every long running job (library database, HTTP searches, stream downloads)
//! lives in its own thread and reports back through a channel; the UI thread
//! only ever drains those channels and redraws.

use crossbeam_channel::Receiver as CbReceiver;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use anyhow::Context as _;
use crossterm::event::{self, Event, KeyEventKind};
use mm_audio::PlayerHandle;
use mm_audio::StreamProgress;
use mm_audio::dsp::{AudioChain, Meters, ReferenceSpectrum};
use mm_core::MusicProvider as _;
use mm_core::provider::LyricRequest;
use mm_core::{
    AlbumDetail, AlbumSummary, AppPaths, ArtistDetail, ArtistSummary, AudioQuality, AuthMaterial,
    CategorySearchPage, CategorySearchRequest, Config, DeviceIdentity, EqSettings, FmFeedback,
    LyricSearchCandidate, Lyrics, LyricsSettings, MvDetail, MvSummary, PlayerCommand, PlayerEvent,
    PlaylistDetail, ProviderAccount, RankList, RemoteTrack, RepeatMode, SearchCategory,
    SessionState, StreamInfo, Track,
};
use mm_library::TrackQuery;
use mm_library::actor::{LibEvent, LibraryHandle, LibraryWorker};
use mm_library::{LyricChoiceRecord, lyric_identity_key};
use mm_provider::KugouProvider;
use mm_ui::state::{
    CommentsModal, DetailFocus, DetailKind, DialogState, MvModal, OnlineDetail, OnlineTab,
    SearchTab,
};
use mm_ui::{
    Action, AppState, Keymap, LibraryAction, LoginAction, ProviderAction, SettingsEdit, SettingsKey,
};

use crate::cli::Cli;
use crate::fm::FmState;
use crate::ipc::{IpcReply, IpcRequest, IpcServer, try_send};
use crate::login::{LoginEvent, LoginService};
use crate::resume_buckets::{ResumeContext, ResumeContextKind, ResumeTracker};
use crate::session;
use crate::stream_cache::{FetchEvent, StreamCache, spawn_fetch, stream_label, streaming_enabled};
use crate::stream_recovery::{RecoveryAction, RecoveryConfig, StreamRecovery};

use crate::term::TermGuard;

#[path = "app_v060.rs"]
mod v060_ext;
/// Adapter that plugs the DSP chain into the audio feeder thread.
///
/// Shared with the headless `--play-online` probe (`main.rs`) so the diagnostic
/// path runs the same master chain as the TUI instead of a passthrough.
pub(crate) struct DspAdapter {
    chain: mm_dsp::Chain,
    /// Last settings snapshot, replayed when a device sample-rate change forces
    /// the chain to be rebuilt at the real device rate.
    settings: EqSettings,
    /// Settings 输出抖动 override, replayed after a sample-rate rebuild.
    dither_output: Option<bool>,
    /// External C-ABI DSP provider instance (M5-10), when enabled and loaded.
    host: Option<mm_dsp_host::DspHost>,
    /// True while `host` replaces the built-in main EQ/effects chain; the
    /// limiter/true-peak/dither safety tail still runs through `chain`.
    external_active: bool,
    /// Active external provider path, kept for control-thread rate rebuilds.
    external_path: Option<PathBuf>,
    /// Request id of the latest external DSP command (attached to failure notices).
    external_request_id: u64,
    /// Last spatial settings snapshot (replayed after rate rebuilds).
    spatial_settings: Option<mm_core::SpatialSettings>,
    /// Selected spatial IR path (metadata only on feeder; read on control thread).
    spatial_ir_path: Option<PathBuf>,
    /// Cached decoded IR so rate rebuilds never need to read the file from disk.
    spatial_ir: Option<mm_dsp::ImpulseResponse>,
    /// Queued chain notifications drained by `Player` on every loop iteration.
    notifications: Vec<mm_audio::dsp::AudioChainNotification>,
}

impl DspAdapter {
    pub(crate) fn new(sample_rate: u32) -> Self {
        Self {
            chain: mm_dsp::Chain::new(sample_rate),
            settings: EqSettings::default(),
            dither_output: None,
            host: None,
            external_active: false,
            external_path: None,
            external_request_id: 0,
            spatial_settings: None,
            spatial_ir_path: None,
            spatial_ir: None,
            notifications: Vec::new(),
        }
    }

    /// EQ snapshot that bypasses the built-in main chain while keeping the
    /// master limiter / true-peak / dither safety tail (used with external DSP).
    fn bypass_main_chain_eq(&self) -> EqSettings {
        let mut eq = self.settings.clone();
        eq.enabled = false;
        eq.plugin_disabled = true;
        eq.effects_enabled = false;
        eq.effects = None;
        eq.dynamic_eq = None;
        eq.linear_phase_enabled = false;
        eq.mid_side_enabled = false;
        eq
    }

    /// Push the active EQ snapshot (user chain, or the bypass snapshot when an
    /// external provider is replacing the main chain).
    fn apply_active_eq(&mut self) {
        let eq = if self.external_active {
            self.bypass_main_chain_eq()
        } else {
            self.settings.clone()
        };
        self.chain.set_settings(&eq);
    }

    fn push_external_failed(&mut self, path: PathBuf, request_id: u64, reason: String) {
        self.notifications
            .push(mm_audio::dsp::AudioChainNotification::ExternalDspFailed {
                path,
                request_id,
                reason,
            });
    }

    /// Disable external DSP, drop its host and restore the built-in chain.
    fn disable_external(&mut self, reason: String) {
        let path = self
            .external_path
            .clone()
            .or_else(|| self.host.as_ref().map(|host| host.path().to_path_buf()))
            .unwrap_or_default();
        let request_id = self.external_request_id;
        self.host = None;
        self.external_active = false;
        self.external_path = None;
        self.apply_active_eq();
        self.push_external_failed(path, request_id, reason);
    }

    /// Disable spatial on the live chain and enqueue `SpatialFailed` so the app
    /// can persist `config.spatial.enabled = false` (FIX-09).
    fn disable_spatial(&mut self, reason: String) {
        let mut off = self.spatial_settings.clone().unwrap_or_default();
        off.enabled = false;
        self.spatial_settings = Some(off.clone());
        self.chain.clear_spatial_ir();
        self.chain.set_spatial(&off);
        self.notifications
            .push(mm_audio::dsp::AudioChainNotification::SpatialFailed { reason });
    }

    /// Rebuild the internal chain at `rate` without any file I/O or dynamic-library
    /// loading (feeder fallback for unexpected rate changes; FIX-09). External
    /// host disabling is handled by the caller.
    fn rebuild_builtin_only_at(&mut self, rate: u32) {
        self.chain = mm_dsp::Chain::new(rate);
        if let Some(enabled) = self.dither_output {
            self.chain.set_dither_output(enabled);
        }
        if let Some(settings) = self.spatial_settings.clone() {
            if settings.enabled && self.spatial_ir_path.is_some() {
                let ir = self
                    .spatial_ir
                    .as_ref()
                    .and_then(|cached| mm_dsp::resample_impulse_response(cached, rate));
                match ir {
                    Some(ir) => {
                        if self
                            .chain
                            .set_spatial_ir(ir, self.spatial_ir_path.clone())
                            .is_err()
                        {
                            self.disable_spatial(
                                "空间 IR 重采样安装失败，已临时停用空间音效".to_string(),
                            );
                        } else {
                            self.chain.set_spatial(&settings);
                        }
                    }
                    None => {
                        self.disable_spatial(
                            "空间 IR 缓存不可用且音频线程禁止读盘，已临时停用空间音效".to_string(),
                        );
                    }
                }
            } else {
                self.chain.clear_spatial_ir();
                self.chain.set_spatial(&settings);
            }
        }
        self.apply_active_eq();
    }

    /// Control-thread rate rebuild: allowed to reload the external provider library
    /// from disk once, and restores spatial IR from cache (or control-thread load).
    fn prepare_rate_control(&mut self, rate: u32) {
        let rate = rate.max(8_000);
        let ext_path = self
            .external_path
            .clone()
            .or_else(|| self.host.as_ref().map(|host| host.path().to_path_buf()));
        let had_external = self.external_active || ext_path.is_some();
        self.host = None;
        self.external_active = false;
        self.external_path = None;

        self.chain = mm_dsp::Chain::new(rate);
        if let Some(enabled) = self.dither_output {
            self.chain.set_dither_output(enabled);
        }

        if let Some(settings) = self.spatial_settings.clone() {
            if settings.enabled && self.spatial_ir_path.is_some() {
                let cached = self
                    .spatial_ir
                    .as_ref()
                    .and_then(|ir| mm_dsp::resample_impulse_response(ir, rate));
                // Control thread fallback if cache was never populated.
                let ir = cached.or_else(|| {
                    let path = self.spatial_ir_path.as_ref()?;
                    let loaded = mm_dsp::load_impulse_response(path, rate).ok()?;
                    self.spatial_ir = Some(loaded.clone());
                    Some(loaded)
                });
                match ir {
                    Some(ir) => {
                        if self
                            .chain
                            .set_spatial_ir(ir, self.spatial_ir_path.clone())
                            .is_ok()
                        {
                            self.chain.set_spatial(&settings);
                            self.spatial_ir = self.chain.spatial_ir().cloned();
                        } else {
                            self.disable_spatial(
                                "采样率切换后空间 IR 安装失败，已停用空间音效".to_string(),
                            );
                        }
                    }
                    None => {
                        self.disable_spatial(
                            "采样率切换后空间 IR 重采样失败，已停用空间音效".to_string(),
                        );
                    }
                }
            } else {
                self.chain.clear_spatial_ir();
                self.chain.set_spatial(&settings);
            }
        }

        if had_external && let Some(path) = ext_path {
            match mm_dsp_host::DspHost::load(&path, rate, 2) {
                Ok(host) if host.replaces_main_chain() => {
                    self.host = Some(host);
                    self.external_active = true;
                    self.external_path = Some(path);
                }
                Ok(host) => {
                    let path = host.path().to_path_buf();
                    drop(host);
                    self.push_external_failed(
                        path,
                        self.external_request_id,
                        "插件未声明 FLAG_REPLACES_MAIN_CHAIN，已在采样率切换时回退内置链"
                            .to_string(),
                    );
                }
                Err(err) => {
                    self.push_external_failed(
                        path,
                        self.external_request_id,
                        format!("采样率切换后外部 DSP 重载失败：{err}"),
                    );
                }
            }
        }
        self.apply_active_eq();
    }
}

fn db_to_linear(db: f32) -> f32 {
    if db <= -120.0 {
        0.0
    } else {
        10f32.powf(db / 20.0)
    }
}

/// Milliseconds since the Unix epoch, used for timers and progress displays.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// How long a toast stays on screen, in milliseconds.
///
/// `mm_ui` expires a toast after a number of *ticks* (`TOAST_TICKS`), and the
/// loop ticks once per `ui.tick_ms` at most — but `tick_ms` is configurable
/// (so twelve ticks last 0.6 s at 50 ms/tick and 12 s at a slow rate), and a
/// busy loop that keeps receiving keys advances a tick per iteration, not per
/// interval. Every toast is therefore adopted by [`adopt_toast`], which swaps
/// the tick expiry for this wall-clock budget measured from an instant.
const TOAST_LIFETIME_MS: u64 = 3_000;

/// [`u64::MAX`] marks a toast whose expiry is owned by the app's wall-clock
/// deadline instead of `mm_ui`'s tick counter.
const TOAST_WALL_CLOCK: u64 = u64::MAX;

/// Bring a toast onto the app's wall-clock deadline: `deadline_ms` outlives a
/// toast that `mm_ui` set with a tick expiry (`now + TOAST_LIFETIME_MS`), and
/// clears it once that instant has passed.
///
/// `toast` is `AppState::toast`, shared with `mm_ui` (`set_toast`), so a toast
/// that did not come through [`App::toast`] is recognised by its tick expiry
/// and converted instead of being left at the mercy of `tick_ms`. Clearing the
/// field when the toast is already gone keeps a stale deadline from expiring a
/// newer message early.
fn adopt_toast(toast: &mut Option<(String, u64)>, deadline_ms: &mut Option<u64>, now_ms: u64) {
    match toast {
        None => *deadline_ms = None,
        Some((_, expires)) if *expires == TOAST_WALL_CLOCK => {
            let deadline = deadline_ms.unwrap_or_else(|| now_ms.saturating_add(TOAST_LIFETIME_MS));
            if now_ms >= deadline {
                *toast = None;
                *deadline_ms = None;
            } else {
                *deadline_ms = Some(deadline);
            }
        }
        Some((_, expires)) => {
            // Set by `mm_ui` or `AppState` with the tick budget: replace it.
            *expires = TOAST_WALL_CLOCK;
            *deadline_ms = Some(now_ms.saturating_add(TOAST_LIFETIME_MS));
        }
    }
}

/// Validate a Settings Keys edit (PART-02): returns `Ok(Some(binding))` to
/// store as a `[keys]` override, `Ok(None)` when the value is blank (drop the
/// override, restoring the default), or `Err(message)` for unknown actions,
/// unparsable chords, or same-context conflicts with another action's effective
/// binding. All `DEFAULT_BINDINGS` share the global context.
fn validate_key_binding(
    action: &str,
    value: &str,
    keys: &std::collections::BTreeMap<String, String>,
) -> Result<Option<String>, String> {
    if !mm_ui::DEFAULT_BINDINGS.iter().any(|(id, _)| *id == action) {
        return Err("该设置项为只读信息，不可绑定按键".to_string());
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let Some(chord) = mm_ui::KeyChord::parse(trimmed) else {
        return Err(format!("无效的按键绑定：{trimmed}"));
    };
    for (other, default) in mm_ui::DEFAULT_BINDINGS {
        if *other == action {
            continue;
        }
        let effective = keys.get(*other).map(String::as_str).unwrap_or(default);
        if let Some(other_chord) = mm_ui::KeyChord::parse(effective)
            && other_chord == chord
        {
            return Err(format!("按键 {trimmed} 已被动作 {other} 占用"));
        }
    }
    Ok(Some(trimmed.to_string()))
}

impl AudioChain for DspAdapter {
    fn process(&mut self, buffer: &mut [f32], sample_rate: u32) {
        let rate = if sample_rate == 0 {
            48_000
        } else {
            sample_rate
        };
        // Rate change must be handled BEFORE host.process / chain.process so the
        // external host is never driven with mismatched sample-rate assumptions (FIX-09).
        if self.chain.sample_rate() != rate {
            let had_external =
                self.host.is_some() || self.external_active || self.external_path.is_some();
            let old_path = self
                .external_path
                .clone()
                .or_else(|| self.host.as_ref().map(|host| host.path().to_path_buf()));
            let req = self.external_request_id;
            self.host = None;
            self.external_active = false;
            self.external_path = None;
            self.rebuild_builtin_only_at(rate);
            if had_external {
                self.push_external_failed(
                    old_path.unwrap_or_default(),
                    req,
                    "采样率在音频线程兜底中变化，外部 DSP 已停用并回退内置链（未在音频线程重载动态库）"
                        .to_string(),
                );
            }
        }

        // M5-10 / FIX-08: an external provider replaces the main chain only when it
        // advertised FLAG_REPLACES_MAIN_CHAIN. Any processing failure disables it
        // immediately, restores the built-in chain and enqueues ExternalDspFailed.
        if self.external_active {
            let failure = match self.host.as_mut() {
                Some(host) => match host.process(buffer) {
                    Ok(()) => None,
                    Err(err) => Some(err.to_string()),
                },
                None => Some("外部 DSP 宿主不存在，已回退内置链".to_string()),
            };
            if let Some(reason) = failure {
                tracing::warn!(%reason, "external DSP provider failed; falling back to built-in chain");
                self.disable_external(reason);
            }
        }
        self.chain.process(buffer, rate);
    }

    fn set_settings(&mut self, eq: &EqSettings) {
        self.settings = eq.clone();
        self.apply_active_eq();
    }

    fn apply_spatial(
        &mut self,
        settings: &mm_core::SpatialSettings,
        ir_path: Option<&std::path::Path>,
    ) -> Result<(), String> {
        // FIX-13: load and validate the IR before mutating settings or old IR.
        self.chain
            .apply_spatial_atomic(settings, ir_path)
            .map_err(|err| err.to_string())?;
        self.spatial_settings = Some(settings.clone());
        self.spatial_ir_path = ir_path.map(Path::to_path_buf);
        self.spatial_ir = self.chain.spatial_ir().cloned();
        Ok(())
    }

    fn apply_external_dsp(
        &mut self,
        path: Option<&std::path::Path>,
        request_id: u64,
    ) -> Result<(), String> {
        self.external_request_id = request_id;
        // FIX-08: always unload the old host first so replacing A with B never
        // leaves A in memory alongside B (or active when B fails to load).
        self.host = None;
        self.external_active = false;
        self.external_path = None;
        self.apply_active_eq();

        match path {
            Some(path) => {
                match mm_dsp_host::DspHost::load(path, self.chain.sample_rate(), 2) {
                    Ok(host) => {
                        // FIX-08: plugins without FLAG_REPLACES_MAIN_CHAIN are not allowed
                        // to replace the main chain; they can only be inspected via CLI.
                        if !host.replaces_main_chain() {
                            let p = host.path().to_path_buf();
                            drop(host);
                            self.push_external_failed(
                                p,
                                request_id,
                                "插件未声明 FLAG_REPLACES_MAIN_CHAIN（不支持替代内置主链，仅支持 --inspect-dsp 诊断）"
                                    .to_string(),
                            );
                            return Ok(());
                        }
                        let name = host.name().to_string();
                        let version = host.version().to_string();
                        tracing::info!(
                            plugin = %name,
                            %version,
                            path = %path.display(),
                            "external DSP provider loaded"
                        );
                        self.host = Some(host);
                        self.external_active = true;
                        self.external_path = Some(path.to_path_buf());
                        self.apply_active_eq();
                        self.notifications.push(
                            mm_audio::dsp::AudioChainNotification::ExternalDspLoaded {
                                path: path.to_path_buf(),
                                request_id,
                                name,
                                version,
                                replaces_main_chain: true,
                            },
                        );
                        Ok(())
                    }
                    Err(err) => {
                        let reason = err.to_string();
                        self.push_external_failed(path.to_path_buf(), request_id, reason);
                        Ok(())
                    }
                }
            }
            None => Ok(()),
        }
    }

    fn prepare_sample_rate(&mut self, sample_rate: u32) -> Result<(), String> {
        self.prepare_rate_control(sample_rate.max(8_000));
        Ok(())
    }

    fn drain_notifications(&mut self) -> Vec<mm_audio::dsp::AudioChainNotification> {
        std::mem::take(&mut self.notifications)
    }

    fn set_dither_output(&mut self, enabled: bool) {
        self.dither_output = Some(enabled);
        self.chain.set_dither_output(enabled);
    }

    fn meters(&self) -> Meters {
        let inner = self.chain.meters();
        Meters {
            peak: [db_to_linear(inner.peak_l_db), db_to_linear(inner.peak_r_db)],
            rms: [db_to_linear(inner.rms_db), db_to_linear(inner.rms_db)],
            gain_reduction_db: inner.gain_reduction_db,
            pre: inner.pre,
            post: inner.post,
        }
    }

    /// Post-EQ analyser spectrum for reference capture/matching (spec §9).
    fn reference_spectrum(&self) -> Option<ReferenceSpectrum> {
        Some(ReferenceSpectrum {
            sample_rate: self.chain.sample_rate(),
            fft_size: self.chain.spectrum_fft_size() as u32,
            bins_db: self.chain.output_spectrum_db().to_vec(),
            sequence: self.chain.spectrum_sequence(),
        })
    }

    fn reset(&mut self) {
        self.chain.reset();
        if let Some(host) = self.host.as_mut() {
            host.reset();
        }
    }

    fn latency_frames(&self, sample_rate: u32) -> u32 {
        let host_latency = if self.external_active {
            self.host
                .as_ref()
                .map(|host| host.latency_frames())
                .unwrap_or(0)
        } else {
            0
        };
        self.chain
            .latency_frames(sample_rate)
            .saturating_add(host_latency)
    }
}

/// Start the player with the master DSP chain shared by the TUI and the
/// headless `--play-online` / `--capture` commands.
///
/// `mm_audio::spawn` installs a `PassthroughChain`, which has no post-EQ
/// analyser and therefore cannot capture or match a reference spectrum; using
/// this helper keeps every caller on the real `DspAdapter` chain.
pub(crate) fn spawn_player(
    paths: AppPaths,
    audio: &mm_core::AudioSettings,
    eq: EqSettings,
) -> (PlayerHandle, crossbeam_channel::Receiver<PlayerEvent>) {
    let chain_rate = audio.sample_rate.unwrap_or(48_000);
    mm_audio::spawn_with_chain(
        paths,
        audio.clone(),
        eq,
        Box::new(DspAdapter::new(chain_rate)),
    )
}

/// Outcome of one online lyric lookup, handed back from the fetch thread.
///
/// `key` is the [`track_lyric_key`] of the track that asked, so a result that
/// arrives after the user moved on can be dropped instead of overwriting the
/// lyrics of the new track.
pub struct LyricsResult {
    /// The parsed document, when the lookup produced one.
    pub lyrics: Option<Lyrics>,
    /// Short human label for the footer (`在线 KRC · 晴天 · 周杰伦`).
    pub detail: String,
    /// Why the lookup produced nothing, when it failed.
    pub error: Option<String>,
    /// Lyric key of the track the result belongs to.
    pub key: String,
    /// Request generation of the lookup (FIX-10).
    pub seq: u64,
}

/// In-flight lyric lookup identity (FIX-10): both the track key and the request
/// generation must match before a result is applied.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingLyrics {
    key: String,
    seq: u64,
}

/// The document a finished lookup actually resolved.
///
/// `lyrics` is the untouched document as parsed (no script conversion or
/// offset); the visible view is re-derived from it whenever settings change.
/// Returned so the application can remember it for a later repeat of the same
/// track (see [`App::lyrics_documents`]).
struct AppliedLyrics {
    key: String,
    lyrics: Lyrics,
    status: mm_ui::LyricsStatus,
}

/// Replies from the detached provider/search threads.
enum ProviderEvent {
    Search {
        page: CategorySearchPage,
        append: bool,
        /// The request this answer belongs to; a newer search makes it stale.
        seq: u64,
    },
    /// A search request failed (`seq` lets a late failure be ignored too).
    SearchFailed {
        seq: u64,
        message: String,
    },
    Album {
        seq: u64,
        detail: Box<AlbumDetail>,
    },
    Playlist {
        seq: u64,
        detail: Box<PlaylistDetail>,
    },
    /// One ranking board's songs (`rank_songs`, not `playlist`).
    RankDetail {
        seq: u64,
        name: String,
        subtitle: String,
        tracks: Vec<RemoteTrack>,
    },
    /// An album / playlist / rank detail request failed; ignored when superseded.
    DetailFailed {
        seq: u64,
        message: String,
    },
    Ranks(Vec<RankList>),
    /// The signed-in account's playlists (云歌单).
    UserPlaylists(Vec<PlaylistDetail>),
    /// The signed-in account's 「我喜欢」 playlist for the 我最喜爱 screen.
    LikedPlaylist(Box<PlaylistDetail>),
    /// Loading 「我喜欢」 failed or the account has no such playlist.
    LikedPlaylistFailed(String),
    Account(Box<ProviderAccount>),
    /// An online lyric lookup finished (see [`LyricsResult`]).
    Lyrics(Box<LyricsResult>),
    /// Manual lyric search candidates (M5-03); `seq` drops stale answers.
    LyricSearch {
        seq: u64,
        generation: u64,
        target_track_key: String,
        result: Result<Vec<LyricSearchCandidate>, String>,
    },
    /// Live preview of the highlighted lyric candidate.
    LyricPreview {
        seq: u64,
        generation: u64,
        target_track_key: String,
        result: Result<Option<Lyrics>, String>,
    },
    /// Stream URL re-resolve for stall recovery (M5-07).
    StreamRecovery {
        request_id: u64,
        key: String,
        attempt: u32,
        position_ms: u64,
        result: Result<StreamInfo, String>,
    },
    /// Delivery quality of the stream that just resolved (`stream_label`).
    ///
    /// Keyed by the resolving track so a late answer for a track the user left
    /// cannot relabel the stream that is playing now.
    Quality {
        key: String,
        attempt: u64,
        label: Option<String>,
    },
    /// The provider handed out a trial clip: the track needs a membership.
    Audition {
        key: String,
        attempt: u64,
        secs: u64,
    },
    /// A remote cover was downloaded and cached on disk (or failed).
    Cover {
        key: String,
        url: String,
        result: Result<(Vec<u8>, PathBuf), String>,
    },
    /// Resolving one online track failed before any download started; releases
    /// the pending guard for `(key, attempt)`.
    ResolveFailed {
        key: String,
        attempt: u64,
        message: String,
    },
    /// Artist detail page (hot songs + albums).
    ArtistDetail {
        seq: u64,
        detail: Box<ArtistDetail>,
    },
    /// Popular artist list.
    Artists(Vec<ArtistSummary>),
    /// New/recommended album list.
    Albums(Vec<AlbumSummary>),
    /// Recommended playlists.
    RecommendPlaylists(Vec<PlaylistDetail>),
    /// Recommended songs.
    RecommendSongs(Vec<RemoteTrack>),
    /// Daily recommended songs.
    DailySongs(Vec<RemoteTrack>),
    /// Personal-FM next batch (Ok tracks or an error message).
    FmTracks {
        seq: u64,
        result: Result<Vec<RemoteTrack>, String>,
    },
    /// Cloud-drive song list page (S7-01).
    CloudSongs {
        result: Result<mm_core::SearchPage, String>,
    },
    /// Purchased singles page (S7-02).
    PurchasedSongs {
        result: Result<mm_core::SearchPage, String>,
    },
    /// Purchased albums page (S7-02).
    PurchasedAlbums {
        page: u32,
        result: Result<Vec<mm_core::AlbumSummary>, String>,
    },
    /// Concept free-listen songs page (S7-03).
    FreeListenSongs {
        page: u32,
        result: Result<Vec<RemoteTrack>, String>,
    },
    /// Brush recommendation batch (S7-04).
    BrushTracks {
        seq: u64,
        result: Result<Vec<RemoteTrack>, String>,
    },
    /// A like/unlike request finished for one track.
    LikeResult {
        track_id: String,
        liked: bool,
        result: Result<(), String>,
    },
    /// Comments or floor replies loaded for the comments modal.
    CommentsLoaded {
        seq: u64,
        floor: bool,
        result: Result<mm_core::CommentPage, String>,
    },
    /// MVs associated with a track loaded for the MV modal.
    MvListLoaded {
        seq: u64,
        result: Result<Vec<MvSummary>, String>,
    },
    /// MV metadata detail loaded for the MV modal.
    MvDetailLoaded {
        seq: u64,
        result: Result<MvDetail, String>,
    },
    /// The expired token was exchanged for a fresh one.
    AuthRefreshed(Box<AuthMaterial>),
    /// The refresh failed; the stored token is still installed and usable.
    AuthRefreshFailed(String),
    Error(String),
}

/// Playback context currently feeding the multi-bucket resume tracker (M5-08).
#[derive(Debug, Clone)]
struct ResumePlaybackContext {
    context: ResumeContext,
    display_name: String,
    track_keys: Vec<String>,
}

/// Where a deferred stream seek came from (FIX-05).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeekSource {
    Recovery,
    Bucket,
}

/// Deferred seek consumed once the target stream is loaded (FIX-05).
#[derive(Debug, Clone)]
struct PendingSeek {
    position_ms: u64,
    source: SeekSource,
    key: String,
    attempt: u64,
}

/// Identity of the in-flight stall-recovery refetch request (FIX-01).
#[derive(Debug, Clone)]
struct RecoveryTarget {
    key: String,
    remote_id: String,
    track: Track,
    request_id: u64,
}

/// Asynchronous outcome of spawning the external MV opener (FIX-12).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ExternalOpenResult {
    url: String,
    ok: bool,
    reason: Option<String>,
}

/// Everything the application owns.
pub struct App {
    paths: AppPaths,
    config: Config,
    /// Command-line settings overrides paired with the config.toml value they
    /// replaced, so `save_config` writes the file's own value back unless the
    /// user changed that field during the session.
    cli_overrides: CliOverrides,
    session: SessionState,
    state: AppState,
    keymap: Keymap,
    player: PlayerHandle,
    player_events: CbReceiver<PlayerEvent>,
    library: LibraryHandle,
    lib_events: CbReceiver<LibEvent>,
    login: LoginService,
    provider: Option<Arc<KugouProvider>>,
    provider_events: Receiver<ProviderEvent>,
    provider_tx: Sender<ProviderEvent>,
    cache: Arc<StreamCache>,
    fetch_events: CbReceiver<FetchEvent>,
    fetch_tx: crossbeam_channel::Sender<FetchEvent>,
    ipc: Option<IpcServer>,
    ipc_events: Option<CbReceiver<IpcRequest>>,
    /// `(key, track, attempt)` of the online track being resolved or downloaded.
    pending_remote: Option<(String, Track, u64)>,
    /// Attempt number of the next online resolve. Every fetch event carries the
    /// attempt of the resolve that started it, so a late answer from a download
    /// the user abandoned cannot be mistaken for the new one.
    next_fetch: u64,
    /// Esc restores the ordinary online queue paused after its async resolve.
    pause_on_load: Option<u64>,
    /// Sequence of the latest album/playlist/rank detail request; a slower
    /// answer for an earlier row cannot replace the detail the user picked last.
    detail_seq: u64,
    /// True once the 「我喜欢」 playlist request has been issued for this login.
    likes_requested: bool,
    /// Key of the remote track that currently plays from a growing `.part` file.
    stream_key: Option<String>,
    /// Attempt number of the stream currently playing.
    stream_attempt: Option<u64>,
    /// Progress slot of that download. Dropped when the file is complete, which
    /// is what re-enables seeking.
    stream_progress: Option<Arc<StreamProgress>>,
    remote_now: Option<Track>,
    /// URL of the remote cover currently downloading, so replaying the track
    /// before it finishes does not start a second request.
    cover_pending: Option<String>,
    search_page: u32,
    search_query: String,
    /// Generation of the latest online search request, so a slower answer to
    /// an older query cannot overwrite the results the user asked for last.
    search_seq: u64,
    /// Category of the latest online search request (pages reuse it).
    search_category: SearchCategory,
    /// Lazily loaded online lists already requested once for this session.
    online_lazy: HashSet<String>,
    /// Artist detail to push onto the detail stack once an album opens.
    detail_back: Option<OnlineDetail>,
    /// Sequence of the latest comments / floor-replies request.
    comment_seq: u64,
    /// Sequence of the latest MV list/detail request.
    mv_seq: u64,
    /// Personal-FM session (independent playback source).
    fm: FmState,
    brush: FmState,
    brush_played_today: u32,
    /// Reject batches from before a recommendation restart or source change.
    recommendation_seq: u64,
    /// Ordinary online playback queue (never touched by FM).
    remote_queue: Vec<RemoteTrack>,
    /// Cursor inside `remote_queue`.
    remote_queue_index: usize,
    /// Length of the trial clip the provider announced for the current track.
    ///
    /// Known from the resolve response, so the limit can be shown before playback
    /// starts; `trial_warned` covers the cuts detected from the decoded duration.
    audition_secs: Option<u64>,
    /// True once a shorter-than-advertised remote rendition was announced.
    trial_warned: bool,
    eq: EqSettings,
    initial_paths: Vec<PathBuf>,
    scan_started: Option<u64>,
    presets: mm_dsp::PresetStore,
    /// Online lyric lookups already resolved, keyed by [`track_lyric_key`]:
    /// loaded flag plus the detail or error that was reported.
    ///
    /// A negative entry stops the pipeline from asking again for the same
    /// track; `r` on the lyrics screen (`force`) bypasses it.
    lyrics_attempted: HashMap<String, (bool, String)>,
    /// Key + generation of the lookup currently in flight; a result for any
    /// other key/seq is late news about a track the user already left.
    lyrics_pending: Option<PendingLyrics>,
    /// Monotonic generation for automatic/manual lyric lookups (FIX-10).
    lyrics_request_seq: u64,
    /// Online documents resolved for tracks, keyed by [`track_lyric_key`].
    ///
    /// A loop or a replay re-emits the same `Track`; [`AppState::apply_event`]
    /// clears the pane on that event and [`App::lyrics_attempted`] stops the
    /// lookup that produced the document from running again, so without this
    /// the lyrics vanished for every loop. Bounded to [`LYRICS_DOCUMENT_CAP`].
    lyrics_documents: HashMap<String, (Lyrics, mm_ui::LyricsStatus)>,
    /// Insertion order of [`App::lyrics_documents`], for the cap above.
    lyrics_document_order: VecDeque<String>,
    /// Untouched document of the track on screen (as parsed, before script
    /// conversion and offset). `AppState::lyrics` is a view derived from it, so
    /// changing 歌词字形 or 歌词偏移 can re-derive the text instead of converting
    /// an already-converted document in place (which lost the original).
    lyrics_source: Option<Lyrics>,
    /// Per-track lyric offset loaded from / persisted to the library kv store (M5-04).
    lyrics_track_offset_ms: i32,
    /// Sequence of the latest manual lyric-search request (M5-03).
    lyrics_search_seq: u64,
    /// Sequence of the latest lyric preview request.
    lyrics_preview_seq: u64,
    /// Streaming stall / refetch recovery state machine (M5-07).
    stream_recovery: StreamRecovery,
    /// True while a recovery refetch resolve thread is in flight.
    recovery_inflight: bool,
    /// Target captured when the refetch was issued (FIX-01).
    recovery_target: Option<RecoveryTarget>,
    /// Monotonic request id for recovery refetch requests.
    recovery_request_seq: u64,
    /// Wall-clock deadline for the in-flight recovery request (FIX-03).
    recovery_deadline_ms: Option<u64>,
    /// Whether playback was `Playing` on the previous recovery tick (FIX-03).
    last_recovery_playing: bool,
    /// Unified deferred seek consumed when the stream is ready/loaded (FIX-05).
    pending_stream_seek: Option<PendingSeek>,
    /// Wire id of the online track being resolved/played (for refetch).
    current_remote_id: Option<String>,
    /// Monotonic request id of the latest external DSP load/unload command (FIX-08).
    dsp_request_id: u64,
    /// Path expected to load while waiting for `ExternalDspLoaded`/`ExternalDspFailed`.
    dsp_pending: Option<PathBuf>,
    /// Path of the currently active external provider (for runtime failure checks).
    dsp_active_path: Option<PathBuf>,
    /// Multi-bucket resume tracker (M5-08).
    resume_tracker: ResumeTracker,
    resume_context: Option<ResumePlaybackContext>,
    resume_last_saved: (String, u64),
    /// Resume context of the online detail currently shown (album/playlist/artist).
    detail_resume_context: Option<(ResumeContext, String)>,
    /// Resume context of the page currently open (online detail or local playlist).
    resume_ui_context: Option<ResumeContext>,
    /// Wall-clock instant ([`now_ms`]) at which the toast on screen dies, see
    /// [`adopt_toast`]. `None` when no toast is showing.
    toast_deadline_ms: Option<u64>,
    /// Results from external-opener monitor threads (FIX-12).
    external_open_rx: CbReceiver<ExternalOpenResult>,
    external_open_tx: crossbeam_channel::Sender<ExternalOpenResult>,
    /// Stop flag shared with opener monitor threads; set on app shutdown.
    opener_stop: Arc<AtomicBool>,
    /// Whether the one-time unsupported-format hint has been shown this session.
    unsupported_hint_shown: bool,
    quit: bool,
    /// v0.6 integrations state (media sessions, listening ledger, cast, imports, updates).
    v060: v060_ext::V060State,
}

impl App {
    /// Build every subsystem. The terminal must already be in raw mode and the
    /// picker created, because both need the real terminal.
    pub fn new(
        cli: &Cli,
        state: AppState,
        paths: AppPaths,
        config: Config,
        on_disk: &Config,
        eq: EqSettings,
    ) -> anyhow::Result<Self> {
        let cli_overrides = CliOverrides::from_cli(cli, on_disk);
        let mut state = state;
        let presets = mm_dsp::PresetStore::open(&paths);
        state.eq.custom_presets = presets
            .presets()
            .iter()
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect();
        let session = session_for_start(&paths, cli);
        // Restore each tool window's last geometry; which windows were open is
        // deliberately not restored.
        for (key, layout) in &session.windows {
            if let Some(screen) = mm_ui::Screen::from_key(key)
                && screen.is_tool()
            {
                state.save_window_rect(
                    screen,
                    ratatui::layout::Rect::new(layout.x, layout.y, layout.width, layout.height),
                );
            }
        }
        let (library, lib_events) = LibraryWorker::spawn(&paths, config.library.clone())
            .context("cannot start the library worker")?;
        let (player, player_events) = mm_audio::spawn_with_chain(
            paths.clone(),
            config.audio.clone(),
            eq.clone(),
            Box::new(DspAdapter::new(48_000)),
        );
        let cache = Arc::new(StreamCache::with_provider(&paths, &config.provider));
        let (fetch_tx, fetch_events) = crossbeam_channel::unbounded();
        let (external_open_tx, external_open_rx) = crossbeam_channel::unbounded();
        let (provider_tx, provider_events) = mpsc::channel();
        let device = DeviceIdentity::load_or_create(&paths).unwrap_or_else(|err| {
            tracing::warn!("cannot load device.json: {err}");
            DeviceIdentity::generate()
        });
        let login = LoginService::new(config.provider.clone(), device);
        // Load the stored account first so the provider is built with it:
        // re-enabling online music later rebuilds the provider from
        // `state.account.account` and must keep the session.
        let stored_auth = match mm_core::AccountStore::load(&paths) {
            Ok(store) => {
                state.account.saved_accounts = crate::view_map::saved_account_summaries(
                    &store.infos(),
                    store.current_userid(),
                );
                let auth = store.current_auth();
                if let Some(material) = &auth {
                    state.set_auth_material(material.clone());
                }
                auth
            }
            Err(err) => {
                tracing::warn!("cannot read accounts.json: {err}");
                None
            }
        };
        let provider = build_provider(&config.provider, stored_auth);
        // An expired token is exchanged in the background: the network round trip
        // must not delay the first frame, and a failure keeps the stored one.
        if let Some(provider) = provider.clone() {
            spawn_token_refresh(provider, provider_tx.clone());
        }
        let (ipc, ipc_events) = match IpcServer::start(&paths) {
            Ok((server, rx)) => (Some(server), Some(rx)),
            Err(err) => {
                tracing::warn!("single-instance server unavailable: {err}");
                (None, None)
            }
        };
        let keymap = Keymap::from_config(&config.keys);
        Ok(Self {
            paths,
            cli_overrides,
            config,
            session,
            state,
            keymap,
            player,
            player_events,
            library,
            lib_events,
            login,
            provider,
            provider_events,
            provider_tx,
            cache,
            fetch_events,
            fetch_tx,
            ipc,
            ipc_events,
            pending_remote: None,
            next_fetch: 0,
            pause_on_load: None,
            detail_seq: 0,
            likes_requested: false,
            stream_key: None,
            stream_attempt: None,
            stream_progress: None,
            remote_now: None,
            cover_pending: None,
            search_page: 1,
            search_query: String::new(),
            search_seq: 0,
            search_category: SearchCategory::All,
            online_lazy: HashSet::new(),
            detail_back: None,
            comment_seq: 0,
            mv_seq: 0,
            fm: FmState::default(),
            brush: FmState::default(),
            brush_played_today: 0,
            recommendation_seq: 0,
            remote_queue: Vec::new(),
            remote_queue_index: 0,
            audition_secs: None,
            trial_warned: false,
            eq,
            quit: false,
            lyrics_attempted: HashMap::new(),
            lyrics_pending: None,
            lyrics_request_seq: 0,
            lyrics_documents: HashMap::new(),
            lyrics_document_order: VecDeque::new(),
            lyrics_source: None,
            lyrics_track_offset_ms: 0,
            lyrics_search_seq: 0,
            lyrics_preview_seq: 0,
            stream_recovery: StreamRecovery::new(RecoveryConfig::default()),
            recovery_inflight: false,
            recovery_target: None,
            recovery_request_seq: 0,
            recovery_deadline_ms: None,
            last_recovery_playing: false,
            pending_stream_seek: None,
            current_remote_id: None,
            dsp_request_id: 0,
            dsp_pending: None,
            dsp_active_path: None,
            resume_tracker: ResumeTracker::default(),
            resume_context: None,
            resume_last_saved: (String::new(), 0),
            detail_resume_context: None,
            resume_ui_context: None,
            toast_deadline_ms: None,
            external_open_rx,
            external_open_tx,
            opener_stop: Arc::new(AtomicBool::new(false)),
            unsupported_hint_shown: false,
            initial_paths: cli.paths.clone(),
            v060: v060_ext::V060State::default(),
            scan_started: None,
            presets,
        })
    }

    /// The main loop: draw, poll input, drain channels, tick.
    pub fn run(
        mut self,
        terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    ) -> anyhow::Result<()> {
        self.restore_session();
        self.start_v060_services();
        while !self.quit && !self.state.should_quit {
            // Re-read the tick interval every frame so 刷新间隔 in Settings
            // takes effect immediately instead of on the next launch.
            let tick = Duration::from_millis(self.state.tick_ms().max(16));
            terminal.draw(|frame| mm_ui::render(frame, &mut self.state))?;
            if event::poll(tick)? {
                match event::read()? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        self.debug_key(key);
                        let actions = mm_ui::handle_key(&mut self.state, key, &self.keymap);
                        for action in actions {
                            self.dispatch(action);
                        }
                    }
                    Event::Mouse(mouse) => {
                        let actions = mm_ui::handle_mouse(&mut self.state, mouse);
                        for action in actions {
                            self.dispatch(action);
                        }
                    }
                    Event::Paste(text) => {
                        let actions = mm_ui::handle_paste(&mut self.state, &text);
                        for action in actions {
                            self.dispatch(action);
                        }
                    }
                    Event::Resize(_, _) => {}
                    _ => {}
                }
            }
            self.pump();
            self.tick_stream_recovery();
            self.tick_resume_tracker();
            self.state.tick();
            self.expire_toast();
        }
        self.shutdown();
        Ok(())
    }

    /// When MOREMUSIC_DEBUG_KEYS names a file, append every key event for troubleshooting.
    fn debug_key(&self, key: crossterm::event::KeyEvent) {
        let Some(path) = std::env::var_os("MOREMUSIC_DEBUG_KEYS") else {
            return;
        };
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{key:?}");
        }
    }

    fn restore_session(&mut self) {
        let tracks = self.library.tracks(self.query()).unwrap_or_default();
        self.state.set_tracks(tracks);
        if let Ok(playlists) = self.library.playlists() {
            self.state.library.playlists = playlists;
        }
        self.refresh_collections();
        if let Some(provider) = self.provider.as_ref() {
            let name = provider_display_name(provider.as_ref());
            self.state.provider_name = name;
        }
        self.player.set_volume(self.config.audio.volume);
        self.player.set_speed(self.config.playback.speed);
        self.sync_playback_mode();
        self.player
            .set_stop_after_current(self.config.playback.sleep_stop_after_current);
        self.player
            .set_stop_after_queue(self.config.playback.stop_after_queue);
        self.player.apply_eq(self.eq.clone());
        self.player
            .set_normalization(self.config.audio.normalization_gain);
        self.stream_recovery = StreamRecovery::new(self.recovery_config());
        self.apply_spatial_to_player();
        let _ = self.apply_external_dsp();
        self.prune_resume_buckets();
        if self.config.library.watch
            && !self.config.library.roots.is_empty()
            && let Err(err) = self.library.start_watch(self.config.library.roots.clone())
        {
            self.toast(format!("目录监视未启动：{err}"));
        }
        self.state.set_now_track(None);
        let cli_paths = !self.initial_paths.is_empty();
        if cli_paths {
            let paths = std::mem::take(&mut self.initial_paths);
            self.enqueue_paths(paths, true);
        }
        if self.config.playback.sleep_timer_min > 0 {
            self.state
                .set_sleep_timer(Some(self.config.playback.sleep_timer_min));
        }
        self.state.now.volume = self.config.audio.volume;
        self.state.now.speed = self.config.playback.speed;
        // Explicit CLI paths win over the saved queue.
        self.resume_session(!cli_paths);
        // Start the long scan only after the synchronous startup reads have
        // been answered: the library actor runs a scan inline and would
        // otherwise time out `start_watch` and the session restore queries.
        if self.config.library.scan_on_start && !self.config.library.roots.is_empty() {
            self.library.scan(self.config.library.roots.clone());
        }
    }

    /// Populate a screen restored at start-up with the data its loader fetches.
    ///
    /// `AppState::navigate` only switches the screen; Online and Search get
    /// their lists from provider / database loaders that normally run in
    /// `on_navigate` when the user navigates there. Without this a session
    /// saved on 探索发现 opened with empty panes and a restored 搜索 showed
    /// nothing until the user left and came back.
    fn load_screen_data(&mut self, screen: mm_ui::Screen) {
        match screen {
            mm_ui::Screen::Favorites => self.ensure_liked_playlist(),
            mm_ui::Screen::Online => self.sync_online_lists(),
            mm_ui::Screen::Search if self.state.search.tab == SearchTab::Local => {
                let query = self.state.search.query.clone();
                self.search_local(&query);
            }
            _ => {}
        }
    }

    /// Reapply the session read at start-up (`--no-restore` leaves it empty).
    ///
    /// `playback.resumeOnStart` restores the queue, `playback.rememberPosition`
    /// restores the play head inside the current track and `ui.restoreScreen`
    /// restores the last screen. Restoring never starts playback: the queue is
    /// handed to the player and paused immediately, like every other player that
    /// remembers where you stopped.
    fn resume_session(&mut self, restore_queue: bool) {
        let plan = restore_plan(&self.session, &self.config);
        if let Some(volume) = plan.volume {
            self.player.set_volume(volume);
            self.state.now.volume = volume;
        }
        if let Some(screen) = plan.screen {
            self.state.navigate(screen);
            self.load_screen_data(screen);
        }
        if !restore_queue || plan.queue.is_empty() {
            return;
        }
        let by_id: std::collections::HashMap<i64, Track> = self
            .library
            .tracks(TrackQuery::new())
            .unwrap_or_default()
            .into_iter()
            .map(|track| (track.id.0, track))
            .collect();
        let (tracks, index, position_ms) = verified_queue(&self.session, &by_id, plan.position_ms);
        let missing = plan.queue.len().saturating_sub(tracks.len());
        if tracks.is_empty() {
            self.toast("上次队列的曲目身份无法确认，已跳过恢复");
            return;
        }
        self.state.set_queue(tracks.clone());
        self.state.queue_selection = index;
        self.player
            .play_queue_with_seek(tracks.clone(), index, position_ms);
        self.player.pause();
        self.state.set_now_track(tracks.get(index).cloned());
        self.state.now.position_ms = position_ms;
        let note = if missing > 0 {
            format!(
                "已恢复上次队列（{} 首，{} 首已不在库中）",
                tracks.len(),
                missing
            )
        } else {
            format!("已恢复上次队列（{} 首，已暂停）", tracks.len())
        };
        self.toast(note);
    }

    fn query(&self) -> TrackQuery {
        TrackQuery::new().sort(self.config.ui.sort)
    }

    /// Drain every channel that may have produced work since the last frame.
    fn pump(&mut self) {
        while let Ok(event) = self.player_events.try_recv() {
            self.on_player_event(event);
        }
        while let Ok(event) = self.lib_events.try_recv() {
            self.on_library_event(event);
        }
        while let Ok(event) = self.provider_events.try_recv() {
            self.on_provider_event(event);
        }
        while let Ok(event) = self.fetch_events.try_recv() {
            self.on_fetch_event(event);
        }
        while let Ok(result) = self.external_open_rx.try_recv() {
            self.on_external_open_result(result);
        }
        let mut requests = Vec::new();
        if let Some(rx) = &self.ipc_events {
            while let Ok(request) = rx.try_recv() {
                requests.push(request);
            }
        }
        for request in requests {
            self.on_ipc(request);
        }
        let events: Vec<LoginEvent> =
            std::iter::from_fn(|| self.login.receiver().try_recv().ok()).collect();
        for event in events {
            self.on_login_event(event);
        }
        self.ensure_liked_playlist();
        self.sync_online_lists();
        self.enforce_sleep_timer();
        self.tick_v060();
    }

    /// Arm or clear the sleep timer, mirroring it into the config file.
    fn set_sleep_timer(&mut self, minutes: Option<u32>) {
        self.state.set_sleep_timer(minutes);
        self.config.playback.sleep_timer_min = minutes.unwrap_or(0);
        self.toast(match minutes {
            Some(0) | None => "睡眠定时已取消".to_string(),
            Some(minutes) => format!("睡眠定时：{minutes} 分钟后暂停"),
        });
        self.save_config();
    }

    /// Pause once the armed sleep timer elapses.
    fn enforce_sleep_timer(&mut self) {
        let Some(deadline) = self.state.sleep_deadline_ms else {
            return;
        };
        if now_ms() < deadline {
            return;
        }
        self.state.clear_sleep_timer();
        self.config.playback.sleep_timer_min = 0;
        if self.state.is_playing() {
            self.player.pause();
        }
        self.toast("睡眠定时已到，已暂停播放");
        self.save_config();
    }

    /// Show a transient message, sized in wall-clock time rather than ticks.
    fn toast(&mut self, message: impl Into<String>) {
        self.state.set_toast(message);
    }

    /// Retire the toast once its wall-clock deadline has passed, or adopt one
    /// that `mm_ui` set on the tick budget ([`adopt_toast`]).
    fn expire_toast(&mut self) {
        adopt_toast(&mut self.state.toast, &mut self.toast_deadline_ms, now_ms());
    }

    /// Show `message`, with a subsystem note (a watcher failure) appended.
    fn toast_with_note(&mut self, message: &str, note: Option<String>) {
        match note {
            Some(note) => self.toast(format!("{message}（{note}）")),
            None => self.toast(message),
        }
    }

    fn save_custom_preset(&mut self, name: &str) {
        let gains = self.state.eq.settings.gains;
        let qs = self.state.eq.settings.q_values;
        let effects = self.state.eq.settings.effects.clone();
        match self.presets.create(name, gains, qs, effects) {
            Ok(preset) => {
                self.refresh_custom_presets();
                self.toast(format!("已保存自定义预设：{}", preset.name));
            }
            Err(err) => self.toast(format!("保存预设失败：{err}")),
        }
    }

    fn apply_custom_preset(&mut self, id: &str) {
        let mut settings = self.state.eq.settings.clone();
        let preset_name = self.presets.get(id).map(|preset| preset.name.clone());
        match self.presets.apply(id, &mut settings) {
            Ok(()) => {
                // `settings.preset` is now the stable custom_<id>; show the
                // user-facing display name in the toast.
                let name = preset_name.unwrap_or_else(|| settings.preset.clone());
                self.player.apply_eq(settings.clone());
                self.state.eq.settings = settings.clone();
                self.eq = settings;
                self.persist_eq();
                self.toast(format!("已套用预设：{name}"));
            }
            Err(err) => self.toast(format!("套用预设失败：{err}")),
        }
    }

    fn delete_custom_preset(&mut self, id: &str) {
        match self.presets.delete(id) {
            Ok(preset) => {
                self.refresh_custom_presets();
                self.toast(format!("已删除预设：{}", preset.name));
            }
            Err(err) => self.toast(format!("删除预设失败：{err}")),
        }
    }

    fn rename_custom_preset(&mut self, name: &str) {
        let Some(id) = self.state.eq.current_custom_id().map(str::to_string) else {
            self.toast("没有选中的自定义预设");
            return;
        };
        match self.presets.rename(&id, name) {
            Ok(()) => {
                self.refresh_custom_presets();
                self.toast(format!("预设已重命名为：{name}"));
            }
            Err(err) => self.toast(format!("重命名失败：{err}")),
        }
    }

    fn on_player_event(&mut self, event: PlayerEvent) {
        // The player and downloader use independent channels. A transport
        // event belongs to the load that emitted it, even after .part is renamed.
        let event = match event {
            PlayerEvent::Remote { attempt, event } => {
                if attempt != self.next_fetch || self.remote_now.is_none() {
                    return;
                }
                *event
            }
            PlayerEvent::Track(_) | PlayerEvent::Eof if self.remote_control_active() => return,
            other => other,
        };
        // FIX-08/FIX-09: DSP chain notifications are correlated with the latest
        // request id; stale events from an earlier toggle/provider switch must
        // never write `enabled` back to true or overwrite the current status.
        match &event {
            PlayerEvent::ExternalDspLoaded {
                path,
                request_id,
                name,
                version,
                ..
            } => {
                let matched = *request_id == self.dsp_request_id
                    && self.dsp_pending.as_deref() == Some(path.as_path());
                if !matched {
                    tracing::info!(
                        request_id,
                        expected = self.dsp_request_id,
                        path = %path.display(),
                        "ignoring stale ExternalDspLoaded"
                    );
                    return;
                }
                self.dsp_pending = None;
                self.dsp_active_path = Some(path.clone());
                self.config.dsp.enabled = true;
                self.state.config.dsp.enabled = true;
                self.save_config();
                self.state.refresh_settings_rows();
                self.toast(format!("外部 DSP 已启用（替代主链）：{name} {version}"));
                self.state.apply_event(event);
                return;
            }
            PlayerEvent::ExternalDspFailed {
                path,
                request_id,
                reason,
            } => {
                let pending_match = self.dsp_pending.as_deref() == Some(path.as_path());
                let active_match = self.dsp_active_path.as_deref() == Some(path.as_path());
                let matched = *request_id == self.dsp_request_id && (pending_match || active_match);
                if !matched {
                    tracing::info!(
                        request_id,
                        expected = self.dsp_request_id,
                        path = %path.display(),
                        "ignoring stale ExternalDspFailed"
                    );
                    return;
                }
                self.dsp_pending = None;
                self.dsp_active_path = None;
                self.config.dsp.enabled = false;
                self.state.config.dsp.enabled = false;
                self.save_config();
                self.state.refresh_settings_rows();
                self.toast(format!("外部 DSP 已禁用：{reason}"));
                self.state.apply_event(event);
                return;
            }
            PlayerEvent::SpatialFailed { reason } => {
                self.config.spatial.enabled = false;
                self.state.config.spatial.enabled = false;
                self.save_config();
                self.state.refresh_settings_rows();
                self.toast(format!("空间音效已停用：{reason}"));
                self.state.apply_event(event);
                return;
            }
            _ => {}
        }
        // The player publishes the EQ it is actually running: a reference match
        // (or a preset applied inside the chain) has to land back in the app and
        // in eq.json, otherwise `--export-eq` would write the pre-match curve.
        if let PlayerEvent::Eq(settings) = &event {
            let settings = (**settings).clone();
            self.eq = settings.clone();
            self.state.eq.settings = settings;
            self.persist_eq();
        }
        if let PlayerEvent::Track(Some(track)) = &event {
            if let Some(remote) = self.remote_now.clone() {
                // The load already set the display and any deferred seek. Keep
                // its authoritative path and progress when startup arrives late.
                self.state.now.track = Some(remote.clone());
                self.state.cover = None;
                self.after_track_change(&remote);
                self.begin_resume_tracking(&remote);
                return;
            }
            // Non-remote (or superseded) track became active: clear stale online
            // stream/recovery identifiers so they cannot trigger refetching the
            // previous online track later.
            self.remote_now = None;
            self.current_remote_id = None;
            self.stream_key = None;
            self.stream_attempt = None;
            self.stream_progress = None;
            self.recovery_inflight = false;
            self.recovery_target = None;
            self.recovery_deadline_ms = None;
            self.stream_recovery = StreamRecovery::new(self.recovery_config());
            let track = track.clone();
            // `apply_event` starts a new track from scratch — it clears the
            // lyric pane and the cover — so it has to run *before* the lyrics
            // are loaded. Folding it afterwards wiped every local document the
            // instant it was read, leaving the pane on "暂无歌词".
            self.state
                .apply_event(PlayerEvent::Track(Some(track.clone())));
            self.after_track_change(&track);
            self.begin_resume_tracking(&track);
            return;
        }
        if let PlayerEvent::StreamStalled {
            position_ms,
            duration_ms,
        } = event
        {
            self.state.apply_event(PlayerEvent::StreamStalled {
                position_ms,
                duration_ms,
            });
            self.on_stream_stalled(position_ms);
            return;
        }
        if let PlayerEvent::Position {
            position_ms,
            duration_ms,
        } = event
        {
            if let Some(remote) = self.remote_now.clone()
                && self.audition_secs.is_none()
                && !self.trial_warned
                && duration_ms > 0
                && remote.duration_ms > duration_ms + 5_000
            {
                self.trial_warned = true;
                self.toast(format!(
                    "试听片段（{} 秒）· 完整版需要会员",
                    duration_ms / 1000
                ));
            }
            self.state.apply_event(PlayerEvent::Position {
                position_ms,
                duration_ms,
            });
            // Playback position is the only clock the lyric cursor follows, so
            // this is the one place it can be advanced from.
            self.follow_lyrics();
            return;
        }
        if let PlayerEvent::Eof = event {
            self.state.apply_event(PlayerEvent::Eof);
            if self.config.playback.sleep_stop_after_current {
                // One-shot "stop after current track": the player already
                // ended the queue on the current track instead of advancing.
                self.config.playback.sleep_stop_after_current = false;
                self.state.config.playback.sleep_stop_after_current = false;
                self.player.set_stop_after_current(false);
                self.toast("已在曲末停止");
                self.save_config();
                self.state.refresh_settings_rows();
                return;
            }
            if self.fm.is_active() {
                self.advance_fm();
                return;
            }
            if self.brush.is_active() {
                self.advance_brush();
                return;
            }
            if self.remote_control_active() {
                self.remote_advance_on_eof();
            }
            return;
        }
        // While FM is active the player queue holds only the current FM track;
        // keep the ordinary queue visible in AppState so exiting/jumping restores it.
        if matches!(event, PlayerEvent::Queue(_))
            && (self.fm.is_active() || self.brush.is_active() || self.remote_control_active())
        {
            return;
        }
        self.state.apply_event(event);
    }

    /// Resolve a track's lyric source, preferring the library's embedded-lyrics
    /// cache when `library.indexEmbeddedLyrics` is on.
    ///
    /// * cache row with text → use it without touching the audio file;
    /// * cache row with empty text → indexed and has no embedded tag, skip the file;
    /// * no cache row yet (flag just switched on / track not reindexed) → read the
    ///   tag on demand and store the result so the next lookup hits the cache;
    /// * flag off → behave exactly like v0.2.x (read embedded tags on demand).
    ///
    /// The sidecar-vs-embedded preference matrix still lives in
    /// [`mm_lyrics::choose_source`].
    fn local_lyric_source(&self, track: &Track) -> Option<mm_lyrics::LyricSource> {
        let settings = &self.config.lyrics;
        let embedded = if track.source == mm_core::SourceKind::Local {
            let read_file = || track.playback_path().and_then(mm_lyrics::embedded_lyrics);
            if self.config.library.index_embedded_lyrics && track.id.is_persisted() {
                match self.library.cached_embedded_lyrics(track.id) {
                    Ok(Some(text)) => (!text.trim().is_empty()).then_some(text),
                    Ok(None) => {
                        let text = read_file();
                        let stored = text.clone().unwrap_or_default();
                        if let Err(err) = self.library.cache_embedded_lyrics(track.id, stored) {
                            tracing::warn!(error = %err, "cannot cache embedded lyrics");
                        }
                        text
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "cannot read embedded lyrics cache");
                        read_file()
                    }
                }
            } else {
                read_file()
            }
        } else {
            None
        };
        let sidecar = mm_lyrics::sidecar_source(track, settings);
        mm_lyrics::choose_source(
            embedded.map(mm_lyrics::LyricSource::Embedded),
            sidecar,
            settings,
        )
    }

    /// Fill the lyrics pane for a track that just started, first or again.
    ///
    /// The pane is cleared by the `Track` event before this runs, so this is
    /// also the point where a loop gets its document back: a repeat (single
    /// track, list wrap, gapless restart) re-emits the same entry, and the
    /// lookup that already resolved it will not run a second time.
    fn after_track_change(&mut self, track: &Track) {
        let key = track_lyric_key(track);
        // FIX-10: a new track closes the lyric-search modal and invalidates any
        // in-flight candidate/preview answer for the previous track.
        self.state.lyrics_search = None;
        self.lyrics_search_seq = self.lyrics_search_seq.wrapping_add(1);
        self.lyrics_preview_seq = self.lyrics_preview_seq.wrapping_add(1);
        // The new track's document (if any) replaces the old one; a track with
        // no lyrics must not let a later settings change resurrect the old ones.
        self.lyrics_source = None;
        // M5-04/M5-03: load per-track offset and remembered manual lyric choice.
        let pref_key = lyric_pref_key(track);
        self.lyrics_track_offset_ms = self
            .library
            .get_track_lyric_offset(&pref_key)
            .ok()
            .flatten()
            .unwrap_or(0);
        self.state.lyrics_track_offset_ms = self.lyrics_track_offset_ms;
        self.state.lyrics_has_saved_choice = self
            .library
            .get_lyric_choice(&pref_key)
            .ok()
            .flatten()
            .is_some();
        if track.source == mm_core::SourceKind::Local {
            // Local files have no delivery quality: clear the label a previous
            // online track left in the status bar.
            self.state.set_stream_quality(None);
            // Parse without applying settings: the untouched document is kept in
            // `lyrics_source` so script/offset changes re-derive a fresh view.
            let local = self.local_lyric_source(track).map(|source| source.parse());
            let remembered = self.lyrics_documents.get(&key).cloned();
            let (raw, status) = lyric_state_for_track(local, remembered);
            let timed = matches!(status, mm_ui::LyricsStatus::Loaded { .. });
            if !raw.is_empty() {
                self.lyrics_source = Some(raw.clone());
            }
            let lyrics = lyric_view(raw, &self.config.lyrics, self.lyrics_track_offset_ms);
            self.state.set_lyrics(lyrics);
            self.state.set_lyrics_status(status);
            if timed {
                // An in-flight lookup for some other track is stale now. A
                // lookup for this very key (`r`) is still wanted and kept.
                if self
                    .lyrics_pending
                    .as_ref()
                    .is_some_and(|pending| pending.key != key)
                {
                    self.lyrics_pending = None;
                }
            }
            if let Some(cover) = &track.cover
                && let Ok(bytes) = std::fs::read(cover)
            {
                self.state.set_cover_bytes(&bytes);
            }
            if track.id.is_persisted() {
                let _ = self.library.record_play(track.id);
                // Reflect the play on the home shelf immediately instead of
                // waiting for the next library reload.
                self.state.note_played(track);
            }
        } else if let Some((raw, status)) = self.lyrics_documents.get(&key).cloned() {
            // Online track: no local file to read, so the remembered document
            // is the only way back to the words after a loop.
            self.lyrics_source = Some(raw.clone());
            let lyrics = lyric_view(raw, &self.config.lyrics, self.lyrics_track_offset_ms);
            self.state.set_lyrics(lyrics);
            self.state.set_lyrics_status(status);
            // An in-flight answer for a different track must not replace this
            // document when it lands; the one for this key (`r`) is kept.
            if self
                .lyrics_pending
                .as_ref()
                .is_some_and(|pending| pending.key != key)
            {
                self.lyrics_pending = None;
            }
        }
        if track.source == mm_core::SourceKind::Remote {
            self.load_remote_cover(track);
        }
        self.maybe_fetch_online_lyrics(track, false);
        self.persist_session();
    }

    /// Show the art of an online track: read a cached copy when there is one,
    /// otherwise download it in the background and report back as
    /// [`ProviderEvent::Cover`].
    fn load_remote_cover(&mut self, track: &Track) {
        if let Some(cover) = track.cover.as_ref()
            && let Ok(bytes) = std::fs::read(cover)
            && self.state.set_cover_bytes(&bytes)
        {
            return;
        }
        let Some(url) = track
            .cover_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_string)
        else {
            return;
        };
        let covers_dir = self.paths.covers_dir();
        let cached = online_cover_cache_path(&covers_dir, &url);
        if let Ok(bytes) = std::fs::read(&cached) {
            if self.state.set_cover_bytes(&bytes) {
                if let Some(now) = self.state.now.track.as_mut() {
                    now.cover = Some(cached.clone());
                }
                if let Some(remote) = self.remote_now.as_mut() {
                    remote.cover = Some(cached);
                }
                return;
            }
            // Corrupt cache entry: drop it and fetch the image again.
            let _ = std::fs::remove_file(&cached);
        }
        let Some(provider) = self.provider.clone() else {
            return;
        };
        if self.cover_pending.as_deref() == Some(url.as_str()) {
            return;
        }
        self.cover_pending = Some(url.clone());
        let tx = self.provider_tx.clone();
        let key = track_lyric_key(track);
        std::thread::spawn(move || {
            let result = download_online_cover(&provider, &url, &covers_dir);
            let _ = tx.send(ProviderEvent::Cover { key, url, result });
        });
    }

    /// Keep the document a lookup just resolved so a repeat can show it again.
    ///
    /// Without this a loop re-emits the track, [`AppState::apply_event`] clears
    /// the pane, and [`App::lyrics_attempted`] refuses the second lookup that
    /// would have refilled it, so the lyrics were gone after the first loop.
    fn remember_lyrics(&mut self, applied: AppliedLyrics) {
        store_lyrics_document(
            &mut self.lyrics_documents,
            &mut self.lyrics_document_order,
            applied,
        );
    }

    /// Move the lyric cursor onto the line that is being sung.
    ///
    /// The lyrics screen highlights `Lyrics::active_index(position)` but scrolls
    /// around `lyrics_selection`, so without this the pane sits at line 0 and the
    /// song runs off the bottom. Only the state moves here — the screen keeps
    /// drawing the cursor wherever this leaves it — and only while the user has
    /// following on: a manual `j`/`k` turns `lyrics_follow` off (`keymap`), and
    /// that must not be undone by the next playback tick.
    fn follow_lyrics(&mut self) {
        if !self.state.lyrics_follow || !shows_lyrics_page(self.state.screen) {
            return;
        }
        let active = self.state.lyrics.active_index(self.state.now.position_ms);
        if let Some(active) = active {
            let last = self.state.lyrics.lines.len().saturating_sub(1);
            self.state.lyrics_selection = active.min(last);
        }
    }

    /// Ask the provider for the lyrics of `track` unless that is pointless.
    ///
    /// `force` (the lyrics screen's `r`) re-asks even for a track whose lookup
    /// already failed, and even when local timed lyrics are showing: the user
    /// pressed the key because the current document is not what they wanted.
    fn maybe_fetch_online_lyrics(&mut self, track: &Track, force: bool) {
        if !self.config.lyrics.fetch_online {
            // A lookup started before the setting was switched off still has a
            // thread in flight; forgetting the key makes its answer a straggler
            // instead of something the handler would accept.
            self.lyrics_pending = None;
            return;
        }
        let Some(provider) = self.provider.clone() else {
            // Same for a provider that disappeared: nothing will answer.
            self.lyrics_pending = None;
            return;
        };
        let key = track_lyric_key(track);
        // M5-03: a manually remembered lyric choice always wins over automatic
        // matching; changing the setting re-derives views but never drops it.
        let pref_key = lyric_pref_key(track);
        let saved_choice = self.library.get_lyric_choice(&pref_key).ok().flatten();
        // `Some(true)` remembers a document, `Some(false)` a failure: only the
        // failure forbids an automatic retry, so a list wrap whose document the
        // cache had to evict can ask again instead of staying blank.
        let attempt = self.lyrics_attempted.get(&key).map(|(found, _)| *found);
        // A `Loaded` pane already holds a document for this track — timed local
        // lyrics or a remembered online one — and that is the answer itself.
        let documented = matches!(self.state.lyrics_status, mm_ui::LyricsStatus::Loaded { .. });
        let pane_online = matches!(
            self.state.lyrics_status,
            mm_ui::LyricsStatus::Loaded {
                origin: mm_ui::LyricOrigin::Online,
                ..
            }
        );
        let wanted = if saved_choice.is_some() {
            // Fetch the chosen version unless the pane already shows an online
            // document (or the user pressed `r` to force a refresh).
            force || !pane_online
        } else {
            online_fetch_wanted(force, documented, attempt)
        };
        if !wanted {
            return;
        }
        if self
            .lyrics_pending
            .as_ref()
            .is_some_and(|pending| pending.key == key)
        {
            // A loop can re-emit the track while its first lookup is still in
            // flight; that answer is already coming, so keep the pane reporting
            // the load instead of starting a duplicate request.
            self.state.set_lyrics_status(mm_ui::LyricsStatus::Loading);
            return;
        }
        self.lyrics_request_seq = self.lyrics_request_seq.wrapping_add(1);
        let seq = self.lyrics_request_seq;
        self.lyrics_pending = Some(PendingLyrics {
            key: key.clone(),
            seq,
        });
        self.state.set_lyrics_status(mm_ui::LyricsStatus::Loading);

        let request = LyricRequest {
            // A remote track's id *is* the encoded `TrackId`, so the rendition
            // hash the provider searches with is right there; a local track
            // only has tags.
            hash: (track.source != mm_core::SourceKind::Local)
                .then_some(track.remote_id.as_deref())
                .flatten()
                .and_then(playback_hash_of),
            title: track.title.clone(),
            artist: track.artist.clone(),
            duration_ms: track.duration_ms,
        };
        // Only a real local file gets a sidecar written next to it: a remote
        // track's `path` is the cache copy, which is not the user's music folder.
        let local_path = (track.source == mm_core::SourceKind::Local)
            .then(|| track.playback_path().map(std::path::Path::to_path_buf))
            .flatten();
        let lyrics_config = self.config.lyrics.clone();
        let tx = self.provider_tx.clone();
        let choice = saved_choice.clone();
        std::thread::spawn(move || {
            let result = if let Some(choice) = choice.as_ref() {
                authed_call(&provider, &tx, || {
                    provider.lyric_by_candidate(&choice.id, &choice.accesskey, &choice.format)
                })
            } else {
                authed_call(&provider, &tx, || provider.lyric_for(&request))
            };
            let outcome = match result {
                Ok(remote) => {
                    match mm_lyrics::parse_online(remote.krc.as_deref(), remote.lrc.as_deref()) {
                        Some(lyrics) => {
                            // Named after the format that actually produced the
                            // document, not the one that was requested. The
                            // document stays untouched here: the UI view is
                            // derived from it under the settings in force when
                            // it arrives, and re-derived when they change.
                            let mut detail = online_detail(&remote, &lyrics.format);
                            if let Some(choice) = choice.as_ref()
                                && remote.matched_title.is_none()
                            {
                                detail = format!(
                                    "手动选择 · {} · {}",
                                    choice.title,
                                    lyrics.format.to_uppercase()
                                );
                            }
                            if lyrics_config.save_online
                                && let Some(path) = local_path.as_deref()
                            {
                                // Never overwrites: `save_alongside` skips files
                                // that already exist.
                                let _ = mm_lyrics::save_alongside(
                                    path,
                                    remote.krc.as_deref(),
                                    remote.lrc.as_deref(),
                                );
                            }
                            LyricsResult {
                                lyrics: Some(lyrics),
                                detail,
                                error: None,
                                key: key.clone(),
                                seq,
                            }
                        }
                        None => LyricsResult {
                            lyrics: None,
                            detail: String::new(),
                            error: Some("歌词内容为空".to_string()),
                            key: key.clone(),
                            seq,
                        },
                    }
                }
                Err(err) => LyricsResult {
                    lyrics: None,
                    detail: String::new(),
                    error: Some(err.to_string()),
                    key: key.clone(),
                    seq,
                },
            };
            let _ = tx.send(ProviderEvent::Lyrics(Box::new(outcome)));
        });
    }

    /// Start a manual lyric search for the open modal (M5-03).
    fn search_lyrics_candidates(&mut self, title: &str, artist: &str) {
        let keyword = match (title.trim(), artist.trim()) {
            ("", "") => {
                if let Some(modal) = self.state.lyrics_search.as_mut() {
                    modal.loading = false;
                    modal.error = Some("请输入歌名或歌手".to_string());
                }
                return;
            }
            (t, "") => t.to_string(),
            ("", a) => a.to_string(),
            (t, a) => format!("{t} {a}"),
        };
        let Some(provider) = self.provider.clone() else {
            if let Some(modal) = self.state.lyrics_search.as_mut() {
                modal.loading = false;
                modal.error = Some("在线音乐未启用".to_string());
            }
            return;
        };
        let duration = self.state.now.duration_ms;
        let target_track_key = self
            .state
            .now
            .track
            .as_ref()
            .map(track_lyric_key)
            .unwrap_or_default();
        let pref_key = self
            .state
            .now
            .track
            .as_ref()
            .map(lyric_pref_key)
            .unwrap_or_default();
        self.lyrics_search_seq = self.lyrics_search_seq.wrapping_add(1);
        self.lyrics_preview_seq = self.lyrics_preview_seq.wrapping_add(1);
        let seq = self.lyrics_search_seq;
        if let Some(modal) = self.state.lyrics_search.as_mut() {
            modal.loading = true;
            modal.error = None;
            modal.candidates.clear();
            modal.selected = 0;
            modal.preview = None;
            modal.preview_error = None;
            modal.target_track_key = target_track_key.clone();
            modal.pref_key = pref_key;
            modal.generation = seq;
        }
        let tx = self.provider_tx.clone();
        let generation = seq;
        let target_track_key_for_thread = target_track_key.clone();
        std::thread::spawn(move || {
            let result = authed_call(&provider, &tx, || {
                provider.search_lyrics(&keyword, duration)
            })
            .map_err(|err| err.to_string());
            let _ = tx.send(ProviderEvent::LyricSearch {
                seq,
                generation,
                target_track_key: target_track_key_for_thread,
                result,
            });
        });
    }

    /// Download a live preview of one lyric candidate (M5-03).
    fn preview_lyric_candidate(&mut self, id: &str, accesskey: &str, format: &str) {
        let Some(provider) = self.provider.clone() else {
            return;
        };
        let Some((generation, target_track_key)) = self
            .state
            .lyrics_search
            .as_ref()
            .map(|modal| (modal.generation, modal.target_track_key.clone()))
        else {
            return;
        };
        self.lyrics_preview_seq = self.lyrics_preview_seq.wrapping_add(1);
        let seq = self.lyrics_preview_seq;
        if let Some(modal) = self.state.lyrics_search.as_mut() {
            modal.preview_loading = true;
            modal.preview_error = None;
        }
        let id = id.to_string();
        let accesskey = accesskey.to_string();
        let format = format.to_string();
        let tx = self.provider_tx.clone();
        std::thread::spawn(move || {
            let result = authed_call(&provider, &tx, || {
                provider.lyric_by_candidate(&id, &accesskey, &format)
            })
            .map_err(|err| err.to_string())
            .and_then(|remote| {
                mm_lyrics::parse_online(remote.krc.as_deref(), remote.lrc.as_deref())
                    .ok_or_else(|| "候选歌词内容为空".to_string())
            });
            let _ = tx.send(ProviderEvent::LyricPreview {
                seq,
                generation,
                target_track_key,
                result: result.map(Some),
            });
        });
    }

    /// Auto-preview the highlighted candidate after search results arrive.
    fn request_selected_lyric_preview(&mut self) {
        let Some(candidate) = self
            .state
            .lyrics_search
            .as_ref()
            .and_then(|modal| modal.current_candidate().cloned())
        else {
            return;
        };
        self.preview_lyric_candidate(&candidate.id, &candidate.accesskey, &candidate.format);
    }

    /// Apply a manually chosen lyric candidate to the current track and persist
    /// the choice by track identity (M5-03).
    #[allow(clippy::too_many_arguments)]
    fn apply_lyric_choice(
        &mut self,
        id: &str,
        accesskey: &str,
        format: &str,
        title: &str,
        artist: &str,
        duration_ms: u64,
        target_track_key: &str,
        pref_key: &str,
        _generation: u64,
    ) {
        let Some(track) = self.state.now.track.clone() else {
            self.toast("当前没有正在播放的曲目");
            return;
        };
        // FIX-10: the choice belongs to the modal's captured track identity; if
        // the current track changed, refuse instead of writing another track's
        // preference.
        if track_lyric_key(&track) != target_track_key || lyric_pref_key(&track) != pref_key {
            self.toast("当前曲目已切换，请重新打开歌词搜索");
            return;
        }
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        let pref_key = pref_key.to_string();
        // Any in-flight candidate/preview request belongs to the closed modal.
        self.state.lyrics_search = None;
        self.lyrics_search_seq = self.lyrics_search_seq.wrapping_add(1);
        self.lyrics_preview_seq = self.lyrics_preview_seq.wrapping_add(1);
        let record = LyricChoiceRecord {
            id: id.to_string(),
            accesskey: accesskey.to_string(),
            format: format.to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            duration_ms,
            chosen_at: (now_ms() / 1_000) as i64,
        };
        if let Err(err) = self.library.set_lyric_choice(&pref_key, &record) {
            self.toast(format!("保存歌词版本选择失败：{err}"));
            return;
        }
        self.state.lyrics_has_saved_choice = true;
        let key = track_lyric_key(&track);
        self.lyrics_request_seq = self.lyrics_request_seq.wrapping_add(1);
        let seq = self.lyrics_request_seq;
        self.lyrics_pending = Some(PendingLyrics {
            key: key.clone(),
            seq,
        });
        self.state.set_lyrics_status(mm_ui::LyricsStatus::Loading);
        let lyrics_config = self.config.lyrics.clone();
        let local_path = (track.source == mm_core::SourceKind::Local)
            .then(|| track.playback_path().map(std::path::Path::to_path_buf))
            .flatten();
        let id = record.id.clone();
        let accesskey = record.accesskey.clone();
        let format = record.format.clone();
        let choice_title = record.title.clone();
        let tx = self.provider_tx.clone();
        std::thread::spawn(move || {
            let result = authed_call(&provider, &tx, || {
                provider.lyric_by_candidate(&id, &accesskey, &format)
            });
            let outcome = match result {
                Ok(remote) => {
                    match mm_lyrics::parse_online(remote.krc.as_deref(), remote.lrc.as_deref()) {
                        Some(lyrics) => {
                            let mut detail = online_detail(&remote, &lyrics.format);
                            if remote.matched_title.is_none() {
                                detail = format!(
                                    "手动选择 · {} · {}",
                                    choice_title,
                                    lyrics.format.to_uppercase()
                                );
                            }
                            if lyrics_config.save_online
                                && let Some(path) = local_path.as_deref()
                            {
                                let _ = mm_lyrics::save_alongside(
                                    path,
                                    remote.krc.as_deref(),
                                    remote.lrc.as_deref(),
                                );
                            }
                            LyricsResult {
                                lyrics: Some(lyrics),
                                detail,
                                error: None,
                                key: key.clone(),
                                seq,
                            }
                        }
                        None => LyricsResult {
                            lyrics: None,
                            detail: String::new(),
                            error: Some("歌词内容为空".to_string()),
                            key: key.clone(),
                            seq,
                        },
                    }
                }
                Err(err) => LyricsResult {
                    lyrics: None,
                    detail: String::new(),
                    error: Some(err.to_string()),
                    key: key.clone(),
                    seq,
                },
            };
            let _ = tx.send(ProviderEvent::Lyrics(Box::new(outcome)));
        });
        self.toast("正在应用所选歌词版本…");
    }

    /// Forget the manual choice and return to automatic lyric matching (M5-03).
    fn restore_auto_lyrics(&mut self) {
        let Some(track) = self.state.now.track.clone() else {
            self.toast("当前没有正在播放的曲目");
            return;
        };
        let pref_key = lyric_pref_key(&track);
        if let Err(err) = self.library.clear_lyric_choice(&pref_key) {
            self.toast(format!("清除歌词版本选择失败：{err}"));
            return;
        }
        self.state.lyrics_has_saved_choice = false;
        self.state.lyrics_search = None;
        self.lyrics_search_seq = self.lyrics_search_seq.wrapping_add(1);
        self.lyrics_preview_seq = self.lyrics_preview_seq.wrapping_add(1);
        let key = track_lyric_key(&track);
        self.lyrics_attempted.remove(&key);
        self.lyrics_pending = None;
        self.lyrics_documents.remove(&key);
        self.lyrics_document_order.retain(|item| item != &key);
        self.after_track_change(&track);
        self.toast("已恢复自动匹配歌词");
    }

    /// True only while playback is fed by an unfinished, non-failed growing
    /// `.part` stream (never merely because `remote_now` is still set after the
    /// download finished and promoted to the local cache file).
    fn active_growing_stream(&self) -> bool {
        self.stream_key.is_some()
            && self
                .stream_progress
                .as_ref()
                .is_none_or(|progress| !progress.is_done() && !progress.is_failed())
    }

    /// Handle a PlayerEvent::StreamStalled episode (M5-07).
    fn on_stream_stalled(&mut self, position_ms: u64) {
        if !self.active_growing_stream() || self.state.now.state != mm_core::PlaybackState::Playing
        {
            return;
        }
        let duration = self.state.now.duration_ms;
        if duration > 0 && position_ms.saturating_add(1_500) >= duration {
            return;
        }
        let now = now_ms() as i64;
        let action = self
            .stream_recovery
            .on_stall(now, position_ms, "流式缓冲停滞");
        self.handle_recovery_action(action, position_ms);
    }

    /// React to the recovery state machine's action.
    fn handle_recovery_action(&mut self, action: RecoveryAction, position_ms: u64) {
        match action {
            RecoveryAction::None => {}
            RecoveryAction::Wait => {
                let note = "缓冲不足：等待恢复/重试…";
                self.state.status = note.to_string();
                self.state.online.message = Some(note.to_string());
            }
            RecoveryAction::Refetch {
                attempt,
                position_ms: stalled_at,
                ..
            } => {
                if self.recovery_inflight {
                    return;
                }
                self.state.status = format!("缓冲停滞，重新解析播放地址（第 {attempt} 次）…");
                self.start_stream_refetch(attempt, stalled_at.max(position_ms));
            }
            RecoveryAction::EnterError { reason } => {
                tracing::warn!(%reason, "stream recovery entered error state");
                self.state.status = reason.clone();
                self.state.online.message = Some(reason.clone());
                self.toast(reason);
                self.player.pause();
                self.recovery_inflight = false;
                self.recovery_target = None;
                self.recovery_deadline_ms = None;
                self.last_recovery_playing = false;
            }
            RecoveryAction::SkipNextTrack => {
                self.toast("流缓冲失败，自动切换到下一首");
                self.recovery_inflight = false;
                self.on_player_command(PlayerCommand::Next);
            }
        }
    }

    /// Manual recovery exit from the terminal stream-error state (FIX-03).
    fn manual_retry_stream(&mut self) {
        let position = self.state.now.position_ms;
        let now = now_ms() as i64;
        // A completed download already lives on disk: resume from that local
        // cache file instead of launching a redundant fresh `.part` download.
        if let Some(track) = self.remote_now.clone().or_else(|| {
            self.state
                .now
                .track
                .clone()
                .filter(|track| track.source == mm_core::SourceKind::Remote)
        }) && completed_local_file(&track)
            && !self.active_growing_stream()
        {
            self.next_fetch = self.next_fetch.wrapping_add(1);
            self.player
                .load_remote(self.next_fetch, track.clone(), None, Some(position));
            self.player.play();
            self.remote_now = Some(track.clone());
            self.state.now.track = Some(track);
            self.recovery_inflight = false;
            self.recovery_target = None;
            self.recovery_deadline_ms = None;
            self.last_recovery_playing = false;
            self.stream_recovery = StreamRecovery::new(self.recovery_config());
            self.state.status = "已从本地缓存恢复播放".to_string();
            self.toast("已从本地缓存恢复播放");
            return;
        }
        let action = self.stream_recovery.manual_retry(now, position);
        if matches!(action, RecoveryAction::Refetch { .. }) {
            self.toast("重新尝试缓冲恢复");
            self.handle_recovery_action(action, position);
        }
    }

    /// Kick off a background URL re-resolve bypassing the provider URL cache.
    ///
    /// FIX-01: the target `(key, remote_id, track, request_id)` is captured here
    /// and every result is validated against it before touching playback state.
    fn start_stream_refetch(&mut self, attempt: u32, position_ms: u64) {
        let quality = parse_quality(&self.config.provider.quality);
        // Resolve identity from every authoritative source available: after a
        // completed download or a failed fetch `pending_remote`/`stream_key` are
        // cleared while `remote_now` and `current_remote_id` remain authoritative.
        let remote_id = self
            .current_remote_id
            .clone()
            .or_else(|| {
                self.remote_now
                    .as_ref()
                    .and_then(|track| track.remote_id.clone())
            })
            .or_else(|| {
                self.state
                    .now
                    .track
                    .as_ref()
                    .filter(|track| track.source == mm_core::SourceKind::Remote)
                    .and_then(|track| track.remote_id.clone())
            });
        let Some(remote_id) = remote_id.filter(|id| !id.is_empty()) else {
            self.fail_stream_refetch_start("流式重取缺少在线曲目 id", position_ms);
            return;
        };
        let key = refetch_key_for_remote(
            &self.pending_remote,
            self.stream_key.as_deref(),
            &remote_id,
            quality,
        );
        let track = refetch_track_for_remote(
            &self.pending_remote,
            &key,
            &self.remote_now,
            &self.state.now.track,
            &remote_id,
        );
        let Some(track) = track else {
            self.fail_stream_refetch_start("流式重取时曲目已切换", position_ms);
            return;
        };
        // If the track already finished downloading to a real cache file, play
        // that local file directly instead of refetching or requiring a stream key.
        if completed_local_file(&track) && !self.active_growing_stream() {
            self.next_fetch = self.next_fetch.wrapping_add(1);
            self.player
                .load_remote(self.next_fetch, track.clone(), None, Some(position_ms));
            self.player.play();
            self.remote_now = Some(track.clone());
            self.state.now.track = Some(track);
            self.recovery_inflight = false;
            self.recovery_target = None;
            self.recovery_deadline_ms = None;
            self.last_recovery_playing = false;
            self.stream_recovery = StreamRecovery::new(self.recovery_config());
            self.state.status = "已从本地缓存恢复播放".to_string();
            return;
        }
        let Some(provider) = self.provider.clone() else {
            self.fail_stream_refetch_start("流式重取缺少在线音乐提供者", position_ms);
            return;
        };
        self.recovery_request_seq = self.recovery_request_seq.wrapping_add(1);
        let request_id = self.recovery_request_seq;
        self.recovery_target = Some(RecoveryTarget {
            key: key.clone(),
            remote_id: remote_id.clone(),
            track,
            request_id,
        });
        self.recovery_inflight = true;
        let stall_timeout = self.recovery_config().stall_timeout_ms;
        self.recovery_deadline_ms = Some(now_ms().saturating_add(stall_timeout + 15_000));
        let quality = parse_quality(&self.config.provider.quality);
        let tx = self.provider_tx.clone();
        std::thread::spawn(move || {
            let result = authed_call(&provider, &tx, || {
                provider.stream_fresh(&remote_id, quality)
            })
            .map_err(|err| err.to_string());
            let _ = tx.send(ProviderEvent::StreamRecovery {
                request_id,
                key,
                attempt,
                position_ms,
                result,
            });
        });
    }

    /// Early failure before a refetch request could even be issued (FIX-03):
    /// feed the state machine instead of silently returning and leaving the
    /// recovery state stuck.
    fn fail_stream_refetch_start(&mut self, reason: &str, position_ms: u64) {
        let now = now_ms() as i64;
        self.recovery_inflight = false;
        self.recovery_target = None;
        self.recovery_deadline_ms = None;
        let action =
            self.stream_recovery
                .on_refetch_result(now, false, Some(reason), position_ms, 0);
        self.handle_recovery_action(action, position_ms);
    }

    /// Result of a stall-recovery URL re-resolve. On success a fresh download
    /// (new attempt / new `.part` file) starts and playback seeks back.
    fn on_stream_recovery_result(
        &mut self,
        request_id: u64,
        key: String,
        _attempt: u32,
        position_ms: u64,
        result: Result<StreamInfo, String>,
    ) {
        let Some(target) = self.recovery_target.clone() else {
            tracing::info!(
                request_id,
                %key,
                "ignoring recovery result without an active target"
            );
            return;
        };
        if !recovery_target_matches(
            &target,
            request_id,
            &key,
            &self.pending_remote,
            self.stream_key.as_deref(),
            self.current_remote_id.as_deref(),
        ) {
            // FIX-01: a stale answer for a track the user already left must not
            // start a download or clear the in-flight flag of a newer request.
            tracing::info!(
                request_id,
                expected = target.request_id,
                %key,
                expected_key = %target.key,
                "ignoring stale stream recovery result"
            );
            return;
        }
        self.recovery_inflight = false;
        self.recovery_target = None;
        self.recovery_deadline_ms = None;
        let now = now_ms() as i64;
        match result {
            Ok(info) => {
                self.next_fetch = self.next_fetch.wrapping_add(1);
                let attempt = self.next_fetch;
                self.pending_remote = Some((target.key.clone(), target.track.clone(), attempt));
                self.stream_key = None;
                self.stream_attempt = None;
                self.stream_progress = None;
                if position_ms > 0 {
                    self.pending_stream_seek = Some(PendingSeek {
                        position_ms,
                        source: SeekSource::Recovery,
                        key: target.key.clone(),
                        attempt,
                    });
                } else {
                    self.pending_stream_seek = None;
                }
                let action =
                    self.stream_recovery
                        .on_refetch_result(now, true, None, position_ms, 0);
                self.handle_recovery_action(action, position_ms);
                let cache = self.cache.clone();
                let fetch_tx = self.fetch_tx.clone();
                let streaming = streaming_enabled();
                if let Err(err) = spawn_fetch(
                    cache,
                    target.key.clone(),
                    attempt,
                    info,
                    fetch_tx,
                    streaming,
                ) {
                    let message = err.to_string();
                    self.pending_stream_seek = None;
                    let action = self.stream_recovery.on_refetch_result(
                        now,
                        false,
                        Some(message.as_str()),
                        position_ms,
                        0,
                    );
                    self.handle_recovery_action(action, position_ms);
                } else {
                    self.state.status = format!("已重新解析播放地址，从 {} ms 恢复…", position_ms);
                }
            }
            Err(message) => {
                let action = self.stream_recovery.on_refetch_result(
                    now,
                    false,
                    Some(&message),
                    position_ms,
                    0,
                );
                self.handle_recovery_action(action, position_ms);
            }
        }
    }

    /// Periodic recovery tick (backoff timers) and progress sampling.
    fn tick_stream_recovery(&mut self) {
        // FIX-03: check the in-flight deadline before anything else, even when
        // playback is paused/stopped, so a hung refetch can never wedge
        // `recovery_inflight` forever.
        let now_wall = now_ms();
        if self.recovery_inflight
            && self
                .recovery_deadline_ms
                .is_some_and(|deadline| now_wall >= deadline)
        {
            let position = self.state.now.position_ms;
            self.recovery_inflight = false;
            self.recovery_target = None;
            self.recovery_deadline_ms = None;
            let action = self.stream_recovery.on_refetch_result(
                now_wall as i64,
                false,
                Some("恢复请求超时"),
                position,
                0,
            );
            self.handle_recovery_action(action, position);
        }
        let now = now_ms() as i64;
        let position = self.state.now.position_ms;
        let duration = self.state.now.duration_ms;
        let bytes = self
            .stream_progress
            .as_ref()
            .map(|progress| progress.len())
            .unwrap_or(0);
        let playing = self.state.now.state == mm_core::PlaybackState::Playing;
        if !playing {
            // Paused/stopped time never counts as a stall: keep moving the idle
            // baseline and skip progress/stall detection entirely.
            self.stream_recovery.mark_idle(now, position, bytes);
            self.last_recovery_playing = false;
            return;
        }
        if !self.last_recovery_playing {
            self.stream_recovery.on_resume(now, position, bytes);
            self.last_recovery_playing = true;
        }
        // Near the end of the track a stalled position is the normal end, not a
        // network stall.
        if duration > 0 && position.saturating_add(1_500) >= duration {
            return;
        }
        if self.active_growing_stream() {
            let action = self.stream_recovery.observe_progress(now, position, bytes);
            if !matches!(action, RecoveryAction::None) {
                self.handle_recovery_action(action, position);
            }
        }
        let action = self.stream_recovery.tick(now);
        if !matches!(action, RecoveryAction::None) {
            self.handle_recovery_action(action, position);
        }
    }

    /// Continue playback from the saved bucket of the currently open detail page.
    ///
    /// FIX-14: dispatch is mutually exclusive on the open page context — an
    /// online detail mismatch never falls through to the local playlist branch.
    fn resume_current_bucket(&mut self) {
        self.sync_resume_ui_context();
        let Some(ctx) = self.resume_ui_context.clone() else {
            self.toast("当前页面没有可继续的播放记录");
            return;
        };
        let Some(hint) = self
            .state
            .resume_hint
            .clone()
            .filter(|hint| hint.context_key == ctx.storage_key())
        else {
            self.toast("当前页面没有可继续的播放记录");
            return;
        };
        if ctx.kind.is_online() {
            let detail_ok = self.state.online.detail.as_ref().is_some_and(|detail| {
                !detail.tracks.is_empty()
                    && self
                        .detail_resume_context
                        .as_ref()
                        .map(|(ctx, _)| ctx.storage_key())
                        == Some(ctx.storage_key())
            });
            let Some(detail) = self.state.online.detail.clone().filter(|_| detail_ok) else {
                self.toast("当前详情页的曲目列表不可用，无法继续播放");
                return;
            };
            let index = if hint.missing_track {
                0
            } else {
                hint.track_index.min(detail.tracks.len() - 1)
            };
            self.play_remote_queue(detail.tracks.clone(), index);
            if hint.position_ms > 0 {
                // The stream resolves asynchronously; on_stream_ready consumes
                // this seek once the growing part file is ready.
                self.defer_stream_seek(hint.position_ms, SeekSource::Bucket);
            }
            self.toast(format!(
                "{} · 从 {} ms 继续",
                hint.label(),
                hint.position_ms
            ));
            return;
        }
        // Local playlist page only (never use the online detail's track_index).
        let Some(open) = self.state.library.playlist_open.clone() else {
            self.toast("当前页面没有可继续的播放记录");
            return;
        };
        if ctx != ResumeContext::local(ResumeContextKind::Playlist, open.id.to_string())
            || open.tracks.is_empty()
        {
            self.toast("当前页面没有可继续的播放记录");
            return;
        }
        let index = if hint.missing_track {
            0
        } else {
            hint.track_index.min(open.tracks.len() - 1)
        };
        self.play_selection_queue(open.tracks, index, hint.position_ms);
        self.toast(format!(
            "{} · 从 {} ms 继续",
            hint.label(),
            hint.position_ms
        ));
    }

    /// Defer `position_ms` for the online track currently being resolved.
    fn defer_stream_seek(&mut self, position_ms: u64, source: SeekSource) {
        let Some((key, _, attempt)) = self.pending_remote.clone() else {
            return;
        };
        self.pending_stream_seek = Some(PendingSeek {
            position_ms,
            source,
            key,
            attempt,
        });
    }

    /// Consume the deferred seek if it belongs to `(key, attempt)` (FIX-05).
    fn take_pending_seek_for(&mut self, key: &str, attempt: u64) -> Option<PendingSeek> {
        take_pending_seek(&mut self.pending_stream_seek, key, attempt)
    }

    /// Resume context of the page currently open on screen (FIX-14).
    fn current_ui_resume_context(&self) -> Option<ResumeContext> {
        if self.state.active_screen() == mm_ui::Screen::Playlists
            && let Some(open) = self.state.library.playlist_open.as_ref()
        {
            return Some(ResumeContext::local(
                ResumeContextKind::Playlist,
                open.id.to_string(),
            ));
        }
        if self.state.active_screen() == mm_ui::Screen::Online
            && self.state.online.detail.is_some()
            && let Some((ctx, _)) = self.detail_resume_context.as_ref()
        {
            return Some(ctx.clone());
        }
        None
    }

    /// Keep `resume_ui_context` / `state.resume_hint` in step with the page that
    /// is actually visible. Pages are closed inside `mm-ui` key handlers too, so
    /// this runs from the periodic tick as the single source of truth.
    fn sync_resume_ui_context(&mut self) {
        let current = self.current_ui_resume_context();
        if self.resume_ui_context == current {
            return;
        }
        self.resume_ui_context = current;
        let stale_hint = self.state.resume_hint.as_ref().is_some_and(|hint| {
            self.resume_ui_context
                .as_ref()
                .map(|ctx| ctx.storage_key())
                .as_deref()
                != Some(hint.context_key.as_str())
        });
        if stale_hint {
            self.state.resume_hint = None;
        }
        if self.resume_ui_context.is_some() {
            self.rebuild_resume_hint();
        }
    }

    /// Rebuild the page's resume hint from the saved bucket when missing.
    fn rebuild_resume_hint(&mut self) {
        let Some(ctx) = self.resume_ui_context.clone() else {
            return;
        };
        if self
            .state
            .resume_hint
            .as_ref()
            .is_some_and(|hint| hint.context_key == ctx.storage_key())
        {
            return;
        }
        if ctx.kind == ResumeContextKind::Playlist {
            if let Some(open) = self.state.library.playlist_open.clone() {
                let keys: Vec<String> = open.tracks.iter().map(resume_track_key).collect();
                let titles: Vec<String> = open
                    .tracks
                    .iter()
                    .map(|track| track.title.clone())
                    .collect();
                let name = open.name.clone();
                self.state.resume_hint =
                    self.bucket_hint(&ctx, &name, &keys, &titles, Some(open.id));
            }
        } else if ctx.kind.is_online()
            && let (Some((_, name)), Some(detail)) = (
                self.detail_resume_context.clone(),
                self.state.online.detail.clone(),
            )
        {
            let keys: Vec<String> = detail.tracks.iter().map(resume_key_for_remote).collect();
            let titles: Vec<String> = detail
                .tracks
                .iter()
                .map(|track| track.title.clone())
                .collect();
            self.state.resume_hint = self.bucket_hint(&ctx, &name, &keys, &titles, None);
        }
    }

    /// Account scope for online resume buckets (empty for guests).
    fn account_scope(&self) -> String {
        self.state
            .account
            .account
            .as_ref()
            .map(|auth| format!("uid:{}", auth.userid))
            .unwrap_or_default()
    }

    /// Remember the open online detail's resume context and show its hint.
    fn register_detail_resume(
        &mut self,
        context: ResumeContext,
        display_name: String,
        tracks: &[RemoteTrack],
    ) {
        let keys: Vec<String> = tracks.iter().map(resume_key_for_remote).collect();
        let titles: Vec<String> = tracks.iter().map(|track| track.title.clone()).collect();
        let hint = self.bucket_hint(&context, &display_name, &keys, &titles, None);
        self.resume_ui_context = Some(context.clone());
        self.detail_resume_context = Some((context, display_name));
        self.state.resume_hint = hint;
    }

    /// Look up the saved bucket for `context` and build the UI hint.
    fn bucket_hint(
        &self,
        context: &ResumeContext,
        display_name: &str,
        keys: &[String],
        titles: &[String],
        _local_playlist: Option<i64>,
    ) -> Option<mm_ui::ResumeHint> {
        let key = context.storage_key();
        let buckets = self.library.get_resume_buckets().ok()?;
        let bucket = ResumeTracker::find_bucket(&buckets, context)?;
        resume_hint_from_bucket(key, display_name, bucket, keys, titles)
    }

    /// Start tracking the current context when the player starts a track.
    fn begin_resume_tracking(&mut self, track: &Track) {
        let Some(ctx) = self.resume_context.clone() else {
            self.resume_tracker.clear();
            return;
        };
        let key = resume_track_key(track);
        let Some(index) = ctx.track_keys.iter().position(|item| item == &key) else {
            self.resume_tracker.clear();
            return;
        };
        self.resume_tracker.begin_track(
            ctx.context.clone(),
            &ctx.display_name,
            &key,
            index,
            now_ms() as i64,
        );
        // FIX-14: keep the page's resume hint visible while playing; it is
        // refreshed by tick_resume_tracker and cleared when the page closes.
    }

    /// Accumulate real playback time and persist the bucket after 30 s (M5-08).
    fn tick_resume_tracker(&mut self) {
        self.sync_resume_ui_context();
        if self.resume_context.is_none() {
            return;
        }
        let playing = self.state.now.state == mm_core::PlaybackState::Playing;
        let now = now_ms() as i64;
        let position = self.state.now.position_ms;
        if let Some(bucket) = self.resume_tracker.on_tick(now, position, playing) {
            let changed = self.resume_last_saved.0 != bucket.context_key
                || position.abs_diff(self.resume_last_saved.1) >= 1_000;
            if changed {
                match self.library.save_resume_bucket(&bucket) {
                    Ok(()) => {
                        self.resume_last_saved = (bucket.context_key.clone(), position);
                        // Refresh a hint on the still-open detail page so its
                        // time label follows the saved position.
                        if let Some(hint) = self.state.resume_hint.as_mut()
                            && hint.context_key == bucket.context_key
                        {
                            hint.position_ms = bucket.position_ms;
                            hint.track_key = bucket.track_id_or_key.clone();
                            hint.track_index = bucket.track_index_in_context;
                        } else if self
                            .resume_ui_context
                            .as_ref()
                            .map(|ctx| ctx.storage_key())
                            .as_deref()
                            == Some(bucket.context_key.as_str())
                        {
                            self.rebuild_resume_hint();
                        }
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "cannot save resume bucket");
                    }
                }
            }
        }
    }

    /// Prune resume buckets untouched for more than 90 days (M5-08).
    fn prune_resume_buckets(&mut self) {
        let Ok(buckets) = self.library.get_resume_buckets() else {
            return;
        };
        let expired = ResumeTracker::expired_keys(
            &buckets,
            (now_ms() / 1_000) as i64,
            crate::resume_buckets::RESUME_MAX_AGE_DAYS,
        );
        for key in expired {
            if let Err(err) = self.library.delete_resume_bucket(&key) {
                tracing::warn!(%key, error = %err, "cannot prune resume bucket");
            }
        }
    }

    fn on_library_event(&mut self, event: LibEvent) {
        match event {
            LibEvent::Scan(progress) => {
                let now = mm_library::now_ms() as u64;
                let started = *self.scan_started.get_or_insert(now);
                let phase = if progress.current.is_some() {
                    mm_ui::ScanPhase::Reading
                } else {
                    mm_ui::ScanPhase::Walking
                };
                let current = progress
                    .current
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default();
                self.state.scan = Some(mm_ui::ScanProgress {
                    phase,
                    current,
                    found: progress.seen as usize,
                    processed: progress.indexed as usize,
                    total: 0,
                    errors: progress.errors as usize,
                    started_ms: started,
                    updated_ms: now,
                    finished_ms: None,
                });
            }
            LibEvent::ScanDone(report) => {
                let message = format!(
                    "扫描完成 · F7 查看报告 · 新增 {} · 更新 {} · 跳过 {} · 移除 {} · 错误 {}",
                    report.added,
                    report.updated,
                    report.skipped,
                    report.removed,
                    report.error_count()
                );
                for warning in report.warnings.iter().take(3) {
                    tracing::warn!(
                        path = %warning.path.display(),
                        message = %warning.message,
                        "library scan warning"
                    );
                }
                self.finish_scan(crate::view_map::scan_report_view(&report), message);
            }
            LibEvent::ScanFailed(error) => {
                self.state.last_error = Some(error.clone());
                let report = mm_ui::ScanReportView::new(vec![
                    "扫描提前终止，已处理的曲目可能已写入曲库。".to_owned(),
                    error,
                    "请检查音乐目录与曲库数据库的访问权限和剩余磁盘空间，再重新扫描。".to_owned(),
                ]);
                self.finish_scan(report, "扫描失败 · F7 查看报告".to_owned());
            }
            LibEvent::Watch(event) => {
                // Per-path notifications precede the database write. Refresh
                // once when the worker reports the completed batch.
                self.state.status = format!("{} {}", event.label(), event.path().display());
            }
            LibEvent::Indexed(report) => {
                if !report.is_clean() {
                    self.state.last_error =
                        Some(format!("{} watched path(s) failed", report.errors.len()));
                    self.toast(format!(
                        "监听入库：{} 首，{} 个错误",
                        report.indexed,
                        report.errors.len()
                    ));
                } else if report.indexed > 0 || report.removed > 0 {
                    self.toast(format!(
                        "监听入库：更新 {} 首，移除 {} 首",
                        report.indexed, report.removed
                    ));
                }
                self.refresh_indexed_views();
            }
            LibEvent::Error(message) => {
                self.state.last_error = Some(message.clone());
                self.toast(message);
            }
        }
    }

    fn finish_scan(&mut self, mut report: mm_ui::ScanReportView, message: String) {
        if self
            .state
            .scan_report
            .as_ref()
            .is_some_and(|report| report.is_open())
        {
            report.open();
        }
        self.state.scan_report = Some(report);
        self.state.scan = None;
        self.scan_started = None;
        self.toast(message);
        self.refresh_indexed_views();
    }

    // A scan can prune rows and SQLite can reuse their ids. Keep the visible
    // search and playlist rows in sync with the library before the next key.
    fn refresh_indexed_views(&mut self) {
        self.reload_library();
        self.reload_playlists();
        if self.state.search.tab == SearchTab::Local
            && (self.state.is_window_open(mm_ui::Screen::Search)
                || self.state.active_screen() == mm_ui::Screen::Search)
        {
            let query = self.state.search.query.clone();
            if let Err(err) = self.update_local_search(&query) {
                self.state.set_search_results(Vec::new(), false);
                tracing::warn!(%err, "cannot refresh local search after indexing");
            }
        }
    }

    fn on_provider_event(&mut self, event: ProviderEvent) {
        match event {
            ProviderEvent::Search { page, append, seq } => {
                if !apply_search_answer(&mut self.state, seq, self.search_seq, page, append) {
                    return;
                }
                self.search_page = self.state.search.page;
            }
            ProviderEvent::SearchFailed { seq, message } => {
                if !search_answer_current(seq, self.search_seq) {
                    return;
                }
                self.state.search.loading = false;
                self.state.online.loading = false;
                self.state.online.message = Some(message.clone());
                self.toast(message);
            }
            ProviderEvent::Album { seq, detail } => {
                if seq != self.detail_seq {
                    return;
                }
                self.state.online.loading = false;
                self.state.online.message = None;
                if let Some(previous) = self.detail_back.take() {
                    self.state.online.detail_stack.push(previous);
                } else {
                    self.state.online.detail_stack.clear();
                }
                let mut view = OnlineDetail::new(
                    DetailKind::Album,
                    detail.name.clone(),
                    detail.artist.clone(),
                );
                view.description = detail.release_date.clone().unwrap_or_default();
                view.tracks = detail.tracks.clone();
                self.state.online.detail = Some(view);
                let ctx = ResumeContext::online(
                    ResumeContextKind::OnlineAlbum,
                    detail.id.clone(),
                    self.account_scope(),
                );
                self.register_detail_resume(ctx, detail.name.clone(), &detail.tracks);
            }
            ProviderEvent::Playlist { seq, detail } => {
                if seq != self.detail_seq {
                    return;
                }
                self.state.online.loading = false;
                let empty = detail.tracks.is_empty();
                self.state.online.message = if empty {
                    Some("歌单暂无可用歌曲".to_string())
                } else {
                    None
                };
                // The row shows the server's declared count; the detail shows
                // what was actually loaded, so unavailable entries cannot look
                // like a silent truncation.
                let subtitle = if detail.creator.is_empty() {
                    format!("{} 首", detail.tracks.len())
                } else {
                    format!("{} · {} 首", detail.creator, detail.tracks.len())
                };
                self.detail_back = None;
                self.state.online.detail_stack.clear();
                let mut view =
                    OnlineDetail::new(DetailKind::Playlist, detail.name.clone(), subtitle);
                view.description = detail.description.clone();
                view.tracks = detail.tracks.clone();
                self.state.online.detail = Some(view);
                let ctx = ResumeContext::online(
                    ResumeContextKind::OnlinePlaylist,
                    detail.id.clone(),
                    self.account_scope(),
                );
                self.register_detail_resume(ctx, detail.name.clone(), &detail.tracks);
                if empty {
                    self.toast("歌单暂无可用歌曲");
                }
            }
            ProviderEvent::RankDetail {
                seq,
                name,
                subtitle,
                tracks,
            } => {
                if seq != self.detail_seq {
                    return;
                }
                self.state.online.loading = false;
                let empty = tracks.is_empty();
                self.state.online.message = if empty {
                    Some("榜单暂无可用歌曲".to_string())
                } else {
                    None
                };
                let title = if name.is_empty() {
                    "榜单".to_string()
                } else {
                    name
                };
                let meta = if subtitle.is_empty() {
                    format!("{} 首", tracks.len())
                } else {
                    format!("{subtitle} · {} 首", tracks.len())
                };
                self.detail_back = None;
                self.state.online.detail_stack.clear();
                let mut view = OnlineDetail::new(DetailKind::Rank, title, meta);
                view.tracks = tracks;
                self.state.online.detail = Some(view);
                self.detail_resume_context = None;
                self.resume_ui_context = None;
                self.state.resume_hint = None;
                if empty {
                    self.toast("榜单暂无可用歌曲");
                }
            }
            ProviderEvent::DetailFailed { seq, message } => {
                if seq != self.detail_seq {
                    return;
                }
                self.detail_back = None;
                self.state.online.loading = false;
                self.state.online.message = Some(message.clone());
                self.toast(message);
            }
            ProviderEvent::ArtistDetail { seq, detail } => {
                if seq != self.detail_seq {
                    return;
                }
                self.detail_back = None;
                self.state.online.loading = false;
                self.state.online.message = None;
                self.state.online.detail_stack.clear();
                let info = detail.info.clone();
                let subtitle = format!(
                    "{} 首 · {} 专辑 · 粉丝 {}",
                    info.song_count, info.album_count, info.fans_count
                );
                let mut view = OnlineDetail::new(DetailKind::Artist, info.name.clone(), subtitle);
                view.description = info.description.clone();
                view.tracks = detail.hot_songs.clone();
                view.albums = detail.albums.clone();
                let artist_id = info.id.clone();
                let artist_name = info.name.clone();
                view.artist = Some(info);
                view.focus = DetailFocus::Tracks;
                self.state.online.detail = Some(view);
                let ctx = ResumeContext::online(
                    ResumeContextKind::OnlineArtist,
                    artist_id,
                    self.account_scope(),
                );
                self.register_detail_resume(ctx, artist_name, &detail.hot_songs);
            }
            ProviderEvent::Artists(artists) => {
                self.state.online.artists = artists;
                self.state.online.loading = false;
                self.state.online.message = None;
                self.state.online.clamp();
            }
            ProviderEvent::Albums(albums) => {
                self.state.online.albums = albums;
                self.state.online.loading = false;
                self.state.online.message = None;
                self.state.online.clamp();
            }
            ProviderEvent::RecommendPlaylists(playlists) => {
                self.state.online.recommend_playlists = playlists;
                self.state.online.loading = false;
                self.state.online.message = None;
                self.state.online.clamp();
            }
            ProviderEvent::RecommendSongs(songs) => {
                self.state.online.recommend_songs = songs;
                self.state.online.loading = false;
                self.state.online.message = None;
                self.state.online.clamp();
            }
            ProviderEvent::DailySongs(songs) => {
                self.state.online.daily_songs = songs;
                self.state.online.loading = false;
                self.state.online.message = None;
                self.state.online.clamp();
            }
            ProviderEvent::FmTracks { seq, result } => {
                if seq != self.recommendation_seq || !self.fm.is_active() {
                    return;
                }
                self.state.online.loading = false;
                self.state.online.fm.loading = false;
                match result {
                    Ok(tracks) => {
                        if let Some(track) = self.fm.accept_tracks(tracks) {
                            self.start_fm_track(track);
                        } else {
                            let message =
                                self.fm.message().unwrap_or("FM 暂无推荐歌曲").to_string();
                            self.state.online.fm.current = self.fm.current().cloned();
                            self.state.online.fm.message = Some(message.clone());
                            self.toast(message);
                        }
                    }
                    Err(err) => {
                        self.state.online.fm.loading = false;
                        self.fm.fail(err.clone());
                        let message = format!("FM 加载失败：{err}");
                        self.state.online.fm.message = Some(message.clone());
                        self.toast(message);
                    }
                }
            }
            ProviderEvent::CloudSongs { result } => {
                self.state.online.loading = false;
                match result {
                    Ok(page) => {
                        self.state.online.cloud_total = page.total;
                        self.state.online.cloud_page = page.page;
                        self.state.online.cloud_has_more = page.has_more;
                        self.state.online.cloud_songs = page.items;
                        self.state.online.message = None;
                        self.state.online.clamp();
                    }
                    Err(err) => {
                        self.state.online.message = Some(err.clone());
                        self.toast(format!("云盘加载失败：{err}"));
                    }
                }
            }
            ProviderEvent::PurchasedSongs { result } => {
                self.state.online.loading = false;
                match result {
                    Ok(page) => {
                        self.state.online.purchased_total = page.total;
                        self.state.online.purchased_page = page.page;
                        self.state.online.purchased_has_more = page.has_more;
                        self.state.online.purchased_songs = page.items;
                        self.state.online.message = None;
                        self.state.online.clamp();
                    }
                    Err(err) => {
                        self.state.online.message = Some(err.clone());
                        self.toast(format!("已购单曲加载失败：{err}"));
                    }
                }
            }
            ProviderEvent::PurchasedAlbums { page, result } => {
                self.state.online.loading = false;
                match result {
                    Ok(albums) => {
                        self.state.online.purchased_album_page = page;
                        self.state.online.purchased_album_has_more = albums.len() >= 15;
                        self.state.online.purchased_albums = albums;
                        self.state.online.message = None;
                        self.state.online.clamp();
                    }
                    Err(err) => {
                        self.state.online.message = Some(err.clone());
                        self.toast(format!("已购专辑加载失败：{err}"));
                    }
                }
            }
            ProviderEvent::FreeListenSongs { page, result } => {
                self.state.online.loading = false;
                match result {
                    Ok(items) => {
                        self.state.online.free_listen_page = page;
                        self.state.online.free_listen_has_more = items.len() >= 6;
                        self.state.online.free_listen_songs = items;
                        self.state.online.message = None;
                        self.state.online.clamp();
                    }
                    Err(err) => {
                        self.state.online.message = Some(err.clone());
                        self.toast(format!("免费听加载失败：{err}"));
                    }
                }
            }
            ProviderEvent::BrushTracks { seq, result } => {
                if seq != self.recommendation_seq || !self.brush.is_active() {
                    return;
                }
                self.state.online.loading = false;
                self.state.online.brush.loading = false;
                match result {
                    Ok(tracks) => {
                        if let Some(track) = self.brush.accept_tracks(tracks) {
                            self.start_brush_track(track);
                        } else {
                            let message = self
                                .brush
                                .message()
                                .unwrap_or("刷歌暂无推荐歌曲")
                                .to_string();
                            self.state.online.brush.current = self.brush.current().cloned();
                            self.state.online.brush.message = Some(message.clone());
                            self.toast(message);
                        }
                    }
                    Err(err) => {
                        self.brush.fail(err.clone());
                        let message = format!("刷歌加载失败：{err}");
                        self.state.online.brush.message = Some(message.clone());
                        self.toast(message);
                    }
                }
            }
            ProviderEvent::LikeResult {
                track_id,
                liked,
                result,
            } => match apply_like_result(&mut self.state, &track_id, liked, result) {
                Ok(()) => {
                    if self.fm.is_active()
                        && self.fm.current().map(|track| track.id.as_str())
                            == Some(track_id.as_str())
                    {
                        self.state.online.fm.message = Some(
                            if liked {
                                "已喜欢：将用于 FM 推荐"
                            } else {
                                "已取消喜欢"
                            }
                            .to_string(),
                        );
                    }
                    self.toast(if liked {
                        "已加入「我喜欢」"
                    } else {
                        "已从「我喜欢」移除"
                    });
                    self.load_liked_playlist();
                }
                Err(err) => {
                    self.toast(format!("红心同步失败：{err}"));
                }
            },
            ProviderEvent::CommentsLoaded { seq, floor, result } => {
                if seq != self.comment_seq {
                    return;
                }
                let mut toast_message: Option<String> = None;
                if let Some(modal) = self.state.online.comments.as_mut() {
                    if floor {
                        if let Some(floor_view) = modal.floor.as_mut() {
                            floor_view.loading = false;
                            match result {
                                Ok(page) => {
                                    floor_view.items = page.items;
                                    floor_view.page = page.page;
                                    floor_view.total = page.total;
                                    floor_view.has_more = page.has_more;
                                    floor_view.selection = 0;
                                    floor_view.offset = 0;
                                    floor_view.message = if floor_view.items.is_empty() {
                                        Some("该评论暂无回复".to_string())
                                    } else {
                                        None
                                    };
                                }
                                Err(err) => {
                                    let message = format!("回复加载失败：{err}");
                                    floor_view.message = Some(message.clone());
                                    toast_message = Some(message);
                                }
                            }
                        }
                    } else {
                        modal.loading = false;
                        match result {
                            Ok(page) => {
                                modal.items = page.items;
                                modal.page = page.page;
                                modal.total = page.total;
                                modal.has_more = page.has_more;
                                modal.unencrypted = page.unencrypted;
                                modal.selection = 0;
                                modal.offset = 0;
                                modal.message = None;
                            }
                            Err(err) => {
                                let message = format!("评论加载失败：{err}");
                                modal.message = Some(message.clone());
                                toast_message = Some(message);
                            }
                        }
                    }
                }
                if let Some(message) = toast_message {
                    self.toast(message);
                }
            }
            ProviderEvent::MvListLoaded { seq, result } => {
                if seq != self.mv_seq {
                    return;
                }
                let mut toast_message: Option<String> = None;
                if let Some(modal) = self.state.online.mv.as_mut() {
                    modal.loading = false;
                    match result {
                        Ok(items) => {
                            modal.items = items;
                            modal.selection = 0;
                            modal.offset = 0;
                            modal.message = if modal.items.is_empty() {
                                Some("该歌曲没有关联 MV".to_string())
                            } else {
                                None
                            };
                        }
                        Err(err) => {
                            let message = format!("MV 列表加载失败：{err}");
                            modal.message = Some(message.clone());
                            toast_message = Some(message);
                        }
                    }
                }
                if let Some(message) = toast_message {
                    self.toast(message);
                }
            }
            ProviderEvent::MvDetailLoaded { seq, result } => {
                if seq != self.mv_seq {
                    return;
                }
                let mut toast_message: Option<String> = None;
                if let Some(modal) = self.state.online.mv.as_mut() {
                    modal.loading = false;
                    match result {
                        Ok(detail) => {
                            modal.detail = Some(detail);
                            modal.message = None;
                        }
                        Err(err) => {
                            let message = format!("MV 详情加载失败：{err}");
                            modal.message = Some(message.clone());
                            toast_message = Some(message);
                        }
                    }
                }
                if let Some(message) = toast_message {
                    self.toast(message);
                }
            }
            ProviderEvent::Ranks(ranks) => {
                self.state.online.message = None;
                self.state.set_ranks(ranks);
            }
            ProviderEvent::UserPlaylists(playlists) => {
                self.state.online.message = None;
                self.state.set_user_playlists(playlists);
            }
            ProviderEvent::LikedPlaylist(detail) => {
                // A logout while the request was in flight must not repopulate
                // the 我最喜爱 screen with the previous account's songs.
                if !self.state.account.is_logged_in() && !self.state.online.account.logged_in {
                    return;
                }
                let tracks: Vec<Track> = self
                    .provider
                    .as_ref()
                    .map(|provider| {
                        detail
                            .tracks
                            .iter()
                            .map(|remote| provider.to_track(remote))
                            .collect()
                    })
                    .unwrap_or_default();
                if tracks.is_empty() {
                    self.state.set_liked_error("「我喜欢」歌单暂无可用歌曲");
                } else {
                    self.state.set_liked_tracks(tracks);
                }
            }
            ProviderEvent::LikedPlaylistFailed(message) => {
                if !self.state.account.is_logged_in() && !self.state.online.account.logged_in {
                    return;
                }
                self.state.set_liked_error(message.clone());
                self.toast(message);
            }
            ProviderEvent::Account(account) => {
                let was_signed_in = self.state.online.account.logged_in;
                self.state.set_account(*account);
                // A stored login that just became visible is enough to fill the
                // account tab; the flag keeps the rank refresh from re-fetching.
                if !was_signed_in
                    && self.state.online.account.logged_in
                    && self.state.online.playlists.is_empty()
                {
                    self.load_user_playlists();
                }
            }
            ProviderEvent::Lyrics(result) => {
                if let Some(applied) = apply_lyric_result(
                    &mut self.state,
                    &mut self.lyrics_pending,
                    &mut self.lyrics_attempted,
                    *result,
                ) {
                    // Keep the untouched document and show the view derived
                    // from it under the current 歌词字形 / 偏移 settings.
                    self.lyrics_source = Some(applied.lyrics.clone());
                    let view = self.view_for_lyrics(applied.lyrics.clone());
                    self.state.set_lyrics(view);
                    self.state.set_lyrics_status(applied.status.clone());
                    self.remember_lyrics(applied);
                }
            }
            ProviderEvent::LyricSearch {
                seq,
                generation,
                target_track_key,
                result,
            } => {
                if self.lyrics_search_seq != seq {
                    return;
                }
                let Some(modal) = self.state.lyrics_search.as_mut() else {
                    return;
                };
                if modal.generation != generation || modal.target_track_key != target_track_key {
                    return;
                }
                modal.loading = false;
                match result {
                    Ok(candidates) if candidates.is_empty() => {
                        modal.candidates.clear();
                        modal.selected = 0;
                        modal.preview = None;
                        modal.preview_error = None;
                        modal.error = Some("未找到歌词候选，请调整歌名/歌手".to_string());
                    }
                    Ok(candidates) => {
                        modal.candidates = candidates;
                        modal.selected = 0;
                        modal.error = None;
                        modal.preview = None;
                        modal.preview_error = None;
                        self.request_selected_lyric_preview();
                    }
                    Err(message) => {
                        modal.candidates.clear();
                        modal.selected = 0;
                        modal.preview = None;
                        modal.preview_error = None;
                        modal.error = Some(format!("搜索失败：{message}"));
                    }
                }
            }
            ProviderEvent::LyricPreview {
                seq,
                generation,
                target_track_key,
                result,
            } => {
                if self.lyrics_preview_seq != seq {
                    return;
                }
                let Some(modal) = self.state.lyrics_search.as_mut() else {
                    return;
                };
                if modal.generation != generation || modal.target_track_key != target_track_key {
                    return;
                }
                modal.preview_loading = false;
                match result {
                    Ok(Some(document)) => {
                        modal.preview = Some(document);
                        modal.preview_error = None;
                    }
                    Ok(None) => {
                        modal.preview = None;
                        modal.preview_error = Some("该候选没有可用歌词内容".to_string());
                    }
                    Err(message) => {
                        modal.preview = None;
                        modal.preview_error = Some(message);
                    }
                }
            }
            ProviderEvent::StreamRecovery {
                request_id,
                key,
                attempt,
                position_ms,
                result,
            } => self.on_stream_recovery_result(request_id, key, attempt, position_ms, result),
            ProviderEvent::Quality {
                key,
                attempt,
                label,
            } => {
                if online_key_current(
                    &self.pending_remote,
                    self.stream_key.as_deref(),
                    self.stream_attempt,
                    &key,
                    attempt,
                ) {
                    self.state.set_stream_quality(label);
                }
            }
            ProviderEvent::Audition { key, attempt, secs } => {
                if !online_key_current(
                    &self.pending_remote,
                    self.stream_key.as_deref(),
                    self.stream_attempt,
                    &key,
                    attempt,
                ) {
                    return;
                }
                // Known before a single byte is decoded, so the limit is not a
                // surprise 60 seconds in.
                self.audition_secs = Some(secs);
                let message = format!("试听片段（{secs} 秒）· 完整版需要会员");
                self.state.online.message = Some(message.clone());
                self.toast(message);
            }
            ProviderEvent::Cover { key, url, result } => {
                if self.cover_pending.as_deref() == Some(url.as_str()) {
                    self.cover_pending = None;
                }
                // A slow download for a track the user already left must not
                // paint its art over the one that is playing now.
                let current = self.state.now.track.as_ref().is_some_and(|track| {
                    track.source == mm_core::SourceKind::Remote && track_lyric_key(track) == key
                });
                if !current {
                    return;
                }
                match result {
                    Ok((bytes, path)) => {
                        if self.state.set_cover_bytes(&bytes) {
                            if let Some(track) = self.state.now.track.as_mut() {
                                track.cover = Some(path.clone());
                            }
                            if let Some(remote) = self.remote_now.as_mut() {
                                remote.cover = Some(path);
                            }
                        }
                    }
                    Err(err) => tracing::warn!(%url, %err, "online cover download failed"),
                }
            }
            ProviderEvent::ResolveFailed {
                key,
                attempt,
                message,
            } => {
                // Clear the pending guard first: otherwise clicking the same
                // track again hits "该在线曲目正在加载中" forever. A late failure
                // for a track the user already left (or a newer attempt of the
                // same track) is ignored.
                if !fail_pending_remote(
                    &mut self.pending_remote,
                    self.stream_key.as_deref(),
                    self.stream_attempt,
                    &key,
                    attempt,
                ) {
                    return;
                }
                self.state.online.loading = false;
                self.state.online.message = Some(message.clone());
                if self.fm.is_active() {
                    self.fm.fail(message.clone());
                    self.state.online.fm.loading = false;
                    self.state.online.fm.message = Some(message.clone());
                }
                self.toast(message);
            }
            ProviderEvent::AuthRefreshed(auth) => {
                // A logout (or another account signing in) while a background
                // refresh was in flight must win over the late answer: do not
                // recreate account.json or mark the UI signed in again.
                let Some(current) = self.state.account.account.as_ref() else {
                    if let Some(provider) = self.provider.as_ref() {
                        provider.set_auth(None);
                    }
                    return;
                };
                if current.userid != auth.userid {
                    return;
                }
                // `with_auth_retry` already installed the token on the provider;
                // persist it and bring the UI snapshot in step. A duplicate
                // event from a concurrent caller must not toast twice.
                let already = current.token == auth.token;
                if !already {
                    self.persist_auth_v060(&auth, false);
                }
                self.state.set_auth_material(*auth);
                self.state.account.busy = false;
                if !already {
                    self.toast("登录凭证已自动续期");
                }
            }
            ProviderEvent::AuthRefreshFailed(message) => {
                tracing::warn!("token refresh failed; keeping the stored session: {message}");
                self.toast(format!("登录凭证续期失败，仍使用旧凭证：{message}"));
            }
            ProviderEvent::Error(message) => {
                self.state.online.loading = false;
                self.state.online.message = Some(message.clone());
                self.toast(message);
            }
        }
    }

    fn on_fetch_event(&mut self, event: FetchEvent) {
        match event {
            FetchEvent::Progress {
                key,
                attempt,
                received,
                total,
            } => {
                // Ignore a download the user already moved away from (or an
                // older attempt for the same track): its percentage would
                // overwrite the status of the current one.
                if !online_key_current(
                    &self.pending_remote,
                    self.stream_key.as_deref(),
                    self.stream_attempt,
                    &key,
                    attempt,
                ) {
                    return;
                }
                let text = if total > 0 {
                    format!("缓冲中 {:.0}%", received as f64 * 100.0 / total as f64)
                } else {
                    format!("缓冲中 {:.1} MB", received as f64 / 1_048_576.0)
                };
                self.state.online.message = Some(text.clone());
                self.toast(text);
            }
            FetchEvent::Ready {
                key,
                attempt,
                path,
                progress,
            } => self.on_stream_ready(key, attempt, path, progress),
            FetchEvent::Done {
                key,
                attempt,
                path,
                part,
            } => self.on_fetch_done(key, attempt, path, part),
            FetchEvent::Failed {
                key,
                attempt,
                message,
            } => self.on_fetch_failed(key, attempt, message),
        }
    }

    fn finish_remote_load(&mut self, attempt: u64, track: Track) {
        self.state.set_now_track(Some(track));
        if self.pause_on_load.take() == Some(attempt) {
            self.player.pause();
        } else {
            self.player.play();
        }
    }

    /// Enough bytes to start: hand the growing `.part` file to the decoder.
    ///
    /// `pending_remote` is **kept** — the download still has to report `Done`
    /// so the path can be promoted to its final name.
    fn on_stream_ready(
        &mut self,
        key: String,
        attempt: u64,
        path: PathBuf,
        progress: Arc<StreamProgress>,
    ) {
        let Some((pending_key, mut track, pending_attempt)) = self.pending_remote.clone() else {
            return;
        };
        if pending_key != key || pending_attempt != attempt {
            return;
        }
        if !is_partial_path(&path) {
            // `Ready` is only meaningful for a file that is still growing.
            return;
        }
        track.path = Some(path);
        self.remote_now = Some(track.clone());
        self.trial_warned = false;
        self.stream_key = Some(key.clone());
        self.stream_attempt = Some(attempt);
        self.stream_progress = Some(Arc::clone(&progress));
        self.state.online.message = None;
        // FIX-05: consume the deferred seek (recovery or bucket resume) and pass
        // it as the initial seek so playback never starts at 0 before jumping.
        let pending = self.take_pending_seek_for(&key, attempt);
        let initial_seek = initial_stream_seek(pending.as_ref());
        self.player
            .load_remote(attempt, track.clone(), Some(progress), initial_seek);
        self.finish_remote_load(attempt, track);
        match pending {
            Some(pending) if pending.position_ms > 0 => {
                let message = match pending.source {
                    SeekSource::Recovery => {
                        format!("缓冲恢复，从 {} ms 继续播放", pending.position_ms)
                    }
                    SeekSource::Bucket => {
                        format!("继续播放：从 {} ms 恢复", pending.position_ms)
                    }
                };
                self.toast(message);
            }
            _ => self.toast("正在缓冲播放"),
        }
    }

    /// The cache file is complete and renamed.
    ///
    /// When the track already plays from its `.part` file it must **not** be
    /// loaded again (that would restart it); only the path is promoted.
    ///
    /// The promotion has to reach the player queue as well: a loop (repeat one/
    /// all) or gapless preload reopens the same entry, and after the download's
    /// rename its old `.part` path no longer exists.
    fn on_fetch_done(&mut self, key: String, attempt: u64, path: PathBuf, part: Option<PathBuf>) {
        if !online_key_current(
            &self.pending_remote,
            self.stream_key.as_deref(),
            self.stream_attempt,
            &key,
            attempt,
        ) {
            return;
        }
        if let Some(part) = part {
            self.player.update_track_path(part, path.clone());
        }
        if !done_needs_reload(self.stream_key.as_deref(), &key)
            && self.stream_attempt == Some(attempt)
        {
            self.stream_key = None;
            self.stream_attempt = None;
            self.stream_progress = None;
            // FIX-05: both completion branches consume any pending seek so no
            // stale offset can leak into the next track.
            if let Some(pending) = self.take_pending_seek_for(&key, attempt)
                && pending.position_ms > 0
            {
                self.player.seek(Duration::from_millis(pending.position_ms));
            }
            if self
                .pending_remote
                .as_ref()
                .map(|(pending_key, _, pending_attempt)| {
                    pending_key == &key && *pending_attempt == attempt
                })
                .unwrap_or(false)
            {
                self.pending_remote = None;
            }
            if let Some(mut track) = self.remote_now.clone() {
                track.path = Some(path);
                self.remote_now = Some(track.clone());
                // Update the path in place: `set_now_track` would reset the
                // position display and the lyrics mid-track.
                self.state.now.track = Some(track);
            }
            self.state.online.message = None;
            self.toast("已缓存整曲");
            return;
        }
        let pending = self.pending_remote.take();
        let Some((pending_key, mut track, pending_attempt)) = pending else {
            return;
        };
        if pending_key != key || pending_attempt != attempt {
            self.pending_remote = Some((pending_key, track, pending_attempt));
            return;
        }
        track.path = Some(path.clone());
        self.remote_now = Some(track.clone());
        self.trial_warned = false;
        self.state.online.message = None;
        let pending = self.take_pending_seek_for(&key, attempt);
        if let Some(pending) = pending.as_ref().filter(|pending| pending.position_ms > 0) {
            // FIX-05: atomic load+seek so a full file never emits a frame at 0
            // before the deferred resume position is applied.
            self.player
                .load_remote(attempt, track.clone(), None, Some(pending.position_ms));
            self.finish_remote_load(attempt, track);
            let message = match pending.source {
                SeekSource::Recovery => {
                    format!("缓冲恢复，从 {} ms 继续播放", pending.position_ms)
                }
                SeekSource::Bucket => format!("继续播放：从 {} ms 恢复", pending.position_ms),
            };
            self.toast(message);
        } else {
            self.player.load_remote(attempt, track.clone(), None, None);
            self.finish_remote_load(attempt, track);
            self.toast("正在播放在线曲目");
        }
    }

    /// The download died: unblock the decoder, forget the pending play and say why.
    fn on_fetch_failed(&mut self, key: String, attempt: u64, message: String) {
        if !online_key_current(
            &self.pending_remote,
            self.stream_key.as_deref(),
            self.stream_attempt,
            &key,
            attempt,
        ) {
            return;
        }
        if self.stream_key.as_deref() == Some(key.as_str()) && self.stream_attempt == Some(attempt)
        {
            fail_stream(&self.stream_progress, &message);
            self.stream_key = None;
            self.stream_attempt = None;
            self.stream_progress = None;
        }
        if self
            .pending_stream_seek
            .as_ref()
            .is_some_and(|pending| pending.key == key && pending.attempt == attempt)
        {
            self.pending_stream_seek = None;
        }
        if self
            .pending_remote
            .as_ref()
            .map(|(pending_key, _, pending_attempt)| {
                pending_key == &key && *pending_attempt == attempt
            })
            .unwrap_or(false)
        {
            self.pending_remote = None;
        }
        self.state.online.message = None;
        // The download task ended for good: do not let stale progress baselines
        // synthesize a secondary stall/refetch loop while the player unwinds.
        self.recovery_inflight = false;
        self.recovery_target = None;
        self.recovery_deadline_ms = None;
        self.stream_recovery = StreamRecovery::new(self.recovery_config());
        if self.fm.is_active() {
            self.fm.fail(message.clone());
            self.state.online.fm.loading = false;
            self.state.online.fm.message = Some(message.clone());
        }
        self.toast(message);
    }

    /// True while the current track is still downloading into its cache file.
    fn buffering(&self) -> bool {
        self.stream_progress
            .as_ref()
            .map(|progress| !progress.is_done())
            .unwrap_or(false)
    }

    fn on_ipc(&mut self, request: IpcRequest) {
        match request {
            IpcRequest::Enqueue { paths, play } => self.enqueue_paths(paths, play),
            IpcRequest::PlayPause => {
                self.player.toggle();
            }
            IpcRequest::Next => {
                self.on_player_command(PlayerCommand::Next);
            }
            IpcRequest::Prev => {
                self.on_player_command(PlayerCommand::Prev);
            }
            IpcRequest::Status => {}
            IpcRequest::Quit => self.quit = true,
        }
    }

    fn dispatch(&mut self, action: Action) {
        match action {
            Action::Player(command) => self.on_player_command(command),
            Action::PlayLocal(track) => self.play_local_selection(track),
            Action::Library(action) => self.on_library_action(action),
            Action::Provider(action) => self.on_provider_action(action),
            Action::Settings(edit) => self.on_settings_edit(edit),
            Action::SwitchTheme(name) => {
                self.state.set_theme(&name);
                self.config.ui.theme = name;
                self.save_config();
            }
            Action::Rescan => {
                if self.config.library.roots.is_empty() {
                    self.state.open_dialog(DialogState::add_library_root(
                        "",
                        self.config.library.min_duration_secs,
                    ));
                } else {
                    self.library.scan(self.config.library.roots.clone());
                    self.toast("开始扫描音乐库");
                }
            }
            Action::AddLibraryRoot(value) => self.add_library_root(&value),
            Action::Refresh => {
                // The search box's `Enter` on the local tab emits this action
                // (`mm-ui::keymap`), so the query has to reach the FTS index
                // instead of a plain redraw.
                if self.state.active_screen() == mm_ui::Screen::Search {
                    let query = self.state.search.query.clone();
                    self.search_local(&query);
                } else if shows_lyrics_page(self.state.screen) {
                    // `r` on the lyrics page refreshes the lyrics; the lyrics
                    // key handler emits Action::Refresh for all three aliases
                    // (Player, Lyrics and the merged NowPlaying page).
                    self.refresh_lyrics();
                } else {
                    self.refresh();
                }
            }
            Action::ExportShareCode => self.export_share_code(),
            Action::ImportShareCode(code) => self.import_share_code(&code),
            Action::SetSleepTimer(minutes) => self.set_sleep_timer(minutes),
            Action::ToggleStopAfterQueue => {
                // The settings editor already wrote the new value into the state snapshot.
                let enabled = self.state.config.playback.stop_after_queue;
                self.config.playback.stop_after_queue = enabled;
                // PART-01: a real engine-level stop at the end of the queue pass;
                // the user's Repeat mode is left untouched.
                self.player.set_stop_after_queue(enabled);
                self.state.refresh_settings_rows();
                self.toast(if enabled {
                    "队列结束即停：开"
                } else {
                    "队列结束即停：关"
                });
                self.save_config();
            }
            Action::SaveCustomPreset(name) => self.save_custom_preset(&name),
            Action::ApplyCustomPreset(id) => self.apply_custom_preset(&id),
            Action::DeleteCustomPreset(id) => self.delete_custom_preset(&id),
            Action::RenameCustomPreset(name) => self.rename_custom_preset(&name),
            Action::SubmitTagEdit(submission) => self.submit_tag_edit(*submission),
            Action::LyricsTrackOffset { delta_ms } => self.adjust_lyrics_track_offset(delta_ms),
            Action::ExportLyrics => self.export_current_lyrics(),
            Action::Login(action) => self.on_login_action(action),
            Action::PlaylistImport(action) => self.on_playlist_import_action(action),
            Action::Cast(action) => self.on_cast_action(action),
            Action::CheckUpdate => self.start_update_check(false),
            Action::Navigate(screen) => self.on_navigate(screen),
            // Mouse "取消" (and Esc the mouse never saw closed): the dialog is
            // still open here, so closing it is the whole side effect.
            Action::Back => self.cancel_dialog(),
            // Mouse "确定": the keyboard path already resolved the dialog in
            // `mm-ui`, the mouse path only reports the click, so this is the one
            // place that runs the confirmations (see `confirm_dialog`).
            Action::Confirm => self.confirm_dialog(),
            Action::ClearReference => self.clear_reference(),
            Action::ToggleHelp | Action::None => {}
            Action::Quit => self.quit = true,
        }
    }

    /// Execute the tag editor's validated submission (v0.3.0 M3-05).
    ///
    /// The modal stays open when the library rejects the edit so the typed
    /// values (and the inline error) are not lost; on success every view copy of
    /// the track is refreshed from the returned row and the library/playlists
    /// reload so albums, artists and search results reflect the new tags.
    fn submit_tag_edit(&mut self, submission: mm_ui::TagEditSubmission) {
        let edit = mm_library::TagEdit {
            title: submission.title,
            artist: submission.artist,
            album: submission.album,
            album_artist: submission.album_artist,
            track_no: submission.track_no,
            year: submission.year,
            genre: submission.genre,
            cover: match submission.cover {
                mm_ui::EditCover::Keep => mm_library::CoverEdit::Keep,
                mm_ui::EditCover::Remove => mm_library::CoverEdit::Remove,
                mm_ui::EditCover::File(path) => mm_library::CoverEdit::File(path),
            },
            lyrics: match submission.lyrics {
                mm_ui::EditLyrics::Keep => mm_library::LyricsEdit::Keep,
                mm_ui::EditLyrics::Clear => mm_library::LyricsEdit::Set(String::new()),
                mm_ui::EditLyrics::Set(text) => mm_library::LyricsEdit::Set(text),
            },
        };
        let id = mm_core::TrackId(submission.track_id);
        match self.library.edit_track_tags(id, edit) {
            Ok(updated) => {
                self.state.tag_editor = None;
                self.state.refresh_track_metadata(&updated);
                self.reload_library();
                self.reload_playlists();
                // Reload once more after the worker refresh so the edited row
                // (sort order, album groups, search) is the stored one.
                self.state.refresh_track_metadata(&updated);
                if self.config.library.index_embedded_lyrics {
                    // Keep the embedded-lyrics cache in sync with the edited file.
                    let _ = self.library.refresh_embedded_lyrics(updated.id);
                }
                self.toast(format!("标签已保存：{}", updated.title));
            }
            Err(err) => {
                let message = format!("保存标签失败：{err}");
                if let Some(editor) = self.state.tag_editor.as_mut() {
                    editor.error = Some(message.clone());
                }
                self.toast(message);
            }
        }
    }

    /// Save the typed library folders, point the watcher at them and start a
    /// scan. Invalid input reopens the dialog with the previous text intact.
    fn add_library_root(&mut self, raw: &str) {
        let roots: Vec<PathBuf> = raw
            .split([';', ','])
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(PathBuf::from)
            .collect();
        if roots.is_empty() {
            self.state.open_dialog(DialogState::add_library_root(
                raw,
                self.config.library.min_duration_secs,
            ));
            self.toast("请输入音乐目录");
            return;
        }
        if let Some(missing) = roots.iter().find(|path| !path.is_dir()) {
            self.state.open_dialog(DialogState::add_library_root(
                raw,
                self.config.library.min_duration_secs,
            ));
            self.toast(format!("目录不存在：{}", missing.display()));
            return;
        }
        self.config.library.roots = roots;
        let note = self.reapply_config();
        self.sync_library();
        self.save_config();
        self.library.scan(self.config.library.roots.clone());
        match note {
            Some(note) => self.toast(format!("开始扫描音乐库（{note}）")),
            None => self.toast("开始扫描音乐库"),
        }
    }

    /// Close the open dialog without accepting it (`取消`, `Esc` via mouse).
    fn cancel_dialog(&mut self) {
        if self.state.has_dialog() {
            self.state.close_dialog();
        }
    }

    /// Accept the open dialog and run exactly one side effect for it.
    ///
    /// `AppState::take_dialog_confirm` is the single dialog state machine: it
    /// clears `state.dialog` before returning, so the keyboard path (`Enter`,
    /// which calls the same method in `mm-ui`) and this one cannot both run the
    /// same quit / queue-clear / playlist-delete / backup-import.
    fn confirm_dialog(&mut self) {
        let actions = mm_ui::keymap::confirm_dialog(&mut self.state);
        for action in actions {
            if !action.is_none() {
                self.dispatch(action);
            }
        }
    }

    /// Drop the captured reference profile (the EQ screen's `清除参考` row).
    ///
    /// The UI clears its own copy before emitting [`Action::ClearReference`];
    /// the player owns the live chain, and `eq.json` must not resurrect the
    /// profile on the next start either.
    fn clear_reference(&mut self) {
        self.player.clear_reference();
        self.state.eq.settings.reference_profile = None;
        self.eq.reference_profile = None;
        self.persist_eq();
        self.toast("参考曲线已清除");
    }

    fn on_navigate(&mut self, screen: mm_ui::Screen) {
        match screen {
            mm_ui::Screen::Library
            | mm_ui::Screen::Home
            | mm_ui::Screen::Favorites
            | mm_ui::Screen::History
            | mm_ui::Screen::Playlists => {
                self.reload_library();
                self.on_navigate_v060(screen);
            }
            mm_ui::Screen::Online => self.sync_online_lists(),
            mm_ui::Screen::Search => {
                if self.state.search.tab == SearchTab::Local {
                    let query = self.state.search.query.clone();
                    self.search_local(&query);
                }
            }
            mm_ui::Screen::Settings => {}
            mm_ui::Screen::Account => self.on_navigate_v060(mm_ui::Screen::Account),
            _ => {}
        }
    }

    fn play_selection_queue(&mut self, tracks: Vec<Track>, start: usize, position_ms: u64) {
        let start = start.min(tracks.len().saturating_sub(1));
        if let Some(selected) = tracks.get(start)
            && selected.source == mm_core::SourceKind::Remote
        {
            if mm_ui::state::remote_track_of(selected).is_none() {
                self.toast("该在线曲目缺少有效的服务标识");
                return;
            }
            let index = tracks[..start]
                .iter()
                .filter_map(mm_ui::state::remote_track_of)
                .count();
            self.play_remote_queue(
                tracks
                    .iter()
                    .filter_map(mm_ui::state::remote_track_of)
                    .collect(),
                index,
            );
            if position_ms > 0 {
                self.defer_stream_seek(position_ms, SeekSource::Bucket);
            }
            return;
        }
        self.stop_fm_silent();
        self.stop_brush_silent();
        self.leave_remote_playback();
        let index = tracks[..start]
            .iter()
            .filter(|track| playable_local(track))
            .count();
        let queue = without_partial(tracks);
        let index = index.min(queue.len().saturating_sub(1));
        self.state.set_queue(queue.clone());
        self.state.queue_selection = index;
        if position_ms > 0 {
            self.player.play_queue_with_seek(queue, index, position_ms);
        } else {
            self.player.play_queue(queue, index);
        }
    }

    fn play_local_selection(&mut self, track: Track) {
        if !playable_local(&track) {
            return;
        }
        if !self.fm.is_active()
            && !self.brush.is_active()
            && !self.remote_control_active()
            && self.state.queue.iter().all(playable_local)
        {
            // Keep the player's shuffle order and back history for a local jump.
            let index = self
                .state
                .queue
                .iter()
                .position(|entry| entry.id == track.id && entry.path == track.path)
                .unwrap_or_else(|| {
                    self.player.enqueue(vec![track.clone()]);
                    self.state.queue.push(track);
                    self.state.queue.len() - 1
                });
            self.state.queue_selection = index;
            self.player.jump_to(index);
            return;
        }
        let mut queue = without_partial(self.state.queue.clone());
        let index = queue
            .iter()
            .position(|entry| entry.id == track.id && entry.path == track.path)
            .unwrap_or_else(|| {
                queue.push(track);
                queue.len() - 1
            });
        self.on_player_command(PlayerCommand::PlayQueue {
            tracks: queue,
            start: index,
        });
    }

    /// Apply the same repeat/shuffle transitions as the audio queue, including
    /// independent shuffling in the other repeat modes.
    fn set_repeat_mode(&mut self, repeat: RepeatMode) {
        if self.config.playback.repeat == RepeatMode::Shuffle {
            self.config.playback.shuffle = false;
        }
        self.config.playback.repeat = repeat;
        self.sync_playback_mode();
    }

    fn set_shuffle(&mut self, enabled: bool) {
        if !enabled && self.config.playback.repeat == RepeatMode::Shuffle {
            self.config.playback.repeat = RepeatMode::All;
        }
        self.config.playback.shuffle = enabled;
        self.sync_playback_mode();
    }

    fn sync_playback_mode(&mut self) {
        let playback = &mut self.config.playback;
        playback.shuffle |= playback.repeat == RepeatMode::Shuffle;
        self.state.config.playback.repeat = playback.repeat;
        self.state.config.playback.shuffle = playback.shuffle;
        self.state.repeat = playback.repeat;
        self.state.shuffle = playback.shuffle;
        self.player.set_repeat(playback.repeat);
        self.player.set_shuffle(playback.shuffle);
    }

    fn on_player_command(&mut self, command: PlayerCommand) {
        if self.route_cast_player_command(&command) {
            return;
        }
        match command {
            PlayerCommand::ApplyEq(settings) => {
                self.eq = *settings.clone();
                self.state.eq.settings = *settings.clone();
                self.player.apply_eq(*settings);
                self.persist_eq();
            }
            PlayerCommand::SwitchSource(path) => {
                self.library.scan(vec![path]);
                self.toast("正在切换曲库目录");
            }
            PlayerCommand::Load(track) if track.source == mm_core::SourceKind::Remote => {
                self.play_selection_queue(vec![track], 0, 0);
            }
            PlayerCommand::Load(track) => {
                self.stop_fm_silent();
                self.stop_brush_silent();
                self.leave_remote_playback();
                self.player.load(track);
            }
            PlayerCommand::JumpTo(index) => {
                if self.brush.is_active() || self.fm.is_active() {
                    let saved = if self.brush.is_active() {
                        self.state.online.brush = mm_ui::FmView::default();
                        self.brush.exit()
                    } else {
                        self.state.online.fm = mm_ui::FmView::default();
                        self.fm.exit()
                    };
                    self.state.online.loading = false;
                    self.restore_ordinary_queue(saved, Some(index));
                    return;
                }
                if self.remote_control_active() && !self.remote_queue.is_empty() {
                    let index = index.min(self.remote_queue.len() - 1);
                    self.remote_queue_index = index;
                    self.mirror_remote_queue();
                    let track = self.remote_queue[index].clone();
                    self.play_remote(track);
                    return;
                }
                self.leave_remote_playback();
                self.player.send(PlayerCommand::JumpTo(index));
            }
            PlayerCommand::Next => {
                if self.fm.is_active() {
                    self.advance_fm();
                    return;
                }
                if self.brush.is_active() {
                    self.advance_brush();
                    return;
                }
                if self.remote_control_active() && !self.remote_queue.is_empty() {
                    self.remote_step(true);
                    return;
                }
                self.leave_remote_playback();
                self.player.next();
            }
            PlayerCommand::Prev => {
                if self.brush.is_active() {
                    if let Some(current) = self.brush.current().cloned() {
                        self.start_brush_track(current);
                    }
                    return;
                }
                if self.fm.is_active() {
                    if let Some(current) = self.fm.current().cloned() {
                        self.start_fm_track(current);
                    }
                    return;
                }
                if self.remote_control_active() && !self.remote_queue.is_empty() {
                    self.remote_step(false);
                    return;
                }
                self.leave_remote_playback();
                self.player.prev();
            }
            PlayerCommand::RemoveAt(index) if self.ordinary_remote_queue_active() => {
                self.remove_remote_at(index);
            }
            PlayerCommand::Move { from, to } if self.ordinary_remote_queue_active() => {
                self.move_remote(from, to);
            }
            PlayerCommand::ClearQueue => {
                self.stop_fm_silent();
                self.stop_brush_silent();
                self.leave_remote_playback();
                self.player.send(PlayerCommand::ClearQueue);
            }
            PlayerCommand::Stop => {
                self.stop_fm_silent();
                self.stop_brush_silent();
                self.leave_remote_playback();
                self.player.send(PlayerCommand::Stop);
            }
            // Seeking inside a file that is still being written would silently
            // do nothing (or seek past the buffered bytes): say so instead.
            PlayerCommand::Seek(position) => {
                if self.buffering() {
                    self.toast("缓冲中，暂不能跳转");
                } else {
                    self.player.seek(position);
                }
            }
            PlayerCommand::SeekBy(delta) => {
                if self.buffering() {
                    self.toast("缓冲中，暂不能跳转");
                } else {
                    self.player.seek_by(delta);
                }
            }
            // A `.part` file belongs to a download thread; queueing it would let
            // the gapless/crossfade preload open a second reader on it.
            PlayerCommand::PlayQueue { tracks, start } => {
                self.play_selection_queue(tracks, start, 0)
            }
            PlayerCommand::PlayQueueWithSeek {
                tracks,
                start,
                position_ms,
            } => self.play_selection_queue(tracks, start, position_ms),
            // The audio thread only holds the current cache file during online
            // playback. Inserting a local track there would bypass the visible queue.
            PlayerCommand::Enqueue(_)
            | PlayerCommand::InsertNext(_)
            | PlayerCommand::InsertAt { .. }
                if self.remote_control_active()
                    || self.ordinary_remote_queue_active()
                    || self.fm.is_active()
                    || self.brush.is_active() =>
            {
                self.toast("在线队列无法加入本地曲目，请先播放一首本地歌曲");
            }
            PlayerCommand::Enqueue(tracks) => {
                self.player.enqueue(without_partial(tracks));
            }
            PlayerCommand::InsertAt { index, tracks } => {
                self.player.insert_at(index, without_partial(tracks));
            }
            // The player only promises `next` when shuffle is off: with shuffle
            // on, `queue.insert_next` appends to the shuffle tail, so the toast
            // must not claim it plays next.
            PlayerCommand::InsertNext(tracks) => {
                self.toast(if self.state.shuffle {
                    "已加入播放队列（随机播放中，不保证下一首）"
                } else {
                    "已插入下一首"
                });
                self.player
                    .send(PlayerCommand::InsertNext(without_partial(tracks)));
            }
            // The `r` key and the player-bar loop button both arrive here, so the
            // chosen mode has to reach config.toml or it would silently reset on
            // the next start.
            PlayerCommand::SetRepeat(mode) => {
                self.set_repeat_mode(mode);
                self.state.refresh_settings_rows();
                self.toast(format!("循环模式：{}", mm_ui::state::repeat_label(mode)));
                self.save_config();
            }
            PlayerCommand::SetShuffle(shuffle) => {
                self.set_shuffle(shuffle);
                self.state.refresh_settings_rows();
                self.save_config();
            }
            // A volume change is a user preference: keep config.toml (and the
            // Config snapshot the settings screen reads) in step, otherwise a
            // restart without a restored queue fell back to the stale value.
            PlayerCommand::SetVolume(volume) => {
                let volume = if volume.is_finite() {
                    volume.clamp(0.0, 1.0)
                } else {
                    self.state.now.volume
                };
                self.config.audio.volume = volume;
                self.state.config.audio.volume = volume;
                self.state.now.volume = volume;
                self.player.send(PlayerCommand::SetVolume(volume));
            }
            // FIX-03: pressing play while the recovery state machine is in its
            // terminal error state retries the current online track instead of
            // silently doing nothing.
            PlayerCommand::Play | PlayerCommand::Toggle if self.stream_recovery.in_error() => {
                self.manual_retry_stream();
            }
            other => {
                self.player.send(other);
            }
        }
    }

    /// Forget online-playback state when the user chooses local playback, so a
    /// slow resolve/download that finishes later cannot hijack what is playing.
    fn leave_remote_playback(&mut self) {
        self.pause_on_load = None;
        self.pending_remote = None;
        self.remote_now = None;
        self.current_remote_id = None;
        self.stream_key = None;
        self.stream_attempt = None;
        self.stream_progress = None;
        self.audition_secs = None;
        self.remote_queue.clear();
        self.remote_queue_index = 0;
        // FIX-03/FIX-05: leaving online playback invalidates every recovery /
        // deferred-seek piece of state so a late refetch answer can never
        // affect the next online track.
        self.recovery_inflight = false;
        self.recovery_target = None;
        self.recovery_deadline_ms = None;
        self.pending_stream_seek = None;
        self.last_recovery_playing = false;
        self.stream_recovery = StreamRecovery::new(self.recovery_config());
        let tracking_matches = self.resume_ui_context.as_ref().map(|ctx| ctx.storage_key())
            == self
                .resume_context
                .as_ref()
                .map(|ctx| ctx.context.storage_key());
        if !tracking_matches {
            self.resume_context = None;
            self.resume_tracker.clear();
        }
        if self.state.online.message.is_some() {
            self.state.online.message = None;
        }
    }

    fn on_library_action(&mut self, action: LibraryAction) {
        match action {
            LibraryAction::LoadPlaylists => self.reload_playlists(),
            LibraryAction::LoadListeningStats => self.load_listening_stats(),
            LibraryAction::ExportListeningStats { json } => self.export_listening_stats(json),
            LibraryAction::LoadPlaylistTracks(id) => self.open_playlist(id),
            LibraryAction::CreatePlaylist(name) => match self.library.create_playlist(&name) {
                Ok(_) => {
                    self.toast(format!("已创建歌单：{name}"));
                    self.reload_playlists();
                }
                Err(err) => self.toast(format!("创建歌单失败：{err}")),
            },
            LibraryAction::AddToPlaylist { track, playlist } => {
                match self.library.add_to_playlist_checked(playlist, track) {
                    Ok(()) => {
                        let playlist_id = playlist;
                        let name = self
                            .state
                            .library
                            .playlists
                            .iter()
                            .find(|item| item.id == playlist_id)
                            .map(|item| item.name.clone());
                        match name {
                            Some(name) => self.toast(format!("已加入歌单：{name}")),
                            None => self.toast("已加入歌单"),
                        }
                        self.reload_playlists();
                    }
                    Err(err) => self.toast(format!("加入歌单失败：{err}")),
                }
            }
            LibraryAction::RemoveUnsupportedFromIndex => {
                match self.library.remove_unsupported_from_index() {
                    Ok(0) => self.toast("没有格式不支持的曲目需要移出索引"),
                    Ok(removed) => {
                        self.toast(format!(
                            "已移出 {removed} 首格式不支持曲目的索引（未删除磁盘文件）"
                        ));
                        self.reload_library();
                        self.refresh();
                    }
                    Err(err) => self.toast(format!("移出索引失败：{err}")),
                }
            }
            LibraryAction::ExportPlaylist { playlist, path } => {
                let name = self
                    .library
                    .playlists()
                    .ok()
                    .and_then(|lists| lists.into_iter().find(|p| p.id == playlist).map(|p| p.name))
                    .unwrap_or_else(|| format!("playlist-{playlist}"));
                let target = path.unwrap_or_else(|| {
                    let safe: String = name
                        .chars()
                        .map(|c| {
                            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                                '_'
                            } else {
                                c
                            }
                        })
                        .collect();
                    self.paths
                        .root()
                        .join("playlists-export")
                        .join(format!("{safe}.m3u8"))
                });
                match self.library.export_playlist_file(playlist, target, false) {
                    Ok(report) => self.toast(report.summary()),
                    Err(err) => self.toast(format!("导出歌单失败：{err}")),
                }
            }
            LibraryAction::ImportPlaylist(path) => match self.library.import_playlist_file(path) {
                Ok(report) => {
                    self.toast(report.summary());
                    for detail in report.missing_details.iter().take(3) {
                        tracing::info!(entry = %detail.entry, reason = %detail.reason, "playlist import missing entry");
                    }
                    // New files may have been indexed and the new playlist must
                    // appear in the sidebar / playlists tab at once.
                    self.refresh();
                }
                Err(err) => self.toast(format!("导入歌单失败：{err}")),
            },
            LibraryAction::RemoveFromPlaylist { track, playlist } => {
                match self.library.remove_from_playlist_checked(playlist, track) {
                    Ok(()) => {
                        self.toast("已从歌单移除");
                        self.reload_playlists();
                    }
                    Err(err) => self.toast(format!("移除失败：{err}")),
                }
            }
            LibraryAction::MovePlaylistItem {
                playlist,
                track,
                from,
                to,
            } => {
                match self
                    .library
                    .move_playlist_item_checked(playlist, track, from, to)
                {
                    Ok(()) => {
                        self.reload_playlists();
                        self.toast("已调整歌单顺序");
                    }
                    Err(err) => {
                        self.toast(format!("调整歌单顺序失败：{err}"));
                        // Re-read the persisted order so the optimistic UI move is
                        // rolled back if the database rejected it.
                        self.reload_playlists();
                    }
                }
            }
            LibraryAction::ToggleFavorite(track) => {
                match self.library.toggle_favorite_checked(track) {
                    Ok(state) => {
                        self.toast(if state {
                            "已收藏"
                        } else {
                            "已取消收藏"
                        });
                        self.reload_library();
                    }
                    Err(err) => self.toast(format!("收藏失败：{err}")),
                }
            }
            LibraryAction::DeletePlaylist(id) => match self.library.delete_playlist(id) {
                Ok(()) => {
                    self.toast("歌单已删除");
                    self.reload_playlists();
                }
                Err(err) => self.toast(format!("删除歌单失败：{err}")),
            },
            LibraryAction::RenamePlaylist { id, name } => {
                match self.library.rename_playlist(id, &name) {
                    Ok(()) => {
                        self.toast(format!("歌单已重命名为：{name}"));
                        self.reload_playlists();
                    }
                    Err(err) => self.toast(format!("重命名歌单失败：{err}")),
                }
            }
            LibraryAction::SetRating { track, stars } => {
                match self.library.set_rating_checked(track.clone(), stars) {
                    Ok(()) => self.state.set_track_rating(&track, stars),
                    Err(err) => self.toast(format!("评分失败：{err}")),
                }
            }
            LibraryAction::ExportBackup => {
                match self.library.export_backup_with(self.config.clone()) {
                    Ok(path) => self.toast(format!("备份已写入 {}", path.display())),
                    Err(err) => self.toast(format!("备份失败：{err}")),
                }
            }
            LibraryAction::ImportBackup(path) => match self.library.import_backup_with(path) {
                Ok(outcome) => {
                    let report = outcome.report;
                    let mut summary = format!(
                        "恢复完成：{} 个歌单，{} 首关联，{} 首未找到，{} 个收藏，{} 条历史，{} 项评分",
                        report.playlists,
                        report.tracks_linked,
                        report.missing,
                        report.favorites,
                        report.history,
                        report.ratings
                    );
                    let mut config_changed = false;
                    if let Some(settings) = &outcome.settings {
                        match mm_core::config_export::import_settings(&mut self.config, settings) {
                            Ok(()) => {
                                config_changed = true;
                                summary.push_str("；设置已恢复");
                            }
                            Err(err) => summary.push_str(&format!("；设置未恢复：{err}")),
                        }
                    }
                    if !outcome.roots.is_empty() {
                        let roots: Vec<PathBuf> = outcome
                            .roots
                            .iter()
                            .map(|root| PathBuf::from(root.trim()))
                            .filter(|root| !root.as_os_str().is_empty())
                            .collect();
                        if !roots.is_empty() {
                            self.config.library.roots = roots;
                            config_changed = true;
                            summary.push_str(&format!(
                                "；扫描根目录 {} 个",
                                self.config.library.roots.len()
                            ));
                        }
                    }
                    // PART-12: backup v2 deliberately excludes machine-local
                    // caches/effects; tell the user what still has to be
                    // rebuilt or reconfigured on this machine after restoring.
                    summary.push_str(
                        "；需重建：曲库索引、封面缓存、EQ/音效、空间 IR 与外部 DSP 插件（备份不含，按本机重新配置）",
                    );
                    if config_changed {
                        // Push the restored settings/roots into the live
                        // subsystems (theme, keymap, player, library worker,
                        // watcher, settings rows) and persist config.toml.
                        let watch = self.reapply_config();
                        self.save_config();
                        self.toast_with_note(&summary, watch);
                    } else {
                        self.toast(summary);
                    }
                    // Playlists, favourites, ratings and history all moved.
                    self.refresh();
                }
                Err(err) => self.toast(format!("恢复失败：{err}")),
            },
        }
    }

    fn on_provider_action(&mut self, action: ProviderAction) {
        match action {
            ProviderAction::Search(query) => self.provider_search(query, 1, false),
            ProviderAction::PlayTrack(track) => self.play_remote_queue(vec![track], 0),
            ProviderAction::PlayRemoteQueue { tracks, start } => {
                self.play_remote_queue(tracks, start);
            }
            ProviderAction::EnqueueTrack(track) => self.enqueue_remote(track),
            ProviderAction::LoadAlbum(id) => self.load_album(id),
            ProviderAction::LoadPlaylist(id) => self.load_playlist(id),
            ProviderAction::LoadRank(id) => self.load_rank(id),
            ProviderAction::LoadRanks => self.load_ranks(),
            ProviderAction::LoadUserPlaylists => self.load_user_playlists(),
            ProviderAction::LoadLikedPlaylist => self.load_liked_playlist(),
            ProviderAction::OpenPlaylist(id) => {
                self.focus_online_screen();
                self.load_playlist(id);
            }
            ProviderAction::OpenAlbum(id) => {
                self.focus_online_screen();
                self.load_album(id);
            }
            ProviderAction::OpenArtist(id) => {
                self.focus_online_screen();
                self.load_artist(id);
            }
            ProviderAction::LoadArtists => self.load_artists(),
            ProviderAction::LoadAlbums => self.load_albums(),
            ProviderAction::LoadRecommendedPlaylists => self.load_recommended_playlists(),
            ProviderAction::LoadRecommendedSongs => self.load_recommended_songs(),
            ProviderAction::LoadDaily => self.load_daily(),
            ProviderAction::FmStart => self.start_fm(),
            ProviderAction::FmNext => self.advance_fm(),
            ProviderAction::FmLike(track) => self.toggle_like(track),
            ProviderAction::FmTrash(track) => self.fm_trash(track),
            ProviderAction::FmExit => self.exit_fm(),
            ProviderAction::LoadCloud { page } => self.load_cloud(page),
            ProviderAction::LoadPurchased { page, albums } => self.load_purchased(page, albums),
            ProviderAction::LoadFreeListen { page } => self.load_free_listen(page),
            ProviderAction::BrushStart => self.start_brush(),
            ProviderAction::BrushNext => self.advance_brush(),
            ProviderAction::BrushSkip => self.skip_brush(),
            ProviderAction::BrushExit => self.exit_brush(),
            ProviderAction::ToggleLike(track) => self.toggle_like(track),
            ProviderAction::OpenComments(track) => self.open_comments(track),
            ProviderAction::LoadComments {
                track_id,
                mixsongid: _,
                sort,
                page,
            } => self.load_comments(track_id, sort, page),
            ProviderAction::LoadCommentReplies {
                mixsongid,
                special_id,
                tid,
                page,
            } => self.load_comment_replies(mixsongid, special_id, tid, page),
            ProviderAction::OpenMv(track) => self.open_mv(track),
            ProviderAction::LoadMvDetail(id) => self.load_mv_detail(id),
            ProviderAction::OpenUrl(url) => self.open_url(&url),
            ProviderAction::CopyText(text) => self.copy_text(&text),
            ProviderAction::LyricsSearchClosed => {}
            ProviderAction::SearchLyrics { title, artist } => {
                self.search_lyrics_candidates(&title, &artist);
            }
            ProviderAction::PreviewLyrics {
                id,
                accesskey,
                format,
            } => self.preview_lyric_candidate(&id, &accesskey, &format),
            ProviderAction::ApplyLyricChoice {
                id,
                accesskey,
                format,
                title,
                artist,
                duration_ms,
                target_track_key,
                pref_key,
                generation,
            } => self.apply_lyric_choice(
                &id,
                &accesskey,
                &format,
                &title,
                &artist,
                duration_ms,
                &target_track_key,
                &pref_key,
                generation,
            ),
            ProviderAction::RestoreAutoLyrics => self.restore_auto_lyrics(),
            ProviderAction::ResumeBucket => self.resume_current_bucket(),
            ProviderAction::NextPage => {
                if !self.state.search.loading
                    && self.state.search.has_more
                    && !self.search_query.is_empty()
                {
                    let page = self.search_page + 1;
                    let query = self.search_query.clone();
                    self.provider_search(query, page, true);
                }
            }
            ProviderAction::PrevPage => {
                if !self.state.search.loading
                    && self.search_page > 1
                    && !self.search_query.is_empty()
                {
                    let page = self.search_page - 1;
                    let query = self.search_query.clone();
                    self.provider_search(query, page, false);
                }
            }
        }
    }

    fn on_settings_edit(&mut self, edit: SettingsEdit) {
        match edit {
            SettingsEdit::Set(key, value) => self.apply_setting(key, &value),
            // A reset rewrites `self.config`; nothing reads the config file on
            // its own, so every live owner has to be handed the new values —
            // including the parts a section reset leaves untouched (they simply
            // did not move).
            SettingsEdit::Reset => {
                self.config = Config::default();
                let watch = self.reapply_config();
                self.save_config();
                self.toast_with_note("设置已重置", watch);
            }
            SettingsEdit::ResetSection(section) => {
                AppState::reset_section(&mut self.config, section);
                let watch = self.reapply_config();
                self.save_config();
                self.toast_with_note(&format!("{} 已重置", section.title()), watch);
            }
            SettingsEdit::Save => {
                self.save_config();
                self.persist_eq();
                self.toast("设置已保存");
            }
        }
    }

    /// Recovery policy derived from the current audio settings.
    fn recovery_config(&self) -> RecoveryConfig {
        RecoveryConfig {
            auto_next_on_stream_error: self.config.audio.auto_next_on_stream_error,
            ..RecoveryConfig::default()
        }
    }

    /// Path of the selected spatial IR preset, when one is selected.
    fn selected_spatial_ir(&self) -> Option<PathBuf> {
        let selected = self.config.spatial.selected.trim();
        if selected.is_empty() {
            return None;
        }
        self.config
            .spatial
            .presets
            .iter()
            .find(|preset| preset.name == selected)
            .map(|preset| preset.path.clone())
    }

    /// Push spatial-effect settings (and the selected IR path) to the player.
    fn apply_spatial_to_player(&mut self) {
        let ir_path = self.selected_spatial_ir();
        self.player
            .apply_spatial(self.config.spatial.clone(), ir_path);
    }

    /// Validate and load (or unload) the configured external DSP provider.
    /// Returns false when validation failed (the caller disables the setting).
    ///
    /// FIX-08: the actual enabled state is decided by the `ExternalDspLoaded` /
    /// `ExternalDspFailed` event carrying the matching `request_id`; a stale
    /// event from an earlier toggle/provider switch is ignored.
    fn apply_external_dsp(&mut self) -> bool {
        self.dsp_request_id = self.dsp_request_id.wrapping_add(1);
        let request_id = self.dsp_request_id;
        if !self.config.dsp.enabled || self.config.dsp.provider.trim().is_empty() {
            self.dsp_pending = None;
            self.dsp_active_path = None;
            self.player.apply_external_dsp(None, request_id);
            return true;
        }
        let path = mm_dsp_host::resolve_provider_path(self.paths.root(), &self.config.dsp.provider);
        let inspection = mm_dsp_host::inspect_provider(&path);
        if !inspection.ok {
            let message = inspection.error.unwrap_or_else(|| "未知错误".to_string());
            self.toast(format!("外部 DSP 插件不可用：{message}"));
            self.dsp_pending = None;
            self.dsp_active_path = None;
            self.player.apply_external_dsp(None, request_id);
            return false;
        }
        self.dsp_pending = Some(path.clone());
        self.dsp_active_path = None;
        self.player.apply_external_dsp(Some(path), request_id);
        self.toast("正在加载外部 DSP…");
        true
    }

    /// Push `self.config` into every live subsystem, which is what makes a
    /// reset (or a section reset) take effect instead of only being written out.
    ///
    /// The keymap is rebuilt from `config.keys` — the `Keys` section reset is
    /// nothing but dropped overrides, so a stale `Keymap` would keep the old
    /// chords. `apply_config` carries the theme (`theme_name` + `Theme::load`),
    /// the toggles and the settings rows, and the player holds its own copy of
    /// volume/speed/repeat/shuffle/normalization. `restart_watch` re-points the
    /// directory watcher: `library.watch`/`library.roots` may just have changed,
    /// and a watcher left on the old roots keeps indexing the old folders.
    ///
    /// Returns the watcher's failure note, so a caller that has a message of its
    /// own can keep both on screen.
    fn reapply_config(&mut self) -> Option<String> {
        self.keymap = Keymap::from_config(&self.config.keys);
        self.state.apply_config(&self.config);
        if let Err(err) = crate::term::set_mouse_capture(self.config.ui.mouse) {
            tracing::warn!("cannot toggle mouse capture: {err}");
        }
        if self.config.playback.sleep_timer_min == 0 {
            self.state.clear_sleep_timer();
        } else if self.state.sleep_deadline_ms.is_none() {
            self.state
                .set_sleep_timer(Some(self.config.playback.sleep_timer_min));
        }
        // A reset may have moved lyrics.script / lyrics.offsetMs: rebuild the
        // visible document from the untouched one, like the settings rows do.
        self.apply_lyrics_settings();
        // Same for provider.*: a section reset must take effect now, not on the
        // next launch.
        self.sync_provider();
        self.player.set_volume(self.config.audio.volume);
        self.player.set_speed(self.config.playback.speed);
        self.sync_playback_mode();
        self.player
            .set_stop_after_current(self.config.playback.sleep_stop_after_current);
        self.player
            .set_stop_after_queue(self.config.playback.stop_after_queue);
        self.player
            .set_normalization(self.config.audio.normalization_gain);
        // audio.sampleRate / bufferMs / exclusive / crossfadeMs / gapless may
        // have been reset too; the device row is re-applied last so it wins.
        self.player.set_audio_settings(self.config.audio.clone());
        self.player.set_device(self.config.audio.device.clone());
        self.apply_spatial_to_player();
        let _ = self.apply_external_dsp();
        self.sync_media_sessions();
        // library.* (filters, symlinks, prune, ...) is reset with its section.
        self.sync_library();
        self.restart_watch()
    }

    fn apply_setting(&mut self, key: SettingsKey, value: &str) {
        match key {
            SettingsKey::OutputDevice => {
                // The Settings row displays None as the editable text "自动";
                // committing it unchanged must keep the auto sentinel instead
                // of turning it into a literal device named 自动.
                let device = parse_output_device(value);
                self.config.audio.device = device.clone();
                self.player.set_device(device);
            }
            SettingsKey::SampleRate => {
                // The 采样率 row's first choice is 自动 ("follow the device"):
                // it means `None`, not a 48 kHz override. Parsing "自动" as a
                // number used to fall back to the current/48 000 value, so
                // choosing 自动 silently forced 48 kHz on the next start.
                let rate = match value.trim() {
                    "" | "自动" | "auto" => None,
                    other => Some(
                        num_u32(other, self.config.audio.sample_rate.unwrap_or(48_000))
                            .clamp(8_000, 384_000),
                    ),
                };
                self.config.audio.sample_rate = rate;
                self.player.set_audio_settings(self.config.audio.clone());
            }
            SettingsKey::BufferMs => {
                self.config.audio.buffer_ms =
                    num_u32(value, self.config.audio.buffer_ms).clamp(10, 500);
                self.player.set_audio_settings(self.config.audio.clone());
            }
            SettingsKey::Exclusive => {
                self.config.audio.exclusive = truthy(value);
                self.player.set_audio_settings(self.config.audio.clone());
            }
            SettingsKey::CrossfadeMs => {
                self.config.audio.crossfade_ms =
                    num_u32(value, self.config.audio.crossfade_ms).min(12_000);
                self.player.set_audio_settings(self.config.audio.clone());
            }
            SettingsKey::Gapless => {
                self.config.audio.gapless = truthy(value);
                self.player.set_audio_settings(self.config.audio.clone());
            }
            SettingsKey::DitherOutput => {
                self.config.audio.dither_output = truthy(value);
                // The output dither toggle lives in the chain, not in a stream
                // field: push the new snapshot so it applies without a restart.
                self.player.set_audio_settings(self.config.audio.clone());
            }
            SettingsKey::NormalizationGain => {
                self.config.audio.normalization_gain = value.trim().parse().ok();
                // Live: the player multiplies it with the track's ReplayGain gain
                // in the callback, so no stream rebuild is needed.
                self.player
                    .set_normalization(self.config.audio.normalization_gain);
            }
            SettingsKey::Speed => {
                let speed = num_f32(value, self.config.playback.speed).clamp(0.1, 5.0);
                self.config.playback.speed = speed;
                self.player.set_speed(speed);
            }
            SettingsKey::Repeat => self.set_repeat_mode(parse_repeat(value)),
            SettingsKey::Shuffle => self.set_shuffle(truthy(value)),
            SettingsKey::SmtcEnabled
            | SettingsKey::MprisEnabled
            | SettingsKey::UpdateCheckOnStart
            | SettingsKey::CastMuteLocal
            | SettingsKey::CastRememberDevice
            | SettingsKey::CastDefaultVolume
            | SettingsKey::CastDiscoverTimeout => self.handle_v060_setting(key, value),
            SettingsKey::ResumeOnStart => self.config.playback.resume_on_start = truthy(value),
            SettingsKey::RememberPosition => self.config.playback.remember_position = truthy(value),
            SettingsKey::StopAfterQueue => {
                let on = truthy(value);
                self.config.playback.stop_after_queue = on;
                self.state.set_stop_after_queue(on);
                // PART-01: engine-level stop; never rewrites the Repeat mode.
                self.player.set_stop_after_queue(on);
            }
            SettingsKey::SleepStopAfterCurrent => {
                let on = truthy(value);
                self.config.playback.sleep_stop_after_current = on;
                self.state.config.playback.sleep_stop_after_current = on;
                self.player.set_stop_after_current(on);
                self.toast(if on {
                    "本首结束后停止：开"
                } else {
                    "本首结束后停止：关"
                });
            }
            SettingsKey::SleepTimerMin => {
                let minutes = num_u32(value, self.config.playback.sleep_timer_min);
                self.config.playback.sleep_timer_min = minutes;
                self.state.set_sleep_timer((minutes > 0).then_some(minutes));
            }
            SettingsKey::ScanRoots => {
                self.config.library.roots = value
                    .split([';', ','])
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .map(PathBuf::from)
                    .collect();
                self.sync_library();
                self.sync_watch();
            }
            SettingsKey::Watch => {
                self.config.library.watch = truthy(value);
                self.sync_library();
                self.sync_watch();
            }
            SettingsKey::ScanOnStart => {
                self.config.library.scan_on_start = truthy(value);
                self.sync_library();
            }
            SettingsKey::FollowSymlinks => {
                self.config.library.follow_symlinks = truthy(value);
                self.sync_library();
            }
            SettingsKey::IgnoreHidden => {
                self.config.library.ignore_hidden = truthy(value);
                self.sync_library();
            }
            SettingsKey::MinDurationSecs => {
                self.config.library.min_duration_secs =
                    num_u32(value, self.config.library.min_duration_secs);
                self.sync_library();
            }
            SettingsKey::Extensions => {
                let (extensions, rejected, notice) = mm_ui::state::parse_extensions_checked(value);
                self.config.library.extensions = extensions;
                if let Some(message) = notice {
                    // The Settings editor normally filters rejected tokens before
                    // they arrive here; this covers config/import paths too.
                    tracing::warn!(
                        rejected = ?rejected,
                        "unsupported scan extensions rejected"
                    );
                    self.toast(message);
                }
                self.sync_library();
                self.sync_watch();
            }
            SettingsKey::PruneMissing => {
                self.config.library.prune_missing = truthy(value);
                self.sync_library();
            }
            SettingsKey::IndexEmbeddedLyrics => {
                let on = truthy(value);
                self.config.library.index_embedded_lyrics = on;
                self.state.config.library.index_embedded_lyrics = on;
                self.sync_library();
                if on {
                    if let Err(err) = self.library.reindex_embedded_lyrics_async() {
                        tracing::warn!(error = %err, "cannot queue embedded lyrics reindex");
                    }
                    self.toast("索引内嵌歌词：开（后台建立缓存，随后读取优先查库）");
                } else {
                    self.toast("索引内嵌歌词：关（改为按需读取文件）");
                }
            }
            SettingsKey::Theme => {
                self.state.set_theme(value);
                self.config.ui.theme = value.to_string();
            }
            SettingsKey::TickMs => {
                self.config.ui.tick_ms = num_u64(value, self.config.ui.tick_ms).max(16)
            }
            SettingsKey::Spectrum => {
                self.config.ui.spectrum = truthy(value);
                self.state.show_spectrum = self.config.ui.spectrum;
            }
            SettingsKey::CoverMode => {
                self.config.ui.cover_mode = value.to_string();
                // Re-pick the terminal image protocol right away instead of on
                // the next start.
                self.state.apply_cover_mode(value);
            }
            SettingsKey::ShowHints => {
                self.config.ui.show_hints = truthy(value);
                self.state.show_hints = self.config.ui.show_hints;
            }
            SettingsKey::Sidebar => {
                self.config.ui.sidebar = truthy(value);
                self.state.show_sidebar = self.config.ui.sidebar;
            }
            SettingsKey::ScrollLines => {
                self.config.ui.scroll_lines =
                    num_u64(value, self.config.ui.scroll_lines as u64).max(1) as usize
            }
            SettingsKey::RestoreScreen => self.config.ui.restore_screen = truthy(value),
            SettingsKey::EqCurve => {
                self.config.ui.eq_curve = truthy(value);
                self.state.eq_curve = self.config.ui.eq_curve;
            }
            SettingsKey::Sort => {
                if let Some(sort) = mm_core::SortKey::parse(value) {
                    self.config.ui.sort = sort;
                    self.state.library.sort = sort;
                    self.state.library.sort_desc = false;
                    self.state.library.apply_sort();
                    self.reload_library();
                }
            }
            SettingsKey::Mouse => {
                self.config.ui.mouse = truthy(value);
                if let Err(err) = crate::term::set_mouse_capture(self.config.ui.mouse) {
                    tracing::warn!("cannot toggle mouse capture: {err}");
                }
            }
            SettingsKey::StartScreen => self.config.ui.start_screen = value.to_string(),
            SettingsKey::LyricsOffsetMs => {
                self.config.lyrics.offset_ms =
                    num_i64(value, i64::from(self.config.lyrics.offset_ms)) as i32;
                // The offset is read at lookup time, so the current lyrics shift
                // on the next frame without reloading the document.
                self.apply_lyrics_settings();
            }
            SettingsKey::LyricsScript => {
                self.config.lyrics.script = parse_script(value);
                // Re-derived from the untouched document: switching back to
                // “原文” always restores the original characters.
                self.apply_lyrics_settings();
            }

            SettingsKey::ShowTranslation => {
                self.config.lyrics.show_translation = truthy(value);
                self.state.show_translation = self.config.lyrics.show_translation;
            }
            SettingsKey::Karaoke => self.config.lyrics.karaoke = truthy(value),
            SettingsKey::PreferEmbedded => self.config.lyrics.prefer_embedded = truthy(value),
            SettingsKey::ScanSidecar => self.config.lyrics.scan_sidecar = truthy(value),
            SettingsKey::FetchOnlineLyrics => self.config.lyrics.fetch_online = truthy(value),
            SettingsKey::SaveOnlineLyrics => self.config.lyrics.save_online = truthy(value),
            SettingsKey::NaturalTransition => {
                self.config.audio.natural_transition = truthy(value);
                self.player.set_audio_settings(self.config.audio.clone());
            }
            SettingsKey::NaturalTransitionMs => {
                self.config.audio.natural_transition_ms =
                    num_u32(value, self.config.audio.natural_transition_ms).min(12_000);
                self.player.set_audio_settings(self.config.audio.clone());
            }
            SettingsKey::StartFadeMs => {
                self.config.audio.start_fade_ms =
                    num_u32(value, self.config.audio.start_fade_ms).min(2_000);
                self.player.set_audio_settings(self.config.audio.clone());
            }
            SettingsKey::PauseFadeMs => {
                self.config.audio.pause_fade_ms =
                    num_u32(value, self.config.audio.pause_fade_ms).min(500);
                self.player.set_audio_settings(self.config.audio.clone());
            }
            SettingsKey::AutoNextOnStreamError => {
                self.config.audio.auto_next_on_stream_error = truthy(value);
                self.stream_recovery = StreamRecovery::new(self.recovery_config());
                self.player.set_audio_settings(self.config.audio.clone());
                self.toast(if self.config.audio.auto_next_on_stream_error {
                    "流缓冲失败后自动下一首：开"
                } else {
                    "流缓冲失败后自动下一首：关"
                });
            }
            SettingsKey::ShowRomanization => {
                self.config.lyrics.show_romanization = truthy(value);
                self.state.show_romanization = self.config.lyrics.show_romanization;
            }
            SettingsKey::FilterRegex => match mm_lyrics::compile_filter_regex(value) {
                Ok(regex) => {
                    self.config.lyrics.filter_regex = value.trim().to_string();
                    self.apply_lyrics_settings();
                    if regex.is_some() {
                        self.toast("歌词过滤正则已更新".to_string());
                    } else {
                        self.toast("已关闭歌词过滤".to_string());
                    }
                }
                Err(message) => {
                    self.toast(format!("保存失败：{message}"));
                    self.state.refresh_settings_rows();
                    return;
                }
            },
            SettingsKey::LyricsTheme => {
                let theme = match value.trim() {
                    "high-contrast" | "warm" | "mono" => value.trim(),
                    "theme" => "theme",
                    _ => "theme",
                };
                self.config.lyrics.theme = theme.to_string();
                self.toast(format!("歌词配色：{theme}"));
            }
            SettingsKey::SpatialEnabled => {
                self.config.spatial.enabled = truthy(value);
                self.apply_spatial_to_player();
                self.toast(if self.config.spatial.enabled {
                    "空间音效：开（本地 IR 卷积）"
                } else {
                    "空间音效：关（与内置 31 段链逐位等价）"
                });
            }
            SettingsKey::SpatialWetPercent => {
                self.config.spatial.wet_percent =
                    num_f32(value, self.config.spatial.wet_percent).clamp(0.0, 100.0);
                self.apply_spatial_to_player();
            }
            SettingsKey::SpatialPreset => {
                let selection = value.trim();
                if selection.is_empty() || selection == "无" {
                    self.config.spatial.selected.clear();
                } else if self
                    .config
                    .spatial
                    .presets
                    .iter()
                    .any(|preset| preset.name == selection)
                {
                    self.config.spatial.selected = selection.to_string();
                } else {
                    self.toast(format!("空间预置不存在：{selection}"));
                    self.state.refresh_settings_rows();
                    return;
                }
                self.apply_spatial_to_player();
            }
            SettingsKey::SpatialImportPath => {
                let source = value.trim();
                if source.is_empty() {
                    return;
                }
                match mm_dsp::import_spatial_preset(self.paths.root(), Path::new(source), None) {
                    Ok(preset) => {
                        let name = preset.name.clone();
                        self.config.spatial.presets.retain(|item| item.name != name);
                        self.config.spatial.presets.push(preset);
                        self.config.spatial.selected = name.clone();
                        self.apply_spatial_to_player();
                        self.toast(format!("已导入空间预置：{name}"));
                    }
                    Err(err) => {
                        self.toast(format!("导入 IR 失败：{err}"));
                        self.state.refresh_settings_rows();
                        return;
                    }
                }
            }
            SettingsKey::SpatialRename => {
                let new_name = value.trim().to_string();
                if new_name.is_empty() {
                    self.toast("空间预置名称不能为空");
                    self.state.refresh_settings_rows();
                    return;
                }
                let selected = self.config.spatial.selected.clone();
                if self
                    .config
                    .spatial
                    .presets
                    .iter()
                    .any(|preset| preset.name != selected && preset.name == new_name)
                {
                    self.toast(format!("已存在同名空间预置：{new_name}"));
                    self.state.refresh_settings_rows();
                    return;
                }
                let Some(preset) = self
                    .config
                    .spatial
                    .presets
                    .iter_mut()
                    .find(|preset| preset.name == selected)
                else {
                    self.toast("请先选择一个空间预置");
                    self.state.refresh_settings_rows();
                    return;
                };
                match mm_dsp::rename_spatial_preset(preset, &new_name) {
                    Ok(renamed) => {
                        let final_name = renamed.name.clone();
                        *preset = renamed;
                        self.config.spatial.selected = final_name.clone();
                        self.apply_spatial_to_player();
                        self.toast(format!("空间预置已重命名：{final_name}"));
                    }
                    Err(err) => {
                        self.toast(format!("重命名空间预置失败：{err}"));
                        self.state.refresh_settings_rows();
                        return;
                    }
                }
            }
            SettingsKey::SpatialDelete => {
                if truthy(value) {
                    let selected = self.config.spatial.selected.clone();
                    if let Some(index) = self
                        .config
                        .spatial
                        .presets
                        .iter()
                        .position(|preset| preset.name == selected)
                    {
                        // FIX-13: remove the file first; on a real I/O error the
                        // configuration stays untouched so no orphan entry remains.
                        if let Err(err) =
                            mm_dsp::delete_spatial_preset(&self.config.spatial.presets[index])
                        {
                            tracing::warn!(error = %err, "cannot delete spatial preset file");
                            self.toast(format!("删除 IR 文件失败：{err}"));
                            self.state.refresh_settings_rows();
                            return;
                        }
                        let preset = self.config.spatial.presets.remove(index);
                        self.config.spatial.selected.clear();
                        self.apply_spatial_to_player();
                        self.toast(format!("已删除空间预置：{}", preset.name));
                    } else {
                        self.toast("没有选中的空间预置");
                        self.state.refresh_settings_rows();
                        return;
                    }
                }
            }
            SettingsKey::DspEnabled => {
                self.config.dsp.enabled = truthy(value);
                if !self.apply_external_dsp() {
                    self.config.dsp.enabled = false;
                }
            }
            SettingsKey::DspProvider => {
                self.config.dsp.provider = value.trim().to_string();
                if self.config.dsp.enabled && !self.apply_external_dsp() {
                    self.config.dsp.enabled = false;
                }
            }
            SettingsKey::ProviderEnabled => {
                self.config.provider.enabled = truthy(value);
                // Take effect now: disabling drops the provider (calls report
                // 在线音乐未启用 and the status bar shows 离线), re-enabling
                // rebuilds it with the stored session intact.
                self.sync_provider();
            }
            SettingsKey::ProviderQuality => self.config.provider.quality = value.to_string(),
            SettingsKey::ProviderPageSize => {
                self.config.provider.page_size =
                    num_u32(value, self.config.provider.page_size).clamp(1, 100)
            }
            SettingsKey::ProviderTimeoutSecs => {
                self.config.provider.timeout_secs =
                    num_u64(value, self.config.provider.timeout_secs).clamp(1, 120);
                // The HTTP agents (provider + download cache) are built from
                // the timeout, so rebuild them for the change to apply.
                self.sync_provider();
            }
            SettingsKey::StreamCacheSecs => {
                self.config.provider.stream_cache_secs =
                    num_u64(value, self.config.provider.stream_cache_secs);
                // The URL cache window is a field of the provider built at
                // construction; rebuild it so the new window applies now.
                self.sync_provider();
            }
            SettingsKey::ProviderCookie => {
                self.config.provider.cookie =
                    (!value.trim().is_empty()).then(|| value.trim().to_string());
                self.sync_provider();
            }
            SettingsKey::ProviderProxy => {
                self.config.provider.proxy =
                    (!value.trim().is_empty()).then(|| value.trim().to_string());
                // Proxy is baked into the provider's and the stream cache's
                // HTTP agent: rebuild both so downloads use it immediately.
                self.sync_provider();
            }
            SettingsKey::Key(action) => {
                match validate_key_binding(&action, value, &self.config.keys) {
                    Ok(None) => {
                        // PART-02: clearing a binding drops the [keys] override
                        // and restores the built-in default.
                        self.config.keys.remove(&action);
                    }
                    Ok(Some(binding)) => {
                        self.config.keys.insert(action, binding);
                    }
                    Err(message) => {
                        self.toast(message);
                        self.state.refresh_settings_rows();
                        return;
                    }
                }
                self.keymap = Keymap::from_config(&self.config.keys);
                // Keep the UI snapshot (Help overlay, Home quick-action labels)
                // in step with the rebinding that just took effect.
                self.state.key_bindings = self
                    .config
                    .keys
                    .iter()
                    .map(|(action, key)| (action.clone(), key.clone()))
                    .collect();
            }
        }
        self.state.config = self.config.clone();
        self.state.refresh_settings_rows();
        self.save_config();
    }

    /// Rebuild the provider and download cache after `provider.*` changed, so
    /// enabled / timeout / cookie / proxy settings take effect without a
    /// restart.
    ///
    /// The login from the account screen is carried over (re-enabling or
    /// changing the proxy must never silently drop the session back to the
    /// guest tier), the login service follows the new HTTP settings, and
    /// `state.provider_name` tracks whether a provider is live (the status
    /// bar renders an empty name as 离线).
    fn sync_provider(&mut self) {
        let auth = self.state.account.account.clone();
        self.provider = build_provider(&self.config.provider, auth);
        self.state.provider_name = self
            .provider
            .as_ref()
            .map(|provider| provider_display_name(provider.as_ref()))
            .unwrap_or_default();
        self.login.set_config(self.config.provider.clone());
        // The cache agent bakes in the proxy and timeouts as well.
        self.cache = Arc::new(StreamCache::with_provider(
            &self.paths,
            &self.config.provider,
        ));
    }

    /// Re-derive the visible lyrics from `lyrics.*` (`script` conversion and the
    /// global offset) without waiting for the next track.
    fn apply_lyrics_settings(&mut self) {
        self.state.lyrics_track_offset_ms = self.lyrics_track_offset_ms;
        let Some(source) = self.lyrics_source.clone() else {
            // No document yet (or an untimed placeholder): nothing to convert,
            // but the offset is still installed on the (empty) pane.
            self.state.lyrics.offset_ms = self
                .config
                .lyrics
                .offset_ms
                .saturating_add(self.lyrics_track_offset_ms);
            return;
        };
        let view = lyric_view(source, &self.config.lyrics, self.lyrics_track_offset_ms);
        let selection = self.state.lyrics_selection;
        let follow = self.state.lyrics_follow;
        let status = self.state.lyrics_status.clone();
        self.state.set_lyrics(view);
        // `set_lyrics` resets the cursor, follow mode and the load status; a
        // settings tweak must not throw the user back to the top, leave manual
        // browsing, or blank the "在线 KRC · ..." footer of the loaded document.
        let lines = self.state.lyrics.lines.len();
        self.state.lyrics_selection = selection.min(lines.saturating_sub(1));
        self.state.lyrics_follow = follow;
        self.state.set_lyrics_status(status);
    }

    /// Derive the visible lyric view from an untouched document using the
    /// current settings (script, global + per-track offset, filter regex).
    fn view_for_lyrics(&self, raw: Lyrics) -> Lyrics {
        lyric_view(raw, &self.config.lyrics, self.lyrics_track_offset_ms)
    }

    /// Push the current `library.*` settings to the worker so changes made in
    /// the Settings screen (hidden files, symlinks, minimum length, prune,
    /// extensions) apply to the next scan or watched-path ingest instead of
    /// waiting for a restart.
    fn sync_library(&mut self) {
        if let Err(err) = self.library.set_settings(self.config.library.clone()) {
            tracing::warn!("cannot update library settings: {err}");
        }
    }

    /// Start, restart or stop the directory watcher after `library.watch` or
    /// `library.roots` changed, so the setting takes effect now.
    ///
    /// The worker owns the watcher: it writes each debounced batch to SQLite and
    /// reports `LibEvent::Indexed`; the app only redraws. `mm-library` has no
    /// “stop” command, so disabling restarts the watch with no roots, which
    /// tears the previous one down (`Cmd::Watch` stops the old relay first).
    ///
    /// Reports *why* a start failed instead of announcing it, so a caller with a
    /// message of its own (a settings reset) can keep both on screen.
    fn restart_watch(&mut self) -> Option<String> {
        if !self.config.library.watch {
            if let Err(err) = self.library.start_watch(Vec::new()) {
                tracing::warn!("cannot stop the directory watcher: {err}");
            }
            return None;
        }
        if self.config.library.roots.is_empty() {
            return None;
        }
        match self.library.start_watch(self.config.library.roots.clone()) {
            Ok(()) => None,
            Err(err) => Some(format!("目录监视未启动：{err}")),
        }
    }

    /// [`restart_watch`] for the settings rows, which have no message of their
    /// own: the watcher reports through the toast.
    fn sync_watch(&mut self) {
        match self.restart_watch() {
            Some(note) => self.toast(note),
            None if self.config.library.watch && !self.config.library.roots.is_empty() => {
                self.toast("目录监视已开启");
            }
            None => {}
        }
    }

    fn save_config(&mut self) {
        if let Err(err) = self.cli_overrides.apply_to(&self.config).save(&self.paths) {
            self.state.last_error = Some(format!("配置保存失败：{err}"));
        }
    }

    fn persist_eq(&mut self) {
        self.eq = self.state.eq.settings.clone();
        // Mirror the actual preset identity (built-in key or custom_<id>), not
        // the built-in chip cursor, which is unrelated after applying a custom
        // preset.
        let preset = (!self.eq.preset.is_empty()).then(|| self.eq.preset.clone());
        self.config.eq_preset = preset;
        if let Err(err) = session::save_eq(&self.paths.eq_file(), &self.eq) {
            self.toast(format!("均衡器保存失败：{err}"));
        }
    }

    fn persist_session(&mut self) {
        let current = self.state.now.track.as_ref().and_then(|current| {
            self.state.queue.iter().position(|track| {
                track.id == current.id
                    && track.source == current.source
                    && track.path == current.path
            })
        });
        let session = SessionState {
            queue: self.state.queue.iter().map(|track| track.id.0).collect(),
            queue_keys: self
                .state
                .queue
                .iter()
                .map(mm_core::config::SessionTrack::of)
                .collect(),
            index: current.unwrap_or(0),
            position_ms: current.map_or(0, |_| self.state.now.position_ms),
            screen: Some(self.state.screen.key().to_string()),
            volume: Some(self.state.now.volume),
            windows: self.window_layouts(),
        };
        self.session = session.clone();
        if let Err(err) = session::save(&self.paths, &session) {
            tracing::warn!("cannot save session: {err}");
        }
    }

    /// Snapshot every tool window's geometry for the session file.
    fn window_layouts(&self) -> std::collections::BTreeMap<String, mm_core::WindowLayout> {
        let mut layouts = std::collections::BTreeMap::new();
        for screen in mm_ui::window::TOOLS {
            let rect = self.state.window_rect(screen);
            if rect.width == 0 || rect.height == 0 {
                continue;
            }
            layouts.insert(
                screen.key().to_string(),
                mm_core::WindowLayout {
                    x: rect.x,
                    y: rect.y,
                    width: rect.width,
                    height: rect.height,
                },
            );
        }
        layouts
    }

    fn refresh(&mut self) {
        self.reload_library();
        self.reload_playlists();
        if self.state.screen == mm_ui::Screen::Online && self.state.online.ranks.is_empty() {
            self.load_ranks();
        }
    }

    /// The lyrics screen's `r`: re-read the local document and ask the provider
    /// again, whatever the earlier lookup said.
    fn refresh_lyrics(&mut self) {
        let Some(track) = self.state.now.track.clone() else {
            self.toast("没有正在播放的曲目");
            return;
        };
        if track.source == mm_core::SourceKind::Local
            && let Some(raw) = self.local_lyric_source(&track).map(|source| source.parse())
            && mm_lyrics::has_timing(&raw)
        {
            let origin = local_origin(&raw);
            let detail = format!("本地 {}", raw.format.to_uppercase());
            self.lyrics_source = Some(raw.clone());
            let lyrics = lyric_view(raw, &self.config.lyrics, self.lyrics_track_offset_ms);
            self.state.set_lyrics(lyrics);
            self.state
                .set_lyrics_status(mm_ui::LyricsStatus::Loaded { origin, detail });
        }
        // The pipeline takes over when the local read produced nothing (or the
        // track is remote); `force` clears a remembered failure.
        self.maybe_fetch_online_lyrics(&track, true);
        if !self.config.lyrics.fetch_online || self.provider.is_none() {
            // Nothing was started, so no answer is coming for the key a
            // previous lookup left behind: forget it, or that answer would
            // still be accepted.
            self.lyrics_pending = None;
            self.toast("在线获取歌词已关闭");
        }
    }

    /// Local search for the search screen's local tab.
    ///
    /// The query goes to the database (`search_tracks`: CJK bigrams, FTS5, LIKE
    /// fallback) instead of filtering the in-memory track list, so a query the
    /// browser pane never loaded still hits. An empty query lists the library in
    /// the configured order — clearing the box never clears the database.
    fn search_local(&mut self, query: &str) {
        if let Err(err) = self.update_local_search(query) {
            self.toast(format!("搜索失败：{err}"));
            return;
        }
        let hits = self.state.search.results.len();
        let suffix = if self.state.search.truncated {
            format!("（仅显示前 {LOCAL_SEARCH_LIMIT} 条，继续输入可缩小范围）")
        } else {
            String::new()
        };
        if query.trim().is_empty() {
            self.toast(format!("本地曲库：{hits} 首{suffix}"));
        } else {
            self.toast(format!("本地命中 {hits} 首{suffix}：{}", query.trim()));
        }
    }

    /// Refresh results without replacing a scan or watcher notification.
    fn update_local_search(&mut self, query: &str) -> mm_core::Result<()> {
        // Ask for one row beyond the cap so truncation is detectable instead of
        // silently reporting "200 hits" for a much larger result set.
        let mut tracks = local_search(
            &self.library,
            query,
            LOCAL_SEARCH_LIMIT + 1,
            self.config.ui.sort,
        )?;
        let truncated = tracks.len() > LOCAL_SEARCH_LIMIT;
        tracks.truncate(LOCAL_SEARCH_LIMIT);
        self.state.set_search_results(tracks, truncated);
        Ok(())
    }

    fn reload_library(&mut self) {
        let mut query = self.query();
        let filter = self.state.library.filter.trim().to_string();
        if !filter.is_empty() {
            query = query.text(filter);
        }
        match self.library.tracks(query) {
            Ok(tracks) => {
                self.state.set_tracks(tracks);
                if !self.unsupported_hint_shown && self.state.library.filter.trim().is_empty() {
                    let count = self.state.library.unsupported_count();
                    if count > 0 {
                        self.unsupported_hint_shown = true;
                        self.toast(format!(
                            "发现 {count} 首格式不支持的旧曲目（按 x 仅看这些曲目，X 可仅移出索引）"
                        ));
                    }
                }
            }
            Err(err) => self.toast(format!("读取音乐库失败：{err}")),
        }
        self.refresh_collections();
    }

    /// Reload the 收藏 / 历史 panes.
    fn refresh_collections(&mut self) {
        let favorites = TrackQuery::new().favorites().take(1000);
        match self.library.tracks(favorites) {
            Ok(tracks) => self.state.library.favorites = tracks,
            Err(err) => tracing::warn!("cannot load favorites: {err}"),
        }
        match self.library.history(500) {
            Ok(tracks) => self.state.library.history = tracks,
            Err(err) => tracing::warn!("cannot load history: {err}"),
        }
        // Lists can shrink after an unfavourite or a deleted history row: keep
        // the raw selection inside the new length so Enter/F2/d still act on
        // the highlighted row instead of a stale out-of-range index.
        self.state.library.clamp();
        // Home shelves share these collections; recompute after both arrive.
        self.state.refresh_home();
    }

    /// Rebuild the custom preset list the EQ panel renders.
    fn refresh_custom_presets(&mut self) {
        self.state.eq.custom_presets = self
            .presets
            .presets()
            .iter()
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect();
        if self.state.eq.custom_index >= self.state.eq.custom_presets.len() {
            self.state.eq.custom_index = 0;
        }
    }

    fn reload_playlists(&mut self) {
        match self.library.playlists() {
            Ok(playlists) => {
                self.state.library.playlists = playlists;
                self.state.library.clamp();
                // An open playlist has to follow the same reload: removing a
                // track from it (or a rescan) otherwise leaves the old list on
                // screen until the user reopens it.
                if let Some(id) = self
                    .state
                    .library
                    .playlist_open
                    .as_ref()
                    .map(|open| open.id)
                {
                    match self.library.playlist_tracks(id) {
                        Ok(tracks) => self.state.library.refresh_open_playlist_tracks(tracks),
                        Err(err) => tracing::warn!("cannot refresh the open playlist: {err}"),
                    }
                }
            }
            Err(err) => self.toast(format!("读取歌单失败：{err}")),
        }
    }

    /// Browse one local playlist's tracks on the 自建歌单 screen.
    fn open_playlist(&mut self, id: i64) {
        let name = self
            .state
            .library
            .playlists
            .iter()
            .find(|playlist| playlist.id == id)
            .map(|playlist| playlist.name.clone())
            .unwrap_or_else(|| "播放列表".to_string());
        let return_selection = self
            .state
            .library
            .playlists
            .iter()
            .position(|playlist| playlist.id == id)
            .unwrap_or(0);
        match self.library.playlist_tracks(id) {
            Ok(tracks) => {
                let keys: Vec<String> = tracks.iter().map(resume_track_key).collect();
                let titles: Vec<String> = tracks.iter().map(|track| track.title.clone()).collect();
                self.state
                    .library
                    .open_playlist(id, name.clone(), tracks, return_selection);
                let ctx = ResumeContext::local(ResumeContextKind::Playlist, id.to_string());
                self.resume_context = Some(ResumePlaybackContext {
                    context: ctx.clone(),
                    display_name: name.clone(),
                    track_keys: keys.clone(),
                });
                self.detail_resume_context = None;
                self.resume_ui_context = Some(ctx.clone());
                self.state.resume_hint = self.bucket_hint(
                    &ctx,
                    &name,
                    &keys,
                    &titles,
                    self.state
                        .library
                        .playlist_open
                        .as_ref()
                        .map(|open| open.id),
                );
            }
            Err(err) => self.toast(format!("读取歌单歌曲失败：{err}")),
        }
    }

    fn provider_search(&mut self, query: String, page: u32, append: bool) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        let query = query.trim().to_string();
        if query.is_empty() {
            self.toast("请输入搜索关键词");
            return;
        }
        let category = self.state.search.category;
        self.search_query = query.clone();
        self.search_category = category;
        self.search_seq = self.search_seq.wrapping_add(1);
        let seq = self.search_seq;
        // search_page advances only when the response arrives, so a failed
        // page request cannot leave the next-page counter out of step.
        self.state.search.loading = true;
        self.state.online.loading = true;
        self.state.online.message = Some("搜索中…".to_string());
        let tx = self.provider_tx.clone();
        let page_size = self.config.provider.page_size;
        std::thread::spawn(move || {
            let request = CategorySearchRequest {
                query,
                category,
                page,
                page_size,
            };
            // An expired session is retried once after a token exchange instead
            // of failing the search.
            match authed_call(&provider, &tx, || provider.search_category(&request)) {
                Ok(results) => {
                    let _ = tx.send(ProviderEvent::Search {
                        page: results,
                        append,
                        seq,
                    });
                }
                Err(err) => {
                    let _ = tx.send(ProviderEvent::SearchFailed {
                        seq,
                        message: format!("搜索失败：{err}"),
                    });
                }
            }
        });
    }

    fn play_remote(&mut self, remote: mm_core::RemoteTrack) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        let quality = parse_quality(&self.config.provider.quality);
        let key = format!("{}-{}", remote.id, quality_key(quality));
        // Clicking the same row again while it is resolving or streaming must
        // not start a second download writing the same `.part` file.
        if self
            .pending_remote
            .as_ref()
            .is_some_and(|(pending_key, _, _)| pending_key == &key)
        {
            self.toast("该在线曲目正在加载中");
            return;
        }
        let mut track = provider.to_track(&remote);
        track.source = mm_core::SourceKind::Remote;
        self.current_remote_id = Some(remote.id.clone());
        self.recovery_inflight = false;
        self.recovery_target = None;
        self.recovery_deadline_ms = None;
        self.pending_stream_seek = None;
        self.last_recovery_playing = false;
        self.stream_recovery = StreamRecovery::new(self.recovery_config());
        self.next_fetch = self.next_fetch.wrapping_add(1);
        let attempt = self.next_fetch;
        self.pending_remote = Some((key.clone(), track, attempt));
        self.stream_key = None;
        self.stream_attempt = None;
        self.stream_progress = None;
        self.audition_secs = None;
        self.remote_now = None;
        self.toast(format!("正在解析：{}", remote.title));
        self.state.online.message = Some("解析播放地址…".to_string());
        let tx = self.provider_tx.clone();
        let fetch_tx = self.fetch_tx.clone();
        let cache = self.cache.clone();
        let streaming = streaming_enabled();
        let id = remote.id.clone();
        let advertised_ms = remote.duration_ms;
        std::thread::spawn(move || {
            match authed_call(&provider, &tx, || provider.stream(&id, quality)) {
                Ok(mut info) => {
                    // An excerpt can also arrive from the normal request shape, where
                    // the provider has no flag to report it: fall back to the length
                    // the track advertises.
                    if !info.is_audition()
                        && let Some(secs) = excerpt_secs(advertised_ms, info.duration_secs)
                    {
                        info.audition_secs = Some(u32::try_from(secs).unwrap_or(u32::MAX));
                    }
                    // What was actually delivered, not what was asked for: the status
                    // bar shows `requested → delivered` (W8).
                    let _ = tx.send(ProviderEvent::Quality {
                        key: key.clone(),
                        attempt,
                        label: Some(stream_label(&info)),
                    });
                    // A trial clip is knowable from the resolve response, so say it
                    // before playback instead of 60 seconds in.
                    if let Some(secs) = info.audition_secs.filter(|secs| *secs > 0) {
                        let _ = tx.send(ProviderEvent::Audition {
                            key: key.clone(),
                            attempt,
                            secs: secs.into(),
                        });
                    }
                    if let Err(err) =
                        spawn_fetch(cache, key.clone(), attempt, info, fetch_tx, streaming)
                    {
                        let _ = tx.send(ProviderEvent::ResolveFailed {
                            key,
                            attempt,
                            message: format!("下载失败：{err}"),
                        });
                    }
                }
                Err(err) => {
                    let _ = tx.send(ProviderEvent::ResolveFailed {
                        key,
                        attempt,
                        message: format!("无法播放：{err}"),
                    });
                }
            }
        });
    }

    /// Register a new album/playlist/rank detail request; returns its sequence.
    fn next_detail_request(&mut self) -> u64 {
        self.detail_seq = self.detail_seq.wrapping_add(1);
        self.detail_seq
    }

    fn load_album(&mut self, id: String) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        let tx = self.provider_tx.clone();
        self.detail_back = self
            .state
            .online
            .detail
            .as_ref()
            .filter(|detail| detail.kind == DetailKind::Artist && detail.album_focused())
            .cloned();
        self.state.online.loading = true;
        self.state.online.message = Some("正在加载专辑…".to_string());
        let seq = self.next_detail_request();
        std::thread::spawn(
            move || match authed_call(&provider, &tx, || provider.album(&id)) {
                Ok(detail) => {
                    let _ = tx.send(ProviderEvent::Album {
                        seq,
                        detail: Box::new(detail),
                    });
                }
                Err(err) => {
                    let _ = tx.send(ProviderEvent::DetailFailed {
                        seq,
                        message: format!("专辑加载失败：{err}"),
                    });
                }
            },
        );
    }

    fn load_playlist(&mut self, id: String) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        let tx = self.provider_tx.clone();
        self.detail_back = None;
        self.state.online.loading = true;
        self.state.online.message = Some("正在获取歌单歌曲…".to_string());
        let seq = self.next_detail_request();
        std::thread::spawn(
            move || match authed_call(&provider, &tx, || provider.playlist(&id)) {
                Ok(detail) => {
                    let _ = tx.send(ProviderEvent::Playlist {
                        seq,
                        detail: Box::new(detail),
                    });
                }
                Err(err) => {
                    let _ = tx.send(ProviderEvent::DetailFailed {
                        seq,
                        message: format!("歌单加载失败：{err}"),
                    });
                }
            },
        );
    }

    /// Fetch the songs of one ranking board.
    ///
    /// A rank id (`"<rankid>|<rank_cid>"`) is not a playlist id: passing it to
    /// `playlist` made the 排行榜 detail ask `/v3/get_list_info` for a
    /// collection that does not exist. `rank_songs` is the endpoint that knows
    /// the composite form.
    fn load_rank(&mut self, id: String) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        let (name, subtitle) = self
            .state
            .online
            .ranks
            .iter()
            .find(|rank| rank.id == id)
            .map(|rank| (rank.name.clone(), rank.update_frequency.clone()))
            .unwrap_or_default();
        let tx = self.provider_tx.clone();
        self.detail_back = None;
        self.state.online.loading = true;
        self.state.online.message = Some("正在获取榜单歌曲…".to_string());
        let seq = self.next_detail_request();
        std::thread::spawn(move || {
            match authed_call(&provider, &tx, || provider.rank_songs(&id)) {
                Ok(tracks) => {
                    let _ = tx.send(ProviderEvent::RankDetail {
                        seq,
                        name,
                        subtitle,
                        tracks,
                    });
                }
                Err(err) => {
                    let _ = tx.send(ProviderEvent::DetailFailed {
                        seq,
                        message: format!("榜单歌曲加载失败：{err}"),
                    });
                }
            }
        });
    }

    fn load_ranks(&mut self) {
        let Some(provider) = self.provider.clone() else {
            return;
        };
        let tx = self.provider_tx.clone();
        self.state.online.loading = true;
        std::thread::spawn(move || {
            // A failed rank walk still has to reach the UI: without an event the
            // loading flag stays set and the screen never leaves "加载中".
            match authed_call(&provider, &tx, || provider.ranks()) {
                Ok(ranks) => {
                    let _ = tx.send(ProviderEvent::Ranks(ranks));
                }
                Err(err) => {
                    let _ = tx.send(ProviderEvent::Error(format!("榜单加载失败：{err}")));
                }
            }
            match authed_call(&provider, &tx, || provider.account()) {
                Ok(account) => {
                    let _ = tx.send(ProviderEvent::Account(Box::new(account)));
                }
                Err(err) => {
                    tracing::warn!("cannot load the account profile: {err}");
                }
            }
        });
    }

    /// Fetch the signed-in account's playlists (云歌单).
    ///
    /// The tab keeps whatever it already shows when the request fails, so a
    /// flaky network does not empty the list; the toast carries the reason.
    fn load_user_playlists(&mut self) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        if !self.state.account.is_logged_in() && !self.state.online.account.logged_in {
            self.toast("请先登录酷狗账号");
            return;
        };
        let tx = self.provider_tx.clone();
        self.state.online.loading = true;
        self.state.online.message = Some("正在获取账号歌单…".to_string());
        std::thread::spawn(move || {
            match authed_call(&provider, &tx, || provider.user_playlists()) {
                Ok(playlists) => {
                    let _ = tx.send(ProviderEvent::UserPlaylists(playlists));
                }
                Err(err) => {
                    let _ = tx.send(ProviderEvent::Error(format!("账号歌单加载失败：{err}")));
                }
            }
        });
    }

    /// Lazily fill the 我最喜爱 screen with the account's 「我喜欢」 playlist.
    ///
    /// Keyboard navigation changes `state.screen` inside `mm-ui` without an
    /// `Action::Navigate`, so this runs from the frame pump instead of relying
    /// on `on_navigate` alone.
    fn ensure_liked_playlist(&mut self) {
        if self.state.screen != mm_ui::Screen::Favorites || self.likes_requested {
            return;
        }
        if self.provider.is_none() {
            let message = "在线音乐未启用";
            if self.state.library.liked_message.as_deref() != Some(message) {
                self.state.set_liked_error(message);
            }
            return;
        }
        if !self.state.account.is_logged_in() && !self.state.online.account.logged_in {
            let message = "登录酷狗账号后显示「我喜欢」歌单 · U 打开账号页";
            if self.state.library.liked_message.as_deref() != Some(message) {
                self.state.set_liked_error(message);
            }
            return;
        }
        self.load_liked_playlist();
    }

    /// Fetch the account's 「我喜欢」 playlist (list entry, then its songs).
    ///
    /// The playlist list endpoint carries no stable id for the default likes
    /// list, so the entry is matched by its display name.
    fn load_liked_playlist(&mut self) {
        if self.state.library.liked_loading {
            return;
        }
        let Some(provider) = self.provider.clone() else {
            self.state.set_liked_error("在线音乐未启用");
            return;
        };
        if !self.state.account.is_logged_in() && !self.state.online.account.logged_in {
            self.state
                .set_liked_error("登录酷狗账号后显示「我喜欢」歌单 · U 打开账号页");
            return;
        }
        self.likes_requested = true;
        self.state.set_liked_loading();
        let tx = self.provider_tx.clone();
        std::thread::spawn(move || {
            let lists = match authed_call(&provider, &tx, || provider.user_playlists()) {
                Ok(lists) => lists,
                Err(err) => {
                    let _ = tx.send(ProviderEvent::LikedPlaylistFailed(format!(
                        "「我喜欢」歌单加载失败：{err}"
                    )));
                    return;
                }
            };
            let Some(likes) = lists.iter().find(|list| is_liked_playlist(list)) else {
                let _ = tx.send(ProviderEvent::LikedPlaylistFailed(
                    "账号歌单中没有找到「我喜欢」歌单".to_string(),
                ));
                return;
            };
            match authed_call(&provider, &tx, || provider.playlist(&likes.id)) {
                Ok(detail) => {
                    let _ = tx.send(ProviderEvent::LikedPlaylist(Box::new(detail)));
                }
                Err(err) => {
                    let _ = tx.send(ProviderEvent::LikedPlaylistFailed(format!(
                        "「我喜欢」歌单加载失败：{err}"
                    )));
                }
            }
        });
    }

    /// Close the search window (if open) and focus the online screen before
    /// opening a detail page from search results.
    fn focus_online_screen(&mut self) {
        if self.state.is_window_open(mm_ui::Screen::Search) {
            self.state.close_tool_window(mm_ui::Screen::Search);
        }
        if self.state.screen != mm_ui::Screen::Online {
            self.state.navigate(mm_ui::Screen::Online);
        }
    }

    /// Load one artist detail page (profile + hot songs + albums).
    fn load_artist(&mut self, id: String) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        let tx = self.provider_tx.clone();
        self.state.online.loading = true;
        self.state.online.message = Some("正在加载歌手详情…".to_string());
        self.detail_back = None;
        let seq = self.next_detail_request();
        std::thread::spawn(
            move || match authed_call(&provider, &tx, || provider.artist(&id)) {
                Ok(detail) => {
                    let _ = tx.send(ProviderEvent::ArtistDetail {
                        seq,
                        detail: Box::new(detail),
                    });
                }
                Err(err) => {
                    let _ = tx.send(ProviderEvent::DetailFailed {
                        seq,
                        message: format!("歌手加载失败：{err}"),
                    });
                }
            },
        );
    }

    fn load_artists(&mut self) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        let _ = self.online_lazy.insert("artists".to_string());
        let tx = self.provider_tx.clone();
        self.state.online.loading = true;
        self.state.online.message = Some("正在加载歌手列表…".to_string());
        std::thread::spawn(
            move || match authed_call(&provider, &tx, || provider.artists()) {
                Ok(artists) => {
                    let _ = tx.send(ProviderEvent::Artists(artists));
                }
                Err(err) => {
                    let _ = tx.send(ProviderEvent::Error(format!("歌手列表加载失败：{err}")));
                }
            },
        );
    }

    fn load_albums(&mut self) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        let _ = self.online_lazy.insert("albums".to_string());
        let tx = self.provider_tx.clone();
        self.state.online.loading = true;
        self.state.online.message = Some("正在加载推荐专辑…".to_string());
        std::thread::spawn(move || {
            match authed_call(&provider, &tx, || provider.recommended_albums()) {
                Ok(albums) => {
                    let _ = tx.send(ProviderEvent::Albums(albums));
                }
                Err(err) => {
                    let _ = tx.send(ProviderEvent::Error(format!("专辑列表加载失败：{err}")));
                }
            }
        });
    }

    fn load_recommended_playlists(&mut self) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        let _ = self.online_lazy.insert("recommend-playlists".to_string());
        let tx = self.provider_tx.clone();
        self.state.online.loading = true;
        self.state.online.message = Some("正在加载推荐歌单…".to_string());
        std::thread::spawn(move || {
            match authed_call(&provider, &tx, || provider.recommended_playlists()) {
                Ok(playlists) => {
                    let _ = tx.send(ProviderEvent::RecommendPlaylists(playlists));
                }
                Err(err) => {
                    let _ = tx.send(ProviderEvent::Error(format!("推荐歌单加载失败：{err}")));
                }
            }
        });
    }

    fn load_recommended_songs(&mut self) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        let _ = self.online_lazy.insert("recommend-songs".to_string());
        let tx = self.provider_tx.clone();
        self.state.online.loading = true;
        self.state.online.message = Some("正在加载推荐歌曲…".to_string());
        std::thread::spawn(move || {
            match authed_call(&provider, &tx, || provider.recommended_songs()) {
                Ok(songs) => {
                    let _ = tx.send(ProviderEvent::RecommendSongs(songs));
                }
                Err(err) => {
                    let _ = tx.send(ProviderEvent::Error(format!("推荐歌曲加载失败：{err}")));
                }
            }
        });
    }

    fn load_daily(&mut self) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        let _ = self.online_lazy.insert("daily".to_string());
        let tx = self.provider_tx.clone();
        self.state.online.loading = true;
        self.state.online.message = Some("正在加载每日推荐…".to_string());
        std::thread::spawn(
            move || match authed_call(&provider, &tx, || provider.daily_songs()) {
                Ok(songs) => {
                    let _ = tx.send(ProviderEvent::DailySongs(songs));
                }
                Err(err) => {
                    let _ = tx.send(ProviderEvent::Error(format!("每日推荐加载失败：{err}")));
                }
            },
        );
    }

    fn load_cloud(&mut self, page: u32) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        let page = page.max(1);
        let tx = self.provider_tx.clone();
        self.state.online.loading = true;
        std::thread::spawn(move || {
            match authed_call(&provider, &tx, || provider.cloud_songs(page, 30)) {
                Ok(res) => {
                    let _ = tx.send(ProviderEvent::CloudSongs { result: Ok(res) });
                }
                Err(err) => {
                    let _ = tx.send(ProviderEvent::CloudSongs {
                        result: Err(err.to_string()),
                    });
                }
            }
        });
    }

    fn load_purchased(&mut self, page: u32, albums: bool) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        let page = page.max(1);
        let tx = self.provider_tx.clone();
        self.state.online.loading = true;
        std::thread::spawn(move || {
            if albums {
                let result = authed_call(&provider, &tx, || provider.purchased_albums(page, 15))
                    .map_err(|err| err.to_string());
                let _ = tx.send(ProviderEvent::PurchasedAlbums { page, result });
            } else {
                let result = authed_call(&provider, &tx, || provider.purchased_songs(page, 50))
                    .map_err(|err| err.to_string());
                let _ = tx.send(ProviderEvent::PurchasedSongs { result });
            }
        });
    }

    fn load_free_listen(&mut self, page: u32) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        let page = page.max(1);
        let tx = self.provider_tx.clone();
        self.state.online.loading = true;
        std::thread::spawn(move || {
            let result = authed_call(&provider, &tx, || provider.free_listen_songs(page, 6))
                .map_err(|err| err.to_string());
            let _ = tx.send(ProviderEvent::FreeListenSongs { page, result });
        });
    }

    /// Recommendations replace only the engine's current item. Preserve the
    /// complete visible queue, including a remote list without local paths.
    fn ordinary_queue_snapshot(&self) -> (Vec<Track>, usize) {
        let index = if self.ordinary_remote_queue_active() {
            self.remote_queue_index
        } else {
            self.state
                .now
                .track
                .as_ref()
                .and_then(|now| {
                    self.state
                        .queue
                        .iter()
                        .position(|item| item.id == now.id && item.path == now.path)
                })
                .unwrap_or(self.state.queue_selection)
        };
        (self.state.queue.clone(), index)
    }

    fn restore_ordinary_queue(
        &mut self,
        saved: Option<(Vec<Track>, usize)>,
        requested: Option<usize>,
    ) {
        let (queue, previous) = saved.unwrap_or_default();
        let index = requested.unwrap_or(previous);
        let remotes = std::mem::take(&mut self.remote_queue);
        self.leave_remote_playback();
        if !remotes.is_empty()
            && queue
                .first()
                .is_some_and(|t| t.source == mm_core::SourceKind::Remote)
        {
            self.player.stop();
            self.play_remote_queue(remotes, index);
            if requested.is_none() {
                self.pause_on_load = Some(self.next_fetch);
            }
        } else if let Some((queue, index)) = fm_jump_target(queue, index) {
            self.state.set_queue(queue.clone());
            self.state.queue_selection = index;
            self.player.play_queue(queue, index);
            if requested.is_none() {
                self.player.pause();
            }
        } else {
            self.player.clear_queue();
            self.state.set_queue(Vec::new());
            self.state.set_now_track(None);
        }
    }

    /// Start the home-discover ("刷歌") recommendation session as an independent
    /// playback source, remembering the ordinary queue (S7-04).
    fn start_brush(&mut self) {
        if self.fm.is_active() {
            self.toast("请先退出私人 FM 再开始刷歌");
            return;
        }
        if self.provider.is_none() {
            self.toast("在线音乐未启用");
            return;
        }
        if self.brush.is_active() {
            self.brush.restart(Vec::new(), 0);
        } else {
            let (queue, saved_index) = self.ordinary_queue_snapshot();
            self.brush.start(queue, saved_index);
        }
        self.state.online.loading = false;
        self.state.online.brush = mm_ui::FmView {
            active: true,
            current: None,
            loading: true,
            message: None,
        };
        self.state.online.selection = 0;
        self.state.online.offset = 0;
        self.toast("刷歌已开始（独立推荐流，不修改普通队列）");
        self.request_brush_batch();
    }

    fn request_brush_batch(&mut self) {
        let Some(provider) = self.provider.clone() else {
            return;
        };
        self.brush.mark_waiting();
        self.state.online.brush.loading = true;
        self.state.online.brush.message = None;
        let played = self.brush_played_today;
        let tx = self.provider_tx.clone();
        self.recommendation_seq = self.recommendation_seq.wrapping_add(1);
        let seq = self.recommendation_seq;
        std::thread::spawn(move || {
            let result = authed_call(&provider, &tx, || provider.brush_discover(played, 4))
                .map_err(|err| err.to_string());
            let _ = tx.send(ProviderEvent::BrushTracks { seq, result });
        });
    }

    fn start_brush_track(&mut self, track: RemoteTrack) {
        self.brush.set_current(track.clone());
        self.brush_played_today = self.brush_played_today.saturating_add(1);
        self.state.online.brush.active = true;
        self.state.online.brush.current = Some(track.clone());
        self.state.online.brush.loading = false;
        self.state.online.brush.message = None;
        self.state.online.selection = 0;
        self.state.online.offset = 0;
        self.play_remote(track);
    }

    fn advance_brush(&mut self) {
        if !self.brush.is_active() {
            self.start_brush();
            return;
        }
        if self.brush.is_waiting() {
            return;
        }
        if let Some(track) = self.brush.next_buffered() {
            self.start_brush_track(track);
        } else if self.brush.needs_request() {
            self.request_brush_batch();
        }
    }

    /// Skip current brush track. The upstream home_discover_rec protocol used
    /// here has no verified public dislike endpoint, so skipping never fakes an
    /// upstream feedback report.
    fn skip_brush(&mut self) {
        if !self.brush.is_active() {
            self.start_brush();
            return;
        }
        self.toast("已跳过当前推荐（刷歌源不上报不喜欢）");
        self.advance_brush();
    }

    fn exit_brush(&mut self) {
        self.state.online.brush = mm_ui::FmView::default();
        self.state.online.loading = false;
        if !self.brush.is_active() {
            self.toast("刷歌未开始");
            return;
        }
        let saved = self.brush.exit();
        self.restore_ordinary_queue(saved, None);
        self.toast("已退出刷歌，恢复原队列");
    }

    fn stop_brush_silent(&mut self) {
        if self.brush.is_active() {
            self.brush.abandon();
            self.state.online.brush = mm_ui::FmView::default();
        }
    }

    /// Lazily request the list backing the active online tab once per session.
    fn sync_online_lists(&mut self) {
        if self.state.active_screen() != mm_ui::Screen::Online {
            return;
        }
        if self.provider.is_none() {
            return;
        }
        if (self.state.account.is_logged_in() || self.state.online.account.logged_in)
            && !self.likes_requested
        {
            self.load_liked_playlist();
        }
        match self.state.online.tab {
            OnlineTab::Ranks => {
                if self.state.online.ranks.is_empty()
                    && self.online_lazy.insert("ranks".to_string())
                {
                    self.load_ranks();
                }
            }
            OnlineTab::Playlists => {
                if (self.state.account.is_logged_in() || self.state.online.account.logged_in)
                    && self.state.online.playlists.is_empty()
                    && self.online_lazy.insert("playlists".to_string())
                {
                    self.load_user_playlists();
                }
            }
            OnlineTab::Recommend => {
                if self.state.online.recommend_playlists.is_empty()
                    && self.online_lazy.insert("recommend-playlists".to_string())
                {
                    self.load_recommended_playlists();
                }
                if self.state.online.recommend_songs.is_empty()
                    && self.online_lazy.insert("recommend-songs".to_string())
                {
                    self.load_recommended_songs();
                }
            }
            OnlineTab::Daily => {
                if self.state.online.daily_songs.is_empty()
                    && self.online_lazy.insert("daily".to_string())
                {
                    self.load_daily();
                }
            }
            OnlineTab::Artists => {
                if self.state.online.artists.is_empty()
                    && self.online_lazy.insert("artists".to_string())
                {
                    self.load_artists();
                }
            }
            OnlineTab::Albums => {
                if self.state.online.albums.is_empty()
                    && self.online_lazy.insert("albums".to_string())
                {
                    self.load_albums();
                }
            }
            OnlineTab::Cloud => {
                if self.state.online.cloud_songs.is_empty()
                    && self.online_lazy.insert("cloud".to_string())
                {
                    self.load_cloud(1);
                }
            }
            OnlineTab::Purchased => {
                if self.state.online.purchased_songs.is_empty()
                    && self.online_lazy.insert("purchased".to_string())
                {
                    self.load_purchased(1, false);
                }
            }
            OnlineTab::FreeListen => {
                if self.state.online.free_listen_songs.is_empty()
                    && self.online_lazy.insert("free-listen".to_string())
                {
                    self.load_free_listen(1);
                }
            }
            OnlineTab::Fm | OnlineTab::Brush | OnlineTab::Account => {}
        }
    }

    /// True while an online track is resolving or playing, including recommendations.
    fn remote_control_active(&self) -> bool {
        self.remote_now.is_some() || self.pending_remote.is_some()
    }

    /// Show the active online context queue in the normal queue view so
    /// enqueue/next/queue-jump stay consistent with local playback.
    fn mirror_remote_queue(&mut self) {
        let Some(provider) = self.provider.clone() else {
            return;
        };
        let tracks: Vec<Track> = self
            .remote_queue
            .iter()
            .map(|remote| provider.to_track(remote))
            .collect();
        self.state.set_queue(tracks);
        self.state.queue_selection = self
            .remote_queue_index
            .min(self.state.queue.len().saturating_sub(1));
    }

    fn play_remote_queue(&mut self, tracks: Vec<RemoteTrack>, start: usize) {
        if tracks.is_empty() {
            return;
        }
        self.stop_fm_silent();
        self.stop_brush_silent();
        // M5-08: playing a detail's list adopts that detail's resume bucket.
        let matches_detail = match (&self.detail_resume_context, &self.state.online.detail) {
            (Some((_, _)), Some(detail)) => {
                detail.tracks.len() == tracks.len()
                    && detail
                        .tracks
                        .iter()
                        .zip(tracks.iter())
                        .all(|(a, b)| a.id == b.id)
            }
            _ => false,
        };
        if matches_detail && let Some((ctx, name)) = self.detail_resume_context.clone() {
            let keys: Vec<String> = tracks.iter().map(resume_key_for_remote).collect();
            self.resume_context = Some(ResumePlaybackContext {
                context: ctx,
                display_name: name,
                track_keys: keys,
            });
        } else {
            self.resume_context = None;
            self.resume_tracker.clear();
        }
        self.remote_queue = tracks;
        let start = start.min(self.remote_queue.len().saturating_sub(1));
        self.remote_queue_index = start;
        self.mirror_remote_queue();
        let track = self.remote_queue[start].clone();
        self.play_remote(track);
    }

    fn ordinary_remote_queue_active(&self) -> bool {
        !self.remote_queue.is_empty()
            && !self.fm.is_active()
            && !self.brush.is_active()
            && self
                .state
                .queue
                .iter()
                .any(|track| track.source == mm_core::SourceKind::Remote)
    }

    fn remove_remote_at(&mut self, index: usize) {
        if index >= self.remote_queue.len() {
            return;
        }
        let current = self.remote_queue_index;
        self.remote_queue.remove(index);
        if index == current {
            self.player.clear_queue();
            self.state.set_now_track(None);
            self.state.now.state = mm_core::PlaybackState::Stopped;
            let tracks = std::mem::take(&mut self.remote_queue);
            self.leave_remote_playback();
            if tracks.is_empty() {
                self.state.set_queue(Vec::new());
            } else {
                self.play_remote_queue(tracks, index);
            }
        } else {
            if index < current {
                self.remote_queue_index -= 1;
            }
            self.mirror_remote_queue();
        }
    }

    fn move_remote(&mut self, from: usize, to: usize) {
        if from == to || from >= self.remote_queue.len() || to >= self.remote_queue.len() {
            return;
        }
        let track = self.remote_queue.remove(from);
        self.remote_queue.insert(to, track);
        let current = self.remote_queue_index;
        self.remote_queue_index = if current == from {
            to
        } else if from < current && current <= to {
            current - 1
        } else if to <= current && current < from {
            current + 1
        } else {
            current
        };
        self.mirror_remote_queue();
    }

    fn enqueue_remote(&mut self, track: RemoteTrack) {
        if self.remote_queue.iter().any(|known| known.id == track.id) {
            self.toast("已在在线播放队列中");
            return;
        }
        self.remote_queue.push(track);
        if self.remote_queue_index >= self.remote_queue.len() {
            self.remote_queue_index = self.remote_queue.len() - 1;
        }
        if self.remote_control_active() {
            self.mirror_remote_queue();
        }
        self.toast(format!(
            "已加入在线播放队列（{} 首）",
            self.remote_queue.len()
        ));
    }

    fn remote_step(&mut self, forward: bool) {
        if self.remote_queue.is_empty() {
            return;
        }
        let len = self.remote_queue.len();
        let next = if forward {
            if self.remote_queue_index + 1 < len {
                self.remote_queue_index + 1
            } else if matches!(self.state.repeat, RepeatMode::All | RepeatMode::Shuffle) {
                0
            } else {
                self.toast("已是最后一首");
                return;
            }
        } else if self.remote_queue_index > 0 {
            self.remote_queue_index - 1
        } else {
            return;
        };
        self.remote_queue_index = next;
        self.mirror_remote_queue();
        let track = self.remote_queue[next].clone();
        self.play_remote(track);
    }

    fn remote_advance_on_eof(&mut self) {
        if self.remote_queue_index + 1 < self.remote_queue.len()
            || (!self.config.playback.stop_after_queue
                && matches!(self.state.repeat, RepeatMode::All | RepeatMode::Shuffle))
        {
            self.remote_step(true);
        }
    }

    /// Start personal FM, remembering the ordinary queue as the restore point.
    fn start_fm(&mut self) {
        if self.brush.is_active() {
            self.toast("请先退出刷歌再开始私人 FM");
            return;
        }
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        provider.fm_reset();
        if self.fm.is_active() {
            // Restarting an existing session keeps the saved ordinary queue.
            self.fm.restart(Vec::new(), 0);
        } else {
            let (queue, saved_index) = self.ordinary_queue_snapshot();
            self.fm.start(queue, saved_index);
        }
        self.state.online.loading = false;
        self.state.online.fm = mm_ui::FmView {
            active: true,
            current: None,
            loading: true,
            message: None,
        };
        self.state.online.selection = 0;
        self.state.online.offset = 0;
        self.toast("私人 FM 已开始");
        self.request_fm_next(None);
    }

    fn request_fm_next(&mut self, current: Option<RemoteTrack>) {
        let Some(provider) = self.provider.clone() else {
            return;
        };
        self.fm.mark_waiting();
        self.state.online.fm.loading = true;
        self.state.online.fm.message = None;
        let tx = self.provider_tx.clone();
        self.recommendation_seq = self.recommendation_seq.wrapping_add(1);
        let seq = self.recommendation_seq;
        std::thread::spawn(move || {
            let result = authed_call(&provider, &tx, || provider.fm_next(current.as_ref()))
                .map_err(|err| err.to_string());
            let _ = tx.send(ProviderEvent::FmTracks { seq, result });
        });
    }

    fn start_fm_track(&mut self, track: RemoteTrack) {
        self.fm.set_current(track.clone());
        self.state.online.fm.active = true;
        self.state.online.fm.current = Some(track.clone());
        self.state.online.fm.loading = false;
        self.state.online.fm.message = None;
        self.state.online.selection = 0;
        self.state.online.offset = 0;
        self.play_remote(track);
    }

    /// Advance FM: play a buffered track immediately or ask for more.
    fn advance_fm(&mut self) {
        if !self.fm.is_active() {
            self.start_fm();
            return;
        }
        if self.fm.is_waiting() {
            return;
        }
        if let Some(track) = self.fm.next_buffered() {
            self.start_fm_track(track);
        } else if self.fm.needs_request() {
            let current = self.fm.current().cloned();
            self.request_fm_next(current);
        }
    }

    fn fm_trash(&mut self, track: RemoteTrack) {
        let Some(provider) = self.provider.clone() else {
            return;
        };
        self.state.online.fm.loading = true;
        self.state.online.fm.message = None;
        let tx = self.provider_tx.clone();
        self.recommendation_seq = self.recommendation_seq.wrapping_add(1);
        let seq = self.recommendation_seq;
        std::thread::spawn(move || {
            let feedback = authed_call(&provider, &tx, || {
                provider.fm_feedback(&track, FmFeedback::Trash)
            });
            let result = match feedback {
                Ok(()) => authed_call(&provider, &tx, || provider.fm_next(Some(&track)))
                    .map_err(|err| err.to_string()),
                Err(err) => Err(format!("不喜欢提交失败：{err}")),
            };
            let _ = tx.send(ProviderEvent::FmTracks { seq, result });
        });
    }

    /// Exit FM and restore the ordinary queue saved when FM started.
    fn exit_fm(&mut self) {
        self.state.online.fm = mm_ui::FmView::default();
        self.state.online.loading = false;
        if !self.fm.is_active() {
            self.toast("私人 FM 未开始");
            return;
        }
        let saved = self.fm.exit();
        self.restore_ordinary_queue(saved, None);
        self.toast("已退出私人 FM，恢复原队列");
    }

    /// Drop FM when the user chooses another playback context.
    fn stop_fm_silent(&mut self) {
        if self.fm.is_active() {
            self.fm.abandon();
            self.state.online.fm = mm_ui::FmView::default();
        }
    }

    /// Optimistically flip the online heart; roll back on provider failure.
    fn toggle_like(&mut self, track: RemoteTrack) {
        let Some(provider) = self.provider.clone() else {
            self.state.online.liked_pending.remove(&track.id);
            self.state
                .online
                .set_liked_id(&track.id, !self.state.online.is_liked(&track.id));
            self.toast("在线音乐未启用");
            return;
        };
        if !self.state.account.is_logged_in() && !self.state.online.account.logged_in {
            let current = self.state.online.is_liked(&track.id);
            self.state.online.liked_pending.remove(&track.id);
            self.state.online.set_liked_id(&track.id, !current);
            self.toast("请先登录酷狗账号 · 按 U 打开账号");
            return;
        }
        let liked = self.state.online.is_liked(&track.id);
        let track_id = track.id.clone();
        let fm_current = self.fm.is_active()
            && self.fm.current().map(|current| current.id.as_str()) == Some(track_id.as_str());
        let tx = self.provider_tx.clone();
        std::thread::spawn(move || {
            let result = authed_call(&provider, &tx, || provider.set_track_liked(&track, liked))
                .map_err(|err| err.to_string());
            if result.is_ok() && fm_current {
                let feedback = if liked {
                    FmFeedback::Like
                } else {
                    FmFeedback::CancelLike
                };
                if let Err(err) = provider.fm_feedback(&track, feedback) {
                    tracing::warn!(%err, "FM like feedback failed");
                }
            }
            let _ = tx.send(ProviderEvent::LikeResult {
                track_id,
                liked,
                result,
            });
        });
    }

    fn open_comments(&mut self, track: RemoteTrack) {
        let mixsongid = mm_provider::TrackId::decode(&track.id)
            .map(|id| id.album_audio_id)
            .unwrap_or_default();
        if mixsongid.is_empty() {
            self.toast("该歌曲缺少评论 id");
            return;
        }
        self.state.online.comments = Some(CommentsModal::new(
            track.id.clone(),
            track.title.clone(),
            mixsongid.clone(),
        ));
        self.load_comments(track.id, mm_core::CommentSort::Hot, 1);
    }

    fn load_comments(&mut self, track_id: String, sort: mm_core::CommentSort, page: u32) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        self.comment_seq = self.comment_seq.wrapping_add(1);
        let seq = self.comment_seq;
        let tx = self.provider_tx.clone();
        std::thread::spawn(move || {
            let result = authed_call(&provider, &tx, || {
                provider.comments(&track_id, sort, page, 30)
            })
            .map_err(|err| err.to_string());
            let _ = tx.send(ProviderEvent::CommentsLoaded {
                seq,
                floor: false,
                result,
            });
        });
    }

    fn load_comment_replies(
        &mut self,
        mixsongid: String,
        special_id: String,
        tid: String,
        page: u32,
    ) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        self.comment_seq = self.comment_seq.wrapping_add(1);
        let seq = self.comment_seq;
        let tx = self.provider_tx.clone();
        std::thread::spawn(move || {
            let request = mm_core::CommentReplyRequest {
                mixsongid,
                special_id,
                tid,
                page,
                page_size: 30,
            };
            let result = authed_call(&provider, &tx, || provider.comment_replies(&request))
                .map_err(|err| err.to_string());
            let _ = tx.send(ProviderEvent::CommentsLoaded {
                seq,
                floor: true,
                result,
            });
        });
    }

    fn open_mv(&mut self, track: RemoteTrack) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        self.state.online.mv = Some(MvModal::new(track.id.clone(), track.title.clone()));
        self.mv_seq = self.mv_seq.wrapping_add(1);
        let seq = self.mv_seq;
        let tx = self.provider_tx.clone();
        let track_id = track.id.clone();
        std::thread::spawn(move || {
            let result = authed_call(&provider, &tx, || provider.track_mvs(&track_id))
                .map_err(|err| err.to_string());
            let _ = tx.send(ProviderEvent::MvListLoaded { seq, result });
        });
    }

    fn load_mv_detail(&mut self, id: String) {
        let Some(provider) = self.provider.clone() else {
            self.toast("在线音乐未启用");
            return;
        };
        self.mv_seq = self.mv_seq.wrapping_add(1);
        let seq = self.mv_seq;
        let tx = self.provider_tx.clone();
        std::thread::spawn(move || {
            let result = authed_call(&provider, &tx, || provider.mv_detail(&id))
                .map_err(|err| err.to_string());
            let _ = tx.send(ProviderEvent::MvDetailLoaded { seq, result });
        });
    }

    fn open_url(&mut self, url: &str) {
        if url.trim().is_empty() {
            return;
        }
        match spawn_external_opener_with_grace(
            self.config.provider.mv_opener.as_deref(),
            url,
            self.external_open_tx.clone(),
            Arc::clone(&self.opener_stop),
            Duration::from_millis(800),
        ) {
            // FIX-12: success/failure is reported by the monitor thread once the
            // grace period (or an early exit) settles; open_url itself only
            // handles a failure to spawn the process at all.
            Ok(()) => {}
            Err(err) => {
                tracing::warn!(%url, %err, "cannot open external URL");
                self.copy_text(url);
                self.toast(format!(
                    "无法打开外部播放器（{err}），链接已复制/可手动复制：{url}"
                ));
            }
        }
    }

    fn on_external_open_result(&mut self, result: ExternalOpenResult) {
        if result.ok {
            self.toast(format!("已在外部打开：{}", result.url));
            return;
        }
        let reason = result
            .reason
            .unwrap_or_else(|| "外部打开器失败".to_string());
        tracing::warn!(url = %result.url, %reason, "external opener failed");
        self.copy_text(&result.url);
        self.toast(format!(
            "无法打开外部播放器（{reason}），链接已复制：{}",
            result.url
        ));
    }

    /// Copy text using the terminal clipboard escape (OSC 52).
    ///
    /// FIX-11: OSC 52 has no acknowledgement, so a terminal that silently
    /// ignores it cannot be detected from stdout. Every copy therefore also
    /// writes `<root>/clipboard-fallback.txt` atomically (temp file + rename);
    /// the toast names that path so the user can fall back to it.
    fn copy_text(&mut self, text: &str) {
        use std::io::Write as _;
        let fallback = self.paths.root().join("clipboard-fallback.txt");
        let outcome = copy_via_osc52_with_fallback(text, &fallback, |bytes| {
            let mut stdout = std::io::stdout();
            stdout.write_all(bytes).and_then(|_| stdout.flush())
        });
        match outcome {
            ClipboardOutcome::Sent {
                fallback,
                fallback_error: None,
            } => self.toast(format!(
                "已发送 OSC52；若终端未生效，可查看/复制 {}",
                fallback.display()
            )),
            ClipboardOutcome::Sent {
                fallback,
                fallback_error: Some(err),
            } => self.toast(format!(
                "已发送 OSC52，但写入备用文件失败（{err}）：{}",
                fallback.display()
            )),
            ClipboardOutcome::StdoutFailed {
                error,
                fallback: Ok(path),
            } => self.toast(format!(
                "终端剪贴板不可用（{error}），已写入文件：{}",
                path.display()
            )),
            ClipboardOutcome::StdoutFailed {
                error,
                fallback: Err(write_err),
            } => self.toast(format!(
                "复制到终端剪贴板失败：{error}；写入文件也失败：{write_err}"
            )),
        }
    }

    /// Nudge or reset the current track's own lyric offset (M5-04).
    fn adjust_lyrics_track_offset(&mut self, delta_ms: Option<i32>) {
        let Some(track) = self.state.now.track.clone() else {
            self.toast("当前没有正在播放的曲目");
            return;
        };
        let pref_key = lyric_pref_key(&track);
        let new_offset = match delta_ms {
            None => 0,
            Some(delta) => self.lyrics_track_offset_ms.saturating_add(delta).clamp(
                -mm_library::MAX_TRACK_LYRIC_OFFSET_MS,
                mm_library::MAX_TRACK_LYRIC_OFFSET_MS,
            ),
        };
        let result = if delta_ms.is_none() || new_offset == 0 {
            self.library.clear_track_lyric_offset(&pref_key)
        } else {
            self.library.set_track_lyric_offset(&pref_key, new_offset)
        };
        if let Err(err) = result {
            self.toast(format!("保存单曲歌词偏移失败：{err}"));
            return;
        }
        self.lyrics_track_offset_ms = new_offset;
        self.state.lyrics_track_offset_ms = new_offset;
        self.apply_lyrics_settings();
        if new_offset == 0 {
            self.toast("已重置本曲歌词偏移（仍应用全局偏移）".to_string());
        } else {
            let total = self.config.lyrics.offset_ms.saturating_add(new_offset);
            self.toast(format!(
                "本曲歌词偏移：{new_offset:+} ms（合计 {total:+} ms）"
            ));
        }
    }

    /// Export the visible lyrics as `.lrc` and `.txt` under `<root>/lyrics-export/` (M5-05).
    fn export_current_lyrics(&mut self) {
        if self.state.lyrics.lines.is_empty() {
            self.toast("当前没有可导出的歌词");
            return;
        }
        let title = self
            .state
            .now
            .track
            .as_ref()
            .map(|track| track.title.clone())
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| "lyrics".to_string());
        let dir = self.paths.root().join("lyrics-export");
        match write_lyrics_exports(
            &dir,
            &title,
            &self.state.lyrics,
            self.config.lyrics.show_translation,
            self.config.lyrics.show_romanization,
        ) {
            Ok((lrc_path, txt_path)) => self.toast(format!(
                "已导出歌词：{} / {}",
                lrc_path.display(),
                txt_path.display()
            )),
            Err(err) => self.toast(format!("导出歌词失败：{err}")),
        }
    }

    fn enqueue_paths(&mut self, paths: Vec<PathBuf>, play: bool) {
        let covers = self.paths.covers_dir();
        let mut tracks = Vec::new();
        let mut dirs = Vec::new();
        for path in paths {
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            match mm_library::scanner::read_track(&path, &covers) {
                Ok(mut track) => {
                    if let Ok(id) = self.library.upsert(track.clone()) {
                        track.id = id;
                    }
                    tracks.push(track);
                }
                Err(err) => {
                    self.toast(format!("读取失败：{} ({err})", path.display()));
                }
            }
        }
        if !dirs.is_empty() {
            self.library.scan(dirs);
        }
        if tracks.is_empty() {
            return;
        }
        if play {
            self.play_selection_queue(tracks, 0, 0);
        } else {
            self.player.enqueue(tracks.clone());
            self.state.queue.extend(tracks);
        }
        self.reload_library();
    }

    fn export_share_code(&mut self) {
        let code = mm_dsp::encode(&self.state.eq.settings, &mm_dsp::ALL_SHARE_GROUPS);
        self.state.eq.share_buffer = Some(code);
        self.state.eq.share_import = false;
        self.toast("分享码已生成");
    }

    fn import_share_code(&mut self, code: &str) {
        match mm_dsp::decode(code) {
            Ok(settings) => {
                self.state.eq.settings = settings.clone();
                self.state.eq.share_buffer = None;
                self.eq = settings.clone();
                self.player.apply_eq(settings);
                self.persist_eq();
                self.toast("分享码已导入");
            }
            Err(err) => {
                self.state.eq.message = Some(format!("导入失败：{err}"));
                self.toast(format!("导入失败：{err}"));
            }
        }
    }

    fn on_login_action(&mut self, action: LoginAction) {
        self.on_login_action_v060(action);
    }

    fn on_login_event(&mut self, event: LoginEvent) {
        self.on_login_event_v060(event);
    }

    fn shutdown(&mut self) {
        self.shutdown_v060();
        self.opener_stop.store(true, Ordering::Relaxed);
        self.persist_session();
        self.save_config();
        self.persist_eq();
        self.player.shutdown();
        self.library.shutdown();
        self.ipc = None;
    }
}

fn provider_display_name(provider: &KugouProvider) -> String {
    use mm_core::MusicProvider as _;
    provider.display_name().to_string()
}

/// Build the online provider from `cfg` and the stored session, or `None` when
/// online music is switched off.
///
/// Passed the session explicitly so a provider rebuilt at runtime (toggling
/// 启用在线音乐, changing the proxy or timeout) keeps the signed-in account
/// instead of dropping to the anonymous trial tier.
fn build_provider(
    cfg: &mm_core::ProviderSettings,
    auth: Option<AuthMaterial>,
) -> Option<Arc<KugouProvider>> {
    if !cfg.enabled {
        return None;
    }
    let provider = Arc::new(mm_provider::kugou(cfg));
    if let Some(auth) = auth {
        provider.set_auth(Some(auth));
    }
    Some(provider)
}

/// Length of a rendition that is clearly shorter than the track advertises.
///
/// The provider only marks an excerpt when it answered through `IsFreePart=1`.
/// A restricted track can also come back as a clip from the normal request, in
/// which case the only evidence is the advertised length against the delivered
/// one. The bar is deliberately wide (more than 20 s short **and** below 70 %),
/// so a slightly wrong catalogue duration is not mistaken for a paywall.
fn excerpt_secs(advertised_ms: u64, delivered_secs: Option<u32>) -> Option<u64> {
    let delivered = u64::from(delivered_secs.filter(|secs| *secs > 0)?);
    if advertised_ms == 0 {
        return None;
    }
    let advertised = advertised_ms / 1000;
    let short_by = advertised.saturating_sub(delivered);
    (short_by > 20 && delivered * 10 < advertised * 7).then_some(delivered)
}

/// True when a `Done` for `key` must still hand the file to the player.
///
/// A track that already started from its `.part` file is playing; loading it
/// again would restart it from the first second.
fn done_needs_reload(stream_key: Option<&str>, key: &str) -> bool {
    stream_key != Some(key)
}

/// A `.part` path is a cache file the download thread still owns.
fn is_partial_path(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()) == Some("part")
}

/// Resolve a queue jump while FM or brush was active: restore the saved ordinary
/// queue (dropping stale .part entries) and clamp the requested row.
fn fm_jump_target(queue: Vec<Track>, requested: usize) -> Option<(Vec<Track>, usize)> {
    let queue = without_partial(queue);
    if queue.is_empty() {
        return None;
    }
    let index = requested.min(queue.len() - 1);
    Some((queue, index))
}

fn playable_local(track: &Track) -> bool {
    track.source == mm_core::SourceKind::Local
        && track
            .path
            .as_deref()
            .is_none_or(|path| !is_partial_path(path))
}

fn without_partial(tracks: Vec<Track>) -> Vec<Track> {
    tracks.into_iter().filter(playable_local).collect()
}

/// Tell the decoder side that the download died, so it reports an error instead
/// of waiting for bytes that will never arrive.
fn fail_stream(progress: &Option<Arc<StreamProgress>>, message: &str) {
    if let Some(progress) = progress {
        progress.fail(message.to_string());
    }
}

/// The screens that render the merged now-playing page with lyrics.
fn shows_lyrics_page(screen: mm_ui::Screen) -> bool {
    matches!(
        screen,
        mm_ui::Screen::NowPlaying | mm_ui::Screen::Lyrics | mm_ui::Screen::Player
    )
}

/// Upper bound on the rows the local search tab keeps in memory.
const LOCAL_SEARCH_LIMIT: usize = 200;

/// Query the local index for the search screen.
///
/// Non-empty queries go through the database (`search_tracks`: CJK bigrams,
/// FTS5 and the LIKE fallback), so a query still matches tracks the browser
/// pane never loaded. An empty query lists the library in the configured order
/// — clearing the box shows everything again instead of clearing the database.
fn local_search(
    library: &LibraryHandle,
    query: &str,
    limit: usize,
    sort: mm_core::SortKey,
) -> mm_core::Result<Vec<Track>> {
    let query = query.trim();
    if query.is_empty() {
        library.tracks(TrackQuery::new().sort(sort).take(limit))
    } else {
        library.search_tracks(query, limit)
    }
}

/// Settings a CLI flag overrides for this run only.
///
/// Each entry pairs the value the flag forced with what config.toml held.
/// `save_config` writes the file's own value back when the field still has the
/// forced value, so `moremusic --no-mouse` or `--theme light` does not become
/// permanent after the next exit, while a settings change made during the run
/// still persists.
#[derive(Debug, Clone, Default)]
struct CliOverrides {
    theme: Option<(String, String)>,
    device: Option<(Option<String>, Option<String>)>,
    mouse: Option<(bool, bool)>,
}

impl CliOverrides {
    fn from_cli(cli: &Cli, on_disk: &Config) -> Self {
        Self {
            theme: cli
                .theme
                .as_ref()
                .map(|forced| (forced.clone(), on_disk.ui.theme.clone())),
            device: cli
                .device
                .as_ref()
                .map(|forced| (Some(forced.clone()), on_disk.audio.device.clone())),
            mouse: cli.no_mouse.then_some((false, on_disk.ui.mouse)),
        }
    }

    /// The config to persist: untouched CLI-forced fields get their file value
    /// back, anything the user changed during the run wins.
    fn apply_to(&self, current: &Config) -> Config {
        let mut out = current.clone();
        if let Some((forced, original)) = &self.theme
            && out.ui.theme == *forced
        {
            out.ui.theme = original.clone();
        }
        if let Some((forced, original)) = &self.device
            && out.audio.device == *forced
        {
            out.audio.device = original.clone();
        }
        if let Some((forced, original)) = self.mouse
            && out.ui.mouse == forced
        {
            out.ui.mouse = original;
        }
        out
    }
}

/// What the saved session should restore, after the config flags are applied.
#[derive(Debug, Clone, Default, PartialEq)]
struct RestorePlan {
    /// Persisted queue ids, in play order.
    queue: Vec<i64>,
    /// Index of the track that was playing.
    index: usize,
    /// Play head inside that track (0 when positions are not remembered).
    position_ms: u64,
    /// Volume at exit.
    volume: Option<f32>,
    /// Screen to reopen.
    screen: Option<mm_ui::Screen>,
}

/// Follow the original slot through filtering, even if a song appeared twice.
/// Legacy files still restore volume, windows and screen, but their ids alone
/// cannot safely identify a song or the position that belongs to it.
fn verified_queue(
    session: &SessionState,
    by_id: &HashMap<i64, Track>,
    position_ms: u64,
) -> (Vec<Track>, usize, u64) {
    use mm_core::config::SessionTrack;
    let mut tracks = Vec::new();
    let mut index = 0;
    let mut seek = 0;
    for (slot, (id, key)) in session.queue.iter().zip(&session.queue_keys).enumerate() {
        let (Some(track), Some(key)) = (by_id.get(id), key) else {
            continue;
        };
        if !playable_local(track)
            || !key.path.is_absolute()
            || SessionTrack::of(track).as_ref() != Some(key)
        {
            continue;
        }
        if slot <= session.index {
            index = tracks.len();
            if slot == session.index {
                seek = position_ms;
            }
        }
        tracks.push(track.clone());
    }
    (tracks, index, seek)
}

/// True when a provider answer for `(key, attempt)` still belongs to the online
/// track the user is waiting for or hearing.
/// True for the account playlist shown on the 我最喜爱 screen.
fn is_liked_playlist(list: &PlaylistDetail) -> bool {
    list.is_default || list.name.trim() == "我喜欢" || list.name.trim() == "我喜歡"
}

/// Consume the deferred seek if it belongs to `(key, attempt)` (FIX-05).
fn take_pending_seek(
    pending: &mut Option<PendingSeek>,
    key: &str,
    attempt: u64,
) -> Option<PendingSeek> {
    match pending.take() {
        Some(seek) if seek.key == key && seek.attempt == attempt => Some(seek),
        other => {
            *pending = other;
            None
        }
    }
}

/// Initial seek passed to `load_stream` from a deferred seek (0 means none).
fn initial_stream_seek(pending: Option<&PendingSeek>) -> Option<u64> {
    pending
        .map(|seek| seek.position_ms)
        .filter(|position_ms| *position_ms > 0)
}

/// Build the UI hint for a saved bucket, flagging a saved track that is no
/// longer in the context list (FIX-14).
fn resume_hint_from_bucket(
    context_key: String,
    display_name: &str,
    bucket: &mm_library::ResumeBucket,
    keys: &[String],
    titles: &[String],
) -> Option<mm_ui::ResumeHint> {
    if keys.is_empty() {
        return None;
    }
    let (index, missing_track) = match keys.iter().position(|item| item == &bucket.track_id_or_key)
    {
        Some(found) => (found, false),
        None => (0, true),
    };
    let track_title = titles
        .get(index)
        .cloned()
        .or_else(|| titles.first().cloned())
        .unwrap_or_default();
    Some(mm_ui::ResumeHint {
        context_key,
        display_name: display_name.to_string(),
        track_key: bucket.track_id_or_key.clone(),
        track_index: index,
        position_ms: bucket.position_ms,
        track_title,
        missing_track,
    })
}

/// True when a recovery answer still belongs to the active recovery target and
/// to the track the user is waiting for or hearing (FIX-01).
fn recovery_target_matches(
    target: &RecoveryTarget,
    request_id: u64,
    key: &str,
    pending_remote: &Option<(String, Track, u64)>,
    stream_key: Option<&str>,
    current_remote_id: Option<&str>,
) -> bool {
    let current_key_matches = pending_remote
        .as_ref()
        .map(|(pending_key, _, _)| pending_key.as_str())
        == Some(target.key.as_str())
        || stream_key == Some(target.key.as_str())
        // `current_remote_id` is cleared whenever remote playback is left or a
        // non-remote track takes over, so matching it is a valid identity guard
        // after BOTH `stream_key` and `pending_remote` were released on completion.
        || (pending_remote.is_none()
            && stream_key.is_none()
            && current_remote_id == Some(target.remote_id.as_str()));
    let remote_id_matches = current_remote_id == Some(target.remote_id.as_str());
    target.request_id == request_id && target.key == key && current_key_matches && remote_id_matches
}

/// Pick a non-empty cache/refetch key for `remote_id` even after
/// `pending_remote` and `stream_key` were cleared. Stale keys belonging to a
/// different track are ignored rather than triggering refetch of another track.
fn refetch_key_for_remote(
    pending_remote: &Option<(String, Track, u64)>,
    stream_key: Option<&str>,
    remote_id: &str,
    quality: AudioQuality,
) -> String {
    let prefix = format!("{remote_id}-");
    if let Some((key, _, _)) = pending_remote.as_ref()
        && !key.is_empty()
        && (key.starts_with(&prefix) || key.as_str() == remote_id)
    {
        return key.clone();
    }
    if let Some(key) = stream_key
        && !key.is_empty()
        && (key.starts_with(&prefix) || key == remote_id)
    {
        return key.to_string();
    }
    format!("{remote_id}-{}", quality_key(quality))
}

/// Resolve the online track to refetch from the candidate sources, preferring
/// the pending entry that matches the chosen cache key.
fn refetch_track_for_remote(
    pending_remote: &Option<(String, Track, u64)>,
    key: &str,
    remote_now: &Option<Track>,
    now_track: &Option<Track>,
    remote_id: &str,
) -> Option<Track> {
    if let Some((pending_key, track, _)) = pending_remote.as_ref()
        && pending_key == key
    {
        return Some(track.clone());
    }
    if let Some(track) = remote_now
        && track.remote_id.as_deref() == Some(remote_id)
    {
        return Some(track.clone());
    }
    now_track
        .as_ref()
        .filter(|track| {
            track.source == mm_core::SourceKind::Remote
                && (track.remote_id.as_deref() == Some(remote_id) || track.remote_id.is_none())
        })
        .cloned()
}

/// True when `track.path` is an existing local cache file, not an unfinished
/// `.part` download.
fn completed_local_file(track: &Track) -> bool {
    track.path.as_ref().is_some_and(|path| {
        path.extension()
            .is_none_or(|ext| !ext.eq_ignore_ascii_case("part"))
            && path.is_file()
    })
}

#[cfg(test)]
mod v060_refetch_identity_tests {
    use super::*;
    use std::io::Write;

    fn online_track(remote_id: &str, path: Option<std::path::PathBuf>) -> Track {
        let mut track = Track::local("");
        track.id = mm_core::TrackId::NONE;
        track.path = path;
        track.source = mm_core::SourceKind::Remote;
        track.provider = Some("kugou".to_string());
        track.remote_id = Some(remote_id.to_string());
        track.title = "在线曲目".to_string();
        track
    }

    #[test]
    fn refetch_key_is_derived_after_download_done_cleared_keys() {
        // Regression for: 流式播放重试失败：流式重取缺少曲目标识.
        let quality = parse_quality("flac");
        let key = refetch_key_for_remote(&None, None, "123|abcdef|||||456", quality);
        assert!(!key.is_empty());
        assert!(key.starts_with("123|abcdef|||||456-"), "key = {key}");
        assert_eq!(key, format!("123|abcdef|||||456-{}", quality_key(quality)));
    }

    #[test]
    fn refetch_key_ignores_other_tracks_stale_keys_and_keeps_matching_trial_key() {
        let quality = parse_quality("320");
        let stale_track = online_track("other-id", None);
        let pending = Some(("other-id-128".to_string(), stale_track, 9));
        assert_eq!(
            refetch_key_for_remote(&pending, Some("other-id-320"), "wanted-id", quality),
            format!("wanted-id-{}", quality_key(quality))
        );
        let matching = Some((
            "wanted-id-trial".to_string(),
            online_track("wanted-id", None),
            3,
        ));
        assert_eq!(
            refetch_key_for_remote(&matching, None, "wanted-id", quality),
            "wanted-id-trial"
        );
    }

    #[test]
    fn refetch_track_falls_back_to_remote_now_or_now_track() {
        let track = online_track("rid-1", None);
        let found =
            refetch_track_for_remote(&None, "rid-1-320", &Some(track.clone()), &None, "rid-1")
                .expect("track from remote_now");
        assert_eq!(found.remote_id.as_deref(), Some("rid-1"));
        let found_now =
            refetch_track_for_remote(&None, "rid-1-320", &None, &Some(track.clone()), "rid-1")
                .expect("track from now track");
        assert_eq!(found_now.remote_id.as_deref(), Some("rid-1"));
        assert!(
            refetch_track_for_remote(
                &None,
                "rid-1-320",
                &Some(online_track("other", None)),
                &Some(Track::local("/music/local.flac")),
                "rid-1",
            )
            .is_none()
        );
    }

    #[test]
    fn completed_local_file_ignores_part_files_and_accepts_existing_cache() {
        let dir = tempfile::tempdir().expect("tempdir");
        let final_path = dir.path().join("cache.flac");
        let part_path = dir.path().join("cache.flac.part");
        std::fs::write(&final_path, b"complete-audio").unwrap();
        std::fs::File::create(&part_path)
            .and_then(|mut f| f.write_all(b"partial"))
            .unwrap();
        assert!(completed_local_file(&online_track("rid", Some(final_path))));
        assert!(!completed_local_file(&online_track("rid", Some(part_path))));
        assert!(!completed_local_file(&online_track(
            "rid",
            Some(dir.path().join("missing.mp3"))
        )));
        assert!(!completed_local_file(&online_track("rid", None)));
    }

    #[test]
    fn recovery_target_matches_after_keys_cleared_only_for_same_current_remote() {
        let track = online_track("rid-9", None);
        let key = refetch_key_for_remote(&None, None, "rid-9", parse_quality("flac"));
        let target = RecoveryTarget {
            key: key.clone(),
            remote_id: "rid-9".to_string(),
            track,
            request_id: 7,
        };
        assert!(recovery_target_matches(
            &target,
            7,
            &key,
            &None,
            None,
            Some("rid-9")
        ));
        assert!(!recovery_target_matches(
            &target, 7, &key, &None, None, None,
            // remote playback left or switched to local
        ));
        assert!(!recovery_target_matches(
            &target,
            7,
            &key,
            &None,
            None,
            Some("rid-other")
        ));
    }
}

/// Apply the provider answer for an optimistic online-heart toggle.
fn apply_like_result(
    state: &mut AppState,
    track_id: &str,
    liked: bool,
    result: Result<(), String>,
) -> Result<(), String> {
    state.online.liked_pending.remove(track_id);
    match &result {
        Ok(()) => state.online.set_liked_id(track_id, liked),
        Err(_) => state.online.set_liked_id(track_id, !liked),
    }
    result
}

/// True when a search answer belongs to the latest search request.
fn search_answer_current(answer_seq: u64, current_seq: u64) -> bool {
    answer_seq == current_seq
}

/// Apply a categorized search page only when it is not stale.
fn apply_search_answer(
    state: &mut AppState,
    answer_seq: u64,
    current_seq: u64,
    page: CategorySearchPage,
    append: bool,
) -> bool {
    if !search_answer_current(answer_seq, current_seq) {
        return false;
    }
    state.online.message = None;
    state.set_online_results(page, append);
    true
}

/// Build the external-opener command for a URL.
///
/// FIX-12: a configured template is tokenized with double/single quotes and
/// backslash escapes (never through a shell); `{url}` is substituted inside any
/// argument, or the URL is appended when no argument contains the placeholder.
/// Empty templates use the platform default opener. Windows uses
/// `rundll32.exe url.dll,FileProtocolHandler <url>` directly instead of
/// `cmd /C start` so `%`/`&` in the URL can never be interpreted by a shell.
fn external_opener_command(
    opener: Option<&str>,
    url: &str,
) -> Result<(String, Vec<String>), String> {
    if let Some(template) = opener.map(str::trim).filter(|text| !text.is_empty()) {
        let mut tokens = tokenize_opener_template(template)?;
        if tokens.is_empty() {
            return Err("外部打开命令为空".to_string());
        }
        let program = tokens.remove(0);
        let has_placeholder = tokens.iter().any(|part| part.contains("{url}"));
        let mut args: Vec<String> = tokens
            .into_iter()
            .map(|part| part.replace("{url}", url))
            .collect();
        if !has_placeholder {
            args.push(url.to_string());
        }
        return Ok((program, args));
    }
    #[cfg(target_os = "windows")]
    {
        Ok((
            "rundll32.exe".to_string(),
            vec!["url.dll,FileProtocolHandler".to_string(), url.to_string()],
        ))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(("open".to_string(), vec![url.to_string()]))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Ok(("xdg-open".to_string(), vec![url.to_string()]))
    }
}

/// Tokenize an opener template: whitespace separates arguments, double/single
/// quotes group text, and a backslash escapes the next character.
fn tokenize_opener_template(template: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = template.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                let Some(next) = chars.next() else {
                    return Err("外部打开命令模板以转义符结尾".to_string());
                };
                current.push(next);
                in_token = true;
            }
            '"' | '\'' => {
                if let Some(open) = quote {
                    if open == ch {
                        quote = None;
                    } else {
                        current.push(ch);
                    }
                } else {
                    quote = Some(ch);
                    in_token = true;
                }
            }
            c if c.is_whitespace() && quote.is_none() => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            c => {
                current.push(c);
                in_token = true;
            }
        }
    }
    if quote.is_some() {
        return Err("外部打开命令模板引号未闭合".to_string());
    }
    if in_token {
        tokens.push(current);
    }
    Ok(tokens)
}

/// Validate a URL before handing it to an external opener (FIX-12): only
/// http/https and no quote or control characters.
fn validate_external_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("URL 为空".to_string());
    }
    if trimmed
        .chars()
        .any(|c| c == '"' || c == '\n' || c == '\r' || c.is_control())
    {
        return Err("URL 含有不允许的引号或控制字符".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err("仅允许打开 http/https 链接".to_string());
    }
    Ok(())
}

/// Spawn the external opener and monitor it on a detached thread (FIX-12).
///
/// Within `grace`, a non-zero exit reports failure; a zero exit or a process
/// still running after `grace` reports success. The monitor then keeps polling
/// `try_wait` until the child exits (reaping it) or `stop` is set at app
/// shutdown, so long-running players never leave zombies or block exit.
fn spawn_external_opener_with_grace(
    opener: Option<&str>,
    url: &str,
    tx: crossbeam_channel::Sender<ExternalOpenResult>,
    stop: Arc<AtomicBool>,
    grace: Duration,
) -> std::io::Result<()> {
    validate_external_url(url)
        .map_err(|msg| std::io::Error::new(std::io::ErrorKind::InvalidInput, msg))?;
    let (program, args) = external_opener_command(opener, url)
        .map_err(|msg| std::io::Error::new(std::io::ErrorKind::InvalidInput, msg))?;
    if program.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "外部打开命令为空",
        ));
    }
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let url_owned = url.to_string();
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let mut reported = false;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !reported {
                        if status.success() {
                            let _ = tx.send(ExternalOpenResult {
                                url: url_owned.clone(),
                                ok: true,
                                reason: None,
                            });
                        } else {
                            let code = status
                                .code()
                                .map(|code| code.to_string())
                                .unwrap_or_else(|| "未知".to_string());
                            let _ = tx.send(ExternalOpenResult {
                                url: url_owned.clone(),
                                ok: false,
                                reason: Some(format!("外部打开器退出码 {code}")),
                            });
                        }
                    }
                    break;
                }
                Ok(None) => {
                    if !reported && started.elapsed() >= grace {
                        reported = true;
                        let _ = tx.send(ExternalOpenResult {
                            url: url_owned.clone(),
                            ok: true,
                            reason: None,
                        });
                    }
                    if stop.load(Ordering::Relaxed) {
                        // Leave a long-running opener to the OS at app exit.
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(err) => {
                    if !reported {
                        let _ = tx.send(ExternalOpenResult {
                            url: url_owned.clone(),
                            ok: false,
                            reason: Some(format!("无法等待外部打开器状态：{err}")),
                        });
                    }
                    break;
                }
            }
        }
    });
    Ok(())
}

/// Outcome of an OSC 52 copy attempt with the fallback file (FIX-11).
#[derive(Debug, PartialEq, Eq)]
enum ClipboardOutcome {
    Sent {
        fallback: PathBuf,
        fallback_error: Option<String>,
    },
    StdoutFailed {
        error: String,
        fallback: Result<PathBuf, String>,
    },
}

/// Write `text` to `path` atomically (unique temp file in the same directory,
/// then rename), so concurrent or interrupted copies never truncate the file.
fn write_atomic_file(path: &Path, text: &str) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("clipboard-fallback.txt");
    let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(".{name}.{}.{}.tmp", std::process::id(), unique));
    {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
    }
    if let Err(err) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(err);
    }
    Ok(path.to_path_buf())
}

/// Send the OSC 52 sequence through `write_stdout` and always persist the
/// fallback file, even when stdout accepts the sequence (terminals silently
/// ignore OSC 52, so stdout success is not proof of a working clipboard).
fn copy_via_osc52_with_fallback<F>(
    text: &str,
    fallback_path: &Path,
    write_stdout: F,
) -> ClipboardOutcome
where
    F: FnOnce(&[u8]) -> std::io::Result<()>,
{
    let sequence = osc52_sequence(text);
    match write_stdout(sequence.as_bytes()) {
        Ok(()) => match write_atomic_file(fallback_path, text) {
            Ok(path) => ClipboardOutcome::Sent {
                fallback: path,
                fallback_error: None,
            },
            Err(err) => ClipboardOutcome::Sent {
                fallback: fallback_path.to_path_buf(),
                fallback_error: Some(err.to_string()),
            },
        },
        Err(err) => ClipboardOutcome::StdoutFailed {
            error: err.to_string(),
            fallback: write_atomic_file(fallback_path, text).map_err(|err| err.to_string()),
        },
    }
}

fn online_key_current(
    pending: &Option<(String, Track, u64)>,
    stream_key: Option<&str>,
    stream_attempt: Option<u64>,
    key: &str,
    attempt: u64,
) -> bool {
    pending
        .as_ref()
        .is_some_and(|(pending_key, _, pending_attempt)| {
            pending_key == key && *pending_attempt == attempt
        })
        || (stream_key == Some(key) && stream_attempt == Some(attempt))
}

/// Handle a failed online resolve: drop the pending guard when it belongs to
/// `(key, attempt)`, and say whether the failure still concerns the current
/// action.
fn fail_pending_remote(
    pending: &mut Option<(String, Track, u64)>,
    stream_key: Option<&str>,
    stream_attempt: Option<u64>,
    key: &str,
    attempt: u64,
) -> bool {
    let matched = pending
        .as_ref()
        .is_some_and(|(pending_key, _, pending_attempt)| {
            pending_key == key && *pending_attempt == attempt
        });
    if matched {
        *pending = None;
    }
    matched || (stream_key == Some(key) && stream_attempt == Some(attempt))
}

/// Decide what to restore: `playback.resumeOnStart` gates the queue,
/// `playback.rememberPosition` the play head, `ui.restoreScreen` the screen.
///
/// With `restoreScreen` off — or when the session saved no screen (first run,
/// `--no-restore`) — the start-up screen is `ui.startScreen` (the Settings row
/// 启动界面); it must not stay dead config. An unknown key falls back to Home.
fn restore_plan(session: &SessionState, config: &Config) -> RestorePlan {
    // The six sidebar tools are floating windows now, never start-up pages: an
    // old session or `ui.startScreen` pointing at one falls back to Home
    // instead of popping a window on launch.
    let sanitize = |screen: mm_ui::Screen| {
        if screen.is_tool() {
            mm_ui::Screen::Home
        } else {
            screen
        }
    };
    let restored = if config.ui.restore_screen {
        session
            .screen
            .as_deref()
            .and_then(mm_ui::Screen::from_key)
            .map(sanitize)
    } else {
        None
    };
    let screen = Some(
        restored
            .or_else(|| mm_ui::Screen::from_key(&config.ui.start_screen).map(sanitize))
            .unwrap_or(mm_ui::Screen::Home),
    );
    if !config.playback.resume_on_start {
        return RestorePlan {
            // The volume is a preference, not part of the queue: keep restoring
            // it even when 启动时继续 is off.
            volume: session.volume,
            screen,
            ..RestorePlan::default()
        };
    }
    RestorePlan {
        queue: session.queue.clone(),
        index: session.index,
        position_ms: if config.playback.remember_position {
            session.position_ms
        } else {
            0
        },
        volume: session.volume,
        screen,
    }
}

/// The session the app starts from: `--no-restore` ignores the saved file
/// instead of loading it and pretending not to.
fn session_for_start(paths: &AppPaths, cli: &Cli) -> SessionState {
    if cli.no_restore {
        SessionState::default()
    } else {
        session::load(paths)
    }
}

/// Run a provider call that may exchange an expired token, and hand the fresh
/// session back to the app when it did. Without this, a refresh triggered by a
/// search or stream stayed only in provider memory: `account.json` kept the old
/// token and the account page showed the old hint.
fn authed_call<T>(
    provider: &KugouProvider,
    tx: &Sender<ProviderEvent>,
    op: impl FnMut() -> Result<T, mm_core::provider::ProviderError>,
) -> Result<T, mm_core::provider::ProviderError> {
    let before = provider.auth().map(|auth| auth.token);
    let result = provider.with_auth_retry(op);
    if let Some(auth) = provider.auth()
        && before.as_deref() != Some(auth.token.as_str())
    {
        let _ = tx.send(ProviderEvent::AuthRefreshed(Box::new(auth)));
    }
    result
}

/// Exchange an expired token off the UI thread.
///
/// `Ok(None)` means the token was still fresh (no network). A failed refresh
/// leaves the stored token installed — the thread only reports it, and
/// `mm-provider` guarantees the old session survives (`ensure_fresh`).
fn spawn_token_refresh(provider: Arc<KugouProvider>, tx: Sender<ProviderEvent>) {
    if !provider.auth_needs_refresh() {
        return;
    }
    std::thread::spawn(move || match provider.ensure_fresh() {
        // The UI thread persists the refreshed session: that way a logout
        // that happened during this request can still reject the late token
        // instead of the worker recreating account.json behind its back.
        Ok(Some(auth)) => {
            let _ = tx.send(ProviderEvent::AuthRefreshed(Box::new(auth)));
        }
        Ok(None) => {}
        Err(err) => {
            tracing::warn!("token refresh failed; keeping the stored session: {err}");
            let _ = tx.send(ProviderEvent::AuthRefreshFailed(err.to_string()));
        }
    });
}

/// Stable key for a track's lyrics: the local path when there is one, else the
/// provider id.
///
/// What the lyrics pane should hold for a freshly loaded local track.
///
/// A document with timing is final: it is shown as `Loaded` and no lookup runs.
/// Anything else (nothing at all, or plain text without a single timestamp)
/// shows what there is and reports `Empty`, which is the signal that the online
/// pipeline may take over.
fn local_lyric_state(local: Option<Lyrics>) -> (Lyrics, mm_ui::LyricsStatus) {
    match local {
        Some(lyrics) if mm_lyrics::has_timing(&lyrics) => {
            let status = mm_ui::LyricsStatus::Loaded {
                origin: local_origin(&lyrics),
                detail: format!("本地 {}", lyrics.format.to_uppercase()),
            };
            (lyrics, status)
        }
        // Untimed text still beats a blank pane, so it is shown while the
        // lookup replaces it.
        other => (other.unwrap_or_default(), mm_ui::LyricsStatus::Empty),
    }
}

/// Whether this track is worth an online lookup right now.
///
/// `force` (the lyrics screen's `r`) is the user saying the document on screen
/// is not what they wanted: it overrides everything below.
///
/// `attempt` is the remembered outcome of an earlier lookup for this very
/// track: `Some(true)` when it produced a document, `Some(false)` when it
/// failed. A failure is never retried automatically, or an offline network
/// would be hit on every loop; a success is re-asked only when the pane no
/// longer holds its document (the cache had to evict it), which keeps a long
/// list loop from losing its lyrics for good. `pane_documented` means the
/// pane already holds a document (`Loaded`) for this track, which is itself
/// the answer and never triggers another automatic lookup.
fn online_fetch_wanted(force: bool, pane_documented: bool, attempt: Option<bool>) -> bool {
    if force {
        return true;
    }
    !pane_documented && attempt != Some(false)
}

/// Derive the visible lyric document from the untouched `raw` document under
/// `settings` (script conversion and global offset).
///
/// Never convert in place: the raw document is kept so switching 原始 -> 繁体 ->
/// 原始 restores the exact source characters.
fn lyric_view(mut raw: Lyrics, settings: &LyricsSettings, track_offset_ms: i32) -> Lyrics {
    raw.script = mm_core::ScriptVariant::Original;
    let mut effective = settings.clone();
    effective.offset_ms = settings.offset_ms.saturating_add(track_offset_ms);
    mm_lyrics::apply_settings(&mut raw, &effective);
    // M5-04: hide lines matching the user's filter regex (invalid patterns are
    // validated when saved and left unchanged here rather than hiding lyrics).
    mm_lyrics::filter_lyrics(&raw, &settings.filter_regex)
}

/// Stable per-track key for lyric preferences (offset + manual version choice).
fn lyric_pref_key(track: &Track) -> String {
    lyric_identity_key(track)
}

/// OSC 52 clipboard escape sequence carrying `text` base64-encoded (M5-05).
///
/// Pure helper so the terminal-clipboard sequence format is unit-testable
/// without touching stdout; [`App::copy_text`] writes it and falls back to a
/// file when the terminal rejects it.
pub(crate) fn osc52_sequence(text: &str) -> String {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    format!("\x1b]52;c;{encoded}\x07")
}

/// Filesystem-safe base name for exported lyrics (M5-05).
fn sanitize_export_name(title: &str) -> String {
    let base: String = title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let base: String = base.trim().trim_matches('_').chars().take(80).collect();
    if base.is_empty() {
        "lyrics".to_string()
    } else {
        base
    }
}

/// Write `.lrc` and `.txt` exports into `dir`; returns the two paths.
fn write_lyrics_exports(
    dir: &Path,
    title: &str,
    lyrics: &Lyrics,
    include_translation: bool,
    include_romanization: bool,
) -> Result<(PathBuf, PathBuf), String> {
    std::fs::create_dir_all(dir).map_err(|err| format!("创建导出目录失败：{err}"))?;
    let base = sanitize_export_name(title);
    let lrc = mm_lyrics::export_lrc_text(lyrics, include_translation, include_romanization);
    let txt = mm_lyrics::format_plain_text_with(lyrics, include_translation, include_romanization);
    let lrc_path = dir.join(format!("{base}.lrc"));
    let txt_path = dir.join(format!("{base}.txt"));
    std::fs::write(&lrc_path, lrc)
        .and_then(|()| std::fs::write(&txt_path, txt))
        .map_err(|err| format!("写入歌词文件失败：{err}"))?;
    Ok((lrc_path, txt_path))
}

/// Stable key identifying a track inside a resume bucket.
fn resume_track_key(track: &Track) -> String {
    lyric_identity_key(track)
}

/// Stable key identifying an online track inside a resume bucket (matches
/// [`resume_track_key`] for a `to_track`-built remote `Track`).
fn resume_key_for_remote(remote: &RemoteTrack) -> String {
    format!("online:kugou:{}", remote.id)
}

/// What the lyrics pane should hold for a track that just (re)started.
///
/// A loop re-emits the same `Track` and the state clears the pane on that
/// event, so the rule decides what comes back: local timed lyrics first,
/// then the document an earlier lookup resolved for this very track, then
/// plain local text (shown while a lookup may still run), then nothing.
fn lyric_state_for_track(
    local: Option<Lyrics>,
    remembered: Option<(Lyrics, mm_ui::LyricsStatus)>,
) -> (Lyrics, mm_ui::LyricsStatus) {
    let (lyrics, status) = local_lyric_state(local);
    if matches!(status, mm_ui::LyricsStatus::Loaded { .. }) {
        return (lyrics, status);
    }
    remembered.unwrap_or((lyrics, status))
}

/// Fold one finished lookup into the pane.
///
/// Split out of [`App::on_provider_event`] so the late-result rule can be
/// exercised without a terminal or an audio device: an answer whose key no
/// longer matches `pending` is dropped, because it describes a track the user
/// has already left.
fn apply_lyric_result(
    state: &mut AppState,
    pending: &mut Option<PendingLyrics>,
    attempted: &mut HashMap<String, (bool, String)>,
    result: LyricsResult,
) -> Option<AppliedLyrics> {
    // FIX-10: both the track key and the request generation must match.
    let matches = pending
        .as_ref()
        .is_some_and(|pending| pending.key == result.key && pending.seq == result.seq);
    if !matches {
        return None;
    }
    *pending = None;
    match result.lyrics {
        Some(lyrics) => {
            let detail = result.detail;
            let status = mm_ui::LyricsStatus::Loaded {
                origin: mm_ui::LyricOrigin::Online,
                detail: detail.clone(),
            };
            state.set_lyrics(lyrics.clone());
            state.set_lyrics_status(status.clone());
            attempted.insert(result.key.clone(), (true, detail));
            // Hand the document back so the caller can keep it for a later
            // repeat of this track.
            Some(AppliedLyrics {
                key: result.key,
                lyrics,
                status,
            })
        }
        None => {
            let error = result.error.unwrap_or_else(|| "未找到歌词".to_string());
            state.set_lyrics_status(mm_ui::LyricsStatus::Failed(error.clone()));
            state.set_toast(format!("未找到歌词：{error}"));
            attempted.insert(result.key, (false, error));
            // A failure has no document to show again; the negative attempt
            // already stops the automatic retry.
            None
        }
    }
}

/// Cap on remembered lyric documents (see [`App::lyrics_documents`]).
const LYRICS_DOCUMENT_CAP: usize = 64;

/// Remember `applied`, evicting the oldest document past the cap.
fn store_lyrics_document(
    documents: &mut HashMap<String, (Lyrics, mm_ui::LyricsStatus)>,
    order: &mut VecDeque<String>,
    applied: AppliedLyrics,
) {
    if documents
        .insert(applied.key.clone(), (applied.lyrics, applied.status))
        .is_none()
    {
        order.push_back(applied.key);
    }
    while order.len() > LYRICS_DOCUMENT_CAP {
        if let Some(oldest) = order.pop_front() {
            documents.remove(&oldest);
        }
    }
}

/// Stable identity of a track for lyric bookkeeping.
///
/// Used to remember attempts ([`App::lyrics_attempted`]) and to recognise a
/// result that belongs to a track the user already left.
fn track_lyric_key(track: &Track) -> String {
    match (track.source, track.path.as_deref()) {
        (mm_core::SourceKind::Local, Some(path)) => path.display().to_string(),
        _ => track
            .remote_id
            .clone()
            .unwrap_or_else(|| format!("{} · {}", track.artist, track.title)),
    }
}

/// The rendition hash inside an encoded [`mm_provider::TrackId`].
///
/// A remote `Track::remote_id` is that wire form, so the hash the lyric search
/// wants is already stored; a local track has none.
fn playback_hash_of(id: &str) -> Option<String> {
    mm_provider::TrackId::decode(id)
        .and_then(|id| id.playback_hash().map(str::to_string))
        .filter(|hash| !hash.is_empty())
}

/// Footer label for an online document: `在线 KRC · 晴天 · 周杰伦`.
fn online_detail(remote: &mm_core::RemoteLyric, format: &str) -> String {
    let kind = if format.eq_ignore_ascii_case("krc") {
        "KRC"
    } else {
        "LRC"
    };
    let mut detail = format!("在线 {kind}");
    for part in [
        remote.matched_title.as_deref(),
        remote.matched_artist.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter(|part| !part.trim().is_empty())
    {
        detail.push_str(" · ");
        detail.push_str(part);
    }
    detail
}

/// Where a locally read document came from, judged by its `format` label.
fn local_origin(lyrics: &Lyrics) -> mm_ui::LyricOrigin {
    if lyrics.format.eq_ignore_ascii_case("embedded") {
        mm_ui::LyricOrigin::Embedded
    } else if lyrics.format.eq_ignore_ascii_case("krc") || lyrics.format.eq_ignore_ascii_case("lrc")
    {
        mm_ui::LyricOrigin::Sidecar
    } else {
        mm_ui::LyricOrigin::None
    }
}

fn parse_quality(value: &str) -> AudioQuality {
    match value.trim().to_ascii_lowercase().as_str() {
        "high" | "320" | "高清" => AudioQuality::High,
        "lossless" | "flac" | "无损" => AudioQuality::Lossless,
        "hires" | "hi-res" | "超高" => AudioQuality::HiRes,
        _ => AudioQuality::Standard,
    }
}

fn quality_key(quality: AudioQuality) -> &'static str {
    match quality {
        AudioQuality::Standard => "128",
        AudioQuality::High => "320",
        AudioQuality::Lossless => "flac",
        AudioQuality::HiRes => "hires",
    }
}

fn parse_script(value: &str) -> mm_core::ScriptVariant {
    match value.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "simplified" | "简体" => mm_core::ScriptVariant::Simplified,
        "traditional" | "繁体" => mm_core::ScriptVariant::Traditional,
        "traditionalvariants" | "traditional-variants" | "variant" | "variants" | "异体繁体" => {
            mm_core::ScriptVariant::TraditionalVariants
        }
        "traditionaltw" | "traditional-tw" | "台湾正体" => {
            mm_core::ScriptVariant::TraditionalTw
        }
        "traditionalhk" | "traditional-hk" | "香港正体" => {
            mm_core::ScriptVariant::TraditionalHk
        }
        _ => mm_core::ScriptVariant::Original,
    }
}

fn parse_repeat(value: &str) -> RepeatMode {
    match value.trim().to_ascii_lowercase().as_str() {
        "all" | "列表循环" => RepeatMode::All,
        "one" | "单曲循环" => RepeatMode::One,
        // `RepeatMode::Shuffle` is the fourth step of the repeat cycle and is
        // what `playback.repeat = "shuffle"` in config.toml means.
        "shuffle" | "random" | "rnd" | "随机播放" => RepeatMode::Shuffle,
        _ => RepeatMode::Off,
    }
}

/// Parse the 输出设备 text row; blank / 自动 / auto mean the system default.
fn parse_output_device(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed == "自动" || trimmed.eq_ignore_ascii_case("auto") {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "on" | "yes" | "是"
    )
}

fn num_u32(value: &str, fallback: u32) -> u32 {
    value.trim().parse().unwrap_or(fallback)
}

fn num_u64(value: &str, fallback: u64) -> u64 {
    value.trim().parse().unwrap_or(fallback)
}

fn num_i64(value: &str, fallback: i64) -> i64 {
    value.trim().parse().unwrap_or(fallback)
}

fn num_f32(value: &str, fallback: f32) -> f32 {
    value.trim().parse().unwrap_or(fallback)
}

/// Disk cache path of an online cover: stable per URL, under `covers/`.
fn online_cover_cache_path(covers_dir: &Path, url: &str) -> PathBuf {
    covers_dir.join(format!(
        "online-{}.jpg",
        mm_library::sha1_hex(url.as_bytes())
    ))
}

/// Download a remote cover, normalise it to JPEG and write it to the cache.
fn download_online_cover(
    provider: &KugouProvider,
    url: &str,
    covers_dir: &Path,
) -> Result<(Vec<u8>, PathBuf), String> {
    let bytes = provider.cover(url).map_err(|err| err.to_string())?;
    let jpeg =
        mm_library::scanner::encode_cover(&bytes).ok_or_else(|| "封面图片无法解码".to_string())?;
    std::fs::create_dir_all(covers_dir).map_err(|err| err.to_string())?;
    let dest = online_cover_cache_path(covers_dir, url);
    let seq = ONLINE_COVER_TMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dest.with_extension(format!("jpg.{}.{seq}.part", std::process::id()));
    std::fs::write(&tmp, &jpeg).map_err(|err| err.to_string())?;
    if let Err(err) = std::fs::rename(&tmp, &dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.to_string());
    }
    Ok((jpeg, dest))
}

/// Unique suffix for the temporary file of one cover download.
static ONLINE_COVER_TMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Entry point shared by main: build the config, then run the TUI.
pub fn run(cli: Cli) -> anyhow::Result<()> {
    let paths = match &cli.config_dir {
        Some(dir) => AppPaths::at(dir.clone()),
        None => AppPaths::discover(),
    };
    paths
        .ensure()
        .context("cannot create the config directory")?;

    let request = if cli.paths.is_empty() {
        IpcRequest::Status
    } else {
        IpcRequest::Enqueue {
            // IPC is handled in another process, potentially in another cwd.
            paths: cli
                .paths
                .iter()
                .map(std::path::absolute)
                .collect::<std::io::Result<_>>()?,
            play: true,
        }
    };
    if let Some(IpcReply { message, .. }) =
        try_send(&paths, &request).context("cannot reach the running instance")?
    {
        println!("{message}");
        return Ok(());
    }

    let (mut config, config_error) = Config::load_or_default(&paths);
    let on_disk = config.clone();
    session::apply_overrides(&mut config, &cli);
    let eq = session::load_eq_or_default(&paths);

    let mut guard = TermGuard::enter(config.ui.mouse)?;
    let picker = mm_ui::init_picker();
    let state = AppState::with_config(Some(picker), &config);
    let app = match App::new(&cli, state, paths, config, &on_disk, eq) {
        Ok(app) => app,
        Err(err) => {
            guard.restore();
            return Err(err);
        }
    };
    if let Some(message) = config_error {
        let _ = message;
    }
    let terminal = guard.terminal();
    let result = app.run(terminal);
    guard.restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_core::{LibrarySettings, SessionState};
    use mm_ui::{DialogState, Screen};

    /// Focus the confirming (last) button, which is what a mouse click on
    /// 「确定」 does before it emits `Action::Confirm`.
    fn focus_confirm(state: &mut AppState) {
        if let Some(dialog) = state.dialog.as_mut() {
            dialog.focus = dialog.button_count().saturating_sub(1);
        }
    }

    #[test]
    fn scan_terminal_events_clear_progress_and_replace_the_report() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(dir.path());
        paths.ensure().unwrap();
        let mut config = Config::default();
        config.provider.enabled = false;
        config.library.watch = false;
        let mut app = App::new(
            &Cli::default(),
            AppState::with_config(None, &config),
            paths,
            config.clone(),
            &config,
            EqSettings::default(),
        )
        .unwrap();

        app.on_library_event(LibEvent::Scan(mm_library::ScanProgress::default()));
        assert!(app.state.scan.is_some());
        assert!(app.scan_started.is_some());
        app.on_library_event(LibEvent::ScanDone(mm_library::ScanReport::default()));
        assert!(app.state.scan.is_none());
        assert!(app.scan_started.is_none());
        let report = app.state.scan_report.as_mut().unwrap();
        assert!(!report.is_open());
        report.open();

        app.on_library_event(LibEvent::Scan(mm_library::ScanProgress::default()));
        app.on_library_event(LibEvent::ScanFailed("test scan failure".to_owned()));
        assert!(app.state.scan.is_none());
        assert!(app.scan_started.is_none());
        assert!(app.state.scan_report.as_ref().unwrap().is_open());
        assert_eq!(app.state.last_error.as_deref(), Some("test scan failure"));
        assert!(app.state.toast.as_ref().unwrap().0.contains("扫描失败"));
        app.shutdown();
    }

    #[test]
    fn lyrics_page_aliases_all_sync_and_refresh_lyrics() {
        // Player, Lyrics and NowPlaying all render the merged page with the
        // lyric pane; following and `r` must treat them alike.
        for screen in [Screen::NowPlaying, Screen::Lyrics, Screen::Player] {
            assert!(shows_lyrics_page(screen), "{screen:?}");
        }
        assert!(!shows_lyrics_page(Screen::Home));
        assert!(!shows_lyrics_page(Screen::Queue));
    }

    #[test]
    fn cli_overrides_are_not_written_back_unless_the_session_changed_them() {
        let mut on_disk = Config::default();
        on_disk.ui.theme = "moekoe".to_string();
        on_disk.audio.device = Some("Speakers".to_string());
        on_disk.ui.mouse = true;
        let cli = Cli {
            theme: Some("light".to_string()),
            device: Some("HDMI".to_string()),
            no_mouse: true,
            ..Cli::default()
        };
        let mut runtime = on_disk.clone();
        session::apply_overrides(&mut runtime, &cli);
        let overrides = CliOverrides::from_cli(&cli, &on_disk);
        let saved = overrides.apply_to(&runtime);
        assert_eq!(saved.ui.theme, "moekoe");
        assert_eq!(saved.audio.device.as_deref(), Some("Speakers"));
        assert!(saved.ui.mouse);

        // A settings change made during the session still persists.
        runtime.ui.theme = "mono".to_string();
        runtime.audio.device = Some("USB DAC".to_string());
        let saved = overrides.apply_to(&runtime);
        assert_eq!(saved.ui.theme, "mono");
        assert_eq!(saved.audio.device.as_deref(), Some("USB DAC"));
    }

    #[test]
    fn a_failed_resolve_releases_the_pending_guard() {
        let mut pending = Some((
            "song-1-lossless".to_string(),
            Track::local("/music/song.flac"),
            7,
        ));
        assert!(fail_pending_remote(
            &mut pending,
            None,
            None,
            "song-1-lossless",
            7
        ));
        assert!(pending.is_none(), "the guard must be released for a retry");
        assert!(
            !fail_pending_remote(&mut pending, None, None, "song-1-lossless", 7),
            "a second late failure is ignored instead of toasting twice"
        );
        // A failure for a different key or an older attempt of the same track
        // never clears the current guard.
        let mut pending = Some((
            "song-2-lossless".to_string(),
            Track::local("/music/song2.flac"),
            8,
        ));
        assert!(!fail_pending_remote(
            &mut pending,
            None,
            None,
            "song-1-lossless",
            8
        ));
        assert!(!fail_pending_remote(
            &mut pending,
            None,
            None,
            "song-2-lossless",
            7
        ));
        assert!(pending.is_some());
        assert!(
            !online_key_current(&pending, None, None, "song-2-lossless", 7),
            "an older attempt's late event is not current"
        );
        assert!(online_key_current(
            &pending,
            None,
            None,
            "song-2-lossless",
            8
        ));
    }

    #[test]
    fn repeat_setting_covers_shuffle() {
        assert_eq!(parse_repeat("shuffle"), RepeatMode::Shuffle);
        assert_eq!(parse_repeat("随机播放"), RepeatMode::Shuffle);
        assert_eq!(parse_repeat("one"), RepeatMode::One);
        assert_eq!(parse_repeat("all"), RepeatMode::All);
        assert_eq!(parse_repeat("nonsense"), RepeatMode::Off);
        // The four-step cycle the `repeat` key walks must include it.
        assert_eq!(RepeatMode::One.next(), RepeatMode::Shuffle);
        assert_eq!(RepeatMode::Shuffle.next(), RepeatMode::Off);
    }

    #[test]
    fn dialog_confirm_runs_exactly_once() {
        let mut state = AppState::default();
        state.open_dialog(DialogState::quit());
        focus_confirm(&mut state);
        let actions = state.confirm_dialog();
        assert!(
            matches!(actions.as_slice(), [Action::Quit]),
            "quit dialog must become Action::Quit: {actions:?}"
        );
        assert!(state.dialog.is_none(), "accepting consumes the dialog");

        // Second confirmation (keyboard Enter after a mouse click, or the
        // reverse) finds nothing to run, so the side effect cannot happen twice.
        let again = state.confirm_dialog();
        assert!(
            matches!(again.as_slice(), [Action::None]),
            "a consumed dialog must not run again: {again:?}"
        );
    }

    #[test]
    fn dialog_cancel_closes_without_running() {
        let mut state = AppState::default();
        state.open_dialog(DialogState::clear_queue());
        // Mouse 「取消」: `cancel_dialog` only closes.
        if state.has_dialog() {
            state.close_dialog();
        }
        assert!(!state.has_dialog());
        let actions = state.confirm_dialog();
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert!(!state.should_quit);
    }

    #[test]
    fn dialog_confirm_reaches_the_library_actions() {
        let mut state = AppState::default();
        state.open_dialog(DialogState::delete_playlist(7, "夜跑"));
        focus_confirm(&mut state);
        let actions = state.confirm_dialog();
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Library(LibraryAction::DeletePlaylist(7))]
            ),
            "delete-playlist dialog: {actions:?}"
        );

        state.open_dialog(DialogState::rescan());
        focus_confirm(&mut state);
        assert!(matches!(
            state.confirm_dialog().as_slice(),
            [Action::Rescan]
        ));

        // A text dialog must hand the typed path/name back to the app.
        state.open_dialog(DialogState::create_playlist());
        if let Some(dialog) = state.dialog.as_mut()
            && let Some(input) = dialog.input.as_mut()
        {
            input.buffer = "通勤".to_string();
        }
        let actions = state.confirm_dialog();
        match actions.as_slice() {
            [Action::Library(LibraryAction::CreatePlaylist(name))] => {
                assert_eq!(name, "通勤")
            }
            other => panic!("create-playlist dialog: {other:?}"),
        }
    }

    #[test]
    fn session_start_honours_no_restore() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::at(dir.path());
        paths.ensure().expect("paths");
        let saved = SessionState {
            queue: vec![11, 12, 13],
            queue_keys: Vec::new(),
            index: 2,
            position_ms: 9_500,
            screen: Some("eq".to_string()),
            volume: Some(0.4),
            windows: Default::default(),
        };
        session::save(&paths, &saved).expect("save session");

        let restored = session_for_start(&paths, &Cli::default());
        assert_eq!(restored.queue, vec![11, 12, 13]);
        assert_eq!(restored.position_ms, 9_500);

        // `--no-restore` must ignore the file, not load it and hide it.
        let cli = Cli {
            no_restore: true,
            ..Cli::default()
        };
        let ignored = session_for_start(&paths, &cli);
        assert!(ignored.queue.is_empty());
        assert_eq!(ignored.position_ms, 0);
        assert_eq!(ignored.screen, None);
    }

    #[test]
    fn restored_queue_index_follows_the_verified_slot_and_never_transfers_a_seek() {
        use mm_core::config::SessionTrack;
        let dir = tempfile::tempdir().unwrap();
        let track = |id| Track {
            id: mm_core::TrackId(id),
            ..Track::local(dir.path().join(format!("album.wav#cue={id:02}")))
        };
        let mut saved = SessionState {
            queue: vec![1, 2, 3],
            queue_keys: (1..=3).map(|id| SessionTrack::of(&track(id))).collect(),
            index: 1,
            position_ms: 4200,
            ..Default::default()
        };
        let restore = |saved: &SessionState, ids: &[i64]| {
            let by_id = ids.iter().map(|&id| (id, track(id))).collect();
            verified_queue(saved, &by_id, saved.position_ms)
        };
        assert_eq!(
            restore(&saved, &[1, 2, 3]),
            (vec![track(1), track(2), track(3)], 1, 4200)
        );
        assert_eq!(
            restore(&saved, &[2, 3]),
            (vec![track(2), track(3)], 0, 4200)
        );
        assert_eq!(restore(&saved, &[1, 3]), (vec![track(1), track(3)], 0, 0));
        saved.queue_keys[1] = SessionTrack::of(&track(1));
        assert_eq!(
            restore(&saved, &[1, 2, 3]),
            (vec![track(1), track(3)], 0, 0)
        );
        saved.index = 9;
        assert_eq!(
            restore(&saved, &[1, 2, 3]),
            (vec![track(1), track(3)], 1, 0)
        );
        let old: SessionState =
            serde_json::from_str(r#"{"queue":[1,2],"index":1,"positionMs":50000,"volume":0.4}"#)
                .unwrap();
        assert_eq!(old.volume, Some(0.4));
        assert_eq!(restore(&old, &[1, 2]), (Vec::new(), 0, 0));
    }

    #[test]
    fn dsp_adapter_follows_the_device_sample_rate() {
        let mut adapter = DspAdapter::new(48_000);
        adapter.set_settings(&EqSettings::default());
        let mut buffer = vec![0.0_f32; 8];
        adapter.process(&mut buffer, 44_100);
        assert_eq!(
            adapter.chain.sample_rate(),
            44_100,
            "the chain must be rebuilt for the real device rate"
        );
        adapter.process(&mut buffer, 44_100);
        assert_eq!(adapter.chain.sample_rate(), 44_100);
    }

    #[test]
    fn dsp_adapter_exposes_the_post_eq_reference_spectrum() {
        let adapter = DspAdapter::new(48_000);
        let spectrum = adapter
            .reference_spectrum()
            .expect("the master chain must expose its post-EQ analyser");
        assert_eq!(spectrum.sample_rate, 48_000);
        assert_eq!(spectrum.fft_size, 2048);
        assert_eq!(spectrum.bins_db.len(), 2048 / 2 + 1);
    }

    #[test]
    fn dsp_adapter_replays_the_dither_override_after_a_rate_rebuild() {
        let mut adapter = DspAdapter::new(48_000);
        let eq = EqSettings {
            dither: Some(mm_core::DitherSettings {
                enabled: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        adapter.set_settings(&eq);
        adapter.set_dither_output(false);
        assert!(!adapter.chain.dither_enabled());
        let mut buffer = vec![0.0_f32; 8];
        adapter.process(&mut buffer, 44_100);
        assert_eq!(adapter.chain.sample_rate(), 44_100);
        assert!(
            !adapter.chain.dither_enabled(),
            "a sample-rate rebuild must keep the Settings output switch"
        );
    }

    #[test]
    fn output_device_sentinel_means_system_default() {
        assert_eq!(parse_output_device(""), None);
        assert_eq!(parse_output_device("  自动 "), None);
        assert_eq!(parse_output_device("auto"), None);
        assert_eq!(
            parse_output_device("Speakers"),
            Some("Speakers".to_string())
        );
    }

    #[test]
    fn restore_plan_follows_the_config_flags() {
        let session = SessionState {
            queue: vec![4, 5],
            queue_keys: Vec::new(),
            index: 1,
            position_ms: 4_200,
            screen: Some("queue".to_string()),
            volume: Some(0.5),
            windows: Default::default(),
        };
        let mut config = Config::default();
        config.playback.resume_on_start = true;
        config.playback.remember_position = true;
        config.ui.restore_screen = true;

        let plan = restore_plan(&session, &config);
        assert_eq!(plan.queue, vec![4, 5]);
        assert_eq!(plan.index, 1);
        assert_eq!(plan.position_ms, 4_200);
        assert_eq!(plan.volume, Some(0.5));
        assert_eq!(
            plan.screen,
            Some(Screen::Home),
            "a tool saved by an older session is a window now and falls back to Home"
        );

        config.playback.remember_position = false;
        assert_eq!(restore_plan(&session, &config).position_ms, 0);

        config.ui.restore_screen = false;
        assert_eq!(
            restore_plan(&session, &config).screen,
            Some(Screen::Home),
            "restoreScreen off falls back to the default start screen"
        );
        config.ui.start_screen = "library".to_string();
        assert_eq!(
            restore_plan(&session, &config).screen,
            Some(Screen::Library),
            "a full-page ui.startScreen is honoured when no screen is restored"
        );
        config.ui.start_screen = "eq".to_string();
        assert_eq!(
            restore_plan(&session, &config).screen,
            Some(Screen::Home),
            "a tool ui.startScreen must not open a window on launch"
        );
        config.ui.start_screen = "nonsense".to_string();
        assert_eq!(
            restore_plan(&session, &config).screen,
            Some(Screen::Home),
            "an unknown start screen falls back to Home"
        );
        // With restoreScreen on a saved full page still wins over startScreen.
        config.ui.restore_screen = true;
        config.ui.start_screen = "library".to_string();
        assert_eq!(
            restore_plan(&session, &config).screen,
            Some(Screen::Home),
            "a saved tool screen falls back to Home even when startScreen is set"
        );
        let saved_library = SessionState {
            screen: Some("library".to_string()),
            ..SessionState::default()
        };
        assert_eq!(
            restore_plan(&saved_library, &config).screen,
            Some(Screen::Library),
            "a saved full-page screen wins over startScreen"
        );
        // A first run (no saved screen) uses startScreen even with restoreScreen on.
        let fresh = SessionState::default();
        config.ui.start_screen = "library".to_string();
        assert_eq!(
            restore_plan(&fresh, &config).screen,
            Some(Screen::Library),
            "first run opens ui.startScreen"
        );

        config.playback.resume_on_start = false;
        let plan = restore_plan(&session, &config);
        assert!(plan.queue.is_empty(), "no queue without resumeOnStart");
        assert_eq!(plan.index, 0);
        assert_eq!(plan.position_ms, 0);
        assert_eq!(
            plan.volume,
            Some(0.5),
            "volume is a preference and is restored even without the queue"
        );
    }

    #[test]
    fn an_excerpt_is_recognised_from_the_advertised_length() {
        // 269 s track delivered as a 60 s clip: the paywall, even though the
        // provider never answered through IsFreePart.
        assert_eq!(excerpt_secs(269_000, Some(60)), Some(60));
        // A complete rendition.
        assert_eq!(excerpt_secs(269_000, Some(268)), None);
        // Catalogue metadata slightly off: not a paywall.
        assert_eq!(excerpt_secs(269_000, Some(255)), None);
        // 20 s or less short is within the noise of tag durations.
        assert_eq!(excerpt_secs(100_000, Some(85)), None);
        // Nothing to compare.
        assert_eq!(excerpt_secs(0, Some(60)), None);
        assert_eq!(excerpt_secs(269_000, None), None);
        assert_eq!(excerpt_secs(269_000, Some(0)), None);
    }

    #[test]
    fn done_does_not_reload_after_ready() {
        // Ready → Done for the same key: the track is already playing from the
        // growing file, so `Done` must only promote the path.
        assert!(!done_needs_reload(Some("id-320"), "id-320"));
        // A download that never emitted Ready (m4a, a cached hit, a file
        // smaller than the threshold) still has to hand the file to the player.
        assert!(done_needs_reload(None, "id-320"));
        assert!(done_needs_reload(Some("other"), "id-320"));
    }

    #[test]
    fn failed_marks_progress_failed() {
        let progress = StreamProgress::new();
        assert!(!progress.is_failed());
        fail_stream(&Some(Arc::clone(&progress)), "下载失败：连接被重置");
        assert!(
            progress.is_failed(),
            "a failed download must wake the decoder instead of letting it block"
        );
        // No stream was ever started: nothing to unblock, and no panic.
        fail_stream(&None, "ignored");
    }

    #[test]
    fn part_files_never_reach_the_preload_queue() {
        let mut streaming = Track::local("C:/cache/streams/song.flac.part");
        streaming.title = "晴天".to_string();
        let cached = Track::local("C:/cache/streams/song.flac");
        let local = Track::local("C:/Music/晴天.flac");
        assert!(is_partial_path(Path::new("C:/cache/song.flac.part")));
        assert!(!is_partial_path(Path::new("C:/cache/song.flac")));
        let kept = without_partial(vec![streaming, cached.clone(), local.clone()]);
        assert_eq!(kept.len(), 2, "the .part entry must be dropped: {kept:?}");
        assert!(kept.contains(&cached) && kept.contains(&local));
    }

    #[test]
    fn lyric_key_prefers_the_local_path() {
        let mut local = Track::local("C:/Music/叶惠美/晴天.flac");
        local.title = "晴天".to_string();
        assert_eq!(track_lyric_key(&local), "C:/Music/叶惠美/晴天.flac");

        let remote = Track {
            source: mm_core::SourceKind::Remote,
            remote_id: Some("123|abcdef|".to_string()),
            title: "晴天".to_string(),
            ..Track::default()
        };
        assert_eq!(track_lyric_key(&remote), "123|abcdef|");

        // No path and no id: still stable, and distinct per track.
        let bare = Track {
            source: mm_core::SourceKind::Remote,
            artist: "周杰伦".to_string(),
            title: "晴天".to_string(),
            ..Track::default()
        };
        assert_eq!(track_lyric_key(&bare), "周杰伦 · 晴天");
    }

    #[test]
    fn playback_hash_comes_out_of_the_encoded_track_id() {
        let id = mm_provider::TrackId {
            album_audio_id: "1234".to_string(),
            h128: "b529ac4852b0262f39e2a3332e3be436".to_string(),
            ..Default::default()
        };
        assert_eq!(
            playback_hash_of(&id.encode()).as_deref(),
            Some("b529ac4852b0262f39e2a3332e3be436")
        );
        // A bare hash, which is what a hand-typed id looks like.
        assert_eq!(
            playback_hash_of("b529ac4852b0262f39e2a3332e3be436").as_deref(),
            Some("b529ac4852b0262f39e2a3332e3be436")
        );
        // Nothing to look up by, and not an id at all.
        assert_eq!(playback_hash_of("1234"), None);
        assert_eq!(playback_hash_of("晴天"), None);
    }

    #[test]
    fn online_detail_names_the_format_and_the_match() {
        let remote = mm_core::RemoteLyric {
            matched_title: Some("晴天".to_string()),
            matched_artist: Some("周杰伦".to_string()),
            ..mm_core::RemoteLyric::default()
        };
        assert_eq!(online_detail(&remote, "krc"), "在线 KRC · 晴天 · 周杰伦");
        // An LRC answer is labelled LRC even though KRC was requested too.
        assert_eq!(online_detail(&remote, "lrc"), "在线 LRC · 晴天 · 周杰伦");
        // Unknown match metadata leaves a bare label instead of empty separators.
        assert_eq!(
            online_detail(&mm_core::RemoteLyric::default(), "lrc"),
            "在线 LRC"
        );
    }

    #[test]
    fn provider_settings_rebuild_the_provider_with_the_session_and_toggle_offline() {
        let auth = AuthMaterial::new(
            mm_core::Platform::Lite,
            42,
            "token-abc",
            DeviceIdentity::default(),
        );
        let enabled = mm_core::ProviderSettings {
            enabled: true,
            ..Default::default()
        };

        // Building with a session installs it on the new provider.
        let provider = build_provider(&enabled, Some(auth.clone())).expect("enabled provider");
        assert_eq!(
            provider.auth().map(|item| item.token).as_deref(),
            Some("token-abc"),
            "a rebuilt provider must keep the signed-in session"
        );

        // Disabling yields no provider at all (calls report 离线 / 未启用).
        let disabled = mm_core::ProviderSettings {
            enabled: false,
            ..Default::default()
        };
        assert!(build_provider(&disabled, Some(auth.clone())).is_none());

        // A guest provider stays anonymous.
        let guest = build_provider(&enabled, None).expect("guest provider");
        assert!(guest.auth().is_none());
    }

    #[test]
    fn liked_playlist_matches_the_account_entry_by_name() {
        let list = |name: &str| PlaylistDetail {
            name: name.to_string(),
            ..PlaylistDetail::default()
        };
        assert!(is_liked_playlist(&list("我喜欢")));
        assert!(is_liked_playlist(&list(" 我喜欢 ")));
        assert!(!is_liked_playlist(&list("我的收藏")));
        assert!(!is_liked_playlist(&list("我喜欢的东西")));
    }

    #[test]
    fn switching_the_lyric_script_re_derives_the_visible_text() {
        let source = mm_lyrics::parse_lrc("[00:01.00]我们都说国语\n[00:03.00]后来才知道");
        assert_eq!(source.lines[0].text, "我们都说国语");

        // 繁体 converts the raw document...
        let traditional = lyric_view(
            source.clone(),
            &LyricsSettings {
                script: mm_core::ScriptVariant::Traditional,
                ..Default::default()
            },
            0,
        );
        assert_eq!(traditional.lines[0].text, "我們都說國語");
        assert_eq!(traditional.script, mm_core::ScriptVariant::Traditional);

        // ...and going back to 原始 restores the exact source characters,
        // because the view is always derived from the untouched document.
        let original = lyric_view(source.clone(), &LyricsSettings::default(), 0);
        assert_eq!(original.lines[0].text, "我们都说国语");
        assert_eq!(original.script, mm_core::ScriptVariant::Original);

        // Offset travels with the same derivation.
        let shifted = lyric_view(
            source.clone(),
            &LyricsSettings {
                offset_ms: 500,
                ..Default::default()
            },
            0,
        );
        assert_eq!(shifted.offset_ms, 500);
        assert_eq!(shifted.lines[0].start_ms, 1_000, "timestamps never move");

        // The 简体 direction works from the same raw document.
        let traditional_source = mm_lyrics::parse_lrc("[00:01.00]我們都說國語");
        let simplified = lyric_view(
            traditional_source,
            &LyricsSettings {
                script: mm_core::ScriptVariant::Simplified,
                ..Default::default()
            },
            0,
        );
        assert_eq!(simplified.lines[0].text, "我们都说国语");
        assert_eq!(simplified.script, mm_core::ScriptVariant::Simplified);
    }

    #[test]
    fn local_origin_follows_the_format_label() {
        let mut lyrics = mm_lyrics::parse_lrc("[00:01.00]第一句");
        assert_eq!(local_origin(&lyrics), mm_ui::LyricOrigin::Sidecar);
        lyrics.format = "embedded".to_string();
        assert_eq!(local_origin(&lyrics), mm_ui::LyricOrigin::Embedded);
        lyrics.format = String::new();
        assert_eq!(local_origin(&lyrics), mm_ui::LyricOrigin::None);
    }

    #[test]
    fn lyric_result_for_another_track_is_dropped() {
        // Drives the real handler (`apply_lyric_result`, the body of the
        // `ProviderEvent::Lyrics` arm), so the late-result rule is exercised
        // rather than merely asserted about.
        let mut state = AppState::default();
        state.set_lyrics(mm_lyrics::parse_lrc("[00:01.00]当前曲目"));
        let mut pending = Some(PendingLyrics {
            key: "B".to_string(),
            seq: 2,
        });
        let mut attempted = HashMap::new();

        // The answer for the track the user left arrives late.
        let dropped = apply_lyric_result(
            &mut state,
            &mut pending,
            &mut attempted,
            LyricsResult {
                lyrics: Some(mm_lyrics::parse_lrc("[00:01.00]上一首")),
                detail: "在线 KRC · 旧".to_string(),
                error: None,
                key: "A".to_string(),
                seq: 1,
            },
        );
        assert!(dropped.is_none(), "a dropped result is not remembered");
        assert_eq!(state.lyrics.lines.len(), 1);
        assert_eq!(state.lyrics.lines[0].text, "当前曲目");
        assert_eq!(
            pending.as_ref().map(|pending| pending.key.as_str()),
            Some("B"),
            "the awaited key survives"
        );
        assert!(attempted.is_empty(), "a dropped result is not remembered");

        // FIX-10: same track but an older generation is also dropped.
        let stale = apply_lyric_result(
            &mut state,
            &mut pending,
            &mut attempted,
            LyricsResult {
                lyrics: Some(mm_lyrics::parse_lrc("[00:01.00]旧代际")),
                detail: "在线 LRC · 旧".to_string(),
                error: None,
                key: "B".to_string(),
                seq: 1,
            },
        );
        assert!(stale.is_none(), "a stale generation is dropped");
        assert_eq!(state.lyrics.lines[0].text, "当前曲目");
        assert_eq!(
            pending.as_ref().map(|pending| pending.seq),
            Some(2),
            "the awaited generation survives"
        );

        // The answer that is awaited is applied, with its origin and detail.
        let applied = apply_lyric_result(
            &mut state,
            &mut pending,
            &mut attempted,
            LyricsResult {
                lyrics: Some(mm_lyrics::parse_lrc("[00:02.00]这一首")),
                detail: "在线 KRC · 晴天 · 周杰伦".to_string(),
                error: None,
                key: "B".to_string(),
                seq: 2,
            },
        )
        .expect("the awaited answer is applied");
        assert_eq!(applied.key, "B");
        assert_eq!(applied.lyrics.lines[0].text, "这一首");
        assert_eq!(state.lyrics.lines[0].text, "这一首");
        assert_eq!(pending, None, "the lookup is finished");
        assert!(matches!(
            state.lyrics_status,
            mm_ui::LyricsStatus::Loaded {
                origin: mm_ui::LyricOrigin::Online,
                ..
            }
        ));
        assert!(attempted.contains_key("B"));

        // A failure is remembered as one, so it is not retried automatically.
        let mut pending = Some(PendingLyrics {
            key: "C".to_string(),
            seq: 3,
        });
        assert!(
            apply_lyric_result(
                &mut state,
                &mut pending,
                &mut attempted,
                LyricsResult {
                    lyrics: None,
                    detail: String::new(),
                    error: Some("网络错误".to_string()),
                    key: "C".to_string(),
                    seq: 3,
                },
            )
            .is_none(),
            "a failure has no document to remember"
        );
        assert!(matches!(
            state.lyrics_status,
            mm_ui::LyricsStatus::Failed(_)
        ));
        assert_eq!(attempted.get("C").map(|(ok, _)| *ok), Some(false));
        assert_eq!(pending, None);
    }

    #[test]
    fn local_timed_sidecar_is_loaded_and_blocks_the_fetch() {
        // Regression for the bug where the pane showed a timed document for one
        // line and then went empty: the load must survive and must keep the
        // pipeline from starting.
        let dir = tempfile::tempdir().expect("tempdir");
        let audio = dir.path().join("晴天.flac");
        std::fs::write(&audio, b"not really audio").expect("audio file");
        std::fs::write(
            dir.path().join("晴天.lrc"),
            "[00:01.00]故事的小黄花\n[00:05.00]从出生那年就飘着\n",
        )
        .expect("sidecar");

        let mut track = Track::local(&audio);
        track.title = "晴天".to_string();
        track.artist = "周杰伦".to_string();

        let local = mm_lyrics::load_lyrics(&track, &mm_core::config::LyricsSettings::default());
        let (lyrics, status) = local_lyric_state(local);

        assert_eq!(lyrics.lines.len(), 2, "the sidecar must be read");
        assert!(
            matches!(
                status,
                mm_ui::LyricsStatus::Loaded {
                    origin: mm_ui::LyricOrigin::Sidecar,
                    ..
                }
            ),
            "a timed sidecar must end Loaded/Sidecar: {status:?}"
        );

        // The second guard, evaluated against what was just loaded.
        assert!(
            !online_fetch_wanted(false, true, None),
            "a timed local document must not start a lookup"
        );
        // `r` is the user overriding that on purpose.
        assert!(online_fetch_wanted(true, true, None));
    }

    #[test]
    fn untimed_local_text_lets_the_fetch_run() {
        // Plain text with no timestamps: shown, but the pane reports Empty so
        // the provider gets a chance to supply timing.
        let mut lyrics = Lyrics {
            format: "embedded".to_string(),
            ..Lyrics::default()
        };
        lyrics.lines.push(mm_core::LyricLine {
            text: "没有时间轴的一行".to_string(),
            ..mm_core::LyricLine::default()
        });
        let (shown, status) = local_lyric_state(Some(lyrics));
        assert_eq!(
            shown.lines.len(),
            1,
            "untimed text still beats a blank pane"
        );
        assert!(matches!(status, mm_ui::LyricsStatus::Empty));
        assert!(!mm_lyrics::has_timing(&shown));
        // `Empty` is not a document: the online pipeline may supply timing.
        assert!(online_fetch_wanted(false, false, None));
    }

    #[test]
    fn a_remembered_failure_stops_the_fetch_until_forced() {
        assert!(!online_fetch_wanted(false, false, Some(false)));
        assert!(online_fetch_wanted(true, false, Some(false)));
    }

    #[test]
    fn remote_tracks_always_get_a_lookup() {
        // Nothing local to lose: the first track change looks it up.
        assert!(online_fetch_wanted(false, false, None));
    }

    #[test]
    fn a_loop_restores_the_document_an_earlier_lookup_resolved() {
        // Regression: a repeat re-emits `Track`, the state clears the pane, and
        // the remembered attempt stops the lookup from running again; the
        // document used to vanish on the first loop and never come back.
        let remembered = (
            mm_lyrics::parse_lrc("[00:01.00]循环也要有歌词"),
            mm_ui::LyricsStatus::Loaded {
                origin: mm_ui::LyricOrigin::Online,
                detail: "在线 KRC · 晴天".to_string(),
            },
        );
        let (lyrics, status) = lyric_state_for_track(None, Some(remembered.clone()));
        assert_eq!(lyrics.lines.len(), 1, "the remembered document comes back");
        assert!(matches!(
            status,
            mm_ui::LyricsStatus::Loaded {
                origin: mm_ui::LyricOrigin::Online,
                ..
            }
        ));
        // With the document back on screen the automatic pipeline stays off...
        assert!(!online_fetch_wanted(false, true, Some(true)));
        // ...but a positive attempt whose document was evicted asks again
        // instead of leaving the pane blank.
        assert!(online_fetch_wanted(false, false, Some(true)));

        // The `Track` event a loop emits is exactly what wipes the pane; the
        // restore rule is what puts the document back into the state.
        let mut state = AppState::default();
        state.set_lyrics(remembered.0.clone());
        state.set_lyrics_status(remembered.1.clone());
        state.apply_event(PlayerEvent::Track(Some(Track::default())));
        assert!(
            state.lyrics.lines.is_empty(),
            "a `Track` event clears the pane"
        );
        let (lyrics, status) = lyric_state_for_track(None, Some(remembered.clone()));
        state.set_lyrics(lyrics);
        state.set_lyrics_status(status);
        assert_eq!(state.lyrics.lines.len(), 1, "the loop refills it");
    }

    #[test]
    fn timed_local_lyrics_win_over_a_remembered_document() {
        let local = mm_lyrics::parse_lrc("[00:01.00]本地");
        let remembered = (
            mm_lyrics::parse_lrc("[00:01.00]在线"),
            mm_ui::LyricsStatus::Loaded {
                origin: mm_ui::LyricOrigin::Online,
                detail: "在线 KRC".to_string(),
            },
        );
        let (lyrics, status) = lyric_state_for_track(Some(local), Some(remembered));
        assert_eq!(lyrics.lines[0].text, "本地");
        assert!(matches!(
            status,
            mm_ui::LyricsStatus::Loaded {
                origin: mm_ui::LyricOrigin::Sidecar,
                ..
            }
        ));
    }

    #[test]
    fn the_document_cache_evicts_the_oldest_entry_past_its_cap() {
        fn applied(key: &str) -> AppliedLyrics {
            AppliedLyrics {
                key: key.to_string(),
                lyrics: mm_lyrics::parse_lrc("[00:01.00]循环"),
                status: mm_ui::LyricsStatus::Loaded {
                    origin: mm_ui::LyricOrigin::Online,
                    detail: format!("在线 KRC · {key}"),
                },
            }
        }
        let mut documents = HashMap::new();
        let mut order = VecDeque::new();
        for i in 0..LYRICS_DOCUMENT_CAP + 2 {
            store_lyrics_document(&mut documents, &mut order, applied(&format!("k{i}")));
        }
        assert_eq!(documents.len(), LYRICS_DOCUMENT_CAP, "the cap is enforced");
        assert!(!documents.contains_key("k0"), "the oldest entry is evicted");
        assert!(documents.contains_key(&format!("k{}", LYRICS_DOCUMENT_CAP + 1)));
    }

    #[test]
    fn local_search_routes_the_query_to_the_index() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::at(dir.path());
        paths.ensure().expect("paths");
        let (library, _events) =
            LibraryWorker::spawn(&paths, LibrarySettings::default()).expect("library worker");

        let mut track = Track::local("C:/Music/叶惠美/晴天.flac");
        track.title = "晴天".to_string();
        track.artist = "周杰伦".to_string();
        track.album = "叶惠美".to_string();
        track.duration_ms = 269_000;
        library.upsert(track).expect("insert track");

        // The query has to reach the database (CJK bigrams), not an in-memory
        // substring filter: `杰伦` is not a substring of the title.
        let hits = local_search(&library, "杰伦", 50, mm_core::SortKey::Title).expect("search");
        assert!(
            hits.iter().any(|track| track.artist.contains("周杰伦")),
            "expected 周杰伦 in {hits:?}"
        );

        // Clearing the box lists the library, it never clears it.
        let all = local_search(&library, "   ", 50, mm_core::SortKey::Title).expect("list");
        assert_eq!(all.len(), 1);
        library.shutdown();
    }

    #[test]
    fn a_toast_lasts_three_seconds_of_wall_clock_at_any_tick_rate() {
        for tick_ms in [16_u64, 50, 250, 1_000] {
            let mut state = AppState::default();
            state.config.ui.tick_ms = tick_ms;
            state.set_toast("已保存");
            let mut deadline = None;
            // The frame after the toast was raised adopts it: the tick expiry is
            // parked and the deadline is three seconds from *now*.
            adopt_toast(&mut state.toast, &mut deadline, 10_000);
            assert_eq!(deadline, Some(10_000 + TOAST_LIFETIME_MS));
            assert_eq!(
                state.toast.as_ref().map(|(_, expires)| *expires),
                Some(TOAST_WALL_CLOCK),
                "tick_ms={tick_ms}: the tick expiry must not fire on its own"
            );
            // Advancing a whole tick budget no longer ends the toast...
            for _ in 0..mm_ui::state::TOAST_TICKS {
                state.tick();
            }
            assert!(
                state.toast.is_some(),
                "tick_ms={tick_ms}: ticks alone must not expire a wall-clock toast"
            );
            adopt_toast(
                &mut state.toast,
                &mut deadline,
                10_000 + TOAST_LIFETIME_MS - 1,
            );
            assert!(state.toast.is_some(), "tick_ms={tick_ms}: one ms early");
            // ...the instant itself does.
            adopt_toast(&mut state.toast, &mut deadline, 10_000 + TOAST_LIFETIME_MS);
            assert!(state.toast.is_none(), "tick_ms={tick_ms}: deadline passed");
            assert!(deadline.is_none());
        }
    }

    #[test]
    fn a_toast_gone_before_its_deadline_does_not_take_the_next_one_with_it() {
        let mut deadline = None;
        let mut toast = Some(("第一条".to_string(), mm_ui::state::TOAST_TICKS));
        adopt_toast(&mut toast, &mut deadline, 1_000);
        assert_eq!(deadline, Some(1_000 + TOAST_LIFETIME_MS));
        // The message is replaced before the old deadline passes.
        toast = Some(("第二条".to_string(), mm_ui::state::TOAST_TICKS));
        adopt_toast(&mut toast, &mut deadline, 1_500);
        assert_eq!(
            deadline,
            Some(1_500 + TOAST_LIFETIME_MS),
            "the new toast gets its own full budget, not the stale deadline"
        );
        adopt_toast(&mut toast, &mut deadline, 1_000 + TOAST_LIFETIME_MS);
        assert!(toast.is_some(), "the old deadline must not expire it early");
    }

    #[test]
    fn clearing_the_toast_clears_the_deadline() {
        let mut deadline = None;
        let mut toast = Some(("临时".to_string(), mm_ui::state::TOAST_TICKS));
        adopt_toast(&mut toast, &mut deadline, 0);
        toast = None;
        adopt_toast(&mut toast, &mut deadline, 100);
        assert!(deadline.is_none());
    }

    /// Serve one HTTP response on a loopback port and return its base URL.
    fn serve_once(body: &[u8], content_type: &str) -> String {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let body = body.to_vec();
        let content_type = content_type.to_string();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: {content_type}\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
        });
        format!("http://{addr}")
    }

    /// A 1x1 PNG, enough to exercise the decode/encode path.
    const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn online_cover_is_cached_under_a_url_addressed_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let covers = dir.path().join("covers");
        let url = "http://img.test/stdmusic/400/cover.jpg";
        let path = online_cover_cache_path(&covers, url);
        assert_eq!(path, online_cover_cache_path(&covers, url));
        assert_ne!(
            path,
            online_cover_cache_path(&covers, "http://img.test/stdmusic/400/other.jpg")
        );
        assert_eq!(path.extension().and_then(|ext| ext.to_str()), Some("jpg"));

        let base = serve_once(PNG_1X1, "image/png");
        let fetch_url = format!("{base}/cover.png");
        let provider = KugouProvider::new(&mm_core::config::ProviderSettings::default());
        let (bytes, cached) =
            download_online_cover(&provider, &fetch_url, &covers).expect("cover download");
        assert_eq!(cached, online_cover_cache_path(&covers, &fetch_url));
        assert_eq!(std::fs::read(&cached).expect("read cached cover"), bytes);
        assert!(
            bytes.starts_with(&[0xFF, 0xD8]),
            "the cached cover must be re-encoded as JPEG"
        );
    }

    #[test]
    fn online_cover_download_rejects_non_images() {
        let dir = tempfile::tempdir().expect("tempdir");
        let covers = dir.path().join("covers");
        let base = serve_once(b"<html>not an image</html>", "text/html");
        let url = format!("{base}/cover.jpg");
        let provider = KugouProvider::new(&mm_core::config::ProviderSettings::default());
        let err = download_online_cover(&provider, &url, &covers).unwrap_err();
        assert!(err.contains("无法解码"), "unexpected error: {err}");
        assert!(!online_cover_cache_path(&covers, &url).exists());
    }

    #[test]
    fn fm_queue_jump_target_restores_the_saved_queue_and_clamps_the_row() {
        let queue = vec![Track::local("/music/a.flac"), Track::local("/music/b.flac")];
        let (restored, index) = fm_jump_target(queue, 9).expect("non-empty saved queue");
        assert_eq!(restored.len(), 2);
        assert_eq!(index, 1, "out-of-range row is clamped");
        let (_, index) = fm_jump_target(vec![Track::local("/music/a.flac")], 0).unwrap();
        assert_eq!(index, 0);
        assert!(fm_jump_target(Vec::new(), 0).is_none());
    }

    #[test]
    fn stale_search_answer_never_overwrites_a_newer_query() {
        let mut state = AppState::default();
        let old = CategorySearchPage {
            category: SearchCategory::Song,
            items: vec![mm_core::SearchHit::Track(RemoteTrack {
                id: "old".to_string(),
                title: "旧结果".to_string(),
                ..RemoteTrack::default()
            })],
            total: 1,
            category_totals: Vec::new(),
            page: 1,
            has_more: false,
        };
        let new = CategorySearchPage {
            category: SearchCategory::All,
            items: vec![mm_core::SearchHit::Track(RemoteTrack {
                id: "new".to_string(),
                title: "新结果".to_string(),
                ..RemoteTrack::default()
            })],
            total: 1,
            category_totals: Vec::new(),
            page: 1,
            has_more: false,
        };
        assert!(!apply_search_answer(&mut state, 1, 2, old, false));
        assert!(state.search.online.is_empty(), "late answer is dropped");
        assert!(apply_search_answer(&mut state, 2, 2, new, false));
        assert_eq!(state.search.online.len(), 1);
        assert!(state.search.online[0].title().contains("新结果"));
    }

    #[test]
    fn external_opener_command_supports_templates_and_platform_default() {
        let url = "https://www.kugou.com/mv/117613.html";
        let (program, args) =
            external_opener_command(Some("mpv --fs {url}"), url).expect("template should parse");
        assert_eq!(program, "mpv");
        assert_eq!(args, vec!["--fs".to_string(), url.to_string()]);

        let (program, args) =
            external_opener_command(Some("firefox"), url).expect("program-only template parses");
        assert_eq!(program, "firefox");
        assert_eq!(args, vec![url.to_string()]);

        let (program, args) = external_opener_command(None, url).expect("default opener exists");
        assert!(!program.is_empty());
        assert_eq!(args.last().map(String::as_str), Some(url));
        #[cfg(target_os = "windows")]
        {
            assert_eq!(program, "rundll32.exe");
            assert_eq!(
                args,
                vec!["url.dll,FileProtocolHandler".to_string(), url.to_string()]
            );
        }
        let (program_blank, args_blank) =
            external_opener_command(Some("   "), url).expect("blank template uses default");
        assert_eq!(program_blank, program);
        assert_eq!(args_blank, args);
    }

    #[test]
    fn external_opener_template_tokenizes_quotes_and_escapes() {
        let url = "https://example.com/a b?x=1&y=2";
        let (program, args) = external_opener_command(
            Some(r#"mpv --title="My \"Song\"" --url={url} 'literal space'"#),
            url,
        )
        .expect("quoted template should parse");
        assert_eq!(program, "mpv");
        assert_eq!(
            args,
            vec![
                r#"--title=My "Song""#.to_string(),
                format!("--url={url}"),
                "literal space".to_string(),
            ],
            "quoted args stay one token and {{url}} is substituted inside an argument"
        );

        // An escaped space keeps the argument together without quotes.
        let (_, args) =
            external_opener_command(Some(r"open --path=a\ b {url}"), url).expect("escape parses");
        assert_eq!(args, vec!["--path=a b".to_string(), url.to_string()]);

        assert!(external_opener_command(Some("mpv \"unterminated"), url).is_err());
        assert!(external_opener_command(Some("mpv trailing\\"), url).is_err());
    }

    #[test]
    fn external_url_validation_rejects_unsafe_schemes_and_characters() {
        assert!(validate_external_url("https://example.com/watch?v=1").is_ok());
        assert!(validate_external_url("http://example.com").is_ok());
        assert!(validate_external_url("  https://example.com  ").is_ok());

        for bad in [
            "",
            "   ",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ftp://example.com",
            "https://example.com/\"quoted\"",
            "https://example.com/\nnext",
            "https://example.com/\rnext",
            "https://example.com/\u{0007}bell",
        ] {
            assert!(validate_external_url(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn osc52_copy_always_writes_atomic_fallback_file() {
        let dir = std::env::temp_dir().join(format!(
            "mm-app-clipboard-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let fallback = dir.join("clipboard-fallback.txt");

        // stdout accepts OSC 52: the fallback file is still written atomically.
        let outcome = copy_via_osc52_with_fallback("first text", &fallback, |bytes| {
            assert!(bytes.starts_with(b"\x1b]52;c;"));
            Ok(())
        });
        assert_eq!(
            outcome,
            ClipboardOutcome::Sent {
                fallback: fallback.clone(),
                fallback_error: None,
            }
        );
        assert_eq!(std::fs::read_to_string(&fallback).unwrap(), "first text");
        assert_no_temp_files_left(&dir);

        // A second copy replaces the previous content without truncating first.
        let outcome = copy_via_osc52_with_fallback("second", &fallback, |_| Ok(()));
        assert!(matches!(outcome, ClipboardOutcome::Sent { .. }));
        assert_eq!(std::fs::read_to_string(&fallback).unwrap(), "second");

        // stdout failure still leaves the text recoverable from the fallback.
        let outcome = copy_via_osc52_with_fallback("third", &fallback, |_| {
            Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pipe"))
        });
        match outcome {
            ClipboardOutcome::StdoutFailed { error, fallback } => {
                assert!(error.contains("pipe"));
                assert_eq!(fallback, Ok(fallback_path(&dir)));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&fallback).unwrap(), "third");

        // An unwritable fallback location reports the error instead of panicking.
        let missing = dir.join("missing-dir").join("clipboard-fallback.txt");
        let outcome = copy_via_osc52_with_fallback("fourth", &missing, |_| Ok(()));
        match outcome {
            ClipboardOutcome::Sent {
                fallback_error: Some(err),
                ..
            } => assert!(!err.is_empty()),
            other => panic!("unexpected outcome: {other:?}"),
        }
        let outcome = copy_via_osc52_with_fallback("fifth", &missing, |_| {
            Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pipe"))
        });
        match outcome {
            ClipboardOutcome::StdoutFailed { fallback, .. } => assert!(fallback.is_err()),
            other => panic!("unexpected outcome: {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn fallback_path(dir: &Path) -> PathBuf {
        dir.join("clipboard-fallback.txt")
    }

    fn assert_no_temp_files_left(dir: &Path) {
        for entry in std::fs::read_dir(dir).expect("read temp dir") {
            let name = entry.expect("entry").file_name();
            let name = name.to_string_lossy();
            assert!(
                !name.starts_with('.') && !name.ends_with(".tmp"),
                "temporary file left behind: {name}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn spawn_external_opener_reports_exit_status_within_grace() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        let url = "https://example.com/mv";
        spawn_external_opener_with_grace(
            Some("/bin/sh -c 'exit 1'"),
            url,
            tx,
            Arc::clone(&stop),
            Duration::from_millis(500),
        )
        .expect("spawn failing opener");
        let result = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("failure report arrives");
        assert!(!result.ok);
        assert_eq!(result.url, url);
        assert!(result.reason.unwrap_or_default().contains('1'));

        let (tx, rx) = crossbeam_channel::unbounded();
        spawn_external_opener_with_grace(
            Some("/bin/sh -c 'exit 0'"),
            url,
            tx,
            Arc::clone(&stop),
            Duration::from_millis(500),
        )
        .expect("spawn successful opener");
        let result = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("success report arrives");
        assert!(result.ok);
        assert_eq!(result.url, url);
    }

    #[cfg(unix)]
    #[test]
    fn spawn_external_opener_grace_accepts_running_child_and_stops_cleanly() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        let url = "https://example.com/mv";
        // The opener outlives the grace period: reported as success once grace
        // elapses, and the monitor exits promptly when shutdown sets `stop`.
        spawn_external_opener_with_grace(
            Some("/bin/sh -c 'sleep 2'"),
            url,
            tx,
            Arc::clone(&stop),
            Duration::from_millis(80),
        )
        .expect("spawn long-running opener");
        let started = std::time::Instant::now();
        let result = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("grace success report arrives");
        assert!(result.ok);
        assert!(
            started.elapsed() >= Duration::from_millis(60),
            "grace period should be honored"
        );

        stop.store(true, Ordering::Relaxed);
        assert!(
            matches!(
                rx.recv_timeout(Duration::from_secs(2)),
                Err(crossbeam_channel::RecvTimeoutError::Disconnected)
            ),
            "monitor thread exits after stop so no report is sent and the sender drops"
        );
    }

    #[test]
    fn spawn_external_opener_rejects_invalid_url_before_spawning() {
        let (tx, _rx) = crossbeam_channel::unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        let err = spawn_external_opener_with_grace(
            Some("/bin/true"),
            "file:///etc/passwd",
            tx,
            stop,
            Duration::from_millis(50),
        )
        .expect_err("non-http URL is rejected");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn like_failure_rolls_back_and_success_clears_pending() {
        let mut state = AppState::default();
        state.online.liked_pending.insert("t1".to_string());
        let outcome = apply_like_result(
            &mut state,
            "t1",
            true,
            Err("authentication required".to_string()),
        );
        assert!(outcome.is_err());
        assert!(!state.online.is_liked("t1"), "failed like rolls back");
        assert!(!state.online.is_like_pending("t1"));

        state.online.liked_pending.insert("t1".to_string());
        let outcome = apply_like_result(&mut state, "t1", true, Ok(()));
        assert!(outcome.is_ok());
        assert!(state.online.is_liked("t1"));
        assert!(!state.online.is_like_pending("t1"));

        state.online.liked_pending.insert("t1".to_string());
        let outcome = apply_like_result(&mut state, "t1", false, Ok(()));
        assert!(outcome.is_ok());
        assert!(!state.online.is_liked("t1"));
    }

    #[test]
    fn liked_playlist_uses_service_default_flag_or_exact_name() {
        let flagged = PlaylistDetail {
            is_default: true,
            name: "Favorites".to_string(),
            ..PlaylistDetail::default()
        };
        assert!(is_liked_playlist(&flagged));
        let named = PlaylistDetail {
            name: " 我喜欢 ".to_string(),
            ..PlaylistDetail::default()
        };
        assert!(is_liked_playlist(&named));
        let other = PlaylistDetail {
            name: "我喜欢的东西".to_string(),
            ..PlaylistDetail::default()
        };
        assert!(!is_liked_playlist(&other));
    }
}

#[cfg(test)]
mod v050_app_tests {
    use super::*;
    use mm_core::ScriptVariant;

    #[test]
    fn parse_script_accepts_all_six_variants_and_aliases() {
        assert_eq!(parse_script("original"), ScriptVariant::Original);
        assert_eq!(parse_script("simplified"), ScriptVariant::Simplified);
        assert_eq!(parse_script("traditional"), ScriptVariant::Traditional);
        assert_eq!(
            parse_script("traditionalvariants"),
            ScriptVariant::TraditionalVariants
        );
        assert_eq!(
            parse_script("traditional-variants"),
            ScriptVariant::TraditionalVariants
        );
        assert_eq!(parse_script("traditionaltw"), ScriptVariant::TraditionalTw);
        assert_eq!(parse_script("traditional-tw"), ScriptVariant::TraditionalTw);
        assert_eq!(parse_script("traditionalhk"), ScriptVariant::TraditionalHk);
        assert_eq!(parse_script("traditional_hk"), ScriptVariant::TraditionalHk);
        assert_eq!(parse_script("异体繁体"), ScriptVariant::TraditionalVariants);
        assert_eq!(parse_script("台湾正体"), ScriptVariant::TraditionalTw);
        assert_eq!(parse_script("香港正体"), ScriptVariant::TraditionalHk);
    }

    #[test]
    fn lyric_view_adds_per_track_offset_and_applies_filter_regex() {
        let source = mm_lyrics::parse_lrc(
            "[00:01.00]作词：张三\n[00:02.00]第一句歌词\n[00:03.00]版权：某某唱片\n[00:04.00]第二句歌词\n",
        );
        let settings = LyricsSettings {
            offset_ms: 250,
            filter_regex: "^(作词|版权)".to_string(),
            ..LyricsSettings::default()
        };
        let view = lyric_view(source.clone(), &settings, 400);
        // Filtered out credits lines; surviving lines preserve order/timing.
        assert_eq!(view.lines.len(), 2);
        assert_eq!(view.lines[0].text, "第一句歌词");
        assert_eq!(view.lines[1].text, "第二句歌词");
        // Global (250) + per-track (400) offset stacks for lookup.
        assert_eq!(view.offset_ms, 650);
        assert_eq!(view.lines[0].start_ms, 2_000, "timestamps never move");
        assert_eq!(view.active_index(1_350), Some(0));
        assert_eq!(view.active_index(1_349), None);
        // Original source document is not mutated.
        assert_eq!(source.lines.len(), 4);
        assert_eq!(source.offset_ms, 0);
    }

    #[test]
    fn osc52_sequence_is_the_expected_base64_escape() {
        let seq = osc52_sequence("你好");
        assert!(seq.starts_with("\u{1b}]52;c;"), "prefix: {seq:?}");
        assert!(seq.ends_with('\u{7}'), "terminator: {seq:?}");
        let encoded = &seq[7..seq.len() - 1];
        use base64::Engine as _;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("valid base64");
        assert_eq!(String::from_utf8(decoded).unwrap(), "你好");
        // Pure: same input -> same sequence.
        assert_eq!(osc52_sequence("你好"), seq);
    }

    #[test]
    fn export_lyrics_files_round_trip_lrc_and_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut lyrics = mm_lyrics::parse_lrc("[00:01.00]第一句\n[00:04.50]第二句\n");
        lyrics.lines[0].translation = Some("line one".to_string());
        lyrics.lines[0].romanization = Some("di yi ju".to_string());
        let (lrc_path, txt_path) =
            write_lyrics_exports(dir.path(), "晴天 / 周杰伦", &lyrics, true, true).expect("export");
        assert_eq!(
            lrc_path.file_name().and_then(|n| n.to_str()),
            Some("晴天 _ 周杰伦.lrc")
        );
        assert_eq!(txt_path.extension().and_then(|e| e.to_str()), Some("txt"));
        assert!(lrc_path.is_file() && txt_path.is_file());
        let lrc_text = std::fs::read_to_string(&lrc_path).expect("read lrc");
        let parsed = mm_lyrics::parse_lrc(&lrc_text);
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[0].text, "第一句");
        assert!(
            parsed.lines[0]
                .translation
                .as_deref()
                .unwrap_or_default()
                .contains("line one")
        );
        let txt = std::fs::read_to_string(&txt_path).expect("read txt");
        assert!(txt.contains("第一句") && txt.contains("line one") && txt.contains("di yi ju"));
        // Transliteration/romanization excluded when toggles off.
        let (l2, t2) = write_lyrics_exports(
            dir.path().join("plain").as_path(),
            "",
            &lyrics,
            false,
            false,
        )
        .expect("export main only");
        assert!(l2.is_file() && t2.is_file());
        assert_eq!(l2.file_name().and_then(|n| n.to_str()), Some("lyrics.lrc"));
        let plain = std::fs::read_to_string(&t2).unwrap();
        assert_eq!(plain, "第一句\n第二句");
    }

    #[test]
    fn remote_resume_key_matches_the_converted_track_identity() {
        let provider = mm_provider::KugouProvider::new(&mm_core::ProviderSettings::default());
        let remote = RemoteTrack {
            id: "571077544|29294B7326C96E05706E02D6979E82FB|BBB112675FE99E09B59C90AB4B0BDEDC|||80495694"
                .to_string(),
            title: "晴天".to_string(),
            ..RemoteTrack::default()
        };
        let track = provider.to_track(&remote);
        assert_eq!(track.remote_id.as_deref(), Some(remote.id.as_str()));
        assert_eq!(resume_key_for_remote(&remote), resume_track_key(&track));
        assert_eq!(
            resume_key_for_remote(&remote),
            format!("online:kugou:{}", remote.id)
        );
    }

    #[test]
    fn recovery_config_follows_auto_next_setting_and_retry_defaults() {
        let cfg = RecoveryConfig::default();
        assert_eq!(cfg.max_retries, 3);
        assert_eq!(cfg.base_backoff_ms, 500);
        assert_eq!(cfg.stall_timeout_ms, 10_000);
        assert!(!cfg.auto_next_on_stream_error);
        assert_eq!(cfg.backoff_ms(1), 500);
        assert_eq!(cfg.backoff_ms(2), 1_000);
        assert_eq!(cfg.backoff_ms(3), 2_000);
        assert_eq!(cfg.backoff_ms(4), 4_000);
        assert_eq!(cfg.backoff_ms(5), 5_000);
    }

    #[test]
    fn recovery_result_must_match_request_id_key_and_current_remote() {
        let track = Track::local("/music/a.flac");
        let target = RecoveryTarget {
            key: "id-1-flac".into(),
            remote_id: "id-1".into(),
            track: track.clone(),
            request_id: 9,
        };
        let pending = Some(("id-1-flac".to_string(), track.clone(), 3));
        assert!(recovery_target_matches(
            &target,
            9,
            "id-1-flac",
            &pending,
            None,
            Some("id-1")
        ));
        // Stale request id from an earlier refetch.
        assert!(!recovery_target_matches(
            &target,
            8,
            "id-1-flac",
            &pending,
            None,
            Some("id-1")
        ));
        // Track switched: pending now belongs to another remote id/key.
        let other = Some(("id-2-flac".to_string(), Track::local("/music/b.flac"), 4));
        assert!(!recovery_target_matches(
            &target,
            9,
            "id-1-flac",
            &other,
            Some("id-2-flac"),
            Some("id-2")
        ));
        // Playing stream (no pending_remote) still matches while key/remote match.
        assert!(recovery_target_matches(
            &target,
            9,
            "id-1-flac",
            &None,
            Some("id-1-flac"),
            Some("id-1")
        ));
        // Key mismatch is rejected even with matching request id and remote id.
        assert!(!recovery_target_matches(
            &target,
            9,
            "other-key",
            &pending,
            None,
            Some("id-1")
        ));
    }

    #[test]
    fn pending_seek_is_consumed_only_by_its_key_and_attempt() {
        let mut pending = Some(PendingSeek {
            position_ms: 1_500,
            source: SeekSource::Recovery,
            key: "k".into(),
            attempt: 4,
        });
        assert!(take_pending_seek(&mut pending, "k", 3).is_none());
        assert!(
            pending.is_some(),
            "mismatched attempt must not consume the seek"
        );
        assert_eq!(initial_stream_seek(pending.as_ref()), Some(1_500));
        let consumed = take_pending_seek(&mut pending, "k", 4).expect("matching seek");
        assert_eq!(consumed.position_ms, 1_500);
        assert_eq!(consumed.source, SeekSource::Recovery);
        assert!(pending.is_none());
        assert_eq!(initial_stream_seek(None), None);
        let zero = PendingSeek {
            position_ms: 0,
            source: SeekSource::Bucket,
            key: "k".into(),
            attempt: 1,
        };
        assert_eq!(initial_stream_seek(Some(&zero)), None);
    }

    #[test]
    fn resume_hint_flags_missing_saved_track_and_clamps_to_list_start() {
        let bucket = mm_library::ResumeBucket {
            context_key: "local:playlist:7".into(),
            display_name: "歌单".into(),
            track_id_or_key: "gone".into(),
            track_index_in_context: 5,
            position_ms: 42_000,
            updated_at: 0,
            account_scope: String::new(),
        };
        let keys = vec!["a".to_string(), "b".to_string()];
        let titles = vec!["A".to_string(), "B".to_string()];
        let hint =
            resume_hint_from_bucket("local:playlist:7".into(), "歌单", &bucket, &keys, &titles)
                .expect("hint");
        assert_eq!(hint.track_index, 0, "stale saved index must not be reused");
        assert!(hint.missing_track);
        assert_eq!(hint.track_title, "A");
        assert_eq!(hint.position_ms, 42_000);
        assert!(hint.label().contains("原曲目已不在列表"));

        let mut present = bucket.clone();
        present.track_id_or_key = "b".into();
        let hint =
            resume_hint_from_bucket("local:playlist:7".into(), "歌单", &present, &keys, &titles)
                .expect("hint");
        assert_eq!(hint.track_index, 1);
        assert!(!hint.missing_track);
        assert!(hint.label().contains("继续播放"));
        assert!(
            resume_hint_from_bucket("k".into(), "d", &present, &[], &[]).is_none(),
            "empty list has no hint"
        );
    }

    struct DspFixtures {
        good: PathBuf,
        flags0: PathBuf,
        bad: PathBuf,
    }

    fn build_fixture(manifest_rel: &str, lib_name: &str) -> PathBuf {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let target_dir = manifest_dir.join("../../target/dsp-fixture-build");
        let debug_dir = target_dir.join("debug");
        let lib = debug_dir.join(lib_name);
        if lib.is_file() {
            return lib;
        }
        let manifest = manifest_dir.join(manifest_rel);
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
        let status = std::process::Command::new(cargo)
            .args([
                "build",
                "--offline",
                "--quiet",
                "--manifest-path",
                manifest.to_str().expect("manifest path"),
                "--target-dir",
                target_dir.to_str().expect("target dir"),
            ])
            .status()
            .expect("run cargo build for dsp fixture");
        assert!(status.success(), "building {manifest_rel} failed");
        assert!(
            lib.is_file(),
            "fixture library not found at {}",
            lib.display()
        );
        lib
    }

    fn dsp_fixtures() -> &'static DspFixtures {
        use std::sync::OnceLock;
        static FIXTURES: OnceLock<DspFixtures> = OnceLock::new();
        FIXTURES.get_or_init(|| {
            let prefix = if cfg!(target_os = "windows") {
                ""
            } else {
                "lib"
            };
            let suffix = if cfg!(target_os = "windows") {
                ".dll"
            } else if cfg!(target_os = "macos") {
                ".dylib"
            } else {
                ".so"
            };
            let lib_name = |crate_name: &str| format!("{prefix}{crate_name}{suffix}");
            DspFixtures {
                good: build_fixture(
                    "../mm-dsp-host/tests/fixture_plugin/Cargo.toml",
                    &lib_name("mm_dsp_test_plugin"),
                ),
                flags0: build_fixture(
                    "../mm-dsp-host/tests/fixture_flags0/Cargo.toml",
                    &lib_name("mm_dsp_test_plugin_flags0"),
                ),
                bad: build_fixture(
                    "../mm-dsp-host/tests/fixture_bad/Cargo.toml",
                    &lib_name("mm_dsp_test_plugin_bad"),
                ),
            }
        })
    }

    fn write_ir_wav(path: &Path) {
        let rate = 48_000u32;
        let frames = 480u32;
        let channels = 2u16;
        let block_align = channels * 2;
        let data_len = frames * u32::from(block_align);
        let mut out = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * u32::from(block_align)).to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for frame in 0..frames {
            let (l, r) = if frame == 0 {
                (0.8_f32, 0.7_f32)
            } else if frame == 1 {
                (0.2_f32, 0.15_f32)
            } else {
                (0.0, 0.0)
            };
            let l = (l * f32::from(i16::MAX)) as i16;
            let r = (r * f32::from(i16::MAX)) as i16;
            out.extend_from_slice(&l.to_le_bytes());
            out.extend_from_slice(&r.to_le_bytes());
        }
        std::fs::write(path, out).expect("write ir wav");
    }

    fn test_signal(len: usize) -> Vec<f32> {
        (0..len)
            .map(|i| (i as f32 * 0.07).sin() * 0.4 + (i as f32 * 0.13).cos() * 0.1)
            .collect()
    }

    #[test]
    fn dsp_adapter_rejects_flags_zero_provider_and_keeps_builtin_chain() {
        let fx = dsp_fixtures();
        let mut adapter = DspAdapter::new(48_000);
        adapter
            .apply_external_dsp(Some(&fx.flags0), 11)
            .expect("flags=0 is a clean rejection, not an apply error");
        assert!(!adapter.external_active);
        assert!(adapter.host.is_none());
        assert!(adapter.external_path.is_none());
        let notes = adapter.drain_notifications();
        assert_eq!(notes.len(), 1, "{notes:?}");
        match &notes[0] {
            mm_audio::dsp::AudioChainNotification::ExternalDspFailed {
                request_id, reason, ..
            } => {
                assert_eq!(*request_id, 11);
                assert!(
                    reason.contains("FLAG_REPLACES_MAIN_CHAIN"),
                    "reason should explain the missing flag: {reason}"
                );
            }
            other => panic!("unexpected notification: {other:?}"),
        }
        assert!(
            adapter.drain_notifications().is_empty(),
            "notifications are drained once"
        );

        // The built-in chain remains bit-exact to a pristine adapter.
        let input = test_signal(256);
        let mut got = input.clone();
        let mut plain = DspAdapter::new(48_000);
        let mut want = input.clone();
        adapter.process(&mut got, 48_000);
        plain.process(&mut want, 48_000);
        assert_eq!(
            got, want,
            "rejected provider must leave the built-in chain untouched"
        );
    }

    #[test]
    fn dsp_adapter_unloads_old_host_when_replacement_fails_or_is_rejected() {
        let fx = dsp_fixtures();
        let mut adapter = DspAdapter::new(48_000);
        adapter
            .apply_external_dsp(Some(&fx.good), 1)
            .expect("load good provider");
        assert!(adapter.external_active);
        assert!(adapter.host.is_some());
        let loaded = adapter.drain_notifications();
        assert!(matches!(
            &loaded[..],
            [mm_audio::dsp::AudioChainNotification::ExternalDspLoaded {
                request_id: 1,
                replaces_main_chain: true,
                ..
            }]
        ));

        // Replace with a library whose ABI is incompatible: the old host must be gone.
        adapter
            .apply_external_dsp(Some(&fx.bad), 2)
            .expect("bad library reports via notification");
        assert!(!adapter.external_active);
        assert!(adapter.host.is_none());
        assert!(adapter.external_path.is_none());
        let failed = adapter.drain_notifications();
        assert!(matches!(
            &failed[..],
            [mm_audio::dsp::AudioChainNotification::ExternalDspFailed { request_id: 2, .. }]
        ));

        let input = test_signal(256);
        let mut got = input.clone();
        let mut plain = DspAdapter::new(48_000);
        let mut want = input.clone();
        adapter.process(&mut got, 48_000);
        plain.process(&mut want, 48_000);
        assert_eq!(
            got, want,
            "built-in chain restored bit-exact after failed replacement"
        );

        // Replace an active host with a flags=0 plugin: also unloads the old host.
        adapter
            .apply_external_dsp(Some(&fx.good), 3)
            .expect("reload good provider");
        let _ = adapter.drain_notifications();
        assert!(adapter.external_active);
        adapter
            .apply_external_dsp(Some(&fx.flags0), 4)
            .expect("flags0 rejection");
        assert!(!adapter.external_active);
        assert!(adapter.host.is_none());
        let rejected = adapter.drain_notifications();
        assert!(matches!(
            &rejected[..],
            [mm_audio::dsp::AudioChainNotification::ExternalDspFailed { request_id: 4, .. }]
        ));
    }

    #[test]
    fn dsp_adapter_process_failure_disables_provider_and_notifies() {
        let fx = dsp_fixtures();
        let mut adapter = DspAdapter::new(48_000);
        adapter
            .apply_external_dsp(Some(&fx.good), 7)
            .expect("load good provider");
        let _ = adapter.drain_notifications();
        assert!(adapter.external_active);
        adapter
            .host
            .as_mut()
            .expect("host")
            .set_parameter("fail_next", 1.0)
            .expect("arm failure");

        let input = test_signal(128);
        let mut got = input.clone();
        adapter.process(&mut got, 48_000);
        assert!(!adapter.external_active, "failed provider must be disabled");
        assert!(adapter.host.is_none());
        let notes = adapter.drain_notifications();
        assert_eq!(notes.len(), 1, "{notes:?}");
        match &notes[0] {
            mm_audio::dsp::AudioChainNotification::ExternalDspFailed {
                request_id, reason, ..
            } => {
                assert_eq!(*request_id, 7);
                assert!(!reason.is_empty());
            }
            other => panic!("unexpected notification: {other:?}"),
        }

        // The failing block and all later blocks go through the built-in chain.
        let mut plain = DspAdapter::new(48_000);
        let mut want = input.clone();
        plain.process(&mut want, 48_000);
        assert_eq!(
            got, want,
            "failing block must be processed by the built-in chain"
        );
        let mut next_got = test_signal(128);
        let mut next_want = next_got.clone();
        adapter.process(&mut next_got, 48_000);
        plain.process(&mut next_want, 48_000);
        assert_eq!(next_got, next_want);
        assert!(
            adapter.drain_notifications().is_empty(),
            "failure is reported once"
        );
    }

    #[test]
    fn dsp_adapter_prepare_sample_rate_reloads_host_and_resamples_spatial_ir() {
        let fx = dsp_fixtures();
        let dir = tempfile::tempdir().expect("tempdir");
        let ir_path = dir.path().join("ir.wav");
        write_ir_wav(&ir_path);
        let mut adapter = DspAdapter::new(48_000);
        let spatial = mm_core::SpatialSettings {
            enabled: true,
            wet_percent: 60.0,
            selected: "ir".to_string(),
            presets: Vec::new(),
        };
        adapter
            .apply_spatial(&spatial, Some(&ir_path))
            .expect("apply spatial");
        assert_eq!(adapter.chain.sample_rate(), 48_000);
        assert_eq!(
            adapter
                .chain
                .spatial_ir()
                .expect("ir installed")
                .sample_rate,
            48_000
        );
        adapter
            .apply_external_dsp(Some(&fx.good), 21)
            .expect("load good provider");
        let _ = adapter.drain_notifications();
        assert!(adapter.external_active);

        adapter.prepare_sample_rate(44_100).expect("prepare rate");
        assert_eq!(adapter.chain.sample_rate(), 44_100);
        assert!(adapter.external_active, "host reloaded at the new rate");
        assert_eq!(adapter.host.as_ref().expect("host").sample_rate(), 44_100);
        let ir = adapter.chain.spatial_ir().expect("spatial IR preserved");
        assert_eq!(ir.sample_rate, 44_100, "IR resampled to the new rate");
        assert!(adapter.spatial_settings.as_ref().expect("settings").enabled);
        assert!(
            adapter.drain_notifications().is_empty(),
            "successful rate rebuild emits no failure"
        );

        let mut buf = test_signal(512);
        adapter.process(&mut buf, 44_100);
        assert!(buf.iter().all(|s| s.is_finite()));
        assert!(buf.iter().any(|s| s.abs() > 0.0));
    }

    #[test]
    fn dsp_adapter_rate_reload_failure_disables_external_and_notifies() {
        let fx = dsp_fixtures();
        let dir = tempfile::tempdir().expect("tempdir");
        let lib_copy = dir
            .path()
            .join(fx.good.file_name().expect("fixture file name"));
        std::fs::copy(&fx.good, &lib_copy).expect("copy fixture");
        let mut adapter = DspAdapter::new(48_000);
        adapter
            .apply_external_dsp(Some(&lib_copy), 5)
            .expect("load copied provider");
        let _ = adapter.drain_notifications();
        assert!(adapter.external_active);
        adapter.external_path = Some(dir.path().join("missing-provider.dll"));

        adapter.prepare_sample_rate(44_100).expect("prepare rate");
        assert_eq!(adapter.chain.sample_rate(), 44_100);
        assert!(
            !adapter.external_active,
            "failed reload must not stay active"
        );
        assert!(adapter.host.is_none());
        let notes = adapter.drain_notifications();
        assert_eq!(notes.len(), 1, "{notes:?}");
        match &notes[0] {
            mm_audio::dsp::AudioChainNotification::ExternalDspFailed {
                request_id, reason, ..
            } => {
                assert_eq!(*request_id, 5);
                assert!(reason.contains("重载失败"), "reason: {reason}");
            }
            other => panic!("unexpected notification: {other:?}"),
        }
        let mut buf = test_signal(256);
        adapter.process(&mut buf, 44_100);
        assert!(buf.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn dsp_adapter_feeder_rate_change_uses_cached_ir_without_disk_io() {
        let fx = dsp_fixtures();
        let dir = tempfile::tempdir().expect("tempdir");
        let ir_path = dir.path().join("ir.wav");
        write_ir_wav(&ir_path);
        let lib_copy = dir
            .path()
            .join(fx.good.file_name().expect("fixture file name"));
        std::fs::copy(&fx.good, &lib_copy).expect("copy fixture");
        let mut adapter = DspAdapter::new(48_000);
        let spatial = mm_core::SpatialSettings {
            enabled: true,
            wet_percent: 50.0,
            selected: "ir".to_string(),
            presets: Vec::new(),
        };
        adapter
            .apply_spatial(&spatial, Some(&ir_path))
            .expect("apply spatial");
        adapter
            .apply_external_dsp(Some(&lib_copy), 9)
            .expect("load provider");
        let _ = adapter.drain_notifications();
        assert!(adapter.external_active);

        // Remove the IR file and make the provider path unavailable (loaded DLLs
        // cannot be deleted on Windows): the feeder must rely on cached data only.
        std::fs::remove_file(&ir_path).expect("remove ir");
        adapter.external_path = Some(dir.path().join("missing-provider.dll"));

        let mut buf = test_signal(512);
        adapter.process(&mut buf, 44_100);
        assert_eq!(adapter.chain.sample_rate(), 44_100);
        assert!(
            !adapter.external_active,
            "feeder fallback never reloads libraries"
        );
        let notes = adapter.drain_notifications();
        assert!(
            notes.iter().any(|note| matches!(
                note,
                mm_audio::dsp::AudioChainNotification::ExternalDspFailed {
                    request_id: 9,
                    reason,
                    ..
                } if reason.contains("采样率")
            )),
            "feeder fallback must notify external failure: {notes:?}"
        );
        assert!(
            !notes.iter().any(|note| matches!(
                note,
                mm_audio::dsp::AudioChainNotification::SpatialFailed { .. }
            )),
            "cached IR should resample in memory without failing: {notes:?}"
        );
        assert!(adapter.spatial_settings.as_ref().expect("settings").enabled);
        let ir = adapter.chain.spatial_ir().expect("cached IR installed");
        assert_eq!(ir.sample_rate, 44_100);
        assert!(buf.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn dsp_adapter_feeder_rate_change_without_cached_ir_disables_spatial_and_notifies() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ir_path = dir.path().join("ir.wav");
        write_ir_wav(&ir_path);
        let mut adapter = DspAdapter::new(48_000);
        // Simulate a spatial configuration whose IR cache was never populated.
        adapter.spatial_settings = Some(mm_core::SpatialSettings {
            enabled: true,
            wet_percent: 50.0,
            selected: "ir".to_string(),
            presets: Vec::new(),
        });
        adapter.spatial_ir_path = Some(ir_path);
        adapter.spatial_ir = None;

        let mut buf = test_signal(256);
        adapter.process(&mut buf, 44_100);
        assert_eq!(adapter.chain.sample_rate(), 44_100);
        assert!(!adapter.spatial_settings.as_ref().expect("settings").enabled);
        assert!(adapter.chain.spatial_ir().is_none());
        let notes = adapter.drain_notifications();
        assert!(
            notes.iter().any(|note| matches!(
                note,
                mm_audio::dsp::AudioChainNotification::SpatialFailed { reason }
                    if !reason.is_empty()
            )),
            "missing cache must notify SpatialFailed: {notes:?}"
        );
        assert!(buf.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn dsp_adapter_rate_change_stays_bit_exact_when_spatial_is_disabled_or_wet_zero() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ir_path = dir.path().join("ir.wav");
        write_ir_wav(&ir_path);
        let input = test_signal(512);

        // Spatial disabled.
        let mut adapter = DspAdapter::new(48_000);
        adapter.prepare_sample_rate(44_100).expect("prepare");
        let mut got = input.clone();
        adapter.process(&mut got, 44_100);
        let mut plain = DspAdapter::new(44_100);
        let mut want = input.clone();
        plain.process(&mut want, 44_100);
        assert_eq!(
            got, want,
            "disabled spatial stays bit-exact after a rate change"
        );

        // Spatial enabled with wet = 0 (bypass).
        let mut wet_zero = DspAdapter::new(48_000);
        let spatial = mm_core::SpatialSettings {
            enabled: true,
            wet_percent: 0.0,
            selected: "ir".to_string(),
            presets: Vec::new(),
        };
        wet_zero
            .apply_spatial(&spatial, Some(&ir_path))
            .expect("apply spatial");
        wet_zero.prepare_sample_rate(44_100).expect("prepare");
        let mut got_zero = input.clone();
        wet_zero.process(&mut got_zero, 44_100);
        let mut plain_zero = DspAdapter::new(44_100);
        let mut want_zero = input.clone();
        plain_zero.process(&mut want_zero, 44_100);
        assert_eq!(
            got_zero, want_zero,
            "wet=0 spatial stays bit-exact after a rate change"
        );
    }

    #[test]
    fn validate_key_binding_handles_rebind_clear_invalid_and_conflicts() {
        let mut keys = std::collections::BTreeMap::new();
        assert_eq!(
            validate_key_binding("playPause", "x", &keys).expect("free chord"),
            Some("x".to_string())
        );
        assert_eq!(
            validate_key_binding("playPause", "   ", &keys).expect("blank clears"),
            None
        );
        assert!(
            validate_key_binding("playPause", "not-a-real-key", &keys).is_err(),
            "unparsable chords are rejected"
        );
        assert!(
            validate_key_binding("audio.volume", "x", &keys).is_err(),
            "read-only rows cannot be bound"
        );
        // Conflicts with another action's default binding.
        let err = validate_key_binding("playPause", "n", &keys).expect_err("n is next");
        assert!(
            err.contains("next"),
            "error should name the conflicting action: {err}"
        );
        let err = validate_key_binding("playPause", "R", &keys).expect_err("R is rescan");
        assert!(err.contains("rescan"), "{err}");
        // Rebinding an action to its own current key is not a conflict with itself.
        assert_eq!(
            validate_key_binding("playPause", "space", &keys).expect("own default"),
            Some("space".to_string())
        );
        // Conflicts with another action's override.
        keys.insert("eq".to_string(), "ctrl-e".to_string());
        let err = validate_key_binding("mute", "ctrl-e", &keys).expect_err("override conflict");
        assert!(err.contains("eq"), "{err}");
        // After clearing the override the chord becomes free again.
        keys.remove("eq");
        assert_eq!(
            validate_key_binding("mute", "ctrl-e", &keys).expect("freed chord"),
            Some("ctrl-e".to_string())
        );
        // Ctrl/Shift combinations that are not used by defaults are accepted.
        assert_eq!(
            validate_key_binding("mute", "ctrl-shift-m", &keys).expect("modified chord"),
            Some("ctrl-shift-m".to_string())
        );
    }
}

#[cfg(test)]
#[path = "playback_tests.rs"]
mod playback_tests;
