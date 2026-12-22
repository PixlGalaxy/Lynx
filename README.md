# Lynx

[![Add to Discord](https://img.shields.io/badge/Add%20to-Discord-5865F2?logo=discord&logoColor=white)](https://discord.com/oauth2/authorize?client_id=881730763907792907&scope=bot%20applications.commands&permissions=3148801)
[![Build](https://img.shields.io/github/actions/workflow/status/PixlGalaxy/Lynx/docker-publish.yml?branch=main&label=build)](https://github.com/PixlGalaxy/Lynx/actions/workflows/docker-publish.yml)
[![Version](https://img.shields.io/github/v/tag/PixlGalaxy/Lynx?sort=semver&label=version)](https://github.com/PixlGalaxy/Lynx/tags)
[![Image](https://img.shields.io/badge/image-ghcr.io%2Fpixlgalaxy%2Flynx-2496ED?logo=docker&logoColor=white)](https://github.com/PixlGalaxy/Lynx/pkgs/container/lynx)
[![License](https://img.shields.io/badge/license-AGPL--3.0%20%2B%20Commons%20Clause-blue)](LICENSE)

A Discord music bot with a built-in panel that opens as a Discord Activity.

- Play from YouTube, YouTube Music, Spotify and anything yt-dlp supports; each voice channel keeps the audio of its previous, current and next few tracks on disk, so they start at once.
- Manage the queue, seek, read synced lyrics, see each track's genres, add tracks back from your History tab (to the queue or to play next) and change settings from the Activity panel.
- Resumes where it left off after a restart, as long as someone is still in the voice channel.
- Can run several bots at once, so different voice channels in the same server each get their own music.
- Optional AI radio (`/radio`) based on your listening history, powered by your own Ollama server.

> Work in progress: this branch is a full rewrite of the previous PIXL/Rawon bot.

## Requirements

- Docker
- A Discord application for the main bot (and optionally more applications used as voice-only nodes)
- A public HTTPS URL for the Activity panel

## Running

```sh
cp .env.example .env   # fill in your tokens and URLs
docker compose up -d --build
```

All settings are environment variables; see [.env.example](.env.example).

### Saved playlists

Every playlist, album or artist page a user adds (with `/play` or from the panel) is saved to that user's Playlists tab in the panel: only its name, image, platform and URL. `MAX_STORED_PLAYLISTS` (default `20`, `0` turns saving off) caps the list per user; when it is full the least recently used unpinned entry is dropped, and when every entry is pinned new ones are not saved. Nothing is saved for users who turned their listening history off. The songs of a list are cached for 60 minutes per URL and shared by every user and server, and the panel's refresh button is limited per user (once every 5 seconds; spamming it blocks refreshes for 5 minutes), so popular lists do not flood Spotify or YouTube with requests.

### Saved track audio

Each voice channel keeps on disk, under `DATA_DIR/streams/{guild}/{channel}/audio/`, the audio of the previous track, the one playing and the next `PREFETCH_TRACKS`. Tracks up to 20 minutes are saved whole, longer ones only their first 20 minutes; the rest streams, with a fresh stream URL fetched about a minute before the saved part ends. A saved track plays without asking YouTube for a stream URL (YouTube refuses an old one after a few minutes; a refused URL is replaced at once). Other files are deleted as the queue moves on, and a channel's folder goes when its queue is deleted or the bot leaves. A restart or an update keeps it, so a resumed queue plays at once.

| Variable | Default | Meaning |
| --- | --- | --- |
| `PREFETCH_TRACKS` | `2` | Upcoming tracks each player prepares and saves while one plays, one at a time, a few seconds apart. `0` turns it off; at most `5`. |
| `STREAM_CACHE_MAX_MB` | `10240` (10 GB) | Disk for everything under `DATA_DIR/streams`, saved audio included, all channels together. Past it, the oldest files of channels that are not playing go first; the tracks playing are never touched, and when nothing more can go new tracks stream instead of being saved. |
| `DOWNLOAD_LIMIT_MBPS` | `100` | Speed cap for saving track audio, in megabits per second (100 is about 12.5 MB/s), all channels and bots together, so downloads never fill the network. `0`: no cap. |

Every request for a stream asks for at most 8 MiB (saving and playing alike; the next range follows when one ends): YouTube sends a larger range at playback speed. Playback itself is paced by the audio, and `YTDLP_LIMIT_RATE` still caps the yt-dlp fallback (HLS and live streams).

### Volume levelling

Some uploads are much louder or quieter than others. Once a track's audio is saved, Lynx measures it in the background, one track at a time (about a second each): its EBU R128 integrated loudness (LUFS; gating leaves silence and quiet intros out) and its highest sample. The result is kept in the database per track, once for every server. When a measured track starts, it plays nearer -11 LUFS (louder than the -14 YouTube and Spotify use: most current pop comes at -7 to -10, and quiet songs can rarely be raised without clipping, so -14 would mostly make everything quieter):

- within 2 dB of it: untouched, so a song that already sounds right is never raised;
- louder: lowered by up to 10 dB;
- quieter: raised by at most 6 dB, and only as far as its highest sample stays 1 dB below full scale, so it never clips.

It is a plain volume change on top of the channel's volume (no compressor or limiter: the song's sound is untouched), set when a track starts and never in the middle of it. A track not measured yet (the first time it plays straight from YouTube) plays as it is, and is levelled from its next play. Songs that need no change keep Opus passthrough; a levelled song is re-encoded, as any volume other than 100% already is. It is on by default and managers turn it off per server in the panel (**Settings > Level the volume**), which also restores the playing song at once. The panel shows the change applied to the playing song (for example `−4.2 dB`).

### Genres

Genres of the tracks played and queued are looked up in the background, shown in the panel as soon as a track gets them, and used by the radio. Only real tags count: a track nobody tagged stays without genres, and Ollama is never asked for them. Sources, in order:

| Variable | Default | Meaning |
| --- | --- | --- |
| `LASTFM_API_KEY` | empty | Last.fm (track tags, then the artist's). Only used when set. Last.fm now requires a Pro subscription for these methods, so a free key is refused and Last.fm is skipped. |
| `MUSICBRAINZ_USER_AGENT` | empty | Required by MusicBrainz: a contact, for example `"Lynx/1.0 (you@example.com)"`. Genres by ISRC or search, from the recording, else its album, else its artist; one request per second. |
| `LISTENBRAINZ_TOKEN` | empty | Optional: the same MusicBrainz genres for many tracks per request, so a playlist is tagged in seconds instead of track by track. Free account; the token is under Settings > User token on [listenbrainz.org](https://listenbrainz.org/settings/). |
| `DEEZER_ENABLED` | `true` | Deezer (no key): the genres of the track's album when MusicBrainz has none. Broad genres only ("Dance", "Rap/Hip Hop"). |

A track found without genres is looked up again when it is played 7 days later, then after 14 more days; after that third round it is given up.

### Radio suggestions

Besides your own listening history, the radio (`AI_ENABLED=true`) suggests tracks like your favorites from every source set up: ListenBrainz's radio of your favorite artists (with `LISTENBRAINZ_TOKEN`), Deezer's artists related to your most played ones and their top tracks (unless `DEEZER_ENABLED=false`), and Last.fm's similar tracks and artists (only with `LASTFM_API_KEY`). A radio prompt that names genres also brings popular tracks of those genres: ListenBrainz's radio of the genre (fine genres such as bachata or dubstep), Deezer's chart of the genre (broad genres only), Last.fm's top tracks of the tag (with its key), and the most played tracks of those genres in Lynx's own catalog. Live versions, a cappella, medleys and DJ mixes are left out.

### Ollama on a shared GPU

The AI radio uses Ollama only when a model is usable, so the GPU can be shared with other workloads:

| Variable | Default | Meaning |
| --- | --- | --- |
| `OLLAMA_URL` | empty | Ollama server. Empty: no LLM, the radio uses only the recommendation algorithm. |
| `OLLAMA_MODEL` | required with `OLLAMA_URL` | Preferred model. |
| `OLLAMA_CHECKED_MODELS` | empty | Comma-separated alternates that are also acceptable, in order of preference. |
| `OLLAMA_LOAD_RETRY_SECS` | `30` | Wait before retrying a failed load of the preferred model. |
| `OLLAMA_KEEP_ALIVE` | `30m` | How long Ollama keeps the preferred model loaded after use. |
| `OLLAMA_TIMEOUT_SECS` | `120` | Timeout of each model load and chat request. |

Before each use Lynx asks Ollama which models are loaded (`/api/ps`, cached for 30 seconds). If the preferred model is loaded it is used; otherwise, if any checked model is loaded, that one is used and nothing is loaded. Only when no acceptable model is in memory does Lynx load the preferred one. If that fails (for example, not enough GPU memory), it checks again for a checked model, waits `OLLAMA_LOAD_RETRY_SECS` (the radio shows "waiting in line"), checks once more and retries the load once. If that fails too, the radio continues with the algorithm alone. Lynx never unloads other models, and does not change the keep-alive of an alternate model it borrows.

On startup the main bot uploads its own button icons as application emojis of its Discord application (16 small PNGs from [assets/emojis/](assets/emojis/), only the missing ones; nothing is ever deleted). If that fails, the buttons simply show text only. To change the icons, edit and run `scripts/gen-emojis.mjs`; emojis are matched by name, so delete the old one in the Developer Portal (Emojis tab) for a redrawn icon to be uploaded again.

## Monitoring

Lynx serves a public health report for uptime monitors at the root of the Activity domain, outside the panel's Discord-only check:

- `GET https://<activity-domain>/health`: the whole report. HTTP `200` when the status is `ok` or `degraded`, `503` when it is `down`.
- `GET https://<activity-domain>/health/core`: the process and its database only (never the bots' gateways). HTTP `200` while the database answers `SELECT 1` within 2 s, `503` otherwise: `{"status":"ok","checkedAt":"...","database":{"ok":true,"latencyMs":1}}`.
- `GET https://<activity-domain>/health/nodes`: the voice bots together (the main bot never counts here). HTTP `200` while at least one is up, with `status` `degraded` and the others named in `trouble` when some are down or slow; `503` when every voice bot is down; `200` with an empty list when there are none: `{"status":"degraded","checkedAt":"...","total":3,"up":2,"trouble":["Node 2"],"nodes":[{"index":1,"name":"Node 1","status":"ok"},...]}`.
- `GET https://<activity-domain>/health/bots/N`: one bot (`0` is the main bot, `1..` the voice bots in `NODE_TOKENS` order). HTTP `200` while that bot is connected, `503` when it is down, `404` for an unknown number.

```json
{
  "status": "ok",
  "version": "0.1.0",
  "commit": "abc1234",
  "uptimeSecs": 12345,
  "checkedAt": "2026-11-24T12:00:00Z",
  "bots": [
    { "index": 0, "role": "main", "name": "Lynx", "status": "ok", "connected": true,
      "shards": { "total": 1, "connected": 1 }, "gatewayPingMs": 42, "guilds": 120,
      "voiceSessions": 3, "downSince": null },
    { "index": 1, "role": "voice", "name": "Lynx 2", "status": "ok", "connected": true,
      "shards": { "total": 1, "connected": 1 }, "gatewayPingMs": 45, "guilds": 80,
      "voiceSessions": 2, "downSince": null }
  ],
  "services": {
    "database": { "ok": true, "latencyMs": 1 },
    "ytdlp": { "ok": true, "version": "2026.11.23" },
    "ollama": { "ok": true }
  },
  "players": { "active": 5, "playing": 3 }
}
```

`role` is `main` or `voice`; `connected` means every shard of that bot has a live gateway session; `downSince` is when the current outage started (RFC 3339, `null` while fully connected); `ollama` is `null` when Ollama is not configured; `ytdlp.version` is `null` for the first seconds after a start, before yt-dlp has been asked. The report contains no tokens, ids, server or channel names, user data or error details.

Status rules (a gateway outage shorter than 30 seconds is a normal reconnect and does not count yet):

| Status | When |
| --- | --- |
| `down` (503) | The main bot has had no gateway connection for over 30 s, or the database does not answer `SELECT 1` within 2 s. |
| `degraded` (200) | A voice bot has been disconnected for over 30 s, a shard of the main bot has been down for over 30 s, a bot's gateway ping is over 1000 ms, yt-dlp is missing or unusable, or Ollama is configured but does not answer. |
| `ok` (200) | Everything else. |

A bot's own `status` (used by `/health/bots/N`) follows the same rules for that bot alone. The report is computed at most once every 5 seconds and served from memory in between; the yt-dlp version comes from a cache refreshed every 15 minutes, and Ollama is checked with `/api/ps` (which never loads a model), reusing an answer up to a minute old. nginx limits these paths to 10 requests per second per IP (burst 20; over the limit answers `429`) and marks them `Cache-Control: no-store` and `X-Robots-Tag: noindex`. The internal `/backend/healthz` used by the Docker health check is unchanged.

### Better Stack status page (admin panel > Status page)

The admin panel can set this up for you (**System > Status page**, `/system/status-page`). On your Better Stack status page it makes a section **Lynx Discord Bot** with, in this order: **Web Panel**, **Lynx Core** (the container: server, database, yt-dlp, Ollama), **Lynx Main** and **Lynx Nodes** (every voice bot in `NODE_TOKENS` in one entry, only when there are voice bots). That is 4 monitors, whatever the number of voice bots. Each one is green, yellow or red:

- **Red (down)** comes from a Better Stack monitor per entry (type *URL becomes unavailable*, checked every 3 minutes, optional e-mail alert): Web Panel checks `https://<activity-domain>/`, Lynx Core `/health/core`, Lynx Main `/health/bots/0` and Lynx Nodes `/health/nodes` (red only when every voice bot is down).
- **Yellow (degraded)** is posted by Lynx itself as a status report on the page when something has been wrong for 2 minutes in a row, and resolved after 2 minutes back to normal (one report per entry, with a short English text and never ids, names or user data). Lynx Core: yt-dlp missing or unusable, the database slower than 1 s, or Ollama configured but not answering. Lynx Main / Lynx Nodes: gateway ping over 1000 ms, a shard down for over 30 s while the bot is still connected, or 3 or more reconnects in 10 minutes; for Lynx Nodes also some (not all) voice bots down, and the report names the nodes, for example "Node 2: Offline, so music may not start in some voice channels.". Web Panel: every 5 minutes Lynx opens the panel's WebSocket through its own public address (`wss://<activity-domain>/backend/ws`) and expects the server's "unauthorized" answer; when that fails, "Live updates in the panel may not work". Open report ids are kept in the database, so a restart neither duplicates nor forgets one. Without internet Lynx cannot post anything, and the monitors show red.

Steps: in Better Stack make an API token (**Settings > API tokens**, a Team API token), paste it in **API token** (it is checked against Better Stack, stored encrypted with a key file `appdata/statuspage.key` made on first use, and never shown again: only "ends in ...abcd"), pick the **status page**, choose whether Better Stack e-mails you when a monitor goes down, and press **Set up**. **Sync** applies changes later (a new `PUBLIC_URL`, voice bots added or all removed, another page, the e-mail switch; it also removes the one-entry-per-voice-bot "Node N" items older versions made) and reuses everything it made before. If Better Stack refuses something (for example the monitor limit of your plan, or a bad token), its message is shown and whatever that run had created is deleted again. **Remove from Better Stack** deletes the monitors, the section and its entries Lynx made. Nothing is sent to Better Stack until a token is saved and Set up has run. If `appdata/statuspage.key` is lost, the page asks for the token again. Read-only admin API tokens cannot see or change any of this.

### Better Uptime (Better Stack), by hand

The manual alternative, without the admin panel:

1. **Monitors → Create monitor**, type *URL becomes unavailable*, URL `https://<activity-domain>/health`. A `503` (down), a timeout or any other non-2xx answer alerts; `degraded` still answers `200`.
2. Optional, for partial outages: a second monitor on the same URL of type *URL doesn't contain keyword* / *Keyword should not exist* with the keyword `"degraded"` (with the quotes, so it matches the status value and never a bot name).
3. Optional: `https://<activity-domain>/health/bots/0` (main) and `https://<activity-domain>/health/nodes` (all voice bots together), or one monitor per bot (`/health/bots/1`, and so on), each of type *URL becomes unavailable*.
4. **Status pages → your page → Structure**: add a section "Discord bots" and put the monitors in it: "Lynx" (the `/health` monitor, plus the keyword monitor if you made it) and, optionally, one entry per bot. Lynx then shows green when everything works, degraded when the keyword monitor fires, and red when `/health` fails.

## Admin panel

An operator panel on its own port, separate from the Activity: status of every bot, an activity summary, the live log, notices / scheduled downtime and a few runtime switches. It is **off** unless `ADMIN_USERNAME` and a password are set. Its code lives in [admin/](admin/): the UI in `admin/web` (its own Vite app) and the backend in `admin/server` (compiled into the bot).

| Variable | Default | Meaning |
| --- | --- | --- |
| `ADMIN_USERNAME` | empty | Required to turn the admin panel on. |
| `ADMIN_PASSWORD` | empty | Plain password (any non-empty value). Leading and trailing spaces are ignored. |
| `ADMIN_PASSWORD_HASH` | empty | Argon2 hash of the password instead of the plain one (wins when both are set). Make it with `docker compose run --rm -T --entrypoint /app/lynx lynx hash-admin-password` (or `lynx hash-admin-password` outside Docker), type the password, and put the output in `.env` **inside single quotes** (it contains `$`). |
| `ADMIN_HTTP_HOST` / `ADMIN_HTTP_PORT` | `127.0.0.1` / `4001` | Internal admin listener. Only matters without Docker: the image always uses `127.0.0.1:4001`. |
| `ADMIN_COOKIE_SECURE` | `auto` | `auto`: the session cookie is `Secure` when the request came over HTTPS (`X-Forwarded-Proto: https` from your proxy). `true` / `false` force it. |
| `ADMIN_WEB_DIR` | empty | Folder of the built admin UI for the backend to serve itself (Windows dev run only; nginx serves it in the image). |

In Docker, nginx serves the admin UI on container port **8081** and proxies only that server's `/api/` to the admin listener; the Activity server on 8080 has no route to it. Publish it in `docker-compose.yml` (`- "81:8081"`, commented out by default). **Keep it off the internet**: publish it on a LAN address only (for example `"192.168.1.10:81:8081"`), or put it behind Nginx Proxy Manager with an access list and HTTPS.

Sections (each has its own address, for example `/activity` or `/system/logs`; old `#logs` links still work):

- **Overview**: status per bot (Main, Voice A, Voice B... with their names): connection, shards, ping, servers, voice sessions; totals right now (servers, players, players playing music, people listening); services (database, yt-dlp version and update state, Ollama); version, commit, uptime and memory. Refreshed every 10 seconds.
- **Activity**: the last hour (per minute) and the last 24 hours (per 15 minutes): slash commands by name, button clicks, panel requests by route group, tracks started, failed and skipped (cut before their end: skip, previous, skip to, stop...), searches, yt-dlp resolves with average and p95 resolve time and time to first audio, rate-limit refusals, warnings and errors. Kept in memory only (a restart starts from zero). **Lifetime** shows the same counters added up since the first start (kept across restarts, one bar per day for the last 90 days) and how many different servers ever used the bot; no song or user detail is kept. They live in `appdata/logs/panel/stats.db`.
- **System > Logs** (`/system/logs`): **Live**, the bot's log as it happens (the last 2000 lines, then new ones), with level colors, filters by level, source and text, pause, clear and download; and **Saved**, the log files kept on disk across restarts, one per day, in two folders under `appdata/logs`: `system/` (everything Lynx does at debug level, to dig into a failure) and `panel/` (the same lines as the live view). Each folder keeps 14 days and at most 1 GB: past either, the oldest day is deleted, and when today's file alone reaches 1 GB its oldest lines are cut 10 MB at a time. Pick a day, filter by level and text, load older lines, or download the day. Anything that looks like a token, an `Authorization` or `Cookie` value, a session token or a secret in a URL (stream signatures, OAuth codes) is redacted before it is shown or written.
- **System > Status page** (`/system/status-page`): the Better Stack status page integration (see [Monitoring](#better-stack-status-page-admin-panel--status-page)): API token (write-only), status page, e-mail alerts, Set up / Sync, Remove, and a live table of each entry (its state on the page, whether a Lynx report is open, and what Lynx sees right now). Signed-in admins only.
- **System > Tokens** (`/system/tokens`): read-only API tokens for scripts and helpers. A token reads everything the panel shows (overview, activity, logs, notices, settings) with `Authorization: Bearer <token>` and can change nothing. It is shown once when made; only its hash is stored. Revoke one and it stops working at once; wrong tokens are limited per address. It only works where the admin port is reachable, so keep that on your LAN.
- **Notices**: create, edit and delete notices of type scheduled downtime, information or warning, with a title, a message, a start time, a duration or end time, an optional "show from" time (default: right away) and an active switch. Times are entered in your local time and stored in UTC. The soonest visible notice is added as a small line to every message the bot sends in Discord (Discord timestamps, so each user reads it in their own time zone), and appears as a banner at the top of the Activity panel (live; each user can hide it). Notices disappear on their own after the end time and are deleted 30 days later. The **Automatic update notices** card at the bottom announces image updates by itself (see below).
- **Tweaks** (no restart, kept across restarts): maintenance mode (new songs are refused in `/play`, `/radio` and the panel, with the notice; what is playing keeps playing), pause the daily yt-dlp self-update, check for a yt-dlp update now, clear the in-memory stream URL cache, clear the lookup cache (saved searches, list pages, YouTube matches).

Security: both the username and the password are compared in constant time (or the password is checked against the Argon2 hash); sign-ins are limited to 5 per minute per address (and 30 per minute overall); the session is a random token in an `HttpOnly`, `SameSite=Strict` cookie (`Secure` over HTTPS) that expires after 12 hours (a restart signs you out); every change needs a custom header and a same-origin request (CSRF). The admin panel cannot read settings or secrets and cannot run commands.

Isolation: the admin listener runs on its own small runtime (two threads) on its own thread, with request timeouts, a body size limit, at most 32 requests in flight, 64 connections and 4 live log viewers. Handlers only read snapshots and counters the bot keeps anyway; database and yt-dlp work is handed to the bot with a short timeout. A panic in admin code answers 500; if the admin listener fails (for example its port is taken) it is logged and retried, and the bot keeps running either way. The log tee never waits for a viewer: a slow one skips lines.

### Automatic update notices

If the container updates itself on a schedule (Unraid's auto update plugin for Docker containers, which pulls a newer image at a fixed time and recreates the container), Lynx can warn users ahead of each update. In the admin panel, **Notices** > **Automatic update notices**:

1. **Image**: the exact image and tag the container runs, for example `ghcr.io/pixlgalaxy/lynx:lynx` (the `Lynx` branch build) or `ghcr.io/pixlgalaxy/lynx:latest` (`main`). It must match the *Repository* field of the Unraid container, or the check compares against a different build.
2. **Schedule**: the same frequency, day and time as the plugin (the plugin's Docker auto update settings in Unraid), for example *daily* at `04:00`, or *weekly* on Sunday at `03:00`. **Time zone**: Unraid's own (Settings > Date and Time), as an IANA name like `America/Mexico_City`; it defaults to the container's `TZ` (Unraid sets it), else UTC. Daylight saving time is handled: a time skipped when clocks go forward moves to right after the change, a time that happens twice when clocks go back uses the first one.
3. **Announce**: 24 hours or 3 days before the window, or a custom number of hours. **Expected duration**: how long users should expect the bot to be away (default 5 minutes). **Check every**: how often the registry is checked (default 60 minutes, at least 10).
4. **Notice text**: title and message in English and Spanish; `{minutes}` becomes the expected duration. The notice uses the text in the bot's language (`BOT_LOCALE`).
5. Turn on **Announce updates automatically** and save. **Check now** checks right away.

How it works: every interval Lynx asks GitHub Container Registry (anonymously; set `GHCR_TOKEN` only for a private image) for the tag's `linux/amd64` image and reads its `org.opencontainers.image.revision` label, the commit the CI built it from. When it differs from the commit Lynx is running, the update will happen at the next window, so Lynx keeps **one** scheduled downtime notice for it: it starts at the next window after now, lasts the expected duration, and shows from the lead time before (or right away when the window is closer than that). A newer image before the window keeps the same notice. When the window passes and Lynx still runs the old commit (the plugin did not update), the notice moves to the next window. Once the container restarts on the new image the commits match and the notice is removed. It reaches users like any notice: the line in Discord replies and the Activity banner.

The card shows the running commit, the published one and when it was checked, the last error, and the next window in your local time and in UTC. Builds without a commit (local development) never create notices. The automatic notice is marked *Automatic* in the list; it cannot be edited by hand (change the settings), and if you delete it the next check puts it back while an update is pending. Errors are logged as warnings and never block the bot; each request has a timeout.

## Development

The Rust toolchain runs inside Docker, so nothing needs to be installed on the host:

```sh
scripts/cargo.sh check
scripts/cargo.sh test
```

The panel lives in [web/](web/) (React, Vite, Tailwind). The admin UI is a separate app in [admin/web/](admin/web/) (`pnpm install`, `pnpm build`, `pnpm test`; `pnpm dev` runs it with live reload against a running admin listener on 127.0.0.1:8081).

On Windows without Docker, `scripts/dev-windows.ps1` runs the bot on `127.0.0.1:8080` and the panel on port 5173; with `ADMIN_USERNAME` and `ADMIN_PASSWORD` in `.env` the bot also serves the admin UI and API itself on `http://127.0.0.1:8081` (`-AdminPort` to change it).

## License

Lynx is licensed under the [GNU Affero General Public License v3.0](LICENSE) with the [Commons Clause](https://commonsclause.com/) condition. In short:

- You can use, study, modify and run Lynx for free, including hosting it for your own communities.
- If you modify Lynx and run it for others (even only as a hosted bot or website), you must publish your changes under the same license. It cannot be made proprietary.
- You may not sell it: no charging for Lynx itself, for hosting it, or for any product or service whose value comes from it.

The [LICENSE](LICENSE) file is the binding text; this summary is not legal advice.
