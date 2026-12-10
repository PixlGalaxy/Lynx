//! Lifetime usage statistics (admin panel > Activity > Lifetime): the activity counters (commands
//! by name, buttons, panel routes, tracks started / failed / skipped...) added up per day, and the
//! number of different servers that ever used the bot. No song or user detail is kept.
//!
//! They live in their own SQLite database, `APPDATA_DIR/logs/panel/stats.db`, kept forever (a
//! few dozen rows a day). The hot paths only bump the in-memory counts of `crate::stats`; a task
//! adds them to the database once a minute and at shutdown, so a restart loses nothing and the
//! bot never waits on this database.

use std::{
    collections::BTreeMap,
    path::Path,
    str::FromStr,
    sync::Arc,
    time::Duration,
};

use anyhow::Result;
use chrono::{NaiveDate, Utc};
use chrono_tz::Tz;
use serde_json::{json, Map, Value};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
    SqlitePool,
};
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::{log_time, stats};

/// Days with a bar in the lifetime charts (the totals cover every day).
pub const CHART_DAYS: u32 = 90;
const FLUSH_EVERY: Duration = Duration::from_secs(60);

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS daily (
    day   TEXT    NOT NULL,           -- YYYY-MM-DD in the log zone
    kind  TEXT    NOT NULL,           -- counter | command | button | api
    name  TEXT    NOT NULL,
    value INTEGER NOT NULL,
    PRIMARY KEY (day, kind, name)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS guilds (
    id         INTEGER PRIMARY KEY,   -- a server that used the bot (only counted)
    first_seen INTEGER NOT NULL
);
";

pub struct Lifetime {
    pool: SqlitePool,
    tz: Option<Tz>,
}

fn day_str(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

impl Lifetime {
    pub async fn open(path: &Path, tz: Option<Tz>) -> Result<Self> {
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new().max_connections(2).connect_with(options).await?;
        sqlx::raw_sql(SCHEMA).execute(&pool).await?;
        Ok(Self { pool, tz })
    }

    #[cfg(test)]
    pub async fn open_in_memory() -> Result<Self> {
        let options = SqliteConnectOptions::from_str("sqlite::memory:")?;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(options)
            .await?;
        sqlx::raw_sql(SCHEMA).execute(&pool).await?;
        Ok(Self { pool, tz: None })
    }

    fn today(&self) -> NaiveDate {
        log_time::local_date(Utc::now(), self.tz)
    }

    /// Add `counts` and `guilds` to `day`.
    pub async fn add(&self, day: NaiveDate, counts: &stats::Counts, guilds: &[u64]) -> Result<()> {
        if counts == &stats::Counts::default() && guilds.is_empty() {
            return Ok(());
        }
        let day = day_str(day);
        let now = crate::store::now_secs();
        let mut tx = self.pool.begin().await?;
        for (kind, rows) in [
            ("counter", &counts.counters),
            ("command", &counts.commands),
            ("button", &counts.buttons),
            ("api", &counts.api),
        ] {
            for (name, value) in rows {
                sqlx::query(
                    "INSERT INTO daily (day, kind, name, value) VALUES (?, ?, ?, ?) \
                     ON CONFLICT (day, kind, name) DO UPDATE SET value = value + excluded.value",
                )
                .bind(&day)
                .bind(kind)
                .bind(*name)
                .bind(i64::try_from(*value).unwrap_or(i64::MAX))
                .execute(&mut *tx)
                .await?;
            }
        }
        for id in guilds {
            sqlx::query("INSERT OR IGNORE INTO guilds (id, first_seen) VALUES (?, ?)")
                .bind(i64::from_ne_bytes(id.to_ne_bytes()))
                .bind(now)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Move what `crate::stats` counted since the last flush into today's rows.
    pub async fn flush(&self) {
        let (counts, guilds) = stats::take_pending();
        if let Err(e) = self.add(self.today(), &counts, &guilds).await {
            warn!(error = %e, "could not save the lifetime stats; these counts are lost");
        }
    }

    /// Flush once a minute until `shutdown`, then once more.
    pub fn spawn(self: Arc<Self>, shutdown: CancellationToken) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(FLUSH_EVERY);
            tick.tick().await;
            loop {
                tokio::select! {
                    _ = tick.tick() => self.flush().await,
                    _ = shutdown.cancelled() => break,
                }
            }
            self.flush().await;
        })
    }

    /// Totals since the first day, one bar per day for the last [`CHART_DAYS`], and the servers
    /// count. What is counted but not flushed yet is included.
    pub async fn summary(&self) -> Result<Value> {
        self.summary_at(self.today(), CHART_DAYS).await
    }

    pub async fn summary_at(&self, today: NaiveDate, days: u32) -> Result<Value> {
        let (pending, pending_guilds) = stats::peek_pending();
        let rows: Vec<(String, String, i64)> =
            sqlx::query_as("SELECT kind, name, SUM(value) FROM daily GROUP BY kind, name").fetch_all(&self.pool).await?;
        let mut totals: BTreeMap<(String, String), u64> = BTreeMap::new();
        for (kind, name, v) in rows {
            *totals.entry((kind, name)).or_default() += u64::try_from(v).unwrap_or(0);
        }
        for (kind, list) in [
            ("counter", &pending.counters),
            ("command", &pending.commands),
            ("button", &pending.buttons),
            ("api", &pending.api),
        ] {
            for (name, v) in list {
                *totals.entry((kind.to_owned(), (*name).to_owned())).or_default() += v;
            }
        }

        // One bar per day, oldest first, ending today.
        let days = days.max(1);
        let first = today - chrono::Duration::days(i64::from(days) - 1);
        let daily: Vec<(String, String, i64)> =
            sqlx::query_as("SELECT day, name, value FROM daily WHERE kind = 'counter' AND day >= ?")
                .bind(day_str(first))
                .fetch_all(&self.pool)
                .await?;
        let mut series: BTreeMap<&'static str, Vec<u64>> =
            stats::counter_names().map(|n| (n, vec![0u64; days as usize])).collect();
        for (day, name, v) in daily {
            let Ok(d) = NaiveDate::parse_from_str(&day, "%Y-%m-%d") else { continue };
            let i = (d - first).num_days();
            if let (Some(points), Ok(i)) = (series.get_mut(name.as_str()), usize::try_from(i)) {
                if let Some(p) = points.get_mut(i) {
                    *p += u64::try_from(v).unwrap_or(0);
                }
            }
        }
        for (name, v) in &pending.counters {
            if let Some(last) = series.get_mut(name).and_then(|p| p.last_mut()) {
                *last += v;
            }
        }

        let (first_day,): (Option<String>,) = sqlx::query_as("SELECT MIN(day) FROM daily").fetch_one(&self.pool).await?;
        let (known,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM guilds").fetch_one(&self.pool).await?;
        let mut new_guilds = 0i64;
        for id in &pending_guilds {
            let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM guilds WHERE id = ?")
                .bind(i64::from_ne_bytes(id.to_ne_bytes()))
                .fetch_one(&self.pool)
                .await?;
            if n == 0 {
                new_guilds += 1;
            }
        }

        let mut total_map = Map::new();
        let mut series_map = Map::new();
        for name in stats::counter_names() {
            let v = totals.get(&("counter".to_owned(), name.to_owned())).copied().unwrap_or(0);
            total_map.insert(name.into(), json!(v));
            series_map.insert(name.into(), json!(series.get(name).cloned().unwrap_or_default()));
        }
        let named = |kind: &str| -> Value {
            let mut rows: Vec<(&String, u64)> =
                totals.iter().filter(|((k, _), v)| k == kind && **v > 0).map(|((_, n), v)| (n, *v)).collect();
            rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
            Value::Array(rows.into_iter().map(|(name, count)| json!({ "name": name, "count": count })).collect())
        };
        Ok(json!({
            "firstDay": first_day.unwrap_or_else(|| day_str(today)),
            "firstChartDay": day_str(first),
            "days": days,
            "servers": known + new_guilds,
            "totals": total_map,
            "series": series_map,
            "commands": named("command"),
            "buttons": named("button"),
            "api": named("api"),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, d).unwrap()
    }

    fn counts(counters: &[(&'static str, u64)], commands: &[(&'static str, u64)]) -> stats::Counts {
        stats::Counts {
            counters: counters.to_vec(),
            commands: commands.to_vec(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn totals_days_and_servers_add_up() {
        let l = Lifetime::open_in_memory().await.unwrap();
        l.add(day(1), &counts(&[("tracksStarted", 3), ("commands", 2)], &[("play", 2)]), &[10, 11])
            .await
            .unwrap();
        l.add(day(1), &counts(&[("tracksStarted", 1)], &[]), &[11]).await.unwrap();
        l.add(day(3), &counts(&[("tracksSkipped", 4), ("commands", 1)], &[("skip", 1)]), &[12, u64::MAX])
            .await
            .unwrap();
        let v = l.summary_at(day(3), 5).await.unwrap();
        assert_eq!(v["firstDay"], "2026-12-01");
        assert_eq!(v["firstChartDay"], "2026-11-29");
        assert_eq!(v["totals"]["tracksStarted"], 4);
        assert_eq!(v["totals"]["tracksSkipped"], 4);
        assert_eq!(v["totals"]["errors"], 0, "every counter is there");
        // 29, 30, 1, 2, 3 (pending counts from other tests may land on today only).
        let started = v["series"]["tracksStarted"].as_array().unwrap();
        assert_eq!(started.len(), 5);
        assert_eq!(started[2], 4);
        assert_eq!(started[3], 0);
        let commands = v["commands"].as_array().unwrap();
        assert!(commands.iter().any(|c| c["name"] == "play" && c["count"].as_u64() >= Some(2)));
        assert!(v["servers"].as_i64().unwrap() >= 4, "10, 11, 12 and the largest id, each once");
    }

    #[tokio::test]
    async fn file_database_survives_reopening() {
        let path = std::env::temp_dir().join(format!("lynx-lifetime-{}", uuid::Uuid::new_v4())).join("stats.db");
        {
            let l = Lifetime::open(&path, None).await.unwrap();
            l.add(day(5), &counts(&[("searches", 7)], &[]), &[1]).await.unwrap();
            l.pool.close().await;
        }
        let l = Lifetime::open(&path, None).await.unwrap();
        let v = l.summary_at(day(5), 1).await.unwrap();
        assert!(v["totals"]["searches"].as_u64().unwrap() >= 7);
    }
}
