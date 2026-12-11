export const MAX_MUSIC_QUEUE = 200;
export const isPublicMusicTrackId = id => typeof id === 'string' && /^[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/iu.test(id);

/** Source is bounded before deduplication; case aliases preserve the first item. */
export function normalizeMusicQueue(source) {
  if (!Array.isArray(source) || source.length > MAX_MUSIC_QUEUE || !Array.from(source).every(track => track && isPublicMusicTrackId(track.id))) throw Error('music_queue_invalid');
  const seen = new Set();
  return source.flatMap(track => {
    const id = track.id.toLowerCase();
    if (seen.has(id)) return [];
    seen.add(id);
    const item = {id};
    for (const key of ['title','artist','album','artworkUrl']) if (typeof track[key] === 'string') item[key] = track[key];
    if (Number.isFinite(track.durationSeconds) && track.durationSeconds >= 0) item.durationSeconds = track.durationSeconds;
    if (track.playlistStub === true) item.playlistStub = true;
    return [item];
  });
}
export function enqueueMusicQueue(source, track, currentId, placement = 'last') {
  const queue = normalizeMusicQueue(source), item = normalizeMusicQueue([track])[0];
  if (!['last','next'].includes(placement)) throw Error('music_queue_invalid');
  const current = isPublicMusicTrackId(currentId) ? currentId.toLowerCase() : null;
  const existing = queue.findIndex(value => value.id === item.id);
  if (existing >= 0 && (placement === 'last' || current === item.id)) return queue;
  if (existing >= 0) queue.splice(existing, 1);
  if (queue.length >= MAX_MUSIC_QUEUE) throw Error('music_queue_full');
  if (placement === 'last') queue.push(item);
  else queue.splice(queue.findIndex(value => value.id === current) + 1, 0, item);
  return queue;
}
export function removeMusicQueue(source, id) {
  if (!isPublicMusicTrackId(id)) throw Error('music_queue_invalid');
  return normalizeMusicQueue(source).filter(track => track.id !== id.toLowerCase());
}
/** Unknown/current outside the switched queue: next starts at first, previous is unavailable. */
export function adjacentMusicQueueTrack(queue, currentId, direction) {
  if (![1,-1].includes(direction)) return null;
  const current = isPublicMusicTrackId(currentId) ? currentId.toLowerCase() : null;
  const index = queue.findIndex(track => track.id === current);
  return direction === -1 && index <= 0 ? null : queue[index + direction] ?? null;
}

// ---- Mixed play list (Hub tracks and external works in one order) ----
// An entry is {kind:'track', track} (Hub public track, UUID id) or {kind:'work', work} (external work).
const HUB_WORK_PREFIX = /^music:([0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12})$/iu;
export const mixedEntryKey = entry => entry?.kind === 'track' ? `t:${String(entry.track?.id ?? '').toLowerCase()}` : entry?.kind === 'work' ? `w:${entry.work?.id ?? ''}` : null;
/** Accepts entries, raw tracks, or raw works; a `music:<uuid>` work becomes a Hub track. Anything unusable is null. */
export function toMixedEntry(item) {
  if (!item || typeof item !== 'object' || item.kind === 'peer') return null;
  if (item.kind === 'track' || item.kind === 'work') {
    const inner = item.kind === 'track' ? item.track : item.work;
    if (!inner?.id) return null;
    if (item.kind === 'work') { const hub = HUB_WORK_PREFIX.exec(String(inner.id)); if (hub) return {kind: 'track', track: {...inner, id: hub[1].toLowerCase()}}; return item; }
    return isPublicMusicTrackId(inner.id) ? {kind: 'track', track: {...inner, id: inner.id.toLowerCase()}} : null;
  }
  const id = typeof item.id === 'string' ? item.id : '';
  if (!id) return null;
  const hub = HUB_WORK_PREFIX.exec(id);
  if (hub) return {kind: 'track', track: {...item, id: hub[1].toLowerCase()}};
  if (isPublicMusicTrackId(id)) return {kind: 'track', track: {...item, id: id.toLowerCase()}};
  return {kind: 'work', work: item};
}
/**
 * The list a tap on `start` queues: deduplicated, unplayable external works dropped (the start item is kept),
 * at most MAX_MUSIC_QUEUE entries. Items before the start stay for "previous", unless the start sits past the cap.
 */
export function buildMixedList(items, start = null, {isPlayable = () => true} = {}) {
  const startEntry = start ? toMixedEntry(start) : null, startKey = mixedEntryKey(startEntry);
  const seen = new Set(), all = [];
  for (const item of Array.isArray(items) ? items : []) {
    const entry = toMixedEntry(item), key = mixedEntryKey(entry);
    if (!entry || !key || seen.has(key)) continue;
    if (key !== startKey && !isPlayable(entry)) continue;
    seen.add(key); all.push(entry);
  }
  if (startEntry && !seen.has(startKey)) all.unshift(startEntry);
  const at = startKey ? all.findIndex(entry => mixedEntryKey(entry) === startKey) : 0;
  const from = at >= MAX_MUSIC_QUEUE ? at : 0;
  return all.slice(from, from + MAX_MUSIC_QUEUE);
}
export const hasMixedKey = (list, key) => Array.isArray(list) && typeof key === 'string' && list.some(entry => mixedEntryKey(entry) === key);
/** Next or previous entry that passes isPlayable, across kinds. Null when the key is not in the list or none is left. */
export function adjacentMixedEntry(list, currentKey, direction, {isPlayable = () => true} = {}) {
  if (![1, -1].includes(direction) || !Array.isArray(list)) return null;
  const index = list.findIndex(entry => mixedEntryKey(entry) === currentKey);
  if (index < 0) return null;
  for (let i = index + direction; i >= 0 && i < list.length; i += direction) if (isPlayable(list[i])) return list[i];
  return null;
}
/** The Hub tracks of a mixed list, as the audio queue. */
export const mixedHubTracks = list => normalizeMusicQueue((Array.isArray(list) ? list : []).filter(entry => entry.kind === 'track').map(entry => entry.track));
/** The list's Hub tracks are exactly the audio queue, in the same order. */
export function mixedMatchesQueue(list, queue) {
  const tracks = (Array.isArray(list) ? list : []).filter(entry => entry.kind === 'track').map(entry => entry.track.id);
  const ids = (Array.isArray(queue) ? queue : []).map(track => track.id);
  return tracks.length === ids.length && tracks.every((id, index) => id === ids[index]);
}
/** After the audio queue is edited (play next, remove): keep external works where they were and mirror the Hub tracks. */
export function reconcileMixedList(list, queue) {
  const ids = new Set(queue.map(track => track.id));
  const out = list.filter(entry => entry.kind !== 'track' || ids.has(entry.track.id));
  queue.forEach((track, i) => {
    if (out.some(entry => mixedEntryKey(entry) === `t:${track.id}`)) return;
    const before = i > 0 ? out.findIndex(entry => mixedEntryKey(entry) === `t:${queue[i - 1].id}`) : -1;
    out.splice(before + 1, 0, {kind: 'track', track: {...track}});
  });
  return out.slice(0, MAX_MUSIC_QUEUE);
}
/** A catalog grid tap: the tapped work and the rest of the visible list, as mixed entries (like a shelf tap). A work not in the list plays alone. */
export function catalogTapEntries(items, tapped) {
  const list = Array.isArray(items) ? items : [];
  const at = list.indexOf(tapped);
  return (at >= 0 ? list.slice(at) : [tapped]).map(work => ({kind: 'work', work}));
}
