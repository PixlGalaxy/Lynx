//! Deezer client (no key needed): the genres of a track's album, the fallback when MusicBrainz has
//! none for it (Deezer's genres are broad: "Latin Music", "Dance", "Rap/Hip Hop"), and for the
//! radio the artists related to one and their top tracks.
//!
//! A track is only taken when it is the same song: found by ISRC with the same ISRC and artist
//! (Deezer answers an unknown ISRC with some other track), or by search with the same artist and
//! title. Deezer allows 50 requests per 5 seconds per address; requests are spaced under it.

use std::{sync::Arc, time::Duration};

use serde::{de::DeserializeOwned, Deserialize};
use tokio_util::sync::CancellationToken;

use super::{lastfm::LfmTrack, limiter::RateLimiter, ApiError};
use crate::{sources::text::normalize, store::Store};

const BASE: &str = "https://api.deezer.com";
const CACHE_NS: &str = "deezer";
/// Radio suggestions change slowly: kept a day.
const RADIO_TTL: Duration = Duration::from_secs(86_400);
/// Deezer's "quota exceeded" error code: wait and retry.
const QUOTA_CODE: i64 = 4;
const QUOTA_RETRIES: u32 = 2;
const QUOTA_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct Deezer {
    inner: Arc<Inner>,
}

struct Inner {
    http: reqwest::Client,
    store: Store,
    ttl: Duration,
    limiter: RateLimiter,
}

impl Deezer {
    pub fn new(http: reqwest::Client, store: Store, ttl: Duration) -> Self {
        Self {
            inner: Arc::new(Inner {
                http,
                store,
                ttl,
                limiter: RateLimiter::new(Duration::from_millis(120)),
            }),
        }
    }

    /// Raw (tag, weight) of the track's album genres; empty when Deezer does not have the track
    /// (or has no genres for its album).
    pub async fn track_genres(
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
        let mut tags = Vec::new();
        if let Some(album) = self.find_album(isrc, artist, title, c).await? {
            let a: Album = self.get(&format!("{BASE}/album/{album}"), c).await?;
            tags = a.genres.data.iter().flat_map(|g| genre_tags(&g.name)).collect();
        }
        let _ = self.inner.store.cache_put(CACHE_NS, &key, &tags, self.inner.ttl).await;
        Ok(tags)
    }

    /// Top tracks of up to `artists` artists related to `artist` (`per_artist` each), most related
    /// first; score 0..1 by relation and rank. Empty when Deezer does not know the artist.
    pub async fn related_top_tracks(
        &self,
        artist: &str,
        artists: usize,
        per_artist: usize,
        c: &CancellationToken,
    ) -> Result<Vec<LfmTrack>, ApiError> {
        let key = format!("related|{}|{artists}|{per_artist}", normalize(artist));
        if let Ok(Some(hit)) = self.inner.store.cache_get::<Vec<LfmTrack>>(CACHE_NS, &key).await {
            return Ok(hit);
        }
        let mut out = Vec::new();
        if let Some(id) = self.artist_id(artist, c).await? {
            let related: List<ArtistHit> = self
                .get(&format!("{BASE}/artist/{id}/related?limit={artists}"), c)
                .await?;
            let n = related.data.len().max(1) as f64;
            for (i, r) in related.data.iter().take(artists).enumerate() {
                let top: List<Track> = self
                    .get(&format!("{BASE}/artist/{}/top?limit={per_artist}", r.id), c)
                    .await?;
                for (j, t) in top.data.into_iter().take(per_artist).enumerate() {
                    out.push(LfmTrack {
                        artist: t.artist.map(|a| a.name).unwrap_or_else(|| r.name.clone()),
                        title: t.title,
                        duration_ms: (t.duration > 0).then_some(t.duration * 1000),
                        score: (1.0 - i as f64 / n) * (1.0 - 0.15 * j as f64),
                    });
                }
            }
        }
        let _ = self.inner.store.cache_put(CACHE_NS, &key, &out, RADIO_TTL.min(self.inner.ttl)).await;
        Ok(out)
    }

