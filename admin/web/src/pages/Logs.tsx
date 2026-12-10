import { Download, Pause, Play, RefreshCw, Search, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Banner, Button, inputCls, Pill, Spinner } from '../components/ui'
import { adminApi, logDownloadUrl, streamLogs } from '../lib/api'
import { useErrorText } from '../lib/errors'
import { filterLines, type LogFilter } from '../lib/logs'
import { formatBytes } from '../lib/time'
import type { LogFiles, LogKind, LogLevel, LogLine, SavedLogLine } from '../lib/types'

/** Lines kept in the browser (the server keeps its own ring). */
const KEEP = 5000
const LEVELS: LogLevel[] = ['error', 'warn', 'info', 'debug', 'trace']
/** A compact select that sizes to its content (`inputCls` fills the row). */
const selectCls = inputCls.replace('h-9 w-full', 'h-8 w-auto')

const LEVEL_CLS: Record<LogLevel, string> = {
  error: 'text-red-600 dark:text-red-400',
  warn: 'text-amber-600 dark:text-amber-400',
  info: 'text-sky-600 dark:text-sky-400',
  debug: 'text-violet-600 dark:text-violet-400',
  trace: 'text-muted',
}

function stamp(ms: number) {
  const d = new Date(ms)
  const p = (n: number, w = 2) => String(n).padStart(w, '0')
  return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}.${p(d.getMilliseconds(), 3)}`
}

function LiveLogs() {
  const { t } = useTranslation()
  const errorText = useErrorText()
  const [lines, setLines] = useState<LogLine[]>([])
  const [error, setError] = useState<string | null>(null)
  const [online, setOnline] = useState(false)
  const [lagged, setLagged] = useState(0)
  const [paused, setPaused] = useState(false)
  const [filter, setFilter] = useState<LogFilter>({ levels: new Set(['error', 'warn', 'info', 'debug']), target: '', text: '' })
  const lastSeq = useRef(0)
  const clearedAt = useRef(0)
  const scroller = useRef<HTMLDivElement>(null)
  // Incoming lines are batched per animation frame: a burst never re-renders per line.
  const pending = useRef<LogLine[]>([])
  const frame = useRef(0)

  useEffect(() => {
    let close: (() => void) | null = null
    let cancelled = false
    const flush = () => {
      frame.current = 0
      const add = pending.current
      pending.current = []
      if (add.length) setLines((old) => [...old, ...add].slice(-KEEP))
    }
    const push = (l: LogLine) => {
      if (l.seq <= lastSeq.current || l.seq <= clearedAt.current) return
      lastSeq.current = l.seq
      pending.current.push(l)
      if (!frame.current) frame.current = requestAnimationFrame(flush)
    }
    adminApi
      .logs(0)
      .then((r) => {
        if (cancelled) return
        r.lines.forEach(push)
        close = streamLogs(lastSeq.current, {
          line: push,
          lagged: (n) => setLagged((x) => x + n),
          open: setOnline,
        })
      })
      .catch((e) => !cancelled && setError(errorText(e)))
    return () => {
      cancelled = true
      close?.()
      if (frame.current) cancelAnimationFrame(frame.current)
    }
  }, [errorText])

  const targets = useMemo(() => [...new Set(lines.map((l) => l.target))].sort(), [lines])
  const shown = useMemo(() => filterLines(lines, filter), [lines, filter])

  useEffect(() => {
    if (paused) return
    const el = scroller.current
    if (el) el.scrollTop = el.scrollHeight
  }, [shown, paused])

  const toggleLevel = (l: LogLevel) =>
    setFilter((f) => {
      const levels = new Set(f.levels)
      if (levels.has(l)) levels.delete(l)
      else levels.add(l)
      return { ...f, levels }
    })

  const download = () => {
    const text = shown.map((l) => `${new Date(l.ts).toISOString()} ${l.level.toUpperCase().padEnd(5)} ${l.target}: ${l.text}`).join('\n')
    const url = URL.createObjectURL(new Blob([text + '\n'], { type: 'text/plain' }))
    const a = document.createElement('a')
    a.href = url
    a.download = `lynx-logs-${new Date().toISOString().replace(/[:.]/g, '-')}.txt`
    a.click()
    setTimeout(() => URL.revokeObjectURL(url), 1000)
  }

  return (
    <div className="flex h-[calc(100vh-10rem)] min-h-[28rem] flex-col gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <p className="min-w-0 flex-1 text-sm text-muted">{t('logs.intro', { count: 2000 })}</p>
        <Pill tone={online ? 'ok' : 'degraded'}>{online ? t('logs.live') : t('logs.offline')}</Pill>
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <div className="flex flex-wrap gap-1">
          {LEVELS.map((l) => (
            <button
              key={l}
              type="button"
              aria-pressed={filter.levels.has(l)}
              onClick={() => toggleLevel(l)}
              className={`h-8 rounded-lg border px-2.5 text-xs font-medium transition-colors ${filter.levels.has(l) ? 'border-accent-500/40 bg-accent-500/10 text-fg' : 'border-line text-muted hover:text-fg'}`}
            >
              <span className={LEVEL_CLS[l]}>{t(`logs.levels.${l}`)}</span>
            </button>
          ))}
        </div>
        <select
          className={`${selectCls} max-w-56`}
          value={filter.target}
          onChange={(e) => setFilter((f) => ({ ...f, target: e.target.value }))}
          aria-label={t('logs.allTargets')}
        >
          <option value="">{t('logs.allTargets')}</option>
          {targets.map((x) => (
            <option key={x} value={x}>
              {x}
            </option>
          ))}
        </select>
        <label className="relative min-w-40 flex-1">
          <Search size={14} className="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 text-muted" />
          <input
            className={`${inputCls} h-8 pl-8`}
            placeholder={t('logs.filterText')}
            value={filter.text}
            onChange={(e) => setFilter((f) => ({ ...f, text: e.target.value }))}
          />
        </label>
        <Button icon={paused ? <Play size={14} /> : <Pause size={14} />} onClick={() => setPaused((p) => !p)}>
          {paused ? t('logs.resume') : t('logs.pause')}
        </Button>
        <Button
          icon={<Trash2 size={14} />}
          onClick={() => {
            clearedAt.current = lastSeq.current
            setLines([])
            setLagged(0)
          }}
        >
          {t('logs.clear')}
        </Button>
        <Button icon={<Download size={14} />} onClick={download} disabled={shown.length === 0}>
          {t('logs.download')}
        </Button>
      </div>
      {error && <Banner tone="error">{error}</Banner>}
      {lagged > 0 && <Banner tone="warning">{t('logs.lagged', { count: lagged })}</Banner>}
      <div
        ref={scroller}
        className="min-h-0 flex-1 overflow-auto rounded-2xl border border-line bg-surface p-3 font-mono text-xs leading-5"
        onWheel={(e) => e.deltaY < 0 && !paused && setPaused(true)}
      >
        {shown.length === 0 ? (
          <p className="text-muted">{t('logs.empty')}</p>
        ) : (
          shown.map((l) => (
            <div key={l.seq} className="break-words whitespace-pre-wrap hover:bg-surface-2">
              <span className="text-muted">{stamp(l.ts)}</span>{' '}
              <span className={`inline-block w-11 font-semibold uppercase ${LEVEL_CLS[l.level]}`}>{l.level}</span>{' '}
              <span className="text-muted">{l.target}</span> <span>{l.text}</span>
            </div>
          ))
        )}
      </div>
      <div className="flex items-center justify-between text-xs text-muted">
        <span>{t('logs.shown', { shown: shown.length, total: lines.length })}</span>
        {paused && <span>{t('logs.paused')}</span>}
      </div>
    </div>
  )
}

/** Lines per request of a saved day. */
const PAGE = 200
const SAVED_LEVELS: Array<LogLevel | ''> = ['', 'error', 'warn', 'info', 'debug']

/** `2026-12-10T17:29:52.162338-05:00` -> `17:29:52.162`. */
function clock(time: string) {
  const m = /T(\d{2}:\d{2}:\d{2}(?:\.\d{1,3})?)/.exec(time)
  return m ? m[1] : time
}

/** Saved days of `system` or `panel`, read from the server a page at a time (newest first). */
function SavedLogs() {
  const { t } = useTranslation()
  const errorText = useErrorText()
  const [kind, setKind] = useState<LogKind>('system')
  const [files, setFiles] = useState<LogFiles | null>(null)
  const [date, setDate] = useState('')
  const [level, setLevel] = useState<LogLevel | ''>('')
  const [input, setInput] = useState('')
  const [q, setQ] = useState('')
  const [lines, setLines] = useState<SavedLogLine[] | null>(null)
  const [next, setNext] = useState<number | null>(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [reload, setReload] = useState(0)
  // Answers for an older choice (folder, day, filters) are dropped.
  const generation = useRef(0)

  useEffect(() => {
    const id = setTimeout(() => setQ(input.trim()), 400)
    return () => clearTimeout(id)
  }, [input])

  useEffect(() => {
    let alive = true
    setFiles(null)
    adminApi.logFiles(kind).then(
      (f) => {
        if (!alive) return
        setFiles(f)
        setDate((d) => (f.files.some((x) => x.date === d) ? d : (f.files[0]?.date ?? '')))
      },
      (e) => alive && setError(errorText(e)),
    )
    return () => {
      alive = false
    }
  }, [kind, reload, errorText])

  const load = useCallback(
    async (before: number | null) => {
      if (!date) return
      const gen = before == null ? ++generation.current : generation.current
      setLoading(true)
      setError(null)
      try {
        const page = await adminApi.logFile({ kind, date, before, level: level || undefined, q: q || undefined, limit: PAGE })
        if (gen !== generation.current) return
        setLines((old) => (before == null ? page.lines : [...(old ?? []), ...page.lines]))
        setNext(page.next)
      } catch (e) {
        if (gen === generation.current) setError(errorText(e))
      } finally {
        if (gen === generation.current) setLoading(false)
      }
    },
    [kind, date, level, q, errorText],
  )

  useEffect(() => {
    setLines(null)
    setNext(null)
    if (date) void load(null)
  }, [load, date, reload])

  const current = files?.files.find((f) => f.date === date)

  return (
    <div className="space-y-3">
      <p className="text-sm text-muted">{t('logs.saved.intro')}</p>
      <div className="flex flex-wrap items-center gap-2">
        <div className="inline-flex rounded-lg border border-line bg-surface p-0.5" role="tablist" aria-label={t('logs.saved.folder')}>
          {(['system', 'panel'] as const).map((k) => (
            <button
              key={k}
              type="button"
              role="tab"
              aria-selected={kind === k}
              title={t(`logs.saved.${k}Hint`)}
              onClick={() => setKind(k)}
              className={`h-7 rounded-md px-3 text-xs font-medium transition-colors ${kind === k ? 'bg-accent-600 text-white' : 'text-muted hover:text-fg'}`}
            >
              {t(`logs.saved.${k}`)}
            </button>
          ))}
        </div>
        <select
          className={selectCls}
          value={date}
          onChange={(e) => setDate(e.target.value)}
          aria-label={t('logs.saved.day')}
          disabled={!files || files.files.length === 0}
        >
          {(files?.files ?? []).map((f) => (
            <option key={f.date} value={f.date}>
              {f.date} ({formatBytes(f.size)})
            </option>
          ))}
        </select>
        <select
          className={selectCls}
          value={level}
          onChange={(e) => setLevel(e.target.value as LogLevel | '')}
          aria-label={t('logs.saved.level')}
        >
          {SAVED_LEVELS.map((l) => (
            <option key={l || 'all'} value={l}>
              {l ? t('logs.saved.atLeast', { level: t(`logs.levels.${l}`) }) : t('logs.saved.allLevels')}
            </option>
          ))}
        </select>
        <label className="relative min-w-40 flex-1">
          <Search size={14} className="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 text-muted" />
          <input
            className={`${inputCls} h-8 pl-8`}
            placeholder={t('logs.filterText')}
            value={input}
            maxLength={200}
            onChange={(e) => setInput(e.target.value)}
          />
        </label>
        <Button variant="ghost" icon={<RefreshCw size={14} />} onClick={() => setReload((n) => n + 1)}>
          {t('logs.saved.refresh')}
        </Button>
        {current && (
          <a
            href={logDownloadUrl(kind, date)}
            className="inline-flex h-8 shrink-0 items-center justify-center gap-1.5 rounded-lg border border-line bg-surface px-3 text-sm font-medium shadow-xs hover:bg-surface-2"
          >
            <Download size={14} />
            {t('logs.download')}
          </a>
        )}
      </div>
      {files && (
        <p className="text-xs text-muted">
          {t('logs.saved.usage', {
            days: files.files.length,
            used: formatBytes(files.totalBytes),
            max: formatBytes(files.maxBytes),
            keep: files.keepDays,
          })}
        </p>
      )}
      {error && <Banner tone="error">{error}</Banner>}
      <div className="rounded-2xl border border-line bg-surface p-3 font-mono text-xs leading-5">
        {!files || (date && lines === null) ? (
          <div className="flex justify-center py-6">
            <Spinner />
          </div>
        ) : files.files.length === 0 ? (
          <p className="text-muted">{t('logs.saved.noFiles')}</p>
        ) : lines && lines.length === 0 && next == null ? (
          <p className="text-muted">{t('logs.empty')}</p>
        ) : (
          <>
            {(lines ?? []).map((l) => (
              <div key={l.offset} className="break-words whitespace-pre-wrap hover:bg-surface-2">
                <span className="text-muted">{clock(l.time)}</span>{' '}
                {l.level && <span className={`inline-block w-11 font-semibold uppercase ${LEVEL_CLS[l.level]}`}>{l.level}</span>}{' '}
                <span className="text-muted">{l.target}</span> <span>{l.text}</span>
              </div>
            ))}
            {next != null && (
              <div className="flex justify-center pt-2 font-sans">
                <Button loading={loading} onClick={() => void load(next)}>
                  {t('logs.saved.older')}
                </Button>
              </div>
            )}
          </>
        )}
      </div>
    </div>
  )
}

/** Live view (the in-memory ring) and the days saved on disk. */
export function LogsPage() {
  const { t } = useTranslation()
  const [tab, setTab] = useState<'live' | 'saved'>('live')
  return (
    <div className="space-y-3">
      <div className="inline-flex rounded-lg border border-line bg-surface p-0.5" role="tablist">
        {(['live', 'saved'] as const).map((x) => (
          <button
            key={x}
            type="button"
            role="tab"
            aria-selected={tab === x}
            onClick={() => setTab(x)}
            className={`h-7 rounded-md px-3 text-xs font-medium transition-colors ${tab === x ? 'bg-accent-600 text-white' : 'text-muted hover:text-fg'}`}
          >
            {t(`logs.tabs.${x}`)}
          </button>
        ))}
      </div>
      {tab === 'live' ? <LiveLogs /> : <SavedLogs />}
    </div>
  )
}
