//! Choosing which versions stay: pins, notes, keep or replace, and picking an older version.

use std::fs;

use serde_json::{Value, json};

use crate::common::*;

const VERSIONS: &str = "/api/library/org__model/versions";
const UPDATE: &str = "/api/library/org__model/update";

async fn saved(w: &World) {
    w.download(Value::Null).await;
    assert_eq!(w.finished().await["status"], "done");
}

/// Changes the weights.
fn publish(w: &World, sha: &str, seed: u8) {
    w.publish(sha, |files| files[1].1 = data(seed, 300_000));
}

async fn kept(w: &World) -> Vec<String> {
    let versions = w.get(VERSIONS).await;
    versions.as_array().unwrap().iter().map(|v| v["sha"].as_str().unwrap().to_owned()).collect()
}

async fn annotate(w: &World, sha: &str, what: Value) -> (u16, Value) {
    w.call("PUT", &format!("{VERSIONS}/{sha}"), Some(what)).await
}

async fn ask_to_update(w: &World, keep: bool) {
    let (status, job) = w.call("POST", UPDATE, Some(json!({ "keep": keep }))).await;
    assert_eq!(status, 200, "{job}");
    assert_eq!(w.finished().await["status"], "done");
}

async fn pick(w: &World, commit: &str) -> (u16, Value) {
    w.call("POST", "/api/downloads", Some(json!({ "repo_id": REPO, "commit": commit }))).await
}

fn weights(w: &World) -> Vec<u8> {
    fs::read(w.model().join("model.safetensors")).unwrap()
}

#[tokio::test]
async fn a_pinned_version_outlasts_the_limit() {
    let w = World::with(|c| c.keep_versions = Some(1)).await;
    saved(&w).await;
    publish(&w, "b1", 11);
    w.update().await;
    assert_eq!(annotate(&w, "c0ffee", json!({ "pinned": true })).await.0, 200);
    for (sha, seed) in [("b2", 12), ("b3", 13)] {
        publish(&w, sha, seed);
        assert_eq!(w.update().await["status"], "done");
    }
    assert_eq!(kept(&w).await, ["b2", "c0ffee"], "the pinned one doesn't count");

    annotate(&w, "c0ffee", json!({ "pinned": false })).await;
    publish(&w, "b4", 14);
    w.update().await;
    assert_eq!(kept(&w).await, ["b3"]);
}

#[tokio::test]
async fn a_pinned_model_is_not_replaced() {
    let w = World::new().await;
    saved(&w).await;
    assert_eq!(annotate(&w, "c0ffee", json!({ "pinned": true })).await.0, 200);
    assert_eq!(w.shelf().await[FOLDER]["pinned"], true);
    publish(&w, "beef", 9);
    let before = w.meta();

    let add_files = json!({ "repo_id": REPO, "include": ["config.json"] });
    for (path, body) in [(UPDATE, Value::Null), ("/api/downloads", add_files)] {
        let (status, error) = w.call("POST", path, (!body.is_null()).then_some(body)).await;
        assert_eq!(status, 409, "{error}");
        assert!(error["detail"].as_str().unwrap().contains("pinned to version c0ffee"), "{error}");
    }
    assert_eq!(w.meta(), before);

    annotate(&w, "c0ffee", json!({ "pinned": false })).await;
    assert_eq!(w.update().await["status"], "done");
    w.assert_intact("model.safetensors");
    assert_eq!(w.shelf().await[FOLDER]["pinned"], Value::Null, "the new version isn't pinned");
}

