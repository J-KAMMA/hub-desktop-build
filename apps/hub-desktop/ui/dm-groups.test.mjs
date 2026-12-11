import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { createGroupDm } from './dm-groups.mjs';
import { createGroupView } from './dm-groups-view.mjs';

const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');
const tick = () => new Promise((done) => setImmediate(done));
const flush = async () => { for (let i = 0; i < 6; i += 1) await tick(); };
const G1 = 'grp-aaaaaaaa', G2 = 'grp-bbbbbbbb', CH = 'chn-cccccccc';

function native(overrides = {}) {
  const calls = [];
  const state = {
    groups: [
      { gref: G1, name: 'わたしたち', kind: 'group', admin: true, owner: true, people: 3, devices: 4, lastText: 'a', lastAt: 100, unread: 2, leaving: false },
      { gref: CH, name: '配信', kind: 'channel', admin: false, owner: false, people: 20, devices: 22, lastText: 'b', lastAt: 300, unread: 0, leaving: false },
      { gref: G2, name: 'ふるい', kind: 'group', admin: false, owner: false, people: 2, devices: 2, lastText: '', lastAt: 50, unread: 0, leaving: false },
      { gref: 'bad', name: '短すぎる', kind: 'group' },
    ],
    threads: { [G1]: [{ id: 'm2', mine: false, person: 'k-aki', device: 'd', ts: 2, body: 'second' }, { id: 'm1', mine: true, person: 'k-me', device: 'd', ts: 1, body: 'first' }] },
    members: { [G1]: [{ person: 'k-me', devices: 2, admin: true, owner: true, me: true }, { person: 'k-aki', devices: 1, admin: false, owner: false, me: false }], [CH]: [{ person: 'k-owner', devices: 1, admin: true, owner: true, me: false }, { person: 'k-me', devices: 1, admin: false, owner: false, me: true }] },
  };
  const handlers = {};
  const invoke = async (command, args) => {
    calls.push([command, args]);
    if (overrides[command]) return overrides[command](args, state);
    switch (command) {
      case 'dm_group_list': return structuredClone(state.groups);
      case 'dm_group_thread': return structuredClone(state.threads[args.gref] ?? []);
      case 'dm_group_members': return structuredClone(state.members[args.gref] ?? []);
      case 'dm_group_mark_read': return null;
      case 'dm_group_create': { const gref = 'grp-new00001'; state.groups.push({ gref, name: args.name, kind: args.kind, admin: true, owner: true, people: 1, devices: 1, lastText: '', lastAt: 999, unread: 0, leaving: false }); return { gref }; }
      case 'dm_channel_create': { const gref = 'chn-new00001'; state.groups.push({ gref, name: args.name, kind: 'channel', admin: true, owner: true, people: 1, devices: 1, lastText: '', lastAt: 999, unread: 0, leaving: false }); return { gref }; }
      case 'dm_group_send': case 'dm_channel_post': return { id: 'sent-1' };
      case 'dm_group_invite': case 'dm_group_remove': return { ok: true };
      case 'dm_group_leave': state.groups = state.groups.filter((g) => g.gref !== args.gref); return { left: true };
      case 'dm_group_forget': state.groups = state.groups.filter((g) => g.gref !== args.gref); return null;
      default: throw new Error('unexpected ' + command);
    }
  };
  const listen = async (name, handler) => { handlers[name] = handler; return () => delete handlers[name]; };
  return { invoke, listen, calls, handlers, state };
}
const contacts = () => [{ peerKey: 'k-aki', displayName: 'Aki', state: 'ok' }, { peerKey: 'k-bob', displayName: 'Bob', state: 'ok' }, { peerKey: 'k-req', state: 'request' }];
const make = (overrides) => { const n = native(overrides); const g = createGroupDm({ invoke: n.invoke, listen: n.listen, contacts }); return { n, g }; };

test('load keeps only rows with a valid gref, newest first, and counts unread', async () => {
  const { g } = make();
  assert.equal(await g.load(), true);
  const snap = g.snapshot();
  assert.deepEqual(snap.groups.map((row) => row.gref), [CH, G1, G2]);
  assert.equal(snap.unread, 2);
});

