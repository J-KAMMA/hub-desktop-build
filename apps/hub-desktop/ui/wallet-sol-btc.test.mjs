import test from 'node:test';
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {readFileSync} from 'node:fs';
import {createSolBtcCard, parseUnits, formatUnits, normalizeWords, pickChallenge, checkChallenge, looksLikeSolAddress, looksLikeBtcAddress, looksLikeCoinAddress, looksLikeAccountAddress, accountSendRequest, ACCOUNT_CHAINS} from './wallet-sol-btc.mjs';
import {qrMatrix, qrSvg, chooseVersion} from './wallet-qr.mjs';
const require=createRequire(new URL('../../../package.json',import.meta.url));
const {JSDOM}=require('jsdom');
const WORDS=Array.from({length:24},(_,i)=>['abandon','ability','able','about','above','absent','absorb','abstract'][i%8]).join(' ');
const settle=async()=>{for(let i=0;i<8;i++)await new Promise(resolve=>setTimeout(resolve,0));};

function fixture({developer=false,seed={exists:false,backedUp:false},handlers={}}={}){
  const dom=new JSDOM('<main></main>'),document=dom.window.document;
  const calls=[];
  let state={...seed};
  const invoke=async(command,args)=>{
    calls.push({command,args:args===undefined?undefined:structuredClone(args)});
    if(handlers[command])return handlers[command](args,state);
    switch(command){
      case 'wallet_seed_status':return {...state};
      case 'wallet_seed_create':state={exists:true,backedUp:false};return {created:true};
      case 'wallet_seed_reveal':return {words:WORDS};
      case 'wallet_seed_mark_backed_up':state={...state,backedUp:true};return null;
      case 'wallet_seed_restore':state={exists:true,backedUp:true};return {restored:true};
      case 'wallet_sol_balances':return {sol:'2500000000',tokens:[{mint:'EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v',amount:'1500000',decimals:6,symbol:'USDC'}]};
      case 'wallet_btc_balance':return {confirmed:120000,pending:0};
      case 'wallet_btc_fees':return {slow:2,normal:10,fast:25};
      case 'wallet_sol_account':return {address:'HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk'};
      case 'wallet_btc_account':return {receive:'bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu',next:'bc1qnjg0jd8228aq7egyzacy8cys3knf9xvrerkf9g'};
      case 'wallet_sol_send':return {signature:'5'.repeat(40)};
      case 'wallet_btc_send':return {txid:'ab'.repeat(32)};
      case 'wallet_coin_balance':return {confirmed:args.coin==='doge'?5000000000:0,pending:0};
      case 'wallet_coin_fees':return {slow:1,normal:2,fast:4};
      case 'wallet_coin_account':return {receive:{doge:'DH5yaieqoZN36fDVciNyRueRGvGLR3mr7L',ltc:'ltc1qg82u8my8emsxe0mpg0ez0ljv4zkdrwepcvuh2z',bch:'bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a'}[args.coin],next:'x'};
      case 'wallet_coin_send':return {txid:'ef'.repeat(32)};
      case 'wallet_tron_balance':return {trx:'12340000',usdt:'5000000'};
      case 'wallet_xrp_balance':return {drops:'25000000',reserve:'1000000',exists:true};
      case 'wallet_xlm_balance':return {xlm:'100000000',reserve:'10000000',usdc:null,exists:true};
      case 'wallet_ton_balance':return {ton:'2000000000',usdt:null,deployed:false};
      case 'wallet_near_balance':return {near:'3000000000000000000000000',reserve:'1000000000000000000000',usdc:'7500000',exists:true};
      case 'wallet_atom_balance':return {atom:'4200000'};
      case 'wallet_aptos_balance':return {apt:'150000000',usdc:'2500000'};
      case 'wallet_tron_account':return {address:'TMVQGm1qAQYVdetCeGRRkTWYYrLXuHK2HC'};
      case 'wallet_xrp_account':return {address:'rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh'};
      case 'wallet_xlm_account':return {address:'GDRXE2BQUC3AZNPVFSCEZ76NJ3WWL25FYFK6RGZGIEKWE4SOOHSUJUJ7'};
      case 'wallet_ton_account':return {address:'UQCxE6mUtQJKFnGfaROTKOt1lZbDiiX1kCixRv7Nw2Id_pF5'};
      case 'wallet_near_account':return {address:'98793cd91a3f870fb126f66285808c7e094afcfc4eda8a970f6648cdf0dbd6de'};
      case 'wallet_atom_account':return {address:'cosmos19rl4cm2hmr8afy4kldpxz3fka4jguq0auqdal4'};
      case 'wallet_aptos_account':return {address:'0x07968dab936c1bad187c60ce4082f307d030d780e91e694ae03aef16aba73f30'};
      case 'wallet_tron_send':case 'wallet_xrp_send':case 'wallet_xlm_send':case 'wallet_ton_send':case 'wallet_near_send':case 'wallet_atom_send':case 'wallet_aptos_send':return {txid:'12'.repeat(32)};
      case 'wallet_xlm_add_trustline':return {txid:'34'.repeat(32)};
      case 'wallet_btc_bump':return {txid:'cd'.repeat(32)};
      default:throw new Error('unexpected '+command);
    }
  };
  const card=createSolBtcCard({document,invoke,developer,random:()=>0});
  document.querySelector('main').append(card.element);
  const q=selector=>card.element.querySelector(selector);
  const click=async node=>{node.click();await settle();};
  const byText=text=>[...card.element.querySelectorAll('button')].find(b=>b.textContent.trim()===text||b.getAttribute('aria-label')===text);
  const set=(node,value)=>{node.value=value;node.dispatchEvent(new dom.window.Event('input'));};
  return{dom,card,calls,q,click,byText,set,commands:()=>calls.map(c=>c.command),state:()=>state};
}

