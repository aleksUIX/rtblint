//! Cross-payload validation of a bid response against its originating bid
//! request.
//!
//! This is the two-pass validator the single-payload walk cannot be: pass
//! one indexes the request (imp ids, offered media subtypes, deal ids, seat
//! constraints, allowed currencies). Pass two checks each bid against its
//! impression during response validation, then checks response-wide fields.

use std::collections::{hash_map::Entry, HashMap};

use serde_json::{Map, Value};

use crate::{
    canonical_object,
    native::{self, NativeRequestIndex},
    validator::{
        duplicate_imp_id, finalize_result, integer_value, validate_bid_response, validate_payload,
        AdmMarkup, PayloadKind,
    },
    Dialect, Issue, OpenRtbVersion, Profile, Severity,
};

pub(crate) fn validate_bid_response_against_request(
    version: OpenRtbVersion,
    dialect: Dialect,
    profile: Profile,
    request_input: &str,
    response_input: &str,
) -> crate::ValidationResult {
    // The cross-checks are written against 2.x shapes (imp ids, media
    // subtypes, pmp deals). A 3.0 pair validates layer by layer instead, and
    // silently skipping would look like the checks had passed.
    if matches!(version.family(), crate::OpenRtbFamily::ThreeZero) {
        let mut result = validate_bid_response(version, dialect, profile, response_input);
        result.issues.push(Issue {
            id: String::from("openrtb.pair.unsupported_version"),
            severity: Severity::Warning,
            message: format!(
                "Request/response cross-validation is OpenRTB 2.x only; the {} response was \
                 validated on its own.",
                version.id()
            ),
            path: None,
            section: None,
        });
        return finalize_result(result.issues);
    }

    let parsed = serde_json::from_str::<Value>(response_input);
    let response = parsed.as_ref().ok().and_then(Value::as_object);
    let request_value = serde_json::from_str::<Value>(request_input);
    let mut pair_issues = Vec::new();
    let request = match &request_value {
        Ok(Value::Object(request)) => Some(request),
        Ok(_) => {
            pair_issues.push(request_unusable(String::from(
                "The bid request supplied for cross-validation is not a JSON object.",
            )));
            None
        }
        Err(error) => {
            pair_issues.push(request_unusable(format!(
                "The bid request supplied for cross-validation is not valid JSON: {error}"
            )));
            None
        }
    };
    // DV360 uses id 0 for its documented invalid-request no-bid response.
    let pair = request
        .zip(response)
        .filter(|(_, response)| !profile.is_error_response(response));
    let context = pair.map(|(request, response)| {
        RequestContext::index(
            version,
            dialect,
            profile,
            request,
            response,
            &mut pair_issues,
        )
    });
    let mut result = validate_payload(
        version,
        dialect,
        profile,
        response_input,
        PayloadKind::BidResponse,
        &parsed,
        context.as_ref(),
    );
    result.issues.extend(pair_issues);
    let (Some((request, response)), Some(context)) = (pair, context) else {
        return finalize_result(result.issues);
    };
    cross_validate(version, &context, response, &mut result.issues);
    crate::profile::push_profile_pair(profile, request, response, &mut result.issues);
    finalize_result(result.issues)
}

fn request_unusable(message: String) -> Issue {
    Issue {
        id: String::from("openrtb.pair.request_unusable"),
        severity: Severity::Error,
        message,
        path: None,
        section: None,
    }
}

/// Pass one: everything the response side needs to know about the request.
pub(crate) struct RequestContext<'a> {
    dialect: Dialect,
    id: Option<&'a str>,
    /// `None` when the request does not restrict currencies.
    currencies: Option<Vec<&'a str>>,
    wseat: Option<Vec<&'a str>>,
    bseat: Option<Vec<&'a str>>,
    // A repeated id cannot be paired unambiguously.
    imps: HashMap<&'a str, Option<ImpContext<'a>>>,
}

struct ImpContext<'a> {
    banner: bool,
    video: bool,
    audio: bool,
    native: bool,
    native_assets: NativeRequestIndex,
    private: bool,
    deals: Option<Deals<'a>>,
}

enum Deals<'a> {
    List(&'a [Value]),
    Index(HashMap<&'a str, &'a Value>),
}

