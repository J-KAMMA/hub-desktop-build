// 作品の閲覧（docs/hub-illustration/DESIGN.md 5）。既定は縦に流す。切り替えで1枚ずつ（左右の半分が戻る/進む、←/→、スワイプ）。
// 先の2枚を先読みする。画像は loadImage（hub_illust_image 経由の blob）で読み、キーや保存先の URL は扱わない。
// 詳細は hub_detail の "post"（ApiPost。work 欄つき）、反応は react_post、同じ作者の作品は illust_author。

/** 1枚ずつ見るときに先読みする番号。いまの次から n 枚、範囲内だけ。 */
export function preloadTargets(index, count, n = 2) {
  const out = [];
  for (let i = 1; i <= n; i += 1) if (index + i < count) out.push(index + i);
  return out;
}

/** 左右の半分：x が幅の左半分なら戻る、右半分なら進む。 */
export function halfAction(x, width) {
  return x < width / 2 ? "prev" : "next";
}

/** スワイプの向き。横の動きが縦より大きく 48px 以上のときだけ。左へ払うと進む。 */
export function swipeAction(dx, dy, threshold = 48) {
  if (Math.abs(dx) < threshold || Math.abs(dx) < Math.abs(dy)) return null;
  return dx < 0 ? "next" : "prev";
}

export const clampIndex = (index, count) => Math.max(0, Math.min(Math.max(0, count - 1), index));

const el = (document, tag, className, text) => {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
};
export const unwrapPost = (data) => (data && typeof data === "object" && data.post && typeof data.post === "object" ? data.post : data);

/**
 * deps: { invoke, icon, loadImage(imageId, variant), onClose(), onTag(tag), onAuthor(handle), openWork(id), describeError? }
 * 戻り値: { root, open(postId), close(), state, go(delta) }
 */
