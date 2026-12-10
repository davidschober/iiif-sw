//! Shared IIIF Image API v3 logic used by both a server (e.g. `rust-iiif`)
//! and the browser-side WASM renderer (`iiif-wasm`).

pub mod info;
pub mod parser;
pub mod plan;
pub mod types;

pub use info::ImageInfo;
pub use parser::{IiifPath, ImageParams, parse_image_params, parse_path};
pub use plan::{Limits, Plan, PlanError, Rect, plan};
pub use types::*;
