import test from 'node:test';
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {readFileSync} from 'node:fs';
import {createWalletBackupCard, splitWords, commitChoice, WARNING, SHOW_MS} from './wallet-backup.mjs';
const require=createRequire(new URL('../../../package.json',import.meta.url));
const {JSDOM}=require('jsdom');
const settle=async()=>{for(let i=0;i<8;i++)await new Promise(resolve=>setTimeout(resolve,0));};
const WORDS='abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about';
const KEY='0x7a28b5ba57c53603b0b07b56bba752f7784bf506fa95edc395f5cf6c7514fe9d';
const ADDR={evm:'0x9858effd232b4033e47d90003d41ec34ecaeda94',sol:'HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk',btc:'bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu'};

function fixture({status={evm:{exists:true,backedUp:false},seed:{exists:true,backedUp:true,passphrase:false},osAuth:true},handlers={}}={}){
  const dom=new JSDOM('<main></main>'),document=dom.window.document;
  const calls=[];const timers=[];
  const invoke=async(command,args)=>{
    calls.push({command,args:args===undefined?undefined:structuredClone(args)});
    if(handlers[command])return handlers[command](args);
    switch(command){
      case 'wallet_transfer_status':return structuredClone(status);
      case 'wallet_export_reveal':return {secret:args.kind==='seed'?WORDS:KEY,passphrase:false,seconds:60};
      case 'wallet_export_hide':case 'wallet_export_copy':case 'wallet_import_cancel':return null;
      case 'wallet_export_file':return {saved:true};
      case 'wallet_import_preview':case 'wallet_import_file_preview':return {id:7,addresses:ADDR,currentAddresses:{evm:'0x1111111111111111111111111111111111111111',sol:null,btc:null},current:status,evmFromSeed:args.kind==='seed',replaces:{evm:true,seed:false,evmIfKept:false}};
      case 'wallet_import_commit':return {saved:true,addresses:ADDR};
      default:throw new Error('unexpected '+command);
    }
  };
  let imported=0;
  const card=createWalletBackupCard({document,invoke,onImported:()=>{imported+=1;},setTimer:(fn,ms)=>{timers.push({fn,ms});return timers.length;},clearTimer:(id)=>{if(timers[id-1])timers[id-1].cleared=true;}});
  document.querySelector('main').append(card.element);
  const q=selector=>card.element.querySelector(selector);
  const click=async node=>{node.click();await settle();};
  const byText=text=>[...card.element.querySelectorAll('button')].find(b=>b.textContent.trim()===text||b.getAttribute('aria-label')===text);
  const called=name=>calls.filter(c=>c.command===name);
  return {dom,document,card,calls,timers,q,click,byText,called,get imported(){return imported;}};
}

test('pure helpers: word grid and the commit choice', () => {
  assert.equal(splitWords(WORDS).length,12);
  assert.equal(splitWords(WORDS+' '+WORDS).length,24);
  assert.equal(splitWords('one two'),null);
  assert.deepEqual(commitChoice({evmFromSeed:true,replaces:{evm:true,seed:false,evmIfKept:false}},false),{keepEvm:true,replace:false});
  assert.deepEqual(commitChoice({evmFromSeed:true,replaces:{evm:true,seed:false,evmIfKept:false}},true),{keepEvm:false,replace:true});
  assert.deepEqual(commitChoice({evmFromSeed:false,replaces:{evm:true,seed:false}},false),{keepEvm:false,replace:true});
  assert.deepEqual(commitChoice({evmFromSeed:true,replaces:{evm:false,seed:true,evmIfKept:false}},false),{keepEvm:true,replace:true});
  assert.equal(SHOW_MS,60000);
});

test('status marks: not backed up, no Windows Hello, nothing to export', async () => {
  const f=fixture({status:{evm:{exists:true,backedUp:false},seed:{exists:false,backedUp:false,passphrase:false},osAuth:false}});
  await settle();
  const labels=[...f.card.element.querySelectorAll('.wallet-bk-marks [aria-label]')].map(n=>n.getAttribute('aria-label'));
  assert.deepEqual(labels,['控えなし','Windows Hello が必要です。']);
  const empty=fixture({status:{evm:{exists:false,backedUp:false},seed:{exists:false,backedUp:false,passphrase:false},osAuth:true}});
  await settle();
  assert.equal(empty.byText('書き出す').disabled,true);
});

