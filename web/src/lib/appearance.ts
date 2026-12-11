// Panel appearance: theme mode (light / dark / system), accent palette and background. The server
// keeps them in the user's prefs (`/api/me/prefs`) so they follow the user across devices;
// localStorage is only a first-paint cache read by public/theme.js before React loads.
//
// The background has a device-local layer on top: the Custom override (the user's own photo, lib/
// photo.ts), kept per Discord user in localStorage and never sent to the server. What is painted is
// the synced background with the override resolved on it (background.ts `resolveBackground`).

import {
  backgroundAttrs,
  DEFAULT_BACKGROUND,
  isPlain,
  parseBackground,
  parseLocalBackground,
  resolveBackground,
  type Background,
  type LocalBackground,
  type PhotoPresence,
  type ShownBackground,
} from './background'
import { getPhotoState, loadPhoto, setPhotoOwner, watchPhoto } from './photo'

export const THEMES = ['light', 'dark', 'system'] as const
export type ThemeMode = (typeof THEMES)[number]

/**
 * Accent palettes, the same set as WebinCloud's skins (one per Tailwind color family). Ids match the
 * `[data-accent]` blocks in index.css and the API's list (src/api/me.rs). `dots` = 300/500/700.
 */
export const ACCENTS = [
  { id: 'sky', dots: ['#7dd3fc', '#0ea5e9', '#0369a1'] },
  { id: 'indigo', dots: ['#a5b4fc', '#6366f1', '#4338ca'] },
  { id: 'ocean', dots: ['#67e8f9', '#06b6d4', '#0e7490'] },
  { id: 'sunset', dots: ['#fdba74', '#f97316', '#c2410c'] },
  { id: 'forest', dots: ['#6ee7b7', '#10b981', '#047857'] },
  { id: 'grape', dots: ['#c4b5fd', '#8b5cf6', '#6d28d9'] },
  { id: 'crimson', dots: ['#fda4af', '#f43f5e', '#be123c'] },
  { id: 'solar', dots: ['#fcd34d', '#f59e0b', '#b45309'] },
  { id: 'mint', dots: ['#5eead4', '#14b8a6', '#0f766e'] },
  { id: 'blossom', dots: ['#f0abfc', '#d946ef', '#a21caf'] },
  { id: 'ares', dots: ['#fca5a5', '#ef4444', '#b91c1c'] },
  { id: 'poseidon', dots: ['#93c5fd', '#3b82f6', '#1d4ed8'] },
  { id: 'zeus', dots: ['#fde047', '#eab308', '#a16207'] },
  { id: 'jade', dots: ['#86efac', '#22c55e', '#15803d'] },
  { id: 'verdigris', dots: ['#bef264', '#84cc16', '#4d7c0f'] },
  { id: 'nebula', dots: ['#d8b4fe', '#a855f7', '#7e22ce'] },
  { id: 'sakura', dots: ['#f9a8d4', '#ec4899', '#be185d'] },
  { id: 'slate', dots: ['#cbd5e1', '#64748b', '#334155'] },
  { id: 'mono', dots: ['#d1d5db', '#6b7280', '#374151'] },
  { id: 'graphite', dots: ['#d4d4d8', '#71717a', '#3f3f46'] },
  { id: 'ash', dots: ['#d4d4d4', '#737373', '#404040'] },
  { id: 'terracotta', dots: ['#d6d3d1', '#78716c', '#44403c'] },
  { id: 'olive', dots: ['#c2df90', '#8cbe37', '#608226'] },
  { id: 'maroon', dots: ['#d8979d', '#b1434c', '#7a2e35'] },
] as const
export type AccentId = (typeof ACCENTS)[number]['id']
export const DEFAULT_ACCENT: AccentId = 'sky'
/** Discord is dark for almost everyone: dark until the user picks something else. */
export const DEFAULT_THEME: ThemeMode = 'dark'

export const isThemeMode = (v: unknown): v is ThemeMode => THEMES.includes(v as ThemeMode)
export const isAccentId = (v: unknown): v is AccentId => ACCENTS.some((a) => a.id === v)

