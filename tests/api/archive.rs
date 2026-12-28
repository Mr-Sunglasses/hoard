//! Old versions, model cards, and models that disappear from Hugging Face.

use std::{fs, os::unix::fs::MetadataExt, path::PathBuf, time::Duration};

use serde_json::{Value, json};

use crate::common::*;

const VERSIONS: &str = "/api/library/org__model/versions";
const CHECK: &str = "/api/library/org__model/check";

fn version(w: &World, sha: &str) -> PathBuf {
    w.model().join(".hoard-versions").join(sha)
}

fn inode(path: PathBuf) -> u64 {
    fs::metadata(path).unwrap().ino()
}

/// The commits of the old versions, newest first.
async fn kept(w: &World) -> Vec<String> {
    let versions = w.get(VERSIONS).await;
    versions.as_array().unwrap().iter().map(|v| v["sha"].as_str().unwrap().to_owned()).collect()
}

/// New weights, one file gone, one file added.
fn publish_v2(w: &World) {
    w.publish("beef", |files| {
        files[1].1 = data(9, 300_000); // same size, other content
        files[2] = ("extra.txt".into(), b"new".to_vec());
    });
}

async fn saved(w: &World) {
    w.download(Value::Null).await;
    assert_eq!(w.finished().await["status"], "done");
}

#[tokio::test]
async fn an_update_keeps_the_old_version() {
    let w = World::new().await;
    saved(&w).await;
    publish_v2(&w);
    let job = w.update().await;
    assert_eq!(job["status"], "done", "{job}");
    assert_eq!(job["needed_bytes"], 300_003, "the changed file counts, although its size is the same");

    // The new version is exactly what the repo has now.
    w.assert_intact("model.safetensors");
    assert!(!w.model().join("onnx").exists(), "what left the repo is only in the old version");
    let files = w.get(&format!("/api/library/{FOLDER}/files")).await;
    let paths: Vec<_> = files.as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap()).collect();
    assert_eq!(paths, ["config.json", "extra.txt", "model.safetensors"]);

    // The old one is a complete, ordinary model folder.
    let old = version(&w, "c0ffee");
    assert!(fs::read(old.join("model.safetensors")).unwrap() == data(1, 300_000));
    assert!(fs::read(old.join("onnx/model.onnx")).unwrap() == data(2, 100_000));
    assert_eq!(inode(old.join("config.json")), inode(w.model().join("config.json")), "unchanged files aren't copied");

    let versions = w.get(VERSIONS).await;
    assert_eq!(versions.as_array().unwrap().len(), 1);
    let v = &versions[0];
    assert_eq!((&v["sha"], &v["file_count"], &v["size"]), (&json!("c0ffee"), &json!(3), &json!(400_008)));
    assert_eq!((&v["own_bytes"], &v["path"]), (&json!(400_000), &json!(old.to_str().unwrap())));
    let model = &w.shelf().await[FOLDER];
    assert_eq!((&model["size"], &model["version_count"]), (&json!(300_011), &json!(1)));
    assert_eq!(model["version_bytes"], 400_000);
}

#[tokio::test]
async fn an_old_version_comes_back_without_the_network() {
    let w = World::new().await;
    saved(&w).await;
    publish_v2(&w);
    w.update().await;
    w.requests();
    w.mood(Mood::Down);

    let restore = |sha: &str| format!("{VERSIONS}/{sha}/restore");
    assert_eq!(w.call("POST", &restore("c0ffee"), None).await.0, 200);
    assert!(fs::read(w.model().join("model.safetensors")).unwrap() == data(1, 300_000));
    assert!(w.model().join("onnx/model.onnx").exists());
    assert!(!w.model().join("extra.txt").exists());
    assert!(!w.model().join(".cache").exists());
    let meta = w.meta();
    assert_eq!((&meta["sha"], &meta["incomplete"], &meta["kept_at"]), (&json!("c0ffee"), &Value::Null, &Value::Null));
    assert_eq!(kept(&w).await, ["beef"], "the two traded places");
    assert_eq!(w.shelf().await[FOLDER]["upstream"]["update_available"], true);

    // Updating again takes everything from the disk.
    w.mood(Mood::Normal);
    let job = w.update().await;
    assert_eq!((&job["status"], &job["needed_bytes"]), (&json!("done"), &json!(0)));
    assert_eq!(w.requests(), []);
    w.assert_intact("model.safetensors");
    assert_eq!(kept(&w).await, ["c0ffee"]);

    assert_eq!(w.call("DELETE", &format!("{VERSIONS}/c0ffee"), None).await.0, 200);
    assert!(!w.model().join(".hoard-versions").exists());
    assert_eq!(w.shelf().await[FOLDER]["version_bytes"], 0);
    w.assert_intact("model.safetensors");
    for sha in ["c0ffee", "..", "%2e%2e%2f"] {
        assert_eq!(w.call("DELETE", &format!("{VERSIONS}/{sha}"), None).await.0, 404, "{sha}");
        assert_eq!(w.call("POST", &restore(sha), None).await.0, 404, "{sha}");
    }
}

