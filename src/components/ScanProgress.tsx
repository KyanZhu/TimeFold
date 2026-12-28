import { invoke } from '@tauri-apps/api/core';
import { useEffect, useState } from 'react';
import { tr, locale } from '@/lib/i18n';
import { onScanProgress } from '@/lib/events';
import type { ScanProgressPayload } from '@/lib/types';
import { Spinner } from './ui/Spinner';
import { Button } from './ui/Button';
import { Pause } from 'lucide-react';
import { useIsMutating } from '@tanstack/react-query';
import { useToggleFolderPause } from '@/hooks/useFolders';
import { useToast } from '@/context/ToastContext';
import { diagnostic } from '@/lib/diagnostic';

const labels = {
  pending: 'fileScanPending', running: 'fileScanRunning', paused: 'fileScanPaused',
  partial: 'fileScanPartial', failed: 'fileScanFailed', complete: 'fileScanComplete',
} as const;

export function ScanProgress({ folderId, paused }: { folderId: number; paused: boolean }) {
  const pause = useToggleFolderPause();
  const { toast } = useToast();
  const stopping = useIsMutating({
    mutationKey: ['pause-folder'],
    predicate: m => {
      const job = m.state.variables as { id: number; paused: boolean };
      return job?.id === folderId && job.paused;
    },
  }) > 0;
  const [progress, setProgress] = useState<ScanProgressPayload | null>(null);
  const [unavailable, setUnavailable] = useState(false);

  useEffect(() => {
    let cancelled = false;
    let request = 0;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // A previous watch can deliver a late event after a pause or restart.
    // Read the committed checkpoint, discarding out-of-order IPC responses.
    const read = async (initial: boolean) => {
      const current = ++request;
      try {
        const p = await invoke<ScanProgressPayload | null>('get_folder_scan_progress', { id: folderId });
        if (cancelled || current !== request) return;
        clearTimeout(timer);
        setUnavailable(false);
        if (p?.status === 'complete') {
          if (initial) { setProgress(null); return; }
          timer = setTimeout(() => setProgress(null), 2000);
        }
        setProgress(p);
      } catch {
        if (!cancelled && current === request) setUnavailable(true);
      }
    };
    const listener = onScanProgress((event) => {
      if (!cancelled && event.folder_id === folderId) void read(false);
    });
    listener.then(() => { if (!cancelled) void read(true); }).catch(() => {
      if (!cancelled) void read(true);
    });
    return () => {
      cancelled = true;
      clearTimeout(timer);
      listener.then((dispose) => dispose()).catch(() => {});
    };
  }, [folderId, paused]);

  if (stopping) return <p role="status" className="px-6 pb-3 text-xs">{tr('stoppingFolder')}</p>;
  if (unavailable) return <p role="status" className="px-6 pb-3 text-xs">{tr('fileScanReadError')}</p>;
  if (!progress?.status) return null;
  const status = paused ? 'paused' : progress.status;
  const busy = status === 'running' || status === 'pending';
  const incomplete = status === 'failed' || status === 'partial';
  const number = (n: number) => n.toLocaleString(locale);
  const { scanned, total, succeeded, skipped, failed } = progress;
  return (
    <div role="status" className="shrink-0 flex flex-wrap items-center gap-x-3 gap-y-1 px-6 pb-3 text-xs text-muted-foreground tabular-nums">
      {busy && <Spinner size={14} className="text-primary" />}
      <span>{tr(labels[status])}</span>
      {total > 0 && <>
        <progress className="flex-1 min-w-16 h-1 accent-primary" value={scanned} max={total} />
        <span>{number(scanned)} {tr('of')} {number(total)}</span>
      </>}
      <span>{tr('fileScanCounts', number(succeeded), number(skipped), number(failed))}</span>
      {busy && <Button size="sm" icon={<Pause size={13} />} data-tip={tr('pauseScanHint')}
        onClick={() => pause.mutate({ id: folderId, paused: true }, {
          onSuccess: folder => toast('info', tr('pausedNotice', folder.displayName)),
          onError: e => toast('error', diagnostic(e)),
        })}>{tr('pauseScan')}</Button>}
      {incomplete && <span className="basis-full">{tr('fileScanRetry')}</span>}
    </div>
  );
}
