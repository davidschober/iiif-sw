//! Small pieces shared by the sources that read an image tile by tile.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::rc::Rc;

use iiif_core::Rect;
use image::RgbaImage;

/// Decoded tiles under a byte budget, the oldest evicted first. The newest entry
/// is always kept, even when it alone is over budget.
pub struct TileCache<K, V> {
    entries: HashMap<K, (Rc<V>, usize)>,
    order: VecDeque<K>,
    bytes: usize,
    budget: usize,
}

impl<K: Copy + Eq + Hash, V> TileCache<K, V> {
    pub fn new(budget: usize) -> Self {
        Self { entries: HashMap::new(), order: VecDeque::new(), bytes: 0, budget }
    }

    pub fn get(&self, key: &K) -> Option<Rc<V>> {
        self.entries.get(key).map(|(v, _)| v.clone())
    }

    pub fn contains(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    /// Store `value`, which takes `bytes` of memory, and hand it back.
    pub fn insert(&mut self, key: K, value: V, bytes: usize) -> Rc<V> {
        let value = Rc::new(value);
        if let Some((_, old)) = self.entries.insert(key, (value.clone(), bytes)) {
            self.bytes -= old;
            self.order.retain(|k| *k != key);
        }
        self.bytes += bytes;
        self.order.push_back(key);
        while self.bytes > self.budget && self.order.len() > 1 {
            let oldest = self.order.pop_front().expect("len > 1");
            let (_, b) = self.entries.remove(&oldest).expect("ordered keys are cached");
            self.bytes -= b;
        }
        value
    }
}

/// RGBA pixels placed somewhere in the canvas's coordinate space.
pub struct Placed<'a> {
    pub rgba: &'a [u8],
    /// Row length in pixels (may exceed `w` for padded tiles).
    pub stride: u32,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Copy the part of `tile` that overlaps `canvas`, whose top-left corner is at `(cx, cy)`.
pub fn blit(canvas: &mut RgbaImage, (cx, cy): (u32, u32), tile: &Placed) {
    let (cw, ch) = canvas.dimensions();
    let x0 = cx.max(tile.x);
    let y0 = cy.max(tile.y);
    let x1 = (cx + cw).min(tile.x + tile.w);
    let y1 = (cy + ch).min(tile.y + tile.h);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let row = (x1 - x0) as usize * 4;
    let dst: &mut [u8] = canvas;
    for y in y0..y1 {
        let s = ((y - tile.y) as usize * tile.stride as usize + (x0 - tile.x) as usize) * 4;
        let d = ((y - cy) as usize * cw as usize + (x0 - cx) as usize) * 4;
        dst[d..d + row].copy_from_slice(&tile.rgba[s..s + row]);
    }
}

/// The pixels of a `lw`x`lh` level that cover `region` (full-resolution
/// coordinates) when one full-resolution pixel is `sx`x`sy` level pixels.
/// Never empty, never outside the level.
pub fn level_rect(region: Rect, sx: f64, sy: f64, lw: u32, lh: u32) -> Rect {
    let x0 = ((region.x as f64 * sx).floor() as u32).min(lw - 1);
    let y0 = ((region.y as f64 * sy).floor() as u32).min(lh - 1);
    let x1 = (((region.x + region.w) as f64 * sx).ceil() as u32).clamp(x0 + 1, lw);
    let y1 = (((region.y + region.h) as f64 * sy).ceil() as u32).clamp(y0 + 1, lh);
    Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
}

/// Naive CMYK to RGB (no colour profile), as most viewers do.
pub fn cmyk_to_rgb(c: u8, m: u8, y: u8, k: u8) -> [u8; 3] {
    let k = 255 - k as u32;
    [c, m, y].map(|v| ((255 - v as u32) * k / 255) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_evicts_oldest_but_keeps_newest() {
        let mut c = TileCache::new(10);
        c.insert(1, "a", 6);
        c.insert(2, "b", 6);
        assert!(!c.contains(&1) && c.contains(&2));
        c.insert(3, "huge", 50);
        assert!(!c.contains(&2) && c.get(&3).is_some());
        c.insert(3, "small", 1);
        assert_eq!((c.bytes, c.order.len()), (1, 1), "replacing a key frees its old bytes");
    }

    #[test]
    fn blit_copies_only_the_overlap() {
        // A 4x2 canvas at (10, 10); a 3x3 tile (stride 4, padded) at (12, 9).
        let mut canvas = RgbaImage::new(4, 2);
        let rgba: Vec<u8> = (0..4 * 3).flat_map(|i| [i as u8; 4]).collect();
        blit(&mut canvas, (10, 10), &Placed { rgba: &rgba, stride: 4, x: 12, y: 9, w: 3, h: 3 });
        let got: Vec<u8> = canvas.pixels().map(|p| p.0[0]).collect();
        // Tile row 1 (pixels 4..) lands on canvas row 0, columns 2-3; row 2 (8..) on row 1.
        assert_eq!(got, [0, 0, 4, 5, 0, 0, 8, 9]);
    }

    #[test]
    fn level_rect_covers_and_clamps() {
        let r = Rect { x: 3, y: 0, w: 4, h: 100 };
        assert_eq!(level_rect(r, 0.5, 0.5, 10, 10), Rect { x: 1, y: 0, w: 3, h: 10 });
        let past = Rect { x: 50, y: 50, w: 1, h: 1 };
        assert_eq!(level_rect(past, 0.1, 0.1, 5, 5), Rect { x: 4, y: 4, w: 1, h: 1 });
    }

    #[test]
    fn cmyk() {
        assert_eq!(cmyk_to_rgb(0, 0, 0, 0), [255, 255, 255]);
        assert_eq!(cmyk_to_rgb(255, 0, 0, 0), [0, 255, 255]);
        assert_eq!(cmyk_to_rgb(0, 0, 0, 255), [0, 0, 0]);
    }
}
