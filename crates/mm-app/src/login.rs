//! Concept-version (Kugou lite) account flows, executed off the UI thread.
//!
//! Every request here is blocking HTTP, so each one runs in its own thread and
//! reports back through a channel that the event loop drains. Nothing in this
//! module touches the terminal, the player or the database.
//!
//! Two independent generations guard async replies (M6-02):
//! - `qr_seq`: bumping cancels/replaces the active QR flow (Kugou, QQ or WeChat).
//! - `session_seq` (account epoch): bumping on account switch / logout / token
//!   import invalidates ALL in-flight non-QR replies (`LoggedIn`, `Refreshed`,
//!   `Profile`, `CodeSent`, `Failed`) so account A's late answer can never log
//!   the UI back into A or overwrite account B's profile.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use mm_core::{AuthMaterial, DeviceIdentity, ProviderAccount, ProviderSettings};
use mm_provider::auth::{LoginClient, OpenplatQrStatus, QrStatus, QrTicket, ThirdPartyQrTicket};

/// One completed (or failed) login step.
#[derive(Debug)]
pub enum LoginEvent {
    /// A fresh Kugou QR code is ready to be drawn (tagged with flow generation).
    Qr { flow: u64, ticket: Box<QrTicket> },
    /// The Kugou QR code changed state (waiting, scanned, expired).
    QrState { flow: u64, status: QrStatus },
    /// The QR flow failed; stale generations are ignored by the app.
    QrFailed { flow: u64, message: String },
    /// A fresh QQ / WeChat QR ticket is ready (`url` and/or decoded `matrix`).
    OpenplatQr {
        flow: u64,
        epoch: u64,
        ticket: Box<ThirdPartyQrTicket>,
    },
    /// QQ / WeChat QR polling state update.
    OpenplatQrState {
        flow: u64,
        epoch: u64,
        status: OpenplatQrStatus,
    },
    /// The SMS code request was accepted.
    CodeSent { epoch: u64 },
    /// A full session was obtained (Kugou QR, QQ/WX openplat, SMS or token import).
    LoggedIn { epoch: u64, auth: Box<AuthMaterial> },
    /// The stored session was refreshed.
    Refreshed { epoch: u64, auth: Box<AuthMaterial> },
    /// The profile of the signed-in user.
    Profile {
        epoch: u64,
        profile: Box<ProviderAccount>,
    },
    /// A step failed; the string is ready to show in the account screen.
    Failed { epoch: u64, message: String },
}

/// Spawns login work and forwards the results.
pub struct LoginService {
    cfg: ProviderSettings,
    device: DeviceIdentity,
    tx: Sender<LoginEvent>,
    rx: Receiver<LoginEvent>,
    /// Generation of the newest QR flow (0 before the first one).
    qr_seq: Arc<AtomicU64>,
    /// Account epoch; bumped on account switch / logout / explicit invalidate.
    session_seq: Arc<AtomicU64>,
}

