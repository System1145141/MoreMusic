//! 酷狗概念版 (lite) login: QR code, SMS verification code, token refresh and
//! profile lookup.
//!
//! This mirrors the shipped Electron client (module/login_qr_key.js,
//! login_qr_check.js, login_cellphone.js, login_token.js, user_detail.js,
//! login_qr_authorize.js). Every request carries the platform appid/clientver
//! and is signed with that platform salt; the lite-only credentials (t1/t2/p3
//! AES keys and the raw-RSA public key) live in crate::signing.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use mm_core::account::{AuthMaterial, DeviceIdentity};
use mm_core::config::{Platform, ProviderSettings};
use mm_core::provider::{ProviderAccount, ProviderError};
use serde_json::{Value, json};

use crate::client::{
    HOST_GATEWAY, KugouClient, RawHttpResponse, SignMode, external_agent, raw_http_request,
};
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

// ---------------------------------------------------------------------------
// Third-party (QQ / WeChat) OpenPlatform QR login and token import (M6-01).
// ---------------------------------------------------------------------------

/// QQ OAuth client id (`third_appid`) of the concept build.
const QQ_CLIENT_ID: &str = "101706348";
/// MD5 of the official QQ APK signing certificate used by `m_authorize`.
const QQ_APK_SIG_MD5: &str = "fe4a24d80fcf253a00676a808f62c2c6";
/// WeChat OpenPlatform app id of the concept build.
const WX_APPID: &str = "wx72b795aca60ad321";
/// WeChat OpenPlatform app secret of the concept build.
const WX_SECRET: &str = "33e486041e5e25729a4e3d2da7502f9a";
/// Mobile browser UA used for QQ's web QR pages.
const QQ_BROWSER_UA: &str = "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Mobile Safari/537.36";
/// Fixed Referer for the QQ authorization page.
const QQ_OAUTH_REFERER: &str = "https://xui.ptlogin2.qq.com/";
/// QQ ptlogin third-party QR appid and daid.
const QQ_PT_APPID: &str = "716027609";
const QQ_PT_DAID: &str = "381";
/// Default lifetime of a QQ QR code.
const QQ_QR_TTL_SECS: u64 = 120;
/// Default lifetime of a WeChat QR code.
const WX_QR_TTL_SECS: u64 = 180;
/// x-router header for `/v6/login_by_openplat`.
const ROUTER_LOGIN: &str = "login.user.kugou.com";
/// Hint appended to third-party login rejections.
const TOKEN_FALLBACK_HINT: &str = "建议改用 token 导入兜底";

/// Polling result of a QQ or WeChat QR session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenplatQrStatus {
    /// The code expired (or was revoked); mint a new one.
    Expired,
    /// Nobody has scanned the code yet.
    Waiting,
    /// Scanned on the phone, awaiting confirmation.
    Scanned,
    /// Cancelled on the phone.
    Cancelled,
    /// Confirmed and exchanged into a Kugou session.
    Confirmed(Box<AuthMaterial>),
}

/// Which third-party provider a QR ticket belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThirdPartyQrKind {
    /// QQ QR login.
    Qq,
    /// WeChat QR login.
    WeChat,
}

/// A QR ticket for QQ or WeChat login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThirdPartyQrTicket {
    /// Third-party provider kind.
    pub kind: ThirdPartyQrKind,
    /// QR content URL (used by WeChat rendering).
    pub url: String,
    /// Decoded module matrix (`true` = dark module) for QQ, or `None` for WeChat.
    pub matrix: Option<Vec<Vec<bool>>>,
    /// Ticket lifetime in seconds.
    pub expires_in_secs: u64,
}

/// Stateful QQ QR login session (cookie jar, QR token and decoded matrix).
#[derive(Debug, Clone)]
pub struct QqQrSession {
    cookies: BTreeMap<String, String>,
    xlogin_url: String,
    qr_url: String,
    ptqrtoken: u32,
    pt_login_sig: String,
    pt_openlogin_data: String,
    matrix: Vec<Vec<bool>>,
    created_at: Instant,
}

impl QqQrSession {
    /// Renderable ticket for the UI (`matrix` is `Some`).
    pub fn ticket(&self) -> ThirdPartyQrTicket {
        ThirdPartyQrTicket {
            kind: ThirdPartyQrKind::Qq,
            url: self.qr_url.clone(),
            matrix: Some(self.matrix.clone()),
            expires_in_secs: QQ_QR_TTL_SECS,
        }
    }

    fn is_expired(&self) -> bool {
        self.created_at.elapsed() >= Duration::from_secs(QQ_QR_TTL_SECS)
    }
}

/// Stateful WeChat QR login session.
#[derive(Debug, Clone)]
pub struct WxQrSession {
    uuid: String,
    url: String,
    created_at: Instant,
}

impl WxQrSession {
    /// Renderable ticket for the UI (`url` + `build_qr`).
    pub fn ticket(&self) -> ThirdPartyQrTicket {
        ThirdPartyQrTicket {
            kind: ThirdPartyQrKind::WeChat,
            url: self.url.clone(),
            matrix: None,
            expires_in_secs: WX_QR_TTL_SECS,
        }
    }
}

impl LoginClient {
    /// Exchange a third-party OAuth access token + openid for a Kugou session.
    pub fn login_by_openplat(
        &self,
        access_token: &str,
        openid: &str,
        partnerid: u32,
        third_appid: Option<&str>,
    ) -> Result<AuthMaterial, ProviderError> {
        let (body, aes_key) =
            self.openplat_body(access_token, openid, partnerid, third_appid, now_millis())?;
        let headers = [("x-router", ROUTER_LOGIN)];
        let url = format!("{HOST_GATEWAY}/v6/login_by_openplat");
        let value =
            retryable(
                self.client
                    .post_json_signed(&url, &headers, SignMode::Android, &body),
            )?;
        if let Some(err) = openplat_login_error(&value) {
            return Err(err);
        }
        self.finish_login(&value, &aes_key)
            .map_err(|err| match err {
                ProviderError::Api { code, message } => openplat_failure(code, &message),
                other => other,
            })
    }

    fn openplat_body(
        &self,
        access_token: &str,
        openid: &str,
        partnerid: u32,
        third_appid: Option<&str>,
        now_ms: i64,
    ) -> Result<(Value, String), ProviderError> {
        let plain = json!({ "access_token": access_token }).to_string();
        let (params_hex, aes_key) =
            signing::aes_hex_with_random_key(&plain).map_err(crypto_error)?;
        let pk_plain = json!({ "clienttime_ms": now_ms, "key": aes_key }).to_string();
        let pk = signing::rsa_raw_encrypt_upper(&pk_plain).map_err(crypto_error)?;
        let mut body = json!({
            "dev": self.device.dev,
            "force_login": 1,
            "clienttime_ms": now_ms,
            "t1": self.t1_token(None, now_ms)?,
            "t2": self.t2_token(now_ms)?,
            "t3": "MCwwLDAsMCwwLDAsMCwwLDA=",
            "openid": openid,
            "params": params_hex,
            "pk": pk,
            "partnerid": partnerid,
        });
        if let Some(appid) = third_appid {
            body["third_appid"] = json!(appid);
        }
        Ok((body, aes_key))
    }

