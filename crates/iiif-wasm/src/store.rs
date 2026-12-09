//! Byte storage for a source asset.
//!
//! Large sources are never downloaded whole. The Service Worker feeds the
//! store bytes fetched with HTTP `Range` requests, in two shapes:
//!
//! - **Blocks** (`BLOCK_SIZE`, used by TIFF). When the TIFF decoder touches a
//!   block that isn't loaded yet, the read fails with [`NEED_DATA`] and the block
//!   index is recorded so JS can fetch it and retry.
//! - **Byte ranges** (used by JPEG 2000). The JP2 planner knows exactly which
//!   tile-parts a request needs, which are often a few KB each, so it asks for
//!   those bytes and nothing else.
//!
//! Both land in the same non-overlapping set of extents, so a range can be
//! served from blocks and the other way round.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Seek, SeekFrom};
use std::rc::Rc;

use crate::error::Error;

pub const BLOCK_SIZE: u64 = 256 * 1024;
pub const NEED_DATA: &str = "iiif-wasm: need data";
/// Missing ranges closer than this are fetched as one request.
pub const RANGE_MERGE_GAP: u64 = 2 * 1024;

pub enum Store {
    /// The whole file is in memory.
    Full(Vec<u8>),
    /// Only some bytes are present.
    Sparse(Sparse),
}

#[derive(Default)]
pub struct Sparse {
    pub len: u64,
    /// Non-overlapping extents keyed by start offset.
    extents: BTreeMap<u64, Box<[u8]>>,
    /// Blocks a TIFF read missed.
    missing: BTreeSet<u64>,
    /// Byte ranges `[start, end)` the JP2 planner asked for.
    missing_ranges: Vec<(u64, u64)>,
}

impl Sparse {
    pub fn new(len: u64) -> Self {
        Self { len, ..Default::default() }
    }

    /// The extent containing `pos`, as (start, bytes).
    fn extent_at(&self, pos: u64) -> Option<(u64, &[u8])> {
        let (&s, b) = self.extents.range(..=pos).next_back()?;
        (pos < s + b.len() as u64).then_some((s, &b[..]))
    }

    /// Gaps in `[start, end)` not covered by any extent.
    fn gaps(&self, start: u64, end: u64) -> Vec<(u64, u64)> {
        let end = end.min(self.len);
        let mut out = Vec::new();
        let mut pos = start;
        if let Some((s, b)) = self.extent_at(pos) {
            pos = s + b.len() as u64;
        }
        for (&s, b) in self.extents.range(pos..) {
            if pos >= end {
                break;
            }
            if s >= end {
                break;
            }
            if s > pos {
                out.push((pos, s));
            }
            pos = pos.max(s + b.len() as u64);
        }
        if pos < end {
            out.push((pos, end));
        }
        out
    }

    fn insert(&mut self, start: u64, data: &[u8]) {
        if start >= self.len {
            return;
        }
        let end = (start + data.len() as u64).min(self.len);
        for (gs, ge) in self.gaps(start, end) {
            let piece = &data[(gs - start) as usize..(ge - start) as usize];
            self.extents.insert(gs, piece.into());
        }
        let filled: Vec<u64> = self
            .missing
            .iter()
            .copied()
            .filter(|&b| self.gaps(b * BLOCK_SIZE, (b + 1) * BLOCK_SIZE).is_empty())
            .collect();
        for b in filled {
            self.missing.remove(&b);
        }
    }
}

impl Store {
    pub fn sparse(len: u64) -> Self {
        Store::Sparse(Sparse::new(len))
    }

    pub fn len(&self) -> u64 {
        match self {
            Store::Full(v) => v.len() as u64,
            Store::Sparse(s) => s.len,
        }
    }

    pub fn is_full(&self) -> bool {
        matches!(self, Store::Full(_))
    }

    pub fn block_count(&self) -> u64 {
        self.len().div_ceil(BLOCK_SIZE)
    }

