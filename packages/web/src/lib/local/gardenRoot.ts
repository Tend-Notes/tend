// SPDX-License-Identifier: MIT WITH Commons-Clause
//
// The gardens root: one folder the user picks, inside which every local garden
// lives as a subdirectory.
//
// Why a single root rather than a handle per garden:
//
//   - Confinement. The web platform never tells a page where a folder is —
//     `handle.name` is a bare leaf name, there is no path and no parent
//     traversal — so "is this folder under ~ / under Documents?" is not a
//     question Tend can answer, let alone enforce. What it *can* enforce is
//     containment relative to a handle it already holds: every garden is
//     created with `root.getDirectoryHandle(id, {create: true})`, so a garden
//     can only ever be a child of the folder the user chose. `root.resolve()`
//     re-checks that for any handle handed back later.
//   - Permissions. One grant covers every garden, so reconnecting after a
//     browser restart is a single prompt rather than one per garden.
//
// The trade-off, which is real: you cannot point a garden at an arbitrary
// existing folder elsewhere on the disk. Gardens live where the root lives.

import { LocalFolderStore } from './LocalFolderStore'
import { gardenIdFromName, type LocalGarden, type RegistryStore } from './registry'
import { loadWasm } from '../wasm'
import type { UpgradeSummary } from '../gardenUnlock'

/** Nothing usable: no picker (not Chromium), or the user dismissed it. */
export class RootUnavailableError extends Error {
  constructor(message: string, readonly cause?: unknown) {
    super(message)
    this.name = 'RootUnavailableError'
  }
}

/** Whether this browser can do local gardens at all. */
export function isSupported(): boolean {
  return typeof window !== 'undefined' && typeof window.showDirectoryPicker === 'function'
}

/**
 * Ask the user for the gardens root. MUST be called from a user gesture.
 *
 * `startIn: 'documents'` only positions the dialog — the platform has no way to
 * constrain where the user goes from there, so this is a nudge, not a boundary.
 */
export async function pickGardensRoot(): Promise<FileSystemDirectoryHandle> {
  if (!isSupported()) {
    throw new RootUnavailableError(
      'This browser cannot open local folders. Local gardens need a Chromium browser such as Edge.'
    )
  }
  try {
    return await window.showDirectoryPicker!({
      id: 'tend-gardens',
      mode: 'readwrite',
      startIn: 'documents',
    })
  } catch (e) {
    // An AbortError is the user closing the dialog, which is not a failure.
    if (e instanceof Error && e.name === 'AbortError') {
      throw new RootUnavailableError('No folder chosen', e)
    }
    throw new RootUnavailableError('Could not open the folder picker', e)
  }
}

/**
 * Is `handle` inside `root`? The only containment question the platform can
 * answer, and the reason the root exists.
 */
export async function isInsideRoot(
  root: FileSystemDirectoryHandle,
  handle: FileSystemHandle
): Promise<boolean> {
  try {
    const path = await root.resolve(handle)
    return path !== null
  } catch {
    return false
  }
}

/** The permission state of the root, which covers every garden under it. */
export async function rootPermission(
  root: FileSystemDirectoryHandle
): Promise<FileSystemPermissionState> {
  return new LocalFolderStore(root).permission()
}

/**
 * Re-grant access to the root. MUST be called from a user gesture: this is the
 * "Reconnect <folder>" button, not something that can happen on load.
 */
export async function reconnectRoot(root: FileSystemDirectoryHandle): Promise<boolean> {
  return new LocalFolderStore(root).ensurePermission()
}

/** What the UI needs to know about the root before it can do anything. */
export type RootStatus =
  | { state: 'unsupported' }
  | { state: 'none' }
  | { state: 'needs-permission'; folderName: string }
  | { state: 'missing'; folderName: string }
  | { state: 'ready'; folderName: string; root: FileSystemDirectoryHandle }

/**
 * Where things stand on load, without prompting for anything.
 *
 * A saved handle outlives both the permission grant (dropped on browser
 * restart) and the folder itself (the user can move or delete it), so those are
 * separate states with separate remedies: reconnect, or pick again.
 */
