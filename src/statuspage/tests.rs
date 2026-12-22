//! Status page integration tests against a mock Better Stack API (axum on a local port).

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use serde_json::{json, Value};
use tokio::time::Instant;

use super::{
    components,
    report::{why, Reporter},
    secret::Secret,
    setup, StatusPage, TokenState,
};
use crate::store::{SpReport, Store};

const GOOD: &str = "good-token-1234";
const PAGE: &str = "100";
const PUBLIC: &str = "https://lynx.example.com";

#[derive(Default)]
struct Mock {
    next: u64,
    monitors: BTreeMap<String, Value>,
    sections: BTreeMap<String, Value>,
    resources: BTreeMap<String, Value>,
    reports: BTreeMap<String, Value>,
    /// (report id, body) of every status update.
    updates: Vec<(String, Value)>,
    /// Every call: "METHOD /path".
    calls: Vec<String>,
    /// Refuse monitor creation once this many monitors exist (plan limit).
    monitor_limit: Option<usize>,
}

type Shared = Arc<Mutex<Mock>>;

fn err(code: StatusCode, body: Value) -> Response {
    (code, Json(body)).into_response()
}

fn created(kind: &str, id: &str, attributes: Value) -> Response {
    (
        StatusCode::CREATED,
        Json(json!({ "data": { "id": id, "type": kind, "attributes": attributes } })),
    )
        .into_response()
}

async fn handle(State(m): State<Shared>, method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
    let mut m = m.lock().unwrap();
    m.calls.push(format!("{method} {}", uri.path()));
    if auth != format!("Bearer {GOOD}") {
        return err(StatusCode::UNAUTHORIZED, json!({ "errors": "Invalid Team API token." }));
    }
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let parts: Vec<&str> = uri.path().trim_start_matches('/').split('/').collect();
    // Zero-padded so the maps keep creation order.
    let new_id = |m: &mut Mock| {
        m.next += 1;
        format!("{:04}", m.next)
    };
    let not_found = || err(StatusCode::NOT_FOUND, json!({ "errors": "Resource not found" }));
    match (method.as_str(), parts.as_slice()) {
        ("GET", ["api", "v8", "status-pages"]) => Json(json!({
            "data": [{ "id": PAGE, "type": "status_page", "attributes": { "company_name": "Acme", "subdomain": "acme", "public_url": "https://status.acme.test" } }],
            "pagination": { "next": null }
        }))
        .into_response(),
        ("POST", ["api", "v6", "monitors"]) => {
            if m.monitor_limit.is_some_and(|l| m.monitors.len() >= l) {
                return err(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({ "errors": "Monitor limit reached for your plan", "unauthorized_attributes": {} }),
                );
            }
            let id = new_id(&mut m);
            m.monitors.insert(id.clone(), body.clone());
            created("monitor", &id, body)
        }
        ("PATCH", ["api", "v6", "monitors", id]) => match m.monitors.get_mut(*id) {
            Some(v) => {
                *v = body.clone();
                Json(json!({ "data": { "id": id, "attributes": body } })).into_response()
            }
            None => not_found(),
        },
        ("DELETE", ["api", "v6", "monitors", id]) => match m.monitors.remove(*id) {
            Some(_) => StatusCode::NO_CONTENT.into_response(),
            None => not_found(),
        },
        ("POST", ["api", "v3", "status-pages", page, "sections"]) => {
            let id = new_id(&mut m);
            let mut v = body.clone();
            v["status_page_id"] = json!(page);
            m.sections.insert(id.clone(), v.clone());
            created("status_page_section", &id, v)
        }
        ("GET", ["api", "v3", "status-pages", _, "sections", id]) => match m.sections.get(*id) {
            Some(v) => Json(json!({ "data": { "id": id, "attributes": v } })).into_response(),
            None => not_found(),
        },
        ("DELETE", ["api", "v3", "status-pages", _, "sections", id]) => match m.sections.remove(*id) {
            Some(_) => StatusCode::NO_CONTENT.into_response(),
            None => not_found(),
        },
        ("POST", ["api", "v6", "status-pages", _, "resources"]) => {
            let id = new_id(&mut m);
            let mut v = body.clone();
            v["status"] = json!("operational");
            m.resources.insert(id.clone(), v.clone());
            created("status_page_resource", &id, v)
        }
        ("GET", ["api", "v6", "status-pages", _, "resources"]) => {
            let data: Vec<Value> = m
                .resources
                .iter()
                .map(|(id, v)| json!({ "id": id, "attributes": v }))
                .collect();
            Json(json!({ "data": data, "pagination": { "next": null } })).into_response()
        }
        ("PATCH", ["api", "v6", "status-pages", _, "resources", id]) => match m.resources.get_mut(*id) {
            Some(v) => {
                let status = v["status"].clone();
                *v = body.clone();
                v["status"] = status;
                Json(json!({ "data": { "id": id, "attributes": v } })).into_response()
            }
            None => not_found(),
        },
        ("DELETE", ["api", "v6", "status-pages", _, "resources", id]) => match m.resources.remove(*id) {
            Some(_) => StatusCode::NO_CONTENT.into_response(),
            None => not_found(),
        },
        ("POST", ["api", "v4", "status-pages", _, "status-reports"]) => {
            let id = new_id(&mut m);
            let mut v = body.clone();
            v["aggregate_state"] = json!("degraded");
            m.reports.insert(id.clone(), v.clone());
            created("status_report", &id, v)
        }
        ("GET", ["api", "v4", "status-pages", _, "status-reports", id]) => match m.reports.get(*id) {
            Some(v) => Json(json!({ "data": { "id": id, "attributes": v } })).into_response(),
            None => not_found(),
        },
        ("POST", ["api", "v4", "status-pages", _, "status-reports", id, "status-updates"]) => {
            let id = id.to_string();
            let Some(r) = m.reports.get_mut(&id) else { return not_found() };
            if body["affected_resources"]
                .as_array()
                .is_some_and(|a| a.iter().all(|x| x["status"] == "resolved"))
            {
                r["aggregate_state"] = json!("resolved");
            }
            m.updates.push((id.clone(), body.clone()));
            created("status_update", "9999", body)
        }
        _ => not_found(),
    }
}

