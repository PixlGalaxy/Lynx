//! MusicBrainz client (genres): ISRC or a search -> recording -> its genres, else its album's,
//! else its artist's.
//! Strictly 1 request per second and a User-Agent with contact info (from the config).

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::{limiter::RateLimiter, ApiError};
use crate::{sources::text::normalize, store::Store};

const BASE: &str = "https://musicbrainz.org/ws/2";
// v2: results cached before 1.2.0 missed the album and the ISRC tracks.
const CACHE_NS: &str = "musicbrainz2";
/// Album genres count a little less than the recording's own, the artist's less again.
pub(crate) const GROUP_WEIGHT: f64 = 0.8;
pub(crate) const ARTIST_WEIGHT: f64 = 0.6;
/// ISRCs per batch search (`isrc:A OR isrc:B ...`; one search answers up to 100 recordings).
pub const ISRC_BATCH: usize = 25;
/// "Busy" answers retried per request, waiting this long times the attempt (or `Retry-After`).
const BUSY_RETRIES: u32 = 3;
const BUSY_WAIT: Duration = Duration::from_secs(2);
const MAX_BUSY_WAIT: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub struct MusicBrainz {
    inner: Arc<Inner>,
}

struct Inner {
    http: reqwest::Client,
    user_agent: String,
    store: Store,
    ttl: Duration,
    limiter: RateLimiter,
}

impl MusicBrainz {
    /// None when no User-Agent is configured: MusicBrainz is skipped entirely.
    pub fn new(http: reqwest::Client, user_agent: Option<&str>, store: Store, ttl: Duration) -> Option<Self> {
        let ua = user_agent.map(str::trim).filter(|s| !s.is_empty())?;
        // A little over a second, so clock jitter never makes two requests land in the same second.
        let limiter = RateLimiter::new(Duration::from_millis(1100));
        Some(Self {
            inner: Arc::new(Inner {
                http,
                user_agent: ua.to_owned(),
                store,
                ttl,
                limiter,
            }),
        })
    }

    /// Raw (tag, weight 0..1) for a recording: found by ISRC when known, else by search. Its own
    /// genres first; without any, its album's (release group), then its artist's.
    pub async fn recording_tags(
        &self,
        isrc: Option<&str>,
        artist: &str,
        title: &str,
        c: &CancellationToken,
    ) -> Result<Vec<(String, f64)>, ApiError> {
        let key = match isrc {
            Some(i) => format!("isrc|{}", i.to_ascii_uppercase()),
            None => format!("q|{}|{}", normalize(artist), normalize(title)),
        };
        if let Ok(Some(hit)) = self.inner.store.cache_get::<Vec<(String, f64)>>(CACHE_NS, &key).await {
            return Ok(hit);
        }
        let mut recording_id = None;
        if let Some(isrc) = isrc {
            // The ISRC resource takes no `genres` include (HTTP 400): only the recording ids here.
            let r: IsrcResp = self
                .get(&format!("{BASE}/isrc/{}?fmt=json", isrc.to_ascii_uppercase()), c)
                .await?;
            recording_id = r.recordings.into_iter().next().map(|r| r.id);
        }
        if recording_id.is_none() {
            let q = format!(
                "recording:\"{}\" AND artist:\"{}\"",
                lucene_escape(title),
                lucene_escape(artist)
            );
            let url = reqwest::Url::parse_with_params(
                &format!("{BASE}/recording"),
                &[("query", q.as_str()), ("limit", "5"), ("fmt", "json")],
            )
            .map_err(|e| ApiError::Api(e.to_string()))?;
            let r: SearchResp = self.get(url.as_str(), c).await?;
            recording_id = r
                .recordings
                .into_iter()
                .find(|r| r.score.unwrap_or(0) >= 90)
                .map(|r| r.id);
        }
        let mut tags = Vec::new();
        if let Some(id) = recording_id {
            let rec: Recording = self
                .get(&format!("{BASE}/recording/{id}?inc=genres+tags+artist-credits+releases&fmt=json"), c)
                .await?;
            tags = rec.tags();
            if !has_genre(&tags) {
                if let Some(release) = rec.releases.first() {
                    let r: GroupsResp = self
                        .get(&format!("{BASE}/release-group?release={}&inc=genres+tags&fmt=json", release.id), c)
                        .await?;
                    tags = scaled(r.release_groups.first().map(Recording::tags).unwrap_or_default(), GROUP_WEIGHT);
                }
            }
            if !has_genre(&tags) {
                if let Some(aid) = rec.artist_credit.first().map(|a| a.artist.id.clone()) {
                    tags = scaled(self.artist_tags(&aid, c).await?, ARTIST_WEIGHT);
                }
            }
        }
        let _ = self.inner.store.cache_put(CACHE_NS, &key, &tags, self.inner.ttl).await;
        Ok(tags)
    }

