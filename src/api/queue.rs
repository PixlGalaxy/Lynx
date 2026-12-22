//! Queue routes: add (the same flow as `/play`), move, remove, clear, and Like / Dislike.

use axum::{extract::State, http::StatusCode, Json};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    auth::Member,
    error::{ApiError, ApiResult, Body},
    player::{gone, ChannelBody},
    ApiState, GuildEvent,
};
use crate::{
    discord::play::{self, PlayCtx, PlayError, PlayRequest},
    perms::{can, Action, Decision},
    player::Requester,
    sources::SourceError,
    store::Feedback,
};

const MAX_QUERY: usize = 500;

fn parse_uid(raw: &str) -> ApiResult<Uuid> {
    Uuid::parse_str(raw.trim()).map_err(|_| ApiError::invalid("invalid uid"))
}

impl ApiState {
    pub fn play_ctx(&self) -> PlayCtx<'_> {
        PlayCtx {
            players: &self.app.players,
            bots: &self.app.bots,
            store: &self.app.store,
            sources: &self.app.sources,
            max_playlists: self.app.config.max_stored_playlists,
        }
    }
}

pub fn play_error(e: PlayError) -> ApiError {
    match e {
        PlayError::NoResults => ApiError::no_results(),
        PlayError::Source(SourceError::NotFound(_)) => ApiError::no_results(),
        PlayError::Source(SourceError::Unsupported(r)) => ApiError::invalid(r),
        PlayError::Source(SourceError::SpotifyDisabled) => {
            ApiError::invalid("Spotify links are not enabled on this bot")
        }
        // Internal errors (I/O, process spawn) may carry paths: log them, show a generic text.
        PlayError::Source(SourceError::Other(e)) => {
            tracing::warn!(error = %e, "resolve failed");
            ApiError::new(StatusCode::BAD_GATEWAY, "no_results", "Could not load that")
        }
        PlayError::Source(e) => ApiError::new(StatusCode::BAD_GATEWAY, "no_results", e.to_string()),
        PlayError::Timeout => ApiError::new(StatusCode::GATEWAY_TIMEOUT, "no_results", "Resolving took too long"),
        PlayError::CannotJoin { .. } => ApiError::cannot_join(),
        PlayError::Busy { invite, .. } => ApiError::bots_busy().with_invite(invite.map(|(_, url)| url)),
        PlayError::ShuttingDown => ApiError::restarting(),
        PlayError::JoinFailed => ApiError::join_failed(),
        PlayError::Denied(d) => ApiError::deny(d),
        PlayError::VoiceNotAllowed { .. } => ApiError::channel_not_allowed(),
        PlayError::QueueFull { max } => ApiError::new(
            StatusCode::CONFLICT,
            "queue_full",
            format!("The queue is full ({max} tracks)"),
        ),
        PlayError::Gone => ApiError::not_found("The player ended"),
        PlayError::SettingsUnavailable => ApiError::unavailable("Could not read the server settings, try again"),
        PlayError::JamHostOnly { .. } => ApiError::jam_host_only(),
    }
}