    /// Deezer's chart of genre `chart` (see [`chart_of`]): its most played tracks now, score 0..1
    /// by rank.
    pub async fn genre_chart(&self, chart: u64, limit: usize, c: &CancellationToken) -> Result<Vec<LfmTrack>, ApiError> {
        let key = format!("chart|{chart}|{limit}");
        if let Ok(Some(hit)) = self.inner.store.cache_get::<Vec<LfmTrack>>(CACHE_NS, &key).await {
            return Ok(hit);
        }
        let top: List<Track> = self.get(&format!("{BASE}/chart/{chart}/tracks?limit={limit}"), c).await?;
        let n = top.data.len().max(1) as f64;
        let out: Vec<LfmTrack> = top
            .data
            .into_iter()
            .enumerate()
            .filter_map(|(i, t)| {
                Some(LfmTrack {
                    artist: t.artist?.name,
                    title: t.title,
                    duration_ms: (t.duration > 0).then_some(t.duration * 1000),
                    score: 1.0 - 0.5 * i as f64 / n,
                })
            })
            .collect();
        let _ = self.inner.store.cache_put(CACHE_NS, &key, &out, RADIO_TTL.min(self.inner.ttl)).await;
        Ok(out)
    }

    /// Deezer's id of the artist named `name` (the same name, give or take spelling).
    async fn artist_id(&self, name: &str, c: &CancellationToken) -> Result<Option<u64>, ApiError> {
        let url = reqwest::Url::parse_with_params(&format!("{BASE}/search/artist"), &[("q", name), ("limit", "5")])
            .map_err(|e| ApiError::Api(e.to_string()))?;
        let found: List<ArtistHit> = self.get(url.as_str(), c).await?;
        let wanted = normalize(name);
        Ok(found
            .data
            .iter()
            .find(|a| normalize(&a.name) == wanted)
            .or_else(|| found.data.iter().find(|a| same_artist(&a.name, name)))
            .map(|a| a.id))
    }

    /// The album of the same song on Deezer.
    async fn find_album(
        &self,
        isrc: Option<&str>,
        artist: &str,
        title: &str,
        c: &CancellationToken,
    ) -> Result<Option<u64>, ApiError> {
        if let Some(isrc) = isrc {
            let t: Track = self.get(&format!("{BASE}/track/isrc:{}", isrc.to_ascii_uppercase()), c).await?;
            if t.isrc.eq_ignore_ascii_case(isrc) && t.has_artist(artist) {
                return Ok(t.album.map(|a| a.id));
            }
        }
        if artist.is_empty() || title.is_empty() {
            return Ok(None);
        }
        let url = reqwest::Url::parse_with_params(
            &format!("{BASE}/search"),
            &[("q", format!("{artist} {title}").as_str()), ("limit", "10")],
        )
        .map_err(|e| ApiError::Api(e.to_string()))?;
        let s: Search = self.get(url.as_str(), c).await?;
        Ok(s.data
            .into_iter()
            .find(|t| t.has_artist(artist) && same_title(&t.title, title))
            .and_then(|t| t.album.map(|a| a.id)))
    }

    async fn get<T: DeserializeOwned + Default>(&self, url: &str, c: &CancellationToken) -> Result<T, ApiError> {
        let mut attempt = 0u32;
        loop {
            self.inner.limiter.acquire(c).await.map_err(|_| ApiError::Cancelled)?;
            let req = self
                .inner
                .http
                .get(url)
                // Genre names in English ("Latin Music"), whatever the server's location.
                .header(reqwest::header::ACCEPT_LANGUAGE, "en")
                .timeout(Duration::from_secs(15))
                .send();
            let res = tokio::select! {
                r = req => r.map_err(ApiError::from)?,
                _ = c.cancelled() => return Err(ApiError::Cancelled),
            };
            if !res.status().is_success() {
                return Err(ApiError::Http(format!("Deezer HTTP {}", res.status().as_u16())));
            }
            let v: serde_json::Value = tokio::select! {
                r = res.json() => r.map_err(ApiError::from)?,
                _ = c.cancelled() => return Err(ApiError::Cancelled),
            };
            // Errors come as HTTP 200 with {"error": {"code": n, ...}}; 800 is "no data".
            match v.get("error").and_then(|e| e.get("code")).and_then(|c| c.as_i64()) {
                None => return serde_json::from_value(v).map_err(|_| ApiError::Api("unexpected Deezer response".into())),
                Some(QUOTA_CODE) if attempt < QUOTA_RETRIES => {
                    attempt += 1;
                    tokio::select! {
                        _ = tokio::time::sleep(QUOTA_WAIT) => {}
                        _ = c.cancelled() => return Err(ApiError::Cancelled),
                    }
                }
                Some(QUOTA_CODE) => return Err(ApiError::Http("Deezer quota exceeded".into())),
                Some(_) => return Ok(T::default()),
            }
        }
    }
}

