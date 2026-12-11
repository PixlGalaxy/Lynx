//! The signed-in user's own data: panel preferences (locale, history, appearance), taste summary,
//! the per-genre history drill-down (with removing a song), and the privacy wipe.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};

use super::{
    auth::Auth,
    error::{ApiError, ApiResult, Body, Params},
    media::rewrite_opt,
    ApiState,
};
use crate::{
    ai::taxonomy,
    store::{
        Background, ForgetOutcome, GenreHistoryTrack, GenreWeight, HistorySort, UserPrefs, UserPrefsPatch, HISTORY_CAP,
    },
};

const TOP_GENRES: u32 = 10;
const TOP_TRACKS: u32 = 10;
/// Page size of the genre drill-down (default and maximum).
const GENRE_PAGE: u32 = 50;
/// Page size of the History tab (default and maximum).
const HISTORY_PAGE: u32 = 50;
/// Longest search text of the History tab.
const HISTORY_SEARCH_MAX: usize = 100;

pub async fn get_prefs(State(st): State<ApiState>, Auth(s): Auth) -> ApiResult<Json<UserPrefs>> {
    let prefs = st
        .app
        .store
        .user_prefs(s.user_id)
        .await
        .map_err(|e| ApiError::internal("could not read prefs", e))?;
    Ok(Json(prefs))
}

/// Panel themes.
pub const THEMES: [&str; 3] = ["light", "dark", "system"];

/// Accent palettes the panel offers (web/src/lib/appearance.ts keeps the same list; `sky` is the
/// default). One per Tailwind color family, the same set as WebinCloud's skins.
pub const ACCENTS: [&str; 24] = [
    "sky",
    "indigo",
    "ocean",
    "sunset",
    "forest",
    "grape",
    "crimson",
    "solar",
    "mint",
    "blossom",
    "ares",
    "poseidon",
    "zeus",
    "jade",
    "verdigris",
    "nebula",
    "sakura",
    "slate",
    "mono",
    "graphite",
    "ash",
    "terracotta",
    "olive",
    "maroon",
];

/// Panel background styles (web/src/lib/background.ts keeps the same lists; `none` is the plain
/// default, the same as no background saved).
pub const BACKGROUND_STYLES: [&str; 12] = [
    "none", "stripes", "aurora", "waves", "grid", "stars", "flow", "lynx", "cubes", "rising", "bubbles", "slide",
];
pub const BACKGROUND_INTENSITIES: [&str; 3] = ["subtle", "normal", "bold"];
pub const BACKGROUND_MOTIONS: [&str; 2] = ["animated", "still"];
pub const BACKGROUND_CARDS: [&str; 2] = ["solid", "glass"];

fn valid_background(b: &Background) -> bool {
    BACKGROUND_STYLES.contains(&b.style.as_str())
        && BACKGROUND_INTENSITIES.contains(&b.intensity.as_str())
        && BACKGROUND_MOTIONS.contains(&b.motion.as_str())
        && BACKGROUND_CARDS.contains(&b.cards.as_str())
}

