// SPDX-License-Identifier: MIT WITH Commons-Clause
//
// The sign-in navigation must reach the network.
//
// The service worker answers every navigation with the precached index.html
// (Workbox's navigateFallback). That is what makes the installed app open
// offline, but it also swallows the one navigation that has to reach the
// auth proxy: "Sign in again" after a session expires. The proxy never sees
// it, so it never redirects to login; the cached app loads, /whoami fails,
// and the dialog comes back.
//
// Concepts:
//   REAUTH_PARAM      query parameter that marks the sign-in navigation
//   REAUTH_PATTERN    regex the service worker excludes from its fallback
//                     (vite.config.ts navigateFallbackDenylist)
//   withReauthMarker  href -> the same href, marked
//   withoutReauthMarker  href -> the same href, unmarked (after sign-in)

export const REAUTH_PARAM = 'reauth'

/**
 * Matches a navigation's pathname + search (what Workbox's
 * navigateFallbackDenylist tests) when it carries the reauth marker.
 *
 * @example
 *   REAUTH_PATTERN.test('/journals?reauth=1')    // true
 *   REAUTH_PATTERN.test('/journals?noreauth=1')  // false
 */
export const REAUTH_PATTERN = new RegExp(`[?&]${REAUTH_PARAM}=`)

/**
 * The given absolute href with the reauth marker set, other query and hash
 * kept.
 *
 * @example
 *   withReauthMarker('https://t.example/p/x#b')
 *   // 'https://t.example/p/x?reauth=1#b'
 */
export function withReauthMarker(href: string): string {
  const url = new URL(href)
  url.searchParams.set(REAUTH_PARAM, '1')
  const marked = url.toString()
  console.assert(REAUTH_PATTERN.test(url.pathname + url.search), 'marker must match the SW denylist')
  return marked
}

/**
 * The given absolute href with the reauth marker removed, or null when it had
 * none (so the caller can skip touching history).
 *
 * @example
 *   withoutReauthMarker('https://t.example/p/x?reauth=1#b')  // 'https://t.example/p/x#b'
 *   withoutReauthMarker('https://t.example/p/x')             // null
 */
export function withoutReauthMarker(href: string): string | null {
  const url = new URL(href)
  if (!url.searchParams.has(REAUTH_PARAM)) return null
  url.searchParams.delete(REAUTH_PARAM)
  return url.toString()
}
