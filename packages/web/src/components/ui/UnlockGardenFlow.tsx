// SPDX-License-Identifier: MIT WITH Commons-Clause
//
// The dialogs for getting into an encrypted garden, in order: the passphrase,
// then — only for a garden still on its old key — what upgrading its encryption
// means, then anything the upgrade has to report.
//
// One sequence for all three places a garden is unlocked (the locked-garden
// overlay, the sidebar's garden switcher, and local-folder gardens). They
// differ in how an attempt is made, which is the `attempt` prop, and in what
// happens once the garden is open, which is `onUnlocked`. What to show next
// after an attempt is decided by `afterAttempt` in lib/gardenUnlock, which is
// where that logic is tested; this component only holds the state.

import { useRef, useState } from 'react'
import {
  afterAttempt,
  type UnlockOutcome,
  type UnlockStep,
  type UpgradeSummary,
} from '../../lib/gardenUnlock'
import { UnlockGardenDialog } from './UnlockGardenDialog'
import { UpgradeGardenDialog, UpgradeReportDialog } from './UpgradeGardenDialog'

interface UnlockGardenFlowProps {
  /** True for a local-folder garden; only changes the upgrade dialog's wording. */
  local: boolean
  /**
   * Try to unlock. `upgrade` is the person's agreement to upgrade the garden's
   * encryption; without it a garden that needs upgrading must answer
   * `upgrade-required` and change nothing.
   */
  attempt: (passphrase: string, upgrade: boolean) => Promise<UnlockOutcome>
  /** The garden is open and every dialog has been dealt with. */
  onUnlocked: () => void
  /**
   * Take an upgrade report to be shown elsewhere, instead of showing it here.
   * For a caller that will not survive the garden opening (the local gardens
   * list); `onUnlocked` then follows at once.
   */
  onReport?: (upgrade: UpgradeSummary) => void
  /**
   * Back out without unlocking. Omit where there is nothing usable behind the
   * dialogs: the passphrase prompt then cannot be dismissed, and cancelling
   * the upgrade returns to it with the garden still locked.
   */
  onCancel?: () => void
}

export function UnlockGardenFlow({
  local,
  attempt,
  onUnlocked,
  onReport,
  onCancel,
}: UnlockGardenFlowProps) {
  const [at, setAt] = useState<UnlockStep>({ step: 'passphrase', error: null })
  const [busy, setBusy] = useState(false)
  // Held between the passphrase prompt and the upgrade it turns out to need,
  // so the person is not asked twice. A ref, not state: it never renders, and
  // it is dropped the moment it is no longer needed.
  const passphrase = useRef<string | null>(null)

  const run = async (entered: string, upgrade: boolean) => {
    if (busy) return
    setBusy(true)
    try {
      const next = afterAttempt(upgrade, await attempt(entered, upgrade))
      passphrase.current = next.step === 'upgrade' ? entered : null
      if (next.step === 'done') onUnlocked()
      else if (next.step === 'report' && onReport) {
        onReport(next.upgrade)
        onUnlocked()
      } else setAt(next)
    } finally {
      setBusy(false)
    }
  }

  if (at.step === 'upgrade') {
    return (
      <UpgradeGardenDialog
        local={local}
        busy={busy}
        error={at.error}
        onContinue={() => {
          if (passphrase.current) void run(passphrase.current, true)
        }}
        onCancel={() => {
          passphrase.current = null
          if (onCancel) onCancel()
          else setAt({ step: 'passphrase', error: null })
        }}
      />
    )
  }

  if (at.step === 'report') {
    return <UpgradeReportDialog upgrade={at.upgrade} onContinue={onUnlocked} />
  }

  return (
    <UnlockGardenDialog
      error={at.step === 'passphrase' ? at.error : null}
      busy={busy}
      onSubmit={(entered) => void run(entered, false)}
      onCancel={onCancel}
    />
  )
}
