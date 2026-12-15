// Run with `pnpm test` (Node's test runner; Node strips the types).
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { PATHS, sectionFrom } from './routes.ts'

test('paths map to sections', () => {
  assert.deepEqual(sectionFrom('/system/logs', ''), { section: 'logs', canonical: true })
  assert.deepEqual(sectionFrom('/system/tokens/', ''), { section: 'tokens', canonical: true })
  assert.deepEqual(sectionFrom('/activity', ''), { section: 'activity', canonical: true })
  assert.deepEqual(sectionFrom('/system/status-page', ''), { section: 'statusPage', canonical: true })
  for (const [s, p] of Object.entries(PATHS)) assert.equal(sectionFrom(p, '').section, s)
})

test('old hash links and unknown paths', () => {
  assert.deepEqual(sectionFrom('/', '#logs'), { section: 'logs', canonical: false })
  assert.deepEqual(sectionFrom('/', '#tweaks'), { section: 'tweaks', canonical: false })
  assert.deepEqual(sectionFrom('/', ''), { section: 'overview', canonical: false })
  assert.deepEqual(sectionFrom('/nope', '#nope'), { section: 'overview', canonical: false })
})
