//! Persistent log files under `APPDATA_DIR/logs`, kept across restarts:
//!
//! - `system/`: Lynx at debug level (other crates at info), to dig into a failure the console
//!   does not explain.
//! - `panel/`: what the admin panel's live view shows (the `LOG_LEVEL` filter).
//!
//! One file per day (`lynx-YYYY-MM-DD.log`, in the log zone). Each folder keeps at most
//! [`KEEP_DAYS`] days and [`MAX_BYTES`]: past either, the oldest day is deleted; when today's file
//! alone reaches the size limit, its oldest lines are cut [`TRIM_CHUNK`] at a time.
//!
//! Lines are redacted like the live view (tokens, cookies, `Authorization`, URL secrets) and one
//! event is one line (newlines in a message are written as `\n`). Logging never waits on the
//! disk: lines go through a bounded queue to a writer thread, and are dropped (and counted) when
//! the queue is full.

use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError, SyncSender, TrySendError},
        Mutex,
    },
    time::Duration,
};

use chrono::{NaiveDate, Utc};
use chrono_tz::Tz;
use serde::Serialize;
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::{layer::Context, Layer};

use crate::{log_time, logs};

/// Days kept per folder (today included).
pub const KEEP_DAYS: i64 = 14;
/// Most bytes per folder.
pub const MAX_BYTES: u64 = 1 << 30;
/// Cut from the start of today's file when it alone reaches [`MAX_BYTES`].
pub const TRIM_CHUNK: u64 = 10 << 20;
/// Lines waiting for the writer thread; more are dropped.
const QUEUE: usize = 16_384;
/// Buffered lines reach the disk at least this often (warnings and errors at once).
const FLUSH_EVERY: Duration = Duration::from_secs(1);
/// Longest line written (characters).
const MAX_LINE: usize = 16_000;

/// The two log folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    System,
    Panel,
}

impl Kind {
    pub fn dir_name(self) -> &'static str {
        match self {
            Kind::System => "system",
            Kind::Panel => "panel",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "system" => Some(Kind::System),
            "panel" => Some(Kind::Panel),
            _ => None,
        }
    }
}

pub fn dir(appdata: &Path, kind: Kind) -> PathBuf {
    appdata.join("logs").join(kind.dir_name())
}

pub fn file_name(date: NaiveDate) -> String {
    format!("lynx-{}.log", date.format("%Y-%m-%d"))
}

/// The day of a log file name; anything else in the folder is ignored (and never deleted).
pub fn parse_file_name(name: &str) -> Option<NaiveDate> {
    let day = name.strip_prefix("lynx-")?.strip_suffix(".log")?;
    if day.len() != 10 {
        return None;
    }
    NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()
}

/// Day and size of every log file in `dir`, oldest first.
pub fn list(dir: &Path) -> Vec<(NaiveDate, u64)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(NaiveDate, u64)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let date = parse_file_name(e.file_name().to_str()?)?;
            // Not the directory entry's metadata: on Windows its size lags for an open file.
            let meta = fs::metadata(e.path()).ok()?;
            meta.is_file().then_some((date, meta.len()))
        })
        .collect();
    out.sort();
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub keep_days: i64,
    pub max_bytes: u64,
    pub trim_chunk: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            keep_days: KEEP_DAYS,
            max_bytes: MAX_BYTES,
            trim_chunk: TRIM_CHUNK,
        }
    }
}

/// One folder's files: today's open file plus the sizes of every day.
pub struct Writer {
    dir: PathBuf,
    limits: Limits,
    current: Option<(NaiveDate, BufWriter<File>)>,
    sizes: BTreeMap<NaiveDate, u64>,
}

