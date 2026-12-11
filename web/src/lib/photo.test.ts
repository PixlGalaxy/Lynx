// Run with `pnpm test` (Node's test runner; Node strips the types).
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { checkPhotoInput, fitWithin, formatBytes, gifFrameCount, MAX_INPUT_BYTES, MAX_SIDE } from './photo.ts'

test('only the accepted image types, up to 20 MB, pass', () => {
  for (const type of ['image/jpeg', 'image/png', 'image/webp', 'image/avif', 'image/gif', 'IMAGE/PNG']) {
    assert.equal(checkPhotoInput(type, 1000), null)
  }
  for (const type of ['image/svg+xml', 'image/heic', 'image/bmp', 'video/mp4', 'text/html', '']) {
    assert.equal(checkPhotoInput(type, 1000), 'type')
  }
  assert.equal(checkPhotoInput('image/jpeg', MAX_INPUT_BYTES), null)
  assert.equal(checkPhotoInput('image/jpeg', MAX_INPUT_BYTES + 1), 'size')
  assert.equal(checkPhotoInput('image/jpeg', 0), 'size')
  assert.equal(checkPhotoInput('image/jpeg', Number.NaN), 'size')
  assert.equal(checkPhotoInput('text/plain', MAX_INPUT_BYTES + 1), 'type')
})

test('the longest side is brought down to the limit, keeping the ratio, never up', () => {
  assert.deepEqual(fitWithin(4000, 3000), { width: MAX_SIDE, height: 1920 })
  assert.deepEqual(fitWithin(3000, 6000), { width: 1280, height: MAX_SIDE })
  assert.deepEqual(fitWithin(1920, 1080), { width: 1920, height: 1080 })
  assert.deepEqual(fitWithin(2560, 2560), { width: 2560, height: 2560 })
  assert.deepEqual(fitWithin(100000, 10), { width: MAX_SIDE, height: 1 })
  assert.deepEqual(fitWithin(0, 0), { width: 1, height: 1 })
  assert.deepEqual(fitWithin(1000, 500, 100), { width: 100, height: 50 })
})

/** A minimal GIF: header, 1x1 screen with a 2-colour table, then `frames` image blocks. */
function gif(frames: number, extensions = true): Uint8Array {
  const out = [...'GIF89a'].map((c) => c.charCodeAt(0))
  out.push(1, 0, 1, 0, 0x80, 0, 0) // screen 1x1, global table of 2 colours
  out.push(0, 0, 0, 255, 255, 255)
  if (extensions) out.push(0x21, 0xff, 11, ...[...'NETSCAPE2.0'].map((c) => c.charCodeAt(0)), 3, 1, 0, 0, 0)
  for (let i = 0; i < frames; i++) {
    if (extensions) out.push(0x21, 0xf9, 4, 0, 10, 0, 0, 0) // graphic control
    out.push(0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0) // descriptor, no local table
    out.push(2, 2, 0x44, 0x01, 0) // LZW code size, one data sub-block, terminator
  }
  out.push(0x3b)
  return new Uint8Array(out)
}

test('GIF frames are counted, so only animated ones are kept as is', () => {
  assert.equal(gifFrameCount(gif(1)), 1)
  assert.equal(gifFrameCount(gif(1, false)), 1)
  assert.equal(gifFrameCount(gif(3)), 2) // stops at the limit
  assert.equal(gifFrameCount(gif(3), 10), 3)
  assert.equal(gifFrameCount(new Uint8Array([1, 2, 3])), 0)
  assert.equal(gifFrameCount(new TextEncoder().encode('GIF89a')), 0)
  assert.equal(gifFrameCount(gif(2).subarray(0, 70)), 1) // truncated: what was read
})

test('sizes read as KB or MB', () => {
  assert.equal(formatBytes(500), '1 KB')
  assert.equal(formatBytes(412 * 1024), '412 KB')
  assert.equal(formatBytes(3.4 * 1024 * 1024), '3.4 MB')
})
