// 「⋯」のメニュー：目標・アイデア・ライブラリ・環境とツール。列の真ん中に置かず、見出しの「⋯」から開く。
// メニューは画面に固定して置き、押した「⋯」のそばに出す（右列でも全画面でも同じ部品）。右から左の言語では左右を反転する。
export function placeMenu({ rect, width, height, viewport, rtl, gap = 4, margin = 8 }) {
  const clamp = (value, min, max) => Math.max(min, Math.min(value, Math.max(min, max)));
  const left = clamp(rtl ? rect.left : rect.right - width, margin, viewport.width - width - margin);
  const below = rect.bottom + gap, above = rect.top - gap - height;
  const top = below + height + margin <= viewport.height || above < margin ? clamp(below, margin, viewport.height - height - margin) : above;
  return { left: Math.round(left), top: Math.round(top) };
}

export function bindOtherMenu(document, { menu, triggers }) {
  const view = document.defaultView;
  const buttons = triggers.filter(Boolean);
  const set = (open, trigger = null) => {
    if (open === !menu.hidden) return;
    menu.hidden = !open;
    for (const button of buttons) button.setAttribute('aria-expanded', String(open && button === trigger));
    if (!open) return;
    const rect = trigger.getBoundingClientRect();
    menu.style.visibility = 'hidden'; menu.style.left = '0px'; menu.style.top = '0px';
    const box = menu.getBoundingClientRect();
    const spot = placeMenu({ rect, width: box.width, height: box.height, viewport: { width: view.innerWidth, height: view.innerHeight }, rtl: document.documentElement.dir === 'rtl' });
    menu.style.left = `${spot.left}px`; menu.style.top = `${spot.top}px`; menu.style.visibility = '';
    menu.querySelector('button')?.focus({ preventScroll: true });
  };
  const toggle = (button) => () => set(menu.hidden, button);
  const onClick = [];
  for (const button of buttons) { const fn = toggle(button); onClick.push([button, fn]); button.addEventListener('click', fn); }
  const outside = (event) => { if (!menu.hidden && !menu.contains(event.target) && !buttons.some((button) => button.contains(event.target))) set(false); };
  const escape = (event) => { if (event.key === 'Escape' && !menu.hidden) { const owner = buttons.find((button) => button.getAttribute('aria-expanded') === 'true'); set(false); owner?.focus(); } };
  const choose = (event) => { if (event.target.closest?.('button')) set(false); };
  const resize = () => set(false);
  document.addEventListener('pointerdown', outside, true); document.addEventListener('keydown', escape);
  menu.addEventListener('click', choose); view.addEventListener('resize', resize);
  return { close: () => set(false), isOpen: () => !menu.hidden,
    destroy() { for (const [button, fn] of onClick) button.removeEventListener('click', fn); document.removeEventListener('pointerdown', outside, true); document.removeEventListener('keydown', escape); menu.removeEventListener('click', choose); view.removeEventListener('resize', resize); } };
}