impl Writer {
    pub fn open(dir: PathBuf, limits: Limits) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let sizes = list(&dir).into_iter().collect();
        Ok(Self {
            dir,
            limits,
            current: None,
            sizes,
        })
    }

    fn total(&self) -> u64 {
        self.sizes.values().sum()
    }

    /// Append one line (without its newline) to the file of `today`.
    pub fn write_line(&mut self, line: &str, today: NaiveDate) -> io::Result<()> {
        if self.current.as_ref().map(|(d, _)| *d) != Some(today) {
            self.flush()?;
            self.current = None;
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.dir.join(file_name(today)))?;
            let size = file.metadata()?.len();
            self.sizes.insert(today, size);
            self.current = Some((today, BufWriter::new(file)));
            self.drop_old_days(today);
        }
        let (_, w) = self.current.as_mut().expect("opened above");
        w.write_all(line.as_bytes())?;
        w.write_all(b"\n")?;
        *self.sizes.entry(today).or_default() += line.len() as u64 + 1;
        if self.total() > self.limits.max_bytes {
            self.enforce_size(today)?;
        }
        Ok(())
    }

    pub fn flush(&mut self) -> io::Result<()> {
        match self.current.as_mut() {
            Some((_, w)) => w.flush(),
            None => Ok(()),
        }
    }

    /// Delete the days past [`Limits::keep_days`] (today counts as one).
    fn drop_old_days(&mut self, today: NaiveDate) {
        let first_kept = today - chrono::Duration::days(self.limits.keep_days - 1);
        let old: Vec<NaiveDate> = self.sizes.keys().copied().filter(|d| *d < first_kept).collect();
        for d in old {
            self.delete_day(d);
        }
    }

    fn delete_day(&mut self, day: NaiveDate) {
        match fs::remove_file(self.dir.join(file_name(day))) {
            Ok(()) => {
                self.sizes.remove(&day);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.sizes.remove(&day);
            }
            // Kept in the sizes: tried again next time (a file open elsewhere on Windows).
            Err(e) => eprintln!("lynx: could not delete old log {}: {e}", file_name(day)),
        }
    }

    /// Over [`Limits::max_bytes`]: delete the oldest days first; with only today left, cut the
    /// start of today's file.
    fn enforce_size(&mut self, today: NaiveDate) -> io::Result<()> {
        while self.total() > self.limits.max_bytes {
            let oldest = self.sizes.keys().copied().find(|d| *d != today);
            match oldest {
                Some(d) => {
                    let before = self.sizes.len();
                    self.delete_day(d);
                    if self.sizes.len() == before {
                        break; // could not delete it: do not spin
                    }
                }
                None => {
                    // The file is reopened after the cut (it is replaced on disk).
                    self.flush()?;
                    self.current = None;
                    let path = self.dir.join(file_name(today));
                    let size = trim_front(&path, self.limits.trim_chunk)?;
                    self.sizes.insert(today, size);
                    let file = OpenOptions::new().create(true).append(true).open(&path)?;
                    self.current = Some((today, BufWriter::new(file)));
                    if size == 0 {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Drop at least `chunk` bytes from the start of `path`, cutting at a line boundary. Returns the
/// new size.
pub fn trim_front(path: &Path, chunk: u64) -> io::Result<u64> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if len <= chunk {
        drop(file);
        File::create(path)?;
        return Ok(0);
    }
    // First line start at or after `chunk`.
    file.seek(SeekFrom::Start(chunk))?;
    let mut cut = chunk;
    let mut buf = [0u8; 8192];
    'find: loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            cut = len;
            break;
        }
        for (i, b) in buf[..n].iter().enumerate() {
            if *b == b'\n' {
                cut += i as u64 + 1;
                break 'find;
            }
        }
        cut += n as u64;
    }
    let tmp = path.with_extension("log.tmp");
    {
        file.seek(SeekFrom::Start(cut))?;
        let mut out = BufWriter::new(File::create(&tmp)?);
        io::copy(&mut file, &mut out)?;
        out.flush()?;
    }
    drop(file);
    fs::rename(&tmp, path)?;
    Ok(len - cut)
}

enum Msg {
    Line { text: String, urgent: bool },
    Flush(SyncSender<()>),
}

/// Senders of the running writers, for [`flush_all`] at shutdown.
static WRITERS: Mutex<Vec<SyncSender<Msg>>> = Mutex::new(Vec::new());

/// A tracing layer that appends every event it gets to one folder (give it its filter with
/// `with_filter`).
pub struct FileLayer {
    tx: SyncSender<Msg>,
    tz: Option<Tz>,
    dropped: AtomicU64,
}

impl FileLayer {
    /// Start the writer thread of `dir`. Never panics: an unusable folder gives an error.
    pub fn start(dir: PathBuf, tz: Option<Tz>, limits: Limits) -> io::Result<Self> {
        let mut writer = Writer::open(dir.clone(), limits)?;
        let (tx, rx) = mpsc::sync_channel::<Msg>(QUEUE);
        std::thread::Builder::new()
            .name(format!("lynx-log-{}", dir.file_name().and_then(|n| n.to_str()).unwrap_or("file")))
            .spawn(move || {
                let mut failing = false;
                loop {
                    let today = log_time::local_date(Utc::now(), tz);
                    let result = match rx.recv_timeout(FLUSH_EVERY) {
                        Ok(Msg::Line { text, urgent }) => writer
                            .write_line(&text, today)
                            .and_then(|()| if urgent { writer.flush() } else { Ok(()) }),
                        Ok(Msg::Flush(ack)) => {
                            let r = writer.flush();
                            let _ = ack.send(());
                            r
                        }
                        Err(RecvTimeoutError::Timeout) => writer.flush(),
                        Err(RecvTimeoutError::Disconnected) => {
                            let _ = writer.flush();
                            return;
                        }
                    };
                    // Not through tracing (it would come back here); once per failing stretch.
                    match result {
                        Err(e) if !failing => {
                            failing = true;
                            eprintln!("lynx: writing the log file in {} failed: {e}", dir.display());
                        }
                        Ok(()) => failing = false,
                        Err(_) => {}
                    }
                }
            })?;
        WRITERS.lock().unwrap_or_else(|p| p.into_inner()).push(tx.clone());
        Ok(Self {
            tx,
            tz,
            dropped: AtomicU64::new(0),
        })
    }

    fn send(&self, text: String, urgent: bool) {
        match self.tx.try_send(Msg::Line { text, urgent }) {
            Ok(()) => {
                let lost = self.dropped.swap(0, Ordering::Relaxed);
                if lost > 0 {
                    let note = format!(
                        "{}  WARN lynx::logfile: {lost} log lines were dropped (the log writer fell behind)",
                        log_time::format(Utc::now(), self.tz)
                    );
                    let _ = self.tx.try_send(Msg::Line { text: note, urgent: true });
                }
            }
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }
}

/// `<time> <LEVEL> <target>: <message fields>`, one line, redacted.
pub fn format_line(time: &str, level: &Level, target: &str, text: &str) -> String {
    let text = crate::discord::ui::truncate(text, MAX_LINE);
    let line = format!("{time} {:>5} {target}: {}", level_label(level), text.replace('\r', "").replace('\n', "\\n"));
    logs::redact(&line)
}

fn level_label(level: &Level) -> &'static str {
    match *level {
        Level::ERROR => "ERROR",
        Level::WARN => "WARN",
        Level::INFO => "INFO",
        Level::DEBUG => "DEBUG",
        Level::TRACE => "TRACE",
    }
}

impl<S: Subscriber> Layer<S> for FileLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let level = *event.metadata().level();
        let (target, text) = logs::event_text(event);
        let time = log_time::format(Utc::now(), self.tz);
        self.send(format_line(&time, &level, &target, &text), level <= Level::WARN);
    }
}

