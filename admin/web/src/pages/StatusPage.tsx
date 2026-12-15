import { KeyRound, RefreshCw, Trash2, CloudUpload } from 'lucide-react'
import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { useTranslation } from 'react-i18next'
import { Banner, Button, Card, Field, inputCls, Pill, Spinner, Toggle } from '../components/ui'
import { AdminError, adminApi } from '../lib/api'
import { useErrorText } from '../lib/errors'
import { componentState, needsSync, tokenHint } from '../lib/statusPage'
import { formatDateTime } from '../lib/time'
import type { StatusPageInfo, StatusPageState } from '../lib/types'

/** Error text, with Better Stack's own message when it refused something. */
function useStatusPageError() {
  const { t } = useTranslation()
  const errorText = useErrorText()
  return useCallback(
    (e: unknown) =>
      e instanceof AdminError && e.code === 'betterstack' ? t('statusPage.apiSaid', { message: e.message }) : errorText(e),
    [t, errorText],
  )
}

function TokenCard({ state, onChange }: { state: StatusPageState; onChange: (s: StatusPageState) => void }) {
  const { t } = useTranslation()
  const errorText = useStatusPageError()
  const [editing, setEditing] = useState(false)
  const [value, setValue] = useState('')
  const [busy, setBusy] = useState(false)
  const [asking, setAsking] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const { token } = state
  const showForm = !token.set || token.reenter || editing

  const save = async (e: FormEvent) => {
    e.preventDefault()
    setBusy(true)
    setError(null)
    try {
      onChange(await adminApi.setStatusPageToken(value.trim()))
      setValue('')
      setEditing(false)
    } catch (err) {
      setError(errorText(err))
    } finally {
      setBusy(false)
    }
  }

  const remove = async () => {
    setBusy(true)
    setError(null)
    try {
      onChange(await adminApi.removeStatusPageToken())
      setAsking(false)
    } catch (err) {
      setError(errorText(err))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Card title={t('statusPage.tokenTitle')}>
      <div className="space-y-3">
        {token.reenter && <Banner tone="warning">{t('statusPage.tokenReenter')}</Banner>}
        {token.set && !token.reenter && !editing && (
          <div className="flex flex-wrap items-center gap-3">
            <KeyRound size={16} className="shrink-0 text-muted" />
            <span className="min-w-0 flex-1 text-sm">
              {t('statusPage.tokenSet')} <span className="font-mono">{tokenHint(token.hint)}</span>
            </span>
            {asking ? (
              <div className="flex items-center gap-2">
                <span className="text-xs">{t('statusPage.tokenRemoveQuestion')}</span>
                <Button variant="danger" loading={busy} onClick={() => void remove()}>
                  {t('statusPage.tokenRemove')}
                </Button>
                <Button variant="ghost" onClick={() => setAsking(false)}>
                  {t('statusPage.cancel')}
                </Button>
              </div>
            ) : (
              <>
                <Button onClick={() => setEditing(true)}>{t('statusPage.tokenReplace')}</Button>
                <Button variant="ghost" icon={<Trash2 size={14} />} onClick={() => setAsking(true)}>
                  {t('statusPage.tokenRemove')}
                </Button>
              </>
            )}
          </div>
        )}
        {showForm && (
          <form onSubmit={(e) => void save(e)} className="space-y-2">
            <Field label={t('statusPage.tokenLabel')} hint={t('statusPage.tokenHint')}>
              <input
                type="password"
                autoComplete="off"
                spellCheck={false}
                className={`${inputCls} font-mono`}
                value={value}
                maxLength={256}
                onChange={(e) => setValue(e.target.value)}
                required
              />
            </Field>
            <div className="flex gap-2">
              <Button type="submit" variant="primary" loading={busy} disabled={value.trim().length < 8}>
                {t('statusPage.tokenSave')}
              </Button>
              {editing && (
                <Button variant="ghost" onClick={() => setEditing(false)}>
                  {t('statusPage.cancel')}
                </Button>
              )}
            </div>
          </form>
        )}
        {error && <Banner tone="error">{error}</Banner>}
      </div>
    </Card>
  )
}

function SetupCard({
  state,
  pages,
  onChange,
}: {
  state: StatusPageState
  pages: StatusPageInfo[] | null
  onChange: (s: StatusPageState) => void
}) {
  const { t, i18n } = useTranslation()
  const errorText = useStatusPageError()
  const [busy, setBusy] = useState<string | null>(null)
  const [asking, setAsking] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const ready = state.token.set && !state.token.reenter
  const running = state.job.running

  const act = async (key: string, fn: () => Promise<StatusPageState>) => {
    setBusy(key)
    setError(null)
    try {
      onChange(await fn())
    } catch (err) {
      setError(errorText(err))
    } finally {
      setBusy(null)
    }
  }

  const pick = (id: string) => {
    const p = pages?.find((x) => x.id === id)
    if (p) void act('page', () => adminApi.setStatusPageSettings({ pageId: p.id, pageName: p.name }))
  }

  const options = pages ?? (state.page ? [{ id: state.page.id, name: state.page.name ?? state.page.id, url: null }] : [])
  return (
    <Card title={t('statusPage.setupTitle')}>
      <div className="space-y-4">
        {!ready && <p className="text-sm text-muted">{t('statusPage.needToken')}</p>}
        <Field label={t('statusPage.pageLabel')} hint={pages === null && ready ? t('statusPage.pagesLoading') : undefined}>
          <select
            className={inputCls}
            value={state.page?.id ?? ''}
            disabled={!ready || running || busy !== null}
            onChange={(e) => pick(e.target.value)}
          >
            <option value="" disabled>
              {t('statusPage.pagePlaceholder')}
            </option>
            {options.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name}
              </option>
            ))}
          </select>
        </Field>
        <Toggle
          checked={state.emailAlerts}
          disabled={!ready || running || busy !== null}
          onChange={(v) => void act('email', () => adminApi.setStatusPageSettings({ emailAlerts: v }))}
          label={t('statusPage.emailLabel')}
          hint={t('statusPage.emailHint')}
        />
        {state.setUp && needsSync(state) && !running && <Banner tone="warning">{t('statusPage.syncNeeded')}</Banner>}
        <div className="flex flex-wrap items-center gap-2">
          <Button
            variant="primary"
            icon={state.setUp ? <RefreshCw size={14} /> : <CloudUpload size={14} />}
            loading={busy === 'sync' || (running && state.job.kind === 'sync')}
            disabled={!ready || !state.page || running}
            onClick={() => void act('sync', adminApi.syncStatusPage)}
          >
            {state.setUp ? t('statusPage.sync') : t('statusPage.setUp')}
          </Button>
          {state.setUp &&
            (asking ? (
              <>
                <span className="text-xs">{t('statusPage.removeQuestion')}</span>
                <Button
                  variant="danger"
                  loading={busy === 'remove' || (running && state.job.kind === 'remove')}
                  disabled={running}
                  onClick={() => {
                    setAsking(false)
                    void act('remove', adminApi.removeFromStatusPage)
                  }}
                >
                  {t('statusPage.remove')}
                </Button>
                <Button variant="ghost" onClick={() => setAsking(false)}>
                  {t('statusPage.cancel')}
                </Button>
              </>
            ) : (
              <Button variant="ghost" icon={<Trash2 size={14} />} disabled={!ready || running} onClick={() => setAsking(true)}>
                {t('statusPage.remove')}
              </Button>
            ))}
          {state.syncedAt && (
            <span className="ml-auto text-xs text-muted">
              {t('statusPage.syncedAt', { when: formatDateTime(state.syncedAt, i18n.language) })}
            </span>
          )}
        </div>
        {running && (
          <Banner tone="warning">{state.job.kind === 'remove' ? t('statusPage.removing') : t('statusPage.syncing')}</Banner>
        )}
        {!running && state.job.ok === true && (
          <Banner tone="success">
            {state.job.kind === 'remove' ? t('statusPage.removeDone') : t('statusPage.syncDone')}
            {state.job.message && <span className="mt-0.5 block text-xs opacity-80">{state.job.message}</span>}
          </Banner>
        )}
        {!running && state.job.ok === false && (
          <Banner tone="error">{t('statusPage.jobFailed', { message: state.job.message ?? '' })}</Banner>
        )}
        {error && <Banner tone="error">{error}</Banner>}
      </div>
    </Card>
  )
}

