//! Spotify -> YouTube matching: ISRC search on YouTube Music, then "artist title" song search,
//! then plain video search, each candidate scored against the Spotify metadata.

use std::{collections::HashSet, time::Duration};

use serde::{Deserialize, Serialize};
use tracing::{debug, info};

use super::{
    text::{contains_phrase, normalize, tokens},
    youtube::YouTube,
    SourceError, SourceResult, TrackInfo, TrackOrigin,
};
use crate::store::Store;

/// v2: matches made before the duration rule may be another recording.
pub const CACHE_NS: &str = "yt_match_v2";
/// Minimum score to accept a candidate at all.
pub const ACCEPT: i32 = 45;
/// Score that ends the search early (no need for the text search).
pub const CONFIDENT: i32 = 85;
/// Larger duration gaps mean another recording (another remix, cut or live take).
pub const MAX_DURATION_DIFF_MS: u64 = 30_000;

/// Words that mark a different recording when the source title does not have them.
const VARIANTS: &[&str] = &[
    "live", "en vivo", "ao vivo", "en directo", "cover", "remix", "sped up", "speed up", "slowed", "reverb",
    "nightcore", "8d", "karaoke", "instrumental", "acoustic", "acustico", "unplugged", "mashup", "bass boosted",
    "extended", "tribute", "reaction", "1 hour", "loop", "piano version", "demo", "chipmunk", "daycore",
];

/// Bracketed or dashed segments that carry no identity ("Official Video", "Remastered 2011").
const NOISE: &[&str] = &[
    "official", "video", "audio", "music", "lyric", "lyrics", "letra", "oficial", "visualizer", "visualiser",
    "hd", "hq", "4k", "remaster", "remastered", "version", "mv", "clip", "videoclip", "explicit", "clean",
    "radio", "edit", "original", "mix", "single", "album", "from", "the", "en", "con", "with", "lyricvideo",
    "remasterizado", "remasterizada", "stereo", "mono", "full", "color", "coded", "sub", "subtitulado",
];

#[derive(Debug, Clone)]
pub struct Candidate {
    pub track: TrackInfo,
    /// Uploader channel as shown on YouTube (keeps the " - Topic" suffix).
    pub channel: Option<String>,
    pub from_isrc: bool,
}

impl Candidate {
    pub fn new(track: TrackInfo) -> Self {
        Self { track, channel: None, from_isrc: false }
    }
}

/// Remove "feat." credits and noise brackets; keep meaningful brackets ("Remix", "Live").
pub fn clean_title(raw: &str) -> String {
    let mut kept = String::new();
    let mut depth = 0usize;
    let mut group = String::new();
    for c in raw.chars() {
        match c {
            '(' | '[' | '{' => {
                if depth == 0 {
                    group.clear();
                } else {
                    group.push(' ');
                }
                depth += 1;
            }
            ')' | ']' | '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 && !is_noise_or_credit(&group) {
                    kept.push(' ');
                    kept.push_str(&group);
                    kept.push(' ');
                }
            }
            _ if depth > 0 => group.push(c),
            _ => kept.push(c),
        }
    }
    // Spotify style suffixes: "Song - Remastered 2011", "Song - Live at X". Keep non-noise parts.
    let mut parts = kept.split(" - ");
    let head = parts.next().unwrap_or("").to_owned();
    let mut out = strip_inline_credit(&head);
    for p in parts {
        if !is_noise_or_credit(p) {
            out.push(' ');
            out.push_str(&strip_inline_credit(p));
        }
    }
    normalize(&out)
}

fn strip_inline_credit(s: &str) -> String {
    let n = format!(" {} ", s.to_lowercase());
    for marker in [" feat. ", " feat ", " ft. ", " ft ", " featuring "] {
        if let Some(pos) = n.find(marker) {
            // pos indexes the padded lowercase string; map back (lowercasing can change length,
            // so cut on a char boundary of the original by counting chars).
            let chars_before = n[..pos].chars().count().saturating_sub(1);
            return s.chars().take(chars_before).collect();
        }
    }
    s.to_owned()
}

fn is_noise_or_credit(group: &str) -> bool {
    let t = tokens(group);
    if t.is_empty() {
        return true;
    }
    if matches!(t[0].as_str(), "feat" | "ft" | "featuring" | "with" | "prod" | "con") {
        return true;
    }
    t.iter().all(|w| NOISE.contains(&w.as_str()) || w.chars().all(|c| c.is_ascii_digit()))
}

