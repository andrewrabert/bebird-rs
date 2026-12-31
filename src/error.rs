//! Error types for the Bebird protocol stack, media capture, and UI runtime.

use thiserror::Error;

/// Unified error type returned by protocol operations and client sessions.
#[derive(Debug, Error)]
pub enum Error {
    #[error("network/IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("request timed out")]
    Timeout,

    #[error("invalid packet magic or header")]
    BadHeader,

    #[error("board info checksum mismatch (expected 0x{expected:02x}, got 0x{actual:02x})")]
    ChecksumMismatch { expected: u8, actual: u8 },

    #[error("invalid or malformed response: {0}")]
    InvalidResponse(String),

    #[error("invalid video frame: {0}")]
    InvalidFrame(&'static str),

    #[error("JSON serialization/deserialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("image decode/encode error: {0}")]
    Image(#[from] image::ImageError),

    #[error("JPEG decode error: {0}")]
    Jpeg(String),

    #[error("command not supported by {0} protocol family")]
    Unsupported(&'static str),

    #[error("payload exceeds maximum length ({len} > {max})")]
    PayloadTooLarge { len: usize, max: usize },

    #[error("device disconnected")]
    Disconnected,

    #[cfg(target_os = "android")]
    #[error("Android JNI error: {0}")]
    Jni(#[from] jni::errors::Error),
}

pub type Result<T> = std::result::Result<T, Error>;
