//! FETCH_MISSING: programs ask for models that aren't on the shelf yet.

use std::{fs, time::Duration};

use reqwest::{Method, Response};
use serde_json::{Value, json};

use crate::common::*;

const SHA: &str = "c0ffee00000000000000000000000000c0ffee00";
const NEW: &str = "beef0000000000000000000000000000000beef0";
const WEIGHTS: &str = "/org/model/resolve/main/model.safetensors";

async fn world() -> World {
    let w = World::with(|c| c.fetch_missing = true).await;
    w.publish(SHA, |files| files.push(("README.md".into(), b"# Model".to_vec())));
    w
}

async fn ask(w: &World, method: Method, path: &str, headers: &[(&str, &str)]) -> Response {
    let mut request = w.client.request(method, format!("{}{path}", w.url));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.send().await.unwrap()
}

async fn get(w: &World, path: &str) -> Response {
    ask(w, Method::GET, path, &[]).await
}

fn header(response: &Response, name: &str) -> String {
    response.headers().get(name).map(|v| v.to_str().unwrap().to_owned()).unwrap_or_default()
}

/// Status and error code.
async fn refusal(w: &World, path: &str) -> (u16, String) {
    let response = get(w, path).await;
    (response.status().as_u16(), header(&response, "x-error-code"))
}

async fn stop(w: &World) {
    let id = w.get("/api/downloads").await[0]["id"].as_str().unwrap().to_owned();
    w.call("DELETE", &format!("/api/downloads/{id}"), None).await;
}

#[tokio::test]
async fn a_program_gets_a_whole_model_in_one_download() {
    let w = world().await;
    // The way huggingface_hub does it: what's there, then every file at that commit, all at once.
    let info = w.get("/api/models/org/model/revision/main").await;
    assert_eq!((&info["sha"], info["siblings"].as_array().unwrap().len()), (&json!(SHA), 4));
    assert_eq!(w.get("/api/models/org/model/tree/main?recursive=true").await.as_array().unwrap().len(), 5);
    let paths = ["config.json", "model.safetensors", "onnx/model.onnx"];
    for path in paths {
        let head = ask(&w, Method::HEAD, &format!("/org/model/resolve/{SHA}/{path}"), &[]).await;
        assert_eq!((head.status().as_u16(), header(&head, "x-repo-commit")), (200, SHA.into()));
        assert!(!header(&head, "etag").is_empty());
    }
    assert!(w.shelf().await.is_empty(), "asking about files doesn't fetch them");

    let bodies = futures_util::future::join_all(paths.map(|path| {
        let w = &w;
        async move { get(w, &format!("/org/model/resolve/{SHA}/{path}")).await.bytes().await.unwrap() }
    }));
    let bodies = bodies.await;
    assert!(bodies[1] == data(1, 300_000) && bodies[2] == data(2, 100_000));

    let job = w.finished().await;
    assert_eq!(
        (&job["status"], &job["demand"], &job["file_count"]),
        (&json!("done"), &json!(true), &json!(4)),
        "{job}"
    );
    assert_eq!(w.get("/api/downloads").await.as_array().unwrap().len(), 1);
    let model = &w.shelf().await[FOLDER];
    assert_eq!((&model["revision"], &model["incomplete"]), (&json!("main"), &json!(false)));
    assert_eq!(model["pinned"], Value::Null, "that commit is what main means");
    w.assert_intact("README.md");

    // From now on it works without internet, and so does noticing that a file doesn't exist.
    w.mood(Mood::Down);
    w.requests();
    assert!(get(&w, WEIGHTS).await.bytes().await.unwrap() == data(1, 300_000));
    assert_eq!(refusal(&w, "/org/model/resolve/main/adapter_config.json").await, (404, "EntryNotFound".into()));
    assert_eq!(w.get("/api/models/org/model").await["sha"], SHA);
    assert_eq!(w.requests(), []);
}

#[tokio::test]
async fn only_what_is_asked_for_is_fetched() {
    let w = world().await;
    let part = ask(&w, Method::GET, WEIGHTS, &[("range", "bytes=299990-")]).await;
    assert_eq!((part.status().as_u16(), header(&part, "content-range")), (206, "bytes 299990-299999/300000".into()));
    assert!(part.bytes().await.unwrap() == data(1, 300_000)[299_990..]);
    w.finished().await;
    assert_eq!(w.meta()["include"], json!(["model.safetensors"]));
    assert!(!w.model().join("onnx").exists());

    // Another file later joins the model.
    assert_eq!(get(&w, "/org/model/resolve/main/config.json").await.text().await.unwrap(), "{\"a\": 1}");
    w.finished().await;
    assert_eq!(w.meta()["include"], json!(["config.json", "model.safetensors"]));
    assert_eq!(w.get("/api/downloads").await.as_array().unwrap().len(), 1, "one line per model");
    assert_eq!(refusal(&w, "/org/model/resolve/main/nope.json").await, (404, "EntryNotFound".into()));
    assert_eq!(refusal(&w, "/org/model/resolve/main/..%2F..%2Fx").await, (404, "EntryNotFound".into()));
}

#[tokio::test]
async fn data_is_passed_on_while_it_arrives_and_stop_means_stop() {
    let w = world().await;
    w.mood(Mood::StallAfter(1000));
    let mut response = get(&w, WEIGHTS).await;
    let first = response.chunk().await.unwrap().unwrap();
    assert!(first[..] == data(1, 300_000)[..first.len()]);
    assert_eq!(w.shelf().await[FOLDER]["downloading"], true);

    stop(&w).await;
    while let Ok(chunk) = response.chunk().await {
        assert!(chunk.is_some(), "a file that isn't complete must not look like it");
    }
    // Programs try again by themselves.
    w.mood(Mood::Normal);
    assert_eq!(refusal(&w, WEIGHTS).await.0, 403);
    w.call("POST", "/api/downloads/clear", None).await;
    assert!(get(&w, WEIGHTS).await.bytes().await.unwrap() == data(1, 300_000));
}

