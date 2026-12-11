import {test} from 'node:test';
import assert from 'node:assert/strict';
import {JSDOM} from 'jsdom';
import {readFileSync} from 'node:fs';
import {remoteParticipationControl} from './remote-participation.mjs';

const settle = async () => { for (let i = 0; i < 6; i += 1) await new Promise((resolve) => setTimeout(resolve, 0)); };

function harness(handler, confirmEnable = () => true) {
  const dom = new JSDOM('');
  const calls = [];
  const control = remoteParticipationControl({
    document: dom.window.document, communityId: 'c1', confirmEnable, icon: () => '<svg></svg>',
    invoke: async (name, args) => { calls.push({ name, args: structuredClone(args) }); return handler(name, args); },
  });
  dom.window.document.body.append(control.root);
  return { dom, calls, control };
}

test('stays hidden when the Hub refuses (not an owner or moderator): fails closed', async () => {
  const { dom, control } = harness(() => { throw new Error('403'); });
  await control.refresh();
  assert.equal(control.root.hidden, true);
  dom.window.close();
});

test('shows off by default, asks before turning on, and sends one boolean through the closed verb', async () => {
  let enabled = false;
  const { dom, calls, control } = harness((name, args) => {
    if (args.action) { enabled = args.options.enabled; return {}; }
    return { enabled, members: { active: 2, pending: 1 }, held: 0 };
  });
  await control.refresh();
  assert.equal(control.root.hidden, false);
  assert.match(control.button.textContent, /他のハブからの参加 オフ/);
  control.button.click();
  await settle();
  const set = calls.find((c) => c.args.action);
  assert.deepEqual(set, { name: 'hub_client_action', args: { action: 'community_remote_participation_set', target: 'c1', options: { enabled: true } } });
  assert.match(control.button.textContent, /オン/);
  assert.match(control.status.textContent, /参加中 2 ・ 承認待ち 1/);
  dom.window.close();
});

test('declining the confirmation sends nothing; a rejected change shows the error', async () => {
  const declined = harness(() => ({ enabled: false, members: {}, held: 0 }), () => false);
  await declined.control.refresh();
  declined.control.button.click();
  await settle();
  assert.equal(declined.calls.filter((c) => c.args.action).length, 0);
  declined.dom.window.close();

  const failing = harness((name, args) => { if (args.action) throw new Error('連合のサービスにつなげないため、オンにできません。'); return { enabled: false, members: {}, held: 0 }; });
  await failing.control.refresh();
  failing.control.button.click();
  await settle();
  assert.match(failing.control.status.textContent, /オンにできません/);
  assert.match(failing.control.button.textContent, /オフ/);
  failing.dom.window.close();
});

test('the community menu offers it to managers only', () => {
  const source = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
  assert.match(source, /if\(data\.canManage\)menuAction\("他のハブ"[\s\S]{0,400}remoteParticipationControl\(/);
});