#[tokio::test]
async fn notes_and_pins_follow_their_version() {
    let w = World::new().await;
    saved(&w).await;
    let (status, _) = annotate(&w, "c0ffee", json!({ "note": "  works with\n my LoRA " })).await;
    assert_eq!(status, 200);
    assert_eq!(w.shelf().await[FOLDER]["note"], "works with my LoRA");
    publish(&w, "beef", 9);
    w.update().await;
    assert_eq!(w.shelf().await[FOLDER]["note"], Value::Null, "the note is about the old version");
    annotate(&w, "beef", json!({ "note": "too chatty" })).await;
    annotate(&w, "c0ffee", json!({ "pinned": true })).await;
    let old = &w.get(VERSIONS).await[0];
    assert_eq!((&old["note"], &old["pinned"]), (&json!("works with my LoRA"), &json!(true)));

    // Back to the old one ...
    assert_eq!(w.call("POST", &format!("{VERSIONS}/c0ffee/restore"), None).await.0, 200);
    let model = &w.shelf().await[FOLDER];
    assert_eq!((&model["note"], &model["pinned"]), (&json!("works with my LoRA"), &json!(true)));
    assert_eq!(w.get(VERSIONS).await[0]["note"], "too chatty");

    // ... and forward again, by updating.
    annotate(&w, "c0ffee", json!({ "pinned": false })).await;
    w.update().await;
    assert_eq!(w.shelf().await[FOLDER]["note"], "too chatty");
    assert_eq!(kept(&w).await, ["c0ffee"]);

    annotate(&w, "beef", json!({ "note": "" })).await;
    assert_eq!(w.shelf().await[FOLDER]["note"], Value::Null);
    assert_eq!(annotate(&w, "beef", json!({ "note": "x".repeat(201) })).await.0, 400);
    for sha in ["f00d", "..", "%2e%2e%2f"] {
        assert_eq!(annotate(&w, sha, json!({ "pinned": true })).await.0, 404, "{sha}");
    }
}

#[tokio::test]
async fn a_marked_version_is_kept_even_if_the_new_one_has_all_its_files() {
    let w = World::new().await;
    saved(&w).await;
    annotate(&w, "c0ffee", json!({ "note": "the good one" })).await;
    w.publish("beef", |files| files.push(("extra.txt".into(), b"new".to_vec())));
    w.update().await;
    assert_eq!(kept(&w).await, ["c0ffee"]);
}

#[tokio::test]
async fn each_update_can_keep_or_replace() {
    // Replace, although old versions are normally kept.
    let w = World::new().await;
    saved(&w).await;
    fs::write(w.model().join("mine.txt"), "mine").unwrap();
    w.publish("beef", |files| {
        files[1].1 = data(9, 300_000);
        files.remove(2);
    });
    ask_to_update(&w, false).await;
    assert_eq!(kept(&w).await, [""; 0]);
    assert!(!w.model().join("onnx").exists(), "what left the repo doesn't stay behind");
    assert!(w.model().join("mine.txt").exists(), "but files Hoard didn't download do");
    assert_eq!(w.meta()["keep"], Value::Null);

    // A pinned version is never replaced for good.
    annotate(&w, "beef", json!({ "pinned": true })).await;
    publish(&w, "f00d", 7);
    let body = json!({ "repo_id": REPO, "commit": "f00d", "keep": false });
    assert_eq!(w.call("POST", "/api/downloads", Some(body)).await.0, 200);
    assert_eq!(w.finished().await["status"], "done");
    assert_eq!(kept(&w).await, ["beef"]);

    // Keep, although old versions are normally replaced.
    let w = World::with(|c| c.keep_versions = Some(0)).await;
    saved(&w).await;
    publish(&w, "b1", 11);
    ask_to_update(&w, true).await;
    assert_eq!(kept(&w).await, ["c0ffee"]);
    publish(&w, "b2", 12);
    ask_to_update(&w, false).await;
    assert_eq!(kept(&w).await, ["c0ffee"], "choosing to replace one version doesn't delete another");
    assert_eq!(w.get("/api/library").await["keep_versions"], 0);
    assert_eq!(w.call("POST", UPDATE, Some(json!({ "keep": "yes" }))).await.0, 400);
}