const THEME_KEY = 'lynx:theme'
const ACCENT_KEY = 'lynx:accent'
const BG_KEY = 'lynx:bg'
/** This device's Custom override of a user (`lynx:bg-local:<user id>`), and whose theme.js reads. */
const LOCAL_KEY = 'lynx:bg-local:'
const LOCAL_USER_KEY = 'lynx:bg-local-user'

function store(key: string, value: string) {
  try {
    localStorage.setItem(key, value)
  } catch {
    // storage blocked inside some iframes
  }
}
function forget(key: string) {
  try {
    localStorage.removeItem(key)
  } catch {
    // storage blocked inside some iframes
  }
}
function load(key: string): string | null {
  try {
    return localStorage.getItem(key)
  } catch {
    return null
  }
}

const listeners = new Set<() => void>()
/** Re-render hook support: called after the theme or the accent changed. */
export function onAppearanceChange(fn: () => void): () => void {
  listeners.add(fn)
  return () => listeners.delete(fn)
}
const notify = () => listeners.forEach((fn) => fn())

const media = typeof window !== 'undefined' ? window.matchMedia?.('(prefers-color-scheme: dark)') : undefined
let mode: ThemeMode = isThemeMode(load(THEME_KEY)) ? (load(THEME_KEY) as ThemeMode) : DEFAULT_THEME
let accent: AccentId = isAccentId(load(ACCENT_KEY)) ? (load(ACCENT_KEY) as AccentId) : DEFAULT_ACCENT
let background: Background = parseBackground(load(BG_KEY)) ?? DEFAULT_BACKGROUND
let localUser: string | null = null
// Until the user is known, the override of whoever signed in last here (as public/theme.js paints it).
let local: LocalBackground | null = parseLocalBackground(load(LOCAL_KEY + (load(LOCAL_USER_KEY) ?? '')))
let shown: ShownBackground = background

function paintTheme() {
  const dark = mode === 'system' ? (media?.matches ?? true) : mode === 'dark'
  document.documentElement.classList.toggle('dark', dark)
}
media?.addEventListener?.('change', () => {
  if (mode === 'system') {
    paintTheme()
    notify()
  }
})

export function getTheme(): ThemeMode {
  return mode
}
export function getAccent(): AccentId {
  return accent
}
/** The synced background (the server pref); `style: 'none'` is the plain default. */
export function getBackground(): Background {
  return background
}
/** This device's Custom override for the signed-in user, null when never picked here. */
export function getLocalBackground(): LocalBackground | null {
  return local
}
/** What this device shows: the synced background, or Custom while its override is on and the photo is here. */
export function getShownBackground(): ShownBackground {
  return shown
}
export function isDark(): boolean {
  return document.documentElement.classList.contains('dark')
}

type ViewTransitionDoc = Document & {
  startViewTransition?: (update: () => void) => { ready: Promise<void> }
}

/**
 * Switch the theme. With `origin` (the clicked button's centre, in viewport px) and a browser
 * that supports View Transitions, the new theme grows out of the button as a circle; without
 * it, or when the user prefers reduced motion, it switches at once.
 */
/** Length of the colour fade of a theme switch over an animated background (index.css matches it). */
const THEME_FADE_MS = 500
let fadeTimer = 0