/// Deezer's chart for a canonical genre, only where the chart is that genre (pop, rock, reggaeton,
/// dance...). Finer genres (bachata, dubstep) have none: a broader chart would bring other music.
pub fn chart_of(genre: &str) -> Option<u64> {
    Some(match genre {
        "pop" => 132,
        "hip hop" => 116,
        "reggaeton" => 122,
        "rock" => 152,
        "edm" | "house" => 113,
        "r&b" => 165,
        "alternative" | "indie" => 85,
        "electronic" => 106,
        "folk" => 466,
        "reggae" => 144,
        "jazz" => 129,
        "classical" => 98,
        "soundtrack" => 173,
        "metal" => 464,
        "soul" | "funk" => 169,
        "blues" => 153,
        "cumbia" => 71,
        "children" => 95,
        "latin" => 197,
        "afrobeats" => 2,
        _ => return None,
    })
}

/// Tags of one Deezer genre name: "Rap/Hip Hop" -> rap, hip hop; "Latin Music" -> latin.
fn genre_tags(name: &str) -> Vec<(String, f64)> {
    let name = name.trim();
    let name = name.strip_suffix(" Music").unwrap_or(name);
    name.split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| (s.to_lowercase(), 1.0))
        .collect()
}

/// Same title, give or take a version note: one normalized title starts with the other.
fn same_title(found: &str, wanted: &str) -> bool {
    let (a, b) = (normalize(found), normalize(wanted));
    !a.is_empty() && !b.is_empty() && (a.starts_with(&b) || b.starts_with(&a))
}

fn same_artist(found: &str, wanted: &str) -> bool {
    let (a, b) = (normalize(found), normalize(wanted));
    !a.is_empty() && !b.is_empty() && (a == b || a.contains(&b) || b.contains(&a))
}

#[derive(Deserialize, Default)]
struct Track {
    #[serde(default)]
    title: String,
    #[serde(default)]
    isrc: String,
    #[serde(default)]
    artist: Option<Named>,
    #[serde(default)]
    contributors: Vec<Named>,
    #[serde(default)]
    album: Option<AlbumRef>,
    /// Seconds.
    #[serde(default)]
    duration: u64,
}

impl Track {
    /// The wanted artist is the track's artist or one of its contributors.
    fn has_artist(&self, wanted: &str) -> bool {
        self.artist.iter().chain(&self.contributors).any(|a| same_artist(&a.name, wanted))
    }
}

#[derive(Deserialize, Default)]
struct Named {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize, Default)]
struct AlbumRef {
    id: u64,
}

#[derive(Deserialize, Default)]
struct Search {
    #[serde(default)]
    data: Vec<Track>,
}

#[derive(Deserialize)]
struct List<T> {
    #[serde(default = "Vec::new")]
    data: Vec<T>,
}

impl<T> Default for List<T> {
    fn default() -> Self {
        Self { data: Vec::new() }
    }
}

#[derive(Deserialize, Default)]
struct ArtistHit {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize, Default)]
struct Album {
    #[serde(default)]
    genres: Genres,
}

#[derive(Deserialize, Default)]
struct Genres {
    #[serde(default)]
    data: Vec<Named>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::taxonomy;