export async function rootStatus(registry: RegistryStore): Promise<RootStatus> {
  if (!isSupported()) return { state: 'unsupported' }

  const root = await registry.getRoot()
  if (!root) return { state: 'none' }

  const store = new LocalFolderStore(root)
  if ((await store.permission()) !== 'granted') {
    return { state: 'needs-permission', folderName: root.name }
  }
  if (!(await store.isAvailable())) {
    return { state: 'missing', folderName: root.name }
  }
  return { state: 'ready', folderName: root.name, root }
}

/** Directories every garden has, server-written or not. */
const GARDEN_DIRS = ['pages', 'journals', '.tend']

/**
 * Create a garden as a subdirectory of the root, and register it.
 *
 * For an encrypted garden the bootstrap matches the server's order exactly —
 * `.tend/encryption.verify` first, then the wrapped identity — because the
 * server checks the verify file before it will mint an identity, and a garden
 * written the other way round would be one the server refuses to open.
 *
 * The passphrase is used here and then dropped; it is never stored. The
 * returned identity is the caller's to hold in memory for the session.
 */
export async function createLocalGarden(
  registry: RegistryStore,
  root: FileSystemDirectoryHandle,
  options: { name: string; passphrase?: string }
): Promise<{ garden: LocalGarden; store: LocalFolderStore; identity?: string }> {
  const name = options.name.trim()
  if (!name) throw new Error('A garden needs a name')

  const existing = await registry.listGardens()
  const id = gardenIdFromName(name, existing.map((g) => g.id))

  // Created under the root, so containment holds by construction.
  const dir = await root.getDirectoryHandle(id, { create: true })
  const store = new LocalFolderStore(dir)
  for (const d of GARDEN_DIRS) await store.ensureDir(d)

  let identity: string | undefined
  if (options.passphrase) {
    const wasm = await loadWasm()
    // Verify file first — the server's own order (routes/gardens.rs, then
    // encrypted_fs.rs::load_or_create_identity).
    await store.write(
      '.tend/encryption.verify',
      wasm.encrypt_scrypt('tend-encryption-verification', options.passphrase)
    )
    identity = wasm.generate_identity()
    await store.write('.tend/identity.age', wasm.wrap_identity(identity, options.passphrase))
  }

  const garden: LocalGarden = {
    id,
    name,
    encrypted: !!options.passphrase,
    createdAt: new Date().toISOString(),
  }
  await registry.putGarden(garden)

  return { garden, store, identity }
}

/** Open a registered garden's folder. Null when its directory has gone. */
export async function openLocalGarden(
  root: FileSystemDirectoryHandle,
  garden: LocalGarden
): Promise<LocalFolderStore | null> {
  try {
    const dir = await root.getDirectoryHandle(garden.id, { create: false })
    return new LocalFolderStore(dir)
  } catch {
    // Deleted or renamed outside Tend; the caller offers to forget it.
    return null
  }
}

/**
 * Unlock an encrypted garden: unwrapping the stored identity *is* the
 * passphrase check, exactly as on the server.
 *
 * Returns the identity for the caller to keep in memory. Nothing here is
 * persisted — not the passphrase, not the unwrapped key.
 */
export async function unlockLocalGarden(
  store: LocalFolderStore,
  passphrase: string
): Promise<string> {
  const wrapped = await store.read(IDENTITY_PATH)
  if (!wrapped) throw new Error('This garden has no identity file; it may not be encrypted')

  const wasm = await loadWasm()
  return wasm.unwrap_identity(wrapped.bytes, passphrase)
}

// --- upgrading a garden's encryption -----------------------------------------
//
// Concept inventory:
//   key file        `.tend/identity.age`: the garden's keys behind the
//                   passphrase. One line for a post-quantum key; a garden made
//                   before Tend used those has one X25519 key instead.
//   upgrade marker  `.tend/upgrade.pending`: there from the moment an upgrade
//                   starts until every readable file has been rewritten.
//   localGardenNeedsUpgrade   (store, unlocked keys) -> must it be upgraded?
//   upgradeLocalGarden        do it: add a post-quantum key, rewrite the files
//
// The same two steps, the same files and the same marker as the server's
// `EncryptedFileManager::upgrade_keys` / `upgrade_files`, so a folder upgraded
// half-way by one can be finished by the other. The per-file work is the
// server's own code, through the wasm bridge's `reencrypt`.

