// SPDX-License-Identifier: MIT WITH Commons-Clause
import { describe, it, expect } from 'vitest'
import { REAUTH_PATTERN, withReauthMarker, withoutReauthMarker } from './reauth'

const O = 'https://t.example'

describe('withReauthMarker', () => {
  const table: [string, string][] = [
    [`${O}/`, `${O}/?reauth=1`],                              // root
    [`${O}/p/x`, `${O}/p/x?reauth=1`],                        // plain path
    [`${O}/p/x?a=1`, `${O}/p/x?a=1&reauth=1`],                // existing query kept
    [`${O}/p/x#blk`, `${O}/p/x?reauth=1#blk`],                // hash kept
    [`${O}/p/x?reauth=1`, `${O}/p/x?reauth=1`],               // already marked: idempotent
  ]
  it.each(table)('%s -> %s', (input, expected) => {
    expect(withReauthMarker(input)).toBe(expected)
  })
})

describe('withoutReauthMarker', () => {
  const table: [string, string | null][] = [
    [`${O}/p/x?reauth=1`, `${O}/p/x`],
    [`${O}/p/x?a=1&reauth=1#blk`, `${O}/p/x?a=1#blk`],
    [`${O}/p/x?reauth=`, `${O}/p/x`],                         // empty value still a marker
    [`${O}/p/x`, null],                                       // no marker: leave history alone
    [`${O}/p/x?noreauth=1`, null],                            // lookalike name is not the marker
  ]
  it.each(table)('%s -> %s', (input, expected) => {
    expect(withoutReauthMarker(input)).toBe(expected)
  })
})

describe('REAUTH_PATTERN (service worker denylist)', () => {
  const table: [string, boolean][] = [
    ['/?reauth=1', true],
    ['/p/x?a=1&reauth=1', true],
    ['/p/x', false],
    ['/p/x?noreauth=1', false],
    ['/reauth=1', false],                                     // in the path, not the query
  ]
  it.each(table)('%s -> %s', (path, expected) => {
    expect(REAUTH_PATTERN.test(path)).toBe(expected)
  })

  it('matches whatever withReauthMarker produces', () => {
    const url = new URL(withReauthMarker(`${O}/p/x?a=1#b`))
    expect(REAUTH_PATTERN.test(url.pathname + url.search)).toBe(true)
  })
})
