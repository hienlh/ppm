use super::inbound::tests::{rig, PORTS_LOCK};
use serde_json::{json, Value};

fn callback(id: i64, code: &str, user: i64) -> Value {
    json!({"update_id":id,"callback_query":{"id":id.to_string(),"data":code,"from":{"id":user},"message":{"message_id":100,"chat":{"id":5,"type":"private"}}}})
}

#[tokio::test]
async fn reports_filter_page_dismiss_and_links_through_fake_telegram() {
    let _guard = PORTS_LOCK.lock().await;
    let r = rig();
    *r.backend.reports.lock().unwrap() = (0..9).map(|i| json!({"id":format!("r{i}"),"title":format!("Report {i}"),"kind":"done","status":"open","projectName":"demo & sample"})).chain([json!({"id":"decision","title":"Decide","kind":"needs_decision","status":"open","projectName":"demo & sample"})]).collect();
    r.inbound.dispatch(r.text(1, "/reports@ppm_bot demo & sample")); r.settle().await;
    let first = r.fake.sent("sendMessage").last().unwrap().clone();
    assert!(first["text"].as_str().unwrap().contains("9 reports"));
    let rows = first["reply_markup"]["inline_keyboard"].as_array().unwrap();
    assert!(rows[0][0]["text"].as_str().unwrap().starts_with("OK (read)"));
    let link = rows[0][1]["url"].as_str().unwrap();
    let url = url::Url::parse(link).unwrap();
    assert_eq!(url.path(), "/waiting");
    assert!(url.query_pairs().any(|(k,v)| k == "project" && v == "demo & sample"));
    let code = rows[0][0]["callback_data"].as_str().unwrap();
    r.inbound.dispatch(callback(2, code, 99)); r.settle().await;
    assert_eq!(r.backend.reports.lock().unwrap()[0]["status"], "open");
    let next = rows[8][0]["callback_data"].as_str().unwrap();
    r.inbound.dispatch(callback(3, next, 5)); r.settle().await;
    let last = r.fake.sent("sendMessage").last().unwrap().clone();
    assert!(last["text"].as_str().unwrap().contains("Report 8"));
    let dismiss = last["reply_markup"]["inline_keyboard"][0][0]["callback_data"].as_str().unwrap();
    r.inbound.dispatch(callback(4, dismiss, 5)); r.settle().await;
    assert_eq!(r.backend.reports.lock().unwrap()[8]["status"], "dismissed");
    assert!(r.fake.texts().last().unwrap().contains("8 reports"));
    assert!(r.fake.texts().last().unwrap().contains("Report 0"), "page clamps after last-page removal");
    r.inbound.dispatch(callback(5, dismiss, 5)); r.settle().await;
    r.inbound.dispatch(r.text(6, "/reports missing")); r.settle().await;
    assert!(r.fake.texts().last().unwrap().contains("Nothing waiting"));
    assert!(r.control.sent.lock().unwrap().is_empty());
}
