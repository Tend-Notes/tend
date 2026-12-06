// SPDX-License-Identifier: MIT WITH Commons-Clause
//
// Locked garden: an encrypted garden only stays open in the server's memory,
// so a restart leaves it locked and every API call answers 423
// UNLOCK_REQUIRED. That must bring up the passphrase prompt — it used to be a
// 500 rendered as the raw text "500: UNLOCK_REQUIRED:default", with no way to
// unlock, because the unlock route needed the very state that could not be
// built without the passphrase.
//
// The 423s are faked here rather than by restarting the backend: the point of
// the check is what the client does with that answer.

import { launch, APP, check, done } from './lib.mjs'

const LOCKED_BODY = JSON.stringify({
  error: 'This garden is encrypted. Please provide passphrase to unlock.',
  code: 'UNLOCK_REQUIRED',
  gardenId: 'secret',
})

const browser = await launch()

// --- Cold load with the active garden locked ---------------------------
{
  const page = await browser.newPage()
  // whoami still answers: the session is fine, it is the garden that is shut.
  await page.route('**/api/v1/**', (route) => {
    if (route.request().url().includes('/whoami')) return route.continue()
    return route.fulfill({ status: 423, contentType: 'application/json', body: LOCKED_BODY })
  })

  await page.goto(APP, { waitUntil: 'domcontentloaded' })
  const prompt = page.getByRole('heading', { name: 'Unlock Encrypted Garden' })
  await prompt.waitFor({ timeout: 10000 }).catch(() => {})

  check('locked garden: passphrase prompt is shown', await prompt.isVisible().catch(() => false))
  check(
    'locked garden: passphrase field is offered',
    await page.getByLabel('Passphrase').isVisible().catch(() => false)
  )
  check(
    'locked garden: the raw server sentinel is never shown',
    !(await page.content()).includes('UNLOCK_REQUIRED:')
  )
  check(
    'locked garden: no misleading session-expired dialog',
    !(await page.getByRole('heading', { name: 'Session expired' }).isVisible().catch(() => false))
  )
  await page.close()
}

// --- A wrong passphrase reports back and keeps the prompt up -----------
{
  const page = await browser.newPage()
  await page.route('**/api/v1/**', (route) => {
    const url = route.request().url()
    if (url.includes('/whoami')) return route.continue()
    if (url.includes('/gardens/unlock')) {
      return route.fulfill({
        status: 401,
        contentType: 'application/json',
        body: '{"error":"Invalid passphrase"}',
      })
    }
    return route.fulfill({ status: 423, contentType: 'application/json', body: LOCKED_BODY })
  })

  await page.goto(APP, { waitUntil: 'domcontentloaded' })
  const prompt = page.getByRole('heading', { name: 'Unlock Encrypted Garden' })
  await prompt.waitFor({ timeout: 10000 }).catch(() => {})

  await page.getByLabel('Passphrase').fill('not-the-passphrase')
  await page.getByRole('button', { name: /^Unlock$/ }).click()

  const alert = page.getByRole('alert')
  await alert.waitFor({ timeout: 5000 }).catch(() => {})
  check('wrong passphrase: says so', /invalid passphrase/i.test((await alert.textContent().catch(() => '')) ?? ''))
  check('wrong passphrase: prompt stays up', await prompt.isVisible().catch(() => false))
  await page.close()
}

// --- Unlocking reloads the app against the open garden -----------------
{
  const page = await browser.newPage()
  let unlockRequest = null
  await page.route('**/api/v1/**', (route) => {
    const url = route.request().url()
    if (url.includes('/whoami')) return route.continue()
    if (url.includes('/gardens/unlock')) {
      unlockRequest = JSON.parse(route.request().postData() ?? '{}')
      return route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: '{"active":"secret","message":"Garden unlocked and switched successfully."}',
      })
    }
    return route.fulfill({ status: 423, contentType: 'application/json', body: LOCKED_BODY })
  })

  await page.goto(APP, { waitUntil: 'domcontentloaded' })
  await page.getByRole('heading', { name: 'Unlock Encrypted Garden' }).waitFor({ timeout: 10000 }).catch(() => {})

  // A full navigation is what re-runs startup against the now-open garden.
  await page.evaluate(() => {
    window.__stillTheSameDocument = true
  })
  await page.getByLabel('Passphrase').fill('correct-horse-battery-staple')
  await page.getByRole('button', { name: /^Unlock$/ }).click()
  await page.waitForTimeout(2000)

  check('unlock: sends the id the server reported as locked', unlockRequest?.id === 'secret')
  check('unlock: sends the typed passphrase', unlockRequest?.passphrase === 'correct-horse-battery-staple')
  check(
    'unlock: reloads the app',
    !(await page.evaluate(() => window.__stillTheSameDocument === true))
  )
  await page.close()
}

// --- A garden still on its old key asks before it is upgraded -----------
//
// The server accepts the passphrase but answers 409 UPGRADE_REQUIRED until the
// request is repeated with `upgrade: true`. That second request is the user's
// agreement, so it must only ever follow the explanation and a click.
const UPGRADE_REQUIRED_BODY = JSON.stringify({
  error: "This garden's encryption must be upgraded before it can be opened.",
  code: 'UPGRADE_REQUIRED',
  gardenId: 'secret',
})

