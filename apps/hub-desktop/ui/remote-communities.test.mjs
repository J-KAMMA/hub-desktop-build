import {test} from 'node:test';
import assert from 'node:assert/strict';
import {JSDOM} from 'jsdom';
import {readFileSync} from 'node:fs';
import {normalizeCommunityAddress, remoteCommunitiesPanel, remoteCommunityStateLabel} from './remote-communities.mjs';

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));
const settle = async () => { for (let i = 0; i < 6; i += 1) await tick(); };

function harness(handlers) {
  const dom = new JSDOM('');
  const calls = [];
  const panel = remoteCommunitiesPanel({
    document: dom.window.document,
    icon: (name) => `<svg data-icon="${name}"></svg>`,
    invoke: async (name, args) => {
      calls.push({ name, args: structuredClone(args) });
      return handlers(name, args);
    },
  });
  dom.window.document.body.append(panel.root);
  return { dom, calls, panel };
}

const community = (state) => ({ id: 'rc1', name: 'General', host: 'b.example', slug: 'general', summary: '', address: 'general@b.example', state });

test('addresses are name@host only; a leading ! or @ is allowed', () => {
  assert.equal(normalizeCommunityAddress(' !general@hub.example.org '), 'general@hub.example.org');
  assert.equal(normalizeCommunityAddress('@general@127.0.0.1:3030'), 'general@127.0.0.1:3030');
  assert.equal(normalizeCommunityAddress('general@localhost:3030'), null);
  for (const bad of ['', 'general', 'a@b', 'a@b@c.d', 'a/b@c.d', 'a@c.d/x', 'a@.c.d', null, 5]) assert.equal(normalizeCommunityAddress(bad), null, String(bad));
  assert.equal(remoteCommunityStateLabel('pending'), '承認待ち');
  assert.equal(remoteCommunityStateLabel('accepted'), '参加中');
});

test('joining sends only the closed verb, shows pending, and renders no posts before the hosting Hub accepts', async () => {
  let listed = [];
  const { dom, calls, panel } = harness((name, args) => {
    if (name === 'hub_client_action') { listed = [community('pending')]; return { remoteCommunityId: 'rc1', state: 'pending', name: 'General', host: 'b.example' }; }
    if (name === 'hub_client') return { communities: listed };
    if (name === 'hub_detail') return { community: community('pending'), items: [{ id: 'x', body: 'secret', authorName: 'H', authorHandle: 'h' }] };
    throw new Error(`unexpected ${name}`);
  });
  panel.input.value = 'nonsense';
  panel.joinButton.click();
  await settle();
  assert.equal(calls.length, 0);

  panel.input.value = '!general@b.example';
  panel.joinButton.click();
  await settle();
  assert.deepEqual(calls[0], { name: 'hub_client_action', args: { action: 'join_remote_community', options: { handle: 'general@b.example' } } });
  assert.deepEqual(calls[1], { name: 'hub_client', args: { name: 'remote_communities' } });
  assert.deepEqual(calls[2], { name: 'hub_detail', args: { name: 'remote_community', ids: ['rc1'] } });
  assert.match(panel.list.textContent, /General general@b\.example 承認待ち/);
  assert.match(panel.view.textContent, /承認待ち/);
  assert.doesNotMatch(panel.view.textContent, /secret/);
  assert.equal(panel.view.querySelector('textarea'), null, 'no compose box before Accept');
  assert.match(panel.status.textContent, /申し込みました/);
  dom.window.close();
});

