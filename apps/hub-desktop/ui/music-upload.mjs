// 曲の公開（apps/hub/components/music-upload-panel.tsx のデスクトップ版）。
// 画面の組み立てと状態の決まりだけを持つ。この窓は CSP で外へ fetch できないので、通信は api（invoke の薄い包み）を通す。
// 流れは Web と同じ：音源を隔離領域へ送る → 検査 → clean になったら「公開」を別に押す。clean 以外では公開を押せない。
// 検査の結果・公開の可否は Music が決める。ここは表示と、押せる／押せないの出し分けだけ。

export const SCAN_STATES = {
  pending: { label: '検査中', icon: 'M12 7v5l3 2M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18Z' },
  clean: { label: '検査済み', icon: 'm5 12.5 4.5 4.5L19 7.5' },
  rejected: { label: '拒否', icon: 'M6 6l12 12M18 6 6 18' },
};

export const PUBLISHED_STATE = { label: '公開中', icon: 'M3 12h4l3-8 4 16 3-8h4' };

const ICONS = {
  close: 'M6 6l12 12M18 6 6 18',
  note: 'M9 18V6l10-2v12M9 18a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0Zm10-2a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0Z',
  upload: 'M12 16V4m0 0-4 4m4-4 4 4M4 16v4h16v-4',
  publish: 'M5 12l5 5L20 7',
  unpublish: 'M5 12h14',
  trash: 'M4 7h16M9 7V4h6v3m-8 0 1 13h8l1-13',
  refresh: 'M19.5 12a7.5 7.5 0 1 1-2.2-5.3M19.5 3.5v3.7h-3.7',
  lock: 'M7 11V8a5 5 0 0 1 10 0v3M6 11h12v9H6z',
};

/** Music の誤り符号 → 短い文。ここに無い符号は fallback。 */
export const MUSIC_ERRORS = {
  unauthenticated: 'ログインを確認できませんでした。',
  music_link_required: 'Musicの連携が必要です。',
  creator_quota_exceeded: 'アップロードの上限です。',
  duplicate_upload: '同じ音源がすでにあります。',
  upload_too_large: '100MBまでです。',
  unsupported_media_type: 'MP3・M4A・WAV・FLACだけです。',
  invalid_duration: '長さを読み取れませんでした。',
  rights_attestation_required: '権利の確認が要ります。',
  scanner_unavailable: '検査を始められませんでした。',
  upload_not_allowed: 'アップロードは許可されていません。',
  track_not_clean: '検査が終わるまで公開できません。',
  scan_not_clean: '検査が終わるまで公開できません。',
  file_changed: 'ファイルが変わりました。選び直してください。',
  file_unavailable: 'ファイルを開けませんでした。',
  bad_input: '入力を確かめてください。',
  timeout: '応答がありません。',
  unavailable: 'Musicへ届きません。',
};

/** エラーを利用者向けの文にする。未対応の命令（古い版）は専用の文にする。 */
export function musicError(error, fallback) {
  const text = typeof error === 'string' ? error : error?.message ?? '';
  if (/unknown command|not allowed|未対応/iu.test(text) && /native_music|music/iu.test(text)) return 'この版では曲の公開をまだ使えません。';
  if (/desktop_not_connected/u.test(text)) return 'Hubアカウントの登録が必要です。';
  const code = /^native_music:([a-z0-9_]+)$/u.exec(text)?.[1];
  if (code && MUSIC_ERRORS[code]) return MUSIC_ERRORS[code];
  return fallback;
}

/** 状態の出し分け。公開は clean かつ未公開のときだけ押せる（fail closed：未知の値は検査中に倒す）。 */
export function stateOf(item) {
  if (item?.publicationStatus === 'published') return { key: 'published', ...PUBLISHED_STATE };
  const key = item?.scanStatus === 'clean' || item?.scanStatus === 'rejected' ? item.scanStatus : 'pending';
  return { key, ...SCAN_STATES[key] };
}
export const canPublish = (item) => item?.scanStatus === 'clean' && item?.publicationStatus !== 'published';
export const canUnpublish = (item) => item?.publicationStatus === 'published';
export const isWaiting = (item) => stateOf(item).key === 'pending';

/** 待ちのある曲を先に、あとは新しい順。 */
export function sortMine(items) {
  const rank = (item) => (isWaiting(item) ? 0 : canPublish(item) ? 1 : 2);
  return [...items].sort((a, b) => rank(a) - rank(b) || String(b.createdAt ?? '').localeCompare(String(a.createdAt ?? '')));
}

export function formatBytes(bytes) {
  const n = Number(bytes);
  if (!Number.isFinite(n) || n <= 0) return '0 MB';
  return `${(n / 1024 / 1024).toFixed(n >= 10 * 1024 * 1024 ? 1 : 2)} MB`;
}

