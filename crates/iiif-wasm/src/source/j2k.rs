//! JPEG 2000 codestream index: where every tile-part lives, and how to build a
//! smaller codestream that holds a single tile.
//!
//! See `docs/jp2-range-requests.md`. The index comes from the main header's TLM
//! marker (an index of every tile-part's length) or, when the whole file is in
//! memory, from walking the `SOT` chain. A tile is then decoded on its own by
//! rewriting SIZ so the image is just that tile, at its absolute position on the
//! reference grid, which keeps the wavelet and precinct grids (and so the packets)
//! unchanged.

use crate::error::{Error, Result};
use crate::store::Store;

/// Bytes read past a header miss, so parsing a header costs few round trips.
const HEADER_READ_AHEAD: u64 = 64 * 1024;
/// A tile-part this short (SOT + SOD) carries no packet data.
const EMPTY_PART: u64 = 14;

// Markers.
const SOC: u16 = 0xFF4F;
const SIZ: u16 = 0xFF51;
const COD: u16 = 0xFF52;
const COC: u16 = 0xFF53;
const TLM: u16 = 0xFF55;
const PLM: u16 = 0xFF57;
const POC: u16 = 0xFF5F;
const PPM: u16 = 0xFF60;
const SOT: u16 = 0xFF90;
const SOD: u16 = 0xFF93;
const EOC: u16 = 0xFFD9;
/// The SOT segment's length field (Lsot) is always 10.
const LSOT: u16 = 10;

// Progression orders (COD SGcod) in which tile-part k can hold resolution k.
const RLCP: u8 = 1;
const RPCL: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Siz {
    pub x: u32,
    pub y: u32,
    pub xo: u32,
    pub yo: u32,
    pub xt: u32,
    pub yt: u32,
    pub xto: u32,
    pub yto: u32,
}

impl Siz {
    pub fn tiles_across(&self) -> u32 {
        (self.x - self.xto).div_ceil(self.xt)
    }
    pub fn tiles_down(&self) -> u32 {
        (self.y - self.yto).div_ceil(self.yt)
    }
    pub fn width(&self) -> u32 {
        self.x - self.xo
    }
    pub fn height(&self) -> u32 {
        self.y - self.yo
    }
    /// The tiles that overlap `[x0, x1) x [y0, y1)` on the reference grid, row by row.
    pub fn tiles_in(&self, x0: u32, y0: u32, x1: u32, y1: u32) -> Vec<u32> {
        let (tx0, tx1) = ((x0 - self.xto) / self.xt, (x1 - 1 - self.xto) / self.xt);
        let (ty0, ty1) = ((y0 - self.yto) / self.yt, (y1 - 1 - self.yto) / self.yt);
        let across = self.tiles_across();
        (ty0..=ty1).flat_map(|ty| (tx0..=tx1).map(move |tx| ty * across + tx)).collect()
    }
    /// Tile `t`'s image area on the reference grid: `(x0, y0, x1, y1)`.
    pub fn tile_rect(&self, t: u32) -> (u32, u32, u32, u32) {
        let (tx, ty) = (t % self.tiles_across(), t / self.tiles_across());
        let gx = self.xto + tx * self.xt;
        let gy = self.yto + ty * self.yt;
        (gx.max(self.xo), gy.max(self.yo), (gx + self.xt).min(self.x), (gy + self.yt).min(self.y))
    }
}

/// How the tile-part index was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexKind {
    Tlm,
    SotWalk,
}