/** A locked garden whose unlock answers 409 until `upgrade` is sent. */
async function legacyGardenPage(upgradeResult) {
  const page = await browser.newPage()
  const unlocks = []
  await page.route('**/api/v1/**', (route) => {
    const url = route.request().url()
    if (url.includes('/whoami')) return route.continue()
    if (url.includes('/gardens/unlock')) {
      const body = JSON.parse(route.request().postData() ?? '{}')
      unlocks.push(body)
      if (!body.upgrade) {
        return route.fulfill({ status: 409, contentType: 'application/json', body: UPGRADE_REQUIRED_BODY })
      }
      return route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ active: 'secret', message: 'ok', upgrade: upgradeResult }),
      })
    }
    return route.fulfill({ status: 423, contentType: 'application/json', body: LOCKED_BODY })
  })
  await page.goto(APP, { waitUntil: 'domcontentloaded' })
  await page.getByRole('heading', { name: 'Unlock Encrypted Garden' }).waitFor({ timeout: 10000 }).catch(() => {})
  await page.evaluate(() => {
    window.__stillTheSameDocument = true
  })
  return { page, unlocks }
}

const typePassphrase = async (page) => {
  await page.getByLabel('Passphrase').fill('correct-horse-battery-staple')
  await page.getByRole('button', { name: /^Unlock$/ }).click()
}
const upgradeHeading = (page) => page.getByRole('heading', { name: "Upgrade this garden's encryption" })
const sameDocument = (page) => page.evaluate(() => window.__stillTheSameDocument === true).catch(() => false)

{
  const { page, unlocks } = await legacyGardenPage({ rewritten: 12, unreadable: [], pending: false })
  await typePassphrase(page)
  await upgradeHeading(page).waitFor({ timeout: 5000 }).catch(() => {})

  check('upgrade: the explanation is shown after the passphrase', await upgradeHeading(page).isVisible().catch(() => false))
  check('upgrade: nothing was agreed to yet', unlocks.length === 1 && !unlocks[0].upgrade)
  check(
    'upgrade: it says the old key is kept and old copies are unchanged',
    (await page.getByText(/The old key is kept, for reading only/).count()) > 0 &&
      (await page.getByText(/Copies made before now are not changed/).count()) > 0
  )
  check(
    'upgrade: it says cancelling changes nothing',
    (await page.getByText(/the garden stays locked and nothing is changed/).count()) > 0
  )

  // Cancel: back to the passphrase prompt, garden still locked, no request.
  await page.getByRole('button', { name: /^Cancel$/ }).click()
  await page.waitForTimeout(500)
  check(
    'upgrade cancelled: back at the passphrase prompt',
    await page.getByRole('heading', { name: 'Unlock Encrypted Garden' }).isVisible().catch(() => false)
  )
  check('upgrade cancelled: no upgrade was requested', unlocks.every((u) => !u.upgrade))
  check('upgrade cancelled: the app did not reload', await sameDocument(page))

  // Continue: the same passphrase goes again, this time with the agreement.
  await typePassphrase(page)
  await upgradeHeading(page).waitFor({ timeout: 5000 }).catch(() => {})
  await page.getByRole('button', { name: 'Upgrade and open' }).click()
  await page.waitForTimeout(2000)

  const agreed = unlocks.filter((u) => u.upgrade === true)
  check('upgrade agreed: sent once, with the flag', agreed.length === 1)
  check(
    'upgrade agreed: with the passphrase typed earlier, not asked for again',
    agreed[0]?.passphrase === 'correct-horse-battery-staple' && agreed[0]?.id === 'secret'
  )
  check('upgrade agreed: a clean upgrade goes straight to the garden', !(await sameDocument(page)))
  await page.close()
}

// --- An upgrade with something to report says so before opening ---------
{
  const { page } = await legacyGardenPage({
    rewritten: 3,
    unreadable: ['pages/Junk.md.age'],
    pending: false,
  })
  await typePassphrase(page)
  await upgradeHeading(page).waitFor({ timeout: 5000 }).catch(() => {})
  await page.getByRole('button', { name: 'Upgrade and open' }).click()

  const report = page.getByRole('heading', { name: 'Encryption upgraded, with exceptions' })
  await report.waitFor({ timeout: 5000 }).catch(() => {})
  check('upgrade report: shown when a file could not be read', await report.isVisible().catch(() => false))
  check('upgrade report: names the file', (await page.getByText('pages/Junk.md.age').count()) > 0)
  check('upgrade report: says how many notes were re-encrypted', (await page.getByText(/3 notes were re-encrypted/).count()) > 0)
  check('upgrade report: waits to be read', await sameDocument(page))

  await page.getByRole('button', { name: 'Open garden' }).click()
  await page.waitForTimeout(2000)
  check('upgrade report: then opens the garden', !(await sameDocument(page)))
  await page.close()
}

await browser.close()
done()
