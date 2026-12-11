import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import { DEFAULT_RANK_CHOICE, mountRankChoice, normalizeRankChoice, rankChoiceIsDefault, rankChoiceOptions, RANK_PRESETS } from './rank-choice.mjs';

const read = (name) => readFileSync(new URL(name, import.meta.url), 'utf8');

// 最小の DOM。mountRankChoice が使う分だけ。
function fakeDocument() {
  const make = (tag) => {
    const node = { tag, children: [], listeners: {}, attributes: {}, hidden: false, value: '', textContent: '', className: '' };
    node.append = (...items) => node.children.push(...items);
    node.replaceChildren = (...items) => { node.children = items; };
    node.setAttribute = (name, value) => { node.attributes[name] = value; };
    node.addEventListener = (type, fn) => { node.listeners[type] = fn; };
    return node;
  };
  return { createElement: make };
}
const find = (node, tag) => node.children.flatMap((child) => (child.tag === tag ? [child] : []).concat(find(child, tag)));

test('名前は固定の6つ、外れた値は おすすめ に倒す', () => {
  assert.deepEqual(RANK_PRESETS.map(([key]) => key), ['recommended', 'popular', 'newest', 'discovery', 'nearby', 'custom']);
  for (const bad of [undefined, null, 'popular', 7, [], { preset: 'random' }, { preset: 'custom' }, { preset: 'custom', weights: { recency: 11, reaction: 1, follow: 1, discovery: 1 } }, { preset: 'custom', weights: { recency: 1.5, reaction: 1, follow: 1, discovery: 1 } }]) {
    assert.equal(normalizeRankChoice(bad), DEFAULT_RANK_CHOICE, JSON.stringify(bad));
  }
  assert.equal(normalizeRankChoice({ preset: 'nearby', weights: { evil: 1 } }).preset, 'nearby');
});

test('送る形は名前だけ、自分で調整のときだけ4つの整数', () => {
  assert.deepEqual(rankChoiceOptions({ preset: 'popular', weights: { recency: 1 }, extra: 1 }), { preset: 'popular' });
  assert.deepEqual(
    rankChoiceOptions({ preset: 'custom', weights: { recency: 0, reaction: 10, follow: 3, discovery: 7, extra: 1 } }),
    { preset: 'custom', weights: { recency: 0, reaction: 10, follow: 3, discovery: 7 } },
  );
  assert.deepEqual(rankChoiceOptions('nonsense'), { preset: 'recommended' });
});

test('おすすめと全部0の調整は従来の並び', () => {
  assert.equal(rankChoiceIsDefault(null), true);
  assert.equal(rankChoiceIsDefault({ preset: 'custom', weights: { recency: 0, reaction: 0, follow: 0, discovery: 0 } }), true);
  assert.equal(rankChoiceIsDefault({ preset: 'discovery' }), false);
});

test('セレクトの変更とスライダーの変更が onChange に届く', () => {
  const document = fakeDocument();
  const root = document.createElement('div');
  const seen = [];
  const mount = mountRankChoice(root, { choice: null, onChange: (choice) => seen.push(choice), document });
  const [select] = find(root, 'select');
  const sliders = find(root, 'input');
  assert.equal(sliders.length, 4);
  assert.equal(root.children[1].hidden, true);
  select.value = 'custom';
  select.listeners.change();
  assert.equal(root.children[1].hidden, false);
  sliders[1].value = '10';
  sliders[1].listeners.input();
  assert.equal(seen.at(-1).preset, 'custom');
  assert.equal(seen.at(-1).weights.reaction, 10);
  select.value = 'popular';
  select.listeners.change();
  assert.deepEqual(rankChoiceOptions(seen.at(-1)), { preset: 'popular' });
  assert.equal(root.children[1].hidden, true);
  mount.set({ preset: 'nope' });
  assert.equal(mount.value, DEFAULT_RANK_CHOICE);
});

test('画面は設定とフィードにだけつなぎ、説明文を足さない', () => {
  const app = read('app.js');
  const html = read('index.html');
  assert.match(app, /from '\.\/rank-choice\.mjs'/);
  assert.match(app, /action: "update_settings", options: \{ rankingChoice: rankChoiceOptions/);
  assert.match(html, /id="feed-rank-choice"/);
  assert.match(html, /id="settings-rank-choice"/);
  assert.ok(html.indexOf('./rank-choice.css') > 0 && html.indexOf('./rank-choice.css') < html.indexOf('./icon-buttons.css'));
});

test('CSS は意味トークンだけで、新しい指定は :not(#_):not(#_) を付ける', () => {
  const css = read('rank-choice.css');
  assert.doesNotMatch(css.replace(/#view-feed|#_/g, ''), /#[0-9a-fA-F]{3,8}\b/);
  assert.doesNotMatch(css, /\b(rgb|hsl)a?\(|\bwhite\b|\bblack\b/);
  const selectors = css.split('{').slice(0, -1).map((part) => part.split('}').pop().trim()).filter((s) => s && !s.startsWith('/*'));
  for (const selector of selectors) assert.match(selector, /:not\(#_\):not\(#_\)/, selector);
});
