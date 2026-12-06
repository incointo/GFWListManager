import assert from 'node:assert/strict';
import test from 'node:test';
import {
  coveringSuffix, defaultStripWww, diffEntries, rebaseDraft, replaceSuggestedHost, sameSource,
  shortcutFromKey,
  groupBadges, groupDefaultRemarks, groupDistribution, groupRefreshConflicts,
  exportTargetOptions, importTargetOptions, personalImportBlock,
  stageEntries, stageImport, stageImportEntries,
} from '../main.ts';

const exact = (host) => ({ host, matchKind: 'exact' });
const suffix = (host) => ({ host, matchKind: 'suffix' });

test('records modified physical keys and rejects bare typing', () => {
  const key = { code: 'KeyG', altKey: false, ctrlKey: false, metaKey: false, shiftKey: false };
  assert.equal(shortcutFromKey(key), undefined);
  assert.equal(shortcutFromKey({ ...key, altKey: true, shiftKey: true }), 'Alt+Shift+G');
  assert.equal(shortcutFromKey({ ...key, ctrlKey: true, code: 'Digit7' }), 'Ctrl+7');
  assert.equal(shortcutFromKey({ ...key, altKey: true, code: 'AltLeft' }), undefined);
  assert.equal(shortcutFromKey({ ...key, altKey: true, code: '', key: 'w' }), 'Alt+W');
  assert.equal(shortcutFromKey({ ...key, ctrlKey: true, code: '', key: 'F8' }), 'Ctrl+F8');
});

test('a quick-add refresh keeps unsaved changes available for rebase', () => {
  const saved = exact('base.example');
  const added = suffix('quick.example');
  const draft = exact('draft.example');
  const before = { entries: [saved], revision: 'before' };
  const latest = { entries: [saved, added], revision: 'after' };
  assert.equal(groupRefreshConflicts(before, latest, true), true);
  assert.equal(groupRefreshConflicts(before, latest, false), false);
  assert.deepEqual(rebaseDraft(before.entries, latest.entries, [saved, draft]), [saved, draft, added]);
});

test('legacy www rules retain their host by default when reopened', () => {
  assert.equal(defaultStripWww(suffix('www.example.com')), false);
  assert.equal(defaultStripWww(exact('www.example.com')), false);
  assert.equal(defaultStripWww(suffix('docs.example.com')), true);
  assert.equal(defaultStripWww(), true);
});

test('a root suggestion changes only its original batch line', () => {
  const text = 'https://api.example.com/path\r\n\r\nhttps://api.example.com/path\nwww.co.uk';
  assert.equal(replaceSuggestedHost(text, 3, 'example.com'),
    'https://api.example.com/path\r\n\r\nexample.com\nwww.co.uk');
  assert.equal(replaceSuggestedHost(text, 8, 'example.com'), text);
});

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
      active: true, canWrite: true, runtimeStatus: 'current', syncMode: 'inline',
      targetRule, targetRuleIndex: 0, targetRuleLabel: 'personal', targetRulePosition: 'before',
      needsTargetSelection: !targetRule, candidates: [], preservedPatternCount: 0, otherImportableCount: 0,
      ...extra,
    },
  });
  const bound = snapshot({ kind: 'byId', value: 'first' });
  assert.equal(sameSource(bound, snapshot({ kind: 'byId', value: 'first' }, { targetRuleIndex: 1 })), true);
  assert.equal(sameSource(bound, snapshot({ kind: 'byId', value: 'first' }, { syncMode: 'hotReload' })), false);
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
    removed: [],
    skipped: ['geosite:test'],
  });
  assert.deepEqual(draft, [suffix('example.com')]);
});

test('merging preserves the draft and reports duplicate host and match pairs', () => {
  const current = [suffix('example.com')];
  const added = exact('example.net');
  assert.deepEqual(stageImportEntries(current, [current[0], added, added], 'merge'), {
    entries: [current[0], added],
    added: [added],
    removed: [],
    duplicates: [current[0], added],
  });
});

test('replacing uses only imported entries and compares against the draft', () => {
  const kept = exact('example.com');
  const removed = suffix('example.net');
  const added = exact('example.net');
  const current = [kept, removed];
  assert.deepEqual(stageImportEntries(current, [added, kept, kept], 'replace'), {
    entries: [kept, added],
    added: [added],
    removed: [removed],
    duplicates: [kept],
  });
  assert.deepEqual(current, [kept, removed]);
});

test('replacing with an empty import stages every existing entry for removal', () => {
  const current = [exact('example.com'), suffix('example.net')];
  assert.deepEqual(stageImportEntries(current, [], 'replace'), {
    entries: [],
    added: [],
    removed: current,
    duplicates: [],
  });
});


