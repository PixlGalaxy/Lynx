//! Status page section (Better Stack, see `crate::statuspage`). Every route needs a signed-in admin
//! ([`Admin`]): read-only API tokens can neither read this state nor change it. The Better Stack
//! token is write-only: it is checked against the API, stored encrypted, and never sent back (only
//! whether one is set and its last 4 characters). Set up / Sync and Remove run in the background
//! on the bot's runtime; the UI follows `job` in `GET /api/status-page`.

use axum::{extract::State, http::StatusCode, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::{info, warn};

use super::{
    auth::Admin,
    error::{AdminError, AdminResult, Body},
    AdminState,
};
use crate::statuspage::{self, api::BsError, secret::Secret, setup, SetTokenError};

const TOKEN_MIN: usize = 8;
const TOKEN_MAX: usize = 256;
const PAGE_ID_MAX: usize = 40;
const PAGE_NAME_MAX: usize = 100;

fn db_error(e: impl std::fmt::Display) -> AdminError {
    warn!(error = %e, "status page: admin database request failed");
    AdminError::internal()
}

/// The API refused or could not be reached: its message, shown as is.
fn api_error(e: BsError) -> AdminError {
    AdminError::new(StatusCode::BAD_GATEWAY, "betterstack", e.message)
}

fn not_configured() -> AdminError {
    AdminError::new(
        StatusCode::CONFLICT,
        "token_missing",
        "Enter a Better Stack API token first",
    )
}

async fn state_json(st: &AdminState) -> AdminResult<Value> {
    let app = st.app().clone();
    st.on_main(async move {
        app.status_page
            .admin_json(&app.store, &app.config.public_url, app.bots.bots().len())
            .await
    })
    .await?
    .map_err(db_error)
}

/// `GET /api/status-page`
pub async fn get_state(_: Admin, State(st): State<AdminState>) -> AdminResult<Json<Value>> {
    Ok(Json(state_json(&st).await?))
}

/// `GET /api/status-page/pages`: the status pages the stored token can see.
pub async fn pages(_: Admin, State(st): State<AdminState>) -> AdminResult<Json<Value>> {
    let app = st.app().clone();
    let res = st
        .on_main(async move {
            let s = app.store.sp_settings().await.map_err(db_error)?;
            let client = app.status_page.client(&s).ok_or_else(not_configured)?;
            client.status_pages().await.map_err(api_error)
        })
        .await??;
    Ok(Json(json!({ "pages": res })))
}

/// The token in a request body. No Debug: it never reaches a log.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenBody {
    token: String,
}

/// `PUT /api/status-page/token {token}`: checked against the API, then stored encrypted.
pub async fn put_token(_: Admin, State(st): State<AdminState>, Body(b): Body<TokenBody>) -> AdminResult<Json<Value>> {
    let token = b.token.trim().to_owned();
    let n = token.chars().count();
    if !(TOKEN_MIN..=TOKEN_MAX).contains(&n) || !token.chars().all(|c| c.is_ascii_graphic()) {
        return Err(AdminError::invalid("That does not look like a Better Stack API token"));
    }
    let app = st.app().clone();
    let pages = st
        .on_main(async move { app.status_page.set_token(&app.store, Secret::new(token)).await })
        .await?
        .map_err(|e| match e {
            SetTokenError::Api(e) => api_error(e),
            SetTokenError::Store(e) => db_error(e),
        })?;
    let mut v = state_json(&st).await?;
    v["pages"] = json!(pages);
    Ok(Json(v))
}

/// `DELETE /api/status-page/token`
pub async fn delete_token(_: Admin, State(st): State<AdminState>) -> AdminResult<Json<Value>> {
    let app = st.app().clone();
    st.on_main(async move { app.status_page.clear_token(&app.store).await })
        .await?
        .map_err(db_error)?;
    Ok(Json(state_json(&st).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingsBody {
    #[serde(default)]
    page_id: Option<String>,
    #[serde(default)]
    page_name: Option<String>,
    #[serde(default)]
    email_alerts: Option<bool>,
}

/// `PUT /api/status-page/settings {pageId?, pageName?, emailAlerts?}`: applied on the next sync.
pub async fn put_settings(_: Admin, State(st): State<AdminState>, Body(b): Body<SettingsBody>) -> AdminResult<Json<Value>> {
    let page_id = match b.page_id.map(|p| p.trim().to_owned()) {
        Some(p) if p.is_empty() || p.len() > PAGE_ID_MAX || !p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => {
            return Err(AdminError::invalid("Pick a status page from the list"));
        }
        p => p,
    };
    let page_name = b.page_name.map(|n| {
        n.chars()
            .filter(|c| !c.is_control())
            .take(PAGE_NAME_MAX)
            .collect::<String>()
            .trim()
            .to_owned()
    });
    let app = st.app().clone();
    st.on_main(async move {
        let _g = app.status_page.lock().await;
        let mut s = app.store.sp_settings().await?;
        if let Some(p) = page_id {
            s.page_id = Some(p);
            s.page_name = page_name.filter(|n| !n.is_empty());
        }
        if let Some(e) = b.email_alerts {
            s.email_alerts = e;
        }
        app.store.sp_save_settings(&s).await?;
        info!(email_alerts = s.email_alerts, "admin changed the status page settings");
        anyhow::Ok(())
    })
    .await?
    .map_err(db_error)?;
    Ok(Json(state_json(&st).await?))
}

/// Start a background run; 409 when one is already running.
async fn start(st: &AdminState, kind: &'static str) -> AdminResult<(StatusCode, Json<Value>)> {
    let app = st.app().clone();
    let started = st
        .on_main(async move {
            let s = app.store.sp_settings().await.map_err(db_error)?;
            let client = app.status_page.client(&s).ok_or_else(not_configured)?;
            if kind == "sync" {
                if s.page_id.is_none() {
                    return Err(AdminError::invalid("Pick a status page first"));
                }
                let public = app.config.public_url.clone();
                if !(public.starts_with("https://") || public.starts_with("http://")) {
                    return Err(AdminError::invalid("PUBLIC_URL is not a web address"));
                }
            }
            let (sp, store) = (app.status_page.clone(), app.store.clone());
            let wanted = statuspage::components(&app.config.public_url, app.bots.bots().len());
            let public = app.config.public_url.clone();
            Ok(app.status_page.start_job(kind, async move {
                let _g = sp.lock().await;
                if kind == "sync" {
                    setup::sync(&client, &store, &wanted, &public).await
                } else {
                    setup::remove(&client, &store).await
                }
            }))
        })
        .await??;
    if !started {
        return Err(AdminError::new(StatusCode::CONFLICT, "job_running", "Already running, wait for it to finish"));
    }
    info!(kind, "admin started a status page job");
    Ok((StatusCode::ACCEPTED, Json(state_json(st).await?)))
}

/// `POST /api/status-page/sync`: Set up / Sync.
pub async fn sync(_: Admin, State(st): State<AdminState>) -> AdminResult<(StatusCode, Json<Value>)> {
    start(&st, "sync").await
}

/// `POST /api/status-page/remove`: delete everything Lynx made in Better Stack.
pub async fn remove(_: Admin, State(st): State<AdminState>) -> AdminResult<(StatusCode, Json<Value>)> {
    start(&st, "remove").await
}