impl<'a> Deals<'a> {
    fn new(deals: &'a [Value], multiple_bids: bool) -> Self {
        // Don't build a hash table for a single lookup or a short list.
        if !multiple_bids || deals.len() <= 16 {
            return Self::List(deals);
        }
        let mut index = HashMap::with_capacity(deals.len());
        for deal in deals {
            if let Some(id) = deal.get("id").and_then(Value::as_str) {
                index.entry(id).or_insert(deal);
            }
        }
        Self::Index(index)
    }

    fn get(&self, id: &str) -> Option<&Value> {
        match self {
            Self::List(deals) => deals
                .iter()
                .find(|deal| deal.get("id").and_then(Value::as_str) == Some(id)),
            Self::Index(index) => index.get(id).copied(),
        }
    }
}

impl<'a> RequestContext<'a> {
    fn index(
        version: OpenRtbVersion,
        dialect: Dialect,
        profile: Profile,
        request: &'a Map<String, Value>,
        response: &Map<String, Value>,
        issues: &mut Vec<Issue>,
    ) -> Self {
        let mut imps = HashMap::new();
        let multiple_bids = response
            .get("seatbid")
            .and_then(Value::as_array)
            .is_some_and(|seats| {
                seats.len() > 1
                    || seats
                        .first()
                        .and_then(|seat| seat.get("bid"))
                        .and_then(Value::as_array)
                        .is_some_and(|bids| bids.len() > 1)
            });
        for (index, imp) in request
            .get("imp")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let Some(imp) = imp.as_object() else {
                continue;
            };
            let Some(imp_id) = imp.get("id").and_then(Value::as_str) else {
                continue;
            };
            let entry = match imps.entry(imp_id) {
                Entry::Occupied(mut slot) => {
                    slot.insert(None);
                    let mut issue = duplicate_imp_id(version, index, imp_id);
                    // These profiles defer comparisons when a bid cannot be attributed
                    // to one impression. Standalone requests still require unique ids.
                    if matches!(profile, Profile::Unity | Profile::Vungle) {
                        issue.severity = Severity::Warning;
                    }
                    issues.push(issue);
                    continue;
                }
                Entry::Vacant(slot) => slot,
            };
            let pmp = imp.get("pmp").and_then(Value::as_object);
            let private = pmp.is_some_and(|pmp| {
                let flag = pmp.get("private_auction").or_else(|| {
                    if dialect == Dialect::ProtoJson {
                        pmp.get("privateAuction")
                    } else {
                        None
                    }
                });
                flag.and_then(integer_value) == Some(1)
                    || (dialect == Dialect::ProtoJson
                        && flag.and_then(Value::as_bool) == Some(true))
            });
            let deals = pmp.map(|pmp| {
                let items = pmp
                    .get("deals")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                Deals::new(items, multiple_bids)
            });

            let native_assets = imp
                .get("native")
                .and_then(|value| {
                    if dialect == Dialect::ProtoJson {
                        if let Some((_, source)) = value
                            .as_object()
                            .and_then(|object| native::proto_alternative(object, true))
                        {
                            let mut root = source.as_object()?.clone();
                            native::normalize_proto_markup(&mut root, true);
                            return Some(root);
                        }
                    }
                    crate::profile::compat::native_request(profile, value)
                })
                .map(|request| native::index_markup_request(&request))
                .unwrap_or_default();

            entry.insert(Some(ImpContext {
                banner: imp.contains_key("banner"),
                video: imp.contains_key("video"),
                audio: imp.contains_key("audio"),
                native: imp.contains_key("native"),
                native_assets,
                private,
                deals,
            }));
        }

        Self {
            dialect,
            id: request.get("id").and_then(Value::as_str),
            currencies: string_list(request.get("cur")),
            wseat: string_list(request.get("wseat")),
            bseat: if crate::profile::compat::seat_precedence(profile)
                && request.contains_key("wseat")
            {
                None
            } else {
                string_list(request.get("bseat"))
            },
            imps,
        }
    }
}

fn string_list(value: Option<&Value>) -> Option<Vec<&str>> {
    value
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
}

fn has_priced_bid(response: &Map<String, Value>) -> bool {
    response
        .get("seatbid")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|seat| seat.get("bid").and_then(Value::as_array))
        .flatten()
        .any(|bid| bid.get("price").is_some_and(Value::is_number))
}