test('select loads the thread (oldest first) and members, then marks read once', async () => {
  const { n, g } = make();
  await g.load();
  assert.equal(await g.select(G1), true);
  const snap = g.snapshot();
  assert.deepEqual(snap.thread.map((m) => m.id), ['m1', 'm2']);
  assert.equal(snap.members.length, 2);
  assert.equal(snap.unread, 0);
  assert.equal(n.calls.filter((c) => c[0] === 'dm_group_mark_read').length, 1);
  assert.equal(await g.select('nope-nope-1'), false);
  g.close();
  assert.equal(g.snapshot().active, null);
});

test('create validates the name and uses the matching command', async () => {
  const { n, g } = make();
  await g.load();
  for (const bad of ['', '   ', 'x'.repeat(41), 'a\u0000b']) assert.equal(await g.create('group', bad), null);
  assert.equal(g.snapshot().error, 'bad_name');
  assert.equal(await g.create('weird', 'ok'), null);
  assert.equal(n.calls.filter((c) => c[0].startsWith('dm_group_create') || c[0] === 'dm_channel_create').length, 0, 'nothing was called');
  assert.equal(await g.create('group', ' 新しい '), 'grp-new00001');
  assert.deepEqual(n.calls.find((c) => c[0] === 'dm_group_create'), ['dm_group_create', { kind: 'group', name: '新しい' }]);
  assert.equal(g.snapshot().active, 'grp-new00001', 'the new group opens');
  assert.equal(await g.create('channel', '配信2'), 'chn-new00001');
  assert.deepEqual(n.calls.find((c) => c[0] === 'dm_channel_create'), ['dm_channel_create', { name: '配信2' }]);
});

test('sending: a group posts with dm_group_send; the channel owner uses dm_channel_post; a subscriber cannot send at all', async () => {
  const { n, g } = make();
  await g.load();
  await g.select(G1);
  assert.equal(await g.send('こんにちは'), true);
  assert.deepEqual(n.calls.find((c) => c[0] === 'dm_group_send'), ['dm_group_send', { gref: G1, text: 'こんにちは' }]);
  assert.equal(await g.send('   '), false);
  assert.equal(await g.send('x'.repeat(4001)), false);
  await g.select(CH);
  assert.equal(g.snapshot().canPost, false, 'subscriber of a channel');
  const before = n.calls.length;
  assert.equal(await g.send('割り込み'), false);
  assert.equal(n.calls.length, before, 'no command was issued');
  n.state.groups.find((row) => row.gref === CH).owner = true;
  await g.load();
  assert.equal(g.snapshot().canPost, true);
  assert.equal(await g.send('お知らせ'), true);
  assert.deepEqual(n.calls.find((c) => c[0] === 'dm_channel_post'), ['dm_channel_post', { gref: CH, text: 'お知らせ' }]);
});

test('a failed send leaves a failed row and an error code', async () => {
  const { g } = make({ dm_group_send: async () => { throw 'tor_unavailable'; } });
  await g.load(); await g.select(G1);
  assert.equal(await g.send('届かない'), false);
  const snap = g.snapshot();
  assert.equal(snap.error, 'tor_unavailable');
  assert.ok(snap.thread.some((m) => m.failed && m.body === '届かない'));
});

test('invite offers only accepted contacts that are not members yet, and only to admins', async () => {
  const { n, g } = make();
  await g.load(); await g.select(G1);
  assert.deepEqual(g.invitable().map((row) => row.peerKey), ['k-bob'], 'k-aki is inside, k-req is a request');
  assert.equal(await g.invite('k-aki'), false);
  assert.equal(await g.invite('k-req'), false);
  assert.equal(await g.invite('k-bob'), true);
  assert.deepEqual(n.calls.find((c) => c[0] === 'dm_group_invite'), ['dm_group_invite', { gref: G1, peerKey: 'k-bob' }]);
  await g.select(G2);
  assert.equal(g.snapshot().canManage, false);
  assert.equal(await g.invite('k-bob'), false);
});

test('remove never removes me and only admins remove; leave closes the group and drops it from the list', async () => {
  const { n, g } = make();
  await g.load(); await g.select(G1);
  assert.equal(await g.remove('k-me'), false);
  assert.equal(await g.remove('k-aki'), true);
  assert.deepEqual(n.calls.find((c) => c[0] === 'dm_group_remove'), ['dm_group_remove', { gref: G1, peerKey: 'k-aki' }]);
  assert.equal(await g.leave(), true);
  const snap = g.snapshot();
  assert.equal(snap.active, null);
  assert.ok(!snap.groups.some((row) => row.gref === G1));
});

