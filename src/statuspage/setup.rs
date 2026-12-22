//! Set up / Sync and Remove (admin panel > Status page).
//!
//! Sync is idempotent: it reuses every id Lynx stored (monitors, the "Lynx Discord Bot" section,
//! one status page resource per monitor) and only creates what is missing or was deleted in Better
//! Stack. URLs follow `PUBLIC_URL`, the order is Web Panel, Lynx Core, Lynx Main, Lynx Nodes; Lynx
//! Nodes is added or removed when there come to be voice bots or none are left, and the one entry
//! per voice bot older versions made is removed. When the API refuses
//! anything (plan limit, bad token...), everything this run created is deleted again and the API's
//! message is returned; the stored state is left as it was.

use std::collections::HashMap;

use tracing::{info, warn};

use super::{
    api::{BsError, Client, MonitorSpec},
    component_name, Component, SECTION_NAME,
};
use crate::store::{now_secs, SpItem, Store};

/// Something this run created (undone in reverse order on failure).
#[derive(Debug, Clone)]
enum Made {
    Monitor(String),
    Section(String),
    Resource(String),
}

fn db(e: anyhow::Error) -> String {
    warn!(error = %e, "status page: database error");
    "Lynx could not save the status page settings".to_owned()
}

async fn rollback(client: &Client, page: &str, made: Vec<Made>) -> Vec<String> {
    let mut left = Vec::new();
    for m in made.into_iter().rev() {
        let (what, res) = match &m {
            Made::Resource(id) => ("a status page resource", client.delete_resource(page, id).await),
            Made::Section(id) => ("the section", client.delete_section(page, id).await),
            Made::Monitor(id) => ("a monitor", client.delete_monitor(id).await),
        };
        if let Err(e) = res {
            warn!(what, error = %e, "status page: could not undo a step of a failed setup");
            left.push(what.to_owned());
        }
    }
    left
}

/// Resolve the open reports of `keys` (best effort) and forget them.
async fn close_reports(client: &Client, store: &Store, keys: &[String]) -> Result<(), String> {
    let items = store.sp_items().await.map_err(db)?;
    for r in store.sp_reports().await.map_err(db)? {
        if !keys.contains(&r.key) {
            continue;
        }
        let resources: Vec<String> = items
            .iter()
            .filter(|i| i.key == r.key)
            .filter_map(|i| i.resource_id.clone())
            .collect();
        let msg = format!("{} is no longer tracked here.", component_name(&r.key));
        if let Err(e) = client.resolve_report(&r.page_id, &r.report_id, &msg, &resources).await {
            warn!(error = %e, "status page: could not resolve a report while removing it");
        }
        store.sp_delete_report(&r.key).await.map_err(db)?;
    }
    Ok(())
}

