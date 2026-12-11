import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { createDeviceLink } from './dm-devices.mjs';
import { createDeviceView } from './dm-devices-view.mjs';
import { qrSvg } from './wallet-qr.mjs';

const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');
const tick = () => new Promise((done) => setImmediate(done));
const flush = async () => { for (let i = 0; i < 6; i += 1) await tick(); };
const OFFER = 'hub.dm.link.v1' + 'A'.repeat(300);
const KEY_A = 'a'.repeat(43), KEY_B = 'b'.repeat(43);

function native(overrides = {}) {
  const calls = [];
  const state = { linked: false, devices: [], status: { mailboxRole: 'none' } };
  const handlers = {};
  const invoke = async (command, args) => {
    calls.push([command, args]);
    if (overrides[command]) return overrides[command](args, state);
    switch (command) {
      case 'dm_devices': return { linked: state.linked, devices: structuredClone(state.devices) };
      case 'dm_status': return structuredClone(state.status);
      case 'dm_link_offer': return { offer: OFFER };
      case 'dm_mailbox_enable': return { offer: OFFER };
      case 'dm_link_code': return { code: '123456' };
      case 'dm_link_accept': state.linked = true; return {};
      case 'dm_link_begin': return { code: null, pending: true };
      case 'dm_link_confirm': state.devices.push({ deviceKey: KEY_B, addedAt: 1, mailbox: args.asMailbox }); return { deviceKey: KEY_B };
      case 'dm_link_deny': return null;
      case 'dm_device_remove': state.devices = state.devices.filter((d) => d.deviceKey !== args.deviceKey); return { removed: true };
      case 'dm_mailbox_disable': state.devices = state.devices.filter((d) => !d.mailbox); return {};
      default: throw new Error('unexpected ' + command);
    }
  };
  const listen = async (name, handler) => { handlers[name] = handler; return () => delete handlers[name]; };
  return { invoke, listen, calls, handlers, state };
}
const make = (overrides) => { const n = native(overrides); const l = createDeviceLink({ invoke: n.invoke, listen: n.listen }); return { n, l }; };

async function begun(l) { await l.begin(OFFER); await l.onLink({ what: 'code' }); }

test('new device: offer -> request event shows the six digits -> typing the primary code links this device', async () => {
  const { n, l } = make();
  await l.attach();
  assert.equal(await l.startOffer(false), true);
  assert.equal(l.snapshot().stage, 'offer');
  assert.equal(l.snapshot().offer, OFFER);
  assert.deepEqual(n.calls.find((c) => c[0] === 'dm_link_offer'), ['dm_link_offer', { asMailbox: false }]);
  await n.handlers['dm://link']({ what: 'request' });
  assert.equal(l.snapshot().stage, 'code');
  assert.equal(l.snapshot().code, '123456');
  assert.equal(await l.accept('12 34'), false, 'a short code is refused before any command');
  assert.equal(l.snapshot().error, 'link_code');
  assert.equal(n.calls.filter((c) => c[0] === 'dm_link_accept').length, 0);
  assert.equal(await l.accept('654321'), true);
  assert.deepEqual(n.calls.find((c) => c[0] === 'dm_link_accept'), ['dm_link_accept', { code: '654321' }]);
  assert.equal(l.snapshot().stage, 'done');
  assert.equal(l.snapshot().linked, true);
});

test('an offer that is not a link offer is refused without a command; a pasted offer on the primary needs the prefix and a size cap', async () => {
  const { n, l } = make();
  assert.equal(await l.begin('hello'), false);
  assert.equal(await l.begin('hub.dm.link.v1' + 'A'.repeat(3000)), false);
  assert.equal(l.snapshot().error, 'link_format');
  assert.equal(n.calls.filter((c) => c[0] === 'dm_link_begin').length, 0);
  assert.equal(await l.begin(`  ${OFFER}\n`), true);
  assert.deepEqual(n.calls.find((c) => c[0] === 'dm_link_begin'), ['dm_link_begin', { offer: OFFER }]);
  assert.equal(l.snapshot().stage, 'begin', 'no digits yet: the new device has not answered');
  assert.equal(l.snapshot().code, '');
  assert.equal(n.calls.filter((c) => c[0] === 'dm_link_code').length, 0, 'digits are read only after the link:code event');
  await l.onLink({ what: 'code' });
  assert.equal(n.calls.filter((c) => c[0] === 'dm_link_code').length, 1);
  assert.equal(l.snapshot().stage, 'confirm');
  assert.equal(l.snapshot().code, '123456');
});

