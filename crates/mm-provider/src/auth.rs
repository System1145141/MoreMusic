//! 酷狗概念版 (lite) login: QR code, SMS verification code, token refresh and
//! profile lookup.
//!
//! This mirrors the shipped Electron client (module/login_qr_key.js,
//! login_qr_check.js, login_cellphone.js, login_token.js, user_detail.js,
//! login_qr_authorize.js). Every request carries the platform appid/clientver
//! and is signed with that platform salt; the lite-only credentials (t1/t2/p3
//! AES keys and the raw-RSA public key) live in crate::signing.

use mm_core::account::{AuthMaterial, DeviceIdentity};
use mm_core::config::{Platform, ProviderSettings};
use mm_core::provider::{ProviderAccount, ProviderError};
use serde_json::{Value, json};

use crate::client::{HOST_GATEWAY, KugouClient, SignMode};
use crate::signing::{self, SignError};

/// Login API host serving the QR code endpoints.
const HOST_LOGIN_USER: &str = "https://login-user.kugou.com";
/// Host for sending codes and refreshing tokens (plain http, like the client).
const HOST_LOGIN_CODE: &str = "http://login.user.kugou.com";
/// Host of the SMS login endpoint.
const HOST_LOGIN_SERVICE: &str = "https://loginserviceretry.kugou.com";
/// H5 page a QR code points at.
const QR_H5_PAGE: &str = "https://h5.kugou.com/apps/loginQRCode/html/index.html";
/// srcappid the web client sends with the login requests.
const SRC_APPID: u32 = 2919;
/// The QR key endpoint is always asked with the standard appid.
const QR_KEY_APPID: u32 = 1001;
/// x-router value for the profile endpoint.
const ROUTER_USER: &str = "usercenter.kugou.com";
/// p3 key of the standard client (the lite one lives in signing).
const STANDARD_P3_KEY: &str = "90b8382a1bb4ccdcf063102053fd75b8";
/// p3 iv of the standard client.
const STANDARD_P3_IV: &str = "f063102053fd75b8";
/// QR lifetime assumed when the server does not report one.
const DEFAULT_QR_TTL_SECS: u64 = 180;

/// Error code: the QR code belongs to another platform.
const ERR_QR_OTHER_PLATFORM: i64 = 20018;
/// Error code: the account is signed in on too many devices.
const ERR_MULTI_ACCOUNT: i64 = 34175;

/// A freshly minted login QR code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrTicket {
    /// Opaque key to poll with LoginClient::qr_status.
    pub key: String,
    /// Content URL to render as a QR code.
    pub url: String,
    /// Platform appid the code was requested for.
    pub appid: u32,
    /// How long the code stays valid, in seconds.
    pub expires_in_secs: u64,
}

/// Result of polling a login QR code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QrStatus {
    /// The code expired; mint a new one.
    Expired,
    /// Nobody scanned it yet.
    Waiting,
    /// Scanned, waiting for the user to confirm.
    Scanned,
    /// Confirmed on the phone; the boxed material is a usable login.
    Confirmed(Box<AuthMaterial>),
}

/// Login flow of one platform, bound to one device identity.
#[derive(Debug, Clone)]
pub struct LoginClient {
    client: KugouClient,
    cfg: ProviderSettings,
    device: DeviceIdentity,
    /// Send the SMS request in the clear (`MOREMUSIC_PLAIN_SMS=1`).
    plain_sms: bool,
}

impl LoginClient {
    /// Build a login client for the platform in cfg and the given device.
    pub fn new(cfg: &ProviderSettings, device: DeviceIdentity) -> Self {
        Self {
            client: KugouClient::new(cfg).with_device(device.clone()),
            cfg: cfg.clone(),
            device,
            plain_sms: plain_sms_from_env(),
        }
    }

    /// Choose between the encrypted `secu_params` payload (default) and the
    /// legacy plaintext body.
    pub fn with_plain_sms(mut self, plain: bool) -> Self {
        self.plain_sms = plain;
        self
    }

    /// The platform these logins belong to.
    pub fn platform(&self) -> Platform {
        self.cfg.platform
    }

    /// appid signed into every login request.
    pub fn appid(&self) -> u32 {
        self.cfg.platform.appid()
    }

    /// The device identity sent with the login requests.
    pub fn device(&self) -> &DeviceIdentity {
        &self.device
    }

    /// The login used by LoginClient::authorize_qr, if any.
    pub fn auth(&self) -> Option<AuthMaterial> {
        self.client.auth()
    }

    /// Replace (or clear) the login used by LoginClient::authorize_qr.
    pub fn set_auth(&self, auth: Option<AuthMaterial>) {
        self.client.set_auth(auth);
    }

    /// Builder-style form of LoginClient::set_auth.
    pub fn with_auth(self, auth: AuthMaterial) -> Self {
        self.client.set_auth(Some(auth));
        self
    }