#[derive(Debug, Clone)]
pub struct Index {
    /// JP2 boxes to keep in front of a synthesized codestream (signature, ftyp,
    /// jp2h). Empty for a raw `.j2k` codestream.
    prefix: Vec<u8>,
    /// Offset in `prefix` of the `ihdr` box's height field.
    ihdr: Option<usize>,
    /// SOC and the main header up to the first SOT, without TLM/PLM.
    main: Vec<u8>,
    /// Offset in `main` of the SIZ marker.
    siz_at: usize,
    pub siz: Siz,
    /// Fewest decomposition levels over all components.
    pub levels: u8,
    /// Per tile: the non-empty tile-parts, in order, as (offset, length).
    pub tiles: Vec<Vec<(u64, u64)>>,
    /// Tile-part `k` of every tile holds exactly resolution `k`.
    pub by_resolution: bool,
    /// Palette images can't be decoded at reduced resolution.
    pub palette: bool,
    pub kind: IndexKind,
}

/// `len` bytes at `off`, or `NeedData` with some read-ahead.
fn get(store: &mut Store, off: u64, len: u64) -> Result<Vec<u8>> {
    if let Some(v) = store.read_bytes(off, len) {
        if (v.len() as u64) < len {
            return Err(Error::Decode("JPEG2000: truncated file".into()));
        }
        return Ok(v);
    }
    let end = (off + len.max(HEADER_READ_AHEAD)).min(store.len());
    store.need(off, end - off);
    Err(store.take_need())
}

fn be16(b: &[u8], i: usize) -> u16 {
    u16::from_be_bytes([b[i], b[i + 1]])
}
fn be32(b: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}
fn bad(m: &str) -> Error {
    Error::Decode(format!("JPEG2000 index: {m}"))
}

/// Find the codestream: returns (prefix boxes to keep, ihdr offset, codestream start, end).
fn locate(store: &mut Store) -> Result<(Vec<u8>, Option<usize>, u64, u64)> {
    let len = store.len();
    let head = get(store, 0, 12.min(len))?;
    if head.len() >= 4 && be16(&head, 0) == SOC && be16(&head, 2) == SIZ {
        return Ok((Vec::new(), None, 0, len));
    }
    let mut prefix = Vec::new();
    let mut ihdr = None;
    let mut off = 0u64;
    while off + 8 <= len {
        let h = get(store, off, 16.min(len - off))?;
        let (mut size, kind) = (be32(&h, 0) as u64, [h[4], h[5], h[6], h[7]]);
        let mut hdr = 8;
        if size == 1 {
            if h.len() < 16 {
                return Err(bad("short XLBox"));
            }
            size = u64::from_be_bytes(h[8..16].try_into().unwrap());
            hdr = 16;
        } else if size == 0 {
            size = len - off;
        }
        if size < hdr || off + size > len {
            return Err(bad("box size"));
        }
        match &kind {
            b"jp2c" => return Ok((prefix, ihdr, off + hdr, off + size)),
            b"jP  " | b"ftyp" | b"jp2h" => {
                let b = get(store, off, size)?;
                if &kind == b"jp2h" {
                    // Child boxes: find ihdr (height, width follow its type).
                    let mut c = hdr as usize;
                    while c + 8 <= b.len() {
                        let cs = be32(&b, c) as usize;
                        if &b[c + 4..c + 8] == b"ihdr" {
                            ihdr = Some(prefix.len() + c + 8);
                        }
                        if cs < 8 {
                            break;
                        }
                        c += cs;
                    }
                }
                prefix.extend_from_slice(&b);
            }
            _ => {} // xml, uuid, res...: not needed to decode
        }
        off += size;
    }
    Err(bad("no jp2c box"))
}

/// Build the index. `allow_walk` permits walking the SOT chain when there is no
/// TLM, which reads every tile-part header; only sensible for an in-memory file.
pub fn index(store: &mut Store, allow_walk: bool) -> Result<Index> {
    index_impl(store, allow_walk, false)
}

