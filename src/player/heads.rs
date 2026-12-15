//! Local audio of a voice channel's tracks, on disk in the channel's own folder
//! (`DATA_DIR/streams/{guild}/{channel}/audio/`), so a track plays without the network (and
//! without a stream URL, which YouTube refuses again after a few minutes).
//!
//! Tracks up to [`FULL_MAX_MS`] are saved whole; longer ones only their first
//! [`FULL_MAX_MS`] (the rest streams, see `http_seek`). Each channel keeps its own files: the
//! previous track, the one playing and the prefetched ones (its window, see `keep_only`); the
//! others are deleted as the queue moves on, and the folder goes with the session (queue deleted,
//! bot left). A restart keeps it so the resumed queue plays at once.
//!
//! A file is one exact encode: the name holds the played video (hex), the format (itag) and the
//! byte length of the whole stream (`{hex id}.{format}.{len}.bin`). A file shorter than that
//! length holds the stream's first bytes.

use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::StreamExt;
use reqwest::Client;
use tokio::{io::AsyncWriteExt, sync::Semaphore};
use tracing::debug;

use super::{
    http_seek::{fetch_range, HeadFile, RANGE_PIECE},
    playback::{content_length, stream_headers},
};
use crate::sources::StreamInfo;

/// Tracks up to this long are saved whole; longer ones only this much of their start.
pub const FULL_MAX_MS: u64 = 20 * 60 * 1000;
/// Saved bytes when the duration is unknown and the stream is large (~13 s of 160 kbps Opus).
const FALLBACK_HEAD_BYTES: u64 = 256 * 1024;
/// A stream of unknown duration is saved whole up to this size.
const UNKNOWN_FULL_MAX_BYTES: u64 = 40 * 1024 * 1024;
/// Extra bytes for the container header and cues at the start of the file.
const HEADER_SLACK: u64 = 16 * 1024;
/// Downloads at once, for the whole process (they are background work).
const PARALLEL_DOWNLOADS: usize = 2;
/// A whole download gives up after this long (a stalled body fails sooner, see `http_seek`).
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
/// The URL may not be requested before `available_at`; a download waits at most this long for it.
const MAX_AVAILABILITY_WAIT: Duration = Duration::from_secs(20);
const EXT: &str = "bin";

/// One exact encode of a track.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HeadKey {
    /// Played video id (or the page URL for other sites).
    pub id: String,
    /// Format / itag.
    pub format: String,
    /// Byte length of the whole stream.
    pub len: u64,
}

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<String> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect();
    String::from_utf8(bytes?).ok()
}

fn clean_format(format: &str) -> String {
    format
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .take(32)
        .collect()
}

impl HeadKey {
    /// The key of `stream` when it can be saved: a direct HTTP stream of known length.
    pub fn of(id: &str, stream: &StreamInfo) -> Option<Self> {
        if stream.needs_ytdlp {
            return None;
        }
        let len = content_length(&stream.url)?;
        let format = stream
            .format_id
            .clone()
            .or_else(|| url_param(&stream.url, "itag"))
            .unwrap_or_else(|| "x".into());
        Some(Self {
            id: id.to_owned(),
            format,
            len,
        })
    }

    pub fn file_name(&self) -> String {
        format!("{}.{}.{}.{EXT}", hex(&self.id), clean_format(&self.format), self.len)
    }

    /// The key of a file name made by [`Self::file_name`].
    pub fn parse(name: &str) -> Option<Self> {
        let stem = name.strip_suffix(&format!(".{EXT}"))?;
        let mut parts = stem.splitn(3, '.');
        let id = unhex(parts.next()?)?;
        let format = parts.next()?.to_owned();
        let len = parts.next()?.parse().ok()?;
        Some(Self { id, format, len })
    }
}

fn url_param(url: &str, key: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let v = parsed.query_pairs().find(|(k, _)| k == key)?.1.into_owned();
    Some(v)
}

