//! Per-channel directories for stream files:
//! `DATA_DIR/streams/{guild_id}/{voice_channel_id}/{track_uid}/` (temporary fragments of one
//! track) and `.../{voice_channel_id}/audio/` (the channel's saved track audio, see
//! `player::heads`; kept across a restart so the resumed queue plays at once).

use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

use uuid::Uuid;

use super::ProcOwner;

/// A channel's saved track audio (see `player::heads`).
pub const AUDIO_DIR: &str = "audio";

#[derive(Debug, Clone)]
pub struct StreamDirs {
    root: PathBuf,
    max_bytes: u64,
}

impl StreamDirs {
    pub fn new(root: impl Into<PathBuf>, max_mb: u64) -> Self {
        Self { root: root.into(), max_bytes: max_mb.saturating_mul(1024 * 1024) }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn channel_path(&self, guild_id: u64, voice_channel_id: u64) -> PathBuf {
        self.root.join(guild_id.to_string()).join(voice_channel_id.to_string())
    }

    pub fn track_path(&self, guild_id: u64, voice_channel_id: u64, track_uid: Uuid) -> PathBuf {
        self.channel_path(guild_id, voice_channel_id).join(track_uid.to_string())
    }

    /// The channel's saved track audio.
    pub fn audio_path(&self, guild_id: u64, voice_channel_id: u64) -> PathBuf {
        self.channel_path(guild_id, voice_channel_id).join(AUDIO_DIR)
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Bytes used by everything under the root.
    pub async fn usage(&self) -> u64 {
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || dir_usage(&root).0).await.unwrap_or(0)
    }

    /// Create (if needed) and return the work dir for `owner`. Owners without a track get a
    /// fresh one-off dir that the caller should remove when done.
    pub async fn create_for(&self, owner: &ProcOwner) -> std::io::Result<PathBuf> {
        let uid = owner.track_uid.unwrap_or_else(Uuid::new_v4);
        let dir = self.track_path(owner.guild_id, owner.voice_channel_id, uid);
        tokio::fs::create_dir_all(&dir).await?;
        Ok(dir)
    }

    pub async fn remove_track(&self, guild_id: u64, voice_channel_id: u64, track_uid: Uuid) {
        remove(&self.track_path(guild_id, voice_channel_id, track_uid)).await;
    }

    /// Remove a whole voice channel session (and the guild dir if it became empty).
    pub async fn remove_channel(&self, guild_id: u64, voice_channel_id: u64) {
        remove(&self.channel_path(guild_id, voice_channel_id)).await;
        // Fails harmlessly when other channels of the guild still have dirs.
        let _ = tokio::fs::remove_dir(self.root.join(guild_id.to_string())).await;
    }

    /// Remove a channel's temporary track dirs but keep its saved audio (shutdown: the session
    /// resumes after the restart).
    pub async fn remove_channel_keep_audio(&self, guild_id: u64, voice_channel_id: u64) {
        for (name, path) in subdirs(&self.channel_path(guild_id, voice_channel_id)) {
            if name != AUDIO_DIR {
                remove(&path).await;
            }
        }
    }

    /// Wipe everything (tests).
    pub async fn clear(&self) -> std::io::Result<()> {
        remove(&self.root).await;
        tokio::fs::create_dir_all(&self.root).await
    }

    /// Startup: wipe the temporary track dirs (and partial downloads) but keep each channel's
    /// saved audio for the sessions about to resume.
    pub async fn clear_keep_audio(&self) -> std::io::Result<()> {
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || {
            for (_, g) in subdirs(&root) {
                for (_, c) in subdirs(&g) {
                    for (name, path) in subdirs(&c) {
                        if name == AUDIO_DIR {
                            let Ok(rd) = std::fs::read_dir(&path) else { continue };
                            for e in rd.flatten() {
                                if e.file_name().to_string_lossy().ends_with(".part") {
                                    let _ = std::fs::remove_file(e.path());
                                }
                            }
                        } else {
                            let _ = std::fs::remove_dir_all(&path);
                        }
                    }
                }
            }
        })
        .await
        .map_err(std::io::Error::other)?;
        tokio::fs::create_dir_all(&self.root).await
    }

