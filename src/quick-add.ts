import { invoke } from '@tauri-apps/api/core';
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow';
import { classifyQuickEntries, replaceSuggestedHost, type Entry, type MatchKind } from './entry-preview';

interface Context {
  mode: 'offline' | 'connected' | 'routingOnly';
  targetLabel: string;
  canWrite: boolean;
  reason: string | null;
  entries: Entry[];
  revision: string;
  targetKey: string;
  matchKind: MatchKind;
  stripWww: boolean;
}

interface InputPreview {
  entries: Entry[];
  adjustments: { originalHost: string; normalizedHost: string }[];
  suggestions: { line: number; suggestedRoot: string }[];
  errors: { line: number; message: string }[];
}

interface Receipt {
  added: number;
  revision: string;
  reloadRequired: boolean;
  message: string;
  canRestart: boolean;
}

function errorText(error: unknown) {
  if (typeof error === 'object' && error && 'message' in error) return String(error.message);
  return typeof error === 'string' ? error : '操作未完成，请重试。';
}

function start() {
  const byId = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
  const button = (id: string) => byId<HTMLButtonElement>(id);
  const query = byId<HTMLTextAreaElement>('query');
  const submit = button('submit');
  const main = button('open-main');
  const match = button('match');
  const strip = button('strip');
  const restart = button('restart');
  const result = byId('result');
  const preview = byId('preview');
  const feedbackRow = byId('feedback-row');
  const feedback = byId('feedback');
  const target = byId('target');

  let context: Context | undefined;
  let matchKind: MatchKind = 'suffix';
  let stripWww = true;
  let previewVersion = 0;
  let session = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let collapse: ReturnType<typeof setTimeout> | undefined;
  let rendered: InputPreview | undefined;
  let renderedVersion = -1;
  let confirmedVersion = -1;
  let receipt: Receipt | undefined;
  let busy = false;
  let currentHeight = 0;
  let opened = false;

  function cancelCollapse() {
    clearTimeout(collapse);
    collapse = undefined;
  }

  function note(value: string, tone: 'neutral' | 'error' | 'success' = 'neutral') {
    feedback.textContent = value;
    feedback.dataset.tone = tone;
    feedbackRow.hidden = !value;
  }

  function controls() {
    query.readOnly = busy;
    submit.disabled = busy || !context?.canWrite || !query.value.trim();
    submit.hidden = !!context && !context.canWrite;
    main.hidden = !context || context.canWrite;
    match.disabled = busy || !context?.canWrite;
    strip.disabled = busy || !context?.canWrite || matchKind === 'exact';
    restart.disabled = busy;
    restart.hidden = !receipt?.canRestart || !receipt.reloadRequired;
    match.firstChild!.textContent = (matchKind === 'suffix' ? '包含子域' : '精确匹配') + ' ';
    strip.setAttribute('aria-pressed', String(stripWww && matchKind === 'suffix'));
  }

  function row(text: string, tone?: string) {
    const item = document.createElement('li');
    item.textContent = text;
    if (tone) item.dataset.tone = tone;
    preview.append(item);
    return item;
  }

  function render(input: InputPreview) {
    if (!context) return;
    preview.replaceChildren();
    const entries = classifyQuickEntries(context.entries, input.entries);
    for (const { entry, duplicate, covered } of entries) {
      const kind = entry.matchKind === 'suffix' ? '包含子域' : '精确匹配';
      const label = duplicate ? '已在名单中' : covered ? '已由 ' + covered + ' 覆盖' : '将新增';
      row(entry.host + ' · ' + kind + ' · ' + label, duplicate || covered ? 'skip' : 'add');
    }
    for (const change of input.adjustments) {
      row(change.originalHost + ' → ' + change.normalizedHost + ' · 已去掉 www.', 'add');
    }
    for (const suggestion of input.suggestions) {
      const item = row('第 ' + suggestion.line + ' 行可改为主域 ');
      const use = document.createElement('button');
      use.type = 'button';
      use.textContent = suggestion.suggestedRoot;
      use.onclick = () => applySuggestion(suggestion);
      item.append(use);
    }
    for (const error of input.errors) row('第 ' + error.line + ' 行 ' + error.message, 'error');
    result.hidden = !preview.childElementCount;
  }

  function applySuggestion(suggestion: InputPreview['suggestions'][number]) {
    if (busy) return;
    query.value = replaceSuggestedHost(query.value, suggestion.line, suggestion.suggestedRoot);
    query.focus();
    schedulePreview();
  }

  function invalidatePreview() {
    clearTimeout(timer);
    previewVersion++;
    rendered = undefined;
    renderedVersion = -1;
    confirmedVersion = -1;
    preview.replaceChildren();
    result.hidden = true;
    query.rows = Math.min(query.value.split(/\r?\n/).length, 4);
    controls();
  }

  async function refreshPreview(version: number) {
    clearTimeout(timer);
    const text = query.value;
    if (!context?.canWrite || !text.trim()) return;
    try {
      const next = await invoke<InputPreview>('preview_inputs', { text, matchKind, stripWww });
      if (version !== previewVersion) return;
      rendered = next;
      renderedVersion = version;
      render(next);
      return next;
    } catch (error) {
      if (version === previewVersion) note(errorText(error), 'error');
    }
  }

  function schedulePreview() {
    cancelCollapse();
    receipt = undefined;
    invalidatePreview();
    if (!context?.canWrite) return;
    note('');
    if (query.value.trim()) {
      const version = previewVersion;
      timer = setTimeout(() => { void refreshPreview(version); }, 80);
    }
  }

  async function loadContext(ticket: number, resetPreferences: boolean) {
    try {
      const next = await invoke<Context>('get_quick_add_context');
      if (session !== ticket) return;
      context = next;
      target.textContent = '目标  ' + context.targetLabel;
      target.title = context.targetLabel;
      if (resetPreferences) {
        matchKind = next.matchKind;
        stripWww = next.stripWww;
      }
      if (next.reason) note(next.reason, 'error');
      else if (query.value.trim() && !receipt) schedulePreview();
      controls();
    } catch (error) {
      if (session !== ticket) return;
      target.textContent = '目标暂不可用';
      note(errorText(error), 'error');
      main.hidden = false;
      submit.hidden = true;
    }
  }

  function beginOpen() {
    opened = true;
    currentHeight = 0;
    cancelCollapse();
    query.value = '';
    context = undefined;
    receipt = undefined;
    target.textContent = '正在读取目标…';
    note('');
    invalidatePreview();
    query.focus();
    void loadContext(++session, true);
    requestAnimationFrame(resize);
  }

  function resize() {
    if (!opened) return;
    const card = document.querySelector<HTMLElement>('.launcher')!;
    const height = Math.ceil(card.getBoundingClientRect().height + 16);
    if (height !== currentHeight) {
      currentHeight = height;
      void invoke('resize_quick_add', { height }).catch(() => undefined);
    }
  }

  function hide() {
    cancelCollapse();
    if (!busy) void invoke('hide_quick_add').catch((error) => note(errorText(error), 'error'));
  }

  async function commit() {
    if (busy || !context?.canWrite || !query.value.trim()) return;
    cancelCollapse();
    const version = previewVersion;
    const ticket = session;
    const input = renderedVersion === version ? rendered : await refreshPreview(version);
    if (!input || busy || session !== ticket || version !== previewVersion || !context) return;
    const entries = classifyQuickEntries(context.entries, input.entries)
      .filter(({ duplicate, covered }) => !duplicate && !covered).map(({ entry }) => entry);
    if (!entries.length) {
      note(input.errors.length ? '请修正格式错误后再试。' : '没有待添加的域名。', input.errors.length ? 'error' : 'neutral');
      return;
    }
    if (input.errors.length && confirmedVersion !== version) {
      confirmedVersion = version;
      note('有格式错误。再次按 Enter，仅添加 ' + entries.length + ' 条有效域名。', 'error');
      return;
    }

    busy = true;
    note('正在保存…');
    controls();
    try {
      const saved = await invoke<Receipt>('quick_add_entries', { entries, targetKey: context.targetKey });
      receipt = saved;
      if (saved.added > 0) {
        query.value = '';
        invalidatePreview();
      }
      note(saved.message, saved.added ? 'success' : 'neutral');
      if (saved.added > 0) collapse = setTimeout(hide, 900);
    } catch (error) {
      note(errorText(error), 'error');
    } finally {
      busy = false;
      controls();
      if (receipt?.added) query.focus();
      const key = context?.targetKey;
      const revision = context?.revision;
      // Re-read before the next submission, including when first adding creates a target row.
      if (receipt?.added || !key || !revision) void loadContext(ticket, false);
      else {
        const next = await invoke<Context>('get_quick_add_context').catch(() => undefined);
        if (next && session === ticket && context?.targetKey === key && context.revision === revision) {
          context = next;
          target.textContent = '目标  ' + next.targetLabel;
          target.title = next.targetLabel;
          if (next.reason) note(next.reason, 'error');
          if (rendered) render(rendered);
          controls();
        }
      }
    }
  }

  function toggleMatch() {
    if (match.disabled) return;
    matchKind = matchKind === 'suffix' ? 'exact' : 'suffix';
    schedulePreview();
    query.focus();
  }

  function toggleWww() {
    if (strip.disabled) return;
    stripWww = !stripWww;
    schedulePreview();
    query.focus();
  }

  query.oninput = schedulePreview;
  query.onpointerdown = cancelCollapse;
  submit.onclick = () => { void commit(); };
  match.onclick = toggleMatch;
  strip.onclick = toggleWww;
  main.onclick = () => { void invoke('show_main_window').catch((error) => note(errorText(error), 'error')); };
  restart.onclick = async () => {
    if (!receipt || busy) return;
    cancelCollapse();
    busy = true;
    controls();
    note('正在重启 v2rayN…');
    try {
      const saved = await invoke<{ connection?: { runtimeNotice?: string } }>(
        'restart_v2rayn', { expectedRevision: receipt.revision });
      note(saved.connection?.runtimeNotice || '已重启 v2rayN。', 'success');
      receipt = undefined;
      collapse = setTimeout(hide, 900);
    } catch (error) {
      note(errorText(error), 'error');
    } finally {
      busy = false;
      controls();
    }
  };

  document.addEventListener('keydown', (event) => {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === 'Escape') {
      event.preventDefault();
      hide();
    } else if (event.altKey && (event.code === 'KeyW' || event.key.toLowerCase() === 'w') && !event.ctrlKey) {
      event.preventDefault();
      toggleWww();
    } else if (event.target === query && event.key === 'Tab' && !event.shiftKey && !match.disabled) {
      event.preventDefault();
      toggleMatch();
    } else if (event.target === query && event.key === 'Enter' && !event.shiftKey) {
      if (event.ctrlKey || !query.value.includes('\n') || renderedVersion === previewVersion) {
        event.preventDefault();
        void commit();
      }
    }
  });
  new ResizeObserver(resize).observe(document.querySelector('.launcher')!);
  void getCurrentWebviewWindow().listen('quick-add:open', beginOpen)
    .catch((error) => note(errorText(error), 'error'));
  window.addEventListener('focus', () => { if (!opened) beginOpen(); });
}
if (typeof document !== 'undefined') start();
