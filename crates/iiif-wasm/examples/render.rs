//! Native harness for the WASM renderer (same code, no browser).
//!
//!     cargo run -p iiif-wasm --example render --release -- <file> <params> <out> [--ranged]
//!
//! `params` is `{region}/{size}/{rotation}/{quality}.{format}`. With `--ranged`
//! the file is fed block by block exactly as the Service Worker does with HTTP
//! Range requests, and the number of round trips / bytes is printed.

use iiif_wasm::{IiifSource, block_size};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: render <file> <params> <out> [--ranged]");
        std::process::exit(2);
    }
    let data = std::fs::read(&args[1]).expect("read source");
    let ranged = args.iter().any(|a| a == "--ranged");
    let bs = block_size() as usize;

    let t0 = std::time::Instant::now();
    let mut src = if ranged {
        let mut s = IiifSource::ranged(data.len() as f64, None);
        s.add_blocks(0, &data[..bs.min(data.len())]);
        s
    } else {
        IiifSource::from_bytes(data.clone(), None).unwrap_or_else(|e| panic!("open failed: {e:?}"))
    };

    let mut trips = 0;
    let mut fetched = bs.min(data.len());
    let mut outcome;
    loop {
        outcome = src.render(&args[2]);
        if outcome.status() != "need" {
            break;
        }
        trips += 1;
        for b in outcome.blocks() {
            let start = b as usize * bs;
            let end = (start + bs).min(data.len());
            src.add_blocks(b, &data[start..end]);
            fetched += end - start;
        }
        assert!(trips < 100, "too many round trips");
    }
    let mut outcome = outcome;
    match outcome.status().as_str() {
        "ok" => {
            let bytes = outcome.take_bytes();
            std::fs::write(&args[3], &bytes).expect("write");
            println!(
                "ok {}x{} {} {} bytes, {:?}, source {}x{} kind={} levels={}{}",
                outcome.width(),
                outcome.height(),
                outcome.content_type(),
                bytes.len(),
                t0.elapsed(),
                src.width(),
                src.height(),
                src.kind(),
                src.levels(),
                if ranged {
                    format!(", round trips={trips}, fetched {fetched} of {} bytes", data.len())
                } else {
                    String::new()
                }
            );
        }
        s => {
            println!("{s}: {}", outcome.message());
            std::process::exit(1);
        }
    }
}