    #[test]
    fn deezer_genre_names_become_known_genres() {
        assert_eq!(genre_tags("Rap/Hip Hop"), vec![("rap".into(), 1.0), ("hip hop".into(), 1.0)]);
        assert_eq!(genre_tags("Latin Music"), vec![("latin".into(), 1.0)]);
        for name in ["Pop", "Rap/Hip Hop", "Reggaeton", "Rock", "Dance", "R&B", "Alternative", "Electro", "Latin Music", "Metal", "Jazz", "Dubstep"] {
            let (g, _) = taxonomy::normalize_weighted(&genre_tags(name), 5);
            assert!(!g.is_empty(), "{name} gives no genre");
        }
        let (g, _) = taxonomy::normalize_weighted(&genre_tags("Films/Games"), 5);
        assert!(g.is_empty(), "not a genre: {g:?}");
    }

    #[test]
    fn only_the_same_song_counts() {
        // Deezer answers an unknown ISRC with another track: other ISRC or artist, not taken.
        let t: Track = serde_json::from_str(
            r#"{"title":"Lernt sterben","isrc":"XXXXXXXXXXXX","artist":{"name":"Josef Brustmann"},"album":{"id":1}}"#,
        )
        .unwrap();
        assert!(!t.has_artist("Bad Bunny"));
        let t: Track = serde_json::from_str(
            r#"{"title":"Glide","isrc":"X","artist":{"name":"Various Artists"},"contributors":[{"name":"Stephen Walking"}],"album":{"id":1}}"#,
        )
        .unwrap();
        assert!(t.has_artist("Stephen Walking"), "a contributor counts");
        assert!(same_title("Confundida?", "confundida?"));
        assert!(same_title("Tengo Tu Love (Remix)", "Tengo Tu Love"));
        assert!(!same_title("Lucid Recoil", "Something Else"));
        assert!(!same_artist("KNo1", "Pixl"));
    }

    #[test]
    fn charts_only_for_their_own_genre() {
        assert_eq!(chart_of("reggaeton"), Some(122));
        assert_eq!(chart_of("house"), Some(113));
        assert_eq!(chart_of("bachata"), None);
        assert_eq!(chart_of("dubstep"), None);
        for g in taxonomy::GENRES {
            if let Some(id) = chart_of(g) {
                assert!(id > 0, "{g}");
            }
        }
    }

    /// Live: `cargo test -- --ignored live_deezer --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_deezer_related_artists() {
        let dz0 = Deezer::new(reqwest::Client::new(), Store::open_in_memory().await.unwrap(), Duration::from_secs(60));
        let chart = dz0.genre_chart(122, 10, &CancellationToken::new()).await.unwrap();
        println!("reggaeton chart: {:?}", chart.iter().map(|t| (&t.artist, &t.title)).collect::<Vec<_>>());
        assert!(chart.len() >= 5);
        let store = Store::open_in_memory().await.unwrap();
        let dz = Deezer::new(reqwest::Client::new(), store, Duration::from_secs(60));
        let tracks = dz.related_top_tracks("Noisestorm", 4, 2, &CancellationToken::new()).await.unwrap();
        for t in &tracks {
            println!("{} - {} ({:?} ms) {:.2}", t.artist, t.title, t.duration_ms, t.score);
        }
        assert!(tracks.len() >= 6);
        assert!(tracks.iter().all(|t| t.artist != "Noisestorm"));
        assert!(tracks[0].score >= tracks[tracks.len() - 1].score);
    }

    /// Live: `cargo test -- --ignored live_deezer --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_deezer_album_genres() {
        let store = Store::open_in_memory().await.unwrap();
        let dz = Deezer::new(reqwest::Client::new(), store, Duration::from_secs(60));
        let c = CancellationToken::new();
        let by_isrc = dz.track_genres(Some("QM6MZ2214875"), "Bad Bunny", "Moscow Mule", &c).await.unwrap();
        println!("Moscow Mule: {by_isrc:?}");
        assert!(by_isrc.iter().any(|(t, _)| t == "latin"));
        let by_search = dz.track_genres(None, "Alleh", "confundida?", &c).await.unwrap();
        println!("confundida?: {by_search:?}");
        assert!(!by_search.is_empty());
        let wrong = dz.track_genres(Some("XXXXXXXXXXXX"), "Bad Bunny", "No Existe Esta", &c).await.unwrap();
        assert!(wrong.is_empty(), "{wrong:?}");
    }
}
