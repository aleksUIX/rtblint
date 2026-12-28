//! In-process timings. Inputs are constructed and checked outside the timed loop.
use rtblint_core::{
    validate_artf_mutations_applied, validate_bid_request_for_version,
    validate_bid_response_against_request, validate_bid_response_for_version, OpenRtbVersion,
};
use serde_json::{json, Value};
use std::{fs, hint::black_box, path::PathBuf, time::Instant};

const V: OpenRtbVersion = OpenRtbVersion::V2_6_202606;

fn measure<T>(name: &str, run: impl Fn() -> T) {
    let batch = |count| {
        let start = Instant::now();
        for _ in 0..count {
            black_box(run());
        }
        start.elapsed().as_nanos()
    };
    let mut n = 1;
    while batch(n) < 2_000_000 {
        n *= 2;
    }
    for sample in 1..=9 {
        let elapsed = batch(n);
        println!("{name},{sample},{n},{elapsed}");
    }
}

fn pair(name: &str, request: Value, response: Value) {
    let (q, r) = (request.to_string(), response.to_string());
    let run = || validate_bid_response_against_request(V, black_box(&q), black_box(&r));
    let result = run();
    assert!(
        result.issues.is_empty(),
        "{name}: {:?}",
        result.issues.first()
    );
    measure(name, run);
}

fn main() {
    let dir = std::env::var_os("RTBLINT_FIXTURES")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../bench/fixtures"));
    let fixtures: Vec<Value> = serde_json::from_slice(
        &fs::read(dir.join("manifest.json")).expect("run python3 bench/generate_fixtures.py first"),
    )
    .unwrap();
    println!("case,sample,iterations,elapsed_ns");
    for f in fixtures {
        let name = f["name"].as_str().unwrap();
        let input = fs::read_to_string(dir.join(f["file"].as_str().unwrap())).unwrap();
        let validate = if f["kind"] == "request" {
            validate_bid_request_for_version
        } else {
            validate_bid_response_for_version
        };
        let run = || validate(V, black_box(&input));
        assert_eq!(run().valid, f["expected_valid"], "{name}");
        measure(name, run);
    }

    for (name, count, deals) in [
        ("pair-banner", 1, 0),
        ("pair-banner-500", 500, 0),
        ("pair-deals-10", 1, 10),
        ("pair-deals-10000-single", 1, 10000),
        ("pair-deals-10000-many", 500, 10000),
    ] {
        let mut imp = json!({"id":"i","banner":{}});
        let mut bid = json!({"id":"b","impid":"i","price":1.5,"mtype":1,"adm":"<div>ad</div>"});
        if deals > 0 {
            imp["pmp"] = json!({"deals":(0..deals).map(|i|json!({"id":format!("deal-{i:05}")})).collect::<Vec<_>>()});
            bid["dealid"] = json!(format!("deal-{:05}", deals - 1));
        }
        let bids: Vec<_> = (0..count)
            .map(|i| {
                bid["id"] = json!(i.to_string());
                bid.clone()
            })
            .collect();
        pair(
            name,
            json!({"id":"r","imp":[imp]}),
            json!({"id":"r","seatbid":[{"bid":bids}]}),
        );
    }

    for (name, count) in [("pair-native", 1), ("pair-native-100", 100)] {
        let assets: Vec<_> = (0..count)
            .map(|i| json!({"id":i,"required":1,"title":{"len":40}}))
            .collect();
        let returned: Vec<_> = (0..count)
            .map(|i| json!({"id":i,"title":{"text":"Example"}}))
            .collect();
        let req = json!({"assets":assets}).to_string();
        let adm = json!({"link":{"url":"https://example.org"},"assets":returned}).to_string();
        pair(
            name,
            json!({"id":"r","imp":[{"id":"i","native":{"request":req}}]}),
            json!({"id":"r","seatbid":[{"bid":[{"id":"b","impid":"i","price":1.0,"mtype":4,"adm":adm}]}]}),
        );
    }
    let run = || {
        validate_artf_mutations_applied(
            V,
            black_box(include_str!(
                "../tests/fixtures/artf/valid-publisher-request.json"
            )),
            black_box(include_str!("../tests/fixtures/artf/valid-mutations.json")),
        )
    };
    assert!(run().result.valid);
    measure("artf-apply", run);
}