    /// Ask for a login QR code.
    pub fn qr_ticket(&self) -> Result<QrTicket, ProviderError> {
        let appid = self.appid();
        let qrcode_txt = format!("{QR_H5_PAGE}?appid={appid}&");
        let key_appid = QR_KEY_APPID.to_string();
        let srcappid = SRC_APPID.to_string();
        let params = [
            ("appid", key_appid.as_str()),
            ("type", "1"),
            ("plat", "4"),
            ("qrcode_txt", qrcode_txt.as_str()),
            ("srcappid", srcappid.as_str()),
        ];
        let url = self
            .client
            .signed_url_web(&format!("{HOST_LOGIN_USER}/v2/qrcode"), &params);
        let value = retryable(self.client.get_json(&url, None))?;
        let data = self.success_data(&value)?;
        let Some(key) = string_of(data.get("qrcode")) else {
            return Err(ProviderError::Decode("二维码响应缺少 qrcode".to_string()));
        };
        let expires_in_secs = integer_of(data.get("expires_in"))
            .filter(|secs| *secs > 0)
            .map_or(DEFAULT_QR_TTL_SECS, |secs| secs as u64);
        Ok(QrTicket {
            url: format!("{QR_H5_PAGE}?qrcode={key}"),
            key,
            appid,
            expires_in_secs,
        })
    }

    /// Poll a QR code minted by LoginClient::qr_ticket.
    pub fn qr_status(&self, key: &str) -> Result<QrStatus, ProviderError> {
        let appid = self.appid().to_string();
        let srcappid = SRC_APPID.to_string();
        let dev = self.device.dev.clone();
        let params = [
            ("plat", "4"),
            ("appid", appid.as_str()),
            ("srcappid", srcappid.as_str()),
            ("qrcode", key),
            ("dev", dev.as_str()),
        ];
        let url = self.client.signed_url_web(
            &format!("{HOST_LOGIN_USER}/v2/get_userinfo_qrcode"),
            &params,
        );
        let value = retryable(self.client.get_json(&url, None))?;
        self.qr_status_from(&value)
    }

    /// Send a login verification code to a mainland mobile number.
    pub fn send_code(&self, mobile: &str) -> Result<(), ProviderError> {
        let mobile = mobile.trim();
        if !is_mobile(mobile) {
            return Err(ProviderError::Api {
                code: 0,
                message: "请输入正确的手机号".to_string(),
            });
        }
        let (body, _key) = self.sms_body(mobile, now_millis())?;
        let cookie = format!("mid={}", self.device.mid);
        let headers = [("Cookie", cookie.as_str())];
        let url = format!("{HOST_LOGIN_CODE}/v7/send_mobile_code");
        let value =
            retryable(
                self.client
                    .post_json_signed(&url, &headers, SignMode::Android, &body),
            )?;
        check_success(&value)
    }

    /// Build the `/v7/send_mobile_code` body.
    ///
    /// The documented payload carries the sensitive fields AES-encrypted as
    /// `secu_params`, with the random AES key itself RSA-sealed into `pk` and
    /// `key` set to the usual `signParamsKey` — the same construction the
    /// verifycode login uses for `params`/`pk`/`key`. The legacy clear-text
    /// body stays available (`with_plain_sms(true)` / `MOREMUSIC_PLAIN_SMS=1`)
    /// because the service is not verifiable offline.
    ///
    /// Returns the body plus the AES key that decrypts `secu_params` (None for
    /// the plaintext body), so tests can prove the payload round-trips.
    fn sms_body(
        &self,
        mobile: &str,
        now_ms: i64,
    ) -> Result<(Value, Option<String>), ProviderError> {
        let businessid = 5;
        let plat = 3;
        if self.plain_sms {
            return Ok((
                json!({ "businessid": businessid, "mobile": mobile, "plat": plat }),
                None,
            ));
        }
        let plain = json!({ "businessid": businessid, "mobile": mobile, "plat": plat }).to_string();
        let (secu_params, aes_key) =
            signing::aes_hex_with_random_key(&plain).map_err(crypto_error)?;
        let pk_plain = json!({ "clienttime_ms": now_ms, "key": aes_key }).to_string();
        let pk = signing::rsa_raw_encrypt_upper(&pk_plain).map_err(crypto_error)?;
        let body = json!({
            "businessid": businessid,
            // Kept for older builds of the endpoint that read it directly.
            "mobile": mobile,
            "plat": plat,
            "clienttime_ms": now_ms,
            "secu_params": secu_params,
            "pk": pk,
            "key": signing::sign_params_key(
                &now_ms.to_string(),
                self.appid(),
                self.platform().clientver(),
            ),
        });
        Ok((body, Some(aes_key)))
    }