function LiveCard({ state }: { state: StatusPageState }) {
  const { t, i18n } = useTranslation()
  return (
    <Card
      title={t('statusPage.liveTitle')}
      actions={
        state.remoteAt ? (
          <span className="text-xs text-muted">{t('statusPage.remoteAt', { when: formatDateTime(state.remoteAt, i18n.language) })}</span>
        ) : undefined
      }
    >
      <p className="mb-3 text-xs text-muted">{t('statusPage.liveHint')}</p>
      <div className="overflow-x-auto">
        <table className="w-full text-sm">
          <thead>
            <tr className="text-left text-xs text-muted">
              <th className="py-1.5 pr-3 font-medium">{t('statusPage.colComponent')}</th>
              <th className="py-1.5 pr-3 font-medium">{t('statusPage.colState')}</th>
              <th className="py-1.5 pr-3 font-medium">{t('statusPage.colReport')}</th>
              <th className="py-1.5 font-medium">{t('statusPage.colLynx')}</th>
            </tr>
          </thead>
          <tbody>
            {state.components.map((c) => {
              const s = componentState(c)
              return (
                <tr key={c.key} className="border-t border-line align-top">
                  <td className="py-2 pr-3">
                    <div className="font-medium">{c.name}</div>
                    <div className="max-w-72 truncate font-mono text-xs text-muted" title={c.url}>
                      {c.url}
                    </div>
                    {c.stale && <div className="text-xs text-muted">{t('statusPage.stale')}</div>}
                    {!c.stale && c.pending && <div className="text-xs text-muted">{t('statusPage.pending')}</div>}
                  </td>
                  <td className="py-2 pr-3">
                    <Pill tone={s.tone === 'ok' ? 'ok' : s.tone === 'degraded' ? 'degraded' : s.tone === 'down' ? 'down' : 'neutral'}>
                      {t(`statusPage.state.${s.label}`)}
                    </Pill>
                  </td>
                  <td className="py-2 pr-3 text-xs">{c.reportOpen ? t('statusPage.reportOpen') : t('statusPage.reportNone')}</td>
                  <td className="py-2 text-xs">
                    {c.reasons.length === 0 ? (
                      <span className="text-muted">{t('statusPage.healthy')}</span>
                    ) : (
                      <ul className="space-y-0.5">
                        {c.reasons.map((r) => (
                          <li key={r}>{t(`statusPage.reason.${r}`)}</li>
                        ))}
                      </ul>
                    )}
                  </td>
                </tr>
              )
            })}
          </tbody>
        </table>
      </div>
    </Card>
  )
}

