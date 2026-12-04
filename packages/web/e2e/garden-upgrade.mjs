// SPDX-License-Identifier: MIT WITH Commons-Clause
//
// Upgrading a server garden from its old X25519 key to a post-quantum key,
// against the real backend and real files.
//
// The dialogs are checked in garden-locked-unlock.mjs (the overlay) and
// local-folder-garden.mjs (a local garden, real wasm). What only this can
// show is the server's half: that a garden on its old key really does stay
// shut and untouched until the request carries `upgrade: true`, and that the
// files on disk really are rewritten when it does.
//
// A garden "from before the upgrade" is made by creating an encrypted garden
// and replacing its key file with the legacy fixture the Rust suite writes
// (`cargo test -p tend-wasm`; `make test` runs it), alongside a note encrypted
// to that key. Tend has no code that writes that format any more.
//
// Run against a backend started with TEND_BASE_DIR pointed somewhere
// disposable - this creates a garden and rewrites its files.

import { API, check, done } from './lib.mjs'
import { existsSync } from 'node:fs'
import { mkdir, readFile, readdir, rm, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const FIXTURES = fileURLToPath(new URL('../../../crates/tend-wasm/tests/fixtures/', import.meta.url))
const PASS = 'correct-horse-battery-staple' // the fixtures' passphrase

if (!existsSync(join(FIXTURES, 'legacy-identity.age'))) {
  console.log('SKIP  legacy fixtures missing - run `make test` (or `cargo test -p tend-wasm`) first')
  done()
  process.exit(0)
}

async function post(path, body) {
  const res = await fetch(`${API}${path}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  })
  return { status: res.status, body: await res.json().catch(() => null) }
}

async function gardens() {
  const res = await fetch(`${API}/gardens`)
  if (!res.ok) throw new Error(`GET /gardens: HTTP ${res.status}`)
  return res.json()
}

const isPostQuantum = (bytes) => bytes.toString('latin1').includes('mlkem768x25519')

// --- a garden as it was before the upgrade ------------------------------
const NAME = 'Legacy Upgrade'
const before = await gardens()
const plainId = before.gardens.find((g) => !g.encrypted)?.id ?? before.active
if (!before.gardens.some((g) => g.name === NAME)) {
  const made = await post('/gardens', { name: NAME, path: 'legacy-upgrade', passphrase: PASS, search_enabled: false })
  if (made.status >= 300) throw new Error(`create garden: HTTP ${made.status} ${JSON.stringify(made.body)}`)
}
const garden = (await gardens()).gardens.find((g) => g.name === NAME)
check('setup: the encrypted garden exists', !!garden?.encrypted)

// Re-runnable: put the garden back on the old key every time, with nothing in
// it but the one old note (files from an earlier run belong to another key).
const keyFile = join(garden.path, '.tend', 'identity.age')
const marker = join(garden.path, '.tend', 'upgrade.pending')
const note = join(garden.path, 'pages', 'Old.md.age')
await post('/gardens/switch', { id: plainId })
for (const dir of ['pages', 'journals']) {
  await mkdir(join(garden.path, dir), { recursive: true })
  for (const name of await readdir(join(garden.path, dir))) {
    await rm(join(garden.path, dir, name), { recursive: true, force: true })
  }
}
await rm(marker, { force: true })
const legacyKeyFile = await readFile(join(FIXTURES, 'legacy-identity.age'))
const legacyNote = await readFile(join(FIXTURES, 'legacy-note.md.age'))
await writeFile(keyFile, legacyKeyFile)
await writeFile(note, legacyNote)
check('setup: the note starts out encrypted the old way', !isPostQuantum(await readFile(note)))

// --- the passphrase alone does not open it, or change it -----------------
{
  const res = await post('/gardens/unlock', { id: garden.id, passphrase: PASS })
  check('without agreement: 409', res.status === 409)
  check('without agreement: says an upgrade is required', res.body?.code === 'UPGRADE_REQUIRED')
  check('without agreement: names the garden', res.body?.gardenId === garden.id)
  check('without agreement: the key file is untouched', (await readFile(keyFile)).equals(legacyKeyFile))
  check('without agreement: the note is untouched', (await readFile(note)).equals(legacyNote))
  check('without agreement: no upgrade was started', !existsSync(marker))
  check('without agreement: the garden did not become active', (await gardens()).active !== garden.id)
}

// --- a wrong passphrase is a wrong passphrase, agreement or not ----------
{
  const res = await post('/gardens/unlock', { id: garden.id, passphrase: 'wrong', upgrade: true })
  check('wrong passphrase with agreement: 401', res.status === 401)
  check('wrong passphrase with agreement: nothing changed', (await readFile(keyFile)).equals(legacyKeyFile))
  check('wrong passphrase with agreement: no upgrade was started', !existsSync(marker))
}

// --- with agreement it is upgraded, then opened --------------------------
{
  const res = await post('/gardens/unlock', { id: garden.id, passphrase: PASS, upgrade: true })
  check('with agreement: 200', res.status === 200)
  check('with agreement: one note re-encrypted', res.body?.upgrade?.rewritten === 1)
  check('with agreement: nothing unreadable', res.body?.upgrade?.unreadable?.length === 0)
  check('with agreement: nothing left to do', res.body?.upgrade?.pending === false)
  check('with agreement: the note on disk is post-quantum', isPostQuantum(await readFile(note)))
  check('with agreement: the key file changed', !(await readFile(keyFile)).equals(legacyKeyFile))
  check('with agreement: the marker is gone', !existsSync(marker))
  check('with agreement: the garden is active', (await gardens()).active === garden.id)

  // The note is readable through the API: the server decrypts what it wrote.
  const page = await fetch(`${API}/pages/Old`)
  check('with agreement: the old note still reads', page.ok)
}

// --- and from then on it is an ordinary encrypted garden ------------------
{
  await post('/gardens/switch', { id: plainId })
  const res = await post('/gardens/unlock', { id: garden.id, passphrase: PASS })
  check('afterwards: unlocks on the passphrase alone', res.status === 200)
  check('afterwards: nothing more to rewrite', res.body?.upgrade?.rewritten === 0)
}

// Leave the plain garden active for whatever runs next.
await post('/gardens/switch', { id: plainId })
done()
