import { invoke } from '@tauri-apps/api/core';
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow';
import { coveringSuffix, replaceSuggestedHost, type Entry, type MatchKind } from './entry-preview.ts';

export { coveringSuffix, replaceSuggestedHost };
type RuntimeCommand = 'restart_v2rayn' | 'set_auto_restart' | 'check_runtime_status';

interface TraySettings {
  closeToTray: boolean;
  shortcutEnabled: boolean;
  shortcut: string;
  defaultMatchKind: MatchKind;
  stripWww: boolean;
  shortcutError: string | null;
}

export function shortcutFromKey(event: Pick<KeyboardEvent, 'altKey' | 'ctrlKey' | 'metaKey' | 'shiftKey' | 'code'>
  & { key?: string }) {
  if (!event.altKey && !event.ctrlKey && !event.metaKey) return undefined;
  const reportedKey = event.key === ' ' ? 'Space' : event.key ?? '';
  const namedKey = /^(?:F(?:[1-9]|1\d|2[0-4])|Space|Enter|Backspace|Delete|Home|End|PageUp|PageDown|Arrow(?:Up|Down|Left|Right))$/;
  const key = /^(?:Key|Digit)([A-Z0-9])$/.exec(event.code)?.[1]
    ?? (/^[a-z\d]$/i.test(reportedKey) ? reportedKey.toUpperCase() : undefined)
    ?? [event.code, reportedKey].find((part) => namedKey.test(part));
  if (!key) return undefined;
  return [event.ctrlKey && 'Ctrl', event.altKey && 'Alt', event.shiftKey && 'Shift',
    event.metaKey && 'Super', key].filter(Boolean).join('+');
}

type TargetRuleRef =
  | { kind: 'byId'; value: string }
  | { kind: 'byIndex'; value: number }
  | { kind: 'createManaged' };

type RulePosition = 'before' | 'after' | 'same';

interface RuleCandidate {
  targetRule: TargetRuleRef;
  index: number;
  label: string;
  position: RulePosition;
  personalCount: number;
  preservedPatternCount: number;
  containsGfw: boolean;
  enabled: boolean;
}

interface V2raynConnection {
  folder: string;
  profileId: string;
  profileName: string;
  databasePath: string;
  active: boolean;
  canWrite: boolean;
  runtimeStatus: 'pending' | 'current' | 'inactive' | 'unverified';
  syncMode: 'inline' | 'hotReload';
  autoRestart: boolean;
  runtimeNotice?: string | null;
  targetRule: TargetRuleRef | null;
  targetRuleGuard: string | null;
  targetRuleLabel: string | null;
  targetRuleIndex: number | null;
  targetRulePosition: RulePosition | null;
  needsTargetSelection: boolean;
  candidates: RuleCandidate[];
  preservedPatternCount: number;
  otherImportableCount: number;
}

interface Snapshot {
  entries: Entry[];
  revision: string;
  canRestore: boolean;
  connection?: V2raynConnection | null;
  groupConnection?: RoutingConnection | null;
}

interface RoutingConnection {
  folder: string;
  databasePath: string;
  gfwError: string;
}

type GroupFormat = 'package' | 'native';

interface GroupRuleStats {
  total: number;
  proxy: number;
  direct: number;
  block: number;
  other: number;
  disabled: number;
}

interface RoutingGroup {
  id: string;
  remarks: string;
  ruleCount: number;
  active: boolean;
  locked: boolean;
  enabled: boolean;
  hotReload: boolean;
  stats: GroupRuleStats;
}

interface GroupList extends Pick<RoutingConnection, 'folder' | 'databasePath'> {
  groups: RoutingGroup[];
  groupsRevision: string;
  supportsActivation: boolean;
  canWrite: boolean;
  canUndo: boolean;
  undoTarget?: string | null;
}

interface GroupImportInspection {
  format: GroupFormat;
  remarks?: string | null;
  domainStrategy?: string | null;
  domainStrategy4Singbox?: string | null;
  stats: GroupRuleStats;
}

interface GroupMutation {
  changed: boolean;
  affectedActive: boolean;
  remarks: string;
}

const groupFormatLabel: Record<GroupFormat, string> = {
  package: '路由组完整包 JSON',
  native: 'v2rayN 原生规则数组 JSON',
};

interface InputPreview {
  entries: Entry[];
  errors: Array<{ line: number; message: string }>;
  adjustments: Array<{ line: number; originalHost: string; normalizedHost: string; reason: string }>;
  suggestions: Array<{ line: number; originalHost: string; suggestedRoot: string }>;
}

interface ImportRule {
  index: number;
  label: string;
  position?: RulePosition;
  entries: Entry[];
  skipped: string[];
}

type ExchangeFormat = 'standardJson' | 'plainText' | 'singBox' | 'v2rayn';
type ImportMode = 'merge' | 'replace';

interface ImportInspection extends Pick<InputPreview, 'entries' | 'errors' | 'adjustments'> {
  format: ExchangeFormat;
  rules: ImportRule[];
  hasUnprefixedLines: boolean;
}

type ExchangeTarget = 'personal' | 'group';
type UnifiedImportKind = 'personalOnly' | 'groupOnly' | 'dualV2rayn';

interface UnifiedImportFile {
  fileName: string;
  cacheToken: string | null;
  kind: UnifiedImportKind;
  defaultTarget: ExchangeTarget;
  personal: ImportInspection | null;
  group: GroupImportInspection | null;
  catalog: GroupList | null;
  groupError: string | null;
}

type ImportSource = { kind: 'file'; file: UnifiedImportFile; stale: boolean }
  | { kind: 'profile'; rules: ImportRule[] };

interface GroupExportState {
  catalog?: GroupList;
  groupId?: string;
  loading: boolean;
  stale: boolean;
}

const formatLabel: Record<ExchangeFormat, string> = {
  standardJson: '标准名单 JSON',
  plainText: '纯文本规则清单',
  singBox: 'sing-box 规则集',
  v2rayn: 'v2rayN 路由规则',
};

interface BindingPaths {
  rulesPath: string;
  mappingPath: string;
  dataDir: string;
}

interface Changes {
  added: Entry[];
  removed: Entry[];
}

function entryKey(entry: Entry): string {
  return entry.matchKind + ':' + entry.host;
}

function ordered(entries: Entry[]): Entry[] {
  return [...entries].sort((left, right) =>
    left.host.localeCompare(right.host, 'en') || left.matchKind.localeCompare(right.matchKind, 'en'),
  );
}

export function diffEntries(base: Entry[], draft: Entry[]): Changes {
  const before = new Set(base.map(entryKey));
  const after = new Set(draft.map(entryKey));
  return {
    added: draft.filter((entry) => !before.has(entryKey(entry))),
    removed: base.filter((entry) => !after.has(entryKey(entry))),
  };
}

export function stageEntries(current: Entry[], candidates: Entry[], original?: Entry) {
  const entries = new Map(current.map((entry) => [entryKey(entry), entry]));
  const added: Entry[] = [];
  const duplicates: Entry[] = [];

  for (const entry of candidates) {
    const key = entryKey(entry);
    if (entries.has(key)) {
      duplicates.push(entry);
      continue;
    }
    if (original) entries.delete(entryKey(original));
    entries.set(key, entry);
    added.push(entry);
  }

  return { entries: ordered([...entries.values()]), added, duplicates };
}

export function rebaseDraft(base: Entry[], latest: Entry[], draft: Entry[]): Entry[] {
  const { added, removed } = diffEntries(base, draft);
  const removedKeys = new Set(removed.map(entryKey));
  return stageEntries(latest.filter((entry) => !removedKeys.has(entryKey(entry))), added).entries;
}

export function stageImportEntries(draft: Entry[], incoming: Entry[], mode: ImportMode) {
  const staged = stageEntries(mode === 'merge' ? draft : [], incoming);
  return {
    entries: staged.entries,
    duplicates: staged.duplicates,
    ...diffEntries(draft, staged.entries),
  };
}

export function stageImport(
  draft: Entry[], rules: ImportRule[], selected: ReadonlySet<number>, mode: ImportMode = 'merge',
) {
  const chosen = rules.filter((rule) => selected.has(rule.index));
  return {
    ...stageImportEntries(draft, chosen.flatMap((rule) => rule.entries), mode),
    skipped: chosen.flatMap((rule) => rule.skipped),
  };
}

export function defaultStripWww(entry?: Entry): boolean {
  return !entry?.host.startsWith('www.');
}

function sameTarget(left: TargetRuleRef | null, right: TargetRuleRef | null): boolean {
  if (!left || !right) return !left && !right;
  return left.kind === right.kind
    && (left.kind === 'createManaged' || ('value' in right && left.value === right.value));
}

export function sameSource(before: Snapshot, after: Snapshot): boolean {
  const left = before.connection;
  const right = after.connection;
  if (!left || !right) {
    return !left && !right && sameRoutingLocation(before.groupConnection, after.groupConnection);
  }
  return left.folder === right.folder && left.databasePath === right.databasePath
    && left.profileId === right.profileId && left.syncMode === right.syncMode
    && sameTarget(left.targetRule, right.targetRule)
    && (left.targetRule?.kind !== 'byIndex'
      || (Boolean(left.targetRuleGuard) && left.targetRuleGuard === right.targetRuleGuard));
}

function routingLocation(snapshot?: Snapshot) {
  return snapshot?.connection ?? snapshot?.groupConnection;
}

function sameRoutingLocation(
  left?: Pick<RoutingConnection, 'folder' | 'databasePath'> | null,
  right?: Pick<RoutingConnection, 'folder' | 'databasePath'> | null,
): boolean {
  if (!left || !right) return !left && !right;
  return left.folder === right.folder && left.databasePath === right.databasePath;
}

export function exportTargetOptions(snapshot?: Snapshot) {
  const connection = snapshot?.connection;
  const personal = !!snapshot && (!snapshot.groupConnection || !!connection) && !connection?.needsTargetSelection;
  const group = !!routingLocation(snapshot);
  const defaultTarget: ExchangeTarget | undefined = personal ? 'personal' : group ? 'group' : undefined;
  return { personal, group, defaultTarget };
}

export function importTargetOptions(
  kind: UnifiedImportKind, preferred: ExchangeTarget, canImportPersonal: boolean, canImportGroup: boolean,
) {
  const personal = kind !== 'groupOnly' && canImportPersonal;
  const group = kind !== 'personalOnly' && canImportGroup;
  let defaultTarget: ExchangeTarget = preferred;
  if (kind === 'personalOnly') defaultTarget = 'personal';
  else if (kind === 'groupOnly') defaultTarget = 'group';
  else if (personal !== group) defaultTarget = personal ? 'personal' : 'group';
  return { personal, group, defaultTarget };
}

