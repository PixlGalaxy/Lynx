//! Measured loudness of saved tracks (volume levelling, see `player::loudness`).

use anyhow::Result;

use super::{now_secs, Store};

/// One track's measure.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Loudness {
    /// EBU R128 integrated loudness (LUFS).
    pub lufs: f64,
    /// Highest sample (dBFS, 0 = full scale).
    pub peak_db: f64,
}

impl Store {
    pub async fn track_loudness(&self, track_id: &str) -> Result<Option<Loudness>> {
        let row: Option<(f64, f64)> = sqlx::query_as("SELECT lufs, peak_db FROM track_loudness WHERE track_id = ?")
            .bind(track_id)
            .fetch_optional(self.pool())
            .await?;
        Ok(row.map(|(lufs, peak_db)| Loudness { lufs, peak_db }))
    }

    pub async fn put_track_loudness(&self, track_id: &str, l: Loudness) -> Result<()> {
        sqlx::query(
            "INSERT INTO track_loudness (track_id, lufs, peak_db, measured_at) VALUES (?, ?, ?, ?) \
             ON CONFLICT(track_id) DO UPDATE SET lufs = excluded.lufs, peak_db = excluded.peak_db, \
             measured_at = excluded.measured_at",
        )
        .bind(track_id)
        .bind(l.lufs)
        .bind(l.peak_db)
        .bind(now_secs())
        .execute(self.pool())
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stored_once_per_track() {
        let store = Store::open_in_memory().await.unwrap();
        assert_eq!(store.track_loudness("a").await.unwrap(), None);
        let l = Loudness { lufs: -9.5, peak_db: -0.2 };
        store.put_track_loudness("a", l).await.unwrap();
        assert_eq!(store.track_loudness("a").await.unwrap(), Some(l));
        let l2 = Loudness { lufs: -20.0, peak_db: -6.0 };
        store.put_track_loudness("a", l2).await.unwrap();
        assert_eq!(store.track_loudness("a").await.unwrap(), Some(l2));
        assert_eq!(store.track_loudness("b").await.unwrap(), None);
    }
}
