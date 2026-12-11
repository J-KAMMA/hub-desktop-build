import {missingFilePreview} from './pi-work.mjs';
import {purchaseProposal} from './ai-purchase-handoff.mjs';

// 確認（承認）は流れの中の1行。1行目＝盾の記号＋「確認待ち」・断る・許す。2行目＝対象を等幅で全文。
// 「全部を許す」選択は作らない（Hub の決まり）。1件ずつ、表示した内容に対してだけ許す。
const SVG_NS = 'http://www.w3.org/2000/svg';
export const APPROVAL_LABEL = '確認待ち';
export const APPROVAL_DENY = '断る';
export const APPROVAL_ALLOW = '許す';

/// Changed-line counts (lines present on one side only, order ignored); enough for a one-line summary.
const BROWSER_ACTIONS = { open: '開く', read: '読む', click: '押す', type: '入力' };
const oneLine = (value, max) => typeof value === 'string' ? value.replace(/[\u0000-\u001f\u007f-\u009f]/g, ' ').replace(/\s+/g, ' ').trim().slice(0, max) : '';
/// 承認の補足1行。ブラウザの操作は「origin · 操作 · 名前」（URL は tooltip）、下書きは題。それ以外は出さない。
export function approvalDetailLine(detail) {
  if (detail === null || typeof detail !== 'object') return null;
  if (detail.kind === 'browser') {
    const action = typeof detail.action === 'string' ? BROWSER_ACTIONS[detail.action] ?? oneLine(detail.action, 20) : '';
    const parts = [oneLine(detail.origin, 80), action, oneLine(detail.label, 80)].filter(Boolean);
    return parts.length ? { text: parts.join(' · '), title: oneLine(detail.url, 500) } : null;
  }
  if (detail.kind === 'draft') { const title = oneLine(detail.title, 120); return title ? { text: title, title: '' } : null; }
  return null;
}

export function lineDelta(before, after) {
  const lines = value => typeof value === 'string' && value !== '' ? value.split('\n') : [];
  const left = new Map();
  for (const line of lines(before)) left.set(line, (left.get(line) ?? 0) + 1);
  let added = 0;
  for (const line of lines(after)) { const n = left.get(line) ?? 0; if (n > 0) left.set(line, n - 1); else added++; }
  let removed = 0;
  for (const n of left.values()) removed += n;
  return {added, removed};
}

export function renderPiApproval({document,run,action,busy=false,onDecide,position=null}) {
  const runId=run.id,actionId=action.id,missing=missingFilePreview(action);
  const node=(tag,text,className='')=>{const value=document.createElement(tag);value.className=className;if(text!=null)value.textContent=text;return value;};
  const root=node('div',null,'piw-approval'),line=node('div',null,'piw-approval-line'),text=node('div',null,'piw-approval-text'),body=node('div',null,'piw-approval-body');
  if(['hub_exec','hub_http','hub_web_search','codex_command','claude_command'].includes(action.tool))root.dataset.kind='command';
  root.setAttribute('role','group');root.setAttribute('aria-label',`${APPROVAL_LABEL}: ${action.tool??'tool'}`);
  const label=node('span',null,'piw-approval-label');label.title=`モデル: ${run.model??''} · 作業フォルダ: ${run.workspace??''}`;
  const shield=document.createElementNS(SVG_NS,'svg');shield.setAttribute('viewBox','0 0 24 24');shield.setAttribute('aria-hidden','true');shield.setAttribute('class','ic');
  const shape=document.createElementNS(SVG_NS,'path');shape.setAttribute('d','M12 3 5 6v5c0 4.5 3 8 7 10 4-2 7-5.5 7-10V6l-7-3Z');shield.append(shape);
  label.append(shield,node('span',APPROVAL_LABEL));
  line.append(label,node('span',action.tool??'tool','piw-approval-tool'));
  if(position&&position.total>1) {
    const nav=node('span',null,'piw-approval-nav');nav.append(node('span',`${position.index+1}/${position.total}`,'piw-approval-count'));
    for(const [name,step] of [['前へ',-1],['次へ',1]]) {
      const button=node('button',name,'ghost');button.type='button';button.disabled=position.index+step<0||position.index+step>=position.total;
      button.onclick=()=>{if(!button.disabled)position.onNav?.(step);};nav.append(button);
    }
    line.append(nav);
  }
  const pay=action.tool==='hub_pay';
  const actions=node('div',null,'actions');
  for(const [name,approve] of [[APPROVAL_DENY,false],[pay?'購入画面を開く':APPROVAL_ALLOW,true]]) {
    const button=node('button',name,approve?'approve':'deny');button.type='button';button.disabled=Boolean(busy)||(approve&&(missing||(pay&&!purchaseProposal(action))));
    button.onclick=()=>{if(!button.disabled)return onDecide(runId,actionId,approve);};actions.append(button);
  }
  line.append(actions);
  text.append(node('strong',action.summary??'操作の確認待ち','piw-approval-target'));
  const line2=approvalDetailLine(action.detail);
  if(line2){const p=node('p',line2.text,'meta piw-approval-detail');if(line2.title)p.title=line2.title;text.append(p);}
  if(missing)text.append(node('p','変更内容が届いていないため許せません。Desktop Runtimeを更新してください。','meta'));
  else if(['hub_write','hub_edit'].includes(action.tool)) {
    const delta=lineDelta(action.detail.before,action.detail.after);
    const preview=node('details');preview.dataset.detailKey=`approval:${actionId}`;preview.open=true;preview.append(node('summary',`${action.detail.path} +${delta.added} −${delta.removed}`));
    for(const [name,value] of [['変更前',action.detail.before],['変更後',action.detail.after]]) {
      const content=node('pre',value,'dev-output');content.setAttribute('aria-label',`許す変更の${name}`);preview.append(node('p',name),content);
    }
    text.append(preview);
  }
  else if(['codex_command','codex_file_change','claude_command','claude_file_change'].includes(action.tool)&&typeof action.detail?.text==='string'&&action.detail.text) {
    const preview=node('details');preview.dataset.detailKey=`approval:${actionId}`;preview.open=true;
    preview.append(node('summary',['codex_command','claude_command'].includes(action.tool)?'実行するコマンド':'変更の内容'),node('pre',action.detail.text,'dev-output'));
    text.append(preview);
  }
  if(pay) {
    const proposal=purchaseProposal(action),note=String(action.summary??'').split(' — ').slice(1).join(' — ');
    const facts=node('dl',null,'piw-purchase');
    for(const [name,value] of [['商品ID',proposal?.productId],['数量',proposal&&String(proposal.quantity)],['AIのメモ',note],['商品名',typeof action.detail?.title==='string'?action.detail.title:''],['価格',typeof action.detail?.price==='string'?action.detail.price:'']])
      if(value)facts.append(node('dt',name),node('dd',value));
    text.append(facts,node('p',proposal?'これは購入の提案です。購入画面を開くだけで、支払いや署名は行いません。内容を確認して、購入するかどうかはご自身で決めます。':'購入提案の内容が正しくないため、開けません。断ってください。','meta'));
  }
  body.append(text);root.append(line,body);return root;
}