fn variants_in(normalized: &str) -> HashSet<&'static str> {
    VARIANTS.iter().copied().filter(|v| contains_phrase(normalized, v)).collect()
}

fn dice(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let common = a.intersection(b).count() as f64;
    2.0 * common / (a.len() + b.len()) as f64
}

/// 0..1 similarity of the cleaned titles. Artist names in the candidate title ("Artist - Song")
/// are ignored unless the source title contains them too.
pub fn title_similarity(src: &TrackInfo, cand: &TrackInfo) -> f64 {
    let src_clean: HashSet<String> = clean_title(&src.title).split(' ').filter(|t| !t.is_empty()).map(str::to_owned).collect();
    let artist_tokens: HashSet<String> = src.artists.iter().flat_map(|a| tokens(a)).collect();
    let cand_clean: HashSet<String> = clean_title(&cand.title)
        .split(' ')
        .filter(|t| !t.is_empty())
        .filter(|t| src_clean.contains(*t) || !artist_tokens.contains(*t))
        .map(str::to_owned)
        .collect();
    dice(&src_clean, &cand_clean)
}

/// Both titles mark the same kind of recording (no live/cover/remix/... on only one side).
pub fn same_variants(a: &str, b: &str) -> bool {
    variants_in(&normalize(a)) == variants_in(&normalize(b))
}

/// Score one candidate. Higher is better; see `ACCEPT`.
pub fn score(src: &TrackInfo, cand: &Candidate) -> i32 {
    let c = &cand.track;
    let mut s = 0i32;

    // Duration.
    if let (Some(a), Some(b)) = (src.duration_ms, c.duration_ms) {
        let d = a.abs_diff(b);
        s += match d {
            0..=3_000 => 35,
            3_001..=10_000 => 15,
            10_001..=20_000 => 0,
            20_001..=60_000 => -20,
            _ => -50,
        };
    }

    // Artists: candidate artists, channel and (for "Artist - Title" uploads) the title itself.
    let src_artists: Vec<String> = src.artists.iter().map(|a| normalize(a)).filter(|a| !a.is_empty()).collect();
    let channel_raw = cand.channel.as_deref().unwrap_or("");
    let is_topic = channel_raw.trim_end().ends_with("- Topic") || c.origin == TrackOrigin::YoutubeMusic;
    let cand_artist_text = normalize(&format!("{} {}", c.artists.join(" "), channel_raw));
    let cand_title_norm = normalize(&c.title);
    let artist_hit = |a: &str| contains_phrase(&cand_artist_text, a) || contains_phrase(&cand_title_norm, a);
    match src_artists.first() {
        Some(primary) if artist_hit(primary) => {
            s += 25;
            s += src_artists.iter().skip(1).filter(|a| artist_hit(a)).count().min(2) as i32 * 3;
        }
        Some(_) if src_artists.iter().skip(1).any(|a| artist_hit(a)) => s += 12,
        Some(_) => s -= 15,
        None => {}
    }
    if is_topic {
        s += 10;
    }

    let sim = title_similarity(src, c);
    s += (sim * 40.0).round() as i32;
    if sim < 0.3 {
        s -= 20;
    }

    // Different recordings: penalize variants the source does not have, and missing ones it has.
    let src_var = variants_in(&normalize(&src.title));
    let cand_var = variants_in(&cand_title_norm);
    s -= 45 * cand_var.difference(&src_var).count().min(2) as i32;
    s -= 20 * src_var.difference(&cand_var).count().min(2) as i32;

    if cand.from_isrc {
        s += 15;
    }
    s
}

/// Best candidate above `ACCEPT`, with its score.
pub fn best<'a>(src: &TrackInfo, cands: &'a [Candidate]) -> Option<(&'a Candidate, i32)> {
    cands
        .iter()
        .map(|c| (c, score(src, c)))
        .max_by_key(|(_, s)| *s)
        .filter(|(_, s)| *s >= ACCEPT)
}

/// The durations are within [`MAX_DURATION_DIFF_MS`] (or one of them is unknown): it can be the
/// same recording. A longer gap is another cut or another remix, whatever the title says.
pub fn duration_fits(src: &TrackInfo, cand: &TrackInfo) -> bool {
    match (src.duration_ms, cand.duration_ms) {
        (Some(a), Some(b)) => a.abs_diff(b) <= MAX_DURATION_DIFF_MS,
        _ => true,
    }
}

