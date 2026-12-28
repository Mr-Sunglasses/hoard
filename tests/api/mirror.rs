//! Other programs loading models from the shelf, as if Hoard were Hugging Face.

use std::fs;

use reqwest::{Method, Response, StatusCode};
use serde_json::{Value, json};

use crate::common::*;

const SHA: &str = "c0ffee00000000000000000000000000c0ffee00";
const NEW: &str = "beef0000000000000000000000000000000beef0";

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

async fn world() -> World {
    let w = World::new().await;
    w.publish(SHA, |_| {});
    w.download(Value::Null).await;
    assert_eq!(w.finished().await["status"], "done");
    w.mood(Mood::Down); // from here on it works without Hugging Face
    w
}

#[tokio::test]
async fn a_model_is_described_like_on_hugging_face() {
    let w = world().await;
    for path in
        ["/api/models/org/model", "/api/models/ORG/Model/revision/main", "/api/models/org/model/revision/c0ffee0"]
    {
        let info = w.get(path).await;
        assert_eq!((&info["id"], &info["sha"]), (&json!(REPO), &json!(SHA)), "{path}");
        let files: Vec<_> = info["siblings"].as_array().unwrap().iter().map(|f| f["rfilename"].clone()).collect();
        assert_eq!(files, ["config.json", "model.safetensors", "onnx/model.onnx"]);
    }
    let refs = w.get("/api/models/org/model/refs").await;
    assert_eq!(refs["branches"], json!([{ "name": "main", "ref": "refs/heads/main", "targetCommit": SHA }]));

    let tree = w.get("/api/models/org/model/tree/main?recursive=true").await;
    let entries: Vec<_> =
        tree.as_array().unwrap().iter().map(|e| (e["type"].as_str().unwrap(), e["path"].as_str().unwrap())).collect();
    assert_eq!(
        entries,
        [("directory", "onnx"), ("file", "config.json"), ("file", "model.safetensors"), ("file", "onnx/model.onnx")]
    );
    assert_eq!(tree[1]["lfs"], Value::Null);
    assert_eq!((&tree[2]["size"], &tree[2]["lfs"]["size"]), (&json!(300_000), &json!(300_000)));
    assert_eq!(tree[2]["lfs"]["oid"].as_str().unwrap().len(), 64);
    assert_eq!(w.get("/api/models/org/model/tree/main").await.as_array().unwrap().len(), 3);
    assert_eq!(w.get("/api/models/org/model/tree/main/onnx").await[0]["path"], "onnx/model.onnx");
}

#[tokio::test]
async fn files_are_sent_whole_or_in_parts() {
    let w = world().await;
    let path = "/org/model/resolve/main/onnx/model.onnx";
    let content = data(2, 100_000);

    let head = ask(&w, Method::HEAD, path, &[]).await;
    assert_eq!((head.status(), header(&head, "content-length")), (StatusCode::OK, "100000".into()));
    assert_eq!((header(&head, "x-repo-commit"), header(&head, "accept-ranges")), (SHA.into(), "bytes".into()));
    let etag = header(&head, "etag");
    let tree = w.get("/api/models/org/model/tree/main/onnx").await;
    assert_eq!(etag, format!("\"{}\"", tree[0]["lfs"]["oid"].as_str().unwrap()));
    assert!(head.bytes().await.unwrap().is_empty());

    let whole = get(&w, path).await;
    // Nothing a browser would open or run.
    assert_eq!(header(&whole, "content-type"), "application/octet-stream");
    assert_eq!(header(&whole, "x-content-type-options"), "nosniff");
    assert!(whole.bytes().await.unwrap() == content);

    for (range, expected, from_to) in [
        ("bytes=99990-", &content[99_990..], "bytes 99990-99999/100000"),
        ("bytes=5-9", &content[5..10], "bytes 5-9/100000"),
        ("bytes=-3", &content[99_997..], "bytes 99997-99999/100000"),
    ] {
        let part = ask(&w, Method::GET, path, &[("range", range), ("if-range", &etag)]).await;
        assert_eq!((part.status(), header(&part, "content-range")), (StatusCode::PARTIAL_CONTENT, from_to.into()));
        assert!(part.bytes().await.unwrap() == expected, "{range}");
    }
    let other = ask(&w, Method::GET, path, &[("range", "bytes=5-9"), ("if-range", "\"old\"")]).await;
    assert_eq!((other.status(), other.content_length()), (StatusCode::OK, Some(100_000)));
    let outside = ask(&w, Method::GET, path, &[("range", "bytes=100000-")]).await;
    assert_eq!(outside.status(), StatusCode::RANGE_NOT_SATISFIABLE);
}

