//! Byte storage for a source asset.
//!
//! Large pyramidal TIFFs are never downloaded whole: the Service Worker feeds
//! fixed-size blocks fetched with HTTP `Range` requests. When a decoder touches a
//! block that isn't loaded yet, the read fails with [`NEED_DATA`] and the block
//! index is recorded so JS can fetch it and retry.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::io::{self, Read, Seek, SeekFrom};
use std::rc::Rc;

pub const BLOCK_SIZE: u64 = 256 * 1024;
pub const NEED_DATA: &str = "iiif-wasm: need data";

pub enum Store {
    /// The whole file is in memory.
    Full(Vec<u8>),
    /// Only some blocks are present.
    Sparse {
        len: u64,
        blocks: HashMap<u64, Box<[u8]>>,
        missing: BTreeSet<u64>,
    },
}

impl Store {
    pub fn len(&self) -> u64 {
        match self {
            Store::Full(v) => v.len() as u64,
            Store::Sparse { len, .. } => *len,
        }
    }

    pub fn block_count(&self) -> u64 {
        self.len().div_ceil(BLOCK_SIZE)
    }

    /// Insert bytes starting at a block boundary. May span several blocks.
    pub fn insert(&mut self, first_block: u64, data: &[u8]) {
        if let Store::Sparse { len, blocks, missing } = self {
            let mut offset = 0usize;
            let mut b = first_block;
            while offset < data.len() {
                let block_start = b * BLOCK_SIZE;
                if block_start >= *len {
                    break;
                }
                let want = (BLOCK_SIZE.min(*len - block_start)) as usize;
                let avail = data.len() - offset;
                if avail < want {
                    break; // partial trailing block: ignore, it will be re-requested
                }
                blocks.insert(b, data[offset..offset + want].into());
                missing.remove(&b);
                offset += want;
                b += 1;
            }
        }
    }

    pub fn has_block(&self, b: u64) -> bool {
        match self {
            Store::Full(_) => true,
            Store::Sparse { blocks, .. } => blocks.contains_key(&b),
        }
    }

    /// Record that a byte range will be needed. Returns true if all of it is present.
    pub fn ensure_range(&mut self, start: u64, len: u64) -> bool {
        if len == 0 {
            return true;
        }
        let first = start / BLOCK_SIZE;
        let last = (start + len - 1) / BLOCK_SIZE;
        let mut ok = true;
        for b in first..=last {
            if !self.has_block(b) {
                ok = false;
                if let Store::Sparse { missing, .. } = self {
                    missing.insert(b);
                }
            }
        }
        ok
    }

    pub fn take_missing(&mut self) -> Vec<u64> {
        match self {
            Store::Full(_) => Vec::new(),
            Store::Sparse { missing, .. } => std::mem::take(missing).into_iter().collect(),
        }
    }

    pub fn has_missing(&self) -> bool {
        matches!(self, Store::Sparse { missing, .. } if !missing.is_empty())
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
            Store::Sparse { len, blocks, missing } => {
                if pos >= *len {
                    return Ok(0);
                }
                let b = pos / BLOCK_SIZE;
                match blocks.get(&b) {
                    Some(block) => {
                        let off = (pos - b * BLOCK_SIZE) as usize;
                        let n = buf.len().min(block.len() - off);
                        buf[..n].copy_from_slice(&block[off..off + n]);
                        Ok(n)
                    }
                    None => {
                        missing.insert(b);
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
        let store = Rc::new(RefCell::new(Store::Sparse {
            len,
            blocks: HashMap::new(),
            missing: BTreeSet::new(),
        }));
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
}