test('units: decimal text to atomic and back, no exponent, no overflow, no zero',()=>{
  assert.equal(parseUnits('1.5',9),'1500000000');
  assert.equal(parseUnits('0.00000001',8),'1');
  assert.equal(parseUnits('0.000000001',8),null);
  assert.equal(parseUnits('0',8),null);
  assert.equal(parseUnits('1e5',8),null);
  assert.equal(parseUnits('-1',8),null);
  assert.equal(parseUnits('',8),null);
  assert.equal(parseUnits('18446744073.709551616',9),null);
  assert.equal(formatUnits('1500000000',9),'1.5');
  assert.equal(formatUnits(120000,8),'0.0012');
  assert.equal(formatUnits('x',8),'—');
});

test('address and word validators',()=>{
  assert.ok(looksLikeSolAddress('HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk'));
  assert.ok(!looksLikeSolAddress('0xabc')&&!looksLikeSolAddress('O'.repeat(44)));
  assert.ok(looksLikeBtcAddress('bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu')&&looksLikeBtcAddress('tb1q6rz28mcfaxtmd6v789l9rrlrusdprr9pqcpvkl'));
  assert.ok(!looksLikeBtcAddress('0x'+'1'.repeat(40)));
  assert.equal(normalizeWords('  '+WORDS.toUpperCase().replace(/ /g,'\n')+' ').length,24);
  assert.equal(normalizeWords(WORDS+' extra'),null);
  assert.equal(normalizeWords('abandon '.repeat(23)+'1234'),null);
  const picked=pickChallenge(()=>7);
  assert.equal(picked.length,3);
  assert.ok(checkChallenge(WORDS.split(' '),[0,3,5],['abandon','about','absent']));
  assert.ok(!checkChallenge(WORDS.split(' '),[0,3,5],['abandon','about','wrong']));
});

test('QR matrix equals the reference encoder for the same version and mask',()=>{
  const QRCode=require('qrcode');
  for(const text of['HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk','bitcoin:bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu','a','x'.repeat(100)]){
    const mine=qrMatrix(text,{detail:true});
    assert.ok(mine,text);
    const reference=QRCode.create(text,{errorCorrectionLevel:'M',version:mine.version,maskPattern:mine.mask});
    const size=reference.modules.size;
    assert.equal(mine.matrix.length,size);
    for(let y=0;y<size;y++)for(let x=0;x<size;x++)assert.equal(mine.matrix[y][x],Boolean(reference.modules.get(y,x)),`${text.length} ${x},${y}`);
  }
  assert.equal(chooseVersion(413),0);
  assert.equal(qrMatrix('x'.repeat(413)),null);
  const svg=qrSvg('HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk');
  assert.match(svg,/^<svg [^>]*viewBox="0 0 \d+ \d+"/);
  assert.ok(!/script|on\w+=/i.test(svg));
});

