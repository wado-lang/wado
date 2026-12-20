#![allow(dead_code)]
// Rust serde_json benchmark for citm_catalog.json
// Comparison baseline for Wado's core:json deserialization.
//
// JSON data source: https://github.com/miloyip/nativejson-benchmark
// License: MIT

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Event {
    #[serde(default)]
    description: Option<String>,
    id: i64,
    #[serde(default)]
    logo: Option<String>,
    name: String,
    sub_topic_ids: Vec<i64>,
    #[serde(default)]
    subject_code: Option<String>,
    #[serde(default)]
    subtitle: Option<String>,
    topic_ids: Vec<i64>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Price {
    amount: i64,
    audience_sub_category_id: i64,
    seat_category_id: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Area {
    area_id: i64,
    block_ids: Vec<i64>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeatCategory {
    areas: Vec<Area>,
    seat_category_id: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Performance {
    event_id: i64,
    id: i64,
    #[serde(default)]
    logo: Option<String>,
    #[serde(default)]
    name: Option<String>,
    prices: Vec<Price>,
    seat_categories: Vec<SeatCategory>,
    #[serde(default)]
    seat_map_image: Option<String>,
    start: i64,
    venue_code: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CitmCatalog {
    area_names: BTreeMap<String, String>,
    audience_sub_category_names: BTreeMap<String, String>,
    block_names: BTreeMap<String, String>,
    events: BTreeMap<String, Event>,
    performances: Vec<Performance>,
    seat_category_names: BTreeMap<String, String>,
    sub_topic_names: BTreeMap<String, String>,
    subject_names: BTreeMap<String, String>,
    topic_names: BTreeMap<String, String>,
    topic_sub_topics: BTreeMap<String, Vec<i64>>,
    venue_names: BTreeMap<String, String>,
}

#[path = "../harness.rs"]
mod harness;
use harness::bench;

fn main() {
    let json_data = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/citm_catalog.json"))
        .expect("Failed to read citm_catalog.json");
    let size = json_data.len();

    let catalog: CitmCatalog =
        serde_json::from_slice(&json_data).expect("Failed to parse citm_catalog.json");
    assert_eq!(catalog.performances.len(), 243);

    println!("json-catalog: {size} bytes");

    bench("json-catalog", "ser", size as f64, "B", || {
        serde_json::to_vec(&catalog).expect("encode").len()
    });

    let events = bench("json-catalog", "de", size as f64, "B", || {
        let catalog: CitmCatalog = serde_json::from_slice(&json_data).expect("decode");
        catalog.events.len()
    });

    assert_eq!(events, 184);
    println!("Round-tripped {events} events per iteration");
}
