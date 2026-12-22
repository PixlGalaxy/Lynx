//! Better Stack status page integration (admin panel > Status page).
//!
//! On the operator's Better Stack status page, a section "Lynx Discord Bot" shows Web Panel, Lynx
//! Core, Lynx Main and Lynx Nodes (every voice bot in one entry). Red (downtime) comes from Better
//! Stack monitors that check Lynx from outside (`/`, `/health/core`, `/health/bots/0`,
//! `/health/nodes`, red only when every voice bot is down); yellow (degraded) comes from
//! status reports Lynx posts itself when a component has been degraded for 2 minutes in a row (see
//! [`report`]), resolved after 2 minutes healthy. [`setup`] creates and syncs the monitors, section
//! and resources; every id is kept in the database. Nothing at all is sent to Better Stack until an
//! API token and a status page are set and Set up has run.
//!
//! The token is kept encrypted ([`secret`]); no endpoint ever returns it.

pub mod api;
pub mod report;
pub mod secret;
pub mod setup;
pub mod wscheck;

#[cfg(test)]
mod tests;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use serde::Serialize;
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::store::{now_secs, SpSettings, Store};
use api::{BsError, Client};
use secret::{Secret, SecretError};

/// Name of the section Lynx makes on the status page.
pub const SECTION_NAME: &str = "Lynx Discord Bot";

/// One entry of the section, in display order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    /// `web`, `core`, `bot0` (the main bot), `nodes` (the voice bots).
    pub key: String,
    /// Public name on the status page.
    pub name: String,
    /// Monitor name in Better Stack.
    pub monitor_name: String,
    /// What the monitor checks.
    pub url: String,
    pub position: i64,
}

/// Web Panel, Lynx Core, Lynx Main, and Lynx Nodes when there are voice bots (`bots` counts the
/// main bot too).
pub fn components(public_url: &str, bots: usize) -> Vec<Component> {
    let base = public_url.trim_end_matches('/');
    let mut out = vec![
        ("web".to_owned(), "Web Panel".to_owned(), format!("{base}/")),
        ("core".to_owned(), "Lynx Core".to_owned(), format!("{base}/health/core")),
        ("bot0".to_owned(), "Lynx Main".to_owned(), format!("{base}/health/bots/0")),
    ];
    if bots > 1 {
        out.push(("nodes".to_owned(), "Lynx Nodes".to_owned(), format!("{base}/health/nodes")));
    }
    out.into_iter()
        .enumerate()
        .map(|(pos, (key, name, url))| Component {
            monitor_name: if name.starts_with("Lynx") { name.clone() } else { format!("Lynx {name}") },
            key,
            name,
            url,
            position: pos as i64,
        })
        .collect()
}

/// Display name of a stored component key (`botN` for N > 0: one entry per voice bot, made by
/// older versions and removed on the next sync).
pub fn component_name(key: &str) -> String {
    match key {
        "web" => "Web Panel".into(),
        "core" => "Lynx Core".into(),
        "bot0" => "Lynx Main".into(),
        "nodes" => "Lynx Nodes".into(),
        k => match k.strip_prefix("bot").and_then(|n| n.parse::<usize>().ok()) {
            Some(n) => format!("Node {n}"),
            None => k.to_owned(),
        },
    }
}

/// The token as stored.
pub enum TokenState {
    None,
    Ok(Secret),
    /// A ciphertext exists but cannot be read (key file gone or replaced).
    Reenter,
}

/// Last setup / sync / remove run (admin panel follows it).
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub running: bool,
    /// `sync` or `remove`.
    pub kind: Option<&'static str>,
    /// Epoch ms.
    pub finished_at: Option<i64>,
    pub ok: Option<bool>,
    /// The API's message when it refused, or a short summary.
    pub message: Option<String>,
}