/// Write out what every log writer still buffers (at shutdown). Waits up to 2 s per writer.
pub fn flush_all() {
    let writers = WRITERS.lock().unwrap_or_else(|p| p.into_inner()).clone();
    for tx in writers {
        let (ack, done) = mpsc::sync_channel(1);
        if tx.try_send(Msg::Flush(ack)).is_ok() {
            let _ = done.recv_timeout(Duration::from_secs(2));
        }
    }
}

/// The `system` and `panel` layers for `appdata`; a folder that cannot be used is reported on
/// stderr and left out (the bot runs without it).
pub fn start(appdata: &Path, tz: Option<Tz>) -> (Option<FileLayer>, Option<FileLayer>) {
    let open = |kind: Kind| match FileLayer::start(dir(appdata, kind), tz, Limits::default()) {
        Ok(l) => Some(l),
        Err(e) => {
            eprintln!("lynx: log files in {} are off: {e}", dir(appdata, kind).display());
            None
        }
    };
    (open(Kind::System), open(Kind::Panel))
}

/// A line of a log file as the admin panel shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileLine {
    /// Byte offset of the line in its file (the cursor for older lines).
    pub offset: u64,
    pub time: String,
    /// `error`, `warn`, `info`, `debug` or `trace`; empty for a line in another shape.
    pub level: String,
    pub target: String,
    pub text: String,
}

