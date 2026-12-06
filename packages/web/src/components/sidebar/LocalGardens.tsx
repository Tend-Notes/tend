// SPDX-License-Identifier: MIT WITH Commons-Clause
//
// The local-folder gardens, listed under the server's own in the switcher.
//
// Three things make this different from the server list above it, and each
// shows as its own state rather than as an error:
//
//   - A folder has to be picked once, and the browser only allows that from a
//     click. Same for re-granting access after a restart, which is why
//     "Reconnect" is a button and not something that happens on load.
//   - A saved handle outlives the folder: it can be moved or deleted between
//     sessions, which is a different problem with a different remedy.
//   - These gardens live in this browser on this machine. Opening Tend
//     elsewhere simply does not show them, and that is stated once rather than
//     reported as a failure.
//
// Forgetting a garden removes it from the list and leaves the folder alone.
// Deleting someone's notes is never a side effect of tidying a list.

import { useEffect, useState } from 'react'
import { UnlockGardenFlow } from '../ui/UnlockGardenFlow'
import { NO_UPGRADE, type UnlockOutcome } from '../../lib/gardenUnlock'
import { useUpgradeReportStore } from '../../stores/upgradeReportStore'
import { useLocalGardenStore } from '../../stores/localGardenStore'

/** A folder, for the badge beside a local garden's name. */
function FolderIcon() {
  return (
    <svg
      className="w-3 h-3 text-base-0C flex-shrink-0"
      fill="none"
      viewBox="0 0 24 24"
      stroke="currentColor"
      strokeWidth={2}
      aria-hidden="true"
    >
      <path
        strokeLinecap="round"
        strokeLinejoin="round"
        d="M3 7a2 2 0 012-2h4l2 2h8a2 2 0 012 2v8a2 2 0 01-2 2H5a2 2 0 01-2-2V7z"
      />
    </svg>
  )
}

function LockIcon() {
  return (
    <svg
      className="w-3 h-3 text-base-0A flex-shrink-0"
      fill="none"
      viewBox="0 0 24 24"
      stroke="currentColor"
      strokeWidth={2}
      aria-hidden="true"
    >
      <path
        strokeLinecap="round"
        strokeLinejoin="round"
        d="M12 15v2m-6 4h12a2 2 0 002-2v-6a2 2 0 00-2-2H6a2 2 0 00-2 2v6a2 2 0 002 2zm10-10V7a4 4 0 00-8 0v4h8z"
      />
    </svg>
  )
}

