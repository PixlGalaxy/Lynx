//! Better Stack Uptime API client (only what the status page integration uses).
//!
//! Base `https://uptime.betterstack.com`, `Authorization: Bearer <token>` (reqwest marks that header
//! sensitive; the token is never logged or put in an error). Paths and versions follow the current
//! OpenAPI document (https://betterstack.com/openapi/latest/incidents.json):
//! monitors `/api/v6/monitors`, status pages `/api/v8/status-pages`, sections
//! `/api/v3/status-pages/{page}/sections`, resources `/api/v6/status-pages/{page}/resources`,
//! reports `/api/v4/status-pages/{page}/status-reports` and their `status-updates`.

use std::time::Duration;

use reqwest::Method;
use serde::Serialize;
use serde_json::{json, Value};

use super::secret::Secret;

pub const DEFAULT_BASE: &str = "https://uptime.betterstack.com";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const TIMEOUT: Duration = Duration::from_secs(7);
/// Longest API message passed on to the admin panel.
const MAX_MESSAGE: usize = 300;
/// Status pages listed at most (pages of 50).
const MAX_LIST_PAGES: u32 = 10;

/// A refused or failed API call. `message` is safe to show (never the token or a URL).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BsError {
    /// HTTP status, None when Better Stack could not be reached.
    pub status: Option<u16>,
    pub message: String,
}

impl std::fmt::Display for BsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl BsError {
    fn unreachable() -> Self {
        Self {
            status: None,
            message: "Could not reach Better Stack".into(),
        }
    }

    pub fn is_not_found(&self) -> bool {
        self.status == Some(404)
    }
}

pub type BsResult<T> = Result<T, BsError>;

/// Text of an error answer: `errors` is a string (401/403, plan limits) or an object of field ->
/// messages (validation, `base` first); a plan limit adds `unauthorized_attributes`.
pub fn error_message(status: u16, body: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut push_field = |field: &str, v: &Value| {
        let msgs: Vec<String> = match v {
            Value::String(s) => vec![s.clone()],
            Value::Array(a) => a.iter().filter_map(|m| m.as_str().map(str::to_owned)).collect(),
            _ => Vec::new(),
        };
        for m in msgs {
            parts.push(if field == "base" || field.is_empty() { m } else { format!("{field}: {m}") });
        }
    };
    match body.get("errors") {
        Some(Value::String(s)) => push_field("", &Value::String(s.clone())),
        Some(Value::Array(a)) => push_field("", &Value::Array(a.clone())),
        Some(Value::Object(o)) => {
            if let Some(b) = o.get("base") {
                push_field("base", b);
            }
            for (k, v) in o.iter().filter(|(k, _)| *k != "base") {
                push_field(k, v);
            }
        }
        _ => {}
    }
    if let Some(Value::Object(o)) = body.get("unauthorized_attributes") {
        for (k, v) in o {
            push_field(k, v);
        }
    }
    let text = if parts.is_empty() {
        match status {
            401 => "Better Stack refused the API token".to_owned(),
            403 => "The API token is not allowed to do this".to_owned(),
            404 => "Not found in Better Stack".to_owned(),
            429 => "Better Stack is rate limiting requests; try again in a minute".to_owned(),
            s => format!("Better Stack answered HTTP {s}"),
        }
    } else {
        parts.join("; ")
    };
    let mut text: String = text.chars().filter(|c| !c.is_control()).collect();
    if text.chars().count() > MAX_MESSAGE {
        text = text.chars().take(MAX_MESSAGE).collect::<String>() + "...";
    }
    text
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageInfo {
    pub id: String,
    pub name: String,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceInfo {
    pub id: String,
    /// `operational`, `degraded`, `downtime`, `maintenance` or `not_monitored`.
    pub status: Option<String>,
}

/// What a monitor should look like.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorSpec {
    pub url: String,
    pub name: String,
    pub email: bool,
}

/// Check interval of the monitors (seconds).
pub const CHECK_FREQUENCY: u32 = 180;

impl MonitorSpec {
    fn body(&self) -> Value {
        json!({
            "monitor_type": "status",
            "url": self.url,
            "pronounceable_name": self.name,
            "check_frequency": CHECK_FREQUENCY,
            "email": self.email,
        })
    }
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: String,
    token: Secret,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").field("base", &self.base).field("token", &self.token).finish()
    }
}

