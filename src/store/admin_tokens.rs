//! Read-only admin API tokens (admin panel, Tokens section). Only their hashes are stored.

use anyhow::Result;
use serde::Serialize;

use super::{now_secs, Store};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminToken {
    pub id: i64,
    pub name: String,
    #[serde(skip)]
    pub token_hash: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

type Row = (i64, String, String, i64, Option<i64>);

fn from_row((id, name, token_hash, created_at, last_used_at): Row) -> AdminToken {
    AdminToken {
        id,
        name,
        token_hash,
        created_at,
        last_used_at,
    }
}

impl Store {
    /// Every token, newest first.
    pub async fn admin_tokens(&self) -> Result<Vec<AdminToken>> {
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id, name, token_hash, created_at, last_used_at FROM admin_tokens ORDER BY id DESC",
        )
        .fetch_all(self.pool())
        .await?;
        Ok(rows.into_iter().map(from_row).collect())
    }

    pub async fn insert_admin_token(&self, name: &str, token_hash: &str) -> Result<AdminToken> {
        let now = now_secs();
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO admin_tokens (name, token_hash, created_at) VALUES (?, ?, ?) RETURNING id",
        )
        .bind(name)
        .bind(token_hash)
        .bind(now)
        .fetch_one(self.pool())
        .await?;
        Ok(AdminToken {
            id,
            name: name.to_owned(),
            token_hash: token_hash.to_owned(),
            created_at: now,
            last_used_at: None,
        })
    }

    /// False when there was no such token.
    pub async fn delete_admin_token(&self, id: i64) -> Result<bool> {
        let res = sqlx::query("DELETE FROM admin_tokens WHERE id = ?").bind(id).execute(self.pool()).await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn touch_admin_token(&self, id: i64, at: i64) -> Result<()> {
        sqlx::query("UPDATE admin_tokens SET last_used_at = MAX(COALESCE(last_used_at, 0), ?) WHERE id = ?")
            .bind(at)
            .bind(id)
            .execute(self.pool())
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tokens_round_trip() {
        let store = Store::open_in_memory().await.unwrap();
        let a = store.insert_admin_token("claude", "h1").await.unwrap();
        let b = store.insert_admin_token("other", "h2").await.unwrap();
        assert!(store.insert_admin_token("dup", "h1").await.is_err(), "hashes are unique");
        let all = store.admin_tokens().await.unwrap();
        assert_eq!(all.iter().map(|t| t.id).collect::<Vec<_>>(), [b.id, a.id]);
        store.touch_admin_token(a.id, 50).await.unwrap();
        store.touch_admin_token(a.id, 40).await.unwrap();
        let a2 = store.admin_tokens().await.unwrap().into_iter().find(|t| t.id == a.id).unwrap();
        assert_eq!(a2.last_used_at, Some(50), "never goes back");
        assert!(store.delete_admin_token(a.id).await.unwrap());
        assert!(!store.delete_admin_token(a.id).await.unwrap());
        assert_eq!(store.admin_tokens().await.unwrap().len(), 1);
        let json = serde_json::to_value(&a).unwrap();
        assert!(json.get("tokenHash").is_none(), "the hash never leaves the server");
    }
}