    /// Step 1-3 of QQ QR login: obtain the QR PNG and decode its module matrix.
    pub fn qq_qr_create(&self) -> Result<QqQrSession, ProviderError> {
        let agent = external_agent(&self.cfg, Duration::from_secs(15), 5);
        let unix_secs = now_secs();
        let sign = signing::md5_hex(format!("{QQ_APK_SIG_MD5}_{unix_secs}"));
        let secs_str = unix_secs.to_string();
        let auth_params = vec![
            ("cancel_display".to_string(), "1".to_string()),
            ("sdkp".to_string(), "a".to_string()),
            ("display".to_string(), "mobile".to_string()),
            ("format".to_string(), "json".to_string()),
            ("sign".to_string(), sign),
            ("sdkv".to_string(), "3.5.11.lite".to_string()),
            ("response_type".to_string(), "token".to_string()),
            ("status_os".to_string(), "11".to_string()),
            ("client_id".to_string(), QQ_CLIENT_ID.to_string()),
            ("switch".to_string(), "1".to_string()),
            ("status_version".to_string(), "30".to_string()),
            ("show_download_ui".to_string(), "true".to_string()),
            ("pf".to_string(), "openmobile_android".to_string()),
            ("scope".to_string(), "all".to_string()),
            ("compat_v".to_string(), "1".to_string()),
            ("status_machine".to_string(), "MEIZU 18 Pro".to_string()),
            ("style".to_string(), "qr".to_string()),
            ("time".to_string(), secs_str),
            (
                "redirect_uri".to_string(),
                "auth://tauth.qq.com/".to_string(),
            ),
        ];
        let auth_url = format!(
            "https://openmobile.qq.com/oauth2.0/m_authorize?{}",
            crate::client::encode_pairs(&auth_params)
        );
        let mut cookies = BTreeMap::new();
        let first = qq_http_get(&agent, &auth_url, QQ_OAUTH_REFERER, &cookies)?;
        merge_cookies(&mut cookies, &first.set_cookies(), false);
        let xlogin_url = extract_xlogin_url(&first.text()).ok_or_else(|| {
            ProviderError::Decode("QQ 授权页未返回 xlogin 链接，可尝试 token 导入".to_string())
        })?;

        let second = qq_http_get(&agent, &xlogin_url, QQ_OAUTH_REFERER, &cookies)?;
        merge_cookies(&mut cookies, &second.set_cookies(), false);
        let pt_login_sig = cookies.get("pt_login_sig").cloned().unwrap_or_default();
        let pt_openlogin_data = qq_openlogin_data(&xlogin_url);

        let random_t = format!("{}", rand::random::<f64>());
        let qr_url = format!(
            "https://xui.ptlogin2.qq.com/ssl/ptqrshow?s=8&e=0&appid={QQ_PT_APPID}&type=0&t={random_t}&daid={QQ_PT_DAID}&pt_3rd_aid={QQ_CLIENT_ID}"
        );
        let qr_resp = qq_http_get(&agent, &qr_url, &xlogin_url, &cookies)?;
        if !(200..300).contains(&qr_resp.status) || qr_resp.body.is_empty() {
            return Err(ProviderError::Network(format!(
                "获取 QQ 二维码失败（HTTP {}）",
                qr_resp.status
            )));
        }
        merge_cookies(&mut cookies, &qr_resp.set_cookies(), false);
        let qrsig = cookies
            .get("qrsig")
            .cloned()
            .ok_or_else(|| ProviderError::Decode("QQ 二维码响应缺少 qrsig Cookie".to_string()))?;
        let ptqrtoken = qq_hash33(&qrsig);
        let matrix = matrix_from_png(&qr_resp.body)?;

        Ok(QqQrSession {
            cookies,
            xlogin_url,
            qr_url,
            ptqrtoken,
            pt_login_sig,
            pt_openlogin_data,
            matrix,
            created_at: Instant::now(),
        })
    }

    /// Poll a QQ QR session, exchanging the confirmed OAuth token with Kugou.
    pub fn qq_qr_check(
        &self,
        session: &mut QqQrSession,
    ) -> Result<OpenplatQrStatus, ProviderError> {
        if session.is_expired() {
            return Ok(OpenplatQrStatus::Expired);
        }
        let agent = external_agent(&self.cfg, Duration::from_secs(15), 0);
        let random_r = format!("{}", rand::random::<f64>());
        let login_sig_enc = form_encode(&session.pt_login_sig);
        let url = format!(
            "https://xui.ptlogin2.qq.com/ssl/ptqrlogin?u1=http%3A%2F%2Fconnect.qq.com&from_ui=1&type=1&ptqrtoken={}&daid={QQ_PT_DAID}&aid={QQ_PT_APPID}&pt_3rd_aid={QQ_CLIENT_ID}&pt_openlogin_data={}&device=2&ptopt=1&pt_uistyle=35&jsver=v1.36.0&login_sig={login_sig_enc}&r={random_r}",
            session.ptqrtoken, session.pt_openlogin_data
        );
        let resp = qq_http_get(&agent, &url, &session.xlogin_url, &session.cookies)?;
        merge_cookies(&mut session.cookies, &resp.set_cookies(), true);

        let args = parse_ptui_cb(&resp.text())
            .ok_or_else(|| ProviderError::Decode("QQ 登录状态响应格式无法解析".to_string()))?;
        let code = args.first().map(String::as_str).unwrap_or("");
        match code {
            "66" => Ok(OpenplatQrStatus::Waiting),
            "67" => Ok(OpenplatQrStatus::Scanned),
            "65" => Ok(OpenplatQrStatus::Expired),
            "68" => Ok(OpenplatQrStatus::Cancelled),
            "0" => {
                let raw_target = args.get(2).cloned().unwrap_or_default();
                let tokens = self
                    .resolve_qq_tokens(&agent, &raw_target, session)
                    .map_err(|err| match err {
                        ProviderError::Auth(_) => err,
                        other => other,
                    })?;
                let material = self.login_by_openplat(
                    &tokens.access_token,
                    &tokens.openid,
                    1,
                    Some(QQ_CLIENT_ID),
                )?;
                Ok(OpenplatQrStatus::Confirmed(Box::new(material)))
            }
            _ => Ok(OpenplatQrStatus::Waiting),
        }
    }

