import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {createSettingsNav, createIdentityPanel, identityMessage, createCachePanel, createBrowserPanel, createAboutPanel, validActorUrl, formatBytes, confirmInline} from './settings-view.mjs';
const {JSDOM}=createRequire(new URL('../../../package.json',import.meta.url))('jsdom');
const settle=async()=>{for(let i=0;i<5;i++)await new Promise(r=>setTimeout(r,0));};
const page=()=>new JSDOM(readFileSync(new URL('./index.html',import.meta.url),'utf8').replace(/<script[^>]*src=[^>]*><\/script>/g,''));
const buttonByText=(root,text)=>[...root.querySelectorAll('button')].find(b=>b.textContent===text);

test('every nav item has a panel and selecting switches panel, aria-current and callback',()=>{
  const dom=page(),document=dom.window.document,seen=[];
  const nav=createSettingsNav({document,onSelect:s=>seen.push(s)});
  const items=[...document.querySelectorAll('#view-settings .inner-nav-item')].map(i=>i.dataset.settingsSec);
  assert.deepEqual(items,['notifications','appearance','privacy','account','ai','wallet','browser','device','advanced']);
  for(const id of items)assert.ok(document.querySelector(`[data-settings-panel="${id}"]`),id);
  for(const id of items){
    document.querySelector(`[data-settings-sec="${id}"]`).click();
    assert.equal([...document.querySelectorAll('[data-settings-panel]')].filter(p=>!p.hidden).map(p=>p.dataset.settingsPanel).join(),id);
    assert.equal(document.querySelectorAll('#view-settings .inner-nav-item[aria-current]').length,1);
    assert.equal(document.querySelector(`[data-settings-sec="${id}"]`).getAttribute('aria-current'),'page');
  }
  assert.deepEqual(seen,items);assert.equal(nav.select('nope'),false);
  assert.doesNotMatch(document.querySelector('#view-settings').textContent,/まだありません/);
});
test('old section names still open the section that now holds them',()=>{
  const dom=page(),document=dom.window.document,seen=[];
  const nav=createSettingsNav({document,onSelect:s=>seen.push(s)});
  for(const [old,now] of [['identity','advanced'],['about','advanced'],['other','advanced'],['account','account'],['device','device'],['notifications','notifications']]){
    assert.equal(nav.select(old),true,old);
    assert.equal([...document.querySelectorAll('[data-settings-panel]')].filter(p=>!p.hidden).map(p=>p.dataset.settingsPanel).join(),now);
    assert.equal(document.querySelector(`[data-settings-sec="${now}"]`).getAttribute('aria-current'),'page');
  }
  assert.ok(document.querySelector('[data-settings-anchor="identity"]').closest('[data-settings-panel="advanced"]'));
  assert.ok(document.querySelector('[data-settings-anchor="about"]').closest('[data-settings-panel="advanced"]'));
});
test('helpers',()=>{
  assert.equal(validActorUrl('https://hub.example/users/a'),true);assert.equal(validActorUrl('http://x/y'),false);assert.equal(validActorUrl('https://a b'),false);assert.equal(validActorUrl(5),false);
  assert.equal(formatBytes(512),'512 B');assert.equal(formatBytes(5*1024**2),'5.0 MiB');assert.equal(formatBytes(-1),'不明');
});
function identityHarness(overrides = {}) {
  const calls = [];
  const state = {
    didKey: 'did:key:zABC',
    identity: { actorUrl: 'https://new.example/users/me', rootKey: 'did:key:zABC', movedTo: null, deviceDid: 'did:key:zABC', published: true, importHints: null },
    results: {},
    ...overrides,
  };
  const invoke = async (command, args) => {
    calls.push([command, args]);
    if (command === 'portable_identity_public') { if (state.didKey === null) throw Error('portable_identity_unavailable'); return { didKey: state.didKey }; }
    if (command === 'portability_identity') { if (state.identity === null) throw Error('hub_unavailable'); return state.identity; }
    const result = state.results[command];
    if (result instanceof Error) throw result;
    if (result !== undefined) return result;
    throw Error('unexpected ' + command);
  };
  const dom = new JSDOM('<body></body>'), document = dom.window.document;
  const panel = createIdentityPanel({ document, invoke });
  document.body.append(panel.element);
  return { dom, document, panel, calls, state, notice: () => panel.element.querySelector('p.meta[role=status]:last-of-type').textContent };
}
const sent = (calls) => calls.filter((c) => c[0].startsWith('portability_') && c[0] !== 'portability_identity');

