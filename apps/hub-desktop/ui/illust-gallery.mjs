// 作品ギャラリー（docs/hub-illustration/DESIGN.md 5）。正方形の固定格子。R-18 は資格のない端末には存在しないのと同じで、
// 切り替えは list.r18Available のときだけ出す。画像は <img> に Bearer を付けられないので loadImage（hub_illust_image 経由の blob）で読む。
// 取りに行くのは hub_detail の固定の名前だけ（illust_list・illust_tag・illust_author）。キーや保存先の URL は扱わない。

/** 幅から列数：480 未満 2、768 未満 3、1200 未満 4、以上 6。 */
export function columnsFor(width) {
  if (!(width >= 480)) return 2;
  if (width < 768) return 3;
  if (width < 1200) return 4;
  return 6;
}

export const ILLUST_TABS = Object.freeze([
  { scope: "new", label: "新着" },
  { scope: "following", label: "フォロー中" },
]);

const flag = (on) => (on ? "1" : "");

/** 状態から hub_detail の名前と ids を作る。 */
export function listRequest(state) {
  const r18 = flag(state.r18);
  const hide = flag(state.hideAi);
  const cursor = state.cursor ?? "";
  const limit = String(state.limit ?? 24);
  if (state.scope === "tag") return { name: "illust_tag", ids: [state.tag ?? "", r18, hide, cursor, limit] };
  if (state.scope === "author") return { name: "illust_author", ids: [state.handle ?? "", r18, hide, cursor, limit] };
  return { name: "illust_list", ids: [state.scope === "following" ? "following" : "new", r18, hide, cursor, limit] };
}

const el = (document, tag, className, text) => {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
};

/** 1マス。サムネイル・枚数・小さな札・題1行・作者。 */
export function renderCell(document, card, deps) {
  const cell = el(document, "button", "illust-cell");
  cell.type = "button";
  cell.dataset.id = card.id;
  cell.dataset.rating = card.rating;
  const frame = el(document, "span", "illust-thumb");
  const restricted = card.restricted === "r18" || card.restricted === "gate" || !card.cover;
  const image = restricted ? null : el(document, "img", "illust-img");
  if (image) {
    image.alt = card.title;
    image.loading = "lazy";
    image.decoding = "async";
    frame.append(image);
  } else {
    frame.classList.add("illust-thumb-restricted");
    frame.dataset.restricted = card.restricted ?? "r18";
    if (card.restricted === "gate") frame.append(el(document, "span", "illust-lock", "🔒"));
  }
  const badges = el(document, "span", "illust-badges");
  if (card.pageCount >= 2) badges.append(el(document, "span", "illust-badge illust-pages", String(card.pageCount)));
  if (card.rating === "r18" || card.restricted === "r18") badges.append(el(document, "span", "illust-badge illust-r18", "R-18"));
  if (card.aiGenerated) badges.append(el(document, "span", "illust-badge illust-ai", "AI"));
  if (card.status === "held") badges.append(el(document, "span", "illust-badge illust-held", "確認中"));
  frame.append(badges);
  const title = el(document, "span", "illust-title", card.title);
  const author = el(document, "span", "illust-author", card.author?.displayName ?? "");
  cell.append(frame, title, author);
  cell.onclick = () => deps.openWork?.(card.id);
  const load = () => {
    if (!image) return;
    Promise.resolve(deps.loadImage?.(card.cover.imageId, "thumbnail")).then((url) => { if (url && cell.isConnected !== false) image.src = url; }).catch(() => { image.removeAttribute("src"); });
  };
  return { cell, load };
}

/**
 * deps: { invoke, openWork(id), openTag(tag), loadImage(imageId, variant) -> Promise<blobUrl>, describeError?, observe? }
 * 戻り値: { root, state, load(reset), setScope, showTag, showAuthor, setColumns(width) }
 */
