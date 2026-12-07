//! Server and channel names for log lines.
//!
//! The log formatter shows `guild = <id>` and `channel = <id>` fields as names. It reads them from
//! this small directory, not from serenity's cache: a line logged while a cache lock is held would
//! otherwise wait on that same lock. Fed from the gateway (`guild_create`, `guild_update`,
//! `channel_create`, `channel_update`); a name that has not arrived yet still shows as the id.

use std::{fmt, sync::LazyLock};

use dashmap::DashMap;
use serenity::all::{Guild, GuildChannel, PartialGuild};
use tracing::field::{Field, Visit};
use tracing_subscriber::{
    field::{MakeVisitor, VisitFmt, VisitOutput},
    fmt::format::{DefaultVisitor, Writer},
};

static GUILDS: LazyLock<DashMap<u64, String>> = LazyLock::new(DashMap::new);
/// Keyed by channel id alone: snowflakes are unique across servers.
static CHANNELS: LazyLock<DashMap<u64, String>> = LazyLock::new(DashMap::new);

pub fn remember_guild(guild: &Guild) {
    GUILDS.insert(guild.id.get(), guild.name.clone());
    for (id, channel) in &guild.channels {
        CHANNELS.insert(id.get(), channel.name.clone());
    }
}

pub fn rename_guild(guild: &PartialGuild) {
    GUILDS.insert(guild.id.get(), guild.name.clone());
}

pub fn remember_channel(channel: &GuildChannel) {
    CHANNELS.insert(channel.id.get(), channel.name.clone());
}

/// The name to show for a `guild` or `channel` field, when it is one and the name is known.
pub fn for_field(field: &str, id: u64) -> Option<String> {
    let names = match field {
        "guild" => &GUILDS,
        "channel" => &CHANNELS,
        _ => return None,
    };
    names.get(&id).map(|n| n.clone())
}

/// Field format for `fmt::layer().fmt_fields(...)`: tracing's default one, with server and
/// channel ids replaced by their names.
pub struct NamedFields;

pub struct Named<'a>(DefaultVisitor<'a>);

impl<'a> MakeVisitor<Writer<'a>> for NamedFields {
    type Visitor = Named<'a>;

    fn make_visitor(&self, target: Writer<'a>) -> Named<'a> {
        Named(DefaultVisitor::new(target, true))
    }
}

impl Visit for Named<'_> {
    fn record_u64(&mut self, field: &Field, value: u64) {
        match for_field(field.name(), value) {
            Some(name) => self.0.record_str(field, &name),
            None => self.0.record_u64(field, value),
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.record_i64(field, value)
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.record_bool(field, value)
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.record_str(field, value)
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.0.record_error(field, value)
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0.record_debug(field, value)
    }
}

impl VisitOutput<fmt::Result> for Named<'_> {
    fn finish(self) -> fmt::Result {
        self.0.finish()
    }
}

impl VisitFmt for Named<'_> {
    fn writer(&mut self) -> &mut dyn fmt::Write {
        self.0.writer()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_guild_and_channel_fields_are_named() {
        GUILDS.insert(11, "Lounge Server".into());
        CHANNELS.insert(22, "Music".into());
        assert_eq!(for_field("guild", 11).as_deref(), Some("Lounge Server"));
        assert_eq!(for_field("channel", 22).as_deref(), Some("Music"));
        assert_eq!(for_field("channel", 11), None, "a server id is not a channel");
        assert_eq!(for_field("guild", 404), None, "unknown ids stay ids");
        assert_eq!(for_field("bot", 11), None, "other fields are left alone");
    }

    #[test]
    fn log_lines_show_names() {
        use std::{
            io,
            sync::{Arc, Mutex},
        };
        struct Buf(Arc<Mutex<Vec<u8>>>);
        impl io::Write for Buf {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(data);
                Ok(data.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        GUILDS.insert(31, "Lounge Server".into());
        let out = Arc::new(Mutex::new(Vec::new()));
        let sink = out.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .fmt_fields(NamedFields)
            .with_writer(move || Buf(sink.clone()))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(guild = 31u64, channel = 999u64, bot = 0, "player ending");
        });
        let line = String::from_utf8(out.lock().unwrap().clone()).unwrap();
        assert!(line.contains(r#"player ending guild="Lounge Server" channel=999 bot=0"#), "{line}");
    }
}
