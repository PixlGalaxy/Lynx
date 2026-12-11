import { useMemo, type CSSProperties } from 'react'
import sprite from '../assets/backgrounds/lynx-cassette.png'

// The "Lynx" background (Account > Appearance > Background): the Lynx mascot on its cassette flies
// across the panel with a long equalizer trail, through drifting pixel sparkles. Unlike the other
// styles (pseudo-elements of <html>, see index.css) it needs elements; the motion is still CSS only
// (`.lynx-flight` in index.css): six passes at different heights and slopes, the trail's colours
// slowly shifting. `mini` draws it small inside a style tile.

const BARS = 48
const MINI_BARS = 16
const SPARKLES = 26
const MINI_SPARKLES = 8

/** A small deterministic generator, so the sparkles keep their places across renders. */
function seeded(seed: number) {
  let s = seed
  return () => {
    s = (s * 1664525 + 1013904223) % 4294967296
    return s / 4294967296
  }
}

export function LynxFlight({ mini = false }: { mini?: boolean }) {
  const bars = mini ? MINI_BARS : BARS
  const sparkles = useMemo(() => {
    const rnd = seeded(mini ? 7 : 42)
    return Array.from({ length: mini ? MINI_SPARKLES : SPARKLES }, (_, k) => {
      const d = (mini ? 5 : 14) + rnd() * (mini ? 5 : 16)
      return {
        tint: k % 3 === 0,
        style: {
          top: `${(3 + rnd() * 94).toFixed(1)}%`,
          // Where it rests when the background is still.
          '--still-x': `${(2 + rnd() * 96).toFixed(1)}%`,
          '--d': `${d.toFixed(1)}s`,
          '--dl': `${(-rnd() * d).toFixed(1)}s`,
          '--sl': `${(-rnd() * 1.2).toFixed(2)}s`,
        } as CSSProperties,
      }
    })
  }, [mini])

  return (
    <div className={mini ? 'lynx-flight lynx-flight-mini' : 'lynx-flight'} aria-hidden>
      {sparkles.map((s, k) => (
        <span key={k} className={s.tint ? 'lynx-sparkle tint' : 'lynx-sparkle'} style={s.style} />
      ))}
      <div className="lynx-flyer">
        <div className="lynx-trail">
          {Array.from({ length: bars }, (_, n) => {
            const t = n / (bars - 1) // 0 = far end of the trail, 1 = next to the lynx
            return (
              <i
                key={n}
                style={
                  {
                    opacity: (0.05 + 0.9 * t * t).toFixed(2),
                    '--h': Math.round(360 * (1 - t)),
                    animationDelay: `${(-(n * 0.37) % 0.9).toFixed(2)}s`,
                    animationDuration: `${(0.6 + (n % 4) * 0.15).toFixed(2)}s`,
                  } as CSSProperties
                }
              />
            )
          })}
        </div>
        <div className="lynx-sprite" style={{ backgroundImage: `url(${sprite})` }} />
      </div>
    </div>
  )
}
