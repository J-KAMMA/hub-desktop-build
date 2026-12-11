// 根鍵の更新（docs/hub-decentralization/KEY_ROTATION.md）の操作。settings-view.mjs の身元パネルから呼ぶ。
// 新しい鍵は Rust が端末の中で作り、保管庫（身元鍵と同じ暗号化）に置く。ここに届くのは署名済みの更新文と新しい公開鍵（did:key）だけ。
// 1. 更新文を作る（今の鍵のまま）  2. ハブが新しい鍵を公開したことは Rust が公開された actor 文書で確かめ、確かめられたときだけ
// 新しい鍵に切り替える（次の起動から）。画面の操作や値は切り替えの根拠にしない。

const HTTPS = /^https:\/\/[^\s/@]+(\/[^\s#]*)?$/;

export function createRootKeyRotationControls({ document, invoke, confirmInline, confirmHost, show, notice }) {
  const make = (tag, text, cls) => { const el = document.createElement(tag); if (text) el.textContent = text; if (cls) el.className = cls; return el; };
  const wrap = make('div', undefined, 'root-key-rotation');
  const label = make('label', undefined, 'settings-field');
  label.append(make('span', 'このアカウントのURL'));
  const input = make('input'); input.type = 'url'; input.placeholder = 'https://ハブ/users/名前'; input.maxLength = 2048; input.autocomplete = 'off';
  label.append(input);
  const sign = make('button', '鍵を替える文を作る', 'btn btn-secondary'); sign.type = 'button';
  const check = make('button', 'ハブの公開を確かめる', 'btn btn-secondary'); check.type = 'button'; check.hidden = true;
  const actions = make('div', undefined, 'actions');
  actions.append(sign, check);
  wrap.append(make('h4', '鍵を替える', 'settings-sub'), label, actions);

  // 公開された鍵が新しい鍵と一致していれば Rust が切り替える。まだなら何も変えない。
  async function reconcile(quiet) {
    try {
      const result = await invoke('portable_identity_activate_rotation');
      check.hidden = true;
      if (result?.activated) notice('ハブに公開された新しい鍵を確かめました。次の起動から使われます。');
      else if (!quiet) notice('新しい鍵は、すでに使われています。');
    } catch (error) {
      if (!quiet) notice(String(error?.message ?? error).includes('rotation_not_published') ? 'ハブにはまだ新しい鍵が公開されていません。' : '確かめられませんでした。');
    }
  }
  async function restore() {
    try {
      const state = await invoke('portable_identity_rotation_state');
      if (!state?.pending) { check.hidden = true; return; }
      if (state.actorUrl) input.value = state.actorUrl;
      if (state.statement) show(state.statement);
      check.hidden = false;
      await reconcile(true);
    } catch { /* 状態が読めなければ何も出さない */ }
  }

  sign.addEventListener('click', () => {
    notice('');
    if (!HTTPS.test(input.value.trim())) { notice('https:// で始まるURLを入力してください。'); return; }
    confirmInline(document, confirmHost, {
      message: 'この端末で新しい鍵を作り、今の鍵が「次はこの鍵」と署名した文書を作ります。アドレスは変わりません。文書は画面に表示するだけで、どこにも送りません。ハブに渡すと、ハブが新しい鍵を公開します。今の鍵を失ったときは、この操作ではなく引っ越しを使います。',
      yes: '作る',
      onYes: async () => {
        try {
          const result = await invoke('portable_identity_sign_rotation', { actorUrl: input.value.trim() });
          show(result?.statement);
          check.hidden = !result?.newKey;
          notice(result?.reused ? '前に作った文書を表示しました。' : '署名しました。');
        } catch (error) {
          const text = String(error?.message ?? error);
          notice(text.includes('restart_required') ? '新しい鍵への切り替えが済んでいます。アプリを起動し直してください。'
            : text.includes('invalid') ? 'URLの形が正しくありません。' : '署名できませんでした。');
        }
      },
    });
  });
  check.addEventListener('click', () => { void reconcile(false); });
  return { element: wrap, setEnabled(on) { sign.disabled = !on; if (on) void restore(); } };
}