#[tokio::test]
async fn an_interrupted_update_keeps_exactly_one_old_version() {
    let mut w = World::new().await;
    saved(&w).await;
    publish_v2(&w);
    w.mood(Mood::StallAfter(1000));
    let update = format!("/api/library/{FOLDER}/update");
    assert_eq!(w.call("POST", &update, None).await.0, 200);
    w.job_when("stalled", |j| j["done_bytes"].as_u64() > Some(1000)).await;
    assert_eq!(w.call("DELETE", &format!("{VERSIONS}/c0ffee"), None).await.0, 409, "not while it's being replaced");
    w.stop().await;
    w.start_again().await;
    w.job_when("continued", |j| j["status"] == "downloading").await;
    let id = w.get("/api/downloads").await[0]["id"].as_str().unwrap().to_owned();
    w.call("DELETE", &format!("/api/downloads/{id}"), None).await;
    assert_eq!(kept(&w).await, ["c0ffee"]);

    // Yet another version appears. The half-updated mix isn't worth keeping.
    w.mood(Mood::Normal);
    w.publish("f00d", |files| files[1].1 = data(7, 300_000));
    assert_eq!(w.update().await["status"], "done");
    w.assert_intact("model.safetensors");
    assert_eq!(kept(&w).await, ["c0ffee"]);
    assert!(fs::read(version(&w, "c0ffee").join("model.safetensors")).unwrap() == data(1, 300_000));
}

#[tokio::test]
async fn an_update_that_changes_nothing_leaves_no_old_version() {
    let w = World::new().await;
    saved(&w).await;
    let before = w.meta();
    publish_v2(&w);
    w.mood(Mood::Gated);
    assert_eq!(w.update().await["status"], "error");
    assert_eq!(w.meta(), before);
    assert_eq!(kept(&w).await, [""; 0]);

    // A commit that only adds files loses nothing either.
    w.mood(Mood::Normal);
    w.publish("cafe", |files| {
        *files = vec![files[0].clone(), ("model.safetensors".into(), data(1, 300_000)), files[2].clone()];
        files.push(("onnx/model.onnx".into(), data(2, 100_000)));
    });
    assert_eq!(w.update().await["status"], "done");
    assert_eq!(kept(&w).await, [""; 0]);
}

#[tokio::test]
async fn a_finished_model_is_kept_even_if_adding_files_to_it_was_interrupted() {
    let w = World::new().await;
    w.download(json!(["model.safetensors"])).await;
    w.finished().await;
    w.mood(Mood::StallAfter(1000));
    let job = w.download(json!(["config.json", "onnx/*"])).await;
    w.job_when("stalled", |j| j["done_bytes"].as_u64() > Some(300_008)).await;
    w.call("DELETE", &format!("/api/downloads/{}", job["id"].as_str().unwrap()), None).await;
    assert_eq!(w.shelf().await[FOLDER]["incomplete"], true);

    w.mood(Mood::Normal);
    w.publish("beef", |files| files[1].1 = data(8, 300_000));
    assert_eq!(w.update().await["status"], "done");
    w.assert_intact("model.safetensors");
    assert_eq!(kept(&w).await, ["c0ffee"]);
    assert_eq!(w.get(VERSIONS).await[0]["incomplete"], true);
    assert!(fs::read(version(&w, "c0ffee").join("model.safetensors")).unwrap() == data(1, 300_000));
}

#[tokio::test]
async fn the_number_of_old_versions_can_be_limited() {
    for (limit, expected) in [(None, vec!["b2", "b1", "c0ffee"]), (Some(1), vec!["b2"]), (Some(0), vec![])] {
        let w = World::with(|c| c.keep_versions = limit).await;
        saved(&w).await;
        for (sha, seed) in [("b1", 11), ("b2", 12), ("b3", 13)] {
            w.publish(sha, |files| files[1].1 = data(seed, 300_000));
            assert_eq!(w.update().await["status"], "done");
        }
        assert_eq!(kept(&w).await, expected, "{limit:?}");
    }
}