export function LocalGardens() {
  const {
    supported,
    status,
    gardens,
    rootRemembered,
    openId,
    busy,
    error,
    refresh,
    pickRoot,
    reconnect,
    open,
    close,
    forget,
    clearError,
  } = useLocalGardenStore()

  const [unlockId, setUnlockId] = useState<string | null>(null)
  const [confirmForget, setConfirmForget] = useState<string | null>(null)
  const [reloading, setReloading] = useState(false)
  const [watching, setWatching] = useState(false)

  // Whether the folder is being watched decides what the Reload button is for:
  // a convenience, or the only way to notice an outside change.
  useEffect(() => {
    if (!openId) {
      setWatching(false)
      return
    }
    void import('../../lib/local/localBackend').then(({ isWatchingFolder }) => {
      setWatching(isWatchingFolder())
    })
  }, [openId])

  const reload = async () => {
    setReloading(true)
    try {
      const { reloadFromDisk } = await import('../../lib/local/localBackend')
      await reloadFromDisk()
    } finally {
      setReloading(false)
    }
  }

  useEffect(() => {
    void refresh()
  }, [refresh])

  // Nothing to show: a browser without the File System Access API has no local
  // gardens and no way to make one. The new-garden form hides its checkbox for
  // the same reason, so saying anything here would be answering a question the
  // user was never offered.
  if (!supported) return null

  const handleOpen = async (id: string) => {
    const { needsPassphrase } = await open(id)
    if (needsPassphrase) setUnlockId(id)
  }

  // One attempt to open the garden being unlocked, in the shape the shared
  // dialogs expect. The store reports a failure through its own `error`, which
  // is read back here rather than from the render's copy: it was set during
  // this very call.
  const attemptUnlock = async (entered: string, upgrade: boolean): Promise<UnlockOutcome> => {
    if (!unlockId) return { status: 'failed', message: 'No garden to unlock' }
    const result = await open(unlockId, entered, upgrade)
    if (result.needsUpgrade) return { status: 'upgrade-required' }
    const failure = useLocalGardenStore.getState().error
    if (result.needsPassphrase || failure) {
      // Shown in the dialog, so not also in the list behind it.
      clearError()
      return { status: 'failed', message: failure ?? 'Could not open the garden' }
    }
    return { status: 'unlocked', upgrade: result.upgraded ?? NO_UPGRADE }
  }

  // A local garden has nothing to say until there is one, or something about
  // the folder needs attention. Otherwise this renders nothing and the gardens
  // list is just the gardens list.
  const needsAttention = status.state === 'needs-permission' || status.state === 'missing'
  if (gardens.length === 0 && !needsAttention && !error) return null

  return (
    <>
      {gardens.length > 0 && (
        <p className="text-xs text-base-03 pt-1">
          The folder gardens live in this browser on this machine
          {status.state === 'ready' ? `, in ${status.folderName}` : ''}, and never reach the
          server.
        </p>
      )}

      {status.state === 'ready' && !rootRemembered && (
        <p className="text-xs text-base-0A">
          This browser will not remember the folder after you close it, so you will be asked
          for it again. Your notes are unaffected.
        </p>
      )}

      {error && (
        <div className="flex items-start justify-between gap-2 px-2 py-1.5 text-xs text-base-08 bg-base-08/10 rounded">
          <span>{error}</span>
          <button
            onClick={clearError}
            className="text-base-04 hover:text-base-05 transition-colors"
            aria-label="Dismiss"
          >
            ×
          </button>
        </div>
      )}

      {status.state === 'needs-permission' && (
        <div className="space-y-1">
          <p className="text-xs text-base-04">
            Tend needs access to <strong>{status.folderName}</strong> again. Browsers drop
            folder permissions when they restart.
          </p>
          <button
            onClick={() => void reconnect()}
            disabled={busy}
            className="w-full py-1.5 text-xs text-base-05 bg-base-01 border border-base-02 rounded hover:border-base-03 transition-colors disabled:opacity-50"
          >
            Reconnect {status.folderName}
          </button>
        </div>
      )}

      {status.state === 'missing' && (
        <div className="space-y-1">
          <p className="text-xs text-base-04">
            <strong>{status.folderName}</strong> is gone — moved, renamed or deleted. Pick it
            again to carry on.
          </p>
          <button
            onClick={() => void pickRoot()}
            disabled={busy}
            className="w-full py-1.5 text-xs text-base-05 bg-base-01 border border-base-02 rounded hover:border-base-03 transition-colors disabled:opacity-50"
          >
            Choose a folder…
          </button>
        </div>
      )}

      {gardens.map((garden) => (
        <div
          key={garden.id}
          className={`flex items-center justify-between rounded border transition-colors ${
            openId === garden.id
              ? 'border-base-0D bg-base-01'
              : 'border-base-02 hover:border-base-03 cursor-pointer clickable'
          }`}
          onClick={openId === garden.id ? undefined : () => void handleOpen(garden.id)}
        >
          <div className="flex-1 flex items-center gap-1.5 px-2 py-1.5 min-w-0">
            <FolderIcon />
            {garden.encrypted && <LockIcon />}
            <span className="text-xs text-base-05 truncate">{garden.name}</span>
          </div>
          {openId === garden.id ? (
            <div className="flex items-center gap-1 pr-1">
              <button
                onClick={(e) => {
                  e.stopPropagation()
                  void reload()
                }}
                disabled={reloading}
                className="px-1.5 py-0.5 text-xs text-base-04 hover:text-base-05 transition-colors disabled:opacity-50"
                title={
                  watching
                    ? 'Tend is watching this folder. Reload anyway.'
                    : 'This browser cannot watch the folder, so changes made outside Tend need a reload.'
                }
              >
                {reloading ? 'Reloading…' : 'Reload'}
              </button>
              <button
                onClick={(e) => {
                  e.stopPropagation()
                  void close()
                }}
                className="px-1.5 py-0.5 text-xs text-base-04 hover:text-base-05 transition-colors"
                title={
                  garden.encrypted
                    ? 'Close this garden and drop its key from memory.'
                    : 'Close this garden.'
                }
              >
                {garden.encrypted ? 'Lock' : 'Close'}
              </button>
              <span className="text-xs text-base-0D">Active</span>
            </div>
          ) : confirmForget === garden.id ? (
            <div className="flex items-center gap-1 pr-1">
              <button
                onClick={(e) => {
                  e.stopPropagation()
                  void forget(garden.id)
                  setConfirmForget(null)
                }}
                className="px-1.5 py-0.5 text-xs text-base-08 bg-base-08/10 rounded hover:bg-base-08/20 transition-colors"
                title="Remove from this list. The folder and its files are left alone."
              >
                Forget
              </button>
              <button
                onClick={(e) => {
                  e.stopPropagation()
                  setConfirmForget(null)
                }}
                className="px-1.5 py-0.5 text-xs text-base-04 hover:text-base-05 transition-colors"
              >
                Cancel
              </button>
            </div>
          ) : (
            <button
              onClick={(e) => {
                e.stopPropagation()
                setConfirmForget(garden.id)
              }}
              className="px-2 py-1.5 text-xs text-base-03 hover:text-base-08 transition-colors"
              title="Remove from this list. The folder and its files are left alone."
            >
              Forget
            </button>
          )}
        </div>
      ))}

      {unlockId && (
        <UnlockGardenFlow
          local
          attempt={attemptUnlock}
          onUnlocked={() => setUnlockId(null)}
          // Opening the garden re-renders this list, so a report shown from
          // here would vanish with it; the app shows it instead.
          onReport={(upgrade) => useUpgradeReportStore.getState().show(upgrade)}
          onCancel={() => {
            setUnlockId(null)
            clearError()
          }}
        />
      )}
    </>
  )
}
