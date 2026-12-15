// Admin sections and their paths (`/overview`, `/system/logs`...). nginx (and the dev server)
// answer every path with index.html, so a reload stays on the same section. Old `#logs` style
// links still work: they are read once and replaced by the path.

export type Section = 'overview' | 'activity' | 'notices' | 'tweaks' | 'logs' | 'tokens' | 'statusPage'

export const PATHS: Record<Section, string> = {
  overview: '/overview',
  activity: '/activity',
  notices: '/notices',
  tweaks: '/tweaks',
  logs: '/system/logs',
  tokens: '/system/tokens',
  statusPage: '/system/status-page',
}

const BY_PATH = new Map(Object.entries(PATHS).map(([s, p]) => [p, s as Section]))

/** The section of a location (`pathname` + `hash`), and whether the URL should be rewritten to its path. */
export function sectionFrom(pathname: string, hash: string): { section: Section; canonical: boolean } {
  const legacy = hash.replace(/^#/, '')
  if (legacy && legacy in PATHS) return { section: legacy as Section, canonical: false }
  const path = pathname.replace(/\/+$/, '') || '/'
  const section = BY_PATH.get(path)
  if (section) return { section, canonical: true }
  return { section: 'overview', canonical: false }
}
