//! Background genre tagging: Last.fm (track, then artist) -> MusicBrainz, normalized to the
//! taxonomy. Only real tags count: a track nobody tagged stays without genres, and tags the
//! taxonomy does not know are left out. Ollama is never asked here (it is only for the radio).
//! Never blocks playback; waits on a `Notify` when the queue is empty.

use std::{collections::HashMap, sync::Arc, time::Duration};

use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::{
    lastfm::LastFm,
    musicbrainz::MusicBrainz,
    taxonomy,
    ApiError,
};
use crate::{
    sources::TrackOrigin,
    store::{CatalogTrack, Store, Tag, TagSource},
};

/// Transient failures before a track is given up on.
pub const MAX_ATTEMPTS: u32 = 4;
const BATCH: u32 = 25;
const IDLE_WAIT: Duration = Duration::from_secs(300);
const ERROR_BACKOFF: Duration = Duration::from_secs(30);
/// Pause between tracks so the tagger never takes the whole Last.fm budget from radio jobs.
const PACING: Duration = Duration::from_millis(400);
const MAX_GENRES: usize = 5;

#[derive(Clone)]
pub struct Tagger {
    pub(crate) store: Store,
    pub(crate) lastfm: Option<LastFm>,
    pub(crate) musicbrainz: Option<MusicBrainz>,
    pub(crate) artist_ttl: Duration,
    pub(crate) wake: Arc<Notify>,
}

#[derive(Debug)]
enum TagError {
    Cancelled,
    Api(String),
}

impl From<ApiError> for TagError {
    fn from(e: ApiError) -> Self {
        match e {
            ApiError::Cancelled => Self::Cancelled,
            other => Self::Api(other.to_string()),
        }
    }
}

impl Tagger {
    pub fn is_useful(&self) -> bool {
        self.lastfm.is_some() || self.musicbrainz.is_some()
    }