export function personalImportBlock(snapshot?: Snapshot): string {
  if (!snapshot) return '请先读取个人名单。';
  if (snapshot.connection?.needsTargetSelection) return '请先绑定目标规则，再导入个人域名。';
  if (snapshot.connection?.canWrite === false) return '当前个人名单为只读，无法导入域名。';
  if (snapshot.connection?.syncMode === 'hotReload') return '请先恢复直写规则，再编辑或导入个人名单。';
  if (snapshot.groupConnection && !snapshot.connection) {
    return '当前没有可编辑的个人名单。请先在 v2rayN 选择 GFW 方案并重新读取。';
  }
  return '';
}

export function groupDefaultRemarks(remarks: string | null | undefined, fileName: string, existing: string[]): string {
  const stem = fileName.trim().replace(/\.json$/iu, '')
    .replace(/[\\/:*?"<>|\p{Cc} .]+$/gu, '').replace(/[\\/:*?"<>|\p{Cc}]+/gu, '-').trim();
  const base = remarks?.trim() || stem || '导入路由组';
  const names = new Set(existing.map((name) => name.trim().toLocaleLowerCase('en')));
  let candidate = base;
  for (let suffix = 1; names.has(candidate.toLocaleLowerCase('en')); suffix++) {
    candidate = base + (suffix === 1 ? '（导入）' : '（导入 ' + suffix + '）');
  }
  return candidate;
}

export function groupBadges(group: Pick<RoutingGroup, 'active' | 'locked' | 'enabled' | 'hotReload'>): string[] {
  return [
    group.active && '活动方案',
    group.locked && '已锁定',
    !group.enabled && '已停用',
    group.hotReload && '热重载托管中',
  ].filter((label): label is string => typeof label === 'string');
}

export function groupDistribution(stats: GroupRuleStats): Array<[string, number]> {
  return [['代理', stats.proxy], ['直连', stats.direct], ['拦截', stats.block],
    ['其他', stats.other], ['已停用', stats.disabled]];
}

export function groupRefreshConflicts(before: Snapshot, latest: Snapshot, dirty: boolean): boolean {
  if (!dirty) return false;
  const delta = diffEntries(before.entries, latest.entries);
  return !sameSource(before, latest) || before.revision !== latest.revision
    || before.connection?.active !== latest.connection?.active || !!(delta.added.length || delta.removed.length);
}

function positionLabel(position?: RulePosition | null): string {
  if (position === 'before') return '在 geosite:gfw 之前';
  if (position === 'after') return '在 geosite:gfw 之后';
  if (position === 'same') return '与 geosite:gfw 同行';
  return '';
}

function ruleLabel(index: number, label: string): string {
  return '#' + (index + 1) + ' · ' + label;
}

function suffixHosts(entries: Entry[]): Set<string> {
  return new Set(entries.filter((entry) => entry.matchKind === 'suffix').map((entry) => entry.host));
}

function matchLabel(entry: Entry): string {
  return entry.matchKind === 'suffix' ? '包含子域' : '精确匹配';
}

function describeEntry(entry: Entry): string {
  return entry.host + ' · ' + matchLabel(entry);
}

