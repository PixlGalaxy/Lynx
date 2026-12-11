// The image of the "Custom" background (style id `photo`; Account > Appearance > Background): the
// user's own photo. It never leaves the device: it is kept only in this browser's IndexedDB, keyed by
// the signed-in Discord user id (several accounts may share a device). Whether Custom is on is a
// device-local override too (appearance.ts); the server never hears of either.
//
// The first part is pure rules (unit tested in photo.test.ts); the rest touches IndexedDB and the
// canvas only when called, so the module loads under Node too. A tiny store (owner, state, one object
// URL shared by the page layer and the preview tiles) lets React re-render on change.

/** Image types accepted from the file picker or a drop. */
export const PHOTO_TYPES = ['image/jpeg', 'image/png', 'image/webp', 'image/avif', 'image/gif'] as const
/** Largest file accepted at all. */
export const MAX_INPUT_BYTES = 20 * 1024 * 1024
/** Largest animated GIF kept (it is stored as is, not re-encoded). */
export const MAX_GIF_BYTES = 8 * 1024 * 1024
/** Longest side of a re-encoded still image. */
export const MAX_SIDE = 2560
const QUALITY = 0.85

export type PhotoErrorCode = 'type' | 'size' | 'gifSize' | 'decode' | 'save' | 'unavailable'

export class PhotoError extends Error {
  code: PhotoErrorCode
  constructor(code: PhotoErrorCode) {
    super(`photo: ${code}`)
    this.code = code
  }
}

/** Why a picked file cannot be used before reading it (type, then size), or null when it may be. */
export function checkPhotoInput(type: string, size: number): 'type' | 'size' | null {
  if (!(PHOTO_TYPES as readonly string[]).includes(type.toLowerCase())) return 'type'
  if (!Number.isFinite(size) || size <= 0 || size > MAX_INPUT_BYTES) return 'size'
  return null
}

/** Size that fits `width` x `height` within `max` on its longest side, keeping the ratio (never upscales). */
export function fitWithin(width: number, height: number, max = MAX_SIDE): { width: number; height: number } {
  const w = Math.max(1, Math.round(width))
  const h = Math.max(1, Math.round(height))
  const scale = Math.min(1, max / Math.max(w, h))
  return { width: Math.max(1, Math.round(w * scale)), height: Math.max(1, Math.round(h * scale)) }
}

/**
 * Frames in a GIF (walking its blocks; 0 when it is not a readable GIF). More than one = animated.
 * Stops counting at `limit`.
 */
export function gifFrameCount(bytes: Uint8Array, limit = 2): number {
  const b = (i: number) => bytes[i] ?? 0
  const ascii = String.fromCharCode(...bytes.subarray(0, 6))
  if ((ascii !== 'GIF87a' && ascii !== 'GIF89a') || bytes.length < 13) return 0
  let p = 13
  if (b(10) & 0x80) p += 3 * (1 << ((b(10) & 0x07) + 1)) // global colour table
  let frames = 0
  const skipSubBlocks = () => {
    while (p < bytes.length && b(p) !== 0) p += b(p) + 1
    p += 1 // the terminator
  }
  while (p < bytes.length) {
    const block = b(p)
    if (block === 0x3b) break // trailer
    if (block === 0x21) {
      p += 2 // introducer and label
      skipSubBlocks()
    } else if (block === 0x2c) {
      if (p + 10 > bytes.length) break
      const packed = b(p + 9)
      p += 10
      if (packed & 0x80) p += 3 * (1 << ((packed & 0x07) + 1)) // local colour table
      p += 1 // LZW minimum code size
      skipSubBlocks()
      frames += 1
      if (frames >= limit) break
    } else {
      break // malformed
    }
  }
  return frames
}

/** "412 KB", "3.4 MB". */
export function formatBytes(bytes: number): string {
  if (bytes < 1024 * 1024) return `${Math.max(1, Math.round(bytes / 1024))} KB`
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
}

/** What is kept for a user, besides the image itself. */
export type PhotoInfo = { type: string; width: number; height: number; size: number; updated: number }
type PhotoRecord = PhotoInfo & { blob: Blob }

// ---- IndexedDB ------------------------------------------------------------------------------------

const DB_NAME = 'lynx-photo'
const STORE = 'photos'

function openDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    if (typeof indexedDB === 'undefined') {
      reject(new PhotoError('unavailable'))
      return
    }
    const req = indexedDB.open(DB_NAME, 1)
    req.onupgradeneeded = () => req.result.createObjectStore(STORE)
    req.onsuccess = () => resolve(req.result)
    req.onerror = () => reject(req.error ?? new PhotoError('unavailable'))
  })
}

async function withStore<T>(mode: IDBTransactionMode, run: (s: IDBObjectStore) => IDBRequest<T>): Promise<T> {
  const db = await openDb()
  try {
    return await new Promise<T>((resolve, reject) => {
      const tx = db.transaction(STORE, mode)
      const req = run(tx.objectStore(STORE))
      tx.oncomplete = () => resolve(req.result)
      tx.onerror = () => reject(tx.error ?? req.error)
      tx.onabort = () => reject(tx.error ?? req.error)
    })
  } finally {
    db.close()
  }
}

const readRecord = (userId: string) => withStore<PhotoRecord | undefined>('readonly', (s) => s.get(userId))
const writeRecord = (userId: string, rec: PhotoRecord) => withStore('readwrite', (s) => s.put(rec, userId))
const deleteRecord = (userId: string) => withStore('readwrite', (s) => s.delete(userId))

// ---- Processing -----------------------------------------------------------------------------------

