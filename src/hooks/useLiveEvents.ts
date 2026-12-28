import { listen } from '@tauri-apps/api/event';
import { diagnostic } from '@/lib/diagnostic';
import { tr } from '@/lib/i18n';
import { useEffect, useRef } from 'react';
import { useLocation } from 'react-router-dom';
import { useQueryClient } from '@tanstack/react-query';
import * as events from '@/lib/events';
import { useToast } from '@/context/ToastContext';

export function useLiveEvents() {
  const qc = useQueryClient();
  const { toast } = useToast();
  const location = useLocation();
  const openFolderRef = useRef<number | null>(null);
  const fileInvalidateTimers = useRef<Map<number, ReturnType<typeof setTimeout>>>(new Map());

  const match = location.pathname.match(/^\/folder\/(\d+)/);
  openFolderRef.current = match ? Number(match[1]) : null;

  useEffect(() => {
    async function refreshFolderQuery(key: 'files' | 'folder-timeline', folderId: number) {
      // With no cached data, invalidation alone can reuse a first read that
      // started before the event. Discard its result even if IPC finishes late.
      const scope = { queryKey: [key, folderId], exact: true };
      await qc.cancelQueries(scope);
      await qc.invalidateQueries(scope);
    }

    function scheduleFilesInvalidate(folderId: number) {
      const existing = fileInvalidateTimers.current.get(folderId);
      if (existing) clearTimeout(existing);
      const t = setTimeout(() => {
        qc.invalidateQueries({ queryKey: ['files', folderId] });
        void refreshFolderQuery('folder-timeline', folderId);
        fileInvalidateTimers.current.delete(folderId);
      }, 1_200);
      fileInvalidateTimers.current.set(folderId, t);
    }

    const unsubs = [
      listen<string>('folder:cancel-error', e => toast('error', tr('cancelFolderError', diagnostic(e.payload)))),
      events.onScanProgress(({ folder_id, status }) => {
        if (status === 'paused') void qc.invalidateQueries({ queryKey: ['folders'] });
        if (status === 'running' || status === 'pending') return;
        void refreshFolderQuery('files', folder_id);
        if (openFolderRef.current === folder_id) {
          qc.invalidateQueries({ queryKey: ['snapshots'] });
          qc.invalidateQueries({ queryKey: ['line-stats'] });
        }
        qc.invalidateQueries({ queryKey: ['activity', folder_id] });
      }),
      events.onFolderPoint((folderId) => {
        void refreshFolderQuery('folder-timeline', folderId);
        qc.invalidateQueries({ queryKey: ['cas-size'] });
      }),
      events.onSnapshotCreated((p) => {
        qc.invalidateQueries({ queryKey: ['snapshots', p.file_id] });
        qc.invalidateQueries({ queryKey: ['line-stats', p.file_id] });
        qc.invalidateQueries({ queryKey: ['activity', p.folder_id] });
        qc.invalidateQueries({ queryKey: ['recent-activity'] });
        qc.invalidateQueries({ queryKey: ['cas-size'] });
        scheduleFilesInvalidate(p.folder_id);
      }),

      events.onFileDeleted((p) => {
        scheduleFilesInvalidate(p.folderId);
        qc.invalidateQueries({ queryKey: ['activity', p.folderId] });
        if (openFolderRef.current === p.folderId) {
          toast('info', tr('fileDeletedNotice', p.relPath.split('/').pop()));
        }
      }),

      events.onFileRestored((p) => {
        qc.invalidateQueries({ queryKey: ['files', p.folderId] });
        qc.invalidateQueries({ queryKey: ['snapshots', p.fileId] });
      }),

      events.onFileRenamed((p) => {
        scheduleFilesInvalidate(p.folder_id);
        qc.invalidateQueries({ queryKey: ['snapshots', p.file_id] });
        if (openFolderRef.current === p.folder_id) {
          toast('info', tr('fileRenamedNotice', p.old_path.split('/').pop(), p.new_path.split('/').pop()));
        }
      }),

      events.onError((p) => {
        console.error('[TimeFold]', p.code, p.message, p.context);
        toast('error', diagnostic(p.message));
      }),
    ];

    const timers = fileInvalidateTimers.current;
    return () => {
      timers.forEach((t) => clearTimeout(t));
      timers.clear();
      unsubs.forEach((p) => p.then((fn) => fn()).catch(() => {}));
    };
  }, [qc, toast]);
}