impl LoginService {
    /// Build a service for this provider configuration and device identity.
    pub fn new(cfg: ProviderSettings, device: DeviceIdentity) -> Self {
        let (tx, rx) = unbounded();
        Self {
            cfg,
            device,
            tx,
            rx,
            qr_seq: Arc::new(AtomicU64::new(0)),
            session_seq: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Generation of the QR flow the app is currently showing.
    pub fn qr_generation(&self) -> u64 {
        self.qr_seq.load(Ordering::SeqCst)
    }

    /// Current account epoch.
    pub fn session_generation(&self) -> u64 {
        self.session_seq.load(Ordering::SeqCst)
    }

    /// Whether `epoch` still names the active account session.
    pub fn is_current_epoch(&self, epoch: u64) -> bool {
        self.session_generation() == epoch
    }

    /// Invalidate all in-flight account-bound work (switch/logout).
    pub fn invalidate_session(&mut self) {
        let _ = self.session_seq.fetch_add(1, Ordering::SeqCst);
        self.cancel_qr();
    }

    /// Abandon the active QR flow (logout, cancel or leaving the login screen):
    /// the polling thread stops at its next step and its late events are stale.
    pub fn cancel_qr(&mut self) {
        let _ = self.qr_seq.fetch_add(1, Ordering::SeqCst);
    }

    /// The receiving end drained by the event loop.
    pub fn receiver(&self) -> &Receiver<LoginEvent> {
        &self.rx
    }

    /// Follow a provider configuration change (proxy, timeout, cookie), so the
    /// next login request uses the new HTTP settings without a restart.
    pub fn set_config(&mut self, cfg: ProviderSettings) {
        self.cfg = cfg;
    }

    fn client(&self) -> LoginClient {
        LoginClient::new(&self.cfg, self.device.clone())
    }

    /// Fetch a Kugou QR code and poll it until confirmed, expired or cancelled.
    pub fn start_qr(&mut self) {
        let client = self.client();
        let tx = self.tx.clone();
        let generation = self.qr_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let epoch = self.session_generation();
        let seq = Arc::clone(&self.qr_seq);
        thread::spawn(move || {
            let active = || seq.load(Ordering::SeqCst) == generation;
            let ticket = match client.qr_ticket() {
                Ok(ticket) => ticket,
                Err(err) => {
                    if active() {
                        let _ = tx.send(LoginEvent::QrFailed {
                            flow: generation,
                            message: format!("获取二维码失败：{err}"),
                        });
                    }
                    return;
                }
            };
            if !active() {
                return;
            }
            let key = ticket.key.clone();
            let expires_in = ticket.expires_in_secs.max(1);
            let _ = tx.send(LoginEvent::Qr {
                flow: generation,
                ticket: Box::new(ticket),
            });
            let mut failures = 0u32;
            let deadline = Instant::now() + Duration::from_secs(expires_in);
            loop {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let step =
                    Duration::from_millis(1_500).min(deadline.saturating_duration_since(now));
                thread::sleep(step);
                if !active() {
                    return;
                }
                match client.qr_status(&key) {
                    Ok(QrStatus::Waiting) => {
                        failures = 0;
                        if active() {
                            let _ = tx.send(LoginEvent::QrState {
                                flow: generation,
                                status: QrStatus::Waiting,
                            });
                        }
                    }
                    Ok(QrStatus::Scanned) => {
                        failures = 0;
                        if active() {
                            let _ = tx.send(LoginEvent::QrState {
                                flow: generation,
                                status: QrStatus::Scanned,
                            });
                        }
                    }
                    Ok(QrStatus::Confirmed(auth)) => {
                        if active() {
                            let _ = tx.send(LoginEvent::LoggedIn { epoch, auth });
                        }
                        return;
                    }
                    Ok(QrStatus::Expired) => {
                        if active() {
                            let _ = tx.send(LoginEvent::QrState {
                                flow: generation,
                                status: QrStatus::Expired,
                            });
                        }
                        return;
                    }
                    Err(err) => {
                        failures += 1;
                        if failures >= 5 {
                            if active() {
                                let _ = tx.send(LoginEvent::QrFailed {
                                    flow: generation,
                                    message: format!("二维码状态查询失败：{err}"),
                                });
                            }
                            return;
                        }
                    }
                }
            }
            if active() {
                let _ = tx.send(LoginEvent::QrState {
                    flow: generation,
                    status: QrStatus::Expired,
                });
            }
        });
    }

    /// Fetch a QQ QR code (decoded PNG module matrix in ticket) and poll it.
    pub fn start_qq_qr(&mut self) {
        let client = self.client();
        let tx = self.tx.clone();
        let generation = self.qr_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let epoch = self.session_generation();
        let seq = Arc::clone(&self.qr_seq);
        thread::spawn(move || {
            let active = || seq.load(Ordering::SeqCst) == generation;
            let mut session = match client.qq_qr_create() {
                Ok(session) => session,
                Err(err) => {
                    if active() {
                        let _ = tx.send(LoginEvent::QrFailed {
                            flow: generation,
                            message: format!("获取 QQ 二维码失败（可尝试 token 导入兜底）：{err}"),
                        });
                    }
                    return;
                }
            };
            if !active() {
                return;
            }
            let ticket = session.ticket();
            let expires_in = ticket.expires_in_secs.max(1);
            let _ = tx.send(LoginEvent::OpenplatQr {
                flow: generation,
                epoch,
                ticket: Box::new(ticket),
            });
            let deadline = Instant::now() + Duration::from_secs(expires_in);
            let mut failures = 0u32;
            while Instant::now() < deadline && active() {
                match client.qq_qr_check(&mut session) {
                    Ok(OpenplatQrStatus::Waiting) => {
                        failures = 0;
                        if active() {
                            let _ = tx.send(LoginEvent::OpenplatQrState {
                                flow: generation,
                                epoch,
                                status: OpenplatQrStatus::Waiting,
                            });
                        }
                    }
                    Ok(OpenplatQrStatus::Scanned) => {
                        failures = 0;
                        if active() {
                            let _ = tx.send(LoginEvent::OpenplatQrState {
                                flow: generation,
                                epoch,
                                status: OpenplatQrStatus::Scanned,
                            });
                        }
                    }
                    Ok(OpenplatQrStatus::Cancelled) => {
                        if active() {
                            let _ = tx.send(LoginEvent::OpenplatQrState {
                                flow: generation,
                                epoch,
                                status: OpenplatQrStatus::Cancelled,
                            });
                        }
                        return;
                    }
                    Ok(OpenplatQrStatus::Expired) => {
                        if active() {
                            let _ = tx.send(LoginEvent::OpenplatQrState {
                                flow: generation,
                                epoch,
                                status: OpenplatQrStatus::Expired,
                            });
                        }
                        return;
                    }
                    Ok(OpenplatQrStatus::Confirmed(auth)) => {
                        if active() {
                            let _ = tx.send(LoginEvent::LoggedIn { epoch, auth });
                        }
                        return;
                    }
                    Err(err) => {
                        failures += 1;
                        if failures >= 5 {
                            if active() {
                                let _ = tx.send(LoginEvent::QrFailed {
                                    flow: generation,
                                    message: format!("QQ 二维码状态查询失败：{err}"),
                                });
                            }
                            return;
                        }
                    }
                }
                sleep_interruptible(Duration::from_millis(1_800), &active);
            }
            if active() {
                let _ = tx.send(LoginEvent::OpenplatQrState {
                    flow: generation,
                    epoch,
                    status: OpenplatQrStatus::Expired,
                });
            }
        });
    }

    /// Fetch a WeChat QR code (URL in ticket) and long-poll its status.
    pub fn start_wx_qr(&mut self) {
        let client = self.client();
        let tx = self.tx.clone();
        let generation = self.qr_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let epoch = self.session_generation();
        let seq = Arc::clone(&self.qr_seq);
        thread::spawn(move || {
            let active = || seq.load(Ordering::SeqCst) == generation;
            let session = match client.wx_qr_create() {
                Ok(session) => session,
                Err(err) => {
                    if active() {
                        let _ = tx.send(LoginEvent::QrFailed {
                            flow: generation,
                            message: format!("获取微信二维码失败（可尝试 token 导入兜底）：{err}"),
                        });
                    }
                    return;
                }
            };
            if !active() {
                return;
            }
            let ticket = session.ticket();
            let expires_in = ticket.expires_in_secs.max(1);
            let _ = tx.send(LoginEvent::OpenplatQr {
                flow: generation,
                epoch,
                ticket: Box::new(ticket),
            });
            let deadline = Instant::now() + Duration::from_secs(expires_in);
            let mut failures = 0u32;
            while Instant::now() < deadline && active() {
                match client.wx_qr_check(&session) {
                    Ok(OpenplatQrStatus::Waiting) => {
                        failures = 0;
                        if active() {
                            let _ = tx.send(LoginEvent::OpenplatQrState {
                                flow: generation,
                                epoch,
                                status: OpenplatQrStatus::Waiting,
                            });
                        }
                        sleep_interruptible(Duration::from_millis(250), &active);
                    }
                    Ok(OpenplatQrStatus::Scanned) => {
                        failures = 0;
                        if active() {
                            let _ = tx.send(LoginEvent::OpenplatQrState {
                                flow: generation,
                                epoch,
                                status: OpenplatQrStatus::Scanned,
                            });
                        }
                    }
                    Ok(OpenplatQrStatus::Cancelled) => {
                        if active() {
                            let _ = tx.send(LoginEvent::OpenplatQrState {
                                flow: generation,
                                epoch,
                                status: OpenplatQrStatus::Cancelled,
                            });
                        }
                        return;
                    }
                    Ok(OpenplatQrStatus::Expired) => {
                        if active() {
                            let _ = tx.send(LoginEvent::OpenplatQrState {
                                flow: generation,
                                epoch,
                                status: OpenplatQrStatus::Expired,
                            });
                        }
                        return;
                    }
                    Ok(OpenplatQrStatus::Confirmed(auth)) => {
                        if active() {
                            let _ = tx.send(LoginEvent::LoggedIn { epoch, auth });
                        }
                        return;
                    }
                    Err(err) => {
                        failures += 1;
                        if failures >= 6 {
                            if active() {
                                let _ = tx.send(LoginEvent::QrFailed {
                                    flow: generation,
                                    message: format!("微信二维码状态查询失败：{err}"),
                                });
                            }
                            return;
                        }
                        sleep_interruptible(Duration::from_millis(1_000), &active);
                    }
                }
            }
            if active() {
                let _ = tx.send(LoginEvent::OpenplatQrState {
                    flow: generation,
                    epoch,
                    status: OpenplatQrStatus::Expired,
                });
            }
        });
    }

    /// Ask the server to send an SMS code to this mobile number.
    pub fn send_code(&self, mobile: String) {
        let client = self.client();
        let tx = self.tx.clone();
        let epoch = self.session_generation();
        thread::spawn(move || match client.send_code(&mobile) {
            Ok(()) => {
                let _ = tx.send(LoginEvent::CodeSent { epoch });
            }
            Err(err) => {
                let _ = tx.send(LoginEvent::Failed {
                    epoch,
                    message: format!("发送验证码失败：{err}"),
                });
            }
        });
    }

    /// Exchange a mobile number and SMS code for a session.
    pub fn submit_code(&self, mobile: String, code: String, userid: Option<u64>) {
        let client = self.client();
        let tx = self.tx.clone();
        let epoch = self.session_generation();
        thread::spawn(move || match client.login_code(&mobile, &code, userid) {
            Ok(auth) => {
                let _ = tx.send(LoginEvent::LoggedIn {
                    epoch,
                    auth: Box::new(auth),
                });
            }
            Err(err) => {
                let _ = tx.send(LoginEvent::Failed {
                    epoch,
                    message: format!("登录失败：{err}"),
                });
            }
        });
    }

    /// Verify and adopt an imported token/userid JSON or Cookie (M6-01 fallback).
    /// Starts a fresh account epoch so any previous account's pending replies
    /// are invalidated as soon as the user initiates the import.
    pub fn import_token(&mut self, input: String) {
        let epoch = self.session_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let client = self.client();
        let tx = self.tx.clone();
        thread::spawn(move || match client.import_token(&input) {
            Ok(auth) => {
                let _ = tx.send(LoginEvent::LoggedIn {
                    epoch,
                    auth: Box::new(auth),
                });
            }
            Err(err) => {
                let _ = tx.send(LoginEvent::Failed {
                    epoch,
                    message: format!("导入 token 校验失败：{err}"),
                });
            }
        });
    }

    /// Refresh the stored token.
    pub fn refresh(&self, auth: AuthMaterial) {
        let client = self.client();
        let tx = self.tx.clone();
        let epoch = self.session_generation();
        thread::spawn(move || match client.refresh(&auth) {
            Ok(fresh) => {
                let _ = tx.send(LoginEvent::Refreshed {
                    epoch,
                    auth: Box::new(fresh),
                });
            }
            Err(err) => {
                let _ = tx.send(LoginEvent::Failed {
                    epoch,
                    message: format!("刷新登录状态失败：{err}"),
                });
            }
        });
    }

    /// Load the profile of the signed-in user.
    pub fn profile(&self, auth: AuthMaterial) {
        let client = self.client();
        let tx = self.tx.clone();
        let epoch = self.session_generation();
        thread::spawn(move || match client.profile(&auth) {
            Ok(profile) => {
                let _ = tx.send(LoginEvent::Profile {
                    epoch,
                    profile: Box::new(profile),
                });
            }
            Err(err) => {
                let _ = tx.send(LoginEvent::Failed {
                    epoch,
                    message: format!("读取账号信息失败：{err}"),
                });
            }
        });
    }
}

fn sleep_interruptible(step: Duration, active: &dyn Fn() -> bool) {
    let mut left = step;
    let slice = Duration::from_millis(100);
    while left > Duration::ZERO {
        if !active() {
            return;
        }
        let nap = left.min(slice);
        thread::sleep(nap);
        left = left.saturating_sub(nap);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_epoch_advances_and_invalidates_stale_replies() {
        let cfg = ProviderSettings::default();
        let device = DeviceIdentity::generate();
        let mut login = LoginService::new(cfg, device);
        let e0 = login.session_generation();
        assert!(login.is_current_epoch(e0));
        login.invalidate_session();
        let e1 = login.session_generation();
        assert!(e1 > e0);
        assert!(!login.is_current_epoch(e0));
        assert!(login.is_current_epoch(e1));
        assert_eq!(login.qr_generation(), 1);
    }
}