    /// Sign in with a mobile number and the code sent to it.
    pub fn login_code(
        &self,
        mobile: &str,
        code: &str,
        userid: Option<u64>,
    ) -> Result<AuthMaterial, ProviderError> {
        let mobile = mobile.trim();
        if !is_mobile(mobile) {
            return Err(ProviderError::Api {
                code: 0,
                message: "请输入正确的手机号".to_string(),
            });
        }
        let code = code.trim();
        if !is_sms_code(code) {
            return Err(ProviderError::Api {
                code: 0,
                message: "请输入 6 位数字验证码".to_string(),
            });
        }
        let (body, aes_key) = self.verifycode_body(mobile, code, userid, now_millis())?;
        let headers = [
            ("support-calm", "1"),
            ("User-Agent", signing::LITE_LOGIN_UA),
        ];
        let url = format!("{HOST_LOGIN_SERVICE}/v7/login_by_verifycode");
        let value =
            retryable(
                self.client
                    .post_json_signed(&url, &headers, SignMode::Android, &body),
            )?;
        self.finish_login(&value, &aes_key)
    }

    /// Build the /v7/login_by_verifycode body for the configured platform.
    ///
    /// The concept build identifies the device (dfid/dev/gitversion) while the
    /// standard build sends t3 instead, so the two field sets are exclusive.
    fn verifycode_body(
        &self,
        mobile: &str,
        code: &str,
        userid: Option<u64>,
        now_ms: i64,
    ) -> Result<(Value, String), ProviderError> {
        let params_plain = json!({ "mobile": mobile, "code": code }).to_string();
        let (params_hex, aes_key) =
            signing::aes_hex_with_random_key(&params_plain).map_err(crypto_error)?;
        let pk_plain = json!({ "clienttime_ms": now_ms, "key": aes_key }).to_string();
        let pk = signing::rsa_raw_encrypt_upper(&pk_plain).map_err(crypto_error)?;
        let mut body = json!({
            "plat": 1,
            "support_multi": 1,
            "t1": self.t1_token(None, now_ms)?,
            "t2": self.t2_token(now_ms)?,
            "clienttime_ms": now_ms,
            "mobile": mask_mobile(mobile),
            "key": signing::sign_params_key(&now_ms.to_string(), self.appid(), self.platform().clientver()),
            "pk": pk,
            "params": params_hex,
        });
        match self.platform() {
            Platform::Lite => {
                body["dfid"] = json!(self.device.dfid);
                body["dev"] = json!(self.device.dev);
                body["gitversion"] = json!(signing::LITE_GITVERSION);
            }
            Platform::Standard => {
                body["t3"] = json!(signing::LITE_T3);
            }
        }
        if let Some(userid) = userid.filter(|id| *id > 0) {
            body["userid"] = json!(userid);
        }
        Ok((body, aes_key))
    }

    /// Exchange a stored token for a fresh one.
    pub fn refresh(&self, auth: &AuthMaterial) -> Result<AuthMaterial, ProviderError> {
        let secs = now_secs();
        let now_ms = now_millis();
        let (p3_key, p3_iv) = match self.platform() {
            Platform::Lite => (signing::LITE_P3_KEY, signing::LITE_P3_IV),
            Platform::Standard => (STANDARD_P3_KEY, STANDARD_P3_IV),
        };
        let p3_plain = json!({ "clienttime": secs, "token": auth.token }).to_string();
        let p3 = signing::aes_cbc_encrypt_hex(&p3_plain, p3_key, p3_iv).map_err(crypto_error)?;
        let (params_hex, aes_key) = signing::aes_hex_with_random_key("{}").map_err(crypto_error)?;
        let pk_plain = json!({ "clienttime_ms": now_ms, "key": aes_key }).to_string();
        let pk = signing::rsa_raw_encrypt_upper(&pk_plain).map_err(crypto_error)?;
        let mut body = json!({
            "dfid": self.device.dfid,
            "p3": p3,
            "plat": 1,
            "t1": self.t1_token(Some(auth.t1.as_str()), now_ms)?,
            "t2": self.t2_token(now_ms)?,
            "t3": signing::LITE_T3,
            "pk": pk,
            "params": params_hex,
            "userid": auth.userid,
            "clienttime_ms": now_ms,
        });
        // Only the concept build echoes the device tag on refresh.
        if self.platform() == Platform::Lite {
            body["dev"] = json!(self.device.dev);
        }
        let url = format!("{HOST_LOGIN_CODE}/v5/login_by_token");
        let value =
            retryable(
                self.authed(auth)
                    .post_json_signed(&url, &[], SignMode::Android, &body),
            )?;
        let mut refreshed = self.finish_login(&value, &aes_key)?;
        if refreshed.userid == 0 {
            refreshed.userid = auth.userid;
        }
        if refreshed.nickname.is_none() {
            refreshed.nickname = auth.nickname.clone();
        }
        if refreshed.avatar.is_none() {
            refreshed.avatar = auth.avatar.clone();
        }
        Ok(refreshed)
    }