    /// Insert bytes starting at a block boundary. May span several blocks.
    pub fn insert(&mut self, first_block: u64, data: &[u8]) {
        self.insert_at(first_block * BLOCK_SIZE, data);
    }

    /// Insert bytes starting at any offset.
    pub fn insert_at(&mut self, start: u64, data: &[u8]) {
        if let Store::Sparse(s) = self {
            s.insert(start, data);
        }
    }

    pub fn has_block(&self, b: u64) -> bool {
        self.has_bytes(b * BLOCK_SIZE, BLOCK_SIZE)
    }

    pub fn has_bytes(&self, start: u64, len: u64) -> bool {
        match self {
            Store::Full(_) => true,
            Store::Sparse(s) => s.gaps(start, start + len).is_empty(),
        }
    }

    /// TIFF: record the blocks a byte range needs. Returns true if all of it is present.
    pub fn ensure_range(&mut self, start: u64, len: u64) -> bool {
        if len == 0 || self.has_bytes(start, len) {
            return true;
        }
        let first = start / BLOCK_SIZE;
        let last = (start + len - 1) / BLOCK_SIZE;
        for b in first..=last {
            if !self.has_block(b) {
                if let Store::Sparse(s) = self {
                    s.missing.insert(b);
                }
            }
        }
        false
    }

    /// JP2: record that exactly `[start, start+len)` is needed. Returns true if present.
    pub fn need_bytes(&mut self, start: u64, len: u64) -> bool {
        match self {
            Store::Full(_) => true,
            Store::Sparse(s) => {
                let gaps = s.gaps(start, start + len);
                let ok = gaps.is_empty();
                s.missing_ranges.extend(gaps);
                ok
            }
        }
    }

    /// Copy `[start, start+len)` out, or record it as needed and return `None`.
    pub fn read_bytes(&mut self, start: u64, len: u64) -> Option<Vec<u8>> {
        let end = (start + len).min(self.len());
        if start > end {
            return None;
        }
        match self {
            Store::Full(v) => Some(v[start as usize..end as usize].to_vec()),
            Store::Sparse(s) => {
                if !s.gaps(start, end).is_empty() {
                    s.missing_ranges.extend(s.gaps(start, end));
                    return None;
                }
                let mut out = Vec::with_capacity((end - start) as usize);
                let mut pos = start;
                while pos < end {
                    let (es, b) = s.extent_at(pos)?;
                    let off = (pos - es) as usize;
                    let n = ((end - pos) as usize).min(b.len() - off);
                    out.extend_from_slice(&b[off..off + n]);
                    pos += n as u64;
                }
                Some(out)
            }
        }
    }

    pub fn take_missing(&mut self) -> Vec<u64> {
        match self {
            Store::Full(_) => Vec::new(),
            Store::Sparse(s) => std::mem::take(&mut s.missing).into_iter().collect(),
        }
    }

    /// Missing byte ranges, sorted and merged across small gaps.
    pub fn take_missing_ranges(&mut self) -> Vec<(u64, u64)> {
        let Store::Sparse(s) = self else {
            return Vec::new();
        };
        let mut v = std::mem::take(&mut s.missing_ranges);
        v.sort_unstable();
        let mut out: Vec<(u64, u64)> = Vec::new();
        for (a, b) in v {
            match out.last_mut() {
                Some(last) if a <= last.1 + RANGE_MERGE_GAP => last.1 = last.1.max(b),
                _ => out.push((a, b)),
            }
        }
        out
    }

    pub fn has_missing(&self) -> bool {
        matches!(self, Store::Sparse(s) if !s.missing.is_empty() || !s.missing_ranges.is_empty())
    }

    /// Everything missing so far, as an error for the caller to return.
    pub fn take_need(&mut self) -> Error {
        Error::NeedData { blocks: self.take_missing(), ranges: self.take_missing_ranges() }
    }

