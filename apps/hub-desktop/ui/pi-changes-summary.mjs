// 回の終わりの変更のまとめ：ファイルごとの「+増えた −減った」行数（上位5件）と「変更を見る」。
// 行数は保存された差分（pi_work_diff）から数える。取れなければ行数は出さず、件数だけを出す。
import { validatePiChangeSnapshot, validatePiChangeDiff } from './pi-changes.mjs';

export const SUMMARY_ROWS = 5;

const CELL_LIMIT = 4_000_000;

const linesOf = (text) => (text === '' ? [] : text.split('\n'));
/// 追加・削除の行数。前後の同じ行を外し、中ほどは最長共通部分列（大きすぎれば全部入れ替え）で数える。
export function lineDelta(before, after) {
  const a = linesOf(before), b = linesOf(after);
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let endA = a.length, endB = b.length;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) { endA--; endB--; }
  const midA = a.slice(start, endA), midB = b.slice(start, endB);
  if (!midA.length || !midB.length || midA.length * midB.length > CELL_LIMIT) return { added: midB.length, removed: midA.length };
  let previous = new Uint32Array(midB.length + 1), row = new Uint32Array(midB.length + 1);
  for (let i = 1; i <= midA.length; i++) {
    for (let j = 1; j <= midB.length; j++) row[j] = midA[i - 1] === midB[j - 1] ? previous[j - 1] + 1 : Math.max(previous[j], row[j - 1]);
    [previous, row] = [row, previous];
  }
  const common = previous[midB.length];
  return { added: midB.length - common, removed: midA.length - common };
}

/// 表示だけ（純粋）。rows = [{ path, added, removed }]（added が null なら行数なし）、total = 全件数。
export function renderChangeSummary({ document, rows, total, onOpen, text = (count) => `${count} 個のファイルを変更`, openLabel = '変更を見る' }) {
  const box = document.createElement('div'); box.className = 'piw-changes-summary';
  const head = document.createElement('div'); head.className = 'piw-cs-head';
  const label = document.createElement('span'); label.textContent = text(total);
  const open = document.createElement('button'); open.type = 'button'; open.className = 'piw-changes-open'; open.textContent = openLabel;
  open.addEventListener('click', () => onOpen?.());
  head.append(label, open); box.append(head);
  if (rows.length) {
    const list = document.createElement('ul'); list.className = 'piw-cs-list';
    for (const row of rows) {
      const li = document.createElement('li'); li.className = 'piw-cs-row';
      const path = document.createElement('span'); path.className = 'piw-cs-path'; path.textContent = row.path; path.title = row.path;
      li.append(path);
      if (Number.isSafeInteger(row.added) && Number.isSafeInteger(row.removed)) {
        const add = document.createElement('span'); add.className = 'piw-cs-add'; add.textContent = `+${row.added}`;
        const del = document.createElement('span'); del.className = 'piw-cs-del'; del.textContent = `−${row.removed}`;
        li.append(add, del);
      }
      list.append(li);
    }
    box.append(list);
    if (total > rows.length) { const more = document.createElement('button'); more.type = 'button'; more.className = 'piw-cs-more'; more.textContent = `ほか${total - rows.length}件`; more.addEventListener('click', () => onOpen?.()); box.append(more); }
  }
  return box;
}

/// 実物：run の変更から上位 SUMMARY_ROWS 件の差分を読んで行数を出す。読めたものから順に入る。
export function createChangeSummary({ document, run, invoke, isCurrent = () => true, onOpen, text, openLabel, cache = new Map() }) {
  let snapshot = null;
  try { snapshot = validatePiChangeSnapshot(run); } catch { snapshot = null; }
  const items = snapshot?.items ?? [];
  const total = items.length;
  const top = items.slice(0, SUMMARY_ROWS);
  const cacheKey = (item) => `${snapshot.runId}:${item.id}:${item.afterSha256}`;
  const rows = top.map((item) => ({ path: item.path, ...(cache.get(cacheKey(item)) ?? { added: null, removed: null }) }));
  let element = renderChangeSummary({ document, rows, total, onOpen, text, openLabel });
  const swap = () => { if (!isCurrent()) return; const next = renderChangeSummary({ document, rows, total, onOpen, text, openLabel }); element.replaceWith(next); element = next; handle.element = next; };
  const handle = { element, ready: Promise.resolve() };
  handle.ready = (async () => {
    if (!snapshot) return;
    await Promise.all(top.map(async (item, index) => {
      if (rows[index].added !== null) return;
      try {
        const raw = await invoke('pi_work_diff', { runId: snapshot.runId, changeId: item.id });
        const diff = await validatePiChangeDiff(raw, snapshot, item);
        const delta = lineDelta(diff.before, diff.after);
        rows[index] = { path: item.path, added: delta.added, removed: delta.removed };
        cache.set(cacheKey(item), delta);
        if (cache.size > 200) cache.delete(cache.keys().next().value);
      } catch { /* 行数は出さず、パスだけを残す */ }
    }));
    if (rows.some((row) => row.added !== null)) swap();
  })();
  return handle;
}
