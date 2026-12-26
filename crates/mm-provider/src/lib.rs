//! Music providers: local library bridge and Kugou online source.
#![forbid(unsafe_code)]

pub mod auth;
pub mod client;
pub mod kugou;
pub mod lyric_codec;
pub mod lyric_match;
pub mod models;
pub mod signing;
pub(crate) mod v070;

pub use auth::{
    LoginClient, OpenplatQrStatus, QqQrSession, QrStatus, QrTicket, ThirdPartyQrKind,
    ThirdPartyQrTicket, WxQrSession, is_mobile, mask_mobile, parse_token_import,
};
pub use client::{KugouClient, REFERER, SignMode, USER_AGENT};
pub use kugou::KugouProvider;
pub use models::{QualityCandidate, TrackId, UrlItem, parse_expiry, pick_candidate};

use mm_core::config::ProviderSettings;

/// Build the Kugou provider from user settings.
///
/// The returned value is cheap to construct and shares one HTTP agent for the
/// whole lifetime of the provider.
pub fn kugou(cfg: &ProviderSettings) -> KugouProvider {
    KugouProvider::new(cfg)
}

/// Crate identity, useful in --selftest output.
pub const CRATE: &str = "mm-provider";

/// Semantic version of this crate.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