test('new device: a request event without digits yet stays quiet; the code event then shows them', async () => {
  const { n, l } = make({ dm_link_code: async () => { throw 'link_not_ready'; } });
  await l.startOffer(false);
  await l.onLink({ what: 'request' });
  assert.equal(l.snapshot().stage, 'offer');
  assert.equal(l.snapshot().error, null);
  await l.onLink({ what: 'code' });
  assert.equal(l.snapshot().error, 'link_not_ready', 'a code event with no digits is a real failure');
});

test('primary: confirm sends the code, history choice and mailbox flag; unknown history falls back to none', async () => {
  const { n, l } = make();
  await begun(l);
  assert.equal(await l.confirm('12x456'), false);
  assert.equal(await l.confirm('123456', { history: 'everything', mailbox: true }), true);
  assert.deepEqual(n.calls.find((c) => c[0] === 'dm_link_confirm'), ['dm_link_confirm', { code: '123456', history: 'none', asMailbox: true }]);
  assert.equal(l.snapshot().stage, 'done');
  assert.equal(l.snapshot().devices.length, 1);
  assert.ok(l.snapshot().mailbox);
});

test('a wrong code from Rust stays on the screen as an error and does not claim success', async () => {
  const { l } = make({ dm_link_confirm: async () => { throw 'link_locked'; } });
  await begun(l);
  assert.equal(await l.confirm('111111'), false);
  assert.equal(l.snapshot().error, 'link_locked');
  assert.equal(l.snapshot().stage, 'confirm');
});

test('dm://link: denied ends the flow, linked finishes it, others just reload the list', async () => {
  const { n, l } = make();
  await l.attach();
  await l.startOffer(true);
  assert.ok(n.calls.some((c) => c[0] === 'dm_mailbox_enable'), 'mailbox offers go through dm_mailbox_enable');
  await n.handlers['dm://link']({ what: 'denied' });
  assert.equal(l.snapshot().stage, 'denied');
  assert.equal(l.snapshot().offer, '');
  await l.startOffer(false);
  n.state.linked = true;
  await n.handlers['dm://link']({ what: 'linked' });
  assert.equal(l.snapshot().stage, 'done');
  assert.equal(l.snapshot().linked, true);
  n.state.devices.push({ deviceKey: KEY_A, addedAt: 2, mailbox: false });
  await n.handlers['dm://link']({ what: 'added' });
  assert.equal(l.snapshot().devices.length, 1);
  await n.handlers['dm://link']({});
});

test('device remove only for listed devices; mailbox disable reloads', async () => {
  const { n, l } = make();
  n.state.devices = [{ deviceKey: KEY_A, addedAt: 1, mailbox: false }, { deviceKey: KEY_B, addedAt: 2, mailbox: true }];
  await l.load();
  assert.equal(await l.removeDevice('zzz'), false);
  assert.equal(await l.removeDevice(KEY_A), true);
  assert.equal(l.snapshot().devices.length, 1);
  await l.disableMailbox();
  assert.equal(l.snapshot().devices.length, 0);
  assert.ok(n.calls.some((c) => c[0] === 'dm_mailbox_disable'));
});

test('listener lifecycle and invalid construction', async () => {
  const { n, l } = make();
  await l.attach();
  assert.deepEqual(Object.keys(n.handlers), ['dm://link']);
  l.destroy();
  assert.deepEqual(Object.keys(n.handlers), []);
  assert.throws(() => createDeviceLink({}), /dm_link_invalid/);
});