    /// The recording (MusicBrainz id) of each ISRC that MusicBrainz knows, with one search per
    /// [`ISRC_BATCH`] ISRCs instead of a lookup each. Keys are upper case.
    pub async fn recordings_by_isrc(
        &self,
        isrcs: &[String],
        c: &CancellationToken,
    ) -> Result<HashMap<String, String>, ApiError> {
        let mut out = HashMap::new();
        for chunk in isrcs.chunks(ISRC_BATCH) {
            let wanted: HashSet<String> = chunk.iter().map(|i| i.to_ascii_uppercase()).collect();
            let q = wanted.iter().map(|i| format!("isrc:{i}")).collect::<Vec<_>>().join(" OR ");
            let url = reqwest::Url::parse_with_params(
                &format!("{BASE}/recording"),
                &[("query", q.as_str()), ("limit", "100"), ("fmt", "json")],
            )
            .map_err(|e| ApiError::Api(e.to_string()))?;
            let r: IsrcSearchResp = self.get(url.as_str(), c).await?;
            for rec in r.recordings {
                for isrc in rec.isrcs {
                    let isrc = isrc.to_ascii_uppercase();
                    if wanted.contains(&isrc) {
                        out.entry(isrc).or_insert_with(|| rec.id.clone());
                    }
                }
            }
        }
        Ok(out)
    }

    /// Raw tags of a track found earlier by its ISRC (see [`Self::remember_isrc`]).
    pub async fn cached_isrc(&self, isrc: &str) -> Option<Vec<(String, f64)>> {
        let key = format!("isrc|{}", isrc.to_ascii_uppercase());
        self.inner.store.cache_get::<Vec<(String, f64)>>(CACHE_NS, &key).await.ok().flatten()
    }

    /// Keep the raw tags found for an ISRC another way (ListenBrainz), as `recording_tags` would.
    pub async fn remember_isrc(&self, isrc: &str, tags: &[(String, f64)]) {
        let key = format!("isrc|{}", isrc.to_ascii_uppercase());
        let _ = self.inner.store.cache_put(CACHE_NS, &key, &tags, self.inner.ttl).await;
    }

    /// An artist's raw tags, cached (many tracks share an artist).
    async fn artist_tags(&self, id: &str, c: &CancellationToken) -> Result<Vec<(String, f64)>, ApiError> {
        let key = format!("artist|{id}");
        if let Ok(Some(hit)) = self.inner.store.cache_get::<Vec<(String, f64)>>(CACHE_NS, &key).await {
            return Ok(hit);
        }
        let a: Recording = self.get(&format!("{BASE}/artist/{id}?inc=genres+tags&fmt=json"), c).await?;
        let tags = a.tags();
        let _ = self.inner.store.cache_put(CACHE_NS, &key, &tags, self.inner.ttl).await;
        Ok(tags)
    }

    /// One request, at most 1 per second. "Busy" (503: MusicBrainz sheds load) is retried a
    /// few times before the track counts it as a failure.
    async fn get<T: DeserializeOwned + Default>(&self, url: &str, c: &CancellationToken) -> Result<T, ApiError> {
        let mut attempt = 0u32;
        loop {
            self.inner.limiter.acquire(c).await.map_err(|_| ApiError::Cancelled)?;
            let req = self
                .inner
                .http
                .get(url)
                .header(reqwest::header::USER_AGENT, &self.inner.user_agent)
                .timeout(Duration::from_secs(15))
                .send();
            let res = tokio::select! {
                r = req => r.map_err(ApiError::from)?,
                _ = c.cancelled() => return Err(ApiError::Cancelled),
            };
            match res.status().as_u16() {
                404 => return Ok(T::default()),
                200..=299 => {
                    return tokio::select! {
                        r = res.json::<T>() => r.map_err(ApiError::from),
                        _ = c.cancelled() => Err(ApiError::Cancelled),
                    };
                }
                503 if attempt < BUSY_RETRIES => {
                    attempt += 1;
                    let wait = retry_after(&res).unwrap_or(BUSY_WAIT * attempt).min(MAX_BUSY_WAIT);
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {}
                        _ = c.cancelled() => return Err(ApiError::Cancelled),
                    }
                }
                s => return Err(ApiError::Http(format!("MusicBrainz HTTP {s}"))),
            }
        }
    }
}

/// Some tag names a known genre.
pub(crate) fn has_genre(tags: &[(String, f64)]) -> bool {
    tags
        .iter()
        .any(|(t, _)| matches!(super::taxonomy::normalize_tag(t), super::taxonomy::TagMatch::Genres(g) if !g.is_empty()))
}

pub(crate) fn scaled(tags: Vec<(String, f64)>, by: f64) -> Vec<(String, f64)> {
    tags.into_iter().map(|(t, w)| (t, w * by)).collect()
}

fn retry_after(res: &reqwest::Response) -> Option<Duration> {
    let secs = res.headers().get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim().parse().ok()?;
    Some(Duration::from_secs(secs))
}

