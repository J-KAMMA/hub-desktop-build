// 再生のしかた（シャッフル・リピート）と音量。共有の再生エンジンが1つだけ持ち、下の再生バー・右列のカード・小窓が同じ値を使う。
// 値は端末にだけ残す（hub.music.playMode / hub.music.volume）。
export const REPEAT_MODES = ['off', 'all', 'one'];
const MODE_KEY = 'hub.music.playMode';
const VOLUME_KEY = 'hub.music.volume';
const HISTORY_CAP = 400;

const read = (storage, key) => { try { return storage?.getItem(key) ?? null; } catch { return null; } };
const write = (storage, key, value) => { try { storage?.setItem(key, value); } catch { /* 残せなくても再生は続ける */ } };

/** 保存された音量（0〜1）。無い・壊れているときは 0.8。 */
export function loadVolume(storage) {
  const value = Number(read(storage, VOLUME_KEY));
  return read(storage, VOLUME_KEY) !== null && Number.isFinite(value) && value >= 0 && value <= 1 ? value : 0.8;
}
export function saveVolume(storage, value) {
  if (Number.isFinite(value) && value >= 0 && value <= 1) write(storage, VOLUME_KEY, String(Math.round(value * 100) / 100));
}

export function createPlayMode({ storage = null, random = Math.random } = {}) {
  let shuffle = false, repeat = 'off';
  try {
    const saved = JSON.parse(read(storage, MODE_KEY) ?? 'null');
    if (saved && typeof saved === 'object') {
      shuffle = saved.shuffle === true;
      if (REPEAT_MODES.includes(saved.repeat)) repeat = saved.repeat;
    }
  } catch { /* 壊れた値は既定に戻す */ }
  // シャッフルで流した順。前の曲はここを戻る。次の曲はまだ流していない曲から選ぶ。
  let played = [];
  const listeners = new Set();
  const changed = () => {
    write(storage, MODE_KEY, JSON.stringify({ shuffle, repeat }));
    for (const fn of listeners) { try { fn(); } catch { /* 1つの描画の失敗で他を止めない */ } }
  };
  const pick = (pool) => pool[Math.min(pool.length - 1, Math.floor(random() * pool.length))];

  return {
    get shuffle() { return shuffle; },
    get repeat() { return repeat; },
    subscribe(fn) { listeners.add(fn); return () => listeners.delete(fn); },
    /** current: いま鳴っている曲の鍵。オンにした時点の曲を最初の1曲として数える。 */
    toggleShuffle(current = null) {
      shuffle = !shuffle;
      played = shuffle && current ? [current] : [];
      changed();
      return shuffle;
    },
    cycleRepeat() {
      repeat = REPEAT_MODES[(REPEAT_MODES.indexOf(repeat) + 1) % REPEAT_MODES.length];
      changed();
      return repeat;
    },
    /** 新しい一覧を始めた。シャッフルの記憶を捨てる。 */
    reset(current = null) { played = current ? [current] : []; },
    /** 曲を流し始めた。同じ曲の再開は数えない。 */
    mark(key) {
      if (typeof key !== 'string' || !key || played.at(-1) === key) return;
      played.push(key);
      if (played.length > HISTORY_CAP) played = played.slice(-HISTORY_CAP);
    },
    /**
     * シャッフルの次の曲。まだ流していない曲から選ぶ。全部流し終えたら、wrap のときだけ最初からやり直す
     * （直前の曲が続けて出ないよう、いまの曲は外す。1曲だけならその曲）。dry は有無を見るだけで、選ばず記憶も変えない。
     */
    pickNext(keys, current, { wrap = false, dry = false } = {}) {
      const list = Array.isArray(keys) ? keys.filter((key) => typeof key === 'string' && key) : [];
      const seen = new Set(played);
      let pool = list.filter((key) => key !== current && !seen.has(key));
      if (!pool.length && wrap) {
        pool = list.filter((key) => key !== current);
        if (!pool.length && list.includes(current)) pool = [current];
        if (pool.length && !dry) played = current ? [current] : [];
      }
      if (dry) return pool[0] ?? null;
      return pool.length ? pick(pool) : null;
    },
    /** シャッフルの前の曲：流した順を1つ戻る。一覧から消えた曲は飛ばす。動かすのは take のときだけ。 */
    pickPrev(keys, current, { take = false } = {}) {
      const list = new Set(Array.isArray(keys) ? keys : []);
      let end = played.length;
      if (end && played[end - 1] === current) end--;
      for (let i = end - 1; i >= 0; i--) {
        if (!list.has(played[i])) continue;
        if (take) played = played.slice(0, i + 1);
        return played[i] ?? null;
      }
      return null;
    },
  };
}

// 3か所（下の再生バー・右列のカード・小窓）で同じ絵と名前を使う。線で描く 24×24 の絵。
export const PLAY_MODE_PATHS = {
  shuffle: 'M3 7h4l9 10h5M3 17h4l3-3.3M13 9.3 16 7h5M18 4l3 3-3 3M18 14l3 3-3 3',
  repeat: 'M4 11V9a2 2 0 0 1 2-2h13M16 4l3 3-3 3M20 13v2a2 2 0 0 1-2 2H5M8 20l-3-3 3-3',
  repeatOne: 'M4 11V9a2 2 0 0 1 2-2h13M16 4l3 3-3 3M20 13v2a2 2 0 0 1-2 2H5M8 20l-3-3 3-3M11.5 10.5l1-.5v4',
  volume: 'M4 9h3l5-4v14l-5-4H4zM16 9a4 4 0 0 1 0 6M18.5 6.5a7.5 7.5 0 0 1 0 11',
  mute: 'M4 9h3l5-4v14l-5-4H4zM16 9.5l5 5M21 9.5l-5 5',
};
/** 押している状態に合わせた絵・名前。 */
export function playModeView({ shuffle = false, repeat = 'off' } = {}, volume = 1) {
  const r = REPEAT_MODES.includes(repeat) ? repeat : 'off';
  const muted = !(Number(volume) > 0);
  return {
    shuffle: { pressed: shuffle === true, label: shuffle === true ? 'シャッフルをオフ' : 'シャッフル', icon: 'shuffle' },
    repeat: { pressed: r !== 'off', mode: r, label: r === 'all' ? 'すべてリピート' : r === 'one' ? '1曲リピート' : 'リピート', icon: r === 'one' ? 'repeatOne' : 'repeat' },
    mute: { muted, label: muted ? 'ミュートを解除' : 'ミュート', icon: muted ? 'mute' : 'volume' },
  };
}
/** 線の絵を1つ作る（ボタンの中身を差し替えるとき用）。 */
export function playModeIcon(document, name, className = 'ic') {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 24 24'); svg.setAttribute('aria-hidden', 'true'); svg.setAttribute('class', className);
  const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
  path.setAttribute('d', PLAY_MODE_PATHS[name]);
  path.setAttribute('fill', 'none'); path.setAttribute('stroke', 'currentColor'); path.setAttribute('stroke-width', '1.8'); path.setAttribute('stroke-linecap', 'round'); path.setAttribute('stroke-linejoin', 'round');
  svg.append(path);
  return svg;
}
/** ボタンを状態に合わせる。絵は変わったときだけ差し替える。 */
export function paintModeButton(document, button, { label, icon, pressed }) {
  if (button.dataset.icon !== icon) { button.replaceChildren(playModeIcon(document, icon, button.dataset.iconClass || 'ic')); button.dataset.icon = icon; }
  button.setAttribute('aria-label', label); button.title = label;
  if (pressed !== undefined) button.setAttribute('aria-pressed', String(pressed));
}
