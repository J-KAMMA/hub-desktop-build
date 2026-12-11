// 並べ方の選択（Hub Web と同じ6つ）。保存はサーバー側（プロフィール）で、窓は hub_client_action の update_settings を通す。
// 値は固定の名前と0〜10の整数だけ。外れた値は「おすすめ」に倒す。
export const RANK_PRESETS = Object.freeze([
  ['recommended', 'おすすめ'],
  ['popular', '人気'],
  ['newest', '新着'],
  ['discovery', '発見'],
  ['nearby', '近い人'],
  ['custom', '自分で調整'],
]);
export const RANK_WEIGHTS = Object.freeze([
  ['recency', '新しさ'],
  ['reaction', '反応'],
  ['follow', 'フォロー'],
  ['discovery', '発見'],
]);
export const DEFAULT_RANK_CHOICE = Object.freeze({ preset: 'recommended', weights: Object.freeze({ recency: 5, reaction: 5, follow: 3, discovery: 2 }) });

const isWeight = (value) => Number.isInteger(value) && value >= 0 && value <= 10;

export function normalizeRankChoice(value) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) return DEFAULT_RANK_CHOICE;
  if (!RANK_PRESETS.some(([key]) => key === value.preset)) return DEFAULT_RANK_CHOICE;
  if (value.preset !== 'custom') return { preset: value.preset, weights: { ...DEFAULT_RANK_CHOICE.weights } };
  const weights = value.weights;
  if (weights === null || typeof weights !== 'object' || !RANK_WEIGHTS.every(([key]) => isWeight(weights[key]))) return DEFAULT_RANK_CHOICE;
  return { preset: 'custom', weights: Object.fromEntries(RANK_WEIGHTS.map(([key]) => [key, weights[key]])) };
}

// update_settings に渡す形。名前だけ、自分で調整のときだけ重みも付ける（Rust側がもう一度組み直す）。
export function rankChoiceOptions(choice) {
  const safe = normalizeRankChoice(choice);
  return safe.preset === 'custom' ? { preset: 'custom', weights: { ...safe.weights } } : { preset: safe.preset };
}

// 「おすすめ」のときと、重みが全部0のときは従来どおりの並び。
export function rankChoiceIsDefault(choice) {
  const safe = normalizeRankChoice(choice);
  return safe.preset === 'recommended' || (safe.preset === 'custom' && RANK_WEIGHTS.every(([key]) => safe.weights[key] === 0));
}

/** セレクトと、自分で調整のときだけ4本のスライダー。ラベルだけで説明文は付けない。 */
export function mountRankChoice(root, { choice, onChange, document = root.ownerDocument }) {
  let current = normalizeRankChoice(choice);
  const select = document.createElement('select');
  select.className = 'rank-choice-select';
  select.setAttribute('aria-label', '並べ方');
  for (const [key, label] of RANK_PRESETS) {
    const option = document.createElement('option');
    option.value = key;
    option.textContent = label;
    select.append(option);
  }
  const sliders = document.createElement('div');
  sliders.className = 'rank-choice-weights';
  const outputs = new Map();
  const inputs = new Map();
  const paint = () => {
    select.value = current.preset;
    sliders.hidden = current.preset !== 'custom';
    for (const [key] of RANK_WEIGHTS) {
      inputs.get(key).value = String(current.weights[key]);
      outputs.get(key).textContent = String(current.weights[key]);
    }
  };
  for (const [key, label] of RANK_WEIGHTS) {
    const row = document.createElement('label');
    row.className = 'rank-choice-weight';
    const name = document.createElement('span');
    name.textContent = label;
    const input = document.createElement('input');
    input.type = 'range';
    input.min = '0';
    input.max = '10';
    input.step = '1';
    const out = document.createElement('output');
    input.addEventListener('input', () => {
      const weights = Object.fromEntries(RANK_WEIGHTS.map(([k]) => [k, Number(inputs.get(k).value)]));
      current = normalizeRankChoice({ preset: 'custom', weights });
      paint();
      onChange?.(current);
    });
    inputs.set(key, input);
    outputs.set(key, out);
    row.append(name, input, out);
    sliders.append(row);
  }
  select.addEventListener('change', () => {
    const preset = select.value;
    current = normalizeRankChoice(preset === 'custom' ? { preset, weights: current.weights } : { preset });
    paint();
    onChange?.(current);
  });
  paint();
  root.replaceChildren(select, sliders);
  return {
    get value() { return current; },
    set(next) { current = normalizeRankChoice(next); paint(); },
  };
}