struct T {
    mock: Shared,
    sp: StatusPage,
    store: Store,
    dir: std::path::PathBuf,
}

async fn setup_env() -> T {
    let mock: Shared = Arc::default();
    let app = Router::new().fallback(handle).with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = std::env::temp_dir().join(format!("lynx-sp-test-{}", uuid::Uuid::new_v4()));
    let sp = StatusPage::with_base(&dir, &format!("http://{addr}"));
    let store = Store::open_in_memory().await.unwrap();
    T { mock, sp, store, dir }
}

impl T {
    async fn configure(&self) {
        let pages = self.sp.set_token(&self.store, Secret::new(GOOD)).await.unwrap();
        assert_eq!(pages[0].id, PAGE);
        assert_eq!(pages[0].name, "Acme");
        let mut s = self.store.sp_settings().await.unwrap();
        s.page_id = Some(PAGE.into());
        s.page_name = Some("Acme".into());
        self.store.sp_save_settings(&s).await.unwrap();
    }

    fn client(&self) -> super::api::Client {
        self.sp.client_for(Secret::new(GOOD))
    }

    async fn sync(&self, bots: usize, public: &str) -> Result<String, String> {
        setup::sync(&self.client(), &self.store, &components(public, bots), public).await
    }

    fn m(&self) -> std::sync::MutexGuard<'_, Mock> {
        self.mock.lock().unwrap()
    }

    fn creates(&self) -> usize {
        self.m().calls.iter().filter(|c| c.starts_with("POST")).count()
    }

    /// Public names of the resources, in position order.
    fn resource_names(&self) -> Vec<String> {
        let m = self.m();
        let mut r: Vec<&Value> = m.resources.values().collect();
        r.sort_by_key(|v| v["position"].as_i64());
        r.iter().map(|v| v["public_name"].as_str().unwrap().to_owned()).collect()
    }
}