    fn read_at(&mut self, pos: u64, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Store::Full(v) => {
                if pos >= v.len() as u64 {
                    return Ok(0);
                }
                let start = pos as usize;
                let n = buf.len().min(v.len() - start);
                buf[..n].copy_from_slice(&v[start..start + n]);
                Ok(n)
            }
            Store::Sparse(s) => {
                if pos >= s.len {
                    return Ok(0);
                }
                match s.extent_at(pos) {
                    Some((es, block)) => {
                        let off = (pos - es) as usize;
                        let n = buf.len().min(block.len() - off);
                        buf[..n].copy_from_slice(&block[off..off + n]);
                        Ok(n)
                    }
                    None => {
                        s.missing.insert(pos / BLOCK_SIZE);
                        Err(io::Error::other(NEED_DATA))
                    }
                }
            }
        }
    }
}

pub type SharedStore = Rc<RefCell<Store>>;

/// `Read + Seek` view over a [`SharedStore`].
pub struct StoreReader {
    store: SharedStore,
    pos: u64,
}

impl StoreReader {
    pub fn new(store: SharedStore) -> Self {
        Self { store, pos: 0 }
    }
}

impl Read for StoreReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.store.borrow_mut().read_at(self.pos, buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for StoreReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let len = self.store.borrow().len() as i128;
        let new = match pos {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::End(d) => len + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_reads_signal_missing_blocks() {
        let len = BLOCK_SIZE * 2 + 10;
        let store = Rc::new(RefCell::new(Store::sparse(len)));
        let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        store.borrow_mut().insert(0, &data[..BLOCK_SIZE as usize]);

        let mut r = StoreReader::new(store.clone());
        r.seek(SeekFrom::Start(BLOCK_SIZE - 4)).unwrap();
        let mut buf = [0u8; 8];
        let err = r.read_exact(&mut buf).unwrap_err();
        assert_eq!(err.to_string(), NEED_DATA);
        assert_eq!(store.borrow_mut().take_missing(), vec![1]);

        // Insert the remaining two blocks in one go (last one is short).
        store.borrow_mut().insert(1, &data[BLOCK_SIZE as usize..]);
        r.seek(SeekFrom::Start(BLOCK_SIZE - 4)).unwrap();
        r.read_exact(&mut buf).unwrap();
        assert_eq!(&buf[..], &data[(BLOCK_SIZE - 4) as usize..(BLOCK_SIZE + 4) as usize]);
        assert!(store.borrow().has_block(2));
    }

    #[test]
    fn byte_ranges_overlap_blocks_and_merge() {
        let len = BLOCK_SIZE * 2;
        let data: Vec<u8> = (0..len).map(|i| (i % 253) as u8).collect();
        let mut s = Store::sparse(len);
        // A short first read, then two overlapping ranges.
        s.insert_at(0, &data[..1000]);
        s.insert_at(5000, &data[5000..6000]);
        s.insert_at(5500, &data[5500..9000]);
        assert!(s.has_bytes(0, 1000));
        assert!(s.has_bytes(5000, 4000));
        assert!(!s.has_block(0));
        assert_eq!(s.read_bytes(5200, 3000).unwrap(), data[5200..8200].to_vec());

        // Gaps only: [1000,5000) and [9000,10000). They are 4 KB apart, so stay separate.
        assert!(s.read_bytes(500, 9500).is_none());
        assert_eq!(s.take_missing_ranges(), vec![(1000, 5000), (9000, 10000)]);

        // Close ranges merge.
        s.need_bytes(20_000, 100);
        s.need_bytes(21_000, 100);
        assert_eq!(s.take_missing_ranges(), vec![(20_000, 21_100)]);

        // A block insert fills the remaining holes in block 0 without duplicating extents.
        s.insert(0, &data[..BLOCK_SIZE as usize]);
        assert!(s.has_block(0));
        assert_eq!(s.read_bytes(0, BLOCK_SIZE).unwrap(), data[..BLOCK_SIZE as usize].to_vec());
    }
}