#[tokio::test]
async fn a_repair_also_repairs_old_versions_that_share_the_file() {
    let w = World::new().await;
    saved(&w).await;
    w.publish("beef", |files| files[1].1 = data(9, 300_000));
    w.update().await;
    let shared = w.model().join("onnx/model.onnx");
    let mut damaged = data(2, 100_000);
    damaged[5] ^= 1;
    fs::write(&shared, damaged).unwrap(); // through both names

    let verify = format!("/api/library/{FOLDER}/verify");
    w.call("POST", &verify, None).await;
    while w.get(&verify).await["status"] != "done" {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(w.call("POST", &format!("/api/library/{FOLDER}/repair"), None).await.0, 200);
    assert_eq!(w.finished().await["status"], "done");
    w.assert_intact("onnx/model.onnx");
    let old = version(&w, "c0ffee").join("onnx/model.onnx");
    assert!(fs::read(&old).unwrap() == data(2, 100_000));
    assert_eq!(inode(old), inode(shared));
}

#[tokio::test]
async fn cards_and_licenses_come_along() {
    let w = World::new().await;
    w.publish("c0ffee", |files| {
        files.push(("README.md".into(), b"# Model".to_vec()));
        files.push(("LICENSE".into(), b"MIT".to_vec()));
    });
    let repo = w.get("/api/repo?repo_id=org/model").await;
    let always = |i: usize| repo["files"][i]["always_saved"].as_bool().unwrap();
    assert_eq!(repo["files"][0]["path"], "LICENSE");
    assert!(always(0) && always(1) && !always(2));

    w.download(json!(["config.json"])).await;
    assert_eq!(w.finished().await["file_count"], 3);
    w.assert_intact("README.md");
    w.assert_intact("LICENSE");
    assert!(w.meta()["files"]["LICENSE"]["checksum"].is_string());
    assert_eq!(w.meta()["include"], json!(["config.json"]));
}

#[tokio::test]
async fn a_model_that_disappears_is_flagged() {
    let mut w = World::new().await;
    saved(&w).await;
    let upstream = |shelf: &std::collections::HashMap<String, Value>| shelf[FOLDER]["upstream"].clone();
    assert_eq!(upstream(&w.shelf().await)["update_available"], false);

    // An outage says nothing about the model.
    w.mood(Mood::Down);
    assert_eq!(w.call("GET", CHECK, None).await.0, 503);
    assert!(w.app.upstream.check_all().await.is_err());
    assert_eq!(upstream(&w.shelf().await)["gone_since"], Value::Null);

    w.mood(Mood::Normal);
    w.fake.lock().unwrap().gone = true;
    w.app.upstream.check_all().await.unwrap();
    let since = upstream(&w.shelf().await)["gone_since"].clone();
    assert!(since.is_string());

    // Remembered over a restart, with the first date.
    w.stop().await;
    w.start_again().await;
    let check = w.get(CHECK).await;
    assert_eq!((&check["gone_since"], &check["update_available"]), (&since, &json!(false)));

    w.fake.lock().unwrap().gone = false;
    assert_eq!(w.get(CHECK).await["gone_since"], Value::Null);
    assert_eq!(upstream(&w.shelf().await)["gone_since"], Value::Null);
}

#[tokio::test]
async fn models_are_checked_by_themselves() {
    let w = World::with(|c| c.check_every = Duration::from_millis(50)).await;
    saved(&w).await;
    publish_v2(&w);
    tokio::spawn(w.app.upstream.clone().watch());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while w.shelf().await[FOLDER]["upstream"]["update_available"] != true {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_renamed_model_stays_in_its_folder() {
    let w = World::new().await;
    saved(&w).await;
    publish_v2(&w);
    w.fake.lock().unwrap().new_id = Some("org/renamed".into());
    let check = w.get(CHECK).await;
    assert_eq!((&check["moved_to"], &check["update_available"]), (&json!("org/renamed"), &json!(true)));

    assert_eq!(w.update().await["status"], "done");
    assert_eq!(w.shelf().await.len(), 1);
    assert_eq!(w.meta()["repo_id"], "org/renamed");
    assert_eq!(kept(&w).await, ["c0ffee"]);
    // Browse knows it's the same model.
    assert_eq!(w.get("/api/repo?repo_id=org/renamed").await["in_library"], true);
}

#[tokio::test]
async fn without_room_for_the_old_version_nothing_is_replaced() {
    let w = World::new().await;
    saved(&w).await;
    let before = w.meta();
    publish_v2(&w);
    w.requests();
    // Stands in for a disk that can't make hard links.
    fs::write(w.model().join(".hoard-versions"), "").unwrap();
    let job = w.update().await;
    assert_eq!(job["status"], "error");
    assert!(job["error"].as_str().unwrap().contains("nothing was changed"), "{job}");
    assert_eq!((w.meta(), w.requests()), (before, vec![]));
}
