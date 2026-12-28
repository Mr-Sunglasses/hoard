use std::{fs, os::unix::fs::PermissionsExt, time::Instant};

use serde_json::json;

use crate::common::*;

#[tokio::test]
async fn password() {
    let w = World::with(|c| c.app_password = Some("secret".into())).await;
    let get = |password: Option<&str>| {
        let request = w.client.get(format!("{}/api/library", w.url));
        password.map_or(w.client.get(format!("{}/", w.url)), |p| request.basic_auth("any", Some(p))).send()
    };
    let response = get(None).await.unwrap();
    assert_eq!(response.status(), 401);
    assert!(response.headers()["www-authenticate"].to_str().unwrap().starts_with("Basic"));
    assert_eq!(get(Some("wrong")).await.unwrap().status(), 401);
    assert_eq!(get(Some("secret")).await.unwrap().status(), 200);
    let health = w.client.get(format!("{}/healthz", w.url)).send().await.unwrap();
    assert_eq!(health.status(), 200, "Docker's health check has no password");
}

#[tokio::test]
async fn other_websites_are_kept_out() {
    let w = World::new().await;
    let clear = || w.client.post(format!("{}/api/downloads/clear", w.url));
    assert_eq!(clear().send().await.unwrap().status(), 403);
    assert_eq!(clear().header("X-Requested-With", "hoard").send().await.unwrap().status(), 200);
    let rebinding = clear().header("X-Requested-With", "hoard").header("Host", "evil.example");
    assert_eq!(rebinding.send().await.unwrap().status(), 421);
}

#[tokio::test]
async fn web_ui() {
    let w = World::new().await;
    let page = w.client.get(&w.url).send().await.unwrap();
    assert_eq!(page.headers()["content-type"], "text/html; charset=utf-8");
    assert_eq!(page.headers()["x-frame-options"], "DENY");
    let csp = page.headers()["content-security-policy"].to_str().unwrap();
    assert!(csp.contains("script-src 'self';") && csp.contains("frame-ancestors 'none'"));
    let etag = page.headers()["etag"].clone();
    let again = w.client.get(&w.url).header("If-None-Match", etag).send().await.unwrap();
    assert_eq!(again.status(), 304);

    let html = w.client.get(&w.url).send().await.unwrap().text().await.unwrap();
    let built = |extension: &str| {
        let end =
            html.find(&format!(".{extension}\"")).expect("run `npm ci && npm run build` in ui/") + extension.len() + 1;
        html[..end].rsplit('"').next().unwrap().to_owned()
    };
    let forever = "public, max-age=31536000, immutable";
    for (path, kind, cache) in [
        (built("js").as_str(), "text/javascript; charset=utf-8", "no-cache"), // theme-init.js comes first
        (built("css").as_str(), "text/css; charset=utf-8", forever),
        ("/static/icons.svg", "image/svg+xml", "no-cache"),
    ] {
        let file = w.client.get(format!("{}{path}", w.url)).send().await.unwrap();
        assert_eq!((file.status().as_u16(), &file.headers()["content-type"]), (200, &kind.parse().unwrap()), "{path}");
        assert_eq!(file.headers()["cache-control"], cache, "{path}");
    }
    assert_eq!(w.call("GET", "/static/../Cargo.toml", None).await.0, 404);
}

#[tokio::test]
async fn browsing() {
    let w = World::new().await;
    let results = w.get("/api/search?q=x&limit=5").await;
    assert_eq!(results[0]["id"], REPO);
    assert_eq!(results[0]["last_modified"], "2026-01-01T00:00:00.000Z");
    let repo = w.get(&format!("/api/repo?repo_id={REPO}")).await;
    assert_eq!(
        (&repo["in_library"], &repo["gated"], &repo["files"][0]),
        (
            &json!(false),
            &json!(false),
            &json!({ "path": "config.json", "size": 8, "pickle": false, "always_saved": false })
        )
    );

    assert_eq!(repo["security"], json!({ "scanned": true, "issues": [{ "path": "a.bin", "level": "unsafe" }] }));

    assert_eq!(w.call("GET", "/api/repo?repo_id=a/b/c", None).await.0, 400);
    let (status, body) = w.call("GET", "/api/repo?repo_id=nobody/nothing", None).await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(w.call("GET", "/api/repo", None).await.0, 400);
}