test('reveal shows the secret in one dedicated element with the one warning line, and hides on close', async () => {
  const f=fixture();await settle();
  await f.click(f.byText('書き出す'));
  assert.deepEqual([...f.card.element.querySelectorAll('[data-wallet-reveal]')].map(b=>b.dataset.walletReveal),['seed','evm_key','sol_key']);
  assert.deepEqual([...f.card.element.querySelectorAll('[data-wallet-export-file]')].map(b=>b.dataset.walletExportFile),['keystore','backup']);
  await f.click(f.q('[data-wallet-reveal="evm_key"]'));
  assert.deepEqual(f.called('wallet_export_reveal')[0].args,{kind:'evm_key'});
  const output=f.q('[data-wallet-secret]');
  assert.equal(output.tagName,'OUTPUT');
  assert.equal(output.textContent,KEY);
  assert.equal(output.getAttribute('translate'),'no');
  assert.equal(output.dataset.i18nSkip,'true');
  assert.equal(f.q('[role="alert"]').textContent,WARNING);
  assert.equal(f.card.element.textContent.split(KEY).length,2,'the secret appears exactly once');
  assert.equal(f.timers.at(-1).ms,60000);
  // 写すのは押したときだけ。窓は秘密を渡さない（Rust が持っている）。
  assert.equal(f.called('wallet_export_copy').length,0);
  await f.click(f.byText('写す'));
  assert.deepEqual(f.called('wallet_export_copy')[0].args,undefined);
  await f.click(f.byText('閉じる'));
  assert.equal(f.q('[data-wallet-secret]'),null);
  assert.ok(!f.card.element.innerHTML.includes(KEY.slice(2)),'no secret left in the DOM after hide');
  assert.equal(f.called('wallet_export_hide').length,1);
  assert.equal(output.textContent,'','the detached element was emptied too');
});

test('reveal hides itself after 60 seconds and on window blur', async () => {
  const f=fixture();await settle();
  await f.click(f.byText('書き出す'));
  await f.click(f.q('[data-wallet-reveal="seed"]'));
  assert.equal(f.q('[data-wallet-secret] ol').children.length,12);
  f.timers.at(-1).fn();await settle();
  assert.equal(f.q('[data-wallet-secret]'),null);
  assert.ok(!f.card.element.innerHTML.includes('abandon'));
  assert.equal(f.called('wallet_export_hide').length,1);
  assert.ok(f.q('[data-wallet-reveal]'),'back to the menu');
  await f.click(f.q('[data-wallet-reveal="seed"]'));
  f.dom.window.dispatchEvent(new f.dom.window.Event('blur'));await settle();
  assert.equal(f.q('[data-wallet-secret]'),null);
  assert.equal(f.called('wallet_export_hide').length,2);
  assert.equal(f.timers.at(-1).cleared,true);
  // 一度隠したら、遅れて来た時間切れや blur は何もしない。
  f.dom.window.dispatchEvent(new f.dom.window.Event('blur'));await settle();
  assert.equal(f.called('wallet_export_hide').length,2);
});

test('a refused reveal shows nothing and a short error', async () => {
  const f=fixture({handlers:{wallet_export_reveal:()=>{throw new Error('os_auth_unavailable');}}});await settle();
  await f.click(f.byText('書き出す'));
  await f.click(f.q('[data-wallet-reveal="seed"]'));
  assert.equal(f.q('[data-wallet-secret]'),null);
  assert.equal(f.q('.wallet-bk-note').textContent,'Windows Hello が必要です。');
});

test('file export: passwords must match, are cleared from the inputs and passed once', async () => {
  const f=fixture();await settle();
  await f.click(f.byText('書き出す'));
  await f.click(f.q('[data-wallet-export-file="backup"]'));
  const [password,again]=f.card.element.querySelectorAll('input[type="password"]');
  assert.equal(password.autocomplete,'new-password');
  assert.equal(password.spellcheck,false);
  password.value='correct horse';again.value='correct hors';
  await f.click(f.byText('保存'));
  assert.equal(f.called('wallet_export_file').length,0);
  assert.equal(f.q('.wallet-bk-note').textContent,'合いません。');
  assert.equal(password.value,'');assert.equal(again.value,'');
  password.value='correct horse';again.value='correct horse';
  await f.click(f.byText('保存'));
  assert.deepEqual(f.called('wallet_export_file')[0].args,{kind:'backup',password:'correct horse'});
  assert.equal(f.q('.wallet-bk-note').textContent,'保存しました。');
  assert.equal(f.q('.wallet-bk-panel').hidden,true);
  assert.equal([...f.card.element.querySelectorAll('input')].filter(i=>i.value).length,0);
});

