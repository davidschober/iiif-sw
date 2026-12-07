use crate::types::*;

pub fn parse_region(s: &str) -> Option<Region> {
    if s == "full" {
        return Some(Region::Full);
    }
    if s == "square" {
        return Some(Region::Square);
    }

    let (pct, rest) = match s.strip_prefix("pct:") {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let parts: Vec<&str> = rest.split(',').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut v = [0f64; 4];
    for (i, p) in parts.iter().enumerate() {
        let n: f64 = p.parse().ok()?;
        if !n.is_finite() || n < 0.0 {
            return None;
        }
        v[i] = n;
    }
    if pct {
        Some(Region::Percentage(v[0], v[1], v[2], v[3]))
    } else {
        Some(Region::Absolute(v[0], v[1], v[2], v[3]))
    }
}

pub fn parse_size(s: &str) -> Option<Size> {
    if let Some(rest) = s.strip_prefix('^') {
        if rest == "max" {
            return Some(Size::ScaleAsFull);
        }
        let inner = parse_size_inner(rest)?;
        return Some(Size::Upscale(Box::new(inner)));
    }
    parse_size_inner(s)
}

fn parse_size_inner(s: &str) -> Option<Size> {
    if let Some(rest) = s.strip_prefix('!') {
        let (w, h) = rest.split_once(',')?;
        return Some(Size::WidthHeightMin(w.parse().ok()?, h.parse().ok()?));
    }
    if s == "max" {
        return Some(Size::Max);
    }
    if let Some(rest) = s.strip_prefix("pct:") {
        let n: f64 = rest.parse().ok()?;
        if !n.is_finite() || n <= 0.0 {
            return None;
        }
        return Some(Size::Percentage(n));
    }
    let (w, h) = s.split_once(',')?;
    match (w, h) {
        ("", "") => None,
        ("", h) => Some(Size::Height(h.parse().ok()?)),
        (w, "") => Some(Size::Width(w.parse().ok()?)),
        (w, h) => Some(Size::WidthHeight(w.parse().ok()?, h.parse().ok()?)),
    }
}

pub fn parse_rotation(s: &str) -> Option<Rotation> {
    let (mirror, rest) = match s.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let degrees: f64 = rest.parse().ok()?;
    if !(0.0..=360.0).contains(&degrees) {
        return None;
    }
    Some(Rotation { degrees, mirror })
}

pub fn parse_quality(s: &str) -> Option<Quality> {
    match s {
        "default" => Some(Quality::Default),
        "color" => Some(Quality::Color),
        "gray" => Some(Quality::Gray),
        "bitonal" => Some(Quality::Bitonal),
        _ => None,
    }
}

pub fn parse_format(s: &str) -> Option<Format> {
    match s {
        "jpg" | "jpeg" => Some(Format::Jpg),
        "png" => Some(Format::Png),
        "tif" | "tiff" => Some(Format::Tif),
        "webp" => Some(Format::Webp),
        "gif" => Some(Format::Gif),
        "pdf" => Some(Format::Pdf),
        _ => None,
    }
}

/// A parsed IIIF Image API path (everything after `/iiif/3/`).
#[derive(Debug, Clone, PartialEq)]
pub enum IiifPath {
    Info { identifier: String },
    Image(ImageRequest),
    /// `/iiif/3/{id}` with nothing after it: spec says redirect to info.json
    Base { identifier: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParseError {
    Invalid(&'static str),
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParseError::Invalid(m) => write!(f, "{m}"),
        }
    }
}

/// Parse `{identifier}/info.json` or `{identifier}/{region}/{size}/{rotation}/{quality}.{format}`.
/// Identifiers may contain slashes (S3 / Internet Archive style keys).
pub fn parse_path(full_path: &str) -> Result<IiifPath, ParseError> {
    let full_path = full_path.trim_start_matches('/');
    let segments: Vec<&str> = full_path.split('/').collect();
    let len = segments.len();

    if segments.last() == Some(&"info.json") {
        if len < 2 {
            return Err(ParseError::Invalid("Missing identifier"));
        }
        return Ok(IiifPath::Info { identifier: segments[..len - 1].join("/") });
    }

    if len >= 5 {
        // Only treat it as an image request if the tail actually looks like one,
        // otherwise fall through to a "base URI" for identifiers with many slashes.
        if let Some((quality_str, format_str)) = segments[len - 1].rsplit_once('.') {
            if let (Some(quality), Some(format)) = (parse_quality(quality_str), parse_format(format_str)) {
                let region = parse_region(segments[len - 4]).ok_or(ParseError::Invalid("Invalid region"))?;
                let size = parse_size(segments[len - 3]).ok_or(ParseError::Invalid("Invalid size"))?;
                let rotation = parse_rotation(segments[len - 2]).ok_or(ParseError::Invalid("Invalid rotation"))?;
                return Ok(IiifPath::Image(ImageRequest {
                    identifier: segments[..len - 4].join("/"),
                    region,
                    size,
                    rotation,
                    quality,
                    format,
                }));
            }
        }
    }

    if full_path.is_empty() {
        return Err(ParseError::Invalid("Missing identifier"));
    }
    Ok(IiifPath::Base { identifier: full_path.trim_end_matches('/').to_string() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_size() {
        assert_eq!(parse_size("max"), Some(Size::Max));
        assert_eq!(parse_size("^max"), Some(Size::ScaleAsFull));
        assert_eq!(parse_size("pct:50"), Some(Size::Percentage(50.0)));
        assert_eq!(parse_size("100,"), Some(Size::Width(100)));
        assert_eq!(parse_size(",100"), Some(Size::Height(100)));
        assert_eq!(parse_size("100,200"), Some(Size::WidthHeight(100, 200)));
        assert_eq!(parse_size("!100,200"), Some(Size::WidthHeightMin(100, 200)));
        assert_eq!(parse_size("^!100,200"), Some(Size::Upscale(Box::new(Size::WidthHeightMin(100, 200)))));
        assert_eq!(parse_size("^pct:150"), Some(Size::Upscale(Box::new(Size::Percentage(150.0)))));
        assert_eq!(parse_size(","), None);
        assert_eq!(parse_size("^^max"), None);
    }

    #[test]
    fn test_parse_region() {
        assert_eq!(parse_region("full"), Some(Region::Full));
        assert_eq!(parse_region("0,0,512,512"), Some(Region::Absolute(0.0, 0.0, 512.0, 512.0)));
        assert_eq!(parse_region("pct:10,10,50.5,50"), Some(Region::Percentage(10.0, 10.0, 50.5, 50.0)));
        assert_eq!(parse_region("-1,0,10,10"), None);
        assert_eq!(parse_region("1,2,3"), None);
    }

    #[test]
    fn test_parse_rotation() {
        assert_eq!(parse_rotation("90"), Some(Rotation { degrees: 90.0, mirror: false }));
        assert_eq!(parse_rotation("!180"), Some(Rotation { degrees: 180.0, mirror: true }));
        assert_eq!(parse_rotation("400"), None);
    }

    #[test]
    fn test_parse_path() {
        assert_eq!(
            parse_path("a/b/c.tif/info.json"),
            Ok(IiifPath::Info { identifier: "a/b/c.tif".into() })
        );
        match parse_path("item/sub/file.jp2/0,0,512,512/512,/0/default.jpg").unwrap() {
            IiifPath::Image(r) => {
                assert_eq!(r.identifier, "item/sub/file.jp2");
                assert_eq!(r.size, Size::Width(512));
                assert_eq!(r.format, Format::Jpg);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(parse_path("x.tif"), Ok(IiifPath::Base { identifier: "x.tif".into() }));
        assert!(parse_path("x.tif/bad/max/0/default.jpg").is_err());
    }
}
