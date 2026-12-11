import { pendingActionsOf, piWorkStatusLabel } from './pi-work.mjs';

const text = (value) => typeof value === 'string' ? value : '';
const object = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);
const labels = { running: '実行中', done: '返答終了', failed: '失敗', cancelled: '中断', stopped_budget: '上限で停止' };
function workspace(value) {
  if (typeof value !== 'string' || !value.trim() || /[\u0000-\u001f\u007f]/.test(value)) return { key: 'unknown:', path: '作業フォルダ不明', name: '作業フォルダ不明' };
  try { encodeURIComponent(value); } catch { return { key: 'unknown:', path: '作業フォルダ不明', name: '作業フォルダ不明' }; }
  // Windows の正規化パスは `\\?\C:\…`（UNC は `\\?\UNC\server\…`）で記録されることがある。同じフォルダを2つに分けない。
  const verbatim = /^[\\/]{2}\?[\\/]/.test(value) ? value.slice(4).replace(/^UNC[\\/]/i, '\\\\') : value;
  const windows = /^[a-z]:/i.test(verbatim) || /^[\\/]{2}/.test(verbatim);
  const slashes = windows ? verbatim.replace(/\\/g, '/') : verbatim;
  const normalized = windows && /^[a-z]:\/$/i.test(slashes) ? slashes : slashes.replace(/\/+$/g, '') || '/';
  const key = `${windows ? 'windows' : 'posix'}:${windows ? normalized.toLowerCase() : normalized}`;
  const name = normalized.split('/').filter(Boolean).at(-1) || value;
  return { key, path: verbatim, name };
}
function status(entry) {
  const { kind, run } = entry;
  const label = kind === 'hub' ? text(piWorkStatusLabel(text(run.status) || null, run.verification)) || '不明' : Object.hasOwn(labels, text(run.status)) ? labels[run.status] : '不明';
  const count = kind === 'hub' ? pendingActionsOf(run).length : 0;
  return { label: kind === 'hub' ? `${label}${count ? ` · 承認待ち ${count}件` : ''}` : ['CLI', label, text(run.agent)].filter(Boolean).join(' · '), priority: count ? 0 : run.status === 'running' ? 1 : 2 };
}
function date(value) {
  const started = new Date(Number.isFinite(value) ? value : NaN);
  return Number.isNaN(started.getTime()) ? null : started;
}
// Dot tone: running -> action, approval -> warning, done/verified -> positive, failed -> danger, cancelled/unknown -> muted.
function tone(entry) {
  if (entry.kind === 'hub' && pendingActionsOf(entry.run).length) return 'approval';
  return { running: 'running', done: 'done', failed: 'failed' }[text(entry.run.status)] ?? 'muted';
}
function when(started, now) {
  if (!started) return '';
  const day = (value) => new Date(value.getFullYear(), value.getMonth(), value.getDate()).getTime();
  const diff = now.getTime() - started.getTime(), days = Math.round((day(now) - day(started)) / 864e5);
  if (diff >= -6e4 && diff < 3e5) return '今';
  if (days === 0) return `${String(started.getHours()).padStart(2, '0')}:${String(started.getMinutes()).padStart(2, '0')}`;
  return days === 1 ? '昨日' : `${started.getMonth() + 1}/${started.getDate()}`;
}
const VISIBLE_ROWS = 5;