    /// Resolve `openid` / `access_token` from the ptuiCB URL, following redirects
    /// manually (QQ often bounces through `auth://` or HTML meta redirects).
    fn resolve_qq_tokens(
        &self,
        agent: &ureq::Agent,
        start_url: &str,
        session: &QqQrSession,
    ) -> Result<QqOauthTokens, ProviderError> {
        if let Some(tokens) = find_qq_oauth_tokens(start_url) {
            return Ok(tokens);
        }
        if start_url.trim().is_empty() {
            return Err(qq_tokens_missing_error());
        }
        let mut cookies = session.cookies.clone();
        let mut current = start_url.to_string();
        for _ in 0..10 {
            let next = if current.starts_with("http://") || current.starts_with("https://") {
                let resp = qq_http_get(agent, &current, &session.xlogin_url, &cookies)?;
                merge_cookies(&mut cookies, &resp.set_cookies(), false);
                if let Some(tokens) = find_qq_oauth_tokens(resp.header("location").unwrap_or(""))
                    .or_else(|| find_qq_oauth_tokens(&resp.text()))
                {
                    return Ok(tokens);
                }
                resp.header("location")
                    .and_then(|loc| resolve_next_url(&current, loc))
            } else {
                None
            };
            match next {
                Some(loc) if loc.starts_with("http://") || loc.starts_with("https://") => {
                    current = loc;
                }
                Some(other) => {
                    if let Some(tokens) = find_qq_oauth_tokens(&other) {
                        return Ok(tokens);
                    }
                    return Err(qq_tokens_missing_error());
                }
                None => break,
            }
            if let Some(tokens) = find_qq_oauth_tokens(&current) {
                return Ok(tokens);
            }
        }
        Err(qq_tokens_missing_error())
    }

    /// Create a WeChat QR code via the OpenPlatform SDK ticket endpoints.
    pub fn wx_qr_create(&self) -> Result<WxQrSession, ProviderError> {
        let agent = external_agent(&self.cfg, Duration::from_secs(15), 3);
        let token_url = format!(
            "https://api.weixin.qq.com/cgi-bin/token?appid={WX_APPID}&secret={WX_SECRET}&grant_type=client_credential"
        );
        let resp = raw_http_request(&agent, &token_url, &[], None)?;
        let value = parse_json_checked(&resp, "微信 client_credential 获取失败")?;
        check_wx_err(&value)?;
        let app_token = string_of(value.get("access_token"))
            .ok_or_else(|| ProviderError::Decode("微信凭证响应缺少 access_token".to_string()))?;

        let ticket_url = format!(
            "https://api.weixin.qq.com/cgi-bin/ticket/getticket?access_token={}&type=2",
            form_encode(&app_token)
        );
        let resp = raw_http_request(&agent, &ticket_url, &[], None)?;
        let value = parse_json_checked(&resp, "微信 ticket 获取失败")?;
        check_wx_err(&value)?;
        let ticket = string_of(value.get("ticket"))
            .ok_or_else(|| ProviderError::Decode("微信 ticket 响应缺少 ticket".to_string()))?;

        let noncestr = signing::md5_hex(format!("{}{}", now_millis(), rand::random::<u32>()));
        let timestamp = now_millis();
        let signature = wx_qr_signature(WX_APPID, &noncestr, &ticket, timestamp);
        let ts_str = timestamp.to_string();
        let params = vec![
            ("appid".to_string(), WX_APPID.to_string()),
            ("noncestr".to_string(), noncestr),
            ("timestamp".to_string(), ts_str),
            ("scope".to_string(), "snsapi_userinfo".to_string()),
            ("signature".to_string(), signature),
        ];
        let qr_url = format!(
            "https://open.weixin.qq.com/connect/sdk/qrconnect?{}",
            crate::client::encode_pairs(&params)
        );
        let resp = raw_http_request(&agent, &qr_url, &[], None)?;
        let value = parse_json_checked(&resp, "微信二维码创建失败")?;
        check_wx_err(&value)?;
        let uuid = string_of(value.get("uuid"))
            .ok_or_else(|| ProviderError::Decode("微信二维码响应缺少 uuid".to_string()))?;
        let confirm_url = format!("https://open.weixin.qq.com/connect/confirm?uuid={uuid}");
        Ok(WxQrSession {
            uuid,
            url: confirm_url,
            created_at: Instant::now(),
        })
    }

    /// Long-poll a WeChat QR session; on confirmation exchanges `wx_code`.
    pub fn wx_qr_check(&self, session: &WxQrSession) -> Result<OpenplatQrStatus, ProviderError> {
        if session.created_at.elapsed() >= Duration::from_secs(WX_QR_TTL_SECS) {
            return Ok(OpenplatQrStatus::Expired);
        }
        // Dedicated long-poll agent so the 30s hold is not aborted by a short timeout.
        let agent = external_agent(&self.cfg, Duration::from_secs(28), 0);
        let url = format!(
            "https://long.open.weixin.qq.com/connect/l/qrconnect?f=json&uuid={}",
            form_encode(&session.uuid)
        );
        let resp = match raw_http_request(&agent, &url, &[], None) {
            Ok(resp) => resp,
            Err(ProviderError::Network(msg))
                if msg.contains("超时") || msg.contains("timed out") =>
            {
                // Long-poll timeout simply means still waiting.
                return Ok(OpenplatQrStatus::Waiting);
            }
            Err(err) => return Err(err),
        };
        let value: Value = serde_json::from_str(&resp.text())
            .map_err(|_| ProviderError::Decode("微信扫码状态响应不是有效 JSON".to_string()))?;
        match wx_status_code(&value) {
            408 => Ok(OpenplatQrStatus::Waiting),
            404 => Ok(OpenplatQrStatus::Scanned),
            402 => Ok(OpenplatQrStatus::Expired),
            403 => Ok(OpenplatQrStatus::Cancelled),
            405 => {
                let code = string_of(value.get("wx_code"))
                    .ok_or_else(|| ProviderError::Decode("微信确认响应缺少 wx_code".to_string()))?;
                let (access_token, openid) = self.wx_exchange_code(&code)?;
                let material = self.login_by_openplat(&access_token, &openid, 36, None)?;
                Ok(OpenplatQrStatus::Confirmed(Box::new(material)))
            }
            _ => Ok(OpenplatQrStatus::Waiting),
        }
    }

    fn wx_exchange_code(&self, wx_code: &str) -> Result<(String, String), ProviderError> {
        let agent = external_agent(&self.cfg, Duration::from_secs(15), 3);
        let params = vec![
            ("secret".to_string(), WX_SECRET.to_string()),
            ("appid".to_string(), WX_APPID.to_string()),
            ("code".to_string(), wx_code.to_string()),
            ("grant_type".to_string(), "authorization_code".to_string()),
        ];
        let url = format!(
            "https://api.weixin.qq.com/sns/oauth2/access_token?{}",
            crate::client::encode_pairs(&params)
        );
        let headers = [("Content-Type", "application/x-www-form-urlencoded")];
        let resp = raw_http_request(&agent, &url, &headers, Some(b""))?;
        let value = parse_json_checked(&resp, "微信 code 换取 token 失败")?;
        check_wx_err(&value)?;
        let access_token = string_of(value.get("access_token"))
            .ok_or_else(|| ProviderError::Auth("微信登录未返回 access_token".to_string()))?;
        let openid = string_of(value.get("openid"))
            .ok_or_else(|| ProviderError::Auth("微信登录未返回 openid".to_string()))?;
        Ok((access_token, openid))
    }