impl Drop for T {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn setup_creates_everything_in_order_and_is_idempotent() {
    let t = setup_env().await;
    t.configure().await;
    let msg = t.sync(3, PUBLIC).await.unwrap();
    assert!(msg.contains("4 monitors created"), "{msg}");
    {
        let m = t.m();
        assert_eq!(m.sections.len(), 1);
        assert_eq!(m.sections.values().next().unwrap()["name"], "Lynx Discord Bot");
        let urls: Vec<&str> = m.monitors.values().map(|v| v["url"].as_str().unwrap()).collect();
        assert_eq!(
            urls,
            [
                "https://lynx.example.com/",
                "https://lynx.example.com/health/core",
                "https://lynx.example.com/health/bots/0",
                "https://lynx.example.com/health/nodes",
            ]
        );
        for v in m.monitors.values() {
            assert_eq!(v["monitor_type"], "status");
            assert_eq!(v["check_frequency"], 180);
            assert_eq!(v["email"], true);
        }
        let section = m.sections.keys().next().unwrap().clone();
        for v in m.resources.values() {
            assert_eq!(v["resource_type"], "Monitor");
            assert_eq!(v["status_page_section_id"], json!(section));
            assert!(m.monitors.contains_key(v["resource_id"].as_str().unwrap()));
        }
        // Monitors before their resources, the section first.
        let posts: Vec<&String> = m.calls.iter().filter(|c| c.starts_with("POST")).collect();
        assert!(posts[0].ends_with("/sections"));
        assert!(posts[1].ends_with("/monitors") && posts[2].ends_with("/resources"));
    }
    assert_eq!(t.resource_names(), ["Web Panel", "Lynx Core", "Lynx Main", "Lynx Nodes"]);
    let items = t.store.sp_items().await.unwrap();
    assert_eq!(items.len(), 4);
    assert!(items.iter().all(|i| i.monitor_id.is_some() && i.resource_id.is_some()));
    let s = t.store.sp_settings().await.unwrap();
    assert_eq!(s.synced_page_id.as_deref(), Some(PAGE));
    assert_eq!(s.synced_url.as_deref(), Some(PUBLIC));

    // Again: nothing new, same ids.
    let before = t.creates();
    let msg = t.sync(3, PUBLIC).await.unwrap();
    assert!(msg.contains("0 monitors created, 4 updated"), "{msg}");
    assert_eq!(t.creates(), before, "a re-run creates nothing");
    assert_eq!(t.store.sp_items().await.unwrap(), items);

