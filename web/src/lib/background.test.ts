// Run with `pnpm test` (Node's test runner; Node strips the types).
import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  backgroundAttrs,
  BG_STYLES,
  DEFAULT_BACKGROUND,
  isPlain,
  parseBackground,
  parseLocalBackground,
  PHOTO_STYLE,
  PICKER_STYLES,
  pickedStyle,
  resolveBackground,
  turnLocalOn,
  type Background,
  type LocalBackground,
} from './background.ts'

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

test('Custom is device-local: never a synced style, so the server and its cache refuse it', () => {
  assert.ok(!(BG_STYLES as readonly string[]).includes(PHOTO_STYLE))
  assert.ok((PICKER_STYLES as readonly string[]).includes(PHOTO_STYLE))
  assert.equal(parseBackground({ ...ok, style: 'photo' }), null)
})

const aurora: Background = { style: 'aurora', intensity: 'bold', motion: 'animated', cards: 'solid' }
const custom: LocalBackground = { on: true, intensity: 'subtle', motion: 'still', cards: 'glass' }

test('the local override parses only with its four fields', () => {
  assert.deepEqual(parseLocalBackground(custom), custom)
  assert.deepEqual(parseLocalBackground(JSON.stringify(custom)), custom)
  assert.equal(parseLocalBackground({ ...custom, on: 'yes' }), null)
  assert.equal(parseLocalBackground({ ...custom, style: 'photo' }), null)
  assert.equal(parseLocalBackground({ on: true }), null)
  for (const junk of [null, undefined, '', '{', '[]', 42]) assert.equal(parseLocalBackground(junk), null)
})

test('Custom shows while on and the photo is (or may be) here; else the synced background', () => {
  const photo = { style: 'photo', intensity: 'subtle', motion: 'still', cards: 'glass' }
  assert.deepEqual(resolveBackground(aurora, custom, 'yes'), photo)
  assert.deepEqual(resolveBackground(aurora, custom, 'unknown'), photo) // first paint, before IndexedDB
  assert.deepEqual(resolveBackground(aurora, custom, 'no'), aurora) // storage cleared: synced one
  assert.deepEqual(resolveBackground(aurora, { ...custom, on: false }, 'yes'), aurora) // photo kept, unused
  assert.deepEqual(resolveBackground(aurora, null, 'yes'), aurora)
  assert.deepEqual(backgroundAttrs(resolveBackground(aurora, custom, 'yes')), {
    'data-bg': 'photo',
    'data-bg-intensity': 'subtle',
    'data-bg-motion': 'still',
    'data-cards': 'glass',
  })
  // The synced style changing elsewhere does not touch the override here.
  assert.equal(resolveBackground({ ...aurora, style: 'stars' }, custom, 'yes').style, 'photo')
})

test('the picked tile and what turning Custom on starts with', () => {
  assert.equal(pickedStyle(aurora, custom), 'photo')
  assert.equal(pickedStyle(aurora, { ...custom, on: false }), 'aurora')
  assert.equal(pickedStyle(aurora, null), 'aurora')
  // Its own options come back; the first time it takes the synced ones (the defaults over Plain).
  assert.deepEqual(turnLocalOn(aurora, { ...custom, on: false }), custom)
  assert.deepEqual(turnLocalOn(aurora, null), { on: true, intensity: 'bold', motion: 'animated', cards: 'solid' })
  assert.deepEqual(turnLocalOn({ ...DEFAULT_BACKGROUND, intensity: 'bold' }, null), {
    on: true,
    intensity: DEFAULT_BACKGROUND.intensity,
    motion: DEFAULT_BACKGROUND.motion,
    cards: DEFAULT_BACKGROUND.cards,
  })
})
