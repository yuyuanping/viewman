import test from 'node:test';
import assert from 'node:assert/strict';
import { loadVolume, VOLUME_KEY } from './playerSettings.ts';

const values = new Map();
Object.defineProperty(globalThis, 'localStorage', {
  configurable: true,
  value: {
    getItem: key => values.get(key) ?? null,
    setItem: (key, value) => values.set(key, String(value)),
  },
});

test('volume defaults to full and accepts only values from 0 to 1', () => {
  assert.equal(loadVolume(), 1);
  values.set(VOLUME_KEY, '0.35');
  assert.equal(loadVolume(), 0.35);
  values.set(VOLUME_KEY, '1.2');
  assert.equal(loadVolume(), 1);
  values.set(VOLUME_KEY, 'not-a-number');
  assert.equal(loadVolume(), 1);
});
