//! Admin listener tests: in-memory store, no network.

use std::{sync::Arc, time::Duration};

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    routing::get,
    Router,
};
use serde_json::{json, Value};
use serenity::{cache::Cache, http::Http};
use songbird::Songbird;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

use super::{auth::Credentials, harden, router, AdminConfig, AdminDeps, AdminState, LOGIN_PER_IP};
use crate::{
    ai::AiEngine,
    discord::registry::{BotInfo, BotRegistry},
    i18n::I18n,
    notices::NoticeBoard,
    player::{PlayerDeps, PlayerManager},
    procs::ProcessRegistry,
    sources::Sources,
    store::{now_secs, SessionWriter, Store},
    AppState,
};

const USER: &str = "operator";
const PASSWORD: &str = "correct horse battery staple";

async fn app_state() -> AppState {
    let dir = std::env::temp_dir().join(format!("lynx-admin-test-{}", uuid::Uuid::new_v4()));
    let config = Arc::new(crate::ai::test_util::config(dir.clone()));
    let store = Store::open_in_memory().await.unwrap();
    let i18n = Arc::new(I18n::load("en").unwrap());
    let procs = ProcessRegistry::new();
    let sources = Sources::new(&config, store.clone(), procs.clone()).unwrap();
    let (sessions, _task) = SessionWriter::spawn(store.clone());
    let bots = Arc::new(BotRegistry::new(
        (0..2)
            .map(|i| {
                Arc::new(BotInfo::new(
                    i,
                    Arc::new(Http::new("x")),
                    Arc::new(Cache::new()),
                    Songbird::serenity(),
                ))
            })
            .collect(),
    ));
    let ai = AiEngine::new(&config, store.clone(), sources.clone());
    let players = PlayerManager::new(PlayerDeps {
        config: config.clone(),
        i18n: i18n.clone(),
        store: store.clone(),
        sources: sources.clone(),
        procs: procs.clone(),
        sessions,
        bots: bots.clone(),
        ai: ai.clone(),
        http: reqwest::Client::new(),
    });
    AppState {
        config,
        store,
        i18n,
        procs,
        sources,
        bots,
        players,
        ai,
        ytdlp_version: Default::default(),
        notices: NoticeBoard::default(),
        updates: Default::default(),
        limits: Default::default(),
        lifetime: Some(Arc::new(crate::lifetime::Lifetime::open_in_memory().await.unwrap())),
        status_page: crate::statuspage::StatusPage::with_base(&dir, "http://127.0.0.1:9"),
        shutdown: CancellationToken::new(),
    }
}

fn cfg(user: Option<&str>, password: Option<&str>) -> AdminConfig {
    AdminConfig {
        credentials: Credentials::from_parts(user.map(String::from), password.map(String::from), None),
        host: "127.0.0.1".into(),
        port: 0,
        web_dir: None,
        cookie_secure: None,
    }
}

fn deps(app: AppState) -> AdminDeps {
    AdminDeps {
        app,
        main: tokio::runtime::Handle::current(),
        snapshot: tokio::sync::watch::channel(None).1,
    }
}

struct H {
    app: Router,
    state: AppState,
}

async fn harness() -> H {
    let state = app_state().await;
    let admin = AdminState::new(deps(state.clone()), &cfg(Some(USER), Some(PASSWORD))).unwrap();
    H {
        app: router(admin, None),
        state,
    }
}

struct Res {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Value,
}