// 作業の題：AI が付けた題があればそれ、無ければ依頼文から「作業フォルダに」などの決まり文句を外した短い名前。
const LEADING_BOILERPLATE = [
  /^(?:この|その|現在の|今の)?(?:作業フォルダ|ワークスペース|プロジェクトフォルダ|プロジェクト|フォルダ)(?:の中|内)?(?:にある|にあります|にて|に|で|を|へ|は|の)\s*/u,
  /^(?:次の|以下の|下記の)(?:作業|依頼|内容|こと|指示)?(?:を|は)?(?:お願いします|お願い|してください)?[:：、,]?\s*/u,
  /^(?:お願い|依頼|タスク)[:：]\s*/u
];
export const WORK_TITLE_MAX = 40;
export function shortWorkTitle(prompt, max = WORK_TITLE_MAX) {
  const lines = text(prompt).split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
  const first = lines[0] ?? '';
  let title = first;
  for (let changed = true; changed;) {
    changed = false;
    for (const pattern of LEADING_BOILERPLATE) {
      const next = title.replace(pattern, '');
      if (next !== title && next.trim()) { title = next.trim(); changed = true; }
    }
  }
  const sentence = title.match(/^(.+?[。！？])/u);
  if (sentence && sentence[1].length >= 4) title = sentence[1].replace(/[。]$/u, '');
  title = title.replace(/\s+/g, ' ').trim();
  if (!title) return first ? [...first].slice(0, max).join('') : '無題の作業';
  const chars = [...title];
  return chars.length > max ? `${chars.slice(0, max - 1).join('')}…` : title;
}

// 相対時刻：今 / 5分 / 3時間 / 昨日 / 3日 / 11/02
export function relativeAge(startedMs, now = new Date()) {
  const started = date(startedMs);
  if (!started) return '';
  const diff = now.getTime() - started.getTime();
  if (diff < 6e4) return '今';
  if (diff < 36e5) return `${Math.floor(diff / 6e4)}分`;
  const day = (value) => new Date(value.getFullYear(), value.getMonth(), value.getDate()).getTime();
  const days = Math.round((day(now) - day(started)) / 864e5);
  if (days <= 0) return `${Math.floor(diff / 36e5)}時間`;
  if (days === 1) return '昨日';
  return days < 7 ? `${days}日` : `${started.getMonth() + 1}/${started.getDate()}`;
}