/// Cross-checks over the already-validated response.
fn cross_validate(
    version: OpenRtbVersion,
    context: &RequestContext<'_>,
    response: &Map<String, Value>,
    issues: &mut Vec<Issue>,
) {
    let response_section = object_section(version, "BidResponse");
    let seatbid_section = object_section(version, "SeatBid");

    if let (Some(request_id), Some(response_id)) =
        (context.id, response.get("id").and_then(Value::as_str))
    {
        if request_id != response_id {
            issues.push(Issue {
                id: String::from("openrtb.response.request_id_mismatch"),
                severity: Severity::Error,
                message: format!(
                    "Response id \"{response_id}\" does not echo the bid request id \
                     \"{request_id}\"; BidResponse.id must be the id of the request it answers."
                ),
                path: Some(String::from("id")),
                section: response_section.clone(),
            });
        }
    }

    if let Some(allowed) = context
        .currencies
        .as_deref()
        .filter(|list| !list.is_empty())
    {
        let currency = match response.get("cur") {
            Some(value) => value.as_str(),
            None if has_priced_bid(response) => Some("USD"),
            None => None,
        };
        if let Some(currency) = currency.filter(|cur| !allowed.contains(cur)) {
            issues.push(Issue {
                id: String::from("openrtb.response.cur_not_allowed"),
                severity: Severity::Error,
                message: format!(
                    "Response currency {currency:?} is not among the currencies the request \
                     allows ({}).",
                    allowed.join(", ")
                ),
                path: Some(String::from("cur")),
                section: response_section.clone(),
            });
        }
    }

    for (seatbid_index, seatbid) in response
        .get("seatbid")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let Some(seatbid) = seatbid.as_object() else {
            continue;
        };

        if let Some(seat) = seatbid.get("seat").and_then(Value::as_str) {
            let whitelisted = match context.wseat.as_deref() {
                Some(wseat) => wseat.is_empty() || wseat.contains(&seat),
                None => true,
            };
            let blocked = context
                .bseat
                .as_deref()
                .is_some_and(|bseat| bseat.contains(&seat));

            if !whitelisted || blocked {
                let constraint = if blocked {
                    "is on the request's blocked seat list (bseat)"
                } else {
                    "is not on the request's allowed seat list (wseat)"
                };
                issues.push(Issue {
                    id: String::from("openrtb.seatbid.seat_not_allowed"),
                    severity: Severity::Error,
                    message: format!("Seat \"{seat}\" {constraint}."),
                    path: Some(format!("seatbid[{seatbid_index}].seat")),
                    section: seatbid_section.clone(),
                });
            }
        }
    }
}

