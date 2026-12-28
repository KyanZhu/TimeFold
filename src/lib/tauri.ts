import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import type {
  Folder,
  FolderConfig,
  DirEntryInfo,
  FileEntry,
  Snapshot,
  DiffResult,
  RewindResult,
  GlobalSettings,
  ActivityEntry,
  StorageEntry,
  IntegrityResult,
  QaTestResult,
  BulkRecoverArgs,
  BulkRecoverResult,
} from './types';


export interface TrashPreview {
  id: number; token: string; displayName: string; path: string; library: string;
  files: number; versions: number; points: number; notes: number; activities: number;
}
export const restoreMonitoring = (id: number) => invoke<Folder>('restore_monitoring', { id });
export const previewTrash = (id: number) => invoke<TrashPreview>('preview_trash', { id });
// True means that metadata deletion committed but some objects still need cleanup.
export const deleteTrash = (plan: TrashPreview) => invoke<boolean>('delete_trash', { plan });
export const pendingTrash = () => invoke<boolean>('pending_trash');
export const retryTrash = () => invoke<boolean>('retry_trash');

interface Library { path: string; id: string; default: boolean }
export interface LibrarySelection {
  source: Library; target: Library; recovery: boolean; conflict?: object;
  wal?: { copy: Library; bytes: number };
  identity: string[]; digest: string;
  folders: number; watching: number; versions: number; points: number; notes: number; latest: number | null;
}
export const previewLibrary = (chosen: string) => invoke<LibrarySelection>('preview_library', { chosen });
export const selectLibrary = (plan: LibrarySelection) => invoke<void>('select_library', { plan });
export interface RecoveryProject {
  id: number; name: string; path: string; archived: boolean; scanComplete: boolean; complete: boolean;
  versions: number[]; points: number[];
  issues: { kind: string; id: number; detail: string }[];
}
export interface RecoveryReport {
  token: string; source: string; isolation: string | null; issues: string[]; folders: RecoveryProject[];
}
export interface RecoveryDestination {
  token: string; library: Library; ids: number[]; bytes: number; free: number;
}
export const diagnoseLibrary = (chosen: string | null) => invoke<RecoveryReport>('diagnose_library', { chosen });
export const previewRecovery = (token: string, parent: string, ids: number[]) =>
  invoke<RecoveryDestination>('preview_recovery', { token, parent, ids });
export const cancelRecovery = (token: string) => invoke<void>('cancel_recovery', { token });
export const recoverLibrary = (token: string) =>
  invoke<{ selection: LibrarySelection | null; switchError: string | null }>('recover_library', { token });
export interface StorageNotice { selection: boolean; source: string; target: string; error: string | null }
export interface StoragePlan {
  source: string; sourceId: string; target: string; id: string; directoryId: string;
  default: boolean; bytes: number; free: number;
}
export const storageReady = () => invoke<StorageNotice | null>('storage_ready');
export const storageQuit = () => invoke<void>('storage_quit');
export const storagePaths = () => invoke<{ preferred: string; legacy: string | null }>('storage_paths');
export const storageLocation = () => invoke<{ path: string; default: boolean }>('storage_location');
export const previewStorage = (chosen: string | null) => invoke<StoragePlan>('preview_storage', { chosen });
export const migrateStorage = (plan: StoragePlan) => invoke<void>('migrate_storage', { plan });

export function formatPath(path: string): string {
  if (path.startsWith('\\\\?\\UNC\\')) return '\\\\' + path.slice(8);
  if (path.startsWith('\\\\?\\')) return path.slice(4);
  return path;
}

export async function getPlatform(): Promise<string> {
  return invoke('get_platform');
}

export async function listFolders(): Promise<Folder[]> {
  return invoke('list_folders', { includeInactive: true });
}

export const beginFolderRequest = () => invoke<string>('begin_folder_request');
export const endFolderRequest = (token: string, cancel: boolean) =>
  invoke<Folder | null>('end_folder_request', { token, cancel });
export const confirmFolder = (token: string, path: string, config: FolderConfig) =>
  invoke<Folder>('confirm_folder', { token, path, config });

export async function listDirectory(root: string, rel: string, globs: string[], signal: AbortSignal): Promise<DirEntryInfo[]> {
  const token = await beginFolderRequest();
  const cancel = () => { void endFolderRequest(token, true).catch(() => {}); };
  if (signal.aborted) { cancel(); return []; }
  signal.addEventListener('abort', cancel, { once: true });
  try {
    let page = await invoke<DirEntryInfo[]>('list_directory', { root, rel, globs, token });
    const rows = [...page];
    while (!signal.aborted && page.length === 1024) {
      page = await invoke<DirEntryInfo[]>('more_directory', { token });
      rows.push(...page);
    }
    return rows;
  } finally {
    signal.removeEventListener('abort', cancel);
    if (!signal.aborted) await endFolderRequest(token, false);
  }
}

