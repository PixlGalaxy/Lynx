import { Check, ChevronLeft, ChevronRight, ImagePlus, X } from 'lucide-react'
import { forwardRef, useRef, useState, useSyncExternalStore, type DragEvent, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import {
  applyBackground,
  applyLocalBackground,
  getBackground,
  getLocalBackground,
  getShownBackground,
  onAppearanceChange,
} from '../lib/appearance'
import {
  BG_CARDS,
  BG_INTENSITIES,
  BG_MOTIONS,
  DEFAULT_BACKGROUND,
  PHOTO_STYLE,
  PICKER_STYLES,
  pickedStyle,
  turnLocalOn,
  type Background,
  type LocalBackground,
  type ShownBackground,
  type ShownStyle,
} from '../lib/background'
import { cx } from '../lib/format'
import { choosePhoto, formatBytes, PHOTO_TYPES, PhotoError, removePhoto, type PhotoErrorCode } from '../lib/photo'
import { LynxFlight } from './LynxFlight'
import { PhotoLayer, usePhoto } from './PhotoLayer'
import { isShapeStyle, ShapesLayer } from './ShapesLayer'
import { Button, IconButton, Segmented } from './ui'

/** The synced background (the user's server pref), re-rendering when it changes. */
export function useBackground(): Background {
  return useSyncExternalStore(onAppearanceChange, getBackground)
}

/** This device's Custom override, re-rendering when it changes. */
export function useLocalBackground(): LocalBackground | null {
  return useSyncExternalStore(onAppearanceChange, getLocalBackground)
}

/** What this device shows (the synced background, or Custom while it is on here and the photo is there). */
export function useShownBackground(): ShownBackground {
  return useSyncExternalStore(onAppearanceChange, getShownBackground)
}

/** What is picked on this device: Custom with its own options while its override is on, else the synced one. */
function usePicked(): ShownBackground {
  const synced = useBackground()
  const local = useLocalBackground()
  if (pickedStyle(synced, local) !== PHOTO_STYLE || !local) return synced
  return { style: PHOTO_STYLE, intensity: local.intensity, motion: local.motion, cards: local.cards }
}

/** A matching media query, live. */
export function useMedia(query: string): boolean {
  return useSyncExternalStore(
    (fn) => {
      const m = window.matchMedia(query)
      m.addEventListener('change', fn)
      return () => m.removeEventListener('change', fn)
    },
    () => window.matchMedia(query).matches,
  )
}

/** Apply a change to the synced background at once and save it to the user's prefs (the plain default is saved as null). */
function update(patch: Partial<Background>, save: (bg: Background | null) => void) {
  const next = { ...getBackground(), ...patch }
  applyBackground(next)
  save(JSON.stringify(next) === JSON.stringify(DEFAULT_BACKGROUND) ? null : next)
}

/**
 * Pick a style. Custom only turns this device's override on (nothing is saved on the server); any
 * other style turns it off here (the photo stays stored) and is saved, so it shows on every device.
 */
function pick(style: ShownStyle, save: (bg: Background | null) => void) {
  const local = getLocalBackground()
  if (style === PHOTO_STYLE) {
    applyLocalBackground(turnLocalOn(getBackground(), local))
    return
  }
  if (local?.on) applyLocalBackground({ ...local, on: false })
  update({ style }, save)
}

/** Change an option of what is picked: Custom's stay on this device, the synced style's are saved. */
function setOption(patch: Partial<Omit<Background, 'style'>>, save: (bg: Background | null) => void) {
  const local = getLocalBackground()
  if (local?.on) applyLocalBackground({ ...local, ...patch })
  else update(patch, save)
}

/** A background drawn small (the same CSS layers as the page, see index.css). */
function Swatch({ style, className }: { style: ShownStyle; className?: string }) {
  return (
    <span aria-hidden className={cx('lynx-bg block', className)} data-bg={style}>
      {style === 'lynx' && <LynxFlight mini />}
      {isShapeStyle(style) && <ShapesLayer style={style} mini />}
      {style === 'photo' && <PhotoLayer mini />}
    </span>
  )
}

/** The one row in Account > Appearance: a live swatch, the style's name, and the way into the panel. */
export const BackgroundRow = forwardRef<HTMLButtonElement, { open: boolean; docked: boolean; onToggle: () => void }>(
  function BackgroundRow({ open, docked, onToggle }, ref) {
    const { t } = useTranslation()
    const bg = usePicked()
    return (
      <button
        ref={ref}
        type="button"
        aria-expanded={open}
        aria-haspopup="dialog"
        onClick={onToggle}
        className={cx(
          'flex w-full items-center gap-3 rounded-xl border-2 px-2.5 py-2 text-left transition-colors',
          open ? 'border-accent-500 bg-accent-500/10' : 'border-line hover:border-muted/50',
        )}
      >
        <Swatch style={bg.style} className="size-9 shrink-0 rounded-lg border border-line" />
        <span className="min-w-0 flex-1">
          <span className="block text-xs font-medium text-muted">{t('account.background.title')}</span>
          <span className="block truncate text-sm font-medium">{t(`account.background.styles.${bg.style}`)}</span>
        </span>
        {docked ? <ChevronLeft size={16} className="shrink-0 text-muted" /> : <ChevronRight size={16} className="shrink-0 text-muted" />}
      </button>
    )
  },
)

function Group({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div>
      <div className="mb-2 text-xs font-medium text-muted">{title}</div>
      {children}
    </div>
  )
}

function OptionRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-3">
      <span className="text-sm font-medium">{label}</span>
      {children}
    </div>
  )
}

