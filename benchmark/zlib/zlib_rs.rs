// zlib-rs native benchmark for comparison with Wado's core:deflate
//
// Compresses and decompresses twitter.json (~631KB), reporting compression and
// decompression throughput (MB/s of the original data). Each phase
// auto-calibrates its iteration count to run for about a second.

use zlib_rs::{DeflateConfig, InflateConfig, ReturnCode};

#[path = "../harness.rs"]
mod harness;
use harness::bench;

fn main() {
    let data = std::fs::read("json_twitter/twitter.json")
        .expect("failed to read json_twitter/twitter.json");
    let size = data.len();
    let bound = zlib_rs::compress_bound(size);

    println!("zlib {size} bytes");

    let compressed = bench("zlib", "compress", size as f64, "B", || {
        let mut buf = vec![0u8; bound];
        let (result, rc) = zlib_rs::compress_slice(&mut buf, &data, DeflateConfig::new(6));
        assert_eq!(rc, ReturnCode::Ok);
        result.to_vec()
    });

    println!("Compressed: {} -> {} bytes", data.len(), compressed.len());

    let decompressed = bench("zlib", "decompress", size as f64, "B", || {
        let mut buf = vec![0u8; size];
        let (result, rc) =
            zlib_rs::decompress_slice(&mut buf, &compressed, InflateConfig::default());
        assert_eq!(rc, ReturnCode::Ok);
        result.to_vec()
    });

    // Verify round-trip.
    assert_eq!(decompressed.len(), size, "decompressed size mismatch");
    assert_eq!(decompressed, data.as_slice(), "decompressed data mismatch");
}