fn valid_locale(l: &str) -> bool {
    (2..=10).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub async fn put_prefs(
    State(st): State<ApiState>,
    Auth(s): Auth,
    Body(patch): Body<UserPrefsPatch>,
) -> ApiResult<Json<UserPrefs>> {
    if let Some(Some(l)) = &patch.locale {
        if !valid_locale(l) {
            return Err(ApiError::invalid("invalid locale"));
        }
    }
    if let Some(Some(t)) = &patch.theme {
        if !THEMES.contains(&t.as_str()) {
            return Err(ApiError::invalid("theme must be light, dark or system"));
        }
    }
    if let Some(Some(a)) = &patch.accent {
        if !ACCENTS.contains(&a.as_str()) {
            return Err(ApiError::invalid("unknown accent"));
        }
    }
    if let Some(Some(b)) = &patch.background {
        if !valid_background(b) {
            return Err(ApiError::invalid("unknown background"));
        }
    }
    let prefs = st
        .app
        .store
        .update_user_prefs(s.user_id, &patch)
        .await
        .map_err(|e| ApiError::internal("could not save prefs", e))?;
    // Feedback buttons depend on history being on.
    let _ = st.events.send(super::GuildEvent::User(s.user_id));
    Ok(Json(prefs))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TasteTrack {
    title: String,
    artists: Vec<String>,
    plays: u32,
    url: String,
    artwork_url: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Taste {
    top_genres: Vec<GenreWeight>,
    top_tracks: Vec<TasteTrack>,
}

pub async fn taste(State(st): State<ApiState>, Auth(s): Auth) -> ApiResult<Json<Taste>> {
    let store = &st.app.store;
    let (genres, tracks) = tokio::join!(
        store.top_genres(s.user_id, TOP_GENRES),
        store.top_tracks(s.user_id, TOP_TRACKS)
    );
    Ok(Json(Taste {
        top_genres: genres.map_err(|e| ApiError::internal("could not read taste", e))?,
        top_tracks: tracks
            .map_err(|e| ApiError::internal("could not read taste", e))?
            .into_iter()
            .map(|t| TasteTrack {
                title: t.title,
                artists: t.artists,
                plays: t.plays,
                url: t.url,
                artwork_url: rewrite_opt(t.artwork_url),
            })
            .collect(),
    }))
}

/// The drill-down and the removal only exist for the AI radio, and need the history on.
async fn require_history(st: &ApiState, user_id: u64) -> ApiResult<()> {
    if !st.app.config.ai_enabled {
        return Err(ApiError::not_found("AI features are turned off on this bot"));
    }
    let on = st
        .app
        .store
        .history_enabled(user_id)
        .await
        .map_err(|e| ApiError::internal("could not read prefs", e))?;
    if !on {
        return Err(ApiError::history_disabled());
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct PageQuery {
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    offset: Option<u32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenreTracks {
    tracks: Vec<GenreHistoryTrack>,
    total: u32,
}

/// `GET /api/me/taste/genre/{genre}`: the caller's history songs tagged with one taxonomy genre.
pub async fn genre_tracks(
    State(st): State<ApiState>,
    Auth(s): Auth,
    Path(genre): Path<String>,
    Params(q): Params<PageQuery>,
) -> ApiResult<Json<GenreTracks>> {
    require_history(&st, s.user_id).await?;
    let genre = taxonomy::canonical(genre.trim()).ok_or_else(|| ApiError::invalid("unknown genre"))?;
    let limit = q.limit.unwrap_or(GENRE_PAGE).clamp(1, GENRE_PAGE);
    let offset = q.offset.unwrap_or(0);
    let (mut tracks, total) = st
        .app
        .store
        .history_by_genre(s.user_id, genre, limit, offset)
        .await
        .map_err(|e| ApiError::internal("could not read history", e))?;
    for t in &mut tracks {
        t.artwork_url = rewrite_opt(t.artwork_url.take());
    }
    Ok(Json(GenreTracks { tracks, total }))
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    offset: Option<u32>,
    #[serde(default)]
    sort: HistorySort,
    /// Title or artist text.
    #[serde(default)]
    q: Option<String>,
}

#[derive(Serialize)]
pub struct HistoryTracks {
    tracks: Vec<GenreHistoryTrack>,
    /// Songs that match (the whole history without `q`).
    total: u32,
    /// Most songs a history keeps (the least recently played go first beyond it).
    cap: u32,
}

/// `GET /api/me/history?sort=recent|plays&q=&limit=&offset=`: the caller's whole history, a page
/// at a time (History tab).
pub async fn history(
    State(st): State<ApiState>,
    Auth(s): Auth,
    Params(q): Params<HistoryQuery>,
) -> ApiResult<Json<HistoryTracks>> {
    require_history(&st, s.user_id).await?;
    let search = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if search.is_some_and(|s| s.chars().count() > HISTORY_SEARCH_MAX) {
        return Err(ApiError::invalid("search is too long"));
    }
    let limit = q.limit.unwrap_or(HISTORY_PAGE).clamp(1, HISTORY_PAGE);
    let (mut tracks, total) = st
        .app
        .store
        .history_page(s.user_id, q.sort, search, limit, q.offset.unwrap_or(0))
        .await
        .map_err(|e| ApiError::internal("could not read history", e))?;
    for t in &mut tracks {
        t.artwork_url = rewrite_opt(t.artwork_url.take());
    }
    Ok(Json(HistoryTracks { tracks, total, cap: HISTORY_CAP }))
}

#[derive(Deserialize)]
pub struct ForgetQuery {
    /// Also dislike it so the radio never picks it (the taste drill-down); the History tab only
    /// removes it.
    #[serde(default = "yes")]
    dislike: bool,
}

fn yes() -> bool {
    true
}

/// `DELETE /api/me/history/{trackKey}[?dislike=false]`: drop a song from the caller's history and,
/// unless `dislike=false`, dislike it so their radio never plays it; their taste is recomputed by
/// the background job.
pub async fn forget_track(
    State(st): State<ApiState>,
    Auth(s): Auth,
    Path(key): Path<String>,
    Params(q): Params<ForgetQuery>,
) -> ApiResult<StatusCode> {
    require_history(&st, s.user_id).await?;
    if key.is_empty() || key.len() > 2048 {
        return Err(ApiError::invalid("invalid track key"));
    }
    if !q.dislike {
        let removed = st
            .app
            .store
            .remove_history_track(s.user_id, &key)
            .await
            .map_err(|e| ApiError::internal("could not update history", e))?;
        return if removed {
            Ok(StatusCode::NO_CONTENT)
        } else {
            Err(ApiError::not_found("That song is not in your history"))
        };
    }
    let outcome = st
        .app
        .store
        .forget_history_track(s.user_id, &key)
        .await
        .map_err(|e| ApiError::internal("could not update history", e))?;
    match outcome {
        ForgetOutcome::NotInHistory => Err(ApiError::not_found("That song is not in your history")),
        ForgetOutcome::Forgotten => {
            // Queue entries show the new dislike.
            let _ = st.events.send(super::GuildEvent::User(s.user_id));
            Ok(StatusCode::NO_CONTENT)
        }
    }
}

pub async fn delete_data(State(st): State<ApiState>, Auth(s): Auth) -> ApiResult<StatusCode> {
    let deleted = st
        .app
        .store
        .delete_user_data(s.user_id)
        .await
        .map_err(|e| ApiError::internal("could not delete user data", e))?;
    tracing::info!(
        user = s.user_id,
        history = deleted.history,
        feedback = deleted.feedback,
        playlists = deleted.playlists,
        "user data deleted from the panel"
    );
    let _ = st.events.send(super::GuildEvent::User(s.user_id));
    // Every panel session of the user goes too (this one included): the panel signs in again.
    match st.sessions.revoke_user(s.user_id).await {
        Ok(n) => tracing::info!(user = s.user_id, sessions = n, "panel sessions revoked"),
        Err(e) => tracing::warn!(user = s.user_id, error = %e, "could not revoke the panel sessions"),
    }
    st.sockets.close(s.user_id, None);
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bg(style: &str, intensity: &str, motion: &str, cards: &str) -> Background {
        Background {
            style: style.into(),
            intensity: intensity.into(),
            motion: motion.into(),
            cards: cards.into(),
        }
    }

    #[test]
    fn background_values_are_checked() {
        for style in BACKGROUND_STYLES {
            assert!(valid_background(&bg(style, "normal", "animated", "solid")));
        }
        assert!(valid_background(&bg("aurora", "subtle", "still", "glass")));
        assert!(valid_background(&bg("grid", "bold", "animated", "solid")));
        assert!(!valid_background(&bg("lava", "normal", "animated", "solid")));
        assert!(!valid_background(&bg("Stripes", "normal", "animated", "solid")));
        assert!(!valid_background(&bg("stripes", "loud", "animated", "solid")));
        assert!(!valid_background(&bg("stripes", "normal", "fast", "solid")));
        assert!(!valid_background(&bg("stripes", "normal", "animated", "clear")));
        assert!(!valid_background(&bg("", "", "", "")));
    }
}
