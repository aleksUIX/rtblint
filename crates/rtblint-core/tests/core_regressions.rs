//! Regression cases for paired validation, embedded markup and ARTF application.
use rtblint_core::{
    apply_artf_mutations, validate_bid_request_for_version as request,
    validate_bid_response_against_request as pair,
    validate_bid_response_against_request_with_dialect as dialect_pair,
    validate_bid_response_for_version as response, Dialect, OpenRtbVersion, ValidationResult,
};
use serde_json::{json, Value};

const V: OpenRtbVersion = OpenRtbVersion::V2_6_202606;
const BANNER: &str = r#"{"id":"r","imp":[{"id":"i","banner":{}}]}"#;
fn bid(extra: Value) -> String {
    let mut b = json!({"id":"b","impid":"i","price":1.0});
    b.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    json!({"id":"r","seatbid":[{"bid":[b]}]}).to_string()
}
fn clean(r: ValidationResult) {
    assert!(r.valid && r.issues.is_empty(), "{r:?}");
}
fn rejects(r: ValidationResult) {
    assert!(!r.valid, "{r:?}");
}
fn reports(r: ValidationResult, id: &str) {
    assert!(
        r.issues.iter().any(|i| i.id == id),
        "Expected {id}, got {r:?}"
    );
}

#[test]
fn impression_ids_are_unique_within_a_request() {
    let mut q =
        json!({"id":"r","imp":[{"id":"i","banner":{}},{"id":"j","video":{"mimes":["video/mp4"]}}]});
    clean(request(V, &q.to_string()));
    q["imp"][1]["id"] = json!("i");
    reports(request(V, &q.to_string()), "openrtb.imp.id_duplicate");
}

#[test]
fn duplicate_impressions_cannot_change_pair_validity_by_reordering() {
    let mut q =
        json!({"id":"r","imp":[{"id":"i","banner":{}},{"id":"i","video":{"mimes":["video/mp4"]}}]});
    let b = bid(json!({"mtype":1}));
    let first = pair(V, &q.to_string(), &b);
    q["imp"].as_array_mut().unwrap().reverse();
    let second = pair(V, &q.to_string(), &b);
    assert!(!first.valid && !second.valid, "{first:?} vs {second:?}");
    assert_eq!(first, second);
}

