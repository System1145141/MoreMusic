//! Credential sealing for MoreMusic.
//!
//! This is the only crate in the workspace that permits `unsafe`: it wraps the
//! Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`) so that
//! `account.json` is bound to the current Windows user account. Every other crate
//! keeps `#![forbid(unsafe_code)]`.
//!
//! On non-Windows targets the functions report [`SecretError::Unsupported`] and the
//! caller stores plaintext with restrictive permissions instead.
#![allow(unsafe_code)]

/// Scheme name written into files sealed with the current-user DPAPI.
pub const SCHEME: &str = "dpapi-current-user";

/// Scheme name written when sealing is unavailable (plaintext fallback).
pub const PLAIN_SCHEME: &str = "plain";

/// Failure modes of the sealing layer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecretError {
    /// The platform has no DPAPI implementation.
    #[error("当前平台不支持 DPAPI，凭据将以明文保存")]
    Unsupported,
    /// Empty input has nothing to seal.
    #[error("待加密数据为空")]
    Empty,
    /// The DPAPI call itself failed.
    #[error("DPAPI 调用失败: {0}")]
    Dpapi(String),
}

/// Whether sealing with an OS keychain is available on this platform.
pub fn available() -> bool {
    cfg!(windows)
}

/// Seal `plain` so only the current OS user can open it.
#[cfg(windows)]
pub fn protect(plain: &[u8]) -> Result<Vec<u8>, SecretError> {
    imp::protect(plain)
}

/// Seal `plain` so only the current OS user can open it.
#[cfg(not(windows))]
pub fn protect(plain: &[u8]) -> Result<Vec<u8>, SecretError> {
    if plain.is_empty() {
        return Err(SecretError::Empty);
    }
    Err(SecretError::Unsupported)
}

/// Open a blob produced by [`protect`].
#[cfg(windows)]
pub fn unprotect(cipher: &[u8]) -> Result<Vec<u8>, SecretError> {
    imp::unprotect(cipher)
}

/// Open a blob produced by [`protect`].
#[cfg(not(windows))]
pub fn unprotect(cipher: &[u8]) -> Result<Vec<u8>, SecretError> {
    if cipher.is_empty() {
        return Err(SecretError::Empty);
    }
    Err(SecretError::Unsupported)
}

#[cfg(windows)]
mod imp {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    use windows::core::PCWSTR;

    use crate::SecretError;

    fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: bytes.len() as u32,
            pbData: bytes.as_ptr() as *mut u8,
        }
    }

    /// Copy an out-blob into a Vec and release the local allocation.
    unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        if out.pbData.is_null() || out.cbData == 0 {
            return Vec::new();
        }
        let data = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
        unsafe {
            let _ = LocalFree(HLOCAL(out.pbData as *mut core::ffi::c_void));
        }
        data
    }

    pub fn protect(plain: &[u8]) -> Result<Vec<u8>, SecretError> {
        if plain.is_empty() {
            return Err(SecretError::Empty);
        }
        let input = blob(plain);
        let mut out = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
        .map_err(|err| SecretError::Dpapi(err.message()))?;
        let sealed = unsafe { take(out) };
        if sealed.is_empty() {
            return Err(SecretError::Dpapi("返回了空密文".to_string()));
        }
        Ok(sealed)
    }

    pub fn unprotect(cipher: &[u8]) -> Result<Vec<u8>, SecretError> {
        if cipher.is_empty() {
            return Err(SecretError::Empty);
        }
        let input = blob(cipher);
        let mut out = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
        .map_err(|err| SecretError::Dpapi(err.message()))?;
        let plain = unsafe { take(out) };
        if plain.is_empty() {
            return Err(SecretError::Dpapi("返回了空明文".to_string()));
        }
        Ok(plain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn availability_matches_platform() {
        assert_eq!(available(), cfg!(windows));
    }

    #[test]
    fn empty_input_is_rejected() {
        assert_eq!(protect(&[]), Err(SecretError::Empty));
    }

    #[cfg(windows)]
    #[test]
    fn roundtrip_hides_the_token() {
        let plain = b"token=abc123; userid=42";
        let sealed = protect(plain).expect("dpapi protect");
        assert_ne!(sealed.as_slice(), plain.as_slice());
        assert!(!sealed.windows(plain.len()).any(|w| w == plain));
        let opened = unprotect(&sealed).expect("dpapi unprotect");
        assert_eq!(opened, plain);
    }

    #[cfg(not(windows))]
    #[test]
    fn unsupported_platform_reports_it() {
        assert_eq!(protect(b"x"), Err(SecretError::Unsupported));
        assert_eq!(unprotect(b"x"), Err(SecretError::Unsupported));
    }
}