test('no seed: only create and restore are offered, no balance reads',async()=>{
  const f=fixture();await f.card.ready;
  assert.ok(f.byText('作る')&&f.byText('復元'));
  assert.deepEqual(f.commands(),['wallet_seed_status']);
  assert.equal(f.q('.wallet-sb-rows').children.length,0);
});

test('create → reveal → challenge: wrong words refuse, right words mark backed up and wipe the words from the screen',async()=>{
  const f=fixture();await f.card.ready;
  await f.click(f.byText('作る'));
  assert.deepEqual(f.commands().slice(0,3),['wallet_seed_status','wallet_seed_create','wallet_seed_reveal']);
  assert.equal(f.q('.wallet-sb-words').children.length,24);
  assert.ok(f.q('.wallet-sb-capture').textContent.length<30,'撮影の注意は1行');
  await f.click(f.byText('書き写した'));
  assert.equal(f.q('.wallet-sb-words'),null,'確かめの間は24語を出さない');
  const inputs=[...f.q('.wallet-sb-challenge').querySelectorAll('input')];
  assert.deepEqual(inputs.map(i=>i.dataset.walletSbWord),['1','2','3']);
  f.set(inputs[0],'wrong');f.set(inputs[1],'ability');f.set(inputs[2],'able');
  await f.click(f.byText('確認'));
  assert.ok(!f.commands().includes('wallet_seed_mark_backed_up'));
  f.set(inputs[0],'abandon');
  await f.click(f.byText('確認'));
  assert.ok(f.commands().includes('wallet_seed_mark_backed_up'));
  assert.ok(!f.card.element.textContent.includes('abstract'),'24語が画面に残らない');
  assert.equal(f.state().backedUp,true);
});

test('unbacked seed with balance shows a small mark next to the family',async()=>{
  const f=fixture({seed:{exists:true,backedUp:false}});await f.card.ready;await settle();
  assert.ok(f.q('[data-wallet-sb-row="sol"] .wallet-sb-warn'));
  assert.ok(f.q('[data-wallet-sb-row="btc"] .wallet-sb-warn'));
  const g=fixture({seed:{exists:true,backedUp:true}});await g.card.ready;await settle();
  assert.equal(g.q('.wallet-sb-warn'),null);
});

test('rows list SOL, SPL tokens and BTC in one list with plain balances',async()=>{
  const f=fixture({seed:{exists:true,backedUp:true}});await f.card.ready;await settle();
  const rows=[...f.card.element.querySelectorAll('[data-wallet-sb-row]')];
  assert.deepEqual(rows.map(r=>r.dataset.walletSbRow),['sol','spl','btc','doge','ltc','bch','trx','trx-usdt','xrp','xlm','xlm-usdc','ton','ton-usdt','near','near-usdc','atom']);
  assert.deepEqual(rows.map(r=>r.querySelector('.wallet-token-balance').textContent),['2.5','1.5','0.0012','50','0','0','12.34','5','25','10','—','2','—','3','7.5','4.2']);
});

test('restore sends 24 normalised words only, rejects other input before IPC',async()=>{
  const f=fixture();await f.card.ready;
  await f.click(f.byText('復元'));
  const area=f.q('textarea');
  f.set(area,'one two three');
  await f.click(f.byText('復元'));
  assert.ok(!f.commands().includes('wallet_seed_restore'));
  f.set(area,'  '+WORDS.toUpperCase()+'  ');
  await f.click(f.byText('復元'));
  const call=f.calls.find(c=>c.command==='wallet_seed_restore');
  assert.deepEqual(call.args,{words:WORDS});
  assert.equal(f.q('textarea'),null);
});

