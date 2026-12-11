import { test } from 'node:test';
import assert from 'node:assert/strict';
import { JSDOM } from 'jsdom';
import { articleTreeModel, renderArticleTree, routeKey, sameRoute, arrangeArticles } from './article-tree.mjs';

const tags = ['Hub', 'デザイン'];

function mount(t, options = {}, route = { page: 'home' }) {
  const dom = new JSDOM('<aside id="col"></aside>', { url: 'http://localhost' });
  t.after(() => dom.window.close());
  const { document } = dom.window;
  const host = document.getElementById('col');
  const gone = [];
  const tree = renderArticleTree({ document, host, model: articleTreeModel(options), route, onGo: target => gone.push(routeKey(target)) });
  return { document, host, tree, gone };
}
const labels = host => [...host.querySelectorAll('.sidebar-context-item')].map(node => node.textContent);

test('signed in: ホーム (新着), フォロー中, then the 自分 group (保存した記事, 下書き, シリーズ, マガジン, 統計) like music', t => {
  const f = mount(t, { signedIn: true });
  assert.deepEqual([...f.host.querySelectorAll('.sidebar-tree-root')].map(node => node.textContent), ['ホーム', 'フォロー中']);
  assert.deepEqual(labels(f.host), ['ホーム', '新着', 'フォロー中', '保存した記事', '下書き', 'シリーズ', 'マガジン', '統計']);
  assert.ok([...f.host.querySelectorAll('.sidebar-tree-root')].every(node => node.querySelector('svg.sidebar-icon')));
  const kids = f.host.querySelector('.sidebar-tree-children');
  assert.deepEqual([...kids.querySelectorAll(':scope > .sidebar-context-item')].map(node => node.textContent), ['新着']);
  assert.deepEqual([...f.host.querySelectorAll('.sidebar-tree-group-label')].map(node => node.textContent), ['自分']);
  const own = f.host.querySelector('.sidebar-tree-group-label').parentElement.querySelector('.sidebar-tree-children');
  assert.deepEqual([...own.querySelectorAll(':scope > .sidebar-context-item')].map(node => node.textContent), ['保存した記事', '下書き', 'シリーズ', 'マガジン', '統計']);
  assert.ok([...own.querySelectorAll(':scope > .sidebar-context-item')].every(node => node.querySelector('svg.sidebar-icon')));
});

test('signed out: only ホーム with 新着', t => {
  const f = mount(t);
  assert.deepEqual(labels(f.host), ['ホーム', '新着']);
});

test('no フォロー中のタグ row and no マガジン section header remain; マガジン is a plain row without children', t => {
  for (const signedIn of [true, false]) {
    const f = mount(t, { signedIn, tags });
    assert.ok(!labels(f.host).some(text => text.includes('フォロー中のタグ') || text.startsWith('#')));
    assert.equal(f.host.querySelectorAll('.article-tree-nested, [data-route="tags"], [data-route^="tag:"]').length, 0);
  }
  const f = mount(t, { signedIn: true });
  const magazine = f.host.querySelector('[data-route="magazines"]');
  assert.equal(magazine.textContent, 'マガジン');
  assert.ok(!magazine.classList.contains('sidebar-tree-root'));
  assert.equal(magazine.querySelector('.sidebar-tree-children'), null);
  assert.equal(f.host.querySelectorAll('.sidebar-tree').length, 3);
});

test('it uses the feed tree classes and curved-line edge marks on the ホーム branch', t => {
  const f = mount(t, { signedIn: true });
  const kids = f.host.querySelector('.sidebar-tree-children');
  const direct = [...kids.querySelectorAll(':scope > .sidebar-context-item')];
  assert.ok(direct[0].classList.contains('is-tree-first'));
  assert.ok(direct.at(-1).classList.contains('is-tree-last'));
  // 枝は ホーム（新着）と「自分」の2本。どちらも最初と最後に1つずつ印が付く。
  assert.equal(f.host.querySelectorAll('.is-tree-first').length, 2);
  assert.equal(f.host.querySelectorAll('.is-tree-last').length, 2);
});

test('pressing a row only reports the route; the column is not rebuilt and only the selection moves', t => {
  const f = mount(t, { signedIn: true });
  const before = [...f.host.querySelectorAll('.sidebar-context-item')];
  f.host.querySelector('[data-route="stats"]').click();
  f.host.querySelector('[data-route="drafts"]').click();
  assert.deepEqual(f.gone, ['stats', 'drafts']);
  assert.deepEqual([...f.host.querySelectorAll('.sidebar-context-item')], before, 'same nodes: the column did not change');
  f.tree.select({ page: 'stats' });
  assert.deepEqual([...f.host.querySelectorAll('.on')].map(node => node.textContent), ['統計']);
  f.tree.select({ page: 'drafts' });
  assert.deepEqual([...f.host.querySelectorAll('.on')].map(node => node.textContent), ['下書き']);
  assert.equal(f.host.querySelectorAll('[aria-current]').length, 1);
});