/**
 * The custom background's image (style `photo`): pick or drop one, see it, change or remove it. It is
 * processed and kept only on this device (lib/photo.ts), never uploaded.
 */
function PhotoBlock({ underneath }: { underneath: string }) {
  const { t } = useTranslation()
  const { status, photo, url } = usePhoto()
  const input = useRef<HTMLInputElement>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<PhotoErrorCode | null>(null)
  const [over, setOver] = useState(false)

  const take = async (file: File | undefined) => {
    if (!file || busy) return
    setBusy(true)
    setError(null)
    try {
      await choosePhoto(file)
    } catch (e) {
      setError(e instanceof PhotoError ? e.code : 'decode')
    } finally {
      setBusy(false)
    }
  }
  const browse = () => input.current?.click()
  const drop = (e: DragEvent) => {
    e.preventDefault()
    setOver(false)
    void take(e.dataTransfer.files[0])
  }
  const dragOver = (e: DragEvent) => {
    if (!Array.from(e.dataTransfer.types).includes('Files')) return
    e.preventDefault()
    e.dataTransfer.dropEffect = 'copy'
    setOver(true)
  }

  return (
    <div
      onDragOver={dragOver}
      onDragLeave={() => setOver(false)}
      onDrop={drop}
      aria-label={t('account.background.photo.title')}
      role="group"
      className={cx(
        'space-y-2.5 rounded-xl border-2 border-dashed p-3 transition-colors',
        over ? 'border-accent-500 bg-accent-500/10' : 'border-line',
      )}
    >
      <input
        ref={input}
        type="file"
        accept={PHOTO_TYPES.join(',')}
        className="hidden"
        onChange={(e) => {
          void take(e.target.files?.[0])
          e.target.value = ''
        }}
      />
      {photo && url ? (
        <div className="flex items-center gap-3">
          <img src={url} alt="" className="h-14 w-20 shrink-0 rounded-lg border border-line object-cover" />
          <div className="min-w-0 flex-1 space-y-1.5">
            <div className="truncate text-xs text-muted">
              <span className="font-medium text-fg">
                {photo.width} × {photo.height}
              </span>
              {' · '}
              {formatBytes(photo.size)}
              {photo.type === 'image/gif' && <> · {t('account.background.photo.animated')}</>}
            </div>
            <div className="flex flex-wrap gap-1.5">
              <Button size="xs" onClick={browse} loading={busy}>
                {t('account.background.photo.change')}
              </Button>
              <Button
                size="xs"
                variant="ghost"
                disabled={busy}
                onClick={() => {
                  setError(null)
                  // Back to the synced background; the next Custom pick starts without a photo.
                  const local = getLocalBackground()
                  if (local?.on) applyLocalBackground({ ...local, on: false })
                  void removePhoto()
                }}
              >
                {t('account.background.photo.remove')}
              </Button>
            </div>
          </div>
        </div>
      ) : (
        <div className="flex flex-col items-center gap-2 py-1 text-center">
          <ImagePlus size={22} strokeWidth={1.75} className="text-muted" />
          <p className="text-xs text-muted">
            {status === 'ready' ? t('account.background.photo.none') : t('account.background.photo.drop')}
          </p>
          <Button size="xs" variant="primary" onClick={browse} loading={busy || status !== 'ready'}>
            {t('account.background.photo.choose')}
          </Button>
        </div>
      )}
      {busy && <p className="text-xs text-muted">{t('account.background.photo.processing')}</p>}
      {error && (
        <p role="alert" className="text-xs text-red-600 dark:text-red-400">
          {t(`account.background.photo.errors.${error}`)}
        </p>
      )}
      <p className="text-xs text-muted">{t('account.background.photo.local')}</p>
      <p className="text-xs text-muted">{underneath}</p>
    </div>
  )
}