#[test]
fn omitted_bid_currency_obeys_the_usd_default() {
    let q = r#"{"id":"r","cur":["EUR"],"imp":[{"id":"i","banner":{}}]}"#;
    clean(request(V, q));
    let b = bid(json!({"mtype":1}));
    let mut explicit: Value = serde_json::from_str(&b).unwrap();
    explicit["cur"] = json!("EUR");
    clean(pair(V, q, &explicit.to_string()));
    explicit["cur"] = json!("USD");
    reports(
        pair(V, q, &explicit.to_string()),
        "openrtb.response.cur_not_allowed",
    );
    clean(pair(V, q, r#"{"id":"r","nbr":2}"#));
    reports(pair(V, q, &b), "openrtb.response.cur_not_allowed");
}

#[test]
fn native_request_rejects_non_object_assets() {
    let q = |asset: Value| {
        json!({"id":"r","imp":[{"id":"i","native":{"request":json!({"assets":[asset]}).to_string()}}]}).to_string()
    };
    clean(request(V, &q(json!({"id":1,"title":{"len":30}}))));
    rejects(request(V, &q(json!(null))));
}

#[test]
fn native_response_rejects_non_object_assets() {
    let b = |asset: Value| {
        bid(
            json!({"mtype":4,"adm":json!({"link":{"url":"https://example.org"},"assets":[asset]}).to_string()}),
        )
    };
    clean(response(V, &b(json!({"id":1,"title":{"text":"Ad"}}))));
    rejects(response(V, &b(json!(false))));
}

#[test]
fn null_title_cannot_satisfy_a_required_native_asset() {
    let q = json!({"id":"r","imp":[{"id":"i","native":{"request":json!({"assets":[{"id":1,"required":1,"title":{"len":30}}]}).to_string()}}]}).to_string();
    let b = |title: Value| {
        bid(
            json!({"mtype":4,"adm":json!({"link":{"url":"https://example.org"},"assets":[{"id":1,"title":title}]}).to_string()}),
        )
    };
    clean(request(V, &q));
    clean(pair(V, &q, &b(json!({"text":"Ad"}))));
    rejects(pair(V, &q, &b(json!(null))));
}

#[test]
fn protobuf_native_requires_a_native_imp_even_without_mtype() {
    let native =
        json!({"link":{"url":"https://example.org"},"assets":[{"id":1,"title":{"text":"Ad"}}]});
    let check = |extra| dialect_pair(V, Dialect::ProtoJson, BANNER, &bid(extra));
    reports(
        check(json!({"adm":native.to_string()})),
        "openrtb.bid.adm.media_type_mismatch",
    );
    for key in ["admNative", "adm_native"] {
        reports(
            check(json!({(key):native})),
            "openrtb.bid.adm.media_type_mismatch",
        );
    }
}

#[test]
fn video_markup_checks_the_root_element() {
    let check = |adm: &str| response(V, &bid(json!({"mtype":2,"adm":adm})));
    clean(check(r#"<?xml version="1.0"?><VAST version="4.2"/>"#));
    reports(check("<div/>"), "openrtb.bid.adm.vast_root_missing");
    reports(
        check("<div><!-- <VAST/> --></div>"),
        "openrtb.bid.adm.vast_root_missing",
    );
}

#[test]
fn skipped_segment_mutation_preserves_the_original_request() {
    let q = json!({"id":"a","bid_request":serde_json::from_str::<Value>(BANNER).unwrap()});
    let r = json!({"id":"a","mutations":[{"intent":"ACTIVATE_SEGMENTS","op":"OPERATION_UNSPECIFIED","path":"/user/data/segment","ids":{"id":["s"]}}]});
    let out = apply_artf_mutations(&q.to_string(), &r.to_string());
    assert_eq!(out.skipped, vec![0]);
    assert_eq!(
        serde_json::from_str::<Value>(&out.bid_request.unwrap()).unwrap(),
        q["bid_request"]
    );
}

#[test]
fn unspecified_operation_cannot_activate_a_deal() {
    let q = json!({"id":"a","bid_request":serde_json::from_str::<Value>(BANNER).unwrap()});
    let mut r = json!({"id":"a","mutations":[{"intent":"ACTIVATE_DEALS","op":"OPERATION_ADD","path":"/imp/i","ids":{"id":["d"]}}]});
    let apply = |r: &Value| apply_artf_mutations(&q.to_string(), &r.to_string());
    assert_eq!(apply(&r).applied, vec![0]);
    r["mutations"][0]["op"] = json!("OPERATION_UNSPECIFIED");
    let out = apply(&r);
    assert_eq!(out.skipped, vec![0], "{out:?}");
}

#[test]
fn encoded_native_request_must_contain_an_object() {
    let q = json!({"id":"r","imp":[{"id":"i","native":{"request":"[]"}}]});
    rejects(request(V, &q.to_string()));
}

#[test]
fn deal_seat_allowlist_applies_to_bids_on_that_deal() {
    let q = json!({"id":"r","imp":[{"id":"i","banner":{},"pmp":{"deals":[{"id":"d","wseat":["allowed"]}]}}]}).to_string();
    clean(request(V, &q));
    let mut b: Value = serde_json::from_str(&bid(json!({"mtype":1,"dealid":"d"}))).unwrap();
    b["seatbid"][0]["seat"] = json!("allowed");
    clean(pair(V, &q, &b.to_string()));
    b["seatbid"][0]["seat"] = json!("other");
    reports(
        pair(V, &q, &b.to_string()),
        "openrtb.bid.deal_seat_not_allowed",
    );
}

#[test]
fn private_auction_flags_missing_deal_reference() {
    let q = json!({"id":"r","imp":[{"id":"i","banner":{},"pmp":{"private_auction":1,"deals":[{"id":"d"}]}}]}).to_string();
    clean(request(V, &q));
    clean(pair(V, &q, &bid(json!({"mtype":1,"dealid":"d"}))));
    let result = pair(V, &q, &bid(json!({"mtype":1})));
    assert!(
        result
            .issues
            .iter()
            .any(|issue| issue.path.as_deref() == Some("seatbid[0].bid[0].dealid")),
        "{result:?}"
    );
}

#[test]
fn private_auction_requires_a_listed_deal_in_both_dialects() {
    let b = bid(json!({"dealid":"unlisted"}));
    for (dialect, field, value) in [
        (Dialect::SpecJson, "private_auction", json!(1)),
        (Dialect::ProtoJson, "private_auction", json!(true)),
        (Dialect::ProtoJson, "privateAuction", json!(true)),
    ] {
        let q = json!({"id":"r","imp":[{"id":"i","banner":{},
            "pmp":{(field):value, "deals":[{"id":"listed"}]}}]})
        .to_string();
        let result = dialect_pair(V, dialect, &q, &b);
        assert!(!result.valid);
        reports(result, "openrtb.bid.dealid_unknown");
        reports(
            dialect_pair(V, dialect, &q, &bid(json!({}))),
            "openrtb.bid.dealid_required",
        );
        clean(dialect_pair(
            V,
            dialect,
            &q,
            &bid(json!({"dealid":"listed"})),
        ));
    }
    let open = pair(V, BANNER, &b);
    assert!(open.valid);
    reports(open, "openrtb.bid.dealid_unknown");
}

#[test]
fn indexed_deals_check_the_matching_seat_and_bid_only() {
    let deals: Vec<_> = (0..100)
        .map(|i| json!({"id":i.to_string(),"wseat":[i.to_string()]}))
        .collect();
    let q = json!({"id":"r","imp":[{"id":"i","banner":{},"pmp":{"deals":deals}}]}).to_string();
    let b = json!({"id":"r","seatbid":[
        {"seat":"99","bid":[{"id":"1","price":1,"impid":"i","dealid":"99"}]},
        {"seat":"4","bid":[{"id":"2","price":2,"impid":"i","dealid":"4"},
            {"id":"3","price":3,"impid":"i","dealid":"99"}]}
    ]});
    let result = pair(V, &q, &b.to_string());
    assert_eq!(result.issues.len(), 1, "{result:?}");
    assert_eq!(
        result.issues[0].path.as_deref(),
        Some("seatbid[1].bid[1].dealid")
    );
    reports(result, "openrtb.bid.deal_seat_not_allowed");
}

#[test]
fn usd_default_does_not_mask_malformed_currency() {
    let q = r#"{"id":"r","cur":["EUR"],"imp":[{"id":"i","banner":{}}]}"#;
    let mut b: Value = serde_json::from_str(&bid(json!({}))).unwrap();
    b["cur"] = json!(false);
    let result = pair(V, q, &b.to_string());
    assert_eq!(result.issues.len(), 1, "{result:?}");
    reports(result, "openrtb.type.mismatch");
    clean(pair(V, &q.replace("EUR", "USD"), &bid(json!({}))));
}

#[test]
fn markup_sniffing_accepts_prologs_and_rejects_similar_names() {
    let check = |adm: &str| response(V, &bid(json!({"mtype":2,"adm":adm})));
    for valid in [
        "\u{feff}<?xml version='1.0'?>\n<!-- pre --> <VAST/>",
        "<?example test?><DAAST />",
    ] {
        clean(check(valid));
    }
    for invalid in [
        "<VASTWrapper/>",
        "<DAASTx/>",
        "<!-- <VAST/>",
        "<html><VAST/></html>",
    ] {
        reports(check(invalid), "openrtb.bid.adm.vast_root_missing");
    }
}

#[test]
fn invalid_operations_leave_every_target_untouched() {
    let q = include_str!("fixtures/artf/valid-publisher-request.json");
    let expected = serde_json::from_str::<Value>(q).unwrap();
    for operation in [
        json!(null),
        json!("UNKNOWN"),
        json!(0),
        json!("OPERATION_UNSPECIFIED"),
    ] {
        let mut response: Value =
            serde_json::from_str(include_str!("fixtures/artf/valid-mutations.json")).unwrap();
        for m in response["mutations"].as_array_mut().unwrap() {
            m["op"] = operation.clone();
        }
        let out = apply_artf_mutations(q, &response.to_string());
        assert!(out.applied.is_empty());
        assert_eq!(out.skipped, vec![0, 1, 2, 3]);
        assert_eq!(
            serde_json::from_str::<Value>(&out.bid_request.unwrap()).unwrap(),
            expected["bid_request"]
        );
    }
}

#[test]
fn removal_never_creates_segment_containers_or_replaces_a_price() {
    let q = json!({"bid_request":serde_json::from_str::<Value>(BANNER).unwrap()});
    let r = json!({"mutations":[{"intent":"ACTIVATE_SEGMENTS","op":"OPERATION_REMOVE",
        "path":"/user/data/segment","ids":{"id":["x"]}}]});
    let out = apply_artf_mutations(&q.to_string(), &r.to_string());
    assert_eq!(out.skipped, vec![0]);
    assert_eq!(
        serde_json::from_str::<Value>(&out.bid_request.unwrap()).unwrap(),
        q["bid_request"]
    );
    let dsp = include_str!("fixtures/artf/valid-dsp-response-request.json");
    let shade = include_str!("fixtures/artf/bid-shade-mutations.json")
        .replace("OPERATION_REPLACE", "OPERATION_REMOVE");
    let out = apply_artf_mutations(dsp, &shade);
    assert_eq!(out.skipped, vec![0]);
    assert_eq!(
        serde_json::from_str::<Value>(&out.bid_response.unwrap()).unwrap(),
        serde_json::from_str::<Value>(dsp).unwrap()["bid_response"]
    );
}

#[test]
fn malformed_native_subtypes_report_the_precise_member() {
    for field in ["title", "img", "data", "video"] {
        let adm = json!({"link":{"url":"https://example.org"},"assets":[{"id":1,(field):false}]});
        let result = response(V, &bid(json!({"mtype":4,"adm":adm.to_string()})));
        let path = format!("seatbid[0].bid[0].adm.assets[0].{field}");
        assert!(
            result
                .issues
                .iter()
                .any(|issue| issue.id == "openrtb.type.mismatch"
                    && issue.path.as_deref() == Some(&path)),
            "{result:?}"
        );
    }
}

#[test]
fn paired_validation_preserves_both_parse_diagnostics() {
    let result = pair(V, "{", "[");
    assert_eq!(result.issues.len(), 2);
    assert_eq!(result.issues[0].id, "openrtb.payload.invalid_json");
    assert_eq!(result.issues[1].id, "openrtb.pair.request_unusable");
}
