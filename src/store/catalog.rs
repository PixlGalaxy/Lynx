//! Global track catalog and genre tags (track and artist level).

use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::{sqlite::SqliteRow, QueryBuilder, Row, Sqlite, SqliteConnection};

use super::{now_secs, Store};
use crate::sources::{TrackInfo, TrackOrigin};

/// Row id in `tracks`.
pub type TrackId = i64;

/// Canonical catalog key: YouTube Music song id (so a music video and its song share a key),
/// else YouTube id, else `isrc:<ISRC>`, else `spotify:<id>`, else `url:<url>`.
pub fn track_key(info: &TrackInfo) -> String {
    if let Some(m) = info.music.as_ref().filter(|m| !m.youtube_id.is_empty()) {
        m.youtube_id.clone()
    } else if let Some(id) = info.youtube_id.as_deref().filter(|s| !s.is_empty()) {
        id.to_owned()
    } else if let Some(isrc) = info.isrc.as_deref().filter(|s| !s.is_empty()) {
        format!("isrc:{}", isrc.to_ascii_uppercase())
    } else if let Some(id) = info.spotify_id.as_deref().filter(|s| !s.is_empty()) {
        format!("spotify:{id}")
    } else {
        format!("url:{}", info.url)
    }
}

/// Lowercase, trimmed, single-spaced artist name used as the `artist_tags` key.
pub fn normalize_artist(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagStatus {
    Pending,
    Done,
    Failed,
}

impl TagStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "done" => Self::Done,
            "failed" => Self::Failed,
            _ => Self::Pending,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagSource {
    Lastfm,
    Musicbrainz,
    Ollama,
    Deezer,
}

impl TagSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Lastfm => "lastfm",
            Self::Musicbrainz => "musicbrainz",
            Self::Ollama => "ollama",
            Self::Deezer => "deezer",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "musicbrainz" => Self::Musicbrainz,
            "ollama" => Self::Ollama,
            "deezer" => Self::Deezer,
            _ => Self::Lastfm,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tag {
    pub tag: String,
    pub weight: f64,
    pub source: TagSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogTrack {
    pub id: TrackId,
    pub key: String,
    pub title: String,
    pub artists: Vec<String>,
    pub url: String,
    pub duration_ms: Option<u64>,
    pub isrc: Option<String>,
    pub tag_status: TagStatus,
    pub tag_attempts: u32,
    pub created_at: i64,
    /// Latest full TrackInfo, to put the track back in a queue.
    #[serde(skip)]
    pub info: Option<TrackInfo>,
}

pub(crate) const CATALOG_COLUMNS: &str =
    "t.id, t.key, t.title, t.artists, t.url, t.duration_ms, t.isrc, t.tag_status, t.tag_attempts, t.created_at, t.info";

pub(crate) type CatalogRow =
    (i64, String, String, String, String, Option<i64>, Option<String>, String, u32, i64, String);

pub(crate) fn catalog_from_row(r: CatalogRow) -> CatalogTrack {
    CatalogTrack {
        id: r.0,
        key: r.1,
        title: r.2,
        artists: serde_json::from_str(&r.3).unwrap_or_default(),
        url: r.4,
        duration_ms: r.5.map(|d| d.max(0) as u64),
        isrc: r.6,
        tag_status: TagStatus::parse(&r.7),
        tag_attempts: r.8,
        created_at: r.9,
        info: serde_json::from_str(&r.10).ok(),
    }
}

/// Number of columns in `CATALOG_COLUMNS`; extra selected columns start at this index.
pub(crate) const CATALOG_COLUMN_COUNT: usize = 11;

/// Decode the leading `CATALOG_COLUMNS` of a row that selects more columns after them.
pub(crate) fn catalog_from_sqlite_row(row: &SqliteRow) -> Result<CatalogTrack> {
    Ok(catalog_from_row((
        row.try_get(0)?,
        row.try_get(1)?,
        row.try_get(2)?,
        row.try_get(3)?,
        row.try_get(4)?,
        row.try_get(5)?,
        row.try_get(6)?,
        row.try_get(7)?,
        row.try_get(8)?,
        row.try_get(9)?,
        row.try_get(10)?,
    )))
}

/// Insert or refresh a catalog entry; returns its id. Title/artists are only overwritten by
/// sources with clean metadata (Spotify, YouTube Music), so a later raw YouTube title never
/// replaces a clean one.
pub(crate) async fn upsert_track(conn: &mut SqliteConnection, info: &TrackInfo) -> Result<TrackId> {
    let clean = info.origin.is_catalog() || info.origin == TrackOrigin::YoutubeMusic || info.music.is_some();
    let (id,): (i64,) = sqlx::query_as(
        "INSERT INTO tracks (key, title, artists, url, duration_ms, isrc, info, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
         ON CONFLICT(key) DO UPDATE SET \
           title = CASE WHEN ?9 THEN excluded.title ELSE title END, \
           artists = CASE WHEN ?9 THEN excluded.artists ELSE artists END, \
           url = excluded.url, \
           duration_ms = COALESCE(excluded.duration_ms, duration_ms), \
           isrc = COALESCE(excluded.isrc, isrc), \
           info = excluded.info \
         RETURNING id",
    )
    .bind(track_key(info))
    .bind(info.display_title())
    .bind(serde_json::to_string(info.display_artists())?)
    .bind(&info.url)
    .bind(info.duration_ms.map(|d| d as i64))
    .bind(info.any_isrc().map(str::to_ascii_uppercase))
    .bind(serde_json::to_string(info)?)
    .bind(now_secs())
    .bind(clean)
    .fetch_one(&mut *conn)
    .await?;
    Ok(id)
}

/// Waits before the next genre round of a track found without any: the round after the first
/// waits 7 days, the one after the second 14; the third round without genres fails the track.
const TAG_ROUND_WAITS: [i64; 2] = [7 * 86_400, 14 * 86_400];

/// A tagging round found no genres (or kept failing): the track waits to be played again after
/// the round's wait, or fails after the last round.
async fn end_tag_round(conn: &mut SqliteConnection, track_id: TrackId) -> Result<TagStatus> {
    let now = now_secs();
    let (status,): (String,) = sqlx::query_as(
        "UPDATE tracks SET tag_rounds = tag_rounds + 1, tag_attempts = 0, tagged_at = ?1, \
           tag_status = CASE WHEN tag_rounds + 1 > ?4 THEN 'failed' ELSE 'pending' END, \
           tag_retry_at = CASE tag_rounds + 1 WHEN 1 THEN ?1 + ?2 WHEN 2 THEN ?1 + ?3 ELSE NULL END \
         WHERE id = ?5 RETURNING tag_status",
    )
    .bind(now)
    .bind(TAG_ROUND_WAITS[0])
    .bind(TAG_ROUND_WAITS[1])
    .bind(TAG_ROUND_WAITS.len() as i64)
    .bind(track_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(TagStatus::parse(&status))
}

pub(crate) async fn lookup_track_id(conn: &mut SqliteConnection, key: &str) -> Result<Option<TrackId>> {
    let row: Option<(i64,)> =
        sqlx::query_as("SELECT id FROM tracks WHERE key = ?").bind(key).fetch_optional(&mut *conn).await?;
    Ok(row.map(|r| r.0))
}

impl Store {
    /// Make sure a track is in the catalog (queued for tagging when new). Returns its id.
    pub async fn ensure_track(&self, info: &TrackInfo) -> Result<TrackId> {
        let mut conn = self.pool().acquire().await?;
        upsert_track(&mut conn, info).await
    }

    pub async fn track_id(&self, key: &str) -> Result<Option<TrackId>> {
        let mut conn = self.pool().acquire().await?;
        lookup_track_id(&mut conn, key).await
    }

    pub async fn catalog_track(&self, id: TrackId) -> Result<Option<CatalogTrack>> {
        let row: Option<CatalogRow> = sqlx::query_as(&format!("SELECT {CATALOG_COLUMNS} FROM tracks t WHERE t.id = ?"))
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
        Ok(row.map(catalog_from_row))
    }

    /// Next tracks waiting for genre tags, least-tried and oldest first (not those waiting to be
    /// played again, see [`Self::retry_tags_if_due`]).
    pub async fn pending_tag_tracks(&self, limit: u32) -> Result<Vec<CatalogTrack>> {
        let rows: Vec<CatalogRow> = sqlx::query_as(&format!(
            "SELECT {CATALOG_COLUMNS} FROM tracks t WHERE t.tag_status = 'pending' \
               AND t.tag_retry_at IS NULL \
             ORDER BY t.tag_attempts, t.created_at LIMIT ?"
        ))
        .bind(limit)
        .fetch_all(self.pool())
        .await?;
        Ok(rows.into_iter().map(catalog_from_row).collect())
    }

    /// Replace every tag of a track and mark it done. Without tags the round ends without genres
    /// (see [`end_tag_round`]).
    pub async fn write_track_tags(&self, track_id: TrackId, tags: &[Tag]) -> Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query("DELETE FROM track_tags WHERE track_id = ?").bind(track_id).execute(&mut *tx).await?;
        if !tags.is_empty() {
            let mut qb: QueryBuilder<Sqlite> =
                QueryBuilder::new("INSERT INTO track_tags (track_id, tag, weight, source) ");
            qb.push_values(tags, |mut b, t| {
                b.push_bind(track_id).push_bind(t.tag.clone()).push_bind(t.weight).push_bind(t.source.as_str());
            });
            qb.push(" ON CONFLICT(track_id, tag) DO UPDATE SET weight = MAX(weight, excluded.weight)");
            qb.build().execute(&mut *tx).await?;
        }
        if tags.is_empty() {
            end_tag_round(&mut tx, track_id).await?;
        } else {
            sqlx::query(
                "UPDATE tracks SET tag_status = 'done', tagged_at = ?, tag_attempts = tag_attempts + 1, \
                 tag_retry_at = NULL WHERE id = ?",
            )
            .bind(now_secs())
            .bind(track_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// A transient tagging error: count the attempt; after `max_attempts` the round ends without
    /// genres (see [`end_tag_round`]).
    pub async fn record_tag_failure(&self, track_id: TrackId, max_attempts: u32) -> Result<TagStatus> {
        let mut conn = self.pool().acquire().await?;
        let (attempts, status): (i64, String) = sqlx::query_as(
            "UPDATE tracks SET tag_attempts = tag_attempts + 1 WHERE id = ? RETURNING tag_attempts, tag_status",
        )
        .bind(track_id)
        .fetch_one(&mut *conn)
        .await?;
        if attempts < i64::from(max_attempts) {
            return Ok(TagStatus::parse(&status));
        }
        end_tag_round(&mut conn, track_id).await
    }

    /// The track is being played: if it waits for another genre lookup and its wait is over, it
    /// goes back in the tagger's queue. True when it did.
    pub async fn retry_tags_if_due(&self, track_id: TrackId) -> Result<bool> {
        let done = sqlx::query(
            "UPDATE tracks SET tag_retry_at = NULL \
             WHERE id = ? AND tag_status = 'pending' AND tag_retry_at IS NOT NULL AND tag_retry_at <= ?",
        )
        .bind(track_id)
        .bind(now_secs())
        .execute(self.pool())
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Tags of a track, heaviest first.
    pub async fn track_tags(&self, track_id: TrackId) -> Result<Vec<Tag>> {
        let rows: Vec<(String, f64, String)> =
            sqlx::query_as("SELECT tag, weight, source FROM track_tags WHERE track_id = ? ORDER BY weight DESC, tag")
                .bind(track_id)
                .fetch_all(self.pool())
                .await?;
        Ok(rows
            .into_iter()
            .map(|(tag, weight, source)| Tag { tag, weight, source: TagSource::parse(&source) })
            .collect())
    }

    /// Genre names for a track by catalog key (now-playing display). Empty when unknown.
    pub async fn track_genres_by_key(&self, key: &str, limit: u32) -> Result<Vec<String>> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT tt.tag FROM tracks t JOIN track_tags tt ON tt.track_id = t.id WHERE t.key = ? \
             ORDER BY tt.weight DESC, tt.tag LIMIT ?",
        )
        .bind(key)
        .bind(limit)
        .fetch_all(self.pool())
        .await?;
        Ok(rows.into_iter().map(|r| r.0).collect())
    }

    /// Cached artist tags, or None when absent or older than `max_age`.
    pub async fn artist_tags(&self, artist: &str, max_age: Duration) -> Result<Option<Vec<Tag>>> {
        let rows: Vec<(String, f64, String)> = sqlx::query_as(
            "SELECT tag, weight, source FROM artist_tags WHERE artist_norm = ? AND fetched_at > ? \
             ORDER BY weight DESC, tag",
        )
        .bind(normalize_artist(artist))
        .bind(now_secs() - max_age.as_secs() as i64)
        .fetch_all(self.pool())
        .await?;
        Ok((!rows.is_empty()).then(|| {
            rows.into_iter()
                .map(|(tag, weight, source)| Tag { tag, weight, source: TagSource::parse(&source) })
                .collect()
        }))
    }

    /// Replace the cached tags of an artist.
    pub async fn put_artist_tags(&self, artist: &str, tags: &[Tag]) -> Result<()> {
        let norm = normalize_artist(artist);
        let now = now_secs();
        let mut tx = self.begin_write().await?;
        sqlx::query("DELETE FROM artist_tags WHERE artist_norm = ?").bind(&norm).execute(&mut *tx).await?;
        if !tags.is_empty() {
            let mut qb: QueryBuilder<Sqlite> =
                QueryBuilder::new("INSERT INTO artist_tags (artist_norm, tag, weight, source, fetched_at) ");
            qb.push_values(tags, |mut b, t| {
                b.push_bind(norm.clone())
                    .push_bind(t.tag.clone())
                    .push_bind(t.weight)
                    .push_bind(t.source.as_str())
                    .push_bind(now);
            });
            qb.push(" ON CONFLICT(artist_norm, tag) DO UPDATE SET weight = MAX(weight, excluded.weight)");
            qb.build().execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Drop artist tags fetched before `max_age` ago; returns how many rows were removed.
    pub async fn sweep_artist_tags(&self, max_age: Duration) -> Result<u64> {
        let res = sqlx::query("DELETE FROM artist_tags WHERE fetched_at <= ?")
            .bind(now_secs() - max_age.as_secs() as i64)
            .execute(self.pool())
            .await?;
        Ok(res.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::test_util::track;

    fn tag(t: &str, w: f64) -> Tag {
        Tag { tag: t.into(), weight: w, source: TagSource::Lastfm }
    }

    #[test]
    fn keys() {
        let mut t = track("abc");
        assert_eq!(track_key(&t), "abc");
        t.youtube_id = None;
        t.isrc = Some("usrc17607839".into());
        assert_eq!(track_key(&t), "isrc:USRC17607839");
        t.isrc = None;
        t.spotify_id = Some("sp1".into());
        assert_eq!(track_key(&t), "spotify:sp1");
        assert_eq!(normalize_artist("  The   Weeknd "), "the weeknd");
    }

    #[tokio::test]
    async fn upsert_is_idempotent_and_keeps_clean_title() {
        let store = Store::open_in_memory().await.unwrap();
        let mut clean = track("x1");
        clean.origin = TrackOrigin::YoutubeMusic;
        clean.title = "Clean".into();
        let id = store.ensure_track(&clean).await.unwrap();
        let mut raw = track("x1");
        raw.title = "Clean (Official Video)".into();
        raw.isrc = Some("ABC".into());
        assert_eq!(store.ensure_track(&raw).await.unwrap(), id);
        let t = store.catalog_track(id).await.unwrap().unwrap();
        assert_eq!(t.title, "Clean");
        assert_eq!(t.isrc.as_deref(), Some("ABC"));
        assert_eq!(t.tag_status, TagStatus::Pending);
    }

    #[tokio::test]
    async fn retag_migration_requeues_failures_and_drops_guesses() {
        let store = Store::open_in_memory().await.unwrap();
        let mut c = store.pool().acquire().await.unwrap();
        let ok = upsert_track(&mut c, &track("ok")).await.unwrap();
        let failed = upsert_track(&mut c, &track("failed")).await.unwrap();
        let guessed = upsert_track(&mut c, &track("guessed")).await.unwrap();
        drop(c);
        let tag = |t: &str, source| Tag {
            tag: t.into(),
            weight: 1.0,
            source,
        };
        store.write_track_tags(ok, &[tag("rock", TagSource::Lastfm)]).await.unwrap();
        store.write_track_tags(guessed, &[tag("pop", TagSource::Ollama)]).await.unwrap();
        // Given up on before 1.2.0 (no waiting rounds then).
        sqlx::query("UPDATE tracks SET tag_status = 'failed', tag_attempts = 4 WHERE id = ?")
            .bind(failed)
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../../migrations/0018_retag_without_guesses.sql"))
            .execute(store.pool())
            .await
            .unwrap();
        let pending: Vec<i64> = store.pending_tag_tracks(10).await.unwrap().iter().map(|t| t.id).collect();
        assert!(pending.contains(&failed) && pending.contains(&guessed) && !pending.contains(&ok));
        assert!(store.track_tags(guessed).await.unwrap().is_empty(), "guesses are gone");
        assert_eq!(store.track_tags(ok).await.unwrap().len(), 1, "real tags stay");
    }

    #[tokio::test]
    async fn tag_queue() {
        let store = Store::open_in_memory().await.unwrap();
        let a = store.ensure_track(&track("a")).await.unwrap();
        let b = store.ensure_track(&track("b")).await.unwrap();
        let c = store.ensure_track(&track("c")).await.unwrap();
        assert_eq!(store.pending_tag_tracks(10).await.unwrap().len(), 3);

        store.write_track_tags(a, &[tag("rock", 1.0), tag("indie", 0.5)]).await.unwrap();
        store.write_track_tags(b, &[]).await.unwrap();
        assert_eq!(store.record_tag_failure(c, 3).await.unwrap(), TagStatus::Pending);
        let pending = store.pending_tag_tracks(10).await.unwrap();
        assert_eq!(pending.iter().map(|t| t.id).collect::<Vec<_>>(), vec![c]);
        assert_eq!(store.record_tag_failure(c, 3).await.unwrap(), TagStatus::Pending);
        // The third failure ends the round: c waits to be played again, like b.
        assert_eq!(store.record_tag_failure(c, 3).await.unwrap(), TagStatus::Pending);
        assert!(store.pending_tag_tracks(10).await.unwrap().is_empty());

        assert_eq!(store.catalog_track(b).await.unwrap().unwrap().tag_status, TagStatus::Pending);
        assert_eq!(store.track_tags(a).await.unwrap()[0].tag, "rock");
        assert_eq!(store.track_genres_by_key("a", 5).await.unwrap(), vec!["rock", "indie"]);

        // Rewriting replaces.
        store.write_track_tags(a, &[tag("pop", 1.0)]).await.unwrap();
        assert_eq!(store.track_genres_by_key("a", 5).await.unwrap(), vec!["pop"]);
    }

    #[tokio::test]
    async fn artist_tag_cache() {
        let store = Store::open_in_memory().await.unwrap();
        let day = Duration::from_secs(86_400);
        assert!(store.artist_tags("Foo", day).await.unwrap().is_none());
        store.put_artist_tags("Foo", &[tag("jazz", 1.0)]).await.unwrap();
        assert_eq!(store.artist_tags(" foo ", day).await.unwrap().unwrap()[0].tag, "jazz");
        assert!(store.artist_tags("foo", Duration::ZERO).await.unwrap().is_none());
        assert_eq!(store.sweep_artist_tags(day).await.unwrap(), 0);
        assert_eq!(store.sweep_artist_tags(Duration::ZERO).await.unwrap(), 1);
    }

    /// Without genres a track waits 7 days, then 14, for a play to look it up again; a third
    /// round without genres fails it. Genres found end it at once.
    #[tokio::test]
    async fn no_genres_waits_for_a_later_play() {
        let store = Store::open_in_memory().await.unwrap();
        let t = store.ensure_track(&track("new")).await.unwrap();
        let retry_at = |store: Store| async move {
            let (at, rounds): (Option<i64>, i64) = sqlx::query_as("SELECT tag_retry_at, tag_rounds FROM tracks WHERE id = ?")
                .bind(t)
                .fetch_one(store.pool())
                .await
                .unwrap();
            (at.map(|a| a - now_secs()), rounds)
        };
        let age = |days: i64| {
            let store = store.clone();
            async move {
                sqlx::query("UPDATE tracks SET tag_retry_at = tag_retry_at - ? WHERE id = ?")
                    .bind(days * 86_400)
                    .bind(t)
                    .execute(store.pool())
                    .await
                    .unwrap();
            }
        };

        // Round 1 finds nothing: it waits 7 days, and a play before then changes nothing.
        store.write_track_tags(t, &[]).await.unwrap();
        let (wait, rounds) = retry_at(store.clone()).await;
        assert_eq!(rounds, 1);
        assert!((7 * 86_400 - 5..=7 * 86_400).contains(&wait.unwrap()));
        assert!(store.pending_tag_tracks(10).await.unwrap().is_empty());
        assert!(!store.retry_tags_if_due(t).await.unwrap());
        assert!(store.pending_tag_tracks(10).await.unwrap().is_empty());

        // 7 days later nothing happens by itself; a play queues it again.
        age(7).await;
        assert!(store.pending_tag_tracks(10).await.unwrap().is_empty());
        assert!(store.retry_tags_if_due(t).await.unwrap());
        assert_eq!(store.pending_tag_tracks(10).await.unwrap().len(), 1);

        // Round 2 keeps failing (the API is down): it waits 14 days.
        for _ in 0..4 {
            store.record_tag_failure(t, 4).await.unwrap();
        }
        let (wait, rounds) = retry_at(store.clone()).await;
        assert_eq!(rounds, 2);
        assert!((14 * 86_400 - 5..=14 * 86_400).contains(&wait.unwrap()));
        age(13).await;
        assert!(!store.retry_tags_if_due(t).await.unwrap());
        age(1).await;
        assert!(store.retry_tags_if_due(t).await.unwrap());

        // Round 3 finds nothing: failed for good, a play no longer queues it.
        store.write_track_tags(t, &[]).await.unwrap();
        assert_eq!(store.catalog_track(t).await.unwrap().unwrap().tag_status, TagStatus::Failed);
        assert!(!store.retry_tags_if_due(t).await.unwrap());
        assert!(store.pending_tag_tracks(10).await.unwrap().is_empty());

        // A track found with genres in a later round is done.
        let u = store.ensure_track(&track("later")).await.unwrap();
        store.write_track_tags(u, &[]).await.unwrap();
        sqlx::query("UPDATE tracks SET tag_retry_at = 0 WHERE id = ?").bind(u).execute(store.pool()).await.unwrap();
        assert!(store.retry_tags_if_due(u).await.unwrap());
        store.write_track_tags(u, &[tag("rock", 1.0)]).await.unwrap();
        assert_eq!(store.catalog_track(u).await.unwrap().unwrap().tag_status, TagStatus::Done);
    }
}
