import test from 'node:test';
import assert from 'node:assert/strict';
import { profileTreeModel, PROFILE_MINE_ROWS } from './profile-tree.mjs';

const tabs = [
  { key: 'posts', label: '投稿', count: 0 },
  { key: 'replies', label: '返信', count: 3 },
  { key: 'media', label: 'メディア', count: 0 },
  { key: 'articles', label: '記事' },
  { key: 'code', label: 'コード' },
];

test('posts is always shown; kinds with a known count of 0 are hidden; unknown counts show no number', () => {
  const model = profileTreeModel({ tabs, active: 'replies' });
  assert.deepEqual(model.kinds.map((k) => [k.key, k.count, k.current]), [['posts', null, false], ['replies', 3, true], ['articles', null, false], ['code', null, false]]);
  assert.equal(model.mine, null, "another person's profile has no 自分 group");
});

test('own profile adds the non-clickable 自分 group with the seven Web rows in order', () => {
  const model = profileTreeModel({ tabs, own: true });
  assert.equal(model.mine.label, '自分');
  assert.deepEqual(model.mine.rows.map((r) => r.label), ['ブックマーク', 'リスト', 'チャンネルを管理', 'クリエイターセンター', '記事の下書き', '記事のシリーズ', '記事の統計']);
  assert.equal(model.mine.rows, PROFILE_MINE_ROWS);
});