    /// Fetch the profile of a stored login.
    pub fn profile(&self, auth: &AuthMaterial) -> Result<ProviderAccount, ProviderError> {
        let now = now_secs();
        let p_plain = json!({ "token": auth.token, "clienttime": now }).to_string();
        let p = signing::rsa_raw_encrypt_upper(&p_plain).map_err(crypto_error)?;
        let body = json!({
            "visit_time": now,
            "usertype": 1,
            "p": p,
            "userid": auth.userid,
        });
        let headers = [("x-router", ROUTER_USER)];
        let url = format!("{HOST_GATEWAY}/v3/get_my_info");
        let value = retryable(self.authed(auth).post_json_signed(
            &url,
            &headers,
            SignMode::Android,
            &body,
        ))?;
        let data = self.success_data(&value)?;
        if !data.is_object() {
            return Err(ProviderError::Auth("酷狗登录状态无效或已过期".to_string()));
        }
        let mut account = ProviderAccount::from_auth(auth);
        if let Some(nickname) =
            string_of(data.get("nickname")).or_else(|| string_of(data.get("user_name")))
        {
            account.nickname = Some(nickname);
        }
        if let Some(avatar) = string_of(data.get("pic")).or_else(|| string_of(data.get("avatar"))) {
            account.avatar = Some(avatar);
        }
        let vip_type = integer_of(data.get("vip_type")).unwrap_or(auth.vip_type);
        account.vip_type = vip_type;
        account.vip = vip_type > 0 || string_of(data.get("vip_token")).is_some() || auth.vip();
        if let Some(userid) = integer_of(data.get("userid")).filter(|id| *id > 0) {
            account.userid = Some(userid as u64);
        }
        Ok(account)
    }

    /// Authorise a QR code shown by another device using this login.
    pub fn authorize_qr(&self, key: &str) -> Result<bool, ProviderError> {
        let Some(auth) = self.auth() else {
            return Err(ProviderError::Auth("请先登录后再授权二维码".to_string()));
        };
        let valid = !key.is_empty()
            && key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
        if !valid {
            return Err(ProviderError::Api {
                code: 400,
                message: "缺少有效的 qrcode 参数".to_string(),
            });
        }
        let body = json!({
            "plat": 1,
            "userid": auth.userid,
            "token": auth.token,
            "qrcode": key,
            "type": 1,
        });
        let client = self.authed(&auth);
        let (scan_status, scan_userid) = self.authorize_step(&client, "/v2/scan", &body)?;
        // The reference client requires the echoed userid to be this account.
        let mine = |userid: i64| userid > 0 && userid as u64 == auth.userid;
        if scan_status != 1 || !mine(scan_userid) {
            return Ok(false);
        }
        let (status, userid) = self.authorize_step(&client, "/v2/authorize", &body)?;
        Ok(status == 1 && mine(userid))
    }

    fn authorize_step(
        &self,
        client: &KugouClient,
        path: &str,
        body: &Value,
    ) -> Result<(i64, i64), ProviderError> {
        let appid = self.appid().to_string();
        let clientver = self.platform().clientver().to_string();
        let srcappid = SRC_APPID.to_string();
        let extra = [
            ("appid", appid.as_str()),
            ("srcappid", srcappid.as_str()),
            ("clientver", clientver.as_str()),
        ];
        let url = format!("{HOST_LOGIN_USER}{path}");
        let value =
            retryable(client.post_json_signed_with(&url, &extra, &[], SignMode::Web, body))?;
        if let Some(err) = login_error(&value) {
            return Err(err);
        }
        let data = value.get("data");
        let status = integer_of(data.and_then(|item| item.get("status")))
            .or_else(|| integer_of(value.get("status")))
            .unwrap_or(0);
        let userid = integer_of(data.and_then(|item| item.get("userid"))).unwrap_or(0);
        Ok((status, userid))
    }

    fn qr_status_from(&self, value: &Value) -> Result<QrStatus, ProviderError> {
        if let Some(err) = login_error(value) {
            return Err(err);
        }
        let data = value.get("data").filter(|item| item.is_object());
        let code = integer_of(data.and_then(|item| item.get("status")))
            .or_else(|| integer_of(value.get("status")))
            .unwrap_or(-1);
        match code {
            0 => Ok(QrStatus::Expired),
            1 => Ok(QrStatus::Waiting),
            2 => Ok(QrStatus::Scanned),
            4 => {
                let Some(data) = data else {
                    return Err(ProviderError::Auth("登录成功但未返回用户信息".to_string()));
                };
                let Some(token) = string_of(data.get("token")) else {
                    return Err(ProviderError::Auth("登录成功但未返回 token".to_string()));
                };
                let userid = integer_of(data.get("userid")).unwrap_or(0).max(0) as u64;
                Ok(QrStatus::Confirmed(Box::new(
                    self.material(userid, token, data),
                )))
            }
            other => Err(ProviderError::Api {
                code: other,
                message: "二维码状态未知".to_string(),
            }),
        }
    }