export function createIllustGallery(document, deps) {
  const state = { scope: "new", tag: "", handle: "", r18: false, hideAi: false, r18Available: false, cursor: null, limit: 24, busy: false, done: false, generation: 0 };
  const root = el(document, "section", "illust-gallery");
  const head = el(document, "div", "illust-head");
  const tabs = el(document, "div", "illust-tabs");
  tabs.setAttribute("role", "tablist");
  const tabButtons = new Map();
  for (const tab of ILLUST_TABS) {
    const button = el(document, "button", "illust-tab", tab.label);
    button.type = "button";
    button.setAttribute("role", "tab");
    button.dataset.scope = tab.scope;
    button.onclick = () => setScope(tab.scope);
    tabButtons.set(tab.scope, button);
    tabs.append(button);
  }
  const heading = el(document, "h3", "illust-heading");
  heading.hidden = true;
  const back = el(document, "button", "illust-back", "戻る");
  back.type = "button";
  back.hidden = true;
  back.onclick = () => setScope("new");
  const toggles = el(document, "div", "illust-toggles");
  const makeToggle = (key, label) => {
    const wrap = el(document, "label", `illust-toggle illust-toggle-${key}`);
    const box = el(document, "input");
    box.type = "checkbox";
    box.onchange = () => { state[key] = box.checked; void load(true); };
    wrap.append(box, el(document, "span", undefined, label));
    return { wrap, box };
  };
  const r18Toggle = makeToggle("r18", "R-18 も表示");
  // R-18 の切り替えは誰にも出す。見る資格のない人には題だけのマスが返る。
  const aiToggle = makeToggle("hideAi", "AI生成を隠す");
  toggles.append(r18Toggle.wrap, aiToggle.wrap);
  head.append(back, heading, tabs, toggles);
  const grid = el(document, "div", "illust-grid");
  grid.setAttribute("role", "list");
  const note = el(document, "p", "illust-note");
  note.setAttribute("aria-live", "polite");
  const more = el(document, "button", "illust-more", "続きを表示");
  more.type = "button";
  more.hidden = true;
  more.onclick = () => void load(false);
  root.append(head, grid, note, more);

  const paintHead = () => {
    const inTag = state.scope === "tag" || state.scope === "author";
    tabs.hidden = inTag;
    back.hidden = !inTag;
    heading.hidden = !inTag;
    heading.textContent = state.scope === "tag" ? `#${state.tag}` : state.scope === "author" ? `@${state.handle}` : "";
    for (const [scope, button] of tabButtons) button.setAttribute("aria-selected", String(scope === state.scope));
    r18Toggle.box.checked = state.r18;
  };

  const setColumns = (width) => { grid.style.setProperty("--illust-cols", String(columnsFor(width))); grid.dataset.cols = String(columnsFor(width)); };

  async function load(reset) {
    if (state.busy) return;
    if (!reset && state.done) return;
    state.busy = true;
    const generation = reset ? ++state.generation : state.generation;
    if (reset) { state.cursor = null; state.done = false; grid.replaceChildren(); note.textContent = ""; }
    note.textContent = "";
    try {
      const request = listRequest(state);
      const list = await deps.invoke("hub_detail", { name: request.name, ids: request.ids });
      if (generation !== state.generation) return;
      state.r18Available = list?.r18Available === true;
      for (const card of list?.items ?? []) {
        const { cell, load: paint } = renderCell(document, card, deps);
        cell.setAttribute("role", "listitem");
        grid.append(cell);
        paint();
      }
      state.cursor = list?.nextCursor ?? null;
      state.done = !state.cursor;
      more.hidden = state.done;
      if (!grid.children.length) { note.textContent = state.scope === "following" ? "フォロー中の作品はまだありません" : "作品はまだありません"; }
      paintHead();
    } catch (error) {
      if (generation === state.generation) note.textContent = deps.describeError ? deps.describeError(error) : "読み込めませんでした";
    } finally {
      state.busy = false;
    }
  }

  function setScope(scope) {
    state.scope = scope;
    state.tag = ""; state.handle = "";
    paintHead();
    return load(true);
  }
  function showTag(tag) { state.scope = "tag"; state.tag = String(tag ?? "").replace(/^[#＃]/, ""); paintHead(); return load(true); }
  function showAuthor(handle) { state.scope = "author"; state.handle = String(handle ?? ""); paintHead(); return load(true); }
  paintHead();
  return { root, state, grid, load, setScope, showTag, showAuthor, setColumns };
}
