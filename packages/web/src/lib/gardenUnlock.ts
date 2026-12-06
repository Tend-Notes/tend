// SPDX-License-Identifier: MIT WITH Commons-Clause
//
// Unlocking an encrypted garden, and upgrading its encryption on the way in.
//
// Concept inventory:
//   UnlockOutcome   what one attempt to unlock produced: the garden is open,
//                   the garden must be upgraded first, or the attempt failed.
//   UpgradeSummary  what an upgrade did to the garden's files.
//   UnlockStep      where the person is in the dialog sequence: typing the
//                   passphrase, reading what the upgrade means, or reading
//                   what the upgrade could not do.
//   unlockOutcome   server response            -> UnlockOutcome
//   afterAttempt    (asked to upgrade, outcome) -> what the dialogs do next
//   requestUnlock   the request itself, for a server garden
//
// A garden created before Tend moved to post-quantum keys is encrypted to an
// X25519 key. It does not open on the passphrase alone: the attempt answers
// "upgrade required", the person is told what that means, and only their
// agreement — a second attempt with `upgrade` set — changes anything on disk.
// Server gardens and local-folder gardens differ in how an attempt is made and
// in nothing else, so everything but `requestUnlock` is shared by both.

/** What an upgrade did. Empty for a garden that needed none. */
export interface UpgradeSummary {
  /** Files re-encrypted to the post-quantum key. */
  rewritten: number
  /** Files no key opens, as garden-relative paths. Left untouched. */
  unreadable: string[]
  /** Part of the upgrade is still outstanding; it resumes at the next unlock. */
  pending: boolean
}

export const NO_UPGRADE: UpgradeSummary = { rewritten: 0, unreadable: [], pending: false }

export type UnlockOutcome =
  | { status: 'unlocked'; upgrade: UpgradeSummary }
  | { status: 'upgrade-required' }
  | { status: 'failed'; message: string }

/**
 * Read the server's answer to `POST /gardens/unlock`.
 *
 * | status | body                         | outcome                       |
 * |--------|------------------------------|-------------------------------|
 * | 2xx    | `{ upgrade? }`               | unlocked                      |
 * | 409    | `{ code: UPGRADE_REQUIRED }` | upgrade-required              |
 * | 401    | anything                     | failed: "Invalid passphrase"  |
 * | other  | `{ error? }`                 | failed: the error, or a default |
 *
 * 401 here means a wrong passphrase and nothing else: this endpoint is the one
 * place a 401 is not about the proxy session.
 *
 * @example
 * unlockOutcome(200, {})                           // { status: 'unlocked', upgrade: NO_UPGRADE }
 * unlockOutcome(409, { code: 'UPGRADE_REQUIRED' }) // { status: 'upgrade-required' }
 * unlockOutcome(401, null)                         // { status: 'failed', message: 'Invalid passphrase' }
 */
export function unlockOutcome(status: number, body: unknown): UnlockOutcome {
  const data = (body && typeof body === 'object' ? body : {}) as Record<string, unknown>

  if (status >= 200 && status < 300) {
    const u = (data.upgrade && typeof data.upgrade === 'object' ? data.upgrade : {}) as Record<
      string,
      unknown
    >
    return {
      status: 'unlocked',
      upgrade: {
        rewritten: typeof u.rewritten === 'number' ? u.rewritten : 0,
        unreadable: Array.isArray(u.unreadable) ? u.unreadable.map(String) : [],
        pending: u.pending === true,
      },
    }
  }
  if (status === 409 && data.code === 'UPGRADE_REQUIRED') return { status: 'upgrade-required' }
  if (status === 401) return { status: 'failed', message: 'Invalid passphrase' }
  return {
    status: 'failed',
    message: typeof data.error === 'string' && data.error ? data.error : 'Failed to unlock garden',
  }
}

/** Where the dialog sequence stands. */
export type UnlockStep =
  /** Asking for the passphrase. */
  | { step: 'passphrase'; error: string | null }
  /** Passphrase accepted; explaining the upgrade and asking to go ahead. */
  | { step: 'upgrade'; error: string | null }
  /** The garden is open, but the upgrade left something to report. */
  | { step: 'report'; upgrade: UpgradeSummary }
  /** The garden is open and there is nothing more to say. */
  | { step: 'done' }

/**
 * What the dialogs do after an attempt.
 *
 * `asked` is whether that attempt carried the person's agreement to upgrade.
 * A failure stays on the dialog it happened on, so a wrong passphrase is shown
 * where the passphrase is typed and a failed upgrade where it was agreed to.
 * A finished upgrade is only reported when there is something the person
 * should know: files that could not be read, or work left over.
 *
 * @example
 * afterAttempt(false, { status: 'upgrade-required' })           // { step: 'upgrade', error: null }
 * afterAttempt(true, { status: 'unlocked', upgrade: NO_UPGRADE }) // { step: 'done' }
 */
export function afterAttempt(asked: boolean, outcome: UnlockOutcome): UnlockStep {
  switch (outcome.status) {
    case 'upgrade-required':
      return {
        step: 'upgrade',
        // Agreeing and still being told to upgrade means it did not happen.
        error: asked ? 'The upgrade did not complete. Nothing was opened; try again.' : null,
      }
    case 'failed':
      return { step: asked ? 'upgrade' : 'passphrase', error: outcome.message }
    case 'unlocked': {
      const { unreadable, pending } = outcome.upgrade
      return unreadable.length > 0 || pending
        ? { step: 'report', upgrade: outcome.upgrade }
        : { step: 'done' }
    }
  }
}

/**
 * Ask the server to unlock a garden; `upgrade` carries the person's agreement
 * to upgrade its encryption if it needs that.
 *
 * Raw fetch, not the api helper: this endpoint answers a wrong passphrase with
 * 401, which has nothing to do with the proxy session, so it must not go
 * through the auth-expiry check. A network failure is an outcome like any
 * other rather than a throw, so callers have one shape to handle.
 */
export async function requestUnlock(
  id: string,
  passphrase: string,
  upgrade: boolean
): Promise<UnlockOutcome> {
  try {
    const res = await fetch('/api/v1/gardens/unlock', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(upgrade ? { id, passphrase, upgrade: true } : { id, passphrase }),
    })
    return unlockOutcome(res.status, await res.json().catch(() => null))
  } catch (err) {
    return {
      status: 'failed',
      message: err instanceof Error ? err.message : 'Failed to unlock garden',
    }
  }
}
