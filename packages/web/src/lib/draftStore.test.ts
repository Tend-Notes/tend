// SPDX-License-Identifier: MIT WITH Commons-Clause
//
// Draft scoping and sealing.
//
// The IndexedDB wiring itself is exercised by the e2e check, which runs in a
// real browser and asserts that nothing readable is left at rest. What is
// tested here is the two decisions that wiring depends on: which garden a draft
// belongs to, and that an encrypted garden's drafts are no more readable at
// rest than its notes.

import { describe, it, expect, beforeEach, afterEach } from 'vitest'
import { readFileSync, existsSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { draftKey, draftScope, localDraftScope, sealedRewrites, type StoredDraft } from './draftStore'
import { resetBackendForTests, setActiveBackend } from './backend'

const wasmPath = fileURLToPath(new URL('./wasm/generated/tend_wasm_bg.wasm', import.meta.url))
const built = existsSync(wasmPath)

// Written by `cargo test -p tend-wasm`; see wasm/bridge.test.ts.
const FIXTURES = fileURLToPath(new URL('../../../../crates/tend-wasm/tests/fixtures/', import.meta.url))
const fixtures = existsSync(`${FIXTURES}legacy-identity.txt`)

describe('which drafts are rewritten when a garden changes key', () => {
  const bytes = (...b: number[]) => new Uint8Array(b)
  const record = (scope: string | undefined, page: string, sealed?: Uint8Array): StoredDraft => ({
    key: draftKey(scope ?? 'server', page),
    scope: scope as string,
    pageName: page,
    savedAt: 1,
    serverVersion: 'v',
    ...(sealed ? { sealed } : { blocks: [], rootBlocks: [] }),
  })
  // A stand-in for the garden's re-encryption: 1 -> rewritten to 9,
  // 2 -> already current (undefined), anything else -> no key opens it.
  const reencrypt = (sealed: Uint8Array) => {
    if (sealed[0] === 1) return bytes(9)
    if (sealed[0] === 2) return undefined
    throw new Error('no matching keys')
  }
  const mine = localDraftScope('mine')

  it('uses the same scope the open garden reports', () => {
    setActiveBackend({ kind: 'local', gardenId: 'mine' })
    expect(localDraftScope('mine')).toBe(draftScope())
    resetBackendForTests()
  })

  const table: [string, StoredDraft[], string[]][] = [
    // normal
    ['a sealed draft of this garden', [record(mine, 'A', bytes(1))], ['A']],
    [
      'only the ones that need it',
      [record(mine, 'A', bytes(1)), record(mine, 'B', bytes(2)), record(mine, 'C', bytes(1))],
      ['A', 'C'],
    ],
    // boundary: other gardens, and drafts that are not sealed
    ['another local garden', [record(localDraftScope('theirs'), 'A', bytes(1))], []],
    ['a server garden', [record('server', 'A', bytes(1))], []],
    ['a record from before scoping', [record(undefined, 'A', bytes(1))], []],
    ['a plain draft of this garden', [record(mine, 'A')], []],
    // degenerate
    ['a draft no key opens is left alone', [record(mine, 'A', bytes(7))], []],
    ['one unreadable draft does not stop the rest', [record(mine, 'A', bytes(7)), record(mine, 'B', bytes(1))], ['B']],
    ['no drafts at all', [], []],
  ]

  it.each(table)('%s', (_name, records, expectedPages) => {
    const out = sealedRewrites(records, mine, reencrypt)
    expect(out.map((r) => r.pageName)).toEqual(expectedPages)
    for (const r of out) {
      expect(r.sealed).toEqual(bytes(9))
      // Everything but the ciphertext is carried over untouched.
      const before = records.find((x) => x.key === r.key)!
      expect({ ...r, sealed: undefined }).toEqual({ ...before, sealed: undefined })
    }
  })

  it.skipIf(!built || !fixtures)('keeps a real sealed draft readable across a real upgrade', async () => {
    const { loadWasm } = await import('./wasm')
    const wasm = await loadWasm(readFileSync(wasmPath))
    const legacy = readFileSync(`${FIXTURES}legacy-identity.txt`, 'utf8').trim()
    // A draft sealed before the upgrade is an X25519 age file, exactly like the
    // legacy note fixture; its plaintext stands in for the draft's JSON.
    const sealedBefore = new Uint8Array(readFileSync(`${FIXTURES}legacy-note.md.age`))
    const upgraded = wasm.upgrade_identity(legacy)

    const [rewritten] = sealedRewrites([record(mine, 'A', sealedBefore)], mine, (sealed) =>
      wasm.reencrypt(sealed, upgraded)
    )

    expect(new TextDecoder().decode(rewritten.sealed!)).toContain('mlkem768x25519')
    expect(wasm.decrypt_with_identity(rewritten.sealed!, upgraded)).toBe('note from before the upgrade')
    // Run again, nothing is left to do.
    expect(sealedRewrites([rewritten], mine, (sealed) => wasm.reencrypt(sealed, upgraded))).toEqual([])
  })
})

describe('which garden a draft belongs to', () => {
  beforeEach(() => resetBackendForTests())
  afterEach(() => resetBackendForTests())

  it('separates two local gardens, and both from the server', () => {
    expect(draftScope()).toBe('server')

    setActiveBackend({ kind: 'local', gardenId: 'work' })
    expect(draftScope()).toBe('local:work')

    setActiveBackend({ kind: 'local', gardenId: 'personal' })
    expect(draftScope()).toBe('local:personal')

    setActiveBackend({ kind: 'demo' })
    expect(draftScope()).toBe('demo')
  })

  it('gives the same page name a different key per garden', () => {
    // The bug this closes: keyed on the page name alone, a draft for
    // "Shopping" in a local garden and one in a server garden were one record.
    const keys = new Set([
      draftKey('server', 'Shopping'),
      draftKey('local:work', 'Shopping'),
      draftKey('local:personal', 'Shopping'),
      draftKey('demo', 'Shopping'),
    ])
    expect(keys.size).toBe(4)
  })

  it('cannot be confused by a page name containing the separator character', () => {
    // The key joins on NUL, which a page name cannot contain — a filename
    // cannot either, and `validate_safe_name` rejects control characters.
    expect(draftKey('server', 'a')).not.toBe(draftKey('server', 'a\u0000b'))
  })
})

describe.skipIf(!built)('sealing a draft to the garden', () => {
  it('seals so that only the garden can read it back', async () => {
    const { loadWasm } = await import('./wasm')
    const wasm = await loadWasm(readFileSync(wasmPath))
    const { openWith, recipientOf, sealTo } = await import('./local/sealedJson')

    const identity = wasm.generate_identity()
    const recipient = await recipientOf(identity)

    const draft = {
      blocks: [{ uuid: 'u1', content: 'the thing I did not want on disk' }],
      rootBlocks: ['u1'],
    }
    const sealed = await sealTo(recipient, draft)

    // What is at rest is an age file, and the body is not in it.
    const asText = new TextDecoder().decode(sealed)
    expect(asText).toContain('age-encryption.org')
    expect(asText).not.toContain('did not want on disk')

    expect(await openWith(identity, sealed)).toEqual(draft)
  })

  it('cannot be opened by another garden', async () => {
    const { loadWasm } = await import('./wasm')
    const wasm = await loadWasm(readFileSync(wasmPath))
    const { openWith, recipientOf, sealTo } = await import('./local/sealedJson')

    const sealed = await sealTo(await recipientOf(wasm.generate_identity()), { a: 1 })
    await expect(openWith(wasm.generate_identity(), sealed)).rejects.toThrow()
  })

  it('needs no secret to seal, so a draft can be written any time the garden is open', async () => {
    // The recipient is a public key: this is what lets a draft be sealed
    // without a passphrase in hand, while still being unreadable at rest.
    const { loadWasm } = await import('./wasm')
    const wasm = await loadWasm(readFileSync(wasmPath))
    const { recipientOf, sealTo } = await import('./local/sealedJson')

    const recipient = await recipientOf(wasm.generate_identity())
    expect(recipient.startsWith('age1pq1')).toBe(true)
    await expect(sealTo(recipient, { a: 1 })).resolves.toBeInstanceOf(Uint8Array)
  })
})
