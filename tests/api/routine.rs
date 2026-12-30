//! What Hoard does by itself: automatic updates, notifications, and keeping to the speed limit.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{Router, extract::State, http::HeaderMap, routing::post};
use serde_json::{Value, json};

use crate::common::*;

type Inbox = Arc<Mutex<Vec<String>>>;

/// Somewhere to send notifications.
async fn inbox() -> (String, Inbox) {
    async fn receive(State(inbox): State<Inbox>, _: HeaderMap, body: String) {
        inbox.lock().unwrap().push(body);
    }
    let inbox = Inbox::default();
    (serve(Router::new().route("/hook/secret", post(receive)).with_state(inbox.clone())).await, inbox)
}

async fn messages(inbox: &Inbox, count: usize) -> Vec<Value> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while inbox.lock().unwrap().len() < count {
        assert!(Instant::now() < deadline, "only got {:?}", inbox.lock().unwrap());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await; // nothing more than expected
    let got: Vec<_> = std::mem::take(&mut *inbox.lock().unwrap());
    assert_eq!(got.len(), count, "{got:?}");
    got.iter().map(|text| serde_json::from_str(text).unwrap()).collect()
}

async fn round(w: &World) {
    let _ = w.app.upstream.check_all().await;
    w.app.act_on_news().await;
}

async fn saved(w: &World) {
    w.download(Value::Null).await;
    assert_eq!(w.finished().await["status"], "done");
}

fn publish(w: &World, sha: &str, seed: u8) {
    w.publish(sha, |files| files[1].1 = data(seed, 300_000));
}

async fn auto_update(w: &World, on: bool) -> u16 {
    w.call("PUT", &format!("/api/library/{FOLDER}"), Some(json!({ "auto_update": on }))).await.0
}

#[tokio::test]
async fn news_is_told_once() {
    let (url, inbox) = inbox().await;
    let w = World::with(|c| c.notify_url = Some(format!("{url}/hook/secret"))).await;
    let settings = w.get("/api/settings/notifications").await;
    assert_eq!(settings, json!({ "service": "webhook", "host": "127.0.0.1" }), "never the whole address");
    assert_eq!(w.call("POST", "/api/settings/notifications", None).await.0, 200);
    assert_eq!(messages(&inbox, 1).await[0]["event"], "test");

    saved(&w).await;
    let done = &messages(&inbox, 1).await[0];
    assert_eq!((&done["event"], &done["repos"]), (&json!("downloaded"), &json!([REPO])));

    round(&w).await;
    messages(&inbox, 0).await;
    publish(&w, "beef", 9);
    round(&w).await;
    round(&w).await;
    let update = &messages(&inbox, 1).await[0];
    assert_eq!(
        (&update["event"], &update["message"]),
        (&json!("update_available"), &json!("Update available for org/model"))
    );

    w.fake.lock().unwrap().gone = true;
    round(&w).await;
    round(&w).await;
    assert_eq!(messages(&inbox, 1).await[0]["event"], "gone");
    w.fake.lock().unwrap().gone = false;

    w.mood(Mood::Corrupt);
    w.update().await;
    let failed = &messages(&inbox, 1).await[0];
    assert_eq!(failed["event"], "failed");
    assert!(failed["message"].as_str().unwrap().contains("damaged"), "{failed}");
}

#[tokio::test]
async fn a_model_can_update_by_itself() {
    let (url, inbox) = inbox().await;
    let w = World::with(|c| c.notify_url = Some(format!("{url}/hook/secret"))).await;
    saved(&w).await;
    messages(&inbox, 1).await;
    assert_eq!(auto_update(&w, true).await, 200);
    assert_eq!(w.shelf().await[FOLDER]["auto_update"], true);

    publish(&w, "beef", 9);
    round(&w).await;
    assert_eq!(w.finished().await["status"], "done");
    w.assert_intact("model.safetensors");
    assert_eq!(messages(&inbox, 1).await[0]["event"], "updated");
    assert_eq!(w.shelf().await[FOLDER]["auto_update"], true, "and the next time too");
    assert_eq!(w.shelf().await[FOLDER]["version_count"], 1);

    // Going back means someone doesn't want the new version.
    w.call("POST", &format!("/api/library/{FOLDER}/versions/c0ffee/restore"), None).await;
    assert_eq!(w.shelf().await[FOLDER]["auto_update"], Value::Null);
    round(&w).await;
    assert_eq!(w.meta()["sha"], "c0ffee");

    // So does a pin.
    auto_update(&w, true).await;
    let pin = format!("/api/library/{FOLDER}/versions/c0ffee");
    w.call("PUT", &pin, Some(json!({ "pinned": true }))).await;
    assert_eq!(w.shelf().await[FOLDER]["auto_update"], Value::Null);
    assert_eq!(auto_update(&w, true).await, 409);
    round(&w).await;
    assert_eq!(w.meta()["sha"], "c0ffee");
}

#[tokio::test]
async fn downloads_keep_to_the_speed_limit() {
    let w = World::with(|c| c.max_speed = Some(400_000)).await;
    let start = Instant::now();
    saved(&w).await; // 400 kB
    let took = start.elapsed();
    assert!(took > Duration::from_millis(700) && took < Duration::from_secs(5), "{took:?}");
    w.assert_intact("model.safetensors");
}

#[tokio::test]
async fn an_automatic_update_that_broke_off_is_continued() {
    let w = World::new().await;
    saved(&w).await;
    auto_update(&w, true).await;
    w.publish("beef", |files| {
        files[0].1 = b"{\"a\": 2}".to_vec();
        files[1].1 = data(9, 300_000);
    });
    w.app.upstream.check_all().await.unwrap();
    w.mood(Mood::DropAfter(0));
    w.app.act_on_news().await;
    let job = w.finished().await;
    assert_eq!(job["status"], "error", "{job}");

    w.mood(Mood::Normal);
    round(&w).await;
    assert_eq!(w.finished().await["status"], "done");
    assert_eq!((&w.meta()["sha"], &w.meta()["incomplete"]), (&json!("beef"), &Value::Null));
    w.assert_intact("model.safetensors");
}