    fn finish_login(&self, value: &Value, aes_key: &str) -> Result<AuthMaterial, ProviderError> {
        if let Some(err) = login_error(value) {
            return Err(err);
        }
        let status = integer_of(value.get("status")).unwrap_or(0);
        if status != 1 {
            let message = message_of(value).unwrap_or_else(|| "登录失败".to_string());
            return Err(ProviderError::Api {
                code: status,
                message,
            });
        }
        let mut data = match value.get("data") {
            Some(data) if data.is_object() => data.clone(),
            _ => json!({}),
        };
        let secu = data
            .get("secu_params")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(secu) = secu {
            let plain = signing::aes_hex_decrypt(&secu, aes_key).map_err(crypto_error)?;
            match serde_json::from_str::<Value>(&plain) {
                Ok(Value::Object(extra)) => {
                    if let Value::Object(map) = &mut data {
                        for (key, item) in extra {
                            map.insert(key, item);
                        }
                    }
                }
                _ => {
                    data["token"] = Value::String(plain);
                }
            }
        }
        let Some(token) = string_of(data.get("token")) else {
            return Err(ProviderError::Auth("登录成功但未返回 token".to_string()));
        };
        let userid = integer_of(data.get("userid")).unwrap_or(0).max(0) as u64;
        Ok(self.material(userid, token, &data))
    }

    fn material(&self, userid: u64, token: String, data: &Value) -> AuthMaterial {
        let mut material = AuthMaterial::new(self.platform(), userid, token, self.device.clone());
        if let Some(t1) = string_of(data.get("t1")) {
            material.t1 = t1;
        }
        if let Some(vip_type) = integer_of(data.get("vip_type")) {
            material.vip_type = vip_type;
        }
        if let Some(vip_token) = string_of(data.get("vip_token")) {
            material.vip_token = vip_token;
        }
        material.nickname =
            string_of(data.get("nickname")).or_else(|| string_of(data.get("user_name")));
        material.avatar = string_of(data.get("pic")).or_else(|| string_of(data.get("avatar")));
        material
    }

    fn t1_token(&self, prev: Option<&str>, now_ms: i64) -> Result<Value, ProviderError> {
        if self.platform() != Platform::Lite {
            return Ok(json!(0));
        }
        let plain = match prev.filter(|t1| !t1.is_empty()) {
            Some(prev) => format!("{prev}|{now_ms}"),
            None => format!("|{now_ms}"),
        };
        let hex = signing::aes_cbc_encrypt_hex(&plain, signing::LITE_T1_KEY, signing::LITE_T1_IV)
            .map_err(crypto_error)?;
        Ok(Value::String(hex))
    }

    fn t2_token(&self, now_ms: i64) -> Result<Value, ProviderError> {
        if self.platform() != Platform::Lite {
            return Ok(json!(0));
        }
        let plain = format!(
            "{}|{}|{}|{}|{now_ms}",
            self.device.guid,
            signing::LITE_T2_MID_BLOCK,
            self.device.mac,
            self.device.dev
        );
        let hex = signing::aes_cbc_encrypt_hex(&plain, signing::LITE_T2_KEY, signing::LITE_T2_IV)
            .map_err(crypto_error)?;
        Ok(Value::String(hex))
    }

    fn authed(&self, auth: &AuthMaterial) -> KugouClient {
        KugouClient::new(&self.cfg)
            .with_device(self.device.clone())
            .with_auth(auth.clone())
    }

    fn success_data<'a>(&self, value: &'a Value) -> Result<&'a Value, ProviderError> {
        if let Some(err) = login_error(value) {
            return Err(err);
        }
        Ok(value.get("data").unwrap_or(&NULL_DATA))
    }
}

static NULL_DATA: Value = Value::Null;

/// Mask a mobile number the way the login endpoint expects: 13*****0.
pub fn mask_mobile(mobile: &str) -> String {
    let mobile = mobile.trim();
    if mobile.len() < 11 || !mobile.is_ascii() {
        return mobile.to_string();
    }
    format!("{}*****{}", &mobile[..2], &mobile[10..11])
}

/// Check that a string looks like a mainland mobile number.
pub fn is_mobile(mobile: &str) -> bool {
    let bytes = mobile.trim().as_bytes();
    bytes.len() == 11
        && bytes[0] == b'1'
        && (b'3'..=b'9').contains(&bytes[1])
        && bytes.iter().all(u8::is_ascii_digit)
}

/// Check that a string is exactly the six digits the SMS endpoint accepts.
pub fn is_sms_code(code: &str) -> bool {
    let bytes = code.trim().as_bytes();
    bytes.len() == 6 && bytes.iter().all(u8::is_ascii_digit)
}