/// Split `<time> <LEVEL> <target>: <text>`; a line in another shape is all text.
pub fn parse_line(offset: u64, line: &str) -> FileLine {
    let other = || FileLine {
        offset,
        time: String::new(),
        level: String::new(),
        target: String::new(),
        text: line.to_owned(),
    };
    let Some((time, rest)) = line.split_once(' ') else {
        return other();
    };
    let rest = rest.trim_start();
    let Some((level, rest)) = rest.split_once(' ') else {
        return other();
    };
    let level = match level {
        "ERROR" => "error",
        "WARN" => "warn",
        "INFO" => "info",
        "DEBUG" => "debug",
        "TRACE" => "trace",
        _ => return other(),
    };
    let Some((target, text)) = rest.split_once(": ") else {
        return other();
    };
    FileLine {
        offset,
        time: time.to_owned(),
        level: level.to_owned(),
        target: target.to_owned(),
        text: text.to_owned(),
    }
}

fn severity(level: &str) -> u8 {
    match level {
        "error" => 0,
        "warn" => 1,
        "info" => 2,
        "debug" => 3,
        _ => 4,
    }
}

/// What a page of a log file keeps.
#[derive(Debug, Clone, Default)]
pub struct LineFilter {
    /// Lines at this level or more severe (`error` < `warn` < `info` < `debug` < `trace`).
    pub min_level: Option<String>,
    /// Case-insensitive text anywhere in the line.
    pub search: Option<String>,
}

