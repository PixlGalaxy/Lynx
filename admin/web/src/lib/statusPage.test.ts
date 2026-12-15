// Run with `pnpm test` (Node's test runner; Node strips the types).
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { componentState, needsSync, tokenHint } from './statusPage.ts'
import type { StatusPageComponent } from './types.ts'

const base: StatusPageComponent = {
  key: 'core',
  name: 'Lynx Core',
  url: 'https://x/health/core',
  linked: true,
  pending: false,
  remote: 'operational',
  reasons: [],
  reportOpen: false,
}

test('component colours', () => {
  assert.deepEqual(componentState(base), { tone: 'ok', label: 'operational' })
  assert.equal(componentState({ ...base, remote: 'downtime', reportOpen: true }).tone, 'down', 'the monitor wins')
  assert.equal(componentState({ ...base, reportOpen: true }).tone, 'degraded')
  assert.equal(componentState({ ...base, remote: 'degraded' }).tone, 'degraded')
  assert.equal(componentState({ ...base, remote: null }).label, 'unknown')
  assert.equal(componentState({ ...base, linked: false }).label, 'notSetUp')
  // Degraded for less than 2 minutes: no report yet, still green on the page.
  assert.equal(componentState({ ...base, reasons: ['ytdlp'] }).tone, 'ok')
})

test('token hint and sync needed', () => {
  assert.equal(tokenHint('wxyz'), '…wxyz')
  assert.equal(tokenHint(null), '…')
  const s = { setUp: true, urlChanged: false, pageChanged: false, components: [base] }
  assert.equal(needsSync(s), false)
  assert.equal(needsSync({ ...s, setUp: false }), true)
  assert.equal(needsSync({ ...s, urlChanged: true }), true)
  assert.equal(needsSync({ ...s, components: [{ ...base, stale: true }] }), true)
  assert.equal(needsSync({ ...s, components: [{ ...base, pending: true }] }), true)
})
