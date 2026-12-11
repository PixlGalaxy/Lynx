// First paint before React loads (no inline scripts under Discord's CSP): theme mode, accent and
// background from the local cache of the user's prefs (src/lib/appearance.ts). Dark by default.
;(function () {
  var theme = null
  var accent = null
  var bg = null
  try {
    theme = localStorage.getItem('lynx:theme')
    accent = localStorage.getItem('lynx:accent')
    bg = localStorage.getItem('lynx:bg')
  } catch (e) {
    // storage unavailable inside some iframes
  }
  var root = document.documentElement
  var dark = theme !== 'light'
  if (theme === 'system' && window.matchMedia) dark = window.matchMedia('(prefers-color-scheme: dark)').matches
  root.classList.toggle('dark', dark)
  if (accent && accent !== 'sky' && /^[a-z]+$/.test(accent)) root.setAttribute('data-accent', accent)

  // Background: exactly the four known fields with known values (same lists as src/lib/background.ts),
  // else nothing; the plain style sets no attribute.
  if (!bg) return
  var v = null
  try {
    v = JSON.parse(bg)
  } catch (e) {
    return
  }
  var lists = {
    style: ['none', 'stripes', 'aurora', 'waves', 'grid', 'stars', 'flow', 'lynx', 'cubes', 'rising', 'bubbles', 'slide'],
    intensity: ['subtle', 'normal', 'bold'],
    motion: ['animated', 'still'],
    cards: ['solid', 'glass'],
  }
  if (!v || typeof v !== 'object' || Array.isArray(v) || Object.keys(v).length !== 4) return
  for (var k in lists) {
    if (!Object.prototype.hasOwnProperty.call(v, k) || lists[k].indexOf(v[k]) < 0) return
  }
  if (v.style === 'none') return
  root.setAttribute('data-bg', v.style)
  root.setAttribute('data-bg-intensity', v.intensity)
  root.setAttribute('data-bg-motion', v.motion)
  root.setAttribute('data-cards', v.cards)
})()