// 一覧の区切り：確認待ち / 動いている / 終わった（作業の一覧は左の列の1か所だけ）
export const STATUS_SECTIONS = [['waiting', '確認待ち'], ['running', '動いている'], ['done', '終わった']];
export function statusSectionOf(entry) {
  if (entry.kind === 'hub' && pendingActionsOf(entry.run).length) return 'waiting';
  return text(entry.run.status) === 'running' ? 'running' : 'done';
}
// 点は 確認待ち＝警告色、動いている＝強調色、失敗＝危険色。それ以外は点なし。
function dotTone(entry) {
  const section = statusSectionOf(entry);
  if (section === 'waiting') return 'approval';
  if (section === 'running') return 'running';
  return text(entry.run.status) === 'failed' ? 'failed' : 'none';
}
const DONE_VISIBLE = 12;
function statusList({ document, all, search, selectedId, busy, onSelect, onDelete, openGroups, now, interruptedIds, titleOf }) {
  const buckets = new Map(STATUS_SECTIONS.map(([key]) => [key, []]));
  for (const [index, entry] of all.entries()) {
    const run = entry.run, state = status(entry), title = titleOf(run);
    if (search && ![title, run.prompt, run.workspace, run.model, run.agent, run.status, state.label].some((value) => text(value).toLocaleLowerCase().includes(search))) continue;
    buckets.get(statusSectionOf(entry)).push({ entry, state, index, title, started: date(run.startedAtMs) });
  }
  const nodes = [];
  for (const [key, label] of STATUS_SECTIONS) {
    const rows = buckets.get(key).sort((a, b) => (b.started?.getTime() ?? -Infinity) - (a.started?.getTime() ?? -Infinity) || a.index - b.index);
    if (!rows.length) continue;
    const section = document.createElement('section');
    section.className = 'piw-history-section'; section.dataset.section = key;
    const heading = document.createElement('h3');
    heading.className = 'piw-history-section-title'; heading.textContent = label;
    section.append(heading);
    const moreKey = `more:status:${key}`;
    const forced = Boolean(search) || key !== 'done' || rows.slice(DONE_VISIBLE).some(({ entry }) => entry.kind === 'hub' && entry.run.id === selectedId);
    const buttons = [];
    for (const { entry, state, title, started } of rows) {
      const run = entry.run, wrap = document.createElement('div'), button = document.createElement('button');
      wrap.className = 'piw-history-row';
      button.type = 'button'; button.className = 'piw-history-item'; button.disabled = Boolean(busy);
      button.dataset.kind = entry.kind; button.dataset.runId = text(run.id);
      button.title = [text(run.prompt).trim() || title, text(run.workspace).trim(), state.label, started ? started.toLocaleString('ja-JP', { year: 'numeric', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' }) : '日時不明', text(run.model)].filter(Boolean).join('\n');
      if (entry.kind === 'hub' && selectedId !== null && run.id === selectedId) button.setAttribute('aria-current', 'true');
      const dot = document.createElement('span');
      dot.className = 'piw-history-dot'; dot.dataset.tone = dotTone(entry); dot.setAttribute('aria-hidden', 'true');
      const name = document.createElement('span');
      name.className = 'piw-history-title'; name.textContent = title; name.title = title;
      button.append(dot, name);
      if (entry.kind === 'hub' && interruptedIds?.has(run.id) && text(run.status) !== 'running') {
        const badge = document.createElement('span');
        badge.className = 'piw-history-badge'; badge.textContent = '中断';
        button.append(badge);
      }
      const time = document.createElement('span');
      time.className = 'piw-history-time'; time.textContent = relativeAge(run.startedAtMs, now);
      button.append(time);
      button.onclick = () => { if (!button.disabled && typeof onSelect === 'function') onSelect(entry); };
      wrap.append(button);
      // 行にカーソルを乗せると時刻が「⋯」に変わる。1回目で確認に変わり、2回目で消す。実行中・確認待ちは消せない。
      if (typeof onDelete === 'function' && (entry.kind === 'hub' || entry.kind === 'cli') && text(run.status) !== 'running' && !pendingActionsOf(run).length) {
        const menu = document.createElement('button');
        menu.type = 'button'; menu.className = 'piw-history-menu'; menu.disabled = Boolean(busy);
        menu.textContent = '⋯'; menu.setAttribute('aria-label', 'この作業を削除'); menu.title = 'この作業を削除';
        let armed = false;
        const disarm = () => { armed = false; menu.textContent = '⋯'; delete menu.dataset.armed; menu.setAttribute('aria-label', 'この作業を削除'); };
        menu.onclick = () => {
          if (menu.disabled) return;
          if (!armed) { armed = true; menu.textContent = '削除'; menu.dataset.armed = 'true'; menu.setAttribute('aria-label', '本当に削除する'); return; }
          menu.disabled = true; onDelete(entry);
        };
        menu.addEventListener('blur', disarm); wrap.addEventListener('mouseleave', disarm);
        wrap.append(menu);
      }
      buttons.push(wrap); section.append(wrap);
    }
    if (buttons.length > DONE_VISIBLE && !forced) {
      const more = document.createElement('button');
      more.type = 'button'; more.className = 'piw-history-more';
      const apply = () => {
        const open = Boolean(openGroups.get(moreKey));
        buttons.forEach((row, i) => { row.hidden = !open && i >= DONE_VISIBLE; });
        more.textContent = open ? 'たたむ' : `残り ${buttons.length - DONE_VISIBLE} 件を表示`; more.setAttribute('aria-expanded', String(open));
      };
      more.onclick = () => { openGroups.set(moreKey, !openGroups.get(moreKey)); apply(); };
      apply(); section.append(more);
    }
    nodes.push(section);
  }
  if (!nodes.length) {
    const empty = document.createElement('p'); empty.className = 'meta piw-history-empty';
    const mark = document.createElementNS('http://www.w3.org/2000/svg', 'svg'); mark.setAttribute('viewBox', '0 0 24 24'); mark.setAttribute('class', 'ic'); mark.setAttribute('aria-hidden', 'true');
    const path = document.createElementNS('http://www.w3.org/2000/svg', 'path'); path.setAttribute('d', 'M3.5 12a8.5 8.5 0 1 0 2.6-6.1M3.5 4v4.2h4.2M12 7.5V12l3 2'); mark.append(path);
    empty.append(mark, document.createTextNode(all.length ? '該当する作業はありません' : '作業はまだありません')); nodes.push(empty);
  }
  return nodes;
}

// groupBy: 'date' は会話の一覧の型（今日 / 過去7日 / それ以前）。既定の 'folder' は作業フォルダごと。
const DATE_GROUPS = [['today', '今日'], ['week', '過去7日'], ['older', 'それ以前']];
function dateBucket(started, now) {
  if (!started) return 'older';
  const day = (value) => new Date(value.getFullYear(), value.getMonth(), value.getDate()).getTime();
  const days = Math.round((day(now) - day(started)) / 864e5);
  return days <= 0 ? 'today' : days <= 7 ? 'week' : 'older';
}
export function renderPiWorkHistory({ document, entries, query = '', selectedId = null, busy = false, onSelect, onDelete = null, openGroups = new Map(), now = new Date(), groupBy = 'folder', interruptedIds = null, titleOf = (run) => shortWorkTitle(run.prompt) }) {
  const all = (Array.isArray(entries) ? entries : []).filter((entry) => object(entry) && ['hub', 'cli'].includes(entry.kind) && object(entry.run) && text(entry.run.id).trim().length > 0);
  const search = text(query).trim().toLocaleLowerCase();
  if (groupBy === 'status') return statusList({ document, all, search, selectedId, busy, onSelect, onDelete, openGroups, now, interruptedIds, titleOf });
  const groups = new Map();
  for (const [index, entry] of all.entries()) {
    const run = entry.run, place = workspace(run.workspace), state = status(entry);
    if (search && ![run.prompt, run.workspace, run.model, run.agent, run.status, state.label].some((value) => text(value).toLocaleLowerCase().includes(search))) continue;
    const started = date(run.startedAtMs);
    const bucket = groupBy === 'date' ? dateBucket(started, now) : null;
    const target = bucket ? { key: `date:${bucket}`, path: DATE_GROUPS.find(([key]) => key === bucket)[1], name: DATE_GROUPS.find(([key]) => key === bucket)[1], order: DATE_GROUPS.findIndex(([key]) => key === bucket) } : place;
    if (!groups.has(target.key)) groups.set(target.key, { ...target, rows: [] });
    groups.get(target.key).rows.push({ entry, state, index, started, folder: place.path });
  }
  if (groupBy === 'date') {
    const ordered = [...groups.entries()].sort((a, b) => a[1].order - b[1].order);
    groups.clear();
    for (const [key, value] of ordered) groups.set(key, value);
  }
  const nodes = [];
  // 同じ名前のフォルダが複数あるときは、親フォルダ名を添えて見分けられるようにする。
  const nameCount = new Map();
  for (const group of groups.values()) nameCount.set(group.name, (nameCount.get(group.name) ?? 0) + 1);
  const parentOf = path => { const parts = text(path).split(/[\\/]+/).filter(Boolean); return parts.length > 1 ? parts.at(-2) : ''; };
  for (const group of groups.values()) {
    const details = document.createElement('details');
    details.className = 'piw-history-project';
    details.dataset.workspaceKey = group.key;
    const selected = selectedId !== null && group.rows.some(({ entry }) => entry.kind === 'hub' && entry.run.id === selectedId);
    const attention = group.rows.some(({ state }) => state.priority < 2);
    details.open = Boolean(search) || (openGroups.has(group.key) ? Boolean(openGroups.get(group.key)) : selected || attention || nodes.length === 0 || (groupBy === 'date' && group.key !== 'date:older'));
    const heading = document.createElement('summary');
    heading.className = 'piw-history-project-head'; heading.title = group.path;
    const name = document.createElement('span');
    name.className = 'piw-history-project-name'; name.textContent = group.name;
    const count = document.createElement('span');
    count.className = 'piw-history-count'; count.textContent = String(group.rows.length);
    heading.append(name);
    if (nameCount.get(group.name) > 1 && parentOf(group.path)) {
      const parent = document.createElement('span');
      parent.className = 'piw-history-project-parent'; parent.textContent = parentOf(group.path);
      heading.append(parent);
    }
    heading.append(count); details.append(heading);
    let lastOpen = details.open;
    details.addEventListener('toggle', () => { if (!search && details.open !== lastOpen) openGroups.set(group.key, details.open); lastOpen = details.open; });
    const ordered = [...group.rows].sort((a, b) => a.state.priority - b.state.priority || (b.started?.getTime() ?? -Infinity) - (a.started?.getTime() ?? -Infinity) || a.index - b.index);
    const moreKey = `more:${group.key}`;
    const forced = Boolean(search) || ordered.slice(VISIBLE_ROWS).some(({ entry }) => entry.kind === 'hub' && entry.run.id === selectedId);
    const rows = [];
    for (const { entry, state, started, folder } of ordered) {
      const run = entry.run, button = document.createElement('button');
      button.type = 'button'; button.className = 'piw-history-item'; button.disabled = Boolean(busy);
      button.dataset.kind = entry.kind; button.dataset.runId = text(run.id);
      const prompt = text(run.prompt).trim().replace(/\s+/g, ' ') || '無題の実行';
      button.title = [text(run.prompt) || '無題の実行', groupBy === 'date' ? folder : '', state.label, started ? started.toLocaleString('ja-JP', { year: 'numeric', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' }) : '日時不明', text(run.model)].filter(Boolean).join('\n');
      if (entry.kind === 'hub' && selectedId !== null && run.id === selectedId) button.setAttribute('aria-current', 'true');
      const dot = document.createElement('span');
      dot.className = 'piw-history-dot'; dot.dataset.tone = tone(entry); dot.setAttribute('aria-hidden', 'true');
      const title = document.createElement('span');
      title.className = 'piw-history-title'; title.textContent = prompt; title.title = prompt;
      const time = document.createElement('span');
      time.className = 'piw-history-time'; time.textContent = when(started, now);
      button.append(dot, title);
      if (entry.kind === 'hub' && interruptedIds?.has(run.id) && text(run.status) !== 'running') {
        const badge = document.createElement('span');
        badge.className = 'piw-history-badge'; badge.textContent = '中断';
        button.append(badge);
      }
      button.append(time);
      button.onclick = () => { if (!button.disabled && typeof onSelect === 'function') onSelect(entry); };
      rows.push(button); details.append(button);
      // 選んでいる作業の下にだけ出す。1回目で確認に変わり、2回目で消す。実行中は消せない。
      if (typeof onDelete === 'function' && entry.kind === 'hub' && selectedId !== null && run.id === selectedId && text(run.status) !== 'running' && !pendingActionsOf(run).length) {
        const remove = document.createElement('button');
        remove.type = 'button'; remove.className = 'piw-history-delete'; remove.disabled = Boolean(busy);
        remove.textContent = 'この作業記録を削除';
        let armed = false;
        remove.onclick = () => {
          if (remove.disabled) return;
          if (!armed) { armed = true; remove.textContent = '本当に削除する'; remove.dataset.armed = 'true'; return; }
          remove.disabled = true; onDelete(entry);
        };
        details.append(remove);
      }
    }
    if (rows.length > VISIBLE_ROWS && !forced) {
      const more = document.createElement('button');
      more.type = 'button'; more.className = 'piw-history-more';
      const apply = () => {
        const open = Boolean(openGroups.get(moreKey));
        rows.forEach((row, i) => { row.hidden = !open && i >= VISIBLE_ROWS; });
        more.textContent = open ? 'たたむ' : `残り ${rows.length - VISIBLE_ROWS} 件を表示`; more.setAttribute('aria-expanded', String(open));
      };
      more.onclick = () => { openGroups.set(moreKey, !openGroups.get(moreKey)); apply(); };
      apply(); details.append(more);
    }
    nodes.push(details);
  }
  if (!nodes.length) {
    const empty = document.createElement('p'); empty.className = 'meta'; empty.textContent = all.length ? '該当する作業はありません' : '作業履歴はまだありません'; nodes.push(empty);
  }
  return nodes;
}
