import assert from 'node:assert/strict';
import test from 'node:test';
import { coveringSuffix, diffEntries, rebaseDraft, sameSource, stageEntries, stageImport } from '../main.ts';

const exact = (host) => ({ host, matchKind: 'exact' });
const suffix = (host) => ({ host, matchKind: 'suffix' });

test('changing a match kind removes the old rule and adds the new rule', () => {
  assert.deepEqual(diffEntries([exact('example.com')], [suffix('example.com')]), {
    added: [suffix('example.com')],
    removed: [exact('example.com')],
  });
});

test('a suffix covers the same host in exact mode and true subdomains only', () => {
  const suffixes = new Set(['example.com', 'docs.example.com']);
  assert.equal(coveringSuffix(exact('example.com'), suffixes), 'example.com');
  assert.equal(coveringSuffix(exact('api.docs.example.com'), suffixes), 'docs.example.com');
  assert.equal(coveringSuffix(suffix('docs.example.com'), suffixes), 'example.com');
  assert.equal(coveringSuffix(exact('notexample.com'), suffixes), undefined);
});

test('a duplicate of another row does not discard the row being edited', () => {
  const original = exact('docs.example.com');
  const duplicate = suffix('example.com');
  assert.deepEqual(stageEntries([original, duplicate], [duplicate], original), {
    entries: [original, duplicate],
    added: [],
    duplicates: [duplicate],
  });
});

test('rebasing applies the local delta while retaining unrelated latest edits', () => {
  const base = [exact('drop.example.com'), exact('removed-elsewhere.example.com')];
  const latest = [exact('drop.example.com'), suffix('remote.example.com')];
  const draft = [exact('removed-elsewhere.example.com'), exact('local.example.com')];
  assert.deepEqual(rebaseDraft(base, latest, draft), [
    exact('local.example.com'),
    suffix('remote.example.com'),
  ]);
});

test('drafts only rebase when the full target reference matches', () => {
  const snapshot = (targetRule, extra = {}) => ({
    entries: [], revision: 'revision', canRestore: false,
    connection: {
      folder: 'v2rayN', profileId: 'gfw', profileName: 'GFW', databasePath: 'v2rayN.db',
      active: true, canWrite: true, runtimeStatus: 'current',
      targetRule, targetRuleIndex: 0, targetRuleLabel: 'personal', targetRulePosition: 'before',
      needsTargetSelection: !targetRule, candidates: [], preservedPatternCount: 0, otherImportableCount: 0,
      ...extra,
    },
  });
  const bound = snapshot({ kind: 'byId', value: 'first' });
  assert.equal(sameSource(bound, snapshot({ kind: 'byId', value: 'first' }, { targetRuleIndex: 1 })), true);
  assert.equal(sameSource(bound, snapshot({ kind: 'byId', value: 'second' })), false);
  assert.equal(sameSource(bound, snapshot({ kind: 'byIndex', value: 0 })), false);
  assert.equal(sameSource(snapshot({ kind: 'byIndex', value: 0 }), snapshot({ kind: 'byIndex', value: 1 })), false);
  const index = { kind: 'byIndex', value: 0 };
  const indexed = snapshot(index, { targetRuleGuard: 'original-row' });
  assert.equal(sameSource(indexed, snapshot(index, { targetRuleGuard: 'original-row' })), true);
  assert.equal(sameSource(indexed, snapshot(index, { targetRuleGuard: 'different-row' })), false);
  assert.equal(sameSource(indexed, snapshot(index, { targetRuleGuard: null })), false);
  assert.equal(sameSource(snapshot({ kind: 'createManaged' }), snapshot({ kind: 'createManaged' })), true);
  assert.equal(sameSource(snapshot(null), snapshot({ kind: 'createManaged' })), false);
  assert.equal(sameSource(bound, snapshot({ kind: 'byId', value: 'first' }, { profileId: 'other' })), false);
  assert.equal(sameSource({ connection: null }, { connection: null }), true);
});

test('copy import stages only selected rows and reports duplicates and skips', () => {
  const draft = [suffix('example.com')];
  const rules = [
    { index: 0, label: 'first', position: 'before', entries: [exact('api.example.com')], skipped: ['geosite:test'] },
    { index: 1, label: 'second', position: 'after', entries: [exact('ignored.net')], skipped: ['regexp:test'] },
    { index: 2, label: 'third', position: 'after', entries: [suffix('example.com'), exact('api.example.com')], skipped: [] },
  ];
  assert.deepEqual(stageImport(draft, rules, new Set([0, 2])), {
    entries: [exact('api.example.com'), suffix('example.com')],
    added: [exact('api.example.com')],
    duplicates: [suffix('example.com'), exact('api.example.com')],
    skipped: ['geosite:test'],
  });
  assert.deepEqual(draft, [suffix('example.com')]);
});
