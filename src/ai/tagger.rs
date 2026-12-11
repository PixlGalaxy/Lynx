//! Background genre tagging: Last.fm (track, then artist) -> MusicBrainz (many tracks at once
//! through ListenBrainz when its token is set) -> Deezer, normalized to the taxonomy. Only real tags count: a track nobody tagged stays without genres, and tags the
//! taxonomy does not know are left out. Ollama is never asked here (it is only for the radio).
//! Never blocks playback; waits on a `Notify` when the queue is empty.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use tokio::sync::{broadcast, Notify};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::{
    deezer::Deezer,
    lastfm::LastFm,
    listenbrainz::ListenBrainz,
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
/// Tracks tagged together (MusicBrainz and ListenBrainz answer for all of them in a few requests).
const BATCH: u32 = 25;
const IDLE_WAIT: Duration = Duration::from_secs(300);
const ERROR_BACKOFF: Duration = Duration::from_secs(30);
/// Pause between batches so the tagger never takes the whole API budget from radio jobs.
const PACING: Duration = Duration::from_millis(400);
const MAX_GENRES: usize = 5;

#[derive(Clone)]
pub struct Tagger {
    pub(crate) store: Store,
    pub(crate) lastfm: Option<LastFm>,
    pub(crate) musicbrainz: Option<MusicBrainz>,
    pub(crate) listenbrainz: Option<ListenBrainz>,
    pub(crate) deezer: Option<Deezer>,
    pub(crate) artist_ttl: Duration,
    pub(crate) wake: Arc<Notify>,
    /// Told the key of each track that got genres.
    pub(crate) tagged: Option<broadcast::Sender<String>>,
}