    /// Import a raw token (JSON or Cookie header) and verify it online.
    pub fn import_token(&self, input: &str) -> Result<AuthMaterial, ProviderError> {
        let auth = parse_token_import(input, self.platform(), self.device.clone())?;
        match self.profile(&auth) {
            Ok(account) => {
                let mut material = auth;
                apply_account_profile(&mut material, &account);
                Ok(material)
            }
            Err(ProviderError::Auth(_)) => {
                let mut refreshed = self.refresh(&auth)?;
                if let Ok(account) = self.profile(&refreshed) {
                    apply_account_profile(&mut refreshed, &account);
                }
                Ok(refreshed)
            }
            Err(other) => Err(other),
        }
    }
}

fn apply_account_profile(material: &mut AuthMaterial, account: &ProviderAccount) {
    if account.nickname.is_some() {
        material.nickname = account.nickname.clone();
    }
    if account.avatar.is_some() {
        material.avatar = account.avatar.clone();
    }
    material.vip_type = account.vip_type;
    if account.userid.unwrap_or(0) > 0 {
        material.userid = account.userid.unwrap_or(material.userid);
    }
}

/// Parse a token import string in either JSON or Cookie/header form.
pub fn parse_token_import(
    input: &str,
    platform: Platform,
    device: DeviceIdentity,
) -> Result<AuthMaterial, ProviderError> {
    let text = strip_wrappers(input);
    let text = strip_wrappers(text);

    let parsed = if text.starts_with('{') {
        let value: Value = serde_json::from_str(text).map_err(|_| {
            ProviderError::Auth("导入内容不是有效的 JSON，且不含 Cookie 键值对".to_string())
        })?;
        let map = value
            .as_object()
            .ok_or_else(|| ProviderError::Auth("导入 JSON 必须是对象".to_string()))?;
        ParsedTokenImport {
            token: first_string(map.get("token")).unwrap_or_default(),
            userid: first_key_u64(map, &["userid", "uid", "user_id"]).unwrap_or(0),
            t1: first_string(map.get("t1")),
            nickname: first_string(map.get("nickname"))
                .or_else(|| first_string(map.get("user_name"))),
            avatar: first_string(map.get("pic")).or_else(|| first_string(map.get("avatar"))),
            vip_type: integer_of(map.get("vip_type")),
            vip_token: first_string(map.get("vipToken"))
                .or_else(|| first_string(map.get("vip_token"))),
        }
    } else {
        let mut kv: BTreeMap<String, String> = BTreeMap::new();
        for part in text.split(';') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let Some((k, v)) = part.split_once('=') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            if key.is_empty() {
                continue;
            }
            let cleaned = strip_quotes(v.trim());
            kv.insert(key, cleaned);
        }
        ParsedTokenImport {
            token: kv.get("token").cloned().unwrap_or_default(),
            userid: ["userid", "uid", "user_id"]
                .iter()
                .find_map(|k| {
                    kv.get(*k)
                        .and_then(|s| s.trim().parse::<u64>().ok())
                        .filter(|id| *id > 0)
                })
                .unwrap_or(0),
            t1: kv.get("t1").cloned().filter(|s| !s.is_empty()),
            nickname: kv
                .get("nickname")
                .or_else(|| kv.get("user_name"))
                .cloned()
                .filter(|s| !s.is_empty()),
            avatar: kv
                .get("avatar")
                .or_else(|| kv.get("pic"))
                .cloned()
                .filter(|s| !s.is_empty()),
            vip_type: kv
                .get("vip_type")
                .and_then(|s| s.trim().parse::<i64>().ok()),
            vip_token: kv
                .get("viptoken")
                .or_else(|| kv.get("vip_token"))
                .cloned()
                .filter(|s| !s.is_empty()),
        }
    };

    if parsed.token.is_empty() {
        return Err(invalid_token_import());
    }
    if parsed.userid == 0 {
        return Err(invalid_userid_import());
    }
    let mut material = AuthMaterial::new(platform, parsed.userid, parsed.token, device);
    if let Some(t1) = parsed.t1 {
        material.t1 = t1;
    }
    if let Some(vip_type) = parsed.vip_type {
        material.vip_type = vip_type;
    }
    if let Some(vip_token) = parsed.vip_token {
        material.vip_token = vip_token;
    }
    material.nickname = parsed.nickname;
    material.avatar = parsed.avatar;
    Ok(material)
}

struct ParsedTokenImport {
    token: String,
    userid: u64,
    t1: Option<String>,
    nickname: Option<String>,
    avatar: Option<String>,
    vip_type: Option<i64>,
    vip_token: Option<String>,
}

fn strip_wrappers(input: &str) -> &str {
    let mut s = input.trim().trim_start_matches('\u{feff}').trim();
    for prefix in ["cookie:", "authorization:"] {
        if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
            s = s[prefix.len()..].trim();
        }
    }
    s = trim_quotes_ref(s);
    if s.len() >= 7 && s[..7].eq_ignore_ascii_case("bearer ") {
        s = s[7..].trim();
    }
    s
}

