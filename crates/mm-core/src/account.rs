//! Concept-version (Kugou lite) account material: device identity, tokens, storage.
//!
//! The file `account.json` holds a DPAPI-sealed [`AuthMaterial`]; `device.json`
//! holds the stable [`DeviceIdentity`] (GUID, MID, MAC, dev string) that the
//! login endpoints bind tokens to. Both live under [`AppPaths`].

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use md5::{Digest, Md5};
use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::config::{Platform, write_atomic};
use crate::error::{MError, Result};
use crate::paths::AppPaths;

/// Current `account.json` schema version.
pub const ACCOUNT_VERSION: u32 = 1;

/// Assumed session lifetime when the service does not state one.
///
/// Tokens older than this are refreshed before the next authenticated request
/// (`KugouProvider::ensure_fresh`). Seven days is deliberately shorter than the
/// observed server lifetime: refreshing early costs one request, refreshing
/// late costs the user a re-login.
pub const TOKEN_TTL_SECS: u64 = 7 * 24 * 60 * 60;

/// Stable per-install device identity sent to the login endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DeviceIdentity {
    /// Device GUID (lowercase hex, UUID shape).
    pub guid: String,
    /// Kugou MID: the decimal value of `md5(guid)`.
    pub mid: String,
    /// Device fingerprint id; the original client sends `-`.
    pub dfid: String,
    /// Device model string (`dev`).
    pub dev: String,
    /// Uppercase MAC address, or the all-zero placeholder.
    pub mac: String,
    /// WebGL fingerprint stand-in (decimal u64).
    pub webgl: String,
}

impl Default for DeviceIdentity {
    fn default() -> Self {
        Self {
            guid: String::new(),
            mid: String::new(),
            dfid: "-".to_string(),
            dev: default_dev(),
            mac: default_mac(),
            webgl: String::new(),
        }
    }
}

impl DeviceIdentity {
    /// Build a fresh identity (new GUID / MID / WebGL fingerprint).
    pub fn generate() -> Self {
        let mut rng = rand::rng();
        Self::from_guid(&new_guid(&mut rng), &mut rng)
    }

    /// Build an identity for a known GUID.
    pub fn from_guid(guid: &str, rng: &mut impl Rng) -> Self {
        Self {
            guid: guid.to_ascii_lowercase(),
            mid: mid_from_guid(guid),
            dfid: "-".to_string(),
            dev: default_dev(),
            mac: default_mac(),
            webgl: rng.random::<u64>().to_string(),
        }
    }

    /// Load `device.json`, creating and persisting it on first use.
    pub fn load_or_create(paths: &AppPaths) -> Result<Self> {
        let file = paths.device_file();
        if file.exists() {
            let text = std::fs::read_to_string(&file)?;
            match serde_json::from_str::<Self>(&text) {
                Ok(device) if !device.guid.is_empty() && !device.mid.is_empty() => {
                    return Ok(device);
                }
                Ok(_) => {
                    tracing::warn!(
                        "device.json is incomplete; regenerating a fresh device identity"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        "device.json is unreadable: {err}; regenerating a fresh device identity"
                    );
                }
            }
            // Preserve the broken file like the other config backups; the next
            // save would otherwise overwrite the only copy without a backup.
            let backup = file.with_extension("json.bak");
            if let Err(err) = std::fs::copy(&file, &backup) {
                tracing::warn!("cannot back up device.json: {err}");
            }
        }
        let device = Self::generate();
        device.save(paths)?;
        Ok(device)
    }

    /// Persist to `device.json`.
    pub fn save(&self, paths: &AppPaths) -> Result<()> {
        let text = serde_json::to_string_pretty(self)
            .map_err(|err| MError::Config(format!("device.json 无法序列化: {err}")))?;
        write_atomic(&paths.device_file(), text.as_bytes()).map_err(MError::Io)
    }

    /// Identity with every field filled in (repairs partially written files).
    pub fn normalised(&self) -> Self {
        let mut out = self.clone();
        if out.guid.is_empty() {
            out.guid = new_guid(&mut rand::rng());
        }
        if out.mid.is_empty() {
            out.mid = mid_from_guid(&out.guid);
        }
        if out.dfid.is_empty() {
            out.dfid = "-".to_string();
        }
        if out.dev.is_empty() {
            out.dev = default_dev();
        }
        if out.mac.is_empty() {
            out.mac = default_mac();
        }
        if out.webgl.is_empty() {
            out.webgl = rand::rng().random::<u64>().to_string();
        }
        out
    }
}

/// Everything needed to talk to the API as a logged-in user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthMaterial {
    /// Which client flavour produced the token.
    pub platform: Platform,
    /// Numeric user id.
    pub userid: u64,
    /// Session token.
    pub token: String,
    /// `t1` cookie handed out by the login endpoints (may be empty).
    #[serde(default)]
    pub t1: String,
    /// VIP kind (0 = none).
    #[serde(default)]
    pub vip_type: i64,
    /// VIP token (may be empty).
    #[serde(default)]
    pub vip_token: String,
    /// Display name from the profile endpoint.
    #[serde(default)]
    pub nickname: Option<String>,
    /// Avatar URL from the profile endpoint.
    #[serde(default)]
    pub avatar: Option<String>,
    /// Device identity the token was issued to.
    #[serde(default)]
    pub device: DeviceIdentity,
    /// Unix seconds when the token was stored.
    #[serde(default)]
    pub saved_at: u64,
    /// Unix milliseconds after which the token should be refreshed.
    ///
    /// Absent in files written before automatic refresh existed; the expiry is
    /// then derived from `saved_at` plus [`TOKEN_TTL_SECS`].
    #[serde(default)]
    pub expires_at_ms: Option<u64>,
}