    pub async fn run(self, stop: CancellationToken) {
        loop {
            let batch = match self.store.pending_tag_tracks(BATCH).await {
                Ok(b) => b,
                Err(e) => {
                    warn!(error = %e, "tag queue read failed");
                    Vec::new()
                }
            };
            if batch.is_empty() {
                tokio::select! {
                    _ = self.wake.notified() => {}
                    _ = tokio::time::sleep(IDLE_WAIT) => {}
                    _ = stop.cancelled() => return,
                }
                continue;
            }
            for t in batch {
                if stop.is_cancelled() {
                    return;
                }
                let pause = match self.tag_one(&t, &stop).await {
                    Ok(tags) => {
                        debug!(track = %t.key, tags = tags.len(), "tagged");
                        if let Err(e) = self.store.write_track_tags(t.id, &tags).await {
                            warn!(error = %e, "write_track_tags failed");
                        }
                        PACING
                    }
                    Err(TagError::Cancelled) => return,
                    Err(TagError::Api(e)) => {
                        debug!(track = %t.key, error = %e, "tagging failed");
                        let _ = self.store.record_tag_failure(t.id, MAX_ATTEMPTS).await;
                        ERROR_BACKOFF
                    }
                };
                tokio::select! {
                    _ = tokio::time::sleep(pause) => {}
                    _ = stop.cancelled() => return,
                }
                if pause == ERROR_BACKOFF {
                    // Re-read the queue: order changed (attempt counts) and the API may be back.
                    break;
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn tag_one_for_test(&self, t: &CatalogTrack, c: &CancellationToken) -> Vec<Tag> {
        self.tag_one(t, c).await.unwrap_or_default()
    }

    async fn tag_one(&self, t: &CatalogTrack, c: &CancellationToken) -> Result<Vec<Tag>, TagError> {
        let (artist, title) = lookup_names(t);
        let mut genres: Genres = HashMap::new();

        // Last.fm failing (down, rate limited, or the key may not call a method) is not the end:
        // MusicBrainz below still tags the track.
        if let Some(lfm) = &self.lastfm {
            if !title.is_empty() && !artist.is_empty() {
                match lfm.track_tags(&artist, &title, c).await {
                    Ok(raw) => {
                        let (g, _) = taxonomy::normalize_weighted(&raw, MAX_GENRES);
                        merge(g, 1.0, TagSource::Lastfm, &mut genres);
                    }
                    Err(ApiError::Cancelled) => return Err(TagError::Cancelled),
                    Err(e) => debug!(error = %e, "Last.fm track tags failed; trying the other sources"),
                }
            }
            if genres.len() < 2 && !artist.is_empty() {
                match self.artist_genres(lfm, &artist, c).await {
                    Ok(g) => merge(g, 0.6, TagSource::Lastfm, &mut genres),
                    Err(TagError::Cancelled) => return Err(TagError::Cancelled),
                    Err(e) => debug!(error = ?e, "Last.fm artist tags failed; trying the other sources"),
                }
            }
        }
        if genres.is_empty() {
            if let Some(mb) = &self.musicbrainz {
                let raw = mb.recording_tags(t.isrc.as_deref(), &artist, &title, c).await?;
                let (g, _) = taxonomy::normalize_weighted(&raw, MAX_GENRES);
                merge(g, 1.0, TagSource::Musicbrainz, &mut genres);
            }
        }
        let weights: HashMap<&'static str, f64> = genres.iter().map(|(g, (w, _))| (*g, *w)).collect();
        Ok(taxonomy::finish(weights, MAX_GENRES)
            .into_iter()
            .map(|(g, w)| Tag {
                tag: g.to_owned(),
                weight: (w * 1000.0).round() / 1000.0,
                source: genres[g].1,
            })
            .collect())
    }

    /// Artist genres, from the `artist_tags` cache when fresh.
    async fn artist_genres(
        &self,
        lfm: &LastFm,
        artist: &str,
        c: &CancellationToken,
    ) -> Result<Vec<(&'static str, f64)>, TagError> {
        if let Ok(Some(cached)) = self.store.artist_tags(artist, self.artist_ttl).await {
            return Ok(cached
                .iter()
                .filter_map(|t| Some((taxonomy::canonical(&t.tag)?, t.weight)))
                .collect());
        }
        let raw = lfm.artist_tags(artist, c).await?;
        let (g, _) = taxonomy::normalize_weighted(&raw, MAX_GENRES);
        let tags: Vec<Tag> = g
            .iter()
            .map(|(g, w)| Tag {
                tag: (*g).into(),
                weight: *w,
                source: TagSource::Lastfm,
            })
            .collect();
        if !tags.is_empty() {
            let _ = self.store.put_artist_tags(artist, &tags).await;
        }
        Ok(g)
    }

}

type Genres = HashMap<&'static str, (f64, TagSource)>;

/// Keep the heaviest weight (and its source) per genre.
fn merge(list: Vec<(&'static str, f64)>, scale: f64, src: TagSource, genres: &mut Genres) {
    for (g, w) in list {
        let e = genres.entry(g).or_insert((0.0, src));
        if w * scale > e.0 {
            *e = (w * scale, src);
        }
    }
}

/// Artist and title to look up. Plain YouTube uploads are often "Artist - Title (Official Video)"
/// on a channel named after the label; Spotify / YouTube Music metadata is already clean.
pub fn lookup_names(t: &CatalogTrack) -> (String, String) {
    let clean_meta = t
        .info
        .as_ref()
        .is_some_and(|i| i.origin.is_catalog() || i.origin == TrackOrigin::YoutubeMusic || i.music.is_some());
    let mut artist = t.artists.first().map(|a| clean_channel(a)).unwrap_or_default();
    let mut title = strip_noise(&t.title);
    if !clean_meta {
        for sep in [" - ", " – ", " — ", " | "] {
            if let Some((a, rest)) = title.split_once(sep) {
                if !a.trim().is_empty() && !rest.trim().is_empty() {
                    artist = clean_channel(a);
                    title = rest.trim().to_owned();
                    break;
                }
            }
        }
    }
    // "Song ft. Someone" -> "Song"
    let lower = title.to_lowercase();
    for marker in [" ft. ", " ft ", " feat. ", " feat ", " featuring ", " prod. "] {
        if let Some(i) = lower.find(marker) {
            title.truncate(i);
            break;
        }
    }
    (artist.trim().to_owned(), title.trim().to_owned())
}

pub fn clean_channel(a: &str) -> String {
    let mut s = a.trim().to_owned();
    for suffix in [" - Topic", "VEVO", "Vevo", " Official", " Oficial"] {
        if let Some(x) = s.strip_suffix(suffix) {
            s = x.trim().to_owned();
        }
    }
    s
}

/// Drop every bracketed group ("(Official Video)", "[Letra]", "(feat. X)").
fn strip_noise(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut depth = 0usize;
    for ch in title.chars() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::test_util::track;

    fn cat(title: &str, artist: &str, origin: TrackOrigin) -> CatalogTrack {
        let mut info = track("x");
        info.origin = origin;
        CatalogTrack {
            id: 1,
            key: "x".into(),
            title: title.into(),
            artists: vec![artist.into()],
            url: String::new(),
            duration_ms: None,
            isrc: None,
            tag_status: crate::store::TagStatus::Pending,
            tag_attempts: 0,
            created_at: 0,
            info: Some(info),
        }
    }

    #[test]
    fn lookup_name_cleaning() {
        let t = cat(
            "Bad Bunny - Tití Me Preguntó (Official Video)",
            "Bad Bunny",
            TrackOrigin::Youtube,
        );
        assert_eq!(lookup_names(&t), ("Bad Bunny".into(), "Tití Me Preguntó".into()));
        let t = cat(
            "Despacito ft. Daddy Yankee [Letra]",
            "LuisFonsiVEVO",
            TrackOrigin::Youtube,
        );
        assert_eq!(lookup_names(&t), ("LuisFonsi".into(), "Despacito".into()));
        let t = cat("Love - Remastered", "The Band - Topic", TrackOrigin::YoutubeMusic);
        assert_eq!(lookup_names(&t), ("The Band".into(), "Love - Remastered".into()));
    }

    #[tokio::test]
    async fn no_sources_yields_failed_status() {
        let store = Store::open_in_memory().await.unwrap();
        let id = store.ensure_track(&track("a")).await.unwrap();
        let tagger = Tagger {
            store: store.clone(),
            lastfm: None,
            musicbrainz: None,
            artist_ttl: Duration::from_secs(60),
            wake: Arc::new(Notify::new()),
        };
        assert!(!tagger.is_useful());
        let t = store.catalog_track(id).await.unwrap().unwrap();
        let tags = tagger.tag_one(&t, &CancellationToken::new()).await.unwrap();
        assert!(tags.is_empty());
    }
}
