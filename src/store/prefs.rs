//! Per-user preferences: panel locale, history opt-out and panel appearance (theme, accent,
//! background).

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::{double_option, now_secs, sf, Store};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPrefs {
    pub locale: Option<String>,
    pub history_enabled: bool,
    /// `light`, `dark` or `system`; None = panel default.
    pub theme: Option<String>,
    /// Accent palette id; None = panel default.
    pub accent: Option<String>,
    /// Animated panel background; None = the plain default.
    pub background: Option<Background>,
}

/// Panel background choice (Account > Appearance > Background), kept as a JSON object in one
/// column. The API checks every value against its lists (src/api/me.rs) before it is saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Background {
    /// `none`, `stripes`, `aurora`...
    pub style: String,
    /// `subtle`, `normal` or `bold`.
    pub intensity: String,
    /// `animated` or `still`.
    pub motion: String,
    /// `solid` or `glass`.
    pub cards: String,
}

impl Default for UserPrefs {
    fn default() -> Self {
        Self {
            locale: None,
            history_enabled: true,
            theme: None,
            accent: None,
            background: None,
        }
    }
}

/// Body of `PUT /api/me/prefs`. `null` clears a field (locale, theme, accent, background); an absent
/// field keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPrefsPatch {
    #[serde(default, deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub locale: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_enabled: Option<bool>,
    #[serde(default, deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub theme: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub accent: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option", skip_serializing_if = "Option::is_none")]
    pub background: Option<Option<Background>>,
}

type PrefsRow = (Option<String>, bool, Option<String>, Option<String>, Option<String>);

fn from_row((locale, history_enabled, theme, accent, background): PrefsRow) -> UserPrefs {
    UserPrefs {
        locale,
        history_enabled,
        theme,
        accent,
        // A value that no longer parses reads as the default rather than failing the whole prefs.
        background: background.and_then(|b| serde_json::from_str(&b).ok()),
    }
}

/// `(set, value)` binding pair of a nullable patch field.
fn split(field: &Option<Option<String>>) -> (bool, Option<String>) {
    match field {
        Some(v) => (true, v.clone()),
        None => (false, None),
    }
}

impl Store {
    pub async fn user_prefs(&self, user_id: u64) -> Result<UserPrefs> {
        let row: Option<PrefsRow> = sqlx::query_as(
            "SELECT locale, history_enabled, theme, accent, background FROM user_prefs WHERE user_id = ?",
        )
        .bind(sf(user_id))
        .fetch_optional(self.pool())
        .await?;
        Ok(row.map(from_row).unwrap_or_default())
    }

    /// True unless the user opted out of history.
    pub async fn history_enabled(&self, user_id: u64) -> Result<bool> {
        let row: Option<(bool,)> = sqlx::query_as("SELECT history_enabled FROM user_prefs WHERE user_id = ?")
            .bind(sf(user_id))
            .fetch_optional(self.pool())
            .await?;
        Ok(row.map(|r| r.0).unwrap_or(true))
    }

