import { useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { useQueryClient } from '@tanstack/react-query';
import { beginFolderRequest, endFolderRequest, confirmFolder, pickFolder } from '@/lib/tauri';
import type { Folder } from '@/lib/types';
import { DEFAULT_CONFIG } from '@/lib/folderDefaults';
import { diagnostic } from '@/lib/diagnostic';
import { tr } from '@/lib/i18n';
import { useToast } from '@/context/ToastContext';
import { refreshFolderHistory } from './useFolders';

type Pending = { token: Promise<string>; stopping: boolean };

export function useFolderConfirmation(onClose: () => void) {
  const qc = useQueryClient();
  const { toast } = useToast();
  const current = useRef<Pending | null>(null);
  const picker = useRef(0);
  const [phase, setPhase] = useState<'idle' | 'picking' | 'adding' | 'stopping'>('idle');
  const close = useRef(onClose);
  close.current = onClose;

  function refresh(folder?: Folder | null) {
    if (folder) {
      refreshFolderHistory(qc, folder.id);
      qc.setQueryData<Folder[]>(['folders'], old => [...(old ?? []).filter(f => f.id !== folder.id), folder]);
    }
    void qc.invalidateQueries({ queryKey: ['folders'] });
  }

  useEffect(() => {
    const listener = listen('folder:cancel-open', () => {
      picker.current++;
      current.current = null; // native close owns cancellation and drain
      setPhase('idle');
      close.current();
      refresh();
    });
    return () => {
      picker.current++;
      const job = current.current;
      current.current = null;
      if (job && !job.stopping) {
        void job.token.then(token => endFolderRequest(token, true)).then(refresh).catch(e => toast('error', diagnostic(e)));
      }
      void listener.then(dispose => dispose()).catch(() => {});
    };
  }, []);

  async function pick(select: (path: string) => void) {
    if (current.current) return;
    const id = ++picker.current;
    setPhase('picking');
    try {
      const path = await pickFolder();
      if (path && id === picker.current) select(path);
    } catch (e) {
      if (id === picker.current) toast('error', tr('couldNotOpenTheFolderPicker', diagnostic(e)));
    } finally {
      if (id === picker.current) setPhase('idle');
    }
  }

  async function confirm(path: string, globs: string[], accepted: (folder: Folder) => void) {
    if (current.current) return;
    const job = { token: beginFolderRequest(), stopping: false };
    current.current = job;
    setPhase('adding');
    let token: string | undefined;
    try {
      token = await job.token;
      if (current.current !== job || job.stopping) return;
      const folder = await confirmFolder(token, path, { ...DEFAULT_CONFIG, ignore_globs: globs });
      if (current.current !== job || job.stopping) return;
      refresh(folder);
      accepted(folder);
    } catch (e) {
      if (current.current === job && !job.stopping) toast('error', diagnostic(e));
    } finally {
      if (current.current === job && !job.stopping) {
        current.current = null;
        setPhase('idle');
        if (token) void endFolderRequest(token, false).catch(() => refresh());
      }
    }
  }

  async function cancel(after: () => void) {
    picker.current++;
    const job = current.current;
    if (!job) { setPhase('idle'); after(); return; }
    if (job.stopping) return;
    job.stopping = true;
    setPhase('stopping');
    try {
      const folder = await endFolderRequest(await job.token, true);
      if (current.current !== job) return;
      refresh(folder);
      if (folder?.paused) toast('info', tr('pausedNotice', folder.displayName));
    } catch (e) {
      if (current.current !== job) return;
      refresh();
      toast('error', tr('cancelFolderError', diagnostic(e)));
    }
    if (current.current === job) {
      current.current = null;
      setPhase('idle');
      after();
    }
  }

  return { phase, pick, confirm, cancel, busy: phase === 'adding' || phase === 'stopping' };
}