/// Where `POST /api/queue/add` puts the tracks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AddPosition {
    /// At the end of the queue (the default).
    #[default]
    End,
    /// Right after the current track, a list in its order ("Add next"). Needs the Control rule in
    /// DJ mode ([`Action::AddNext`]); in a jam, after the shared current track.
    Next,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddBody {
    channel_id: String,
    query: String,
    #[serde(default)]
    position: AddPosition,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Added {
    pub added: usize,
    /// A saved playlist was not queued because this many of its songs are still to play in the
    /// queue (the panel asks before sending it again with `again`). Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub already_queued: Option<usize>,
}

pub async fn add(State(st): State<ApiState>, m: Member, Body(b): Body<AddBody>) -> ApiResult<Json<Added>> {
    let channel = st.own_channel(&m, &b.channel_id)?;
    let query = b.query.trim();
    if query.is_empty() || query.len() > MAX_QUERY {
        return Err(ApiError::invalid("query must be 1-500 characters"));
    }
    let next = b.position == AddPosition::Next;
    st.add_checks(&m, channel, next).await?;
    let mut req = play_request(&m, channel, query);
    req.next = next;
    let played = play::play(st.play_ctx(), req)
        .await
        .map_err(play_error)?;
    Ok(Json(Added {
        added: played.push.added,
        already_queued: None,
    }))
}

impl ApiState {
    /// Everything `/api/queue/add` checks before resolving: the Add permission (DJ mode; `next`:
    /// "Add next", which also needs the Control rule there), the voice channel restriction, the
    /// jam's host-only rule, the per-user add limit and a free bot.
    pub async fn add_checks(&self, m: &Member, channel: u64, next: bool) -> ApiResult<()> {
        self.maintenance_check()?;
        let actor = self.actor(m.guild_id, m.user_id(), Some(channel), false).await?;
        // Fail closed: without the settings the DJ mode cannot be checked.
        let settings = self
            .app
            .store
            .guild_settings(m.guild_id)
            .await
            .map_err(|e| ApiError::internal("could not read the server settings", e))?;
        let action = if next { Action::AddNext } else { Action::Add };
        if let Decision::Deny(d) = can(&actor, action, &settings) {
            return Err(ApiError::deny(d));
        }
        self.check_voice_channel(m.guild_id, channel, actor.is_manager).await?;
        self.jam_edit_check(m.guild_id, channel)?;
        if !self.add_limit.allow(m.user_id()) {
            return Err(ApiError::rate_limited());
        }
        play::precheck(self.play_ctx(), m.guild_id, channel).map_err(play_error)
    }
}

/// The `/play` request of a panel user in `channel`.
pub fn play_request<'a>(m: &Member, channel: u64, query: &'a str) -> PlayRequest<'a> {
    let s = &m.session;
    PlayRequest {
        guild_id: m.guild_id,
        user_id: s.user_id,
        voice_channel_id: channel,
        query,
        requester: Requester {
            id: s.user_id,
            name: Some(s.display_name().to_owned()),
            avatar_url: s.avatar_url.clone(),
        },
        text_channel: None,
        next: false,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveBody {
    channel_id: String,
    uid: String,
    to_index: usize,
}

pub async fn move_track(State(st): State<ApiState>, m: Member, Body(b): Body<MoveBody>) -> ApiResult<StatusCode> {
    let channel = st.own_channel(&m, &b.channel_id)?;
    let uid = parse_uid(&b.uid)?;
    let a = st.allowed(&m, channel, |_| Action::Control).await?;
    if a.player.move_uid(uid, b.to_index).await.map_err(gone)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found("That track is no longer in the queue"))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UidBody {
    channel_id: String,
    uid: String,
}

pub async fn remove(State(st): State<ApiState>, m: Member, Body(b): Body<UidBody>) -> ApiResult<StatusCode> {
    let channel = st.own_channel(&m, &b.channel_id)?;
    let uid = parse_uid(&b.uid)?;
    let user = m.user_id();
    let a = st
        .allowed(&m, channel, |snap| {
            let own = snap
                .and_then(|s| s.upcoming.iter().find(|e| e.uid == uid))
                .is_some_and(|e| e.requester.id == user);
            Action::Remove { own }
        })
        .await?;
    match a.player.remove_uid(uid).await.map_err(gone)? {
        Some(_) => Ok(StatusCode::NO_CONTENT),
        None => Err(ApiError::not_found("That track is no longer in the queue")),
    }
}

pub async fn clear(State(st): State<ApiState>, m: Member, Body(b): Body<ChannelBody>) -> ApiResult<StatusCode> {
    let channel = st.own_channel(&m, &b.channel_id)?;
    let a = st.allowed(&m, channel, |_| Action::Control).await?;
    a.player.clear().await.map_err(gone)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchVerdictBody {
    channel_id: String,
    /// The playing track the vote is for.
    uid: String,
    correct: bool,
}

/// `POST /api/tracks/match-verdict`: say whether the playing closest match is the right song.
/// Anyone listening in the channel may vote; the last vote decides for every server.
pub async fn match_verdict(State(st): State<ApiState>, m: Member, Body(b): Body<MatchVerdictBody>) -> ApiResult<StatusCode> {
    let channel = st.own_channel(&m, &b.channel_id)?;
    let uid = parse_uid(&b.uid)?;
    let a = st.allowed_local(&m, channel, |_| Action::Feedback).await?;
    match a.player.match_verdict(uid, b.correct, m.user_id()).await {
        Ok(Some(_)) => Ok(StatusCode::NO_CONTENT),
        Ok(None) => Err(ApiError::not_found("That song is not playing as a closest match")),
        Err(_) => Err(ApiError::not_found("The player ended")),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackBody {
    channel_id: String,
    uid: String,
    value: Option<Feedback>,
}

pub async fn feedback(State(st): State<ApiState>, m: Member, Body(b): Body<FeedbackBody>) -> ApiResult<StatusCode> {
    if !st.app.config.ai_enabled {
        return Err(ApiError::not_found("AI features are turned off on this bot"));
    }
    let channel = st.own_channel(&m, &b.channel_id)?;
    let uid = parse_uid(&b.uid)?;
    let user = m.user_id();
    // Votes only feed the radio, which needs history.
    if !st.app.store.history_enabled(user).await.unwrap_or(true) {
        return Err(ApiError::history_disabled());
    }
    let a = st.allowed_local(&m, channel, |_| Action::Feedback).await?;
    let snap = a.player.snapshot();
    let entry = snap
        .current
        .iter()
        .chain(snap.upcoming.iter())
        .chain(snap.history.iter())
        .find(|e| e.uid == uid)
        .ok_or_else(|| ApiError::not_found("That track is no longer in the queue"))?;
    st.app
        .store
        .set_feedback(user, &entry.info, b.value)
        .await
        .map_err(|e| ApiError::internal("could not save feedback", e))?;
    let _ = st.events.send(GuildEvent::User(user));
    Ok(StatusCode::NO_CONTENT)
}
