//! Byte storage for a source asset.
//!
//! Large sources are never downloaded whole. The Service Worker feeds the store
//! bytes it fetched with HTTP `Range` requests, and the store keeps them as a set
//! of non-overlapping extents.
//!
//! When a decoder needs bytes that aren't there yet, the store records the
//! missing byte ranges and the render returns [`Error::NeedData`]; the worker
//! fetches exactly those ranges and retries. Sources that know what they need
//! ahead of time (TIFF tile offsets, JP2 tile-parts) call [`Store::need`]
//! for every piece first, so one round trip covers a whole request. A read
//! through [`StoreReader`] that misses (TIFF headers) asks for the rest of the
//! surrounding [`READ_AHEAD`] window, since header reads come a few bytes at a time.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::rc::Rc;

use crate::error::Error;

/// A `StoreReader` miss asks for the aligned window of this size around it.
pub const READ_AHEAD: u64 = 256 * 1024;
/// Missing ranges closer than this are fetched as one request.
const RANGE_MERGE_GAP: u64 = 2 * 1024;

pub enum Store {
    /// The whole file is in memory.
    Full(Vec<u8>),
    /// Only some bytes are present.
    Sparse(Sparse),
}

#[derive(Default)]
pub struct Sparse {
    len: u64,
    /// Non-overlapping extents keyed by start offset.
    extents: BTreeMap<u64, Box<[u8]>>,
    /// Byte ranges `[start, end)` asked for since the last `take_need`.
    missing: Vec<(u64, u64)>,
}

