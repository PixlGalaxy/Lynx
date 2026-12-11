import { Check, Copy, KeyRound, Plus, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { useTranslation } from 'react-i18next'
import { Banner, Button, Card, inputCls, Spinner } from '../components/ui'
import { adminApi } from '../lib/api'
import { useErrorText } from '../lib/errors'
import { formatDateTime } from '../lib/time'
import type { ApiToken } from '../lib/types'

/**
 * Copy `text`. The Clipboard API only exists on HTTPS (or localhost); the admin panel is usually
 * opened over plain HTTP on the LAN, so fall back to selecting a hidden text box and `copy`.
 */
async function copyText(text: string): Promise<boolean> {
  if (window.isSecureContext && navigator.clipboard) {
    try {
      await navigator.clipboard.writeText(text)
      return true
    } catch {
      // fall through to the old way
    }
  }
  const box = document.createElement('textarea')
  box.value = text
  box.setAttribute('readonly', '')
  box.style.position = 'fixed'
  box.style.opacity = '0'
  document.body.appendChild(box)
  box.select()
  let ok = false
  try {
    ok = document.execCommand('copy')
  } catch {
    ok = false
  }
  box.remove()
  return ok
}

/** The token just made: shown this once, with a ready-to-use example. */
function NewToken({ token, onDone }: { token: string; onDone: () => void }) {
  const { t } = useTranslation()
  const [copied, setCopied] = useState(false)
  const example = `curl -H "Authorization: Bearer ${token}" ${location.origin}/api/logs/files?kind=system`
  const copy = async (text: string) => {
    if (await copyText(text)) {
      setCopied(true)
      setTimeout(() => setCopied(false), 1500)
    }
  }
  return (
    <div className="space-y-2 rounded-xl border border-emerald-500/30 bg-emerald-500/5 p-3">
      <p className="text-sm font-medium">{t('tokens.created')}</p>
      <div className="flex items-center gap-2">
        <code className="min-w-0 flex-1 truncate rounded-lg border border-line bg-surface px-2 py-1.5 font-mono text-xs select-all">{token}</code>
        <Button icon={copied ? <Check size={14} /> : <Copy size={14} />} onClick={() => void copy(token)}>
          {copied ? t('tokens.copied') : t('tokens.copy')}
        </Button>
      </div>
      <p className="text-xs text-muted">{t('tokens.example')}</p>
      <code className="block overflow-x-auto rounded-lg border border-line bg-surface px-2 py-1.5 font-mono text-xs whitespace-nowrap select-all">
        {example}
      </code>
      <div className="flex justify-end">
        <Button variant="ghost" onClick={onDone}>
          {t('tokens.done')}
        </Button>
      </div>
    </div>
  )
}

function TokenRow({ token, onRevoke }: { token: ApiToken; onRevoke: () => Promise<void> }) {
  const { t, i18n } = useTranslation()
  const [asking, setAsking] = useState(false)
  const [busy, setBusy] = useState(false)
  return (
    <li className="flex flex-wrap items-center gap-3 border-t border-line py-2.5 first:border-t-0">
      <KeyRound size={16} className="shrink-0 text-muted" />
      <div className="min-w-0 flex-1">
        <div className="truncate text-sm font-medium">{token.name}</div>
        <div className="text-xs text-muted">
          {t('tokens.createdAt', { when: formatDateTime(token.createdAt * 1000, i18n.language) })} ·{' '}
          {token.lastUsedAt
            ? t('tokens.lastUsed', { when: formatDateTime(token.lastUsedAt * 1000, i18n.language) })
            : t('tokens.neverUsed')}
        </div>
      </div>
      {asking ? (
        <div className="flex items-center gap-2">
          <span className="text-xs">{t('tokens.revokeQuestion')}</span>
          <Button
            variant="danger"
            loading={busy}
            onClick={async () => {
              setBusy(true)
              await onRevoke()
              setBusy(false)
              setAsking(false)
            }}
          >
            {t('tokens.revoke')}
          </Button>
          <Button variant="ghost" onClick={() => setAsking(false)}>
            {t('tokens.cancel')}
          </Button>
        </div>
      ) : (
        <Button variant="ghost" icon={<Trash2 size={14} />} onClick={() => setAsking(true)}>
          {t('tokens.revoke')}
        </Button>
      )}
    </li>
  )
}

/** Read-only API tokens: anyone holding one can read everything here, and change nothing. */
export function TokensPage() {
  const { t } = useTranslation()
  const errorText = useErrorText()
  const [tokens, setTokens] = useState<ApiToken[] | null>(null)
  const [max, setMax] = useState(20)
  const [name, setName] = useState('')
  const [made, setMade] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const load = useCallback(async () => {
    try {
      const r = await adminApi.tokens()
      setTokens(r.tokens)
      setMax(r.max)
    } catch (e) {
      setError(errorText(e))
    }
  }, [errorText])

  useEffect(() => {
    void load()
  }, [load])

  const create = async (e: FormEvent) => {
    e.preventDefault()
    setBusy(true)
    setError(null)
    try {
      const r = await adminApi.createToken(name.trim())
      setMade(r.token)
      setName('')
      await load()
    } catch (err) {
      setError(errorText(err))
    } finally {
      setBusy(false)
    }
  }

  const revoke = async (id: number) => {
    try {
      await adminApi.revokeToken(id)
      await load()
    } catch (err) {
      setError(errorText(err))
    }
  }

  const full = (tokens?.length ?? 0) >= max
  return (
    <div className="space-y-4">
      <p className="text-sm text-muted">{t('tokens.intro')}</p>
      {error && <Banner tone="error">{error}</Banner>}
      <Card title={t('tokens.newTitle')}>
        {made ? (
          <NewToken token={made} onDone={() => setMade(null)} />
        ) : (
          <form onSubmit={(e) => void create(e)} className="flex flex-wrap items-center gap-2">
            <input
              className={`${inputCls} min-w-48 flex-1`}
              placeholder={t('tokens.namePlaceholder')}
              aria-label={t('tokens.name')}
              value={name}
              maxLength={50}
              onChange={(e) => setName(e.target.value)}
              required
            />
            <Button type="submit" variant="primary" icon={<Plus size={14} />} loading={busy} disabled={!name.trim() || full}>
              {t('tokens.create')}
            </Button>
          </form>
        )}
        {full && !made && <p className="mt-2 text-xs text-muted">{t('tokens.full', { max })}</p>}
      </Card>
      <Card title={t('tokens.listTitle', { count: tokens?.length ?? 0, max })}>
        {!tokens ? (
          <Spinner />
        ) : tokens.length === 0 ? (
          <p className="text-sm text-muted">{t('tokens.empty')}</p>
        ) : (
          <ul>
            {tokens.map((tk) => (
              <TokenRow key={tk.id} token={tk} onRevoke={() => revoke(tk.id)} />
            ))}
          </ul>
        )}
      </Card>
    </div>
  )
}