fn id_of(v: &Value) -> BsResult<String> {
    match &v["data"]["id"] {
        Value::String(s) if !s.is_empty() => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        _ => Err(BsError {
            status: None,
            message: "Better Stack sent an answer Lynx did not understand".into(),
        }),
    }
}

impl Client {
    pub fn new(http: reqwest::Client, base: &str, token: Secret) -> Self {
        Self {
            http,
            base: base.trim_end_matches('/').to_owned(),
            token,
        }
    }

    /// The shared HTTP client for the API (timeouts, no redirects).
    pub fn http() -> reqwest::Client {
        reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(crate::sources::USER_AGENT)
            .build()
            .unwrap_or_default()
    }

    async fn send(&self, method: Method, path: &str, body: Option<Value>) -> BsResult<Value> {
        let mut req = self
            .http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(self.token.expose())
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(b) = body {
            req = req.json(&b);
        }
        let res = req.send().await.map_err(|_| BsError::unreachable())?;
        let status = res.status();
        let bytes = res.bytes().await.map_err(|_| BsError::unreachable())?;
        let value: Value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        if status.is_success() {
            return Ok(value);
        }
        Err(BsError {
            status: Some(status.as_u16()),
            message: error_message(status.as_u16(), &value),
        })
    }

    /// DELETE where "already gone" (404) counts as done.
    async fn delete(&self, path: &str) -> BsResult<()> {
        match self.send(Method::DELETE, path, None).await {
            Ok(_) => Ok(()),
            Err(e) if e.is_not_found() => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Every status page the token can see.
    pub async fn status_pages(&self) -> BsResult<Vec<PageInfo>> {
        let mut out = Vec::new();
        for page in 1..=MAX_LIST_PAGES {
            let v = self
                .send(Method::GET, &format!("/api/v8/status-pages?page={page}&per_page=50"), None)
                .await?;
            for p in v["data"].as_array().into_iter().flatten() {
                let Ok(id) = id_of(&json!({ "data": p })) else { continue };
                let a = &p["attributes"];
                let name = a["company_name"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| a["subdomain"].as_str())
                    .unwrap_or("Status page")
                    .to_owned();
                out.push(PageInfo {
                    id,
                    name,
                    url: a["public_url"].as_str().map(str::to_owned),
                });
            }
            if v["pagination"]["next"].as_str().is_none() {
                break;
            }
        }
        Ok(out)
    }

    pub async fn create_monitor(&self, m: &MonitorSpec) -> BsResult<String> {
        id_of(&self.send(Method::POST, "/api/v6/monitors", Some(m.body())).await?)
    }

    /// Ok(false): the monitor no longer exists.
    pub async fn update_monitor(&self, id: &str, m: &MonitorSpec) -> BsResult<bool> {
        match self.send(Method::PATCH, &format!("/api/v6/monitors/{id}"), Some(m.body())).await {
            Ok(_) => Ok(true),
            Err(e) if e.is_not_found() => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub async fn delete_monitor(&self, id: &str) -> BsResult<()> {
        self.delete(&format!("/api/v6/monitors/{id}")).await
    }

    pub async fn create_section(&self, page: &str, name: &str) -> BsResult<String> {
        id_of(
            &self
                .send(
                    Method::POST,
                    &format!("/api/v3/status-pages/{page}/sections"),
                    Some(json!({ "name": name })),
                )
                .await?,
        )
    }

    pub async fn section_exists(&self, page: &str, id: &str) -> BsResult<bool> {
        match self.send(Method::GET, &format!("/api/v3/status-pages/{page}/sections/{id}"), None).await {
            Ok(_) => Ok(true),
            Err(e) if e.is_not_found() => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub async fn delete_section(&self, page: &str, id: &str) -> BsResult<()> {
        self.delete(&format!("/api/v3/status-pages/{page}/sections/{id}")).await
    }

    fn resource_body(section: &str, monitor: &str, name: &str, position: i64) -> Value {
        json!({
            "resource_type": "Monitor",
            "resource_id": monitor,
            "public_name": name,
            "status_page_section_id": section,
            "position": position,
        })
    }

    pub async fn create_resource(&self, page: &str, section: &str, monitor: &str, name: &str, position: i64) -> BsResult<String> {
        id_of(
            &self
                .send(
                    Method::POST,
                    &format!("/api/v6/status-pages/{page}/resources"),
                    Some(Self::resource_body(section, monitor, name, position)),
                )
                .await?,
        )
    }

    /// Ok(false): the resource no longer exists.
    pub async fn update_resource(
        &self,
        page: &str,
        id: &str,
        section: &str,
        monitor: &str,
        name: &str,
        position: i64,
    ) -> BsResult<bool> {
        match self
            .send(
                Method::PATCH,
                &format!("/api/v6/status-pages/{page}/resources/{id}"),
                Some(Self::resource_body(section, monitor, name, position)),
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(e) if e.is_not_found() => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub async fn delete_resource(&self, page: &str, id: &str) -> BsResult<()> {
        self.delete(&format!("/api/v6/status-pages/{page}/resources/{id}")).await
    }

    /// Resources of a page with their current status (first 100).
    pub async fn resources(&self, page: &str) -> BsResult<Vec<ResourceInfo>> {
        let v = self
            .send(Method::GET, &format!("/api/v6/status-pages/{page}/resources?per_page=100"), None)
            .await?;
        Ok(v["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| {
                Some(ResourceInfo {
                    id: id_of(&json!({ "data": r })).ok()?,
                    status: r["attributes"]["status"].as_str().map(str::to_owned),
                })
            })
            .collect())
    }

    /// A manual report marking `resources` degraded.
    pub async fn create_report(&self, page: &str, title: &str, message: &str, resources: &[String]) -> BsResult<String> {
        let affected: Vec<Value> = resources
            .iter()
            .map(|r| json!({ "status_page_resource_id": r, "status": "degraded" }))
            .collect();
        id_of(
            &self
                .send(
                    Method::POST,
                    &format!("/api/v4/status-pages/{page}/status-reports"),
                    Some(json!({
                        "title": title,
                        "message": message,
                        "report_type": "manual",
                        "affected_resources": affected,
                    })),
                )
                .await?,
        )
    }

    /// Post a "resolved" status update. Ok(false): the report no longer exists.
    pub async fn resolve_report(&self, page: &str, report: &str, message: &str, resources: &[String]) -> BsResult<bool> {
        let affected: Vec<Value> = resources
            .iter()
            .map(|r| json!({ "status_page_resource_id": r, "status": "resolved" }))
            .collect();
        match self
            .send(
                Method::POST,
                &format!("/api/v4/status-pages/{page}/status-reports/{report}/status-updates"),
                Some(json!({ "message": message, "affected_resources": affected })),
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(e) if e.is_not_found() => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// `aggregate_state` of a report (`resolved`, `degraded`...) and its affected resources; None
    /// when it no longer exists.
    pub async fn report_state(&self, page: &str, report: &str) -> BsResult<Option<(String, Vec<String>)>> {
        match self
            .send(Method::GET, &format!("/api/v4/status-pages/{page}/status-reports/{report}"), None)
            .await
        {
            Ok(v) => {
                let a = &v["data"]["attributes"];
                let resources = a["affected_resources"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| match &r["status_page_resource_id"] {
                        Value::String(s) => Some(s.clone()),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    })
                    .collect();
                Ok(Some((a["aggregate_state"].as_str().unwrap_or("").to_owned(), resources)))
            }
            Err(e) if e.is_not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_messages() {
        assert_eq!(
            error_message(401, &json!({ "errors": "Invalid Team API token. How to find your Team API token: https://..." })),
            "Invalid Team API token. How to find your Team API token: https://..."
        );
        assert_eq!(
            error_message(422, &json!({ "errors": { "url": ["is invalid"], "base": ["URL is invalid"] } })),
            "URL is invalid; url: is invalid"
        );
        assert_eq!(
            error_message(
                422,
                &json!({ "errors": "Your plan does not allow this", "unauthorized_attributes": { "monitors": "Monitor limit reached" } })
            ),
            "Your plan does not allow this; monitors: Monitor limit reached"
        );
        assert_eq!(error_message(500, &Value::Null), "Better Stack answered HTTP 500");
        assert!(error_message(422, &json!({ "errors": "x".repeat(1000) })).len() < 310);
    }
}