impl Sparse {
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
            if pos >= end || s >= end {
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

    /// Record the gaps in `[start, end)`. Returns true if there were none.
    fn need(&mut self, start: u64, end: u64) -> bool {
        let gaps = self.gaps(start, end);
        let present = gaps.is_empty();
        self.missing.extend(gaps);
        present
    }
}

impl Store {
    pub fn sparse(len: u64) -> Self {
        Store::Sparse(Sparse { len, ..Default::default() })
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

    /// Add bytes starting at `start`. Bytes already present are kept.
    pub fn insert(&mut self, start: u64, data: &[u8]) {
        let Store::Sparse(s) = self else { return };
        if start >= s.len {
            return;
        }
        let end = (start + data.len() as u64).min(s.len);
        for (gs, ge) in s.gaps(start, end) {
            let piece = &data[(gs - start) as usize..(ge - start) as usize];
            s.extents.insert(gs, piece.into());
        }
    }

    pub fn has_bytes(&self, start: u64, len: u64) -> bool {
        match self {
            Store::Full(_) => true,
            Store::Sparse(s) => s.gaps(start, start + len).is_empty(),
        }
    }

    /// Record that `[start, start+len)` is needed. Returns true if it is all present.
    pub fn need(&mut self, start: u64, len: u64) -> bool {
        match self {
            Store::Full(_) => true,
            Store::Sparse(s) => s.need(start, start + len),
        }
    }

    /// Record every `(start, len)` as needed. If any bytes are missing, returns
    /// `NeedData` for all of them, so one round trip fetches everything.
    pub fn need_all(&mut self, ranges: impl IntoIterator<Item = (u64, u64)>) -> Result<(), Error> {
        for (start, len) in ranges {
            self.need(start, len);
        }
        if self.has_missing() { Err(self.take_need()) } else { Ok(()) }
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
                if !s.need(start, end) {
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

    pub fn has_missing(&self) -> bool {
        matches!(self, Store::Sparse(s) if !s.missing.is_empty())
    }

    /// Everything asked for so far, sorted and merged across small gaps, as an
    /// error for the caller to return.
    pub fn take_need(&mut self) -> Error {
        let mut ranges = match self {
            Store::Full(_) => Vec::new(),
            Store::Sparse(s) => std::mem::take(&mut s.missing),
        };
        ranges.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::new();
        for (a, b) in ranges {
            match merged.last_mut() {
                Some(last) if a <= last.1 + RANGE_MERGE_GAP => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        Error::NeedData { ranges: merged }
    }

    /// Drop what was asked for (a speculative read that may fail quietly).
    pub fn forget_missing(&mut self) {
        if let Store::Sparse(s) = self {
            s.missing.clear();
        }
    }

    fn read_at(&mut self, pos: u64, buf: &mut [u8]) -> io::Result<usize> {
        let bytes = match self {
            Store::Full(v) => v.get(pos as usize..).unwrap_or_default(),
            Store::Sparse(s) => {
                if pos >= s.len {
                    return Ok(0);
                }
                match s.extent_at(pos) {
                    Some((es, b)) => &b[(pos - es) as usize..],
                    None => {
                        let window = pos - pos % READ_AHEAD;
                        s.need(window, window + READ_AHEAD);
                        return Err(io::Error::other(Miss));
                    }
                }
            }
        };
        let n = buf.len().min(bytes.len());
        buf[..n].copy_from_slice(&bytes[..n]);
        Ok(n)
    }
}

/// The error a [`StoreReader`] read returns when its bytes aren't loaded yet.
#[derive(Debug)]
struct Miss;

impl std::fmt::Display for Miss {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("bytes not loaded yet")
    }
}

impl std::error::Error for Miss {}

/// Whether an I/O error is a [`StoreReader`] miss (fetch and retry), not a real failure.
pub fn is_miss(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<Miss>())
}

pub type SharedStore = Rc<RefCell<Store>>;

pub fn shared(store: Store) -> SharedStore {
    Rc::new(RefCell::new(store))
}

/// The bytes of a `Full` store nothing else holds any more.
pub fn into_bytes(store: SharedStore) -> crate::error::Result<Vec<u8>> {
    match Rc::try_unwrap(store).map(RefCell::into_inner) {
        Ok(Store::Full(data)) => Ok(data),
        _ => Err(Error::Decode("store is still shared, or not in memory".into())),
    }
}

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

    fn data(len: u64) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    fn need(store: &mut Store) -> Vec<(u64, u64)> {
        match store.take_need() {
            Error::NeedData { ranges } => ranges,
            e => panic!("{e}"),
        }
    }

    #[test]
    fn a_reader_miss_asks_for_the_rest_of_its_window() {
        let len = READ_AHEAD * 2 + 10;
        let data = data(len);
        let store = Rc::new(RefCell::new(Store::sparse(len)));
        store.borrow_mut().insert(0, &data[..1000]);

        let mut r = StoreReader::new(store.clone());
        r.seek(SeekFrom::Start(996)).unwrap();
        let mut buf = [0u8; 8];
        let err = r.read_exact(&mut buf).unwrap_err();
        assert!(is_miss(&err), "{err}");
        assert!(!is_miss(&io::Error::other("something else")));
        // Only the gap: the first 1000 bytes are not fetched again.
        assert_eq!(need(&mut store.borrow_mut()), vec![(1000, READ_AHEAD)]);

        store.borrow_mut().insert(1000, &data[1000..]);
        r.seek(SeekFrom::Start(996)).unwrap();
        r.read_exact(&mut buf).unwrap();
        assert_eq!(&buf[..], &data[996..1004]);
        // The last window is short.
        r.seek(SeekFrom::End(-4)).unwrap();
        let mut tail = vec![];
        r.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, &data[len as usize - 4..]);
    }

    #[test]
    fn ranges_overlap_and_merge() {
        let len = 20_000;
        let data = data(len);
        let mut s = Store::sparse(len);
        // A short first read, then two overlapping ranges.
        s.insert(0, &data[..1000]);
        s.insert(5000, &data[5000..6000]);
        s.insert(5500, &data[5500..9000]);
        assert!(s.has_bytes(0, 1000) && s.has_bytes(5000, 4000) && !s.has_bytes(0, 1001));
        assert_eq!(s.read_bytes(5200, 3000).unwrap(), data[5200..8200].to_vec());

        // Gaps only: [1000,5000) and [9000,10000). They are 4 KB apart, so stay separate.
        assert!(s.read_bytes(500, 9500).is_none());
        assert_eq!(need(&mut s), vec![(1000, 5000), (9000, 10000)]);

        // Close ranges merge; asking twice for the same bytes asks once.
        s.need(12_000, 100);
        s.need(13_000, 100);
        s.need(12_000, 100);
        assert_eq!(need(&mut s), vec![(12_000, 13_100)]);
        assert!(!s.has_missing());

        // Filling everything leaves one copy of each byte.
        s.insert(0, &data);
        assert_eq!(s.read_bytes(0, len).unwrap(), data);
    }

    #[test]
    fn requests_past_the_end_are_clamped() {
        let mut s = Store::sparse(100);
        s.insert(90, &[7; 50]);
        assert_eq!(s.read_bytes(95, 50).unwrap(), vec![7; 5]);
        s.insert(200, &[1]); // ignored
        assert!(s.need(150, 10), "nothing to fetch past the end");
        assert!(s.read_bytes(150, 10).is_none());
        let mut full = Store::Full(vec![1, 2, 3]);
        assert_eq!(full.read_bytes(1, 10).unwrap(), vec![2, 3]);
        assert!(full.need(0, 1000) && !full.has_missing());
    }

    #[test]
    fn need_all_asks_for_everything_missing_at_once() {
        let mut s = Store::sparse(100);
        s.insert(0, &[0; 10]);
        assert!(s.need_all([(0, 10)]).is_ok());
        match s.need_all([(0, 10), (20, 5), (50, 5)]) {
            Err(Error::NeedData { ranges }) => assert_eq!(ranges, vec![(20, 55)]),
            other => panic!("{other:?}"),
        }
        assert!(!s.has_missing());
    }

    #[test]
    fn forgetting_drops_what_was_asked_for() {
        let mut s = Store::sparse(100);
        s.need(0, 10);
        s.forget_missing();
        assert!(!s.has_missing());
    }
}