/// Best candidate above `ACCEPT` that can be the same recording (see [`duration_fits`]).
pub fn best_exact<'a>(src: &TrackInfo, cands: &'a [Candidate]) -> Option<(&'a Candidate, i32)> {
    cands
        .iter()
        .filter(|c| duration_fits(src, &c.track))
        .map(|c| (c, score(src, c)))
        .max_by_key(|(_, s)| *s)
        .filter(|(_, s)| *s >= ACCEPT)
}

/// What to play for a catalog track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// The same recording.
    Exact(usize),
    /// No candidate can be the same recording: the best scoring one, played with a notice.
    Closest(usize),
}

/// Most apart a title-only match may be (see [`title_twin`]).
pub const TITLE_ONLY_MAX_DIFF_MS: u64 = 10_000;

/// The same song by title and length when the artist does not match: Spotify sometimes credits a
/// compilation ("Merengues Dorados") instead of the artist, so the upload ("Jorge correa -
/// Carmelina") never scores. Same cleaned title (on either side of an "Artist - " split), the
/// same kind of recording and at most [`TITLE_ONLY_MAX_DIFF_MS`] apart. Returns the gap.
pub fn title_twin(src: &TrackInfo, cand: &TrackInfo) -> Option<u64> {
    let (Some(a), Some(b)) = (src.duration_ms, cand.duration_ms) else {
        return None;
    };
    let gap = a.abs_diff(b);
    if gap > TITLE_ONLY_MAX_DIFF_MS || !same_variants(&src.title, &cand.title) {
        return None;
    }
    let want = clean_title(&src.title);
    if want.is_empty() {
        return None;
    }
    let mut parts = vec![cand.title.as_str()];
    if let Some((left, right)) = cand.title.split_once(" - ") {
        parts.extend([left, right]);
    }
    parts.into_iter().any(|p| clean_title(p) == want).then_some(gap)
}

/// Choose among the candidates: the best exact one, else the best one at all (still above
/// `ACCEPT`), else one with the same title and length ([`title_twin`]), else nothing.
pub fn pick(src: &TrackInfo, cands: &[Candidate]) -> Option<Pick> {
    let scored: Vec<(usize, i32)> =
        cands.iter().enumerate().map(|(i, c)| (i, score(src, c))).filter(|(_, s)| *s >= ACCEPT).collect();
    let top = |exact: bool| {
        scored
            .iter()
            .filter(|(i, _)| !exact || duration_fits(src, &cands[*i].track))
            .max_by_key(|(_, s)| *s)
            .map(|(i, _)| *i)
    };
    let twin = || {
        cands
            .iter()
            .enumerate()
            .filter_map(|(i, c)| title_twin(src, &c.track).map(|gap| (i, gap)))
            .min_by_key(|(_, gap)| *gap)
            .map(|(i, _)| i)
    };
    top(true)
        .map(Pick::Exact)
        .or_else(|| top(false).map(Pick::Closest))
        .or_else(|| twin().map(Pick::Closest))
}