/// Bytes saved of a stream of `total` bytes lasting `duration_ms`: all of it up to
/// [`FULL_MAX_MS`], else its first [`FULL_MAX_MS`] (plus slack for the container header).
pub fn local_bytes(total: u64, duration_ms: Option<u64>) -> u64 {
    match duration_ms.filter(|d| *d > 0) {
        Some(d) if d <= FULL_MAX_MS => total,
        Some(d) => ((u128::from(total) * u128::from(FULL_MAX_MS) / u128::from(d)) as u64 + HEADER_SLACK).min(total),
        None if total <= UNKNOWN_FULL_MAX_BYTES => total,
        None => FALLBACK_HEAD_BYTES.min(total),
    }
}

/// The saved file of `key` in `dir`, if there is one (any length up to the whole stream).
pub async fn lookup(dir: &Path, key: &HeadKey) -> Option<HeadFile> {
    let path = dir.join(key.file_name());
    match tokio::fs::metadata(&path).await {
        Ok(m) if m.is_file() && m.len() > 0 && m.len() <= key.len => Some(HeadFile { path, len: m.len() }),
        _ => None,
    }
}

/// Take the saved audio of another channel (a jam's host) into `dir`, so a channel joining in the
/// middle of a track starts it, and the next ones, from disk. Hard links (same disk, no extra
/// space), else copies; files already there and partial downloads are skipped. Returns how many
/// files were added.
pub async fn adopt_from(from: &Path, dir: &Path) -> usize {
    let Ok(mut entries) = tokio::fs::read_dir(from).await else { return 0 };
    if tokio::fs::create_dir_all(dir).await.is_err() {
        return 0;
    }
    let mut added = 0;
    while let Ok(Some(e)) = entries.next_entry().await {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if HeadKey::parse(name).is_none() {
            continue; // `.part` files and anything else
        }
        let target = dir.join(name);
        if tokio::fs::metadata(&target).await.is_ok() {
            continue;
        }
        let ok = tokio::fs::hard_link(e.path(), &target).await.is_ok()
            || tokio::fs::copy(e.path(), &target).await.is_ok();
        added += usize::from(ok);
    }
    added
}

/// A whole saved stream of video `id` in `dir` (any format), with its key: the track plays from
/// it without asking for a stream URL.
pub async fn find_full(dir: &Path, id: &str) -> Option<(HeadKey, HeadFile)> {
    let mut entries = tokio::fs::read_dir(dir).await.ok()?;
    while let Ok(Some(e)) = entries.next_entry().await {
        let Some(key) = e.file_name().to_str().and_then(HeadKey::parse) else { continue };
        if key.id != id {
            continue;
        }
        if let Ok(m) = e.metadata().await {
            if m.is_file() && m.len() == key.len {
                return Some((key, HeadFile { path: e.path(), len: m.len() }));
            }
        }
    }
    None
}

/// Delete the saved files in `dir` whose video is not in `keep` (and leftover partial
/// downloads of them). Returns how many were deleted.
pub async fn keep_only(dir: &Path, keep: &HashSet<String>) -> usize {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return 0;
    };
    let mut deleted = 0;
    while let Ok(Some(e)) = entries.next_entry().await {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        // A partial download is named after its file, plus ".part".
        let id = HeadKey::parse(name.strip_suffix(".part").unwrap_or(name)).map(|k| k.id);
        if id.as_ref().is_some_and(|id| keep.contains(id)) {
            continue;
        }
        if tokio::fs::remove_file(e.path()).await.is_ok() {
            deleted += 1;
        }
    }
    deleted
}

/// The downloads: a few at a time, never two of the same file.
#[derive(Clone, Default)]
pub struct Heads {
    inner: Arc<Inner>,
}

struct Inner {
    busy: Mutex<HashSet<PathBuf>>,
    downloads: Semaphore,
    /// Speed cap shared by every download (`DOWNLOAD_LIMIT_MBPS`).
    cap: Option<SpeedCap>,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            busy: Mutex::default(),
            downloads: Semaphore::new(PARALLEL_DOWNLOADS),
            cap: None,
        }
    }
}

