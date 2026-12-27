import { useEffect, useMemo, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { File, Folder, FolderInput, Folders, RotateCcw, ShieldCheck } from 'lucide-react';
import { tr, locale } from '@/lib/i18n';
import { diagnostic } from '@/lib/diagnostic';
import { format } from '@/lib/time';
import { pickFolder, setSnapshotNote } from '@/lib/tauri';
import { historyDiff, preview, restore, timeline, setFolderNote, type FilePoint, type FolderPoint,
  type FolderPreview, type FolderRequest } from '@/lib/folderTimeline';
import { SnapshotSource } from './SnapshotSource';
import { NoteEditor } from './NoteEditor';
import { groupInitial, historyNodes, historyRows, railModel, type HistoryNode, type HistoryRow } from '@/lib/historyNodes';
import { DiffViewer } from './DiffViewer';
import { HistoryRail } from './HistoryRail';
import { Button } from './ui/Button';
import { Sheet } from './ui/Sheet';

const stamp = (p: { createdAt: number }) => format(new Date(p.createdAt), 'yyyy-MM-dd HH:mm:ss.SSS');
const scoped = (p: FolderPoint) => p.excluded + p.oversized > 0;
const labels = { added: 'folderAdded', removed: 'folderRemoved', modified: 'folderModified', unchanged: 'folderUnchanged' } as const;

function Rows({ entries, onPick, active }: { entries: HistoryRow[]; onPick?: (path: string) => void; active?: string }) {
  // Bound initial DOM size without hiding the tail of a large manifest.
  const [limit, setLimit] = useState(200);
  return <div className="flex-1 min-h-0 overflow-auto px-4 pb-4">
    {!entries.length && <p className="text-xs py-3 text-muted-foreground">{tr('historyNoPaths')}</p>}
    {entries.slice(0, limit).map(entry => {
      const Icon = entry.directory ? Folder : File;
      const clickable = onPick && !entry.directory && !entry.known;
      return <button key={entry.path} disabled={!clickable} onClick={() => onPick?.(entry.path)}
        className={`w-full text-left flex items-start gap-2 p-2 border-b border-[hsl(var(--line))] text-xs
          ${active === entry.path ? 'bg-primary/10 text-primary' : clickable ? 'hover:bg-foreground/5' : ''}`}>
        <Icon size={15} className="shrink-0 mt-px text-muted-foreground" />
        <bdi className="flex-1 break-all whitespace-pre-wrap font-mono">{entry.path}{entry.directory && '/'}</bdi>
        {!entry.directory && <span className="tabular-nums text-faint">{entry.size.toLocaleString(locale)} B</span>}
        <span className={entry.kind === 'removed' ? 'text-negative' : entry.kind === 'unchanged' ? 'text-faint' : 'font-semibold'}>
          {entry.missing ? tr('capacityUnavailable') : entry.known ? tr('historyKnown') : tr(labels[entry.kind])}
        </span>
      </button>;
    })}
    {limit < entries.length && <Button className="mt-2" onClick={() => setLimit(limit + 200)}>{tr('folderShowMore')}</Button>}
  </div>;
}

function SavedDiff({ folderId, node, path }: { folderId: number; node: HistoryNode; path: string }) {
  // Avoid starting work for every tick while dragging; the component is keyed
  // by record and path, so late results never replace the current selection.
  const [ready, setReady] = useState(false);
  useEffect(() => {
    const timer = setTimeout(() => setReady(true), 110);
    return () => clearTimeout(timer);
  }, []);
  const missing = node.scope === 'file' && !node.record.available;
  const diff = useQuery({
    queryKey: ['history-diff', folderId, node.key, node.record.createdAt, path],
    queryFn: () => historyDiff(folderId, node.scope, node.record.id, path),
    enabled: ready && !missing, retry: false, gcTime: 0,
  });
  return <div className="px-4 pb-3 min-w-0">
    <p className="text-xs font-medium my-2 break-all">{path}</p>
    {missing || diff.error ? <p className="text-xs text-negative">{tr('historyMissing')}</p>
      : diff.data ? <DiffViewer diff={diff.data} emptyLabel={tr('noChange')} /> : <p className="text-xs text-faint">{tr('folderVerifying')}</p>}
  </div>;
}

function BatchFiles({ files, sealed, folderId, save }: {
  files: FilePoint[]; sealed: boolean; folderId: number; save: (id: number, note: string | null) => void;
}) {
  const [id, setId] = useState<number>();
  const [limit, setLimit] = useState(200);
  const file = files.find(f => f.id === id);
  const missing = files.filter(f => !f.available).length;
  const title = tr('historyScanFiles', files.length, missing);
  const list = <>
    <div className="max-h-[30vh] overflow-auto">
      {files.slice(0, limit).map(f => <button key={f.id} onClick={() => setId(f.id)}
        className={`w-full p-2 flex gap-2 items-start text-left border-b border-[hsl(var(--line))] ${f.id === id ? 'bg-primary/10' : 'hover:bg-foreground/5'}`}>
        <File size={14} className="shrink-0" />
        <bdi className="flex-1 font-mono break-all whitespace-pre-wrap">{f.path}</bdi>
        <span className="text-muted-foreground">{f.size.toLocaleString(locale)} B</span>
        <span className={f.available ? 'text-positive' : 'text-negative'}>
          {f.available ? tr(labels[f.kind]) : tr('capacityUnavailable')}
        </span>
      </button>)}
      {limit < files.length && <Button onClick={() => setLimit(limit + 200)}>{tr('folderShowMore')}</Button>}
    </div>
    {file && <div key={file.id}>
      <div className="flex items-center justify-between flex-wrap">
        <time>{stamp(file)}</time>
        <NoteEditor variant="button" initialNote={file.note} label={tr('noteOnThisVersion')}
          onSave={note => save(file.id, note)} />
      </div>
      {file.note && <p className="select-text whitespace-pre-wrap break-all">{file.note}</p>}
      <SavedDiff node={{ scope: 'file', record: file, key: 'file-' + file.id, day: '' }}
        folderId={folderId} path={file.path} />
    </div>}
  </>;
  return sealed ? <details className="text-xs">
    <summary className="cursor-pointer text-primary">{title}</summary>{list}
  </details> : <div className="text-xs"><strong>{title}</strong>{list}</div>;
}

interface Pending { request: FolderRequest; point: FolderPoint; plan: FolderPreview }

export function FolderTimeline({ folderId, capturedId, onCaptureHandled }: {
  folderId: number; capturedId?: number; onCaptureHandled: () => void;
}) {
  const client = useQueryClient();
  const history = useQuery({ queryKey: ['folder-timeline', folderId], queryFn: () => timeline(folderId), staleTime: 0 });
  const raw = useMemo(() => historyNodes(history.data), [history.data]);
  const nodes = useMemo(() => groupInitial(raw, history.data?.initial), [raw, history.data]);
  const [collapsed, setCollapsed] = useState(new Set<string>());
  const model = useMemo(() => railModel(nodes, collapsed), [nodes, collapsed]);
  const [selected, setSelected] = useState<string>();
  const [picked, setPicked] = useState<{ key: string; path: string }>();
  const [pending, setPending] = useState<Pending>();
  const [confirmed, setConfirmed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>();
  const [result, setResult] = useState<{ path: string; rollback: string | null }>();
  const [changesOnly, setChangesOnly] = useState(false);
  // Follow a manual capture once, even if a newer watcher event arrived first.
  const target = capturedId != null && !busy && !pending ? `folder-${capturedId}` : undefined;
  const match = model.visible.findIndex(n => n.key === (target ?? selected));
  const index = match < 0 ? model.visible.length - 1 : match;
  const node = model.visible[index];
  function jump(next: HistoryNode) {
    if (collapsed.has(next.day)) setCollapsed(days => {
      const copy = new Set(days);
      copy.delete(next.day);
      return copy;
    });
    setSelected(next.key);
  }
  function toggle(day: string) {
    if (collapsed.has(day)) return jump(model.days.get(day)!);
    setCollapsed(new Set(collapsed).add(day));
    if (node?.day === day) {
      const start = model.visible.findIndex(n => n.day === day);
      const next = model.visible[start - 1] ?? model.visible.find(n => n.day !== day);
      setSelected(next?.key);
    }
  }
  useEffect(() => {
    // Keep an open record stable when the watcher publishes newer entries.
    if (history.isFetching) return;
    const captured = target && nodes.find(n => n.key === target);
    if (captured) jump(captured);
    else if (node && node.key !== selected) setSelected(node.key);
    if (target) onCaptureHandled();
  }, [history.isFetching, node, nodes, selected, target, onCaptureHandled]);
  const point = node?.scope === 'folder' ? node.record : undefined;
  const entries = useMemo(() => point?.entries ?? (node?.batch ? [] : historyRows(raw, raw.indexOf(node))), [raw, node, point]);
  const showRecord = !node?.batch || !!point;
  const changed = entries.filter(e => e.kind !== 'unchanged');
  const visible = changesOnly ? changed : point
    ? [...changed, ...entries.filter(e => e.kind === 'unchanged')] : entries;
  const path = node?.scope === 'file' ? node.record.path
    : picked?.key === node?.key && visible.some(e => e.path === picked?.path) ? picked?.path
    : changed.find(e => !e.directory)?.path;
  const inPlace = pending?.request.destination === null;

  async function run(action: () => Promise<void>) {
    setBusy(true);
    setError(undefined);
    try { await action(); }
    catch (e) { setPending(undefined); setError(e); void history.refetch(); }
    finally { setBusy(false); }
  }
  function review(original: boolean) {
    if (!point || (original && scoped(point))) return;
    void run(async () => {
      const destination = original ? null : await pickFolder();
      if (!original && !destination) return;
      const request = { folderId, pointId: point.id, destination };
      const plan = await preview(request);
      setConfirmed(false);
      setPending({ point, request, plan });
    });
  }
  function apply() {
    if (!pending || (inPlace && !confirmed)) return;
    void run(async () => {
      const rollback = await restore(pending.request, pending.plan.token, confirmed);
      setResult({ path: pending.plan.destination, rollback });
      setPending(undefined);
      void history.refetch();
      void client.invalidateQueries({ queryKey: ['files', folderId] });
    });
  }

  return <section className="flex-1 min-w-0 flex flex-col text-sm" aria-label={tr('folderTimeline')}>
    <div aria-live="polite" className="px-5 text-xs break-all">
      {busy && <p className="py-2">{tr('folderVerifying')}</p>}
      {(error != null || history.error) && <p role="alert" className="text-negative py-2">{diagnostic(error ?? history.error)}</p>}
      {!!history.data?.unavailable && <p className="text-negative py-2">{tr('folderUnavailable', history.data.unavailable)}</p>}
      {result && <div className="py-2 select-text">
        <p>{tr('folderVerified', result.path)}</p>
        {result.rollback && <p className="font-semibold">{tr('folderRollback', result.rollback)}</p>}
        <Button size="sm" onClick={() => setResult(undefined)}>{tr('close')}</Button>
      </div>}
    </div>
    {history.isLoading || (target && history.isFetching) ? <p className="m-auto">{tr('folderVerifying')}</p>
      : !nodes.length ? <p className="m-auto max-w-xs text-center text-muted-foreground">{tr('folderEmpty')}</p>
      : <div className="flex flex-1 min-h-0">
        {!node ? <p className="flex-1 self-center text-center text-muted-foreground p-4">{tr('historyCollapsed')}</p>
        : <div className="flex-1 min-w-0 flex flex-col">
          <div className="flex-1 overflow-y-auto min-h-0" key={node.key}>
            <div className="p-4 space-y-2">
              <div className="flex flex-wrap items-center justify-between gap-1">
                <h2 className="text-xl font-semibold tabular-nums" aria-live="polite">{stamp(node.record)}</h2>
                {showRecord && <NoteEditor variant="button" initialNote={node.record.note} label={tr('noteOnThisVersion')}
                  onSave={note => void run(async () => {
                    if (point) await setFolderNote(folderId, point.id, note);
                    else {
                      await setSnapshotNote(node.record.id, note);
                      void client.invalidateQueries({ queryKey: ['snapshots'] });
                      void client.invalidateQueries({ queryKey: ['notes-search'] });
                    }
                    await history.refetch();
                  })} />}
              </div>
              <div className="flex items-center gap-3 flex-wrap text-xs">
                <strong className={`inline-flex items-center gap-1 rounded-md px-2 py-1 ${point || node.batch ? 'bg-primary/10 text-primary' : 'bg-positive/10 text-positive'}`}>
                  {point || node.batch ? <Folders size={15} /> : <File size={15} />}
                  {tr(node.batch ? 'historyInitial' : point ? scoped(point) ? 'pointScoped' : 'pointWhole' : 'singleFileScope')}
                </strong>
                <SnapshotSource source={node.record.source} />
                <span className="text-muted-foreground">{tr('historyReadOnly')}</span>
              </div>
              {showRecord && node.record.note && <p className="text-xs select-text whitespace-pre-wrap max-h-20 overflow-auto break-all">{node.record.note}</p>}
              {node.batch && !point ? <p className="text-xs text-caution">{tr('historyUnsealed')}</p>
              : node.scope === 'file' ? <>
                <p className="text-xs text-caution">{tr('historyPartial')}</p>
                <p className="text-xs text-muted-foreground">{tr(node.record.kind === 'added' ? 'historyFirst' : 'historyDiff')}</p>
              </> : <>
                <p className="text-xs text-muted-foreground">{tr(history.data?.points[history.data.points.length - 1]?.id === node.record.id ? 'folderBaseline' : 'folderCompare')}</p>
                {scoped(node.record) && <p className="text-xs text-caution">{tr('folderOmitted', node.record.excluded, node.record.oversized)}</p>}
              </>}
              {!!node.batch?.length && <BatchFiles key={String(!!point)} files={node.batch} sealed={!!point}
                folderId={folderId} save={(id, note) => void run(async () => {
                  await setSnapshotNote(id, note);
                  void client.invalidateQueries({ queryKey: ['snapshots'] });
                  void client.invalidateQueries({ queryKey: ['notes-search'] });
                  await history.refetch();
                })} />}
              {showRecord && <div className="flex flex-wrap gap-3 items-center text-xs pt-1">
                <strong>{tr('folderContents')} · {entries.length - entries.filter(e => e.kind === 'removed').length}</strong>
                <span>{tr('folderChanges', changed.length)}</span>
                <label className="ml-auto flex gap-2 items-center">
                  <input type="checkbox" checked={changesOnly} onChange={e => setChangesOnly(e.target.checked)} />
                  {tr('folderOnlyChanges')}
                </label>
              </div>}
            </div>
            {showRecord && <div className="flex flex-col max-h-[28vh]">
              <Rows key={String(changesOnly)} entries={visible} active={path} onPick={path => setPicked({ key: node.key, path })} />
            </div>}
            {path && showRecord && <SavedDiff key={path} node={node} folderId={folderId} path={path} />}
          </div>
          {point && <div className="flex gap-2 flex-wrap p-3 border-t border-[hsl(var(--line))]">
            <Button icon={<FolderInput size={14} />} variant="primary" onClick={() => review(false)} disabled={busy}>{tr('folderExport')}</Button>
            {!scoped(point) && <Button icon={<RotateCcw size={14} />} onClick={() => review(true)} disabled={busy}>{tr('folderInPlace')}</Button>}
          </div>}
        </div>}
        <HistoryRail model={model} index={index} disabled={busy || !!pending} select={setSelected}
          jump={jump} toggle={toggle} collapsed={collapsed} />
      </div>}
    <Sheet open={!!pending} label={tr('folderPreview')} width={610} onClose={() => setPending(undefined)} dismissible={!busy}>
      {pending && <div className="flex flex-col max-h-[78vh] p-5 gap-3">
        <h2 className="text-md font-semibold">{tr('folderPreview')} · {stamp(pending.point)}</h2>
        <p className="text-xs break-all select-text">{pending.plan.destination}</p>
        <p className="text-sm">{tr(inPlace ? 'folderMoveWarning' : 'folderCopyHint')}</p>
        {scoped(pending.point) && <p className="text-xs">{tr('folderOmitted', pending.point.excluded, pending.point.oversized)}</p>}
        {!!pending.plan.currentExcluded && <p className="text-xs">{tr('folderCurrentExcluded', pending.plan.currentExcluded)}</p>}
        <strong className="text-xs">{tr('folderVsCurrent')}</strong>
        {pending.plan.currentUnavailable ? <p>{tr('folderCannotCompare')}</p> : !pending.plan.changes.length
          ? <p>{tr('folderNoChange')}</p> : <Rows entries={pending.plan.changes} />}
        {inPlace && <label className="flex gap-2 items-start text-sm">
          <input type="checkbox" disabled={busy} checked={confirmed} onChange={e => setConfirmed(e.target.checked)} />
          {tr('folderAgree')}
        </label>}
        <div className="flex gap-2 justify-end">
          <Button data-autofocus disabled={busy} onClick={() => setPending(undefined)}>{tr('cancel')}</Button>
          <Button variant={inPlace ? 'danger' : 'primary'} icon={<ShieldCheck size={15} />}
            disabled={inPlace && (!confirmed || !pending.plan.changes.length)} loading={busy} onClick={apply}>
            {tr(inPlace ? 'folderConfirmRestore' : 'folderConfirmExport')}
          </Button>
        </div>
      </div>}
    </Sheet>
  </section>;
}
