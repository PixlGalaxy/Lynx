//! "Degraded" status reports. Every [`EVERY`] Lynx looks at each component (the same checks and
//! thresholds as `/health`); a component that has been degraded for [`DEBOUNCE`] in a row gets one
//! manual status report marking its resource degraded, resolved once it has been healthy for
//! [`DEBOUNCE`] (no flapping). Open report ids are kept in the database: a restart neither posts a
//! second report nor forgets one, and stale ones (component gone, report closed in Better Stack)
//! are cleaned up on the first round. Red is never posted from here: the monitors show downtime.
//!
//! Titles and messages are fixed English texts: never ids, server or channel names, or user data.
//! Without internet nothing can be posted, which is fine (the monitors show red).

use std::{collections::HashMap, time::Duration};

use tokio::{task::JoinHandle, time::Instant};
use tracing::{debug, info, warn};

use super::{api::Client, component_name, wscheck, StatusPage};
use crate::{
    api::health,
    store::{now_secs, SpItem, SpReport, Store},
    AppState,
};

pub const EVERY: Duration = Duration::from_secs(60);
/// Degraded this long before a report opens, healthy this long before it is resolved.
pub const DEBOUNCE: Duration = Duration::from_secs(120);
/// Database latency above this is degraded.
const DB_SLOW: Duration = Duration::from_secs(1);
/// Repeated reconnects: this many lost gateway sessions within the window.
const RECONNECTS_MAX: usize = 3;
const RECONNECT_WINDOW: Duration = Duration::from_secs(10 * 60);
/// WebSocket self-check: every 5 minutes, every minute while it fails.
const WEB_EVERY_OK: Duration = Duration::from_secs(5 * 60);
const WEB_EVERY_FAILING: Duration = Duration::from_secs(60);

/// Why a component is degraded (the report's message is these, joined).
pub mod why {
    pub const YTDLP: &str = "The audio extractor (yt-dlp) is missing or not working, so new songs may fail to play.";
    pub const DB_SLOW: &str = "The database is answering slowly, so the bot and the panel may respond slowly.";
    pub const OLLAMA: &str = "The AI service is not answering, so radio suggestions are unavailable.";
    pub const SLOW_GATEWAY: &str = "The connection to Discord is slow, so commands and playback may lag.";
    pub const SHARD_DOWN: &str = "Part of the bot has lost its connection to Discord, so some servers may not get answers.";
    pub const RECONNECTS: &str = "The bot keeps reconnecting to Discord, so commands and playback may be interrupted.";
    pub const LIVE_UPDATES: &str = "Live updates in the panel may not work.";

    /// Short code of a reason (the admin panel translates it).
    pub fn code(text: &str) -> &'static str {
        match text {
            YTDLP => "ytdlp",
            DB_SLOW => "dbSlow",
            OLLAMA => "ollama",
            SLOW_GATEWAY => "slowGateway",
            SHARD_DOWN => "shardDown",
            RECONNECTS => "reconnects",
            LIVE_UPDATES => "liveUpdates",
            _ => "other",
        }
    }
}

pub fn report_title(key: &str) -> String {
    format!("{} is degraded", component_name(key))
}

pub fn resolved_message(key: &str) -> String {
    format!("{} is working normally again.", component_name(key))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Open,
    Resolve,
}

/// Per-component debounce.
#[derive(Debug, Clone, Default)]
pub struct Track {
    bad_since: Option<Instant>,
    good_since: Option<Instant>,
}

impl Track {
    pub fn step(&mut self, bad: bool, open: bool, now: Instant) -> Action {
        if bad {
            self.good_since = None;
            let since = *self.bad_since.get_or_insert(now);
            if !open && now.saturating_duration_since(since) >= DEBOUNCE {
                return Action::Open;
            }
        } else {
            self.bad_since = None;
            if open {
                let since = *self.good_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= DEBOUNCE {
                    return Action::Resolve;
                }
            } else {
                self.good_since = None;
            }
        }
        Action::None
    }
}

/// Last WebSocket self-check.
#[derive(Debug, Default)]
pub struct WebCheck {
    last_at: Option<Instant>,
    ok: bool,
}