impl H {
    async fn send(
        &self,
        method: &str,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
        extra: &[(&str, &str)],
    ) -> Res {
        let mut req = Request::builder().method(method).uri(path);
        if !extra.iter().any(|(k, _)| *k == "x-real-ip") {
            req = req.header("x-real-ip", "198.51.100.7");
        }
        if method != "GET" {
            req = req.header("x-lynx-admin", "1");
        }
        if let Some(c) = cookie {
            req = req.header(header::COOKIE, format!("lynx_admin={c}"));
        }
        for (k, v) in extra {
            req = req.header(*k, *v);
        }
        let req = match body {
            Some(b) => req
                .header("content-type", "application/json")
                .body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Res { status, headers, body }
    }

    async fn login(&self) -> String {
        let r = self
            .send(
                "POST",
                "/api/login",
                None,
                Some(json!({ "username": USER, "password": PASSWORD })),
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        let cookie = r.headers[header::SET_COOKIE].to_str().unwrap().to_owned();
        cookie
            .split(';')
            .next()
            .unwrap()
            .strip_prefix("lynx_admin=")
            .unwrap()
            .to_owned()
    }
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or("")
}

#[tokio::test]
async fn admin_is_off_without_username_and_password() {
    let state = app_state().await;
    assert!(AdminState::new(deps(state.clone()), &cfg(None, None)).is_none());
    assert!(
        AdminState::new(deps(state.clone()), &cfg(None, Some(PASSWORD))).is_none(),
        "no username"
    );
    assert!(
        AdminState::new(deps(state.clone()), &cfg(Some(USER), None)).is_none(),
        "no password"
    );
    assert!(
        AdminState::new(deps(state), &cfg(Some(USER), Some("short"))).is_some(),
        "any non-empty password is accepted"
    );
    assert!(!cfg(None, None).enabled());
    assert!(cfg(Some(USER), Some(PASSWORD)).enabled());
    assert!(
        super::start(app_state().await, cfg(None, None)).is_none(),
        "nothing starts when off"
    );
    let debug = format!("{:?}", cfg(Some(USER), Some(PASSWORD)));
    assert!(
        !debug.contains(PASSWORD) && !debug.contains(USER),
        "credentials never show in logs: {debug}"
    );
}

#[tokio::test]
async fn login_cookie_and_logout() {
    let h = harness().await;
    let r = h.send("GET", "/api/session", None, None, &[]).await;
    assert_eq!(r.body, json!({ "enabled": true, "authenticated": false }));
    assert_eq!(r.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(r.headers[header::X_FRAME_OPTIONS], "DENY");
    assert!(r.headers[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .contains("frame-ancestors 'none'"));

    for (u, p) in [
        (USER, "wrong"),
        ("admin", PASSWORD),
        ("", ""),
        (USER, &format!("{PASSWORD} ")[..]),
    ] {
        let r = h
            .send(
                "POST",
                "/api/login",
                None,
                Some(json!({ "username": u, "password": p })),
                &[("x-real-ip", "198.51.100.50")],
            )
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{u}/{p}");
        assert_eq!(code(&r.body), "wrong_credentials");
        assert!(r.headers.get(header::SET_COOKIE).is_none());
    }
    let r = h
        .send("POST", "/api/login", None, Some(json!({ "password": PASSWORD })), &[])
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "the username is required");

    let r = h
        .send(
            "POST",
            "/api/login",
            None,
            Some(json!({ "username": USER, "password": PASSWORD })),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let cookie = r.headers[header::SET_COOKIE].to_str().unwrap();
    assert!(cookie.starts_with("lynx_admin="), "{cookie}");
    assert!(cookie.contains("; HttpOnly"), "{cookie}");
    assert!(cookie.contains("; SameSite=Strict"), "{cookie}");
    assert!(cookie.contains("; Path=/"), "{cookie}");
    assert!(
        cookie.contains(&format!("; Max-Age={}", super::SESSION_TTL.as_secs())),
        "{cookie}"
    );
    assert!(!cookie.contains("Secure"), "plain http (dev): no Secure flag");
    let token = cookie
        .split(';')
        .next()
        .unwrap()
        .strip_prefix("lynx_admin=")
        .unwrap()
        .to_owned();
    assert_eq!(token.len(), 64);

    let r = h
        .send(
            "POST",
            "/api/login",
            None,
            Some(json!({ "username": USER, "password": PASSWORD })),
            &[("x-forwarded-proto", "https")],
        )
        .await;
    assert!(
        r.headers[header::SET_COOKIE].to_str().unwrap().ends_with("; Secure"),
        "Secure behind HTTPS"
    );

    let r = h.send("GET", "/api/session", Some(&token), None, &[]).await;
    assert_eq!(r.body["authenticated"], true);
    assert_eq!(
        h.send("GET", "/api/tweaks", Some(&token), None, &[]).await.status,
        StatusCode::OK
    );

    let r = h.send("POST", "/api/logout", Some(&token), None, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.headers[header::SET_COOKIE].to_str().unwrap().contains("Max-Age=0"));
    let r = h.send("GET", "/api/tweaks", Some(&token), None, &[]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "the session is gone after logout");
}

#[tokio::test]
async fn login_is_rate_limited_per_ip() {
    let h = harness().await;
    for _ in 0..LOGIN_PER_IP {
        let r = h
            .send(
                "POST",
                "/api/login",
                None,
                Some(json!({ "username": USER, "password": "nope" })),
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    // Even the right credentials are refused while over the limit.
    let r = h
        .send(
            "POST",
            "/api/login",
            None,
            Some(json!({ "username": USER, "password": PASSWORD })),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.headers.get(header::SET_COOKIE).is_none());
    // Another address still can.
    let r = h
        .send(
            "POST",
            "/api/login",
            None,
            Some(json!({ "username": USER, "password": PASSWORD })),
            &[("x-real-ip", "198.51.100.8")],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn everything_but_the_session_check_needs_a_login() {
    let h = harness().await;
    for (m, p) in [
        ("GET", "/api/overview"),
        ("GET", "/api/activity"),
        ("GET", "/api/logs"),
        ("GET", "/api/logs/stream"),
        ("GET", "/api/notices"),
        ("POST", "/api/notices"),
        ("PUT", "/api/notices/1"),
        ("DELETE", "/api/notices/1"),
        ("GET", "/api/tweaks"),
        ("PUT", "/api/tweaks"),
        ("GET", "/api/auto-update"),
        ("PUT", "/api/auto-update"),
        ("POST", "/api/auto-update/check"),
        ("POST", "/api/actions/ytdlp-update"),
        ("POST", "/api/actions/clear-stream-cache"),
        ("POST", "/api/actions/clear-lookup-cache"),
    ] {
        let body = (m == "POST" || m == "PUT").then(|| json!({}));
        let r = h.send(m, p, Some(&"0".repeat(64)), body.clone(), &[]).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{m} {p}");
        let r = h.send(m, p, None, body, &[]).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{m} {p}");
    }
    let r = h.send("GET", "/api/nope", None, None, &[]).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn mutating_requests_need_the_csrf_header_and_same_origin() {
    let h = harness().await;
    let token = h.login().await;
    let req = |headers: &[(&str, &str)]| {
        let mut b = Request::builder()
            .method("POST")
            .uri("/api/actions/clear-stream-cache")
            .header(header::COOKIE, format!("lynx_admin={token}"));
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        b.body(Body::empty()).unwrap()
    };
    let status = |r: Request<Body>| {
        let app = h.app.clone();
        async move { app.oneshot(r).await.unwrap().status() }
    };
    assert_eq!(status(req(&[])).await, StatusCode::FORBIDDEN, "no admin header");
    assert_eq!(
        status(req(&[
            ("x-lynx-admin", "1"),
            ("host", "lynx.lan:81"),
            ("origin", "https://evil.example")
        ]))
        .await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(req(&[("x-lynx-admin", "1"), ("sec-fetch-site", "cross-site")])).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(req(&[
            ("x-lynx-admin", "1"),
            ("host", "lynx.lan:81"),
            ("origin", "http://lynx.lan:81")
        ]))
        .await,
        StatusCode::OK
    );
    let r = Request::builder()
        .method("POST")
        .uri("/api/login")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "username": USER, "password": PASSWORD }).to_string(),
        ))
        .unwrap();
    assert_eq!(status(r).await, StatusCode::FORBIDDEN, "sign-in is guarded too");
}

#[tokio::test]
async fn notices_crud_updates_the_board() {
    let h = harness().await;
    let token = h.login().await;
    let now = now_secs();
    let start = (now + 3600) * 1000;
    let rx = h.state.notices.subscribe();

    let r = h
        .send(
            "POST",
            "/api/notices",
            Some(&token),
            Some(json!({ "kind": "maintenance", "title": "Upgrade", "message": "New host", "startsAt": start, "durationMinutes": 10 })),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let list = r.body["notices"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    let id = list[0]["id"].as_i64().unwrap();
    assert_eq!(list[0]["endsAt"], start + 600_000);
    assert_eq!(list[0]["phase"], "upcoming", "show from defaults to now");
    assert!(rx.has_changed().unwrap());
    let (n, _) = h.state.notices.current(now).unwrap();
    assert_eq!(n.title, "Upgrade");
    assert_eq!(h.state.store.notices().await.unwrap().len(), 1, "saved in SQLite");

    for bad in [
        json!({ "kind": "party", "title": "x", "startsAt": start, "durationMinutes": 10 }),
        json!({ "kind": "info", "startsAt": start, "durationMinutes": 10 }),
        json!({ "kind": "info", "title": "x", "startsAt": start }),
        json!({ "kind": "info", "title": "x", "startsAt": start, "durationMinutes": 0 }),
        json!({ "kind": "info", "title": "x", "startsAt": start, "durationMinutes": 20000 }),
        json!({ "kind": "info", "title": "x", "startsAt": start, "endsAt": start - 1 }),
        json!({ "kind": "info", "title": "x".repeat(101), "startsAt": start, "durationMinutes": 5 }),
        json!({ "kind": "info", "title": "x", "message": "y".repeat(501), "startsAt": start, "durationMinutes": 5 }),
        json!({ "kind": "info", "title": "x", "startsAt": 5, "durationMinutes": 5 }),
        json!({ "kind": "info", "title": "x", "startsAt": (now - 7200) * 1000, "durationMinutes": 5 }),
        json!({ "kind": "info", "title": "x", "startsAt": start, "durationMinutes": 5, "showFrom": start + 600_000 }),
        json!({ "kind": "info", "title": "x", "startsAt": start, "durationMinutes": 5, "extra": 1 }),
    ] {
        let r = h
            .send("POST", "/api/notices", Some(&token), Some(bad.clone()), &[])
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {}", r.body);
    }

    let r = h
        .send(
            "PUT",
            &format!("/api/notices/{id}"),
            Some(&token),
            Some(json!({ "kind": "warning", "title": "Later", "startsAt": start, "endsAt": start + 1_800_000, "showFrom": start - 60_000 })),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["notices"][0]["kind"], "warning");
    assert_eq!(r.body["notices"][0]["phase"], Value::Null, "not announced yet");
    assert!(h.state.notices.current(now).is_none());
    assert_eq!(h.state.notices.public_json(now)["notices"], json!([]));
    let r = h
        .send(
            "PUT",
            "/api/notices/999",
            Some(&token),
            Some(json!({ "kind": "info", "title": "x", "startsAt": start, "durationMinutes": 5 })),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    let r = h
        .send("DELETE", &format!("/api/notices/{id}"), Some(&token), None, &[])
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["notices"], json!([]));
    assert!(h.state.notices.notices().is_empty());
    let r = h
        .send("DELETE", &format!("/api/notices/{id}"), Some(&token), None, &[])
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = h.send("DELETE", "/api/notices/abc", Some(&token), None, &[]).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn auto_update_settings_status_and_check_now() {
    let h = harness().await;
    let token = h.login().await;
    let r = h.send("GET", "/api/auto-update", Some(&token), None, &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let s = &r.body["settings"];
    assert_eq!(s["enabled"], false, "off by default");
    assert_eq!(s["image"], "ghcr.io/pixlgalaxy/lynx:lynx");
    assert_eq!(s["frequency"], "daily");
    assert_eq!(s["durationMinutes"], 5);
    assert_eq!(s["checkIntervalMinutes"], 60);
    assert_eq!(s["templates"]["es"]["title"], "Actualización programada");
    assert!(r.body["nextWindow"].as_i64().unwrap() > now_secs() * 1000);
    assert_eq!(r.body["defaults"]["templates"]["en"]["title"], "Scheduled update");
    assert_eq!(r.body["status"]["checking"], false);

    let mut body = s.clone();
    body["enabled"] = json!(true);
    body["frequency"] = json!("weekly");
    body["weekday"] = json!("sat");
    body["time"] = json!("3:15");
    body["timezone"] = json!("America/Mexico_City");
    body["leadHours"] = json!(72);
    let r = h
        .send("PUT", "/api/auto-update", Some(&token), Some(body.clone()), &[])
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["settings"]["time"], "03:15", "normalized");
    assert_eq!(r.body["settings"]["weekday"], "sat");
    assert!(h.state.updates.settings().settings.enabled);
    let saved = h.state.store.auto_update_settings().await.unwrap().unwrap();
    assert!(saved.contains("America/Mexico_City"), "kept across restarts: {saved}");

    for (k, v) in [
        ("image", json!("docker.io/library/nginx:latest")),
        ("image", json!("ghcr.io/Owner/lynx:lynx")),
        ("time", json!("24:00")),
        ("timezone", json!("Atlantis/Capital")),
        ("weekday", json!("someday")),
        ("frequency", json!("monthly")),
        ("leadHours", json!(0)),
        ("durationMinutes", json!(0)),
        ("checkIntervalMinutes", json!(5)),
        ("surprise", json!(1)),
    ] {
        let mut bad = body.clone();
        bad[k] = v.clone();
        let r = h
            .send("PUT", "/api/auto-update", Some(&token), Some(bad), &[])
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{k}={v}: {}", r.body);
    }
    assert_eq!(
        h.state.updates.settings().settings.timezone,
        "America/Mexico_City",
        "refused changes are not applied"
    );

    let r = h
        .send("POST", "/api/auto-update/check", Some(&token), None, &[])
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    assert_eq!(r.body["status"]["checking"], true);

    // The automatic notice cannot be edited by hand (it can be deleted).
    let start = now_secs() + 3600;
    let id = h
        .state
        .store
        .upsert_auto_notice(&crate::notices::NewNotice {
            kind: crate::notices::Kind::Maintenance,
            title: "Scheduled update".into(),
            message: "m".into(),
            starts_at: start,
            ends_at: start + 300,
            show_from: start - 600,
            active: true,
        })
        .await
        .unwrap();
    h.state.notices.set_notices(h.state.store.notices().await.unwrap());
    let r = h.send("GET", "/api/notices", Some(&token), None, &[]).await;
    assert_eq!(r.body["notices"][0]["auto"], true);
    let r = h
        .send(
            "PUT",
            &format!("/api/notices/{id}"),
            Some(&token),
            Some(json!({ "kind": "info", "title": "x", "startsAt": start * 1000, "durationMinutes": 5 })),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    let r = h
        .send("DELETE", &format!("/api/notices/{id}"), Some(&token), None, &[])
        .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn tweaks_set_flags_and_clear_caches() {
    let h = harness().await;
    let token = h.login().await;
    let r = h.send("GET", "/api/tweaks", Some(&token), None, &[]).await;
    assert_eq!(
        r.body["flags"],
        json!({ "maintenanceMode": false, "ytdlpUpdatesPaused": false })
    );

    let r = h
        .send(
            "PUT",
            "/api/tweaks",
            Some(&token),
            Some(json!({ "maintenanceMode": true })),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["flags"]["maintenanceMode"], true);
    assert!(h.state.notices.maintenance_mode());
    assert!(
        h.state.store.admin_flags().await.unwrap().maintenance_mode,
        "kept across restarts"
    );

    let r = h
        .send(
            "PUT",
            "/api/tweaks",
            Some(&token),
            Some(json!({ "ytdlpUpdatesPaused": true })),
            &[],
        )
        .await;
    assert_eq!(
        r.body["flags"],
        json!({ "maintenanceMode": true, "ytdlpUpdatesPaused": true })
    );
    assert_eq!(r.body["ytdlp"]["updatesPaused"], true);
    assert!(h.state.sources.ytdlp().updates_paused());
    let r = h
        .send(
            "PUT",
            "/api/tweaks",
            Some(&token),
            Some(json!({ "command": "rm" })),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "unknown fields are refused");

    h.state
        .store
        .cache_put("search", "k", &1, Duration::from_secs(60))
        .await
        .unwrap();
    let r = h
        .send("POST", "/api/actions/clear-lookup-cache", Some(&token), None, &[])
        .await;
    assert_eq!(r.body["removed"], 1);
    let r = h
        .send("POST", "/api/actions/clear-stream-cache", Some(&token), None, &[])
        .await;
    assert_eq!(r.body["removed"], 0);
}

#[tokio::test]
async fn overview_activity_and_logs() {
    let h = harness().await;
    let token = h.login().await;
    let r = h.send("GET", "/api/overview", Some(&token), None, &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body["health"]["status"].is_string());
    assert_eq!(r.body["health"]["bots"].as_array().unwrap().len(), 2);
    assert_eq!(r.body["labels"], json!(["Main", "Voice A"]));
    assert_eq!(r.body["totals"]["playersActive"], 0);
    assert!(r.body["totals"]["listeners"].is_number());
    assert_eq!(r.body["health"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(r.body["notices"], json!({ "total": 0, "visible": 0 }));
    assert!(
        !r.body.to_string().to_lowercase().contains("node"),
        "never 'node' in what the UI shows"
    );

    crate::stats::command("play");
    let r = h.send("GET", "/api/activity", Some(&token), None, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body["hour"]["totals"]["commands"].as_u64().unwrap() >= 1);
    assert_eq!(r.body["hour"]["series"]["commands"].as_array().unwrap().len(), 60);
    assert_eq!(r.body["day"]["series"]["commands"].as_array().unwrap().len(), 96);

    let marker = format!("admin log test {}", uuid::Uuid::new_v4());
    crate::logs::global().push("info", "lynx::test", &marker);
    let r = h.send("GET", "/api/logs", Some(&token), None, &[]).await;
    assert!(r.body["lines"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["text"] == marker.as_str()));
    let latest = r.body["latest"].as_u64().unwrap();
    let r = h
        .send("GET", &format!("/api/logs?after={latest}"), Some(&token), None, &[])
        .await;
    assert!(r.body["lines"]
        .as_array()
        .unwrap()
        .iter()
        .all(|l| l["seq"].as_u64().unwrap() > latest));
}

#[tokio::test]
async fn log_stream_sends_the_backlog_then_live_lines() {
    let h = harness().await;
    let token = h.login().await;
    let marker = format!("stream test {}", uuid::Uuid::new_v4());
    let hub = crate::logs::global();
    hub.push("warn", "lynx::test", &format!("{marker} one"));
    let after = hub.latest_seq() - 1;
    let req = Request::builder()
        .uri(format!("/api/logs/stream?after={after}"))
        .header(header::COOKIE, format!("lynx_admin={token}"))
        .body(Body::empty())
        .unwrap();
    let res = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::CONTENT_TYPE], "text/event-stream");
    let mut body = res.into_body().into_data_stream();
    use futures_util::StreamExt;
    hub.push("info", "lynx::test", &format!("{marker} two"));
    let mut seen = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !(seen.contains(&format!("{marker} one")) && seen.contains(&format!("{marker} two"))) {
        let chunk = tokio::time::timeout_at(deadline, body.next())
            .await
            .expect("stream stalled")
            .unwrap()
            .unwrap();
        seen.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert!(seen.contains("event: line"));
}

#[tokio::test]
async fn slow_or_panicking_handlers_are_contained() {
    let app = harden(
        Router::new()
            .route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    "late"
                }),
            )
            .route(
                "/boom",
                get(|| async {
                    if true {
                        panic!("admin handler bug");
                    }
                    "never"
                }),
            ),
        Duration::from_millis(100),
    );
    let call = |p: &str| {
        let app = app.clone();
        let req = Request::builder().uri(p).body(Body::empty()).unwrap();
        async move { app.oneshot(req).await.unwrap().status() }
    };
    let started = std::time::Instant::now();
    assert_eq!(call("/slow").await, StatusCode::REQUEST_TIMEOUT, "the timeout fires");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(
        call("/boom").await,
        StatusCode::INTERNAL_SERVER_ERROR,
        "a panic becomes a 500"
    );
    let big = Request::builder()
        .method("POST")
        .uri("/slow")
        .body(Body::from(vec![b'x'; 128 * 1024]))
        .unwrap();
    let _ = app.clone().oneshot(big).await.unwrap();
}

#[tokio::test]
async fn the_bot_keeps_running_when_the_admin_port_is_taken() {
    // Occupy a port, then start the admin panel on it: start() returns, the thread retries in the
    // background, and nothing here blocks or panics.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let app = app_state().await;
    let stop = app.shutdown.clone();
    let mut c = cfg(Some(USER), Some(PASSWORD));
    c.port = port;
    let handle = super::start(app, c).expect("admin thread started");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!handle.is_finished(), "still retrying, not crashed");
    stop.cancel();
    let joined = tokio::task::spawn_blocking(move || handle.join()).await.unwrap();
    assert!(joined.is_ok(), "the admin thread ends cleanly at shutdown");
}

#[tokio::test]
async fn built_ui_is_served_only_when_configured() {
    let dir = std::env::temp_dir().join(format!("lynx-admin-ui-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(dir.join("index.html"), "<!doctype html><title>Lynx admin</title>").unwrap();
    std::fs::write(dir.join("assets/app.js"), "console.log(1)").unwrap();
    let state = app_state().await;
    let app = router(
        AdminState::new(deps(state), &cfg(Some(USER), Some(PASSWORD))).unwrap(),
        Some(dir.clone()),
    );
    let get = |p: &str| {
        let app = app.clone();
        let req = Request::builder().uri(p).body(Body::empty()).unwrap();
        async move {
            let res = app.oneshot(req).await.unwrap();
            let status = res.status();
            let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        }
    };
    assert!(get("/").await.1.contains("Lynx admin"));
    assert!(
        get("/notices").await.1.contains("Lynx admin"),
        "client-side routes get the page"
    );
    assert_eq!(get("/assets/app.js").await.1, "console.log(1)");
    assert!(!get("/../Cargo.toml").await.1.contains("[package]"));
    let (s, body) = get("/api/missing").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(body.contains("not_found"), "unknown API paths stay JSON 404s");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn isolated_listener_serves_on_its_own_runtime() {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let app = app_state().await;
    let stop = app.shutdown.clone();
    let mut c = cfg(Some(USER), Some(PASSWORD));
    c.port = port;
    let handle = super::start(app, c).expect("admin thread started");
    let client = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{port}/api/session");
    let mut body = None;
    for _ in 0..50 {
        if let Ok(r) = client.get(&url).send().await {
            body = Some(r.json::<Value>().await.unwrap());
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(body, Some(json!({ "enabled": true, "authenticated": false })));
    // Sign in over a real socket: the peer address (loopback) is seen, the cookie comes back.
    let r = client
        .post(format!("http://127.0.0.1:{port}/api/login"))
        .header("x-lynx-admin", "1")
        .json(&json!({ "username": USER, "password": PASSWORD }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::OK);
    assert!(r.headers().get("set-cookie").is_some());
    stop.cancel();
    let joined = tokio::task::spawn_blocking(move || handle.join()).await.unwrap();
    assert!(joined.is_ok());
}

#[tokio::test]
async fn api_tokens_read_but_never_change() {
    let h = harness().await;
    let admin = h.login().await;
    let bearer = |t: &str| format!("Bearer {t}");

    // Made and listed by a signed-in admin; the token is shown once, its hash never.
    let r = h.send("POST", "/api/tokens", Some(&admin), Some(json!({ "name": "  claude  " })), &[]).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let token = r.body["token"].as_str().unwrap().to_owned();
    assert!(token.starts_with("lynx_") && token.len() == 69);
    assert_eq!(r.body["item"]["name"], "claude");
    let id = r.body["item"]["id"].as_i64().unwrap();
    let r = h.send("GET", "/api/tokens", Some(&admin), None, &[]).await;
    assert_eq!(r.body["tokens"].as_array().unwrap().len(), 1);
    assert!(!r.body.to_string().contains(&token[5..]), "the token is never listed");
    assert!(r.body["tokens"][0].get("tokenHash").is_none());
    for bad in [json!({ "name": "" }), json!({ "name": "x".repeat(51) })] {
        let r = h.send("POST", "/api/tokens", Some(&admin), Some(bad), &[]).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }

    // The token reads everything...
    let auth = bearer(&token);
    for path in ["/api/overview", "/api/activity", "/api/logs", "/api/notices", "/api/tweaks", "/api/auto-update", "/api/logs/files"] {
        let r = h.send("GET", path, None, None, &[("authorization", &auth)]).await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
    }
    // ...and changes nothing, not even other tokens.
    let r = h
        .send("POST", "/api/notices", None, Some(json!({ "kind": "info" })), &[("authorization", &auth)])
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = h.send("PUT", "/api/tweaks", None, Some(json!({})), &[("authorization", &auth)]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = h.send("POST", "/api/tokens", None, Some(json!({ "name": "x" })), &[("authorization", &auth)]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = h.send("GET", "/api/tokens", None, None, &[("authorization", &auth)]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "the list needs a session");

    // A wrong token is refused, and guessing is limited per address.
    let wrong = bearer(&format!("lynx_{}", "0".repeat(64)));
    let mut statuses = Vec::new();
    for _ in 0..(super::BAD_TOKEN_PER_IP + 2) {
        let r = h.send("GET", "/api/overview", None, None, &[("authorization", &wrong), ("x-real-ip", "203.0.113.9")]).await;
        statuses.push(r.status);
    }
    assert_eq!(statuses[0], StatusCode::UNAUTHORIZED);
    assert_eq!(*statuses.last().unwrap(), StatusCode::TOO_MANY_REQUESTS);
    // Others are not affected, the real token still works.
    let r = h.send("GET", "/api/overview", None, None, &[("authorization", &auth)]).await;
    assert_eq!(r.status, StatusCode::OK);

    // Revoked: refused at once.
    let r = h.send("DELETE", &format!("/api/tokens/{id}"), Some(&admin), None, &[]).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = h.send("GET", "/api/overview", None, None, &[("authorization", &auth)]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = h.send("DELETE", &format!("/api/tokens/{id}"), Some(&admin), None, &[]).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn saved_log_files_list_page_and_download() {
    use crate::logfile::{self, Kind};
    let h = harness().await;
    let admin = h.login().await;
    let dir = logfile::dir(&h.state.config.appdata_dir, Kind::System);
    std::fs::create_dir_all(&dir).unwrap();
    let lines: Vec<String> = (0..30)
        .map(|i| {
            let level = if i % 10 == 0 { "ERROR" } else { "DEBUG" };
            format!("2026-12-10T10:00:{i:02}Z {level:>5} lynx::t: event {i}")
        })
        .collect();
    std::fs::write(dir.join("lynx-2026-12-10.log"), lines.join("\n") + "\n").unwrap();
    std::fs::write(dir.join("lynx-2026-12-09.log"), "2026-12-09T10:00:00Z  INFO lynx::t: older\n").unwrap();
    std::fs::write(dir.join("notes.txt"), "not a log").unwrap();

    let r = h.send("GET", "/api/logs/files?kind=system", Some(&admin), None, &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let dates: Vec<&str> = r.body["files"].as_array().unwrap().iter().map(|f| f["date"].as_str().unwrap()).collect();
    assert_eq!(dates, ["2026-12-10", "2026-12-09"], "newest first, only logs");
    assert_eq!(r.body["maxBytes"], 1u64 << 30);
    assert_eq!(r.body["keepDays"], 14);
    let r = h.send("GET", "/api/logs/files?kind=panel", Some(&admin), None, &[]).await;
    assert_eq!(r.body["files"], json!([]));

    let r = h.send("GET", "/api/logs/file?date=2026-12-10&limit=5", Some(&admin), None, &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["lines"][0]["text"], "event 29");
    assert_eq!(r.body["lines"][0]["level"], "debug");
    let next = r.body["next"].as_u64().unwrap();
    let r = h
        .send("GET", &format!("/api/logs/file?date=2026-12-10&before={next}&limit=1"), Some(&admin), None, &[])
        .await;
    assert_eq!(r.body["lines"][0]["text"], "event 24");
    let r = h.send("GET", "/api/logs/file?date=2026-12-10&level=error", Some(&admin), None, &[]).await;
    assert_eq!(r.body["lines"].as_array().unwrap().len(), 3);
    let r = h.send("GET", "/api/logs/file?date=2026-12-10&q=EVENT%2012", Some(&admin), None, &[]).await;
    assert_eq!(r.body["lines"].as_array().unwrap().len(), 1);

    // Bad input never reaches the disk.
    for path in [
        "/api/logs/file?date=../../etc",
        "/api/logs/file?date=2026-12-10&kind=..%2F..",
        "/api/logs/file?date=2026-12-10&level=loud",
        "/api/logs/file/download?date=2026-1-1",
    ] {
        let r = h.send("GET", path, Some(&admin), None, &[]).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{path}");
    }
    let r = h.send("GET", "/api/logs/file?date=2026-11-01", Some(&admin), None, &[]).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    let r = h.send("GET", "/api/logs/file/download?date=2026-12-09", Some(&admin), None, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        r.headers[header::CONTENT_DISPOSITION],
        "attachment; filename=\"lynx-system-2026-12-09.log\""
    );
    let r = h.send("GET", "/api/logs/file/download?date=2026-12-09", None, None, &[]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn lifetime_stats_count_what_is_not_saved_yet() {
    let h = harness().await;
    let admin = h.login().await;
    crate::stats::command("play");
    crate::stats::count(crate::stats::Counter::TracksSkipped);
    crate::stats::guild_seen(424242);
    let r = h.send("GET", "/api/activity/lifetime", Some(&admin), None, &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body["totals"]["commands"].as_u64().unwrap() >= 1);
    assert!(r.body["totals"]["tracksSkipped"].as_u64().unwrap() >= 1);
    assert!(r.body["servers"].as_i64().unwrap() >= 1);
    assert_eq!(r.body["series"]["commands"].as_array().unwrap().len(), 90);
    assert!(r.body["commands"].as_array().unwrap().iter().any(|c| c["name"] == "play"));
    // Saved to the database, the totals stay.
    let lifetime = h.state.lifetime.clone().unwrap();
    lifetime.flush().await;
    let r = h.send("GET", "/api/activity/lifetime", Some(&admin), None, &[]).await;
    assert!(r.body["totals"]["tracksSkipped"].as_u64().unwrap() >= 1);
    let r = h.send("GET", "/api/activity/lifetime", None, None, &[]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn status_page_needs_a_signed_in_admin_and_never_returns_the_token() {
    let h = harness().await;
    let admin = h.login().await;
    let r = h.send("POST", "/api/tokens", Some(&admin), Some(json!({ "name": "reader" })), &[]).await;
    let token = r.body["token"].as_str().unwrap().to_owned();
    let auth = format!("Bearer {token}");

    // A read-only API token can neither read this section nor change it.
    let routes: [(&str, &str, Option<Value>); 7] = [
        ("GET", "/api/status-page", None),
        ("GET", "/api/status-page/pages", None),
        ("PUT", "/api/status-page/token", Some(json!({ "token": "abcdefghijkl" }))),
        ("DELETE", "/api/status-page/token", None),
        ("PUT", "/api/status-page/settings", Some(json!({ "emailAlerts": false }))),
        ("POST", "/api/status-page/sync", None),
        ("POST", "/api/status-page/remove", None),
    ];
    for (method, path, body) in routes.iter().cloned() {
        let r = h.send(method, path, None, body, &[("authorization", &auth)]).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{method} {path}");
        let r = h.send(method, path, None, None, &[]).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{method} {path} without anything");
    }

    // A signed-in admin sees the state; nothing is configured yet.
    let r = h.send("GET", "/api/status-page", Some(&admin), None, &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["token"], json!({ "set": false, "hint": null, "reenter": false }));
    assert_eq!(r.body["setUp"], false);
    assert_eq!(r.body["components"].as_array().unwrap().len(), 4, "web, core, main, one node");
    // Setup needs a token first.
    let r = h.send("POST", "/api/status-page/sync", Some(&admin), None, &[]).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(code(&r.body), "token_missing");
    // A token is checked against Better Stack first (unreachable here) and not stored when that fails.
    let secret = "bs-secret-token-wxyz";
    let r = h
        .send("PUT", "/api/status-page/token", Some(&admin), Some(json!({ "token": secret })), &[])
        .await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY);
    assert_eq!(code(&r.body), "betterstack");
    assert_eq!(r.body["error"]["message"], "Could not reach Better Stack");
    let r = h.send("PUT", "/api/status-page/token", Some(&admin), Some(json!({ "token": "a b" })), &[]).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // A token stored directly (as if checked) shows only its last 4 characters.
    let app = h.state.clone();
    let (ct, nonce) = crate::statuspage::secret::encrypt(
        &crate::statuspage::secret::key_path(&app.config.appdata_dir),
        &crate::statuspage::secret::Secret::new(secret),
    )
    .unwrap();
    let mut s = app.store.sp_settings().await.unwrap();
    s.token_cipher = Some(ct);
    s.token_nonce = Some(nonce);
    s.token_hint = Some("wxyz".into());
    app.store.sp_save_settings(&s).await.unwrap();
    let r = h.send("GET", "/api/status-page", Some(&admin), None, &[]).await;
    assert_eq!(r.body["token"], json!({ "set": true, "hint": "wxyz", "reenter": false }));
    assert!(!r.body.to_string().contains(secret));
    // Settings: a page id must look like one.
    let r = h
        .send("PUT", "/api/status-page/settings", Some(&admin), Some(json!({ "pageId": "../x" })), &[])
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = h
        .send(
            "PUT",
            "/api/status-page/settings",
            Some(&admin),
            Some(json!({ "pageId": "123", "pageName": "Acme", "emailAlerts": false })),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["page"], json!({ "id": "123", "name": "Acme" }));
    assert_eq!(r.body["emailAlerts"], false);
    // Removing the token.
    let r = h.send("DELETE", "/api/status-page/token", Some(&admin), None, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["token"]["set"], false);
    let _ = std::fs::remove_dir_all(&app.config.appdata_dir);
}