export async function addFolder(path: string, config?: FolderConfig): Promise<Folder> {
  return invoke('add_folder', { path, config: config ?? null });
}

export async function updateFolderConfig(id: number, config: FolderConfig): Promise<Folder> {
  return invoke('update_folder_config', { id, config });
}

export async function renameFolder(id: number, displayName: string): Promise<Folder> {
  return invoke('rename_folder', { id, displayName });
}

export async function removeFolder(id: number): Promise<void> {
  return invoke('remove_folder', { id });
}

export async function listFiles(folderId: number): Promise<FileEntry[]> {
  return invoke('list_files', { folderId });
}

export async function listSnapshots(fileId: number): Promise<Snapshot[]> {
  return invoke('list_snapshots', { fileId });
}

export async function triggerManualSnapshot(file: FileEntry, note: string | null): Promise<Snapshot> {
  return invoke('trigger_manual_snapshot', { fileId: file.id, expectedPath: file.relPath, note });
}

export async function previewDiff(
  snapshotId: number,
  againstCurrent: boolean,
): Promise<DiffResult> {
  return invoke('preview_diff', { snapshotId, againstCurrent });
}

export async function rewindTo(
  snapshotId: number,
  autoSaveCurrent: boolean,
): Promise<RewindResult> {
  return invoke('rewind_to', { snapshotId, autoSaveCurrent });
}

export async function getGlobalSettings(): Promise<GlobalSettings> {
  return invoke('get_global_settings');
}

export async function updateGlobalSettings(settings: GlobalSettings): Promise<GlobalSettings> {
  return invoke('update_global_settings', { settings });
}


export async function runGc(): Promise<number> {
  return invoke('run_gc');
}

export async function setFileNote(id: number, note: string | null): Promise<void> {
  return invoke('set_file_note', { id, note });
}

export async function setSnapshotNote(id: number, note: string | null): Promise<void> {
  return invoke('set_snapshot_note', { id, note });
}

export async function searchNotes(folderId: number, query: string): Promise<import('./types').NoteHit[]> {
  return invoke('search_notes', { folderId, query });
}

export async function setFileOverride(fileId: number, noAutoSnapshot: boolean): Promise<void> {
  return invoke('set_file_override', { fileId, noAutoSnapshot });
}

export async function setPathOverride(folderId: number, pathPrefix: string, noAutoSnapshot: boolean): Promise<number> {
  return invoke('set_path_override', { folderId, pathPrefix, noAutoSnapshot });
}

export async function cleanupOrphanedFiles(): Promise<number> {
  return invoke('cleanup_orphaned_files');
}

export async function getDedupStats(): Promise<import('./types').DedupStats> {
  return invoke('get_dedup_stats');
}


export async function pickFolder(): Promise<string | null> {
  const result = await open({ directory: true, multiple: false });
  if (typeof result === 'string') return result;
  return null;
}

export async function toggleFolderPause(id: number, paused: boolean): Promise<Folder> {
  return invoke('toggle_folder_pause', { id, paused });
}

export const openStorageLocation = () => invoke<void>('open_storage_location');

export async function listActivityLog(folderId: number, limit?: number): Promise<ActivityEntry[]> {
  return invoke('list_activity_log', { folderId, limit: limit ?? null });
}

export async function getStorageBreakdown(folderId: number): Promise<StorageEntry[]> {
  return invoke('get_storage_breakdown', { folderId });
}

export async function runIntegrityCheck(): Promise<IntegrityResult> {
  return invoke('run_integrity_check');
}

export async function getCasSize(): Promise<number> {
  return invoke('get_cas_size');
}

export async function listFilesPaged(
  folderId: number,
  limit?: number,
  offset?: number,
): Promise<{ items: FileEntry[]; total: number }> {
  return invoke('list_files_paged', { folderId, limit: limit ?? null, offset: offset ?? null });
}

export async function getSnapshotLineStats(fileId: number): Promise<import('./types').SnapshotLineStats[]> {
  return invoke('snapshot_line_stats', { fileId });
}

export async function runQaSuite(): Promise<QaTestResult[]> {
  return invoke<QaTestResult[]>('run_qa_suite');
}

export async function bulkRecover(args: BulkRecoverArgs): Promise<BulkRecoverResult> {
  return invoke('bulk_recover', { args });
}
