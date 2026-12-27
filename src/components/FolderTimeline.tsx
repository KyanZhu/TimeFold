import { useEffect, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Camera, File, Folder, FolderInput, Folders, RotateCcw, ShieldCheck } from 'lucide-react';
import { tr, locale } from '@/lib/i18n';
import { diagnostic } from '@/lib/diagnostic';
import { format } from '@/lib/time';
import { pickFolder } from '@/lib/tauri';
import { capture, preview, restore, timeline, setFolderNote, type Change, type FolderPoint,
  type FolderPreview, type FolderRequest } from '@/lib/folderTimeline';
import { SnapshotSource } from './SnapshotSource';
import { NoteEditor } from './NoteEditor';
import { useManualNote } from '@/context/ManualNoteContext';
import { Button } from './ui/Button';
import { Sheet } from './ui/Sheet';

const stamp = (p: FolderPoint) => format(new Date(p.createdAt), 'yyyy-MM-dd HH:mm:ss.SSS');
const scoped = (p: FolderPoint) => p.excluded + p.oversized > 0;
const labels = { added: 'folderAdded', removed: 'folderRemoved', modified: 'folderModified', unchanged: 'folderUnchanged' } as const;

function Rows({ entries }: { entries: Change[] }) {
  // Bound initial DOM size without hiding the tail of a large manifest.
  const [limit, setLimit] = useState(200);
  return <div className="flex-1 min-h-0 overflow-auto px-4 pb-4">
    {entries.slice(0, limit).map(entry => {
      const Icon = entry.directory ? Folder : File;
      return <div key={entry.path} className="flex items-start gap-2 py-2 border-b border-[hsl(var(--line))] text-xs">
        <Icon size={15} className="shrink-0 mt-px text-muted-foreground" />
        <bdi className="flex-1 break-all whitespace-pre-wrap font-mono">{entry.path}{entry.directory && '/'}</bdi>
        {!entry.directory && <span className="tabular-nums text-faint">{entry.size.toLocaleString(locale)} B</span>}
        <span className={entry.kind === 'removed' ? 'text-negative' : entry.kind === 'unchanged' ? 'text-faint' : 'font-semibold'}>
          {tr(labels[entry.kind])}
        </span>
      </div>;
    })}
    {limit < entries.length && <Button className="mt-2" onClick={() => setLimit(limit + 200)}>{tr('folderShowMore')}</Button>}
  </div>;
}

interface Pending { request: FolderRequest; point: FolderPoint; plan: FolderPreview }

