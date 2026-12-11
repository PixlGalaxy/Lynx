import { History, ListStart, Plus, Search, X } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { SongRow } from '../components/TasteCard'
import { useToast } from '../components/Toasts'
import { Button, Card, IconButton, Segmented, Spinner, Tip, inputCls } from '../components/ui'
import { api } from '../lib/api'
import { onTasteChanged, openAccount } from '../lib/events'
import { useLynx } from '../lib/lynx'
import type { AddPosition, GenreTrack, HistorySort } from '../lib/types'

/** Songs fetched per request; the next page loads when the end of the list scrolls into view. */
const PAGE = 50
/** Wait after the last keystroke before searching. */
const SEARCH_DELAY_MS = 300

type Page = { tracks: GenreTrack[]; total: number; cap: number }

/**
 * The signed-in user's whole listening history, a page at a time, newest or most played first,
 * with a search. Removing a song only takes it out of the history (no dislike). Works without a
 * voice channel: it is the user's own data.
 */
export function HistoryScreen() {
  const { t } = useTranslation()
  const { run, channelId, permissions } = useLynx()
  const toast = useToast()
  const [historyOn, setHistoryOn] = useState<boolean | null>(null)
  const [adding, setAdding] = useState<string | null>(null)
  // Like the add box: only in a voice channel; in DJ mode only DJs and managers add next.
  const canAdd = !!channelId && permissions.canAdd
  const canNext = permissions.canControl
  const [sort, setSort] = useState<HistorySort>('recent')
  const [input, setInput] = useState('')
  const [search, setSearch] = useState('')
  const [data, setData] = useState<Page | null>(null)
  const [failed, setFailed] = useState(false)
  const [loadingMore, setLoadingMore] = useState(false)
  const [reloadKey, setReloadKey] = useState(0)
  // Answers of an older sort / search are dropped.
  const generation = useRef(0)
  const sentinel = useRef<HTMLDivElement>(null)

  useEffect(() => onTasteChanged(() => setReloadKey((n) => n + 1)), [])
  useEffect(() => {
    let alive = true
    api.prefs().then(
      (p) => alive && setHistoryOn(p.historyEnabled),
      () => alive && setHistoryOn(true),
    )
    return () => {
      alive = false
    }
  }, [reloadKey])

  useEffect(() => {
    const id = setTimeout(() => setSearch(input.trim()), SEARCH_DELAY_MS)
    return () => clearTimeout(id)
  }, [input])

  useEffect(() => {
    if (!historyOn) return
    const gen = ++generation.current
    setData(null)
    setFailed(false)
    api.history(sort, search, PAGE, 0).then(
      (d) => gen === generation.current && setData(d),
      () => gen === generation.current && setFailed(true),
    )
  }, [historyOn, sort, search, reloadKey])

  const hasMore = !!data && data.tracks.length < data.total
  const more = useCallback(async () => {
    if (!data || loadingMore || !hasMore) return
    const gen = generation.current
    setFailed(false)
    setLoadingMore(true)
    try {
      const d = await api.history(sort, search, PAGE, data.tracks.length)
      if (gen !== generation.current) return
      setData((cur) => {
        if (!cur) return cur
        const seen = new Set(cur.tracks.map((x) => x.key))
        return { ...d, tracks: [...cur.tracks, ...d.tracks.filter((x) => !seen.has(x.key))] }
      })
    } catch {
      if (gen === generation.current) setFailed(true)
    } finally {
      setLoadingMore(false)
    }
  }, [data, loadingMore, hasMore, sort, search])

  // Load the next page when the end of the list comes near.
  useEffect(() => {
    const el = sentinel.current
    if (!el || !hasMore) return
    const io = new IntersectionObserver((entries) => entries.some((e) => e.isIntersecting) && void more(), {
      rootMargin: '400px',
    })
    io.observe(el)
    return () => io.disconnect()
  }, [hasMore, more])

  const add = async (track: GenreTrack, position: AddPosition) => {
    if (!channelId || (position === 'next' && !canNext)) return
    setAdding(`${position}:${track.key}`)
    const res = await run(() => api.add(channelId, track.url, position))
    setAdding(null)
    if (res) toast.push('success', t(position === 'next' ? 'queue.addedNext' : 'queue.added', { count: res.added }))
  }

  const remove = async (track: GenreTrack) => {
    const index = data?.tracks.findIndex((x) => x.key === track.key) ?? 0
    setData((cur) => cur && { ...cur, tracks: cur.tracks.filter((x) => x.key !== track.key), total: Math.max(0, cur.total - 1) })
    const ok = await run(() => api.removeFromHistory(track.key), t('history.removed', { title: track.title }))
    if (ok === null) {
      setData((cur) => {
        if (!cur || cur.tracks.some((x) => x.key === track.key)) return cur
        const tracks = [...cur.tracks]
        tracks.splice(Math.min(index, tracks.length), 0, track)
        return { ...cur, tracks, total: cur.total + 1 }
      })
    }
  }

  let body
  if (historyOn === null) {
    body = (
      <div className="flex justify-center py-6 text-muted">
        <Spinner />
      </div>
    )
  } else if (!historyOn) {
    body = (
      <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="min-w-0 flex-1 text-sm text-muted">{t('history.off')}</p>
        <Button size="xs" icon={<History size={12} />} onClick={openAccount}>
          {t('taste.openPrivacy')}
        </Button>
      </div>
    )
  } else {
    body = (
      <div className="space-y-3">
        <div className="flex flex-wrap items-center gap-2">
          <div className="relative min-w-48 flex-1">
            <Search size={14} className="pointer-events-none absolute top-1/2 left-3 -translate-y-1/2 text-muted" />
            <input
              type="search"
              value={input}
              maxLength={100}
              onChange={(e) => setInput(e.target.value)}
              placeholder={t('history.search')}
              aria-label={t('history.search')}
              className={`${inputCls} pr-9 pl-8`}
            />
            {input && (
              <IconButton
                label={t('history.clearSearch')}
                onClick={() => setInput('')}
                className="absolute top-1/2 right-1 size-7 -translate-y-1/2"
              >
                <X size={14} />
              </IconButton>
            )}
          </div>
          <Segmented
            label={t('history.sort')}
            value={sort}
            onChange={setSort}
            options={[
              { value: 'recent', label: t('history.recent') },
              { value: 'plays', label: t('history.plays') },
            ]}
          />
        </div>
        {failed && !data ? (
          <div className="flex items-center justify-between gap-3 py-2 text-sm text-muted">
            {t('errors.generic')}
            <Button size="xs" onClick={() => setReloadKey((n) => n + 1)}>
              {t('common.retry')}
            </Button>
          </div>
        ) : !data ? (
          <div className="flex justify-center py-6 text-muted">
            <Spinner />
          </div>
        ) : data.tracks.length === 0 ? (
          <p className="py-4 text-center text-sm text-muted">
            {search ? t('history.noMatch', { search }) : t('history.empty')}
          </p>
        ) : (
          <>
            <p className="text-xs text-muted">
              {search
                ? t('history.matches', { count: data.total })
                : t('history.count', { count: data.total, cap: data.cap })}
            </p>
            <ul>
              {data.tracks.map((tr) => (
                <SongRow
                  key={tr.key}
                  track={tr}
                  onRemove={() => void remove(tr)}
                  hint={t('history.removeHint')}
                  question={t('history.removeQuestion')}
                  actions={
                    canAdd && (
                      <>
                        <Tip side="left" text={canNext ? t('queue.addNext') : t('queue.addNextDjOnly')}>
                          <IconButton
                            label={t('queue.addThisNext', { title: tr.title })}
                            title={undefined}
                            tone="next"
                            className="size-7"
                            disabled={adding !== null || !canNext}
                            onClick={() => void add(tr, 'next')}
                          >
                            {adding === `next:${tr.key}` ? <Spinner size={13} /> : <ListStart size={14} />}
                          </IconButton>
                        </Tip>
                        <Tip side="left" text={t('queue.addEnd')}>
                          <IconButton
                            label={t('queue.addThis', { title: tr.title })}
                            title={undefined}
                            tone="end"
                            className="size-7"
                            disabled={adding !== null}
                            onClick={() => void add(tr, 'end')}
                          >
                            {adding === `end:${tr.key}` ? <Spinner size={13} /> : <Plus size={14} />}
                          </IconButton>
                        </Tip>
                      </>
                    )
                  }
                />
              ))}
            </ul>
            {hasMore && (
              <div ref={sentinel} className="flex justify-center pt-1">
                {failed ? (
                  <Button size="xs" onClick={() => void more()}>
                    {t('common.retry')}
                  </Button>
                ) : (
                  <Spinner />
                )}
              </div>
            )}
          </>
        )}
      </div>
    )
  }

  return (
    <div className="space-y-5">
      <Card title={t('history.title')} description={t('history.description')} icon={<History size={18} />} help="info.history">
        {body}
      </Card>
    </div>
  )
}
