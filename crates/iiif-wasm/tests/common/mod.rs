//! Helpers shared by the integration tests.
#![allow(dead_code)] // each test file uses a different subset

use iiif_wasm::IiifSource;

/// The worker's first read (`FIRST_READ` in `web/sw.js`).
pub const FIRST_READ: usize = 32 * 1024;

/// A file from `web/examples/fixtures/`.
pub fn fixture(name: &str) -> Vec<u8> {
    let p = format!("{}/../../web/examples/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&p).unwrap_or_else(|e| panic!("{p}: {e}"))
}

/// What one ranged request cost, and what it returned.
pub struct Run {
    pub status: String,
    pub bytes: Vec<u8>,
    pub fetched: usize,
    pub requests: usize,
    pub round_trips: usize,
}

impl Run {
    pub fn share(&self, total: usize) -> f64 {
        self.fetched as f64 / total as f64
    }
}

/// Drive a ranged source the way `web/sw.js` does: a first read, then exactly
/// the blocks and byte ranges each outcome asks for. Empty `params` means `open()`.
pub fn ranged(data: &[u8], params: &str) -> Run {
    let bs = iiif_wasm::block_size() as usize;
    let mut src = IiifSource::ranged(data.len() as f64, None);
    let n = FIRST_READ.min(data.len());
    src.add_range(0.0, &data[..n]);
    let mut run = Run { status: String::new(), bytes: vec![], fetched: n, requests: 1, round_trips: 1 };
    for _ in 0..64 {
        let mut out = if params.is_empty() { src.open() } else { src.render(params) };
        if out.status() != "need" {
            run.status = out.status();
            run.bytes = out.take_bytes();
            return run;
        }
        run.round_trips += 1;
        for b in out.blocks() {
            let (s, e) = (b as usize * bs, ((b as usize + 1) * bs).min(data.len()));
            src.add_blocks(b, &data[s..e]);
            run.fetched += e - s;
            run.requests += 1;
        }
        for pair in out.ranges().chunks(2) {
            let (s, e) = (pair[0] as usize, (pair[1] as usize).min(data.len()));
            src.add_range(pair[0], &data[s..e]);
            run.fetched += e - s;
            run.requests += 1;
        }
    }
    panic!("too many round trips");
}

/// Render from a complete in-memory file.
pub fn in_memory(data: &[u8], params: &str) -> (String, Vec<u8>) {
    let mut src = IiifSource::from_bytes(data.to_vec(), None).expect("fromBytes");
    let mut out = src.render(params);
    (out.status(), out.take_bytes())
}
