// SPDX-License-Identifier: MIT WITH Commons-Clause
//
// An encryption-upgrade report waiting to be read.
//
// Where a garden is unlocked by a server request, the report is shown before
// the client moves to the garden, by the dialogs that did the unlocking. A
// local-folder garden is different: unlocking it *is* opening it, and opening
// it re-renders the sidebar that owned those dialogs, taking the report with
// them. So for that case the report is parked here and shown from the top of
// the app, where nothing the garden does can unmount it.

import { create } from 'zustand'
import type { UpgradeSummary } from '../lib/gardenUnlock'

interface UpgradeReportState {
  /** The report to show, or null when there is none. */
  report: UpgradeSummary | null
  show: (report: UpgradeSummary) => void
  dismiss: () => void
}

export const useUpgradeReportStore = create<UpgradeReportState>()((set) => ({
  report: null,
  show: (report) => set({ report }),
  dismiss: () => set({ report: null }),
}))
