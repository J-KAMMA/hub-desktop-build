// 動画の棚・空の状態の部品（2026-11-02、デスクトップ仕様 §3.4 と DESIGN-SYSTEM のメディアタイル／状態）。
// 札そのもの（createVideoCard）と骨組み（createVideoSkeletons）は video-home.mjs。ここは棚の枠と、静かな空の状態だけ。
// 空の状態：記号と短い題だけ・副ボタンは多くて1つ。説明の文は置かない。読み込み中の文は出さない（骨組みを使う）。

const el = (document, tag, className, text) => {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
};

/** 画面ごとの空の状態の文言。action があるときだけボタンを1つ出す（行き先は呼び出し側）。 */
export const VIDEO_EMPTY = Object.freeze({
  home: Object.freeze({ title: '動画はまだありません' }),
  filtered: Object.freeze({ title: '条件に一致する動画はありません' }),
  shorts: Object.freeze({ title: '60秒以下の動画はまだありません' }),
  subscriptions: Object.freeze({ title: 'フォロー中の新着はまだありません' }),
  history: Object.freeze({ title: '見た動画はまだありません' }),
  later: Object.freeze({ title: 'あとで見る動画はありません' }),
  playlists: Object.freeze({ title: '再生リストはまだありません' }),
  error: Object.freeze({ title: '読み込めませんでした', action: 'もう一度' }),
});

/** 表示モードと状態から、空の状態の文言を選ぶ。 */
export function emptyFor({ mode = 'home', failed = false, filtered = false } = {}) {
  if (failed) return VIDEO_EMPTY.error;
  if (mode === 'home') return filtered ? VIDEO_EMPTY.filtered : VIDEO_EMPTY.home;
  return VIDEO_EMPTY[mode] ?? VIDEO_EMPTY.home;
}

/** 静かな空の状態：記号と短い題だけ（フィードの空と同じ。説明の文は置かない）。spec は {title, action?}。action があれば副ボタンを1つだけ（onAction で動く）。 */
export function createVideoEmpty(document, spec, { onAction = null } = {}) {
  const box = el(document, 'div', 'state-panel vt-empty');
  box.setAttribute('role', 'status');
  const iconNode = el(document, 'span', 'state-icon');
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '1.6');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  const frame = document.createElementNS('http://www.w3.org/2000/svg', 'rect');
  for (const [k, v] of [['x', '3'], ['y', '5'], ['width', '18'], ['height', '14'], ['rx', '2']]) frame.setAttribute(k, v);
  const play = document.createElementNS('http://www.w3.org/2000/svg', 'path');
  play.setAttribute('d', 'm10 9 5 3-5 3V9Z');
  svg.append(frame, play);
  iconNode.append(svg);
  box.append(iconNode, el(document, 'p', 'state-title vt-empty-title', spec.title));
  if (spec.action && typeof onAction === 'function') {
    const button = el(document, 'button', 'vt-empty-action', spec.action);
    button.type = 'button';
    button.onclick = () => onAction();
    box.append(button);
  }
  return box;
}

/** 棚：見出しと、16:9 の札の格子。札は呼び出し側が作る（createVideoCard / createVideoSkeletons）。 */
export function createVideoShelf(document, title, nodes, { skeleton = false } = {}) {
  const section = el(document, 'section', `vt-shelf${skeleton ? ' is-loading' : ''}`);
  if (title) section.setAttribute('aria-label', title);
  const grid = el(document, 'div', 'vt-grid');
  grid.append(...nodes);
  if (title) section.append(el(document, 'h3', 'vt-shelf-title', title));
  section.append(grid);
  return section;
}