function start() {
  const el = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
  const button = (id: string) => el<HTMLButtonElement>(id);
  const input = (id: string) => el<HTMLInputElement>(id);
  const dialog = (id: string) => el<HTMLDialogElement>(id);
  const setText = (id: string, value: string) => { el(id).textContent = value; };
  const search = el<HTMLInputElement>('search');
  const host = el<HTMLInputElement>('host');
  const hosts = el<HTMLTextAreaElement>('hosts');
  const suffix = el<HTMLInputElement>('suffix');
  const stripWww = el<HTMLInputElement>('strip-www');
  const autoRestart = el<HTMLInputElement>('connection-auto-restart');
  const targetAck = el<HTMLInputElement>('target-anchor-ack');
  const trayModal = dialog('quick-settings-dialog');
  const trayFields = el<HTMLFieldSetElement>('quick-settings-fields');
  const recordShortcut = button('quick-record');

  let base: Snapshot | undefined;
  let draft: Entry[] = [];
  let changes: Changes = { added: [], removed: [] };
  let busy = false;
  let pendingQuickRefresh = false;
  let trayBusy = false;
  let recording = false;
  let trayShortcut = 'Alt+Shift+G';
  let conflict = false;
  let sourceChanged = false;
  let editorMode: 'add' | 'edit' | 'bulk' = 'add';
  let originalEntry: Entry | undefined;
  let editorStage: Entry[] | undefined;
  let importStage: Entry[] | undefined;
  let importSource: ImportSource | undefined;
  let importTarget: ExchangeTarget = 'personal';
  let importRowsPreviewed = false;
  let importTextPreviewReady = true;
  let targetChoice: Pick<RuleCandidate, 'targetRule' | 'containsGfw'> | undefined;
  let bindingPaths: BindingPaths | undefined;
  let groupCatalog: GroupList | undefined;
  let exportTarget: ExchangeTarget = 'personal';
  let groupExport: GroupExportState | undefined;
  let groupUndoRevision: string | undefined;
  type ReviewAction = 'apply' | 'restore' | 'clear' | 'choose-folder' | 'disconnect' | 'choose-target'
    | 'undo-group-import' | Exclude<RuntimeCommand, 'check_runtime_status'>;
  let reviewAction: ReviewAction = 'apply';

  function node<K extends keyof HTMLElementTagNameMap>(
    tag: K, value?: string, className?: string,
  ): HTMLElementTagNameMap[K] {
    const element = document.createElement(tag);
    if (value !== undefined) element.textContent = value;
    if (className) element.className = className;
    return element;
  }

  function message(id: string, text: string) {
    setText(id, text);
    el(id).hidden = !text;
  }

  function status(text: string, tone: 'neutral' | 'success' | 'warning' = 'neutral') {
    setText('status', text);
    el('status-dot').dataset.tone = tone;
  }

  function errorText(error: unknown): string {
    if (typeof error === 'object' && error && 'message' in error && typeof error.message === 'string') {
      return error.message;
    }
    return typeof error === 'string' ? error : '操作失败，请重试。';
  }

  function isConflict(error: unknown): boolean {
    return !!error && typeof error === 'object' && 'code' in error && error.code === 'conflict';
  }

  function hasChanges(): boolean {
    return !!(changes.added.length || changes.removed.length);
  }

  function syncControls() {
    const canRead = !!base && !busy;
    const connection = base?.connection;
    const targets = exportTargetOptions(base);
    const canEdit = canRead && !personalImportBlock(base);
    const canReadGroups = canRead && targets.group;
    search.disabled = !canRead || !targets.personal;
    for (const id of ['entry-add', 'entry-bulk']) button(id).disabled = !canEdit;
    button('import-open').disabled = !canEdit && !canReadGroups;
    button('export-open').disabled = !canRead || !targets.defaultTarget;
    el('routing-group-actions').hidden = !routingLocation(base) || !groupCatalog?.canUndo;
    button('group-undo-open').hidden = !groupCatalog?.canUndo;
    button('group-undo-open').disabled = !canReadGroups || !groupCatalog?.canUndo || !groupCatalog?.canWrite;
    button('export-save').disabled = busy || (exportTarget === 'group'
      ? !groupExport?.groupId || groupExport.stale || groupExport.loading : !targets.personal);
    button('import-stage').disabled = busy || (importTarget === 'group'
      ? !groupImportOptions() : !importStage || !!personalImportBlock(base));
    button('import-check').disabled = busy || !selectedImportRows().size;
    button('review-confirm').disabled = busy || (reviewAction === 'undo-group-import' && !groupUndoRevision);
    button('profile-import-open').disabled = !canEdit || conflict || !connection?.otherImportableCount;
    button('target-open').disabled = !canRead || !connection || conflict || connection.syncMode === 'hotReload';
    button('target-confirm').disabled = busy || !targetChoice || (targetChoice.containsGfw && !targetAck.checked);
    button('clear-open').disabled = !canEdit || !draft.length;
    button('apply-open').disabled = !canEdit || conflict || !hasChanges();
    button('restore-open').disabled = !canEdit || conflict || !base?.canRestore;
    button('conflict-merge').disabled = busy || sourceChanged;
    const hotReload = connection?.syncMode === 'hotReload';
    button('connection-restart').disabled = !canRead || conflict || hotReload || !connection?.active
      || connection.needsTargetSelection;
    button('connection-runtime-check').disabled = !canRead || !connection || conflict;
    autoRestart.disabled = !canRead || conflict || !connection?.canWrite;
    for (const id of ['binding-open', 'load-retry', 'load-offline', 'conflict-reload',
      'connection-select', 'connection-reload', 'connection-disconnect']) {
      button(id).disabled = busy;
    }
    for (const id of ['editor-fields', 'import-fields', 'export-fields', 'target-fields', 'binding-fields', 'review-fields']) {
      el<HTMLFieldSetElement>(id).disabled = busy;
    }
    document.querySelectorAll<HTMLButtonElement>('#entry-rows button').forEach((action) => {
      action.disabled = !canEdit;
    });
  }

  async function withBusy(action: () => Promise<void>) {
    if (busy) return;
    busy = true;
    syncControls();
    try {
      await action();
    } finally {
      busy = false;
      syncControls();
      queueMicrotask(flushQuickRefresh);
    }
  }

  function showDialog(id: string, focusId: string) {
    dialog(id).showModal();
    el(focusId).focus();
  }

  function renderShortcutRecording() {
    recordShortcut.textContent = recording ? '按下组合键…' : trayShortcut;
    recordShortcut.setAttribute('aria-pressed', String(recording));
    recordShortcut.disabled = !input('quick-shortcut-enabled').checked;
    button('quick-reset').disabled = recordShortcut.disabled;
  }

  function setTrayBusy(value: boolean) {
    trayBusy = value;
    trayFields.disabled = value;
    el<HTMLFormElement>('quick-settings-form').querySelector<HTMLButtonElement>('[type="submit"]')!.disabled = value;
  }

  function renderTraySettings(settings: TraySettings) {
    input('quick-close-tray').checked = settings.closeToTray;
    input('quick-shortcut-enabled').checked = settings.shortcutEnabled;
    el<HTMLSelectElement>('quick-default-match').value = settings.defaultMatchKind;
    input('quick-strip').checked = settings.stripWww;
    input('quick-strip').disabled = settings.defaultMatchKind === 'exact';
    trayShortcut = settings.shortcut;
    recording = false;
    renderShortcutRecording();
    message('quick-shortcut-status', settings.shortcutError ?? '');
    button('quick-open').title = settings.shortcutError ?? (settings.shortcutEnabled ? settings.shortcut : '');
  }

  button('quick-open').onclick = () => {
    void invoke('open_quick_add').catch((error) => status(errorText(error), 'warning'));
  };
  button('quick-settings-open').onclick = async () => {
    if (trayBusy || trayModal.open) return;
    setTrayBusy(true);
    message('quick-settings-error', '');
    showDialog('quick-settings-dialog', 'quick-settings-cancel');
    try {
      renderTraySettings(await invoke<TraySettings>('get_tray_shortcut_settings'));
      setTrayBusy(false);
    } catch (error) {
      message('quick-settings-error', errorText(error));
      // Keep the saved values intact if the native settings could not be loaded.
      trayBusy = false;
    }
  };
  recordShortcut.onclick = () => {
    recording = !recording;
    renderShortcutRecording();
  };
  recordShortcut.onkeydown = (event) => {
    if (!recording || event.isComposing || event.repeat) return;
    if (event.key === 'Tab') {
      recording = false;
      renderShortcutRecording();
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    if (event.key === 'Escape') {
      recording = false;
      renderShortcutRecording();
      return;
    }
    const captured = shortcutFromKey(event);
    if (captured) {
      trayShortcut = captured;
      recording = false;
      message('quick-settings-error', '');
      renderShortcutRecording();
    } else if (!['Control', 'Alt', 'Shift', 'Meta'].includes(event.key)) {
      message('quick-settings-error', '请按 Ctrl、Alt 或 Win 加字母、数字或功能键。');
    }
  };
  button('quick-reset').onclick = () => {
    trayShortcut = 'Alt+Shift+G';
    recording = false;
    message('quick-settings-error', '');
    renderShortcutRecording();
  };
  input('quick-shortcut-enabled').onchange = () => {
    recording = false;
    renderShortcutRecording();
  };
  el<HTMLSelectElement>('quick-default-match').onchange = () => {
    input('quick-strip').disabled = el<HTMLSelectElement>('quick-default-match').value === 'exact';
  };
  button('quick-settings-cancel').onclick = () => { if (!trayBusy) trayModal.close(); };
  trayModal.addEventListener('cancel', (event) => { if (trayBusy) event.preventDefault(); });
  el<HTMLFormElement>('quick-settings-form').onsubmit = async (event) => {
    event.preventDefault();
    if (trayBusy || recording || trayFields.disabled) return;
    setTrayBusy(true);
    message('quick-settings-error', '');
    try {
      const settings = {
        closeToTray: input('quick-close-tray').checked,
        shortcutEnabled: input('quick-shortcut-enabled').checked,
        shortcut: trayShortcut,
        defaultMatchKind: el<HTMLSelectElement>('quick-default-match').value,
        stripWww: input('quick-strip').checked,
      };
      renderTraySettings(await invoke<TraySettings>('update_tray_shortcut_settings', { settings }));
      trayModal.close();
    } catch (error) {
      message('quick-settings-error', errorText(error));
    } finally {
      setTrayBusy(false);
    }
  };

  function renderRows() {
    const query = search.value.trim().toLowerCase();
    const filtered = draft.filter((entry) => entry.host.includes(query));
    const suffixes = suffixHosts(draft);
    const rows = document.createDocumentFragment();
    for (const entry of filtered) {
      const row = node('tr');
      row.dataset.entry = entryKey(entry);
      const domainCell = node('th');
      domainCell.scope = 'row';
      domainCell.append(node('span', entry.host, 'host-name'));
      const coveringHost = coveringSuffix(entry, suffixes);
      if (coveringHost) domainCell.append(node('span', '已由 ' + coveringHost + ' 覆盖', 'row-hint'));

      const mode = node('td');
      mode.append(node('span', matchLabel(entry), 'match-pill ' + entry.matchKind));

      const actions = node('td', undefined, 'row-actions');
      const edit = node('button', '编辑', 'row-button');
      edit.type = 'button';
      edit.setAttribute('aria-label', '编辑 ' + describeEntry(entry));
      edit.onclick = () => openEditor('edit', entry);
      const remove = node('button', '删除', 'row-button destructive-text');
      remove.type = 'button';
      remove.setAttribute('aria-label', '删除 ' + describeEntry(entry));
      remove.onclick = () => {
        const nextRow = row.nextElementSibling ?? row.previousElementSibling;
        const nextKey = (nextRow as HTMLTableRowElement | null)?.dataset.entry;
        draft = draft.filter((other) => entryKey(other) !== entryKey(entry));
        draftEdited();
        const adjacent = [...el('entry-rows').querySelectorAll('tr')].find((item) =>
          item.dataset.entry === nextKey,
        );
        (adjacent?.querySelector<HTMLButtonElement>('button') ?? search).focus();
      };
      actions.append(edit, remove);
      row.append(domainCell, mode, actions);
      rows.append(row);
    }
    el('entry-rows').replaceChildren(rows);
    el('entry-table').hidden = !filtered.length;
    el('empty').hidden = !!filtered.length;
    setText('list-count', String(draft.length));
    if (!base) {
      setText('empty-title', busy ? '正在读取名单…' : '名单暂不可用');
      setText('empty-text', '');
    } else if (base.connection?.needsTargetSelection) {
      setText('empty-title', '待选择目标规则');
      setText('empty-text', '绑定一条规则后即可读取和编辑其中的个人域名。');
    } else if (query && !filtered.length) {
      setText('empty-title', '找不到匹配的域名');
      setText('empty-text', '试试其他关键词，或清空搜索框。');
    } else if (!draft.length) {
      setText('empty-title', '名单为空');
      setText('empty-text', base.connection
        ? base.connection.otherImportableCount
          ? '添加域名，或将其他规则中的域名复制到草稿。'
          : '可在当前目标规则中添加域名。'
        : '添加域名，或从文件导入规则。');
    }
  }

  function renderDiff(target: HTMLElement, diff: Changes) {
    target.replaceChildren();
    for (const [caption, items, kind, sign] of [
      ['新增', diff.added, 'add', '+'],
      ['移除', diff.removed, 'remove', '−'],
    ] as const) {
      if (!items.length) continue;
      const group = node('section', undefined, 'diff-group ' + kind);
      group.append(node('h3', caption));
      const list = node('ul');
      for (const entry of items) {
        const item = node('li');
        const marker = node('span', sign, 'change-sign');
        marker.setAttribute('aria-hidden', 'true');
        item.append(marker, node('span', describeEntry(entry)));
        list.append(item);
      }
      group.append(list);
      target.append(group);
    }
    target.hidden = !target.childElementCount;
  }

  function updateDraft() {
    changes = diffEntries(base?.entries ?? [], draft);
    renderRows();
    renderDiff(el('diff-entries'), changes);
    setText('diff-added-count', String(changes.added.length));
    setText('diff-removed-count', String(changes.removed.length));
    el('diff-empty').hidden = hasChanges();
    el('conflict').hidden = !conflict;
    syncControls();
  }

  function pendingStatus() {
    if (!conflict) {
      if (base?.connection?.needsTargetSelection) {
        status('请选择一条目标规则。', 'warning');
      } else status(hasChanges()
        ? '草稿尚未保存。'
        : '当前名单有 ' + (base?.entries.length ?? 0) + ' 条域名。');
    }
  }

  function draftEdited() {
    updateDraft();
    pendingStatus();
  }

  function acceptSnapshot(snapshot: Snapshot, nextDraft = snapshot.entries) {
    if (base && !sameSource(base, snapshot)) search.value = '';
    if (!sameRoutingLocation(routingLocation(base), routingLocation(snapshot))) {
      groupCatalog = undefined;
      message('group-notice', '');
      message('group-error', '');
    }
    base = snapshot;
    draft = ordered(nextDraft);
    conflict = false;
    sourceChanged = false;
    el('load-error').hidden = true;
    message('connection-error', '');
    renderConnection();
    updateDraft();
  }

  function renderConnection() {
    const connection = base?.connection;
    const groupOnly = connection ? undefined : base?.groupConnection;
    const location = routingLocation(base);
    const connected = !!location;
    el('connection').dataset.connected = String(connected);
    setText('connection-title', connected ? '已连接 v2rayN' : '接入 v2rayN');
    setText('connection-select', connected ? '切换文件夹' : '选择 v2rayN 文件夹');
    button('connection-select').classList.toggle('primary', !connected);
    for (const id of ['connection-source', 'connection-badge', 'connection-reload', 'connection-disconnect']) {
      el(id).hidden = !connected;
    }
    for (const id of ['connection-profile-row', 'connection-mode-row', 'connection-target',
      'connection-runtime-panel']) el(id).hidden = !connection;
    for (const id of ['personal-heading', 'personal-workspace', 'personal-save-actions']) el(id).hidden = !!groupOnly;
    message('connection-gfw-error', groupOnly?.gfwError ?? '');
    button('profile-import-open').hidden = !connection?.otherImportableCount || !!connection.needsTargetSelection;
    el('binding-open').hidden = connected;
    el('connection-intro').hidden = connected;
    setText('apply-open', connected ? '同步到 v2rayN' : '保存离线名单');
    setText('list-description', connected
      ? '在绑定的目标规则中管理个人代理域名。'
      : '也可以离线编辑并保存个人域名名单。');
    if (!location) return;
    setText('connection-folder', location.folder);
    setText('connection-database', location.databasePath);
    if (!connection) {
      setText('connection-badge', '路由组管理');
      el('connection-badge').dataset.tone = 'neutral';
      return;
    }

    setText('connection-profile', connection.profileName);
    const access = connection.needsTargetSelection ? ' · 待绑定' : connection.canWrite ? '' : ' · 只读';
    setText('connection-badge', (connection.active ? '活动方案' : '待切换方案') + access);
    el('connection-badge').dataset.tone = connection.active && connection.canWrite ? 'success' : 'warning';
    const { targetRule, targetRuleLabel, targetRuleIndex, targetRulePosition, candidates,
      needsTargetSelection, preservedPatternCount, otherImportableCount } = connection;
    const hotReload = connection.syncMode === 'hotReload';
    setText('connection-mode', hotReload ? '旧版热重载待恢复' : '直写规则数据库');
    el('connection-target').dataset.pending = String(needsTargetSelection);
    button('target-open').hidden = hotReload;
    setText('target-open', needsTargetSelection ? '选择目标规则' : '切换目标规则');
    button('target-open').classList.toggle('primary', needsTargetSelection);
    const selected = candidates.find((candidate) => sameTarget(candidate.targetRule, targetRule));
    const newManaged = targetRule?.kind === 'createManaged';
    setText('target-label', needsTargetSelection ? '待选择目标规则'
      : newManaged ? 'GFW 名单管理器 · 待创建'
      : targetRuleIndex == null ? (targetRuleLabel ?? '目标规则')
      : ruleLabel(targetRuleIndex, targetRuleLabel ?? '无备注'));
    setText('target-detail', needsTargetSelection
      ? '请绑定一条规则以启用名单编辑和同步。'
      : newManaged ? '首次同步非空名单时在 geosite:gfw 之前创建。'
      : [positionLabel(targetRulePosition), selected?.enabled === false ? '已停用' : '已启用',
        selected?.containsGfw ? '含内置 GFW 主规则' : '', hotReload ? '恢复直写规则后可换绑' : '']
        .filter(Boolean).join(' · '));
    message('target-preserved', preservedPatternCount > 0
      ? '同步时保留同行的 ' + preservedPatternCount + ' 个非个人匹配项。' : '');
    setText('profile-import-open', '从其他规则导入（' + otherImportableCount + '）');
    const [label, description, tone] = hotReload
      ? ['旧版热重载规则待恢复', connection.canWrite
        ? '请重新读取规则数据库以恢复直写规则，然后在 v2rayN 按 F5。'
        : '当前规则组为只读。恢复写入权限后，请重新读取规则数据库。', 'warning']
      : {
        current: ['内核配置已核验', 'v2rayN 生成的内核配置与已同步的名单一致。', 'success'],
        inactive: ['GFW 方案未激活', '请在 v2rayN 切换到此 GFW 方案，加载个人规则。', 'neutral'],
        pending: ['待重新加载', '请在 v2rayN 点击「重启服务」或按 F5，重新生成内核配置。', 'warning'],
        unverified: ['内核配置未核验', '同步后可在 v2rayN 按 F5 重新加载规则，再核验配置。', 'neutral'],
      }[connection.runtimeStatus];
    setText('connection-runtime-label', label);
    setText('connection-runtime', description);
    el('connection-runtime-dot').dataset.tone = tone;
    button('connection-restart').classList.toggle('primary', connection.runtimeStatus === 'pending');
    el('connection-auto-restart-label').hidden = hotReload || needsTargetSelection;
    autoRestart.checked = connection.autoRestart;
    message('connection-runtime-notice', connection.runtimeNotice ?? '');
  }

  function markConflict(changedSource?: boolean) {
    conflict = true;
    if (changedSource !== undefined) sourceChanged = changedSource;
    el('conflict').hidden = false;
    const dirty = hasChanges();
    setText('conflict-description', !dirty ? '请重新读取当前方案和目标规则。'
      : sourceChanged ? '规则来源已切换。草稿仍在，读取新方案会放弃这份草稿。'
      : '草稿仍在。可以读取最新版并保留草稿改动，也可以放弃草稿。');
    setText('conflict-reload', dirty ? '读取并放弃' : '重新读取');
    button('conflict-merge').hidden = !dirty;
    status('规则来源已变化，请重新读取。', 'warning');
  }

  function flushQuickRefresh() {
    if (!pendingQuickRefresh || busy || document.querySelector('dialog[open]')) return;
    pendingQuickRefresh = false;
    void readSnapshot('quick-add');
  }

  async function readSnapshot(resolution?: 'merge' | 'replace' | 'refresh' | 'quick-add') {
    await withBusy(async () => {
      if (!base) renderRows();
      message('conflict-error', '');
      if (resolution !== 'quick-add') status('正在读取名单…');
      try {
        const latest = await invoke<Snapshot>('load_list');
        const changedSource = !!base && !sameSource(base, latest);
        const refresh = resolution === 'refresh' || resolution === 'quick-add';
        if (base && ((resolution === 'merge' && changedSource)
          || (refresh && groupRefreshConflicts(base, latest, hasChanges())))) {
          markConflict(changedSource);
          if (resolution === 'quick-add') status('快速添加已更新名单，草稿仍在。', 'warning');
          else el('conflict-title').focus();
          return;
        }
        const nextDraft = resolution === 'merge' && base
          ? rebaseDraft(base.entries, latest.entries, draft)
          : refresh && hasChanges() ? draft : latest.entries;
        acceptSnapshot(latest, nextDraft);
        await refreshGroupCatalog();
        if (latest.groupConnection && !latest.connection) {
          status('已连接路由数据库。');
        } else if (resolution === 'merge' && hasChanges()) {
          status('已读取并合并草稿，请重新核对变更。');
        } else if (hasChanges() || latest.connection?.needsTargetSelection) {
          pendingStatus();
        } else {
          status((resolution === 'quick-add' ? '快速添加已同步，当前共 ' : '已读取 ')
            + latest.entries.length + ' 条域名。');
        }
      } catch (error) {
        if (resolution === 'merge' || resolution === 'replace') message('conflict-error', errorText(error));
        else {
          setText('load-error-text', errorText(error));
          el('load-error').hidden = false;
          button('load-offline').hidden = !!routingLocation(base);
        }
        status('读取名单失败。', 'warning');
        if (!base) setText('empty-title', '名单暂不可用');
      }
    });
    if ((resolution === 'merge' || resolution === 'replace') && !conflict) search.focus();
  }

  function clearInputPreview() {
    editorStage = undefined;
    el('editor-preview').hidden = true;
    button('editor-stage').disabled = true;
    message('editor-error', '');
  }

  function updateWwwOption() {
    el('strip-www-label').hidden = !suffix.checked;
    stripWww.disabled = !suffix.checked;
    clearInputPreview();
  }

  function openEditor(mode: 'add' | 'edit' | 'bulk', entry?: Entry) {
    editorMode = mode;
    originalEntry = entry;
    const bulk = mode === 'bulk';
    host.value = entry?.host ?? '';
    hosts.value = '';
    suffix.checked = entry?.matchKind === 'suffix';
    stripWww.checked = defaultStripWww(entry);
    host.hidden = bulk;
    el('host-label').hidden = bulk;
    hosts.hidden = !bulk;
    el('hosts-label').hidden = !bulk;
    setText('editor-title', { add: '添加域名', edit: '编辑域名', bulk: '批量粘贴' }[mode]);
    setText('editor-stage', mode === 'edit' ? '保存到草稿' : '加入草稿');
    updateWwwOption();
    showDialog('entry-dialog', bulk ? 'hosts' : 'host');
  }

  function previewItems(
    body: HTMLElement, heading: string, items: string[], className: string, limit = items.length,
  ) {
    if (!items.length) return;
    const group = node('section', undefined, 'preview-group ' + className);
    group.append(node('h4', heading));
    const list = node('ul');
    for (const item of items.slice(0, limit)) list.append(node('li', item));
    group.append(list);
    if (items.length > limit) {
      group.append(node('p', '另有 ' + (items.length - limit) + ' 条，以上显示前 ' + limit + ' 条。', 'hint'));
    }
    body.append(group);
  }

  function stagePreview(body: HTMLElement, result: ReturnType<typeof stageEntries>, limit?: number) {
    const addedKeys = new Set(result.added.map(entryKey));
    const addedSuffixes = suffixHosts(result.added);
    const suffixes = suffixHosts(result.entries);
    const coverage = result.entries.flatMap((entry) => {
      const coveringHost = coveringSuffix(entry, suffixes);
      return coveringHost && (addedKeys.has(entryKey(entry)) || addedSuffixes.has(coveringHost))
        ? [describeEntry(entry) + ' 已由 ' + coveringHost + ' 覆盖']
        : [];
    });
    previewItems(body, '将加入草稿 · ' + result.added.length, result.added.map(describeEntry), 'valid', limit);
    previewItems(body, '已在草稿或所选规则中', result.duplicates.map(describeEntry), 'warning', limit);
    previewItems(body, '覆盖关系', coverage, 'warning', limit);
  }

  function previewSuggestions(body: HTMLElement, suggestions: InputPreview['suggestions'],
    input: HTMLInputElement | HTMLTextAreaElement) {
    if (!suggestions.length) return;
    const group = node('section', undefined, 'preview-group');
    group.append(node('h4', '可选主域'));
    const list = node('ul');
    for (const { line, originalHost, suggestedRoot } of suggestions) {
      const prefix = editorMode === 'bulk' ? '第 ' + line + ' 行 · ' : '';
      const row = node('li');
      row.append(node('span', prefix + originalHost + ' '));
      const useRoot = node('button', '改为主域 ' + suggestedRoot, 'button quiet small preview-suggestion');
      useRoot.type = 'button';
      useRoot.setAttribute('aria-label', prefix + '将 ' + originalHost + ' 改为主域 ' + suggestedRoot);
      useRoot.onclick = () => {
        input.value = replaceSuggestedHost(input.value, line, suggestedRoot);
        void previewInput();
      };
      row.append(useRoot);
      list.append(row);
    }
    group.append(list);
    body.append(group);
  }

  async function previewInput() {
    const input = editorMode === 'bulk' ? hosts : host;
    const text = input.value;
    clearInputPreview();
    if (!text.trim()) {
      message('editor-error', '请输入域名或 HTTP(S) 网址。');
      input.focus();
      return;
    }
    await withBusy(async () => {
      try {
        const matchKind: MatchKind = suffix.checked ? 'suffix' : 'exact';
        const normalized = await invoke<InputPreview>('preview_inputs', {
          text, matchKind, stripWww: suffix.checked && stripWww.checked,
        });
        const result = stageEntries(draft, normalized.entries, originalEntry);
        const body = el('editor-preview-body');
        body.replaceChildren();
        stagePreview(body, result);
        previewItems(body, '已自动去掉 www. 前缀', normalized.adjustments.map((adjustment) =>
          (editorMode === 'bulk' ? '第 ' + adjustment.line + ' 行 · ' : '')
          + adjustment.originalHost + ' → ' + adjustment.normalizedHost,
        ), 'valid');
        previewSuggestions(body, normalized.suggestions, input);
        const nonblank = text.split(/\r?\n/).filter((line) => line.trim()).length;
        const repeated = nonblank - normalized.errors.length - normalized.entries.length;
        if (repeated > 0) body.append(node('p', '粘贴内容中的 ' + repeated + ' 条重复输入已合并。', 'hint'));
        previewItems(body, '格式错误', normalized.errors.map((error) =>
          '第 ' + error.line + ' 行 · ' + error.message,
        ), 'invalid');
        if (normalized.errors.length && result.added.length) {
          body.append(node('p', '可以修正错误后重新预览，也可以先加入有效条目。', 'hint'));
        }
        editorStage = result.added.length ? result.entries : undefined;
        button('editor-stage').disabled = !editorStage;
        el('editor-preview').hidden = false;
        el('editor-preview-title').focus();
      } catch (error) {
        message('editor-error', errorText(error));
      }
    });
  }

  function selectedImportRows(): Set<number> {
    return new Set([...el('import-rules').querySelectorAll<HTMLInputElement>(':checked')]
      .map((checkbox) => Number(checkbox.value)));
  }

  function clearImportPreview() {
    importStage = undefined;
    el('import-preview').hidden = true;
    button('import-stage').disabled = true;
  }

  function updateImportWwwOption() {
    const includesSubdomains = input('import-suffix').checked;
    el('import-strip-label').hidden = !includesSubdomains;
    input('import-strip-www').disabled = !includesSubdomains;
  }

  function groupImportBlock(file: UnifiedImportFile): string {
    const location = routingLocation(base);
    if (!location) return '请先连接可写的 v2rayN 文件夹，再导入路由组。';
    if (file.groupError) return file.groupError;
    if (!file.catalog || !sameRoutingLocation(location, file.catalog)) {
      return '无法读取当前路由组，请重新读取数据库。';
    }
    if (!file.catalog.canWrite) return '当前 v2rayN 数据库为只读，无法导入路由组。';
    if (!file.group || !file.cacheToken) return '此文件无法作为路由组导入。';
    return '';
  }

  function importTargetBlock(file: UnifiedImportFile, target: ExchangeTarget): string {
    return target === 'group' ? groupImportBlock(file)
      : personalImportBlock(base) || (file.personal ? '' : '此文件无法提取个人域名。');
  }

  function showImportTarget() {
    const file = importSource?.kind === 'file' ? importSource.file : undefined;
    const block = file ? importTargetBlock(file, importTarget) : personalImportBlock(base);
    const personal = importTarget === 'personal';
    const groupError = file?.kind === 'dualV2rayn' && personal && routingLocation(base) ? file.groupError : '';
    message('import-target-message', block || groupError || '');
    el('import-personal-panel').hidden = !personal || !!block;
    el('import-group-panel').hidden = personal || !file?.group;
    el('group-import-form').hidden = !!block;
    button('import-check').hidden = !personal || !!block
      || (importSource?.kind !== 'profile' && !file?.personal?.rules.length);
    if (personal && !block) renderImportPreview();
    else if (!personal) renderGroupImport();
    syncControls();
  }

  async function openImport(source: 'file' | 'profile') {
    if (!base) return;
    const fromProfile = source === 'profile';
    const expectedRevision = base.revision;
    await withBusy(async () => {
      try {
        if (fromProfile) {
          const rules = await invoke<ImportRule[]>('list_profile_import_rules', { expectedRevision });
          importSource = { kind: 'profile', rules };
        } else {
          const file = await invoke<UnifiedImportFile | null>('select_unified_import');
          if (!file) return;
          if (file.catalog && sameRoutingLocation(routingLocation(base), file.catalog)) groupCatalog = file.catalog;
          importSource = { kind: 'file', file, stale: false };
        }

        const file = importSource.kind === 'file' ? importSource.file : undefined;
        const personal = file?.personal;
        const rules = importSource.kind === 'profile' ? importSource.rules : personal?.rules ?? [];
        const hasRows = fromProfile || personal?.format === 'v2rayn' && rules.length > 0;
        const personalBlock = file ? importTargetBlock(file, 'personal') : '';
        const groupBlock = file ? importTargetBlock(file, 'group') : '';
        const targets = file
          ? importTargetOptions(file.kind, file.defaultTarget, !personalBlock, !groupBlock)
          : importTargetOptions('personalOnly', 'personal', true, false);
        importTarget = targets.defaultTarget;
        setText('import-title', fromProfile ? '从其他规则导入' : '导入');
        el('import-file').hidden = !file;
        setText('import-format', file?.kind === 'dualV2rayn' ? groupFormatLabel.native
          : file?.group ? groupFormatLabel[file.group.format] : personal ? formatLabel[personal.format] : '');
        setText('import-filename', file?.fileName ?? '');
        el('import-target-options').hidden = file?.kind !== 'dualV2rayn';
        for (const [target, canImport, block] of [
          ['personal', targets.personal, personalBlock], ['group', targets.group, groupBlock],
        ] as const) {
          const control = input('import-target-' + target);
          control.checked = target === importTarget;
          control.disabled = !canImport;
          if (control.parentElement) control.parentElement.title = block;
        }
        setText('import-description', fromProfile
          ? '勾选来源规则，将其中的域名复制到当前目标规则的草稿。'
          : hasRows ? '勾选要导入的代理规则，再预览所选域名。'
          : '确认后将更新草稿。');
        input('import-merge').checked = true;
        setText('import-stage', '加入草稿');
        input('import-exact').checked = true;
        input('import-strip-www').checked = true;
        el('import-mode').hidden = fromProfile;
        el('import-text-options').hidden = !personal?.hasUnprefixedLines;
        updateImportWwwOption();
        message('import-error', '');
        message('group-import-error', '');
        importTextPreviewReady = true;
        importRowsPreviewed = false;
        clearImportPreview();

        const list = el('import-rules');
        list.hidden = !hasRows;
        list.replaceChildren();
        if (fromProfile && !rules.length) list.append(node('p', '本方案无其他可导入的域名。', 'hint'));
        for (const rule of rules) {
          const option = node('label', undefined, 'import-rule');
          const checkbox = node('input');
          checkbox.type = 'checkbox';
          checkbox.value = String(rule.index);
          checkbox.onchange = () => {
            importRowsPreviewed = false;
            clearImportPreview();
            syncControls();
          };
          const position = positionLabel(rule.position);
          const details = node('span');
          details.append(
            node('strong', fromProfile ? ruleLabel(rule.index, rule.label) : rule.label),
            node('small', [position, rule.entries.length + ' 条可导入', rule.skipped.length + ' 条跳过']
              .filter(Boolean).join(' · ')),
          );
          option.append(checkbox, details);
          list.append(option);
        }
        if (file?.group) initializeGroupImport(file);
        showImportTarget();
        dialog('import-dialog').showModal();
      } catch (error) {
        if (!fromProfile) clearImportSession();
        if (fromProfile && isConflict(error)) {
          markConflict();
          el('conflict-title').focus();
        } else status('导入失败。' + errorText(error), 'warning');
      }
    });
    if (!dialog('import-dialog').open) return;
    const file = importSource?.kind === 'file' ? importSource.file : undefined;
    if (file && importTargetBlock(file, importTarget)) button('import-cancel').focus();
    else if (importTarget === 'group') input('group-import-name').focus();
    else (el('import-rules').querySelector<HTMLInputElement>('input')
      ?? (fromProfile ? button('import-cancel') : input('import-merge'))).focus();
  }

  function renderImportPreview() {
    if (!importSource || !importTextPreviewReady || importTarget !== 'personal' || personalImportBlock(base)) return;
    const file = importSource.kind === 'file' ? importSource.file.personal : undefined;
    const rows = importSource.kind === 'profile' ? importSource.rules : file?.rules ?? [];
    const selectRows = importSource.kind === 'profile' || file?.format === 'v2rayn' && rows.length > 0;
    if (selectRows && !importRowsPreviewed) {
      setText('import-stage', input('import-replace').checked ? '替换草稿' : '加入草稿');
      return;
    }
    const mode = file && input('import-replace').checked ? 'replace' : 'merge';
    const result = selectRows
      ? stageImport(draft, rows, selectedImportRows(), mode)
      : { ...stageImportEntries(draft, file?.entries ?? [], mode), skipped: [] };
    const errors = file?.errors ?? [];
    const adjustments = file?.adjustments ?? [];
    const validEmptyFile = !!file && !selectRows && errors.length === 0;
    const mayStage = result.added.length > 0 || result.removed.length > 0;
    const mayReplace = result.entries.length > 0 || validEmptyFile;
    const body = el('import-preview-body');
    const limit = 100;
    body.replaceChildren();
    if (mode === 'merge') {
      stagePreview(body, result, limit);
    } else if (mayReplace) {
      const summary = node('p', '将新增 ' + result.added.length + ' 条 · 将移除 ' + result.removed.length + ' 条',
        result.removed.length ? 'import-removal' : 'hint');
      body.append(summary);
      previewItems(body, '新增到草稿', result.added.map(describeEntry), 'valid', limit);
      previewItems(body, '从草稿移除', result.removed.map(describeEntry), 'invalid', limit);
      previewItems(body, '文件中的重复项已合并', result.duplicates.map(describeEntry), 'warning', limit);
    }
    previewItems(body, '已自动去掉 www. 前缀', adjustments.map(({ line, originalHost, normalizedHost }) =>
      '第 ' + line + ' 行 · ' + originalHost + ' → ' + normalizedHost), 'valid', limit);
    previewItems(body, '跳过的内容', result.skipped, 'warning', limit);
    previewItems(body, '格式错误', errors.map(({ line, message: text }) =>
      '第 ' + line + ' 行 · ' + text), 'invalid', limit);
    if (mode === 'replace' && !mayReplace) {
      body.append(node('p', '没有可导入的有效域名，无法替换草稿。', 'hint'));
    } else if (!mayStage) {
      body.append(node('p', '导入后草稿无变化。', 'hint'));
    }
    importStage = mayStage && (mode === 'merge' || mayReplace) ? result.entries : undefined;
    setText('import-stage', mode === 'replace' ? '替换草稿' : '加入草稿');
    button('import-stage').disabled = !importStage;
    el('import-preview').hidden = false;
  }

  async function repreviewImportText() {
    const source = importSource;
    if (source?.kind !== 'file' || !source.file.cacheToken) return;
    const cacheToken = source.file.cacheToken;
    updateImportWwwOption();
    await withBusy(async () => {
      importTextPreviewReady = false;
      clearImportPreview();
      message('import-error', '');
      try {
        const matchKind: MatchKind = input('import-suffix').checked ? 'suffix' : 'exact';
        const stripWww = matchKind === 'suffix' && input('import-strip-www').checked;
        const preview = await invoke<ImportInspection>('repreview_import_text', { cacheToken, matchKind, stripWww });
        if (importSource !== source || !dialog('import-dialog').open) return;
        source.file.personal = preview;
        importTextPreviewReady = true;
        renderImportPreview();
      } catch (error) {
        message('import-error', errorText(error));
      }
    });
  }

  function clearImportSession() {
    const cacheToken = importSource?.kind === 'file' ? importSource.file.cacheToken : undefined;
    importSource = undefined;
    importStage = undefined;
    if (cacheToken) void invoke('clear_import_session', { cacheToken }).catch(() => {});
  }

  function closeImportDialog() {
    clearImportSession();
    dialog('import-dialog').close();
  }

  function exportSelection(): Entry[] {
    return input('export-saved').checked ? base?.entries ?? [] : draft;
  }

  function renderExportSummary() {
    const entries = exportSelection();
    const exact = entries.filter((entry) => entry.matchKind === 'exact').length;
    setText('export-summary', entries.length
      ? '共 ' + entries.length + ' 条 · 精确匹配 ' + exact + ' 条 · 包含子域 ' + (entries.length - exact) + ' 条'
      : '将导出空名单（0 条）。');
  }

  function showExportTarget(target: ExchangeTarget) {
    exportTarget = target;
    el('export-personal-panel').hidden = target !== 'personal';
    el('export-group-panel').hidden = target !== 'group';
    syncControls();
    if (target === 'group' && !groupExport?.catalog && !groupExport?.stale) void loadGroupExport();
  }

  function openExport() {
    const targets = exportTargetOptions(base);
    if (!base || !targets.defaultTarget) return;
    groupExport = { loading: false, stale: false };
    input('export-target-personal').checked = targets.defaultTarget === 'personal';
    input('export-target-personal').disabled = !targets.personal;
    input('export-target-group').checked = targets.defaultTarget === 'group';
    input('export-target-group').disabled = !targets.group;
    el('export-target-options').hidden = !targets.group;
    input('export-standard').checked = true;
    input('export-draft').checked = true;
    input('group-export-package').checked = true;
    el('export-scope').hidden = !hasChanges();
    setText('export-draft-label', '当前草稿（' + draft.length + ' 条，含未保存变更）');
    setText('export-saved-label', '已同步名单（' + base.entries.length + ' 条）');
    renderExportSummary();
    message('export-error', '');
    message('group-export-error', '');
    renderGroupExport();
    showExportTarget(targets.defaultTarget);
    showDialog('export-dialog', targets.group ? 'export-target-' + targets.defaultTarget : 'export-standard');
  }

  async function exportEntries() {
    await withBusy(async () => {
      message('export-error', '');
      const format = document.querySelector<HTMLInputElement>('#export-dialog [name="export-format"]:checked')
        ?.value as ExchangeFormat;
      try {
        const saved = await invoke<{ fileName: string; count: number } | null>('export_entries', {
          entries: exportSelection(), format,
        });
        if (!saved) return;
        dialog('export-dialog').close();
        status('已导出 ' + saved.count + ' 条域名到「' + saved.fileName + '」。', 'success');
      } catch (error) {
        message('export-error', errorText(error));
        status('导出失败。', 'warning');
      }
    });
    if (dialog('export-dialog').open) button('export-save').focus();
  }

  async function readGroupCatalog(): Promise<GroupList> {
    const catalog = await invoke<GroupList>('list_routing_groups');
    if (!sameRoutingLocation(routingLocation(base), catalog)) {
      throw new Error('路由数据库连接已变化，请重新读取。');
    }
    return catalog;
  }

  async function refreshGroupCatalog() {
    if (!routingLocation(base)) return;
    try {
      groupCatalog = await readGroupCatalog();
      message('group-error', '');
    } catch (error) {
      groupCatalog = undefined;
      message('group-error', errorText(error));
    }
  }

  function renderGroupDistribution(countId: string, distributionId: string, stats: GroupRuleStats) {
    setText(countId, '共 ' + stats.total + ' 条规则');
    el(distributionId).replaceChildren(...groupDistribution(stats).map(([label, count]) => {
      const cell = node('div');
      cell.append(node('dt', label), node('dd', String(count)));
      return cell;
    }));
  }

  function renderGroupExport() {
    const group = groupExport?.catalog?.groups.find(({ id }) => id === groupExport?.groupId);
    el('group-export-content').hidden = !groupExport?.catalog || !!groupExport.loading;
    el('group-export-loading').hidden = !groupExport?.loading;
    button('group-export-retry').hidden = !groupExport?.stale || groupExport.loading;
    el('group-export-preview').hidden = !group;
    if (group) {
      renderGroupDistribution('group-export-count', 'group-export-distribution', group.stats);
      message('group-export-hot', group.hotReload ? '个人域名将在导出文件中内联展开。' : '');
      el('group-export-draft').hidden = !hasChanges() || group.id !== base?.connection?.profileId;
    }
    syncControls();
  }

  async function loadGroupExport() {
    const selected = groupExport;
    if (!selected || selected.loading || !routingLocation(base)) return;
    selected.loading = true;
    message('group-export-error', '');
    renderGroupExport();
    try {
      const catalog = await readGroupCatalog();
      if (groupExport !== selected || !dialog('export-dialog').open) return;
      const defaultGroup = catalog.groups.find(({ id }) => id === selected.groupId)
        ?? catalog.groups.find(({ active }) => active) ?? catalog.groups[0];
      selected.catalog = catalog;
      selected.groupId = defaultGroup?.id;
      selected.stale = false;
      const list = el('group-export-list');
      list.replaceChildren(...catalog.groups.map((group) => {
        const option = node('label', undefined, 'import-rule');
        const control = node('input');
        control.type = 'radio';
        control.name = 'group-export-select';
        control.checked = group.id === defaultGroup?.id;
        control.onchange = () => {
          if (groupExport !== selected || !control.checked) return;
          selected.groupId = group.id;
          renderGroupExport();
        };
        const details = node('span');
        details.append(node('strong', group.remarks), node('small', group.ruleCount + ' 条规则'));
        const badges = groupBadges(group);
        if (badges.length) {
          const row = node('span', undefined, 'group-row-badges');
          for (const badge of badges) {
            row.append(node('span', badge, badge === '活动方案' ? 'group-badge active' : 'group-badge'));
          }
          details.append(row);
        }
        option.append(control, details);
        return option;
      }));
      if (!catalog.groups.length) list.append(node('p', '没有可导出的路由组。', 'hint'));
    } catch (error) {
      if (groupExport === selected && dialog('export-dialog').open) {
        selected.stale = true;
        message('group-export-error', errorText(error));
      }
    } finally {
      selected.loading = false;
      if (groupExport === selected && dialog('export-dialog').open) renderGroupExport();
    }
  }

  async function exportRoutingGroup() {
    const selected = groupExport;
    if (!selected?.groupId || selected.stale || selected.loading || !selected.catalog) return;
    const expectedRevision = selected.catalog.groupsRevision;
    const format: GroupFormat = input('group-export-native').checked ? 'native' : 'package';
    await withBusy(async () => {
      message('group-export-error', '');
      try {
        const result = await invoke<{ fileName: string; count: number } | null>('export_routing_group', {
          groupId: selected.groupId,
          format,
          expectedRevision,
        });
        if (!result) return;
        dialog('export-dialog').close();
        status('已导出 ' + result.count + ' 条规则到「' + result.fileName + '」。', 'success');
      } catch (error) {
        selected.stale = isConflict(error);
        message('group-export-error', errorText(error));
        renderGroupExport();
      }
    });
  }

  function groupOverwriteTarget(catalog?: GroupList | null): RoutingGroup | undefined {
    const targetId = el<HTMLSelectElement>('group-overwrite-target').value;
    return catalog?.groups.find(({ id, locked, hotReload }) => id === targetId && !locked && !hotReload);
  }

  function groupImportOptions() {
    const source = importSource?.kind === 'file' ? importSource : undefined;
    const file = source?.file;
    if (!source || !file?.group || !file.catalog || source.stale || groupImportBlock(file)) return undefined;

    const domainStrategy = file.group.format === 'native'
      ? el<HTMLSelectElement>('group-import-domain-strategy').value : undefined;
    if (input('group-import-overwrite').checked) {
      const target = groupOverwriteTarget(file.catalog);
      if (!target) return undefined;
      return { mode: 'overwrite', targetId: target.id, makeActive: false };
    }
    const remarks = input('group-import-name').value.trim();
    if (!remarks) return undefined;
    const makeActive = file.catalog.supportsActivation && input('group-import-active').checked;
    return { mode: 'create', remarks, domainStrategy, makeActive };
  }

  function renderGroupImport() {
    const file = importSource?.kind === 'file' ? importSource.file : undefined;
    const group = file?.group;
    if (!file || !group || importTarget !== 'group') return;
    const overwrite = input('group-import-overwrite').checked;
    const target = groupOverwriteTarget(file.catalog);
    const activation = !!file.catalog?.supportsActivation;
    el('group-create-fields').hidden = overwrite;
    el('group-overwrite-fields').hidden = !overwrite;
    el('group-create-strategy').hidden = group.format !== 'native';
    el('group-activation-label').hidden = !activation;
    el('group-activation-help').hidden = activation;
    setText('import-stage', overwrite ? '确认覆盖分组' : '新建分组');
    setText('group-overwrite-summary', target
      ? '将「' + target.remarks + '」从 ' + target.ruleCount + ' 条规则替换为 ' + group.stats.total
        + ' 条。分组名称保留。'
      : '请选择可覆盖的目标分组。');
    const strategy = overwrite
      ? group.domainStrategy || '保留目标值'
      : group.format === 'native' ? el<HTMLSelectElement>('group-import-domain-strategy').value
      : group.domainStrategy || '未指定';
    setText('group-import-strategy',
      '域名策略 ' + strategy + (group.domainStrategy4Singbox ? ' · sing-box ' + group.domainStrategy4Singbox : ''));
    el('group-import-draft').hidden = !hasChanges() || !(target?.id === base?.connection?.profileId
      || (!overwrite && activation && input('group-import-active').checked));
    syncControls();
  }

  function initializeGroupImport(file: UnifiedImportFile) {
    const group = file.group;
    if (!group) return;
    const groups = file.catalog?.groups ?? [];
    renderGroupDistribution('group-import-count', 'group-import-distribution', group.stats);
    input('group-import-create').checked = true;
    input('group-import-overwrite').disabled = !groups.some(({ locked, hotReload }) => !locked && !hotReload);
    input('group-import-active').checked = false;
    input('group-import-name').value = groupDefaultRemarks(
      group.remarks, file.fileName, groups.map(({ remarks }) => remarks),
    );
    el<HTMLSelectElement>('group-import-domain-strategy').value = 'AsIs';
    const placeholder = node('option', '选择要覆盖的分组');
    placeholder.value = '';
    placeholder.selected = true;
    el('group-overwrite-target').replaceChildren(placeholder, ...groups.map((group) => {
      const option = node('option', group.remarks + ' · ' + group.ruleCount + ' 条'
        + (group.locked ? ' · 已锁定' : '') + (group.hotReload ? ' · 热重载托管中' : ''));
      option.value = group.id;
      option.disabled = group.locked || group.hotReload;
      return option;
    }));
  }

  async function refreshAfterGroupMutation(result: GroupMutation, undo = false) {
    const outcome = undo ? '已撤销「' + result.remarks + '」的路由组导入。'
      : result.changed === false ? '路由组「' + result.remarks + '」内容一致，无变更。'
        : '已导入路由组「' + result.remarks + '」。';
    if (result.affectedActive) {
      message('group-notice', '活动路由组已有更新。请在 v2rayN 按 F5 或点击「重启服务」应用。');
    }
    try {
      const latest = await invoke<Snapshot>('load_list');
      if (base && groupRefreshConflicts(base, latest, hasChanges())) {
        markConflict(!sameSource(base, latest));
        status(outcome + ' 个人域名草稿已保留，请重新核对。', 'warning');
        el('conflict-title').focus();
      } else {
        acceptSnapshot(latest, hasChanges() ? draft : latest.entries);
        status(outcome + (result.affectedActive ? ' 请按 F5 应用活动方案。' : ''), 'success');
      }
    } catch (error) {
      message('connection-error', '刷新名单失败。' + errorText(error));
      status(outcome + ' 请重新读取当前方案。', 'warning');
    }
    await refreshGroupCatalog();
  }

  async function importRoutingGroup() {
    const source = importSource?.kind === 'file' ? importSource : undefined;
    const file = source?.file;
    const options = groupImportOptions();
    if (!source || !file?.cacheToken || !file.catalog || !options) return;
    const { cacheToken, catalog } = file;
    await withBusy(async () => {
      message('group-import-error', '');
      try {
        const result = await invoke<GroupMutation>('import_routing_group', {
          cacheToken,
          options,
          expectedRevision: catalog.groupsRevision,
        });
        closeImportDialog();
        await refreshAfterGroupMutation(result);
      } catch (error) {
        const stale = isConflict(error);
        source.stale = stale;
        message('group-import-error', errorText(error) + (stale ? ' 请重新打开导入文件。' : ''));
      }
    });
  }

  async function openGroupUndo() {
    if (!routingLocation(base)) return;
    await withBusy(async () => {
      try {
        const catalog = await readGroupCatalog();
        groupCatalog = catalog;
        message('group-error', '');
        if (!catalog.canUndo || !catalog.canWrite) {
          message('group-error', '没有可撤销的路由组导入。');
          return;
        }
        groupUndoRevision = catalog.groupsRevision;
        openReview('undo-group-import');
      } catch (error) {
        message('group-error', errorText(error));
      }
    });
  }

  async function undoGroupImport() {
    if (!groupUndoRevision) return;
    const expectedRevision = groupUndoRevision;
    await withBusy(async () => {
      message('review-error', '');
      try {
        const result = await invoke<GroupMutation>('undo_routing_group_import', { expectedRevision });
        groupUndoRevision = undefined;
        dialog('review-dialog').close();
        await refreshAfterGroupMutation(result, true);
      } catch (error) {
        const stale = isConflict(error);
        if (stale) groupUndoRevision = undefined;
        message('review-error', errorText(error) + (stale ? ' 请重新打开撤销确认。' : ''));
      }
    });
  }

  function openTargetRules() {
    const connection = base?.connection;
    if (!connection) return;
    targetChoice = undefined;
    targetAck.checked = false;
    el('target-anchor-confirm').hidden = true;
    message('target-error', '');
    setText('target-title', connection.needsTargetSelection ? '选择目标规则' : '切换目标规则');
    const list = el('target-options');
    list.replaceChildren();

    function appendTarget(
      choice: Pick<RuleCandidate, 'targetRule' | 'containsGfw'>, title: string, summary: string,
    ) {
      const current = sameTarget(choice.targetRule, connection?.targetRule ?? null);
      const option = node('label', undefined, 'import-rule');
      const input = node('input');
      input.type = 'radio';
      input.name = 'target-choice';
      input.disabled = current;
      input.onchange = () => {
        targetChoice = choice;
        targetAck.checked = false;
        el('target-anchor-confirm').hidden = !choice.containsGfw;
        message('target-error', '');
        syncControls();
      };
      const details = node('span');
      details.append(node('strong', title + (current ? '（当前目标）' : '')), node('small', summary));
      if (choice.containsGfw) details.append(node('small', '含内置 geosite:gfw 主规则', 'rule-warning'));
      option.append(input, details);
      list.append(option);
    }

    for (const candidate of connection.candidates) {
      const summary = [positionLabel(candidate.position), candidate.personalCount + ' 条个人域名',
        candidate.preservedPatternCount + ' 个保留项', candidate.enabled ? '已启用' : '已停用'];
      appendTarget(candidate, ruleLabel(candidate.index, candidate.label), summary.filter(Boolean).join(' · '));
    }
    if (!connection.candidates.some((candidate) =>
      candidate.enabled && !candidate.containsGfw && candidate.label === 'GFW 名单管理器')) {
      appendTarget({ targetRule: { kind: 'createManaged' }, containsGfw: false }, '新建专属规则',
        '首次同步非空名单时在 geosite:gfw 之前创建。');
    }
    syncControls();
    showDialog('target-dialog', 'target-title');
  }

  function requestTargetRuleChange() {
    if (hasChanges()) openReview('choose-target');
    else openTargetRules();
  }

  async function selectTargetRule() {
    if (!base || !targetChoice || button('target-confirm').disabled) return;
    const { targetRule } = targetChoice;
    const expectedRevision = base.revision;
    await withBusy(async () => {
      message('target-error', '');
      try {
        const next = await invoke<Snapshot>('select_target_rule', { targetRule, expectedRevision });
        acceptSnapshot(next);
        status('已绑定目标规则，读取了 ' + next.entries.length + ' 条个人域名。', 'success');
        dialog('target-dialog').close();
      } catch (error) {
        if (isConflict(error)) {
          markConflict();
          dialog('target-dialog').close();
          el('conflict-title').focus();
        } else message('target-error', errorText(error));
      }
    });
    if (!dialog('target-dialog').open && !conflict) search.focus();
  }

  function renderBinding() {
    if (bindingPaths) {
      setText('mapping-path', bindingPaths.mappingPath);
      setText('rules-path', bindingPaths.rulesPath);
      setText('data-dir', bindingPaths.dataDir);
    }
    el('binding-paths').hidden = !bindingPaths;
    button('binding-reveal').disabled = !bindingPaths;
    button('binding-initialize').hidden = !!bindingPaths;
  }

  async function changeSource(action: 'choose-folder' | 'disconnect') {
    const disconnect = action === 'disconnect';
    await withBusy(async () => {
      message('connection-error', '');
      try {
        const next = disconnect
          ? await invoke<Snapshot>('disconnect_v2rayn')
          : await invoke<Snapshot | null>('choose_v2rayn_folder');
        if (!next) return;
        acceptSnapshot(next);
        await refreshGroupCatalog();
        if (next.connection?.needsTargetSelection) pendingStatus();
        else status(disconnect ? '已切换到离线名单。'
          : next.groupConnection && !next.connection ? '已连接路由数据库。'
          : '已从目标规则读取 ' + next.entries.length + ' 条域名。', 'success');
      } catch (error) {
        message('connection-error', errorText(error));
        status(disconnect ? '离线名单读取失败。' : 'v2rayN 接入失败。', 'warning');
      }
    });
    button('connection-select').focus();
  }

  function requestSourceChange(action: 'choose-folder' | 'disconnect') {
    if (hasChanges()) openReview(action);
    else void changeSource(action);
  }

  async function runRuntimeCommand(command: RuntimeCommand, enabled?: boolean) {
    if (!base?.connection || conflict) return;
    const before = base;
    const expectedRevision = before.revision;
    const review = dialog('review-dialog').open;
    const errorId = review ? 'review-error' : 'connection-error';
    const [progress, success] = {
      restart_v2rayn: ['正在重启 v2rayN 并等待生成内核配置…', '已重新启动 v2rayN。'],
      set_auto_restart: ['正在保存自动重启设置…', enabled ? '已开启同步后自动重启。' : '已关闭同步后自动重启。'],
      check_runtime_status: ['正在核验内核配置…', '已更新内核配置核验结果。'],
    }[command];
    await withBusy(async () => {
      message(errorId, '');
      status(progress);
      try {
        const next = await invoke<Snapshot>(command, { expectedRevision, ...(enabled === undefined ? {} : { enabled }) });
        const dirty = hasChanges();
        const changedSource = !sameSource(before, next);
        const delta = diffEntries(before.entries, next.entries);
        if (dirty && (changedSource || before.revision !== next.revision || delta.added.length || delta.removed.length)) {
          if (review) dialog('review-dialog').close();
          markConflict(changedSource);
          el('conflict-title').focus();
          return;
        }
        acceptSnapshot(next, dirty ? draft : next.entries);
        const outcome = command === 'restart_v2rayn' && next.connection?.runtimeNotice
          ? '已发起 v2rayN 启动。' : success;
        status(outcome + (dirty ? '草稿待同步。' : ''), 'success');
        if (review) dialog('review-dialog').close();
      } catch (error) {
        if (isConflict(error)) {
          if (review) dialog('review-dialog').close();
          markConflict();
          el('conflict-title').focus();
          return;
        }
        const code = error && typeof error === 'object' && 'code' in error ? error.code : undefined;
        let description = errorText(error);
        if (command === 'restart_v2rayn') {
          if (code === 'not_running') description += ' 请先打开已连接目录中的 v2rayN，再核验内核配置。';
          else if (!description.includes('F5')) description += ' 可在 v2rayN 窗口按 F5，再核验内核配置。';
        }
        message(errorId, description);
        status(command === 'restart_v2rayn' ? 'v2rayN 重启未完成。' : '操作未完成。', 'warning');
      }
    });
    if (review && !dialog('review-dialog').open && !conflict) button('connection-runtime-check').focus();
  }

  function openReview(action: ReviewAction) {
    reviewAction = action;
    message('review-error', '');
    const connection = base?.connection;
    const destination = connection ? 'v2rayN 的「' + connection.profileName + '」方案' : '离线名单';
    const target = connection ? destination + '中的「' + el('target-label').textContent + '」' : destination;
    const restartOnSync = connection?.autoRestart && connection.syncMode === 'inline' && connection.active
      ? '写入后会重启 v2rayN，代理连接可能短暂中断。' : '';
    const content = {
      apply: {
        title: connection ? '核对并同步到 v2rayN' : '核对并保存离线名单',
        description: '将在' + target + '中新增 ' + changes.added.length + ' 条、移除 '
          + changes.removed.length + ' 条。' + (draft.length ? '' : '保存后，个人名单将为空。') + restartOnSync,
        confirm: connection ? '确认同步' : '确认保存',
      },
      restore: {
        title: '恢复上一版',
        description: '将' + destination + '恢复到上次保存前的版本。'
          + (hasChanges() ? '当前草稿改动也会被放弃。' : '') + restartOnSync,
        confirm: '确认恢复',
      },
      clear: {
        title: '清空名单',
        description: '将从草稿中移除全部 ' + draft.length + ' 条域名。变更会在'
          + (connection ? '确认同步' : '确认保存') + '后写入' + target + '。',
        confirm: '清空草稿名单',
      },
      'choose-folder': {
        title: connection ? '切换 v2rayN 文件夹' : '接入 v2rayN',
        description: '当前有未保存的草稿。成功读取所选文件夹后，将放弃这份草稿。你也可以取消并先保存草稿。',
        confirm: '继续选择文件夹',
      },
      disconnect: {
        title: '断开 v2rayN 连接',
        description: '当前有未同步的草稿。切换到离线名单后，将放弃这份草稿。你也可以取消并先同步草稿。',
        confirm: '断开并放弃草稿',
      },
      'choose-target': {
        title: '切换目标规则',
        description: '当前有未同步的草稿。成功绑定其他目标规则后，将放弃这份草稿。你也可以取消并先同步草稿。',
        confirm: '继续选择规则',
      },
      restart_v2rayn: {
        title: '重启 v2rayN',
        description: '将关闭并重新启动已连接目录中的 v2rayN。代理连接可能短暂中断。'
          + (hasChanges() ? '当前草稿须另行同步。' : ''),
        confirm: '确认重启',
      },
      set_auto_restart: {
        title: '开启同步后自动重启',
        description: '直写规则同步成功后会自动重启活动方案所在的 v2rayN。每次重启可能短暂中断代理连接。'
          + (hasChanges() ? '当前草稿将在确认同步时写入。' : ''),
        confirm: '开启自动重启',
      },
      'undo-group-import': {
        title: '撤销上次组导入',
        description: (groupCatalog?.undoTarget ? '将撤销「' + groupCatalog.undoTarget + '」的组导入。' : '')
          + '新建的分组会删除，覆盖的分组会恢复到导入前。'
          + (hasChanges() ? '当前个人域名草稿会保留。' : ''),
        confirm: '确认撤销',
      },
    }[action];
    setText('review-title', content.title);
    setText('review-description', content.description);
    setText('review-confirm', content.confirm);
    if (action === 'apply') renderDiff(el('review-diff'), changes);
    else el('review-diff').hidden = true;
    showDialog('review-dialog', 'review-title');
  }

  async function confirmReview() {
    if (reviewAction === 'undo-group-import') {
      await undoGroupImport();
      return;
    }
    if (reviewAction === 'restart_v2rayn' || reviewAction === 'set_auto_restart') {
      await runRuntimeCommand(reviewAction, reviewAction === 'set_auto_restart' ? true : undefined);
      return;
    }
    if (reviewAction === 'choose-folder' || reviewAction === 'disconnect') {
      dialog('review-dialog').close();
      await changeSource(reviewAction);
      return;
    }
    if (reviewAction === 'choose-target') {
      dialog('review-dialog').close();
      openTargetRules();
      return;
    }
    if (reviewAction === 'clear') {
      draft = [];
      draftEdited();
      dialog('review-dialog').close();
      search.focus();
      return;
    }
    if (!base || conflict || personalImportBlock(base)) return;
    const expectedRevision = base.revision;
    const restore = reviewAction === 'restore';
    await withBusy(async () => {
      try {
        const next = restore
          ? await invoke<Snapshot>('restore_previous', { expectedRevision })
          : await invoke<Snapshot>('apply_list', { entries: draft, expectedRevision });
        acceptSnapshot(next);
        if (next.connection) {
          status(restore ? '已将上一版写入 v2rayN 方案。' : '变更已写入 v2rayN 方案。', 'success');
        } else {
          status(restore ? '已恢复上一版离线名单。' : '已保存离线名单。', 'success');
        }
        dialog('review-dialog').close();
      } catch (error) {
        if (isConflict(error)) {
          markConflict();
          dialog('review-dialog').close();
          el('conflict-title').focus();
        } else {
          message('review-error', errorText(error));
          status(restore ? '恢复失败。' : '保存失败。', 'warning');
        }
      }
    });
    if (!dialog('review-dialog').open && !conflict) search.focus();
  }

  search.oninput = () => {
    renderRows();
    syncControls();
  };
  button('entry-add').onclick = () => openEditor('add');
  button('entry-bulk').onclick = () => openEditor('bulk');
  button('clear-open').onclick = () => openReview('clear');
  button('apply-open').onclick = () => openReview('apply');
  button('restore-open').onclick = () => openReview('restore');
  button('review-confirm').onclick = confirmReview;
  button('load-retry').onclick = () => readSnapshot(base ? 'refresh' : undefined);
  button('load-offline').onclick = () => requestSourceChange('disconnect');
  button('conflict-reload').onclick = () => readSnapshot('replace');
  button('conflict-merge').onclick = () => readSnapshot('merge');
  button('connection-select').onclick = () => requestSourceChange('choose-folder');
  button('connection-reload').onclick = () => readSnapshot('refresh');
  button('connection-disconnect').onclick = () => requestSourceChange('disconnect');
  button('group-export-retry').onclick = loadGroupExport;
  dialog('export-dialog').addEventListener('close', () => {
    if (!dialog('export-dialog').open) groupExport = undefined;
  });
  button('group-undo-open').onclick = openGroupUndo;
  for (const id of ['group-import-create', 'group-import-overwrite', 'group-import-active']) {
    input(id).onchange = renderGroupImport;
  }
  input('group-import-name').oninput = syncControls;
  el<HTMLSelectElement>('group-overwrite-target').onchange = renderGroupImport;
  el<HTMLSelectElement>('group-import-domain-strategy').onchange = renderGroupImport;
  button('connection-restart').onclick = () => openReview('restart_v2rayn');
  button('connection-runtime-check').onclick = () => runRuntimeCommand('check_runtime_status');
  autoRestart.onchange = () => {
    const enabled = autoRestart.checked;
    autoRestart.checked = !!base?.connection?.autoRestart;
    if (enabled) openReview('set_auto_restart');
    else void runRuntimeCommand('set_auto_restart', false);
  };
  button('target-open').onclick = requestTargetRuleChange;
  targetAck.onchange = syncControls;
  button('target-confirm').onclick = selectTargetRule;
  el<HTMLFormElement>('editor-form').onsubmit = (event) => {
    event.preventDefault();
    void previewInput();
  };
  host.oninput = clearInputPreview;
  hosts.oninput = clearInputPreview;
  suffix.onchange = updateWwwOption;
  stripWww.onchange = clearInputPreview;
  button('editor-stage').onclick = () => {
    if (!editorStage) return;
    draft = editorStage;
    draftEdited();
    dialog('entry-dialog').close();
    search.focus();
  };
  button('import-open').onclick = () => openImport('file');
  button('profile-import-open').onclick = () => openImport('profile');
  for (const target of ['personal', 'group'] as const) {
    input('import-target-' + target).onchange = () => {
      importTarget = target;
      showImportTarget();
    };
    input('export-target-' + target).onchange = () => showExportTarget(target);
  }
  for (const id of ['import-merge', 'import-replace']) input(id).onchange = renderImportPreview;
  for (const id of ['import-exact', 'import-suffix', 'import-strip-www']) input(id).onchange = repreviewImportText;
  button('import-check').onclick = () => {
    if (!selectedImportRows().size) return;
    importRowsPreviewed = true;
    renderImportPreview();
    el('import-preview-title').focus();
  };
  button('import-cancel').onclick = closeImportDialog;
  dialog('import-dialog').addEventListener('cancel', (event) => {
    event.preventDefault();
    if (!busy) closeImportDialog();
  });
  dialog('import-dialog').addEventListener('close', () => {
    if (!dialog('import-dialog').open) clearImportSession();
  });
  button('import-stage').onclick = () => {
    if (importTarget === 'group') return importRoutingGroup();
    if (!importStage || personalImportBlock(base)) return;
    draft = importStage;
    draftEdited();
    closeImportDialog();
    search.focus();
  };
  button('export-open').onclick = openExport;
  button('export-save').onclick = () => exportTarget === 'group' ? exportRoutingGroup() : exportEntries();
  input('export-draft').onchange = renderExportSummary;
  input('export-saved').onchange = renderExportSummary;
  button('binding-open').onclick = () => {
    renderBinding();
    message('binding-error', '');
    showDialog('binding-dialog', bindingPaths ? 'binding-reveal' : 'binding-initialize');
  };
  button('binding-initialize').onclick = async () => {
    await withBusy(async () => {
      try {
        bindingPaths = await invoke<BindingPaths>('initialize_binding');
        renderBinding();
        message('binding-error', '');
      } catch (error) {
        message('binding-error', errorText(error));
      }
    });
    if (bindingPaths) button('binding-reveal').focus();
  };
  button('binding-reveal').onclick = () => withBusy(async () => {
    try {
      await invoke('reveal_binding');
      message('binding-error', '');
    } catch (error) {
      message('binding-error', errorText(error));
    }
  });
  for (const [id, cancel] of [
    ['entry-dialog', 'editor-cancel'],
    ['target-dialog', 'target-cancel'],
    ['export-dialog', 'export-cancel'],
    ['binding-dialog', 'binding-close'],
    ['review-dialog', 'review-cancel'],
  ]) {
    button(cancel).onclick = () => dialog(id).close();
    dialog(id).addEventListener('cancel', (event) => {
      if (busy) event.preventDefault();
    });
  }
  renderConnection();
  for (const modal of document.querySelectorAll('dialog')) {
    modal.addEventListener('close', flushQuickRefresh);
  }
  void getCurrentWebviewWindow().listen('list-updated', () => {
    pendingQuickRefresh = true;
    flushQuickRefresh();
  }).catch((error) => {
    status(errorText(error), 'warning');
  });
  void readSnapshot();
}

if (typeof document !== 'undefined') start();