/// Whether SMS requests fall back to the clear-text body.
///
/// Only useful for comparing with captures; the default is the encrypted
/// `secu_params` payload described in docs/login.md.
fn plain_sms_from_env() -> bool {
    std::env::var("MOREMUSIC_PLAIN_SMS")
        .map(|value| matches!(value.trim(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

fn now_secs() -> i64 {
    now_millis() / 1000
}

fn crypto_error(err: SignError) -> ProviderError {
    ProviderError::Unsupported(format!("登录加密失败: {err}"))
}

/// Server-side failures are retried; anything else keeps its type.
fn retryable(result: Result<Value, ProviderError>) -> Result<Value, ProviderError> {
    result.map_err(|err| match err {
        ProviderError::Api { code, message } if (500..600).contains(&code) => {
            ProviderError::Network(format!("{code}: {message}"))
        }
        other => other,
    })
}

fn check_success(value: &Value) -> Result<(), ProviderError> {
    if let Some(err) = login_error(value) {
        return Err(err);
    }
    match integer_of(value.get("status")) {
        None | Some(1) => Ok(()),
        Some(status) => Err(ProviderError::Api {
            code: status,
            message: message_of(value).unwrap_or_else(|| "请求失败".to_string()),
        }),
    }
}

fn login_error(value: &Value) -> Option<ProviderError> {
    let code = integer_of(value.get("error_code")).or_else(|| integer_of(value.get("errcode")))?;
    if code == 0 {
        return None;
    }
    let message = message_of(value).unwrap_or_default();
    Some(match code {
        ERR_QR_OTHER_PLATFORM => {
            ProviderError::Auth("该二维码属于其它平台，请用酷狗概念版扫码".to_string())
        }
        ERR_MULTI_ACCOUNT => ProviderError::Auth(multi_account_message(value)),
        code if (500..600).contains(&code) => ProviderError::Network(format!("{code}: {message}")),
        code => ProviderError::Api { code, message },
    })
}

fn multi_account_message(value: &Value) -> String {
    let names: Vec<String> = value
        .get("info_list")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    string_of(item.get("nickname")).or_else(|| string_of(item.get("user_name")))
                })
                .collect()
        })
        .unwrap_or_default();
    if names.is_empty() {
        "该账号已在多台设备登录，请先退出其它设备".to_string()
    } else {
        format!("该账号已在多台设备登录: {}", names.join("、"))
    }
}

fn message_of(value: &Value) -> Option<String> {
    for key in ["error", "errmsg", "msg", "message"] {
        if let Some(text) = string_of(value.get(key)) {
            return Some(text);
        }
    }
    None
}

