// SPDX-License-Identifier: MIT WITH Commons-Clause
// Shown when the server reports the active garden is encrypted and locked -
// which is what every request says after a restart, since an unlocked garden
// only lives in the server's memory.
//
// There is deliberately no way to dismiss this: with the garden locked there is
// nothing behind it to work on. The sidebar's garden switcher keeps working
// (listing gardens needs no unlocked garden), so someone who can't remember the
// passphrase can still move to another garden. For the same reason, cancelling
// an encryption upgrade here goes back to the passphrase prompt rather than
// away: the garden is still locked.

import { useGardenLockStore } from '../../stores/gardenLockStore'
import { requestUnlock } from '../../lib/gardenUnlock'
import { UnlockGardenFlow } from './UnlockGardenFlow'

export function GardenLockedOverlay() {
  const lockedGardenId = useGardenLockStore((s) => s.lockedGardenId)

  if (!lockedGardenId) return null

  return (
    <UnlockGardenFlow
      local={false}
      attempt={(passphrase, upgrade) => requestUnlock(lockedGardenId, passphrase, upgrade)}
      onUnlocked={() => {
        // Re-run the app's startup against the now-open garden rather than
        // patching every store back to life by hand. A full navigation (as the
        // auth store uses) rather than location.reload(), which can be served
        // from the back/forward or service-worker cache; keeping the current
        // URL means a deep link survives the unlock.
        window.location.assign(window.location.href)
      }}
    />
  )
}
