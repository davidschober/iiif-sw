use std::fmt;

#[derive(Debug)]
pub enum Error {
    /// The listed blocks (see `store::BLOCK_SIZE`) and byte ranges `[start, end)`
    /// must be fetched before retrying.
    NeedData { blocks: Vec<u64>, ranges: Vec<(u64, u64)> },
    /// A ranged source this module can only decode once it has the whole file
    /// (e.g. a JPEG 2000 without a TLM index). The Service Worker should download it.
    Whole(String),
    /// Valid request this module can't render (format, colour model, size cap...).
    /// The Service Worker should let the server handle it.
    Fallback(String),
    /// The IIIF request itself is invalid (maps to HTTP 400).
    BadRequest(String),
    /// Corrupt or undecodable data.
    Decode(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NeedData { blocks, ranges } => {
                write!(f, "need {} block(s), {} range(s)", blocks.len(), ranges.len())
            }
            Error::Whole(m) => write!(f, "whole file needed: {m}"),
            Error::Fallback(m) => write!(f, "fallback: {m}"),
            Error::BadRequest(m) => write!(f, "bad request: {m}"),
            Error::Decode(m) => write!(f, "decode error: {m}"),
        }
    }
}

impl From<iiif_core::PlanError> for Error {
    fn from(e: iiif_core::PlanError) -> Self {
        Error::BadRequest(e.to_string())
    }
}

impl From<image::ImageError> for Error {
    fn from(e: image::ImageError) -> Self {
        match e {
            image::ImageError::Unsupported(u) => Error::Fallback(u.to_string()),
            image::ImageError::Limits(l) => Error::Fallback(l.to_string()),
            other => Error::Decode(other.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
