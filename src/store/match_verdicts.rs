//! Votes on closest-match uploads (see `sources::matcher`): the last vote per (track, upload)
//! decides, everywhere.

use anyhow::Result;

use super::{now_secs, sf, Store};

impl Store {
    /// Record a vote; it replaces any earlier one for the same track and upload.
    pub async fn set_match_verdict(&self, source_key: &str, video_id: &str, correct: bool, user_id: u64) -> Result<()> {
        sqlx::query(
            "INSERT INTO match_verdicts (source_key, video_id, correct, user_id, at) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (source_key, video_id) DO UPDATE SET correct = excluded.correct, \
             user_id = excluded.user_id, at = excluded.at",
        )
        .bind(source_key)
        .bind(video_id)
        .bind(i64::from(correct))
        .bind(sf(user_id))
        .bind(now_secs())
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Every upload voted on for a track: (video id, correct).
    pub async fn match_verdicts(&self, source_key: &str) -> Result<Vec<(String, bool)>> {
        let rows: Vec<(String, i64)> = sqlx::query_as("SELECT video_id, correct FROM match_verdicts WHERE source_key = ?")
            .bind(source_key)
            .fetch_all(self.pool())
            .await?;
        Ok(rows.into_iter().map(|(v, c)| (v, c != 0)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_last_vote_decides() {
        let store = Store::open_in_memory().await.unwrap();
        assert!(store.match_verdicts("sp:x").await.unwrap().is_empty());
        store.set_match_verdict("sp:x", "vid1", true, 1).await.unwrap();
        store.set_match_verdict("sp:x", "vid2", false, 2).await.unwrap();
        store.set_match_verdict("sp:x", "vid1", false, 3).await.unwrap();
        let mut v = store.match_verdicts("sp:x").await.unwrap();
        v.sort();
        assert_eq!(v, vec![("vid1".to_owned(), false), ("vid2".to_owned(), false)]);
        assert!(store.match_verdicts("sp:y").await.unwrap().is_empty());
    }
}