/// At most `rate` bytes per second through every caller together. A caller takes its bytes at
/// once and sleeps off the debt, so concurrent downloads share the rate.
struct SpeedCap {
    rate: f64,
    /// Bytes that may pass now (negative: owed), as of the instant.
    state: Mutex<(f64, tokio::time::Instant)>,
}

impl SpeedCap {
    /// A cap of `mbps` megabits per second; None for 0 (no cap).
    fn megabits(mbps: u64) -> Option<Self> {
        (mbps > 0).then(|| Self {
            rate: mbps as f64 * 1_000_000.0 / 8.0,
            state: Mutex::new((0.0, tokio::time::Instant::now())),
        })
    }

    async fn take(&self, n: usize) {
        let wait = {
            let mut s = self.state.lock().unwrap();
            let now = tokio::time::Instant::now();
            // A quarter second of unused rate may be spent at once.
            s.0 = (s.0 + now.duration_since(s.1).as_secs_f64() * self.rate).min(self.rate / 4.0);
            s.1 = now;
            s.0 -= n as f64;
            (s.0 < 0.0).then(|| Duration::from_secs_f64(-s.0 / self.rate))
        };
        if let Some(wait) = wait {
            tokio::time::sleep(wait).await;
        }
    }
}

/// How [`Heads::fetch`] went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched {
    /// Downloaded now.
    Downloaded(HeadFile),
    /// Already on disk.
    Existing(HeadFile),
    /// The same file is being downloaded.
    Busy,
}

impl Heads {
    pub fn new() -> Self {
        Self::default()
    }

    /// Downloads capped at `mbps` megabits per second all together (0: no cap).
    pub fn with_limit(mbps: u64) -> Self {
        Self {
            inner: Arc::new(Inner {
                cap: SpeedCap::megabits(mbps),
                ..Inner::default()
            }),
        }
    }

    /// Make sure the saved audio of `key` (the encode `stream` points at) is in `dir`: reuse it,
    /// or download it ([`local_bytes`] of it) with one bounded range request.
    pub async fn fetch(&self, client: &Client, stream: &StreamInfo, key: &HeadKey, dir: &Path) -> io::Result<Fetched> {
        let want = local_bytes(key.len, stream.duration_ms);
        if let Some(h) = lookup(dir, key).await.filter(|h| h.len >= want) {
            return Ok(Fetched::Existing(h));
        }
        let path = dir.join(key.file_name());
        if !self.inner.busy.lock().unwrap().insert(path.clone()) {
            return Ok(Fetched::Busy);
        }
        let _busy = BusyGuard {
            inner: self.inner.clone(),
            path: path.clone(),
        };
        wait_until_available(stream).await?;
        let _permit = self.inner.downloads.acquire().await.map_err(io::Error::other)?;
        let part = PathBuf::from(format!("{}.part", path.display()));
        let started = std::time::Instant::now();
        let res = tokio::time::timeout(DOWNLOAD_TIMEOUT, download(client, stream, key.len, want, &part, RANGE_PIECE, self.inner.cap.as_ref())).await;
        let res = match res {
            Ok(r) => r,
            Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, format!("download took over {DOWNLOAD_TIMEOUT:?}"))),
        };
        if let Err(e) = res {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e);
        }
        tokio::fs::rename(&part, &path).await?;
        let head = HeadFile { path, len: want };
        debug!(
            id = %key.id,
            format = %key.format,
            bytes = want,
            whole = want == key.len,
            took_ms = started.elapsed().as_millis() as u64,
            "track audio saved"
        );
        Ok(Fetched::Downloaded(head))
    }
}

struct BusyGuard {
    inner: Arc<Inner>,
    path: PathBuf,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.inner.busy.lock().unwrap().remove(&self.path);
    }
}

/// Sleep until the URL may be requested (requesting it earlier gets it refused for good).
async fn wait_until_available(stream: &StreamInfo) -> io::Result<()> {
    let Some(at) = stream.available_at else { return Ok(()) };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let wait_ms = at * 1000 + 750 - now_ms;
    if at * 1000 <= now_ms || wait_ms <= 0 {
        return Ok(());
    }
    let wait = Duration::from_millis(wait_ms as u64);
    if wait > MAX_AVAILABILITY_WAIT {
        return Err(io::Error::other("the stream is not available yet"));
    }
    tokio::time::sleep(wait).await;
    Ok(())
}

