import test from 'node:test';
import assert from 'node:assert/strict';
import { aiConnectionState, sendBlockReason, NO_CONNECTION_TEXT } from './ai-connection-state.mjs';

const fallback = { models: ['ollama/qwen2.5:3b'], default: 'ollama/qwen2.5:3b', defaultSource: 'fallback', ready: [] };
test('fallback with nothing installed or connected is missing', () => {
  assert.deepEqual(aiConnectionState({ catalog: fallback }), { missing: true });
  assert.equal(sendBlockReason({ missing: true }), NO_CONNECTION_TEXT);
  assert.equal(sendBlockReason({ missing: false }), '');
});
test('any usable source clears it', () => {
  for (const defaultSource of ['env', 'byok', 'local']) assert.equal(aiConnectionState({ catalog: { ...fallback, defaultSource } }).missing, false);
  assert.equal(aiConnectionState({ catalog: { ...fallback, ready: ['byok:a/m'] } }).missing, false);
  assert.equal(aiConnectionState({ catalog: { ...fallback, ready: new Set(['cli:x/default']) } }).missing, false);
  assert.equal(aiConnectionState({ catalog: fallback, marketCount: 2 }).missing, false);
  assert.equal(aiConnectionState({ catalog: fallback, codexAvailable: true }).missing, false);
});
test('unknown state never blocks', () => {
  assert.equal(aiConnectionState({}).missing, false);
  assert.equal(aiConnectionState({ catalog: null }).missing, false);
  const { ready, ...noReady } = fallback;
  assert.equal(aiConnectionState({ catalog: noReady }).missing, false);
  assert.equal(aiConnectionState({ catalog: { ...fallback, defaultSource: null } }).missing, false);
});