    /// After the sessions resumed: drop the folders of channels that have no player (their
    /// saved audio is not needed). Returns how many channels were removed.
    pub async fn remove_idle_channels<F>(&self, live: F) -> usize
    where
        F: Fn(u64, u64) -> bool,
    {
        let mut removed = 0;
        for (g, gpath) in subdirs(&self.root) {
            for (c, _) in subdirs(&gpath) {
                let (Ok(g), Ok(c)) = (g.parse::<u64>(), c.parse::<u64>()) else { continue };
                if !live(g, c) {
                    self.remove_channel(g, c).await;
                    removed += 1;
                }
            }
        }
        removed
    }

    /// Delete the oldest track dirs until the total size fits `STREAM_CACHE_MAX_MB`.
    /// Track dirs for which `protect` returns true are never removed. Returns bytes freed.
    pub async fn enforce_limit<F>(&self, protect: F) -> u64
    where
        F: Fn(u64, u64, &str) -> bool + Send + 'static,
    {
        let root = self.root.clone();
        let max = self.max_bytes;
        tokio::task::spawn_blocking(move || enforce_limit_blocking(&root, max, protect)).await.unwrap_or(0)
    }
}

/// Remove a dir and everything in it. A download finishing meanwhile can add a file after the
/// listing ("Directory not empty"): tried again a moment later, a few times.
async fn remove(path: &Path) {
    const TRIES: u32 = 3;
    for attempt in 1..=TRIES {
        match tokio::fs::remove_dir_all(path).await {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) if attempt < TRIES => {
                tracing::debug!(path = %path.display(), error = %e, attempt, "stream dir not removed yet; trying again");
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
            Err(e) => tracing::warn!(path = %path.display(), error = %e, "failed to remove stream dir"),
        }
    }
}

struct TrackDir {
    path: PathBuf,
    bytes: u64,
    modified: SystemTime,
    protected: bool,
}

fn enforce_limit_blocking<F: Fn(u64, u64, &str) -> bool>(root: &Path, max: u64, protect: F) -> u64 {
    let mut dirs = Vec::new();
    for (g, gpath) in subdirs(root) {
        for (c, cpath) in subdirs(&gpath) {
            for (t, tpath) in subdirs(&cpath) {
                let (bytes, modified) = dir_usage(&tpath);
                let protected = match (g.parse::<u64>(), c.parse::<u64>()) {
                    (Ok(g), Ok(c)) => protect(g, c, &t),
                    _ => false,
                };
                dirs.push(TrackDir { path: tpath, bytes, modified, protected });
            }
        }
    }
    let mut total: u64 = dirs.iter().map(|d| d.bytes).sum();
    if total <= max {
        return 0;
    }
    dirs.sort_by_key(|d| d.modified);
    let mut freed = 0;
    for d in dirs.iter().filter(|d| !d.protected) {
        if total <= max {
            break;
        }
        if std::fs::remove_dir_all(&d.path).is_ok() {
            total = total.saturating_sub(d.bytes);
            freed += d.bytes;
        }
    }
    freed
}

fn subdirs(p: &Path) -> Vec<(String, PathBuf)> {
    let Ok(rd) = std::fs::read_dir(p) else { return Vec::new() };
    rd.flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect()
}

