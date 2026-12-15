//! Better Stack status page integration (`crate::statuspage`): settings, what Lynx made there and
//! the open status reports. The API token is only kept encrypted (see `statuspage::secret`).

use anyhow::Result;

use super::Store;

/// The settings row. Its Debug never shows the encrypted token.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SpSettings {
    pub token_cipher: Option<Vec<u8>>,
    pub token_nonce: Option<Vec<u8>>,
    pub token_hint: Option<String>,
    pub page_id: Option<String>,
    pub page_name: Option<String>,
    pub section_id: Option<String>,
    pub synced_page_id: Option<String>,
    pub email_alerts: bool,
    pub synced_at: Option<i64>,
    pub synced_url: Option<String>,
}

impl std::fmt::Debug for SpSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpSettings")
            .field("token", &self.token_cipher.as_ref().map(|_| "<encrypted>"))
            .field("page_id", &self.page_id)
            .field("section_id", &self.section_id)
            .field("synced_page_id", &self.synced_page_id)
            .field("email_alerts", &self.email_alerts)
            .field("synced_at", &self.synced_at)
            .finish()
    }
}

/// One component Lynx made a monitor (and a status page resource) for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpItem {
    pub key: String,
    pub position: i64,
    pub monitor_id: Option<String>,
    pub resource_id: Option<String>,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpReport {
    pub key: String,
    pub page_id: String,
    pub report_id: String,
    pub opened_at: i64,
}

type SettingsRow = (
    Option<Vec<u8>>,
    Option<Vec<u8>>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    Option<i64>,
    Option<String>,
);

type ItemRow = (String, i64, Option<String>, Option<String>, String);

impl Store {
    /// The settings (defaults when nothing was saved yet: no token, e-mail alerts on).
    pub async fn sp_settings(&self) -> Result<SpSettings> {
        let row: Option<SettingsRow> = sqlx::query_as(
            "SELECT token_cipher, token_nonce, token_hint, page_id, page_name, section_id, synced_page_id, \
             email_alerts, synced_at, synced_url FROM status_page_settings WHERE id = 1",
        )
        .fetch_optional(self.pool())
        .await?;
        Ok(match row {
            None => SpSettings {
                email_alerts: true,
                ..Default::default()
            },
            Some((token_cipher, token_nonce, token_hint, page_id, page_name, section_id, synced_page_id, email, synced_at, synced_url)) => {
                SpSettings {
                    token_cipher,
                    token_nonce,
                    token_hint,
                    page_id,
                    page_name,
                    section_id,
                    synced_page_id,
                    email_alerts: email != 0,
                    synced_at,
                    synced_url,
                }
            }
        })
    }

    pub async fn sp_save_settings(&self, s: &SpSettings) -> Result<()> {
        sqlx::query(
            "INSERT INTO status_page_settings (id, token_cipher, token_nonce, token_hint, page_id, page_name, section_id, \
             synced_page_id, email_alerts, synced_at, synced_url) VALUES (1, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(id) DO UPDATE SET token_cipher = excluded.token_cipher, token_nonce = excluded.token_nonce, \
             token_hint = excluded.token_hint, page_id = excluded.page_id, page_name = excluded.page_name, \
             section_id = excluded.section_id, synced_page_id = excluded.synced_page_id, \
             email_alerts = excluded.email_alerts, synced_at = excluded.synced_at, synced_url = excluded.synced_url",
        )
        .bind(&s.token_cipher)
        .bind(&s.token_nonce)
        .bind(&s.token_hint)
        .bind(&s.page_id)
        .bind(&s.page_name)
        .bind(&s.section_id)
        .bind(&s.synced_page_id)
        .bind(i64::from(s.email_alerts))
        .bind(s.synced_at)
        .bind(&s.synced_url)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Every item, in position order.
    pub async fn sp_items(&self) -> Result<Vec<SpItem>> {
        let rows: Vec<ItemRow> = sqlx::query_as(
            "SELECT key, position, monitor_id, resource_id, url FROM status_page_items ORDER BY position, key",
        )
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(key, position, monitor_id, resource_id, url)| SpItem {
                key,
                position,
                monitor_id,
                resource_id,
                url,
            })
            .collect())
    }

    /// Replace every item at once (one transaction).
    pub async fn sp_replace_items(&self, items: &[SpItem]) -> Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query("DELETE FROM status_page_items").execute(&mut *tx).await?;
        for i in items {
            sqlx::query("INSERT INTO status_page_items (key, position, monitor_id, resource_id, url) VALUES (?, ?, ?, ?, ?)")
                .bind(&i.key)
                .bind(i.position)
                .bind(&i.monitor_id)
                .bind(&i.resource_id)
                .bind(&i.url)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn sp_reports(&self) -> Result<Vec<SpReport>> {
        let rows: Vec<(String, String, String, i64)> =
            sqlx::query_as("SELECT key, page_id, report_id, opened_at FROM status_page_reports ORDER BY key")
                .fetch_all(self.pool())
                .await?;
        Ok(rows
            .into_iter()
            .map(|(key, page_id, report_id, opened_at)| SpReport {
                key,
                page_id,
                report_id,
                opened_at,
            })
            .collect())
    }

    pub async fn sp_put_report(&self, r: &SpReport) -> Result<()> {
        sqlx::query(
            "INSERT INTO status_page_reports (key, page_id, report_id, opened_at) VALUES (?, ?, ?, ?) \
             ON CONFLICT(key) DO UPDATE SET page_id = excluded.page_id, report_id = excluded.report_id, \
             opened_at = excluded.opened_at",
        )
        .bind(&r.key)
        .bind(&r.page_id)
        .bind(&r.report_id)
        .bind(r.opened_at)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub async fn sp_delete_report(&self, key: &str) -> Result<()> {
        sqlx::query("DELETE FROM status_page_reports WHERE key = ?")
            .bind(key)
            .execute(self.pool())
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn settings_items_and_reports_round_trip() {
        let store = Store::open_in_memory().await.unwrap();
        let s = store.sp_settings().await.unwrap();
        assert!(s.email_alerts, "e-mail alerts default on");
        assert!(s.token_cipher.is_none());
        let saved = SpSettings {
            token_cipher: Some(vec![1, 2, 3]),
            token_nonce: Some(vec![4; 24]),
            token_hint: Some("abcd".into()),
            page_id: Some("123".into()),
            email_alerts: false,
            ..Default::default()
        };
        store.sp_save_settings(&saved).await.unwrap();
        assert_eq!(store.sp_settings().await.unwrap(), saved);
        assert!(!format!("{saved:?}").contains("[1, 2, 3]"), "Debug hides the ciphertext");

        let item = |k: &str, p| SpItem {
            key: k.into(),
            position: p,
            monitor_id: Some(format!("m-{k}")),
            resource_id: None,
            url: "https://x/".into(),
        };
        store.sp_replace_items(&[item("core", 1), item("web", 0)]).await.unwrap();
        let keys: Vec<String> = store.sp_items().await.unwrap().into_iter().map(|i| i.key).collect();
        assert_eq!(keys, ["web", "core"]);
        store.sp_replace_items(&[item("web", 0)]).await.unwrap();
        assert_eq!(store.sp_items().await.unwrap().len(), 1);

        let r = SpReport {
            key: "core".into(),
            page_id: "123".into(),
            report_id: "9".into(),
            opened_at: 5,
        };
        store.sp_put_report(&r).await.unwrap();
        assert_eq!(store.sp_reports().await.unwrap(), [r]);
        store.sp_delete_report("core").await.unwrap();
        assert!(store.sp_reports().await.unwrap().is_empty());
    }
}