/**
 * Background options: style tiles (live previews), intensity, motion and cards. `docked`: its own
 * panel left of the account drawer, with a close button; otherwise a second view inside the drawer,
 * with a back button.
 */
export function BackgroundOptions({
  docked,
  onClose,
  save,
}: {
  docked: boolean
  onClose: () => void
  save: (bg: Background | null) => void
}) {
  const { t } = useTranslation()
  const bg = usePicked()
  const synced = useBackground()
  const reduced = useMedia('(prefers-reduced-motion: reduce)')
  const plain = bg.style === 'none'
  const title = t('account.background.title')
  return (
    <>
      <div className="flex items-center gap-2 border-b border-line px-3 py-3">
        {!docked && (
          <IconButton label={t('account.background.back')} onClick={onClose}>
            <ChevronLeft size={18} />
          </IconButton>
        )}
        <h3 className={cx('flex-1 text-sm font-semibold', docked && 'pl-1')}>{title}</h3>
        {docked && (
          <IconButton label={t('account.background.close')} onClick={onClose}>
            <X size={18} />
          </IconButton>
        )}
      </div>
      <div className="space-y-5 overflow-y-auto overscroll-contain px-4 py-4">
        <Group title={t('account.background.style')}>
          <div className="grid grid-cols-4 gap-2.5 min-[50rem]:grid-cols-3" role="radiogroup" aria-label={t('account.background.style')}>
            {PICKER_STYLES.map((s) => {
              const selected = s === bg.style
              const label = t(`account.background.styles.${s}`)
              return (
                <button
                  key={s}
                  type="button"
                  role="radio"
                  aria-checked={selected}
                  onClick={() => pick(s, save)}
                  className="group flex flex-col items-center gap-1.5 text-xs font-medium"
                >
                  <span
                    className={cx(
                      'relative block w-full rounded-xl border-2 p-0.5 transition-colors',
                      selected ? 'border-accent-500' : 'border-line group-hover:border-muted/50',
                    )}
                  >
                    <Swatch style={s} className="aspect-[4/3] w-full rounded-[9px]" />
                    {selected && (
                      <span className="absolute -top-1.5 -right-1.5 flex size-4 items-center justify-center rounded-full bg-accent-500 text-white shadow">
                        <Check size={10} strokeWidth={3} />
                      </span>
                    )}
                  </span>
                  <span className={selected ? 'text-fg' : 'text-muted group-hover:text-fg'}>{label}</span>
                </button>
              )
            })}
          </div>
        </Group>
        {bg.style === PHOTO_STYLE && (
          <PhotoBlock
            underneath={t('account.background.photo.otherDevices', { style: t(`account.background.styles.${synced.style}`) })}
          />
        )}
        <div className="space-y-3">
          <OptionRow label={t('account.background.intensity')}>
            <Segmented
              label={t('account.background.intensity')}
              value={bg.intensity}
              disabled={plain}
              options={BG_INTENSITIES.map((v) => ({ value: v, label: t(`account.background.intensities.${v}`) }))}
              onChange={(intensity) => setOption({ intensity }, save)}
            />
          </OptionRow>
          <OptionRow label={t('account.background.motion')}>
            <Segmented
              label={t('account.background.motion')}
              value={bg.motion}
              disabled={plain}
              options={BG_MOTIONS.map((v) => ({ value: v, label: t(`account.background.motions.${v}`) }))}
              onChange={(motion) => setOption({ motion }, save)}
            />
          </OptionRow>
          <OptionRow label={t('account.background.cards')}>
            <Segmented
              label={t('account.background.cards')}
              value={bg.cards}
              disabled={plain}
              options={BG_CARDS.map((v) => ({ value: v, label: t(`account.background.cardsOptions.${v}`) }))}
              onChange={(cards) => setOption({ cards }, save)}
            />
          </OptionRow>
          <p className="text-xs leading-relaxed text-muted">
            {plain ? t('account.background.plainHint') : t('account.background.cardsHint')}
            {!plain && reduced && <> {t('account.background.reducedMotion')}</>}
          </p>
        </div>
      </div>
    </>
  )
}
