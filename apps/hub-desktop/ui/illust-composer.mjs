// 作品の投稿画面（docs/hub-illustration/DESIGN.md 5）。1画面：画像（ドラッグと矢印で並べ替え）・題・二択3つ・「詳細」。
// 二択（全年齢/R-18、オリジナル/二次創作、AIなし/あり）は既定なし。3つ選ぶまで公開できない。R-18 は「修正済み」の印が要る。
// 画像は上げる前にここで作り直す（長辺 4096 以内・面積 9,000,000 画素以内・WebP q0.92・EXIF/GPS を落とす・中立のファイル名）。
// サーバーは信用せず、同じ作り直しと走査をやり直す。送るのは create_post_v2 と hub_upload_illust_image だけ。

import { adBadge, applyAdMarker, isAd } from "./referral-ad.mjs";

export const ILLUST_LIMITS =Object.freeze({
  maxPages: 50, maxBytes: 20 * 1024 * 1024, maxPixels: 16_000_000, maxUploadSide: 4096, rebuildPixels: 9_000_000,
  maxTags: 10, tagLength: 30, captionLength: 3000, titleLength: 300, altLength: 300,
});
/** apps/hub/lib/illust/types.ts の ILLUST_RESERVED_TAGS と同じ（illust-composer.test.mjs が一致を確かめる）。 */
export const ILLUST_RESERVED_TAGS = Object.freeze(["二次創作", "r-18", "r18", "r-18g", "r18g", "ai生成", "aiイラスト", "aiart", "ai generated"]);

