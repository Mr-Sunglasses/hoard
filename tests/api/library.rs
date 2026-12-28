use std::{fs, os::unix::fs::symlink};

use serde_json::{Value, json};

use crate::common::*;

fn write_legacy_model(w: &World, include: Value) {
    let files = w.fake.lock().unwrap().files.clone();
    for (path, content) in files {
        let path = w.model().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    // Exactly what the Python version wrote.
    let meta = json!({ "repo_id": REPO, "revision": "main", "sha": "c0ffee", "include": include, "license": "mit",
        "pipeline_tag": null, "library_name": null, "gated": false, "downloaded_at": "2026-11-12T16:03:44+00:00" });
    fs::write(w.model().join(".hoard.json"), meta.to_string()).unwrap();
}

#[tokio::test]
async fn models_from_the_python_version_keep_working() {
    let w = World::new().await;
    write_legacy_model(&w, Value::Null);
    let leftovers = w.model().join(".cache/huggingface/download");
    fs::create_dir_all(&leftovers).unwrap();
    fs::write(leftovers.join("x.incomplete"), "12345").unwrap();

    let model = &w.shelf().await[FOLDER];
    assert_eq!((&model["managed"], &model["incomplete"]), (&json!(true), &json!(false)));
    assert_eq!(model["formats"], json!(["onnx", "safetensors"]));
    assert_eq!((&model["size"], &model["file_count"]), (&json!(400_008), &json!(3)));
    assert_eq!(model["partial_bytes"], 5);

    let check = format!("/api/library/{FOLDER}/check");
    assert_eq!(w.get(&check).await["update_available"], false);

    // A new revision that changes one file: only that one is fetched.
    {
        let mut fake = w.fake.lock().unwrap();
        fake.sha = "beef".into();
        fake.files[1].1 = data(9, 300_000); // same size, other content
    }
    assert_eq!(w.get(&check).await["update_available"], true);
    let (status, job) = w.call("POST", &format!("/api/library/{FOLDER}/update"), None).await;
    assert_eq!(status, 200, "{job}");
    let job = w.finished().await;
    assert_eq!(job["status"], "done", "{job}");
    assert_eq!(w.requests(), [("model.safetensors".to_owned(), 0)]);
    w.assert_intact("model.safetensors");
    assert_eq!(w.get(&check).await["update_available"], false);
}

#[tokio::test]
async fn folders_added_by_hand() {
    let w = World::new().await;
    fs::create_dir_all(w.models().join("me__mine")).unwrap();
    fs::write(w.models().join("me__mine/a.GGUF"), "abc").unwrap();
    fs::create_dir_all(w.models().join(".hf-home")).unwrap();
    let shelf = w.shelf().await;
    assert_eq!(shelf.len(), 1);
    let model = &shelf["me__mine"];
    assert_eq!((&model["managed"], &model["repo_id"]), (&json!(false), &json!("me/mine")));
    assert_eq!(model["formats"], json!(["gguf"]));
    assert_eq!(w.get("/api/library/me__mine/files").await, json!([{ "path": "a.GGUF", "size": 3, "pickle": false }]));
    assert_eq!(w.call("GET", "/api/library/me__mine/check", None).await.0, 400);
}

#[tokio::test]
async fn linked_models_open_and_deleting_removes_only_the_link() {
    let w = World::new().await;
    let elsewhere = w.tmp.path().join("other-disk");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("a.gguf"), "abc").unwrap();
    symlink(&elsewhere, w.models().join("linked__model")).unwrap();

    assert_eq!(w.get("/api/library/linked__model/files").await[0]["path"], "a.gguf");
    assert_eq!(w.call("DELETE", "/api/library/linked__model", None).await.0, 200);
    assert!(w.shelf().await.is_empty());
    assert!(elsewhere.join("a.gguf").exists());
}

#[tokio::test]
async fn names_cannot_reach_outside_the_models_folder() {
    let w = World::new().await;
    fs::create_dir_all(w.tmp.path().join("config")).unwrap();
    for name in ["..%2Fconfig", "%2E%2E", ".hf-home", "..%5Cconfig"] {
        for (method, path) in
            [("GET", format!("/api/library/{name}/files")), ("DELETE", format!("/api/library/{name}"))]
        {
            let status = w.call(method, &path, None).await.0;
            assert!((400..500).contains(&status), "{method} {path}: {status}");
        }
    }
    assert!(w.tmp.path().join("config").exists());
}

