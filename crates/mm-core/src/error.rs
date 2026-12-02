//! Error type shared across crates.

/// Crate-wide result alias.
pub type Result<T> = std::result::Result<T, MError>;

/// Every failure MoreMusic surfaces to the user.
#[derive(Debug, thiserror::Error)]
pub enum MError {
    /// Filesystem failure.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// Configuration parse/serialize failure.
    #[error("config: {0}")]
    Config(String),
    /// Audio device or output failure.
    #[error("audio: {0}")]
    Audio(String),
    /// Decoding failure.
    #[error("decode: {0}")]
    Decode(String),
    /// Database failure.
    #[error("database: {0}")]
    Db(String),
    /// Network failure.
    #[error("network: {0}")]
    Network(String),
    /// Lyrics failure.
    #[error("lyrics: {0}")]
    Lyrics(String),
    /// Provider failure.
    #[error("provider: {0}")]
    Provider(String),
    /// Account/login failure (expired token, rejected code, refused QR).
    #[error("auth: {0}")]
    Auth(String),
    /// Feature not implemented or unavailable in this build.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// Anything else.
    #[error("{0}")]
    Other(String),
}

impl MError {
    /// Build an `Other` error from anything displayable.
    pub fn other(msg: impl std::fmt::Display) -> Self {
        Self::Other(msg.to_string())
    }

    /// Build an `Unsupported` error.
    pub fn unsupported(msg: impl std::fmt::Display) -> Self {
        Self::Unsupported(msg.to_string())
    }
}

impl From<toml::de::Error> for MError {
    fn from(e: toml::de::Error) -> Self {
        Self::Config(e.to_string())
    }
}

impl From<toml::ser::Error> for MError {
    fn from(e: toml::ser::Error) -> Self {
        Self::Config(e.to_string())
    }
}
