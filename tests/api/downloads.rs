use std::fs;

use serde_json::{Value, json};

use crate::common::*;

#[tokio::test]
async fn downloads_a_whole_repo() {
    let w = World::new().await;
    let job = w.download(Value::Null).await;
    assert_eq!((&job["file_count"], &job["total_bytes"]), (&json!(3), &json!(400_008)));

    let job = w.finished().await;
    assert_eq!(job["status"], "done", "{job}");
    assert_eq!(job["done_bytes"], job["total_bytes"]);
    for path in ["config.json", "model.safetensors", "onnx/model.onnx"] {
        w.assert_intact(path);
    }
    let meta = w.meta();
    assert_eq!(meta["complete"], true);
    assert_eq!(meta["license"], "mit, other");
    assert!(meta["files"]["config.json"]["checksum"].as_str().unwrap().starts_with("git:"));
    assert!(meta["files"]["model.safetensors"]["checksum"].as_str().unwrap().starts_with("sha256:"));
    assert!(!w.model().join(".cache").exists());
}

#[tokio::test]
async fn stop_keeps_the_data_and_starting_again_resumes() {
    let w = World::new().await;
    w.mood(Mood::StallAfter(120_000));
    let include = json!(["model.safetensors"]);
    let job = w.download(include.clone()).await;
    w.job_when("at 120000", |j| j["done_bytes"] == 120_000).await;

    let (status, _) = w.call("DELETE", &format!("/api/downloads/{}", job["id"].as_str().unwrap()), None).await;
    assert_eq!(status, 200);
    let stopped = w.get("/api/downloads").await[0].clone();
    assert_eq!((&stopped["status"], &stopped["done_bytes"]), (&json!("cancelled"), &json!(120_000)));

    // The shelf says it's unfinished instead of passing it off as a model added by hand.
    let model = &w.shelf().await[FOLDER];
    assert_eq!(model["managed"], true);
    assert_eq!(model["complete"], false);
    assert_eq!(model["partial_bytes"], 120_000);

    w.requests();
    w.mood(Mood::Normal);
    let job = w.download(include).await;
    assert_eq!(job["done_bytes"], 120_000, "progress continues from there");
    assert_eq!(w.finished().await["status"], "done");
    assert_eq!(w.requests(), [("model.safetensors".to_owned(), 120_000)]);
    w.assert_intact("model.safetensors");
    let model = &w.shelf().await[FOLDER];
    assert_eq!((&model["complete"], &model["partial_bytes"]), (&json!(true), &json!(0)));
}

#[tokio::test]
async fn broken_connections_are_retried_from_where_they_broke() {
    let w = World::new().await;
    w.mood(Mood::DropAfter(40_000)); // 300 kB takes 8 connections, more than the limit without progress
    w.download(json!(["model.safetensors"])).await;
    let job = w.finished().await;
    assert_eq!(job["status"], "done", "{job}");
    w.assert_intact("model.safetensors");
    let offsets: Vec<u64> = w.requests().iter().map(|r| r.1).collect();
    assert!(offsets.len() >= 8 && offsets.is_sorted_by(|a, b| a < b), "{offsets:?}");
}

#[tokio::test]
async fn damaged_data_never_reaches_the_shelf() {
    let w = World::new().await;
    w.mood(Mood::Corrupt);
    w.download(json!(["model.safetensors"])).await;
    let job = w.finished().await;
    assert_eq!(job["status"], "error");
    assert!(job["error"].as_str().unwrap().contains("checksum"), "{job}");
    assert_eq!(w.requests().len(), 2, "one more try, from the start");
    assert!(!w.model().exists());
}

#[tokio::test]
async fn a_damaged_part_is_thrown_away() {
    let w = World::new().await;
    w.mood(Mood::StallAfter(120_000));
    let job = w.download(json!(["model.safetensors"])).await;
    w.job_when("at 120000", |j| j["done_bytes"] == 120_000).await;
    w.call("DELETE", &format!("/api/downloads/{}", job["id"].as_str().unwrap()), None).await;
    let part = fs::read_dir(w.model().join(".cache/hoard")).unwrap().next().unwrap().unwrap().path();
    let mut content = fs::read(&part).unwrap();
    content[5] ^= 1;
    fs::write(&part, content).unwrap();

    w.mood(Mood::Normal);
    w.download(json!(["model.safetensors"])).await;
    assert_eq!(w.finished().await["status"], "done");
    w.assert_intact("model.safetensors");
}

#[tokio::test]
async fn starts_over_when_the_server_cannot_resume() {
    let w = World::new().await;
    w.mood(Mood::StallAfter(120_000));
    let job = w.download(json!(["model.safetensors"])).await;
    w.job_when("at 120000", |j| j["done_bytes"] == 120_000).await;
    w.call("DELETE", &format!("/api/downloads/{}", job["id"].as_str().unwrap()), None).await;
    w.mood(Mood::IgnoreRange);
    w.download(json!(["model.safetensors"])).await;
    assert_eq!(w.finished().await["status"], "done");
    w.assert_intact("model.safetensors");
}

#[tokio::test]
async fn gives_up_when_retrying_gets_nowhere() {
    let w = World::new().await;
    w.mood(Mood::DropAfter(0));
    w.download(json!(["model.safetensors"])).await;
    let job = w.finished().await;
    assert_eq!(job["status"], "error");
    assert!(job["error"].as_str().unwrap().contains("connection"), "{job}");
    assert_eq!(w.requests().len(), 6);
}