impl LineFilter {
    fn keeps(&self, line: &FileLine, raw: &str) -> bool {
        if let Some(min) = &self.min_level {
            if line.level.is_empty() || severity(&line.level) > severity(min) {
                return false;
            }
        }
        match &self.search {
            Some(q) => raw.to_lowercase().contains(q.as_str()),
            None => true,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    /// Newest first.
    pub lines: Vec<FileLine>,
    /// Pass as `before` for older lines; none at the start of the file.
    pub next: Option<u64>,
}

/// Bytes read per step backwards.
const BLOCK: u64 = 256 * 1024;

/// Up to `limit` lines that pass `filter`, newest first, from the lines that end before byte
/// `before` (the end of the file without it). Reads at most `max_scan` bytes per call; a page
/// cut short by it still says where to go on.
pub fn read_page(path: &Path, before: Option<u64>, limit: usize, filter: &LineFilter, max_scan: u64) -> io::Result<Page> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let end = before.unwrap_or(len).min(len);
    // `pending` holds the bytes [pos, cursor) not turned into lines yet.
    let mut pending: Vec<u8> = Vec::new();
    let mut pos = end;
    let mut cursor = end;
    let mut scanned = 0u64;
    let mut lines = Vec::new();
    // A last line still being written (no newline yet) counts as a line.
    let mut first = true;
    loop {
        if pos > 0 && scanned < max_scan {
            let start = pos.saturating_sub(BLOCK);
            let mut block = vec![0u8; (pos - start) as usize];
            file.seek(SeekFrom::Start(start))?;
            file.read_exact(&mut block)?;
            scanned += pos - start;
            if first && end == len && block.last().is_some_and(|b| *b != b'\n') {
                block.push(b'\n');
                cursor += 1;
            }
            first = false;
            block.extend_from_slice(&pending);
            pending = block;
            pos = start;
        } else if pos > 0 {
            // Scan budget spent: go on from here next time.
            return Ok(Page {
                lines,
                next: Some(cursor.min(len)),
            });
        }
        // Complete lines: each one ends with a newline and starts after another (or at byte 0).
        while pending.len() > 1 || (pos == 0 && !pending.is_empty()) {
            let body_end = pending.len() - 1; // the line's own newline
            let start = match pending[..body_end].iter().rposition(|b| *b == b'\n') {
                Some(i) => i + 1,
                None if pos == 0 => 0,
                None => break, // its start is in an earlier block
            };
            let offset = pos + start as u64;
            let raw = String::from_utf8_lossy(&pending[start..body_end]).into_owned();
            pending.truncate(start);
            cursor = offset;
            if raw.is_empty() {
                continue;
            }
            let line = parse_line(offset, &raw);
            if filter.keeps(&line, &raw) {
                lines.push(line);
                if lines.len() >= limit {
                    return Ok(Page {
                        lines,
                        next: (cursor > 0).then_some(cursor),
                    });
                }
            }
        }
        if pos == 0 {
            return Ok(Page { lines, next: None });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("lynx-logfile-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, d).unwrap()
    }

    fn small(max_bytes: u64, trim_chunk: u64) -> Limits {
        Limits {
            keep_days: KEEP_DAYS,
            max_bytes,
            trim_chunk,
        }
    }

    #[test]
    fn events_reach_the_file_redacted() {
        use tracing_subscriber::layer::SubscriberExt;
        let dir = tmp_dir();
        let layer = FileLayer::start(dir.clone(), None, Limits::default()).unwrap();
        let subscriber = tracing_subscriber::registry().with(layer);
        let session = "b".repeat(64);
        tracing::subscriber::with_default(subscriber, || {
            tracing::debug!(guild = 5u64, "resolving with token {session}");
            tracing::warn!(error = "boom
two", "stream failed");
        });
        flush_all();
        let files = list(&dir);
        assert_eq!(files.len(), 1);
        let text = fs::read_to_string(dir.join(file_name(files[0].0))).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(lines[0].contains("DEBUG") && lines[0].contains("[redacted]") && !lines[0].contains(&session));
        let warn = parse_line(0, lines[1]);
        assert_eq!(warn.level, "warn");
        assert!(warn.text.contains("stream failed") && warn.text.contains("boom"), "{}", warn.text);
    }

    #[test]
    fn file_names() {
        assert_eq!(file_name(day(3)), "lynx-2026-12-03.log");
        assert_eq!(parse_file_name("lynx-2026-12-03.log"), Some(day(3)));
        for bad in ["lynx-2026-12-3.log", "lynx-2026-13-01.log", "other.log", "lynx-2026-12-03.log.tmp"] {
            assert_eq!(parse_file_name(bad), None, "{bad}");
        }
        assert_eq!(Kind::parse("system"), Some(Kind::System));
        assert_eq!(Kind::parse("../x"), None);
    }

    #[test]
    fn day_15_deletes_the_oldest_day() {
        let dir = tmp_dir();
        let mut w = Writer::open(dir.clone(), Limits::default()).unwrap();
        for d in 1..=15 {
            w.write_line(&format!("line of day {d}"), day(d)).unwrap();
        }
        w.flush().unwrap();
        let days: Vec<NaiveDate> = list(&dir).into_iter().map(|(d, _)| d).collect();
        assert_eq!(days.len(), 14);
        assert_eq!(days[0], day(2), "day 1 went on day 15");
        // A file that is not a log stays.
        fs::write(dir.join("notes.txt"), "keep").unwrap();
        w.write_line("x", day(16)).unwrap();
        assert!(dir.join("notes.txt").exists());
        assert_eq!(list(&dir)[0].0, day(3));
    }

    #[test]
    fn the_size_limit_deletes_the_oldest_day_first() {
        let dir = tmp_dir();
        let line = "x".repeat(99); // 100 bytes with its newline
        let mut w = Writer::open(dir.clone(), small(1000, 100)).unwrap();
        for _ in 0..4 {
            w.write_line(&line, day(1)).unwrap();
        }
        for _ in 0..4 {
            w.write_line(&line, day(2)).unwrap();
        }
        // Day 3 pushes the total over 1000: day 1 goes, days 2 and 3 stay whole.
        for _ in 0..3 {
            w.write_line(&line, day(3)).unwrap();
        }
        w.flush().unwrap();
        let files = list(&dir);
        assert_eq!(files, vec![(day(2), 400), (day(3), 300)]);
    }

    #[test]
    fn today_alone_over_the_limit_loses_its_oldest_lines() {
        let dir = tmp_dir();
        let mut w = Writer::open(dir.clone(), small(1000, 250)).unwrap();
        for i in 0..12 {
            // "line NN" + padding = 100 bytes with the newline.
            w.write_line(&format!("line {i:02}{}", "x".repeat(92)), day(5)).unwrap();
        }
        w.flush().unwrap();
        let text = fs::read_to_string(dir.join(file_name(day(5)))).unwrap();
        let first = text.lines().next().unwrap();
        // 1100 bytes after line 10: a cut of 250 (to the next line start: 300) leaves 800.
        assert!(first.starts_with("line 03"), "{first}");
        assert!(text.lines().last().unwrap().starts_with("line 11"));
        assert!(text.len() as u64 <= 1000);
        assert_eq!(list(&dir), vec![(day(5), text.len() as u64)]);
        // Writing goes on in the same file.
        w.write_line("after the cut", day(5)).unwrap();
        w.flush().unwrap();
        assert!(fs::read_to_string(dir.join(file_name(day(5)))).unwrap().ends_with("after the cut\n"));
    }

    #[test]
    fn trim_front_cuts_at_a_line_boundary() {
        let dir = tmp_dir();
        let p = dir.join("x.log");
        fs::write(&p, "aaaa\nbbbb\ncccc\n").unwrap();
        assert_eq!(trim_front(&p, 2).unwrap(), 10);
        assert_eq!(fs::read_to_string(&p).unwrap(), "bbbb\ncccc\n");
        assert_eq!(trim_front(&p, 50).unwrap(), 0);
        assert_eq!(fs::read_to_string(&p).unwrap(), "");
    }

    #[test]
    fn lines_are_redacted_and_single_line() {
        let session = "a".repeat(64);
        let line = format_line(
            "2026-12-10T17:29:52.162338-05:00",
            &Level::WARN,
            "lynx::player",
            &format!("failed\nsecond line token {session} url=https://x.googlevideo.com/videoplayback?id=1&sig=SECRET&lsig=OTHER"),
        );
        assert!(!line.contains('\n'));
        assert!(line.contains("failed\\nsecond line"), "{line}");
        assert!(!line.contains(&session) && !line.contains("SECRET") && !line.contains("OTHER"), "{line}");
        let parsed = parse_line(7, &line);
        assert_eq!((parsed.level.as_str(), parsed.target.as_str()), ("warn", "lynx::player"));
        assert_eq!(parsed.time, "2026-12-10T17:29:52.162338-05:00");
        assert!(parsed.text.starts_with("failed"));
        assert_eq!(parse_line(0, "free text").text, "free text");
    }

    fn write_lines(n: usize) -> (PathBuf, Vec<String>) {
        let p = tmp_dir().join("lynx-2026-12-10.log");
        let lines: Vec<String> = (0..n)
            .map(|i| {
                let level = if i % 10 == 0 { "ERROR" } else if i % 3 == 0 { "WARN" } else { "DEBUG" };
                format!("2026-12-10T00:00:{:02}Z {level:>5} lynx::t: event {i}", i % 60)
            })
            .collect();
        fs::write(&p, lines.join("\n") + "\n").unwrap();
        (p, lines)
    }

    #[test]
    fn read_page_goes_backwards_with_a_cursor() {
        let (p, lines) = write_lines(5000);
        let all = LineFilter::default();
        let first = read_page(&p, None, 3, &all, u64::MAX).unwrap();
        let texts: Vec<&str> = first.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["event 4999", "event 4998", "event 4997"]);
        let second = read_page(&p, first.next, 2, &all, u64::MAX).unwrap();
        assert_eq!(second.lines[0].text, "event 4996");
        // Every line once, across pages, down to the first one.
        let mut seen = Vec::new();
        let mut before = None;
        loop {
            let page = read_page(&p, before, 700, &all, u64::MAX).unwrap();
            seen.extend(page.lines.iter().map(|l| l.text.clone()));
            match page.next {
                Some(n) => before = Some(n),
                None => break,
            }
        }
        assert_eq!(seen.len(), lines.len());
        assert_eq!(seen.last().unwrap(), "event 0");
        let offset = read_page(&p, None, 1, &all, u64::MAX).unwrap().lines[0].offset;
        let raw = fs::read(&p).unwrap();
        assert!(raw[offset as usize..].starts_with(lines[4999].as_bytes()));
    }

    #[test]
    fn read_page_filters_and_respects_the_scan_budget() {
        let (p, _) = write_lines(5000);
        let errors = LineFilter {
            min_level: Some("error".into()),
            search: None,
        };
        let page = read_page(&p, None, 1000, &errors, u64::MAX).unwrap();
        assert_eq!(page.lines.len(), 500);
        assert!(page.lines.iter().all(|l| l.level == "error"));
        let warn_up = LineFilter {
            min_level: Some("warn".into()),
            search: Some("event 49".into()),
        };
        let page = read_page(&p, None, 1000, &warn_up, u64::MAX).unwrap();
        assert!(page.lines.iter().all(|l| l.level != "debug" && l.text.contains("event 49")));
        assert!(!page.lines.is_empty());
        // A small budget returns early (fewer lines than asked) with a cursor to go on.
        let (big, _) = write_lines(40_000);
        let page = read_page(&big, None, 4000, &errors, BLOCK).unwrap();
        assert!(page.next.is_some());
        assert!(!page.lines.is_empty() && page.lines.len() < 4000);
        let rest = read_page(&big, page.next, 1, &errors, BLOCK).unwrap();
        assert!(rest.lines[0].offset < page.lines.last().unwrap().offset);
    }

    #[test]
    fn read_page_handles_a_line_still_being_written_and_empty_files() {
        let p = tmp_dir().join("lynx-2026-12-11.log");
        fs::write(&p, "2026 INFO a: one\n2026 INFO a: two (no newline yet)").unwrap();
        let page = read_page(&p, None, 10, &LineFilter::default(), u64::MAX).unwrap();
        assert_eq!(page.lines.len(), 2);
        assert_eq!(page.lines[0].text, "two (no newline yet)");
        assert_eq!(page.next, None);
        fs::write(&p, "").unwrap();
        let page = read_page(&p, None, 10, &LineFilter::default(), u64::MAX).unwrap();
        assert!(page.lines.is_empty() && page.next.is_none());
    }
}