async function encode(bitmap: ImageBitmap, width: number, height: number): Promise<Blob> {
  const attempt = async (type: string): Promise<Blob | null> => {
    if (typeof OffscreenCanvas !== 'undefined') {
      const canvas = new OffscreenCanvas(width, height)
      const ctx = canvas.getContext('2d')
      if (!ctx) return null
      ctx.imageSmoothingQuality = 'high'
      ctx.drawImage(bitmap, 0, 0, width, height)
      return canvas.convertToBlob({ type, quality: QUALITY })
    }
    const canvas = document.createElement('canvas')
    canvas.width = width
    canvas.height = height
    const ctx = canvas.getContext('2d')
    if (!ctx) return null
    ctx.imageSmoothingQuality = 'high'
    ctx.drawImage(bitmap, 0, 0, width, height)
    return new Promise((resolve) => canvas.toBlob(resolve, type, QUALITY))
  }
  // A browser that cannot write WebP hands back PNG: use JPEG then.
  const webp = await attempt('image/webp')
  if (webp && webp.type === 'image/webp') return webp
  const jpeg = await attempt('image/jpeg')
  if (jpeg && jpeg.size > 0) return jpeg
  throw new PhotoError('decode')
}

/** Turn a picked file into what is stored: still images resized and re-encoded, animated GIFs as is. */
async function process(file: Blob): Promise<PhotoRecord> {
  const problem = checkPhotoInput(file.type, file.size)
  if (problem) throw new PhotoError(problem)
  if (file.type.toLowerCase() === 'image/gif') {
    const frames = gifFrameCount(new Uint8Array(await file.arrayBuffer()))
    if (frames > 1) {
      if (file.size > MAX_GIF_BYTES) throw new PhotoError('gifSize')
      const bitmap = await createImageBitmap(file).catch(() => {
        throw new PhotoError('decode')
      })
      const rec = { blob: file, type: 'image/gif', width: bitmap.width, height: bitmap.height, size: file.size, updated: Date.now() }
      bitmap.close()
      return rec
    }
  }
  // Still image: EXIF orientation applied, then at most MAX_SIDE, re-encoded (which also drops metadata).
  const bitmap = await createImageBitmap(file, { imageOrientation: 'from-image' }).catch(() => {
    throw new PhotoError('decode')
  })
  try {
    const { width, height } = fitWithin(bitmap.width, bitmap.height)
    const blob = await encode(bitmap, width, height)
    return { blob, type: blob.type, width, height, size: blob.size, updated: Date.now() }
  } finally {
    bitmap.close()
  }
}

// ---- Store ----------------------------------------------------------------------------------------

export type PhotoState = {
  /** idle: not read yet; loading: reading IndexedDB; ready: `photo` is what this device has. */
  status: 'idle' | 'loading' | 'ready'
  photo: PhotoInfo | null
  /** Object URL of the image (revoked when it changes), null without a photo. */
  url: string | null
}

const IDLE: PhotoState = { status: 'idle', photo: null, url: null }
let owner: string | null = null
let state: PhotoState = IDLE
let generation = 0
const listeners = new Set<() => void>()
/** Told of every change without asking for a read (appearance.ts resolving the background). */
const watchers = new Set<() => void>()

function set(next: PhotoState) {
  if (state.url && state.url !== next.url) URL.revokeObjectURL(state.url)
  state = next
  listeners.forEach((fn) => fn())
  watchers.forEach((fn) => fn())
}

function show(rec: PhotoRecord | null | undefined) {
  if (!rec || !(rec.blob instanceof Blob)) set({ status: 'ready', photo: null, url: null })
  else {
    const { blob, ...info } = rec
    set({ status: 'ready', photo: info, url: URL.createObjectURL(blob) })
  }
}

/** Read the owner's photo from IndexedDB, once (nothing to do when it was read or is being read). */
export function loadPhoto() {
  if (!owner || state.status !== 'idle') return
  const gen = ++generation
  const id = owner
  state = { ...state, status: 'loading' }
  readRecord(id)
    .then((rec) => gen === generation && show(rec))
    .catch((error) => {
      console.warn('[lynx] photo', error)
      if (gen === generation) show(null)
    })
}

/** The signed-in user: whose photo is shown. Another user drops what was loaded. */
export function setPhotoOwner(userId: string | null) {
  if (userId === owner) return
  owner = userId
  generation += 1
  set(IDLE)
  if (listeners.size) loadPhoto()
}

export function watchPhoto(fn: () => void): () => void {
  watchers.add(fn)
  return () => watchers.delete(fn)
}

export function getPhotoState(): PhotoState {
  return state
}

/** Re-render support; subscribing reads the owner's photo from IndexedDB the first time. */
export function subscribePhoto(fn: () => void): () => void {
  listeners.add(fn)
  loadPhoto()
  return () => listeners.delete(fn)
}

/** Process and keep a picked file as the owner's photo. Throws a PhotoError. */
export async function choosePhoto(file: Blob): Promise<void> {
  const id = owner
  if (!id) throw new PhotoError('unavailable')
  const rec = await process(file)
  try {
    await writeRecord(id, rec)
  } catch (error) {
    console.warn('[lynx] photo save', error)
    throw new PhotoError('save')
  }
  if (owner !== id) return
  generation += 1
  show(rec)
}

/** Forget the owner's photo on this device. */
export async function removePhoto(): Promise<void> {
  const id = owner
  if (!id) return
  await deleteRecord(id).catch((error) => console.warn('[lynx] photo remove', error))
  if (owner !== id) return
  generation += 1
  show(null)
}
