import { useState } from 'react';
import { useMutation, useQuery, useQueryClient, type QueryClient } from '@tanstack/react-query';
import { useLocation, useNavigate } from 'react-router-dom';
import { RefreshCw, RotateCcw, Trash2 } from 'lucide-react';
import { useToast } from '@/context/ToastContext';
import type { ContextMenuItem } from '@/hooks/useContextMenu';
import type { Folder } from '@/lib/types';
import { diagnostic } from '@/lib/diagnostic';
import { tr } from '@/lib/i18n';
import * as api from '@/lib/tauri';
import { Sheet, SheetFooter } from './ui/Sheet';
import { Button } from './ui/Button';

const pendingKey = ['trash-pending'];

function refresh(qc: QueryClient, id: number, restored?: Folder) {
  void qc.cancelQueries({ queryKey: ['folders'] });
  qc.setQueryData<Folder[]>(['folders'], all => restored
    ? all?.map(f => f.id === id ? restored : f)
    : all?.filter(f => f.id !== id));
  const history = ['files', 'folder-timeline', 'history-diff', 'activity', 'notes-search', 'storage-breakdown'];
  const filter = { predicate: ({ queryKey: [key, owner] }: { queryKey: readonly unknown[] }) =>
    (history.includes(String(key)) && owner === id) || ['snapshots', 'line-stats', 'diff'].includes(String(key)) };
  void qc.cancelQueries(filter);
  if (!restored) qc.removeQueries({ ...filter, type: 'inactive' });
  void qc.invalidateQueries(filter);
  void qc.invalidateQueries({ queryKey: ['folders'] });
  for (const key of ['cas-size', 'dedup-stats']) {
    void qc.cancelQueries({ queryKey: [key] });
    void qc.invalidateQueries({ queryKey: [key] });
  }
}

function DeleteBackups({ folder, close }: { folder: Folder; close: () => void }) {
  const { pathname } = useLocation();
  const navigate = useNavigate();
  const qc = useQueryClient();
  const { toast } = useToast();
  const [checked, setChecked] = useState(false);
  const preview = useQuery({
    queryKey: ['trash-preview', folder.id],
    queryFn: () => api.previewTrash(folder.id),
    gcTime: 0, retry: false, refetchOnWindowFocus: false, refetchOnReconnect: false,
  });
  const remove = useMutation({
    mutationFn: api.deleteTrash,
    onSuccess: pending => {
      if (pathname.split('/')[1] === 'folder' && pathname.split('/')[2] === String(folder.id)) {
        navigate('/', { replace: true });
      }
      void qc.cancelQueries({ queryKey: pendingKey });
      if (pending) qc.setQueryData(pendingKey, true);
      void qc.invalidateQueries({ queryKey: pendingKey });
      refresh(qc, folder.id);
      toast('info', pending ? tr('trashPending') : tr('trashDeleted', folder.displayName));
      close();
    },
    onError: () => void qc.invalidateQueries({ queryKey: ['folders'] }),
  });
  const plan = preview.data;
  const matches = plan && plan.id === folder.id && plan.path === folder.path && plan.displayName === folder.displayName;
  const title = tr('trashTitle', folder.displayName);
  const error = preview.error || remove.error;
  const busy = remove.isPending;
  return (
    <Sheet open onClose={close} width={510} label={title} role="alertdialog" dismissible={!busy}>
      <div className="min-h-0 overflow-y-auto px-6 pt-6 space-y-4 text-sm">
        <h2 className="text-md font-semibold break-all">{title}</h2>
        {preview.isFetching ? <p>{tr('trashPreview')}</p> : matches ? <>
          <dl className="rounded-lg bg-foreground/[0.045] p-3 space-y-3">
            <div>
              <dt className="text-xs text-muted-foreground">{tr('monitoredPath')}</dt>
              <dd className="selectable font-mono break-all mt-1">{plan.path}</dd>
            </div>
            <div>
              <dt className="text-xs text-muted-foreground">{tr('storageLocation')}</dt>
              <dd className="selectable font-mono break-all mt-1">{plan.library}</dd>
            </div>
          </dl>
          <div className="space-y-1 tabular-nums">
            <p>{tr('trashImpact', plan.files, plan.versions, plan.points)}</p>
            <p>{tr('trashMetadata', plan.notes, plan.activities)}</p>
          </div>
          <p className="leading-relaxed">{tr('trashOnly')}</p>
          <label className="flex items-start gap-2 text-destructive font-medium">
            <input type="checkbox" className="mt-0.5 shrink-0" checked={checked} disabled={busy || !!error}
              onChange={event => setChecked(event.target.checked)} />
            {tr('trashAcknowledge')}
          </label>
        </> : !error && <p role="alert">{tr('trashStale')}</p>}
        {error && <p role="alert" className="text-negative break-words">{diagnostic(error)}</p>}
      </div>
      <SheetFooter>
        <Button data-autofocus disabled={busy} onClick={close}>{tr('cancel')}</Button>
        <Button variant="danger" loading={busy} disabled={!checked || !matches || !!error || preview.isFetching}
          onClick={() => plan && remove.mutate(plan)}>{tr('trashDelete')}</Button>
      </SheetFooter>
    </Sheet>
  );
}

