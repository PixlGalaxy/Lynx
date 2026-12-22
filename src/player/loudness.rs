//! Volume levelling: songs much louder or quieter than the rest are brought towards one level.
//!
//! Each track's audio saved on disk (see `heads`) is measured once, in the background: its EBU R128
//! integrated loudness (LUFS; gating leaves silence and quiet intros out) and its highest sample.
//! The result is kept in the database per track id ([`crate::store::Loudness`]), for every server.
//!
//! The gain ([`gain_db`]) aims at [`TARGET_LUFS`]. Songs within [`DEADBAND_DB`] of it are left
//! alone (a song that already sounds right is never raised); louder ones are lowered by up to
//! [`MAX_CUT_DB`], quieter ones raised by at most [`MAX_BOOST_DB`] and never past
//! [`PEAK_CEILING_DB`], so nothing clips. It is a plain volume change: the sound itself (dynamics,
//! tone) is untouched. The player applies it when a track starts, never in the middle of one; a
//! track not measured yet plays as it is.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{anyhow, Context, Result};
use ebur128::{EbuR128, Mode};
use symphonia::core::{
    audio::SampleBuffer,
    codecs::DecoderOptions,
    errors::Error as SymError,
    formats::FormatOptions,
    io::MediaSourceStream,
    meta::MetadataOptions,
    probe::Hint,
};
use tokio::sync::Semaphore;
use tracing::{debug, warn};

use crate::store::{Loudness, Store};

/// The level songs are brought towards. Louder than the -14 LUFS YouTube and Spotify normalize
/// to: most current pop and reggaeton comes at -7 to -10, and quiet songs can rarely be raised
/// without clipping, so -14 would mostly lower everything and make the bot quieter overall.
pub const TARGET_LUFS: f64 = -11.0;
/// Songs this close to the target are not changed.
pub const DEADBAND_DB: f64 = 2.0;
/// Loud songs are lowered by at most this much.
pub const MAX_CUT_DB: f64 = 10.0;
/// Quiet songs are raised by at most this much.
pub const MAX_BOOST_DB: f64 = 6.0;
/// A raised song's highest sample stays at or below this (dBFS).
pub const PEAK_CEILING_DB: f64 = -1.0;
/// A smaller change than this is not worth applying.
const MIN_CHANGE_DB: f64 = 0.5;
/// Less audio than this gives no reliable measure.
const MIN_SECONDS: f64 = 10.0;

/// The change for a track (dB, one decimal), or None to play it as it is.
pub fn gain_db(l: Loudness) -> Option<f64> {
    if !l.lufs.is_finite() || !l.peak_db.is_finite() {
        return None;
    }
    let diff = TARGET_LUFS - l.lufs;
    if diff.abs() <= DEADBAND_DB {
        return None;
    }
    let mut gain = diff.clamp(-MAX_CUT_DB, MAX_BOOST_DB);
    if gain > 0.0 {
        // Raised only as far as the peak allows; a quiet song is never lowered for it.
        gain = gain.min(PEAK_CEILING_DB - l.peak_db).max(0.0);
    }
    let gain = (gain * 10.0).round() / 10.0;
    (gain.abs() >= MIN_CHANGE_DB).then_some(gain)
}

/// A gain in dB as a volume multiplier.
pub fn factor(db: f64) -> f32 {
    10f64.powf(db / 20.0) as f32
}

