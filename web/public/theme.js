// First paint before React loads (no inline scripts under Discord's CSP): theme mode, accent and
// background from the local cache of the user's prefs (src/lib/appearance.ts). Dark by default.
;(function () {
  var theme = null
  var accent = null
  var bg = null
  var local = null
  try {
    theme = localStorage.getItem('lynx:theme')
    accent = localStorage.getItem('lynx:accent')
    bg = localStorage.getItem('lynx:bg')
    // This device's Custom override (never synced) of whoever signed in here last.
    local = localStorage.getItem('lynx:bg-local:' + (localStorage.getItem('lynx:bg-local-user') || ''))
  } catch (e) {
    // storage unavailable inside some iframes
  }
  var root = document.documentElement
  var dark = theme !== 'light'
  if (theme === 'system' && window.matchMedia) dark = window.matchMedia('(prefers-color-scheme: dark)').matches
  root.classList.toggle('dark', dark)
  if (accent && accent !== 'sky' && /^[a-z]+$/.test(accent)) root.setAttribute('data-accent', accent)

  // Background: exactly the four known fields with known values (same lists as src/lib/background.ts),
  // else nothing; the plain style sets no attribute. A Custom override that is on wins (`photo`, with
  // its own options): its image lives in IndexedDB, which cannot be read here, so the page stays plain
  // until React shows it (or falls back to the synced background when the photo is gone).
  var lists = {
    style: ['none', 'stripes', 'aurora', 'waves', 'grid', 'stars', 'flow', 'lynx', 'cubes', 'rising', 'bubbles', 'slide'],
    on: [true],
    intensity: ['subtle', 'normal', 'bold'],
    motion: ['animated', 'still'],
    cards: ['solid', 'glass'],
  }
  function valid(text, keys) {
    if (!text) return null
    var o = null
    try {
      o = JSON.parse(text)
    } catch (e) {
      return null
    }
    if (!o || typeof o !== 'object' || Array.isArray(o) || Object.keys(o).length !== 4) return null
    for (var i = 0; i < keys.length; i++) {
      var k = keys[i]
      if (!Object.prototype.hasOwnProperty.call(o, k) || lists[k].indexOf(o[k]) < 0) return null
    }
    return o
  }
  var v = valid(local, ['on', 'intensity', 'motion', 'cards'])
  if (v) v.style = 'photo'
  else v = valid(bg, ['style', 'intensity', 'motion', 'cards'])
  if (!v || v.style === 'none') return
  root.setAttribute('data-bg', v.style)
  root.setAttribute('data-bg-intensity', v.intensity)
  root.setAttribute('data-bg-motion', v.motion)
  root.setAttribute('data-cards', v.cards)
})()
