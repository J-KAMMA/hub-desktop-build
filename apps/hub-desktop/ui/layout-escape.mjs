// Esc and the docked right panel (2026-12-10 UI audit, finding 5).
// Wide windows (1041+) dock the right panel beside the page; Esc pressed anywhere on the page must not remove it.
// It closes only when focus is inside the panel. The narrow overlays (panel or sidebar floating over the page, with a backdrop)
// keep closing on Esc from anywhere, and an open dialog keeps its own Esc.

/**
 * @param {{ key: string, defaultPrevented?: boolean, dialogOpen: boolean, targetInDialog: boolean, railOpen: boolean, railDocked: boolean, focusInRail: boolean, sidebarOverlayOpen: boolean }} state
 */
export function escapeClosesLayoutOverlay(state) {
  if (state.key !== 'Escape' || state.defaultPrevented || state.dialogOpen || state.targetInDialog) return false;
  if (state.sidebarOverlayOpen) return true;
  if (!state.railOpen) return false;
  return !state.railDocked || state.focusInRail;
}
