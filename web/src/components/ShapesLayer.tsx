import type { CSSProperties } from 'react'
import type { ShownStyle } from '../lib/background'

// Backgrounds made of elements, after the ones on fabriziogamboa.com (`.shapes` in index.css):
// cubes growing and spinning out of a few points (Home), squares rising into circles (About), bubbles
// floating up (Social) and diagonal panels sliding (Contact, Projects). Colours follow the accent,
// except the rising squares, multicoloured like the original. `mini` draws one inside a style tile.

export const SHAPE_STYLES = ['cubes', 'rising', 'bubbles', 'slide'] as const
export type ShapeStyle = (typeof SHAPE_STYLES)[number]
export const isShapeStyle = (s: ShownStyle): s is ShapeStyle => (SHAPE_STYLES as readonly string[]).includes(s)

type Item = CSSProperties & Record<`--${string}`, string | number>

/** Where each cube starts (left, top in %), one every 2 s. */
const CUBES: [number, number][] = [
  [45, 80],
  [25, 40],
  [75, 50],
  [90, 10],
  [10, 85],
  [50, 10],
  [60, 70],
  [20, 20],
]

/** Rising squares: left %, size px, delay s, duration s, colour. */
const RISING: [number, number, number, number, string][] = [
  [25, 80, 0, 65, '#eab308'],
  [10, 20, 2, 12, '#3b82f6'],
  [70, 20, 4, 65, '#ef4444'],
  [40, 60, 0, 18, '#22c55e'],
  [65, 20, 0, 65, '#6366f1'],
  [75, 110, 3, 65, '#ec4899'],
  [35, 150, 7, 65, '#a855f7'],
  [50, 25, 15, 45, '#14b8a6'],
  [20, 15, 2, 35, '#f97316'],
  [85, 150, 0, 11, '#06b6d4'],
]

/** Bubbles: left %, speed factor (the duration is 6 s + 6 s × it, slowed down here). */
const BUBBLES: [number, number][] = [
  [10, 1.2],
  [20, 1.5],
  [30, 1.8],
  [40, 2.1],
  [50, 1.6],
  [60, 2.4],
  [70, 1.3],
  [80, 1.7],
  [90, 2.2],
  [15, 1.9],
]

function items(style: ShapeStyle): Item[] {
  switch (style) {
    case 'cubes':
      return CUBES.map(([left, top], i) => ({
        left: `${left}%`,
        top: `${top}%`,
        animationDelay: `${i * 2}s`,
        '--still-s': 2 + (i % 4) * 2,
        '--still-r': `${i * 37}deg`,
      }))
    case 'rising':
      return RISING.map(([left, size, delay, dur, colour], i) => ({
        left: `${left}%`,
        '--size': `${size}px`,
        '--c': colour,
        animationDelay: `${delay}s`,
        animationDuration: `${dur}s`,
        '--still-y': `${-(12 + ((i * 29) % 70))}vh`,
      }))
    case 'bubbles':
      return BUBBLES.map(([left, speed], i) => ({
        left: `${left}%`,
        animationDuration: `${(8 + 8 * speed).toFixed(1)}s`,
        animationDelay: `${(-i * 3.1).toFixed(1)}s`,
        '--still-y': `${-(20 + ((i * 37) % 100))}vh`,
      }))
    case 'slide':
      return [{}, { animationDirection: 'alternate-reverse', animationDuration: '12s' }, { animationDuration: '22s' }]
  }
}

export function ShapesLayer({ style, mini = false }: { style: ShapeStyle; mini?: boolean }) {
  return (
    <div className={mini ? 'shapes shapes-mini' : 'shapes'} data-shapes={style} aria-hidden>
      {items(style).map((s, i) => (
        <i key={i} style={s} />
      ))}
    </div>
  )
}