fn lucene_escape(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, '"' | '\\')).collect()
}

#[derive(Deserialize, Default)]
struct IsrcResp {
    #[serde(default)]
    recordings: Vec<Recording>,
}

#[derive(Deserialize, Default)]
struct SearchResp {
    #[serde(default)]
    recordings: Vec<SearchHit>,
}

#[derive(Deserialize, Default)]
struct IsrcSearchResp {
    #[serde(default)]
    recordings: Vec<IsrcHit>,
}

#[derive(Deserialize)]
struct IsrcHit {
    id: String,
    #[serde(default)]
    isrcs: Vec<String>,
}

#[derive(Deserialize)]
struct SearchHit {
    id: String,
    score: Option<u32>,
}

#[derive(Deserialize, Serialize, Default)]
struct Recording {
    #[serde(default)]
    id: String,
    #[serde(default)]
    genres: Vec<MbTag>,
    #[serde(default)]
    tags: Vec<MbTag>,
    #[serde(default, rename = "artist-credit")]
    artist_credit: Vec<ArtistCredit>,
    #[serde(default)]
    releases: Vec<ReleaseRef>,
}

#[derive(Deserialize, Serialize)]
struct ReleaseRef {
    id: String,
}

#[derive(Deserialize, Default)]
struct GroupsResp {
    #[serde(default, rename = "release-groups")]
    release_groups: Vec<Recording>,
}

#[derive(Deserialize, Serialize)]
struct ArtistCredit {
    artist: ArtistRef,
}

#[derive(Deserialize, Serialize)]
struct ArtistRef {
    id: String,
}

#[derive(Deserialize, Serialize, Clone)]
struct MbTag {
    name: String,
    #[serde(default)]
    count: i64,
}

impl Recording {
    /// Genres first (curated), then folksonomy tags; weights relative to the top count.
    fn tags(&self) -> Vec<(String, f64)> {
        let all: Vec<&MbTag> = self
            .genres
            .iter()
            .chain(self.tags.iter())
            .filter(|t| t.count > 0)
            .collect();
        let top = all.iter().map(|t| t.count).max().unwrap_or(1).max(1) as f64;
        all.into_iter()
            .map(|t| (t.name.clone(), (t.count as f64 / top).clamp(0.1, 1.0)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn disabled_without_user_agent() {
        let store = Store::open_in_memory().await.unwrap();
        let http = reqwest::Client::new();
        assert!(MusicBrainz::new(http.clone(), None, store.clone(), Duration::ZERO).is_none());
        assert!(MusicBrainz::new(http.clone(), Some("  "), store.clone(), Duration::ZERO).is_none());
        assert!(MusicBrainz::new(http, Some("Lynx/1.0 (x@example.com)"), store, Duration::ZERO).is_some());
    }

    #[test]
    fn recording_tags_weighting() {
        let r: Recording = serde_json::from_str(
            r#"{"id":"x","genres":[{"name":"reggaeton","count":4}],"tags":[{"name":"latin","count":2},{"name":"z","count":0}]}"#,
        )
        .unwrap();
        assert_eq!(r.tags(), vec![("reggaeton".into(), 1.0), ("latin".into(), 0.5)]);
    }

    #[test]
    fn album_genres_are_read_and_weighted_below_the_recording() {
        let r: GroupsResp = serde_json::from_str(
            r#"{"release-groups":[{"id":"g","genres":[{"name":"reggaeton","count":2},{"name":"hip hop","count":1}]}]}"#,
        )
        .unwrap();
        let tags = scaled(r.release_groups[0].tags(), GROUP_WEIGHT);
        assert_eq!(tags, vec![("reggaeton".into(), 0.8), ("hip hop".into(), 0.4)]);
        assert!(has_genre(&tags));
        assert!(!has_genre(&[("2010s".into(), 1.0), ("seen live".into(), 1.0)]));
    }

    /// Live: MEMORIAS (Mora, Jhayco) has no genres of its own, only on its album; found by ISRC
    /// (whose resource refuses a `genres` include). `cargo test -- --ignored live_musicbrainz --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_musicbrainz_album_genres_by_isrc() {
        let store = Store::open_in_memory().await.unwrap();
        let mb = MusicBrainz::new(reqwest::Client::new(), Some("Lynx/1.2 (test)"), store, Duration::from_secs(60)).unwrap();
        let c = CancellationToken::new();
        let tags = mb.recording_tags(Some("QM4TX2252943"), "Mora", "MEMORIAS", &c).await.unwrap();
        println!("{tags:?}");
        assert!(tags.iter().any(|(t, _)| t == "reggaeton"));
        let tags = mb.recording_tags(None, "Chase Atlantic", "Meddle About", &c).await.unwrap();
        println!("{tags:?}");
        assert!(has_genre(&tags));
    }
}
