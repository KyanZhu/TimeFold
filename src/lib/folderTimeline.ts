import { invoke } from '@tauri-apps/api/core';

export interface Change {
  path: string;
  directory: boolean;
  kind: 'added' | 'modified' | 'removed' | 'unchanged';
  size: number;
}
export interface FolderPoint {
  id: number;
  createdAt: number;
  source: string;
  excluded: number;
  oversized: number;
  entries: Change[];
}
export interface FolderRequest {
  folderId: number;
  pointId: number;
  destination: string | null;
}
export interface FolderPreview {
  destination: string;
  token: string;
  changes: Change[];
  currentUnavailable: boolean;
  currentExcluded: number;
}

export const timeline = (folderId: number) =>
  invoke<{ points: FolderPoint[]; unavailable: number }>('folder_timeline', { folderId });
export const capture = (folderId: number) => invoke<number | null>('capture_folder', { folderId });
export const preview = (request: FolderRequest) => invoke<FolderPreview>('preview_folder', { request });
export const restore = (request: FolderRequest, token: string, confirmInPlace: boolean) =>
  invoke<string | null>('restore_folder', { request, token, confirmInPlace });