export function applyTheme(next: ThemeMode, origin?: { x: number; y: number }) {
  const update = () => {
    mode = next
    store(THEME_KEY, next)
    paintTheme()
  }
  const doc = document as ViewTransitionDoc
  const wasDark = isDark()
  const willBeDark = next === 'system' ? (media?.matches ?? true) : next === 'dark'
  const reduced = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches
  if (!origin || !doc.startViewTransition || reduced || wasDark === willBeDark) {
    update()
    notify()
    return
  }
  // An animated background would freeze under the reveal (a View Transition animates a snapshot of
  // the page): fade the colours instead, so it keeps moving (`.theme-fade` in index.css).
  if (!isPlain(shown) && shown.motion === 'animated') {
    const root = document.documentElement
    root.classList.add('theme-fade')
    update()
    notify()
    window.clearTimeout(fadeTimer)
    fadeTimer = window.setTimeout(() => root.classList.remove('theme-fade'), THEME_FADE_MS + 100)
    return
  }
  const { x, y } = origin
  const radius = Math.hypot(Math.max(x, window.innerWidth - x), Math.max(y, window.innerHeight - y))
  const transition = doc.startViewTransition(() => {
    update()
    notify()
  })
  transition.ready
    .then(() => {
      document.documentElement.animate(
        { clipPath: [`circle(0px at ${x}px ${y}px)`, `circle(${radius}px at ${x}px ${y}px)`] },
        { duration: 650, easing: 'cubic-bezier(.4, 0, .2, 1)', pseudoElement: '::view-transition-new(root)' },
      )
    })
    .catch(() => {})
}

/** Centre of the element that was clicked, for `applyTheme`'s reveal origin. */
export function originOf(el: Element): { x: number; y: number } {
  const r = el.getBoundingClientRect()
  return { x: r.left + r.width / 2, y: r.top + r.height / 2 }
}

export function applyAccent(next: AccentId) {
  accent = next
  store(ACCENT_KEY, next)
  if (next === DEFAULT_ACCENT) delete document.documentElement.dataset.accent
  else document.documentElement.dataset.accent = next
  notify()
}

function photoPresence(): PhotoPresence {
  const p = getPhotoState()
  if (p.status !== 'ready') return 'unknown'
  return p.photo ? 'yes' : 'no'
}

/** Resolve what is shown and paint it (data attributes on <html>, read by the CSS in index.css). */
function paintBackground() {
  if (local?.on) loadPhoto()
  const next = resolveBackground(background, local, photoPresence())
  const changed = JSON.stringify(next) !== JSON.stringify(shown)
  if (changed) shown = next
  const root = document.documentElement
  for (const [name, value] of Object.entries(backgroundAttrs(shown))) {
    if (value === null) root.removeAttribute(name)
    else if (root.getAttribute(name) !== value) root.setAttribute(name, value)
  }
  return changed
}
// The photo was read, picked or removed: Custom shows, or falls back to the synced background.
watchPhoto(() => {
  if (paintBackground()) notify()
})

/** Set the synced background (from the server or picked here) and cache it. */
export function applyBackground(next: Background) {
  background = next
  // The plain default with untouched options is not cached at all, like before backgrounds existed.
  if (isPlain(next) && JSON.stringify(next) === JSON.stringify(DEFAULT_BACKGROUND)) forget(BG_KEY)
  else store(BG_KEY, JSON.stringify(next))
  paintBackground()
  notify()
}

/** The signed-in Discord user: whose Custom override and photo this device uses. */
export function setAppearanceUser(userId: string) {
  if (userId === localUser) return
  localUser = userId
  store(LOCAL_USER_KEY, userId)
  local = parseLocalBackground(load(LOCAL_KEY + userId))
  setPhotoOwner(userId)
  paintBackground()
  notify()
}

/** Change this device's Custom override (turn it on / off, or its options). Never sent to the server. */
export function applyLocalBackground(next: LocalBackground) {
  if (!localUser) return
  local = next
  store(LOCAL_KEY + localUser, JSON.stringify(next))
  paintBackground()
  notify()
}

/** Apply what the server has for the user (sign-in); unknown or missing values keep the cached ones. */
export function applySaved(
  theme: string | null | undefined,
  accentId: string | null | undefined,
  bg?: unknown,
) {
  if (isThemeMode(theme)) applyTheme(theme)
  if (isAccentId(accentId)) applyAccent(accentId)
  // null on the server is the plain default; a value this panel does not know keeps the cached one.
  if (bg === null) applyBackground(DEFAULT_BACKGROUND)
  else if (bg !== undefined) {
    const parsed = parseBackground(bg)
    if (parsed) applyBackground(parsed)
  }
}
