//! Wire shape of the Awareness handlers, as the router and clients see them.
use memex8::engine::awareness::{FeedbackRequest, IntelligenceRequest, Verdict};
use serde_json::json;

#[test]
fn feedback_accepts_exactly_the_five_verdicts() {
    for (name, verdict) in [
        ("useful", Verdict::Useful),
        ("known", Verdict::Known),
        ("irrelevant", Verdict::Irrelevant),
        ("outdated", Verdict::Outdated),
        ("incorrect", Verdict::Incorrect),
    ] {
        let request: FeedbackRequest = serde_json::from_value(json!({ "verdict": name })).unwrap();
        assert_eq!(request.verdict, verdict);
    }
    for bad in [
        json!({"verdict": "certified"}),
        json!({"verdict": "useful", "note": "text"}),
        json!({}),
    ] {
        assert!(serde_json::from_value::<FeedbackRequest>(bad).is_err());
    }
}

#[test]
fn intelligence_request_is_a_list_of_ids() {
    let request: IntelligenceRequest = serde_json::from_value(json!({"ids": ["a"]})).unwrap();
    assert_eq!(request.ids, ["a"]);
}