impl AuthMaterial {
    /// Build material from a QR confirmation.
    pub fn new(
        platform: Platform,
        userid: u64,
        token: impl Into<String>,
        device: DeviceIdentity,
    ) -> Self {
        Self {
            platform,
            userid,
            token: token.into(),
            t1: String::new(),
            vip_type: 0,
            vip_token: String::new(),
            nickname: None,
            avatar: None,
            device,
            saved_at: now_secs(),
            expires_at_ms: Some(now_millis().saturating_add(TOKEN_TTL_SECS * 1000)),
        }
    }

    /// Unix milliseconds at which this token should be refreshed.
    ///
    /// Uses the stored `expires_at_ms` when present, else `saved_at` plus
    /// [`TOKEN_TTL_SECS`] so that files written before expiry existed still get
    /// an expiry. `None` means nothing at all is known about the age.
    pub fn effective_expires_at_ms(&self) -> Option<u64> {
        if let Some(ms) = self.expires_at_ms {
            return Some(ms);
        }
        if self.saved_at == 0 {
            return None;
        }
        Some(
            self.saved_at
                .saturating_add(TOKEN_TTL_SECS)
                .saturating_mul(1000),
        )
    }

    /// Whether the token is past its expiry at `now_ms`.
    ///
    /// An unknown timestamp counts as expired: refreshing once is cheap, using a
    /// token of unknown age is not.
    pub fn is_expired_at(&self, now_ms: u64) -> bool {
        match self.effective_expires_at_ms() {
            Some(at) => now_ms >= at,
            None => true,
        }
    }

    /// `is_expired_at` against the current clock.
    pub fn is_expired(&self) -> bool {
        self.is_expired_at(now_millis())
    }

    /// Restart the expiry window from now (call after a successful refresh).
    pub fn renew(&mut self) -> &mut Self {
        self.saved_at = now_secs();
        self.expires_at_ms = Some(now_millis().saturating_add(TOKEN_TTL_SECS * 1000));
        self
    }

    /// Builder-style `renew`.
    pub fn with_renewed_expiry(mut self) -> Self {
        self.renew();
        self
    }

    /// Builder-style explicit expiry, for tests and server-provided lifetimes.
    pub fn with_expiry_ms(mut self, at_ms: u64) -> Self {
        self.expires_at_ms = Some(at_ms);
        self
    }

    /// `Cookie` header value for the provider.
    pub fn cookie_header(&self) -> String {
        let mut parts = vec![
            format!("token={}", self.token),
            format!("userid={}", self.userid),
        ];
        if !self.t1.is_empty() {
            parts.push(format!("t1={}", self.t1));
        }
        if !self.vip_token.is_empty() {
            parts.push(format!("vip_token={}", self.vip_token));
        }
        parts.push(format!("vip_type={}", self.vip_type));
        parts.join("; ")
    }

    /// First six characters of the token, for display only.
    pub fn token_hint(&self) -> String {
        let head: String = self.token.chars().take(6).collect();
        if self.token.chars().count() > 6 {
            format!("{head}…")
        } else {
            head
        }
    }

    /// Whether the user has any VIP tier.
    pub fn vip(&self) -> bool {
        self.vip_type > 0 || !self.vip_token.is_empty()
    }

    /// Human readable VIP tier label.
    pub fn vip_label(&self) -> &'static str {
        match self.vip_type {
            i64::MIN..=0 => {
                if self.vip_token.is_empty() {
                    "普通用户"
                } else {
                    "会员"
                }
            }
            1 => "VIP",
            2 => "超级 VIP",
            _ => "会员",
        }
    }
}

/// On-disk envelope of `account.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountFile {
    /// Schema version.
    pub version: u32,
    /// Sealing scheme: `dpapi-current-user` or `plain`.
    pub enc: String,
    /// Hex-encoded payload (sealed or plaintext JSON).
    pub data: String,
}

impl AccountFile {
    /// Read and decode the stored account, if any.
    pub fn load(paths: &AppPaths) -> Result<Option<AuthMaterial>> {
        let file = paths.account_file();
        if !file.exists() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(&file).map_err(MError::Io)?;
        let envelope: Self = serde_json::from_str(&text)
            .map_err(|err| MError::Auth(format!("account.json 无法解析: {err}")))?;
        let raw = from_hex(&envelope.data)
            .ok_or_else(|| MError::Auth("account.json 的 data 不是合法十六进制".to_string()))?;
        let plain = if envelope.enc == mm_secret::SCHEME {
            mm_secret::unprotect(&raw).map_err(|err| MError::Auth(err.to_string()))?
        } else if envelope.enc == mm_secret::PLAIN_SCHEME {
            raw
        } else {
            return Err(MError::Auth(format!(
                "未知的凭据加密方式: {}",
                envelope.enc
            )));
        };
        let material: AuthMaterial = serde_json::from_slice(&plain)
            .map_err(|err| MError::Auth(format!("account.json 凭据无法解析: {err}")))?;
        Ok(Some(material))
    }

