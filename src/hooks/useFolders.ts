import { useQuery, useMutation, useQueryClient, type QueryClient } from '@tanstack/react-query';
import * as api from '@/lib/tauri';
import type { Folder, FolderConfig } from '@/lib/types';

const monitored = (folders: Folder[]) => folders.filter(f => f.active !== false);

export function useFolders(includeInactive = false) {
  return useQuery({
    queryKey: ['folders'],
    queryFn: api.listFolders,
    select: includeInactive ? undefined : monitored,
  });
}

// An interrupted scan emits no final event. Invalidation can reuse a pending
// first read, so discard that response before fetching the committed history.
export function refreshFolderHistory(qc: QueryClient, id: number) {
  for (const key of ['files', 'folder-timeline']) {
    const filter = { queryKey: [key, id], exact: true };
    void qc.cancelQueries(filter);
    void qc.invalidateQueries(filter);
  }
}

export function useAddFolder() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ path, config }: { path: string; config?: FolderConfig }) =>
      api.addFolder(path, config),
    onSuccess: ({ id }) => {
      refreshFolderHistory(qc, id);
      return qc.invalidateQueries({ queryKey: ['folders'] });
    },
  });
}

export function useRemoveFolder() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (id: number) => api.removeFolder(id),
    onSuccess: (_, id) => {
      qc.setQueryData<Folder[]>(['folders'], folders =>
        folders?.map(folder => folder.id === id ? { ...folder, active: false, paused: false } : folder));
      refreshFolderHistory(qc, id);
      return qc.invalidateQueries({ queryKey: ['folders'] });
    },
  });
}

export function useUpdateFolderConfig() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ id, config }: { id: number; config: FolderConfig }) =>
      api.updateFolderConfig(id, config),
    onSuccess: () => qc.invalidateQueries({ queryKey: ['folders'] }),
  });
}

export function useRenameFolder() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ id, displayName }: { id: number; displayName: string }) =>
      api.renameFolder(id, displayName),
    onSuccess: () => qc.invalidateQueries({ queryKey: ['folders'] }),
  });
}

export function useToggleFolderPause() {
  const qc = useQueryClient();
  return useMutation({
    mutationKey: ['pause-folder'],
    mutationFn: ({ id, paused }: { id: number; paused: boolean }) =>
      api.toggleFolderPause(id, paused),
    onSuccess: () => qc.invalidateQueries({ queryKey: ['folders'] }),
  });
}
