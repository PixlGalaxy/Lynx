//! Log timestamps in the server's own zone (`TZ`, an IANA name such as `America/Mexico_City`), so
//! the bot's lines read the operator's clock, the same one nginx uses. Without a valid `TZ`, UTC.
//!
//! The layout is tracing's default (RFC 3339 with microseconds), with the zone's offset in place of
//! the `Z` outside UTC: `2026-12-06T21:01:44.008754-06:00`.

use std::{fmt, time::SystemTime};

use chrono::{DateTime, Offset, Utc};
use chrono_tz::Tz;
use tracing_subscriber::fmt::{format::Writer, time::FormatTime};

pub struct LocalTimer {
    tz: Option<Tz>,
}

impl LocalTimer {
    /// `TZ` from the process environment, which is where the container sets it. (`.env` is read
    /// after logging starts, so a `TZ` only in `.env` does not reach the log clock.)
    pub fn from_env() -> Self {
        let tz = std::env::var("TZ")
            .ok()
            .and_then(|raw| crate::updates::schedule::parse_tz(&raw));
        Self { tz }
    }

    pub fn tz(&self) -> Option<Tz> {
        self.tz
    }
}

/// Today in the log zone (UTC without one): the day a log line belongs to.
pub fn local_date(now: DateTime<Utc>, tz: Option<Tz>) -> chrono::NaiveDate {
    match tz {
        Some(tz) => now.with_timezone(&tz).date_naive(),
        None => now.date_naive(),
    }
}

pub fn format(now: DateTime<Utc>, tz: Option<Tz>) -> String {
    match tz.map(|tz| now.with_timezone(&tz)) {
        Some(local) if local.offset().fix().local_minus_utc() != 0 => {
            local.format("%Y-%m-%dT%H:%M:%S%.6f%:z").to_string()
        }
        _ => now.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string(),
    }
}

impl FormatTime for LocalTimer {
    fn format_time(&self, w: &mut Writer<'_>) -> fmt::Result {
        w.write_str(&format(DateTime::<Utc>::from(SystemTime::now()), self.tz))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> DateTime<Utc> {
        // 03:01:45.008754 UTC, the bot line from the report.
        DateTime::from_timestamp(1_796_612_505, 8_754_000).unwrap()
    }

    #[test]
    fn local_zone_gets_its_offset() {
        let mx: Tz = "America/Mexico_City".parse().unwrap();
        assert_eq!(format(at(), Some(mx)), "2026-12-06T21:01:45.008754-06:00");
        let india: Tz = "Asia/Kolkata".parse().unwrap();
        assert_eq!(format(at(), Some(india)), "2026-12-07T08:31:45.008754+05:30");
    }

    #[test]
    fn utc_keeps_the_z() {
        assert_eq!(format(at(), None), "2026-12-07T03:01:45.008754Z");
        assert_eq!(format(at(), Some(Tz::UTC)), "2026-12-07T03:01:45.008754Z");
    }
}