test('an accepted community shows announced posts as plain text, posts via the closed verb, and can withdraw own posts', async () => {
  const items = [
    { id: 'i1', objectType: 'Note', title: 'Hello', body: '<img src=x onerror=alert(1)>', inReplyToItemId: null, authorName: 'Bob', authorHandle: 'bob', hostAuthored: true, publishedAt: '2026-12-08T00:00:00Z', own: false },
    { id: 'i2', objectType: 'Note', title: null, body: 'mine', inReplyToItemId: 'i1', authorName: 'Me', authorHandle: 'me', hostAuthored: false, publishedAt: '2026-12-08T00:01:00Z', own: true },
  ];
  const { dom, calls, panel } = harness((name) => {
    if (name === 'hub_client') return { communities: [community('accepted')] };
    if (name === 'hub_detail') return { community: community('accepted'), items };
    return { submitted: true };
  });
  await panel.refresh();
  panel.list.querySelector('button').click();
  await settle();
  assert.equal(panel.view.querySelector('img'), null, 'remote text is never parsed as HTML');
  assert.match(panel.view.textContent, /<img src=x onerror=alert\(1\)>/);
  assert.match(panel.view.textContent, /Bob @bob ・主催/);

  const textarea = panel.view.querySelector('textarea');
  textarea.value = '  こんにちは  ';
  panel.view.querySelector('input').value = '題';
  const send = [...panel.view.querySelectorAll('button')].find((b) => b.textContent.includes('送る'));
  send.click();
  await settle();
  const post = calls.find((c) => c.args?.action === 'remote_community_post');
  assert.deepEqual(post.args, { action: 'remote_community_post', target: 'rc1', text: 'こんにちは', options: { title: '題', replyToItemId: null } });
  assert.match(panel.status.textContent, /確認待ち/);

  const withdraw = [...panel.view.querySelectorAll('button')].find((b) => b.textContent.includes('取り下げ'));
  withdraw.click();
  await settle();
  assert.ok(calls.some((c) => c.args?.action === 'remote_community_post_delete' && c.args.target === 'rc1' && c.args.options.itemId === 'i2'));
  dom.window.close();
});

test('a reply carries the parent item id and drops the title', async () => {
  const { dom, calls, panel } = harness((name) => {
    if (name === 'hub_client') return { communities: [community('accepted')] };
    if (name === 'hub_detail') return { community: community('accepted'), items: [{ id: 'i1', body: 'a', authorName: 'Bob', authorHandle: 'bob', own: false }] };
    return {};
  });
  await panel.refresh();
  panel.list.querySelector('button').click();
  await settle();
  [...panel.view.querySelectorAll('button')].find((b) => b.textContent.includes('返信')).click();
  panel.view.querySelector('textarea').value = 'ok';
  [...panel.view.querySelectorAll('button')].find((b) => b.textContent.includes('送る')).click();
  await settle();
  const post = calls.find((c) => c.args?.action === 'remote_community_post');
  assert.deepEqual(post.args.options, { title: '', replyToItemId: 'i1' });
  dom.window.close();
});

test('a failed join shows the error and leaves the list alone (fails closed)', async () => {
  const { dom, panel } = harness((name) => {
    if (name === 'hub_client_action') throw new Error('そのコミュニティは見つからないか、他のハブからの参加を受け付けていません。');
    return { communities: [] };
  });
  panel.input.value = 'nobody@b.example';
  panel.joinButton.click();
  await settle();
  assert.match(panel.status.textContent, /見つかりません|見つからない/);
  assert.equal(panel.list.children.length, 0);
  assert.equal(panel.view.children.length, 0);
  assert.equal(panel.joinButton.disabled, false);
  dom.window.close();
});

test('leaving a pending community clears the view; the profile page mounts the panel next to the follow form', async () => {
  let listed = [community('pending')];
  const { dom, calls, panel } = harness((name, args) => {
    if (name === 'hub_client') return { communities: listed };
    if (name === 'hub_detail') return { community: community('pending'), items: [] };
    if (args.action === 'leave_remote_community') listed = [];
    return {};
  });
  await panel.refresh();
  panel.list.querySelector('button').click();
  await settle();
  [...panel.view.querySelectorAll('button')].find((b) => b.textContent.includes('取り消す')).click();
  await settle();
  assert.deepEqual(calls.find((c) => c.args?.action === 'leave_remote_community').args, { action: 'leave_remote_community', target: 'rc1' });
  assert.equal(panel.list.children.length, 0);
  assert.equal(panel.view.children.length, 0);
  dom.window.close();

  const source = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
  assert.match(source, /remoteCommunitiesPanel\(\{ document, invoke, icon, friendlyError \}\)/);
  assert.match(readFileSync(new URL('./index.html', import.meta.url), 'utf8'), /remote-communities\.css/);
});

test('the stylesheet uses semantic tokens only', () => {
  const css = readFileSync(new URL('./remote-communities.css', import.meta.url), 'utf8');
  assert.doesNotMatch(css, /#[0-9a-fA-F]{3,8}\b|\brgba?\(|\bhsla?\(|\b(?:white|black)\b/);
});
