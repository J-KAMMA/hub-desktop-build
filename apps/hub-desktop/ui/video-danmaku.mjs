// 動画の上を流れる時刻つきコメント（Hub Desktop）。描画・レーン・密度の上限・時計は danmaku-core.mjs（Web と同じファイル）。
// ここは、(1) 再生位置の読み取り元（YouTube は dock が enablejsapi の postMessage で受け取る currentTime、Hub動画は <video>）、
// (2) 区間ごとのコメントの取得（hub_detail video_timed_comments）、(3) プレーヤーの下の表示切替と入力欄、だけを持つ。
// プレーヤーには触れない。重ねる要素は Hub が作ったものだけ。
import { checkBody, createDanmakuLayer, DANMAKU_MAX_CHARS, fetchAllPages, readEnabled, writeEnabled } from './danmaku-core.mjs';
import { videoYouTubeId } from './video-home.mjs';

const NS = 'http://www.w3.org/2000/svg';
const ICONS = {
  on: ['M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z', 'M7 8h10', 'M7 12h6'],
  off: ['M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z', 'M3 3l18 18'],
  send: ['M3 12 21 4l-6 17-3-7z', 'M21 4 12 14'],
};
function icon(document, name) {
  const svg = document.createElementNS(NS, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  for (const d of ICONS[name]) {
    const path = document.createElementNS(NS, 'path');
    path.setAttribute('d', d);
    svg.append(path);
  }
  return svg;
}

const REFUSALS = {
  comments_closed: 'この動画はコメントを受け付けていません。',
  comments_followers_only: 'この動画は持ち主のフォロワーだけがコメントできます。',
  video_locked: 'この動画の閲覧条件を満たすとコメントできます。',
  rate_limited: '少し待ってからもう一度送ってください。',
  comment_too_long: 'コメントは120文字までです。',
};
const FAILED = 'コメントできませんでした。時間をおいてもう一度お試しください。';
const idOk = (value) => typeof value === 'string' && value.length > 0 && value.length <= 128 && !/[^A-Za-z0-9_-]/u.test(value);

/**
 * 視聴画面のプレーヤーに合わせた、読み取り元と重ね先を返す。合わなければ null（流さない）。
 * YouTube: 共有の dock の重ね先と時計。Hub動画: ステージに足す層と <video> の時計。
 */
export function watchDanmakuSource(stageElement, video, dock) {
  const youtubeId = videoYouTubeId(video);
  const native = stageElement?.querySelector?.('.vh-native-player');
  if (native) {
    const host = stageElement.ownerDocument.createElement('div');
    host.className = 'vd-host';
    host.setAttribute('aria-hidden', 'true');
    stageElement.append(host);
    return {
      host,
      getClock: () => ({ ms: Math.max(0, Math.round((native.currentTime || 0) * 1000)), playing: !native.paused && !native.ended }),
      release: () => host.remove(),
    };
  }
  if (youtubeId && dock && typeof dock.overlayHost === 'function') {
    const key = `video:${video.id ?? youtubeId}`;
    const host = dock.overlayHost(key);
    if (!host) return null;
    return { host, getClock: () => dock.clock(key), release() {} };
  }
  return null;
}

/**
 * 重ね先の層と、プレーヤーの下の行（表示切替・この場面へのコメント欄）を作る。
 * invoke は Tauri の invoke。閲覧条件で止まる動画は、取得も投稿も 403 で何も出ない。
 * 返す: { element, layer, destroy }。
 */
export function createVideoDanmaku(document, { videoId, source, invoke, signedIn, storage = null, isCurrent = () => true, layerOptions = {} }) {
  if (!idOk(videoId)) throw Error('invalid_video');
  const bar = document.createElement('div');
  bar.className = 'vd-bar';
  const toggle = document.createElement('button');
  toggle.type = 'button';
  toggle.className = 'vd-toggle';
  const form = document.createElement('form');
  form.className = 'vd-form';
  const input = document.createElement('input');
  input.type = 'text';
  input.className = 'vd-input';
  input.autocomplete = 'off';
  input.enterKeyHint = 'send';
  input.setAttribute('aria-label', 'この場面にコメント');
  input.placeholder = signedIn ? 'この場面にコメント' : 'ログインするとコメントできます';
  const send = document.createElement('button');
  send.type = 'submit';
  send.className = 'vd-send';
  send.title = 'コメントを送る';
  send.setAttribute('aria-label', 'コメントを送る');
  send.append(icon(document, 'send'));
  const note = document.createElement('p');
  note.className = 'vd-note';
  note.setAttribute('role', 'status');
  note.hidden = true;
  form.append(input, send);
  bar.append(toggle, form, note);

  let enabled = readEnabled(storage), busy = false, destroyed = false;
  const paintToggle = () => {
    const label = enabled ? '流れるコメントを隠す' : '流れるコメントを表示';
    toggle.title = label;
    toggle.setAttribute('aria-label', label);
    toggle.setAttribute('aria-pressed', String(enabled));
    toggle.replaceChildren(icon(document, enabled ? 'on' : 'off'));
  };
  const paintSend = () => {
    const clockReady = Boolean(source?.getClock?.());
    input.disabled = !signedIn || !clockReady || destroyed;
    send.disabled = input.disabled || busy || !input.value.trim();
  };
  const say = (text) => { note.textContent = text; note.hidden = !text; };

  const fetchWindow = (fromMs, toMs) => fetchAllPages(async (from, to, cursor) => {
    if (destroyed || !isCurrent()) return null;
    try {
      const value = cursor
        ? await invoke('hub_detail', { name: 'video_timed_comments_page', ids: [videoId, String(from), String(to), cursor] })
        : await invoke('hub_detail', { name: 'video_timed_comments', ids: [videoId, String(from), String(to)] });
      return value && Array.isArray(value.comments) ? value : null;
    } catch { return null; }
  }, fromMs, toMs);

  const layer = source ? createDanmakuLayer(document, source.host, { getClock: () => source.getClock(), fetchWindow, enabled, ...layerOptions }) : null;
  toggle.onclick = () => { enabled = !enabled; writeEnabled(storage, enabled); layer?.setEnabled(enabled); paintToggle(); };
  input.addEventListener('input', () => {
    const chars = Array.from(input.value);
    if (chars.length > DANMAKU_MAX_CHARS) input.value = chars.slice(0, DANMAKU_MAX_CHARS).join('');
    paintSend();
  });
  form.addEventListener('submit', async (event) => {
    event.preventDefault();
    if (busy || destroyed || input.disabled) return;
    const checked = checkBody(input.value);
    if (!checked.ok) { say(checked.reason === 'too_long' ? REFUSALS.comment_too_long : ''); return; }
    const offsetMs = source?.getClock?.()?.ms;
    if (!Number.isFinite(offsetMs)) return;
    busy = true; paintSend();
    try {
      const value = await invoke('hub_client_action', { action: 'video_timed_comment_create', target: videoId, options: { body: checked.body, offsetMs } });
      const comment = value?.comment;
      if (!comment || typeof comment.id !== 'string') throw Error('failed');
      // 1回だけ静止した1行で見せる。再生の時系列には入れない（取り直したときだけ再生に出る）。
      layer?.showOwn({ id: comment.id, body: comment.body ?? checked.body });
      input.value = '';
      say('');
    } catch (error) {
      const code = typeof error === 'string' ? error : error?.message;
      const known = Object.keys(REFUSALS).find((key) => typeof code === 'string' && code.includes(key));
      say(known ? REFUSALS[known] : FAILED);
    } finally {
      busy = false;
      if (!destroyed) paintSend();
    }
  });
  paintToggle();
  paintSend();
  // 時計は動画が準備できてから届く。それまで入力欄は閉じておく。
  const timer = typeof document.defaultView?.setInterval === 'function' ? document.defaultView.setInterval(() => { if (!destroyed) paintSend(); }, 1000) : null;

  return {
    element: bar,
    layer,
    destroy() {
      destroyed = true;
      if (timer !== null) document.defaultView.clearInterval(timer);
      layer?.destroy();
      source?.release?.();
      bar.remove();
    },
  };
}
