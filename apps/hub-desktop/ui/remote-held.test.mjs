import {test} from 'node:test';
import assert from 'node:assert/strict';
import {JSDOM} from 'jsdom';
import {readFileSync} from 'node:fs';
import {remoteHeldList} from './remote-held.mjs';

const settle = async () => { for (let i = 0; i < 6; i += 1) await new Promise((resolve) => setTimeout(resolve, 0)); };
const HELD = [
  { objectUrl: 'https://b.example/o/1', authorHandle: 'amy', authorName: 'Amy', body: '<img src=x onerror=alert(1)> hello', reason: 'links' },
  { objectUrl: 'https://c.example/o/2', authorHandle: 'bob', authorName: 'Bob', body: 'second', reason: 'links' },
];

function harness(handler) {
  const dom = new JSDOM('');
  const calls = [];
  const list = remoteHeldList({
    document: dom.window.document, communityId: 'c1',
    invoke: async (name, args) => { calls.push({ name, args: structuredClone(args) }); return handler(name, args); },
  });
  dom.window.document.body.append(list.root);
  return { dom, calls, list };
}

test('stays hidden when the Hub refuses (not a moderator) or nothing is held: fails closed', async () => {
  const refused = harness(() => { throw new Error('403'); });
  await refused.list.refresh();
  assert.equal(refused.list.root.hidden, true);
  refused.dom.window.close();
  const empty = harness(() => ({ held: [] }));
  await empty.list.refresh();
  assert.equal(empty.list.root.hidden, true);
  empty.dom.window.close();
});

test('shows handle, origin host and the text as plain text, never as markup', async () => {
  const { dom, calls, list } = harness(() => ({ held: HELD }));
  await list.refresh();
  assert.deepEqual(calls[0], { name: 'hub_detail', args: { name: 'community_remote_held', ids: ['c1'] } });
  assert.equal(list.list.children.length, 2);
  assert.match(list.list.children[0].textContent, /@amy ・ b\.example/);
  assert.equal(list.list.querySelector('img'), null);
  assert.match(list.list.children[0].textContent, /<img src=x onerror=alert\(1\)> hello/);
  assert.deepEqual([...list.list.children[0].querySelectorAll('button')].map((b) => b.textContent), ['公開', '破棄']);
  dom.window.close();
});

test('release and discard send only objectUrl and decision through the closed verb, and remove the item', async () => {
  const { dom, calls, list } = harness((name) => (name === 'hub_detail' ? { held: HELD } : {}));
  await list.refresh();
  list.list.children[0].querySelectorAll('button')[0].click();
  await settle();
  assert.deepEqual(calls.find((c) => c.args.action), { name: 'hub_client_action', args: { action: 'community_remote_held_decide', target: 'c1', options: { objectUrl: 'https://b.example/o/1', decision: 'release' } } });
  assert.equal(list.list.children.length, 1);
  list.list.children[0].querySelectorAll('button')[1].click();
  await settle();
  assert.equal(calls.filter((c) => c.args.action).at(-1).args.options.decision, 'discard');
  assert.equal(list.list.children.length, 0);
  assert.equal(list.root.hidden, true);
  dom.window.close();
});

test('a rejected decision keeps the item and shows the error', async () => {
  const { dom, list } = harness((name) => { if (name === 'hub_client_action') throw new Error('他のハブからの参加がオフです。'); return { held: HELD }; });
  await list.refresh();
  list.list.children[0].querySelectorAll('button')[0].click();
  await settle();
  assert.equal(list.list.children.length, 2);
  assert.match(list.status.textContent, /参加がオフ/);
  assert.equal(list.root.hidden, false);
  dom.window.close();
});

test('the community menu shows it next to the owner toggle, for managers only', () => {
  const source = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
  assert.match(source, /if\(data\.canManage\)menuAction\("他のハブ"[\s\S]{0,900}remoteHeldList\(/);
  assert.doesNotMatch(readFileSync(new URL('./remote-held.mjs', import.meta.url), 'utf8'), /innerHTML/);
});