#[tokio::test]
async fn the_choice_survives_a_stop_and_a_restart() {
    let mut w = World::with(|c| c.keep_versions = Some(0)).await;
    saved(&w).await;
    publish(&w, "beef", 9);
    w.mood(Mood::StallAfter(1000));
    assert_eq!(w.call("POST", UPDATE, Some(json!({ "keep": true }))).await.0, 200);
    w.job_when("stalled", |j| j["done_bytes"].as_u64() > Some(1000)).await;
    w.stop().await;
    w.start_again().await;
    let job = w.job_when("continued", |j| j["status"] == "downloading").await;
    w.call("DELETE", &format!("/api/downloads/{}", job["id"].as_str().unwrap()), None).await;

    w.mood(Mood::Normal);
    assert_eq!(w.update().await["status"], "done", "resumed without saying it again");
    assert_eq!(kept(&w).await, ["c0ffee"]);
    assert!(w.shelf().await[FOLDER].get("keep").is_none());
}

#[tokio::test]
async fn changes_are_shown_before_updating() {
    let w = World::new().await;
    saved(&w).await;
    w.publish("beef", |files| {
        files[1].1 = data(9, 250_000);
        files[2] = ("extra.txt".into(), b"new".to_vec());
    });
    let before = w.meta();
    let path = format!("/api/library/{FOLDER}/changes");
    let changes = w.get(&path).await;
    assert_eq!((&changes["sha"], &changes["known"]), (&json!("beef"), &json!(true)));
    assert_eq!(changes["added"][0]["path"], "extra.txt");
    assert_eq!(changes["changed"], json!([{ "path": "model.safetensors", "size": 250_000, "old_size": 300_000 }]));
    assert_eq!(changes["removed"], json!([{ "path": "onnx/model.onnx", "size": 100_000 }]));
    assert_eq!(changes["download_bytes"], 250_003);
    let commits = changes["commits"].as_array().unwrap();
    assert_eq!((commits.len(), &commits[0]["title"]), (1, &json!("Commit beef")), "only what's new");
    assert_eq!(w.meta(), before);

    w.mood(Mood::Down);
    assert_eq!(w.call("GET", &path, None).await.0, 503);
}

#[tokio::test]
async fn an_older_version_can_be_picked() {
    let w = World::new().await;
    publish(&w, "beef", 9);
    let history = w.get("/api/repo/history?repo_id=org/model").await;
    let shas: Vec<_> = history["commits"].as_array().unwrap().iter().map(|c| c["sha"].as_str().unwrap()).collect();
    assert_eq!(shas, ["beef", "c0ffee"]);
    assert_eq!(history["refs"]["branches"][1]["name"], "fp16");

    assert_eq!(pick(&w, "../main").await.0, 400);
    let (status, job) = pick(&w, "c0ffee").await;
    assert_eq!((status, &job["sha"], &job["pinned"]), (200, &json!("c0ffee"), &json!(true)), "{job}");
    assert_eq!(w.finished().await["status"], "done");
    assert!(weights(&w) == data(1, 300_000));
    let meta = w.meta();
    assert_eq!((&meta["revision"], &meta["pinned"]), (&json!("main"), &json!(true)), "it still knows its branch");
    let repo = w.get("/api/repo?repo_id=org/model").await;
    assert_eq!(
        (&repo["sha"], &repo["local_sha"], &repo["local_pinned"]),
        (&json!("beef"), &json!("c0ffee"), &json!(true))
    );

    // There's a newer one, and unpinning is all it takes to get it.
    let check = w.get(&format!("/api/library/{FOLDER}/check")).await;
    assert_eq!(check["update_available"], true);
    annotate(&w, "c0ffee", json!({ "pinned": false })).await;
    w.update().await;
    assert!(weights(&w) == data(9, 300_000));
    assert_eq!(kept(&w).await, ["c0ffee"]);
}

#[tokio::test]
async fn an_unfinished_pinned_version_is_finished_as_it_is() {
    let w = World::new().await;
    publish(&w, "beef", 9);
    w.mood(Mood::StallAfter(1000));
    let (_, job) = pick(&w, "c0ffee").await;
    w.job_when("stalled", |j| j["done_bytes"].as_u64() > Some(1000)).await;
    w.call("DELETE", &format!("/api/downloads/{}", job["id"].as_str().unwrap()), None).await;
    assert_eq!(w.shelf().await[FOLDER]["incomplete"], true);

    w.mood(Mood::Normal);
    assert_eq!(w.update().await["sha"], "c0ffee");
    assert!(weights(&w) == data(1, 300_000));
}
