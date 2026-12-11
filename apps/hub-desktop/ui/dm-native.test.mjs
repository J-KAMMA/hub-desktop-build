import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { createNativeDm } from './dm-native.mjs';
import * as view from './dm-native-view.mjs';

const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');
const tick = () => new Promise((done) => setImmediate(done));

// Rust の dm_* を真似た偽物。DESIGN.md §7 の形だけを守る。
function native(overrides = {}) {
  const calls = [];
  const state = {
    conversations: [
      { peerKey: 'k-old', handle: 'old', displayName: 'ふるい', lastText: 'a', lastAt: '2026-12-06T00:00:00Z', unread: 0, state: 'ok' },
      { peerKey: 'k-new', handle: 'new', displayName: 'あたらしい', lastText: 'b', lastAt: '2026-12-07T00:00:00Z', unread: 2, state: 'ok' },
      { peerKey: 'k-req', handle: 'req', lastText: 'hi', lastAt: '2026-12-07T01:00:00Z', unread: 1, state: 'request' },
      { peerKey: 'k-bad', handle: 'bad', lastText: 'x', lastAt: '2026-12-07T02:00:00Z', unread: 5, state: 'blocked' },
    ],
    threads: { 'k-new': [{ id: 'm2', mine: false, body: 'second', ts: 2, status: 'sent' }, { id: 'm1', mine: true, body: 'first', ts: 1, status: 'read' }], 'k-req': [{ id: 'r1', mine: false, body: 'hi', ts: 1, status: 'sent' }] },
    status: { enabled: true, torReady: true, visibility: 'mutuals', mailboxRole: 'none', pending: 0 },
  };
  const handlers = {};
  const invoke = async (command, args) => {
    calls.push([command, args]);
    if (overrides[command]) return overrides[command](args, state);
    switch (command) {
      case 'dm_conversations': return structuredClone(state.conversations);
      case 'dm_thread': return structuredClone(state.threads[args.peerKey] ?? []);
      case 'dm_status': return structuredClone(state.status);
      case 'dm_send': return { id: 'sent-1', status: 'pending' };
      case 'dm_mark_read': case 'dm_enable': case 'dm_disable': case 'dm_set_visibility': return null;
      case 'dm_accept': state.conversations.find((c) => c.peerKey === args.peerKey).state = 'ok'; return null;
      case 'dm_block': state.conversations.find((c) => c.peerKey === args.peerKey).state = 'blocked'; return null;
      case 'dm_open': return { peerKey: 'k-new' };
      default: throw new Error('unexpected ' + command);
    }
  };
  const listen = async (name, handler) => { handlers[name] = handler; return () => delete handlers[name]; };
  return { invoke, listen, calls, handlers, state };
}
const make = (n, extra = {}) => { const snaps = []; const dm = createNativeDm({ invoke: n.invoke, listen: n.listen, onChange: (s) => snaps.push(s), ...extra }); return { dm, snaps }; };

test('the conversation list comes from dm_conversations: newest first, requests apart, blocked hidden, unread summed', async () => {
  const n = native(); const { dm } = make(n);
  assert.equal(await dm.load(), true);
  const snap = dm.snapshot();
  assert.deepEqual(snap.conversations.map((r) => r.peerKey), ['k-new', 'k-old']);
  assert.deepEqual(snap.requests.map((r) => r.peerKey), ['k-req']);
  assert.deepEqual(snap.blocked.map((r) => r.peerKey), ['k-bad']);
  assert.equal(snap.unread, 3, 'blocked unread is not counted');
  assert.deepEqual(n.calls.map((c) => c[0]), ['dm_conversations']);
});

test('opening a conversation loads dm_thread oldest first and marks it read', async () => {
  const n = native(); const { dm } = make(n);
  await dm.load();
  assert.equal(await dm.select('k-new'), true);
  assert.deepEqual(dm.snapshot().thread.map((m) => m.id), ['m1', 'm2']);
  assert.ok(n.calls.some(([c, a]) => c === 'dm_mark_read' && a.peerKey === 'k-new'));
  assert.equal(dm.snapshot().conversations.find((r) => r.peerKey === 'k-new').unread, 0);
});

