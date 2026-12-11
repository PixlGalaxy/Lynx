//! ListenBrainz client (optional: `LISTENBRAINZ_TOKEN`, a free account's user token). Genres: the
//! MusicBrainz tags of many recordings at once (each one's own, its album's and its artists'), so
//! a playlist is tagged with a few requests instead of several per track. Radio: tracks of an
//! artist and of similar artists (LB Radio).
//!
//! ListenBrainz allows 30 requests per 10 seconds per token; requests are spaced to stay under it.

use std::{collections::HashMap, sync::Arc, time::Duration};

use serde::{de::DeserializeOwned, Deserialize};
use tokio_util::sync::CancellationToken;

use super::{
    lastfm::LfmTrack,
    limiter::RateLimiter,
    musicbrainz::{has_genre, scaled, ARTIST_WEIGHT, GROUP_WEIGHT},
    ApiError,
};

const BASE: &str = "https://api.listenbrainz.org/1";
/// Recordings per metadata request (their ids go in the URL).
pub const BATCH: usize = 25;
/// "Too many requests" answers retried per request.
const BUSY_RETRIES: u32 = 2;
const MAX_BUSY_WAIT: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub struct ListenBrainz {
    inner: Arc<Inner>,
}

struct Inner {
    http: reqwest::Client,
    token: String,
    limiter: RateLimiter,
}

impl ListenBrainz {
    /// None without a token: ListenBrainz is skipped.
    pub fn new(http: reqwest::Client, token: Option<&str>) -> Option<Self> {
        let token = token.map(str::trim).filter(|t| !t.is_empty())?;
        Some(Self {
            inner: Arc::new(Inner {
                http,
                token: token.to_owned(),
                limiter: RateLimiter::new(Duration::from_millis(350)),
            }),
        })
    }

    /// Raw (tag, weight 0..1) of each recording (MusicBrainz id) ListenBrainz has tags for: its
    /// own; without a genre among them, its album's (weighted lower); else its artists'.
    pub async fn recording_tags(
        &self,
        mbids: &[String],
        c: &CancellationToken,
    ) -> Result<HashMap<String, Vec<(String, f64)>>, ApiError> {
        let mut out = HashMap::new();
        for chunk in mbids.chunks(BATCH) {
            let url = format!("{BASE}/metadata/recording/?recording_mbids={}&inc=tag", chunk.join(","));
            let meta: HashMap<String, Meta> = self.get(&url, c).await?;
            for (id, m) in meta {
                let tags = m.tag.best();
                if !tags.is_empty() {
                    out.insert(id, tags);
                }
            }
        }
        Ok(out)
    }

    /// LB Radio for an artist ("medium" mode: the artist and similar ones, popular tracks first
    /// mixed with less known ones). Score 0..1 by position. Empty when ListenBrainz does not know
    /// the artist.
    pub async fn artist_radio(&self, artist: &str, c: &CancellationToken) -> Result<Vec<LfmTrack>, ApiError> {
        self.radio("artist", artist, "medium", c).await
    }

    /// LB Radio for a tag (MusicBrainz genre name). "easy" mode: tracks most tagged with it,
    /// which stay in the genre (harder modes wander off).
    pub async fn tag_radio(&self, tag: &str, c: &CancellationToken) -> Result<Vec<LfmTrack>, ApiError> {
        self.radio("tag", tag, "easy", c).await
    }

    async fn radio(&self, kind: &str, value: &str, mode: &str, c: &CancellationToken) -> Result<Vec<LfmTrack>, ApiError> {
        // The prompt syntax uses parentheses and colons; a name may not.
        let name: String = value
            .chars()
            .map(|ch| if matches!(ch, '(' | ')' | ':' | '#') { ' ' } else { ch })
            .collect();
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        if name.is_empty() {
            return Ok(Vec::new());
        }
        let url = reqwest::Url::parse_with_params(
            &format!("{BASE}/explore/lb-radio"),
            &[("prompt", format!("{kind}:({name})").as_str()), ("mode", mode)],
        )
        .map_err(|e| ApiError::Api(e.to_string()))?;
        let Some(r): Option<RadioResp> = self.fetch(url.as_str(), c).await? else {
            return Ok(Vec::new());
        };
        let tracks = r.payload.jspf.playlist.track;
        let n = tracks.len().max(1) as f64;
        Ok(tracks
            .into_iter()
            .enumerate()
            .filter(|(_, t)| !t.creator.is_empty() && !t.title.is_empty())
            .map(|(i, t)| LfmTrack {
                artist: t.creator,
                title: t.title,
                duration_ms: t.duration.filter(|d| *d > 0),
                score: 1.0 - 0.5 * i as f64 / n,
            })
            .collect())
    }