/// `bytes=0-(n-1)` of the stream into `part` (its folder made if needed), in range requests of at
/// most `piece` bytes.
async fn download(
    client: &Client,
    stream: &StreamInfo,
    total: u64,
    n: u64,
    part: &Path,
    piece: u64,
    cap: Option<&SpeedCap>,
) -> io::Result<()> {
    if let Some(dir) = part.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let mut file = tokio::fs::File::create(part).await?;
    let mut written: u64 = 0;
    while written < n {
        let last = (written + piece.max(1)).min(n) - 1;
        let mut body = fetch_range(client.clone(), stream.url.clone(), stream_headers(stream), total, written, last).await?;
        let mut got = 0;
        while let Some(chunk) = body.next().await {
            let chunk = chunk?;
            let take = (last + 1 - written).min(chunk.len() as u64) as usize;
            if let Some(cap) = cap {
                cap.take(take).await;
            }
            file.write_all(&chunk[..take]).await?;
            written += take as u64;
            got += take;
            if written > last {
                break;
            }
        }
        if got == 0 {
            break;
        }
    }
    file.flush().await?;
    if written != n {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("the download ended after {written} of {n} bytes"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{net::SocketAddr, sync::Mutex as StdMutex};

    use axum::{extract::State, http::HeaderMap as AxumHeaders, response::IntoResponse, routing::get, Router};

    use super::*;

    #[derive(Clone)]
    struct Server {
        data: Arc<Vec<u8>>,
        ranges: Arc<StdMutex<Vec<String>>>,
    }

    async fn serve(State(s): State<Server>, headers: AxumHeaders) -> axum::response::Response {
        let range = headers.get("range").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
        s.ranges.lock().unwrap().push(range.clone());
        let len = s.data.len() as u64;
        let Some((a, b)) = range.strip_prefix("bytes=").and_then(|r| r.split_once('-')) else {
            return axum::http::StatusCode::FORBIDDEN.into_response();
        };
        let (a, b): (u64, u64) = (a.parse().unwrap(), b.parse().unwrap());
        if a > b || b >= len {
            return axum::http::StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        }
        let body = s.data[a as usize..=b as usize].to_vec();
        (
            axum::http::StatusCode::PARTIAL_CONTENT,
            [("content-range", format!("bytes {a}-{b}/{len}"))],
            body,
        )
            .into_response()
    }

    async fn start(size: usize) -> (String, Server) {
        let server = Server {
            data: Arc::new((0..size).map(|i| (i % 251) as u8).collect()),
            ranges: Arc::default(),
        };
        let app = Router::new().route("/videoplayback", get(serve)).with_state(server.clone());
        let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}/videoplayback?itag=251&clen={size}"), server)
    }

    fn stream(url: &str, duration_ms: Option<u64>) -> StreamInfo {
        StreamInfo {
            url: url.to_owned(),
            http_headers: Vec::new(),
            expires_at: i64::MAX,
            container: Some("webm".into()),
            codec: Some("opus".into()),
            format_id: Some("251".into()),
            protocol: Some("https".into()),
            is_opus: true,
            needs_ytdlp: false,
            duration_ms,
            available_at: None,
        }
    }

    fn tmp() -> PathBuf {
        std::env::temp_dir().join(format!("lynx-heads-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn up_to_twenty_minutes_is_saved_whole() {
        assert_eq!(local_bytes(4_000_000, Some(200_000)), 4_000_000);
        assert_eq!(local_bytes(24_000_000, Some(FULL_MAX_MS)), 24_000_000);
        // 30 minutes: the first 20 (two thirds) plus slack.
        assert_eq!(local_bytes(36_000_000, Some(30 * 60 * 1000)), 24_000_000 + HEADER_SLACK);
        // Unknown duration: whole when small, else a short head.
        assert_eq!(local_bytes(5_000_000, None), 5_000_000);
        assert_eq!(local_bytes(100_000_000, None), FALLBACK_HEAD_BYTES);
    }

    #[test]
    fn file_names_round_trip_any_id() {
        let s = stream("https://x.googlevideo.com/videoplayback?itag=251&clen=1000", None);
        let k = HeadKey::of("a-b_c.d", &s).unwrap();
        assert_eq!((k.format.as_str(), k.len), ("251", 1000));
        assert_eq!(HeadKey::parse(&k.file_name()), Some(k.clone()));
        assert!(HeadKey::of("abc", &stream("https://example.com/a.opus", None)).is_none());
        let mut fragmented = s.clone();
        fragmented.needs_ytdlp = true;
        assert!(HeadKey::of("abc", &fragmented).is_none());
        for bad in ["x.bin", "zz.251.10.bin", "6162.251.ten.bin", "notes.txt"] {
            assert!(HeadKey::parse(bad).is_none(), "{bad}");
        }
    }

    /// One bounded range request saves the whole track; a second fetch reuses the file.
    #[tokio::test]
    async fn download_whole_once_then_reuse() {
        const SIZE: usize = 2_000_000;
        let (url, server) = start(SIZE).await;
        let s = stream(&url, Some(100_000));
        let key = HeadKey::of("vid", &s).unwrap();
        let heads = Heads::new();
        let dir = tmp().join("audio");
        let client = Client::new();
        let got = heads.fetch(&client, &s, &key, &dir).await.unwrap();
        let Fetched::Downloaded(file) = got else { panic!("{got:?}") };
        assert_eq!(file.len, SIZE as u64, "a short track is saved whole");
        assert_eq!(file.path, dir.join(key.file_name()));
        assert_eq!(std::fs::read(&file.path).unwrap(), *server.data);
        assert_eq!(*server.ranges.lock().unwrap(), vec![format!("bytes=0-{}", SIZE - 1)]);
        let again = heads.fetch(&client, &s, &key, &dir).await.unwrap();
        assert_eq!(again, Fetched::Existing(file.clone()));
        assert_eq!(server.ranges.lock().unwrap().len(), 1, "no second request");
        assert_eq!(find_full(&dir, "vid").await, Some((key.clone(), file)));
        assert!(find_full(&dir, "other").await.is_none());
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    /// A download bigger than one piece goes in consecutive range requests (YouTube slows down a
    /// large one) and gives the exact bytes.
    #[tokio::test]
    async fn a_big_download_goes_in_pieces() {
        const SIZE: usize = 2_000_000;
        let (url, server) = start(SIZE).await;
        let s = stream(&url, Some(100_000));
        let dir = tmp();
        let part = dir.join("x.part");
        download(&Client::new(), &s, SIZE as u64, SIZE as u64, &part, 700_000, None).await.unwrap();
        assert_eq!(std::fs::read(&part).unwrap(), *server.data);
        assert_eq!(
            *server.ranges.lock().unwrap(),
            vec!["bytes=0-699999", "bytes=700000-1399999", "bytes=1400000-1999999"]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A channel joining a jam takes the host's saved audio (not its partial downloads), keeping
    /// what it has already.
    #[tokio::test]
    async fn a_jam_member_adopts_the_hosts_saved_audio() {
        let (host, member) = (tmp(), tmp());
        std::fs::create_dir_all(&host).unwrap();
        let key = |id: &str| HeadKey { id: id.into(), format: "251".into(), len: 3 };
        std::fs::write(host.join(key("a").file_name()), b"abc").unwrap();
        std::fs::write(host.join(key("b").file_name()), b"abc").unwrap();
        std::fs::write(host.join(format!("{}.part", key("c").file_name())), b"a").unwrap();
        std::fs::create_dir_all(&member).unwrap();
        std::fs::write(member.join(key("b").file_name()), b"xyz").unwrap();
        assert_eq!(adopt_from(&host, &member).await, 1);
        assert!(find_full(&member, "a").await.is_some());
        assert_eq!(std::fs::read(member.join(key("b").file_name())).unwrap(), b"xyz", "kept its own");
        assert!(find_full(&member, "c").await.is_none(), "partial downloads are not taken");
        assert_eq!(adopt_from(&tmp(), &member).await, 0, "a host with nothing saved");
        let _ = std::fs::remove_dir_all(host);
        let _ = std::fs::remove_dir_all(member);
    }

    /// A long track keeps only its first twenty minutes, and is not "whole".
    #[tokio::test]
    async fn a_long_track_keeps_its_start() {
        const SIZE: usize = 300_000;
        let (url, _server) = start(SIZE).await;
        let s = stream(&url, Some(3 * FULL_MAX_MS));
        let key = HeadKey::of("long", &s).unwrap();
        let dir = tmp();
        let got = Heads::new().fetch(&Client::new(), &s, &key, &dir).await.unwrap();
        let Fetched::Downloaded(file) = got else { panic!("{got:?}") };
        assert_eq!(file.len, 100_000 + HEADER_SLACK);
        assert_eq!(lookup(&dir, &key).await, Some(file));
        assert!(find_full(&dir, "long").await.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Only the window's videos stay; other files in the folder go.
    #[tokio::test]
    async fn keep_only_the_window() {
        let dir = tmp();
        std::fs::create_dir_all(&dir).unwrap();
        let key = |id: &str| HeadKey {
            id: id.into(),
            format: "251".into(),
            len: 3,
        };
        for id in ["prev", "cur", "next", "old"] {
            std::fs::write(dir.join(key(id).file_name()), [1, 2, 3]).unwrap();
        }
        std::fs::write(dir.join(format!("{}.part", key("gone").file_name())), [1]).unwrap();
        let keep: HashSet<String> = ["prev", "cur", "next"].map(String::from).into();
        assert_eq!(keep_only(&dir, &keep).await, 2);
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| HeadKey::parse(e.unwrap().file_name().to_str().unwrap()).unwrap().id)
            .collect();
        left.sort();
        assert_eq!(left, ["cur", "next", "prev"]);
        assert_eq!(keep_only(&tmp(), &keep).await, 0, "a missing folder is fine");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A refused range request leaves no file behind.
    #[tokio::test]
    async fn failed_download_leaves_nothing() {
        let (url, server) = start(1000).await;
        // Claim a longer stream than served: the range is out of bounds (416).
        let s = stream(&url.replace("clen=1000", "clen=5000000"), Some(10_000));
        let key = HeadKey::of("vid", &s).unwrap();
        let dir = tmp();
        assert!(Heads::new().fetch(&Client::new(), &s, &key, &dir).await.is_err());
        assert!(!dir.join(key.file_name()).exists());
        assert!(std::fs::read_dir(&dir).map(|d| d.count()).unwrap_or(0) == 0);
        assert!(lookup(&dir, &key).await.is_none());
        assert_eq!(server.ranges.lock().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 8 Mbit/s is 1 MB/s: 3 MB in pieces take about 3 s (less the quarter-second burst), and two
    /// downloads at once share the same rate.
    #[tokio::test(start_paused = true)]
    async fn downloads_share_the_speed_cap() {
        let cap = Arc::new(SpeedCap::megabits(8).unwrap());
        let t = tokio::time::Instant::now();
        for _ in 0..30 {
            cap.take(100_000).await;
        }
        let one = t.elapsed();
        assert!(one >= Duration::from_millis(2_700) && one <= Duration::from_millis(3_100), "{one:?}");

        tokio::time::sleep(Duration::from_secs(5)).await;
        let t = tokio::time::Instant::now();
        let a = tokio::spawn({
            let cap = cap.clone();
            async move {
                for _ in 0..15 {
                    cap.take(100_000).await;
                }
            }
        });
        for _ in 0..15 {
            cap.take(100_000).await;
        }
        a.await.unwrap();
        let both = t.elapsed();
        assert!(both >= Duration::from_millis(2_700) && both <= Duration::from_millis(3_200), "{both:?}");
        assert!(SpeedCap::megabits(0).is_none());
    }
}
