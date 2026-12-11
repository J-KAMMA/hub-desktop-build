// Screen headings after a language change (2026-12-10 UI audit, finding 9).
// The app writes a heading's text itself when a screen opens (app.js setView: head.textContent = title, where title was read from the
// already translated sidebar label). The i18n engine only restores text it translated itself, so after ar -> ja three headings stayed Arabic.
// This keeps each heading's original (Japanese) text from before the app touches it and puts it back at the start of every language
// switch; the engine then translates it for the new language like any other string. i18n.mjs itself is a generated copy (see sync-ui-i18n.mjs).

import { normalizeLocale } from './i18n.mjs';

export function keepHeadingSources({ document, i18n, selector = '.page-title' }) {
  const sources = new Map();
  for (const node of document.querySelectorAll(selector)) sources.set(node, i18n.source(node));
  const setLocale = i18n.setLocale.bind(i18n);
  i18n.setLocale = (next) => {
    if (normalizeLocale(next) === i18n.locale()) return setLocale(next); // nothing switches, so nothing would translate the restored text again
    for (const [node, source] of sources) if (node.isConnected && node.textContent !== source) node.textContent = source;
    return setLocale(next);
  };
  return { sources };
}