fn trim_quotes_ref(s: &str) -> &str {
    let s = s.trim();
    if s.len() >= 2 {
        let bytes = s.as_bytes();
        if (bytes[0] == b'"' && bytes[s.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[s.len() - 1] == b'\'')
        {
            return s[1..s.len() - 1].trim();
        }
    }
    s
}

fn strip_quotes(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2 {
        let bytes = s.as_bytes();
        if (bytes[0] == b'"' && bytes[s.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[s.len() - 1] == b'\'')
        {
            return s[1..s.len() - 1].trim().to_string();
        }
    }
    s.to_string()
}

fn invalid_token_import() -> ProviderError {
    ProviderError::Auth("导入内容缺少有效的 token".to_string())
}

fn invalid_userid_import() -> ProviderError {
    ProviderError::Auth("导入内容缺少有效的 userid（必须为正整数）".to_string())
}

fn first_string(value: Option<&Value>) -> Option<String> {
    string_of(value)
        .map(|s| strip_quotes(&s))
        .filter(|s| !s.is_empty())
}

fn first_key_u64(map: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|k| {
        integer_of(map.get(*k))
            .filter(|id| *id > 0)
            .map(|id| id as u64)
    })
}

fn form_encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn parse_json_checked(resp: &RawHttpResponse, context: &str) -> Result<Value, ProviderError> {
    if !(200..300).contains(&resp.status) {
        return Err(ProviderError::Network(format!(
            "{context}（HTTP {}）",
            resp.status
        )));
    }
    serde_json::from_str(&resp.text())
        .map_err(|_| ProviderError::Decode(format!("{context}：响应不是有效 JSON")))
}

fn check_wx_err(value: &Value) -> Result<(), ProviderError> {
    let errcode = integer_of(value.get("errcode")).unwrap_or(0);
    if errcode != 0 {
        let msg = message_of(value).unwrap_or_else(|| "未知错误".to_string());
        return Err(ProviderError::Api {
            code: errcode,
            message: format!("微信接口返回错误: {msg}"),
        });
    }
    Ok(())
}

fn wx_status_code(value: &Value) -> i64 {
    integer_of(value.get("errcode"))
        .or_else(|| integer_of(value.get("status")))
        .unwrap_or(-1)
}

fn wx_qr_signature(appid: &str, noncestr: &str, ticket: &str, timestamp_ms: i64) -> String {
    signing::sha1_hex(&format!(
        "appid={appid}&noncestr={noncestr}&sdk_ticket={ticket}&timestamp={timestamp_ms}"
    ))
}

fn openplat_login_error(value: &Value) -> Option<ProviderError> {
    let code = integer_of(value.get("error_code")).or_else(|| integer_of(value.get("errcode")));
    let status = integer_of(value.get("status"));
    let message = message_of(value);
    let keyword_hit = message
        .as_deref()
        .map(|m| {
            ["验证", "风控", "频繁", "安全"]
                .iter()
                .any(|kw| m.contains(kw))
        })
        .unwrap_or(false);
    let failed = match code {
        Some(c) if c != 0 => true,
        _ => !matches!(status, None | Some(1)) || (keyword_hit && status != Some(1)),
    };
    if !failed {
        return None;
    }
    let reason = message.unwrap_or_else(|| "第三方登录失败".to_string());
    let err_code = code.or(status).unwrap_or(-1);
    Some(openplat_failure(err_code, &reason))
}

fn openplat_failure(code: i64, reason: &str) -> ProviderError {
    // Never include request tokens; only the server message and code.
    let safe_reason: String = reason.chars().take(200).collect();
    ProviderError::Auth(format!(
        "酷狗第三方登录未通过（错误码 {code}：{safe_reason}），{TOKEN_FALLBACK_HINT}"
    ))
}

fn qq_tokens_missing_error() -> ProviderError {
    ProviderError::Auth(format!(
        "QQ 登录回调未找到 access_token / openid，{TOKEN_FALLBACK_HINT}"
    ))
}

fn qq_http_get(
    agent: &ureq::Agent,
    url: &str,
    referer: &str,
    cookies: &BTreeMap<String, String>,
) -> Result<RawHttpResponse, ProviderError> {
    let cookie_header = cookie_header_value(cookies);
    let mut headers = vec![("User-Agent", QQ_BROWSER_UA), ("Referer", referer)];
    if !cookie_header.is_empty() {
        headers.push(("Cookie", cookie_header.as_str()));
    }
    raw_http_request(agent, url, &headers, None)
}

fn cookie_header_value(jar: &BTreeMap<String, String>) -> String {
    jar.iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Merge `Set-Cookie` headers into a name->value jar. When `only_missing` is
/// true, existing keys are left untouched (QQ ptqrlogin semantics).
fn merge_cookies(jar: &mut BTreeMap<String, String>, set_cookies: &[String], only_missing: bool) {
    for header in set_cookies {
        let first = header.split(';').next().unwrap_or("").trim();
        let Some((name, value)) = first.split_once('=') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty() || name.starts_with('$') {
            continue;
        }
        if only_missing {
            jar.entry(name.to_string())
                .or_insert_with(|| value.to_string());
        } else {
            jar.insert(name.to_string(), value.to_string());
        }
    }
}

/// QQ `hash33` used to compute `ptqrtoken` from `qrsig`.
fn qq_hash33(qrsig: &str) -> u32 {
    let mut e: u32 = 0;
    for byte in qrsig.bytes() {
        e = e.wrapping_add(e << 5).wrapping_add(u32::from(byte));
    }
    e & 0x7fffffff
}

/// Unescape `\xHH` (plus common `\/`, `\\`, `&amp;`) escapes from QQ HTML.
fn unescape_js_escapes(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() && bytes[i + 1] == b'x' {
            let hi = (bytes[i + 2] as char).to_digit(16);
            let lo = (bytes[i + 3] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push(((hi << 4) | lo) as u8);
                i += 4;
                continue;
            }
        }
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if next == b'/' || next == b'\\' || next == b'\'' || next == b'"' {
                out.push(next);
                i += 2;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).replace("&amp;", "&")
}

/// Extract `src="..."` from the `m_authorize` response and unescape it.
fn extract_xlogin_url(text: &str) -> Option<String> {
    let mut search_from = 0;
    while let Some(pos) = text[search_from..].find("src") {
        let abs = search_from + pos;
        // Must not be part of an identifier like `qsrc` or `data-src`.
        let prev_ok = abs == 0 || {
            let prev = text.as_bytes()[abs - 1];
            !prev.is_ascii_alphanumeric() && prev != b'-' && prev != b'_'
        };
        let mut cursor = abs + 3;
        while cursor < text.len() && (text.as_bytes()[cursor] as char).is_ascii_whitespace() {
            cursor += 1;
        }
        if prev_ok && cursor < text.len() && text.as_bytes()[cursor] == b'=' {
            cursor += 1;
            while cursor < text.len() && (text.as_bytes()[cursor] as char).is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor < text.len() {
                let quote = text.as_bytes()[cursor];
                if quote == b'"' || quote == b'\'' {
                    let value_start = cursor + 1;
                    let mut end = value_start;
                    while end < text.len() {
                        if text.as_bytes()[end] == b'\\' {
                            end += 2;
                            continue;
                        }
                        if text.as_bytes()[end] == quote {
                            break;
                        }
                        end += 1;
                    }
                    if end <= text.len() && end > value_start {
                        let raw = &text[value_start..end.min(text.len())];
                        let cleaned = unescape_js_escapes(raw);
                        let trimmed = cleaned.trim().trim_end_matches('\\').to_string();
                        if trimmed.starts_with("http") {
                            return Some(trimmed);
                        }
                    }
                }
            }
        }
        search_from = abs + 3;
    }
    None
}

fn qq_openlogin_data(xlogin_url: &str) -> String {
    let query = url::Url::parse(xlogin_url)
        .ok()
        .and_then(|u| u.query().map(str::to_string))
        .unwrap_or_else(|| {
            xlogin_url
                .split_once('?')
                .map(|(_, rest)| rest.split('#').next().unwrap_or(rest).to_string())
                .unwrap_or_default()
        });
    form_encode(&query)
}

/// Parse `ptuiCB('code', '...', 'url', '...', 'msg')` quoted arguments.
fn parse_ptui_cb(text: &str) -> Option<Vec<String>> {
    let start = text.find("ptuiCB")?;
    let open_rel = text[start..].find('(')?;
    let inner_start = start + open_rel + 1;
    let close_rel = text[inner_start..].rfind(')')?;
    let inner = &text[inner_start..inner_start + close_rel];

    let bytes = inner.as_bytes();
    let mut args = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\'' || bytes[i] == b'"' {
            let quote = bytes[i];
            i += 1;
            let mut buf = Vec::new();
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    buf.push(bytes[i + 1]);
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    break;
                }
                buf.push(bytes[i]);
                i += 1;
            }
            args.push(String::from_utf8_lossy(&buf).into_owned());
        }
        i += 1;
    }
    if args.is_empty() { None } else { Some(args) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct QqOauthTokens {
    openid: String,
    access_token: String,
}

fn url_pairs_for_query(text: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(text.as_bytes())
        .into_owned()
        .collect()
}

/// Find `openid` and `access_token` in a URL (query or fragment) or raw text.
fn find_qq_oauth_tokens(text: &str) -> Option<QqOauthTokens> {
    let text = text.trim();
    if let Ok(parsed) = url::Url::parse(text) {
        let mut openid = None;
        let mut access_token = None;
        let mut pairs: Vec<(String, String)> = parsed.query_pairs().into_owned().collect();
        if let Some(frag) = parsed.fragment() {
            pairs.extend(url_pairs_for_query(frag));
        }
        for (k, v) in pairs {
            if !v.is_empty() {
                if k == "openid" {
                    openid = Some(v);
                } else if k == "access_token" {
                    access_token = Some(v);
                }
            }
        }
        if let (Some(openid), Some(access_token)) = (openid, access_token) {
            return Some(QqOauthTokens {
                openid,
                access_token,
            });
        }
    }

    let openid = find_param_in_text(text, "openid=");
    let access_token = find_param_in_text(text, "access_token=");
    match (openid, access_token) {
        (Some(openid), Some(access_token)) => Some(QqOauthTokens {
            openid,
            access_token,
        }),
        _ => None,
    }
}

fn find_param_in_text(text: &str, needle: &str) -> Option<String> {
    let mut offset = 0;
    while let Some(pos) = text[offset..].find(needle) {
        let abs = offset + pos;
        let prev_ok = abs == 0 || !text.as_bytes()[abs - 1].is_ascii_alphanumeric();
        let start = abs + needle.len();
        let mut end = start;
        let bytes = text.as_bytes();
        while end < bytes.len() {
            let b = bytes[end];
            if b.is_ascii_alphanumeric()
                || matches!(b, b'-' | b'_' | b'.' | b'%' | b'+' | b'=' | b'~')
            {
                end += 1;
            } else {
                break;
            }
        }
        if prev_ok && end > start {
            let raw = &text[start..end];
            let decoded: String = url_pairs_for_query(&format!("v={raw}"))
                .into_iter()
                .next()
                .map(|(_, v)| v)
                .unwrap_or_else(|| raw.to_string());
            let cleaned = decoded.trim_end_matches(['\\', '/']).to_string();
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
        offset = start;
    }
    None
}

fn resolve_next_url(base: &str, location: &str) -> Option<String> {
    let loc = location.trim();
    if loc.is_empty() {
        return None;
    }
    if loc.starts_with("http://") || loc.starts_with("https://") {
        return Some(loc.to_string());
    }
    url::Url::parse(base)
        .ok()
        .and_then(|b| b.join(loc).ok())
        .map(|u| u.to_string())
}

/// Decode a QQ QR PNG and sample its module grid (`true` = dark, no quiet zone).
fn matrix_from_png(bytes: &[u8]) -> Result<Vec<Vec<bool>>, ProviderError> {
    let image = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .map_err(|e| ProviderError::Decode(format!("QQ 二维码 PNG 解码失败: {e}")))?
        .to_luma8();
    sample_qr_matrix(&image)
        .ok_or_else(|| ProviderError::Decode("QQ 二维码模块网格识别失败".to_string()))
}

const FINDER_7X7: [[bool; 7]; 7] = [
    [true, true, true, true, true, true, true],
    [true, false, false, false, false, false, true],
    [true, false, true, true, true, false, true],
    [true, false, true, true, true, false, true],
    [true, false, true, true, true, false, true],
    [true, false, false, false, false, false, true],
    [true, true, true, true, true, true, true],
];

/// Estimate the QR version (21 + 4v modules) from finder and timing patterns
/// and sample module centres. Output is clean `n x n` modules (no quiet zone).
fn sample_qr_matrix(gray: &image::GrayImage) -> Option<Vec<Vec<bool>>> {
    let (width, height) = gray.dimensions();
    if width < 20 || height < 20 {
        return None;
    }
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (width, height, 0u32, 0u32);
    for y in 0..height {
        for x in 0..width {
            if gray.get_pixel(x, y).0[0] < 128 {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if max_x < min_x || max_y < min_y {
        return None;
    }
    let span_x = (max_x - min_x + 1) as f64;
    let span_y = (max_y - min_y + 1) as f64;
    let origin_x = min_x as f64 - 0.5;
    let origin_y = min_y as f64 - 0.5;

    let dark_at = |col: f64, row: f64, n: usize| -> bool {
        let pitch_x = span_x / n as f64;
        let pitch_y = span_y / n as f64;
        let sx = (origin_x + col * pitch_x)
            .round()
            .clamp(0.0, (width - 1) as f64) as u32;
        let sy = (origin_y + row * pitch_y)
            .round()
            .clamp(0.0, (height - 1) as f64) as u32;
        gray.get_pixel(sx, sy).0[0] < 128
    };

    let mut best: Option<(usize, usize)> = None; // (score, n)
    for version in 0..10 {
        let n = 21 + 4 * version;
        let mut score = 0usize;
        for (ox, oy) in [(0usize, 0usize), (n - 7, 0), (0, n - 7)] {
            for (r, frow) in FINDER_7X7.iter().enumerate() {
                for (c, &expected_dark) in frow.iter().enumerate() {
                    if dark_at((ox + c) as f64 + 0.5, (oy + r) as f64 + 0.5, n) == expected_dark {
                        score += 1;
                    }
                }
            }
        }
        // Timing patterns between finders add version discrimination.
        for i in 8..(n - 8) {
            let expected = i % 2 == 0;
            if dark_at(i as f64 + 0.5, 6.5, n) == expected {
                score += 1;
            }
            if dark_at(6.5, i as f64 + 0.5, n) == expected {
                score += 1;
            }
        }
        let better = match &best {
            None => true,
            Some((prev_score, _)) => score > *prev_score,
        };
        if better {
            best = Some((score, n));
        }
    }

    let (_, n) = best?;
    let mut matrix = vec![vec![false; n]; n];
    for (r, row) in matrix.iter_mut().enumerate() {
        for (c, cell) in row.iter_mut().enumerate() {
            *cell = dark_at(c as f64 + 0.5, r as f64 + 0.5, n);
        }
    }
    Some(matrix)
}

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

    #[test]
    fn token_import_parses_json_formats_and_optional_fields() {
        let dev = device();
        assert!(parse_token_import("\u{feff}   ", Platform::Lite, dev.clone()).is_err());

        let json_str = r#"{"token":"tok_json_123","userid":12345,"t1":"t1abc","nickname":"小明","pic":"https://img/a.jpg","vip_type":2,"vipToken":"vtok"}"#;
        let m = parse_token_import(json_str, Platform::Lite, dev.clone()).expect("json import");
        assert_eq!(m.token, "tok_json_123");
        assert_eq!(m.userid, 12345);
        assert_eq!(m.t1, "t1abc");
        assert_eq!(m.nickname.as_deref(), Some("小明"));
        assert_eq!(m.avatar.as_deref(), Some("https://img/a.jpg"));
        assert_eq!(m.vip_type, 2);
        assert_eq!(m.vip_token, "vtok");
        assert_eq!(m.platform, Platform::Lite);

        let str_uid = r#"{"token": "t2", "uid": "987"}"#;
        let m2 = parse_token_import(str_uid, Platform::Standard, dev.clone()).expect("string uid");
        assert_eq!(m2.userid, 987);
        assert_eq!(m2.platform, Platform::Standard);

        let user_id = r#"{"token":"t3","user_id":"555"}"#;
        assert_eq!(
            parse_token_import(user_id, Platform::Lite, dev)
                .expect("user_id key")
                .userid,
            555
        );
    }

    #[test]
    fn token_import_parses_cookie_headers_and_strips_wrappers() {
        let dev = device();
        for raw in [
            "token=cookie-tok; userid=777; t1=t1v; vip_type=1",
            "Cookie: token=cookie-tok; userid=777; t1=t1v; vip_type=1",
            "authorization: Bearer token=cookie-tok; userid=777; t1=t1v; vip_type=1",
            "  \"token=cookie-tok; userid=777; t1=t1v; vip_type=1\"  ",
            "\u{feff}Cookie: token=cookie-tok; userid=777; t1=t1v; vip_type=1",
        ] {
            let m = parse_token_import(raw, Platform::Lite, dev.clone())
                .unwrap_or_else(|e| panic!("failed on {raw:?}: {e:?}"));
            assert_eq!(m.token, "cookie-tok");
            assert_eq!(m.userid, 777);
            assert_eq!(m.t1, "t1v");
            assert_eq!(m.vip_type, 1);
        }
    }

    #[test]
    fn token_import_rejects_invalid_inputs_without_leaking_tokens() {
        let dev = device();
        let cases = [
            r#"{"token":"supersecrettoken","userid":0}"#,
            r#"{"token":"supersecrettoken","userid":"abc"}"#,
            r#"{"token":"supersecrettoken"}"#,
            r#"{"token":"","userid":12}"#,
            r#"{"token":"supersecrettoken","userid":-5}"#,
            "token=supersecrettoken; userid=0",
            "token=supersecrettoken",
            "userid=123",
            "",
            "{not json supersecrettoken}",
        ];
        for input in cases {
            match parse_token_import(input, Platform::Lite, dev.clone()) {
                Err(err) => {
                    let text = format!("{err}");
                    assert!(
                        !text.contains("supersecrettoken"),
                        "token leaked in error: {text}"
                    );
                }
                Ok(m) => panic!("expected rejection for {input:?}, got userid {}", m.userid),
            }
        }
    }

    #[test]
    fn cookie_merge_handles_multiple_set_cookie_and_only_missing() {
        let mut jar = BTreeMap::new();
        let first = vec![
            "pt_login_sig=sig1; Path=/; HttpOnly".to_string(),
            "qrsig=q1; Path=/".to_string(),
            "noequals; Secure".to_string(),
        ];
        merge_cookies(&mut jar, &first, false);
        assert_eq!(jar.get("pt_login_sig").map(String::as_str), Some("sig1"));
        assert_eq!(jar.get("qrsig").map(String::as_str), Some("q1"));
        assert!(!jar.contains_key("Path"));

        let second = vec!["qrsig=NEW".to_string(), "fresh=f2".to_string()];
        merge_cookies(&mut jar, &second, true);
        assert_eq!(jar.get("qrsig").map(String::as_str), Some("q1"));
        assert_eq!(jar.get("fresh").map(String::as_str), Some("f2"));
        merge_cookies(&mut jar, &second, false);
        assert_eq!(jar.get("qrsig").map(String::as_str), Some("NEW"));

        let header = cookie_header_value(&jar);
        assert!(header.contains("fresh=f2"));
        assert!(header.contains("qrsig=NEW"));
    }

    #[test]
    fn xlogin_extraction_unescapes_hex_sequences_and_html_entities() {
        let html = r#"<script>window.location.src = "https:\/\/xui.ptlogin2.qq.com\/cgi-bin\/xlogin?appid=716027609\x26daid=381\x26a=1&amp;b=2";</script>"#;
        let url = extract_xlogin_url(html).expect("xlogin url");
        assert_eq!(
            url,
            "https://xui.ptlogin2.qq.com/cgi-bin/xlogin?appid=716027609&daid=381&a=1&b=2"
        );
        let single = r#"src='https://xui.ptlogin2.qq.com/a?x=1\x26y=2'"#;
        assert_eq!(
            extract_xlogin_url(single).as_deref(),
            Some("https://xui.ptlogin2.qq.com/a?x=1&y=2")
        );
        assert!(extract_xlogin_url("no src here").is_none());

        let encoded = qq_openlogin_data(
            "https://xui.ptlogin2.qq.com/cgi-bin/xlogin?a=1&b=hello%20world#frag",
        );
        assert_eq!(encoded, form_encode("a=1&b=hello%20world"));
        assert_eq!(encoded, "a%3D1%26b%3Dhello%2520world");
    }

    #[test]
    fn ptui_cb_parser_handles_all_status_codes_and_quotes() {
        let cases = [
            ("ptuiCB('66', '0', '', '0', '二维码未失效。')", "66", ""),
            ("ptuiCB('67', '0', '', '0', '二维码已扫描。')", "67", ""),
            ("ptuiCB('65', '0', '', '0', '二维码已失效。')", "65", ""),
            (
                "ptuiCB(\"0\", \"0\", \"https://graph.qq.com/cb?a=1&b=2\", \"0\", \"登录成功(确认)\")",
                "0",
                "https://graph.qq.com/cb?a=1&b=2",
            ),
        ];
        for (raw, expected_code, expected_url) in cases {
            let args = parse_ptui_cb(raw).expect("ptuiCB args");
            assert_eq!(args[0], expected_code);
            assert_eq!(args[2], expected_url);
        }
        assert!(parse_ptui_cb("garbage without callback").is_none());
    }

    #[test]
    fn hash33_and_url_token_extraction_match_reference() {
        assert_eq!(qq_hash33("abc"), 108_966);
        assert_eq!(qq_hash33(""), 0);
        assert!(qq_hash33("long_qrsig_cookie_value_123456789") < 0x8000_0000);

        let frag = find_qq_oauth_tokens(
            "auth://tauth.qq.com/#access_token=AT%2B123&expires_in=7776000&openid=OI%3D456",
        )
        .expect("fragment tokens");
        assert_eq!(frag.access_token, "AT+123");
        assert_eq!(frag.openid, "OI=456");

        let query = find_qq_oauth_tokens("https://connect.qq.com/cb?openid=o1&access_token=t1")
            .expect("query tokens");
        assert_eq!(
            (query.openid.as_str(), query.access_token.as_str()),
            ("o1", "t1")
        );

        let html = r#"<script>location.replace("auth://tauth.qq.com/?access_token=body_tok&openid=body_oid");</script>"#;
        let in_body = find_qq_oauth_tokens(html).expect("body tokens");
        assert_eq!(in_body.access_token, "body_tok");
        assert_eq!(in_body.openid, "body_oid");
        assert!(find_qq_oauth_tokens("https://example.com/none").is_none());
    }

    #[test]
    fn openplat_body_and_secu_params_roundtrip_and_risk_errors() {
        let lite = client(Platform::Lite);
        let (body, aes_key) = lite
            .openplat_body(
                "oauth-access-token",
                "openid-xyz",
                1,
                Some("101706348"),
                1_700_000_000_123,
            )
            .expect("openplat body");
        assert_eq!(body["dev"], json!("MoreMusic"));
        assert_eq!(body["force_login"], json!(1));
        assert_eq!(body["clienttime_ms"], json!(1_700_000_000_123i64));
        assert_eq!(body["t3"], json!("MCwwLDAsMCwwLDAsMCwwLDA="));
        assert_eq!(body["openid"], json!("openid-xyz"));
        assert_eq!(body["partnerid"], json!(1));
        assert_eq!(body["third_appid"], json!("101706348"));
        assert!(body["t1"].is_string() && body["t2"].is_string());
        assert_eq!(body["pk"].as_str().expect("pk").len(), 256);

        let params_plain =
            signing::aes_hex_decrypt(body["params"].as_str().expect("params hex"), &aes_key)
                .expect("decrypt params");
        let params_json: Value = serde_json::from_str(&params_plain).expect("params json");
        assert_eq!(params_json["access_token"], json!("oauth-access-token"));

        let wx_body = lite
            .openplat_body("at2", "oid2", 36, None, 1_700_000_000_000)
            .expect("wx body")
            .0;
        assert_eq!(wx_body["partnerid"], json!(36));
        assert!(wx_body.get("third_appid").is_none());

        let secu_plain =
            json!({"token": "kugou-secu-token", "userid": 4321, "vip_type": 1}).to_string();
        let secu_hex = signing::aes_hex_encrypt_with_key(&secu_plain, &aes_key).expect("encrypt");
        let response = json!({"status": 1, "error_code": 0, "data": {"secu_params": secu_hex}});
        assert!(openplat_login_error(&response).is_none());
        let material = lite
            .finish_login(&response, &aes_key)
            .expect("finish login");
        assert_eq!(material.token, "kugou-secu-token");
        assert_eq!(material.userid, 4321);
        assert_eq!(material.vip_type, 1);

        for resp in [
            json!({"status": 0, "error_code": 20028, "errmsg": "本次请求需要安全验证"}),
            json!({"status": 0, "error_code": 1620001, "errmsg": "操作过于频繁"}),
            json!({"status": 0, "error_code": 19999, "errmsg": "触发风控拦截"}),
            json!({"error_code": 30001, "errmsg": "SSA 验证失败"}),
        ] {
            let err = openplat_login_error(&resp).expect("risk error");
            match err {
                ProviderError::Auth(msg) => {
                    assert!(msg.contains("建议改用 token 导入兜底"), "{msg}");
                    assert!(msg.contains("验证") || msg.contains("频繁") || msg.contains("风控"));
                    assert!(!msg.contains("oauth-access-token"));
                }
                other => panic!("expected Auth error, got {other:?}"),
            }
        }
    }

    #[test]
    fn wx_signature_is_lowercase_sha1_hex_of_sorted_params() {
        let sig = wx_qr_signature(
            "wx72b795aca60ad321",
            "nonce123",
            "ticketXYZ",
            1_700_000_000_123,
        );
        assert_eq!(sig.len(), 40);
        assert!(
            sig.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_eq!(
            sig,
            signing::sha1_hex(
                "appid=wx72b795aca60ad321&noncestr=nonce123&sdk_ticket=ticketXYZ&timestamp=1700000000123"
            )
        );
        assert_eq!(wx_status_code(&json!({"errcode": 408})), 408);
        assert_eq!(wx_status_code(&json!({"status": 405})), 405);
    }

    fn synthetic_qr_modules(n: usize) -> Vec<Vec<bool>> {
        let mut m = vec![vec![false; n]; n];
        for (ox, oy) in [(0usize, 0usize), (n - 7, 0), (0, n - 7)] {
            for r in 0..7 {
                for c in 0..7 {
                    m[oy + r][ox + c] = FINDER_7X7[r][c];
                }
            }
        }
        for i in 8..(n - 8) {
            m[6][i] = i % 2 == 0;
            m[i][6] = i % 2 == 0;
        }
        for (r, row) in m.iter_mut().enumerate().take(n - 9).skip(8) {
            for (c, cell) in row.iter_mut().enumerate().take(n - 9).skip(8) {
                *cell = (r * 31 + c * 17 + 7) % 5 < 2;
            }
        }
        m
    }

    #[test]
    fn qr_png_sampler_recovers_exact_modules_with_quiet_zone_and_fractional_scale() {
        for n in [21usize, 25, 29, 33] {
            let modules = synthetic_qr_modules(n);
            let scale = 5.7f64;
            let quiet = 4.0f64;
            let canvas = ((n as f64 + quiet * 2.0) * scale).ceil() as u32;
            let mut img = image::GrayImage::from_pixel(canvas, canvas, image::Luma([255u8]));
            for y in 0..canvas {
                for x in 0..canvas {
                    let mx = (x as f64 + 0.5) / scale - quiet;
                    let my = (y as f64 + 0.5) / scale - quiet;
                    let dark = mx >= 0.0
                        && my >= 0.0
                        && (mx.floor() as usize) < n
                        && (my.floor() as usize) < n
                        && modules[my.floor() as usize][mx.floor() as usize];
                    if dark {
                        img.put_pixel(x, y, image::Luma([0u8]));
                    }
                }
            }
            let extracted = sample_qr_matrix(&img).expect("matrix extracted");
            assert_eq!(extracted.len(), n, "version size for n={n}");
            for r in 0..n {
                for c in 0..n {
                    assert_eq!(
                        extracted[r][c], modules[r][c],
                        "module ({r}, {c}) mismatch for n={n}"
                    );
                }
            }
        }
    }

    #[test]
    fn qq_manual_redirect_chain_follows_locations_and_non_http_scheme() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        let server = std::thread::spawn(move || {
            // Two HTTP hops; the second redirects to a non-http auth:// scheme.
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).expect("read");
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = req.split_whitespace().nth(1).unwrap_or("").to_string();
                hits_clone.fetch_add(1, Ordering::SeqCst);
                let response = match path.as_str() {
                    "/start" => "HTTP/1.1 302 Found\r\nLocation: /middle\r\nSet-Cookie: hop1=ok; Path=/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                    "/middle" => {
                        assert!(req.contains("hop1=ok"), "cookie carried across hops: {req}");
                        "HTTP/1.1 302 Found\r\nLocation: auth://tauth.qq.com/?access_token=redir_at_1&openid=redir_oi_1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    }
                    _ => "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                };
                stream.write_all(response.as_bytes()).expect("write");
            }
        });

        let client = client(Platform::Lite);
        let session = QqQrSession {
            cookies: BTreeMap::new(),
            xlogin_url: format!("http://{addr}/start"),
            qr_url: String::new(),
            ptqrtoken: 0,
            pt_login_sig: String::new(),
            pt_openlogin_data: String::new(),
            matrix: Vec::new(),
            created_at: Instant::now(),
        };
        let agent = external_agent(&client.cfg, Duration::from_secs(5), 0);
        let tokens = client
            .resolve_qq_tokens(&agent, &format!("http://{addr}/start"), &session)
            .expect("resolved tokens after manual redirects");
        server.join().expect("server thread");
        assert_eq!(tokens.access_token, "redir_at_1");
        assert_eq!(tokens.openid, "redir_oi_1");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            2,
            "only two HTTP hops before auth://"
        );
    }
}