#[tokio::test]
async fn a_broken_connection_to_hugging_face_goes_unnoticed() {
    let w = world().await;
    w.mood(Mood::DropAfter(100_000));
    assert!(get(&w, WEIGHTS).await.bytes().await.unwrap() == data(1, 300_000));
}

#[tokio::test]
async fn damaged_data_is_never_passed_on_as_a_complete_file() {
    let w = world().await;
    w.mood(Mood::Corrupt);
    let response = get(&w, WEIGHTS).await;
    assert!(response.status().is_server_error() || response.bytes().await.is_err());
    assert_eq!(w.finished().await["status"], "error");
    assert!(!w.model().join("model.safetensors").exists());
}

#[tokio::test]
async fn it_has_to_be_switched_on_and_web_pages_cannot_use_it() {
    let w = World::new().await;
    assert_eq!(refusal(&w, WEIGHTS).await, (404, "RepoNotFound".into()));
    let w = world().await;
    let browser = [("user-agent", "Mozilla/5.0 (X11; Linux x86_64) Firefox/140.0")];
    for path in [WEIGHTS, "/api/models/org/model"] {
        assert_eq!(ask(&w, Method::GET, path, &browser).await.status(), 404, "{path}");
    }
    assert!(w.shelf().await.is_empty());
}

#[tokio::test]
async fn what_is_on_the_shelf_is_never_replaced() {
    let w = world().await;
    w.download(json!(["config.json"])).await;
    w.finished().await;
    w.publish(NEW, |files| files[1].1 = data(9, 300_000));

    // "main" stays what it is here, so all files fit together.
    let response = get(&w, WEIGHTS).await;
    assert_eq!(header(&response, "x-repo-commit"), SHA);
    assert!(response.bytes().await.unwrap() == data(1, 300_000));
    assert_eq!(w.finished().await["status"], "done");
    assert_eq!(w.meta()["sha"], SHA);
    assert_eq!(refusal(&w, &format!("/org/model/resolve/{NEW}/model.safetensors")).await.1, "RevisionNotFound");

    fs::create_dir_all(w.models().join("org__mine")).unwrap();
    fs::write(w.models().join("org__mine/a.gguf"), "abc").unwrap();
    assert_eq!(refusal(&w, "/org/mine/resolve/main/model.safetensors").await.1, "EntryNotFound");
}

#[tokio::test]
async fn an_older_commit_is_pinned() {
    let w = world().await;
    w.publish(NEW, |files| files[1].1 = data(9, 300_000));
    let response = get(&w, &format!("/org/model/resolve/{SHA}/model.safetensors")).await;
    assert!(response.bytes().await.unwrap() == data(1, 300_000));
    w.finished().await;
    let meta = w.meta();
    assert_eq!((&meta["sha"], &meta["revision"], &meta["pinned"]), (&json!(SHA), &json!("main"), &json!(true)));
}

#[tokio::test]
async fn refusals_say_why() {
    let w = world().await;
    assert_eq!(refusal(&w, "/other/model/resolve/main/x").await, (404, "RepoNotFound".into()));
    w.mood(Mood::Gated);
    assert_eq!(refusal(&w, WEIGHTS).await.0, 403);
    assert!(w.shelf().await.is_empty());

    let w = world().await;
    w.mood(Mood::Down);
    assert_eq!(refusal(&w, WEIGHTS).await.0, 503);
    w.mood(Mood::Normal);
    tokio::time::sleep(Duration::from_millis(200)).await; // it isn't asked again right away

    let full = World::with(|c| (c.fetch_missing, c.min_free_bytes) = (true, u64::MAX / 2)).await;
    assert_eq!(refusal(&full, WEIGHTS).await.0, 507);
    assert_eq!(get(&w, WEIGHTS).await.status(), 200);
}

#[tokio::test]
async fn a_file_that_fails_does_not_spoil_the_model() {
    let w = world().await;
    w.download(json!(["config.json"])).await;
    w.finished().await;
    w.mood(Mood::Corrupt);
    let _ = get(&w, WEIGHTS).await.bytes().await;
    assert_eq!(w.finished().await["status"], "error");
    let model = &w.shelf().await[FOLDER];
    assert_eq!((&model["incomplete"], &model["include"]), (&json!(false), &json!(["config.json"])));
    w.mood(Mood::Down);
    assert_eq!(get(&w, "/org/model/resolve/main/config.json").await.status(), 200);
}

#[tokio::test]
async fn what_is_here_stays_available_while_more_is_fetched() {
    let w = world().await;
    w.download(json!(["config.json"])).await;
    w.finished().await;
    w.mood(Mood::StallAfter(1000));
    let mut response = get(&w, WEIGHTS).await;
    response.chunk().await.unwrap().unwrap();
    assert_eq!(w.shelf().await[FOLDER]["incomplete"], false);
    w.mood(Mood::Down);
    w.requests();
    assert_eq!(get(&w, "/org/model/resolve/main/config.json").await.text().await.unwrap(), "{\"a\": 1}");
    assert_eq!(w.requests(), [], "it didn't need Hugging Face");
    stop(&w).await;
    let model = &w.shelf().await[FOLDER];
    assert_eq!((&model["incomplete"], &model["include"]), (&json!(false), &json!(["config.json"])));
}