    async fn get<T: DeserializeOwned>(&self, url: &str, c: &CancellationToken) -> Result<T, ApiError> {
        self.fetch(url, c)
            .await?
            .ok_or_else(|| ApiError::Http("ListenBrainz: not found".into()))
    }

    /// One request; None when ListenBrainz answers 400 / 404 (an artist or recording it does not
    /// know).
    async fn fetch<T: DeserializeOwned>(&self, url: &str, c: &CancellationToken) -> Result<Option<T>, ApiError> {
        let mut attempt = 0u32;
        loop {
            self.inner.limiter.acquire(c).await.map_err(|_| ApiError::Cancelled)?;
            let req = self
                .inner
                .http
                .get(url)
                .header(reqwest::header::AUTHORIZATION, format!("Token {}", self.inner.token))
                .timeout(Duration::from_secs(20))
                .send();
            let res = tokio::select! {
                r = req => r.map_err(ApiError::from)?,
                _ = c.cancelled() => return Err(ApiError::Cancelled),
            };
            match res.status().as_u16() {
                200..=299 => {
                    return tokio::select! {
                        r = res.json::<T>() => r.map(Some).map_err(ApiError::from),
                        _ = c.cancelled() => Err(ApiError::Cancelled),
                    };
                }
                400 | 404 => return Ok(None),
                429 if attempt < BUSY_RETRIES => {
                    attempt += 1;
                    let wait = reset_in(&res).unwrap_or(Duration::from_secs(5)).min(MAX_BUSY_WAIT);
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {}
                        _ = c.cancelled() => return Err(ApiError::Cancelled),
                    }
                }
                401 => return Err(ApiError::Api("ListenBrainz refused the token (LISTENBRAINZ_TOKEN)".into())),
                s => return Err(ApiError::Http(format!("ListenBrainz HTTP {s}"))),
            }
        }
    }
}

/// Seconds until the rate limit window resets (`X-RateLimit-Reset-In`).
fn reset_in(res: &reqwest::Response) -> Option<Duration> {
    let secs: u64 = res.headers().get("x-ratelimit-reset-in")?.to_str().ok()?.trim().parse().ok()?;
    Some(Duration::from_secs(secs + 1))
}

#[derive(Deserialize, Default)]
struct RadioResp {
    #[serde(default)]
    payload: RadioPayload,
}

#[derive(Deserialize, Default)]
struct RadioPayload {
    #[serde(default)]
    jspf: Jspf,
}

#[derive(Deserialize, Default)]
struct Jspf {
    #[serde(default)]
    playlist: JspfPlaylist,
}

#[derive(Deserialize, Default)]
struct JspfPlaylist {
    #[serde(default)]
    track: Vec<JspfTrack>,
}

#[derive(Deserialize, Default)]
struct JspfTrack {
    #[serde(default)]
    creator: String,
    #[serde(default)]
    title: String,
    /// Milliseconds.
    #[serde(default)]
    duration: Option<u64>,
}

#[derive(Deserialize, Default)]
struct Meta {
    #[serde(default)]
    tag: Tags,
}

#[derive(Deserialize, Default)]
struct Tags {
    #[serde(default)]
    recording: Vec<LbTag>,
    #[serde(default)]
    release_group: Vec<LbTag>,
    #[serde(default)]
    artist: Vec<LbTag>,
}

#[derive(Deserialize)]
struct LbTag {
    tag: String,
    #[serde(default)]
    count: i64,
}

impl Tags {
    /// The recording's own tags; without a genre, its album's; else its artists'.
    fn best(&self) -> Vec<(String, f64)> {
        let own = relative(&self.recording);
        if has_genre(&own) {
            return own;
        }
        let album = scaled(relative(&self.release_group), GROUP_WEIGHT);
        if has_genre(&album) {
            return album;
        }
        let artist = scaled(relative(&self.artist), ARTIST_WEIGHT);
        if has_genre(&artist) {
            return artist;
        }
        own
    }
}