fn index_impl(store: &mut Store, allow_walk: bool, ignore_tlm: bool) -> Result<Index> {
    let (prefix, ihdr, cs, cs_end) = locate(store)?;
    let mut h = parse_main_header(store, cs)?;
    if ignore_tlm {
        h.tlm.clear();
    }
    let ntiles = h.siz.tiles_across() as usize * h.siz.tiles_down() as usize;
    let (tiles, kind) = if !h.tlm.is_empty() {
        (tiles_from_tlm(&mut h.tlm, ntiles, h.first_sot, cs_end)?, IndexKind::Tlm)
    } else if allow_walk {
        (tiles_from_sot_walk(store, ntiles, h.first_sot, cs_end)?, IndexKind::SotWalk)
    } else {
        return Err(Error::Whole("JPEG 2000 without a TLM index".into()));
    };

    let palette = prefix.windows(4).any(|w| w == b"pclr");
    let by_resolution = !h.poc
        && !palette
        && matches!(h.progression, RLCP | RPCL)
        && tiles.iter().all(|t| t.len() == h.levels as usize + 1);
    Ok(Index {
        prefix,
        ihdr,
        main: h.main,
        siz_at: h.siz_at,
        siz: h.siz,
        levels: h.levels,
        tiles,
        by_resolution,
        palette,
        kind,
    })
}

/// What the main header (SOC up to the first SOT) says.
struct MainHeader {
    /// The header bytes to reuse, without TLM/PLM.
    main: Vec<u8>,
    siz_at: usize,
    siz: Siz,
    /// Fewest decomposition levels over COD and every COC.
    levels: u8,
    progression: u8,
    poc: bool,
    /// TLM segments as (Ztlm, Ztlm Stlm entries...).
    tlm: Vec<(u8, Vec<u8>)>,
    first_sot: u64,
}

fn parse_main_header(store: &mut Store, cs: u64) -> Result<MainHeader> {
    if get(store, cs, 2)? != SOC.to_be_bytes() {
        return Err(bad("no SOC"));
    }
    let mut main = SOC.to_be_bytes().to_vec();
    let mut siz = None;
    let mut cod_levels = None;
    let mut coc_levels: Option<u8> = None;
    let (mut progression, mut poc) = (0, false);
    let mut tlm = Vec::new();
    let mut p = cs + 2;
    loop {
        let m = get(store, p, 4)?;
        let marker = be16(&m, 0);
        if marker == SOT {
            break;
        }
        if marker >> 8 != 0xFF {
            return Err(bad("main header"));
        }
        let seg = get(store, p, 2 + be16(&m, 2) as u64)?;
        match marker {
            SIZ => siz = Some((main.len(), parse_siz(&seg)?)),
            COD => {
                // Lcod Scod SGcod(progression, layers(2), mct) SPcod(levels, ...)
                if seg.len() < 10 {
                    return Err(bad("COD"));
                }
                progression = seg[5];
                cod_levels = Some(seg[9]);
            }
            COC => {
                // Lcoc Ccoc(1 byte, or 2 with 257+ components) Scoc SPcoc(levels, ...)
                let ncomp = siz.map_or(0, |(_, (_, n))| n);
                if let Some(&lv) = seg.get(if ncomp < 257 { 6 } else { 7 }) {
                    coc_levels = Some(coc_levels.map_or(lv, |l| l.min(lv)));
                }
            }
            POC => poc = true,
            PPM => return Err(Error::Fallback("JPEG2000: PPM packed headers".into())),
            TLM => {
                if seg.len() < 6 {
                    return Err(bad("TLM"));
                }
                tlm.push((seg[4], seg[4..].to_vec()));
            }
            _ => {}
        }
        if !matches!(marker, TLM | PLM) {
            main.extend_from_slice(&seg);
        }
        p += seg.len() as u64;
    }
    let (siz_at, (siz, _)) = siz.ok_or_else(|| bad("no SIZ"))?;
    let cod_levels = cod_levels.ok_or_else(|| bad("no COD"))?;
    let levels = coc_levels.map_or(cod_levels, |l| l.min(cod_levels));
    Ok(MainHeader { main, siz_at, siz, levels, progression, poc, tlm, first_sot: p })
}

