//! Concept-version (Kugou lite) account flows, executed off the UI thread.
//!
//! Every request here is blocking HTTP, so each one runs in its own thread and
//! reports back through a channel that the event loop drains. Nothing in this
//! module touches the terminal, the player or the database.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use mm_core::{AuthMaterial, DeviceIdentity, ProviderAccount, ProviderSettings};
use mm_provider::auth::{LoginClient, QrStatus, QrTicket};

/// One completed (or failed) login step.
#[derive(Debug)]
pub enum LoginEvent {
    /// A fresh QR code is ready to be drawn (tagged with its flow generation).
    Qr { flow: u64, ticket: Box<QrTicket> },
    /// The QR code changed state (waiting, scanned, expired).
    QrState { flow: u64, status: QrStatus },
    /// The QR flow failed; stale generations are ignored by the app.
    QrFailed { flow: u64, message: String },
    /// The SMS code request was accepted.
    CodeSent,
    /// A full session was obtained (QR or SMS).
    LoggedIn(Box<AuthMaterial>),
    /// The stored session was refreshed.
    Refreshed(Box<AuthMaterial>),
    /// The profile of the signed-in user.
    Profile(Box<ProviderAccount>),
    /// A step failed; the string is ready to show in the account screen.
    Failed(String),
}

/// Spawns login work and forwards the results.
pub struct LoginService {
    cfg: ProviderSettings,
    device: DeviceIdentity,
    tx: Sender<LoginEvent>,
    rx: Receiver<LoginEvent>,
    /// Generation of the newest QR flow (0 before the first one). Polling
    /// threads check it before every event, so a refreshed QR or a logout
    /// silences the previous flow instead of leaking threads and stale states.
    qr_seq: Arc<AtomicU64>,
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
        }
    }

    /// Generation of the QR flow the app is currently showing.
    pub fn qr_generation(&self) -> u64 {
        self.qr_seq.load(Ordering::SeqCst)
    }

    /// Abandon the active QR flow (logout or leaving the login screen): the
    /// polling thread stops at its next step and its late events are stale.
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

    /// Fetch a QR code and poll it until it is confirmed, expires or fails.
    ///
    /// Every call starts a new generation; the previous polling thread sees
    /// that its generation is no longer current and exits, so a refresh (or a
    /// logout) cannot be clobbered by an older ticket's late answer.
    pub fn start_qr(&mut self) {
        let client = self.client();
        let tx = self.tx.clone();
        let generation = self.qr_seq.fetch_add(1, Ordering::SeqCst) + 1;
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
            // Poll until the ticket's own TTL instead of a fixed 120 x 1.5 s:
            // a 60 s ticket was polled three times too long and a 300 s ticket
            // was marked expired at 180 s while the server still accepted it.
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
                            let _ = tx.send(LoginEvent::LoggedIn(auth));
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

    /// Ask the server to send an SMS code to this mobile number.
    pub fn send_code(&self, mobile: String) {
        let client = self.client();
        let tx = self.tx.clone();
        thread::spawn(move || match client.send_code(&mobile) {
            Ok(()) => {
                let _ = tx.send(LoginEvent::CodeSent);
            }
            Err(err) => {
                let _ = tx.send(LoginEvent::Failed(format!("发送验证码失败：{err}")));
            }
        });
    }

    /// Exchange a mobile number and SMS code for a session.
    pub fn submit_code(&self, mobile: String, code: String, userid: Option<u64>) {
        let client = self.client();
        let tx = self.tx.clone();
        thread::spawn(move || match client.login_code(&mobile, &code, userid) {
            Ok(auth) => {
                let _ = tx.send(LoginEvent::LoggedIn(Box::new(auth)));
            }
            Err(err) => {
                let _ = tx.send(LoginEvent::Failed(format!("登录失败：{err}")));
            }
        });
    }

    /// Refresh the stored token.
    pub fn refresh(&self, auth: AuthMaterial) {
        let client = self.client();
        let tx = self.tx.clone();
        thread::spawn(move || match client.refresh(&auth) {
            Ok(fresh) => {
                let _ = tx.send(LoginEvent::Refreshed(Box::new(fresh)));
            }
            Err(err) => {
                let _ = tx.send(LoginEvent::Failed(format!("刷新登录状态失败：{err}")));
            }
        });
    }

    /// Load the profile of the signed-in user.
    pub fn profile(&self, auth: AuthMaterial) {
        let client = self.client();
        let tx = self.tx.clone();
        thread::spawn(move || match client.profile(&auth) {
            Ok(profile) => {
                let _ = tx.send(LoginEvent::Profile(Box::new(profile)));
            }
            Err(err) => {
                let _ = tx.send(LoginEvent::Failed(format!("读取账号信息失败：{err}")));
            }
        });
    }
}
