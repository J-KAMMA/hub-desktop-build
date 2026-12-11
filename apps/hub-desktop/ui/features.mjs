// Build features reported by Rust (`desktop_features`). The window only reads them; it cannot set them.
//
// DEX (RealDEX swap and bridge) is development-only (2026-12-12, owner decision). A public build is compiled without the
// Cargo feature `dex`: `realdex_fetch` does not exist there, and this module then reports `dex: false`, so the window
// renders no swap entry (rail icon, sidebar row, wallet tab, "me" link) and never loads rail-swap.mjs or realdex.mjs.
// Anything unreadable counts as "off".

export const DEX_ENTRY_SELECTOR = '[data-feature="dex"]';

let current = Object.freeze({ dex: false });

export const readFeatureFlags = (value) => Object.freeze({ dex: value?.dex === true });

/** Asks Rust once. A missing command, an error or any other answer leaves every feature off. */
export async function loadFeatures(invoke) {
  let value = null;
  try { value = await invoke("desktop_features"); } catch { value = null; }
  current = readFeatureFlags(value);
  return current;
}

/** The flags of this build. Off until `loadFeatures` (or `setFeatures`, for tests) says otherwise. */
export const features = () => current;
export const dexEnabled = () => current.dex === true;
export function setFeatures(value) { current = readFeatureFlags(value); return current; }

/** Removes every DEX entry of a document when DEX is off. Entries carry `data-feature="dex"` in index.html. */
export function applyFeatures(document, flags = current) {
  if (flags.dex === true) return 0;
  const entries = [...document.querySelectorAll(DEX_ENTRY_SELECTOR)];
  for (const entry of entries) entry.remove();
  return entries.length;
}