    /// Apply a partial update in one statement and return the result.
    pub async fn update_user_prefs(&self, user_id: u64, patch: &UserPrefsPatch) -> Result<UserPrefs> {
        let (set_locale, locale) = split(&patch.locale);
        let (set_theme, theme) = split(&patch.theme);
        let (set_accent, accent) = split(&patch.accent);
        let (set_background, background) = match &patch.background {
            Some(b) => (true, b.as_ref().map(serde_json::to_string).transpose()?),
            None => (false, None),
        };
        let row: PrefsRow = sqlx::query_as(
            "INSERT INTO user_prefs (user_id, locale, history_enabled, theme, accent, background, updated_at) \
             VALUES (?1, CASE WHEN ?2 THEN ?3 ELSE NULL END, COALESCE(?4, 1), \
                     CASE WHEN ?6 THEN ?7 ELSE NULL END, CASE WHEN ?8 THEN ?9 ELSE NULL END, \
                     CASE WHEN ?10 THEN ?11 ELSE NULL END, ?5) \
             ON CONFLICT(user_id) DO UPDATE SET \
               locale = CASE WHEN ?2 THEN ?3 ELSE locale END, \
               history_enabled = COALESCE(?4, history_enabled), \
               theme = CASE WHEN ?6 THEN ?7 ELSE theme END, \
               accent = CASE WHEN ?8 THEN ?9 ELSE accent END, \
               background = CASE WHEN ?10 THEN ?11 ELSE background END, \
               updated_at = ?5 \
             RETURNING locale, history_enabled, theme, accent, background",
        )
        .bind(sf(user_id))
        .bind(set_locale)
        .bind(locale)
        .bind(patch.history_enabled)
        .bind(now_secs())
        .bind(set_theme)
        .bind(theme)
        .bind(set_accent)
        .bind(accent)
        .bind(set_background)
        .bind(background)
        .fetch_one(self.pool())
        .await?;
        Ok(from_row(row))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn defaults_and_partial_updates() {
        let store = Store::open_in_memory().await.unwrap();
        assert_eq!(store.user_prefs(1).await.unwrap(), UserPrefs::default());
        assert!(store.history_enabled(1).await.unwrap());

        let p = store
            .update_user_prefs(
                1,
                &UserPrefsPatch {
                    locale: Some(Some("es".into())),
                    history_enabled: None,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            p,
            UserPrefs {
                locale: Some("es".into()),
                ..Default::default()
            }
        );

        let p = store
            .update_user_prefs(
                1,
                &UserPrefsPatch {
                    locale: None,
                    history_enabled: Some(false),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            p,
            UserPrefs {
                locale: Some("es".into()),
                history_enabled: false,
                ..Default::default()
            }
        );
        assert!(!store.history_enabled(1).await.unwrap());

        let patch: UserPrefsPatch = serde_json::from_str(r#"{"locale":null}"#).unwrap();
        assert_eq!(patch.locale, Some(None));
        let p = store.update_user_prefs(1, &patch).await.unwrap();
        assert_eq!(
            p,
            UserPrefs {
                history_enabled: false,
                ..Default::default()
            }
        );

        let patch: UserPrefsPatch = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(patch.locale, None);

        // Appearance: set, keep on other updates, clear with null.
        let patch: UserPrefsPatch = serde_json::from_str(r#"{"theme":"light","accent":"forest"}"#).unwrap();
        let p = store.update_user_prefs(1, &patch).await.unwrap();
        assert_eq!(
            (p.theme.as_deref(), p.accent.as_deref()),
            (Some("light"), Some("forest"))
        );
        let p = store
            .update_user_prefs(
                1,
                &UserPrefsPatch {
                    history_enabled: Some(true),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            (p.theme.as_deref(), p.accent.as_deref()),
            (Some("light"), Some("forest"))
        );
        let patch: UserPrefsPatch = serde_json::from_str(r#"{"accent":null}"#).unwrap();
        let p = store.update_user_prefs(1, &patch).await.unwrap();
        assert_eq!((p.theme.as_deref(), p.accent.as_deref()), (Some("light"), None));
        assert_eq!(store.user_prefs(1).await.unwrap(), p);
    }

    #[tokio::test]
    async fn background_round_trip() {
        let store = Store::open_in_memory().await.unwrap();
        let patch: UserPrefsPatch = serde_json::from_str(
            r#"{"background":{"style":"stripes","intensity":"bold","motion":"still","cards":"glass"}}"#,
        )
        .unwrap();
        let bg = Background {
            style: "stripes".into(),
            intensity: "bold".into(),
            motion: "still".into(),
            cards: "glass".into(),
        };
        assert_eq!(patch.background, Some(Some(bg.clone())));
        let p = store.update_user_prefs(7, &patch).await.unwrap();
        assert_eq!(p.background.as_ref(), Some(&bg));
        assert_eq!(store.user_prefs(7).await.unwrap().background, Some(bg.clone()));
        let json = serde_json::to_value(&p).unwrap();
        assert_eq!(json["background"]["style"], "stripes");

        // Kept by other updates, cleared with null.
        let patch: UserPrefsPatch = serde_json::from_str(r#"{"accent":"mint"}"#).unwrap();
        assert_eq!(store.update_user_prefs(7, &patch).await.unwrap().background, Some(bg));
        let patch: UserPrefsPatch = serde_json::from_str(r#"{"background":null}"#).unwrap();
        assert_eq!(patch.background, Some(None));
        let p = store.update_user_prefs(7, &patch).await.unwrap();
        assert_eq!((p.background, p.accent.as_deref()), (None, Some("mint")));

        // Missing or extra fields are refused by the body parser.
        assert!(serde_json::from_str::<UserPrefsPatch>(r#"{"background":{"style":"stripes"}}"#).is_err());
        assert!(serde_json::from_str::<UserPrefsPatch>(
            r#"{"background":{"style":"stripes","intensity":"bold","motion":"still","cards":"glass","x":1}}"#
        )
        .is_err());

        // A stored value that no longer parses reads as the default.
        sqlx::query("UPDATE user_prefs SET background = 'nope' WHERE user_id = 7")
            .execute(store.pool())
            .await
            .unwrap();
        assert_eq!(store.user_prefs(7).await.unwrap().background, None);
    }
}