test('a request is shown without being marked read', async () => {
  const n = native(); const { dm } = make(n);
  await dm.load(); await dm.select('k-req');
  assert.equal(dm.snapshot().thread.length, 1);
  assert.equal(n.calls.some(([c]) => c === 'dm_mark_read'), false);
});

test('sending shows pending first, then sent when dm://status arrives', async () => {
  const n = native(); const { dm, snaps } = make(n);
  await dm.attach(); await dm.load(); await dm.select('k-new');
  snaps.length = 0;
  await dm.send('  こんにちは  ');
  const sendCall = n.calls.find(([c]) => c === 'dm_send');
  assert.deepEqual(sendCall[1], { peerKey: 'k-new', body: 'こんにちは' });
  assert.equal(dm.snapshot().thread.at(-1).status, 'pending');
  assert.equal(dm.snapshot().thread.at(-1).id, 'sent-1');
  assert.ok(snaps.some((s) => s.thread.at(-1)?.status === 'pending'), 'a pending frame was emitted');
  n.handlers['dm://status']({ id: 'sent-1', status: 'sent' });
  assert.equal(dm.snapshot().thread.at(-1).status, 'sent');
  n.handlers['dm://status']({ id: 'sent-1', status: 'read' });
  assert.equal(dm.snapshot().thread.at(-1).status, 'read');
  n.handlers['dm://status']({ id: 'nope', status: 'read' });
  n.handlers['dm://status']({ id: 'sent-1', status: 'bogus' });
  assert.equal(dm.snapshot().thread.at(-1).status, 'read', 'unknown ids and values are ignored');
});

test('a failed send leaves a failed mark; empty and oversize bodies are never sent', async () => {
  const n = native({ dm_send: async () => { throw new Error('tor_unavailable'); } }); const { dm } = make(n);
  await dm.load(); await dm.select('k-new');
  assert.equal(await dm.send('   '), false);
  assert.equal(await dm.send('x'.repeat(4001)), false);
  assert.equal(n.calls.filter(([c]) => c === 'dm_send').length, 0);
  await dm.send('hello');
  assert.equal(dm.snapshot().thread.at(-1).status, 'failed');
});

test('send without an open conversation does nothing', async () => {
  const n = native(); const { dm } = make(n);
  await dm.load();
  assert.equal(await dm.send('hello'), false);
  assert.equal(n.calls.some(([c]) => c === 'dm_send'), false);
});

test('dm://message reloads the list and, for the open conversation, the thread and read state', async () => {
  const n = native(); const { dm } = make(n);
  await dm.attach(); await dm.load(); await dm.select('k-new');
  n.state.threads['k-new'].push({ id: 'm3', mine: false, body: 'third', ts: 3, status: 'sent' });
  n.state.conversations.find((c) => c.peerKey === 'k-new').unread = 1;
  n.calls.length = 0;
  await n.handlers['dm://message']({ peerKey: 'k-new', id: 'm3' });
  assert.deepEqual(dm.snapshot().thread.map((m) => m.id), ['m1', 'm2', 'm3']);
  assert.ok(n.calls.some(([c]) => c === 'dm_mark_read'));
  n.calls.length = 0;
  await n.handlers['dm://message']({ peerKey: 'k-old', id: 'z' });
  assert.equal(n.calls.some(([c]) => c === 'dm_thread'), false, 'other conversations only refresh the list');
});

test('dm://key-changed marks the conversation', async () => {
  const n = native(); const { dm } = make(n);
  await dm.attach(); await dm.load();
  n.handlers['dm://key-changed']({ peerKey: 'k-old' });
  assert.equal(dm.snapshot().keyChanged.has('k-old'), true);
  const document = new JSDOM('<body></body>').window.document;
  const nodes = view.renderConversationList(document, dm.snapshot(), { onSelect() {}, onAccept() {}, onBlock() {} });
  const warned = nodes.filter((x) => x.dataset?.peerKey === 'k-old')[0];
  assert.ok(warned.querySelector('.dm-key-warning'));
  assert.equal(nodes.find((x) => x.dataset?.peerKey === 'k-new').querySelector('.dm-key-warning'), null);
});