/** Better Stack status page: token, page, set up / sync / remove, and the live state. */
export function StatusPagePage() {
  const { t } = useTranslation()
  const errorText = useStatusPageError()
  const [state, setState] = useState<StatusPageState | null>(null)
  const [pages, setPages] = useState<StatusPageInfo[] | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [pagesError, setPagesError] = useState<string | null>(null)

  const load = useCallback(async () => {
    try {
      setState(await adminApi.statusPage())
      setError(null)
    } catch (e) {
      setError(errorText(e))
    }
  }, [errorText])

  const ready = state?.token.set === true && !state.token.reenter
  const loadPages = useCallback(async () => {
    try {
      setPages((await adminApi.statusPages()).pages)
      setPagesError(null)
    } catch (e) {
      setPagesError(errorText(e))
    }
  }, [errorText])

  useEffect(() => {
    void load()
  }, [load])

  useEffect(() => {
    if (ready) void loadPages()
    else setPages(null)
  }, [ready, loadPages])

  // Refresh: every 2 s while a run is going, else every 30 s.
  const running = state?.job.running === true
  useEffect(() => {
    const id = setInterval(() => void load(), running ? 2_000 : 30_000)
    return () => clearInterval(id)
  }, [running, load])

  const onChange = (s: StatusPageState) => {
    if (s.pages) setPages(s.pages)
    setState(s)
  }

  if (!state) return error ? <Banner tone="error">{error}</Banner> : <Spinner />
  return (
    <div className="space-y-4">
      <p className="text-sm text-muted">{t('statusPage.intro')}</p>
      {error && <Banner tone="error">{error}</Banner>}
      <TokenCard state={state} onChange={onChange} />
      {pagesError && <Banner tone="error">{pagesError}</Banner>}
      <SetupCard state={state} pages={pages} onChange={onChange} />
      <LiveCard state={state} />
    </div>
  )
}
