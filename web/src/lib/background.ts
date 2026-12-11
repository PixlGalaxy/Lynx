// Panel background (Account > Appearance > Background): pure rules, no DOM (unit tested in
// background.test.ts). The lists match the API's (src/api/me.rs) and public/theme.js; the styles
// themselves are CSS in index.css, keyed on data attributes of <html>.

export const BG_STYLES = [
  'none',
  'stripes',
  'aurora',
  'waves',
  'grid',
  'stars',
  'flow',
  'lynx',
  'cubes', 'rising', 'bubbles', 'slide',
] as const
export const BG_INTENSITIES = ['subtle', 'normal', 'bold'] as const
export const BG_MOTIONS = ['animated', 'still'] as const
export const BG_CARDS = ['solid', 'glass'] as const

export type BgStyle = (typeof BG_STYLES)[number]
export type BgIntensity = (typeof BG_INTENSITIES)[number]
export type BgMotion = (typeof BG_MOTIONS)[number]
export type BgCards = (typeof BG_CARDS)[number]

export type Background = { style: BgStyle; intensity: BgIntensity; motion: BgMotion; cards: BgCards }

/** Plain, as before backgrounds existed. The other values are what a newly picked style starts with. */
export const DEFAULT_BACKGROUND: Background = { style: 'none', intensity: 'normal', motion: 'animated', cards: 'solid' }

const KEYS = ['style', 'intensity', 'motion', 'cards'] as const

const oneOf = <T extends string>(list: readonly T[], v: unknown): v is T => typeof v === 'string' && list.includes(v as T)

/**
 * A background from the API or the local cache (an object, or its JSON text). Anything that is not
 * exactly the four known fields with known values is null.
 */
export function parseBackground(raw: unknown): Background | null {
  let v = raw
  if (typeof v === 'string') {
    try {
      v = JSON.parse(v)
    } catch {
      return null
    }
  }
  if (!v || typeof v !== 'object' || Array.isArray(v)) return null
  const o = v as Record<string, unknown>
  if (Object.keys(o).length !== KEYS.length || !KEYS.every((k) => k in o)) return null
  if (
    !oneOf(BG_STYLES, o.style) ||
    !oneOf(BG_INTENSITIES, o.intensity) ||
    !oneOf(BG_MOTIONS, o.motion) ||
    !oneOf(BG_CARDS, o.cards)
  ) {
    return null
  }
  return { style: o.style, intensity: o.intensity, motion: o.motion, cards: o.cards }
}

/** Whether the panel looks exactly like the default (no layer, solid cards). */
export function isPlain(bg: Background | null): boolean {
  return !bg || bg.style === 'none'
}

/**
 * Attributes for <html>: none at all for the plain default, so nothing changes for anyone who did
 * not pick a background (`null` = remove the attribute).
 */
export function backgroundAttrs(bg: Background | null): Record<string, string | null> {
  if (isPlain(bg)) return { 'data-bg': null, 'data-bg-intensity': null, 'data-bg-motion': null, 'data-cards': null }
  return {
    'data-bg': bg!.style,
    'data-bg-intensity': bg!.intensity,
    'data-bg-motion': bg!.motion,
    'data-cards': bg!.cards,
  }
}
