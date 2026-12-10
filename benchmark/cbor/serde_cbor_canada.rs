#![allow(dead_code)]
// Rust serde_cbor ser/de benchmark for canada.json.
//
// Comparison baseline for Wado's core:cbor serialization/deserialization. The
// full canada.json schema is modeled (shared data types with the JSON
// benchmark), so every field is round-tripped. Throughput is reported over the
// original JSON source size (shared denominator across implementations). Both
// phases operate on byte buffers:
//   ser: FeatureCollection -> CBOR bytes  (serde_cbor::to_vec)
//   de:  CBOR bytes -> FeatureCollection  (serde_cbor::from_slice)
//
// JSON data source: https://github.com/miloyip/nativejson-benchmark
// License: MIT

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Properties {
    name: String,
}

#[derive(Serialize, Deserialize)]
struct Geometry {
    #[serde(rename = "type")]
    geom_type: String,
    coordinates: Vec<Vec<Vec<f64>>>,
}

#[derive(Serialize, Deserialize)]
struct Feature {
    #[serde(rename = "type")]
    feat_type: String,
    properties: Properties,
    geometry: Geometry,
}

#[derive(Serialize, Deserialize)]
struct FeatureCollection {
    #[serde(rename = "type")]
    collection_type: String,
    features: Vec<Feature>,
}

#[path = "../harness.rs"]
mod harness;
use harness::bench;

fn count_points(fc: &FeatureCollection) -> usize {
    let mut points = 0usize;
    for feat in &fc.features {
        for ring in &feat.geometry.coordinates {
            points += ring.len();
        }
    }
    points
}

fn main() {
    let json_data = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../json_canada/canada.json"
    ))
    .expect("Failed to read canada.json");
    let json_size = json_data.len();

    let fc: FeatureCollection =
        serde_json::from_str(&json_data).expect("Failed to parse canada.json");
    let cbor = serde_cbor::to_vec(&fc).expect("Failed to encode CBOR");

    println!(
        "cbor-canada: {json_size} bytes JSON -> {} bytes CBOR payload",
        cbor.len()
    );

    bench("cbor-canada", "ser", json_size as f64, "B", || {
        serde_cbor::to_vec(&fc).expect("encode").len()
    });

    let total_points = bench("cbor-canada", "de", json_size as f64, "B", || {
        let fc: FeatureCollection = serde_cbor::from_slice(&cbor).expect("decode");
        count_points(&fc)
    });

    assert_eq!(total_points, 55563);
    println!("Round-tripped {total_points} coordinate points per iteration");
}
