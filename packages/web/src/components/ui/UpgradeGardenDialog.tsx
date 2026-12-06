// SPDX-License-Identifier: MIT WITH Commons-Clause
//
// What upgrading a garden's encryption means, said before anything changes —
// and, afterwards, what the upgrade could not do.
//
// Gardens created before Tend moved to post-quantum keys are encrypted to an
// X25519 key. Such a garden does not open until it is upgraded, and the upgrade
// rewrites every note, so it is not something to do behind the person's back:
// the passphrase is accepted, this is shown, and only Continue touches the
// folder. Cancel leaves the garden locked and exactly as it was.
//
// Same shape as the encrypt-a-garden dialog, and the same component underneath.
// The content is here; GardenChoiceDialog owns the format.

import { GardenChoiceDialog } from './GardenChoiceDialog'
import type { UpgradeSummary } from '../../lib/gardenUnlock'
import { useUpgradeReportStore } from '../../stores/upgradeReportStore'

function KeyIcon() {
  return (
    <svg
      className="w-5 h-5 text-base-0A"
      fill="none"
      viewBox="0 0 24 24"
      stroke="currentColor"
      strokeWidth={2}
      aria-hidden="true"
    >
      <path
        strokeLinecap="round"
        strokeLinejoin="round"
        d="M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z"
      />
    </svg>
  )
}

interface UpgradeGardenDialogProps {
  /**
   * True for a garden kept in a local folder, where the browser does the
   * rewriting; false where the server does.
   */
  local: boolean
  /** The upgrade is running. */
  busy?: boolean
  /** Why the last attempt failed. */
  error?: string | null
  onContinue: () => void
  /** Leave the garden locked and unchanged. */
  onCancel: () => void
}

export function UpgradeGardenDialog({
  local,
  busy = false,
  error,
  onContinue,
  onCancel,
}: UpgradeGardenDialogProps) {
  return (
    <GardenChoiceDialog
      icon={<KeyIcon />}
      title="Upgrade this garden's encryption"
      intro="Your passphrase is correct. This garden's notes are encrypted to an older kind of key, which a future quantum computer could break. Tend now uses a post-quantum key, and the garden has to move to one before it opens."
      bullets={[
        <>
          <strong className="text-base-05">Every note is re-encrypted where it is.</strong> Same
          passphrase, same files, same names; only the encryption changes. It usually takes a
          few seconds.{' '}
          {local ? 'Keep this tab open until it finishes.' : 'The server does the work.'}
        </>,
        <>
          <strong className="text-base-05">The old key is kept, for reading only.</strong> It
          stays in the garden's key file, behind your passphrase, so earlier copies of your
          notes can still be opened. Nothing is encrypted to it again.
        </>,
        <>
          <strong className="text-base-05">Copies made before now are not changed.</strong>{' '}
          Anything already in a backup or pushed to a git remote is still encrypted the old
          way. The upgrade protects what is in the garden from here on.
        </>,
        <>
          <strong className="text-base-05">Other tools must be current.</strong> Reading the
          upgraded files by hand needs <code className="text-base-0C">age</code> 1.3 or later,
          and an older Tend can no longer open this garden.
        </>,
      ]}
      note="If you cancel, the garden stays locked and nothing is changed."
      error={error}
      continueLabel="Upgrade and open"
      busy={busy}
      busyLabel="Upgrading..."
      onContinue={onContinue}
      onCancel={onCancel}
    />
  )
}

/**
 * Shows a report parked in the upgrade-report store. Mounted once, at the top
 * of the app; see that store for why a local garden's report has to live there.
 */
export function UpgradeReportHost() {
  const report = useUpgradeReportStore((s) => s.report)
  const dismiss = useUpgradeReportStore((s) => s.dismiss)

  if (!report) return null
  return <UpgradeReportDialog upgrade={report} onContinue={dismiss} />
}

/** At most this many unreadable files are named; the rest are counted. */
const NAMED = 8

interface UpgradeReportDialogProps {
  upgrade: UpgradeSummary
  /** The garden is already open; this only closes the report. */
  onContinue: () => void
}

/**
 * Shown after an upgrade that has something to report. The garden is open
 * behind it; there is no Cancel because there is nothing left to cancel.
 */
export function UpgradeReportDialog({ upgrade, onContinue }: UpgradeReportDialogProps) {
  const { rewritten, unreadable, pending } = upgrade
  const named = unreadable.slice(0, NAMED)
  const more = unreadable.length - named.length

  return (
    <GardenChoiceDialog
      icon={<KeyIcon />}
      title="Encryption upgraded, with exceptions"
      intro={`${rewritten} ${rewritten === 1 ? 'note was' : 'notes were'} re-encrypted and the garden is open.`}
      bullets={[
        ...(unreadable.length > 0
          ? [
              <>
                <strong className="text-base-08">
                  {unreadable.length} {unreadable.length === 1 ? 'file' : 'files'} could not be
                  read
                </strong>{' '}
                with this garden's keys, so {unreadable.length === 1 ? 'it was' : 'they were'}{' '}
                left exactly as {unreadable.length === 1 ? 'it was' : 'they were'}:{' '}
                {named.map((path, i) => (
                  <span key={path}>
                    {i > 0 && ', '}
                    <code className="text-base-0C">{path}</code>
                  </span>
                ))}
                {more > 0 && `, and ${more} more`}. They were unreadable before the upgrade too.
              </>,
            ]
          : []),
        ...(pending
          ? [
              <>
                <strong className="text-base-05">Part of the upgrade is still to do.</strong> It
                was interrupted before every file was rewritten. Nothing is lost — every note
                still opens — and it carries on the next time you unlock this garden.
              </>,
            ]
          : []),
      ]}
      continueLabel="Open garden"
      onContinue={onContinue}
    />
  )
}
