// App-drawn strip above a page that went fullscreen. Rust leaves this band uncovered, so the page cannot paint over it.
export function fullscreenStripText(origin) {
  const shown = typeof origin === 'string' && /^https?:\/\/[^\s]{1,200}$/.test(origin) ? origin : '';
  return `${shown}  Escで戻る`.trim();
}

export function installFullscreenStrip({ doc, listen }) {
  let strip = null;
  const remove = () => { strip?.remove(); strip = null; };
  const show = origin => {
    if (!strip) {
      strip = doc.createElement('div');
      strip.setAttribute('role', 'status');
      const style = strip.style;
      style.position = 'fixed'; style.top = '0'; style.left = '0'; style.right = '0'; style.height = '28px';
      style.zIndex = '2147483647'; style.display = 'flex'; style.alignItems = 'center'; style.justifyContent = 'center';
      style.background = 'var(--surface-sunken)'; style.color = 'var(--text)'; style.fontSize = 'var(--type-caption)';
      style.borderBottom = '1px solid var(--line)'; style.overflow = 'hidden'; style.whiteSpace = 'nowrap'; style.textOverflow = 'ellipsis';
      doc.body.append(strip);
    }
    strip.textContent = fullscreenStripText(origin);
  };
  listen('browser-fullscreen-notice', event => {
    if (event.payload === null || event.payload === undefined) remove();
    else show(event.payload);
  });
  return { remove };
}