#[tokio::test]
async fn an_outage_is_reported_clearly() {
    let w = World::new().await;
    w.mood(Mood::Down);
    let (status, body) = w.call("POST", "/api/downloads", Some(json!({ "repo_id": REPO }))).await;
    assert_eq!(status, 503);
    assert!(body["detail"].as_str().unwrap().contains("having problems"));
}

#[tokio::test]
async fn a_gated_model_leaves_nothing_behind() {
    let w = World::new().await;
    w.mood(Mood::Gated);
    w.download(Value::Null).await;
    let job = w.finished().await;
    assert_eq!(job["status"], "error");
    assert!(job["error"].as_str().unwrap().contains("gated"), "{job}");
    assert!(w.shelf().await.is_empty());
}

#[tokio::test]
async fn a_folder_that_cannot_be_written_does_not_block_the_model() {
    let w = World::new().await;
    fs::write(w.model(), "a file where the folder should go").unwrap();
    for _ in 0..2 {
        let (status, body) = w.call("POST", "/api/downloads", Some(json!({ "repo_id": REPO }))).await;
        assert_eq!(status, 500);
        assert!(body["detail"].as_str().unwrap().starts_with("Can't write to"), "{body}");
    }
    assert_eq!(w.get("/api/downloads").await, json!([]));
}

#[tokio::test]
async fn a_folder_that_vanishes_ends_the_job() {
    let w = World::new().await;
    w.mood(Mood::DropAfter(100_000));
    w.download(json!(["model.safetensors"])).await;
    w.job_when("started", |j| j["done_bytes"].as_u64() > Some(0)).await;
    fs::remove_dir_all(w.model()).unwrap();
    assert_eq!(w.finished().await["status"], "error");
}

#[tokio::test]
async fn adding_files_merges_the_selection_and_counts_what_is_there() {
    let w = World::new().await;
    w.download(json!(["config.json"])).await;
    w.finished().await;
    w.requests();

    let job = w.download(json!(["*.onnx"])).await;
    assert_eq!(job["include"], json!(["*.onnx", "config.json"]));
    assert_eq!((&job["total_bytes"], &job["done_bytes"]), (&json!(100_008), &json!(8)));
    assert_eq!(w.finished().await["status"], "done");
    assert_eq!(w.requests(), [("onnx/model.onnx".to_owned(), 0)], "config.json isn't fetched again");
}

#[tokio::test]
async fn stopping_an_addition_leaves_the_model_complete() {
    let w = World::new().await;
    w.download(json!(["config.json"])).await;
    w.finished().await;
    let before = w.meta();
    w.mood(Mood::StallAfter(1000));
    let job = w.download(json!(["model.safetensors"])).await;
    w.job_when("at 1008", |j| j["done_bytes"] == 1008).await;
    w.call("DELETE", &format!("/api/downloads/{}", job["id"].as_str().unwrap()), None).await;
    assert_eq!(w.meta(), before);
    assert_eq!(w.shelf().await[FOLDER]["partial_bytes"], 1000);
}

#[tokio::test]
async fn selections() {
    let w = World::new().await;
    w.fake.lock().unwrap().files.push(("weights[v1].bin".into(), data(3, 50)));
    let start = |include: Value| w.call("POST", "/api/downloads", Some(json!({ "repo_id": REPO, "include": include })));
    assert_eq!(start(json!([])).await, (400, json!({ "detail": "No files selected" })));
    assert_eq!(start(json!(["*.gguf"])).await.0, 400);
    assert!(!w.model().exists());

    w.download(json!(["weights[v1].bin"])).await;
    assert_eq!(w.finished().await["status"], "done");
    w.assert_intact("weights[v1].bin");
}

#[tokio::test]
async fn one_download_per_model_and_no_delete_meanwhile() {
    let w = World::new().await;
    w.mood(Mood::StallAfter(10));
    let job = w.download(Value::Null).await;
    assert_eq!(w.call("POST", "/api/downloads", Some(json!({ "repo_id": REPO }))).await.0, 409);
    assert_eq!(w.call("DELETE", &format!("/api/library/{FOLDER}"), None).await.0, 409);
    assert_eq!(w.shelf().await[FOLDER]["downloading"], true);

    w.call("DELETE", &format!("/api/downloads/{}", job["id"].as_str().unwrap()), None).await;
    assert_eq!(w.call("DELETE", &format!("/api/library/{FOLDER}"), None).await.0, 200);
    assert!(!w.model().exists());
    w.call("POST", "/api/downloads/clear", None).await;
    assert_eq!(w.get("/api/downloads").await, json!([]));
    assert_eq!(w.call("DELETE", "/api/downloads/nope", None).await.0, 404);
}

#[tokio::test]
async fn repo_files_cannot_escape_the_model_folder() {
    let w = World::new().await;
    for path in ["../../escaped", ".hoard.json", ".cache/hoard/x", "/abs"] {
        w.fake.lock().unwrap().files.push((path.into(), b"bad".to_vec()));
    }
    let job = w.download(Value::Null).await;
    assert_eq!(job["file_count"], 3);
    assert_eq!(w.finished().await["status"], "done");
    assert_eq!(w.meta()["repo_id"], REPO);
}
