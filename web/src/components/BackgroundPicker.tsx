import { Check, ChevronLeft, ChevronRight, X } from 'lucide-react'
import { forwardRef, useSyncExternalStore, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { applyBackground, getBackground, onAppearanceChange } from '../lib/appearance'
import {
  BG_CARDS,
  BG_INTENSITIES,
  BG_MOTIONS,
  BG_STYLES,
  DEFAULT_BACKGROUND,
  type Background,
  type BgStyle,
} from '../lib/background'
import { cx } from '../lib/format'
import { LynxFlight } from './LynxFlight'
import { isShapeStyle, ShapesLayer } from './ShapesLayer'
import { IconButton, Segmented } from './ui'

/** Current background choice, re-rendering when it changes. */
export function useBackground(): Background {
  return useSyncExternalStore(onAppearanceChange, getBackground)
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

/** Apply a change at once and save it to the user's prefs (the plain default is saved as null). */
function update(patch: Partial<Background>, save: (bg: Background | null) => void) {
  const next = { ...getBackground(), ...patch }
  applyBackground(next)
  save(JSON.stringify(next) === JSON.stringify(DEFAULT_BACKGROUND) ? null : next)
}

/** A background drawn small (the same CSS layers as the page, see index.css). */
function Swatch({ style, className }: { style: BgStyle; className?: string }) {
  return (
    <span aria-hidden className={cx('lynx-bg block', className)} data-bg={style}>
      {style === 'lynx' && <LynxFlight mini />}
      {isShapeStyle(style) && <ShapesLayer style={style} mini />}
    </span>
  )
}

/** The one row in Account > Appearance: a live swatch, the style's name, and the way into the panel. */
export const BackgroundRow = forwardRef<HTMLButtonElement, { open: boolean; docked: boolean; onToggle: () => void }>(
  function BackgroundRow({ open, docked, onToggle }, ref) {
    const { t } = useTranslation()
    const bg = useBackground()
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
  const bg = useBackground()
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
            {BG_STYLES.map((s) => {
              const selected = s === bg.style
              const label = t(`account.background.styles.${s}`)
              return (
                <button
                  key={s}
                  type="button"
                  role="radio"
                  aria-checked={selected}
                  onClick={() => update({ style: s }, save)}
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
        <div className="space-y-3">
          <OptionRow label={t('account.background.intensity')}>
            <Segmented
              label={t('account.background.intensity')}
              value={bg.intensity}
              disabled={plain}
              options={BG_INTENSITIES.map((v) => ({ value: v, label: t(`account.background.intensities.${v}`) }))}
              onChange={(intensity) => update({ intensity }, save)}
            />
          </OptionRow>
          <OptionRow label={t('account.background.motion')}>
            <Segmented
              label={t('account.background.motion')}
              value={bg.motion}
              disabled={plain}
              options={BG_MOTIONS.map((v) => ({ value: v, label: t(`account.background.motions.${v}`) }))}
              onChange={(motion) => update({ motion }, save)}
            />
          </OptionRow>
          <OptionRow label={t('account.background.cards')}>
            <Segmented
              label={t('account.background.cards')}
              value={bg.cards}
              disabled={plain}
              options={BG_CARDS.map((v) => ({ value: v, label: t(`account.background.cardsOptions.${v}`) }))}
              onChange={(cards) => update({ cards }, save)}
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