#[tokio::test]
async fn what_is_missing_is_named_in_a_way_programs_understand() {
    let w = world().await;
    fs::create_dir_all(w.models().join("org__model/secret")).unwrap();
    fs::write(w.model().join("secret/notes.txt"), "not from the repo").unwrap();
    for (path, code) in [
        ("/api/models/org/other", "RepoNotFound"),
        ("/org/other/resolve/main/config.json", "RepoNotFound"),
        ("/api/models/org/model/revision/v2", "RevisionNotFound"),
        ("/org/model/resolve/v2/config.json", "RevisionNotFound"),
        ("/org/model/resolve/main/nope.json", "EntryNotFound"),
        ("/org/model/resolve/main/secret/notes.txt", "EntryNotFound"),
        ("/org/model/resolve/main/.hoard.json", "EntryNotFound"),
        ("/org/model/resolve/main/..%2F..%2Fconfig%2Fjobs.json", "EntryNotFound"),
        ("/org/model/resolve/main/%2Fetc%2Fpasswd", "EntryNotFound"),
        ("/api/models/org/model/tree/main/nope", "EntryNotFound"),
        ("/something/else", ""),
    ] {
        let response = get(&w, path).await;
        assert_eq!(
            (response.status(), header(&response, "x-error-code")),
            (StatusCode::NOT_FOUND, code.into()),
            "{path}"
        );
    }
}

#[tokio::test]
async fn an_unfinished_update_offers_the_version_before() {
    let w = world().await;
    w.publish(NEW, |files| files[1].1 = data(9, 300_000));
    w.mood(Mood::StallAfter(1000));
    w.call("POST", &format!("/api/library/{FOLDER}/update"), None).await;
    w.job_when("stalled", |j| j["done_bytes"].as_u64() > Some(1000)).await;
    let weights = "/org/model/resolve/main/model.safetensors";
    let response = get(&w, weights).await;
    assert_eq!(header(&response, "x-repo-commit"), SHA);
    assert!(response.bytes().await.unwrap() == data(1, 300_000));

    let id = w.get("/api/downloads").await[0]["id"].as_str().unwrap().to_owned();
    w.call("DELETE", &format!("/api/downloads/{id}"), None).await;
    w.mood(Mood::Normal);
    w.update().await;
    assert!(get(&w, weights).await.bytes().await.unwrap() == data(9, 300_000));
    // The old version is still there, by its commit.
    let old = get(&w, &format!("/org/model/resolve/{SHA}/model.safetensors")).await;
    assert!(old.bytes().await.unwrap() == data(1, 300_000));
    assert_eq!(w.get("/api/models/org/model/refs").await["branches"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_first_download_is_offered_once_finished() {
    let w = World::new().await;
    w.mood(Mood::StallAfter(1000));
    w.download(Value::Null).await;
    w.job_when("stalled", |j| j["done_bytes"].as_u64() > Some(1000)).await;
    let response = get(&w, "/api/models/org/model").await;
    assert_eq!(header(&response, "x-error-code"), "RepoNotFound");
    assert!(header(&response, "x-error-message").contains("not finished"));
}

#[tokio::test]
async fn models_added_by_hand_can_be_loaded_too() {
    let w = World::new().await;
    fs::create_dir_all(w.models().join("me__mine/sub")).unwrap();
    fs::write(w.models().join("me__mine/sub/a.gguf"), "abc").unwrap();
    let info = w.get("/api/models/me/mine").await;
    let sha = info["sha"].as_str().unwrap();
    assert_eq!(sha.len(), 40);
    let file = get(&w, &format!("/me/mine/resolve/{sha}/sub/a.gguf")).await;
    assert_eq!((header(&file, "x-repo-commit").as_str(), header(&file, "etag").len()), (sha, 42));
    assert_eq!(file.text().await.unwrap(), "abc");
}

#[tokio::test]
async fn the_password_protects_files_too() {
    let w = World::with(|c| c.app_password = Some("secret".into())).await;
    fs::create_dir_all(w.models().join("me__mine")).unwrap();
    fs::write(w.models().join("me__mine/a.gguf"), "abc").unwrap();
    let path = "/me/mine/resolve/main/a.gguf";
    // Programs send a Hugging Face token by themselves. It isn't a password, nor a guess at one.
    for _ in 0..15 {
        assert_eq!(ask(&w, Method::GET, path, &[("authorization", "Bearer hf_x")]).await.status(), 401);
    }
    let response = w.client.get(format!("{}{path}", w.url)).basic_auth("hoard", Some("secret")).send().await.unwrap();
    assert_eq!(response.text().await.unwrap(), "abc");
}
