import { test } from 'node:test';
import assert from 'node:assert/strict';
import { resolveSellerProfileId } from './p2p-seller-dm.mjs';

const OWN = 'https://own.example/users/me';
const ACTOR = 'https://other.example/users/maki';
const remote = (actorUrl, id = 'p-remote') => ({ isRemote: true, profile: { id, handle: 'maki@other.example', actorUrl } });
const make = (answer) => { const calls = []; return { calls, invoke: async (name, args) => { calls.push([name, args]); if (typeof answer === 'function') return answer(args); return answer; } }; };
const unresolved = (promise) => assert.rejects(promise, /^Error: p2p_dm_unresolved$/);

test('a remote seller is taken only when the Hub returns the same full actor URL', async () => {
  const h = make(remote(ACTOR));
  assert.equal(await resolveSellerProfileId({ actor: ACTOR, ownActor: OWN, invoke: h.invoke }), 'p-remote');
  assert.deepEqual(h.calls, [['hub_detail', { name: 'profile', ids: ['maki@other.example'] }]]);
  assert.equal(await resolveSellerProfileId({ actor: ACTOR, ownActor: OWN, invoke: make(remote(`${ACTOR}/`)).invoke }), 'p-remote', 'a trailing slash is the same URL');
});

test('a handle that collides with another Hub actor, or a profile without a URL, is not taken', async () => {
  await unresolved(resolveSellerProfileId({ actor: ACTOR, ownActor: OWN, invoke: make(remote('https://other.example/ap/maki')).invoke }));
  await unresolved(resolveSellerProfileId({ actor: ACTOR, ownActor: OWN, invoke: make(remote('https://elsewhere.example/users/maki')).invoke }));
  await unresolved(resolveSellerProfileId({ actor: ACTOR, ownActor: OWN, invoke: make({ isRemote: true, profile: { id: 'p', handle: 'maki@other.example' } }).invoke }));
  await unresolved(resolveSellerProfileId({ actor: ACTOR, ownActor: OWN, invoke: make({ isRemote: false, profile: { id: 'p-local', actorUrl: ACTOR } }).invoke }));
});

test('not found, errors and unusable actor URLs resolve to nothing', async () => {
  await unresolved(resolveSellerProfileId({ actor: ACTOR, ownActor: OWN, invoke: make(null).invoke }));
  await unresolved(resolveSellerProfileId({ actor: ACTOR, ownActor: OWN, invoke: async () => { throw new Error('404'); } }));
  const h = make(remote(ACTOR));
  for (const bad of ['', 'not a url', 'javascript:alert(1)', 'https://other.example/']) await unresolved(resolveSellerProfileId({ actor: bad, ownActor: OWN, invoke: h.invoke }));
  assert.equal(h.calls.length, 0, 'no lookup for an unusable actor');
});

test('a seller on the own Hub is looked up by the local name and must not be a remote shadow', async () => {
  const same = 'https://own.example/users/aki';
  const h = make({ isRemote: false, profile: { id: 'p-local', handle: 'aki' } });
  assert.equal(await resolveSellerProfileId({ actor: same, ownActor: OWN, invoke: h.invoke }), 'p-local');
  assert.deepEqual(h.calls[0][1].ids, ['aki']);
  await unresolved(resolveSellerProfileId({ actor: same, ownActor: OWN, invoke: make({ isRemote: true, profile: { id: 'x' } }).invoke }));
});
