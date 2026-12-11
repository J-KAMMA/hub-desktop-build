import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';
import { musicTreeModel, renderMusicTree, routeKey, sameRoute, sortMusicTracks } from './music-tree.mjs';

const playlists = [{ id: 'pl1', title: '作業用' }, { id: 'pl2', title: '夜に聴く' }];

function mount(t, options = {}, route = { page: 'home' }) {
  const dom = new JSDOM('<aside id="col"></aside>', { url: 'http://localhost' });
  t.after(() => dom.window.close());
  const { document } = dom.window;
  const host = document.getElementById('col');
  const gone = [];
  const tree = renderMusicTree({ document, host, model: musicTreeModel(options), route, onGo: target => gone.push(routeKey(target)) });
  return { document, host, tree, gone };
}
const labels = host => [...host.querySelectorAll('.sidebar-context-item')].map(node => node.textContent);

test('signed in: ホーム (新着, 人気), フォロー中, the non-clickable 自分 label, then お気に入り, プレイリスト (+ each playlist), アーティスト, 履歴, スタジオ; no ライブラリ', t => {
  const f = mount(t, { playlists, signedIn: true });
  assert.deepEqual([...f.host.querySelectorAll('.sidebar-tree-root')].map(node => node.textContent), ['ホーム', 'フォロー中', 'アーティスト']);
  assert.deepEqual(labels(f.host), ['ホーム', '新着', '人気', 'フォロー中', 'アーティスト', 'お気に入り', 'プレイリスト', '作業用', '夜に聴く', '履歴', 'スタジオ']);
  const heads = [...f.host.querySelectorAll('.sidebar-tree-group-label')];
  assert.deepEqual(heads.map(node => node.textContent), ['自分']);
  assert.equal(heads[0].classList.contains('sidebar-context-item'), false);
  assert.equal(heads[0].onclick, null);
  heads[0].click();
  assert.deepEqual(f.gone, []);
  assert.equal(f.host.textContent.includes('ライブラリ'), false);
  assert.deepEqual([...f.host.querySelectorAll('[data-route]')].map(node => node.dataset.route), ['home', 'new', 'popular', 'following', 'artists', 'favorites', 'playlists', 'playlist:pl1', 'playlist:pl2', 'history', 'studio']);
  const nested = f.host.querySelector('.music-tree-nested');
  assert.deepEqual([...nested.querySelectorAll('.sidebar-context-item')].map(node => node.textContent), ['作業用', '夜に聴く']);
  assert.ok(f.host.querySelector('[data-route="playlists"]').nextElementSibling === nested, 'the playlists hang right under their heading');
});

test('signed out: ホーム (新着, 人気) and アーティスト; no フォロー中, no 自分, no ライブラリ', t => {
  const f = mount(t, { playlists });
  assert.deepEqual(labels(f.host), ['ホーム', '新着', '人気', 'アーティスト']);
  assert.equal(f.host.querySelectorAll('.sidebar-tree-group-label').length, 0);
  assert.equal(f.host.textContent.includes('ライブラリ'), false);
});

test('アップロード is a third root only when the user can upload', t => {
  assert.deepEqual([...mount(t, { canUpload: true, signedIn: true }).host.querySelectorAll('.sidebar-tree-root')].map(node => node.textContent), ['ホーム', 'フォロー中', 'アーティスト', 'アップロード']);
});

test('it uses the feed tree classes and curved-line edge marks: first and last child of every branch', t => {
  const f = mount(t, { playlists, signedIn: true });
  assert.ok(f.host.querySelector('.sidebar-tree > .sidebar-tree-children'));
  const kids = f.host.querySelector('.sidebar-tree-children');
  const direct = [...kids.querySelectorAll(':scope > .sidebar-context-item')];
  assert.ok(direct[0].classList.contains('is-tree-first'));
  assert.ok(direct.at(-1).classList.contains('is-tree-last'));
  const nested = f.host.querySelector('.music-tree-nested');
  const leaves = [...nested.querySelectorAll(':scope > .sidebar-context-item')];
  assert.ok(leaves[0].classList.contains('is-tree-first') && leaves.at(-1).classList.contains('is-tree-last'));
  assert.equal(f.host.querySelectorAll('.is-tree-first').length, 3); // ホーム, 自分, プレイリストの子
});

test('pressing a row only reports the route; the column is not rebuilt and only the selection moves', t => {
  const f = mount(t, { playlists, signedIn: true });
  const before = [...f.host.querySelectorAll('.sidebar-context-item')];
  f.host.querySelector('[data-route="playlist:pl2"]').click();
  assert.deepEqual(f.gone, ['playlist:pl2']);
  assert.deepEqual([...f.host.querySelectorAll('.sidebar-context-item')], before, 'same nodes: the column did not change');
  f.tree.select({ page: 'playlist', id: 'pl2' });
  assert.deepEqual([...f.host.querySelectorAll('.on')].map(node => node.textContent), ['夜に聴く']);
  assert.equal(f.host.querySelector('.on').getAttribute('aria-current'), 'page');
  f.tree.select({ page: 'artists' });
  assert.deepEqual([...f.host.querySelectorAll('.on')].map(node => node.textContent), ['アーティスト']);
  assert.equal(f.host.querySelectorAll('[aria-current]').length, 1);
});

