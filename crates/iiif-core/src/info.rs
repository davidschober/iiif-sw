use serde::Serialize;

pub const DEFAULT_TILE_SIZE: u32 = 512;

#[derive(Debug, Clone, Serialize)]
pub struct Tile {
    pub width: u32,
    pub height: u32,
    #[serde(rename = "scaleFactors")]
    pub scale_factors: Vec<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SizeEntry {
    pub width: u32,
    pub height: u32,
}

/// A `seeAlso` link (Image API 3, section 5.7). Used to advertise the raw
/// source file so clients can render tiles themselves.
#[derive(Debug, Clone, Serialize)]
pub struct LinkedResource {
    pub id: String,
    pub r#type: String,
    pub format: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<label::Label>,
}

/// Profile URI of the source image service (docs/source-service.md).
pub const SOURCE_SERVICE_PROFILE: &str = "https://github.com/davidschober/rust-iiif/blob/main/docs/source-service.md";

/// A source image service (`ImageSource1`, docs/source-service.md): the file
/// this image service's pixels come from, for client-side rendering.
#[derive(Debug, Clone, Serialize)]
pub struct SourceService {
    pub id: String,
    pub r#type: String,
    pub profile: String,
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub label: label::Label,
}

/// Minimal language map (`{"en": ["..."]}`) without a serde_json dependency.
pub mod label {
    use serde::Serialize;
    use std::collections::BTreeMap;

    #[derive(Debug, Clone, Serialize)]
    #[serde(transparent)]
    pub struct Label(pub BTreeMap<String, Vec<String>>);

    impl Label {
        pub fn en(s: &str) -> Self {
            Label(BTreeMap::from([("en".to_string(), vec![s.to_string()])]))
        }
    }
}

/// MIME type for a source file, from its extension (used for `seeAlso.format`).
pub fn source_mime(path: &str) -> Option<&'static str> {
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "tif" | "tiff" | "ptif" => "image/tiff",
        "jp2" | "j2k" | "jpx" => "image/jp2",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        _ => return None,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageInfo {
    #[serde(rename = "@context")]
    pub context: String,
    pub id: String,
    pub r#type: String,
    pub protocol: String,
    pub profile: String,
    pub width: u32,
    pub height: u32,
    pub tiles: Vec<Tile>,
    pub sizes: Vec<SizeEntry>,
    pub extra_qualities: Vec<String>,
    pub extra_formats: Vec<String>,
    pub extra_features: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub see_also: Vec<LinkedResource>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub service: Vec<SourceService>,
}

impl ImageInfo {
    pub fn new(id: String, width: u32, height: u32) -> Self {
        Self::with_tile_size(id, width, height, DEFAULT_TILE_SIZE)
    }

    pub fn with_tile_size(id: String, width: u32, height: u32, tile: u32) -> Self {
        // Scale factors until the whole image fits in a single tile.
        let mut scale_factors = vec![1u32];
        while width.div_ceil(*scale_factors.last().unwrap()) > tile
            || height.div_ceil(*scale_factors.last().unwrap()) > tile
        {
            scale_factors.push(scale_factors.last().unwrap() * 2);
        }
        // Pre-sized thumbnails: every scale factor that yields an image <= 2048px wide.
        let mut sizes: Vec<SizeEntry> = scale_factors
            .iter()
            .rev()
            .map(|sf| SizeEntry {
                width: width.div_ceil(*sf),
                height: height.div_ceil(*sf),
            })
            .filter(|s| s.width <= 2048 && s.height <= 2048)
            .collect();
        if sizes.is_empty() {
            sizes.push(SizeEntry { width, height });
        }

        Self {
            context: "http://iiif.io/api/image/3/context.json".to_string(),
            id,
            r#type: "ImageService3".to_string(),
            protocol: "http://iiif.io/api/image".to_string(),
            profile: "level2".to_string(),
            width,
            height,
            tiles: vec![Tile { width: tile, height: tile, scale_factors }],
            sizes,
            extra_qualities: vec!["color".into(), "gray".into(), "bitonal".into()],
            extra_formats: vec!["webp".into(), "gif".into(), "tif".into()],
            extra_features: vec![
                "rotationArbitrary".to_string(),
                "mirroring".to_string(),
                "regionSquare".to_string(),
                "sizeUpscaling".to_string(),
            ],
            see_also: Vec::new(),
            service: Vec::new(),
        }
    }
}

impl ImageInfo {
    /// Advertise the raw source file (for client-side rendering): as a source
    /// image service (client 0.2+) and, for 0.1.x clients, as `seeAlso`.
    pub fn with_source(mut self, url: String, format: &str) -> Self {
        self.service.push(SourceService {
            id: url.clone(),
            r#type: "ImageSource1".into(),
            profile: SOURCE_SERVICE_PROFILE.into(),
            format: format.into(),
            width: self.width,
            height: self.height,
            label: label::Label::en("Source image for client-side rendering"),
        });
        self.see_also.push(LinkedResource {
            id: url,
            r#type: "Dataset".into(),
            format: format.into(),
            label: Some(label::Label::en("Source image")),
        });
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn see_also_source() {
        let info = ImageInfo::new("x".into(), 10, 10);
        assert!(info.see_also.is_empty() && info.service.is_empty());
        let info = info.with_source("http://h/source/x.tif".into(), source_mime("x.tif").unwrap());
        assert_eq!(info.see_also[0].format, "image/tiff");
        assert_eq!(info.see_also[0].r#type, "Dataset");
        let svc = &info.service[0];
        assert_eq!((svc.r#type.as_str(), svc.profile.as_str()), ("ImageSource1", SOURCE_SERVICE_PROFILE));
        assert_eq!((svc.id.as_str(), svc.format.as_str()), ("http://h/source/x.tif", "image/tiff"));
        assert_eq!((svc.width, svc.height), (10, 10));
        assert_eq!(source_mime("a/b.JP2"), Some("image/jp2"));
        assert_eq!(source_mime("doc.pdf"), None);
    }

    /// The exact JSON the server publishes (docs/source-service.md).
    #[test]
    fn source_advertised_as_service_and_see_also() {
        let info = ImageInfo::new("http://h/iiif/x.tif".into(), 6000, 4000)
            .with_source("http://h/source/x.tif".into(), "image/tiff");
        let v = serde_json::to_value(&info).unwrap();
        assert_eq!(
            v["service"],
            serde_json::json!([{
                "id": "http://h/source/x.tif",
                "type": "ImageSource1",
                "profile": "https://github.com/davidschober/rust-iiif/blob/main/docs/source-service.md",
                "format": "image/tiff",
                "width": 6000,
                "height": 4000,
                "label": { "en": ["Source image for client-side rendering"] }
            }])
        );
        // Kept for client 0.1.x.
        assert_eq!(v["seeAlso"][0]["id"], "http://h/source/x.tif");
        assert_eq!(v["seeAlso"][0]["type"], "Dataset");
        // Neither appears without a source.
        let bare = serde_json::to_value(ImageInfo::new("x".into(), 1, 1)).unwrap();
        assert!(bare.get("service").is_none() && bare.get("seeAlso").is_none());
    }

    #[test]
    fn scale_factors() {
        let info = ImageInfo::new("x".into(), 4000, 3000);
        assert_eq!(info.tiles[0].scale_factors, vec![1, 2, 4, 8]);
        assert_eq!(info.sizes.last().unwrap().width, 2000);
        assert_eq!(info.sizes[0].width, 500);
    }
}
