import { invoke } from '@tauri-apps/api/core';

type MatchKind = 'exact' | 'suffix';

interface Entry {
  host: string;
  matchKind: MatchKind;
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
}

interface InputPreview {
  entries: Entry[];
  errors: Array<{ line: number; message: string }>;
}

interface ImportRule {
  index: number;
  label: string;
  position?: RulePosition;
  entries: Entry[];
  skipped: string[];
}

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

export function coveringSuffix(entry: Entry, suffixes: ReadonlySet<string>): string | undefined {
  let host = entry.host;
  if (entry.matchKind === 'exact' && suffixes.has(host)) return host;
  for (let dot = host.indexOf('.'); dot >= 0; dot = host.indexOf('.')) {
    host = host.slice(dot + 1);
    if (suffixes.has(host)) return host;
  }
  return undefined;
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

export function stageImport(draft: Entry[], rules: ImportRule[], selected: ReadonlySet<number>) {
  const chosen = rules.filter((rule) => selected.has(rule.index));
  return {
    ...stageEntries(draft, chosen.flatMap((rule) => rule.entries)),
    skipped: chosen.flatMap((rule) => rule.skipped),
  };
}

function sameTarget(left: TargetRuleRef | null, right: TargetRuleRef | null): boolean {
  if (!left || !right) return !left && !right;
  return left.kind === right.kind
    && (left.kind === 'createManaged' || ('value' in right && left.value === right.value));
}

export function sameSource(before: Snapshot, after: Snapshot): boolean {
  const left = before.connection;
  const right = after.connection;
  if (!left || !right) return !left && !right;
  return left.folder === right.folder && left.databasePath === right.databasePath
    && left.profileId === right.profileId && sameTarget(left.targetRule, right.targetRule)
    && (left.targetRule?.kind !== 'byIndex'
      || (Boolean(left.targetRuleGuard) && left.targetRuleGuard === right.targetRuleGuard));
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
  const dialog = (id: string) => el<HTMLDialogElement>(id);
  const setText = (id: string, value: string) => { el(id).textContent = value; };
  const search = el<HTMLInputElement>('search');
  const host = el<HTMLInputElement>('host');
  const hosts = el<HTMLTextAreaElement>('hosts');
  const suffix = el<HTMLInputElement>('suffix');
  const targetAck = el<HTMLInputElement>('target-anchor-ack');

  let base: Snapshot | undefined;
  let draft: Entry[] = [];
  let changes: Changes = { added: [], removed: [] };
  let busy = false;
  let conflict = false;
  let sourceChanged = false;
  let editorMode: 'add' | 'edit' | 'bulk' = 'add';
  let originalEntry: Entry | undefined;
  let editorStage: Entry[] | undefined;
  let importStage: Entry[] | undefined;
  let importRules: ImportRule[] = [];
  let targetChoice: Pick<RuleCandidate, 'targetRule' | 'containsGfw'> | undefined;
  let bindingPaths: BindingPaths | undefined;
  type ReviewAction = 'apply' | 'restore' | 'clear' | 'choose-folder' | 'disconnect' | 'choose-target';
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
    const canEdit = canRead && connection?.canWrite !== false && !connection?.needsTargetSelection;
    search.disabled = !canRead || !!connection?.needsTargetSelection;
    for (const id of ['entry-add', 'entry-bulk', 'import-open']) button(id).disabled = !canEdit;
    button('profile-import-open').disabled = !canEdit || conflict || !connection?.otherImportableCount;
    button('target-open').disabled = !canRead || !connection || conflict;
    button('target-confirm').disabled = busy || !targetChoice || (targetChoice.containsGfw && !targetAck.checked);
    button('clear-open').disabled = !canEdit || !draft.length;
    button('apply-open').disabled = !canEdit || conflict || !hasChanges();
    button('restore-open').disabled = !canEdit || conflict || !base?.canRestore;
    button('conflict-merge').disabled = busy || sourceChanged;
    for (const id of ['binding-open', 'load-retry', 'load-offline', 'conflict-reload',
      'connection-select', 'connection-reload', 'connection-disconnect']) {
      button(id).disabled = busy;
    }
    for (const id of ['editor-fields', 'import-fields', 'target-fields', 'binding-fields', 'review-fields']) {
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
    }
  }

  function showDialog(id: string, focusId: string) {
    dialog(id).showModal();
    el(focusId).focus();
  }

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
        : '添加域名，或导入 v2rayN 导出的路由 JSON。');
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
    const connected = !!connection;
    el('connection').dataset.connected = String(connected);
    setText('connection-title', connected ? '已连接 v2rayN' : '接入 v2rayN');
    setText('connection-select', connected ? '切换文件夹' : '选择 v2rayN 文件夹');
    button('connection-select').classList.toggle('primary', !connected);
    for (const id of ['connection-source', 'connection-target', 'connection-badge', 'connection-runtime',
      'connection-reload', 'connection-disconnect']) el(id).hidden = !connected;
    button('profile-import-open').hidden = !connection?.otherImportableCount || !!connection.needsTargetSelection;
    el('binding-open').hidden = connected;
    el('connection-intro').hidden = connected;
    setText('apply-open', connected ? '同步到 v2rayN' : '保存离线名单');
    setText('list-description', connected
      ? '在绑定的目标规则中管理个人代理域名。'
      : '也可以离线编辑并保存个人域名名单。');
    if (!connection) return;

    setText('connection-profile', connection.profileName);
    setText('connection-folder', connection.folder);
    setText('connection-database', connection.databasePath);
    const access = connection.needsTargetSelection ? ' · 待绑定' : connection.canWrite ? '' : ' · 只读';
    setText('connection-badge', (connection.active ? '活动方案' : '待切换方案') + access);
    el('connection-badge').dataset.tone = connection.active && connection.canWrite ? 'success' : 'warning';
    const { targetRule, targetRuleLabel, targetRuleIndex, targetRulePosition, candidates,
      needsTargetSelection, preservedPatternCount, otherImportableCount } = connection;
    el('connection-target').dataset.pending = String(needsTargetSelection);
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
        selected?.containsGfw ? '含内置 GFW 主规则' : ''].filter(Boolean).join(' · '));
    message('target-preserved', preservedPatternCount > 0
      ? '同步时保留同行的 ' + preservedPatternCount + ' 个非个人匹配项。' : '');
    setText('profile-import-open', '从其他规则导入（' + otherImportableCount + '）');
    const runtime = {
      current: 'v2rayN 生成的内核配置与当前方案一致。',
      inactive: '在 v2rayN 启用此 GFW 方案后，规则会随新配置加载。',
      pending: '请在 v2rayN 点击「重启服务」或按 F5，重新生成内核配置。',
      unverified: '运行配置尚未验证。如需重新加载，请在 v2rayN 点击「重启服务」或按 F5。',
    }[connection.runtimeStatus];
    setText('connection-runtime', runtime);
    el('connection-runtime').dataset.tone = connection.runtimeStatus === 'pending' ? 'warning' : 'neutral';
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

  async function readSnapshot(resolution?: 'merge' | 'replace' | 'refresh') {
    await withBusy(async () => {
      if (!base) renderRows();
      message('conflict-error', '');
      status('正在读取名单…');
      try {
        const latest = await invoke<Snapshot>('load_list');
        const changedSource = !!base && !sameSource(base, latest);
        if (base && ((resolution === 'merge' && changedSource)
          || (resolution === 'refresh' && hasChanges() && (changedSource || base.revision !== latest.revision)))) {
          markConflict(changedSource);
          el('conflict-title').focus();
          return;
        }
        const nextDraft = resolution === 'merge' && base
          ? rebaseDraft(base.entries, latest.entries, draft)
          : resolution === 'refresh' && hasChanges() ? draft : latest.entries;
        acceptSnapshot(latest, nextDraft);
        if (resolution === 'merge' && hasChanges()) {
          status('已读取并合并草稿，请重新核对变更。');
        } else if (hasChanges() || latest.connection?.needsTargetSelection) {
          pendingStatus();
        } else {
          status('已读取 ' + latest.entries.length + ' 条域名。');
        }
      } catch (error) {
        if (resolution === 'merge' || resolution === 'replace') message('conflict-error', errorText(error));
        else {
          setText('load-error-text', errorText(error));
          el('load-error').hidden = false;
          button('load-offline').hidden = !!base?.connection;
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

  function openEditor(mode: 'add' | 'edit' | 'bulk', entry?: Entry) {
    editorMode = mode;
    originalEntry = entry;
    const bulk = mode === 'bulk';
    host.value = entry?.host ?? '';
    hosts.value = '';
    suffix.checked = entry?.matchKind === 'suffix';
    host.hidden = bulk;
    el('host-label').hidden = bulk;
    hosts.hidden = !bulk;
    el('hosts-label').hidden = !bulk;
    setText('editor-title', { add: '添加域名', edit: '编辑域名', bulk: '批量粘贴' }[mode]);
    setText('editor-stage', mode === 'edit' ? '保存到草稿' : '加入草稿');
    clearInputPreview();
    showDialog('entry-dialog', bulk ? 'hosts' : 'host');
  }

  function previewItems(body: HTMLElement, heading: string, items: string[], className: string) {
    if (!items.length) return;
    const group = node('section', undefined, 'preview-group ' + className);
    group.append(node('h4', heading));
    const list = node('ul');
    for (const item of items) list.append(node('li', item));
    group.append(list);
    body.append(group);
  }

  function stagePreview(body: HTMLElement, result: ReturnType<typeof stageEntries>) {
    const addedKeys = new Set(result.added.map(entryKey));
    const addedSuffixes = suffixHosts(result.added);
    const suffixes = suffixHosts(result.entries);
    const coverage = result.entries.flatMap((entry) => {
      const coveringHost = coveringSuffix(entry, suffixes);
      return coveringHost && (addedKeys.has(entryKey(entry)) || addedSuffixes.has(coveringHost))
        ? [describeEntry(entry) + ' 已由 ' + coveringHost + ' 覆盖']
        : [];
    });
    previewItems(body, '将加入草稿 · ' + result.added.length, result.added.map(describeEntry), 'valid');
    previewItems(body, '已在草稿或所选规则中', result.duplicates.map(describeEntry), 'warning');
    previewItems(body, '覆盖关系', coverage, 'warning');
  }

  async function previewInput(event: SubmitEvent) {
    event.preventDefault();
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
        const normalized = await invoke<InputPreview>('preview_inputs', { text, matchKind });
        const result = stageEntries(draft, normalized.entries, originalEntry);
        const body = el('editor-preview-body');
        body.replaceChildren();
        stagePreview(body, result);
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

  function clearImportPreview() {
    importStage = undefined;
    el('import-preview').hidden = true;
    button('import-stage').disabled = true;
    button('import-check').disabled = !el('import-rules').querySelector(':checked');
  }

  async function openImport(source: 'file' | 'profile') {
    if (!base) return;
    const fromProfile = source === 'profile';
    const expectedRevision = base.revision;
    await withBusy(async () => {
      try {
        const rules = fromProfile
          ? await invoke<ImportRule[]>('list_profile_import_rules', { expectedRevision })
          : (await invoke<{ rules: ImportRule[] } | null>('select_v2rayn_import'))?.rules;
        if (!rules) return;
        importRules = rules;
        setText('import-title', fromProfile ? '从其他规则导入' : '导入 v2rayN 路由规则');
        setText('import-description', fromProfile
          ? '勾选来源规则，将域名复制到当前目标规则的草稿。来源规则会保留原有域名。'
          : '选择要导入的代理规则，预览可加入草稿的域名。');
        const list = el('import-rules');
        list.replaceChildren();
        if (!rules.length) list.append(node('p', fromProfile ? '本方案无其他可导入的域名。'
          : '导出文件中没有可选的代理规则。', 'hint'));
        for (const rule of importRules) {
          const option = node('label', undefined, 'import-rule');
          const input = node('input');
          input.type = 'checkbox';
          input.value = String(rule.index);
          input.onchange = clearImportPreview;
          const details = node('span');
          const position = positionLabel(rule.position);
          details.append(
            node('strong', fromProfile ? ruleLabel(rule.index, rule.label) : rule.label),
            node('small', [position, rule.entries.length + ' 条可导入', rule.skipped.length + ' 条跳过']
              .filter(Boolean).join(' · ')),
          );
          option.append(input, details);
          list.append(option);
        }
        clearImportPreview();
        // The file picker has closed, so the modal can receive keyboard focus.
        dialog('import-dialog').showModal();
      } catch (error) {
        if (fromProfile && isConflict(error)) {
          markConflict();
          el('conflict-title').focus();
        } else status('导入失败。' + errorText(error), 'warning');
      }
    });
    if (dialog('import-dialog').open) {
      (el('import-rules').querySelector<HTMLInputElement>('input') ?? button('import-cancel')).focus();
    }
  }

  function previewImport() {
    const selected = new Set([...el('import-rules').querySelectorAll<HTMLInputElement>(':checked')]
      .map((input) => Number(input.value)));
    if (!selected.size) return;
    const result = stageImport(draft, importRules, selected);
    const body = el('import-preview-body');
    body.replaceChildren();
    stagePreview(body, result);
    previewItems(body, '跳过的内容', result.skipped, 'warning');
    if (!body.childElementCount) body.append(node('p', '所选规则没有可导入的域名。', 'hint'));
    importStage = result.added.length ? result.entries : undefined;
    button('import-stage').disabled = !importStage;
    el('import-preview').hidden = false;
    el('import-preview-title').focus();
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
        if (next.connection?.needsTargetSelection) pendingStatus();
        else status(disconnect ? '已切换到离线名单。'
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

  function openReview(action: ReviewAction) {
    reviewAction = action;
    message('review-error', '');
    const connection = base?.connection;
    const destination = connection ? 'v2rayN 的「' + connection.profileName + '」方案' : '离线名单';
    const target = connection ? destination + '中的「' + el('target-label').textContent + '」' : destination;
    const content = {
      apply: {
        title: connection ? '核对并同步到 v2rayN' : '核对并保存离线名单',
        description: '将在' + target + '中新增 ' + changes.added.length + ' 条、移除 '
          + changes.removed.length + ' 条。' + (draft.length ? '' : '保存后，个人名单将为空。'),
        confirm: connection ? '确认同步' : '确认保存',
      },
      restore: {
        title: '恢复上一版',
        description: '将' + destination + '恢复到上次保存前的版本。'
          + (hasChanges() ? '当前草稿改动也会被放弃。' : ''),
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
    }[action];
    setText('review-title', content.title);
    setText('review-description', content.description);
    setText('review-confirm', content.confirm);
    if (action === 'apply') renderDiff(el('review-diff'), changes);
    else el('review-diff').hidden = true;
    showDialog('review-dialog', 'review-title');
  }

  async function confirmReview() {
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
    if (!base || conflict || base.connection?.canWrite === false || base.connection?.needsTargetSelection) return;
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
  button('target-open').onclick = requestTargetRuleChange;
  targetAck.onchange = syncControls;
  button('target-confirm').onclick = selectTargetRule;
  el<HTMLFormElement>('editor-form').onsubmit = previewInput;
  host.oninput = clearInputPreview;
  hosts.oninput = clearInputPreview;
  suffix.onchange = clearInputPreview;
  button('editor-stage').onclick = () => {
    if (!editorStage) return;
    draft = editorStage;
    draftEdited();
    dialog('entry-dialog').close();
    search.focus();
  };
  button('import-open').onclick = () => openImport('file');
  button('profile-import-open').onclick = () => openImport('profile');
  button('import-check').onclick = previewImport;
  button('import-stage').onclick = () => {
    if (!importStage) return;
    draft = importStage;
    draftEdited();
    dialog('import-dialog').close();
    search.focus();
  };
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
    ['import-dialog', 'import-cancel'],
    ['binding-dialog', 'binding-close'],
    ['review-dialog', 'review-cancel'],
  ]) {
    button(cancel).onclick = () => dialog(id).close();
    dialog(id).addEventListener('cancel', (event) => {
      if (busy) event.preventDefault();
    });
  }
  renderConnection();
  void readSnapshot();
}

if (typeof document !== 'undefined') start();
