// Run with `pnpm test` (Node's test runner; Node strips the types).
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { backgroundAttrs, BG_STYLES, DEFAULT_BACKGROUND, isPlain, parseBackground } from './background.ts'

const ok = { style: 'stripes', intensity: 'bold', motion: 'still', cards: 'glass' }

test('a full background of known values parses, as an object or JSON text', () => {
  assert.deepEqual(parseBackground(ok), ok)
  assert.deepEqual(parseBackground(JSON.stringify(ok)), ok)
  for (const style of BG_STYLES) assert.equal(parseBackground({ ...ok, style })?.style, style)
})

test('unknown values, missing or extra fields and junk are null', () => {
  assert.equal(parseBackground({ ...ok, style: 'lava' }), null)
  assert.equal(parseBackground({ ...ok, intensity: 'loud' }), null)
  assert.equal(parseBackground({ ...ok, motion: 'fast' }), null)
  assert.equal(parseBackground({ ...ok, cards: 'clear' }), null)
  assert.equal(parseBackground({ ...ok, style: 'Stripes' }), null)
  assert.equal(parseBackground({ style: 'stripes' }), null)
  assert.equal(parseBackground({ ...ok, extra: 1 }), null)
  assert.equal(parseBackground({ ...ok, toString: 'x' }), null)
  for (const junk of [null, undefined, '', 'stripes', '{', '[]', [], 42, true]) assert.equal(parseBackground(junk), null)
})

test('the plain default sets no attribute at all', () => {
  assert.equal(isPlain(null), true)
  assert.equal(isPlain(DEFAULT_BACKGROUND), true)
  assert.equal(isPlain({ ...DEFAULT_BACKGROUND, cards: 'glass' }), true)
  for (const bg of [null, DEFAULT_BACKGROUND, { ...DEFAULT_BACKGROUND, cards: 'glass' as const }]) {
    assert.ok(Object.values(backgroundAttrs(bg)).every((v) => v === null))
  }
})

test('a picked style sets every attribute', () => {
  assert.deepEqual(backgroundAttrs(parseBackground(ok)), {
    'data-bg': 'stripes',
    'data-bg-intensity': 'bold',
    'data-bg-motion': 'still',
    'data-cards': 'glass',
  })
})