test('selection follows the route on first paint; one row only', t => {
  assert.deepEqual([...mount(t, { playlists }, { page: 'home' }).host.querySelectorAll('.on')].map(node => node.textContent), ['ホーム']);
  assert.deepEqual([...mount(t, { playlists, signedIn: true }, { page: 'favorites' }).host.querySelectorAll('.on')].map(node => node.textContent), ['お気に入り']);
  assert.deepEqual([...mount(t, { playlists }, null).host.querySelectorAll('.on')], []);
  assert.ok(sameRoute({ page: 'playlist', id: 'a' }, { page: 'playlist', id: 'a' }));
  assert.ok(!sameRoute({ page: 'playlist', id: 'a' }, { page: 'playlist', id: 'b' }));
});

test('every row is a keyboard-reachable button with an accessible label, and the tree draws no colour of its own', t => {
  const f = mount(t, { playlists, signedIn: true });
  for (const node of f.host.querySelectorAll('.sidebar-context-item')) { assert.equal(node.tagName, 'BUTTON'); assert.equal(node.type, 'button'); assert.ok(node.title); }
  assert.deepEqual([...f.host.querySelectorAll('[role="group"]')].map(node => node.getAttribute('aria-label')).slice(0, 3), ['ホーム', '自分', 'プレイリスト']);
  const source = readFileSync(new URL('./music-tree.mjs', import.meta.url), 'utf8');
  assert.doesNotMatch(source, /#[0-9a-f]{3,8}\b|rgb\(|hsl\(/i);
});

test('app.js keeps the music tree for every music detail, so opening an item never swaps the column', () => {
  const app = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
  const set = /const MUSIC_TREE_DETAILS = new Set\(\[([^\]]+)\]\)/.exec(app);
  assert.ok(set);
  for (const name of ['music_library', 'music_playlists', 'music_playlist', 'music_artists', 'music_artist', 'music_album']) assert.ok(set[1].includes(`"${name}"`), name);
  assert.ok(!set[1].includes('music_work'), 'there is no work page');
  for (const name of ['music_playlist', 'music_artists']) {
    assert.match(app, new RegExp(`${name}:"discovery"`));
    assert.match(app, new RegExp(`${name}:'music'`));
  }
});

test('新着 and 人気 hang under ホーム as indented rows; no sort tabs or おすすめ row exist', t => {
  const f = mount(t, { playlists });
  const home = f.host.querySelector('.sidebar-tree');
  assert.deepEqual([...home.querySelectorAll(':scope > .sidebar-tree-children > .sidebar-context-item')].map(node => node.textContent), ['新着', '人気']);
  assert.equal(home.querySelector('.sidebar-tree-root').textContent, 'ホーム');
  assert.ok(!labels(f.host).includes('おすすめ'));
  assert.equal(f.host.querySelectorAll('[role="tab"], [role="tablist"], select').length, 0);
});

test('ホーム is current only for the default view; choosing 新着 or 人気 marks that row current instead', t => {
  const f = mount(t, { playlists });
  assert.deepEqual([...f.host.querySelectorAll('[aria-current]')].map(node => node.textContent), ['ホーム']);
  f.host.querySelector('[data-route="new"]').click();
  assert.deepEqual(f.gone, ['new']);
  f.tree.select({ page: 'new' });
  assert.deepEqual([...f.host.querySelectorAll('[aria-current]')].map(node => node.textContent), ['新着']);
  f.tree.select({ page: 'popular' });
  assert.deepEqual([...f.host.querySelectorAll('[aria-current]')].map(node => node.textContent), ['人気']);
  assert.ok(!f.host.querySelector('[data-route="home"]').classList.contains('on'));
});

test('sortMusicTracks keeps the newest-first order for new, and ranks by count only when tracks carry one', () => {
  const tracks = [{ id: 'a' }, { id: 'b', playCount: 5 }, { id: 'c', playCount: 9 }, { id: 'd' }];
  assert.deepEqual(sortMusicTracks(tracks, 'new').map(track => track.id), ['a', 'b', 'c', 'd']);
  assert.deepEqual(sortMusicTracks(tracks, 'popular').map(track => track.id), ['c', 'b', 'a', 'd']);
  assert.deepEqual(sortMusicTracks(tracks.filter(track => !track.playCount), 'popular').map(track => track.id), ['a', 'd'], 'no counts: order unchanged, nothing invented');
  assert.deepEqual(sortMusicTracks(null, 'popular'), []);
});