test('accept moves a request into the list; block removes it and closes it', async () => {
  const n = native(); const { dm } = make(n);
  await dm.load(); await dm.select('k-req');
  await dm.accept('k-req');
  assert.ok(n.calls.some(([c, a]) => c === 'dm_accept' && a.peerKey === 'k-req'));
  assert.ok(dm.snapshot().conversations.some((r) => r.peerKey === 'k-req'));
  assert.equal(dm.snapshot().requests.length, 0);
  const n2 = native(); const b = make(n2);
  await b.dm.load(); await b.dm.select('k-req');
  await b.dm.block('k-req');
  assert.ok(n2.calls.some(([c, a]) => c === 'dm_block' && a.peerKey === 'k-req'));
  assert.equal(b.dm.snapshot().active, null);
  assert.equal(b.dm.snapshot().requests.length, 0);
});

test('dm_open: success selects the peer; each error maps to a short code', async () => {
  const ok = native(); const a = make(ok);
  const result = await a.dm.openWith('profile-1');
  assert.deepEqual(result, { ok: true, peerKey: 'k-new' });
  assert.deepEqual(ok.calls.find(([c]) => c === 'dm_open')[1], { profileId: 'profile-1' });
  assert.equal(a.dm.snapshot().active, 'k-new');
  for (const code of ['no_card', 'not_allowed', 'tor_unavailable']) {
    const viaValue = make(native({ dm_open: async () => ({ error: code }) }));
    assert.deepEqual(await viaValue.dm.openWith('p'), { ok: false, error: code });
    const viaThrow = make(native({ dm_open: async () => { throw code; } }));
    assert.deepEqual(await viaThrow.dm.openWith('p'), { ok: false, error: code });
  }
  assert.deepEqual(await make(native({ dm_open: async () => { throw new Error('weird'); } })).dm.openWith('p'), { ok: false, error: 'failed' });
});

test('dm_open errors render as an icon plus a short phrase', () => {
  const document = new JSDOM('<body></body>').window.document;
  for (const [code, text] of [['no_card', 'DMを受け付けていません'], ['not_allowed', 'DMを送れる範囲ではありません'], ['tor_unavailable', 'Torにつながっていません'], ['mystery', '開けませんでした']]) {
    const node = view.openErrorView(document, code);
    assert.ok(node.querySelector('svg'), code);
    assert.equal(node.textContent, text);
    assert.equal(node.dataset.dmError, code === 'mystery' ? 'failed' : code);
  }
  assert.ok(view.OPEN_ERRORS.no_card.icon === 'lock');
});

test('settings calls: enable, disable, visibility; status is re-read after each', async () => {
  const n = native(); const { dm } = make(n);
  await dm.enable('followers');
  assert.deepEqual(n.calls.filter(([c]) => c === 'dm_enable')[0][1], { visibility: 'followers' });
  await dm.setVisibility('everyone');
  assert.deepEqual(n.calls.filter(([c]) => c === 'dm_set_visibility')[0][1], { visibility: 'everyone' });
  assert.equal(await dm.setVisibility('nobody'), null, 'unknown visibility is not sent');
  assert.equal(n.calls.filter(([c]) => c === 'dm_set_visibility').length, 1);
  await dm.disable();
  assert.ok(n.calls.some(([c]) => c === 'dm_disable'));
  assert.equal(n.calls.filter(([c]) => c === 'dm_status').length, 3);
});