/// Weights relative to the top count; a tag listed twice (two artists) keeps its higher count.
fn relative(tags: &[LbTag]) -> Vec<(String, f64)> {
    let mut best: Vec<(&str, i64)> = Vec::new();
    for t in tags.iter().filter(|t| t.count > 0) {
        match best.iter_mut().find(|(name, _)| *name == t.tag) {
            Some(e) => e.1 = e.1.max(t.count),
            None => best.push((&t.tag, t.count)),
        }
    }
    let top = best.iter().map(|(_, n)| *n).max().unwrap_or(1).max(1) as f64;
    best.into_iter()
        .map(|(name, n)| (name.to_owned(), (n as f64 / top).clamp(0.1, 1.0)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_without_token() {
        let http = reqwest::Client::new();
        assert!(ListenBrainz::new(http.clone(), None).is_none());
        assert!(ListenBrainz::new(http.clone(), Some("  ")).is_none());
        assert!(ListenBrainz::new(http, Some("abc")).is_some());
    }

    /// The shape ListenBrainz answers (MEMORIAS: no own tags, album and two artists).
    #[test]
    fn album_genres_when_the_recording_has_none() {
        let meta: HashMap<String, Meta> = serde_json::from_str(
            r#"{"c929": {"recording": {"name": "MEMORIAS"}, "tag": {
                "artist": [{"artist_mbid": "a", "count": 4, "tag": "reggaeton"}, {"artist_mbid": "b", "count": 3, "tag": "reggaeton"}],
                "recording": [],
                "release_group": [{"count": 1, "tag": "hip hop"}, {"count": 2, "tag": "reggaeton"}]}}}"#,
        )
        .unwrap();
        assert_eq!(
            meta["c929"].tag.best(),
            vec![("hip hop".into(), 0.4), ("reggaeton".into(), 0.8)]
        );
        // Only the artists tagged: their genres, a tag on two artists counted once.
        let only_artist = Tags {
            artist: vec![
                LbTag { tag: "reggaeton".into(), count: 4 },
                LbTag { tag: "reggaeton".into(), count: 3 },
                LbTag { tag: "latin".into(), count: 2 },
            ],
            ..Tags::default()
        };
        assert_eq!(only_artist.best(), vec![("reggaeton".into(), 0.6), ("latin".into(), 0.3)]);
        assert!(Tags::default().best().is_empty());
    }

    /// Live: `LISTENBRAINZ_TOKEN=... cargo test -- --ignored live_listenbrainz --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_listenbrainz_artist_radio() {
        let token = std::env::var("LISTENBRAINZ_TOKEN").expect("LISTENBRAINZ_TOKEN");
        let lb = ListenBrainz::new(reqwest::Client::new(), Some(&token)).unwrap();
        let c = CancellationToken::new();
        let tracks = lb.artist_radio("Noisestorm", &c).await.unwrap();
        for t in tracks.iter().take(10) {
            println!("{} - {} ({:?} ms) {:.2}", t.artist, t.title, t.duration_ms, t.score);
        }
        assert!(tracks.len() >= 10);
        assert!(lb.artist_radio("zzqx no such artist qqzz", &c).await.unwrap().is_empty());
        let bachata = lb.tag_radio("bachata", &c).await.unwrap();
        println!("bachata: {:?}", bachata.iter().take(5).map(|t| (&t.artist, &t.title)).collect::<Vec<_>>());
        assert!(bachata.len() >= 10);
    }

    /// Live: `LISTENBRAINZ_TOKEN=... cargo test -- --ignored live_listenbrainz --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_listenbrainz_batch_tags() {
        let token = std::env::var("LISTENBRAINZ_TOKEN").expect("LISTENBRAINZ_TOKEN");
        let lb = ListenBrainz::new(reqwest::Client::new(), Some(&token)).unwrap();
        let ids = vec![
            "c9293bac-4757-4431-9b9f-536c9f74f315".to_owned(), // MEMORIAS
            "2859c10c-5893-4a8c-9819-9d77cd83d036".to_owned(), // Confundida? (no tags)
        ];
        let tags = lb.recording_tags(&ids, &CancellationToken::new()).await.unwrap();
        println!("{tags:?}");
        assert!(tags[&ids[0]].iter().any(|(t, _)| t == "reggaeton"));
        assert!(!tags.contains_key(&ids[1]));
    }
}
