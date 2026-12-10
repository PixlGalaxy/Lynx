//! Saved log files (`APPDATA_DIR/logs/{system,panel}`, see `crate::logfile`): the days kept,
//! a page of one day (newest first, with level and text filters) and the whole day as a download.
//! Read endpoints: a signed-in admin or a read-only API token.

use axum::{
    body::Body as HttpBody,
    extract::{Query, State},
    http::{header, HeaderValue},
    response::{IntoResponse, Response},
    Json,
};
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{
    auth::Reader,
    error::{AdminError, AdminResult},
    AdminState,
};
use crate::logfile::{self, Kind, LineFilter};

/// Lines per page (default and maximum).
const PAGE: usize = 200;
const PAGE_MAX: usize = 500;
/// Bytes read per page request at most (a filter with few matches goes on with `next`).
const MAX_SCAN: u64 = 16 << 20;
const SEARCH_MAX: usize = 200;

fn kind(raw: Option<&str>) -> AdminResult<Kind> {
    match raw {
        None => Ok(Kind::System),
        Some(s) => Kind::parse(s).ok_or_else(|| AdminError::invalid("kind must be system or panel")),
    }
}

/// Only `YYYY-MM-DD`: the file name is built from the parsed date, never from the input.
fn day(raw: &str) -> AdminResult<NaiveDate> {
    (raw.len() == 10)
        .then(|| NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok())
        .flatten()
        .ok_or_else(|| AdminError::invalid("date must be YYYY-MM-DD"))
}

#[derive(Deserialize)]
pub struct FilesQuery {
    kind: Option<String>,
}

/// `GET /api/logs/files?kind=system|panel`
pub async fn files(_: Reader, State(st): State<AdminState>, Query(q): Query<FilesQuery>) -> AdminResult<Json<Value>> {
    let kind = kind(q.kind.as_deref())?;
    let dir = logfile::dir(&st.app().config.appdata_dir, kind);
    let list = tokio::task::spawn_blocking(move || logfile::list(&dir))
        .await
        .map_err(|_| AdminError::internal())?;
    let total: u64 = list.iter().map(|(_, s)| s).sum();
    let files: Vec<Value> = list
        .iter()
        .rev()
        .map(|(d, size)| json!({ "date": d.format("%Y-%m-%d").to_string(), "size": size }))
        .collect();
    Ok(Json(json!({
        "kind": kind,
        "files": files,
        "totalBytes": total,
        "maxBytes": logfile::MAX_BYTES,
        "keepDays": logfile::KEEP_DAYS,
    })))
}

#[derive(Deserialize)]
pub struct FileQuery {
    kind: Option<String>,
    date: String,
    before: Option<u64>,
    limit: Option<usize>,
    /// Lines at this level or more severe.
    level: Option<String>,
    q: Option<String>,
}

/// `GET /api/logs/file?kind=&date=YYYY-MM-DD[&before=OFFSET][&limit=][&level=][&q=]`: lines newest
/// first; `next` is the `before` of the following page (none at the start of the file).
pub async fn file(_: Reader, State(st): State<AdminState>, Query(q): Query<FileQuery>) -> AdminResult<Json<Value>> {
    let kind = kind(q.kind.as_deref())?;
    let date = day(&q.date)?;
    let min_level = match q.level.as_deref().map(str::trim).filter(|l| !l.is_empty()) {
        None => None,
        Some(l @ ("error" | "warn" | "info" | "debug" | "trace")) => Some(l.to_owned()),
        Some(_) => return Err(AdminError::invalid("level must be error, warn, info, debug or trace")),
    };
    let search = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_lowercase);
    if search.as_ref().is_some_and(|s| s.chars().count() > SEARCH_MAX) {
        return Err(AdminError::invalid("search is too long"));
    }
    let limit = q.limit.unwrap_or(PAGE).clamp(1, PAGE_MAX);
    let path = logfile::dir(&st.app().config.appdata_dir, kind).join(logfile::file_name(date));
    let filter = LineFilter { min_level, search };
    let page = tokio::task::spawn_blocking(move || logfile::read_page(&path, q.before, limit, &filter, MAX_SCAN))
        .await
        .map_err(|_| AdminError::internal())?
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AdminError::not_found("no log for that day")
            } else {
                tracing::warn!(error = %e, "could not read a log file");
                AdminError::internal()
            }
        })?;
    Ok(Json(json!({ "lines": page.lines, "next": page.next })))
}

#[derive(Deserialize)]
pub struct DownloadQuery {
    kind: Option<String>,
    date: String,
}

/// `GET /api/logs/file/download?kind=&date=`: the whole day as a text file, streamed.
pub async fn download(_: Reader, State(st): State<AdminState>, Query(q): Query<DownloadQuery>) -> AdminResult<Response> {
    let kind = kind(q.kind.as_deref())?;
    let date = day(&q.date)?;
    let path = logfile::dir(&st.app().config.appdata_dir, kind).join(logfile::file_name(date));
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| AdminError::not_found("no log for that day"))?;
    let name = format!("lynx-{}-{}.log", kind.dir_name(), date.format("%Y-%m-%d"));
    let mut res = HttpBody::from_stream(tokio_util::io::ReaderStream::new(file)).into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(res)
}
