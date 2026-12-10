//! Read-only API tokens (Tokens section). A token opens every read endpoint of the admin API
//! (overview, activity, logs, notices, settings) with `Authorization: Bearer <token>`, and nothing
//! that changes anything: mutating routes keep requiring a signed-in admin. Only the SHA-256 of a
//! token is stored; the token itself is shown once when it is made. Checks run against an
//! in-memory copy (loaded from the database on first use), so a request never waits on it.

use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc,
};

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use dashmap::DashMap;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::OnceCell;
use tracing::info;

use super::{
    auth::{hash_token, Admin},
    error::{AdminError, AdminResult, Body},
    AdminState,
};
use crate::store::now_secs;

/// Every token starts with it (easy to recognize in a config or a chat).
pub const PREFIX: &str = "lynx_";
pub const MAX_TOKENS: usize = 20;
const NAME_MAX: usize = 50;
/// `last used` reaches the database at most this often per token (seconds).
const TOUCH_EVERY: i64 = 60;

struct Entry {
    id: i64,
    last_touch: AtomicI64,
}

#[derive(Default)]
pub struct AdminTokens {
    by_hash: DashMap<String, Arc<Entry>>,
    loaded: OnceCell<()>,
}

impl AdminTokens {
    async fn ensure_loaded(&self, st: &AdminState) -> AdminResult<()> {
        self.loaded
            .get_or_try_init(|| async {
                let store = st.app().store.clone();
                let list = st
                    .on_main(async move { store.admin_tokens().await })
                    .await?
                    .map_err(|e| {
                        tracing::warn!(error = %e, "could not read the admin tokens");
                        AdminError::internal()
                    })?;
                for t in list {
                    self.insert(t.id, t.token_hash);
                }
                Ok::<(), AdminError>(())
            })
            .await
            .map(|_| ())
    }

    fn insert(&self, id: i64, hash: String) {
        self.by_hash.insert(
            hash,
            Arc::new(Entry {
                id,
                last_touch: AtomicI64::new(0),
            }),
        );
    }

    fn remove_id(&self, id: i64) {
        self.by_hash.retain(|_, e| e.id != id);
    }

    pub fn has_id(&self, id: i64) -> bool {
        self.by_hash.iter().any(|e| e.id == id)
    }

    /// The id of a valid token (and its `last used` noted), or None.
    pub async fn verify(&self, st: &AdminState, token: &str) -> AdminResult<Option<i64>> {
        if !token.starts_with(PREFIX) || token.len() != PREFIX.len() + 64 {
            return Ok(None);
        }
        self.ensure_loaded(st).await?;
        let Some(entry) = self.by_hash.get(&hash_token(token)).map(|e| e.clone()) else {
            return Ok(None);
        };
        let now = now_secs();
        let last = entry.last_touch.load(Ordering::Relaxed);
        if now - last >= TOUCH_EVERY && entry.last_touch.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            let (store, id) = (st.app().store.clone(), entry.id);
            // Fire and forget: a lost `last used` update is harmless.
            st.deps.main.spawn(async move {
                let _ = store.touch_admin_token(id, now).await;
            });
        }
        Ok(Some(entry.id))
    }
}

fn new_token() -> String {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).expect("OS random source");
    let hex: String = buf.iter().map(|b| format!("{b:02x}")).collect();
    format!("{PREFIX}{hex}")
}

/// `GET /api/tokens` (signed-in admin only)
pub async fn list(_: Admin, State(st): State<AdminState>) -> AdminResult<Json<Value>> {
    let store = st.app().store.clone();
    let tokens = st.on_main(async move { store.admin_tokens().await }).await?.map_err(|e| {
        tracing::warn!(error = %e, "could not read the admin tokens");
        AdminError::internal()
    })?;
    Ok(Json(json!({ "tokens": tokens, "max": MAX_TOKENS })))
}

#[derive(Deserialize)]
pub struct CreateBody {
    name: String,
}

/// `POST /api/tokens {name}`: the new token, shown this once.
pub async fn create(_: Admin, State(st): State<AdminState>, Body(b): Body<CreateBody>) -> AdminResult<(StatusCode, Json<Value>)> {
    let name = b.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > NAME_MAX {
        return Err(AdminError::invalid(format!("the name must be 1-{NAME_MAX} characters")));
    }
    st.tokens.ensure_loaded(&st).await?;
    if st.tokens.by_hash.len() >= MAX_TOKENS {
        return Err(AdminError::new(
            StatusCode::CONFLICT,
            "too_many_tokens",
            format!("At most {MAX_TOKENS} tokens; revoke one first"),
        ));
    }
    let token = new_token();
    let hash = hash_token(&token);
    let store = st.app().store.clone();
    let (n, h) = (name.clone(), hash.clone());
    let made = st.on_main(async move { store.insert_admin_token(&n, &h).await }).await?.map_err(|e| {
        tracing::warn!(error = %e, "could not save an admin token");
        AdminError::internal()
    })?;
    st.tokens.insert(made.id, hash);
    info!(id = made.id, name = %name, "admin API token created");
    Ok((StatusCode::CREATED, Json(json!({ "token": token, "item": made }))))
}

/// `DELETE /api/tokens/{id}`: revoke a token at once.
pub async fn revoke(_: Admin, State(st): State<AdminState>, Path(raw): Path<String>) -> AdminResult<StatusCode> {
    let id = raw
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| AdminError::not_found("no such token"))?;
    st.tokens.ensure_loaded(&st).await?;
    let store = st.app().store.clone();
    let deleted = st.on_main(async move { store.delete_admin_token(id).await }).await?.map_err(|e| {
        tracing::warn!(error = %e, "could not delete an admin token");
        AdminError::internal()
    })?;
    st.tokens.remove_id(id);
    if !deleted {
        return Err(AdminError::not_found("no such token"));
    }
    info!(id, "admin API token revoked");
    Ok(StatusCode::NO_CONTENT)
}
