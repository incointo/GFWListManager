import assert from 'node:assert/strict';
import test from 'node:test';
import { classifyQuickEntries } from '../entry-preview.ts';

test('quick add distinguishes duplicates and covered child domains from additions', () => {
  const saved = [{host:'example.org', matchKind:'suffix'}];
  const candidates = [
    {host:'example.org', matchKind:'suffix'},
    {host:'api.example.org', matchKind:'exact'},
    {host:'notexample.org', matchKind:'exact'},
    {host:'api.example.net', matchKind:'exact'},
    {host:'example.net', matchKind:'suffix'},
  ];
  assert.deepEqual(classifyQuickEntries(saved, candidates).map(({ duplicate, covered }) =>
    [duplicate, covered]), [
      [true, undefined], [false, 'example.org'], [false, undefined],
      [false, 'example.net'], [false, undefined],
    ]);
});
