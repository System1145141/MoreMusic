//! v0.6.0 `App` integrations (child module of `app`, so private fields/helpers are
//! directly accessible). Wired from `app.rs` via small delegation hooks.

use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool, mpsc as std_mpsc};
use std::time::Duration;

use mm_core::account::SavedAccountInfo;
use mm_core::{
    AccountFile, AccountStore, AuthMaterial, PlaybackState, PlayerCommand, ProviderAccount,
    RemoteTrack, SearchRequest, SourceKind, Track,
};
use mm_library::listening::{ListeningStats, ListeningTracker};
use mm_platform::{MediaCommand, MediaSnapshot, MprisSession, SmtcSession};
use mm_provider::auth::{OpenplatQrStatus, QrStatus, ThirdPartyQrKind};
use mm_ui::LoginAction;
use mm_ui::action::{CastAction, PlaylistImportAction};
use mm_ui::state::{
    AccountQrKind, AccountTab, CastUiPhase, ImportConflictPolicy, ImportPreviewItem,
    ImportSourceKind, PlaylistImportModal, PlaylistImportStage, QrView,
};

use super::*;
use super::{num_u32, truthy};

/// Track identity used by the cast follower and listening ledger (distinct from
/// listening's rich track key: cast only needs "did the song change").
fn cast_track_key(track: &Track) -> String {
    track
        .remote_id
        .clone()
        .or_else(|| {
            track
                .playback_path()
                .map(|p| p.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| format!("db:{}", track.id.0))
}

enum CastOp {
    Play,
    Pause,
    Stop,
    Seek(u64),
    Volume(u8),
}

enum CastAsyncEvent {
    Discovered(Result<Vec<crate::cast::CastDevice>, String>),
    ConnectFinished {
        device: crate::cast::CastDevice,
        volume: u8,
        start_position_ms: u64,
        prepared: Result<Box<(crate::cast::MediaRelay, String, String)>, String>,
    },
    ControlFinished {
        op: &'static str,
        result: Result<(), String>,
    },
}

enum ExternalImportEvent {
    SourceParsed {
        task_id: u64,
        platform_label: &'static str,
        playlist_name: Option<String>,
        total: usize,
        warnings: Vec<String>,
    },
    Progress {
        task_id: u64,
        done: usize,
        total: usize,
        matched: usize,
        unmatched: usize,
        current_title: String,
        items: Vec<ImportPreviewItem>,
    },
    Finished {
        task_id: u64,
        cancelled: bool,
        items: Vec<crate::external::ExternalMatchItem>,
    },
    Failed {
        task_id: u64,
        message: String,
    },
    Committed {
        task_id: u64,
        result: Result<mm_library::ExternalPlaylistCommit, String>,
    },
}

enum StatsAsyncEvent {
    Loaded(Result<mm_library::listening::ListeningStats, String>),
}

struct UpdateAsyncResult {
    startup: bool,
    result: Result<crate::update::UpdateStatus, String>,
}

/// Owned in one `App` field so `app.rs` struct edits stay minimal.
pub(crate) struct V060State {
    tz_offset_secs: i32,
    listening_tracker: ListeningTracker,
    last_listening_flush_ms: i64,
    stats_tx: std_mpsc::Sender<StatsAsyncEvent>,
    stats_rx: std_mpsc::Receiver<StatsAsyncEvent>,
    last_stats: Option<ListeningStats>,
    stats_loading: bool,

    external_tx: std_mpsc::Sender<ExternalImportEvent>,
    external_rx: std_mpsc::Receiver<ExternalImportEvent>,
    external_seq: u64,
    external_cancel: Option<(u64, Arc<AtomicBool>)>,
    external_matches: Option<(u64, Vec<RemoteTrack>)>,

    cast_tx: std_mpsc::Sender<CastAsyncEvent>,
    cast_rx: std_mpsc::Receiver<CastAsyncEvent>,
    cast_devices_full: Vec<crate::cast::CastDevice>,
    cast_device: Option<crate::cast::CastDevice>,
    cast_relay: Option<crate::cast::MediaRelay>,
    cast_tokens: Vec<String>,
    cast_prev_muted: Option<bool>,
    last_cast_track_key: Option<String>,

    media_tx: std_mpsc::Sender<MediaCommand>,
    media_rx: std_mpsc::Receiver<MediaCommand>,
    smtc: Option<SmtcSession>,
    mpris: Option<MprisSession>,
    last_media_snapshot: Option<MediaSnapshot>,

    update_tx: std_mpsc::Sender<UpdateAsyncResult>,
    update_rx: std_mpsc::Receiver<UpdateAsyncResult>,
}

impl Default for V060State {
    fn default() -> Self {
        let tz_offset_secs = crate::tz::local_tz_offset_secs();
        let (stats_tx, stats_rx) = std_mpsc::channel();
        let (external_tx, external_rx) = std_mpsc::channel();
        let (cast_tx, cast_rx) = std_mpsc::channel();
        let (media_tx, media_rx) = std_mpsc::channel();
        let (update_tx, update_rx) = std_mpsc::channel();
        Self {
            tz_offset_secs,
            listening_tracker: ListeningTracker::new(tz_offset_secs, 30_000),
            last_listening_flush_ms: 0,
            stats_tx,
            stats_rx,
            last_stats: None,
            stats_loading: false,
            external_tx,
            external_rx,
            external_seq: 0,
            external_cancel: None,
            external_matches: None,
            cast_tx,
            cast_rx,
            cast_devices_full: Vec::new(),
            cast_device: None,
            cast_relay: None,
            cast_tokens: Vec::new(),
            cast_prev_muted: None,
            last_cast_track_key: None,
            media_tx,
            media_rx,
            smtc: None,
            mpris: None,
            last_media_snapshot: None,
            update_tx,
            update_rx,
        }
    }
}

/// Build a `QrView` from a QQ PNG-decoded module matrix by adding a standard
/// 4-module white quiet zone around every side.
pub(super) fn qr_view_from_modules(matrix: &[Vec<bool>], url: String) -> Option<QrView> {
    if matrix.is_empty() || matrix.iter().any(|row| row.len() != matrix.len()) {
        return None;
    }
    let inner = matrix.len();
    let size = inner + 8;
    let mut modules = Vec::with_capacity(size);
    for r in 0..size {
        let mut row = vec![false; size];
        if (4..4 + inner).contains(&r) {
            row[4..4 + inner].copy_from_slice(&matrix[r - 4][..inner]);
        }
        modules.push(row);
    }
    Some(QrView { size, modules, url })
}

/// Pure helper deciding whether an online search call should abort matching.
/// Exposed for unit tests of the cancellation contract.
pub(super) fn is_active_import_task(current: Option<u64>, incoming: u64) -> bool {
    current == Some(incoming)
}

impl App {
    // -----------------------------------------------------------------------
    // Lifecycle hooks (called from `App::run` / `App::shutdown`)
    // -----------------------------------------------------------------------

    pub(super) fn start_v060_services(&mut self) {
        self.sync_media_sessions();
        self.push_media_snapshot(true);
        if self.config.integration.update_check_on_start {
            self.start_update_check(true);
        }
    }

    pub(super) fn tick_v060(&mut self) {
        self.tick_listening_stats();
        self.drain_media_commands();
        self.push_media_snapshot(false);
        self.drain_stats_events();
        self.drain_external_import_events();
        self.drain_cast_events();
        self.tick_cast_follow();
        self.drain_update_events();
        self.tick_account_qr_for_tab();
    }

    pub(super) fn shutdown_v060(&mut self) {
        let deltas = self.v060.listening_tracker.flush();
        if !deltas.is_empty() {
            let _ = self.library.record_listening(deltas);
        }
        self.disconnect_cast(false);
        if let Some(s) = self.v060.smtc.take() {
            s.shutdown();
        }
        if let Some(m) = self.v060.mpris.take() {
            m.shutdown();
        }
    }

    // -----------------------------------------------------------------------
    // Navigation helpers (History stats & Account auto QR)
    // -----------------------------------------------------------------------

    pub(super) fn on_navigate_v060(&mut self, screen: mm_ui::Screen) {
        match screen {
            mm_ui::Screen::History => {
                if self.state.history_page == mm_ui::state::HistoryPage::Stats {
                    self.load_listening_stats();
                }
            }
            mm_ui::Screen::Account => {
                self.sync_saved_accounts_summary();
                if self.state.account.is_logged_in()
                    && !matches!(
                        self.state.account.tab,
                        AccountTab::Qq | AccountTab::WeChat | AccountTab::Accounts | AccountTab::Qr
                    )
                {
                    self.state.account.tab = AccountTab::Info;
                }
                self.ensure_tab_qr(true);
            }
            _ => {}
        }
    }

    fn tick_account_qr_for_tab(&mut self) {
        if self.state.active_screen() != mm_ui::Screen::Account {
            return;
        }
        self.ensure_tab_qr(false);
    }

    fn ensure_tab_qr(&mut self, on_navigate: bool) {
        let tab = self.state.account.tab;
        let expected_kind = match tab {
            AccountTab::Qr => AccountQrKind::Kugou,
            AccountTab::Qq => AccountQrKind::Qq,
            AccountTab::WeChat => AccountQrKind::WeChat,
            AccountTab::Phone | AccountTab::Info | AccountTab::Accounts => return,
        };
        if self.state.account.qr_kind != expected_kind {
            // Switching to a QR tab with another method's matrix must never
            // leave the old QR on screen; fetch this method's ticket once.
            self.state.account.qr = None;
            self.start_qr_for_kind(expected_kind);
            return;
        }
        if self.state.account.qr.is_none() && !self.state.account.busy && on_navigate {
            self.start_qr_for_kind(expected_kind);
        }
    }

    fn start_qr_for_kind(&mut self, kind: AccountQrKind) {
        self.login.cancel_qr();
        self.state.account.busy = true;
        self.state.account.qr = None;
        self.state.account.qr_kind = kind;
        self.state.account.qr_status = mm_ui::QrStatus::Waiting;
        self.state.account.message = None;
        match kind {
            AccountQrKind::Kugou => self.login.start_qr(),
            AccountQrKind::Qq => self.login.start_qq_qr(),
            AccountQrKind::WeChat => self.login.start_wx_qr(),
        }
    }

    // -----------------------------------------------------------------------
    // Account login actions / events (M6-01, M6-02)
    // -----------------------------------------------------------------------

    pub(super) fn on_login_action_v060(&mut self, action: LoginAction) {
        match action {
            LoginAction::StartQr | LoginAction::RefreshQr => {
                self.state.account.tab = AccountTab::Qr;
                self.start_qr_for_kind(AccountQrKind::Kugou);
            }
            LoginAction::StartQqQr => {
                self.state.account.tab = AccountTab::Qq;
                self.start_qr_for_kind(AccountQrKind::Qq);
            }
            LoginAction::StartWxQr => {
                self.state.account.tab = AccountTab::WeChat;
                self.start_qr_for_kind(AccountQrKind::WeChat);
            }
            LoginAction::CancelQr => {
                self.login.cancel_qr();
                self.state.account.busy = false;
                self.state.account.qr_status = mm_ui::QrStatus::Cancelled;
                self.state.account.message = Some("已取消扫码，按 r 重新获取".to_string());
            }
            LoginAction::SendCode => {
                let mobile = self.state.account.mobile.trim().to_string();
                if !mm_provider::auth::is_mobile(&mobile) {
                    self.state.account.message = Some("请输入正确的手机号".into());
                    return;
                }
                self.state.account.busy = true;
                self.state.account.message = None;
                self.login.send_code(mobile);
            }
            LoginAction::SubmitCode => {
                let mobile = self.state.account.mobile.trim().to_string();
                let code = self.state.account.code.trim().to_string();
                if !mm_provider::auth::is_mobile(&mobile) {
                    self.state.account.message = Some("请输入正确的手机号".into());
                    return;
                }
                if code.is_empty() {
                    self.state.account.message = Some("请输入验证码".into());
                    return;
                }
                self.state.account.busy = true;
                self.state.account.message = None;
                self.login.submit_code(mobile, code, None);
            }
            LoginAction::ImportToken(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    self.state.account.message =
                        Some("请输入 token JSON、Cookie 或 JSON 文件路径".into());
                    return;
                }
                let text = if !trimmed.starts_with('{')
                    && !trimmed.to_ascii_lowercase().starts_with("token=")
                    && Path::new(trimmed).is_file()
                {
                    match std::fs::metadata(trimmed)
                        .ok()
                        .filter(|m| m.len() <= 1024 * 1024)
                        .map(|_| std::fs::read_to_string(trimmed))
                    {
                        Some(Ok(content)) => content,
                        _ => {
                            self.state.account.message =
                                Some("读取导入文件失败（仅支持 ≤1 MiB 文本文件）".to_string());
                            self.toast("token 导入文件读取失败");
                            return;
                        }
                    }
                } else {
                    trimmed.to_string()
                };
                self.state.account.busy = true;
                self.state.account.message = Some("正在在线校验导入的 token…".to_string());
                self.login.import_token(text);
            }
            LoginAction::SwitchAccount(userid) => {
                self.switch_to_saved_account(userid);
            }
            LoginAction::RemoveAccount(userid) => {
                self.remove_saved_account(userid);
            }
            LoginAction::LogoutKeep => {
                let mut store = match AccountStore::load(&self.paths) {
                    Ok(store) => store,
                    Err(err) => {
                        self.toast(format!("读取账号存储失败：{err}"));
                        return;
                    }
                };
                if let Err(err) = store.deactivate() {
                    self.toast(format!("退出登录失败：{err}"));
                    return;
                }
                let _ = AccountFile::clear(&self.paths);
                let infos = store.infos();
                self.apply_account_session(None, infos, false);
                self.toast("已退出到访客（账号凭据已保留在账号列表中）");
            }
            LoginAction::Logout => {
                let mut store = match AccountStore::load(&self.paths) {
                    Ok(store) => store,
                    Err(err) => {
                        self.toast(format!("读取账号存储失败：{err}"));
                        return;
                    }
                };
                if let Some(uid) = store.current_userid()
                    && let Err(err) = store.remove(uid, false)
                {
                    self.toast(format!("退出登录失败：{err}"));
                    return;
                }
                let _ = AccountFile::clear(&self.paths);
                let infos = store.infos();
                self.apply_account_session(None, infos, false);
                self.toast("已退出登录并删除当前账号凭据");
            }
            LoginAction::RefreshToken => match self.state.account.account.clone() {
                Some(auth) => {
                    self.state.account.busy = true;
                    self.login.refresh(auth);
                }
                None => self.toast("未登录"),
            },
            LoginAction::LoadProfile => match self.state.account.account.clone() {
                Some(auth) => {
                    self.state.account.busy = true;
                    self.login.profile(auth);
                }
                None => self.toast("未登录"),
            },
        }
    }

    fn switch_to_saved_account(&mut self, userid: u64) {
        let mut store = match AccountStore::load(&self.paths) {
            Ok(store) => store,
            Err(err) => {
                self.toast(format!("读取账号存储失败：{err}"));
                return;
            }
        };
        match store.activate(userid) {
            Ok(Some(auth)) => {
                let infos = store.infos();
                self.apply_account_session(Some(auth.clone()), infos, true);
                self.login.profile(auth.clone());
                self.toast(format!(
                    "已切换到账号：{}",
                    auth.nickname
                        .clone()
                        .unwrap_or_else(|| format!("酷狗用户 {}", auth.userid))
                ));
            }
            Ok(None) => self.toast("未找到该已保存账号"),
            Err(err) => self.toast(format!("切换账号失败：{err}")),
        }
    }

    fn remove_saved_account(&mut self, userid: u64) {
        let mut store = match AccountStore::load(&self.paths) {
            Ok(store) => store,
            Err(err) => {
                self.toast(format!("读取账号存储失败：{err}"));
                return;
            }
        };
        let removing_current = store.current_userid() == Some(userid);
        if let Err(err) = store.remove(userid, false) {
            self.toast(format!("删除账号失败：{err}"));
            return;
        }
        let infos = store.infos();
        if removing_current {
            let _ = AccountFile::clear(&self.paths);
            self.apply_account_session(None, infos, false);
        } else {
            let active = store.current_userid();
            self.state.account.saved_accounts =
                crate::view_map::saved_account_summaries(&infos, active);
            self.state.account_selected = self
                .state
                .account_selected
                .min(self.state.account.saved_accounts.len().saturating_sub(1));
        }
        self.toast("已删除该账号的已保存凭据");
    }

    /// Central account-session transition: invalidates every old account's
    /// in-flight async channel and thread callback, resets online UI state and
    /// URL/FM caches, while leaving local library/playlists/favorites/history and
    /// per-account persisted resume buckets untouched.
    fn apply_account_session(
        &mut self,
        next: Option<AuthMaterial>,
        infos: Vec<SavedAccountInfo>,
        load_online_lists: bool,
    ) {
        let was_remote = self
            .state
            .now
            .track
            .as_ref()
            .is_some_and(|t| t.source == SourceKind::Remote);
        self.login.invalidate_session();
        self.stop_fm_silent();
        self.leave_remote_playback();
        if was_remote {
            self.player.stop();
        }
        self.disconnect_cast(false);

        // Replace channels outright: all background threads holding a clone of
        // the OLD sender fail `send` once the old receiver is dropped here, so
        // neither already-queued nor late provider/fetch replies can cross over.
        let (ptx, prx) = mpsc::channel();
        self.provider_tx = ptx;
        self.provider_events = prx;
        let (ftx, frx) = crossbeam_channel::unbounded();
        self.fetch_tx = ftx;
        self.fetch_events = frx;

        self.search_seq = self.search_seq.wrapping_add(1);
        self.detail_seq = self.detail_seq.wrapping_add(1);
        self.comment_seq = self.comment_seq.wrapping_add(1);
        self.mv_seq = self.mv_seq.wrapping_add(1);
        self.lyrics_request_seq = self.lyrics_request_seq.wrapping_add(1);
        self.lyrics_search_seq = self.lyrics_search_seq.wrapping_add(1);
        self.lyrics_preview_seq = self.lyrics_preview_seq.wrapping_add(1);
        self.next_fetch = self.next_fetch.wrapping_add(1);
        self.lyrics_pending = None;
        self.lyrics_attempted.clear();
        self.online_lazy.clear();
        self.likes_requested = false;
        self.detail_back = None;
        self.cover_pending = None;

        self.state.clear_liked_tracks();
        self.state.online.playlists.clear();
        self.state.online.results.clear();
        self.state.online.detail = None;
        self.state.online.detail_stack.clear();
        self.state.online.recommend_playlists.clear();
        self.state.online.recommend_songs.clear();
        self.state.online.daily_songs.clear();
        self.state.online.albums.clear();
        self.state.online.artists.clear();
        self.state.online.fm = mm_ui::FmView::default();
        self.state.online.loading = false;
        self.state.online.message = None;
        self.state.online.cloud_songs.clear();
        self.state.online.cloud_total = 0;
        self.state.online.cloud_page = 0;
        self.state.online.cloud_has_more = false;
        self.state.online.purchased_songs.clear();
        self.state.online.purchased_total = 0;
        self.state.online.purchased_page = 0;
        self.state.online.purchased_has_more = false;
        self.state.online.purchased_albums.clear();
        self.state.online.purchased_album_page = 0;
        self.state.online.purchased_album_has_more = false;
        self.state.online.free_listen_songs.clear();
        self.state.online.free_listen_page = 0;
        self.state.online.free_listen_has_more = false;
        self.state.online.brush = mm_ui::FmView::default();
        self.state.library.liked_loading = false;
        self.state.library.liked_message = None;
        self.fm = FmState::default();
        self.brush = FmState::default();
        self.brush_played_today = 0;

        self.resume_tracker.clear();
        self.resume_context = None;
        self.detail_resume_context = None;
        self.resume_ui_context = None;
        self.state.resume_hint = None;

        // Fresh provider instance = fresh URL cache + fresh FM cursor + fresh
        // refresh lock; also replace the stream cache HTTP agent cleanly.
        self.provider = super::build_provider(&self.config.provider, next.clone());
        self.state.provider_name = self
            .provider
            .as_ref()
            .map(|p| p.display_name().to_string())
            .unwrap_or_default();
        self.cache = Arc::new(StreamCache::with_provider(
            &self.paths,
            &self.config.provider,
        ));

        match next.clone() {
            Some(auth) => {
                self.state.set_auth_material(auth);
            }
            None => {
                self.state.clear_auth_material();
                self.state.set_account(ProviderAccount::anonymous());
            }
        }
        self.state.online.account = self
            .state
            .account
            .account
            .as_ref()
            .map(|auth| ProviderAccount {
                logged_in: true,
                userid: Some(auth.userid),
                nickname: auth.nickname.clone(),
                avatar: auth.avatar.clone(),
                vip: auth.vip(),
                vip_type: auth.vip_type,
                token_hint: Some(auth.token_hint()),
            })
            .unwrap_or_else(ProviderAccount::anonymous);
        self.state.account.saved_accounts =
            crate::view_map::saved_account_summaries(&infos, next.as_ref().map(|a| a.userid));
        self.state.account.busy = false;

        // Cancel any external playlist matching task from the old account scope.
        if let Some((_, flag)) = self.v060.external_cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }

        if load_online_lists && self.state.account.is_logged_in() {
            self.load_user_playlists();
        }
        self.state.refresh_settings_rows();
    }

    fn sync_saved_accounts_summary(&mut self) {
        if let Ok(store) = AccountStore::load(&self.paths) {
            self.state.account.saved_accounts =
                crate::view_map::saved_account_summaries(&store.infos(), store.current_userid());
        }
    }

    pub(super) fn persist_auth_v060(&mut self, auth: &AuthMaterial, make_current: bool) -> bool {
        match AccountStore::load(&self.paths) {
            Ok(mut store) => {
                // A background refresh/profile for an account that is no longer
                // the store's active account must never re-activate it in the store.
                if !make_current && store.current_userid() != Some(auth.userid) {
                    return false;
                }
                match store.save_account(auth, make_current) {
                    Ok(infos) => {
                        self.state.account.saved_accounts =
                            crate::view_map::saved_account_summaries(
                                &infos,
                                store.current_userid(),
                            );
                        true
                    }
                    Err(err) => {
                        self.toast(format!("保存登录凭证失败：{err}"));
                        false
                    }
                }
            }
            Err(err) => {
                self.toast(format!("读取账号存储失败：{err}"));
                false
            }
        }
    }

    pub(super) fn adopt_auth_v060(&mut self, auth: AuthMaterial) {
        if !self.persist_auth_v060(&auth, true) {
            return;
        }
        let infos = AccountStore::load(&self.paths)
            .map(|store| store.infos())
            .unwrap_or_default();
        self.apply_account_session(Some(auth.clone()), infos, true);
        self.state.account.tab = AccountTab::Info;
        self.state.account.qr_status = mm_ui::QrStatus::Confirmed;
        let name = auth
            .nickname
            .clone()
            .unwrap_or_else(|| format!("酷狗用户 {}", auth.userid));
        self.toast(format!("已登录：{name}"));
        self.login.profile(auth);
    }

    pub(super) fn on_login_event_v060(&mut self, event: LoginEvent) {
        match event {
            LoginEvent::Qr { flow, ticket } => {
                if flow != self.login.qr_generation() {
                    return;
                }
                self.state.account.qr_kind = AccountQrKind::Kugou;
                self.state.account.qr = mm_ui::widgets::qr::build_qr(&ticket.url);
                self.state.account.qr_status = mm_ui::QrStatus::Waiting;
                self.state.account.busy = false;
                self.state.account.message = Some(format!(
                    "请用酷狗概念版 App 扫码 · {} 秒内有效",
                    ticket.expires_in_secs
                ));
            }
            LoginEvent::QrState { flow, status } => {
                if flow != self.login.qr_generation() {
                    return;
                }
                self.state.account.qr_status = match status {
                    QrStatus::Waiting => mm_ui::QrStatus::Waiting,
                    QrStatus::Scanned => mm_ui::QrStatus::Scanned,
                    QrStatus::Confirmed(_) => mm_ui::QrStatus::Confirmed,
                    QrStatus::Expired => mm_ui::QrStatus::Expired,
                };
                if matches!(self.state.account.qr_status, mm_ui::QrStatus::Expired) {
                    self.state.account.message = Some("二维码已过期，按 r 刷新".into());
                }
            }
            LoginEvent::QrFailed { flow, message } => {
                if flow != self.login.qr_generation() {
                    return;
                }
                self.state.account.busy = false;
                self.state.account.qr_status = mm_ui::QrStatus::Error(message.clone());
                self.state.account.message = Some(message.clone());
                self.toast(message);
            }
            LoginEvent::OpenplatQr {
                flow,
                epoch,
                ticket,
            } => {
                if flow != self.login.qr_generation() || !self.login.is_current_epoch(epoch) {
                    return;
                }
                self.state.account.qr_kind = match ticket.kind {
                    ThirdPartyQrKind::Qq => AccountQrKind::Qq,
                    ThirdPartyQrKind::WeChat => AccountQrKind::WeChat,
                };
                self.state.account.qr = match ticket.matrix.as_ref() {
                    Some(matrix) => qr_view_from_modules(matrix, ticket.url.clone())
                        .or_else(|| mm_ui::widgets::qr::build_qr(&ticket.url)),
                    None => mm_ui::widgets::qr::build_qr(&ticket.url),
                };
                self.state.account.qr_status = mm_ui::QrStatus::Waiting;
                self.state.account.busy = false;
                self.state.account.message = Some(match ticket.kind {
                    ThirdPartyQrKind::Qq => format!(
                        "请用 QQ App 扫码 · {} 秒内有效（c 取消）",
                        ticket.expires_in_secs
                    ),
                    ThirdPartyQrKind::WeChat => format!(
                        "请用微信扫码 · {} 秒内有效（c 取消）",
                        ticket.expires_in_secs
                    ),
                });
            }
            LoginEvent::OpenplatQrState {
                flow,
                epoch,
                status,
            } => {
                if flow != self.login.qr_generation() || !self.login.is_current_epoch(epoch) {
                    return;
                }
                match status {
                    OpenplatQrStatus::Waiting => {
                        self.state.account.qr_status = mm_ui::QrStatus::Waiting;
                    }
                    OpenplatQrStatus::Scanned => {
                        self.state.account.qr_status = mm_ui::QrStatus::Scanned;
                        self.state.account.message = Some("已扫码，请在手机上确认登录".into());
                    }
                    OpenplatQrStatus::Cancelled => {
                        self.state.account.busy = false;
                        self.state.account.qr_status = mm_ui::QrStatus::Cancelled;
                        self.state.account.message = Some("对方取消了扫码，按 r 重新获取".into());
                    }
                    OpenplatQrStatus::Expired => {
                        self.state.account.busy = false;
                        self.state.account.qr_status = mm_ui::QrStatus::Expired;
                        self.state.account.message = Some("二维码已过期，按 r 刷新".into());
                    }
                    OpenplatQrStatus::Confirmed(auth) => {
                        self.adopt_auth_v060(*auth);
                    }
                }
            }
            LoginEvent::CodeSent { epoch } => {
                if !self.login.is_current_epoch(epoch) {
                    return;
                }
                self.state.account.busy = false;
                self.state.account.message = None;
                self.toast("验证码已发送");
            }
            LoginEvent::LoggedIn { epoch, auth } => {
                if !self.login.is_current_epoch(epoch) {
                    return;
                }
                self.adopt_auth_v060(*auth);
            }
            LoginEvent::Refreshed { epoch, auth } => {
                if !self.login.is_current_epoch(epoch) {
                    return;
                }
                let Some(current) = self.state.account.account.as_ref() else {
                    return;
                };
                if current.userid != auth.userid {
                    return;
                }
                if self.persist_auth_v060(&auth, false)
                    && let Some(provider) = self.provider.as_ref()
                {
                    provider.set_auth(Some((*auth).clone()));
                    self.state.set_auth_material((*auth).clone());
                    self.state.account.busy = false;
                    self.toast("登录状态已刷新");
                } else {
                    self.state.account.busy = false;
                }
            }
            LoginEvent::Profile { epoch, profile } => {
                if !self.login.is_current_epoch(epoch) {
                    return;
                }
                let Some(mut auth) = self.state.account.account.clone() else {
                    return;
                };
                if profile.userid.is_some_and(|id| id != auth.userid) {
                    return;
                }
                auth.nickname = profile.nickname.clone();
                auth.avatar = profile.avatar.clone();
                auth.vip_type = profile.vip_type;
                if !self.persist_auth_v060(&auth, false) {
                    return;
                }
                self.state.set_auth_material(auth);
                self.state.set_account((*profile).clone());
                self.state.account.busy = false;
            }
            LoginEvent::Failed { epoch, message } => {
                if !self.login.is_current_epoch(epoch) {
                    return;
                }
                self.state.account.busy = false;
                self.state.account.message = Some(message.clone());
                self.toast(message);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Listening statistics (M6-03)
    // -----------------------------------------------------------------------

    fn listening_stalled_now(&self) -> bool {
        self.recovery_inflight || self.stream_recovery.in_error()
    }

    fn tick_listening_stats(&mut self) {
        let now_wall = now_ms() as i64;
        let is_playing = self.state.now.state == PlaybackState::Playing;
        let position = self.state.now.position_ms;
        let is_stalled = self.listening_stalled_now();
        let track = self.state.now.track.clone();
        let key = track.as_ref().map(mm_library::lyric_identity_key);
        let mut deltas = self.v060.listening_tracker.on_sample(
            now_wall,
            position,
            is_playing && track.is_some(),
            is_stalled,
            key.as_deref(),
            track.as_ref().map(|t| t.title.as_str()).unwrap_or(""),
            track.as_ref().map(|t| t.artist.as_str()).unwrap_or(""),
            track.as_ref().map(|t| t.album.as_str()).unwrap_or(""),
            self.state.now.duration_ms,
        );
        if is_playing
            && !is_stalled
            && now_wall.saturating_sub(self.v060.last_listening_flush_ms) >= 15_000
        {
            deltas.extend(self.v060.listening_tracker.flush());
            self.v060.last_listening_flush_ms = now_wall;
        }
        if !deltas.is_empty()
            && let Err(err) = self.library.record_listening(deltas)
        {
            tracing::warn!("cannot persist listening deltas: {err}");
        }
    }

    pub(super) fn load_listening_stats(&mut self) {
        if self.v060.stats_loading {
            return;
        }
        self.v060.stats_loading = true;
        self.state.listening_stats.loading = true;
        let lib = self.library.clone();
        let tx = self.v060.stats_tx.clone();
        let tz = self.v060.tz_offset_secs;
        std::thread::spawn(move || {
            let result = lib
                .listening_stats(now_ms() as i64, tz)
                .map_err(|err| err.to_string());
            let _ = tx.send(StatsAsyncEvent::Loaded(result));
        });
    }

    fn drain_stats_events(&mut self) {
        let events: Vec<StatsAsyncEvent> =
            std::iter::from_fn(|| self.v060.stats_rx.try_recv().ok()).collect();
        for event in events {
            match event {
                StatsAsyncEvent::Loaded(Ok(stats)) => {
                    self.v060.stats_loading = false;
                    self.v060.last_stats = Some(stats.clone());
                    let message = self.state.listening_stats.message.clone();
                    self.state.listening_stats =
                        crate::view_map::listening_stats_view(&stats, message);
                }
                StatsAsyncEvent::Loaded(Err(message)) => {
                    self.v060.stats_loading = false;
                    self.state.listening_stats.loading = false;
                    self.state.listening_stats.message = Some(message);
                }
            }
        }
    }

    pub(super) fn export_listening_stats(&mut self, json: bool) {
        let stats = match self
            .library
            .listening_stats(now_ms() as i64, self.v060.tz_offset_secs)
        {
            Ok(stats) => stats,
            Err(err) => {
                self.toast(format!("读取听歌统计失败：{err}"));
                return;
            }
        };
        let rendered = if json {
            match mm_library::listening_stats_json(&stats) {
                Ok(text) => text,
                Err(err) => {
                    self.toast(format!("生成统计 JSON 失败：{err}"));
                    return;
                }
            }
        } else {
            mm_library::listening_stats_text(&stats)
        };
        let ext = if json { "json" } else { "txt" };
        let dir = self.paths.root().join("stats-export");
        let name = format!(
            "listening-stats-{}.{}",
            mm_library::compact_timestamp(mm_library::time::now_ms()),
            ext
        );
        let target = dir.join(name);
        if let Err(err) = std::fs::create_dir_all(&dir) {
            self.toast(format!("创建统计导出目录失败：{err}"));
            return;
        }
        match super::write_atomic_file(&target, &rendered) {
            Ok(saved) => {
                let msg = format!("听歌统计已导出：{}", saved.display());
                self.state.listening_stats.message = Some(msg.clone());
                self.toast(msg);
            }
            Err(err) => self.toast(format!("导出听歌统计失败：{err}")),
        }
    }

    // -----------------------------------------------------------------------
    // External playlist import (M6-04)
    // -----------------------------------------------------------------------

    pub(super) fn on_playlist_import_action(&mut self, action: PlaylistImportAction) {
        match action {
            PlaylistImportAction::Start { source_kind, text } => {
                self.start_external_import(source_kind, text);
            }
            PlaylistImportAction::Confirm {
                task_id,
                target_existing_id,
                playlist_name,
                conflict_policy,
            } => self.confirm_external_import(
                task_id,
                target_existing_id,
                playlist_name,
                conflict_policy,
            ),
            PlaylistImportAction::Cancel { task_id } => {
                if let Some((active_id, flag)) = self.v060.external_cancel.as_ref()
                    && *active_id == task_id
                {
                    flag.store(true, Ordering::Relaxed);
                }
                if let Some(modal) = self.state.playlist_import.as_mut()
                    && modal.task_id == task_id
                {
                    modal.cancel_requested = true;
                    modal.message = Some("正在取消任务…".to_string());
                }
            }
            PlaylistImportAction::Close => {
                if let Some((_, flag)) = self.v060.external_cancel.take() {
                    flag.store(true, Ordering::Relaxed);
                }
                self.v060.external_matches = None;
                self.state.playlist_import = None;
            }
        }
    }

    fn start_external_import(&mut self, kind: ImportSourceKind, text: String) {
        if text.trim().is_empty() {
            self.toast("请输入分享链接、纯文本曲目或文件路径");
            return;
        }
        if let Some((_, old_flag)) = self.v060.external_cancel.take() {
            old_flag.store(true, Ordering::Relaxed);
        }
        self.v060.external_seq = self.v060.external_seq.wrapping_add(1).max(1);
        let task_id = self.v060.external_seq;
        let cancel = Arc::new(AtomicBool::new(false));
        self.v060.external_cancel = Some((task_id, cancel.clone()));
        self.v060.external_matches = None;

        if self.state.playlist_import.is_none() {
            self.state.playlist_import = Some(PlaylistImportModal::default());
        }
        if let Some(modal) = self.state.playlist_import.as_mut() {
            modal.task_id = task_id;
            modal.stage = PlaylistImportStage::Working;
            modal.source_kind = kind;
            modal.input = text.clone();
            modal.done = 0;
            modal.total = 0;
            modal.matched_count = 0;
            modal.unmatched_count = 0;
            modal.cancel_requested = false;
            modal.items.clear();
            modal.message = Some("正在解析来源…".to_string());
        }

        let timeout = self.config.provider.timeout_secs;
        let proxy = self.config.provider.proxy.clone();
        let provider = self.provider.clone();
        let ptx = self.provider_tx.clone();
        let tx = self.v060.external_tx.clone();

        std::thread::spawn(move || {
            let kugou_tracks = |id: &str| -> Result<Vec<RemoteTrack>, String> {
                let Some(p) = &provider else {
                    return Err("在线音乐服务未启用，无法读取酷狗歌单".to_string());
                };
                authed_call(p, &ptx, || p.playlist(id))
                    .map(|detail| detail.tracks)
                    .map_err(|err| err.to_string())
            };
            let parsed = match kind {
                ImportSourceKind::Url => {
                    if let Some(url) = crate::external::extract_source_url(&text) {
                        crate::external::fetch_url_source(
                            &url,
                            timeout,
                            proxy.as_deref(),
                            &kugou_tracks,
                        )
                    } else {
                        let items = crate::external::parse_plain_track_lines(&text);
                        if items.is_empty() {
                            Err("未识别到有效的分享链接或“歌名 - 歌手”文本行".to_string())
                        } else {
                            Ok(crate::external::ExternalSource {
                                platform: crate::external::ExternalPlatform::PlainText,
                                playlist_name: None,
                                items,
                                warnings: vec!["未检测到链接，已按纯文本解析".to_string()],
                            })
                        }
                    }
                }
                ImportSourceKind::Text => {
                    let items = crate::external::parse_plain_track_lines(&text);
                    if items.is_empty() {
                        Err("纯文本中没有可识别的曲目行（示例：歌名 - 歌手）".to_string())
                    } else {
                        Ok(crate::external::ExternalSource {
                            platform: crate::external::ExternalPlatform::PlainText,
                            playlist_name: None,
                            items,
                            warnings: Vec::new(),
                        })
                    }
                }
                ImportSourceKind::FilePath => {
                    let path = text.trim();
                    match std::fs::metadata(path)
                        .ok()
                        .filter(|m| m.is_file() && m.len() <= 8 * 1024 * 1024)
                    {
                        Some(_) => match std::fs::read_to_string(path) {
                            Ok(content) => {
                                let items = crate::external::parse_plain_track_lines(&content);
                                if items.is_empty() {
                                    Err("文件中未解析到“歌名 - 歌手”曲目行".to_string())
                                } else {
                                    Ok(crate::external::ExternalSource {
                                        platform: crate::external::ExternalPlatform::PlainText,
                                        playlist_name: std::path::Path::new(path)
                                            .file_stem()
                                            .map(|s| s.to_string_lossy().into_owned()),
                                        items,
                                        warnings: Vec::new(),
                                    })
                                }
                            }
                            Err(err) => Err(format!("读取文件失败：{err}")),
                        },
                        None => Err("文件不存在或超过 8 MiB 大小限制".to_string()),
                    }
                }
            };

            let source = match parsed {
                Ok(source) => source,
                Err(message) => {
                    let _ = tx.send(ExternalImportEvent::Failed { task_id, message });
                    return;
                }
            };
            if cancel.load(Ordering::Relaxed) {
                let _ = tx.send(ExternalImportEvent::Finished {
                    task_id,
                    cancelled: true,
                    items: Vec::new(),
                });
                return;
            }
            let _ = tx.send(ExternalImportEvent::SourceParsed {
                task_id,
                platform_label: source.platform.label(),
                playlist_name: source.playlist_name.clone(),
                total: source.items.len(),
                warnings: source.warnings.clone(),
            });

            let search = |query: &str| -> Result<Vec<RemoteTrack>, String> {
                let Some(p) = &provider else {
                    return Err("在线音乐服务未启用，无法进行酷狗匹配".to_string());
                };
                let req = SearchRequest {
                    query: query.to_string(),
                    page: 1,
                    page_size: 10,
                };
                authed_call(p, &ptx, || p.search(&req))
                    .map(|page| page.items)
                    .map_err(|err| err.to_string())
            };
            let items = crate::external::run_matching(&source, &search, &cancel, &|progress| {
                let preview = progress
                    .items
                    .iter()
                    .map(crate::view_map::import_preview_item)
                    .collect();
                let _ = tx.send(ExternalImportEvent::Progress {
                    task_id,
                    done: progress.done,
                    total: progress.total,
                    matched: progress.matched,
                    unmatched: progress.unmatched,
                    current_title: progress.current_title.clone(),
                    items: preview,
                });
            });
            let cancelled = cancel.load(Ordering::Relaxed);
            let _ = tx.send(ExternalImportEvent::Finished {
                task_id,
                cancelled,
                items,
            });
        });
    }

    fn drain_external_import_events(&mut self) {
        let events: Vec<ExternalImportEvent> =
            std::iter::from_fn(|| self.v060.external_rx.try_recv().ok()).collect();
        for event in events {
            match event {
                ExternalImportEvent::SourceParsed {
                    task_id,
                    platform_label,
                    playlist_name,
                    total,
                    warnings,
                } => {
                    if let Some(modal) = self.state.playlist_import.as_mut()
                        && is_active_import_task(Some(modal.task_id), task_id)
                    {
                        modal.total = total;
                        if let Some(name) = playlist_name
                            && (modal.playlist_name.trim().is_empty()
                                || modal.playlist_name == "外部歌单导入")
                        {
                            modal.playlist_name = name;
                        }
                        modal.message = Some(if warnings.is_empty() {
                            format!(
                                "解析到 {total} 首（来源：{platform_label}），开始匹配酷狗曲目…"
                            )
                        } else {
                            format!(
                                "解析到 {total} 首（{platform_label}：{}）；开始匹配…",
                                warnings.join("；")
                            )
                        });
                    }
                }
                ExternalImportEvent::Progress {
                    task_id,
                    done,
                    total,
                    matched,
                    unmatched,
                    current_title,
                    items,
                } => {
                    if let Some(modal) = self.state.playlist_import.as_mut()
                        && is_active_import_task(Some(modal.task_id), task_id)
                    {
                        modal.done = done;
                        modal.total = total;
                        modal.matched_count = matched;
                        modal.unmatched_count = unmatched;
                        modal.items = items;
                        modal.message = Some(format!("正在匹配：{current_title}"));
                        let visible = modal.visible_indices().len();
                        modal.selected = modal.selected.min(visible.saturating_sub(1));
                    }
                }
                ExternalImportEvent::Finished {
                    task_id,
                    cancelled,
                    items,
                } => {
                    if let Some(modal) = self.state.playlist_import.as_mut()
                        && is_active_import_task(Some(modal.task_id), task_id)
                    {
                        let matched_tracks: Vec<RemoteTrack> =
                            items.iter().filter_map(|it| it.matched.clone()).collect();
                        let preview: Vec<ImportPreviewItem> = items
                            .iter()
                            .map(crate::view_map::import_preview_item)
                            .collect();
                        let matched = matched_tracks.len();
                        let total = items.len();
                        let unmatched = total.saturating_sub(matched);
                        modal.items = preview;
                        modal.done = total;
                        modal.total = modal.total.max(total);
                        modal.matched_count = matched;
                        modal.unmatched_count = unmatched;
                        modal.stage = PlaylistImportStage::Preview;
                        modal.cancel_requested = false;
                        let visible = modal.visible_indices().len();
                        modal.selected = modal.selected.min(visible.saturating_sub(1));
                        modal.message = Some(if cancelled {
                            format!(
                                "已停止任务：已匹配 {matched} 首（共处理 {total} 首）。可确认写入已匹配部分或关闭"
                            )
                        } else {
                            format!(
                                "匹配完成：共 {total} 首，匹配 {matched} 首，未匹配 {unmatched} 首。可调整目标后确认写入"
                            )
                        });
                        self.v060.external_matches = Some((task_id, matched_tracks));
                        if self.v060.external_cancel.as_ref().map(|(id, _)| *id) == Some(task_id) {
                            self.v060.external_cancel = None;
                        }
                    }
                }
                ExternalImportEvent::Failed { task_id, message } => {
                    if let Some(modal) = self.state.playlist_import.as_mut()
                        && is_active_import_task(Some(modal.task_id), task_id)
                    {
                        modal.stage = PlaylistImportStage::Input;
                        modal.cancel_requested = false;
                        modal.message = Some(message.clone());
                        self.toast(message);
                    }
                    if self.v060.external_cancel.as_ref().map(|(id, _)| *id) == Some(task_id) {
                        self.v060.external_cancel = None;
                    }
                }
                ExternalImportEvent::Committed { task_id, result } => {
                    if let Some(modal) = self.state.playlist_import.as_mut()
                        && is_active_import_task(Some(modal.task_id), task_id)
                    {
                        match result {
                            Ok(report) => {
                                let summary = report.summary();
                                modal.stage = PlaylistImportStage::Done;
                                modal.message = Some(summary.clone());
                                self.v060.external_matches = None;
                                self.reload_playlists();
                                self.refresh();
                                self.toast(summary);
                            }
                            Err(err) => {
                                modal.stage = PlaylistImportStage::Preview;
                                modal.message = Some(format!("写入歌单失败：{err}"));
                                self.toast(format!("导入歌单失败：{err}"));
                            }
                        }
                    }
                }
            }
        }
    }

    fn confirm_external_import(
        &mut self,
        task_id: u64,
        target_existing_id: Option<i64>,
        playlist_name: String,
        conflict_policy: ImportConflictPolicy,
    ) {
        let tracks: Vec<RemoteTrack> = match self.v060.external_matches.as_ref() {
            Some((cached_id, tracks)) if *cached_id == task_id => tracks.clone(),
            _ => {
                self.toast("匹配结果已过期，请重新执行匹配");
                return;
            }
        };
        if tracks.is_empty() {
            self.toast("没有可写入歌单的已匹配曲目");
            if let Some(modal) = self.state.playlist_import.as_mut() {
                modal.stage = PlaylistImportStage::Preview;
            }
            return;
        }
        let existing: Vec<(i64, String)> = self
            .state
            .library
            .playlists
            .iter()
            .map(|p| (p.id, p.name.clone()))
            .collect();
        let target = crate::v060_pure::resolve_external_commit_target(
            target_existing_id,
            &playlist_name,
            conflict_policy,
            &existing,
        );
        if let Some(modal) = self.state.playlist_import.as_mut() {
            modal.stage = PlaylistImportStage::Committing;
            modal.message = Some("正在写入本地歌单…".to_string());
        }
        let lib = self.library.clone();
        let tx = self.v060.external_tx.clone();
        std::thread::spawn(move || {
            let result = lib
                .commit_external_playlist(target, tracks)
                .map_err(|err| err.to_string());
            let _ = tx.send(ExternalImportEvent::Committed { task_id, result });
        });
    }

    // -----------------------------------------------------------------------
    // Media sessions: SMTC + MPRIS (M6-05, M6-06)
    // -----------------------------------------------------------------------

    pub(super) fn sync_media_sessions(&mut self) {
        if let Some(s) = self.v060.smtc.take() {
            s.shutdown();
        }
        if let Some(m) = self.v060.mpris.take() {
            m.shutdown();
        }
        if self.config.integration.smtc {
            match SmtcSession::start(self.v060.media_tx.clone()) {
                Ok(s) => self.v060.smtc = s,
                Err(err) => tracing::warn!("SMTC unavailable: {err}"),
            }
        }
        if self.config.integration.mpris {
            match MprisSession::start(self.v060.media_tx.clone()) {
                Ok(m) => self.v060.mpris = m,
                Err(err) => tracing::warn!("MPRIS unavailable: {err}"),
            }
        }
        self.v060.last_media_snapshot = None;
        self.push_media_snapshot(true);
    }

    fn media_snapshot_now(&self) -> MediaSnapshot {
        let track = self.state.now.track.as_ref();
        crate::v060_pure::media_snapshot(
            track.map(|t| t.title.as_str()).unwrap_or(""),
            track.map(|t| t.artist.as_str()).unwrap_or(""),
            track.map(|t| t.album.as_str()).unwrap_or(""),
            self.state.now.duration_ms,
            self.state.now.position_ms,
            self.state.now.state,
            self.state.now.volume,
            self.state.now.muted,
            !self.buffering(),
            track.and_then(|t| t.cover.clone()),
            now_ms(),
        )
    }

    fn push_media_snapshot(&mut self, force: bool) {
        if self.v060.smtc.is_none() && self.v060.mpris.is_none() {
            return;
        }
        let snapshot = self.media_snapshot_now();
        let unchanged = self.v060.last_media_snapshot.as_ref().is_some_and(|prev| {
            prev.title == snapshot.title
                && prev.artist == snapshot.artist
                && prev.album == snapshot.album
                && prev.playback == snapshot.playback
                && prev.muted == snapshot.muted
                && prev.can_seek == snapshot.can_seek
                && (prev.volume - snapshot.volume).abs() < 0.005
                && prev.position_ms / 1_000 == snapshot.position_ms / 1_000
                && prev.cover_path == snapshot.cover_path
        });
        if !force && unchanged {
            return;
        }
        if let Some(s) = self.v060.smtc.as_ref() {
            s.update(&snapshot);
        }
        if let Some(m) = self.v060.mpris.as_ref() {
            m.update(&snapshot);
        }
        self.v060.last_media_snapshot = Some(snapshot);
    }

    fn drain_media_commands(&mut self) {
        let commands: Vec<MediaCommand> = self.v060.media_rx.try_iter().collect();
        for command in commands {
            if command == MediaCommand::Quit {
                self.quit = true;
                continue;
            }
            if command == MediaCommand::Raise {
                continue;
            }
            if let Some(player_command) = crate::v060_pure::media_command_to_player(command) {
                self.dispatch(Action::Player(player_command));
            }
        }
    }

    // -----------------------------------------------------------------------
    // DLNA / UPnP cast (M6-07)
    // -----------------------------------------------------------------------

    pub(super) fn on_cast_action(&mut self, action: CastAction) {
        match action {
            open @ (CastAction::OpenPicker | CastAction::RefreshDevices) => {
                if matches!(open, CastAction::OpenPicker) {
                    self.state.cast.picker_open = true;
                }
                self.start_cast_discovery();
            }
            CastAction::ClosePicker => {
                self.state.cast.picker_open = false;
            }
            CastAction::Connect(device_id) => self.connect_cast(&device_id),
            CastAction::Disconnect => self.disconnect_cast(true),
            CastAction::SetVolume(volume) => {
                let volume = volume.min(100);
                self.state.cast.volume = volume;
                if self.cast_session_active() {
                    self.run_cast_op_background(CastOp::Volume(volume), "调整音量");
                }
            }
        }
    }

    fn start_cast_discovery(&mut self) {
        if self.state.cast.scanning {
            return;
        }
        self.state.cast.scanning = true;
        self.state.cast.message = Some("正在搜索局域网投放设备…".to_string());
        let timeout_secs = self.config.cast.discover_timeout_secs.clamp(1, 15);
        let tx = self.v060.cast_tx.clone();
        std::thread::spawn(move || {
            let result = crate::cast::discover(Duration::from_secs(timeout_secs), 32);
            let _ = tx.send(CastAsyncEvent::Discovered(result));
        });
    }

    fn cast_session_active(&self) -> bool {
        matches!(
            self.state.cast.phase,
            CastUiPhase::Playing | CastUiPhase::Paused
        ) && self.v060.cast_device.is_some()
    }

    fn current_castable_media(&self) -> Result<(Track, PathBuf), String> {
        let track = self
            .state
            .now
            .track
            .clone()
            .ok_or_else(|| "当前没有正在播放的曲目可投放".to_string())?;
        let path = crate::v060_pure::castable_path_for_track(&track)?;
        Ok((track, path))
    }

    fn connect_cast(&mut self, device_id: &str) {
        let Some(device) = self
            .v060
            .cast_devices_full
            .iter()
            .find(|d| d.id == device_id)
            .cloned()
        else {
            self.toast("未找到该投放设备，请重新搜索");
            return;
        };
        let (track, path) = match self.current_castable_media() {
            Ok(pair) => pair,
            Err(msg) => {
                self.toast(msg.clone());
                self.state.cast.message = Some(msg);
                return;
            }
        };

        self.state.cast.phase = CastUiPhase::Connecting;
        self.state.cast.message = Some(format!("正在连接 {}…", device.name));
        let default_volume = self.config.cast.default_volume.min(100);
        let start_position_ms = self.state.now.position_ms;
        let preferred_ip = url::Url::parse(&device.location)
            .ok()
            .and_then(|u| u.host_str().and_then(|h| h.parse().ok()));
        let tx = self.v060.cast_tx.clone();

        std::thread::spawn(move || {
            let prepared =
                (|| -> Result<Box<(crate::cast::MediaRelay, String, String)>, String> {
                    let relay = crate::cast::MediaRelay::start()?;
                    let ext = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("mp3")
                        .to_string();
                    let token = relay.publish(path.clone(), &ext);
                    relay.retain_tokens(&[token.as_str()]);
                    let lan_ip = crate::cast::local_lan_ip(preferred_ip);
                    let uri = relay.url_for_token(lan_ip, &token);
                    let transport = crate::cast::UreqSoapTransport::new();
                    let didl = crate::cast::didl_metadata(
                        &track.id.0.to_string(),
                        &track.title,
                        &track.artist,
                        &track.album,
                        track.duration_ms,
                        None,
                        &uri,
                    );
                    crate::cast::set_av_transport_uri(
                        &transport,
                        &device.av_transport_url,
                        &uri,
                        &didl,
                    )?;
                    if let Some(rc_url) = device.rendering_control_url.as_deref() {
                        crate::cast::rc_set_volume(&transport, rc_url, default_volume)?;
                    }
                    crate::cast::av_play(&transport, &device.av_transport_url)?;
                    Ok(Box::new((relay, token, uri)))
                })();
            let _ = tx.send(CastAsyncEvent::ConnectFinished {
                device,
                volume: default_volume,
                start_position_ms,
                prepared,
            });
        });
    }

    fn drain_cast_events(&mut self) {
        let events: Vec<CastAsyncEvent> =
            std::iter::from_fn(|| self.v060.cast_rx.try_recv().ok()).collect();
        for event in events {
            match event {
                CastAsyncEvent::Discovered(result) => {
                    self.state.cast.scanning = false;
                    match result {
                        Ok(devices) => {
                            let views = devices
                                .iter()
                                .map(|d| mm_ui::state::CastDeviceView {
                                    id: d.id.clone(),
                                    name: d.name.clone(),
                                    model: d.model.clone(),
                                    location: d.location.clone(),
                                })
                                .collect::<Vec<_>>();
                            self.v060.cast_devices_full = devices;
                            self.state.cast.devices = views;
                            self.state.cast.selected = self
                                .state
                                .cast
                                .selected
                                .min(self.state.cast.devices.len().saturating_sub(1));
                            self.state.cast.message = if self.state.cast.devices.is_empty() {
                                Some("未发现支持 AVTransport 的局域网投放设备（请确认同一局域网与防火墙）".to_string())
                            } else {
                                None
                            };
                        }
                        Err(err) => {
                            self.state.cast.message = Some(err);
                        }
                    }
                }
                CastAsyncEvent::ConnectFinished {
                    device,
                    volume,
                    start_position_ms,
                    prepared,
                } => match prepared {
                    Ok(boxed) => {
                        let (relay, token, _uri) = *boxed;
                        self.v060.cast_tokens = vec![token];
                        self.v060.cast_relay = Some(relay);
                        self.v060.cast_device = Some(device.clone());
                        self.player.seek(Duration::from_millis(start_position_ms));
                        if self.config.cast.mute_local {
                            self.v060.cast_prev_muted = Some(self.state.now.muted);
                            self.player.set_muted(true);
                        }
                        self.state.cast.phase = CastUiPhase::Playing;
                        self.state.cast.picker_open = false;
                        self.state.cast.scanning = false;
                        self.state.cast.device_id = Some(device.id.clone());
                        self.state.cast.device_name = Some(device.name.clone());
                        self.state.cast.volume = volume;
                        self.state.cast.message = Some(format!("正在投放到 {}", device.name));
                        self.v060.last_cast_track_key =
                            self.state.now.track.as_ref().map(cast_track_key);
                        if self.config.cast.remember_device {
                            self.config.cast.last_device_id = Some(device.id);
                            self.config.cast.last_device_name = Some(device.name.clone());
                            self.save_config();
                        }
                        self.toast(format!("已开始投放：{}", device.name));
                    }
                    Err(err) => {
                        self.state.cast.phase = CastUiPhase::Error;
                        self.state.cast.message = Some(err.clone());
                        self.toast(format!("投放连接失败：{err}"));
                    }
                },
                CastAsyncEvent::ControlFinished { op, result } => {
                    if let Err(err) = result {
                        self.state.cast.message = Some(format!("{op}失败：{err}"));
                        self.toast(format!("投放{op}失败：{err}"));
                    }
                }
            }
        }
    }

    fn run_cast_op_background(&self, op: CastOp, label: &'static str) {
        let Some(device) = self.v060.cast_device.clone() else {
            return;
        };
        let tx = self.v060.cast_tx.clone();
        std::thread::spawn(move || {
            let transport = crate::cast::UreqSoapTransport::new();
            let result = match op {
                CastOp::Play => crate::cast::av_play(&transport, &device.av_transport_url),
                CastOp::Pause => crate::cast::av_pause(&transport, &device.av_transport_url),
                CastOp::Stop => crate::cast::av_stop(&transport, &device.av_transport_url),
                CastOp::Seek(ms) => crate::cast::av_seek(&transport, &device.av_transport_url, ms),
                CastOp::Volume(v) => match device.rendering_control_url.as_deref() {
                    Some(url) => crate::cast::rc_set_volume(&transport, url, v),
                    None => Ok(()),
                },
            };
            let _ = tx.send(CastAsyncEvent::ControlFinished { op: label, result });
        });
    }

    fn disconnect_cast(&mut self, user_initiated: bool) {
        if let Some(device) = self.v060.cast_device.take() {
            std::thread::spawn(move || {
                let transport = crate::cast::UreqSoapTransport::new();
                let _ = crate::cast::av_stop(&transport, &device.av_transport_url);
            });
        }
        if let Some(prev) = self.v060.cast_prev_muted.take() {
            self.player.set_muted(prev);
        }
        self.v060.cast_relay = None;
        self.v060.cast_tokens.clear();
        self.v060.last_cast_track_key = None;
        self.state.cast.phase = CastUiPhase::Disconnected;
        self.state.cast.device_id = None;
        self.state.cast.device_name = None;
        self.state.cast.scanning = false;
        self.state.cast.message = if user_initiated {
            Some("已断开投放，本机音频已恢复".to_string())
        } else {
            None
        };
        if user_initiated {
            self.toast("已断开投放，本机输出已恢复");
        }
    }

    pub(super) fn route_cast_player_command(&mut self, command: &PlayerCommand) -> bool {
        if !self.cast_session_active() {
            return false;
        }
        match command {
            PlayerCommand::Play => {
                self.run_cast_op_background(CastOp::Play, "播放");
                self.state.cast.phase = CastUiPhase::Playing;
                self.player.play();
                true
            }
            PlayerCommand::Pause => {
                self.run_cast_op_background(CastOp::Pause, "暂停");
                self.state.cast.phase = CastUiPhase::Paused;
                self.player.pause();
                true
            }
            PlayerCommand::Toggle => {
                if self.state.cast.phase == CastUiPhase::Playing {
                    self.run_cast_op_background(CastOp::Pause, "暂停");
                    self.state.cast.phase = CastUiPhase::Paused;
                    self.player.pause();
                } else {
                    self.run_cast_op_background(CastOp::Play, "播放");
                    self.state.cast.phase = CastUiPhase::Playing;
                    self.player.play();
                }
                true
            }
            PlayerCommand::Stop => {
                self.run_cast_op_background(CastOp::Stop, "停止");
                self.state.cast.phase = CastUiPhase::Paused;
                self.state.cast.message = Some("投放已停止（仍保持设备连接）".to_string());
                self.player.pause();
                true
            }
            PlayerCommand::Seek(duration) => {
                if self.buffering() {
                    self.toast("流式缓冲中，暂不能拖动进度");
                    return true;
                }
                let ms = duration.as_millis().min(u64::MAX as u128) as u64;
                self.run_cast_op_background(CastOp::Seek(ms), "跳转");
                self.player.seek(*duration);
                true
            }
            PlayerCommand::SeekBy(delta) => {
                if self.buffering() {
                    self.toast("流式缓冲中，暂不能拖动进度");
                    return true;
                }
                let target = (self.state.now.position_ms as i64 + *delta).max(0) as u64;
                let duration = if self.state.now.duration_ms > 0 {
                    target.min(self.state.now.duration_ms)
                } else {
                    target
                };
                self.run_cast_op_background(CastOp::Seek(duration), "跳转");
                self.player.seek(Duration::from_millis(duration));
                true
            }
            PlayerCommand::SetVolume(value) => {
                let vol = (*value * 100.0).round().clamp(0.0, 100.0) as u8;
                self.state.cast.volume = vol;
                self.run_cast_op_background(CastOp::Volume(vol), "音量");
                self.toast(format!("投放音量：{vol}%"));
                true
            }
            _ => false,
        }
    }

    fn tick_cast_follow(&mut self) {
        if !self.cast_session_active() {
            return;
        }
        let Some(track) = self.state.now.track.clone() else {
            return;
        };
        let key = cast_track_key(&track);
        if self.v060.last_cast_track_key.as_deref() == Some(key.as_str()) {
            return;
        }
        let Ok(path) = crate::v060_pure::castable_path_for_track(&track) else {
            self.state.cast.message = Some("新曲目尚未完成缓存，待缓存完成后继续投放…".to_string());
            return;
        };
        // Publish new URI and keep the previous token alive alongside it so
        // the renderer can finish reading the outgoing track if needed; only
        // current + previous (bounded <= 2) tokens stay exposed.
        let Some(relay) = self.v060.cast_relay.as_ref() else {
            return;
        };
        let preferred_ip = self
            .v060
            .cast_device
            .as_ref()
            .and_then(|d| url::Url::parse(&d.location).ok())
            .and_then(|u| u.host_str().and_then(|h| h.parse().ok()));
        let lan_ip = crate::cast::local_lan_ip(preferred_ip);
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("mp3")
            .to_string();
        let token = relay.publish(path, &ext);
        let uri = relay.url_for_token(lan_ip, &token);
        self.v060.cast_tokens.push(token);
        if self.v060.cast_tokens.len() > 2 {
            let drop_count = self.v060.cast_tokens.len() - 2;
            self.v060.cast_tokens.drain(..drop_count);
        }
        let token_refs: Vec<&str> = self.v060.cast_tokens.iter().map(String::as_str).collect();
        relay.retain_tokens(&token_refs);
        self.v060.last_cast_track_key = Some(key);
        let volume = self.state.cast.volume;
        let device = self.v060.cast_device.clone();
        if let Some(device) = device {
            let tx = self.v060.cast_tx.clone();
            std::thread::spawn(move || {
                let transport = crate::cast::UreqSoapTransport::new();
                let didl = crate::cast::didl_metadata(
                    &track.id.0.to_string(),
                    &track.title,
                    &track.artist,
                    &track.album,
                    track.duration_ms,
                    None,
                    &uri,
                );
                let result = crate::cast::set_av_transport_uri(
                    &transport,
                    &device.av_transport_url,
                    &uri,
                    &didl,
                )
                .and_then(|()| crate::cast::av_play(&transport, &device.av_transport_url));
                if result.is_ok()
                    && let Some(rc_url) = device.rendering_control_url.as_deref()
                {
                    let _ = crate::cast::rc_set_volume(&transport, rc_url, volume);
                }
                let _ = tx.send(CastAsyncEvent::ControlFinished {
                    op: "切换投放曲目",
                    result,
                });
            });
        }
    }

    pub(super) fn handle_v060_setting(&mut self, key: SettingsKey, value: &str) {
        match key {
            SettingsKey::SmtcEnabled => {
                self.config.integration.smtc = truthy(value);
                self.sync_media_sessions();
            }
            SettingsKey::MprisEnabled => {
                self.config.integration.mpris = truthy(value);
                self.sync_media_sessions();
            }
            SettingsKey::UpdateCheckOnStart => {
                self.config.integration.update_check_on_start = truthy(value);
            }
            SettingsKey::CastMuteLocal => {
                self.config.cast.mute_local = truthy(value);
            }
            SettingsKey::CastRememberDevice => {
                self.config.cast.remember_device = truthy(value);
            }
            SettingsKey::CastDefaultVolume => {
                self.config.cast.default_volume =
                    num_u32(value, self.config.cast.default_volume as u32).min(100) as u8;
                if self.cast_session_active() {
                    let v = self.config.cast.default_volume;
                    self.state.cast.volume = v;
                    self.run_cast_op_background(CastOp::Volume(v), "音量");
                }
            }
            SettingsKey::CastDiscoverTimeout => {
                self.config.cast.discover_timeout_secs = u64::from(
                    num_u32(value, self.config.cast.discover_timeout_secs as u32).clamp(1, 15),
                );
            }
            _ => {}
        }
    }

    // -----------------------------------------------------------------------
    // Update check (M6-08)
    // -----------------------------------------------------------------------

    pub(super) fn start_update_check(&mut self, startup: bool) {
        let proxy = self.config.provider.proxy.clone();
        let timeout = self.config.provider.timeout_secs;
        let tx = self.v060.update_tx.clone();
        if !startup {
            self.toast("正在检查更新…");
        }
        std::thread::spawn(move || {
            let result =
                crate::update::check_latest(env!("CARGO_PKG_VERSION"), proxy.as_deref(), timeout);
            let _ = tx.send(UpdateAsyncResult { startup, result });
        });
    }

    fn drain_update_events(&mut self) {
        let results: Vec<UpdateAsyncResult> =
            std::iter::from_fn(|| self.v060.update_rx.try_recv().ok()).collect();
        for item in results {
            match (item.startup, item.result) {
                (true, Ok(crate::update::UpdateStatus::UpdateAvailable(info))) => {
                    self.toast(format!(
                        "发现新版本 v{}，可在 设置 → 关于 → 检查更新 查看",
                        info.version
                    ));
                }
                (true, Ok(crate::update::UpdateStatus::UpToDate { .. })) => {}
                (true, Err(err)) => {
                    tracing::info!("startup update check skipped/failed: {err}");
                }
                (false, Ok(status)) => {
                    let msg = crate::update::format_update_message(&status);
                    if let crate::update::UpdateStatus::UpdateAvailable(info) = &status {
                        self.copy_text(&info.html_url);
                        self.state.open_dialog(DialogState::info(
                            format!("发现新版本 v{}", info.version),
                            format!("{msg}\n\n发布页链接已复制到剪贴板（若终端不支持 OSC52 则已写入回退文件）。"),
                        ));
                    } else {
                        self.state.open_dialog(DialogState::info("检查更新", msg));
                    }
                }
                (false, Err(err)) => {
                    self.state.open_dialog(DialogState::info(
                        "检查更新失败",
                        format!("{err}\n\n网络或 GitHub 访问异常不影响本地播放，可稍后重试。"),
                    ));
                }
            }
        }
    }
}
