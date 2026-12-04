// SPDX-License-Identifier: MIT WITH Commons-Clause
//
// A local-folder garden, end to end, in a real browser.
//
// What only this check can prove: that the whole flow works through the real
// UI, with real IndexedDB, real wasm, and the real editor — and that after
// writing a note into an *encrypted* local garden, nothing readable is left at
// rest in the browser's own storage.
//
// `showDirectoryPicker` needs a user gesture on a real folder and cannot be
// driven from Playwright, so the directory handle is faked in the page. The
// fake is the File System Access API as `LocalFolderStore` uses it, and nothing
// more. Everything above it — the store, the bridge, the backend, the
// dispatcher, the sidebar — is the real thing.
//
// One thing is deliberately not covered here: reconnecting after a browser
// restart. A faked handle cannot be put in IndexedDB — structured clone does
// not carry methods — so the registry keeps it for the session instead, which
// is the same fallback a private window gets. That path is driven directly
// against the fake in localGardenStore.test.ts.

import { launch, APP, check, done } from './lib.mjs'
import { existsSync, readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

const PASSPHRASE = 'correct-horse-battery-staple'
const SECRET = 'the-quiet-part-nobody-should-see'

/**
 * An in-page File System Access directory, installed before the app loads.
 *
 * Plain JS on purpose: it has to run in the page, where the project's
 * TypeScript test double is not part of the bundle.
 */
const installFakeFileSystem = () => {
  const notFound = (name) => {
    const e = new Error(`${name} not found`)
    e.name = 'NotFoundError'
    return e
  }

  let clock = 1_700_000_000_000
  const tick = () => (clock += 1000)
  const observers = new Set()

  const makeDir = (name, prefix = '') => {
    const files = new Map()
    const dirs = new Map()
    const pathOf = (child) => (prefix ? `${prefix}/${child}` : child)

    const handle = {
      kind: 'directory',
      name,
      async getDirectoryHandle(child, options) {
        const existing = dirs.get(child)
        if (existing) return existing
        if (!options || !options.create) throw notFound(child)
        const made = makeDir(child, pathOf(child))
        dirs.set(child, made)
        return made
      },
      async getFileHandle(child, options) {
        if (!files.has(child)) {
          if (!options || !options.create) throw notFound(child)
          files.set(child, { bytes: new Uint8Array(), lastModified: tick() })
        }
        return {
          kind: 'file',
          name: child,
          async getFile() {
            const f = files.get(child)
            if (!f) throw notFound(child)
            return new File([f.bytes], child, { lastModified: f.lastModified })
          },
          async createWritable() {
            const chunks = []
            return {
              async write(data) {
                if (typeof data === 'string') chunks.push(new TextEncoder().encode(data))
                else if (data instanceof ArrayBuffer) chunks.push(new Uint8Array(data))
                else chunks.push(new Uint8Array(data))
              },
              async close() {
                const total = chunks.reduce((n, c) => n + c.length, 0)
                const bytes = new Uint8Array(total)
                let at = 0
                for (const c of chunks) {
                  bytes.set(c, at)
                  at += c.length
                }
                const existed = files.has(child) && files.get(child).bytes.length > 0
                files.set(child, { bytes, lastModified: tick() })
                for (const fn of observers) {
                  fn([
                    {
                      type: existed ? 'modified' : 'appeared',
                      relativePathComponents: pathOf(child).split('/'),
                    },
                  ])
                }
              },
              async abort() {
                chunks.length = 0
              },
            }
          },
        }
      },
      async removeEntry(child) {
        if (!files.delete(child)) dirs.delete(child)
      },
      async *entries() {
        for (const key of files.keys()) yield [key, { kind: 'file', name: key }]
        for (const [key, dir] of dirs) yield [key, dir]
      },
      async resolve() {
        return []
      },
      async queryPermission() {
        return 'granted'
      },
      async requestPermission() {
        return 'granted'
      },
      // Test-only: read the whole tree back out, as text.
      __snapshot(at = '') {
        const out = {}
        for (const [key, file] of files) {
          out[at + key] = new TextDecoder().decode(file.bytes)
        }
        for (const [key, dir] of dirs) Object.assign(out, dir.__snapshot(`${at}${key}/`))
        return out
      },
    }
    return handle
  }

  const root = makeDir('e2e-gardens')
  window.__tendFakeRoot = root
  window.showDirectoryPicker = async () => root

  // The watcher's API, so the real watcher code path runs rather than being
  // skipped as unsupported.
  window.FileSystemObserver = class {
    constructor(callback) {
      this.listener = (records) => callback(records)
    }
    observe() {
      observers.add(this.listener)
    }
    disconnect() {
      observers.delete(this.listener)
    }
  }
}

/** Everything the browser has at rest for this origin, as one string. */
const dumpStorage = async () => {
  const chunks = []

  for (const store of [localStorage, sessionStorage]) {
    for (let i = 0; i < store.length; i++) {
      const key = store.key(i)
      chunks.push(key, store.getItem(key) ?? '')
    }
  }

  const names = await indexedDB.databases()
  for (const { name } of names) {
    if (!name) continue
    const db = await new Promise((resolve, reject) => {
      const req = indexedDB.open(name)
      req.onsuccess = () => resolve(req.result)
      req.onerror = () => reject(req.error)
    })
    for (const storeName of [...db.objectStoreNames]) {
      const rows = await new Promise((resolve) => {
        const req = db.transaction(storeName, 'readonly').objectStore(storeName).getAll()
        req.onsuccess = () => resolve(req.result ?? [])
        req.onerror = () => resolve([])
      })
      for (const row of rows) {
        // Bytes as well as JSON: a sealed draft is a Uint8Array.
        chunks.push(storeName)
        try {
          chunks.push(JSON.stringify(row))
        } catch {
          chunks.push(String(row))
        }
        for (const value of Object.values(row ?? {})) {
          if (value instanceof Uint8Array || value instanceof ArrayBuffer) {
            chunks.push(new TextDecoder().decode(value))
          }
        }
      }
    }
    db.close()
  }

  if ('caches' in window) {
    for (const key of await caches.keys()) {
      const cache = await caches.open(key)
      for (const request of await cache.keys()) {
        chunks.push(request.url)
        const response = await cache.match(request)
        if (response) chunks.push(await response.clone().text())
      }
    }
  }

  return chunks.join('\n')
}

const browser = await launch()
const page = await browser.newPage()
page.on('pageerror', (e) => console.log(`  page error: ${e.message}`))

await page.addInitScript(installFakeFileSystem)
await page.goto(APP, { waitUntil: 'networkidle' })

// --- open the sidebar's gardens section -------------------------------------

// A fresh browser starts with the sidebar collapsed to its rail, where there is
// no Options button to click. Expand it through the UI store, as the rail's own
// expand button does.
const showSidebar = () =>
  page.evaluate(async () => {
    const { useUIStore } = await import('/src/stores/uiStore.ts')
    useUIStore.getState().setSidebarOpen(true)
  })

const gardensListed = () =>
  page
    .getByRole('button', { name: '+ New garden' })
    .isVisible()
    .catch(() => false)

// Get the gardens list on screen, from wherever the sidebar happens to be.
// Both the sidebar's mode and whether the section is expanded are remembered
// between runs, and both controls are toggles, so each is only clicked when
// what it leads to is not already showing.
const openGardens = async () => {
  await showSidebar()
  await page.waitForTimeout(300)
  if (await gardensListed()) return

  const settingsBtn = page.getByRole('button', { name: /^Settings$/ })
  const section = page.getByText('Gardens', { exact: true })
  if (!(await settingsBtn.count()) && !(await section.count())) {
    await page.getByTitle('Options').click({ timeout: 3000 }).catch(() => {})
    await page.waitForTimeout(300)
  }
  if ((await settingsBtn.count()) && !(await section.count())) {
    await settingsBtn.first().click()
    await page.waitForTimeout(300)
  }
  for (let attempt = 0; attempt < 3 && !(await gardensListed()); attempt++) {
    if (await section.count()) await section.first().click()
    await page.waitForTimeout(500)
  }
}
await openGardens()

check(
  'the gardens section lists the server gardens',
  (await page.getByRole('button', { name: '+ New garden' }).count()) > 0
)

// --- create an encrypted garden in a local folder -----------------------------
//
// One flow for both kinds of garden: the same form, with Encrypt and "Keep in a
// local folder" beside each other. Ticking the local box explains what changes
// and asks for the gardens folder, since both are irreversible once notes exist.

await page.getByRole('button', { name: '+ New garden' }).click()
await page.getByPlaceholder('Garden name').fill('Sealed')

await page.getByText('Keep in a local folder', { exact: true }).click()
check(
  'ticking local explains what changes before anything is created',
  await page.getByText('Keep this garden in a local folder').isVisible()
)
check(
  'and says the folder has yet to be chosen',
  (await page.getByRole('button', { name: /Continue and choose a folder/ }).count()) > 0
)

// Cancel leaves the box unticked rather than half-committing.
await page.getByRole('button', { name: /^Cancel$/ }).first().click()
await page.waitForTimeout(300)
check(
  'cancelling backs out of it',
  !(await page.getByText('Keep this garden in a local folder').isVisible().catch(() => false))
)

await page.getByText('Keep in a local folder', { exact: true }).click()
await page.getByRole('button', { name: /Continue and choose a folder/ }).click()
await page.waitForTimeout(800)
check(
  'continuing picks the folder and shows which one',
  (await page.getByText('e2e-gardens', { exact: false }).count()) > 0
)

// Encrypting explains itself the same way, and in the same format.
await page.getByText('Encrypt garden', { exact: true }).click()
check(
  'ticking encrypt explains what changes too',
  await page.getByText('Encrypt this garden').isVisible()
)
check(
  'and leads with the consequence that has no remedy',
  (await page.getByText(/Forget the passphrase and the notes are gone/).count()) > 0
)
check(
  'and says the one thing encryption does not hide',
  (await page.getByText(/Filenames are not encrypted/).count()) > 0
)
await page.getByRole('button', { name: /^Continue$/ }).click()
await page.waitForTimeout(300)

await page.getByPlaceholder('Passphrase', { exact: true }).fill(PASSPHRASE)
await page.getByPlaceholder('Confirm passphrase').fill(PASSPHRASE)
await page.getByRole('button', { name: /^Create/ }).click()

// scrypt in wasm takes seconds; that is the point of scrypt.
await page.waitForTimeout(12000)

// The app is now serving the local garden: today's journal renders, which for
// a garden with no files means the empty-journal path worked.
await page.waitForFunction(
  () => !!document.querySelector('.ProseMirror') || !!document.querySelector('[contenteditable]'),
  { timeout: 20000 }
)
check(
  'the garden is open and its journal renders',
  await page.evaluate(() => !document.body.innerText.includes('not found'))
)

const afterCreate = await page.evaluate(() => window.__tendFakeRoot.__snapshot())
check('the garden folder was written', Object.keys(afterCreate).length > 0)
check(
  'the identity is wrapped on disk',
  Object.keys(afterCreate).some((p) => p.endsWith('.tend/identity.age'))
)
check(
  'the verify file is there, as the server writes it',
  Object.keys(afterCreate).some((p) => p.endsWith('.tend/encryption.verify'))
)

// --- write a note ------------------------------------------------------------

await page.locator('.ProseMirror, [contenteditable]').first().click()
await page.keyboard.type(SECRET, { delay: 5 })
// Let the debounced save land, then the write itself.
await page.waitForTimeout(4000)

const afterWrite = await page.evaluate(() => window.__tendFakeRoot.__snapshot())
const files = Object.keys(afterWrite)
check('a note file was written', files.some((p) => p.endsWith('.md.age')))
check(
  'no file in the folder holds the note in the clear',
  !Object.values(afterWrite).some((text) => text.includes(SECRET))
)
check(
  'the note file is a real age file',
  Object.entries(afterWrite).some(
    ([p, text]) => p.endsWith('.md.age') && text.includes('age-encryption.org')
  )
)

// --- the at-rest assertion ---------------------------------------------------

const atRest = await page.evaluate(dumpStorage)
check('nothing in browser storage holds the note in the clear', !atRest.includes(SECRET))
check(
  'nothing in browser storage holds the passphrase',
  !atRest.includes(PASSPHRASE)
)

// --- lock it, and confirm the content goes with the key ----------------------

// Back into the sidebar: opening the garden navigated away from settings.
await openGardens()

const lock = page.getByRole('button', { name: /^Lock$/ })
check('an encrypted local garden can be locked', (await lock.count()) > 0)
if (await lock.count()) {
  await lock.first().click()
  await page.waitForTimeout(1500)

  const sessionAfterLock = await page.evaluate(async () => {
    const { localSession } = await import('/src/lib/local/localBackend.ts')
    return localSession() === null
  })
  check('the identity is gone from memory after locking', sessionAfterLock)
}

// --- a garden still on its old key is upgraded only when the user agrees ------
//
// The locked garden is turned into one from before post-quantum keys: its key
// file is swapped for the legacy fixture (one X25519 key) and a note encrypted
// to that key is added. The fixtures come from the Rust suite, built with age
// itself, because Tend no longer has code that writes that format.
//
// A file that is not ciphertext at all is planted beside it: the "file that
// could not be read" the upgrade has to report rather than trip over. (The
// journal written above is already in the post-quantum format, so the upgrade
// recognizes it from its header and leaves it alone without reading it.)

const FIXTURES = fileURLToPath(new URL('../../../crates/tend-wasm/tests/fixtures/', import.meta.url))

if (!existsSync(`${FIXTURES}legacy-identity.age`)) {
  console.log('SKIP  legacy fixtures missing - run `make test` first; upgrade checks not run')
} else {
  const LEGACY_NOTE = 'sealed/pages/Old.md.age'
  const KEY_FILE = 'sealed/.tend/identity.age'
  const MARKER = 'sealed/.tend/upgrade.pending'

  // Write a file into the fake folder through the same API the app uses.
  const plant = (path, bytes) =>
    page.evaluate(
      async ([path, bytes]) => {
        const parts = path.split('/')
        const name = parts.pop()
        let dir = window.__tendFakeRoot
        for (const part of parts) dir = await dir.getDirectoryHandle(part, { create: true })
        const writable = await (await dir.getFileHandle(name, { create: true })).createWritable()
        await writable.write(new Uint8Array(bytes))
        await writable.close()
      },
      [path, [...bytes]]
    )
  const snapshot = () => page.evaluate(() => window.__tendFakeRoot.__snapshot())

  await plant(KEY_FILE, readFileSync(`${FIXTURES}legacy-identity.age`))
  await plant(LEGACY_NOTE, readFileSync(`${FIXTURES}legacy-note.md.age`))
  const JUNK = 'sealed/pages/Junk.md.age'
  await plant(JUNK, Buffer.from('not-real-ciphertext'))
  const beforeUpgrade = await snapshot()
  check('setup: the old note is not post-quantum', !beforeUpgrade[LEGACY_NOTE].includes('mlkem768x25519'))

  const upgradeHeading = page.getByRole('heading', { name: "Upgrade this garden's encryption" })
  const openSealed = async () => {
    await openGardens()
    await page.getByText('Sealed', { exact: true }).first().click()
    await page.getByLabel('Passphrase').waitFor({ timeout: 5000 }).catch(() => {})
    await page.getByLabel('Passphrase').fill(PASSPHRASE)
    await page.getByRole('button', { name: /^Unlock$/ }).click()
    // scrypt in wasm, once, to unwrap the key file.
    await upgradeHeading.waitFor({ timeout: 30000 }).catch(() => {})
  }
  const sessionOpen = () =>
    page.evaluate(async () => {
      const { localSession } = await import('/src/lib/local/localBackend.ts')
      return localSession() !== null
    })

  // Passphrase accepted, upgrade explained, nothing touched.
  await openSealed()
  check('legacy garden: the upgrade is explained after the passphrase', await upgradeHeading.isVisible().catch(() => false))
  check('legacy garden: it is not open yet', !(await sessionOpen()))
  check(
    'legacy garden: nothing in the folder has changed',
    JSON.stringify(await snapshot()) === JSON.stringify(beforeUpgrade)
  )
  check(
    'legacy garden: the dialog says to keep the tab open',
    (await page.getByText(/Keep this tab open until it finishes/).count()) > 0
  )

  // Cancel: still locked, still untouched.
  await page.getByRole('button', { name: /^Cancel$/ }).click()
  await page.waitForTimeout(500)
  check('upgrade cancelled: the dialogs are gone', !(await upgradeHeading.isVisible().catch(() => false)))
  check('upgrade cancelled: the garden is still locked', !(await sessionOpen()))
  check(
    'upgrade cancelled: nothing in the folder has changed',
    JSON.stringify(await snapshot()) === JSON.stringify(beforeUpgrade)
  )

  // Continue: upgraded, with the unreadable journal reported.
  await openSealed()
  await page.getByRole('button', { name: 'Upgrade and open' }).click()
  const report = page.getByRole('heading', { name: 'Encryption upgraded, with exceptions' })
  // scrypt twice more (the passphrase check, then wrapping the new key file).
  await report.waitFor({ timeout: 60000 }).catch(() => {})

  const afterUpgrade = await snapshot()
  check('upgrade: the old note is now post-quantum', afterUpgrade[LEGACY_NOTE]?.includes('mlkem768x25519') === true)
  check('upgrade: the key file was rewritten', afterUpgrade[KEY_FILE] !== beforeUpgrade[KEY_FILE])
  check('upgrade: the key file is still passphrase-wrapped, not a note', !afterUpgrade[KEY_FILE].includes('mlkem768x25519'))
  check('upgrade: no marker is left behind', !(MARKER in afterUpgrade))
  check('upgrade: the report is shown', await report.isVisible().catch(() => false))
  check('upgrade: it counts the note that was re-encrypted', (await page.getByText(/1 note was re-encrypted/).count()) > 0)
  check(
    'upgrade: the file no key opens is named, and left as it was',
    (await page.getByText('pages/Junk.md.age').count()) > 0 &&
      afterUpgrade[JUNK] === 'not-real-ciphertext'
  )
  const journal = Object.keys(beforeUpgrade).find((p) => p.startsWith('sealed/journals/'))
  check(
    'upgrade: a file already post-quantum is left alone',
    !!journal && afterUpgrade[journal] === beforeUpgrade[journal]
  )

  await page.getByRole('button', { name: 'Open garden' }).click()
  await page.waitForTimeout(1500)
  check('upgrade: the garden is open', await sessionOpen())

  // The session's keys read the rewritten note and an old copy of it, and
  // write post-quantum.
  const keys = await page.evaluate(
    async ([oldCopy]) => {
      const { localSession } = await import('/src/lib/local/localBackend.ts')
      const { loadWasm } = await import('/src/lib/wasm/index.ts')
      const wasm = await loadWasm()
      const identity = localSession().identity
      return {
        lines: identity.split('\n').map((l) => l.slice(0, 19)),
        recipient: wasm.identity_to_recipient(identity).slice(0, 7),
        oldCopy: wasm.decrypt_with_identity(new Uint8Array(oldCopy), identity),
      }
    },
    [[...readFileSync(`${FIXTURES}legacy-note.md.age`)]]
  )
  check(
    'upgrade: the key file holds the new key first and the old key second',
    keys.lines.length === 2 && keys.lines[0] === 'AGE-SECRET-KEY-PQ-1' && keys.lines[1].startsWith('AGE-SECRET-KEY-1')
  )
  check('upgrade: new notes go to the post-quantum key', keys.recipient === 'age1pq1')
  check('upgrade: a copy from before the upgrade still opens', keys.oldCopy === 'note from before the upgrade')

  // And it is now an ordinary encrypted garden: lock, unlock, no dialog.
  await openGardens()
  await page.getByRole('button', { name: /^Lock$/ }).first().click()
  await page.waitForTimeout(1000)
  await openGardens()
  await page.getByText('Sealed', { exact: true }).first().click()
  await page.getByLabel('Passphrase').fill(PASSPHRASE)
  await page.getByRole('button', { name: /^Unlock$/ }).click()
  await page.waitForFunction(
    async () => {
      const { localSession } = await import('/src/lib/local/localBackend.ts')
      return localSession() !== null
    },
    { timeout: 30000 }
  ).catch(() => {})
  check('afterwards: it opens on the passphrase alone', await sessionOpen())
  check('afterwards: no upgrade is offered', !(await upgradeHeading.isVisible().catch(() => false)))
}

await browser.close()
done()