test('settings panel: one toggle, three ranges, a status dot', async () => {
  const document = new JSDOM('<body></body>').window.document;
  const seen = [];
  const box = view.renderDmSettings(document, { enabled: true, torReady: false, visibility: 'followers' }, { onToggle: (on) => seen.push(['toggle', on]), onVisibility: (v) => seen.push(['vis', v]) });
  document.body.append(box);
  assert.equal(box.querySelectorAll('input[type=checkbox]').length, 1);
  assert.equal(box.querySelector('input[type=checkbox]').checked, true);
  assert.deepEqual([...box.querySelectorAll('input[type=radio]')].map((r) => r.value), ['mutuals', 'followers', 'everyone']);
  assert.deepEqual([...box.querySelectorAll('.dm-visibility-item span')].map((s) => s.textContent), ['相互フォロー', 'フォロワー', '全員']);
  assert.equal(box.querySelector('input[value=followers]').checked, true);
  assert.equal(box.querySelector('.dm-dot').dataset.state, 'connecting');
  box.querySelector('input[value=everyone]').click();
  box.querySelector('input[type=checkbox]').click();
  assert.deepEqual(seen, [['vis', 'everyone'], ['toggle', false]]);
  const off = view.renderDmSettings(document, { enabled: false }, { onToggle() {}, onVisibility() {} });
  assert.equal(off.querySelector('.dm-dot').dataset.state, 'off');
  assert.ok([...off.querySelectorAll('input[type=radio]')].every((r) => r.disabled));
  const ready = view.renderDmSettings(document, { enabled: true, torReady: true, visibility: 'mutuals' }, { onToggle() {}, onVisibility() {} });
  assert.equal(ready.querySelector('.dm-dot').dataset.state, 'ready');
});

test('list and thread rendering: request rows carry accept and block, bubbles carry a status mark', async () => {
  const n = native(); const { dm } = make(n);
  await dm.load(); await dm.select('k-new');
  const document = new JSDOM('<body></body>').window.document;
  const acted = [];
  const nodes = view.renderConversationList(document, dm.snapshot(), { onSelect: (k) => acted.push(['select', k]), onAccept: (k) => acted.push(['accept', k]), onBlock: (k) => acted.push(['block', k]) });
  const requests = nodes.find((x) => x.dataset?.dmRequests !== undefined);
  assert.ok(requests, 'リクエスト section');
  requests.querySelector('.dm-accept').click(); requests.querySelector('.dm-block').click();
  nodes[0].click();
  assert.deepEqual(acted, [['accept', 'k-req'], ['block', 'k-req'], ['select', 'k-new']]);
  assert.equal(nodes[0].classList.contains('active'), true);
  const bubbles = view.renderThread(document, dm.snapshot(), { relTime: () => '' }).filter((node) => node.classList.contains('bubble-row'));
  assert.equal(bubbles.length, 2);
  assert.equal(bubbles[0].querySelector('.dm-status').dataset.status, 'read');
  assert.equal(bubbles[1].querySelector('.dm-status'), null, "the peer's bubble has no status");
  assert.equal(bubbles[0].classList.contains('own'), true);
  for (const status of ['pending', 'sent', 'read', 'failed']) assert.ok(view.statusMark(document, status).querySelector('svg'), status);
  const empty = view.renderConversationList(document, { conversations: [], requests: [], keyChanged: new Set() }, {});
  assert.equal(empty.length, 1);
  assert.ok(empty[0].querySelector('svg'));
});

test('a failed conversation load surfaces an error code and recovers on retry', async () => {
  let fail = true;
  const n = native({ dm_conversations: async (a, s) => { if (fail) throw new Error('dm_unavailable'); return s.conversations; } });
  const { dm } = make(n);
  assert.equal(await dm.load(), false);
  assert.equal(dm.snapshot().error, 'dm_unavailable');
  fail = false;
  assert.equal(await dm.load(), true);
  assert.equal(dm.snapshot().error, null);
});

test('thread rendering adds a date divider per day and groups runs of one sender within a day', () => {
  const document = new JSDOM('<body></body>').window.document;
  const at = (day, hour) => new Date(2026, 9, day, hour).getTime();
  const snap = { thread: [
    { id: 'a', mine: false, body: '1', ts: at(14, 9), status: 'sent' },
    { id: 'b', mine: false, body: '2', ts: at(14, 10), status: 'sent' },
    { id: 'c', mine: true, body: '3', ts: at(14, 11), status: 'sent' },
    { id: 'd', mine: true, body: '4', ts: at(15, 9), status: 'read' },
  ] };
  const kinds = view.renderThread(document, snap, {}).map((node) => node.classList.contains('msg-date') ? 'date' : node.dataset.messageId + ':' + [...node.classList].filter((name) => name.startsWith('grp-')).join('+'));
  assert.deepEqual(kinds, ['date', 'a:grp-first', 'b:grp-mid+grp-last', 'c:grp-first+grp-last', 'date', 'd:grp-first+grp-last']);
});