/// What the reporter saw last (admin panel's live table).
#[derive(Debug, Clone, Default)]
pub struct Live {
    /// Component key -> why it is degraded right now (empty: healthy).
    pub reasons: HashMap<String, Vec<String>>,
    /// Status page resource id -> its status on the page (`operational`, `degraded`, `downtime`...).
    pub remote: HashMap<String, String>,
    /// Epoch ms of the last evaluation / of the last remote read.
    pub evaluated_at: Option<i64>,
    pub remote_at: Option<i64>,
}

pub struct Inner {
    key_file: PathBuf,
    base: String,
    http: reqwest::Client,
    /// One setup / remove / report round at a time (they touch the same rows).
    op: tokio::sync::Mutex<()>,
    job: Mutex<Job>,
    live: Mutex<Live>,
}

/// Handle shared by the admin panel and the reporter task. Cheap to clone.
#[derive(Clone)]
pub struct StatusPage(Arc<Inner>);

impl StatusPage {
    pub fn new(appdata: &std::path::Path) -> Self {
        Self::with_base(appdata, api::DEFAULT_BASE)
    }

    /// Against another API address (tests).
    pub fn with_base(appdata: &std::path::Path, base: &str) -> Self {
        Self(Arc::new(Inner {
            key_file: secret::key_path(appdata),
            base: base.to_owned(),
            http: Client::http(),
            op: tokio::sync::Mutex::new(()),
            job: Mutex::new(Job::default()),
            live: Mutex::new(Live::default()),
        }))
    }

    pub fn token_state(&self, s: &SpSettings) -> TokenState {
        match (&s.token_cipher, &s.token_nonce) {
            (Some(ct), Some(nonce)) => match secret::decrypt(&self.0.key_file, ct, nonce) {
                Ok(t) => TokenState::Ok(t),
                Err(SecretError::KeyMissing | SecretError::Unreadable) => TokenState::Reenter,
                Err(e) => {
                    warn!(error = %e, "status page: could not read the token key file");
                    TokenState::Reenter
                }
            },
            _ => TokenState::None,
        }
    }

    pub fn client_for(&self, token: Secret) -> Client {
        Client::new(self.0.http.clone(), &self.0.base, token)
    }

    /// A client when a readable token is stored.
    pub fn client(&self, s: &SpSettings) -> Option<Client> {
        match self.token_state(s) {
            TokenState::Ok(t) => Some(self.client_for(t)),
            _ => None,
        }
    }

