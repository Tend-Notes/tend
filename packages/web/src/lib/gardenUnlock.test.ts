// SPDX-License-Identifier: MIT WITH Commons-Clause

import { afterEach, describe, expect, it, vi } from 'vitest'
import {
  NO_UPGRADE,
  afterAttempt,
  requestUnlock,
  unlockOutcome,
  type UnlockOutcome,
  type UnlockStep,
  type UpgradeSummary,
} from './gardenUnlock'

const upgraded = (over: Partial<UpgradeSummary> = {}): UpgradeSummary => ({ ...NO_UPGRADE, ...over })
const unlocked = (over: Partial<UpgradeSummary> = {}): UnlockOutcome => ({
  status: 'unlocked',
  upgrade: upgraded(over),
})

describe('unlockOutcome', () => {
  const failed = (message: string): UnlockOutcome => ({ status: 'failed', message })
  const table: [string, number, unknown, UnlockOutcome][] = [
    // normal
    ['a plain unlock', 200, { active: 'g', message: 'ok' }, unlocked()],
    [
      'an unlock that upgraded',
      200,
      { upgrade: { rewritten: 12, unreadable: [], pending: false } },
      unlocked({ rewritten: 12 }),
    ],
    [
      'an upgrade with unreadable files',
      200,
      { upgrade: { rewritten: 3, unreadable: ['pages/Junk.md.age'], pending: false } },
      unlocked({ rewritten: 3, unreadable: ['pages/Junk.md.age'] }),
    ],
    ['an upgrade left pending', 200, { upgrade: { rewritten: 0, unreadable: [], pending: true } }, unlocked({ pending: true })],
    ['upgrade required', 409, { code: 'UPGRADE_REQUIRED', gardenId: 'g' }, { status: 'upgrade-required' }],
    ['a wrong passphrase', 401, { error: 'Invalid passphrase' }, failed('Invalid passphrase')],
    ['a server error with a message', 500, { error: 'disk on fire' }, failed('disk on fire')],
    // boundary
    ['an older server, no upgrade field', 200, {}, unlocked()],
    ['201 is success too', 201, {}, unlocked()],
    ['a 409 that is some other conflict', 409, { code: 'VERSION_CONFLICT', error: 'stale' }, failed('stale')],
    ['a 401 whatever the body says', 401, { error: 'session expired' }, failed('Invalid passphrase')],
    // degenerate
    ['no body at all', 500, null, failed('Failed to unlock garden')],
    ['a body that is not an object', 502, 'Bad Gateway', failed('Failed to unlock garden')],
    ['an empty error string', 500, { error: '' }, failed('Failed to unlock garden')],
    ['a success with a null body', 200, null, unlocked()],
    [
      'a malformed upgrade field',
      200,
      { upgrade: { rewritten: 'many', unreadable: 'none', pending: 'yes' } },
      unlocked(),
    ],
    ['a 409 with no body', 409, null, failed('Failed to unlock garden')],
  ]

  it.each(table)('%s', (_name, status, body, expected) => {
    expect(unlockOutcome(status, body)).toEqual(expected)
  })
})

describe('afterAttempt', () => {
  const required: UnlockOutcome = { status: 'upgrade-required' }
  const wrong: UnlockOutcome = { status: 'failed', message: 'Invalid passphrase' }
  const table: [string, boolean, UnlockOutcome, UnlockStep][] = [
    // normal: the two-attempt sequence for a legacy garden
    ['passphrase accepted, upgrade needed', false, required, { step: 'upgrade', error: null }],
    ['upgrade agreed and done', true, unlocked({ rewritten: 40 }), { step: 'done' }],
    // normal: a garden that needs no upgrade
    ['a plain unlock', false, unlocked(), { step: 'done' }],
    ['a wrong passphrase', false, wrong, { step: 'passphrase', error: 'Invalid passphrase' }],
    // boundary: an upgrade with something to say
    [
      'unreadable files are reported',
      true,
      unlocked({ rewritten: 2, unreadable: ['a.md.age'] }),
      { step: 'report', upgrade: upgraded({ rewritten: 2, unreadable: ['a.md.age'] }) },
    ],
    [
      'leftover work is reported',
      true,
      unlocked({ pending: true }),
      { step: 'report', upgrade: upgraded({ pending: true }) },
    ],
    [
      'a resumed upgrade that reports without having been asked',
      false,
      unlocked({ unreadable: ['a.md.age'] }),
      { step: 'report', upgrade: upgraded({ unreadable: ['a.md.age'] }) },
    ],
    // degenerate: failures stay on the dialog they happened on
    [
      'the upgrade itself fails',
      true,
      { status: 'failed', message: 'disk full' },
      { step: 'upgrade', error: 'disk full' },
    ],
    [
      'agreed, and still told to upgrade',
      true,
      required,
      { step: 'upgrade', error: 'The upgrade did not complete. Nothing was opened; try again.' },
    ],
  ]

  it.each(table)('%s', (_name, asked, outcome, expected) => {
    expect(afterAttempt(asked, outcome)).toEqual(expected)
  })
})

describe('requestUnlock', () => {
  afterEach(() => vi.unstubAllGlobals())

  const respond = (status: number, body: unknown) =>
    vi.fn(
      async (_url: string, _init?: RequestInit) => ({ status, json: async () => body }) as Response
    )

  it('sends the upgrade flag only when the person agreed', async () => {
    const fetch = respond(200, {})
    vi.stubGlobal('fetch', fetch)

    await requestUnlock('g1', 'pass', false)
    await requestUnlock('g1', 'pass', true)

    const bodies = fetch.mock.calls.map(([, init]) => JSON.parse(init?.body as string))
    expect(bodies).toEqual([
      { id: 'g1', passphrase: 'pass' },
      { id: 'g1', passphrase: 'pass', upgrade: true },
    ])
    expect(fetch.mock.calls[0][0]).toBe('/api/v1/gardens/unlock')
  })

  it('reads the answer the way unlockOutcome does', async () => {
    vi.stubGlobal('fetch', respond(409, { code: 'UPGRADE_REQUIRED' }))
    expect(await requestUnlock('g1', 'pass', false)).toEqual({ status: 'upgrade-required' })
  })

  it('turns a body that is not JSON into a failure, not a throw', async () => {
    const fetch = vi.fn(
      async () =>
        ({
          status: 502,
          json: async () => {
            throw new SyntaxError('Unexpected token <')
          },
        }) as unknown as Response
    )
    vi.stubGlobal('fetch', fetch)
    expect(await requestUnlock('g1', 'pass', false)).toEqual({
      status: 'failed',
      message: 'Failed to unlock garden',
    })
  })

  it('turns a network failure into a failure, not a throw', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => {
        throw new TypeError('Failed to fetch')
      })
    )
    expect(await requestUnlock('g1', 'pass', true)).toEqual({
      status: 'failed',
      message: 'Failed to fetch',
    })
  })
})
