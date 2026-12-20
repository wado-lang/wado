#![allow(dead_code)]
// Rust serde_json benchmark for canada.json
// Comparison baseline for Wado's core:json deserialization.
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
    let json_data = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/canada.json"))
        .expect("Failed to read canada.json");
    let size = json_data.len();

    let fc: FeatureCollection =
        serde_json::from_slice(&json_data).expect("Failed to parse canada.json");

    println!("json-canada: {size} bytes");

    bench("json-canada", "ser", size as f64, "B", || {
        serde_json::to_vec(&fc).expect("encode").len()
    });

    let total_points = bench("json-canada", "de", size as f64, "B", || {
        let fc: FeatureCollection = serde_json::from_slice(&json_data).expect("decode");
        count_points(&fc)
    });

    assert_eq!(total_points, 55563);
    println!("Round-tripped {total_points} coordinate points per iteration");
}