export function formatClock(seconds) {
  const total = Math.max(0, Math.round(Number(seconds) || 0));
  return `${Math.floor(total / 60)}:${String(total % 60).padStart(2, '0')}`;
}

/** Rust の native_music_* 命令（固定の操作表）を呼ぶ薄い包み。ファイルの実パスは窓に渡らない（fileId だけ）。 */
export function createNativeMusicApi(invoke, listen) {
  const call = (op, id) => invoke('native_music_request', { op, id });
  return {
    list: async () => {
      const body = await call('list');
      return { uploads: Array.isArray(body?.uploads) ? body.uploads : [] };
    },
    publish: (id) => call('publish', id),
    unpublish: (id) => call('unpublish', id),
    remove: (id) => call('delete', id),
    pickFile: () => invoke('native_music_pick_file'),
    upload: (input) => invoke('native_music_upload', { input }),
    // 送信の進み（0〜100）。取れない環境では何も起きない。
    onProgress: (handler) => {
      try {
        const handle = listen?.('native-music-progress', (payload) => handler(Number(payload?.percent) || 0));
        return () => { Promise.resolve(handle).then((off) => typeof off === 'function' && off()).catch(() => {}); };
      } catch { return () => {}; }
    },
  };
}

const SVG_NS = 'http://www.w3.org/2000/svg';

function icon(document, path) {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('class', 'ic');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  const shape = document.createElementNS(SVG_NS, 'path');
  shape.setAttribute('d', path);
  svg.append(shape);
  return svg;
}

const el = (document, tag, className, text) => {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
};

/** アイコン＋短い字のボタン。字だけで意味が通るよう aria-label にも同じ字を付ける。 */
function button(document, { label, path, onClick, className = 'mu-button', iconOnly = false }) {
  const node = el(document, 'button', className);
  node.type = 'button';
  node.setAttribute('aria-label', label);
  node.title = label;
  node.append(icon(document, path));
  if (!iconOnly) node.append(document.createTextNode(label));
  node.onclick = onClick;
  return node;
}

function field(document, { label, value, onInput, maxLength, multiline = false, rows = 3 }) {
  const input = el(document, multiline ? 'textarea' : 'input', 'mu-input');
  if (multiline) input.rows = rows; else input.type = 'text';
  input.maxLength = maxLength;
  input.value = value;
  input.placeholder = label;
  input.setAttribute('aria-label', label);
  input.oninput = () => onInput(input.value);
  return input;
}

/**
 * 画面を host に描く。deps: { document, api, confirmDelete?, setTimer?, clearTimer?, pollMs? }。
 * 戻り値の destroy() で待ちの取得を止める。
 */
