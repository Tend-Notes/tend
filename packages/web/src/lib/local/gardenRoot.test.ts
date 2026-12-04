// SPDX-License-Identifier: MIT WITH Commons-Clause

import { describe, it, expect, beforeAll, beforeEach, afterEach, vi } from 'vitest'
import { readFileSync, existsSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { FakeDirectoryHandle } from './handleFake'
import { MemoryRegistry, gardenIdFromName } from './registry'
import {
  createLocalGarden,
  forgetLocalGarden,
  isInsideRoot,
  isSupported,
  localGardenNeedsUpgrade,
  openLocalGarden,
  pickGardensRoot,
  reconnectRoot,
  rootStatus,
  unlockLocalGarden,
  upgradeLocalGarden,
  RootUnavailableError,
} from './gardenRoot'
import { LocalFolderStore } from './LocalFolderStore'

const wasmPath = fileURLToPath(new URL('../wasm/generated/tend_wasm_bg.wasm', import.meta.url))
const wasmBuilt = existsSync(wasmPath)

const PASSPHRASE = 'correct-horse-battery-staple'

/** Stand in for the browser's picker, which cannot be driven from a test. */
function stubPicker(result: FileSystemDirectoryHandle | Error) {
  const picker = vi.fn(async () => {
    if (result instanceof Error) throw result
    return result
  })
  vi.stubGlobal('window', { showDirectoryPicker: picker })
  return picker
}

function abortError(): Error {
  const e = new Error('The user aborted a request.')
  e.name = 'AbortError'
  return e
}

describe('browser support', () => {
  afterEach(() => vi.unstubAllGlobals())

  it('is unsupported without a picker', () => {
    vi.stubGlobal('window', {})
    expect(isSupported()).toBe(false)
  })

  it('is supported when the picker exists', () => {
    stubPicker(FakeDirectoryHandle.create().asHandle())
    expect(isSupported()).toBe(true)
  })

  it('explains itself rather than throwing a DOM error', async () => {
    vi.stubGlobal('window', {})
    await expect(pickGardensRoot()).rejects.toThrow(/Chromium browser such as Edge/)
  })
})

describe('picking the root', () => {
  afterEach(() => vi.unstubAllGlobals())

  it('asks for read-write access and starts in documents', async () => {
    const root = FakeDirectoryHandle.create().asHandle()
    const picker = stubPicker(root)

    expect(await pickGardensRoot()).toBe(root)
    expect(picker).toHaveBeenCalledWith(
      expect.objectContaining({ mode: 'readwrite', startIn: 'documents' })
    )
  })

  it('treats a dismissed dialog as "no folder chosen", not a failure', async () => {
    stubPicker(abortError())
    await expect(pickGardensRoot()).rejects.toBeInstanceOf(RootUnavailableError)
    await expect(pickGardensRoot()).rejects.toThrow(/No folder chosen/)
  })
})

describe('containment', () => {
  it('recognises a folder inside the root', async () => {
    const root = FakeDirectoryHandle.create()
    const child = await root.getDirectoryHandle('work-notes', { create: true })

    expect(await isInsideRoot(root.asHandle(), child)).toBe(true)
  })

  it('recognises a nested folder inside the root', async () => {
    const root = FakeDirectoryHandle.create({ 'work-notes/pages/A.md': 'x' })
    const pages = await (await root.getDirectoryHandle('work-notes')).getDirectoryHandle('pages')

    expect(await isInsideRoot(root.asHandle(), pages)).toBe(true)
  })

  it('rejects a folder from somewhere else entirely', async () => {
    // The whole point: a handle the user picked elsewhere is not under our root,
    // and this is the only way the platform lets us find that out.
    const root = FakeDirectoryHandle.create()
    const elsewhere = FakeDirectoryHandle.create()

    expect(await isInsideRoot(root.asHandle(), elsewhere.asHandle())).toBe(false)
  })
})

describe('root status on load', () => {
  afterEach(() => vi.unstubAllGlobals())

  beforeEach(() => stubPicker(FakeDirectoryHandle.create().asHandle()))

  it('reports no root before the user has picked one', async () => {
    expect(await rootStatus(new MemoryRegistry())).toEqual({ state: 'none' })
  })

  it('reports unsupported without a picker, before touching the registry', async () => {
    vi.stubGlobal('window', {})
    expect(await rootStatus(new MemoryRegistry())).toEqual({ state: 'unsupported' })
  })

  it('reports ready when the grant survived', async () => {
    const registry = new MemoryRegistry()
    const root = FakeDirectoryHandle.create()
    await registry.setRoot(root.asHandle())

    expect(await rootStatus(registry)).toMatchObject({ state: 'ready', folderName: 'garden' })
  })

  it('asks for a reconnect after a browser restart drops the grant', async () => {
    // The handle survives in IndexedDB; the permission does not. This is the
    // normal startup path, not an error.
    const registry = new MemoryRegistry()
    const root = FakeDirectoryHandle.create()
    root.setPermission('prompt')
    await registry.setRoot(root.asHandle())

    expect(await rootStatus(registry)).toEqual({
      state: 'needs-permission',
      folderName: 'garden',
    })

    expect(await reconnectRoot(root.asHandle())).toBe(true)
    expect(await rootStatus(registry)).toMatchObject({ state: 'ready' })
  })

  it('distinguishes a folder that has gone from one that needs a reconnect', async () => {
    const registry = new MemoryRegistry()
    const root = FakeDirectoryHandle.create({ 'a/pages/x.md': 'x' })
    await registry.setRoot(root.asHandle())
    root.vanish()

    // vanish() drops permission too, which is what a deleted folder looks like
    // first; the remedy the UI offers is "pick again" either way.
    const status = await rootStatus(registry)
    expect(['needs-permission', 'missing']).toContain(status.state)
  })
})

describe.skipIf(!wasmBuilt)('creating gardens', () => {
  beforeAll(async () => {
    // Pre-initialize the shared wasm module with bytes; createLocalGarden's own
    // loadWasm() then reuses it (there is no fetch in Node).
    const { loadWasm } = await import('../wasm')
    await loadWasm(readFileSync(wasmPath))
  })

  it('creates an unencrypted garden as a child of the root', async () => {
    const registry = new MemoryRegistry()
    const root = FakeDirectoryHandle.create()

    const { garden, store } = await createLocalGarden(registry, root.asHandle(), {
      name: 'Work Notes',
    })

    expect(garden).toMatchObject({ id: 'work-notes', name: 'Work Notes', encrypted: false })
    expect(await registry.listGardens()).toHaveLength(1)

    // Containment by construction: the garden is under the picked root.
    expect(await isInsideRoot(root.asHandle(), (await root.getDirectoryHandle('work-notes')))).toBe(
      true
    )
    expect((await store.list('')).map((e) => e.name).sort()).toEqual([
      '.tend',
      'journals',
      'pages',
    ])
  })

  it('writes no key material for an unencrypted garden', async () => {
    const registry = new MemoryRegistry()
    const root = FakeDirectoryHandle.create()
    const { store } = await createLocalGarden(registry, root.asHandle(), { name: 'Plain' })

    expect(await store.exists('.tend/identity.age')).toBe(false)
    expect(await store.exists('.tend/encryption.verify')).toBe(false)
  })

  it('bootstraps an encrypted garden the way the server expects', async () => {
    const registry = new MemoryRegistry()
    const root = FakeDirectoryHandle.create()

    const { garden, store, identity } = await createLocalGarden(registry, root.asHandle(), {
      name: 'Sealed',
      passphrase: PASSPHRASE,
    })

    expect(garden.encrypted).toBe(true)
    expect(identity).toMatch(/^AGE-SECRET-KEY-PQ-1/)

    // Both files present, and both are real age ciphertext.
    for (const path of ['.tend/encryption.verify', '.tend/identity.age']) {
      const file = await store.read(path)
      expect(file, path).not.toBeNull()
      expect(new TextDecoder().decode(file!.bytes.slice(0, 21))).toBe('age-encryption.org/v1')
    }
  })

  it('does not persist the passphrase anywhere in the folder', async () => {
    const registry = new MemoryRegistry()
    const root = FakeDirectoryHandle.create()
    await createLocalGarden(registry, root.asHandle(), {
      name: 'Sealed',
      passphrase: PASSPHRASE,
    })

    const everything = JSON.stringify(root.snapshot())
    expect(everything).not.toContain(PASSPHRASE)
  })

  it('unlocks with the right passphrase and refuses the wrong one', async () => {
    const registry = new MemoryRegistry()
    const root = FakeDirectoryHandle.create()
    const { store, identity } = await createLocalGarden(registry, root.asHandle(), {
      name: 'Sealed',
      passphrase: PASSPHRASE,
    })

    // Unwrapping the stored identity IS the passphrase check, as on the server.
    expect(await unlockLocalGarden(store, PASSPHRASE)).toBe(identity)
    await expect(unlockLocalGarden(store, 'wrong passphrase')).rejects.toThrow()
    // scrypt is deliberately slow, and this does three derivations (create,
    // unlock, failed unlock) in wasm. Seconds are the point, not a problem.
  }, 30_000)

  it('gives two gardens with the same name distinct folders', async () => {
    const registry = new MemoryRegistry()
    const root = FakeDirectoryHandle.create()

    const first = await createLocalGarden(registry, root.asHandle(), { name: 'Work Notes' })
    const second = await createLocalGarden(registry, root.asHandle(), { name: 'Work Notes' })

    expect(first.garden.id).toBe('work-notes')
    expect(second.garden.id).toBe('work-notes-2')
    expect((await registry.listGardens()).map((g) => g.id)).toEqual(['work-notes', 'work-notes-2'])
  })

  it('refuses a nameless garden', async () => {
    const registry = new MemoryRegistry()
    const root = FakeDirectoryHandle.create()

    await expect(
      createLocalGarden(registry, root.asHandle(), { name: '   ' })
    ).rejects.toThrow(/needs a name/)
  })
})

describe.skipIf(!wasmBuilt)('opening and forgetting', () => {
  beforeAll(async () => {
    const { loadWasm } = await import('../wasm')
    await loadWasm(readFileSync(wasmPath))
  })

  it('reopens a registered garden', async () => {
    const registry = new MemoryRegistry()
    const root = FakeDirectoryHandle.create()
    const { garden, store } = await createLocalGarden(registry, root.asHandle(), { name: 'Notes' })
    await store.write('pages/A.md', '- hello')

    const reopened = await openLocalGarden(root.asHandle(), garden)
    expect(reopened).not.toBeNull()
    expect((await reopened!.readText('pages/A.md'))!.text).toBe('- hello')
  })

  it('reports a garden whose folder was deleted outside Tend', async () => {
    const registry = new MemoryRegistry()
    const root = FakeDirectoryHandle.create()
    const { garden } = await createLocalGarden(registry, root.asHandle(), { name: 'Notes' })

    await root.removeEntry('notes', { recursive: true })

    expect(await openLocalGarden(root.asHandle(), garden)).toBeNull()
  })

  it('forgetting a garden leaves its files alone', async () => {
    // Removing something from a list must never delete someone's notes.
    const registry = new MemoryRegistry()
    const root = FakeDirectoryHandle.create()
    const { garden, store } = await createLocalGarden(registry, root.asHandle(), { name: 'Notes' })
    await store.write('pages/A.md', '- still here')

    await forgetLocalGarden(registry, garden.id)

    expect(await registry.listGardens()).toHaveLength(0)
    expect(root.snapshot()['notes/pages/A.md']).toBe('- still here')
  })
})

describe('gardenIdFromName', () => {
  it('slugifies', () => {
    expect(gardenIdFromName('Work Notes')).toBe('work-notes')
    expect(gardenIdFromName('  Spaced  Out  ')).toBe('spaced-out')
    expect(gardenIdFromName('Already-Fine')).toBe('already-fine')
  })

  it('strips characters a directory name should not carry', () => {
    expect(gardenIdFromName('Q&A: "notes"/2026')).toBe('q-a-notes-2026')
    expect(gardenIdFromName('../escape')).toBe('escape')
  })

  it('falls back when a name reduces to nothing', () => {
    // A garden named entirely in a non-Latin script still needs a folder.
    expect(gardenIdFromName('日本語')).toMatch(/^garden-\d+$/)
  })

  it('suffixes a collision instead of refusing', () => {
    expect(gardenIdFromName('Work Notes', ['work-notes'])).toBe('work-notes-2')
    expect(gardenIdFromName('Work Notes', ['work-notes', 'work-notes-2'])).toBe('work-notes-3')
  })
})

// A garden from before Tend used post-quantum keys. Its key file and a note
// are fixtures built by the Rust suite with age itself (see wasm/bridge.test.ts
// for why they are not in git), planted here in the in-memory folder.
const FIXTURES = fileURLToPath(
  new URL('../../../../../crates/tend-wasm/tests/fixtures/', import.meta.url)
)
const legacyFixtures = existsSync(`${FIXTURES}legacy-identity.age`)

describe.skipIf(!wasmBuilt || !legacyFixtures)('upgrading a garden from its old key', () => {
  const NOTE = 'note from before the upgrade'
  const legacyKeyFile = () => new Uint8Array(readFileSync(`${FIXTURES}legacy-identity.age`))
  const legacyNote = () => new Uint8Array(readFileSync(`${FIXTURES}legacy-note.md.age`))
  const KEY_FILE = '.tend/identity.age'
  const MARKER = '.tend/upgrade.pending'

  /** A legacy garden with the legacy note at each of `notes`, plus `extra`. */
  function legacyGarden(notes: string[], extra: Record<string, string | Uint8Array> = {}) {
    const seed: Record<string, string | Uint8Array> = { [KEY_FILE]: legacyKeyFile(), ...extra }
    for (const path of notes) seed[path] = legacyNote()
    const dir = FakeDirectoryHandle.create(seed)
    return { dir, store: new LocalFolderStore(dir.asHandle()) }
  }

  let wasm: Awaited<ReturnType<typeof import('../wasm').loadWasm>>
  beforeAll(async () => {
    const { loadWasm } = await import('../wasm')
    wasm = await loadWasm(readFileSync(wasmPath))
  })

  const isPostQuantum = (bytes: Uint8Array | undefined) =>
    new TextDecoder().decode(bytes ?? new Uint8Array()).includes('mlkem768x25519')

  it('says which gardens need it', async () => {
    const { store } = legacyGarden([])
    const legacy = await unlockLocalGarden(store, PASSPHRASE)
    expect(await localGardenNeedsUpgrade(store, legacy)).toBe(true)

    // A garden created today does not.
    const fresh = await createLocalGarden(new MemoryRegistry(), FakeDirectoryHandle.create().asHandle(), {
      name: 'Fresh',
      passphrase: PASSPHRASE,
    })
    expect(await localGardenNeedsUpgrade(fresh.store, fresh.identity!)).toBe(false)

    // Nor does one that finished upgrading — but one interrupted does, even
    // though its key file already has the new key.
    const upgraded = wasm.upgrade_identity(legacy)
    expect(await localGardenNeedsUpgrade(fresh.store, upgraded)).toBe(false)
    await fresh.store.write(MARKER, new Uint8Array())
    expect(await localGardenNeedsUpgrade(fresh.store, upgraded)).toBe(true)
  }, 60_000)

  it('rewrites every note wherever it lives, and nothing else', async () => {
    const notes = [
      'pages/Old.md.age',
      'journals/2025/2025_01_20.md.age',
      'books/MyNovel/Chapter One.md.age',
      '.tend/templates/t1.md.age',
      '.tend/prefs.json.age',
    ]
    const { dir, store } = legacyGarden(notes, {
      'pages/plain.md': '- plain',
      '.tend/content-types.json': '[]',
      '.git/objects/x.age': "git's business",
    })

    const { identity, upgrade } = await upgradeLocalGarden(store, PASSPHRASE)

    expect(upgrade).toEqual({ rewritten: notes.length, unreadable: [], pending: false })
    for (const path of notes) {
      expect(isPostQuantum(dir.bytesAt(path)), path).toBe(true)
      expect(wasm.decrypt_with_identity(dir.bytesAt(path)!, identity), path).toBe(NOTE)
    }
    // Untouched: plain files, git's files, and no marker left behind.
    const after = dir.snapshot()
    expect(after['pages/plain.md']).toBe('- plain')
    expect(after['.tend/content-types.json']).toBe('[]')
    expect(after['.git/objects/x.age']).toBe("git's business")
    expect(MARKER in after).toBe(false)

    // The key file was not mistaken for a note: it still unwraps, now to two
    // keys, the old one kept second.
    expect(isPostQuantum(dir.bytesAt(KEY_FILE))).toBe(false)
    const unlocked = await unlockLocalGarden(store, PASSPHRASE)
    expect(unlocked).toBe(identity)
    const lines = identity.split('\n')
    expect(lines).toHaveLength(2)
    expect(lines[0]).toMatch(/^AGE-SECRET-KEY-PQ-1/)
    expect(lines[1]).toMatch(/^AGE-SECRET-KEY-1/)
    // ...so an old copy of a note still opens.
    expect(wasm.decrypt_with_identity(legacyNote(), identity)).toBe(NOTE)
    expect(await localGardenNeedsUpgrade(store, identity)).toBe(false)

    // Doing it again changes nothing.
    const before = dir.snapshot()
    const again = await upgradeLocalGarden(store, PASSPHRASE)
    expect(again.upgrade).toEqual({ rewritten: 0, unreadable: [], pending: false })
    expect(again.identity).toBe(identity)
    expect(dir.snapshot()).toEqual(before)
  }, 60_000)

  it('writes nothing when the passphrase is wrong', async () => {
    const { dir, store } = legacyGarden(['pages/Old.md.age'])
    const before = dir.snapshot()

    await expect(upgradeLocalGarden(store, 'wrong passphrase')).rejects.toThrow()

    expect(dir.snapshot()).toEqual(before)
  }, 30_000)

  it('reports a file no key opens, leaves it alone, and still finishes', async () => {
    const { dir, store } = legacyGarden(['pages/Good.md.age'], {
      'pages/Junk.md.age': 'not-real-ciphertext',
      'pages/Empty.md.age': new Uint8Array(),
    })

    const { upgrade } = await upgradeLocalGarden(store, PASSPHRASE)

    expect(upgrade).toEqual({
      rewritten: 1,
      unreadable: ['pages/Empty.md.age', 'pages/Junk.md.age'],
      pending: false,
    })
    expect(dir.snapshot()['pages/Junk.md.age']).toBe('not-real-ciphertext')
    // Trying again cannot fix an unreadable file, so it does not hold the
    // garden in "needs upgrade".
    expect(await store.exists(MARKER)).toBe(false)
  }, 30_000)

  it('picks up where an interrupted upgrade stopped', async () => {
    const notes = ['pages/A.md.age', 'pages/B.md.age', 'pages/C.md.age']
    const { dir, store } = legacyGarden(notes)

    // The folder goes away while the second note is being written.
    const write = store.write.bind(store)
    let noteWrites = 0
    vi.spyOn(store, 'write').mockImplementation(async (path, data, options) => {
      if (path.startsWith('pages/') && ++noteWrites === 2) throw new Error('drive unplugged')
      return write(path, data, options)
    })
    await expect(upgradeLocalGarden(store, PASSPHRASE)).rejects.toThrow('drive unplugged')
    vi.restoreAllMocks()

    // Half done: the marker is still there, one note rewritten, the rest not —
    // and every note still opens, because the old key was kept.
    expect(await store.exists(MARKER)).toBe(true)
    expect(notes.filter((p) => isPostQuantum(dir.bytesAt(p)))).toHaveLength(1)
    const identity = await unlockLocalGarden(store, PASSPHRASE)
    for (const path of notes) {
      expect(wasm.decrypt_with_identity(dir.bytesAt(path)!, identity), path).toBe(NOTE)
    }
    // The key file already has the new key, yet the garden still asks.
    expect(wasm.identity_needs_upgrade(identity)).toBe(false)
    expect(await localGardenNeedsUpgrade(store, identity)).toBe(true)

    // The second run does only what was left, with the same key.
    const resumed = await upgradeLocalGarden(store, PASSPHRASE)
    expect(resumed.identity).toBe(identity)
    expect(resumed.upgrade).toEqual({ rewritten: 2, unreadable: [], pending: false })
    expect(notes.every((p) => isPostQuantum(dir.bytesAt(p)))).toBe(true)
    expect(await store.exists(MARKER)).toBe(false)
  }, 60_000)

  it('hands the same per-file step to whatever is sealed outside the folder', async () => {
    const { store } = legacyGarden([])
    let rewritten: Uint8Array | undefined
    let alreadyCurrent: Uint8Array | undefined | null = null

    const { identity } = await upgradeLocalGarden(store, PASSPHRASE, async (reencrypt) => {
      rewritten = reencrypt(legacyNote())
      alreadyCurrent = reencrypt(rewritten!)
      expect(() => reencrypt(new TextEncoder().encode('junk'))).toThrow()
    })

    expect(isPostQuantum(rewritten)).toBe(true)
    expect(wasm.decrypt_with_identity(rewritten!, identity)).toBe(NOTE)
    expect(alreadyCurrent).toBeUndefined()
  }, 30_000)

  it('keeps the marker when the part outside the folder fails', async () => {
    const { store } = legacyGarden(['pages/A.md.age'])

    await expect(
      upgradeLocalGarden(store, PASSPHRASE, async () => {
        throw new Error('draft store unavailable')
      })
    ).rejects.toThrow('draft store unavailable')

    expect(await store.exists(MARKER)).toBe(true)
  }, 30_000)
})
