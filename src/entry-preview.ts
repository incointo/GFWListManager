export type MatchKind = 'exact' | 'suffix';

export interface Entry {
  host: string;
  matchKind: MatchKind;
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

export function replaceSuggestedHost(text: string, line: number, suggestedRoot: string): string {
  const parts = text.split(/(\r?\n)/);
  const index = (line - 1) * 2;
  if (parts[index]?.trim()) parts[index] = suggestedRoot;
  return parts.join('');
}

export function classifyQuickEntries(current: Entry[], proposed: Entry[]) {
  const key = ({ host, matchKind }: Entry) => matchKind + ':' + host;
  const seen = new Set(current.map(key));
  const suffixes = new Set([...current, ...proposed]
    .filter((entry) => entry.matchKind === 'suffix').map((entry) => entry.host));
  return proposed.map((entry) => {
    const duplicate = seen.has(key(entry));
    const covered = duplicate ? undefined : coveringSuffix(entry, suffixes);
    seen.add(key(entry));
    return { entry, duplicate, covered };
  });
}