test('SOL send passes atomic amount and the native dialog is the only gate',async()=>{
  const f=fixture({seed:{exists:true,backedUp:true}});await f.card.ready;await settle();
  await f.click(f.q('[data-wallet-sb-row="sol"] button[aria-label="送る"]'));
  f.set(f.q('[name="walletSbTo"]'),'11111111111111111111111111111112');
  f.set(f.q('[name="walletSbAmount"]'),'0.5');
  await f.click(f.byText('確認して送る'));
  const call=f.calls.find(c=>c.command==='wallet_sol_send');
  assert.deepEqual(call.args,{to:'11111111111111111111111111111112',amount:'500000000'});
  assert.match(f.q('.wallet-sb-note').textContent,/送りました/);
});

test('SPL send carries the mint and token decimals',async()=>{
  const f=fixture({seed:{exists:true,backedUp:true}});await f.card.ready;await settle();
  await f.click(f.q('[data-wallet-sb-row="spl"] button[aria-label="送る"]'));
  f.set(f.q('[name="walletSbTo"]'),'11111111111111111111111111111112');
  f.set(f.q('[name="walletSbAmount"]'),'1.25');
  await f.click(f.byText('確認して送る'));
  assert.deepEqual(f.calls.find(c=>c.command==='wallet_sol_send').args,{to:'11111111111111111111111111111112',amount:'1250000',mint:'EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v'});
});

test('send refuses bad address/amount before any IPC',async()=>{
  const f=fixture({seed:{exists:true,backedUp:true}});await f.card.ready;await settle();
  await f.click(f.q('[data-wallet-sb-row="sol"] button[aria-label="送る"]'));
  f.set(f.q('[name="walletSbTo"]'),'0x'+'1'.repeat(40));
  f.set(f.q('[name="walletSbAmount"]'),'1');
  await f.click(f.byText('確認して送る'));
  f.set(f.q('[name="walletSbTo"]'),'11111111111111111111111111111112');
  f.set(f.q('[name="walletSbAmount"]'),'abc');
  await f.click(f.byText('確認して送る'));
  assert.ok(!f.commands().includes('wallet_sol_send'));
});

test('BTC send uses sats and the chosen fee tier; bump reuses the new txid',async()=>{
  const f=fixture({seed:{exists:true,backedUp:true}});await f.card.ready;await settle();
  await f.click(f.q('[data-wallet-sb-row="btc"] button[aria-label="送る"]'));
  await settle();
  assert.match(f.q('[data-tier="fast"]').textContent,/25/);
  await f.click(f.q('[data-tier="fast"]'));
  f.set(f.q('[name="walletSbTo"]'),'bc1qnjg0jd8228aq7egyzacy8cys3knf9xvrerkf9g');
  f.set(f.q('[name="walletSbAmount"]'),'0.0001');
  await f.click(f.byText('確認して送る'));
  assert.deepEqual(f.calls.find(c=>c.command==='wallet_btc_send').args,{to:'bc1qnjg0jd8228aq7egyzacy8cys3knf9xvrerkf9g',amountSat:10000,feeRate:25});
  await f.click(f.byText('手数料を上げる'));
  assert.deepEqual(f.calls.find(c=>c.command==='wallet_btc_bump').args,{txid:'ab'.repeat(32),feeRate:25});
});

test('BTC send needs readable fees and valid sat amount',async()=>{
  const f=fixture({seed:{exists:true,backedUp:true},handlers:{wallet_btc_fees:async()=>{throw new Error('rpc_unreachable');}}});await f.card.ready;await settle();
  await f.click(f.q('[data-wallet-sb-row="btc"] button[aria-label="送る"]'));
  await settle();
  f.set(f.q('[name="walletSbTo"]'),'bc1qnjg0jd8228aq7egyzacy8cys3knf9xvrerkf9g');
  f.set(f.q('[name="walletSbAmount"]'),'0.0001');
  await f.click(f.byText('確認して送る'));
  assert.ok(!f.commands().includes('wallet_btc_send'));
});

