//! Concept-version (Kugou lite) account flows, executed off the UI thread.
//!
//! Every request here is blocking HTTP, so each one runs in its own thread and
//! reports back through a channel that the event loop drains. Nothing in this
//! module touches the terminal, the player or the database.

use std::thread;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, unbounded};
use mm_core::{AuthMaterial, DeviceIdentity, ProviderAccount, ProviderSettings};
use mm_provider::auth::{LoginClient, QrStatus, QrTicket};

/// One completed (or failed) login step.
#[derive(Debug)]
pub enum LoginEvent {
    /// A fresh QR code is ready to be drawn.
    Qr(Box<QrTicket>),
    /// The QR code changed state (waiting, scanned, expired).
    QrState(QrStatus),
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
        }
    }

    /// The receiving end drained by the event loop.
    pub fn receiver(&self) -> &Receiver<LoginEvent> {
        &self.rx
    }

    fn client(&self) -> LoginClient {
        LoginClient::new(&self.cfg, self.device.clone())
    }

    /// Fetch a QR code and poll it until it is confirmed, expires or fails.
    ///
    /// The thread ends by itself; a new call simply starts another watcher.
    pub fn start_qr(&self) {
        let client = self.client();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let ticket = match client.qr_ticket() {
                Ok(ticket) => ticket,
                Err(err) => {
                    let _ = tx.send(LoginEvent::Failed(format!("获取二维码失败：{err}")));
                    return;
                }
            };
            let key = ticket.key.clone();
            let _ = tx.send(LoginEvent::Qr(Box::new(ticket)));
            let mut failures = 0u32;
            for _ in 0..120 {
                thread::sleep(Duration::from_millis(1_500));
                match client.qr_status(&key) {
                    Ok(QrStatus::Waiting) => {
                        failures = 0;
                        let _ = tx.send(LoginEvent::QrState(QrStatus::Waiting));
                    }
                    Ok(QrStatus::Scanned) => {
                        failures = 0;
                        let _ = tx.send(LoginEvent::QrState(QrStatus::Scanned));
                    }
                    Ok(QrStatus::Confirmed(auth)) => {
                        let _ = tx.send(LoginEvent::LoggedIn(auth));
                        return;
                    }
                    Ok(QrStatus::Expired) => {
                        let _ = tx.send(LoginEvent::QrState(QrStatus::Expired));
                        return;
                    }
                    Err(err) => {
                        failures += 1;
                        if failures >= 5 {
                            let _ =
                                tx.send(LoginEvent::Failed(format!("二维码状态查询失败：{err}")));
                            return;
                        }
                    }
                }
            }
            let _ = tx.send(LoginEvent::QrState(QrStatus::Expired));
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