    /// Write the account atomically, keeping the previous file as `.bak`.
    pub fn save(paths: &AppPaths, material: &AuthMaterial) -> Result<()> {
        let plain = serde_json::to_vec(material)
            .map_err(|err| MError::Auth(format!("凭据无法序列化: {err}")))?;
        let (enc, blob) = match mm_secret::protect(&plain) {
            Ok(sealed) => (mm_secret::SCHEME.to_string(), sealed),
            Err(mm_secret::SecretError::Unsupported) => {
                tracing::warn!("当前平台没有 DPAPI，account.json 将以明文保存");
                (mm_secret::PLAIN_SCHEME.to_string(), plain)
            }
            Err(err) => return Err(MError::Auth(err.to_string())),
        };
        let envelope = Self {
            version: ACCOUNT_VERSION,
            enc,
            data: to_hex(&blob),
        };
        let text = serde_json::to_string_pretty(&envelope)
            .map_err(|err| MError::Auth(format!("account.json 无法序列化: {err}")))?;
        let file = paths.account_file();
        backup(&file);
        write_atomic(&file, text.as_bytes()).map_err(MError::Io)?;
        restrict(&file);
        Ok(())
    }

    /// Remove `account.json` and its `.bak` copy (logout).
    ///
    /// The backup keeps the previous envelope, which on platforms without DPAPI
    /// is plaintext credentials; forgetting the account has to drop it too.
    pub fn clear(paths: &AppPaths) -> Result<()> {
        let file = paths.account_file();
        for target in [file.clone(), file.with_extension("json.bak")] {
            if target.exists() {
                std::fs::remove_file(&target).map_err(MError::Io)?;
            }
        }
        Ok(())
    }
}

/// Current `accounts.json` schema version (multi-account store).
pub const ACCOUNTS_VERSION: u32 = 2;

/// Non-secret summary of one saved account, for account pickers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedAccountInfo {
    /// Numeric user id.
    pub userid: u64,
    /// Display name from the last known profile.
    pub nickname: Option<String>,
    /// Avatar URL from the last known profile.
    pub avatar: Option<String>,
    /// VIP kind (0 = none).
    pub vip_type: i64,
    /// Unix seconds when the credential was stored.
    pub saved_at: u64,
    /// Unix milliseconds when this account was last used or saved.
    pub last_used_at: u64,
}

/// On-disk entry in `accounts.json`; the token only ever exists inside `data`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountEntry {
    userid: u64,
    enc: String,
    data: String,
    #[serde(default)]
    last_used_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountsFile {
    version: u32,
    #[serde(default)]
    current: Option<u64>,
    #[serde(default)]
    accounts: Vec<AccountEntry>,
}

#[derive(Debug, Clone)]
struct StoredAccount {
    material: AuthMaterial,
    last_used_at: u64,
}

/// Multi-account credential store persisted at `accounts.json` (version 2).
///
/// Each account's [`AuthMaterial`] is sealed independently (DPAPI per current
/// Windows user, or plaintext only when DPAPI is unsupported). Summaries are
/// derived from the unsealed in-memory entries so metadata can never disagree
/// with the credentials. Legacy `account.json` is never written by this store.
#[derive(Debug, Clone)]
pub struct AccountStore {
    path: std::path::PathBuf,
    current: Option<u64>,
    accounts: std::collections::BTreeMap<u64, StoredAccount>,
}

impl AccountStore {
    /// Load `accounts.json`, migrating legacy `account.json` on first use.
    ///
    /// A corrupt `accounts.json` (or unopenable entries) is copied to
    /// `accounts.json.bak` and the recoverable entries are kept; parsing errors
    /// never panic. Legacy migration copies `account.json` to
    /// `account.json.v1.bak`, preserves `account.json` itself and never deletes
    /// an existing `account.json.bak`.
    pub fn load(paths: &AppPaths) -> Result<Self> {
        let file = paths.accounts_file();
        if file.exists() {
            return Ok(Self::load_v2(&file));
        }

        let mut store = Self {
            path: file,
            current: None,
            accounts: std::collections::BTreeMap::new(),
        };
        match AccountFile::load(paths) {
            Ok(Some(material)) => {
                let account_json = paths.account_file();
                let v1_bak = paths.root().join("account.json.v1.bak");
                if let Err(err) = std::fs::copy(&account_json, &v1_bak) {
                    tracing::warn!("cannot copy account.json to {}: {err}", v1_bak.display());
                }
                let legacy_bak = account_json.with_extension("json.bak");
                if !legacy_bak.exists()
                    && let Err(err) = std::fs::copy(&account_json, &legacy_bak)
                {
                    tracing::warn!("cannot preserve {}: {err}", legacy_bak.display());
                }
                let userid = material.userid;
                let now = now_millis();
                store.accounts.insert(
                    userid,
                    StoredAccount {
                        material,
                        last_used_at: now,
                    },
                );
                store.current = Some(userid);
                store.persist(true)?;
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!("legacy account.json could not be migrated: {err}");
            }
        }
        Ok(store)
    }