/// The SIZ segment's image and tile geometry, and its component count.
fn parse_siz(seg: &[u8]) -> Result<(Siz, usize)> {
    if seg.len() < 40 {
        return Err(bad("SIZ"));
    }
    let v = |i: usize| be32(seg, 6 + 4 * i);
    let s = Siz { x: v(0), y: v(1), xo: v(2), yo: v(3), xt: v(4), yt: v(5), xto: v(6), yto: v(7) };
    let ncomp = be16(seg, 38) as usize;
    if seg.len() < 40 + 3 * ncomp || s.xt == 0 || s.yt == 0 || s.xo >= s.x || s.yo >= s.y {
        return Err(bad("SIZ"));
    }
    // Subsampled components would need per-component tile geometry.
    if (0..ncomp).any(|c| seg[40 + 3 * c + 1] != 1 || seg[40 + 3 * c + 2] != 1) {
        return Err(Error::Fallback("JPEG2000: subsampled components".into()));
    }
    Ok((s, ncomp))
}

/// Record a tile-part, skipping empty ones.
fn add_part(tiles: &mut [Vec<(u64, u64)>], t: usize, off: u64, len: u64) -> Result<()> {
    let slot = tiles.get_mut(t).ok_or_else(|| bad("tile index"))?;
    if len > EMPTY_PART {
        slot.push((off, len));
    }
    Ok(())
}

/// Tile-parts from the TLM lengths: they follow each other from the first SOT.
fn tiles_from_tlm(
    tlm: &mut [(u8, Vec<u8>)],
    ntiles: usize,
    first_sot: u64,
    cs_end: u64,
) -> Result<Vec<Vec<(u64, u64)>>> {
    tlm.sort_by_key(|(z, _)| *z);
    let mut tiles = vec![Vec::new(); ntiles];
    let mut off = first_sot;
    let mut seq = 0usize;
    for (_, seg) in tlm.iter() {
        // Stlm: ST = bytes per tile index (0: in order), SP = 2 or 4 bytes per length.
        let stlm = seg[1];
        let st = ((stlm >> 4) & 3) as usize;
        let sp = if (stlm >> 6) & 1 == 1 { 4 } else { 2 };
        if st == 3 {
            return Err(bad("TLM ST"));
        }
        for entry in seg[2..].chunks_exact(st + sp) {
            let t = match st {
                0 => seq,
                1 => entry[0] as usize,
                _ => be16(entry, 0) as usize,
            };
            let len = if sp == 4 { be32(entry, st) as u64 } else { be16(entry, st) as u64 };
            add_part(&mut tiles, t, off, len)?;
            off += len;
            seq += 1;
        }
    }
    if off > cs_end {
        return Err(bad("TLM lengths overrun the codestream"));
    }
    Ok(tiles)
}

/// Tile-parts found by reading every SOT header in turn.
fn tiles_from_sot_walk(store: &mut Store, ntiles: usize, first_sot: u64, cs_end: u64) -> Result<Vec<Vec<(u64, u64)>>> {
    let mut tiles = vec![Vec::new(); ntiles];
    let mut p = first_sot;
    while p + 12 <= cs_end {
        let h = get(store, p, 12)?;
        match be16(&h, 0) {
            SOD => {
                // Kakadu: an empty tile-part's Psot (12) leaves out its SOD.
                p += 2;
                continue;
            }
            SOT => {}
            EOC => break,
            _ => return Err(bad("SOT chain")),
        }
        let t = be16(&h, 4) as usize;
        let mut len = be32(&h, 6) as u64;
        if len == 0 {
            len = cs_end.saturating_sub(2) - p; // runs to EOC
        }
        if len < 12 || p + len > cs_end {
            return Err(bad("Psot"));
        }
        add_part(&mut tiles, t, p, len)?;
        p += len;
    }
    Ok(tiles)
}

impl Index {
    /// The tile-parts tile `t` needs to decode with `r` resolution levels skipped.
    pub fn parts_for(&self, t: u32, r: u32) -> &[(u64, u64)] {
        let all = &self.tiles[t as usize];
        if self.by_resolution {
            let keep = (self.levels as usize + 1).saturating_sub(r as usize).max(1);
            &all[..keep.min(all.len())]
        } else {
            all
        }
    }