/// Why each component is degraded right now (components missing or empty: healthy).
pub async fn evaluate(app: &AppState, web: &mut WebCheck, now: Instant) -> HashMap<String, Vec<&'static str>> {
    let mut out: HashMap<String, Vec<&'static str>> = HashMap::new();

    let mut core = Vec::new();
    let db = health::check_database(app).await;
    if !db.ok || db.latency_ms.is_some_and(|ms| ms > DB_SLOW.as_millis() as u64) {
        core.push(why::DB_SLOW);
    }
    app.ytdlp_version.refresh_if_stale(&app.sources);
    if !health::ytdlp_report(app.ytdlp_version.line()).ok {
        core.push(why::YTDLP);
    }
    if app.ai.ollama_reachable(health::OLLAMA_MAX_AGE).await == Some(false) {
        core.push(why::OLLAMA);
    }
    out.insert("core".into(), core);

    let limits = health::LIMITS;
    for bot in app.bots.bots() {
        let g = bot.gateway_status().await;
        let ping = bot.gateway_latency().await;
        let mut r = Vec::new();
        // Down is the monitor's job (red); only partial trouble is reported here.
        if health::bot_status(&g, ping, &limits) != health::Status::Down {
            if g.shards_connected > 0 && ping.is_some_and(|p| p > limits.max_ping) {
                r.push(why::SLOW_GATEWAY);
            }
            if g.shards_connected > 0 && g.degraded_for.is_some_and(|d| d >= limits.grace) {
                r.push(why::SHARD_DOWN);
            }
            if bot.recent_drops(RECONNECT_WINDOW) >= RECONNECTS_MAX {
                r.push(why::RECONNECTS);
            }
        }
        out.insert(format!("bot{}", bot.index), r);
    }

    let mut panel = Vec::new();
    if let Some(url) = wscheck::socket_url(&app.config.public_url) {
        let every = if web.ok { WEB_EVERY_OK } else { WEB_EVERY_FAILING };
        if web.last_at.is_none_or(|t| now.saturating_duration_since(t) >= every) {
            let ok = wscheck::check(&url, wscheck::TIMEOUT).await;
            // Logged only when it changes (it runs every few minutes).
            match (web.last_at.is_some(), web.ok, ok) {
                (_, true, false) => warn!("status page: the panel WebSocket self-check fails (live updates through the public URL)"),
                (true, false, true) => info!("status page: the panel WebSocket self-check works again"),
                _ => {}
            }
            web.ok = ok;
            web.last_at = Some(now);
        }
        if !web.ok {
            panel.push(why::LIVE_UPDATES);
        }
    }
    out.insert("web".into(), panel);
    out
}

/// Posts and resolves the reports.
pub struct Reporter {
    sp: StatusPage,
    tracks: HashMap<String, Track>,
    reconciled: bool,
}

impl Reporter {
    pub fn new(sp: StatusPage) -> Self {
        Self {
            sp,
            tracks: HashMap::new(),
            reconciled: false,
        }
    }

    /// Clean stored reports up once: drop those of components no longer set up or on another
    /// page (resolving them), and those already closed in Better Stack. False on a network error.
    async fn reconcile(&self, client: &Client, store: &Store, page: &str, items: &[SpItem]) -> bool {
        let Ok(reports) = store.sp_reports().await else { return false };
        let mut ok = true;
        for r in reports {
            let item = items.iter().find(|i| i.key == r.key);
            let state = match client.report_state(&r.page_id, &r.report_id).await {
                Ok(s) => s,
                Err(e) => {
                    debug!(error = %e, "status page: could not check a stored report");
                    ok = false;
                    continue;
                }
            };
            match state {
                // Gone, or closed by hand in Better Stack.
                None => {
                    let _ = store.sp_delete_report(&r.key).await;
                }
                Some((s, _)) if s == "resolved" => {
                    let _ = store.sp_delete_report(&r.key).await;
                }
                // Still open, but for a component no longer set up (or on another page): resolve.
                Some((_, resources)) if item.is_none() || r.page_id != page => {
                    match client.resolve_report(&r.page_id, &r.report_id, &resolved_message(&r.key), &resources).await {
                        Ok(_) => {
                            let _ = store.sp_delete_report(&r.key).await;
                        }
                        Err(e) => {
                            warn!(error = %e, "status page: could not resolve a stale report");
                            ok = false;
                        }
                    }
                }
                Some(_) => {}
            }
        }
        if ok {
            info!("status page: stored reports checked");
        }
        ok
    }

