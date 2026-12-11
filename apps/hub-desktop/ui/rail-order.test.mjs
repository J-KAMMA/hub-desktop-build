import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import * as panels from './rail-panels.mjs';
const {JSDOM}=createRequire(new URL('../../../package.json',import.meta.url))('jsdom');
const html=readFileSync(new URL('./index.html',import.meta.url),'utf8');
const app=readFileSync(new URL('./app.js',import.meta.url),'utf8');
const RAIL_VIEWS=JSON.parse(app.match(/const RAIL_VIEWS = (\[.*?\]);/)[1]);
const doc=new JSDOM(html).window.document;
const dom=t=>{const w=new JSDOM('<!doctype html><body></body>').window;t.after(()=>w.close());return w.document;};

test('rail marks: notifications, messages, timeline, music, video on top; browser, AI, wallet in the bottom group (calls has no mark yet)',()=>{
 const order=[...doc.querySelectorAll('.rail-marks .rail-view-button')].map(b=>b.dataset.railView).filter(v=>v!=='search');
 assert.deepEqual(order,['notifications','messages','posts','music','video','browser','ai','wallet']);
 assert.equal(doc.querySelector('.rail-marks .rail-view-button[data-rail-view="posts"]').getAttribute('aria-label'),'タイムライン');
 assert.ok(doc.querySelector('.rail-mark--bottom[data-rail-view="browser"]'),'the bottom group starts at the browser mark');
 const all=[...doc.querySelectorAll('.rail-marks .rail-view-button')].map(b=>b.dataset.railView);
 assert.ok(all.indexOf('browser')>all.indexOf('video'),'browser, AI and wallet come after the top group');
 assert.equal(doc.querySelectorAll('.rail-mark--bottom').length,1);
 assert.ok(!doc.querySelector('[data-rail-view="calls"]'),'no calls panel until a calls feature exists');
 assert.match(html,/通話: 通話の機能がまだ無い/);
 for(const button of doc.querySelectorAll('.rail-marks .rail-mark'))assert.ok(button.getAttribute('aria-label'),'every mark has an aria-label');
});

test('every rail mark has a panel and app.js knows it',()=>{
 for(const button of doc.querySelectorAll('.rail-marks .rail-view-button')){
  const name=button.dataset.railView;
  assert.ok(doc.querySelector(`section.rail-view[data-rail-view="${name}"]`),`panel ${name}`);
  assert.ok(RAIL_VIEWS.includes(name),`RAIL_VIEWS has ${name}`);
 }
});

test('messages rail holds the device DM list only: no mail panel, no mail invoke',()=>{
 assert.ok(doc.querySelector('[data-rail-view="messages"] #rail-messages'));
 assert.equal(doc.querySelector('#rail-mail'),null);
 assert.equal(doc.querySelector('#rail-messages-tabs'),null);
 assert.match(app,/invoke\("dm_conversations"\)/);
 assert.doesNotMatch(app,/mail_[a-z]/);
});

test('dm rows: requests first with a mark, blocked hidden, unread count, empty state',t=>{
 const document=dom(t),opened=[];
 const rows=panels.railDmRows(document,[
  {peerKey:'k1',displayName:'あおい',lastText:'やあ',lastAt:'2026-12-07T10:00:00Z',unread:2,state:'ok'},
  {peerKey:'k2',handle:'stranger',lastText:'はじめまして',lastAt:'2026-12-07T09:00:00Z',unread:1,state:'request'},
  {peerKey:'k3',displayName:'x',state:'blocked'},{lastText:'no key'}],{relTime:()=>'1時間前',onOpen:(row,el)=>opened.push([row.peerKey,el])});
 assert.equal(rows.length,2);
 assert.equal(rows[0].querySelector('strong').textContent,'stranger');
 assert.ok('request' in rows[0].dataset);
 assert.equal(rows[1].querySelector('strong').textContent,'あおい');
 assert.equal(rows[1].querySelector('.rail-item-text').textContent,'やあ');
 rows[1].click();assert.equal(opened[0][0],'k1');assert.equal(opened[0][1],rows[1]);
 assert.equal(panels.railDmRows(document,[],{relTime(){return '';},onOpen(){}})[0].classList.contains('rail-empty'),true);
});