    fn load_v2(file: &Path) -> Self {
        let mut store = Self {
            path: file.to_path_buf(),
            current: None,
            accounts: std::collections::BTreeMap::new(),
        };
        let mut dirty = false;
        let parsed = std::fs::read(file)
            .map_err(|err| err.to_string())
            .and_then(|bytes| {
                serde_json::from_slice::<AccountsFile>(&bytes).map_err(|err| err.to_string())
            });
        match parsed {
            Ok(doc) => {
                for entry in doc.accounts {
                    let decoded = open_entry(&entry);
                    match decoded {
                        Ok(material) if material.userid == entry.userid => {
                            store.accounts.insert(
                                entry.userid,
                                StoredAccount {
                                    material,
                                    last_used_at: entry.last_used_at,
                                },
                            );
                        }
                        Ok(_) => {
                            tracing::warn!(
                                entry.userid,
                                "accounts.json entry userid mismatch; skipping"
                            );
                            dirty = true;
                        }
                        Err(err) => {
                            tracing::warn!(entry.userid, "skipping bad account entry: {err}");
                            dirty = true;
                        }
                    }
                }
                store.current = doc.current.filter(|uid| store.accounts.contains_key(uid));
            }
            Err(err) => {
                tracing::warn!("accounts.json is unreadable ({err}); starting empty");
                dirty = true;
            }
        }
        if dirty {
            if let Err(err) = std::fs::copy(file, file.with_extension("json.bak")) {
                tracing::warn!("cannot back up corrupt accounts.json: {err}");
            }
            // Rewrite a clean file without replacing the .bak we just wrote.
            if let Err(err) = store.persist(false) {
                tracing::warn!("cannot persist recovered accounts.json: {err}");
            }
        }
        store
    }

    /// Decrypted material of the active account, or `None` for guest session.
    pub fn current_auth(&self) -> Option<AuthMaterial> {
        self.current
            .and_then(|uid| self.accounts.get(&uid))
            .map(|stored| stored.material.clone())
    }

    /// Active account userid, or `None` for guest session.
    pub fn current_userid(&self) -> Option<u64> {
        self.current.filter(|uid| self.accounts.contains_key(uid))
    }

    /// Saved account summaries, most recently used first (ties by userid asc).
    pub fn infos(&self) -> Vec<SavedAccountInfo> {
        let mut list: Vec<SavedAccountInfo> = self
            .accounts
            .values()
            .map(|stored| SavedAccountInfo {
                userid: stored.material.userid,
                nickname: stored.material.nickname.clone(),
                avatar: stored.material.avatar.clone(),
                vip_type: stored.material.vip_type,
                saved_at: stored.material.saved_at,
                last_used_at: stored.last_used_at,
            })
            .collect();
        list.sort_by(|a, b| {
            b.last_used_at
                .cmp(&a.last_used_at)
                .then(a.userid.cmp(&b.userid))
        });
        list
    }

    /// Insert or update `material` and return the refreshed summaries.
    ///
    /// Sets `last_used_at` to now. Sets `current` to this userid when
    /// `make_current` is true or when no account is currently active. Never
    /// touches legacy `account.json` or its backups.
    pub fn save_account(
        &mut self,
        material: &AuthMaterial,
        make_current: bool,
    ) -> Result<Vec<SavedAccountInfo>> {
        let last_used_at = self.next_timestamp();
        self.accounts.insert(
            material.userid,
            StoredAccount {
                material: material.clone(),
                last_used_at,
            },
        );
        if make_current || self.current.is_none() {
            self.current = Some(material.userid);
        }
        self.persist(true)?;
        Ok(self.infos())
    }

    /// Switch to saved account `userid`, returning its credentials if found.
    ///
    /// When `userid` is not in the store, returns `Ok(None)` and leaves both
    /// `current` and the file unchanged.
    pub fn activate(&mut self, userid: u64) -> Result<Option<AuthMaterial>> {
        if !self.accounts.contains_key(&userid) {
            return Ok(None);
        }
        let now = self.next_timestamp();
        if let Some(stored) = self.accounts.get_mut(&userid) {
            stored.last_used_at = now;
        }
        self.current = Some(userid);
        self.persist(true)?;
        Ok(self.current_auth())
    }

    /// Switch to a guest session (`current = None`) while keeping saved logins.
    pub fn deactivate(&mut self) -> Result<()> {
        self.current = None;
        self.persist(true)
    }

    /// Delete saved account `userid` and return the material now active.
    ///
    /// If `userid` was not current, returns `Ok(None)` with no active switch.
    /// If `userid` was current: when `switch_to_next` is true and another
    /// account exists, activates the most recently used other account and
    /// returns its material; otherwise sets guest (`current = None`).
    ///
    /// Removal never writes a `.bak` containing the deleted token: any existing
    /// `accounts.json.bak` is deleted and the new file is written without a
    /// backup. Legacy `account.json` is left untouched for rollback, so callers
    /// that also want the legacy credential gone must call `AccountFile::clear`.
    pub fn remove(&mut self, userid: u64, switch_to_next: bool) -> Result<Option<AuthMaterial>> {
        self.accounts.remove(&userid);
        let mut switched: Option<AuthMaterial> = None;
        if self.current == Some(userid) {
            if switch_to_next {
                let next = self
                    .accounts
                    .iter()
                    .max_by(|(aid, a), (bid, b)| {
                        a.last_used_at.cmp(&b.last_used_at).then(bid.cmp(aid))
                    })
                    .map(|(uid, _)| *uid);
                self.current = next;
                switched = self.current_auth();
            } else {
                self.current = None;
            }
        }
        // Drop any backup that may still hold the removed account's token.
        let bak = self.path.with_extension("json.bak");
        if bak.exists() {
            let _ = std::fs::remove_file(&bak);
        }
        self.persist(false)?;
        Ok(switched)
    }

