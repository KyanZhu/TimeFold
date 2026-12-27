import { HardDrive } from 'lucide-react';
import { tr } from '@/lib/i18n';
import { storageQuit, type StorageNotice } from '@/lib/tauri';
import { SelectLibrary } from './settings/SelectLibrary';
import { Button } from './ui/Button';

export function StorageStartup({ failure, notice, onContinue }: {
  failure?: string;
  notice?: StorageNotice;
  onContinue?: () => void;
}) {
  const [message, ...locations] = failure?.split('\n') ?? [];
  const [code, reason] = message?.split(':') ?? [];
  const conflict = code === 'storageConflict';
  const records = code === 'storageRecordsInvalid';
  const title = conflict ? tr('storageConflict') : failure ? tr('storageUnavailable') : !notice ? tr('storageOpening')
    : notice.selection ? tr(notice.error ? 'selectionStopped' : 'selectionSucceeded')
    : notice.error ? tr('migrationStopped') : tr('migrationSucceeded');
  return (
    <main className="h-screen grid place-items-center px-8" data-tauri-drag-region>
      <section role={failure || notice?.error ? 'alert' : 'status'} className="max-w-lg max-h-[85vh] overflow-y-auto p-6 rounded-xl bg-card shadow-card space-y-4">
        <HardDrive className="text-primary" />
        <h1 className="font-semibold">{title}</h1>
        {notice && <div className="text-sm space-y-2 break-all select-text">
          <p><strong>{tr('migrationActive')}</strong><br />{notice.error ? notice.source : notice.target}</p>
          {notice.source !== notice.target &&
            <p>{tr(notice.error ? 'storageTo' : 'storageFrom')}<br />{notice.error ? notice.target : notice.source}</p>}
        </div>}
        <p className="text-sm text-muted-foreground">
          {conflict ? tr('storageConflictHelp') : failure ? tr('storageRecovery') : !notice ? tr('storageWait')
            : notice.selection ? tr(notice.error ? 'selectionRetry' : 'selectionKeep')
            : notice.error ? tr('migrationRetry') : tr('migrationKeep')}
        </p>
        {conflict && locations.length > 0 && <details className="text-xs text-muted-foreground">
          <summary className="cursor-pointer">{tr('storageConflictPaths')}</summary>
          <ul className="space-y-2 pt-2 select-text break-all font-mono">
            {[...new Set(locations)].map(path => <li key={path}>{path}</li>)}
          </ul>
        </details>}
        {!conflict && (failure || notice?.error) && <p className="text-xs break-all select-text text-destructive">
          {records ? tr('storageRecordsInvalid') : failure || notice?.error}
        </p>}
        {failure && !records && <SelectLibrary recovery conflict={conflict} initialError={conflict ? reason : undefined} />}
        {failure && <Button onClick={() => void storageQuit()}>{tr('quit')}</Button>}
        {notice && <Button onClick={onContinue}>{tr('continueStorage')}</Button>}
      </section>
    </main>
  );
}