fn string_of(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) if !text.trim().is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn integer_of(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|item| item as i64)),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(platform: Platform) -> ProviderSettings {
        ProviderSettings {
            platform,
            ..ProviderSettings::default()
        }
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

    fn client(platform: Platform) -> LoginClient {
        LoginClient::new(&settings(platform), device())
    }

    fn login(platform: Platform) -> AuthMaterial {
        AuthMaterial::new(platform, 42, "token-abc", device())
    }

    #[test]
    fn mask_mobile_matches_the_reference_format() {
        assert_eq!(mask_mobile("13800138000"), "13*****0");
        assert_eq!(mask_mobile(" 13800138000 "), "13*****0");
        assert_eq!(mask_mobile("1380013800"), "1380013800");
        assert_eq!(mask_mobile(""), "");
    }

    #[test]
    fn phone_validator_accepts_mobile_numbers() {
        assert!(is_mobile("13800138000"));
        assert!(is_mobile("19912345678"));
        assert!(!is_mobile("12800138000"));
        assert!(!is_mobile("1380013800"));
        assert!(!is_mobile("1380013800a"));
        assert!(!is_mobile("23800138000"));
    }

    #[test]
    fn sms_code_validator_requires_six_digits() {
        assert!(is_sms_code("123456"));
        assert!(is_sms_code(" 123456 "));
        assert!(!is_sms_code("12345"));
        assert!(!is_sms_code("1234567"));
        assert!(!is_sms_code("12345a"));
        assert!(!is_sms_code(""));
    }

    #[test]
    fn login_code_rejects_a_bad_code_before_touching_the_network() {
        let client = client(Platform::Lite);
        for code in ["", "12345", "1234567", "12345a", "abcdef"] {
            match client.login_code("13800138000", code, None) {
                Err(ProviderError::Api { message, .. }) => {
                    assert!(message.contains("验证码"), "code {code:?}: {message}")
                }
                other => panic!("expected a validation error for {code:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn sms_body_carries_an_encrypted_secu_params() {
        let client = client(Platform::Lite).with_plain_sms(false);
        let (body, key) = client
            .sms_body("13800138000", 1_700_000_000_000)
            .expect("sms body");
        let key = key.expect("encrypted payload carries its AES key");
        assert_eq!(body["businessid"], json!(5));
        assert_eq!(body["plat"], json!(3));
        // Kept so an endpoint that still reads it directly keeps working.
        assert_eq!(body["mobile"], json!("13800138000"));
        assert_eq!(body["clienttime_ms"], json!(1_700_000_000_000i64));
        assert_eq!(
            body["key"],
            json!(signing::sign_params_key(
                "1700000000000",
                Platform::Lite.appid(),
                Platform::Lite.clientver()
            ))
        );
        let secu = body["secu_params"].as_str().expect("secu_params string");
        let plain = signing::aes_hex_decrypt(secu, &key).expect("decrypts with pk key");
        let payload: Value = serde_json::from_str(&plain).expect("json payload");
        assert_eq!(payload["mobile"], json!("13800138000"));
        assert_eq!(payload["businessid"], json!(5));
        let pk = body["pk"].as_str().expect("pk string");
        assert!(!pk.is_empty());
    }

    #[test]
    fn plain_sms_switch_keeps_the_legacy_body() {
        let client = client(Platform::Lite).with_plain_sms(true);
        let (body, key) = client
            .sms_body("13800138000", 1_700_000_000_000)
            .expect("sms body");
        assert!(key.is_none());
        assert_eq!(
            body,
            json!({ "businessid": 5, "mobile": "13800138000", "plat": 3 })
        );
    }

    #[test]
    fn verifycode_body_follows_the_platform() {
        let lite = client(Platform::Lite)
            .verifycode_body("13800138000", "123456", Some(42), 1_700_000_000_000)
            .expect("lite body");
        let body = &lite.0;
        assert_eq!(body["mobile"], json!("13*****0"));
        assert_eq!(body["dfid"], json!("-"));
        assert_eq!(body["dev"], json!("MoreMusic"));
        assert_eq!(body["gitversion"], json!(signing::LITE_GITVERSION));
        assert_eq!(body["userid"], json!(42));
        assert!(body.get("t3").is_none(), "lite must not send t3");
        assert!(body["t1"].is_string() && body["t2"].is_string());
        assert_eq!(body["pk"].as_str().expect("pk").len(), 256);
        assert_eq!(lite.1.len(), 16, "random aes key is 16 chars");

        let standard = client(Platform::Standard)
            .verifycode_body("13800138000", "123456", None, 1_700_000_000_000)
            .expect("standard body");
        let body = &standard.0;
        assert_eq!(body["t3"], json!(signing::LITE_T3));
        assert!(body.get("dfid").is_none() && body.get("dev").is_none());
        assert!(body.get("gitversion").is_none());
        assert_eq!(body["t1"], json!(0));
        assert_eq!(body["t2"], json!(0));
        assert!(body.get("userid").is_none());
    }

    #[test]
    fn qr_status_maps_every_code() {
        let client = client(Platform::Lite);
        assert_eq!(
            client
                .qr_status_from(&json!({"status": 0}))
                .expect("expired"),
            QrStatus::Expired
        );
        assert_eq!(
            client
                .qr_status_from(&json!({"status": 1}))
                .expect("waiting"),
            QrStatus::Waiting
        );
        assert_eq!(
            client
                .qr_status_from(&json!({"data": {"status": 2}}))
                .expect("scanned"),
            QrStatus::Scanned
        );
        let confirmed = client
            .qr_status_from(&json!({
                "data": {
                    "status": 4,
                    "token": "qr-token",
                    "userid": 7,
                    "t1": "t1-value",
                    "vip_type": 1,
                }
            }))
            .expect("confirmed");
        match confirmed {
            QrStatus::Confirmed(material) => {
                assert_eq!(material.token, "qr-token");
                assert_eq!(material.userid, 7);
                assert_eq!(material.t1, "t1-value");
                assert_eq!(material.vip_type, 1);
                assert_eq!(material.platform, Platform::Lite);
            }
            other => panic!("expected confirmation, got {other:?}"),
        }
        match client.qr_status_from(&json!({"status": 9})) {
            Err(ProviderError::Api { code, .. }) => assert_eq!(code, 9),
            other => panic!("expected api error, got {other:?}"),
        }
    }

    #[test]
    fn login_errors_map_to_typed_provider_errors() {
        let other_platform = login_error(&json!({"error_code": 20018})).expect("auth");
        match other_platform {
            ProviderError::Auth(message) => assert!(message.contains("其它平台")),
            other => panic!("expected auth error, got {other:?}"),
        }
        let multi = login_error(&json!({
            "error_code": 34175,
            "info_list": [{"nickname": "甲"}, {"user_name": "乙"}],
        }))
        .expect("auth");
        match multi {
            ProviderError::Auth(message) => {
                assert!(message.contains("甲、乙"), "unexpected message: {message}");
            }
            other => panic!("expected auth error, got {other:?}"),
        }
        let server = login_error(&json!({"errcode": 503, "error": "busy"})).expect("network");
        assert!(matches!(server, ProviderError::Network(_)));
        let api = login_error(&json!({"error_code": 30001, "errmsg": "bad code"})).expect("api");
        match api {
            ProviderError::Api { code, message } => {
                assert_eq!(code, 30001);
                assert_eq!(message, "bad code");
            }
            other => panic!("expected api error, got {other:?}"),
        }
        assert!(login_error(&json!({"error_code": 0})).is_none());
        assert!(login_error(&json!({"status": 1})).is_none());
    }

    #[test]
    fn finish_login_decrypts_secu_params() {
        let client = client(Platform::Lite);
        let key = "MOREMUSICtestkey";
        let plain = json!({"token": "secu-token", "userid": 7, "t1": "t1-value"}).to_string();
        let secu = signing::aes_hex_encrypt_with_key(&plain, key).expect("encrypt");
        let value = json!({"status": 1, "data": {"secu_params": secu}});
        let material = client.finish_login(&value, key).expect("login");
        assert_eq!(material.token, "secu-token");
        assert_eq!(material.userid, 7);
        assert_eq!(material.t1, "t1-value");
        assert_eq!(material.platform, Platform::Lite);
    }

    #[test]
    fn finish_login_accepts_a_plain_secu_token() {
        let client = client(Platform::Lite);
        let key = "MOREMUSICtestkey";
        let secu = signing::aes_hex_encrypt_with_key("plain-token", key).expect("encrypt");
        let value = json!({"status": 1, "data": {"secu_params": secu, "userid": 9}});
        let material = client.finish_login(&value, key).expect("login");
        assert_eq!(material.token, "plain-token");
        assert_eq!(material.userid, 9);
    }

    #[test]
    fn finish_login_rejects_failed_and_tokenless_responses() {
        let client = client(Platform::Lite);
        let key = "MOREMUSICtestkey";
        match client.finish_login(&json!({"status": 0, "error": "验证码错误"}), key) {
            Err(ProviderError::Api { code, message }) => {
                assert_eq!(code, 0);
                assert_eq!(message, "验证码错误");
            }
            other => panic!("expected api error, got {other:?}"),
        }
        match client.finish_login(&json!({"status": 1, "data": {}}), key) {
            Err(ProviderError::Auth(message)) => assert!(message.contains("token")),
            other => panic!("expected auth error, got {other:?}"),
        }
    }

    #[test]
    fn lite_tokens_differ_by_platform() {
        let lite = client(Platform::Lite);
        let now_ms = 1_700_000_000_000;
        let t1 = lite.t1_token(None, now_ms).expect("t1");
        let expected = signing::aes_cbc_encrypt_hex(
            "|1700000000000",
            signing::LITE_T1_KEY,
            signing::LITE_T1_IV,
        )
        .expect("reference t1");
        assert_eq!(t1, Value::String(expected));
        let t2 = lite.t2_token(now_ms).expect("t2");
        let Value::String(hex) = t2 else {
            panic!("lite t2 must be a cipher text");
        };
        let plain = signing::aes_cbc_decrypt_hex(&hex, signing::LITE_T2_KEY, signing::LITE_T2_IV)
            .expect("decrypt t2");
        assert!(plain.contains(signing::LITE_T2_MID_BLOCK));
        assert!(plain.ends_with("|1700000000000"));
        let standard = client(Platform::Standard);
        assert_eq!(
            standard.t1_token(Some("prev"), now_ms).expect("t1"),
            json!(0)
        );
        assert_eq!(standard.t2_token(now_ms).expect("t2"), json!(0));
    }

    #[test]
    fn platform_appid_and_clientver_follow_the_settings() {
        let lite = client(Platform::Lite);
        assert_eq!(lite.appid(), signing::LITE_APPID);
        assert_eq!(lite.platform(), Platform::Lite);
        assert_eq!(lite.device().mid, device().mid);
        let standard = client(Platform::Standard);
        assert_eq!(standard.appid(), 1005);
        assert_eq!(standard.platform().clientver(), 20489);
    }

    #[test]
    fn authorize_requires_a_login() {
        let client = client(Platform::Lite);
        match client.authorize_qr("abc123") {
            Err(ProviderError::Auth(message)) => assert!(message.contains("请先登录")),
            other => panic!("expected auth error, got {other:?}"),
        }
        client.set_auth(Some(login(Platform::Lite)));
        assert!(client.auth().is_some());
        match client.authorize_qr("bad key!") {
            Err(ProviderError::Api { code, .. }) => assert_eq!(code, 400),
            other => panic!("expected api error, got {other:?}"),
        }
    }

    #[test]
    fn authed_client_carries_the_session_cookie() {
        let client = client(Platform::Lite);
        let auth = login(Platform::Lite);
        let cookie = client.authed(&auth).cookie().expect("cookie");
        assert!(cookie.contains("token=token-abc"));
        assert!(cookie.contains("userid=42"));
    }
}
