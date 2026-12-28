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
    assert_eq!((&model["managed"], &model["complete"]), (&json!(true), &json!(true)));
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
    assert_eq!(w.get("/api/library/me__mine/files").await, json!([{ "path": "a.GGUF", "size": 3 }]));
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