/** The passphrase-wrapped key file. */
const IDENTITY_PATH = '.tend/identity.age'

/** Present while an upgrade is unfinished. Its contents do not matter. */
const UPGRADE_MARKER = '.tend/upgrade.pending'

/**
 * Whether an unlocked garden must be upgraded before it is opened: it has only
 * its old X25519 key, or an earlier upgrade was interrupted before every file
 * was rewritten.
 *
 * @example
 * // A garden created today: a post-quantum key, no marker.
 * await localGardenNeedsUpgrade(store, identity) // false
 */
export async function localGardenNeedsUpgrade(
  store: LocalFolderStore,
  identity: string
): Promise<boolean> {
  const wasm = await loadWasm()
  return wasm.identity_needs_upgrade(identity) || (await store.exists(UPGRADE_MARKER))
}

/**
 * Upgrade an encrypted garden to a post-quantum key, in place.
 *
 * 1. The marker goes down first, so a crash at any later point leaves a garden
 *    that still asks to be upgraded rather than one that looks finished.
 * 2. A post-quantum key is added to the key file. The old key stays on a
 *    second line, for reading files not yet rewritten and old copies of them.
 * 3. Every `.age` file in the garden not already post-quantum is re-encrypted.
 *    A file no key opens is left untouched and reported, and does not stop the
 *    rest. `rewriteElsewhere` is handed the same per-file step for anything
 *    sealed to this garden's key outside its folder (unsaved drafts).
 * 4. The marker is removed.
 *
 * Re-runnable: each step recognizes work already done, so running it again
 * after an interruption finishes the job. A wrong passphrase, or the folder
 * becoming unavailable, throws; whatever was rewritten stays rewritten, every
 * file still opens, and the marker remains.
 *
 * Cost: one read of every `.age` file and one write of each that needed
 * rewriting — O(total bytes), one file in memory at a time. No scrypt runs per
 * file, so a garden of thousands of notes takes seconds.
 *
 * Returns the upgraded keys, for the caller to hold as the session's identity.
 */
export async function upgradeLocalGarden(
  store: LocalFolderStore,
  passphrase: string,
  rewriteElsewhere?: (reencrypt: (sealed: Uint8Array) => Uint8Array | undefined) => Promise<void>
): Promise<{ identity: string; upgrade: UpgradeSummary }> {
  const wasm = await loadWasm()
  // Also the passphrase check: nothing is written if this throws.
  const before = await unlockLocalGarden(store, passphrase)

  await store.write(UPGRADE_MARKER, new Uint8Array())
  const identity = wasm.upgrade_identity(before)
  if (identity !== before) {
    await store.write(IDENTITY_PATH, wasm.wrap_identity(identity, passphrase))
  }
  if (wasm.identity_needs_upgrade(identity)) {
    throw new Error('The upgrade did not produce a post-quantum key')
  }

  const reencrypt = (sealed: Uint8Array) => wasm.reencrypt(sealed, identity)
  let rewritten = 0
  const unreadable: string[] = []
  for (const path of await store.listFiles('')) {
    // Not the key file, which is passphrase-wrapped by design; not git's own
    // files, should the folder also be a repository.
    if (!path.endsWith('.age') || path === IDENTITY_PATH || path.startsWith('.git/')) continue
    const file = await store.read(path)
    if (!file) continue
    let sealed: Uint8Array | undefined
    try {
      sealed = reencrypt(file.bytes)
    } catch {
      unreadable.push(path)
      continue
    }
    if (sealed) {
      await store.write(path, sealed)
      rewritten += 1
    }
  }
  await rewriteElsewhere?.(reencrypt)

  await store.delete(UPGRADE_MARKER)
  return { identity, upgrade: { rewritten, unreadable: unreadable.sort(), pending: false } }
}

/**
 * Forget a garden: it leaves Tend's list, and its files are left exactly where
 * they are. Deleting someone's notes is never a side effect of tidying a list.
 */
export async function forgetLocalGarden(registry: RegistryStore, id: string): Promise<void> {
  await registry.removeGarden(id)
}