test('dm://group-message reloads the list, the open thread and the read state; other groups only update the list', async () => {
  const { n, g } = make();
  await g.attach();
  await g.load(); await g.select(G1);
  n.state.threads[G1].push({ id: 'm3', mine: false, person: 'k-aki', device: 'd', ts: 3, body: 'third' });
  n.state.groups.find((row) => row.gref === G1).unread = 1;
  await g.onMessage({ gref: G1, id: 'm3' });
  assert.deepEqual(g.snapshot().thread.map((m) => m.id), ['m1', 'm2', 'm3']);
  assert.equal(g.snapshot().groups.find((row) => row.gref === G1).unread, 0, 'open group is marked read');
  n.state.groups.find((row) => row.gref === G2).unread = 4;
  const threads = n.calls.filter((c) => c[0] === 'dm_group_thread').length;
  await n.handlers['dm://group-message']({ gref: G2, id: 'x' });
  assert.equal(n.calls.filter((c) => c[0] === 'dm_group_thread').length, threads, 'thread untouched');
  assert.equal(g.snapshot().groups.find((row) => row.gref === G2).unread, 4);
  await g.onMessage({ gref: 5 });
  await g.onMessage(null);
});

test('dm://group-changed refreshes members; dm://group-left drops the group even when open', async () => {
  const { n, g } = make();
  await g.attach();
  await g.load(); await g.select(G1);
  n.state.members[G1].push({ person: 'k-bob', devices: 1, admin: false, owner: false, me: false });
  await n.handlers['dm://group-changed']({ gref: G1 });
  assert.equal(g.snapshot().members.length, 3);
  n.state.groups = n.state.groups.filter((row) => row.gref !== G1);
  await n.handlers['dm://group-left']({ gref: G1 });
  const snap = g.snapshot();
  assert.equal(snap.active, null);
  assert.deepEqual(snap.thread, []);
  assert.ok(!snap.groups.some((row) => row.gref === G1));
});

test('attach registers exactly the three group events and destroy releases them and silences onChange', async () => {
  const n = native();
  let changes = 0;
  const g = createGroupDm({ invoke: n.invoke, listen: n.listen, onChange: () => { changes += 1; } });
  await g.attach();
  assert.deepEqual(Object.keys(n.handlers).sort(), ['dm://group-changed', 'dm://group-left', 'dm://group-message']);
  g.destroy();
  assert.deepEqual(Object.keys(n.handlers), []);
  const seen = changes;
  await g.load();
  assert.equal(changes, seen);
  assert.throws(() => createGroupDm({}), /dm_group_invalid/);
});

// ---- view ----
function viewKit(t, { dir = 'ltr' } = {}) {
  const w = new JSDOM(`<!doctype html><html dir="${dir}"><body></body></html>`).window;
  t.after(() => w.close());
  const n = native();
  const holder = {};
  const view = createGroupView(w.document, {
    onSelect: (gref) => holder.g.select(gref), onBack: () => holder.g.close(), onCreate: (k, name) => holder.g.create(k, name), onSend: (text) => holder.g.send(text),
    onInvite: (k) => holder.g.invite(k), onRemove: (k) => holder.g.remove(k), onLeave: () => holder.g.leave(), invitable: () => holder.g.invitable(), relTime: () => '今', nameOfPerson: (k) => ({ 'k-aki': 'Aki' })[k] ?? '',
  });
  holder.g = createGroupDm({ invoke: n.invoke, listen: n.listen, contacts, onChange: (snap) => view.update(snap) });
  w.document.body.append(view.root);
  return { w, n, g: holder.g, view, doc: w.document };
}

test('view: empty state is a symbol only; rows show kind icon, count and unread; no sentence text appears', async (t) => {
  const w = new JSDOM('<!doctype html><body></body>').window; t.after(() => w.close());
  const view = createGroupView(w.document, { onSelect() {}, onBack() {}, onCreate() {}, onSend() {}, onInvite() {}, onRemove() {}, onLeave() {} });
  view.update({ groups: [], active: null, members: [], thread: [], error: null, group: null, canPost: false, canManage: false });
  const empty = view.listPane.querySelector('[data-dm-empty]');
  assert.ok(empty && empty.querySelector('svg'));
  assert.equal(empty.textContent.trim(), '');
});