export function renderMusicUpload(host, { document, api, confirmDelete = () => true, setTimer = setInterval, clearTimer = clearInterval, pollMs = 5000 }) {
  const state = { uploads: [], loaded: false, gate: 'ok', busy: false, notice: '', error: '', percent: null, destroyed: false };
  const form = { file: null, title: '', artist: '', album: '', description: '', credits: '', lyrics: '', rights: false };
  let timer = null;
  let stopProgress = () => {};

  const gateFrom = (error) => {
    const text = String(error?.message ?? error);
    if (/desktop_not_connected|unauthenticated|auth_unavailable/u.test(text)) return 'login';
    if (/music_link_required/u.test(text)) return 'link';
    return 'error';
  };

  async function reload() {
    try {
      const result = await api.list();
      state.uploads = sortMine(result.uploads);
      // 操作の失敗の文は、取り直しで消さない（接続の失敗の文だけ、つながったら消す）。
      if (state.gate !== 'ok') state.error = '';
      state.gate = 'ok';
    } catch (error) {
      state.gate = gateFrom(error);
      state.error = musicError(error, '一覧を読み込めませんでした。');
    }
    state.loaded = true;
    if (!state.destroyed) draw();
  }

  async function poll() {
    if (state.destroyed || state.busy || !state.uploads.some(isWaiting)) return;
    await reload();
  }

  async function run(item, verb) {
    if (verb === 'remove' && !confirmDelete(item)) return;
    // 公開は clean のときだけ。画面の無効化に頼らず、押された時点でも確かめる。
    if (verb === 'publish' && !canPublish(item)) { state.error = MUSIC_ERRORS.track_not_clean; draw(); return; }
    state.busy = true; state.error = ''; state.notice = ''; draw();
    try {
      await api[verb](item.id);
      state.notice = { publish: '公開しました。', unpublish: '非公開にしました。', remove: '削除しました。' }[verb];
    } catch (error) { state.error = musicError(error, '操作できませんでした。'); }
    state.busy = false;
    await reload();
  }

  async function startUpload() {
    const title = form.title.trim();
    const artist = form.artist.trim();
    if (!form.file) { state.error = '音源を選んでください。'; draw(); return; }
    if (!title || !artist) { state.error = '曲名とアーティストを入れてください。'; draw(); return; }
    if (!form.rights) { state.error = MUSIC_ERRORS.rights_attestation_required; draw(); return; }
    state.busy = true; state.error = ''; state.notice = ''; state.percent = 0; draw();
    stopProgress = api.onProgress?.((percent) => { state.percent = percent; if (!state.destroyed) draw(); }) ?? (() => {});
    try {
      await api.upload({
        fileId: form.file.fileId, title, artist, album: form.album.trim(), description: form.description.trim(),
        credits: form.credits.trim(), lyrics: form.lyrics.trim(), rightsAttested: true,
      });
      state.notice = '送りました。検査のあと公開できます。';
      Object.assign(form, { file: null, title: '', artist: form.artist, album: '', description: '', credits: '', lyrics: '', rights: false });
    } catch (error) { state.error = musicError(error, 'アップロードできませんでした。'); }
    stopProgress(); stopProgress = () => {};
    state.percent = null; state.busy = false;
    await reload();
  }

  function uploadCard() {
    const card = el(document, 'section', 'mu-card');
    const pick = button(document, {
      label: form.file ? form.file.name : '音源を選ぶ', path: ICONS.note, className: 'mu-drop',
      onClick: async () => {
        try {
          const picked = await api.pickFile();
          if (!picked) return;
          form.file = picked;
          if (!form.title.trim()) form.title = String(picked.name ?? '').replace(/\.[^.]+$/u, '').slice(0, 120);
          state.error = '';
        } catch (error) { state.error = musicError(error, 'ファイルを選べませんでした。'); }
        draw();
      },
    });
    pick.disabled = state.busy;
    if (form.file) pick.append(el(document, 'small', 'mu-meta', `${formatBytes(form.file.size)} · ${formatClock(form.file.durationSeconds)}`));
    const fields = el(document, 'div', 'mu-fields');
    fields.append(
      field(document, { label: '曲名', value: form.title, maxLength: 120, onInput: (value) => { form.title = value; } }),
      field(document, { label: 'アーティスト', value: form.artist, maxLength: 120, onInput: (value) => { form.artist = value; } }),
      field(document, { label: 'アルバム', value: form.album, maxLength: 160, onInput: (value) => { form.album = value; } }),
      field(document, { label: '説明', value: form.description, maxLength: 1000, multiline: true, onInput: (value) => { form.description = value; } }),
    );
    const more = el(document, 'details', 'mu-more');
    more.append(
      el(document, 'summary', '', '詳細'),
      field(document, { label: 'クレジット', value: form.credits, maxLength: 2000, multiline: true, onInput: (value) => { form.credits = value; } }),
      field(document, { label: '歌詞', value: form.lyrics, maxLength: 12000, multiline: true, rows: 5, onInput: (value) => { form.lyrics = value; } }),
    );
    for (const control of [...fields.querySelectorAll('input, textarea'), ...more.querySelectorAll('textarea')]) control.disabled = state.busy;
    const rights = el(document, 'label', 'mu-check');
    const box = el(document, 'input'); box.type = 'checkbox'; box.checked = form.rights; box.disabled = state.busy;
    box.onchange = () => { form.rights = box.checked; draw(); };
    rights.append(box, document.createTextNode('この音源の権利を持っている'));
    const actions = el(document, 'div', 'mu-actions');
    const submit = button(document, { label: state.percent !== null ? '送信中' : 'アップロード', path: ICONS.upload, className: 'mu-button mu-button--primary', onClick: () => void startUpload() });
    submit.disabled = state.busy || !form.file || !form.rights;
    actions.append(submit);
    card.append(pick, fields, more, rights, actions);
    if (state.percent !== null) {
      const meter = el(document, 'div', 'mu-meter');
      meter.setAttribute('role', 'progressbar');
      meter.setAttribute('aria-valuemin', '0');
      meter.setAttribute('aria-valuemax', '100');
      meter.setAttribute('aria-valuenow', String(state.percent));
      meter.setAttribute('aria-label', '送信の進み');
      const bar = el(document, 'span');
      bar.style.width = `${Math.max(0, Math.min(100, state.percent))}%`;
      meter.append(bar);
      card.append(meter, el(document, 'p', 'mu-meta', `${state.percent}%`));
    }
    return card;
  }

  function row(item) {
    const entry = el(document, 'li', 'mu-item');
    const info = stateOf(item);
    const head = el(document, 'div', 'mu-item__head');
    const chip = el(document, 'span', `mu-state mu-state--${info.key}`);
    chip.append(icon(document, info.icon), document.createTextNode(info.label));
    head.append(el(document, 'strong', '', item.title || '無題'), chip);
    const meta = [item.artist, item.album, item.durationSeconds ? formatClock(item.durationSeconds) : '', item.byteSize ? formatBytes(item.byteSize) : ''].filter(Boolean).join(' · ');
    entry.append(head, el(document, 'p', 'mu-meta', meta));
    const actions = el(document, 'div', 'mu-actions');
    if (canUnpublish(item)) {
      const off = button(document, { label: '非公開', path: ICONS.unpublish, onClick: () => void run(item, 'unpublish') });
      off.disabled = state.busy;
      actions.append(off);
    } else {
      // 検査が終わるまでは出したまま押せない（clean のときだけ有効）。
      const publish = button(document, { label: '公開', path: ICONS.publish, className: 'mu-button mu-button--primary', onClick: () => void run(item, 'publish') });
      publish.disabled = state.busy || !canPublish(item);
      actions.append(publish);
      const remove = button(document, { label: '削除', path: ICONS.trash, className: 'mu-button mu-button--danger', onClick: () => void run(item, 'remove') });
      remove.disabled = state.busy;
      actions.append(remove);
    }
    entry.append(actions);
    return entry;
  }

  function gateCard() {
    const card = el(document, 'section', 'mu-card mu-gate');
    card.append(icon(document, ICONS.lock), el(document, 'p', '', state.error || (state.gate === 'link' ? MUSIC_ERRORS.music_link_required : 'Hubアカウントの登録が必要です。')));
    card.append(button(document, { label: '再読み込み', path: ICONS.refresh, onClick: () => void reload() }));
    return card;
  }

  function draw() {
    const root = el(document, 'div', 'mu-studio');
    if (state.error && state.gate === 'ok') root.append(el(document, 'p', 'mu-meta mu-meta--error', state.error));
    if (state.notice) root.append(el(document, 'p', 'mu-meta mu-meta--ok', state.notice));
    if (!state.loaded) root.append(el(document, 'p', 'mu-meta', '…'));
    else if (state.gate !== 'ok') root.append(gateCard());
    else {
      root.append(uploadCard());
      if (state.uploads.length) {
        const head = el(document, 'div', 'mu-list-head');
        head.append(el(document, 'h3', 'mu-title', '自分の曲'), button(document, { label: '更新', path: ICONS.refresh, iconOnly: true, className: 'mu-button mu-button--icon', onClick: () => void reload() }));
        const list = el(document, 'ul', 'mu-list');
        for (const item of state.uploads) list.append(row(item));
        root.append(head, list);
      }
    }
    const scroll = host.scrollTop;
    host.replaceChildren(root);
    host.scrollTop = scroll;
  }

  draw();
  void reload();
  timer = setTimer(() => void poll(), pollMs);
  return {
    destroy() {
      state.destroyed = true;
      stopProgress();
      if (timer !== null) clearTimer(timer);
      timer = null;
      host.replaceChildren();
    },
  };
}