test('suggests readable route group names and resolves duplicates', () => {
  assert.equal(groupDefaultRemarks(null, ' A:B* .JSON ', []), 'A-B');
  assert.equal(groupDefaultRemarks(null, '.json', []), '导入路由组');
  assert.equal(groupDefaultRemarks(null, 'Office.json', ['OFFICE', 'Office（导入）']), 'Office（导入 2）');
  assert.equal(groupDefaultRemarks('研究/办公', 'fallback.json', ['研究/办公']), '研究/办公（导入）');
});

test('route group summary shows all states and each outbound category', () => {
  assert.deepEqual(groupBadges({ active: true, locked: true, enabled: false, hotReload: true }),
    ['活动方案', '已锁定', '已停用', '热重载托管中']);
  assert.deepEqual(groupBadges({ active: false, locked: false, enabled: true, hotReload: false }), []);
  assert.deepEqual(groupDistribution({ total: 10, proxy: 4, direct: 2, block: 1, other: 1, disabled: 2 }),
    [['代理', 4], ['直连', 2], ['拦截', 1], ['其他', 1], ['已停用', 2]]);
});

test('group-only snapshots cannot receive an offline or former personal draft', () => {
  const offline = { entries: [], revision: 'same', canRestore: false };
  const attached = (folder) => ({ ...offline, groupConnection: {
    folder, databasePath: folder + '/guiNDB.db', gfwError: '未找到 GFW 方案',
  } });
  assert.equal(sameSource(offline, attached('A')), false);
  assert.equal(sameSource(attached('A'), attached('B')), false);
  assert.equal(sameSource(attached('A'), attached('A')), true);
  assert.equal(groupRefreshConflicts(offline, attached('A'), true), true);
  assert.equal(groupRefreshConflicts(offline, { ...offline }, true), false);
  assert.equal(groupRefreshConflicts(offline, { ...offline, revision: 'updated' }, true), true);
  assert.equal(groupRefreshConflicts(offline, { ...offline, entries: [exact('new.example')] }, true), true);
  assert.equal(groupRefreshConflicts(offline, attached('A'), false), false);
});


test('unified export defaults to personal and keeps routing-only databases exportable', () => {
  const offline = { entries: [], revision: 'x', canRestore: false };
  const groupConnection = { folder: 'v2rayN', databasePath: 'db', gfwError: 'no GFW' };
  assert.deepEqual(exportTargetOptions(undefined), { personal: false, group: false, defaultTarget: undefined });
  assert.deepEqual(exportTargetOptions(offline), { personal: true, group: false, defaultTarget: 'personal' });
  assert.deepEqual(exportTargetOptions({ ...offline, groupConnection }),
    { personal: false, group: true, defaultTarget: 'group' });
  const connection = { folder: 'v2rayN', databasePath: 'db', canWrite: false, needsTargetSelection: false };
  assert.deepEqual(exportTargetOptions({ ...offline, connection }),
    { personal: true, group: true, defaultTarget: 'personal' });
  assert.deepEqual(exportTargetOptions({ ...offline, connection: { ...connection, needsTargetSelection: true } }),
    { personal: false, group: true, defaultTarget: 'group' });
});

test('dual import honors a suggested destination only when it is usable', () => {
  assert.deepEqual(importTargetOptions('dualV2rayn', 'group', true, true),
    { personal: true, group: true, defaultTarget: 'group' });
  assert.deepEqual(importTargetOptions('dualV2rayn', 'personal', true, true),
    { personal: true, group: true, defaultTarget: 'personal' });
  assert.deepEqual(importTargetOptions('dualV2rayn', 'group', true, false),
    { personal: true, group: false, defaultTarget: 'personal' });
  assert.deepEqual(importTargetOptions('dualV2rayn', 'personal', false, true),
    { personal: false, group: true, defaultTarget: 'group' });
  assert.deepEqual(importTargetOptions('dualV2rayn', 'group', false, false),
    { personal: false, group: false, defaultTarget: 'group' });
  assert.deepEqual(importTargetOptions('groupOnly', 'personal', true, false),
    { personal: false, group: false, defaultTarget: 'group' });
  assert.deepEqual(importTargetOptions('personalOnly', 'group', false, true),
    { personal: false, group: false, defaultTarget: 'personal' });
});

test('personal import explains routing-only, unbound, and read-only states', () => {
  const snapshot = { entries: [], revision: 'x', canRestore: false };
  assert.equal(personalImportBlock(snapshot), '');
  assert.match(personalImportBlock({ ...snapshot, groupConnection: { folder: 'A', databasePath: 'db' } }), /GFW/);
  assert.match(personalImportBlock({ ...snapshot, connection: { needsTargetSelection: true } }), /目标规则/);
  assert.match(personalImportBlock({ ...snapshot, connection: { canWrite: false } }), /只读/);
});