    fn next_timestamp(&self) -> u64 {
        let max_seen = self
            .accounts
            .values()
            .map(|stored| stored.last_used_at)
            .max()
            .unwrap_or(0);
        now_millis().max(max_seen.saturating_add(1))
    }

    fn persist(&self, keep_backup: bool) -> Result<()> {
        let entries: Vec<AccountEntry> = self
            .accounts
            .values()
            .map(|stored| seal_entry(&stored.material, stored.last_used_at))
            .collect::<Result<Vec<_>>>()?;
        let doc = AccountsFile {
            version: ACCOUNTS_VERSION,
            current: self.current_userid(),
            accounts: entries,
        };
        let text = serde_json::to_string_pretty(&doc)
            .map_err(|err| MError::Auth(format!("accounts.json 无法序列化: {err}")))?;
        if keep_backup {
            backup(&self.path);
        }
        write_atomic(&self.path, text.as_bytes()).map_err(MError::Io)?;
        restrict(&self.path);
        Ok(())
    }
}

fn seal_entry(material: &AuthMaterial, last_used_at: u64) -> Result<AccountEntry> {
    let plain = serde_json::to_vec(material)
        .map_err(|err| MError::Auth(format!("凭据无法序列化: {err}")))?;
    let (enc, blob) = match mm_secret::protect(&plain) {
        Ok(sealed) => (mm_secret::SCHEME.to_string(), sealed),
        Err(mm_secret::SecretError::Unsupported) => {
            tracing::warn!("当前平台没有 DPAPI，accounts.json 中的凭据将以明文保存");
            (mm_secret::PLAIN_SCHEME.to_string(), plain)
        }
        Err(err) => return Err(MError::Auth(err.to_string())),
    };
    Ok(AccountEntry {
        userid: material.userid,
        enc,
        data: to_hex(&blob),
        last_used_at,
    })
}

fn open_entry(entry: &AccountEntry) -> Result<AuthMaterial> {
    let raw = from_hex(&entry.data)
        .ok_or_else(|| MError::Auth("accounts.json 的 data 不是合法十六进制".to_string()))?;
    let plain = if entry.enc == mm_secret::SCHEME {
        mm_secret::unprotect(&raw).map_err(|err| MError::Auth(err.to_string()))?
    } else if entry.enc == mm_secret::PLAIN_SCHEME {
        raw
    } else {
        return Err(MError::Auth(format!("未知的凭据加密方式: {}", entry.enc)));
    };
    serde_json::from_slice(&plain)
        .map_err(|err| MError::Auth(format!("accounts.json 凭据无法解析: {err}")))
}

/// Copy an existing file to `<name>.bak` before it is replaced.
fn backup(file: &Path) {
    if !file.exists() {
        return;
    }
    let bak = file.with_extension("json.bak");
    let _ = std::fs::copy(file, bak);
}

/// Best-effort `0600` on Unix for the plaintext fallback.
fn restrict(file: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = file;
    }
}

/// `dev` parameter: overridable for compatibility experiments.
pub fn default_dev() -> String {
    std::env::var("MOREMUSIC_DEV").unwrap_or_else(|_| "MoreMusic".to_string())
}

/// MAC address placeholder / override.
pub fn default_mac() -> String {
    std::env::var("MOREMUSIC_MAC")
        .map(|mac| mac.to_ascii_uppercase())
        .unwrap_or_else(|_| "02:00:00:00:00:00".to_string())
}

/// Kugou MID for a GUID: the decimal value of `md5(guid)`.
pub fn mid_from_guid(guid: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(guid.as_bytes());
    let digest = hasher.finalize();
    decimal_of_bytes(&digest)
}

/// Interpret big-endian bytes as an unsigned integer and render it in base 10.
pub fn decimal_of_bytes(bytes: &[u8]) -> String {
    let mut buf = bytes.to_vec();
    let mut digits = Vec::with_capacity(bytes.len() * 3);
    loop {
        let mut remainder: u32 = 0;
        let mut zero = true;
        for byte in buf.iter_mut() {
            let current = (remainder << 8) | u32::from(*byte);
            *byte = (current / 10) as u8;
            remainder = current % 10;
            if *byte != 0 {
                zero = false;
            }
        }
        digits.push(b'0' + remainder as u8);
        if zero {
            break;
        }
    }
    digits.reverse();
    let mut text = String::from_utf8(digits).unwrap_or_default();
    while text.len() > 1 && text.starts_with('0') {
        text.remove(0);
    }
    text
}