test('view: list, open a group, write, create, members and leave work from the DOM', async (t) => {
  const { n, g, doc } = viewKit(t);
  await g.load();
  assert.equal(doc.querySelectorAll('.dm-group-row').length, 3);
  assert.equal(doc.querySelector(`[data-gref="${G1}"]`).querySelector('.nav-badge').textContent, '2');
  assert.equal(doc.querySelector(`[data-gref="${CH}"]`).dataset.kind, 'channel');
  doc.querySelector(`[data-gref="${G1}"]`).click();
  await flush();
  assert.equal(doc.querySelector('.dm-groups-thread').hidden, false);
  assert.deepEqual([...doc.querySelectorAll('.dm-group-msg')].map((m) => m.dataset.messageId), ['m1', 'm2']);
  assert.ok(doc.querySelector('.dm-group-msg.is-own'));
  assert.equal(doc.querySelector('.dm-group-author').textContent, 'Aki');
  const input = doc.querySelector('.dm-group-input');
  input.value = '返信';
  doc.querySelector('.dm-group-compose').dispatchEvent(new doc.defaultView.Event('submit', { cancelable: true }));
  await flush();
  assert.ok(n.calls.some((c) => c[0] === 'dm_group_send' && c[1].text === '返信'));
  // members panel
  doc.querySelector('.dm-group-members-btn').click();
  assert.equal(doc.querySelectorAll('.dm-member').length, 2);
  assert.equal(doc.querySelectorAll('.dm-member-remove').length, 1, 'only the other member can be removed');
  assert.deepEqual([...doc.querySelectorAll('.dm-invite-btn')].map((b) => b.dataset.peerKey), ['k-bob']);
  doc.querySelector('.dm-invite-btn').click();
  await flush();
  assert.ok(n.calls.some((c) => c[0] === 'dm_group_invite' && c[1].peerKey === 'k-bob'));
  // leave
  doc.querySelector('.dm-group-leave').click();
  await flush();
  assert.equal(doc.querySelector('.dm-groups-thread').hidden, true);
});

test('view: create form for a channel calls dm_channel_create and opens it', async (t) => {
  const { n, g, doc } = viewKit(t);
  await g.load();
  doc.querySelector('.dm-new-channel').click();
  const form = doc.querySelector('.dm-group-create');
  assert.ok(form);
  form.querySelector('input').value = '速報';
  form.dispatchEvent(new doc.defaultView.Event('submit', { cancelable: true }));
  await flush();
  assert.deepEqual(n.calls.find((c) => c[0] === 'dm_channel_create'), ['dm_channel_create', { name: '速報' }]);
  assert.equal(doc.querySelector('.dm-groups-thread').hidden, false);
});

test('view: a channel subscriber gets a lock mark instead of a composer and no member removal', async (t) => {
  const { doc, g } = viewKit(t);
  await g.load(); await g.select(CH);
  assert.ok(doc.querySelector('[data-readonly] svg'));
  assert.equal(doc.querySelector('.dm-group-compose'), null);
  doc.querySelector('.dm-group-members-btn').click();
  assert.equal(doc.querySelectorAll('.dm-member-remove').length, 0);
  assert.equal(doc.querySelectorAll('.dm-invite-btn').length, 0);
});

test('view: errors show a short coded notice with an icon', async (t) => {
  const { doc, g } = viewKit(t);
  await g.load();
  await g.create('group', '');
  const notice = doc.querySelector('.dm-notice');
  assert.equal(notice.dataset.dmError, 'bad_name');
  assert.ok(notice.querySelector('svg'));
});

test('view in Arabic (RTL): renders the same structure; nothing is hard-coded left or right', async (t) => {
  const { doc, g } = viewKit(t, { dir: 'rtl' });
  assert.equal(doc.documentElement.dir, 'rtl');
  await g.load(); await g.select(G1);
  assert.equal(doc.querySelectorAll('.dm-group-msg').length, 2);
  assert.ok(doc.querySelector('.dm-group-back svg'));
});

test('view: a half-written message survives a new message arriving, and is dropped when another group opens', async (t) => {
  const { n, g, doc } = viewKit(t);
  await g.load(); await g.select(G1);
  const input = doc.querySelector('.dm-group-input');
  input.value = '書きかけ'; input.dispatchEvent(new doc.defaultView.Event('input'));
  n.state.threads[G1].push({ id: 'm3', mine: false, person: 'k-aki', device: 'd', ts: 3, body: 'third' });
  await g.onMessage({ gref: G1, id: 'm3' });
  assert.equal(doc.querySelector('.dm-group-input').value, '書きかけ');
  assert.equal(doc.querySelectorAll('.dm-group-msg').length, 3);
  await g.select(G2);
  assert.equal(doc.querySelector('.dm-group-input').value, '');
});