export function FolderTimeline({ folderId, folderPath }: { folderId: number; folderPath: string }) {
  const prompt = useManualNote();
  const client = useQueryClient();
  const history = useQuery({ queryKey: ['folder-timeline', folderId], queryFn: () => timeline(folderId), staleTime: 0 });
  const points = history.data?.points ?? [];
  const [selected, setSelected] = useState<number>();
  const [pending, setPending] = useState<Pending>();
  const [confirmed, setConfirmed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>();
  const [saved, setSaved] = useState<boolean>();
  const [result, setResult] = useState<{ path: string; rollback: string | null }>();
  const [changesOnly, setChangesOnly] = useState(false);
  const rail = useRef<HTMLDivElement>(null);
  const index = Math.max(0, points.findIndex(p => p.id === selected));
  const point = points[index];
  const inPlace = pending?.request.destination === null;

  function select(id: number) {
    setSelected(id);
    setSaved(undefined);
  }
  useEffect(() => {
    const el = rail.current;
    if (!el || busy || pending || !point) return;
    el.querySelector('[aria-current="true"]')?.scrollIntoView({ block: 'nearest' });
    function wheel(event: WheelEvent) {
      if (event.ctrlKey || !event.deltaY || Math.abs(event.deltaX) > Math.abs(event.deltaY)) return;
      event.preventDefault();
      // One wheel event visits at most one neighbour, regardless of delta magnitude.
      setSelected(id => {
        const pos = Math.max(0, points.findIndex(p => p.id === id));
        return points[pos + Math.sign(event.deltaY)]?.id ?? points[pos].id;
      });
      setSaved(undefined);
    }
    el.addEventListener('wheel', wheel, { passive: false });
    return () => el.removeEventListener('wheel', wheel);
  }, [busy, pending, point, points]);

  async function run(action: () => Promise<void>) {
    setBusy(true);
    setError(undefined);
    setSaved(undefined);
    try { await action(); }
    catch (e) { setPending(undefined); setError(e); void history.refetch(); }
    finally { setBusy(false); }
  }
  function save(note: string | null) {
    void run(async () => {
      const id = await capture(folderId, note);
      setSaved(id != null);
      await history.refetch();
      if (id != null) setSelected(id);
      void client.invalidateQueries({ queryKey: ['cas-size'] });
    });
  }
  function review(original: boolean) {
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
    <div className="flex items-center justify-between gap-3 px-5 py-3 border-b border-[hsl(var(--line))]">
      <p className="text-xs text-muted-foreground">{tr('folderWheel')}</p>
      <Button onClick={() => prompt({ scope: 'folder', path: folderPath, submit: save })} disabled={busy} icon={<Camera size={15} />}>{tr('folderSave')}</Button>
    </div>
    <div aria-live="polite" className="px-5 text-xs break-all">
      {busy && <p className="py-2">{tr('folderVerifying')}</p>}
      {saved !== undefined && <p className="py-2">{tr(saved ? 'folderSaved' : 'folderNoChange')}</p>}
      {(error != null || history.error) && <p role="alert" className="text-negative py-2">{diagnostic(error ?? history.error)}</p>}
      {!!history.data?.unavailable && <p className="text-negative py-2">{tr('folderUnavailable', history.data.unavailable)}</p>}
      {result && <div className="py-2 select-text">
        <p>{tr('folderVerified', result.path)}</p>
        {result.rollback && <p className="font-semibold">{tr('folderRollback', result.rollback)}</p>}
        <Button size="sm" onClick={() => setResult(undefined)}>{tr('close')}</Button>
      </div>}
    </div>
    {history.isLoading ? <p className="m-auto">{tr('folderVerifying')}</p>
      : !point ? <p className="m-auto max-w-xs text-center text-muted-foreground">{tr('folderEmpty')}</p>
      : <div className="flex flex-1 min-h-0">
        <div ref={rail} data-folder-rail className="w-[240px] shrink-0 overflow-auto overscroll-contain p-2 bg-surface-sunken/40 border-r border-[hsl(var(--line))]">
          {points.map(p => <button key={p.id} aria-current={p.id === point.id} onClick={() => select(p.id)}
            disabled={busy}
            className={`w-full text-left p-3 rounded-xl mb-1 ${p.id === point.id ? 'bg-card shadow-card ring-1 ring-inset ring-primary' : 'hover:bg-foreground/[0.04]'}`}>
            <time className="text-sm font-semibold tabular-nums">{stamp(p)}</time>
            <div className="flex flex-wrap gap-2 items-center mt-1.5">
              <strong className="inline-flex items-center gap-1 text-xs bg-primary/10 px-2 py-1 rounded-md">
                <Folders size={17} />{tr(scoped(p) ? 'pointScoped' : 'pointWhole')}
              </strong>
              <SnapshotSource source={p.source} />
            </div>
            <p className="mt-1 text-xs text-muted-foreground">{tr('folderChanges', p.entries.filter(e => e.kind !== 'unchanged').length)}</p>
            {p.note && <p className="text-xs mt-1 line-clamp-2 break-all">{p.note}</p>}
          </button>)}
        </div>
        <div className="flex-1 min-w-0 flex flex-col">
          <div className="p-4 space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-1">
              <h2 className="font-semibold tabular-nums">{stamp(point)} · {index + 1} / {points.length}</h2>
              <NoteEditor key={point.id} variant="button" initialNote={point.note} label={tr('noteOnThisVersion')}
                onSave={note => void run(async () => {
                  await setFolderNote(folderId, point.id, note);
                  await history.refetch();
                })} />
            </div>
            {point.note && <p className="text-xs select-text whitespace-pre-wrap max-h-20 overflow-auto break-all">{point.note}</p>}
            <p className="text-xs text-muted-foreground">{tr(index === points.length - 1 ? 'folderBaseline' : 'folderCompare')}</p>
            {scoped(point) && <p className="text-xs font-medium">{tr('folderOmitted', point.excluded, point.oversized)}</p>}
            <label className="flex gap-2 items-center text-xs">
              <input type="checkbox" checked={changesOnly} onChange={e => setChangesOnly(e.target.checked)} />
              {tr('folderOnlyChanges')}
            </label>
          </div>
          <Rows key={point.id + String(changesOnly)} entries={point.entries.filter(e => !changesOnly || e.kind !== 'unchanged')} />
          <div className="flex gap-2 flex-wrap p-3 border-t border-[hsl(var(--line))]">
            <Button icon={<FolderInput size={14} />} variant="primary" onClick={() => review(false)} disabled={busy}>{tr('folderExport')}</Button>
            {!scoped(point) && <Button icon={<RotateCcw size={14} />} onClick={() => review(true)} disabled={busy}>{tr('folderInPlace')}</Button>}
          </div>
        </div>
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