    // A monitor deleted by hand in Better Stack is made again; e-mail alerts follow the setting.
    let gone = items[1].monitor_id.clone().unwrap();
    t.m().monitors.remove(&gone);
    let mut s = t.store.sp_settings().await.unwrap();
    s.email_alerts = false;
    t.store.sp_save_settings(&s).await.unwrap();
    t.sync(3, PUBLIC).await.unwrap();
    assert_eq!(t.m().monitors.len(), 4);
    assert!(t.m().monitors.values().all(|v| v["email"] == false));
    let core = t.store.sp_items().await.unwrap().into_iter().find(|i| i.key == "core").unwrap();
    assert_ne!(core.monitor_id.as_deref(), Some(gone.as_str()));
}

#[tokio::test]
async fn nodes_follow_the_bot_count_and_urls_follow_public_url() {
    let t = setup_env().await;
    t.configure().await;
    t.sync(3, PUBLIC).await.unwrap();
    // More voice bots: still one Lynx Nodes entry, nothing created.
    let msg = t.sync(5, PUBLIC).await.unwrap();
    assert!(msg.contains("0 monitors created"), "{msg}");
    assert_eq!(t.resource_names(), ["Web Panel", "Lynx Core", "Lynx Main", "Lynx Nodes"]);
    // No voice bots left: Lynx Nodes goes away (resource and monitor).
    let msg = t.sync(1, PUBLIC).await.unwrap();
    assert!(msg.contains("1 removed"), "{msg}");
    assert_eq!(t.resource_names(), ["Web Panel", "Lynx Core", "Lynx Main"]);
    assert_eq!(t.m().monitors.len(), 3);
    assert_eq!(t.store.sp_items().await.unwrap().len(), 3);
    // Voice bots again: back at the end.
    t.sync(2, PUBLIC).await.unwrap();
    assert_eq!(t.resource_names(), ["Web Panel", "Lynx Core", "Lynx Main", "Lynx Nodes"]);
    assert_eq!(t.m().monitors.len(), 4);
    // A new PUBLIC_URL: every monitor is updated in place.
    let ids: Vec<String> = t.m().monitors.keys().cloned().collect();
    t.sync(2, "https://new.example.org").await.unwrap();
    let m = t.m();
    assert_eq!(m.monitors.keys().cloned().collect::<Vec<_>>(), ids);
    assert!(m.monitors.values().all(|v| v["url"].as_str().unwrap().starts_with("https://new.example.org/")));
}

#[tokio::test]
async fn per_node_entries_of_older_versions_are_replaced_by_lynx_nodes() {
    let t = setup_env().await;
    t.configure().await;
    t.sync(1, PUBLIC).await.unwrap();
    // What an older version made: one monitor and entry per voice bot ("Node 1", "Node 2").
    let client = t.client();
    let s = t.store.sp_settings().await.unwrap();
    let section = s.section_id.clone().unwrap();
    let mut items = t.store.sp_items().await.unwrap();
    for i in 1..=2usize {
        let spec = super::api::MonitorSpec {
            url: format!("{PUBLIC}/health/bots/{i}"),
            name: format!("Lynx Node {i}"),
            email: true,
        };
        let monitor = client.create_monitor(&spec).await.unwrap();
        let resource = client
            .create_resource(PAGE, &section, &monitor, &format!("Node {i}"), 2 + i as i64)
            .await
            .unwrap();
        items.push(crate::store::SpItem {
            key: format!("bot{i}"),
            position: 2 + i as i64,
            monitor_id: Some(monitor),
            resource_id: Some(resource),
            url: spec.url,
        });
    }
    t.store.sp_replace_items(&items).await.unwrap();
    // The admin view marks them as going away.
    let v = t.sp.admin_json(&t.store, PUBLIC, 3).await.unwrap();
    let stale: Vec<&str> = v["components"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["stale"] == true)
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(stale, ["Node 1", "Node 2"]);
    // Sync: Lynx Nodes made, the old two removed.
    let msg = t.sync(3, PUBLIC).await.unwrap();
    assert!(msg.contains("1 monitors created") && msg.contains("2 removed"), "{msg}");
    assert_eq!(t.resource_names(), ["Web Panel", "Lynx Core", "Lynx Main", "Lynx Nodes"]);
    assert_eq!(t.m().monitors.len(), 4);
    let keys: Vec<String> = t.store.sp_items().await.unwrap().into_iter().map(|i| i.key).collect();
    assert_eq!(keys, ["web", "core", "bot0", "nodes"]);
}

#[tokio::test]
async fn a_refused_create_rolls_this_run_back() {
    let t = setup_env().await;
    t.configure().await;
    // The plan allows 3 monitors: the 4th (Lynx Nodes) is refused.
    t.m().monitor_limit = Some(3);
    let e = t.sync(3, PUBLIC).await.unwrap_err();
    assert!(e.contains("Monitor limit reached for your plan"), "{e}");
    {
        let m = t.m();
        assert!(m.monitors.is_empty(), "monitors undone");
        assert!(m.resources.is_empty(), "resources undone");
        assert!(m.sections.is_empty(), "section undone");
    }
    assert!(t.store.sp_items().await.unwrap().is_empty());
    assert!(t.store.sp_settings().await.unwrap().section_id.is_none());

    // With room for 3, setup without voice bots works; adding them is refused and only that run
    // is undone.
    t.sync(1, PUBLIC).await.unwrap();
    let items = t.store.sp_items().await.unwrap();
    let e = t.sync(3, PUBLIC).await.unwrap_err();
    assert!(e.contains("Monitor limit"), "{e}");
    assert_eq!(t.m().monitors.len(), 3);
    assert_eq!(t.resource_names(), ["Web Panel", "Lynx Core", "Lynx Main"]);
    assert_eq!(t.store.sp_items().await.unwrap(), items, "stored state untouched");
}

#[tokio::test]
async fn reports_open_and_resolve_after_two_minutes() {
    let t = setup_env().await;
    t.configure().await;
    t.sync(2, PUBLIC).await.unwrap();
    let core_resource = t
        .store
        .sp_items()
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.key == "core")
        .unwrap()
        .resource_id
        .unwrap();
    let t0 = Instant::now();
    let at = |s: u64| t0 + Duration::from_secs(s);
    let bad: HashMap<String, Vec<String>> = [("core".to_owned(), vec![why::YTDLP.to_owned()])].into();
    let good: HashMap<String, Vec<String>> = HashMap::new();

