// Pure helpers of the Status page section, kept free of imports so `pnpm test` runs them directly.
import type { StatusPageComponent } from './types'

/** Colour of a component in the live table. */
export type ComponentTone = 'ok' | 'degraded' | 'down' | 'neutral'

/**
 * What a component shows right now: red when Better Stack sees downtime (its monitor), yellow when a
 * Lynx report is open or the page shows it degraded, green when operational, grey when it is not
 * on the page yet (or Better Stack has not answered).
 */
export function componentState(c: StatusPageComponent): { tone: ComponentTone; label: string } {
  if (!c.linked) return { tone: 'neutral', label: 'notSetUp' }
  if (c.remote === 'downtime') return { tone: 'down', label: 'downtime' }
  if (c.reportOpen || c.remote === 'degraded') return { tone: 'degraded', label: 'degraded' }
  if (c.remote === 'maintenance') return { tone: 'neutral', label: 'maintenance' }
  if (c.remote === 'operational') return { tone: 'ok', label: 'operational' }
  return { tone: 'neutral', label: 'unknown' }
}

/** "…abcd" for a token hint. */
export function tokenHint(hint: string | null): string {
  return hint ? `…${hint}` : '…'
}

/** Something the next Set up / Sync would change (first setup, URL, page or node count). */
export function needsSync(s: { setUp: boolean; urlChanged: boolean; pageChanged: boolean; components: StatusPageComponent[] }): boolean {
  return !s.setUp || s.urlChanged || s.pageChanged || s.components.some((c) => c.pending || c.stale === true)
}
