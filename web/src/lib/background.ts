// Panel background (Account > Appearance > Background): pure rules, no DOM (unit tested in
// background.test.ts). The lists match the API's (src/api/me.rs) and public/theme.js; the styles
// themselves are CSS in index.css, keyed on data attributes of <html>.
//
// Two layers: the synced background (the user's server pref, the same on every device) and, on top,
// the device-local "Custom" override (`photo`: the user's own image, kept only on this device with
// its own options; lib/photo.ts). The override is never sent to the server.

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

/** The device-local Custom style: not a synced style, never saved on the server. */
export const PHOTO_STYLE = 'photo'
/** Every style the picker offers: the synced ones, then Custom. */
export const PICKER_STYLES = [...BG_STYLES, PHOTO_STYLE] as const
/** A style as shown or picked on this device (a synced one or Custom). */
export type ShownStyle = BgStyle | typeof PHOTO_STYLE
export type ShownBackground = Omit<Background, 'style'> & { style: ShownStyle }

/**
 * This device's Custom override: `on` while Custom is picked here, with Custom's own options (kept
 * when it is turned off, so picking Custom again brings everything back).
 */
export type LocalBackground = { on: boolean; intensity: BgIntensity; motion: BgMotion; cards: BgCards }

/** A local override from storage (an object or its JSON text): exactly its four fields, else null. */
export function parseLocalBackground(raw: unknown): LocalBackground | null {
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
  const keys = ['on', 'intensity', 'motion', 'cards']
  if (Object.keys(o).length !== keys.length || !keys.every((k) => k in o)) return null
  if (typeof o.on !== 'boolean' || !oneOf(BG_INTENSITIES, o.intensity) || !oneOf(BG_MOTIONS, o.motion) || !oneOf(BG_CARDS, o.cards)) {
    return null
  }
  return { on: o.on, intensity: o.intensity, motion: o.motion, cards: o.cards }
}

/** Whether this device's photo is there: known yes / no, or not read yet. */
export type PhotoPresence = 'yes' | 'no' | 'unknown'

/**
 * What this device shows: Custom while its override is on and the photo is (or may be) here; the
 * synced background otherwise, also when the photo turned out to be gone.
 */
export function resolveBackground(synced: Background, local: LocalBackground | null, photo: PhotoPresence): ShownBackground {
  if (local?.on && photo !== 'no') return { style: PHOTO_STYLE, intensity: local.intensity, motion: local.motion, cards: local.cards }
  return synced
}

/** The style picked on this device (the picker's selected tile): Custom while the override is on. */
export function pickedStyle(synced: Background, local: LocalBackground | null): ShownStyle {
  return local?.on ? PHOTO_STYLE : synced.style
}

/**
 * The override after picking Custom: its own options when it had some, else the synced ones (the
 * defaults when the synced background is plain).
 */
export function turnLocalOn(synced: Background, local: LocalBackground | null): LocalBackground {
  if (local) return { ...local, on: true }
  const from = synced.style === 'none' ? DEFAULT_BACKGROUND : synced
  return { on: true, intensity: from.intensity, motion: from.motion, cards: from.cards }
}

/** Whether the panel looks exactly like the default (no layer, solid cards). */
export function isPlain(bg: ShownBackground | null): boolean {
  return !bg || bg.style === 'none'
}

/**
 * Attributes for <html>: none at all for the plain default, so nothing changes for anyone who did
 * not pick a background (`null` = remove the attribute).
 */
export function backgroundAttrs(bg: ShownBackground | null): Record<string, string | null> {
  if (isPlain(bg)) return { 'data-bg': null, 'data-bg-intensity': null, 'data-bg-motion': null, 'data-cards': null }
  return {
    'data-bg': bg!.style,
    'data-bg-intensity': bg!.intensity,
    'data-bg-motion': bg!.motion,
    'data-cards': bg!.cards,
  }
}