    /// One round with the given reasons. Does nothing unless a readable token is stored and Set up
    /// has run.
    pub async fn tick(&mut self, store: &Store, reasons: &HashMap<String, Vec<&'static str>>, now: Instant) {
        self.sp.set_live(|l| {
            l.reasons = reasons.clone();
            l.evaluated_at = Some(now_secs() * 1000);
        });
        let _g = self.sp.lock().await;
        let Ok(s) = store.sp_settings().await else { return };
        let (Some(client), Some(page)) = (self.sp.client(&s), s.synced_page_id.clone()) else {
            self.tracks.clear();
            return;
        };
        let Ok(items) = store.sp_items().await else { return };
        if items.is_empty() {
            return;
        }
        if !self.reconciled {
            self.reconciled = self.reconcile(&client, store, &page, &items).await;
        }
        let Ok(reports) = store.sp_reports().await else { return };
        let reports: HashMap<String, SpReport> = reports.into_iter().map(|r| (r.key.clone(), r)).collect();
        for item in &items {
            let Some(resource) = item.resource_id.clone() else { continue };
            let bad: Vec<&'static str> = reasons.get(&item.key).cloned().unwrap_or_default();
            let open = reports.get(&item.key);
            let action = self
                .tracks
                .entry(item.key.clone())
                .or_default()
                .step(!bad.is_empty(), open.is_some(), now);
            let name = component_name(&item.key);
            match action {
                Action::None => {}
                Action::Open => {
                    match client
                        .create_report(&page, &report_title(&item.key), &bad.join(" "), &[resource])
                        .await
                    {
                        Ok(id) => {
                            let saved = store
                                .sp_put_report(&SpReport {
                                    key: item.key.clone(),
                                    page_id: page.clone(),
                                    report_id: id,
                                    opened_at: now_secs(),
                                })
                                .await;
                            if let Err(e) = saved {
                                warn!(error = %e, "status page: could not save an open report");
                            }
                            info!(component = %name, "status page: degraded report opened");
                        }
                        Err(e) => warn!(component = %name, error = %e, "status page: could not open a report"),
                    }
                }
                Action::Resolve => {
                    let Some(r) = open else { continue };
                    match client
                        .resolve_report(&r.page_id, &r.report_id, &resolved_message(&item.key), &[resource])
                        .await
                    {
                        Ok(_) => {
                            let _ = store.sp_delete_report(&item.key).await;
                            info!(component = %name, "status page: report resolved");
                        }
                        Err(e) => warn!(component = %name, error = %e, "status page: could not resolve a report"),
                    }
                }
            }
        }
        self.tracks.retain(|k, _| items.iter().any(|i| &i.key == k));
        // Current state of the resources on the page (admin panel's table).
        if let Ok(list) = client.resources(&page).await {
            self.sp.set_live(|l| {
                l.remote = list.into_iter().filter_map(|r| Some((r.id, r.status?))).collect();
                l.remote_at = Some(now_secs() * 1000);
            });
        }
    }
}

/// Is the integration set up enough to look at anything (no work at all otherwise)?
async fn active(store: &Store) -> bool {
    store
        .sp_settings()
        .await
        .is_ok_and(|s| s.token_cipher.is_some() && s.synced_page_id.is_some())
}

/// The background task (bot runtime), until shutdown.
pub fn spawn(app: AppState) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut reporter = Reporter::new(app.status_page.clone());
        let mut web = WebCheck::default();
        let mut tick = tokio::time::interval(EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = app.shutdown.cancelled() => return,
                _ = tick.tick() => {}
            }
            if !active(&app.store).await {
                continue;
            }
            let now = Instant::now();
            let reasons = evaluate(&app, &mut web, now).await;
            reporter.tick(&app.store, &reasons, now).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debounce_opens_and_resolves_after_two_minutes() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut t = Track::default();
        assert_eq!(t.step(true, false, at(0)), Action::None);
        assert_eq!(t.step(true, false, at(60)), Action::None);
        assert_eq!(t.step(true, false, at(120)), Action::Open);
        // Open now; a healthy minute in between restarts the count.
        assert_eq!(t.step(false, true, at(180)), Action::None);
        assert_eq!(t.step(true, true, at(240)), Action::None);
        assert_eq!(t.step(false, true, at(300)), Action::None);
        assert_eq!(t.step(false, true, at(360)), Action::None);
        assert_eq!(t.step(false, true, at(420)), Action::Resolve);
        // A blip never opens one.
        let mut t = Track::default();
        assert_eq!(t.step(true, false, at(0)), Action::None);
        assert_eq!(t.step(false, false, at(60)), Action::None);
        assert_eq!(t.step(true, false, at(120)), Action::None);
        assert_eq!(t.step(true, false, at(180)), Action::None);
    }

    #[test]
    fn texts_carry_no_ids() {
        assert_eq!(report_title("bot2"), "Node 2 is degraded");
        assert_eq!(report_title("core"), "Lynx Core is degraded");
        assert_eq!(resolved_message("web"), "Web Panel is working normally again.");
    }
}