/// Measure a saved audio file (blocking: run it off the async threads).
pub fn measure(path: &Path) -> Result<Loudness> {
    let file = std::fs::File::open(path).context("open")?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let probed = songbird::input::codecs::get_probe()
        .format(&Hint::new(), mss, &FormatOptions::default(), &MetadataOptions::default())
        .context("probe")?;
    let mut format = probed.format;
    let track = format.default_track().ok_or_else(|| anyhow!("no audio track"))?;
    let track_id = track.id;
    let mut decoder = songbird::input::codecs::get_codec_registry()
        .make(&track.codec_params, &DecoderOptions::default())
        .context("decoder")?;
    let mut meter: Option<EbuR128> = None;
    let mut buf: Option<SampleBuffer<f32>> = None;
    let (mut frames, mut rate) = (0u64, 48_000u32);
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymError::ResetRequired) => break,
            Err(e) => return Err(e).context("read"),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            // A damaged packet: skip it, like playback does.
            Err(SymError::DecodeError(_)) => continue,
            Err(e) => return Err(e).context("decode"),
        };
        let spec = *decoded.spec();
        let channels = spec.channels.count();
        if meter.is_none() {
            rate = spec.rate;
            meter = Some(EbuR128::new(channels as u32, spec.rate, Mode::I | Mode::SAMPLE_PEAK).context("meter")?);
        }
        let b = match &mut buf {
            Some(b) if b.capacity() >= decoded.capacity() * channels => b,
            _ => buf.insert(SampleBuffer::<f32>::new(decoded.capacity() as u64, spec)),
        };
        b.copy_interleaved_ref(decoded);
        let samples = b.samples();
        frames += (samples.len() / channels.max(1)) as u64;
        if let Some(m) = &mut meter {
            m.add_frames_f32(samples).context("meter")?;
        }
    }
    let meter = meter.ok_or_else(|| anyhow!("no audio"))?;
    if (frames as f64) < MIN_SECONDS * f64::from(rate) {
        return Err(anyhow!("too short to measure"));
    }
    let lufs = meter.loudness_global().context("loudness")?;
    let mut peak = 0f64;
    for ch in 0..meter.channels() {
        peak = peak.max(meter.sample_peak(ch).context("peak")?);
    }
    let peak_db = if peak > 0.0 { 20.0 * peak.log10() } else { f64::NEG_INFINITY };
    if !lufs.is_finite() || !peak_db.is_finite() {
        return Err(anyhow!("silent"));
    }
    Ok(Loudness { lufs, peak_db })
}

/// Measures saved tracks in the background, one at a time, each once.
#[derive(Clone)]
pub struct Leveler {
    store: Store,
    one_at_a_time: Arc<Semaphore>,
    /// Track ids being measured right now.
    busy: Arc<Mutex<HashSet<String>>>,
}

impl Leveler {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            one_at_a_time: Arc::new(Semaphore::new(1)),
            busy: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// The change to apply to `track_id` (None: not measured yet, or close enough to the target).
    pub async fn gain_of(&self, track_id: &str) -> Option<f64> {
        match self.store.track_loudness(track_id).await {
            Ok(l) => l.and_then(gain_db),
            Err(e) => {
                warn!(error = %e, "could not read a track's loudness");
                None
            }
        }
    }

    /// Measure the saved audio of `track_id` at `path` unless it is measured already.
    pub fn measure_in_background(&self, track_id: &str, path: PathBuf) {
        if !self.busy.lock().unwrap_or_else(|p| p.into_inner()).insert(track_id.to_owned()) {
            return;
        }
        let me = self.clone();
        let id = track_id.to_owned();
        tokio::spawn(async move {
            me.measure_now(&id, path).await;
            me.busy.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
        });
    }

