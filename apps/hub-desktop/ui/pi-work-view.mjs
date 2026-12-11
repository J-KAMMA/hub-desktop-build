// 作業の画面の見せ方（純粋な部品）：作業の行（記号＋淡い文言＋山形）・「〇分〇秒 作業しました」・変更の件数。
// 作業の中身（Pi / Codex・承認・記録）には触れない。受け取った記録を短い日本語にするだけ。
import { shortWorkTitle } from './pi-work-history.mjs';
export { shortWorkTitle };
const SVG_NS = 'http://www.w3.org/2000/svg';

const KIND_BY_TOOL = new Map([
  ['hub_read', 'read'], ['hub_read_range', 'read'], ['hub_product_read', 'read'], ['hub_image_ref', 'read'],
  ['hub_list', 'list'], ['hub_fs', 'list'],
  ['hub_write', 'write'], ['hub_fs_write', 'write'], ['hub_create_post', 'write'],
  ['hub_edit', 'edit'],
  ['hub_exec', 'command'], ['hub_shell', 'command'], ['hub_test', 'command'], ['codex_command', 'command'],
  ['claude_command', 'command'], ['claude_file_change', 'edit'], ['claude_read', 'read'], ['claude_list', 'list'], ['claude_search', 'search'],
  ['hub_http', 'http'],
  ['hub_web_search', 'search'], ['hub_search', 'search'], ['hub_catalog_search', 'search'],
  ['hub_pay', 'pay'], ['hub_finish', 'finish']
]);
export const TOOL_KIND_LABELS = Object.freeze({
  read: 'ファイルを読む', list: '一覧を見る', write: 'ファイルを書く', edit: 'ファイルを編集', command: 'コマンドを実行',
  http: '通信する', search: '検索する', pay: '購入を提案', finish: '完了を報告'
});
export function toolKind(name) {
  return KIND_BY_TOOL.get(String(name ?? '')) ?? 'other';
}
/// 「コマンドを実行：npm test」。対象が無ければ動詞だけ。未知の道具は道具名のまま。
export function toolLabel(call) {
  const kind = toolKind(call?.name);
  const verb = TOOL_KIND_LABELS[kind] ?? String(call?.name ?? 'tool');
  const detail = typeof call?.detail === 'string' ? call.detail.replace(/\s+/g, ' ').trim() : '';
  return detail ? `${verb}：${detail}` : verb;
}

const ICON_PATHS = {
  read: ['M7 3h7l4 4v14H7z', 'M14 3v4h4'],
  list: ['M8 6h12M8 12h12M8 18h12', 'M4 6h.01M4 12h.01M4 18h.01'],
  write: ['M7 3h7l4 4v14H7z', 'M10 14h5M12.5 11.5v5'],
  edit: ['M4 20l1-4L16 5l3 3L8 19z', 'M14 7l3 3'],
  command: ['M4 6h16v12H4z', 'M7 10l3 2-3 2M12 15h4'],
  http: ['M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18z', 'M3 12h18M12 3c3 3 3 15 0 18M12 3c-3 3-3 15 0 18'],
  search: ['M11 4a7 7 0 1 0 0 14 7 7 0 0 0 0-14z', 'M16 16l4 4'],
  pay: ['M4 7h16v11H4z', 'M4 11h16'],
  finish: ['M5 12l5 5 9-10'],
  other: ['M12 8v8M8 12h8']
};
export function toolIcon(document, kind) {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24'); svg.setAttribute('aria-hidden', 'true'); svg.setAttribute('class', 'piw-tool-icon');
  for (const d of ICON_PATHS[kind] ?? ICON_PATHS.other) {
    const path = document.createElementNS(SVG_NS, 'path');
    path.setAttribute('d', d); svg.append(path);
  }
  return svg;
}

/// 8秒 / 1分12秒 / 2時間3分。負や数でない値は空。
export function formatDuration(ms) {
  if (!Number.isFinite(ms) || ms < 0) return '';
  const total = Math.round(ms / 1000);
  if (total < 60) return `${total}秒`;
  const minutes = Math.floor(total / 60), seconds = total % 60;
  if (minutes < 60) return seconds ? `${minutes}分${seconds}秒` : `${minutes}分`;
  const hours = Math.floor(minutes / 60), rest = minutes % 60;
  return rest ? `${hours}時間${rest}分` : `${hours}時間`;
}
/// 終わった回の1行：「1分12秒 作業しました」。終了時刻が無ければ時間は添えない。
export function workedText(run) {
  const started = Number(run?.startedAtMs), ended = Number(run?.endedAtMs);
  const duration = Number.isFinite(started) && Number.isFinite(ended) && run?.endedAtMs != null ? formatDuration(ended - started) : '';
  return duration ? `${duration} 作業しました` : '作業しました';
}

/// 回の終わりの変更のまとめ。数は記録されたファイルの件数だけ（行数は差分を開いたときに分かる）。
export function changedFilesOf(run) {
  const items = run?.changes?.items;
  return Array.isArray(items) ? items.length : 0;
}
export function changesSummaryText(count) {
  return `${count} 個のファイルを変更`;
}
