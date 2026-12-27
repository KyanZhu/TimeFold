import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createServer } from 'vite';

const server = await createServer({
  configFile: false,
  server: { middlewareMode: true, hmr: false, watch: null },
  optimizeDeps: { noDiscovery: true },
});
const { historyNodes, historyRows, railModel, groupInitial } = await server.ssrLoadModule('/src/lib/historyNodes.ts');
const { capacity } = await server.ssrLoadModule('/src/lib/storageCapacity.ts');
const { syncLanguage } = await server.ssrLoadModule('/src/lib/i18n.ts');
await server.close();

test('local dates are anchors, tied timestamps and IDs never collapse', () => {
  const midnight = new Date(2026, 11, 27).getTime();
  const files = Array.from({ length: 300 }, (_, id) => ({ id, createdAt: midnight }));
  const points = [{ id: 1, createdAt: midnight }, { id: 2, createdAt: midnight - 1 }];
  const nodes = historyNodes({ files, points });
  assert.equal(new Set(nodes.map(n => n.key)).size, 302);
  const rail = railModel(nodes, new Set());
  assert.deepEqual([...rail.days].map(([day, node]) => [day, rail.visible.indexOf(node)]),
    [['2026-12-26', 0], ['2026-12-27', 301]]);
  assert.deepEqual(rail.visible, [...nodes].reverse());
  assert.deepEqual(rail.marks.map(m => m.date ? m.node.day : m.node.key),
    ['2026-12-26', 'folder-2', '2026-12-27', 'folder-1']);
  const closed = railModel(nodes, new Set(['2026-12-27']));
  assert.deepEqual(closed.visible, [nodes[301]]);
  assert.deepEqual(closed.rows[2], { day: '2026-12-27', count: 301 });
  assert.deepEqual(closed.marks, rail.marks);
  assert.equal(railModel(nodes, new Set(rail.days.keys())).visible.length, 0);
  assert.equal(nodes[0].key, 'folder-1');
  assert.equal(nodes[1].key, 'file-299');
  assert.equal(nodes.at(-1).key, 'folder-2');
  assert.deepEqual(historyNodes({ files: [], points: [] }), []);
});

test('a dense day retains a separate heading and every ordered snapshot when collapsed', () => {
  const points = Array.from({ length: 18 }, (_, i) => ({ id: i + 1, createdAt: new Date(2026, 11, 13).getTime() + i }));
  const nodes = historyNodes({ files: [], points });
  const rail = railModel(nodes, new Set(['2026-12-13']));
  assert.equal(rail.visible.length, 0);
  assert.equal(rail.marks[0].date, true);
  assert.equal(rail.marks[0].node.record.id, 18);
  assert.deepEqual(rail.marks.slice(1).map(m => m.node.record.id), points.map(p => p.id));
});

test('only explicit first scan members collapse and the raw projection remains intact', () => {
  const files = ['first-scan', 'manual', 'change', 'first-scan'].map((source, id) =>
    ({ id, source, fileId: id, path: String(id), createdAt: 10, kind: 'added' }));
  const raw = historyNodes({ files, points: [{ id: 1, createdAt: 10 }, { id: 0, createdAt: 10 }] });
  const grouped = groupInitial(raw, { pointId: 0, fileIds: [0, 3] });
  assert.deepEqual(grouped.map(n => n.key), ['folder-1', 'initial', 'file-2', 'file-1']);
  assert.equal(grouped[1].scope, 'folder');
  assert.equal(grouped[1].batch.length, 2);
  assert.equal(historyRows(raw, raw.indexOf(grouped[2])).length, 3);
  const partial = groupInitial(raw.slice(2), { pointId: null, fileIds: [0, 3] });
  assert.equal(partial[0].scope, 'file');
  assert.equal(railModel(partial, new Set()).marks.length, 2);
  assert.equal(groupInitial(raw, undefined), raw);
});

test('partial observations never include future files or cross a manifest boundary', () => {
  const files = ['old', 'renamed', 'b', 'c'].map((path, i) => ({
    id: i + 1, fileId: i || 1, createdAt: i * 10, path, available: i !== 1, kind: 'added',
  }));
  const legacy = historyNodes({ files, points: [] });
  assert.deepEqual(historyRows(legacy, 1).map(e => e.path), ['b', 'renamed']);
  assert.ok(historyRows(legacy, 1)[1].missing);
  const entries = [{ path: 'gone', kind: 'removed' }, { path: 'present', kind: 'added' }];
  const nodes = historyNodes({ files, points: [{ id: 1, createdAt: 15, entries }] });
  assert.deepEqual(historyRows(nodes, 1).map(e => e.path), ['b', 'present']);
  assert.ok(historyRows(nodes, 1)[1].known);
  assert.deepEqual(historyRows(nodes, 2), entries);
  assert.deepEqual(historyRows(nodes, 3).map(e => e.path), ['renamed']);
});

test('decimal migration capacity in both languages preserves tiny and unknown values', async () => {
  globalThis.document = { documentElement: {} };
  globalThis.window = { __TAURI_INTERNALS__: { invoke: (_, args) => args.preference } };
  for (const locale of ['zh-CN', 'en']) {
    await syncLanguage(locale);
    for (const [bytes, display] of [
      [0, '0 MB'], [1, '<0.01 MB'], [9999, '<0.01 MB'], [10000, '0.01 MB'],
      [116065, '0.12 MB'], [1000000, '1 MB'], [999999999, '1000 MB'],
      [1000000000, '1 GB'], [220776288256, '220.78 GB'],
    ]) assert.equal(capacity(bytes), display);
    for (const bad of [null, undefined, -1, NaN, Infinity]) {
      assert.equal(capacity(bad), locale === 'en' ? 'Unavailable' : '不可用');
    }
  }
});