// ---- view ----
function kit(t, { dir = 'ltr', qr = qrSvg } = {}) {
  const w = new JSDOM(`<!doctype html><html dir="${dir}"><body></body></html>`).window;
  t.after(() => w.close());
  const n = native();
  const holder = {};
  const view = createDeviceView(w.document, {
    onStartOffer: (m) => holder.l.startOffer(m), onBegin: (text) => holder.l.begin(text), onConfirm: (code, o) => holder.l.confirm(code, o), onAccept: (code) => holder.l.accept(code),
    onCancel: () => holder.l.cancel(), onDeny: () => holder.l.deny(), onRemove: (k) => holder.l.removeDevice(k), onDisableMailbox: () => holder.l.disableMailbox(), qrSvg: qr,
  });
  holder.l = createDeviceLink({ invoke: n.invoke, listen: n.listen, onChange: (snap) => view.update(snap) });
  w.document.body.append(view.root);
  return { w, n, l: holder.l, view, doc: w.document };
}

test('view: new-device flow shows the offer as text, the QR when it fits, the six digits and a numeric code entry', async (t) => {
  const { doc, l, n } = kit(t);
  await l.load();
  doc.querySelector('.dm-link-new').click();
  await flush();
  assert.equal(doc.querySelector('.dm-link-flow').dataset.stage, 'offer');
  assert.equal(doc.querySelector('.dm-offer-text').value, OFFER);
  assert.ok(doc.querySelector('.dm-qr svg'), 'a real link offer (hundreds of bytes) is drawn as a QR');
  assert.equal(doc.querySelector('[data-qr="none"]'), null, 'no placeholder when it fits');
  await l.onLink({ what: 'request' });
  assert.equal(doc.querySelector('[data-code]').dataset.code, '123456');
  const input = doc.querySelector('.dm-code-input');
  assert.equal(input.inputMode, 'numeric');
  assert.equal(input.dir, 'ltr');
  input.value = '65a4b3c2d1e0'; input.dispatchEvent(new doc.defaultView.Event('input'));
  assert.equal(input.value, '654321', 'non-digits are dropped and the length is capped');
  input.value = '654321'; input.dispatchEvent(new doc.defaultView.Event('input'));
  assert.equal(doc.querySelector('.dm-code-ok').disabled, false);
  doc.querySelector('.dm-code-form').dispatchEvent(new doc.defaultView.Event('submit', { cancelable: true }));
  await flush();
  assert.ok(n.calls.some((c) => c[0] === 'dm_link_accept' && c[1].code === '654321'));
});

test('view: an offer over 412 bytes keeps the placeholder and the pasted string', async (t) => {
  const huge = 'hub.dm.link.v1' + 'x'.repeat(500);
  const { doc, l } = kit(t);
  const n2 = native({ dm_link_offer: async () => ({ offer: huge }) });
  const holder = {};
  const view = createDeviceView(doc, { onStartOffer: (m) => holder.l.startOffer(m), onBegin() {}, onConfirm() {}, onAccept() {}, onCancel() {}, onDeny() {}, onRemove() {}, onDisableMailbox() {}, qrSvg });
  holder.l = createDeviceLink({ invoke: n2.invoke, onChange: (snap) => view.update(snap) });
  doc.body.append(view.root);
  await holder.l.startOffer(false);
  assert.ok(view.root.querySelector('[data-qr="none"]'));
  assert.equal(view.root.querySelector('.dm-qr svg'), null);
  assert.equal(view.root.querySelector('.dm-offer-text').value, huge);
  void l;
});

test('view: a short offer renders as a QR code through wallet-qr', async (t) => {
  const short = 'hub.dm.link.v1' + 'x'.repeat(40);
  const { doc, l } = kit(t);
  const n2 = native({ dm_link_offer: async () => ({ offer: short }) });
  const holder = {};
  const view = createDeviceView(doc, { onStartOffer: (m) => holder.l.startOffer(m), onBegin() {}, onConfirm() {}, onAccept() {}, onCancel() {}, onDeny() {}, onRemove() {}, onDisableMailbox() {}, qrSvg });
  holder.l = createDeviceLink({ invoke: n2.invoke, onChange: (snap) => view.update(snap) });
  doc.body.append(view.root);
  await holder.l.startOffer(false);
  assert.ok(view.root.querySelector('.dm-qr svg'));
  assert.equal(view.root.querySelector('[data-qr="none"]'), null);
  void l;
});

