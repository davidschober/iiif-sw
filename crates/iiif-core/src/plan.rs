//! Turns a parsed [`ImageRequest`] plus the source dimensions into concrete pixel
//! operations. A server (e.g. rust-iiif with libvips) and the WASM client execute the
//! same plan, so a tile rendered in the browser matches one rendered on the server.

use crate::types::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// Region of the full-resolution source to extract.
    pub region: Rect,
    /// Output size before rotation.
    pub width: u32,
    pub height: u32,
    /// Mirror horizontally (applied before rotation, per spec).
    pub mirror: bool,
    /// Clockwise rotation in degrees, normalised to [0, 360).
    pub rotation: f64,
    pub quality: Quality,
    pub format: Format,
}

impl Plan {
    /// Downsampling factor from source to output (>= 1.0 means shrinking).
    pub fn scale_factor(&self) -> f64 {
        let sx = self.region.w as f64 / self.width as f64;
        let sy = self.region.h as f64 / self.height as f64;
        sx.min(sy)
    }

    /// Rotation is a multiple of 90 degrees.
    pub fn is_orthogonal_rotation(&self) -> bool {
        (self.rotation % 90.0).abs() < f64::EPSILON
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Limits {
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    pub max_area: Option<u64>,
}

impl Limits {
    /// `maxHeight`, which defaults to `maxWidth` when only that is set (Image API 3, 5.3).
    fn height_limit(&self) -> Option<u32> {
        self.max_height.or(self.max_width)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlanError {
    BadRequest(String),
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlanError::BadRequest(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for PlanError {}

fn bad(msg: impl Into<String>) -> PlanError {
    PlanError::BadRequest(msg.into())
}

pub fn plan(req: &ImageRequest, img_w: u32, img_h: u32, limits: Limits) -> Result<Plan, PlanError> {
    if img_w == 0 || img_h == 0 {
        return Err(bad("Source image has no pixels"));
    }
    let region = resolve_region(&req.region, img_w, img_h)?;
    let (width, height) = resolve_size(&req.size, region.w, region.h, limits)?;
    let rotation = if req.rotation.degrees >= 360.0 { 0.0 } else { req.rotation.degrees };
    Ok(Plan {
        region,
        width,
        height,
        mirror: req.rotation.mirror,
        rotation,
        quality: req.quality,
        format: req.format,
    })
}

fn resolve_region(region: &Region, img_w: u32, img_h: u32) -> Result<Rect, PlanError> {
    let (x, y, w, h) = match *region {
        Region::Full => return Ok(Rect { x: 0, y: 0, w: img_w, h: img_h }),
        Region::Square => {
            let s = img_w.min(img_h);
            return Ok(Rect { x: (img_w - s) / 2, y: (img_h - s) / 2, w: s, h: s });
        }
        Region::Absolute(x, y, w, h) => (x.floor(), y.floor(), w.round(), h.round()),
        Region::Percentage(px, py, pw, ph) => {
            let fw = img_w as f64;
            let fh = img_h as f64;
            let x = (px / 100.0 * fw).round();
            let y = (py / 100.0 * fh).round();
            let w = (pw / 100.0 * fw).round();
            let h = (ph / 100.0 * fh).round();
            (x, y, w, h)
        }
    };
    if w <= 0.0 || h <= 0.0 {
        return Err(bad("Region has zero width or height"));
    }
    if x >= img_w as f64 || y >= img_h as f64 {
        return Err(bad("Region is entirely outside the image"));
    }
    let x = x as u32;
    let y = y as u32;
    // Crop to image bounds (spec: region extending past the edge is truncated).
    let w = (w as u64).min((img_w - x) as u64) as u32;
    let h = (h as u64).min((img_h - y) as u64) as u32;
    Ok(Rect { x, y, w, h })
}

fn resolve_size(size: &Size, rw: u32, rh: u32, limits: Limits) -> Result<(u32, u32), PlanError> {
    let (upscale, inner) = match size {
        Size::Upscale(inner) => (true, inner.as_ref()),
        Size::ScaleAsFull => (true, &Size::Max),
        other => (false, other),
    };
    let fw = rw as f64;
    let fh = rh as f64;
    let round = |v: f64| (v.round() as u32).max(1);

    let (w, h) = match *inner {
        Size::Max => {
            let (w, h) = if upscale { fit_limits(rw, rh, limits, true) } else { (rw, rh) };
            fit_limits(w, h, limits, false)
        }
        Size::Width(w) => (w, round(fh * w as f64 / fw)),
        Size::Height(h) => (round(fw * h as f64 / fh), h),
        Size::WidthHeight(w, h) => (w, h),
        Size::Percentage(p) => (round(fw * p / 100.0), round(fh * p / 100.0)),
        Size::WidthHeightMin(bw, bh) => {
            let mut s = (bw as f64 / fw).min(bh as f64 / fh);
            if !upscale {
                // Lenient: viewers often ask for a thumbnail box larger than tiny
                // sources; return the region unscaled rather than a 400.
                s = s.min(1.0);
            }
            (round(fw * s), round(fh * s))
        }
        Size::ScaleAsFull | Size::Upscale(_) => return Err(bad("Invalid size")),
    };

    if w == 0 || h == 0 {
        return Err(bad("Requested size has zero width or height"));
    }
    if !upscale && (w > rw || h > rh) {
        return Err(bad(format!(
            "Requested size {w}x{h} is larger than region {rw}x{rh}; use ^ to request upscaling"
        )));
    }
    if let Some(mw) = limits.max_width {
        if w > mw {
            return Err(bad(format!("Width {w} exceeds maxWidth {mw}")));
        }
    }
    if let Some(mh) = limits.height_limit() {
        if h > mh {
            return Err(bad(format!("Height {h} exceeds maxHeight {mh}")));
        }
    }
    if let Some(ma) = limits.max_area {
        if w as u64 * h as u64 > ma {
            return Err(bad(format!("Area {} exceeds maxArea {ma}", w as u64 * h as u64)));
        }
    }
    Ok((w, h))
}

/// Scale (w,h), preserving aspect ratio, to satisfy the limits: down only, or
/// with `grow` as large as they allow (`^max`).
fn fit_limits(w: u32, h: u32, limits: Limits, grow: bool) -> (u32, u32) {
    let mut s: f64 = if grow { f64::INFINITY } else { 1.0 };
    if let Some(mw) = limits.max_width {
        s = s.min(mw as f64 / w as f64);
    }
    if let Some(mh) = limits.height_limit() {
        s = s.min(mh as f64 / h as f64);
    }
    if let Some(ma) = limits.max_area {
        s = s.min((ma as f64 / (w as f64 * h as f64)).sqrt());
    }
    if !s.is_finite() {
        return (w, h);
    }
    if !grow {
        s = s.min(1.0);
    }
    (((w as f64 * s).floor() as u32).max(1), ((h as f64 * s).floor() as u32).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_path;
    use crate::parser::IiifPath;

    fn p(path: &str, w: u32, h: u32) -> Result<Plan, PlanError> {
        match parse_path(path).unwrap() {
            IiifPath::Image(req) => plan(&req, w, h, Limits::default()),
            _ => panic!("not an image path"),
        }
    }

    #[test]
    fn edge_tile_is_cropped() {
        let plan = p("x/3584,0,1024,1024/208,/0/default.jpg", 4000, 3000).unwrap();
        assert_eq!(plan.region, Rect { x: 3584, y: 0, w: 416, h: 1024 });
        assert_eq!((plan.width, plan.height), (208, 512));
    }

    #[test]
    fn square_and_pct() {
        let plan = p("x/square/100,/0/default.png", 400, 200).unwrap();
        assert_eq!(plan.region, Rect { x: 100, y: 0, w: 200, h: 200 });
        assert_eq!((plan.width, plan.height), (100, 100));
        let plan = p("x/pct:50,50,50,50/pct:50/0/gray.jpg", 400, 200).unwrap();
        assert_eq!(plan.region, Rect { x: 200, y: 100, w: 200, h: 100 });
        assert_eq!((plan.width, plan.height), (100, 50));
    }

    #[test]
    fn upscale_rules() {
        assert!(p("x/full/800,/0/default.jpg", 400, 200).is_err());
        let plan = p("x/full/^800,/0/default.jpg", 400, 200).unwrap();
        assert_eq!((plan.width, plan.height), (800, 400));
        let plan = p("x/full/!1000,1000/0/default.jpg", 400, 200).unwrap();
        assert_eq!((plan.width, plan.height), (400, 200));
        let plan = p("x/full/!100,100/0/default.jpg", 400, 200).unwrap();
        assert_eq!((plan.width, plan.height), (100, 50));
    }

    #[test]
    fn out_of_bounds() {
        assert!(p("x/500,0,10,10/max/0/default.jpg", 400, 200).is_err());
        assert!(p("x/0,0,0,10/max/0/default.jpg", 400, 200).is_err());
    }

    #[test]
    fn max_respects_limits() {
        let req = match parse_path("x/full/max/0/default.jpg").unwrap() {
            IiifPath::Image(r) => r,
            _ => unreachable!(),
        };
        let plan = plan(&req, 4000, 2000, Limits { max_width: Some(1000), ..Default::default() }).unwrap();
        assert_eq!((plan.width, plan.height), (1000, 500));
    }
}