/**
 * 画面の上に重ねて開く（`<dialog>`）。Esc・×・外側で閉じる。開いている間に呼ばれたら作り直さず前に出す。
 * 戻り値の close() で閉じる。
 */
export function openMusicUploadDialog({ document, api, confirmDelete, setTimer, clearTimer, pollMs }) {
  const existing = document.querySelector('dialog.mu-dialog');
  if (existing) return () => {};
  const dialog = el(document, 'dialog', 'mu-dialog');
  dialog.setAttribute('aria-label', '曲を公開');
  // 実機の <dialog> は close() を持つ。持たない環境（試験の DOM）でも同じ終わり方をする。
  const closeDialog = () => {
    if (typeof dialog.close === 'function') { dialog.close(); return; }
    dialog.removeAttribute('open');
    dialog.dispatchEvent(new document.defaultView.Event('close'));
  };
  const head = el(document, 'div', 'mu-dialog__head');
  head.append(
    icon(document, ICONS.note),
    el(document, 'h2', 'mu-title', '曲を公開'),
    button(document, { label: '閉じる', path: ICONS.close, iconOnly: true, className: 'mu-button mu-button--icon', onClick: closeDialog }),
  );
  const body = el(document, 'div', 'mu-dialog__body');
  dialog.append(head, body);
  document.body.append(dialog);
  const studio = renderMusicUpload(body, { document, api, confirmDelete, setTimer, clearTimer, pollMs });
  const finish = () => { studio.destroy(); dialog.remove(); };
  dialog.addEventListener('close', finish, { once: true });
  dialog.addEventListener('click', (event) => { if (event.target === dialog) closeDialog(); });
  if (typeof dialog.showModal === 'function') dialog.showModal(); else dialog.setAttribute('open', '');
  return closeDialog;
}