    /// A JP2 (or raw codestream) holding only tile `t`, from its tile-part bytes.
    pub fn tile_file(&self, t: u32, parts: &[Vec<u8>]) -> Result<Vec<u8>> {
        let (x0, y0, x1, y1) = self.siz.tile_rect(t);
        let (tx, ty) = (t % self.siz.tiles_across(), t / self.siz.tiles_across());
        let mut cs = self.main.clone();
        let s = self.siz_at + 6;
        let gx = self.siz.xto + tx * self.siz.xt;
        let gy = self.siz.yto + ty * self.siz.yt;
        for (i, v) in [x1, y1, x0, y0, self.siz.xt, self.siz.yt, gx, gy].into_iter().enumerate() {
            cs[s + 4 * i..s + 4 * i + 4].copy_from_slice(&v.to_be_bytes());
        }
        let n = parts.len();
        for (k, part) in parts.iter().enumerate() {
            if (part.len() as u64) < EMPTY_PART || be16(part, 0) != SOT || be16(part, 2) != LSOT {
                return Err(bad("tile-part does not start with SOT"));
            }
            let at = cs.len();
            cs.extend_from_slice(part);
            cs[at + 4..at + 6].copy_from_slice(&0u16.to_be_bytes()); // Isot
            cs[at + 6..at + 10].copy_from_slice(&(part.len() as u32).to_be_bytes()); // Psot
            cs[at + 10] = k as u8; // TPsot
            cs[at + 11] = n as u8; // TNsot
        }
        cs.extend_from_slice(&EOC.to_be_bytes());
        if self.prefix.is_empty() {
            return Ok(cs);
        }
        let mut out = Vec::with_capacity(self.prefix.len() + 8 + cs.len());
        out.extend_from_slice(&self.prefix);
        if let Some(i) = self.ihdr {
            out[i..i + 4].copy_from_slice(&(y1 - y0).to_be_bytes());
            out[i + 4..i + 8].copy_from_slice(&(x1 - x0).to_be_bytes());
        }
        out.extend_from_slice(&((8 + cs.len()) as u32).to_be_bytes());
        out.extend_from_slice(b"jp2c");
        out.extend_from_slice(&cs);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        let p = format!("{}/../../web/examples/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read(&p).unwrap_or_else(|e| panic!("{p}: {e}"))
    }

    #[test]
    fn tlm_index_of_openjpeg_fixture() {
        let mut s = Store::Full(fixture("docks-tlm.jp2"));
        let ix = index(&mut s, false).unwrap();
        assert_eq!(ix.kind, IndexKind::Tlm);
        assert_eq!((ix.siz.width(), ix.siz.height()), (3000, 2030));
        assert_eq!((ix.siz.tiles_across(), ix.siz.tiles_down()), (6, 4));
        assert_eq!(ix.levels, 4);
        assert!(ix.by_resolution);
        assert!(ix.tiles.iter().all(|t| t.len() == 5));
        // Every part starts with SOT naming its tile.
        let Store::Full(data) = &s else { unreachable!() };
        for (t, parts) in ix.tiles.iter().enumerate() {
            for &(o, _) in parts {
                let o = o as usize;
                assert_eq!(be16(data, o), SOT);
                assert_eq!(be16(data, o + 4) as usize, t);
            }
        }
        // The walk finds the same parts.
        let walked = index_impl(&mut s, true, true).unwrap();
        assert_eq!(walked.kind, IndexKind::SotWalk);
        assert_eq!(walked.tiles, ix.tiles);
    }

    #[test]
    fn no_tlm_walks_or_asks_for_the_whole_file() {
        let data = fixture("docks-vips.jp2");
        let mut s = Store::Full(data.clone());
        let ix = index(&mut s, true).unwrap();
        assert_eq!(ix.kind, IndexKind::SotWalk);
        assert_eq!(ix.tiles.len(), 24);
        assert!(ix.tiles.iter().all(|t| t.len() == 1));
        assert!(!ix.by_resolution);

        let mut sparse = Store::sparse(data.len() as u64);
        sparse.insert(0, &data);
        assert!(matches!(index(&mut sparse, false), Err(Error::Whole(_))));
    }

    #[test]
    fn header_misses_ask_for_byte_ranges() {
        let data = fixture("docks-tlm.jp2");
        let mut s = Store::sparse(data.len() as u64);
        s.insert(0, &data[..40]);
        match index(&mut s, false) {
            Err(Error::NeedData { ranges }) => {
                assert_eq!(ranges[0].0, 40);
            }
            other => panic!("{other:?}"),
        }
    }

    /// Kakadu writes TNsot=255 and pads each tile with empty tile-parts whose
    /// Psot (12) leaves out the SOD that follows. TLM records 14.
    #[test]
    fn kakadu_style_empty_parts_are_skipped() {
        let data = fixture("docks-tlm.jp2");
        let mut full = Store::Full(data.clone());
        let ix = index(&mut full, false).unwrap();
        let (pre, _, cs, _) = locate(&mut full).unwrap();
        let first_sot = ix.tiles[0][0].0 as usize;

        // Rebuild: main header with a new TLM (ST=2, SP=1), parts + 3 empties per tile.
        let mut entries = Vec::new();
        let mut body = Vec::new();
        for (t, parts) in ix.tiles.iter().enumerate() {
            for &(o, l) in parts {
                let mut p = data[o as usize..(o + l) as usize].to_vec();
                p[11] = 255;
                body.extend_from_slice(&p);
                entries.push((t as u16, l as u32));
            }
            for k in 0..3u8 {
                let mut e = vec![0xFF, 0x90, 0, 10];
                e.extend_from_slice(&(t as u16).to_be_bytes());
                e.extend_from_slice(&12u32.to_be_bytes());
                e.extend_from_slice(&[5 + k, 255, 0xFF, 0x93]);
                body.extend_from_slice(&e);
                entries.push((t as u16, 14));
            }
        }
        let mut tlm = vec![0xFF, 0x55, 0, 0, 0, 0b0110_0000];
        for (t, l) in &entries {
            tlm.extend_from_slice(&t.to_be_bytes());
            tlm.extend_from_slice(&l.to_be_bytes());
        }
        let l = (tlm.len() - 2) as u16;
        tlm[2..4].copy_from_slice(&l.to_be_bytes());
        // Main header without the original TLM.
        let mut cstream = Vec::new();
        let mut p = cs as usize + 2;
        cstream.extend_from_slice(&[0xFF, 0x4F]);
        while be16(&data, p) != SOT {
            let len = be16(&data, p + 2) as usize;
            if be16(&data, p) != 0xFF55 {
                cstream.extend_from_slice(&data[p..p + 2 + len]);
            }
            p += 2 + len;
        }
        assert_eq!(p, first_sot);
        cstream.extend_from_slice(&tlm);
        cstream.extend_from_slice(&body);
        cstream.extend_from_slice(&[0xFF, 0xD9]);
        let mut file = pre.clone();
        file.extend_from_slice(&((8 + cstream.len()) as u32).to_be_bytes());
        file.extend_from_slice(b"jp2c");
        file.extend_from_slice(&cstream);

        let mut s = Store::Full(file.clone());
        let kx = index(&mut s, false).unwrap();
        assert!(kx.tiles.iter().all(|t| t.len() == 5), "empty parts dropped");
        assert!(kx.by_resolution);
        // The SOT walk copes with the short Psot too.
        let wx = index_impl(&mut Store::Full(file), true, true).unwrap();
        assert_eq!(wx.kind, IndexKind::SotWalk);
        assert_eq!(wx.tiles, kx.tiles);
    }
}
