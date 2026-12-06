// SPDX-License-Identifier: MIT WITH Commons-Clause
// Locked-garden state for the web client.
//
// An encrypted garden only exists in the server's memory while it is unlocked,
// so a restart (an update, a reboot) leaves the active garden locked: every
// request answers 423 UNLOCK_REQUIRED until a passphrase is supplied. Before
// this store existed that surfaced as a raw "500: UNLOCK_REQUIRED:default" with
// no way forward.
//
// Unlike the session-expiry store there is nothing to second-guess here: 423
// with that code is the server stating the garden is locked, so the first one
// we see opens the prompt.
//
// This holds only *which* garden is locked. The unlocking itself — the
// passphrase, the encryption upgrade an older garden needs, the errors — is
// the same sequence wherever a garden is unlocked, and lives in
// components/ui/UnlockGardenFlow with lib/gardenUnlock.

import { create } from 'zustand'
import { isDemoMode, onGardenLocked } from '../lib/api'

interface GardenLockState {
  /** Id of the garden awaiting a passphrase, or null when nothing is locked. */
  lockedGardenId: string | null

  markLocked: (gardenId: string) => void
}

export const useGardenLockStore = create<GardenLockState>()((set, get) => ({
  lockedGardenId: null,

  markLocked: (gardenId) => {
    if (isDemoMode) return
    if (get().lockedGardenId === gardenId) return
    set({ lockedGardenId: gardenId })
  },
}))

onGardenLocked((gardenId) => {
  useGardenLockStore.getState().markLocked(gardenId)
})
