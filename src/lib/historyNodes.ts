import type { Change, FilePoint, FolderPoint, Timeline } from './folderTimeline';

export type HistoryNode = { key: string; day: string; batch?: FilePoint[] } & (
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

// Group only for navigation. Individual comparisons still use the full,
// chronologically ordered stream, including records from collapsed dates.
export function groupInitial(nodes: HistoryNode[], batch: Timeline['initial']) {
  if (!batch) return nodes;
  const ids = new Set(batch.fileIds);
  const files = nodes.flatMap(n => n.scope === 'file' && ids.has(n.record.id) ? [n.record] : []);
  const point = nodes.find(n => n.scope === 'folder' && n.record.id === batch.pointId);
  const first = point ?? nodes.find(n => n.scope === 'file' && n.record === files[0]);
  if (!first) return nodes;
  return nodes.flatMap(n => n === first ? [{ ...n, batch: files, key: 'initial' }]
    : n.scope === 'file' && ids.has(n.record.id) ? [] : [n]);
}

export type RailRow = { day: string; count: number } | { node: HistoryNode; index: number };

export function railModel(nodes: HistoryNode[], collapsed: Set<string>) {
  const visible: HistoryNode[] = [];
  const rows: RailRow[] = [];
  const days = new Map<string, HistoryNode>();
  const marks: { node: HistoryNode; date: boolean; offset: number }[] = [];
  let header: { day: string; count: number } | undefined;
  // Only reverse navigation. historyRows walks the original array toward older records.
  for (let i = nodes.length - 1; i >= 0; i--) {
    const node = nodes[i];
    const hidden = collapsed.has(node.day);
    // Hidden dates retain their marks between the adjacent visible records.
    const offset = visible.length - (hidden ? 0.5 : 0);
    if (!header || header.day !== node.day) {
      header = { day: node.day, count: 0 };
      rows.push(header);
    }
    // Both the date picker and the date mark target the last record of the day.
    if (nodes[i - 1]?.day !== node.day) {
      days.set(node.day, node);
      marks.push({ node, date: true, offset });
    }
    header.count++;
    if (node.scope === 'folder' || node.batch) marks.push({ node, date: false, offset });
    if (!hidden) rows.push({ node, index: visible.push(node) - 1 });
  }
  return { visible, rows, days, marks };
}

export type RailModel = ReturnType<typeof railModel>;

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