/// Set up or sync. Ok: a short summary. Err: what went wrong (the API's message when it refused).
pub async fn sync(client: &Client, store: &Store, wanted: &[Component], public_url: &str) -> Result<String, String> {
    let mut s = store.sp_settings().await.map_err(db)?;
    let page = s.page_id.clone().ok_or_else(|| "Pick a status page first".to_owned())?;
    let mut items: HashMap<String, SpItem> = store
        .sp_items()
        .await
        .map_err(db)?
        .into_iter()
        .map(|i| (i.key.clone(), i))
        .collect();

    // Another page was picked: take the section and the resources off the old one first (the
    // monitors stay and are reused).
    if let Some(old) = s.synced_page_id.clone().filter(|o| *o != page) {
        let keys: Vec<String> = items.keys().cloned().collect();
        close_reports(client, store, &keys).await?;
        for item in items.values_mut() {
            if let Some(rid) = &item.resource_id {
                client.delete_resource(&old, rid).await.map_err(|e| e.message)?;
                item.resource_id = None;
            }
        }
        if let Some(sec) = &s.section_id {
            client.delete_section(&old, sec).await.map_err(|e| e.message)?;
        }
        s.section_id = None;
        s.synced_page_id = None;
        let list: Vec<SpItem> = items.values().cloned().collect();
        store.sp_replace_items(&list).await.map_err(db)?;
        store.sp_save_settings(&s).await.map_err(db)?;
        info!("status page: moved off the previous status page");
    }

    let mut made: Vec<Made> = Vec::new();
    let (mut created, mut updated) = (0usize, 0usize);
    let run: Result<(String, Vec<SpItem>), BsError> = async {
        let section = match s.section_id.clone() {
            Some(id) if client.section_exists(&page, &id).await? => id,
            _ => {
                let id = client.create_section(&page, SECTION_NAME).await?;
                made.push(Made::Section(id.clone()));
                id
            }
        };
        let mut out = Vec::with_capacity(wanted.len());
        for c in wanted {
            let prev = items.get(&c.key);
            let spec = MonitorSpec {
                url: c.url.clone(),
                name: c.monitor_name.clone(),
                email: s.email_alerts,
            };
            let monitor = match prev.and_then(|p| p.monitor_id.clone()) {
                Some(id) if client.update_monitor(&id, &spec).await? => {
                    updated += 1;
                    id
                }
                _ => {
                    let id = client.create_monitor(&spec).await?;
                    made.push(Made::Monitor(id.clone()));
                    created += 1;
                    id
                }
            };
            let resource = match prev.and_then(|p| p.resource_id.clone()) {
                Some(id)
                    if client
                        .update_resource(&page, &id, &section, &monitor, &c.name, c.position)
                        .await? =>
                {
                    id
                }
                _ => {
                    let id = client
                        .create_resource(&page, &section, &monitor, &c.name, c.position)
                        .await?;
                    made.push(Made::Resource(id.clone()));
                    id
                }
            };
            out.push(SpItem {
                key: c.key.clone(),
                position: c.position,
                monitor_id: Some(monitor),
                resource_id: Some(resource),
                url: c.url.clone(),
            });
        }
        Ok((section, out))
    }
    .await;

    let (section, mut new_items) = match run {
        Ok(v) => v,
        Err(e) => {
            warn!(error = %e, "status page: setup refused by Better Stack; undoing this run");
            let left = rollback(client, &page, made).await;
            let mut msg = e.message;
            if !left.is_empty() {
                msg.push_str(&format!(
                    " (Lynx could not remove {} it had just made; delete it in Better Stack)",
                    left.join(", ")
                ));
            }
            return Err(msg);
        }
    };

    // Components no longer wanted (no voice bots, or older per-node entries): off the page, then
    // their monitors.
    let surplus: Vec<SpItem> = items
        .values()
        .filter(|i| !wanted.iter().any(|c| c.key == i.key))
        .cloned()
        .collect();
    let surplus_keys: Vec<String> = surplus.iter().map(|i| i.key.clone()).collect();
    close_reports(client, store, &surplus_keys).await?;
    let mut removed = 0usize;
    let mut warnings = Vec::new();
    for mut item in surplus {
        if let Some(rid) = item.resource_id.clone() {
            match client.delete_resource(&page, &rid).await {
                Ok(()) => item.resource_id = None,
                Err(e) => warnings.push(format!("{}: {}", component_name(&item.key), e.message)),
            }
        }
        if item.resource_id.is_none() {
            if let Some(mid) = item.monitor_id.clone() {
                match client.delete_monitor(&mid).await {
                    Ok(()) => item.monitor_id = None,
                    Err(e) => warnings.push(format!("{}: {}", component_name(&item.key), e.message)),
                }
            }
        }
        if item.monitor_id.is_some() || item.resource_id.is_some() {
            // Kept so the next sync tries again.
            new_items.push(item);
        } else {
            removed += 1;
        }
    }

    store.sp_replace_items(&new_items).await.map_err(db)?;
    s.section_id = Some(section);
    s.synced_page_id = Some(page);
    s.synced_at = Some(now_secs());
    s.synced_url = Some(public_url.to_owned());
    store.sp_save_settings(&s).await.map_err(db)?;
    info!(created, updated, removed, "status page: synced with Better Stack");
    let mut msg = format!("Synced: {created} monitors created, {updated} updated, {removed} removed.");
    if !warnings.is_empty() {
        msg.push_str(&format!(" Not removed yet: {}.", warnings.join("; ")));
    }
    Ok(msg)
}

/// Delete everything Lynx made in Better Stack. What could not be deleted stays stored (try again).
pub async fn remove(client: &Client, store: &Store) -> Result<String, String> {
    let mut s = store.sp_settings().await.map_err(db)?;
    let items = store.sp_items().await.map_err(db)?;
    let keys: Vec<String> = items.iter().map(|i| i.key.clone()).collect();
    close_reports(client, store, &keys).await?;
    let page = s.synced_page_id.clone().or_else(|| s.page_id.clone());
    let mut first_error: Option<String> = None;
    let mut left = Vec::new();
    for mut item in items.into_iter().rev() {
        if let (Some(rid), Some(page)) = (item.resource_id.clone(), page.as_ref()) {
            match client.delete_resource(page, &rid).await {
                Ok(()) => item.resource_id = None,
                Err(e) => {
                    first_error.get_or_insert(e.message);
                }
            }
        }
        if let Some(mid) = item.monitor_id.clone() {
            match client.delete_monitor(&mid).await {
                Ok(()) => item.monitor_id = None,
                Err(e) => {
                    first_error.get_or_insert(e.message);
                }
            }
        }
        if item.monitor_id.is_some() || item.resource_id.is_some() {
            left.push(item);
        }
    }
    if let (Some(sec), Some(page)) = (s.section_id.clone(), page.as_ref()) {
        if left.iter().all(|i| i.resource_id.is_none()) {
            match client.delete_section(page, &sec).await {
                Ok(()) => s.section_id = None,
                Err(e) => {
                    first_error.get_or_insert(e.message);
                }
            }
        }
    }
    left.reverse();
    store.sp_replace_items(&left).await.map_err(db)?;
    if s.section_id.is_none() && left.is_empty() {
        s.synced_page_id = None;
        s.synced_at = None;
        s.synced_url = None;
    }
    store.sp_save_settings(&s).await.map_err(db)?;
    match first_error {
        None => {
            info!("status page: removed everything Lynx made in Better Stack");
            Ok("Removed from Better Stack.".to_owned())
        }
        Some(e) => Err(format!("{e} (some items are still in Better Stack; try again)")),
    }
}
