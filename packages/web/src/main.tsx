// SPDX-License-Identifier: MIT WITH Commons-Clause
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import './styles/globals.css'
import App from './App.tsx'
import { withoutReauthMarker } from './lib/reauth'

// Back from the sign-in navigation: drop its marker before the router reads
// the URL, so it doesn't linger in the address bar or get bookmarked.
const unmarked = withoutReauthMarker(window.location.href)
if (unmarked) window.history.replaceState(window.history.state, '', unmarked)

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
)
