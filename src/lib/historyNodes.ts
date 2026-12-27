import type { Change, FilePoint, FolderPoint, Timeline } from './folderTimeline';

export type HistoryNode = { key: string; day: string } & (
  | { scope: 'file'; record: FilePoint }
  | { scope: 'folder'; record: FolderPoint }
);

function localDay(ms: number) {
  const d = new Date(ms);
  const two = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())}`;
}

export function historyNodes(data?: Timeline): HistoryNode[] {
  if (!data) return [];
  // IDs are independent. If the clocks tie, put the sealed scan first in
  // newest-first order. Dates point into this array and never get their own ID.
  return [
    ...data.points.map(record => ({ scope: 'folder' as const, record, key: 'folder-' + record.id, day: localDay(record.createdAt) })),
    ...data.files.map(record => ({ scope: 'file' as const, record, key: 'file-' + record.id, day: localDay(record.createdAt) })),
  ].sort((a, b) => b.record.createdAt - a.record.createdAt ||
    (a.scope === b.scope ? b.record.id - a.record.id : a.scope === 'folder' ? -1 : 1));
}

export function dayAnchors(nodes: HistoryNode[]) {
  const dates = new Map<string, number>();
  nodes.forEach(({ day }, index) => {
    if (!dates.has(day)) dates.set(day, index);
  });
  return dates;
}

export type HistoryRow = Change & { known?: boolean; missing?: boolean };

export function historyRows(nodes: HistoryNode[], index: number): HistoryRow[] {
  const selected = nodes[index];
  if (!selected) return [];
  if (selected.scope === 'folder') return selected.record.entries;
  // Only project the requested instant. Stop at the nearest manifest so a
  // deleted path cannot leak through from an older scan. Never use live files.
  const paths = new Map<string, HistoryRow>();
  const seen = new Set<number>();
  const retired = new Set<string>();
  for (let i = index; i < nodes.length; i++) {
    const node = nodes[i];
    if (node.scope === 'folder') {
      for (const entry of node.record.entries) {
        if (entry.kind !== 'removed' && !paths.has(entry.path) && !retired.has(entry.path)) {
          paths.set(entry.path, { ...entry, kind: 'unchanged', known: true });
        }
      }
      break;
    }
    const f = node.record;
    if (seen.has(f.fileId)) retired.add(f.path);
    if (!seen.has(f.fileId) && !paths.has(f.path) && !retired.has(f.path)) {
      paths.set(f.path, { path: f.path, directory: false, size: f.size, missing: !f.available,
        kind: i === index ? f.kind : 'unchanged', known: i !== index });
    }
    seen.add(f.fileId);
  }
  return [...paths.values()];
}