/// The text query used for the song search.
pub fn query_for(src: &TrackInfo) -> String {
    // Drop "(feat. X)" / "(with X)" groups but keep the original casing and other brackets.
    let mut title = String::new();
    let mut rest = src.title.as_str();
    while let Some(open) = rest.find(['(', '[']) {
        let close = rest[open..].find([')', ']']).map(|c| open + c);
        let Some(close) = close else { break };
        let inner = &rest[open + 1..close];
        title.push_str(&rest[..open]);
        let first = tokens(inner).into_iter().next().unwrap_or_default();
        if !matches!(first.as_str(), "feat" | "ft" | "featuring" | "with" | "con") {
            title.push_str(&rest[open..=close]);
        }
        rest = &rest[close + 1..];
    }
    title.push_str(rest);
    let title = strip_inline_credit(title.trim()).split_whitespace().collect::<Vec<_>>().join(" ");
    match src.artists.first() {
        Some(a) => format!("{a} {title}"),
        None => title,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedMatch {
    video_id: String,
    title: String,
    duration_ms: Option<u64>,
}

pub fn cache_key(src: &TrackInfo) -> Option<String> {
    src.isrc
        .as_ref()
        .map(|i| format!("isrc:{}", i.to_ascii_uppercase()))
        .or_else(|| src.spotify_id.as_ref().map(|i| format!("sp:{i}")))
        .or_else(|| (src.origin == TrackOrigin::AppleMusic && !src.url.is_empty()).then(|| format!("am:{}", src.url)))
}

/// The result of [`find`].
#[derive(Debug, Clone)]
pub struct Match {
    /// The source track with `youtube_id` set.
    pub track: TrackInfo,
    /// Set when no upload can be the same recording and the closest one plays instead.
    pub closest: Option<Closest>,
}

/// The upload played when the exact recording was not found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closest {
    pub title: String,
    pub duration_ms: Option<u64>,
    pub video_id: String,
    /// [`cache_key`] of the source track: listeners can vote on the upload only with one.
    pub source_key: Option<String>,
    /// The vote given while it plays (true: the right song).
    pub verdict: Option<bool>,
}

fn has_exact_confident(src: &TrackInfo, cands: &[Candidate]) -> bool {
    best_exact(src, cands).is_some_and(|(_, s)| s >= CONFIDENT)
}

/// Find the YouTube video for a Spotify track: YouTube Music by ISRC, then by "artist title",
/// then regular videos unless a confident exact song was found. When no candidate can be the
/// same recording, the best scoring one is returned as [`Match::closest`] (and not cached, so
/// the search runs again next time).
pub async fn find(yt: &YouTube, store: &Store, ttl: Duration, src: &TrackInfo) -> SourceResult<Match> {
    let key = cache_key(src);
    // Listener votes on earlier closest matches: a wrong upload is never picked again for this
    // track, a right one plays as the exact match.
    let verdicts = match &key {
        Some(k) => store.match_verdicts(k).await.unwrap_or_default(),
        None => Vec::new(),
    };
    let voted = |vid: &str| verdicts.iter().find(|(v, _)| v == vid).map(|(_, c)| *c);
    if let Some(k) = &key {
        if let Ok(Some(hit)) = store.cache_get::<CachedMatch>(CACHE_NS, k).await {
            if voted(&hit.video_id) != Some(false) {
                return Ok(Match { track: with_video(src, &hit.video_id), closest: None });
            }
        }
    }

    let mut cands: Vec<Candidate> = Vec::new();
    if let Some(isrc) = &src.isrc {
        match yt.search_songs(isrc, 5).await {
            Ok(r) => cands.extend(r.into_iter().map(|t| Candidate { track: t, channel: None, from_isrc: true })),
            Err(e) => debug!(error = %e, "ISRC search failed"),
        }
    }
    let q = query_for(src);
    if !has_exact_confident(src, &cands) {
        cands.extend(yt.search_songs(&q, 10).await?.into_iter().map(Candidate::new));
    }
    if !has_exact_confident(src, &cands) {
        // Not on YouTube Music as a confident song (or only as Premium): try regular videos too.
        if let Ok(r) = yt.search_videos(&q, 8).await {
            cands.extend(r.into_iter().map(|t| {
                let channel = t.artists.first().cloned();
                Candidate { track: t, channel, from_isrc: false }
            }));
        }
    }
    cands.retain(|c| c.track.youtube_id.as_deref().is_none_or(|v| voted(v) != Some(false)));
    let Some(choice) = pick(src, &cands) else {
        return Err(SourceError::NotFound(format!("No YouTube match for \"{q}\"")));
    };
    let (Pick::Exact(i) | Pick::Closest(i)) = choice;
    let winner = &cands[i].track;
    let vid = winner.youtube_id.clone().ok_or_else(|| SourceError::Other("candidate without id".into()))?;
    let sc = score(src, &cands[i]);
    if let (Pick::Closest(_), false) = (&choice, voted(&vid) == Some(true)) {
        info!(
            src = %q,
            src_s = ?src.duration_ms.map(|d| d / 1000),
            picked = %winner.title,
            picked_s = ?winner.duration_ms.map(|d| d / 1000),
            %vid,
            score = sc,
            "spotify match: no exact version, playing the closest"
        );
        let closest = Closest {
            title: winner.title.clone(),
            duration_ms: winner.duration_ms,
            video_id: vid.clone(),
            source_key: key.clone(),
            verdict: None,
        };
        return Ok(Match { track: with_video(src, &vid), closest: Some(closest) });
    }
    debug!(score = sc, title = %winner.title, %vid, "spotify match");
    if let Some(k) = &key {
        let entry = CachedMatch { video_id: vid.clone(), title: winner.title.clone(), duration_ms: winner.duration_ms };
        let _ = store.cache_put(CACHE_NS, k, &entry, ttl).await;
    }
    Ok(Match { track: with_video(src, &vid), closest: None })
}

/// A listener's vote on a closest match: right (it becomes the cached exact match, so it plays
/// without the notice everywhere) or wrong (that upload is left out next time).
pub async fn record_verdict(store: &Store, ttl: Duration, c: &Closest, correct: bool, user_id: u64) -> anyhow::Result<()> {
    let Some(key) = &c.source_key else {
        return Ok(());
    };
    store.set_match_verdict(key, &c.video_id, correct, user_id).await?;
    if correct {
        let entry = CachedMatch { video_id: c.video_id.clone(), title: c.title.clone(), duration_ms: c.duration_ms };
        store.cache_put(CACHE_NS, key, &entry, ttl).await?;
    } else if let Ok(Some(hit)) = store.cache_get::<CachedMatch>(CACHE_NS, key).await {
        if hit.video_id == c.video_id {
            store.cache_delete(CACHE_NS, key).await?;
        }
    }
    info!(%key, video = %c.video_id, correct, user = user_id, "closest match vote");
    Ok(())
}

fn with_video(src: &TrackInfo, vid: &str) -> TrackInfo {
    let mut t = src.clone();
    t.youtube_id = Some(vid.to_owned());
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(title: &str, artists: &[&str], secs: u64) -> TrackInfo {
        TrackInfo {
            title: title.into(),
            artists: artists.iter().map(|s| s.to_string()).collect(),
            duration_ms: Some(secs * 1000),
            thumbnail: None,
            url: String::new(),
            origin: TrackOrigin::Spotify,
            youtube_id: None,
            spotify_id: Some("sp".into()),
            isrc: None,
            music: None,
        }
    }

    fn song(id: &str, title: &str, artists: &[&str], secs: u64) -> Candidate {
        let mut t = src(title, artists, secs);
        t.origin = TrackOrigin::YoutubeMusic;
        t.youtube_id = Some(id.into());
        Candidate::new(t)
    }

    fn video(id: &str, title: &str, channel: &str, secs: u64) -> Candidate {
        let mut t = src(title, &[channel.trim_end_matches(" - Topic")], secs);
        t.origin = TrackOrigin::Youtube;
        t.youtube_id = Some(id.into());
        Candidate { track: t, channel: Some(channel.into()), from_isrc: false }
    }

    fn pick(s: &TrackInfo, c: &[Candidate]) -> Option<String> {
        best(s, c).and_then(|(c, _)| c.track.youtube_id.clone())
    }

    #[test]
    fn clean_title_strips_credits_and_noise() {
        assert_eq!(clean_title("Me Porto Bonito (feat. Chencho Corleone)"), "me porto bonito");
        assert_eq!(clean_title("Song ft. Someone Else"), "song");
        assert_eq!(clean_title("Rick Astley - Never Gonna Give You Up (Official Video) (4K Remaster)"), "rick astley never gonna give you up");
        assert_eq!(clean_title("Here Comes The Sun - Remastered 2009"), "here comes the sun");
        assert_eq!(clean_title("Song (Remix)"), "song remix");
        assert_eq!(clean_title("Song - Live at Wembley"), "song live at wembley");
        assert_eq!(clean_title("Tití Me Preguntó [Video Oficial]"), "titi me pregunto");
        assert_eq!(clean_title("Canción (con Otro Artista)"), "cancion");
        assert_eq!(clean_title("Lose Yourself [From \"8 Mile\"]"), "lose yourself from 8 mile");
    }

    #[test]
    fn prefers_original_over_remix_and_sped_up() {
        let s = src("Blinding Lights", &["The Weeknd"], 200);
        let c = [
            song("remix000000", "Blinding Lights (Major Lazer Remix)", &["The Weeknd", "Major Lazer"], 201),
            song("spedup00000", "Blinding Lights (Sped Up)", &["The Weeknd"], 160),
            song("orig0000000", "Blinding Lights", &["The Weeknd"], 200),
            song("nightcore00", "Blinding Lights - Nightcore", &["Nightcore Bros"], 170),
        ];
        assert_eq!(pick(&s, &c).as_deref(), Some("orig0000000"));
    }

    #[test]
    fn picks_remix_when_the_source_is_the_remix() {
        let s = src("Blinding Lights - Major Lazer Remix", &["The Weeknd", "Major Lazer"], 201);
        let c = [
            song("orig0000000", "Blinding Lights", &["The Weeknd"], 200),
            song("remix000000", "Blinding Lights (Major Lazer Remix)", &["The Weeknd", "Major Lazer"], 201),
        ];
        assert_eq!(pick(&s, &c).as_deref(), Some("remix000000"));
    }

    #[test]
    fn prefers_studio_over_live() {
        let s = src("Bohemian Rhapsody", &["Queen"], 354);
        let c = [
            song("live0000000", "Bohemian Rhapsody (Live Aid 1985)", &["Queen"], 356),
            video("liveyt00000", "Queen - Bohemian Rhapsody (Live at Wembley '86)", "Queen Official", 354),
            song("studio00000", "Bohemian Rhapsody (Remastered 2011)", &["Queen"], 355),
        ];
        assert_eq!(pick(&s, &c).as_deref(), Some("studio00000"));
    }

    #[test]
    fn picks_live_when_the_source_is_live() {
        let s = src("Bohemian Rhapsody - Live Aid", &["Queen"], 356);
        let c = [
            song("studio00000", "Bohemian Rhapsody", &["Queen"], 354),
            song("live0000000", "Bohemian Rhapsody (Live Aid)", &["Queen"], 357),
        ];
        assert_eq!(pick(&s, &c).as_deref(), Some("live0000000"));
    }

    /// Spotify "Tropical Storm (Cospe Remix)" (3:40): on YouTube Music the remix is Premium only,
    /// so the song search only finds another remix (4:38); a regular upload has the right one.
    fn cospe() -> TrackInfo {
        src("Tropical Storm (Cospe Remix)", &["Cacti", "Cospe"], 220)
    }

    fn other_remix() -> Candidate {
        song("zvHy_DqR63s", "Tropical Storm (Remix)", &["Cacti", "CaWa", "Lucas Cardozo"], 278)
    }

    #[tokio::test]
    async fn votes_cache_a_right_song_and_drop_a_wrong_one() {
        let store = Store::open_in_memory().await.unwrap();
        let c = Closest {
            title: "Jorge correa - Carmelina".into(),
            duration_ms: Some(248_000),
            video_id: "Jay4N7JaxY0".into(),
            source_key: Some("sp:0jbWzbyfQ6X45AvzgNfOYj".into()),
            verdict: None,
        };
        let ttl = Duration::from_secs(3600);
        record_verdict(&store, ttl, &c, true, 7).await.unwrap();
        let hit = store.cache_get::<CachedMatch>(CACHE_NS, "sp:0jbWzbyfQ6X45AvzgNfOYj").await.unwrap();
        assert_eq!(hit.map(|h| h.video_id).as_deref(), Some("Jay4N7JaxY0"), "right: cached as the exact match");
        record_verdict(&store, ttl, &c, false, 8).await.unwrap();
        let hit = store.cache_get::<CachedMatch>(CACHE_NS, "sp:0jbWzbyfQ6X45AvzgNfOYj").await.unwrap();
        assert!(hit.is_none(), "wrong: no longer cached");
        assert_eq!(
            store.match_verdicts("sp:0jbWzbyfQ6X45AvzgNfOYj").await.unwrap(),
            vec![("Jay4N7JaxY0".to_owned(), false)],
            "the last vote decides"
        );
        // Without a source key there is nothing to vote on.
        let anon = Closest { source_key: None, ..c };
        record_verdict(&store, ttl, &anon, true, 9).await.unwrap();
    }

    #[test]
    fn a_compilation_credit_still_finds_the_song_by_title_and_length() {
        // Spotify: "Carmelina" by "Merengues Dorados" (a compilation), 4:03.
        let s = src("Carmelina", &["Merengues Dorados"], 243);
        let c = [
            song("xABgLvlMVfA", "Carmelina", &["Willie Colón"], 359),
            song("cAnzGoGTTwA", "Dime Adios Carmelina", &["Conjunto Yumuri"], 299),
            video("Jay4N7JaxY0", "Jorge correa - Carmelina", "Joe Quispe", 248),
            video("kzWIOwy3zfo", "carmelina - jorge correa", "Diego Galarza", 221),
        ];
        assert!(best(&s, &c).is_none(), "no candidate scores: the artist never matches");
        assert_eq!(super::pick(&s, &c), Some(Pick::Closest(2)), "same title, 5 s apart");
        // Same title but another length, or another kind of recording: nothing.
        let far = [video("a", "Jorge correa - Carmelina", "x", 290)];
        assert_eq!(super::pick(&s, &far), None);
        let live = [video("b", "Carmelina (En Vivo)", "x", 243)];
        assert_eq!(super::pick(&s, &live), None);
        let other = [video("c", "Carmelina Mia", "x", 250)];
        assert_eq!(super::pick(&s, &other), None);
    }

    #[test]
    fn duration_rule() {
        let s = cospe();
        assert!(!duration_fits(&s, &other_remix().track), "58 s apart is another recording");
        assert!(duration_fits(&s, &video("a", "x", "y", 221).track));
        assert!(duration_fits(&s, &video("a", "x", "y", 250).track), "30 s is still the same");
        let mut unknown = video("a", "x", "y", 0).track;
        unknown.duration_ms = None;
        assert!(duration_fits(&s, &unknown));
    }

    #[test]
    fn a_remix_of_another_length_is_not_exact() {
        let s = cospe();
        let c = [other_remix()];
        assert!(best(&s, &c).is_some(), "it scores above ACCEPT on its own");
        assert!(best_exact(&s, &c).is_none());
        assert_eq!(super::pick(&s, &c), Some(Pick::Closest(0)), "nothing better: the closest plays");
    }

    #[test]
    fn the_right_upload_beats_another_remix() {
        let s = cospe();
        let c = [
            other_remix(),
            video("_yt_nZgv7S8", "Cacti ft. Cospe - Tropical Storm (Cospe Remix)", "Epidemic Pop", 221),
            video("Klc9hUaYHqQ", "Tropical Storm by Cacti - [2010s Pop Music]", "Alrota Music", 233),
        ];
        assert_eq!(super::pick(&s, &c), Some(Pick::Exact(1)));
    }

    #[test]
    fn nothing_close_is_not_found() {
        let s = cospe();
        let c = [song("zzzzzzzzzzz", "Lonely Storm", &["DJ Tropical"], 190)];
        assert_eq!(super::pick(&s, &c), None);
    }

    #[test]
    fn a_normal_song_stays_exact_and_confident() {
        let s = src("Blinding Lights", &["The Weeknd"], 200);
        let c = [song("orig0000000", "Blinding Lights", &["The Weeknd"], 200)];
        assert_eq!(super::pick(&s, &c), Some(Pick::Exact(0)));
        assert!(has_exact_confident(&s, &c), "no video search needed");
    }

    #[test]
    fn feat_variations_match() {
        let s = src("Me Porto Bonito (feat. Chencho Corleone)", &["Bad Bunny", "Chencho Corleone"], 178);
        let c = [
            song("karaoke0000", "Me Porto Bonito (Karaoke Version)", &["Karaoke Hits"], 178),
            song("right000000", "Me Porto Bonito", &["Bad Bunny", "Chencho Corleone"], 179),
            video("video000000", "BAD BUNNY ft. CHENCHO CORLEONE - ME PORTO BONITO (Video Oficial)", "Bad Bunny", 190),
        ];
        assert_eq!(pick(&s, &c).as_deref(), Some("right000000"));

        // Spotify lists the featured artist only in the title; YouTube lists both as artists.
        let s = src("Taki Taki (with Selena Gomez, Ozuna & Cardi B)", &["DJ Snake"], 213);
        let c = [song("taki0000000", "Taki Taki (feat. Selena Gomez, Ozuna & Cardi B)", &["DJ Snake", "Selena Gomez"], 213)];
        assert_eq!(pick(&s, &c).as_deref(), Some("taki0000000"));
    }

    #[test]
    fn accented_spanish_titles_match() {
        let s = src("Tití Me Preguntó", &["Bad Bunny"], 243);
        let c = [
            song("cover000000", "Titi Me Pregunto (Soul Cover)", &["soulgenic"], 187),
            song("karaoke0000", "Tití Me Preguntó (By Bad Bunny) (Instrumental Karaoke Version)", &["ZZang KARAOKE"], 242),
            song("other000000", "Tití Me Preguntó", &["DJ Zaro", "Vandal On Da Track"], 108),
            song("juRFjpB5Ppg", "Titi Me Pregunto", &["Bad Bunny"], 244),
        ];
        assert_eq!(pick(&s, &c).as_deref(), Some("juRFjpB5Ppg"));

        let s = src("Despacito", &["Luis Fonsi", "Daddy Yankee"], 229);
        let c = [
            video("kJQP7kiw5Fk", "Luis Fonsi - Despacito ft. Daddy Yankee", "Luis Fonsi", 282),
            video("topic000000", "Despacito", "Luis Fonsi - Topic", 229),
        ];
        assert_eq!(pick(&s, &c).as_deref(), Some("topic000000"));
    }

    #[test]
    fn music_video_with_long_intro_still_matches_when_nothing_better() {
        let s = src("Despacito", &["Luis Fonsi", "Daddy Yankee"], 229);
        let c = [video("kJQP7kiw5Fk", "Luis Fonsi - Despacito ft. Daddy Yankee", "Luis Fonsi", 282)];
        // 53 s off: weak, but artist + exact title still clear the bar.
        assert_eq!(pick(&s, &c).as_deref(), Some("kJQP7kiw5Fk"));
    }

    #[test]
    fn rejects_unrelated_isrc_garbage() {
        let s = src("Never Gonna Give You Up", &["Rick Astley"], 213);
        let mut junk = song("junk0000000", "Maasi Maasam", &["Ilaiyaraaja", "K.J. Yesudas"], 299);
        junk.from_isrc = true;
        assert!(best(&s, &[junk.clone()]).is_none());
        let mut good = song("dQw4w9WgXcQ", "Never Gonna Give You Up", &["Rick Astley"], 214);
        good.from_isrc = true;
        let both = [junk, good];
        let (c, sc) = best(&s, &both).unwrap();
        assert_eq!(c.track.youtube_id.as_deref(), Some("dQw4w9WgXcQ"));
        assert!(sc >= CONFIDENT, "score {sc}");
    }

    #[test]
    fn same_artist_different_song_is_rejected() {
        let s = src("Yonaguni", &["Bad Bunny"], 207);
        let c = [song("x0000000000", "Un Coco", &["Bad Bunny"], 197)];
        assert!(best(&s, &c).is_none());
    }

    #[test]
    fn source_title_containing_variant_word_is_not_penalized() {
        // "Live" is part of the actual song name.
        let s = src("Live Forever", &["Oasis"], 276);
        let c = [song("a0000000000", "Live Forever (Remastered)", &["Oasis"], 277)];
        assert!(best(&s, &c).is_some());
        // "Oliver" must not trigger the "live" variant.
        assert!(variants_in(&normalize("Oliver Twist")).is_empty());
    }

    #[test]
    fn query_and_cache_key() {
        let mut s = src("Me Porto Bonito (feat. Chencho Corleone)", &["Bad Bunny"], 178);
        assert_eq!(query_for(&s), "Bad Bunny Me Porto Bonito");
        assert_eq!(cache_key(&s).as_deref(), Some("sp:sp"));
        s.isrc = Some("qm6mz2214990".into());
        assert_eq!(cache_key(&s).as_deref(), Some("isrc:QM6MZ2214990"));
    }

    // ---- network

    #[tokio::test]
    #[ignore]
    async fn matcher_live_isrc_and_text() {
        let yt = YouTube::new(reqwest::Client::new());
        let path = std::env::temp_dir().join(format!("lynx-match-{}.db", uuid::Uuid::new_v4()));
        let store = Store::open(&path).await.unwrap();
        let mut s = src("Never Gonna Give You Up", &["Rick Astley"], 213);
        s.isrc = Some("GBARL9300135".into());
        let m = find(&yt, &store, Duration::from_secs(60), &s).await.unwrap().track;
        println!("isrc match: {:?}", m.youtube_id);
        assert!(m.youtube_id.is_some());
        // Second lookup comes from the SQLite cache.
        let again = find(&yt, &store, Duration::from_secs(60), &s).await.unwrap().track;
        assert_eq!(again.youtube_id, m.youtube_id);

        let s = src("Tití Me Preguntó", &["Bad Bunny"], 243);
        let m = find(&yt, &store, Duration::from_secs(60), &s).await.unwrap().track;
        println!("text match: {:?}", m.youtube_id);
        assert!(m.youtube_id.is_some());

        // Premium only on YouTube Music: the regular upload of the same remix, not another remix.
        let mut s = cospe();
        s.spotify_id = Some("3oDzv9ICFjL4bwM5fk8OJq".into());
        let m = find(&yt, &store, Duration::from_secs(60), &s).await.unwrap();
        println!("cospe match: {:?} closest={:?}", m.track.youtube_id, m.closest);
        assert!(m.closest.is_none());
        assert_ne!(m.track.youtube_id.as_deref(), Some("zvHy_DqR63s"));

        // Credited to a compilation on Spotify: found by title and length, played with a notice.
        let mut s = src("Carmelina", &["Merengues Dorados"], 243);
        s.spotify_id = Some("0jbWzbyfQ6X45AvzgNfOYj".into());
        let m = find(&yt, &store, Duration::from_secs(60), &s).await.unwrap();
        println!("carmelina match: {:?} closest={:?}", m.track.youtube_id, m.closest);
        assert!(m.closest.is_some());
        store.close().await;
        let _ = std::fs::remove_file(path);
    }
}