test('seed import: inputs are secure, cleared before the call, preview shows addresses and the explicit choice', async () => {
  const f=fixture();await settle();
  await f.click(f.byText('取り込む'));
  const area=f.q('textarea'),pass=f.q('input[name="walletImportPassphrase"]');
  for(const field of [area,pass]){assert.equal(field.spellcheck,false);assert.equal(field.autocomplete,'off');assert.equal(field.getAttribute('autocapitalize'),'off');assert.equal(field.dataset.i18nSkip,'true');}
  assert.equal(pass.type,'password');
  area.value=WORDS;pass.value='TREZOR';
  f.byText('確かめる').click();
  assert.equal(area.value,'');assert.equal(pass.value,'','cleared synchronously, before Rust answers');
  await settle();
  assert.deepEqual(f.called('wallet_import_preview')[0].args,{kind:'seed',secret:WORDS,passphrase:'TREZOR'});
  const shown=[...f.card.element.querySelectorAll('.wallet-bk-addresses dd')].map(d=>d.textContent);
  assert.deepEqual(shown,[ADDR.evm,ADDR.sol,ADDR.btc]);
  assert.ok(!f.card.element.innerHTML.includes('abandon'),'the words are not kept in the DOM');
  // いまの EVM の控えの有無を示し、置き換えるかは本人がチェックする（既定は残す）。
  assert.ok(f.card.element.querySelector('[aria-label="EVM: 控えなし"]'));
  const toggle=f.q('input[name="walletImportReplaceEvm"]');
  assert.equal(toggle.checked,false);
  assert.equal(f.byText('保存').disabled,false);
  await f.click(f.byText('保存'));
  assert.deepEqual(f.called('wallet_import_commit')[0].args,{id:7,replace:false,keepEvm:true});
  assert.equal(f.imported,1);
});

test('replacing the EVM key needs the toggle and sends replace: true', async () => {
  const f=fixture();await settle();
  await f.click(f.byText('取り込む'));
  f.q('textarea').value=WORDS;
  await f.click(f.byText('確かめる'));
  const toggle=f.q('input[name="walletImportReplaceEvm"]');
  toggle.checked=true;toggle.dispatchEvent(new f.dom.window.Event('change'));
  await f.click(f.byText('置き換える'));
  assert.deepEqual(f.called('wallet_import_commit')[0].args,{id:7,replace:true,keepEvm:false});
});

test('key import and file import; cancel releases the staged import', async () => {
  const f=fixture();await settle();
  await f.click(f.byText('取り込む'));
  await f.click(f.q('[data-wallet-import-kind="evm_key"]'));
  const key=f.q('input[name="walletImportKey"]');
  assert.equal(key.type,'password');
  key.value=KEY;
  await f.click(f.byText('確かめる'));
  assert.equal(key.value,'');
  assert.deepEqual(f.called('wallet_import_preview')[0].args,{kind:'evm_key',secret:KEY,passphrase:null});
  assert.equal(f.q('input[name="walletImportReplaceEvm"]'),null,'a raw key has no keep option');
  await f.click(f.byText('置き換える'));
  assert.deepEqual(f.called('wallet_import_commit')[0].args,{id:7,replace:true,keepEvm:false});
  await f.click(f.byText('取り込む'));
  await f.click(f.q('[data-wallet-import-kind="keystore"]'));
  const password=f.q('input[name="walletImportPassword"]');
  password.value='testpassword';
  await f.click(f.byText('ファイルを選ぶ'));
  assert.deepEqual(f.called('wallet_import_file_preview')[0].args,{kind:'keystore',password:'testpassword'});
  assert.equal(password.value,'');
  await f.click(f.byText('やめる'));
  assert.equal(f.called('wallet_import_cancel').length,1);
  assert.equal(f.q('.wallet-bk-panel').hidden,true);
});

test('wrong password and lockout show short errors and keep nothing', async () => {
  let n=0;
  const f=fixture({handlers:{wallet_import_file_preview:()=>{n+=1;throw new Error(n<3?'wallet_password_wrong':'wallet_password_locked:30');}}});await settle();
  await f.click(f.byText('取り込む'));
  await f.click(f.q('[data-wallet-import-kind="backup"]'));
  const password=f.q('input[name="walletImportPassword"]');
  password.value='x';await f.click(f.byText('ファイルを選ぶ'));
  assert.equal(f.q('.wallet-bk-note').textContent,'パスワードが違います。');
  assert.equal(password.value,'');
  for(let i=0;i<2;i++){password.value='y';await f.click(f.byText('ファイルを選ぶ'));}
  assert.equal(f.q('.wallet-bk-note').textContent,'しばらく待ってからもう一度。');
});

test('source: no storage, no logging, no network; secrets only in the dedicated element', () => {
  const source=readFileSync(new URL('./wallet-backup.mjs',import.meta.url),'utf8');
  for(const needle of ['localStorage','sessionStorage','console.','fetch(','navigator.clipboard','innerText =','document.execCommand']) assert.ok(!source.includes(needle),needle);
  // 秘密を受け取るのは reveal の1か所だけ。
  assert.equal((source.match(/result\??\.secret/g)||[]).length,2);
  assert.equal((source.match(/invoke\("wallet_export_reveal"/g)||[]).length,1);
  const css=readFileSync(new URL('./wallet-backup.css',import.meta.url),'utf8');
  assert.ok(!/#[0-9a-f]{3,8}\b|rgb\(|hsl\(|\bwhite\b|\bblack\b/i.test(css.replace(/#hub-shell|#view-wallet|#_/g,'')),'semantic colour tokens only');
});