test('identity: shows the public key and the three portability actions, with no signed text on screen', async () => {
  const h = identityHarness();
  await h.panel.refresh();
  assert.equal(h.panel.element.querySelector('input[aria-label^="公開している根鍵"]').value, 'did:key:zABC');
  for (const label of ['書き出す', '取り込む', '引っ越す']) assert.ok(buttonByText(h.panel.element, label), label);
  assert.equal(h.panel.element.querySelector('textarea'), null);
  assert.equal(buttonByText(h.panel.element, '内容をコピー'), undefined);
  assert.equal(buttonByText(h.panel.element, '根鍵を公開').hidden, true, 'already published');
  assert.equal(buttonByText(h.panel.element, '旧ハブなしで移転').hidden, true, 'nothing imported');
  for (const svg of h.panel.element.querySelectorAll('button svg')) assert.equal(svg.getAttribute('stroke'), 'currentColor');
});

test('identity: export and import go through the fixed commands and report short counts', async () => {
  const h = identityHarness({ results: { portability_export: { posts: 3, gatedSkipped: 2 }, portability_import: { imported: 5, duplicates: 1 } } });
  await h.panel.refresh();
  buttonByText(h.panel.element, '書き出す').click(); await settle();
  assert.deepEqual(sent(h.calls).at(-1), ['portability_export', undefined]);
  assert.equal(h.notice(), '3件を書き出しました（鍵付き2件は除く）。');
  const box = h.panel.element.querySelector('input[type=checkbox]');
  buttonByText(h.panel.element, '取り込む').click(); await settle();
  assert.deepEqual(sent(h.calls).at(-1), ['portability_import', { refollow: true }]);
  assert.equal(h.notice(), '5件を取り込みました（重複1件）。');
  box.checked = false;
  buttonByText(h.panel.element, '取り込む').click(); await settle();
  assert.deepEqual(sent(h.calls).at(-1), ['portability_import', { refollow: false }]);
});

test('identity: a cancelled file dialog says nothing and sends nothing further', async () => {
  const h = identityHarness({ results: { portability_export: null, portability_import: null } });
  await h.panel.refresh();
  buttonByText(h.panel.element, '書き出す').click(); await settle();
  buttonByText(h.panel.element, '取り込む').click(); await settle();
  assert.equal(h.notice(), '');
  assert.deepEqual(sent(h.calls).map((c) => c[0]), ['portability_export', 'portability_import']);
});

test('identity: export is closed until this device key is published, and nothing is sent without a key', async () => {
  const unpublished = identityHarness({ identity: { actorUrl: 'https://new.example/users/me', rootKey: null, deviceDid: 'did:key:zABC', published: false, importHints: null } });
  await unpublished.panel.refresh();
  assert.equal(buttonByText(unpublished.panel.element, '書き出す').disabled, true);
  assert.equal(buttonByText(unpublished.panel.element, '根鍵を公開').hidden, false);
  const none = identityHarness({ didKey: null });
  await none.panel.refresh();
  for (const label of ['書き出す', '引っ越す', '根鍵を公開']) assert.equal(buttonByText(none.panel.element, label).disabled, true, label);
  assert.match(none.panel.element.textContent, /鍵がまだありません/);
  assert.equal(none.calls.some((c) => c[0] === 'portability_identity'), false);
});

test('identity: publishing the key and moving ask first, then send; the window never signs or carries a key', async () => {
  const h = identityHarness({
    identity: { actorUrl: 'https://new.example/users/me', rootKey: null, deviceDid: 'did:key:zABC', published: false, importHints: null },
    results: { portability_publish_root_key: { published: true }, portability_move: { movedTo: 'https://other.example/users/me', notified: 3 } },
  });
  await h.panel.refresh();
  buttonByText(h.panel.element, '根鍵を公開').click();
  assert.equal(sent(h.calls).length, 0, 'no call before confirmation');
  h.panel.element.querySelector('.settings-confirm .approve').click(); await settle();
  assert.deepEqual(sent(h.calls).at(-1), ['portability_publish_root_key', undefined]);
  assert.equal(h.notice(), '公開しました。');

  const url = h.panel.element.querySelector('input[type=url]');
  const move = buttonByText(h.panel.element, '引っ越す');
  url.value = 'http://insecure.example/u'; move.click();
  assert.equal(h.panel.element.querySelector('.settings-confirm'), null);
  assert.match(h.panel.element.textContent, /https:\/\/ で始まる/);
  url.value = 'https://other.example/users/me'; move.click();
  assert.equal(sent(h.calls).some((c) => c[0] === 'portability_move'), false, 'no call before confirmation');
  assert.match(h.panel.element.querySelector('.settings-confirm').textContent, /https:\/\/other\.example\/users\/me/);
  h.panel.element.querySelector('.settings-confirm .approve').click(); await settle();
  assert.deepEqual(sent(h.calls).at(-1), ['portability_move', { target: 'https://other.example/users/me' }]);
  assert.equal(h.notice(), '引っ越しました（3件へ通知）。');
  assert.equal(h.calls.some((c) => /sign/.test(c[0])), false, 'signing stays inside Rust');
  assert.equal(JSON.stringify(h.calls).match(/privateKey|pkcs8|secret/i), null);
});