test('view: primary flow pastes the offer, shows its own six digits, then confirms with the history choice', async (t) => {
  const { doc, l, n } = kit(t);
  await l.load();
  doc.querySelector('.dm-link-add').click();
  const paste = doc.querySelector('.dm-paste-form');
  assert.ok(paste);
  paste.querySelector('textarea').value = OFFER;
  paste.dispatchEvent(new doc.defaultView.Event('submit', { cancelable: true }));
  await flush();
  assert.equal(doc.querySelector('.dm-link-flow').dataset.stage, 'begin');
  assert.ok(doc.querySelector('.dm-link-wait'), 'waiting for the new device: a clock, no digits yet');
  assert.equal(doc.querySelector('[data-code]'), null);
  await l.onLink({ what: 'code' });
  assert.equal(doc.querySelector('[data-code]').dataset.code, '123456');
  assert.equal(doc.querySelectorAll('.dm-history-item').length, 4);
  doc.querySelector('.dm-history-item input[value="week"]').click();
  doc.querySelector('.dm-mailbox-toggle input').click();
  const input = doc.querySelector('.dm-code-input');
  input.value = '123456'; input.dispatchEvent(new doc.defaultView.Event('input'));
  doc.querySelector('.dm-code-form').dispatchEvent(new doc.defaultView.Event('submit', { cancelable: true }));
  await flush();
  assert.deepEqual(n.calls.find((c) => c[0] === 'dm_link_confirm'), ['dm_link_confirm', { code: '123456', history: 'week', asMailbox: true }]);
  assert.equal(doc.querySelectorAll('.dm-device-row[data-device-key]').length, 1);
  assert.ok(doc.querySelector('.dm-device-row[data-mailbox]'));
  doc.querySelector('.dm-device-remove').click();
  await flush();
  assert.equal(doc.querySelectorAll('.dm-device-row[data-device-key]').length, 0);
});

test('view: the mailbox switch turns off through dm_mailbox_disable; a linked device cannot flip it unless it is the mailbox', async (t) => {
  const { doc, l, n } = kit(t);
  n.state.devices = [{ deviceKey: KEY_B, addedAt: 1, mailbox: true }];
  await l.load();
  const toggle = doc.querySelector('.dm-mailbox-toggle input');
  assert.equal(toggle.checked, true);
  toggle.checked = false; toggle.dispatchEvent(new doc.defaultView.Event('change'));
  await flush();
  assert.ok(n.calls.some((c) => c[0] === 'dm_mailbox_disable'));
  n.state.linked = true;
  await l.load();
  assert.equal(doc.querySelector('.dm-mailbox-toggle input').disabled, true);
  assert.equal(doc.querySelector('.dm-link-add'), null, 'a linked device cannot add devices');
  assert.equal(doc.querySelector('.dm-device-remove'), null);
});

test('view: errors are short coded notices; the empty device list is a symbol only; RTL renders the same', async (t) => {
  const { doc, l } = kit(t, { dir: 'rtl' });
  await l.begin('nope');
  assert.equal(doc.querySelector('.dm-notice').dataset.dmError, 'link_format');
  assert.ok(doc.querySelector('.dm-notice svg'));
  assert.ok(doc.querySelector('[data-dm-empty]'));
  assert.equal(doc.querySelector('[data-dm-empty]').textContent.trim(), '');
  assert.equal(doc.documentElement.dir, 'rtl');
});

test('view: digits typed for the code survive a repaint on the same step and are cleared on the next', async (t) => {
  const { doc, l } = kit(t);
  await begun(l);
  const input = doc.querySelector('.dm-code-input');
  input.value = '123'; input.dispatchEvent(new doc.defaultView.Event('input'));
  await l.load();
  assert.equal(doc.querySelector('.dm-code-input').value, '123');
  assert.equal(doc.querySelector('.dm-code-ok').disabled, true);
  await l.confirm('123456');
  await l.load();
  assert.equal(doc.querySelector('.dm-code-input'), null, 'the code step is over');
});