#[tokio::test]
async fn summaries_are_remembered_until_something_changes() {
    let w = World::new().await;
    fs::create_dir_all(w.models().join("me__mine")).unwrap();
    let count = async |path: &str| w.get(path).await["models"][0]["file_count"].clone();
    assert_eq!(count("/api/library").await, 0);
    fs::write(w.models().join("me__mine/a.gguf"), "abc").unwrap();
    assert_eq!(count("/api/library").await, 0, "sleeping disks aren't woken");
    assert_eq!(count("/api/library?refresh=true").await, 1);
}

#[tokio::test]
async fn folders_that_cannot_be_written_are_reported() {
    let w = World::new().await;
    fs::write(w.tmp.path().join("config"), "not a folder").unwrap();
    let problems = w.get("/api/library").await["problems"].clone();
    assert_eq!(problems.as_array().unwrap().len(), 1);
    assert!(problems[0].as_str().unwrap().contains("save the token"), "{problems}");
    fs::remove_file(w.tmp.path().join("config")).unwrap();
    assert_eq!(w.get("/api/library").await["problems"], json!([]));
}

// ---------- checking files ----------

const VERIFY: &str = "/api/library/org__model/verify";

async fn check(w: &World) -> Value {
    let (status, body) = w.call("POST", VERIFY, None).await;
    assert_eq!(status, 200, "{body}");
    loop {
        let check = w.get(VERIFY).await;
        if !["waiting", "running"].contains(&check["status"].as_str().unwrap()) {
            return check;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn damaged_and_missing_files_are_found_offline_and_repaired() {
    let w = World::new().await;
    assert_eq!(w.call("GET", VERIFY, None).await.0, 404);
    w.download(Value::Null).await;
    w.finished().await;
    w.mood(Mood::Down); // checking needs no internet
    let clean = check(&w).await;
    assert_eq!((&clean["status"], &clean["file_count"], &clean["problems"]), (&json!("done"), &json!(3), &json!([])));
    assert_eq!(clean["checked_bytes"], clean["total_bytes"]);
    assert_eq!(w.call("POST", "/api/library/org__model/repair", None).await.0, 400);

    let weights = w.model().join("model.safetensors");
    let mut content = fs::read(&weights).unwrap();
    content[1000] ^= 1;
    fs::write(&weights, &content).unwrap();
    fs::remove_file(w.model().join("config.json")).unwrap();
    let found = check(&w).await;
    let expected = json!([
        { "path": "config.json", "issue": "missing" },
        { "path": "model.safetensors", "issue": "changed or corrupted" },
    ]);
    assert_eq!(found["problems"], expected);

    // Hugging Face can't be reached, so the repair is refused and nothing is lost.
    assert_eq!(w.call("POST", "/api/library/org__model/repair", None).await.0, 503);
    assert_eq!(fs::read(&weights).unwrap(), content);
    assert_eq!(w.get(VERIFY).await["problems"], expected);

    // The repo has moved on; the repair stays at the commit we have.
    w.mood(Mood::Normal);
    w.requests();
    let (status, job) = w.call("POST", "/api/library/org__model/repair", None).await;
    assert_eq!((status, &job["needed_bytes"]), (200, &json!(300_008)), "{job}");
    assert_eq!(w.finished().await["status"], "done");
    let mut fetched: Vec<String> = w.requests().into_iter().map(|r| r.0).collect();
    fetched.sort();
    assert_eq!(fetched, ["config.json", "model.safetensors"]);
    w.assert_intact("model.safetensors");
    assert_eq!(w.call("GET", VERIFY, None).await.0, 404, "the old result no longer holds");
    assert_eq!(check(&w).await["problems"], json!([]));
}

#[tokio::test]
async fn models_from_the_python_version_are_checked_with_hugging_face_once() {
    let w = World::new().await;
    write_legacy_model(&w, json!(["*.json", "onnx/*"]));
    w.mood(Mood::Down);
    assert_eq!(check(&w).await["status"], "error");
    w.mood(Mood::Normal);
    assert_eq!(check(&w).await["file_count"], 2);
    w.mood(Mood::Down);
    let again = check(&w).await;
    assert_eq!((&again["status"], &again["file_count"]), (&json!("done"), &json!(2)));
}

#[tokio::test]
async fn only_finished_downloads_can_be_checked() {
    let w = World::new().await;
    w.mood(Mood::StallAfter(10));
    let job = w.download(Value::Null).await;
    assert_eq!(w.call("POST", VERIFY, None).await.0, 409);
    w.job_when("some files", |j| j["done_bytes"] == 28).await;
    w.call("DELETE", &format!("/api/downloads/{}", job["id"].as_str().unwrap()), None).await;
    assert_eq!(w.call("POST", VERIFY, None).await.0, 409, "unfinished");
    fs::create_dir_all(w.models().join("me__mine")).unwrap();
    assert_eq!(w.call("POST", "/api/library/me__mine/verify", None).await.0, 400);
}