test('identity: cancelling a confirmation sends nothing', async () => {
  const h = identityHarness({ results: { portability_move: {} } });
  await h.panel.refresh();
  h.panel.element.querySelector('input[type=url]').value = 'https://other.example/users/me';
  buttonByText(h.panel.element, '引っ越す').click();
  buttonByText(h.panel.element.querySelector('.settings-confirm'), 'やめる').click(); await settle();
  assert.equal(sent(h.calls).length, 0);
  assert.equal(h.panel.element.querySelector('.settings-confirm'), null);
});

test('identity: the move without the old Hub appears only for a published key with an imported bundle', async () => {
  const h = identityHarness({
    identity: { actorUrl: 'https://new.example/users/me', rootKey: 'did:key:zABC', deviceDid: 'did:key:zABC', published: true, importHints: { oldActor: 'https://old.example/users/me', followers: 4 } },
    results: { portability_self_move: { delivered: 4 } },
  });
  await h.panel.refresh();
  const button = buttonByText(h.panel.element, '旧ハブなしで移転');
  assert.equal(button.hidden, false);
  button.click();
  assert.equal(sent(h.calls).length, 0);
  assert.match(h.panel.element.querySelector('.settings-confirm').textContent, /old\.example/);
  h.panel.element.querySelector('.settings-confirm .approve').click(); await settle();
  assert.deepEqual(sent(h.calls).at(-1), ['portability_self_move', undefined]);
  assert.equal(h.notice(), '知らせました。');
});

test('identity: Hub and device errors become short sentences, and unknown ones reveal nothing', async () => {
  for (const [code, expected] of [
    ['portability:move_too_soon', '移転は30日あけてください。'],
    ['portability:bundle_contains_forbidden_data', '束に持ち出せない項目があります。'],
    ['portability:bundle_proof_invalid', '束の署名が合いません。何も取り込んでいません。'],
    ['desktop_not_connected', 'ハブにつながっていません。'],
    ['root_key_not_published', '先に根鍵を公開してください。'],
    ['portability_http_500 internal detail /srv/secret', '失敗しました。'],
  ]) {
    const h = identityHarness({ results: { portability_export: Error(code), portability_import: Error(code) } });
    await h.panel.refresh();
    buttonByText(h.panel.element, '取り込む').click(); await settle();
    assert.equal(h.notice(), expected, code);
    assert.ok(!h.notice().includes('secret'));
  }
  assert.equal(identityMessage(undefined), '失敗しました。');
});
test('cache: usage shown, clear needs confirmation',async()=>{
  const dom=new JSDOM('<body></body>'),document=dom.window.document,calls=[];let used=[5*1024**2,3];
  const p=createCachePanel({document,invoke:async c=>{calls.push(c);if(c==='media_cache_usage')return used;if(c==='media_cache_clear'){used=[0,0];return;}}});
  await p.refresh();assert.match(p.element.textContent,/5\.0 MiB（3件）/);
  buttonByText(p.element,'キャッシュを消す').click();assert.equal(calls.includes('media_cache_clear'),false);
  p.element.querySelector('.settings-confirm .approve').click();await settle();
  assert.equal(calls.includes('media_cache_clear'),true);assert.match(p.element.textContent,/0 B（0件）/);
});
test('browser: toggle writes protection and an unreadable state disables it',async()=>{
  const dom=new JSDOM('<body></body>'),document=dom.window.document,calls=[];let enabled=false;
  const p=createBrowserPanel({document,invoke:async(c,a)=>{calls.push([c,a]);if(c==='browser_set_protection')enabled=a.enabled;return{supported:true,enabled,ready:true};}});
  await p.refresh();const box=p.element.querySelector('input');assert.equal(box.disabled,false);
  box.checked=true;box.dispatchEvent(new dom.window.Event('change'));await settle();
  assert.deepEqual(calls.find(c=>c[0]==='browser_set_protection')[1],{enabled:true});assert.equal(box.checked,true);
  const dead=createBrowserPanel({document,invoke:async()=>{throw Error('x');}});await dead.refresh();assert.equal(dead.element.querySelector('input').disabled,true);
});
test('about: version, mode, hub host and AGPL licence',async()=>{
  const dom=new JSDOM('<body></body>'),document=dom.window.document;
  const p=createAboutPanel({document,invoke:async c=>c==='desktop_build_mode'?'development':'https://hub.jkamma.com',getVersion:async()=>'0.1.0'});await p.refresh();
  const text=p.element.textContent;assert.match(text,/0\.1\.0/);assert.match(text,/開発版/);assert.match(text,/hub\.jkamma\.com/);assert.match(text,/AGPL-3\.0（ハブ本体）/);
  const broken=createAboutPanel({document,invoke:async()=>{throw Error('x');},getVersion:()=>{throw Error('x');}});await broken.refresh();assert.match(broken.element.textContent,/不明/);
});
test('confirmInline runs nothing until yes',async()=>{
  const dom=new JSDOM('<body><div id=h></div></body>'),document=dom.window.document,host=document.querySelector('#h');let ran=0;
  confirmInline(document,host,{message:'m',yes:'はい',onYes:async()=>{ran++;}});assert.equal(ran,0);
  host.querySelector('.approve').click();await settle();assert.equal(ran,1);assert.equal(host.children.length,0);
});

