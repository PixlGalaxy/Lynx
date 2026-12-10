import '@fontsource-variable/inter'
import '@fontsource/jetbrains-mono/400.css'
import '@fontsource/jetbrains-mono/500.css'
import './index.css'
import './lib/i18n'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import App from './App'
import { ToastProvider } from './components/Toasts'

// Mock mode only (`pnpm dev:mock`): `?safe=top,bottom` fakes the safe areas Discord's mobile apps
// set (e.g. `?safe=47,34` for an iPhone with a notch), to check the layout without a phone.
if (import.meta.env.MODE === 'mock') {
  const safe = new URLSearchParams(location.search).get('safe')?.split(',').map(Number)
  if (safe) {
    const root = document.documentElement.style
    root.setProperty('--discord-safe-area-inset-top', `${safe[0] || 0}px`)
    root.setProperty('--discord-safe-area-inset-bottom', `${safe[1] || 0}px`)
  }
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <ToastProvider>
      <App />
    </ToastProvider>
  </StrictMode>,
)