    let mut r = Reporter::new(t.sp.clone());
    r.tick(&t.store, &bad, at(0)).await;
    r.tick(&t.store, &bad, at(60)).await;
    assert!(t.m().reports.is_empty(), "not before 2 minutes");
    r.tick(&t.store, &bad, at(120)).await;
    {
        let m = t.m();
        assert_eq!(m.reports.len(), 1);
        let rep = m.reports.values().next().unwrap();
        assert_eq!(rep["title"], "Lynx Core is degraded");
        assert_eq!(rep["report_type"], "manual");
        assert_eq!(rep["message"], why::YTDLP);
        assert_eq!(
            rep["affected_resources"],
            json!([{ "status_page_resource_id": core_resource, "status": "degraded" }])
        );
    }
    assert_eq!(t.store.sp_reports().await.unwrap().len(), 1);
    r.tick(&t.store, &bad, at(180)).await;
    // A restart: the stored report is reused, never a second one.
    let mut r = Reporter::new(t.sp.clone());
    r.tick(&t.store, &bad, at(240)).await;
    r.tick(&t.store, &bad, at(400)).await;
    assert_eq!(t.m().reports.len(), 1);
    // Healthy again: resolved 2 minutes later.
    r.tick(&t.store, &good, at(460)).await;
    r.tick(&t.store, &good, at(520)).await;
    assert!(t.m().updates.is_empty());
    r.tick(&t.store, &good, at(580)).await;
    {
        let m = t.m();
        assert_eq!(m.updates.len(), 1);
        assert_eq!(m.updates[0].1["affected_resources"][0]["status"], "resolved");
        assert_eq!(m.updates[0].1["message"], "Lynx Core is working normally again.");
    }
    assert!(t.store.sp_reports().await.unwrap().is_empty());
    // The live table saw the remote statuses.
    assert_eq!(t.sp.live().remote.get(&core_resource).map(String::as_str), Some("operational"));
}

#[tokio::test]
async fn stale_reports_are_reconciled_on_start() {
    let t = setup_env().await;
    t.configure().await;
    t.sync(1, PUBLIC).await.unwrap();
    let client = t.client();
    // A report of a component that no longer exists, and one closed by hand in Better Stack.
    let gone = client.create_report(PAGE, "x", "y", &[]).await.unwrap();
    let closed = client.create_report(PAGE, "x", "y", &[]).await.unwrap();
    t.m().reports.get_mut(&closed).unwrap()["aggregate_state"] = json!("resolved");
    for (key, id) in [("bot5", &gone), ("core", &closed)] {
        t.store
            .sp_put_report(&SpReport {
                key: key.into(),
                page_id: PAGE.into(),
                report_id: id.clone(),
                opened_at: 1,
            })
            .await
            .unwrap();
    }
    let mut r = Reporter::new(t.sp.clone());
    r.tick(&t.store, &HashMap::new(), Instant::now()).await;
    assert!(t.store.sp_reports().await.unwrap().is_empty());
    let m = t.m();
    assert_eq!(m.updates.len(), 1, "only the open stale one needed resolving");
    assert_eq!(m.updates[0].0, gone);
    assert_eq!(m.reports[&gone]["aggregate_state"], "resolved");
}

#[tokio::test]
async fn remove_deletes_everything_lynx_made() {
    let t = setup_env().await;
    t.configure().await;
    t.sync(2, PUBLIC).await.unwrap();
    // An open report is resolved first.
    let mut r = Reporter::new(t.sp.clone());
    let bad: HashMap<String, Vec<String>> = [("nodes".to_owned(), vec![why::for_nodes(&["Node 1".to_owned()], why::SLOW_GATEWAY)])].into();
    let t0 = Instant::now();
    r.tick(&t.store, &bad, t0).await;
    r.tick(&t.store, &bad, t0 + Duration::from_secs(120)).await;
    assert_eq!(t.m().reports.len(), 1);
    setup::remove(&t.client(), &t.store).await.unwrap();
    {
        let m = t.m();
        assert!(m.monitors.is_empty() && m.resources.is_empty() && m.sections.is_empty());
        assert!(m.reports.values().all(|r| r["aggregate_state"] == "resolved"));
    }
    assert!(t.store.sp_items().await.unwrap().is_empty());
    assert!(t.store.sp_reports().await.unwrap().is_empty());
    let s = t.store.sp_settings().await.unwrap();
    assert!(s.section_id.is_none() && s.synced_page_id.is_none());
    assert!(s.token_cipher.is_some(), "the token stays");
    // Removing again is harmless, and setting up again works.
    setup::remove(&t.client(), &t.store).await.unwrap();
    t.sync(2, PUBLIC).await.unwrap();
    assert_eq!(t.m().monitors.len(), 4);
}