test('selection follows the route on first paint; only one row lights up', t => {
  assert.deepEqual([...mount(t, { signedIn: true }).host.querySelectorAll('.on')].map(node => node.textContent), ['ホーム']);
  const saved = mount(t, { signedIn: true }, { page: 'saved' });
  assert.deepEqual([...saved.host.querySelectorAll('.on')].map(node => node.textContent), ['保存した記事']);
  assert.deepEqual([...mount(t, { signedIn: true }, { page: 'nowhere' }).host.querySelectorAll('.on')], []);
});

test('シリーズ, マガジン and 統計 say they open the web; no other row does', t => {
  const f = mount(t, { signedIn: true });
  const web = [...f.host.querySelectorAll('[data-web="true"]')];
  assert.deepEqual(web.map(node => node.textContent), ['シリーズ', 'マガジン', '統計']);
  assert.match(web[0].title, /ブラウザで開きます/);
});

test('sameRoute compares the id too', () => {
  assert.ok(sameRoute({ page: 'tag', id: 'a' }, { page: 'tag', id: 'a' }));
  assert.ok(!sameRoute({ page: 'tag', id: 'a' }, { page: 'tag', id: 'b' }));
  assert.ok(!sameRoute(null, { page: 'home' }));
});

test('新着 hangs under ホーム; フォロー中 appears only when signed in; there is no おすすめ row or tab', t => {
  const out = mount(t);
  assert.deepEqual(labels(out.host), ['ホーム', '新着']);
  const signed = mount(t, { signedIn: true });
  assert.deepEqual(labels(signed.host).slice(0, 3), ['ホーム', '新着', 'フォロー中']);
  assert.ok(!labels(signed.host).includes('おすすめ'));
  assert.equal(signed.host.querySelectorAll('[role="tab"], [role="tablist"], select').length, 0);
});

test('choosing 新着 or フォロー中 marks that row current; ホーム is current only for the default view', t => {
  const f = mount(t, { signedIn: true });
  assert.deepEqual([...f.host.querySelectorAll('[aria-current]')].map(node => node.textContent), ['ホーム']);
  f.host.querySelector('[data-route="following"]').click();
  assert.deepEqual(f.gone, ['following']);
  f.tree.select({ page: 'following' });
  assert.deepEqual([...f.host.querySelectorAll('[aria-current]')].map(node => node.textContent), ['フォロー中']);
  f.tree.select({ page: 'new' });
  assert.deepEqual([...f.host.querySelectorAll('[aria-current]')].map(node => node.textContent), ['新着']);
});

test('arrangeArticles: new is newest first; following keeps only followed authors; null keeps the fetched order', () => {
  const items = [
    { id: 'a', authorHandle: 'x', createdAt: '2026-11-01T00:00:00Z' },
    { id: 'b', authorHandle: 'y', createdAt: '2026-11-03T00:00:00Z' },
    { id: 'c', authorHandle: '@X', publishedAt: '2026-11-02T00:00:00Z' },
    { id: 'd', createdAt: '2026-11-04T00:00:00Z' },
  ];
  assert.deepEqual(arrangeArticles(items, { sort: null }).map(item => item.id), ['a', 'b', 'c', 'd']);
  assert.deepEqual(arrangeArticles(items, { sort: 'new' }).map(item => item.id), ['d', 'b', 'c', 'a']);
  assert.deepEqual(arrangeArticles(items, { sort: 'following', followedHandles: ['x'] }).map(item => item.id), ['c', 'a']);
  assert.deepEqual(arrangeArticles(items, { sort: 'following', followedHandles: [] }), []);
  const tagged = [...items.slice(0, 2), { id: 'e', authorHandle: 'z', tags: ['Hub', 'x'], createdAt: '2026-11-05T00:00:00Z' }, { id: 'f', authorHandle: 'z', tags: ['other'], createdAt: '2026-11-06T00:00:00Z' }];
  assert.deepEqual(arrangeArticles(tagged, { sort: 'following', followedHandles: ['x'], followedTags: ['hub'] }).map(item => item.id), ['e', 'a'], 'followed tags join followed people');
  assert.deepEqual(arrangeArticles(tagged, { sort: 'following', followedHandles: [], followedTags: ['Hub'] }).map(item => item.id), ['e']);
});