export function createIllustViewer(document, deps) {
  const state = { post: null, mode: "scroll", index: 0, requestId: 0 };
  const root = el(document, "div", "illust-viewer");
  root.tabIndex = -1;
  root.hidden = true;
  const bar = el(document, "div", "illust-viewer-bar");
  const closeButton = el(document, "button", "illust-viewer-close");
  closeButton.type = "button";
  closeButton.innerHTML = deps.icon?.("x") ?? "×";
  closeButton.setAttribute("aria-label", "閉じる");
  closeButton.title = "閉じる";
  const modeButton = el(document, "button", "illust-viewer-mode");
  modeButton.type = "button";
  const counter = el(document, "span", "illust-viewer-count");
  bar.append(closeButton, counter, modeButton);
  const stage = el(document, "div", "illust-stage");
  const info = el(document, "div", "illust-info");
  root.append(bar, stage, info);
  const urls = new Map();
  const pageImage = (page, variant = "full") => {
    const key = `${page.imageId}:${variant}`;
    if (!urls.has(key)) urls.set(key, Promise.resolve(deps.loadImage?.(page.imageId, variant)).catch(() => null));
    return urls.get(key);
  };
  const paintImage = (page, className) => {
    const image = el(document, "img", className);
    image.alt = page.alt || "";
    image.decoding = "async";
    if (page.width && page.height) { image.width = page.width; image.height = page.height; }
    pageImage(page).then((url) => { if (url) image.src = url; });
    return image;
  };
  const pagesOf = () => state.post?.work?.pages ?? [];

  const isRestricted = () => Boolean(state.post?.restricted);
  function paintStage() {
    stage.replaceChildren();
    if (isRestricted()) { counter.textContent = ""; modeButton.hidden = true; return; }
    modeButton.hidden = false;
    const pages = pagesOf();
    root.dataset.mode = state.mode;
    modeButton.textContent = state.mode === "scroll" ? "1枚ずつ" : "縦に流す";
    counter.textContent = pages.length > 1 ? (state.mode === "single" ? `${state.index + 1} / ${pages.length}` : `${pages.length}`) : "";
    if (state.mode === "scroll") {
      for (const page of pages) stage.append(paintImage(page, "illust-page"));
      return;
    }
    const page = pages[state.index];
    if (!page) return;
    const prev = el(document, "button", "illust-half illust-half-prev");
    const next = el(document, "button", "illust-half illust-half-next");
    for (const [node, label, delta] of [[prev, "前へ", -1], [next, "次へ", 1]]) { node.type = "button"; node.setAttribute("aria-label", label); node.onclick = () => go(delta); }
    stage.append(paintImage(page, "illust-page"), prev, next);
    for (const i of preloadTargets(state.index, pages.length)) void pageImage(pages[i]);
  }

  function go(delta) {
    const pages = pagesOf();
    if (state.mode !== "single" || !pages.length) return;
    state.index = clampIndex(state.index + delta, pages.length);
    paintStage();
  }
  modeButton.onclick = () => { state.mode = state.mode === "scroll" ? "single" : "scroll"; paintStage(); };
  closeButton.onclick = () => close();
  root.addEventListener("keydown", (event) => {
    if (event.key === "Escape") close();
    else if (event.key === "ArrowLeft") go(-1);
    else if (event.key === "ArrowRight") go(1);
  });
  let touch = null;
  stage.addEventListener("pointerdown", (event) => { touch = { x: event.clientX, y: event.clientY }; });
  stage.addEventListener("pointerup", (event) => {
    if (!touch) return;
    const action = swipeAction(event.clientX - touch.x, event.clientY - touch.y);
    touch = null;
    if (action === "next") go(1); else if (action === "prev") go(-1);
  });

  async function react(kind, button) {
    const post = state.post;
    if (!post) return;
    const on = !(post.viewer?.[kind === "like" ? "liked" : "saved"]);
    try {
      await deps.invoke("hub_client_action", { action: "react_post", target: post.id, options: { action: kind, on } });
      post.viewer = { ...(post.viewer ?? {}), [kind === "like" ? "liked" : "saved"]: on };
      const key = kind === "like" ? "likes" : "saves";
      post.counts = { ...(post.counts ?? {}), [key]: Math.max(0, (post.counts?.[key] ?? 0) + (on ? 1 : -1)) };
      paintInfo();
    } catch (error) { info.dataset.error = deps.describeError ? deps.describeError(error) : "できませんでした"; }
    button?.focus?.();
  }

  function paintInfo() {
    const post = state.post;
    info.replaceChildren();
    if (!post) return;
    info.append(el(document, "h3", "illust-info-title", post.title ?? ""));
    const authorRow = el(document, "div", "illust-info-author");
    if (post.restricted) {
      if (post.author) authorRow.append(el(document, "span", "illust-author-name", post.author.displayName || `@${post.author.handle}`));
      info.append(authorRow);
      const signedIn = deps.signedIn ? deps.signedIn() : false;
      info.append(el(document, "p", "illust-restricted-note", signedIn ? "設定で年齢を確認すると見られます" : "ログインして年齢を確認すると見られます"));
      return;
    }
    if (post.author) {
      const author = el(document, "button", "illust-author-link", post.author.displayName || `@${post.author.handle}`);
      author.type = "button";
      author.onclick = () => deps.onAuthor?.(post.author.handle);
      authorRow.append(author);
    }
    const labels = el(document, "span", "illust-badges illust-badges-inline");
    if (post.work?.rating === "r18") labels.append(el(document, "span", "illust-badge illust-r18", "R-18"));
    if (post.work?.aiGenerated) labels.append(el(document, "span", "illust-badge illust-ai", "AI"));
    if (post.work?.origin === "derivative") labels.append(el(document, "span", "illust-badge illust-derivative", "二次創作"));
    if (post.status === "held") labels.append(el(document, "span", "illust-badge illust-held", "確認中"));
    authorRow.append(labels);
    info.append(authorRow);
    if (post.body) info.append(el(document, "p", "illust-caption", post.body));
    const tags = el(document, "div", "illust-tags");
    for (const tag of post.work?.tags ?? []) {
      const chip = el(document, "button", "illust-tag", `#${tag}`);
      chip.type = "button";
      chip.onclick = () => deps.onTag?.(tag);
      tags.append(chip);
    }
    info.append(tags);
    const actions = el(document, "div", "illust-actions");
    const like = el(document, "button", "illust-act illust-like", `いいね ${post.counts?.likes ?? 0}`);
    like.type = "button"; like.setAttribute("aria-pressed", String(Boolean(post.viewer?.liked)));
    like.onclick = () => void react("like", like);
    const save = el(document, "button", "illust-act illust-save", `保存 ${post.counts?.saves ?? 0}`);
    save.type = "button"; save.setAttribute("aria-pressed", String(Boolean(post.viewer?.saved)));
    save.onclick = () => void react("save", save);
    actions.append(like, save);
    info.append(actions);
    const more = el(document, "div", "illust-more-by");
    more.hidden = true;
    info.append(more);
    if (post.author?.handle) void loadMoreBy(post, more);
  }

  async function loadMoreBy(post, host) {
    const ticket = state.requestId;
    try {
      const list = await deps.invoke("hub_detail", { name: "illust_author", ids: [post.author.handle, "", "", "", "7"] });
      if (ticket !== state.requestId) return;
      const others = (list?.items ?? []).filter((card) => card.id !== post.id).slice(0, 6);
      if (!others.length) return;
      for (const card of others) {
        const cell = el(document, "button", "illust-mini");
        cell.type = "button"; cell.dataset.id = card.id;
        const image = el(document, "img", "illust-img"); image.alt = card.title;
        Promise.resolve(deps.loadImage?.(card.cover.imageId, "thumbnail")).then((url) => { if (url) image.src = url; }).catch(() => {});
        cell.append(image);
        cell.onclick = () => void open(card.id);
        host.append(cell);
      }
      host.hidden = false;
    } catch { /* 無くてよい */ }
  }

  async function open(postId) {
    const ticket = ++state.requestId;
    root.hidden = false;
    stage.replaceChildren(el(document, "p", "illust-note", "読み込み中"));
    info.replaceChildren();
    try {
      const data = await deps.invoke("hub_detail", { name: "post", ids: [postId] });
      if (ticket !== state.requestId) return;
      const post = unwrapPost(data);
      if (!post || post.kind !== "illust" || (!post.work && !post.restricted)) throw new Error("作品が見つかりません");
      state.post = post; state.index = 0; state.mode = "scroll";
      paintStage(); paintInfo();
      root.scrollTop = 0;
      root.focus?.();
    } catch (error) {
      if (ticket !== state.requestId) return;
      stage.replaceChildren(el(document, "p", "illust-note", deps.describeError ? deps.describeError(error) : "開けませんでした"));
    }
  }
  function close() {
    state.requestId += 1; state.post = null; root.hidden = true; stage.replaceChildren(); info.replaceChildren();
    deps.onClose?.();
  }
  return { root, state, open, close, go, paintStage };
}