test('identity: rotation signs after confirmation, shows only the statement, activates the pending key by did',async()=>{
  const dom=new JSDOM('<body></body>'),document=dom.window.document,calls=[];
  const invoke=async(c,a)=>{calls.push([c,a]);if(c==='portable_identity_public')return{didKey:'did:key:zABC'};if(c==='portable_identity_sign_rotation')return{statement:{type:'HubRootKeyRotation'},newKey:'did:key:zNEW'};return{};};
  const p=createIdentityPanel({document,invoke});document.body.append(p.element);await p.refresh();
  const urls=p.element.querySelectorAll('input[type=url]');
  const sign=buttonByText(p.element,'鍵を替える文を作る');
  urls[1].value='http://insecure/u';sign.click();
  assert.equal(calls.filter(c=>c[0]==='portable_identity_sign_rotation').length,0);
  urls[1].value='https://h.example/users/a';sign.click();
  assert.equal(calls.filter(c=>c[0]==='portable_identity_sign_rotation').length,0,'no signing before confirm');
  buttonByText(p.element.querySelector('.settings-confirm'),'作る').click();await settle();
  assert.deepEqual(calls.at(-1),['portable_identity_sign_rotation',{actorUrl:'https://h.example/users/a'}]);
  assert.match(p.element.querySelector('textarea').value,/HubRootKeyRotation/);
  // 切り替えは画面の値では決まらない：確かめるボタンは引数なしで Rust に任せる。
  buttonByText(p.element,'ハブの公開を確かめる').click();await settle();
  assert.deepEqual(calls.at(-1),['portable_identity_activate_rotation',undefined]);
});

test('identity: a pending rotation is restored from disk and only the native side decides to switch',async()=>{
  const dom=new JSDOM('<body></body>'),document=dom.window.document,calls=[];
  const invoke=async(c,a)=>{calls.push([c,a]);if(c==='portable_identity_public')return{didKey:'did:key:zABC'};
    if(c==='portable_identity_rotation_state')return{pending:true,newKey:'did:key:zNEW',actorUrl:'https://h.example/users/a',statement:{type:'HubRootKeyRotation'}};
    if(c==='portable_identity_activate_rotation')throw new Error('rotation_not_published');return{};};
  const p=createIdentityPanel({document,invoke});document.body.append(p.element);await p.refresh();await settle();
  assert.equal(p.element.querySelectorAll('input[type=url]')[1].value,'https://h.example/users/a');
  assert.match(p.element.querySelector('textarea').value,/HubRootKeyRotation/);
  assert.equal(buttonByText(p.element,'ハブの公開を確かめる').hidden,false,'still pending: not published yet');
  assert.ok(calls.some(c=>c[0]==='portable_identity_activate_rotation'),'reconciled on open');
  assert.ok(calls.every(c=>!c[1]||!('newKey' in c[1])),'the screen never hands a key to activate');
});