impl RequestContext<'_> {
    pub(crate) fn check_bid(
        &self,
        seat: Option<&str>,
        bid: &Map<String, Value>,
        bid_path: &str,
        section: &str,
        markup: Option<&AdmMarkup>,
        issues: &mut Vec<Issue>,
    ) {
        let dialect = self.dialect;
        let Some(impid) = bid.get("impid").and_then(Value::as_str) else {
            // A missing impid is the single-payload walk's finding, not ours.
            return;
        };

        let Some(imp) = self.imps.get(impid) else {
            issues.push(Issue {
                id: String::from("openrtb.bid.impid_unknown"),
                severity: Severity::Error,
                message: format!(
                    "impid \"{impid}\" does not match the id of any Imp in the bid request."
                ),
                path: Some(format!("{bid_path}.impid")),
                section: Some(section.to_owned()),
            });
            return;
        };

        let Some(imp) = imp else {
            return;
        };
        let check_native = |response: &Map<String, Value>, field: &str, issues: &mut Vec<Issue>| {
            let path = format!("{bid_path}.{field}");
            if imp.native {
                native::validate_response_against_request(
                    &imp.native_assets,
                    response,
                    &path,
                    issues,
                );
            } else {
                issues.push(Issue {
                    id: "openrtb.bid.adm.media_type_mismatch".into(),
                    severity: Severity::Error,
                    message: format!(
                        "{field} is native markup, but imp {impid:?} does not offer native."
                    ),
                    path: Some(path),
                    section: Some(section.to_owned()),
                });
            }
        };
        let proto_native = if dialect == Dialect::ProtoJson {
            native::proto_alternative(bid, false)
        } else {
            None
        };
        if let Some((field, Value::Object(response))) = proto_native {
            check_native(response, field, issues);
        }

        if let Some(mtype) = bid.get("mtype").and_then(integer_value) {
            let (offered, media_label) = match mtype {
                1 => (imp.banner, "banner"),
                2 => (imp.video, "video"),
                3 => (imp.audio, "audio"),
                4 => (imp.native, "native"),
                // Out-of-range mtype is the value-set check's finding.
                _ => (true, ""),
            };
            if !offered {
                issues.push(Issue {
                    id: String::from("openrtb.bid.mtype_not_offered"),
                    severity: Severity::Error,
                    message: format!(
                        "mtype {mtype} declares {media_label} markup, but imp \"{impid}\" does not \
                         offer a {media_label} subtype."
                    ),
                    path: Some(format!("{bid_path}.mtype")),
                    section: Some(section.to_owned()),
                });
            }
        }

        if let Some(markup) = markup {
            match markup {
                AdmMarkup::NativeJson(field, response)
                    if *field == "adm" || proto_native.is_none() =>
                {
                    check_native(response, field, issues);
                }
                AdmMarkup::Vast if !imp.video && !imp.audio => issues.push(Issue {
                    id: String::from("openrtb.bid.adm.media_type_mismatch"),
                    severity: Severity::Error,
                    message: format!(
                        "adm is VAST markup, but imp \"{impid}\" offers neither a video nor an \
                         audio subtype."
                    ),
                    path: Some(format!("{bid_path}.adm")),
                    section: Some(section.to_owned()),
                }),
                AdmMarkup::OtherMarkup | AdmMarkup::Other
                    if imp.native && !imp.banner && !imp.video && !imp.audio =>
                {
                    issues.push(Issue {
                        id: String::from("openrtb.bid.adm.media_type_mismatch"),
                        severity: Severity::Error,
                        message: format!(
                            "imp \"{impid}\" offers only a native subtype, but adm is not a JSON \
                             Native Markup Response."
                        ),
                        path: Some(format!("{bid_path}.adm")),
                        section: Some(section.to_owned()),
                    });
                }
                _ => {}
            }
        }

        imp.check_deal(impid, seat, bid, bid_path, section, issues);
    }
}

impl ImpContext<'_> {
    fn check_deal(
        &self,
        impid: &str,
        seat: Option<&str>,
        bid: &Map<String, Value>,
        bid_path: &str,
        section: &str,
        issues: &mut Vec<Issue>,
    ) {
        let Some(dealid) = bid
            .get("dealid")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            if self.private {
                issues.push(Issue {
                    id: "openrtb.bid.dealid_required".into(),
                    severity: Severity::Error,
                    message: format!(
                        "Imp {impid:?} restricts bids to the listed deals. Specify dealid."
                    ),
                    path: Some(format!("{bid_path}.dealid")),
                    section: Some(section.to_owned()),
                });
            }
            return;
        };
        let Some(deal) = self.deals.as_ref().and_then(|deals| deals.get(dealid)) else {
            // Only open auctions can legitimately use out-of-band deals.
            let detail = if self.deals.is_some() {
                format!("is not among the deals imp {impid:?} enumerates in its pmp object")
            } else {
                format!("cannot be resolved, because imp {impid:?} carries no pmp object at all")
            };
            issues.push(Issue {
                id: "openrtb.bid.dealid_unknown".into(),
                severity: if self.private {
                    Severity::Error
                } else {
                    Severity::Warning
                },
                message: if self.private {
                    format!("dealid {dealid:?} {detail}. Only listed deals are eligible.")
                } else {
                    format!("dealid {dealid:?} {detail}; verify the deal was arranged out of band.")
                },
                path: Some(format!("{bid_path}.dealid")),
                section: Some(section.to_owned()),
            });
            return;
        };
        if let (Some(seat), Some(allowed)) = (seat, deal.get("wseat").and_then(Value::as_array)) {
            if !allowed.is_empty() && !allowed.iter().any(|value| value.as_str() == Some(seat)) {
                issues.push(Issue {
                    id: "openrtb.bid.deal_seat_not_allowed".into(),
                    severity: Severity::Error,
                    message: format!("Seat {seat:?} is not allowed to bid on deal {dealid:?}."),
                    path: Some(format!("{bid_path}.dealid")),
                    section: Some(section.to_owned()),
                });
            }
        }
    }
}

fn object_section(version: OpenRtbVersion, object_name: &str) -> Option<String> {
    canonical_object(version, object_name).map(|object| String::from(object.section))
}