test('receive shows the address and a QR; BTC QR is a bitcoin: URI',async()=>{
  const f=fixture({seed:{exists:true,backedUp:true}});await f.card.ready;await settle();
  await f.click(f.q('[data-wallet-sb-row="btc"] button[aria-label="受け取る"]'));
  assert.equal(f.q('.wallet-address').textContent,'bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu');
  assert.ok(f.q('.wallet-sb-qr svg'));
  await f.click(f.q('[data-wallet-sb-row="sol"] button[aria-label="受け取る"]'));
  assert.equal(f.q('.wallet-address').textContent,'HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk');
});

test('test networks appear only with the developer flag and pass network:"test"',async()=>{
  assert.equal(fixture({seed:{exists:true,backedUp:true}}).q('[name="walletSbTest"]'),null);
  const f=fixture({developer:true,seed:{exists:true,backedUp:true}});await f.card.ready;await settle();
  const box=f.q('[name="walletSbTest"]');
  box.checked=true;box.dispatchEvent(new f.dom.window.Event('change'));await settle();
  assert.deepEqual(f.calls.filter(c=>c.command==='wallet_btc_balance').at(-1).args,{network:'test'});
  assert.deepEqual(f.calls.filter(c=>c.command==='wallet_sol_balances').at(-1).args,{network:'test'});
  assert.deepEqual(f.calls.filter(c=>c.command==='wallet_btc_balance')[0].args,{});
});

test('provider disagreement is shown plainly and no balance is invented',async()=>{
  const f=fixture({seed:{exists:true,backedUp:true},handlers:{wallet_btc_balance:async()=>{throw new Error('wallet_providers_disagree');}}});await f.card.ready;await settle();
  assert.equal(f.q('[data-wallet-sb-row="btc"] .wallet-token-balance').textContent,'—');
  assert.match(f.q('.wallet-sb-note').textContent,/答えが合いません/);
});