#[tokio::test]
async fn nothing_is_sent_unless_configured_and_bad_tokens_are_refused() {
    let t = setup_env().await;
    let bad: HashMap<String, Vec<String>> = [("core".to_owned(), vec![why::DB_SLOW.to_owned()])].into();
    let mut r = Reporter::new(t.sp.clone());
    let t0 = Instant::now();
    for s in [0, 60, 120, 180] {
        r.tick(&t.store, &bad, t0 + Duration::from_secs(s)).await;
    }
    assert!(t.m().calls.is_empty(), "no token: no request at all");

    // A wrong token is refused with the API's message and not stored.
    let e = match t.sp.set_token(&t.store, Secret::new("wrong-token-xyz")).await {
        Err(super::SetTokenError::Api(e)) => e,
        other => panic!("{:?}", other.map(|_| ())),
    };
    assert_eq!(e.status, Some(401));
    assert_eq!(e.message, "Invalid Team API token.");
    assert!(t.store.sp_settings().await.unwrap().token_cipher.is_none());

    // A token but no setup yet: still nothing.
    t.configure().await;
    let calls = t.m().calls.len();
    r.tick(&t.store, &bad, t0 + Duration::from_secs(240)).await;
    assert_eq!(t.m().calls.len(), calls);
}

#[tokio::test]
async fn a_lost_key_file_asks_for_the_token_again() {
    let t = setup_env().await;
    t.configure().await;
    t.sync(1, PUBLIC).await.unwrap();
    let s = t.store.sp_settings().await.unwrap();
    assert!(matches!(t.sp.token_state(&s), TokenState::Ok(ref tok) if tok.expose() == GOOD));
    let v = t.sp.admin_json(&t.store, PUBLIC, 1).await.unwrap();
    assert_eq!(v["token"], json!({ "set": true, "hint": "1234", "reenter": false }));
    assert!(!v.to_string().contains(GOOD), "the token is never in the admin view");
    assert_eq!(v["setUp"], true);
    assert_eq!(v["components"].as_array().unwrap().len(), 3);

    std::fs::remove_file(super::secret::key_path(&t.dir)).unwrap();
    assert!(matches!(t.sp.token_state(&s), TokenState::Reenter));
    let v = t.sp.admin_json(&t.store, PUBLIC, 1).await.unwrap();
    assert_eq!(v["token"]["reenter"], true);
    // Without a readable token nothing is sent.
    let calls = t.m().calls.len();
    let bad: HashMap<String, Vec<String>> = [("core".to_owned(), vec![why::DB_SLOW.to_owned()])].into();
    let mut r = Reporter::new(t.sp.clone());
    r.tick(&t.store, &bad, Instant::now()).await;
    assert_eq!(t.m().calls.len(), calls);
    // Entering it again works (a new key file is made).
    t.sp.set_token(&t.store, Secret::new(GOOD)).await.unwrap();
    let s = t.store.sp_settings().await.unwrap();
    assert!(matches!(t.sp.token_state(&s), TokenState::Ok(_)));
}

#[test]
fn component_list() {
    let c = components("https://x.test/", 3);
    let names: Vec<&str> = c.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Web Panel", "Lynx Core", "Lynx Main", "Lynx Nodes"]);
    let monitors: Vec<&str> = c.iter().map(|c| c.monitor_name.as_str()).collect();
    assert_eq!(monitors, ["Lynx Web Panel", "Lynx Core", "Lynx Main", "Lynx Nodes"]);
    assert_eq!(c[0].url, "https://x.test/");
    assert_eq!(c[2].url, "https://x.test/health/bots/0");
    assert_eq!(c[3].url, "https://x.test/health/nodes");
    assert_eq!(c.iter().map(|c| c.position).collect::<Vec<_>>(), [0, 1, 2, 3]);
    // Only the main bot: no Lynx Nodes.
    let keys: Vec<String> = components("https://x.test", 1).into_iter().map(|c| c.key).collect();
    assert_eq!(keys, ["web", "core", "bot0"]);
}