/// The tagging was stopped.
struct Cancelled;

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
        self.lastfm.is_some() || self.musicbrainz.is_some() || self.deezer.is_some()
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
            let Ok(results) = self.tag_batch(&batch, &stop).await else { return };
            let mut failed = false;
            for (t, r) in batch.iter().zip(results) {
                match r {
                    Ok(tags) => {
                        debug!(track = %t.key, tags = tags.len(), "tagged");
                        match self.store.write_track_tags(t.id, &tags).await {
                            Ok(()) if !tags.is_empty() => {
                                if let Some(tx) = &self.tagged {
                                    let _ = tx.send(t.key.clone());
                                }
                            }
                            Ok(()) => {}
                            Err(e) => warn!(error = %e, "write_track_tags failed"),
                        }
                    }
                    Err(e) => {
                        debug!(track = %t.key, error = %e, "tagging failed");
                        let _ = self.store.record_tag_failure(t.id, MAX_ATTEMPTS).await;
                        failed = true;
                    }
                }
            }
            // After a failure the API may need a moment; the queue is read again either way
            // (attempt counts changed the order).
            let pause = if failed { ERROR_BACKOFF } else { PACING };
            tokio::select! {
                _ = tokio::time::sleep(pause) => {}
                _ = stop.cancelled() => return,
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn tag_one_for_test(&self, t: &CatalogTrack, c: &CancellationToken) -> Vec<Tag> {
        match self.tag_batch(std::slice::from_ref(t), c).await {
            Ok(mut r) => r.pop().and_then(Result::ok).unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    /// Genres of each track of `batch`: Last.fm; then MusicBrainz, through ListenBrainz for many
    /// tracks at once (by ISRC) when it is set up, else track by track; then Deezer for the
    /// tracks still without any. Per track: its tags, or the error that kept it from any (a
    /// track no source knows gets no tags, not an error). Err only when cancelled.
    async fn tag_batch(
        &self,
        batch: &[CatalogTrack],
        c: &CancellationToken,
    ) -> Result<Vec<Result<Vec<Tag>, String>>, Cancelled> {
        let mut work: Vec<Work> = batch
            .iter()
            .map(|t| {
                let (artist, title) = lookup_names(t);
                Work {
                    artist,
                    title,
                    isrc: t.isrc.clone().filter(|i| !i.is_empty()),
                    genres: HashMap::new(),
                    error: None,
                    mb_done: false,
                }
            })
            .collect();

        // Last.fm failing (down, rate limited, or the key may not call a method) is not the
        // end: the sources below still tag the track.
        if let Some(lfm) = &self.lastfm {
            for w in work.iter_mut() {
                if !w.title.is_empty() && !w.artist.is_empty() {
                    match lfm.track_tags(&w.artist, &w.title, c).await {
                        Ok(raw) => merge_raw(&raw, TagSource::Lastfm, &mut w.genres),
                        Err(ApiError::Cancelled) => return Err(Cancelled),
                        Err(e) => debug!(error = %e, "Last.fm track tags failed; trying the other sources"),
                    }
                }
                if w.genres.len() < 2 && !w.artist.is_empty() {
                    match self.artist_genres(lfm, &w.artist, c).await {
                        Ok(g) => merge(g, 0.6, TagSource::Lastfm, &mut w.genres),
                        Err(TagError::Cancelled) => return Err(Cancelled),
                        Err(e) => debug!(error = ?e, "Last.fm artist tags failed; trying the other sources"),
                    }
                }
            }
        }

        if let (Some(mb), Some(lb)) = (&self.musicbrainz, &self.listenbrainz) {
            self.musicbrainz_in_bulk(mb, lb, &mut work, c).await?;
        }
        if let Some(mb) = &self.musicbrainz {
            for w in work.iter_mut().filter(|w| w.genres.is_empty() && !w.mb_done) {
                match mb.recording_tags(w.isrc.as_deref(), &w.artist, &w.title, c).await {
                    Ok(raw) => merge_raw(&raw, TagSource::Musicbrainz, &mut w.genres),
                    Err(ApiError::Cancelled) => return Err(Cancelled),
                    Err(e) => w.error = Some(e.to_string()),
                }
            }
        }
        if let Some(dz) = &self.deezer {
            let mut found = 0;
            for w in work.iter_mut().filter(|w| w.genres.is_empty()) {
                match dz.track_genres(w.isrc.as_deref(), &w.artist, &w.title, c).await {
                    Ok(raw) => {
                        merge_raw(&raw, TagSource::Deezer, &mut w.genres);
                        found += usize::from(!w.genres.is_empty());
                    }
                    Err(ApiError::Cancelled) => return Err(Cancelled),
                    Err(e) => {
                        w.error.get_or_insert_with(|| e.to_string());
                    }
                }
            }
            if found > 0 {
                debug!(tracks = found, "genres from Deezer");
            }
        }
        Ok(work.into_iter().map(Work::result).collect())
    }

    /// MusicBrainz for many tracks at once: their recordings by ISRC (one search per 25), then
    /// all their genres from ListenBrainz in one request. A track found this way is done with
    /// MusicBrainz (with or without genres); the others (no ISRC, an ISRC MusicBrainz does not
    /// know, a failed request) are looked up one by one afterwards.
    async fn musicbrainz_in_bulk(
        &self,
        mb: &MusicBrainz,
        lb: &ListenBrainz,
        work: &mut [Work],
        c: &CancellationToken,
    ) -> Result<(), Cancelled> {
        let mut isrcs = Vec::new();
        for w in work.iter_mut().filter(|w| w.genres.is_empty()) {
            let Some(isrc) = w.isrc.clone() else { continue };
            match mb.cached_isrc(&isrc).await {
                Some(raw) => {
                    merge_raw(&raw, TagSource::Musicbrainz, &mut w.genres);
                    w.mb_done = true;
                }
                None => isrcs.push(isrc),
            }
        }
        if isrcs.is_empty() {
            return Ok(());
        }
        let ids = match mb.recordings_by_isrc(&isrcs, c).await {
            Ok(ids) => ids,
            Err(ApiError::Cancelled) => return Err(Cancelled),
            Err(e) => {
                debug!(error = %e, "MusicBrainz ISRC search failed; tracks are looked up one by one");
                return Ok(());
            }
        };
        let mbids: Vec<String> = ids.values().cloned().collect::<HashSet<_>>().into_iter().collect();
        let tags = match lb.recording_tags(&mbids, c).await {
            Ok(t) => t,
            Err(ApiError::Cancelled) => return Err(Cancelled),
            Err(e) => {
                debug!(error = %e, "ListenBrainz tags failed; tracks are looked up one by one");
                return Ok(());
            }
        };
        let mut tagged = 0;
        for w in work.iter_mut().filter(|w| w.genres.is_empty() && !w.mb_done) {
            let Some(isrc) = &w.isrc else { continue };
            let Some(id) = ids.get(&isrc.to_ascii_uppercase()) else { continue };
            let raw = tags.get(id).cloned().unwrap_or_default();
            mb.remember_isrc(isrc, &raw).await;
            merge_raw(&raw, TagSource::Musicbrainz, &mut w.genres);
            tagged += usize::from(!w.genres.is_empty());
            w.mb_done = true;
        }
        debug!(
            isrcs = isrcs.len(),
            found = ids.len(),
            tagged,
            "genres from MusicBrainz in bulk (ListenBrainz)"
        );
        Ok(())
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

/// A track being tagged by `tag_batch`.
struct Work {
    artist: String,
    title: String,
    isrc: Option<String>,
    genres: Genres,
    /// The last source error, kept when no source gave genres (the track is tried again later).
    error: Option<String>,
    /// MusicBrainz answered for it already (in bulk): no lookup of its own.
    mb_done: bool,
}

impl Work {
    fn result(self) -> Result<Vec<Tag>, String> {
        if self.genres.is_empty() {
            if let Some(e) = self.error {
                return Err(e);
            }
        }
        let weights: HashMap<&'static str, f64> = self.genres.iter().map(|(g, (w, _))| (*g, *w)).collect();
        Ok(taxonomy::finish(weights, MAX_GENRES)
            .into_iter()
            .map(|(g, w)| Tag {
                tag: g.to_owned(),
                weight: (w * 1000.0).round() / 1000.0,
                source: self.genres[g].1,
            })
            .collect())
    }
}

/// Raw tags of one source, normalized to the taxonomy, into `genres`.
fn merge_raw(raw: &[(String, f64)], src: TagSource, genres: &mut Genres) {
    let (g, _) = taxonomy::normalize_weighted(raw, MAX_GENRES);
    merge(g, 1.0, src, genres);
}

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
            listenbrainz: None,
            deezer: None,
            artist_ttl: Duration::from_secs(60),
            wake: Arc::new(Notify::new()),
            tagged: None,
        };
        assert!(!tagger.is_useful());
        let t = store.catalog_track(id).await.unwrap().unwrap();
        let tags = tagger.tag_one_for_test(&t, &CancellationToken::new()).await;
        assert!(tags.is_empty());
    }

    /// Genres from any source win over another source's failure; a failure without genres is an
    /// error (tried again soon); no genres and no failure is a plain "none found".
    #[test]
    fn a_track_result_keeps_genres_over_errors() {
        let work = |genres: &[(&str, f64)], error: Option<&str>| {
            let mut w = Work {
                artist: "a".into(),
                title: "t".into(),
                isrc: None,
                genres: HashMap::new(),
                error: error.map(str::to_owned),
                mb_done: false,
            };
            let raw: Vec<(String, f64)> = genres.iter().map(|(g, x)| ((*g).to_owned(), *x)).collect();
            merge_raw(&raw, TagSource::Deezer, &mut w.genres);
            w
        };
        let tags = work(&[("latin", 1.0)], Some("MusicBrainz HTTP 503")).result().unwrap();
        assert_eq!(tags.len(), 1);
        assert_eq!((tags[0].tag.as_str(), tags[0].source), ("latin", TagSource::Deezer));
        assert_eq!(work(&[], Some("MusicBrainz HTTP 503")).result(), Err("MusicBrainz HTTP 503".into()));
        assert_eq!(work(&[], None).result(), Ok(Vec::new()));
        assert_eq!(work(&[("films", 1.0)], None).result(), Ok(Vec::new()), "not a genre");
    }
}
