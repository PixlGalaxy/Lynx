// Shapes of the admin API (src/api/admin in the backend). Times are epoch ms.

export type Status = 'ok' | 'degraded' | 'down'

export type BotReport = {
  index: number
  role: 'main' | 'voice'
  name: string
  status: Status
  connected: boolean
  shards: { total: number; connected: number }
  gatewayPingMs: number | null
  guilds: number
  voiceSessions: number
  downSince: string | null
}

export type HealthReport = {
  status: Status
  version: string
  commit: string | null
  uptimeSecs: number
  checkedAt: string
  bots: BotReport[]
  services: {
    database: { ok: boolean; latencyMs: number | null }
    ytdlp: { ok: boolean; version: string | null }
    ollama: { ok: boolean } | null
  }
  players: { active: number; playing: number }
}

export type Flags = { maintenanceMode: boolean; ytdlpUpdatesPaused: boolean }

export type Totals = { servers: number; playersActive: number; playersPlaying: number; listeners: number }

export type Overview = {
  health: HealthReport
  /** "Main", "Voice A", ... in `health.bots` order. */
  labels: string[]
  totals: Totals
  memoryBytes: number | null
  snapshotAt: number
  flags: Flags
  ytdlp: { version: string | null; updatesPaused: boolean; job: YtdlpJob }
  notices: { total: number; visible: number }
  serverNow: number
}

export type CounterName =
  | 'commands'
  | 'buttons'
  | 'autocomplete'
  | 'apiRequests'
  | 'tracksStarted'
  | 'tracksFailed'
  | 'tracksSkipped'
  | 'searches'
  | 'resolves'
  | 'resolvesCached'
  | 'rateLimited'
  | 'warnings'
  | 'errors'

/** Lifetime totals (`GET /api/activity/lifetime`): every day since `firstDay`, bars for the last `days`. */
export type Lifetime = {
  firstDay: string
  firstChartDay: string
  days: number
  /** Different servers that ever used the bot. */
  servers: number
  totals: Record<CounterName, number>
  /** One point per day, oldest first, ending today. */
  series: Record<CounterName, number[]>
  commands: NamedCount[]
  buttons: NamedCount[]
  api: NamedCount[]
}

export type TimingSummary = { count: number; avgMs: number | null; p95Ms: number | null }
export type NamedCount = { name: string; count: number }

export type ActivityWindow = {
  windowMinutes: number
  stepMinutes: number
  endMinute: number
  totals: Record<CounterName, number>
  series: Record<CounterName, number[]>
  commands: NamedCount[]
  buttons: NamedCount[]
  api: NamedCount[]
  resolve: TimingSummary
  start: TimingSummary
}

export type Activity = { hour: ActivityWindow; day: ActivityWindow; serverNow: number }

export type LogLevel = 'error' | 'warn' | 'info' | 'debug' | 'trace'
export type LogLine = { seq: number; ts: number; level: LogLevel; target: string; text: string }

export type NoticeKind = 'maintenance' | 'info' | 'warning'

export type Notice = {
  id: number
  kind: NoticeKind
  title: string
  message: string
  startsAt: number
  endsAt: number
  showFrom: number
  active: boolean
  createdAt: number
  updatedAt: number
  /** Managed by the automatic update notices (not editable by hand). */
  auto: boolean
  /** What users see right now: null when hidden (inactive, not announced yet, ended). */
  phase: 'upcoming' | 'active' | null
  ended: boolean
}

export type NoticeInput = {
  kind: NoticeKind
  title: string
  message: string
  startsAt: number
  durationMinutes?: number
  endsAt?: number
  showFrom?: number
  active: boolean
}

export type YtdlpJob = {
  running: boolean
  finishedAt: number | null
  outcome: 'updated' | 'up_to_date' | 'failed' | null
  version: string | null
}

export type Tweaks = { flags: Flags; ytdlp: { version: string | null; job: YtdlpJob } }
export type TweaksInput = Partial<Flags>

export type Weekday = 'mon' | 'tue' | 'wed' | 'thu' | 'fri' | 'sat' | 'sun'
export type UpdateTemplate = { title: string; message: string }
export type UpdateTemplates = { en: UpdateTemplate; es: UpdateTemplate }

export type AutoUpdateSettings = {
  enabled: boolean
  image: string
  frequency: 'daily' | 'weekly'
  weekday: Weekday
  /** `HH:MM` in `timezone`. */
  time: string
  timezone: string
  leadHours: number
  durationMinutes: number
  checkIntervalMinutes: number
  templates: UpdateTemplates
}

export type AutoUpdateStatus = {
  checking: boolean
  publishedCommit: string | null
  checkedAt: number | null
  succeededAt: number | null
  lastError: string | null
  updateAvailable: boolean | null
}

export type AutoUpdate = {
  settings: AutoUpdateSettings
  status: AutoUpdateStatus
  /** Short commit of the running build; null for development builds. */
  runningCommit: string | null
  nextWindow: number | null
  defaults: { templates: UpdateTemplates; timezone: string }
  serverNow: number
}

/** Saved log folders: `system` (Lynx at debug) and `panel` (what the live view shows). */
export type LogKind = 'system' | 'panel'
export type LogFiles = {
  kind: LogKind
  /** Newest first. */
  files: Array<{ date: string; size: number }>
  totalBytes: number
  maxBytes: number
  keepDays: number
}
/** A line of a saved log file. `level` is empty for a line in another shape. */
export type SavedLogLine = { offset: number; time: string; level: LogLevel | ''; target: string; text: string }
export type SavedLogPage = { lines: SavedLogLine[]; next: number | null }
/** A read-only API token (the token itself is only returned once, when it is made). */
export type ApiToken = { id: number; name: string; createdAt: number; lastUsedAt: number | null }