    pub fn job(&self) -> Job {
        self.0.job.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn live(&self) -> Live {
        self.0.live.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn set_live(&self, f: impl FnOnce(&mut Live)) {
        f(&mut self.0.live.lock().unwrap_or_else(|p| p.into_inner()));
    }

    pub async fn lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.0.op.lock().await
    }

    /// Check the token against the API, then store it encrypted. Returns the pages it can see.
    pub async fn set_token(&self, store: &Store, token: Secret) -> Result<Vec<api::PageInfo>, SetTokenError> {
        let pages = self.client_for(token.clone()).status_pages().await.map_err(SetTokenError::Api)?;
        let (ct, nonce) = secret::encrypt(&self.0.key_file, &token).map_err(|e| SetTokenError::Store(e.to_string()))?;
        let _g = self.lock().await;
        let mut s = store.sp_settings().await.map_err(|e| SetTokenError::Store(e.to_string()))?;
        s.token_cipher = Some(ct);
        s.token_nonce = Some(nonce);
        s.token_hint = Some(token.hint());
        store.sp_save_settings(&s).await.map_err(|e| SetTokenError::Store(e.to_string()))?;
        info!("status page: Better Stack API token saved");
        Ok(pages)
    }

    pub async fn clear_token(&self, store: &Store) -> anyhow::Result<()> {
        let _g = self.lock().await;
        let mut s = store.sp_settings().await?;
        s.token_cipher = None;
        s.token_nonce = None;
        s.token_hint = None;
        store.sp_save_settings(&s).await?;
        info!("status page: Better Stack API token removed");
        Ok(())
    }

    /// Start a setup/sync or remove run in the background on the current runtime (one at a time).
    /// False when one is already running.
    pub fn start_job<F>(&self, kind: &'static str, run: F) -> bool
    where
        F: std::future::Future<Output = Result<String, String>> + Send + 'static,
    {
        {
            let mut job = self.0.job.lock().unwrap_or_else(|p| p.into_inner());
            if job.running {
                return false;
            }
            *job = Job {
                running: true,
                kind: Some(kind),
                ..Default::default()
            };
        }
        let me = self.clone();
        tokio::spawn(async move {
            let res = run.await;
            let mut job = me.0.job.lock().unwrap_or_else(|p| p.into_inner());
            job.running = false;
            job.finished_at = Some(now_secs() * 1000);
            match res {
                Ok(m) => {
                    job.ok = Some(true);
                    job.message = Some(m);
                }
                Err(m) => {
                    job.ok = Some(false);
                    job.message = Some(m);
                }
            }
        });
        true
    }

    /// The admin panel's view: never the token, only whether one is set and its last 4 characters.
    pub async fn admin_json(&self, store: &Store, public_url: &str, bots: usize) -> anyhow::Result<Value> {
        let s = store.sp_settings().await?;
        let items = store.sp_items().await?;
        let reports = store.sp_reports().await?;
        let token = match self.token_state(&s) {
            TokenState::None => json!({ "set": false, "hint": null, "reenter": false }),
            TokenState::Ok(_) => json!({ "set": true, "hint": s.token_hint, "reenter": false }),
            TokenState::Reenter => json!({ "set": true, "hint": s.token_hint, "reenter": true }),
        };
        let live = self.live();
        let wanted = components(public_url, bots);
        let mut rows: Vec<Value> = wanted
            .iter()
            .map(|c| {
                let item = items.iter().find(|i| i.key == c.key);
                let remote = item
                    .and_then(|i| i.resource_id.as_ref())
                    .and_then(|r| live.remote.get(r))
                    .cloned();
                json!({
                    "key": c.key,
                    "name": c.name,
                    "url": c.url,
                    "linked": item.is_some_and(|i| i.monitor_id.is_some() && i.resource_id.is_some()),
                    "pending": item.is_none_or(|i| i.url != c.url),
                    "remote": remote,
                    "reasons": live
                        .reasons
                        .get(&c.key)
                        .map(|r| r.iter().map(|t| report::why::code(t)).collect::<Vec<_>>())
                        .unwrap_or_default(),
                    "reportOpen": reports.iter().any(|r| r.key == c.key),
                })
            })
            .collect();
        // Items Lynx made that are no longer wanted (no voice bots any more, or one entry per voice
        // bot from an older version): removed on the next sync.
        for i in items.iter().filter(|i| !wanted.iter().any(|c| c.key == i.key)) {
            rows.push(json!({
                "key": i.key,
                "name": component_name(&i.key),
                "url": i.url,
                "linked": true,
                "pending": true,
                "stale": true,
                "remote": i.resource_id.as_ref().and_then(|r| live.remote.get(r)).cloned(),
                "reasons": [],
                "reportOpen": reports.iter().any(|r| r.key == i.key),
            }));
        }
        let set_up = s.section_id.is_some() && !items.is_empty();
        Ok(json!({
            "token": token,
            "page": s.page_id.as_ref().map(|id| json!({ "id": id, "name": s.page_name })),
            "emailAlerts": s.email_alerts,
            "setUp": set_up,
            "syncedAt": s.synced_at.map(|t| t * 1000),
            "urlChanged": set_up && s.synced_url.as_deref() != Some(public_url),
            "pageChanged": set_up && s.synced_page_id.is_some() && s.synced_page_id != s.page_id,
            "publicUrl": public_url,
            "components": rows,
            "job": self.job(),
            "evaluatedAt": live.evaluated_at,
            "remoteAt": live.remote_at,
            "serverNow": now_secs() * 1000,
        }))
    }
}

#[derive(Debug)]
pub enum SetTokenError {
    /// The API refused the token or could not be reached.
    Api(BsError),
    Store(String),
}
