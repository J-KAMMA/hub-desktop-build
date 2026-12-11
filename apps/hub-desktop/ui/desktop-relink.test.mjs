import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { isReadAccessDenied } from './hub-read-recovery.mjs';

// 「Desktopを接続」：Account には登録済みでも Hub がこの端末を知らないとき、つなぎ直す道があること。
// Windows で取り出すと改行が CRLF になる。区切りは \n で探すので揃えてから読む。
const source = readFileSync(new URL('./app.js', import.meta.url), 'utf8').replace(/\r\n/g, '\n');
const cut = (name) => { const start = source.indexOf(name), end = source.indexOf('\n}\n', start) + 3; assert.ok(start >= 0 && end > start, name); return source.slice(start, end); };
function harness({ state = 'registered', timeline = 'ok', confirm = true, windowFails = false } = {}) {
  const calls = [], opened = [];
  const invoke = async (name, args) => {
    calls.push(name);
    if (name === 'hub_detail') { if (timeline === 'ok') return { items: [] }; throw new Error(timeline); }
    if (name === 'logout_desktop_account') return {};
    if (name === 'begin_desktop_account') return { state: 'pending', approvalUrl: 'http://localhost:3020/v2/account/desktop?request=r1', userCode: '1234' };
    if (name === 'open_account_approval') { if (windowFails) throw new Error('account_approval_window_unavailable'); opened.push('in-app'); return {}; }
    if (name === 'browser_open_hub') { opened.push(args.url); return {}; }
    if (name === 'open_external') { opened.push('os:' + args.url); return {}; }
    return {};
  };
  const window = { confirm: (text) => { calls.push('confirm:' + text.slice(0, 12)); return confirm; } };
  const accountNeeded = (error) => isReadAccessDenied(error) || String(error?.message ?? error).includes('ハブが 401 を返しています');
  const run = new Function('accountNeeded', 'invoke', 'window', 'desktopAccount', 'loadFeed', 'refreshDesktopAccount', 'watchDesktopApproval',
    `${cut('async function desktopLinkMissing() {')}\n${cut('async function connectDesktopAccount() {')}\nreturn connectDesktopAccount;`)(
    accountNeeded, invoke, window, { state }, async () => { calls.push('loadFeed'); }, async () => { calls.push('refresh'); }, async () => { calls.push('watch'); });
  return { run, calls, opened };
}

test('registered and the Hub knows the device: nothing to redo, the feed just reloads', async () => {
  const f = harness();
  await f.run();
  assert.deepEqual(f.calls, ['hub_detail', 'loadFeed']);
});

test('registered but the Hub rejects the device: confirm, drop the key, start a new approval and open it', async () => {
  const f = harness({ timeline: 'desktop_not_connected' });
  await f.run();
  assert.deepEqual(f.calls.filter((name) => !name.startsWith('confirm')), ['hub_detail', 'logout_desktop_account', 'begin_desktop_account', 'refresh', 'open_account_approval', 'watch']);
  assert.equal(f.calls.filter((name) => name.startsWith('confirm')).length, 1, 'only the confirm to redo; no window asking to copy a code');
  assert.deepEqual(f.opened, ['in-app'], 'the approval opens inside the app, not in the outside browser');
});

test('when the approval cannot open directly, it falls back to a Hub tab in the app, never the OS browser', async () => {
  const f = harness({ timeline: 'desktop_not_connected', windowFails: true });
  await f.run();
  assert.deepEqual(f.opened, ['http://localhost:3020/v2/account/desktop?request=r1']);
  assert.ok(f.calls.includes('watch'), 'the wait for the connection starts either way');
});

test('declining the redo keeps the key', async () => {
  const f = harness({ timeline: 'desktop_not_connected', confirm: false });
  await f.run();
  assert.ok(!f.calls.includes('logout_desktop_account'));
  assert.deepEqual(f.opened, []);
});

test('another failure (the Hub is down) is not treated as a missing link', async () => {
  const f = harness({ timeline: 'hub_unreachable' });
  await f.run();
  assert.deepEqual(f.calls, ['hub_detail', 'loadFeed']);
});

test('the message the Hub client actually returns for a rejected device (ハブが 401 を返しています) starts the redo', async () => {
  // 入れてある版を実物で測ったら、読み出しはこの文で返っていた（2026-11-11）。
  const f = harness({ timeline: 'ハブが 401 を返しています' });
  await f.run();
  assert.ok(f.calls.includes('logout_desktop_account'));
  assert.ok(source.includes('const accountNeeded = (error) => isReadAccessDenied(error) || String(error?.message ?? error).includes("ハブが 401 を返しています");'));
  assert.equal(isReadAccessDenied(new Error('ハブが 401 を返しています')), false, 'other Hubs keep their own 401 handling');
});

test('an approval that is already pending just opens the approval again: no window to copy a code from', async () => {
  // 2026-11-12 所有者「デスクトップ側にコードでない、そもそもこんなことしなくて済むようにしてほしい」「アプリの中で済ませる方にして」。
  const calls = [];
  const pending = { state: 'pending', approvalUrl: 'http://localhost:3020/v2/account/desktop?request=r1#port=50123', userCode: '1234' };
  const run = new Function('invoke', 'window', 'desktopAccount', 'watchDesktopApproval', `${cut('async function connectDesktopAccount() {')}\nreturn connectDesktopAccount;`)(
    async (name) => { calls.push(name); return {}; }, { confirm: () => { calls.push('confirm'); return true; } }, pending, async () => { calls.push('watch'); });
  await run();
  assert.deepEqual(calls, ['open_account_approval', 'watch']);
});

function watcher({ statuses, linkedAfter = 0 }) {
  const calls = []; let reads = 0;
  const run = new Function('invoke', 'refreshDesktopAccount', 'desktopLinkMissing', 'loadFeed', 'setTimeout',
    `${cut('let desktopApprovalWatch = 0;')}\nreturn watchDesktopApproval;`.replace('let desktopApprovalWatch = 0;\n}\n', 'let desktopApprovalWatch = 0;\n') )(
    async (name) => { calls.push(name); return {}; },
    async () => { calls.push('poll'); return statuses.length > 1 ? statuses.shift() : statuses[0]; },
    async () => { reads += 1; return reads <= linkedAfter; },
    async () => { calls.push('loadFeed'); },
    (resolve) => { resolve(); });
  return { run, calls };
}

test('the approval window closes only after the Hub link exists, not on the Account registration alone', async () => {
  const f = watcher({ statuses: [{ state: 'pending' }, { state: 'registered' }], linkedAfter: 2 });
  await f.run();
  assert.deepEqual(f.calls, ['poll', 'poll', 'poll', 'poll', 'close_account_approval', 'loadFeed']);
});

test('an expired approval stops the wait without touching the window or the feed', async () => {
  const f = watcher({ statuses: [{ state: 'pending' }, { state: 'expired' }] });
  await f.run();
  assert.deepEqual(f.calls, ['poll', 'poll']);
});