fn new_guid(rng: &mut impl Rng) -> String {
    let mut bytes = [0u8; 16];
    rng.fill(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = to_hex(&bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Lowercase hex encoding.
pub fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Lowercase hex decoding; `None` when the input is malformed.
pub fn from_hex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let digits = text.as_bytes();
    let mut out = Vec::with_capacity(text.len() / 2);
    for pair in digits.as_chunks::<2>().0 {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
    }
    Some(out)
}

/// Seconds since the Unix epoch.
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Milliseconds since the Unix epoch.
pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths() -> (tempfile::TempDir, AppPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(dir.path());
        (dir, paths)
    }

    #[test]
    fn mid_matches_the_reference_client() {
        // The provider's DEFAULT_MID is exactly this value.
        assert_eq!(
            mid_from_guid("550e8400-e29b-41d4-a716-446655440000"),
            "308741372901437977228425563242293240765"
        );
        assert_eq!(decimal_of_bytes(&[0x01]), "1");
        assert_eq!(decimal_of_bytes(&[0xff, 0xff]), "65535");
        assert_eq!(decimal_of_bytes(&[0]), "0");
    }

    #[test]
    fn generated_identity_is_stable_and_plausible() {
        let device = DeviceIdentity::generate();
        assert_eq!(device.guid.len(), 36);
        assert_eq!(device.mid, mid_from_guid(&device.guid));
        assert_eq!(device.dfid, "-");
        assert!(!device.webgl.is_empty());
        let again = DeviceIdentity::from_guid(&device.guid, &mut rand::rng());
        assert_eq!(again.mid, device.mid);
        assert_eq!(again.guid, device.guid);
    }

    #[test]
    fn device_identity_roundtrips_through_disk() {
        let (_dir, paths) = temp_paths();
        let created = DeviceIdentity::load_or_create(&paths).unwrap();
        let loaded = DeviceIdentity::load_or_create(&paths).unwrap();
        assert_eq!(created, loaded);
        assert!(paths.device_file().exists());
    }

    #[test]
    fn corrupt_device_file_is_backed_up_and_regenerated() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::at(dir.path());
        paths.ensure().expect("paths");
        let file = paths.device_file();
        let original = "{not a device";
        std::fs::write(&file, original).expect("write");
        let first = DeviceIdentity::load_or_create(&paths).expect("regenerated device");
        assert!(!first.guid.is_empty() && !first.mid.is_empty());
        let backup = file.with_extension("json.bak");
        assert_eq!(std::fs::read_to_string(&backup).expect("backup"), original);
        // The regenerated identity is now stable across launches.
        let second = DeviceIdentity::load_or_create(&paths).expect("reload");
        assert_eq!(second.guid, first.guid);
        assert_eq!(second.mid, first.mid);
    }

    #[test]
    fn auth_material_roundtrips_through_dpapi() {
        let (_dir, paths) = temp_paths();
        let device = DeviceIdentity::generate();
        let mut material = AuthMaterial::new(Platform::Lite, 42, "tok_abcdef", device);
        material.t1 = "t1value".to_string();
        material.vip_type = 2;
        AccountFile::save(&paths, &material).unwrap();
        let loaded = AccountFile::load(&paths).unwrap().expect("stored account");
        assert_eq!(loaded, material);
        let raw = std::fs::read_to_string(paths.account_file()).unwrap();
        assert!(!raw.contains("tok_abcdef"), "token must not be readable");
        assert!(raw.contains("dpapi-current-user") == mm_secret::available());
    }

    #[test]
    fn save_keeps_a_backup_and_clear_removes_the_live_file() {
        let (_dir, paths) = temp_paths();
        let device = DeviceIdentity::generate();
        let first = AuthMaterial::new(Platform::Lite, 1, "a", device.clone());
        AccountFile::save(&paths, &first).unwrap();
        let second = AuthMaterial::new(Platform::Lite, 2, "b", device);
        AccountFile::save(&paths, &second).unwrap();
        assert!(paths.account_file().with_extension("json.bak").exists());
        AccountFile::clear(&paths).unwrap();
        assert!(!paths.account_file().exists());
        assert!(AccountFile::load(&paths).unwrap().is_none());
    }

    #[test]
    fn cookie_header_is_ordered_and_complete() {
        let device = DeviceIdentity::generate();
        let mut material = AuthMaterial::new(Platform::Lite, 7, "tok", device);
        material.t1 = "t1".into();
        material.vip_type = 1;
        assert_eq!(
            material.cookie_header(),
            "token=tok; userid=7; t1=t1; vip_type=1"
        );
        assert_eq!(material.token_hint(), "tok");
        assert!(material.vip());
        assert_eq!(material.vip_label(), "VIP");
    }

    #[test]
    fn hex_helpers_roundtrip() {
        let bytes = [0u8, 1, 0x7f, 0xff, 0xab];
        let hex = to_hex(&bytes);
        assert_eq!(hex, "00017fffab");
        assert_eq!(from_hex(&hex).unwrap(), bytes);
        assert!(from_hex("abc").is_none());
        assert!(from_hex("zz").is_none());
    }

    #[test]
    fn corrupt_account_file_reports_an_error() {
        let (_dir, paths) = temp_paths();
        std::fs::create_dir_all(paths.root()).unwrap();
        std::fs::write(paths.account_file(), "{not json}").unwrap();
        assert!(AccountFile::load(&paths).is_err());
    }

    fn material_for(expiry_ms: Option<u64>, saved_at: u64) -> AuthMaterial {
        let mut material = AuthMaterial::new(Platform::Lite, 9, "tok", DeviceIdentity::generate());
        material.expires_at_ms = expiry_ms;
        material.saved_at = saved_at;
        material
    }

    #[test]
    fn a_fresh_login_expires_after_the_ttl() {
        let material = AuthMaterial::new(Platform::Lite, 9, "tok", DeviceIdentity::generate());
        let expiry = material.effective_expires_at_ms().expect("expiry");
        let now = now_millis();
        assert!(expiry > now, "expiry must be in the future");
        assert!(expiry <= now + TOKEN_TTL_SECS * 1000);
        assert!(!material.is_expired());
        assert!(!material.is_expired_at(expiry - 1));
        assert!(material.is_expired_at(expiry));
    }

    #[test]
    fn old_files_derive_the_expiry_from_saved_at() {
        let material = material_for(None, 1_700_000_000);
        assert_eq!(
            material.effective_expires_at_ms(),
            Some((1_700_000_000 + TOKEN_TTL_SECS) * 1000)
        );
        assert!(!material.is_expired_at((1_700_000_000 + TOKEN_TTL_SECS) * 1000 - 1));
        assert!(material.is_expired_at((1_700_000_000 + TOKEN_TTL_SECS) * 1000));
    }

    #[test]
    fn a_file_without_any_timestamp_counts_as_expired() {
        let material = material_for(None, 0);
        assert_eq!(material.effective_expires_at_ms(), None);
        assert!(material.is_expired_at(0));
    }

    #[test]
    fn renewing_restarts_the_window() {
        let mut material = material_for(Some(1), 1);
        assert!(material.is_expired_at(now_millis()));
        material.renew();
        assert!(!material.is_expired());
    }

    #[test]
    fn older_credentials_files_still_load() {
        // Files written before automatic refresh have no expiresAtMs key.
        let json = r#"{
            "platform": "lite",
            "userid": 7,
            "token": "tok_abcdef",
            "t1": "",
            "vip_type": 0,
            "vip_token": "",
            "nickname": null,
            "avatar": null,
            "device": {"guid": "g", "mid": "1", "dfid": "-", "dev": "MoreMusic", "mac": "02:00:00:00:00:00", "webgl": "1"},
            "savedAt": 1700000000
        }"#;
        let material: AuthMaterial = serde_json::from_str(json).expect("legacy file");
        assert_eq!(material.saved_at, 1_700_000_000);
        assert_eq!(material.expires_at_ms, None);
        assert_eq!(
            material.effective_expires_at_ms(),
            Some((1_700_000_000 + TOKEN_TTL_SECS) * 1000)
        );
    }

    #[test]
    fn clearing_the_account_removes_the_previous_backup_too() {
        let (_dir, paths) = temp_paths();
        let first = material_for(Some(1), 1);
        AccountFile::save(&paths, &first).unwrap();
        let second = material_for(Some(2), 2);
        AccountFile::save(&paths, &second).unwrap();
        let backup = paths.account_file().with_extension("json.bak");
        assert!(backup.exists(), "the second save keeps the first as .bak");
        AccountFile::clear(&paths).unwrap();
        assert!(!paths.account_file().exists());
        assert!(
            !backup.exists(),
            "logout must not leave stored credentials behind"
        );
        assert!(AccountFile::load(&paths).unwrap().is_none());
    }

    fn test_material(userid: u64, token: &str) -> AuthMaterial {
        let mut material =
            AuthMaterial::new(Platform::Lite, userid, token, DeviceIdentity::generate());
        material.nickname = Some(format!("user{userid}"));
        material.saved_at = 1_700_000_000 + userid;
        material
    }

    #[test]
    fn store_migrates_v1_and_preserves_legacy_files() {
        let (_dir, paths) = temp_paths();
        let first = test_material(11, "legacy-token-11");
        AccountFile::save(&paths, &first).unwrap();
        let second = test_material(12, "legacy-token-12");
        AccountFile::save(&paths, &second).unwrap();
        let original_bytes = std::fs::read(paths.account_file()).unwrap();

        let store = AccountStore::load(&paths).unwrap();
        assert_eq!(store.current_userid(), Some(12));
        assert_eq!(store.current_auth(), Some(second));
        assert!(paths.accounts_file().exists());
        assert_eq!(
            std::fs::read(paths.account_file()).unwrap(),
            original_bytes,
            "account.json must be left untouched"
        );
        assert_eq!(
            std::fs::read(paths.root().join("account.json.v1.bak")).unwrap(),
            original_bytes
        );
        assert!(paths.account_file().with_extension("json.bak").exists());

        // Later v2 saves never touch account.json or its backups.
        let v1_bak_bytes = std::fs::read(paths.root().join("account.json.v1.bak")).unwrap();
        let mut store = store;
        store
            .save_account(&test_material(13, "tok-13"), true)
            .unwrap();
        assert_eq!(
            std::fs::read(paths.root().join("account.json.v1.bak")).unwrap(),
            v1_bak_bytes
        );
        assert_eq!(std::fs::read(paths.account_file()).unwrap(), original_bytes);
        // Reloading accounts.json does not re-run migration.
        let reloaded = AccountStore::load(&paths).unwrap();
        assert_eq!(reloaded.infos().len(), 2);
        assert_eq!(reloaded.current_userid(), Some(13));
    }

    #[test]
    fn store_roundtrip_upsert_activate_deactivate_and_ordering() {
        let (_dir, paths) = temp_paths();
        let mut store = AccountStore::load(&paths).unwrap();
        assert_eq!(store.current_userid(), None);
        store
            .save_account(&test_material(1, "secret-one"), false)
            .unwrap();
        store
            .save_account(&test_material(2, "secret-two"), true)
            .unwrap();
        let mut updated = test_material(1, "secret-one-new");
        updated.vip_type = 2;
        store.save_account(&updated, false).unwrap();
        assert_eq!(store.current_userid(), Some(2));
        assert_eq!(store.infos().len(), 2);
        assert_eq!(
            store.infos()[0].userid,
            1,
            "most recently saved sorts first"
        );
        assert_eq!(store.infos()[0].vip_type, 2);

        // Raw file must not contain plaintext tokens in hex either.
        let raw = std::fs::read_to_string(paths.accounts_file()).unwrap();
        assert!(!raw.contains("secret-one-new"));
        assert_eq!(raw.contains("dpapi-current-user"), mm_secret::available());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(paths.accounts_file())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let mut reloaded = AccountStore::load(&paths).unwrap();
        assert_eq!(reloaded.current_userid(), Some(2));
        assert_eq!(reloaded.current_auth().unwrap().token, "secret-two");
        assert!(reloaded.activate(99).unwrap().is_none());
        assert_eq!(reloaded.current_userid(), Some(2));
        let activated = reloaded.activate(1).unwrap().unwrap();
        assert_eq!(activated.token, "secret-one-new");
        reloaded.deactivate().unwrap();
        assert_eq!(reloaded.current_userid(), None);
        assert!(reloaded.current_auth().is_none());
        assert_eq!(reloaded.infos().len(), 2);
        let guest = AccountStore::load(&paths).unwrap();
        assert_eq!(
            guest.current_userid(),
            None,
            "guest session survives reload"
        );
        assert_eq!(guest.infos().len(), 2);
    }

    #[test]
    fn store_remove_switches_or_goes_guest_and_cleans_backup() {
        let (_dir, paths) = temp_paths();
        let mut store = AccountStore::load(&paths).unwrap();
        store
            .save_account(&test_material(1, "tok-aaa-1"), false)
            .unwrap();
        store
            .save_account(&test_material(2, "tok-bbb-2"), true)
            .unwrap();
        store
            .save_account(&test_material(3, "tok-ccc-3"), false)
            .unwrap();
        // Account 2 is current; account 3 was saved most recently without switching,
        // so 3 has the largest last_used_at. Make 1 the most recently used.
        store.activate(1).unwrap();
        store.activate(2).unwrap();
        assert_eq!(store.current_userid(), Some(2));

        let next = store.remove(2, true).unwrap().expect("switch to next");
        assert_ne!(next.userid, 2);
        assert_eq!(store.current_userid(), Some(next.userid));
        assert_eq!(store.infos().len(), 2);
        let raw = std::fs::read_to_string(paths.accounts_file()).unwrap();
        assert!(!raw.contains("tok-bbb-2"));
        // Removing account 2 never leaves a .bak that still contains its entry.
        let bak_path = paths.root().join("accounts.json.bak");
        assert!(
            !bak_path.exists(),
            "removal must not keep a .bak with deleted token"
        );

        let remaining = store.infos().into_iter().next().unwrap().userid;
        let none = store.remove(remaining, false).unwrap();
        assert!(none.is_none());
        assert_eq!(store.current_userid(), None);
        assert!(store.current_auth().is_none());
        // Removing non-current id leaves current unchanged.
        store
            .save_account(&test_material(5, "tok-five"), true)
            .unwrap();
        assert!(store.remove(999, false).unwrap().is_none());
        assert_eq!(store.current_userid(), Some(5));
        // Remove non-current existing id leaves current unchanged too.
        store
            .save_account(&test_material(6, "tok-six"), false)
            .unwrap();
        assert!(store.remove(6, false).unwrap().is_none());
        assert_eq!(store.current_userid(), Some(5));
    }

    #[test]
    fn corrupt_accounts_json_is_backed_up_and_recovers_valid_entries() {
        let (_dir, paths) = temp_paths();
        let mut store = AccountStore::load(&paths).unwrap();
        store
            .save_account(&test_material(21, "tok-21"), true)
            .unwrap();
        store
            .save_account(&test_material(22, "tok-22"), false)
            .unwrap();

        // Totally corrupt JSON: backed up to .bak and empty store returned.
        std::fs::write(paths.accounts_file(), "{broken json").unwrap();
        let recovered = AccountStore::load(&paths).unwrap();
        assert!(recovered.infos().is_empty());
        assert_eq!(
            std::fs::read_to_string(paths.root().join("accounts.json.bak")).unwrap(),
            "{broken json"
        );

        // One bad entry and valid entries: valid entries survive.
        let mut fresh = AccountStore::load(&paths).unwrap();
        fresh
            .save_account(&test_material(21, "tok-21"), true)
            .unwrap();
        fresh
            .save_account(&test_material(22, "tok-22"), false)
            .unwrap();
        let raw = std::fs::read_to_string(paths.accounts_file()).unwrap();
        let mut doc: serde_json::Value = serde_json::from_str(&raw).unwrap();
        doc["accounts"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "userid": 999,
                "enc": "unknown-scheme",
                "data": "zzzz"
            }));
        std::fs::write(paths.accounts_file(), serde_json::to_string(&doc).unwrap()).unwrap();
        let recovered = AccountStore::load(&paths).unwrap();
        assert_eq!(recovered.infos().len(), 2);
        assert!(recovered.infos().iter().all(|i| i.userid != 999));
    }
}