#[tokio::test]
async fn offline() {
    let w = World::with(|c| {
        c.hf_endpoint = "http://127.0.0.1:9".into(); // nothing listens there
        c.env_token = Some(GOOD_TOKEN.into());
    })
    .await;
    let started = Instant::now();
    for path in ["/api/search?q=x", "/api/repo?repo_id=a/b"] {
        let (status, body) = w.call("GET", path, None).await;
        assert_eq!(status, 503);
        assert!(body["detail"].as_str().unwrap().contains("Can't reach Hugging Face"));
    }
    let token = w.get("/api/settings/token").await;
    assert_eq!((&token["source"], &token["valid"]), (&json!("env"), &json!(null)));
    w.get("/api/library").await;
    assert!(started.elapsed().as_secs() < 5);
}

#[tokio::test]
async fn token() {
    let w = World::new().await;
    let url = "/api/settings/token";
    assert_eq!(w.get(url).await, json!({ "source": null, "ui_writable": true, "protected": false }));
    for bad in ["nonsense", "hf_badbadbadbadbadbadbad"] {
        assert_eq!(w.call("PUT", url, Some(json!({ "token": bad }))).await.0, 400);
    }
    // Not being able to ask isn't a rejection.
    w.mood(Mood::Down);
    assert_eq!(w.call("PUT", url, Some(json!({ "token": GOOD_TOKEN }))).await.0, 503);
    w.mood(Mood::Normal);

    let (status, saved) = w.call("PUT", url, Some(json!({ "token": format!(" {GOOD_TOKEN}\n") }))).await;
    assert_eq!((status, &saved["user"]), (200, &json!("someone")));
    let file = w.tmp.path().join("config/hf_token");
    assert_eq!(fs::read_to_string(&file).unwrap(), GOOD_TOKEN);
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);

    let status = w.get(url).await;
    assert_eq!(
        (&status["source"], &status["valid"], &status["hint"]),
        (&json!("ui"), &json!(true), &json!("hf_…good"))
    );
    assert!(!status.to_string().contains(GOOD_TOKEN));

    w.call("DELETE", url, None).await;
    assert_eq!(w.get(url).await["source"], json!(null));
    assert!(!file.exists());
}

#[tokio::test]
async fn the_token_goes_to_hugging_face_but_not_to_its_cdn() {
    let w = World::with(|c| c.env_token = Some(GOOD_TOKEN.into())).await;
    w.mood(Mood::Redirect);
    w.download(json!(["model.safetensors"])).await;
    assert_eq!(w.finished().await["status"], "done");
    w.assert_intact("model.safetensors");
    assert_eq!(w.fake.lock().unwrap().tokens, (Some(format!("Bearer {GOOD_TOKEN}")), None));
}

#[tokio::test]
async fn ten_wrong_passwords_lock_that_visitor_out() {
    let w = World::with(|c| {
        c.app_password = Some("right".into());
        c.trusted_proxies = vec!["127.0.0.0/8".parse().unwrap()];
    })
    .await;
    let get = |visitor: &str, password: Option<&str>| {
        let request = w.client.get(format!("{}/api/downloads", w.url)).header("X-Forwarded-For", visitor);
        password.map_or(request.try_clone().unwrap(), |p| request.basic_auth("me", Some(p))).send()
    };
    for _ in 0..15 {
        assert_eq!(get("10.1.1.1", None).await.unwrap().status(), 401, "no password isn't a wrong one");
    }
    for _ in 0..10 {
        assert_eq!(get("10.1.1.1", Some("wrong")).await.unwrap().status(), 401);
    }
    let locked = get("10.1.1.1", Some("right")).await.unwrap();
    assert_eq!(locked.status(), 429);
    assert!(locked.headers()["retry-after"].to_str().unwrap().parse::<u32>().unwrap() > 0);
    let other = get("10.1.1.2", Some("right")).await.unwrap();
    assert_eq!(other.status(), 200);
    assert_eq!(other.headers()["cache-control"], "no-store");
}