const squash = (text) => String(text ?? "").normalize("NFKC").toLowerCase().replace(/^[#＃]+/u, "").replace(/[\s\-_・.]+/gu, "");
const RESERVED = new Set(ILLUST_RESERVED_TAGS.map(squash));

/** タグ1つの整形と検査。{ ok, tag } か { ok:false, reason }。区分の列と同じ語は自由タグにできない。 */
export function normalizeTag(raw) {
  const tag = String(raw ?? "").normalize("NFKC").trim().replace(/^[#＃]+/u, "").trim();
  if (!tag) return { ok: false, reason: "empty" };
  if ([...tag].length > ILLUST_LIMITS.tagLength) return { ok: false, reason: "long" };
  if (/[\p{Cc}\s/?#%\\&=]/u.test(tag)) return { ok: false, reason: "chars" };
  if (RESERVED.has(squash(tag))) return { ok: false, reason: "reserved" };
  return { ok: true, tag };
}

/** タグの欄（空白・読点区切り）から検査済みの一覧を作る。重複は1つ、10個まで。 */
export function parseTags(text) {
  const tags = [], problems = [];
  for (const part of String(text ?? "").split(/[\s,、，]+/u)) {
    if (!part) continue;
    const checked = normalizeTag(part);
    if (!checked.ok) { problems.push({ raw: part, reason: checked.reason }); continue; }
    if (!tags.some((t) => squash(t) === squash(checked.tag))) tags.push(checked.tag);
  }
  if (tags.length > ILLUST_LIMITS.maxTags) problems.push({ raw: "", reason: "many" });
  return { tags: tags.slice(0, ILLUST_LIMITS.maxTags), problems };
}

/** 長辺 4096 以内・面積 9,000,000 画素以内に収める寸法。拡大はしない。 */
export function fitWithin(width, height, { side = ILLUST_LIMITS.maxUploadSide, pixels = ILLUST_LIMITS.rebuildPixels } = {}) {
  if (!(width > 0) || !(height > 0)) return null;
  const scale = Math.min(1, side / Math.max(width, height), Math.sqrt(pixels / (width * height)));
  let w = Math.max(1, Math.floor(width * scale)), h = Math.max(1, Math.floor(height * scale));
  while (w * h > pixels) { if (w >= h) w -= 1; else h -= 1; }
  return { width: w, height: h };
}

export function moveItem(list, from, to) {
  if (from === to || from < 0 || to < 0 || from >= list.length || to >= list.length) return list;
  const next = [...list];
  const [item] = next.splice(from, 1);
  next.splice(to, 0, item);
  return next;
}

/** ブラウザで1枚を作り直す。env は試験用に差し替えられる。EXIF/GPS は canvas を通すので残らない。 */
export async function rebuildImageFile(file, env = {}) {
  if (!["image/jpeg", "image/png", "image/webp"].includes(file.type)) throw new Error("JPEG、PNG、WebPだけ選べます");
  if (file.size > ILLUST_LIMITS.maxBytes) throw new Error("画像は1枚20MB以下にしてください");
  const make = env.createImageBitmap ?? ((f) => globalThis.createImageBitmap(f));
  const bitmap = await make(file);
  try {
    if (bitmap.width * bitmap.height > ILLUST_LIMITS.maxPixels * 4) throw new Error("画像が大きすぎます");
    const size = fitWithin(bitmap.width, bitmap.height);
    if (!size) throw new Error("画像を処理できませんでした");
    const canvas = env.createCanvas ? env.createCanvas(size.width, size.height) : Object.assign(globalThis.document.createElement("canvas"), { width: size.width, height: size.height });
    const context = canvas.getContext("2d");
    if (!context) throw new Error("画像を処理できませんでした");
    context.drawImage(bitmap, 0, 0, size.width, size.height);
    const blob = await new Promise((resolve) => canvas.toBlob(resolve, "image/webp", 0.92));
    if (!blob || blob.size > ILLUST_LIMITS.maxBytes) throw new Error("画像を処理できませんでした");
    return { blob, width: size.width, height: size.height };
  } finally { bitmap.close?.(); }
}

export const CHOICES = Object.freeze([
  { key: "rating", options: [["all", "全年齢"], ["r18", "R-18"]] },
  { key: "origin", options: [["original", "オリジナル"], ["derivative", "二次創作"]] },
  { key: "ai", options: [["no", "AIなし"], ["yes", "AIあり"]] },
  { key: "minor", when: "r18", label: "未成年に見える人物", options: [["no", "いない"], ["yes", "いる"]] },
]);

export function newState() {
  return { title: "", caption: "", tagsText: "", pages: [], rating: null, origin: null, ai: null, minor: null, ack: false, cover: 0 };
}

/** 公開できる条件。3つの選択がそろい、題と画像があり、R-18 は「修正済み」の印がある。 */
export function canPublish(state) {
  if (!state.title.trim() || state.title.trim().length > ILLUST_LIMITS.titleLength) return false;
  if (state.pages.length < 1 || state.pages.length > ILLUST_LIMITS.maxPages) return false;
  if (state.pages.some((p) => !p.imageId)) return false;
  if (!state.rating || !state.origin || !state.ai) return false;
  if (state.rating === "r18" && (!state.ack || !state.minor)) return false;
  if (state.caption.length > ILLUST_LIMITS.captionLength) return false;
  const { problems } = parseTags(state.tagsText);
  return problems.length === 0;
}

/** create_post_v2 の options。二次創作のダウンロードは none 固定（添付の downloadPolicy は none のまま送る）。 */
export function buildIllustOptions(state) {
  if (!canPublish(state)) throw new Error("not_ready");
  const { tags } = parseTags(state.tagsText);
  const work = { rating: state.rating, origin: state.origin, aiGenerated: state.ai === "yes" };
  if (state.rating === "r18") { work.uncensoredAck = true; work.minorAppearance = state.minor === "yes"; }
  if (state.cover > 0 && state.cover < state.pages.length) work.coverOrdinal = state.cover;
  if (tags.length) work.tags = tags;
  const options = {
    place: "timeline",
    title: state.title.trim().slice(0, ILLUST_LIMITS.titleLength),
    body: state.caption.slice(0, ILLUST_LIMITS.captionLength),
    attachments: state.pages.map((p) => ({ type: "image", refId: p.imageId, meta: { alt: String(p.alt ?? "").slice(0, ILLUST_LIMITS.altLength) }, downloadPolicy: "none" })),
    work,
  };
  return options;
}

const el = (document, tag, className, text) => {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
};

/**
 * deps: { invoke, icon, rebuildImage(file) -> {blob,width,height} (既定: rebuildImageFile), uploadImage(blob, alt) -> imageId,
 *         randomId, onPosted(post), describeError? }
 */
export function createIllustComposer(document, deps) {
  const randomId = deps.randomId ?? (() => globalThis.crypto.randomUUID());
  const rebuild = deps.rebuildImage ?? rebuildImageFile;
  const state = newState();
  let busy = false, requestId = randomId(), dragFrom = -1;
  const root = el(document, "form", "illust-composer");
  root.noValidate = true;
  const strip = el(document, "div", "illust-pages");
  strip.setAttribute("role", "list");
  const picker = el(document, "input");
  picker.type = "file"; picker.accept = "image/jpeg,image/png,image/webp"; picker.multiple = true; picker.hidden = true;
  const addButton = el(document, "button", "illust-add");
  addButton.type = "button"; addButton.innerHTML = deps.icon?.("plus") ?? "+"; addButton.setAttribute("aria-label", "画像を追加"); addButton.title = "画像を追加";
  addButton.onclick = () => picker.click();
  const title = el(document, "input", "illust-title-input");
  title.type = "text"; title.maxLength = ILLUST_LIMITS.titleLength; title.placeholder = "題"; title.setAttribute("aria-label", "題");
  title.oninput = () => { state.title = title.value; repaint(); };
  const choiceRows = el(document, "div", "illust-choices");
  const choiceButtons = {};
  for (const choice of CHOICES) {
    const row = el(document, "div", "illust-choice");
    row.setAttribute("role", "radiogroup"); row.dataset.key = choice.key;
    if (choice.label) { row.setAttribute("aria-label", choice.label); row.append(el(document, "span", "illust-choice-label", choice.label)); }
    if (choice.when) row.hidden = true;
    choiceButtons[choice.key] = [];
    for (const [value, label] of choice.options) {
      const button = el(document, "button", "illust-choice-btn", label);
      button.type = "button"; button.setAttribute("role", "radio"); button.dataset.value = value;
      button.onclick = () => { state[choice.key] = value; if (choice.key === "rating" && value !== "r18") { state.ack = false; state.minor = null; } repaint(); };
      choiceButtons[choice.key].push(button); row.append(button);
    }
    choiceRows.append(row);
  }
  const ackWrap = el(document, "label", "illust-ack");
  const ack = el(document, "input"); ack.type = "checkbox";
  ack.onchange = () => { state.ack = ack.checked; repaint(); };
  ackWrap.append(ack, el(document, "span", undefined, "修正済み"));
  ackWrap.hidden = true;
  const details = el(document, "details", "illust-details");
  details.append(el(document, "summary", undefined, "詳細"));
  const caption = el(document, "textarea", "illust-caption-input");
  caption.rows = 3; caption.maxLength = ILLUST_LIMITS.captionLength; caption.placeholder = "キャプション"; caption.setAttribute("aria-label", "キャプション");
  const adMark = adBadge(document);
  caption.oninput = () => {
    const marked = applyAdMarker(caption.value, caption.selectionStart ?? 0, caption.selectionEnd ?? 0);
    if (marked.changed) { caption.value = marked.text; try { caption.setSelectionRange(marked.start, marked.end); } catch { /* 選択を持たない入力 */ } }
    adMark.hidden = !isAd(caption.value);
    state.caption = caption.value; repaint();
  };
  const tags = el(document, "input", "illust-tags-input");
  tags.type = "text"; tags.placeholder = "タグ（空白区切り・10個まで）"; tags.setAttribute("aria-label", "タグ");
  tags.oninput = () => { state.tagsText = tags.value; repaint(); };
  const coverRow = el(document, "div", "illust-cover-row");
  coverRow.append(el(document, "span", undefined, "表紙"));
  const coverSelect = el(document, "select", "illust-cover");
  coverSelect.setAttribute("aria-label", "表紙");
  coverSelect.onchange = () => { state.cover = Number(coverSelect.value) || 0; };
  coverRow.append(coverSelect);
  details.append(caption, tags, coverRow);
  const note = el(document, "span", "illust-composer-note");
  note.setAttribute("aria-live", "polite");
  const send = el(document, "button", "illust-publish approve", "公開");
  send.type = "submit"; send.disabled = true;
  const foot = el(document, "div", "illust-composer-foot");
  foot.append(adMark, note, send);
  root.append(strip, picker, title, choiceRows, ackWrap, details, foot);

  function paintPages() {
    strip.replaceChildren();
    state.pages.forEach((page, index) => {
      const cell = el(document, "div", "illust-page-cell");
      cell.setAttribute("role", "listitem"); cell.draggable = true; cell.dataset.index = String(index);
      const image = el(document, "img", "illust-page-preview"); image.alt = `${index + 1}枚目`;
      if (page.previewUrl) image.src = page.previewUrl;
      const tools = el(document, "span", "illust-page-tools");
      const mk = (label, iconName, onClick, disabled) => {
        const b = el(document, "button", "illust-page-btn"); b.type = "button"; b.innerHTML = deps.icon?.(iconName) ?? label;
        b.setAttribute("aria-label", label); b.title = label; b.disabled = Boolean(disabled); b.onclick = onClick; return b;
      };
      tools.append(
        mk("前へ", "chevron-left", () => reorder(index, index - 1), index === 0),
        mk("次へ", "chevron-right", () => reorder(index, index + 1), index === state.pages.length - 1),
        mk("外す", "x", () => removePage(index)),
      );
      if (page.state === "uploading") cell.dataset.state = "uploading";
      cell.addEventListener("dragstart", () => { dragFrom = index; });
      cell.addEventListener("dragover", (event) => event.preventDefault());
      cell.addEventListener("drop", (event) => { event.preventDefault(); if (dragFrom >= 0) reorder(dragFrom, index); dragFrom = -1; });
      cell.append(image, tools);
      strip.append(cell);
    });
    if (state.pages.length < ILLUST_LIMITS.maxPages) strip.append(addButton);
    coverSelect.replaceChildren(...state.pages.map((_, i) => { const o = el(document, "option", undefined, `${i + 1}枚目`); o.value = String(i); return o; }));
    coverSelect.value = String(Math.min(state.cover, Math.max(0, state.pages.length - 1)));
  }
  function reorder(from, to) {
    if (to < 0 || to >= state.pages.length) return;
    const coverId = state.pages[state.cover]?.imageId;
    state.pages = moveItem(state.pages, from, to);
    const at = state.pages.findIndex((p) => p.imageId === coverId);
    state.cover = at >= 0 ? at : 0;
    paintPages(); repaint();
  }
  function removePage(index) {
    const [gone] = state.pages.splice(index, 1);
    if (gone?.previewUrl) globalThis.URL?.revokeObjectURL?.(gone.previewUrl);
    if (state.cover >= state.pages.length) state.cover = 0;
    paintPages(); repaint();
  }

  function repaint() {
    for (const choice of CHOICES) for (const button of choiceButtons[choice.key]) button.setAttribute("aria-checked", String(state[choice.key] === button.dataset.value));
    for (const row of choiceRows.children) if (row.dataset.key === "minor") row.hidden = state.rating !== "r18";
    ackWrap.hidden = state.rating !== "r18";
    ack.checked = state.ack;
    send.disabled = busy || !canPublish(state) || state.pages.some((p) => p.state === "uploading");
  }

  async function addFiles(files) {
    for (const file of [...files]) {
      if (state.pages.length >= ILLUST_LIMITS.maxPages) { note.textContent = "50枚までです"; break; }
      const page = { imageId: null, alt: "", previewUrl: null, state: "uploading" };
      state.pages.push(page);
      paintPages(); repaint();
      try {
        const built = await rebuild(file);
        try { page.previewUrl = globalThis.URL?.createObjectURL?.(built.blob) ?? null; } catch { page.previewUrl = null; }
        paintPages();
        page.imageId = await deps.uploadImage(built.blob, page.alt);
        page.state = "ready";
      } catch (error) {
        const at = state.pages.indexOf(page);
        if (at >= 0) state.pages.splice(at, 1);
        note.textContent = deps.describeError ? deps.describeError(error) : String(error?.message ?? "画像を上げられませんでした");
      }
      paintPages(); repaint();
    }
  }
  picker.onchange = () => { const files = picker.files ? [...picker.files] : []; picker.value = ""; void addFiles(files); };

  root.onsubmit = async (event) => {
    event.preventDefault();
    if (busy || !canPublish(state)) return;
    busy = true; repaint(); note.textContent = "";
    try {
      const options = buildIllustOptions(state);
      const result = await deps.invoke("hub_client_action", { action: "create_post_v2", requestId, options });
      requestId = randomId();
      const post = result?.post ?? result;
      if (post?.status === "held") note.textContent = "確認中";
      deps.onPosted?.(post);
    } catch (error) {
      note.textContent = deps.describeError ? deps.describeError(error) : "投稿できませんでした";
    } finally { busy = false; repaint(); }
  };
  paintPages(); repaint();
  return { root, state, addFiles, repaint, canPublish: () => canPublish(state), reset() { Object.assign(state, newState()); title.value = ""; caption.value = ""; tags.value = ""; paintPages(); repaint(); } };
}
