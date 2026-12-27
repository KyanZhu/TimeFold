import { useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useTrashActions } from './Trash';
import { Trash2, FolderOpen, History, Pause, Play, Settings2 } from 'lucide-react';
import { useContextMenu } from '@/hooks/useContextMenu';
import { useRemoveFolder, useToggleFolderPause } from '@/hooks/useFolders';
import { useToast } from '@/context/ToastContext';
import { diagnostic } from '@/lib/diagnostic';
import { tr } from '@/lib/i18n';
import { formatPath, openStorageLocation, storageLocation } from '@/lib/tauri';
import type { Folder } from '@/lib/types';
import { ContextMenu } from './ContextMenu';
import { Sheet, SheetFooter } from './ui/Sheet';
import { Button } from './ui/Button';

function StopWatching({ folder, onClose }: { folder: Folder; onClose: () => void }) {
  const navigate = useNavigate();
  const remove = useRemoveFolder();
  const storage = useQuery({ queryKey: ['storage-location'], queryFn: storageLocation, staleTime: 0, retry: false, refetchOnWindowFocus: false });
  const reveal = useMutation({ mutationFn: openStorageLocation });
  const { toast } = useToast();
  const title = tr('stopWatchingTitle', folder.displayName);
  const ready = !!storage.data && !storage.error && !storage.isFetching;

  async function confirm() {
    try {
      await remove.mutateAsync(folder.id);
      toast('info', tr('stoppedWatching', folder.displayName), {
        action: { label: tr('viewSavedHistory'), onClick: () => navigate('/folder/' + folder.id) },
      });
      onClose();
    } catch {
      // Keep the dialog open with the mutation error for retry or cancellation.
    }
  }

  return (
    <Sheet open onClose={onClose} width={500} label={title} role="alertdialog" dismissible={!remove.isPending}>
      <div className="min-h-0 overflow-y-auto px-6 pt-6 space-y-4 text-sm">
        <h2 className="text-md font-semibold break-all">{title}</h2>
        <dl className="rounded-lg bg-foreground/[0.045] p-3 space-y-3">
          <div>
            <dt className="text-xs text-muted-foreground">{tr('monitoredPath')}</dt>
            <dd className="selectable font-mono break-all mt-1">{formatPath(folder.path)}</dd>
          </div>
          <div>
            <dt className="text-xs text-muted-foreground">{tr('storageLocation')}</dt>
            {ready && storage.data && (
              <dd>
                <p className="selectable font-mono break-all mt-1">{formatPath(storage.data.path)}</p>
                <Button className="mt-2" size="sm" icon={<FolderOpen size={14} />} loading={reveal.isPending}
                  disabled={remove.isPending} onClick={() => reveal.mutate()}>
                  {tr('openStorage')}
                </Button>
                {reveal.error && <p role="alert" className="mt-2 text-negative break-words">{tr('openDestinationError', diagnostic(reveal.error))}</p>}
              </dd>
            )}
            {storage.isFetching && <dd>{tr('storageOpening')}</dd>}
            {storage.error && (
              <dd>
                <p role="alert" className="text-negative break-words">{tr('storageUnavailable')} · {diagnostic(storage.error)}</p>
                <Button size="sm" onClick={() => void storage.refetch()}>{tr('retryLocation')}</Button>
              </dd>
            )}
          </div>
        </dl>
        <p className="leading-relaxed">{tr('stopWatchingWarning')}</p>
        <p className="text-muted-foreground leading-relaxed">{tr('manualCleanup')}</p>
        {remove.error && <p role="alert" className="text-negative break-words">{diagnostic(remove.error)}</p>}
      </div>
      <SheetFooter>
        <Button data-autofocus disabled={remove.isPending} onClick={onClose}>{tr('cancel')}</Button>
        <Button variant="primary" loading={remove.isPending} disabled={!ready || reveal.isPending}
          onClick={() => void confirm()}>{tr('stopWatching')}</Button>
      </SheetFooter>
    </Sheet>
  );
}

export function useFolderMenu() {
  const navigate = useNavigate();
  const toggle = useToggleFolderPause();
  const { toast } = useToast();
  const { menu, open, close } = useContextMenu();
  const trash = useTrashActions();
  const [pending, setPending] = useState<Folder>();

  function show(e: React.MouseEvent, folder: Folder) {
    const path = '/folder/' + folder.id;
    if (folder.active === false) {
      open(e, trash.items(folder));
      return;
    }
    open(e, [
      { label: tr('openLabel'), icon: <FolderOpen size={14} />, onClick: () => navigate(path) },
      { label: tr('recoverFiles'), icon: <History size={14} />, onClick: () => navigate(path + '/recover') },
      { label: tr('folderSettings'), icon: <Settings2 size={14} />, onClick: () => navigate(path + '/settings') },
      {
        label: folder.paused ? tr('resumeWatching') : tr('pauseWatching'),
        icon: folder.paused ? <Play size={14} /> : <Pause size={14} />,
        onClick: () => toggle.mutate({ id: folder.id, paused: !folder.paused }, {
          onError: error => toast('error', diagnostic(error)),
        }),
        separator: true,
      },
      { label: tr('stopWatching'), icon: <Trash2 size={14} />, onClick: () => setPending(folder) },
    ]);
  }

  return {
    show,
    dialogs: <>
      {menu && <ContextMenu {...menu} width={244} onClose={close} />}
      {trash.dialog}
      {pending && <StopWatching folder={pending} onClose={() => setPending(undefined)} />}
    </>,
  };
}
