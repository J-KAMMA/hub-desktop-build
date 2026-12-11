// 保存した検索（アカウントに保存、docs/hub-information-architecture/DESIGN.md 3.1・第3段）の呼び出し口。
// 読みは hub_detail の固定名 me_saved_searches、書きは hub_client_action の saved_search_*（Rust が形を閉じて検査する）。
// 検索語は利用者のデータなので、失敗の中身もログに出さず、呼び出し側へは成否だけを返す。
// 端末（localStorage）の保存は1回だけアカウントへ移す。件数を見せて確認してから呼ぶ（取り込み後に端末の分を消すのは呼び出し側）。

// 空の絞り込みは条件ではないので送らない（通貨の既定値だけ残る形を条件と数えない）。
const stripValue = (value) => ({ ...value, filters: Object.fromEntries(Object.entries(value.filters ?? {}).filter(([, text]) => typeof text === 'string' && text !== '')) });
const withoutEmptyFilters = (item) => ({ name: item.name, value: stripValue(item.value) });

/** @param {(command: string, args?: object) => Promise<any>} invoke */
export function createAccountSavedSearches(invoke) {
  const action = (name, extra) => invoke('hub_client_action', { action: name, ...extra });
  return {
    async list() {
      const page = await invoke('hub_detail', { name: 'me_saved_searches', ids: [] });
      return Array.isArray(page?.items) ? page.items.filter((item) => item && typeof item.id === 'string') : [];
    },
    /** 検索画面の「保存」から。失敗しても端末の保存は残る。 */
    save: (name, value) => action('saved_search_save', { options: { name, value: stripValue(value) } }).then(() => true, () => false),
    unsave: (value) => action('saved_search_unsave', { options: { value: stripValue(value) } }).then(() => true, () => false),
    rename: (id, name) => action('saved_search_rename', { target: id, options: { name } }).then(() => true, () => false),
    remove: (id) => action('saved_search_delete', { target: id, options: {} }).then(() => true, () => false),
    /** 端末の保存（10件まで）を取り込む。同じ条件は既存へ寄るので、2回呼んでも重ならない。 */
    async importDevice(items) {
      const result = await action('saved_search_import', { options: { items: items.slice(0, 10).map(withoutEmptyFilters) } });
      return { imported: Number(result?.imported) || 0, skipped: Number(result?.skipped) || 0 };
    },
  };
}

/** アカウントの1件を、検索画面の apply() が受ける値の形へ。 */
export function searchValueOf(item) {
  return {
    query: typeof item.query === 'string' ? item.query : '',
    group: typeof item.group === 'string' ? item.group : 'all',
    filters: item.filters && typeof item.filters === 'object' ? { ...item.filters } : {},
    order: item.order === 'kind' ? 'kind' : 'recommended',
  };
}