test('module has no approval shortcut, no storage of words, no raw colours',()=>{
  const source=readFileSync(new URL('./wallet-sol-btc.mjs',import.meta.url),'utf8');
  assert.ok(!/localStorage|sessionStorage|console\.|auto_approve|autoApprove|agent_purchase/.test(source));
  const css=readFileSync(new URL('./wallet-sol-btc.css',import.meta.url),'utf8');
  assert.ok(!/#[0-9a-fA-F]{3,8}\b|rgb\(|hsl\(|\bwhite\b|\bblack\b/.test(css));
});

test('fee rates are fetched again after the network mode changes, and a late old answer is ignored',async()=>{
  let release;const held=new Promise(resolve=>{release=resolve;});
  const f=fixture({developer:true,seed:{exists:true,backedUp:true},handlers:{wallet_btc_fees:async args=>{
    if(args?.network==='test')return{slow:1,normal:3,fast:4};
    await held;
    return{slow:2,normal:10,fast:25};
  }}});
  await f.card.ready;await settle();
  // 本番網の見積もりが返らないうちに、試験網へ切り替える。
  await f.click(f.q('[data-wallet-sb-row="btc"] button[aria-label="送る"]'));await settle();
  const box=f.q('[name="walletSbTest"]');
  box.checked=true;box.dispatchEvent(new f.dom.window.Event('change'));await settle();
  await f.click(f.q('[data-wallet-sb-row="btc"] button[aria-label="送る"]'));await settle();
  assert.deepEqual(f.calls.filter(c=>c.command==='wallet_btc_fees').at(-1).args,{network:'test'});
  assert.match(f.q('[data-tier="fast"]').textContent,/4/);
  release();await settle();
  assert.match(f.q('[data-tier="fast"]').textContent,/4/);
  f.set(f.q('[name="walletSbTo"]'),'tb1q6rz28mcfaxtmd6v789l9rrlrusdprr9pqcpvkl');
  f.set(f.q('[name="walletSbAmount"]'),'0.0001');
  await f.click(f.q('[data-tier="fast"]'));
  await f.click(f.byText('確認して送る'));
  assert.equal(f.calls.find(c=>c.command==='wallet_btc_send').args.feeRate,4,'古い本番網の見積もりを使わない');
});

test('DOGE/LTC/BCH rows: balance, receive with QR, send through wallet_coin_send; hidden on test networks',async()=>{
  assert.ok(looksLikeCoinAddress('doge','DH5yaieqoZN36fDVciNyRueRGvGLR3mr7L'));
  assert.ok(looksLikeCoinAddress('ltc','ltc1qg82u8my8emsxe0mpg0ez0ljv4zkdrwepcvuh2z'));
  assert.ok(looksLikeCoinAddress('bch','bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a'));
  assert.ok(looksLikeCoinAddress('doge','A'+'1'.repeat(33))&&looksLikeCoinAddress('doge','9'+'1'.repeat(33))&&looksLikeCoinAddress('ltc','L'+'1'.repeat(33))&&looksLikeCoinAddress('ltc','M'+'1'.repeat(33))&&looksLikeCoinAddress('ltc','LTC1QG82U8MY8EMSXE0MPG0EZ0LJV4ZKDRWEPCVUH2Z'));
  assert.ok(!looksLikeCoinAddress('ltc','3'+'1'.repeat(33))&&!looksLikeCoinAddress('bch','1'+'1'.repeat(33))&&!looksLikeCoinAddress('doge','bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu')&&!looksLikeCoinAddress('ltc','0x'+'1'.repeat(40))&&!looksLikeCoinAddress('bch','bitcoin:abc'));
  const f=fixture({developer:true,seed:{exists:true,backedUp:true}});await f.card.ready;await settle();
  assert.ok(f.q('[data-wallet-sb-row="doge"]')&&f.q('[data-wallet-sb-row="ltc"]')&&f.q('[data-wallet-sb-row="bch"]'));
  assert.match(f.q('[data-wallet-sb-row="doge"]').textContent,/50/);
  await f.click(f.q('[data-wallet-sb-row="ltc"] button[aria-label="受け取る"]'));
  assert.equal(f.q('.wallet-address').textContent,'ltc1qg82u8my8emsxe0mpg0ez0ljv4zkdrwepcvuh2z');
  assert.ok(f.q('.wallet-sb-qr svg'));
  await f.click(f.q('[data-wallet-sb-row="doge"] button[aria-label="送る"]'));
  await settle();
  f.set(f.q('[name="walletSbTo"]'),'DH5yaieqoZN36fDVciNyRueRGvGLR3mr7L');
  f.set(f.q('[name="walletSbAmount"]'),'12.5');
  await f.click(f.q('[data-tier="fast"]'));
  await f.click(f.byText('確認して送る'));
  assert.deepEqual(f.calls.find(c=>c.command==='wallet_coin_send').args,{coin:'doge',to:'DH5yaieqoZN36fDVciNyRueRGvGLR3mr7L',amountSat:1250000000,feeRate:4});
  const box=f.q('[name="walletSbTest"]');
  box.checked=true;box.dispatchEvent(new f.dom.window.Event('change'));await settle();
  assert.equal(f.q('[data-wallet-sb-row="doge"]'),null);
});

test('account chains: address checks refuse every other chain, requests carry only what Rust takes',()=>{
  const real={trx:'TMVQGm1qAQYVdetCeGRRkTWYYrLXuHK2HC',xrp:'rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh',xlm:'GDRXE2BQUC3AZNPVFSCEZ76NJ3WWL25FYFK6RGZGIEKWE4SOOHSUJUJ7',ton:'EQCxE6mUtQJKFnGfaROTKOt1lZbDiiX1kCixRv7Nw2Id_sDs',near:'98793cd91a3f870fb126f66285808c7e094afcfc4eda8a970f6648cdf0dbd6de',atom:'cosmos19rl4cm2hmr8afy4kldpxz3fka4jguq0auqdal4',aptos:'0x07968dab936c1bad187c60ce4082f307d030d780e91e694ae03aef16aba73f30'};
  const others=[...Object.values(real),'0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045','bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu','DH5yaieqoZN36fDVciNyRueRGvGLR3mr7L','HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk','0:b113a994b5024a16719f69139328eb759596c38a25f59028b146fecdc3621dfe',''];
  for(const [chain,value] of Object.entries(real)){
    assert.ok(looksLikeAccountAddress(chain,value),chain);
    for(const other of others.filter(o=>o!==value))assert.ok(!looksLikeAccountAddress(chain,other),chain+' '+other);
  }
  assert.ok(!looksLikeAccountAddress('nope',real.trx));
  assert.ok(looksLikeAccountAddress('near','alice.near'));
  for(const bad of ['alice','alice.eth','Alice.near','.near','a..near','0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045','cosmos19rl4cm2hmr8afy4kldpxz3fka4jguq0auqdal5X','cosmos1'+'b'.repeat(38)])assert.ok(!looksLikeAccountAddress('atom',bad)||bad==='x',bad);
  assert.ok(!looksLikeAccountAddress('aptos','0x'+'ab'.repeat(20)));
  assert.ok(!looksLikeAccountAddress('near','0x'+'ab'.repeat(32)));
  assert.deepEqual(accountSendRequest('near',ACCOUNT_CHAINS.near.assets[1],'alice.near','5',''),{command:'wallet_near_send',args:{to:'alice.near',amount:'5',token:'USDC'}});
  assert.deepEqual(accountSendRequest('atom',ACCOUNT_CHAINS.atom.assets[0],real.atom,'9',' hi '),{command:'wallet_atom_send',args:{to:real.atom,amount:'9',memo:'hi'}});
  assert.deepEqual(accountSendRequest('aptos',ACCOUNT_CHAINS.aptos.assets[1],real.aptos,'3',''),{command:'wallet_aptos_send',args:{to:real.aptos,amount:'3',token:'USDC'}});
  const usdt=ACCOUNT_CHAINS.ton.assets[1],usdc=ACCOUNT_CHAINS.xlm.assets[1];
  assert.deepEqual(accountSendRequest('ton',usdt,real.ton,'1000000','memo 1'),{command:'wallet_ton_send',args:{to:real.ton,amount:'1000000',token:'USDT',comment:'memo 1'}});
  assert.deepEqual(accountSendRequest('xlm',usdc,real.xlm,'5',' 12345 '),{command:'wallet_xlm_send',args:{to:real.xlm,amount:'5',asset:'USDC',memo:'12345'}});
  assert.deepEqual(accountSendRequest('xrp',ACCOUNT_CHAINS.xrp.assets[0],real.xrp,'7','4294967295'),{command:'wallet_xrp_send',args:{to:real.xrp,amount:'7',tag:4294967295}});
  assert.equal(accountSendRequest('xrp',ACCOUNT_CHAINS.xrp.assets[0],real.xrp,'7','4294967296'),null);
  assert.equal(accountSendRequest('xrp',ACCOUNT_CHAINS.xrp.assets[0],real.xrp,'7','1e3'),null);
  assert.deepEqual(accountSendRequest('trx',ACCOUNT_CHAINS.trx.assets[0],real.trx,'7',''),{command:'wallet_tron_send',args:{to:real.trx,amount:'7'}});
});

test('NEAR/Cosmos/Aptos rows: balances show, send goes through the shared dialog path',async()=>{
  const f=fixture({developer:true,seed:{exists:true,backedUp:true}});await f.card.ready;await settle();
  assert.equal(f.q('[data-wallet-sb-row="near"]').textContent.includes('3'),true);
  await f.click(f.q('[data-wallet-sb-row="atom"] button[aria-label="受け取る"]'));
  assert.equal(f.q('.wallet-address').textContent,'cosmos19rl4cm2hmr8afy4kldpxz3fka4jguq0auqdal4');
  await f.click(f.q('[data-wallet-sb-row="atom"] button[aria-label="送る"]'));
  f.set(f.q('[name="walletSbTo"]'),'0x07968dab936c1bad187c60ce4082f307d030d780e91e694ae03aef16aba73f30');
  f.set(f.q('[name="walletSbAmount"]'),'1');
  await f.click(f.byText('確認して送る'));
  assert.equal(f.commands().includes('wallet_atom_send'),false);
  f.set(f.q('[name="walletSbTo"]'),'cosmos19rl4cm2hmr8afy4kldpxz3fka4jguq0auqdal4');
  f.set(f.q('[name="walletSbExtra"]'),'order 9');
  await f.click(f.byText('確認して送る'));
  assert.deepEqual(f.calls.find(c=>c.command==='wallet_atom_send').args,{to:'cosmos19rl4cm2hmr8afy4kldpxz3fka4jguq0auqdal4',amount:'1000000',memo:'order 9'});
  assert.equal(f.q('[data-wallet-sb-row="aptos"]'),null);
  assert.equal(f.commands().some(c=>c.startsWith('wallet_aptos')),false);
  await f.click(f.q('[data-wallet-sb-row="near-usdc"] button[aria-label="送る"]'));
  f.set(f.q('[name="walletSbTo"]'),'alice.near');
  f.set(f.q('[name="walletSbAmount"]'),'1');
  await f.click(f.byText('確認して送る'));
  assert.deepEqual(f.calls.find(c=>c.command==='wallet_near_send').args,{to:'alice.near',amount:'1000000',token:'USDC'});
});

test('Tron/XRP/Stellar/TON rows: receive, send with the extra field, and USDC trustline is its own action',async()=>{
  const f=fixture({developer:true,seed:{exists:true,backedUp:true}});await f.card.ready;await settle();
  await f.click(f.q('[data-wallet-sb-row="ton"] button[aria-label="受け取る"]'));
  assert.equal(f.q('.wallet-address').textContent,'UQCxE6mUtQJKFnGfaROTKOt1lZbDiiX1kCixRv7Nw2Id_pF5');
  assert.ok(f.q('.wallet-sb-qr svg'));
  await f.click(f.q('[data-wallet-sb-row="ton-usdt"] button[aria-label="送る"]'));
  f.set(f.q('[name="walletSbTo"]'),'EQCxE6mUtQJKFnGfaROTKOt1lZbDiiX1kCixRv7Nw2Id_sDs');
  f.set(f.q('[name="walletSbAmount"]'),'12.5');
  f.set(f.q('[name="walletSbExtra"]'),'order 7');
  await f.click(f.byText('確認して送る'));
  assert.deepEqual(f.calls.find(c=>c.command==='wallet_ton_send').args,{to:'EQCxE6mUtQJKFnGfaROTKOt1lZbDiiX1kCixRv7Nw2Id_sDs',amount:'12500000',token:'USDT',comment:'order 7'});
  // 別の網の宛先は、IPC の前に断る。
  await f.click(f.q('[data-wallet-sb-row="xrp"] button[aria-label="送る"]'));
  f.set(f.q('[name="walletSbTo"]'),'TMVQGm1qAQYVdetCeGRRkTWYYrLXuHK2HC');
  f.set(f.q('[name="walletSbAmount"]'),'1');
  await f.click(f.byText('確認して送る'));
  assert.equal(f.commands().includes('wallet_xrp_send'),false);
  f.set(f.q('[name="walletSbTo"]'),'rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh');
  f.set(f.q('[name="walletSbExtra"]'),'123');
  await f.click(f.byText('確認して送る'));
  assert.deepEqual(f.calls.find(c=>c.command==='wallet_xrp_send').args,{to:'rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh',amount:'1000000',tag:123});
  // トラストライン: USDC の行の「送る」は送金でなく、追加の操作。
  await f.click(f.q('[data-wallet-sb-row="xlm-usdc"] button[aria-label="送る"]'));
  assert.equal(f.q('[name="walletSbAmount"]'),null);
  assert.equal(f.commands().includes('wallet_xlm_add_trustline'),false);
  await f.click(f.byText('USDCを受け取れるようにする'));
  assert.equal(f.commands().filter(c=>c==='wallet_xlm_add_trustline').length,1);
  // テスト網では出さない。
  const box=f.q('[name="walletSbTest"]');
  box.checked=true;box.dispatchEvent(new f.dom.window.Event('change'));await settle();
  assert.equal(f.q('[data-wallet-sb-row="ton"]'),null);
});