export function useTrashActions() {
  const qc = useQueryClient();
  const { toast } = useToast();
  const [selected, setSelected] = useState<Folder>();
  const restore = useMutation({
    mutationFn: api.restoreMonitoring,
    onSuccess: f => {
      refresh(qc, f.id, f);
      toast('success', tr('trashRestored', f.displayName));
    },
    onError: error => {
      toast('error', diagnostic(error));
      void qc.invalidateQueries({ queryKey: ['folders'] });
    },
  });
  const items = (folder: Folder): ContextMenuItem[] => [
    { label: tr('trashRestore'), icon: <RotateCcw size={14} />, disabled: restore.isPending,
      onClick: () => restore.mutate(folder.id) },
    { label: tr('trashDelete'), icon: <Trash2 size={14} />, variant: 'destructive', disabled: restore.isPending,
      onClick: () => setSelected(folder) },
  ];
  return { items, dialog: selected && <DeleteBackups folder={selected} close={() => setSelected(undefined)} /> };
}

export function TrashActions({ folder }: { folder: Folder }) {
  const { items, dialog } = useTrashActions();
  return (
    <div className="flex flex-wrap items-center gap-2 px-6 pb-3">
      <p className="text-xs text-muted-foreground mr-auto">{tr('archiveHint')}</p>
      {items(folder).map(item =>
        <Button key={item.label} size="sm" icon={item.icon} disabled={item.disabled} onClick={item.onClick}
          variant={item.variant === 'destructive' ? 'quiet-danger' : 'secondary'}>{item.label}</Button>)}
      {dialog}
    </div>
  );
}

export function PendingCleanup({ collapsed }: { collapsed: boolean }) {
  const qc = useQueryClient();
  const { toast } = useToast();
  const { data } = useQuery({ queryKey: pendingKey, queryFn: api.pendingTrash });
  const retry = useMutation({
    mutationFn: api.retryTrash,
    onSuccess: pending => {
      qc.setQueryData(pendingKey, pending);
      toast(pending ? 'error' : 'success', tr(pending ? 'trashPending' : 'trashDone'));
    },
    onError: error => toast('error', diagnostic(error)),
    onSettled: () => void qc.invalidateQueries({ queryKey: ['cas-size'] }),
  });
  if (data !== true) return null;
  return (
    <div className="text-xs px-2 py-1 text-caution">
      {!collapsed && <p className="mb-1">{tr('trashPending')}</p>}
      <Button size="sm" icon={<RefreshCw size={13} />} loading={retry.isPending} aria-label={tr('trashRetry')}
        data-tip={tr('trashPending')} onClick={() => retry.mutate()}>{!collapsed && tr('trashRetry')}</Button>
    </div>
  );
}