    async fn measure_now(&self, id: &str, path: PathBuf) {
        if matches!(self.store.track_loudness(id).await, Ok(Some(_))) {
            return;
        }
        let Ok(_permit) = self.one_at_a_time.acquire().await else { return };
        let started = std::time::Instant::now();
        let res = tokio::task::spawn_blocking(move || measure(&path)).await;
        match res {
            Ok(Ok(l)) => {
                debug!(
                    track = id,
                    lufs = format!("{:.1}", l.lufs),
                    peak_db = format!("{:.1}", l.peak_db),
                    gain_db = ?gain_db(l),
                    took_ms = started.elapsed().as_millis() as u64,
                    "track loudness measured"
                );
                if let Err(e) = self.store.put_track_loudness(id, l).await {
                    warn!(error = %e, "could not save a track's loudness");
                }
            }
            Ok(Err(e)) => debug!(track = id, error = %e, "could not measure a track's loudness"),
            Err(e) => warn!(error = %e, "loudness measuring task failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(lufs: f64, peak_db: f64) -> Loudness {
        Loudness { lufs, peak_db }
    }

    #[test]
    fn songs_near_the_target_are_left_alone() {
        assert_eq!(gain_db(l(-11.0, -1.0)), None);
        assert_eq!(gain_db(l(-9.1, -0.5)), None);
        assert_eq!(gain_db(l(-12.9, -3.0)), None);
        // Measured on real uploads: -10.5 LUFS is left alone.
        assert_eq!(gain_db(l(-10.5, 1.7)), None);
    }

    #[test]
    fn loud_songs_are_lowered_up_to_ten_db() {
        assert_eq!(gain_db(l(-5.0, 0.0)), Some(-6.0));
        assert_eq!(gain_db(l(-6.8, -0.1)), Some(-4.2));
        assert_eq!(gain_db(l(0.0, 0.0)), Some(-10.0));
        // Measured on real uploads (-8.1 and -7.1 LUFS).
        assert_eq!(gain_db(l(-8.1, 1.8)), Some(-2.9));
        assert_eq!(gain_db(l(-7.1, 3.0)), Some(-3.9));
    }

    #[test]
    fn quiet_songs_are_raised_at_most_six_db_and_never_past_the_peak_ceiling() {
        // Plenty of headroom: up to the target, capped at +6.
        assert_eq!(gain_db(l(-14.0, -10.0)), Some(3.0));
        assert_eq!(gain_db(l(-22.0, -15.0)), Some(6.0));
        // The peak allows only +2: raised that much and no more (no clipping).
        assert_eq!(gain_db(l(-17.0, -3.0)), Some(2.0));
        // Already peaking near full scale: not raised at all.
        assert_eq!(gain_db(l(-17.0, -1.2)), None);
        assert_eq!(gain_db(l(-17.0, 0.0)), None);
    }

    #[test]
    fn unusable_measures_change_nothing() {
        assert_eq!(gain_db(l(f64::NEG_INFINITY, -3.0)), None);
        assert_eq!(gain_db(l(f64::NAN, -3.0)), None);
    }

    #[test]
    fn factor_is_the_linear_gain() {
        assert!((factor(0.0) - 1.0).abs() < 1e-6);
        assert!((factor(-6.0) - 0.501).abs() < 1e-3);
        assert!((factor(6.0) - 1.995).abs() < 1e-3);
    }

    /// A WAV file of a sine wave at `amplitude` (full scale = 1.0), 20 seconds, 48 kHz stereo.
    fn sine_wav(path: &Path, amplitude: f64) {
        let rate = 48_000u32;
        let frames = rate * 20;
        let mut data = Vec::with_capacity(frames as usize * 4);
        for i in 0..frames {
            let v = (amplitude * (2.0 * std::f64::consts::PI * 1000.0 * f64::from(i) / f64::from(rate)).sin() * 32767.0) as i16;
            data.extend_from_slice(&v.to_le_bytes());
            data.extend_from_slice(&v.to_le_bytes());
        }
        let mut f = Vec::new();
        f.extend_from_slice(b"RIFF");
        f.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        f.extend_from_slice(b"WAVEfmt ");
        f.extend_from_slice(&16u32.to_le_bytes());
        f.extend_from_slice(&1u16.to_le_bytes());
        f.extend_from_slice(&2u16.to_le_bytes());
        f.extend_from_slice(&rate.to_le_bytes());
        f.extend_from_slice(&(rate * 4).to_le_bytes());
        f.extend_from_slice(&4u16.to_le_bytes());
        f.extend_from_slice(&16u16.to_le_bytes());
        f.extend_from_slice(b"data");
        f.extend_from_slice(&(data.len() as u32).to_le_bytes());
        f.extend_from_slice(&data);
        std::fs::write(path, f).unwrap();
    }

    #[test]
    fn measures_a_file_and_a_quieter_copy_reads_lower() {
        let dir = std::env::temp_dir().join(format!("lynx-loudness-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (loud, quiet) = (dir.join("loud.wav"), dir.join("quiet.wav"));
        sine_wav(&loud, 0.5);
        sine_wav(&quiet, 0.125);
        let a = measure(&loud).unwrap();
        let b = measure(&quiet).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        // A 1 kHz sine at half scale: peak -6 dBFS, about -6 LUFS (stereo).
        assert!((a.peak_db + 6.0).abs() < 0.2, "{a:?}");
        assert!((a.lufs + 6.0).abs() < 1.0, "{a:?}");
        // A quarter of that amplitude is 12 dB quieter.
        assert!((a.lufs - b.lufs - 12.0).abs() < 0.3, "{a:?} {b:?}");
        assert!((a.peak_db - b.peak_db - 12.0).abs() < 0.3, "{a:?} {b:?}");
    }

    /// Live: measure real saved files (`LYNX_LOUDNESS_FILES`, separated by `;`), as YouTube serves
    /// them (WebM Opus, MP4 AAC). `cargo test loudness -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn measures_real_files() {
        let files = std::env::var("LYNX_LOUDNESS_FILES").expect("LYNX_LOUDNESS_FILES");
        for f in files.split(';').filter(|f| !f.is_empty()) {
            let started = std::time::Instant::now();
            let l = measure(Path::new(f)).unwrap();
            println!("{f}: {:.1} LUFS, peak {:.1} dBFS, gain {:?} ({} ms)", l.lufs, l.peak_db, gain_db(l), started.elapsed().as_millis());
        }
    }
}