/// Total size and newest modification time of everything under `p`.
fn dir_usage(p: &Path) -> (u64, SystemTime) {
    let mut bytes = 0;
    let mut newest = std::fs::metadata(p).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
    let mut stack = vec![p.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let Ok(meta) = e.metadata() else { continue };
            if let Ok(m) = meta.modified() {
                newest = newest.max(m);
            }
            if meta.is_dir() {
                stack.push(e.path());
            } else {
                bytes += meta.len();
            }
        }
    }
    (bytes, newest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root() -> PathBuf {
        std::env::temp_dir().join(format!("lynx-streams-{}", Uuid::new_v4()))
    }

    #[tokio::test]
    async fn layout_and_removal() {
        let dirs = StreamDirs::new(tmp_root(), 10);
        let t = Uuid::new_v4();
        let owner = ProcOwner::new(11, 22, Some(t));
        let p = dirs.create_for(&owner).await.unwrap();
        assert_eq!(p, dirs.root().join("11").join("22").join(t.to_string()));
        assert!(p.is_dir());
        let other = dirs.create_for(&ProcOwner::new(11, 23, Some(t))).await.unwrap();
        dirs.remove_track(11, 22, t).await;
        assert!(!p.exists());
        dirs.remove_channel(11, 22).await;
        assert!(!dirs.channel_path(11, 22).exists());
        // Guild dir survives while another channel still has files.
        assert!(other.exists());
        dirs.remove_channel(11, 23).await;
        assert!(!dirs.root().join("11").exists());
        dirs.clear().await.unwrap();
        let _ = std::fs::remove_dir_all(dirs.root());
    }

    #[tokio::test]
    async fn saved_audio_survives_a_restart_until_its_channel_is_gone() {
        let dirs = StreamDirs::new(tmp_root(), 10);
        let t = Uuid::new_v4();
        let track = dirs.create_for(&ProcOwner::new(1, 2, Some(t))).await.unwrap();
        let audio = dirs.audio_path(1, 2);
        std::fs::create_dir_all(&audio).unwrap();
        std::fs::write(audio.join("a.bin"), [1]).unwrap();
        std::fs::write(audio.join("b.bin.part"), [1]).unwrap();
        let other_audio = dirs.audio_path(1, 3);
        std::fs::create_dir_all(&other_audio).unwrap();

        dirs.clear_keep_audio().await.unwrap();
        assert!(!track.exists(), "temporary dirs go");
        assert!(audio.join("a.bin").exists(), "saved audio stays");
        assert!(!audio.join("b.bin.part").exists(), "partial downloads go");

        // Channel 2 resumed, channel 3 did not.
        assert_eq!(dirs.remove_idle_channels(|g, c| (g, c) == (1, 2)).await, 1);
        assert!(audio.join("a.bin").exists());
        assert!(!dirs.channel_path(1, 3).exists());

        // A shutdown keeps the audio; a session end removes the channel.
        dirs.create_for(&ProcOwner::new(1, 2, Some(t))).await.unwrap();
        dirs.remove_channel_keep_audio(1, 2).await;
        assert!(audio.join("a.bin").exists() && !track.exists());
        dirs.remove_channel(1, 2).await;
        assert!(!dirs.channel_path(1, 2).exists());
        let _ = std::fs::remove_dir_all(dirs.root());
    }

    #[tokio::test]
    async fn enforce_limit_removes_oldest_first_and_respects_protection() {
        let dirs = StreamDirs::new(tmp_root(), 1);
        let ids: Vec<Uuid> = (0..4).map(|_| Uuid::new_v4()).collect();
        for (i, id) in ids.iter().enumerate() {
            let p = dirs.create_for(&ProcOwner::new(1, 2, Some(*id))).await.unwrap();
            std::fs::write(p.join("frag"), vec![0u8; 400 * 1024]).unwrap();
            // Distinct mtimes, oldest first.
            let t = SystemTime::now() - std::time::Duration::from_secs(100 - i as u64 * 10);
            let f = std::fs::File::options().write(true).open(p.join("frag")).unwrap();
            f.set_modified(t).unwrap();
            std::fs::File::open(&p).unwrap().set_modified(t).ok();
        }
        // 1.6 MB total, limit 1 MB: two dirs must go. ids[0] is protected, so 1 and 2 go.
        let protected = ids[0].to_string();
        let freed = dirs.enforce_limit(move |_, _, t| t == protected).await;
        assert_eq!(freed, 800 * 1024);
        let exists = |i: usize| dirs.track_path(1, 2, ids[i]).exists();
        assert!(exists(0));
        assert!(!exists(1));
        assert!(!exists(2));
        assert!(exists(3));
        let _ = std::fs::remove_dir_all(dirs.root());
    }
}
