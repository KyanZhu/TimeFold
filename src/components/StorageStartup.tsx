import { useState } from 'react';
import { HardDrive } from 'lucide-react';
import { tr } from '@/lib/i18n';
import { storagePaths, storageQuit, type StorageNotice } from '@/lib/tauri';
import { SelectLibrary } from './settings/SelectLibrary';
import { selectionProblem } from './settings/LibraryDiagnostic';
import { Button } from './ui/Button';

export function StorageStartup({ failure, notice, onContinue }: {
  failure?: string;
  notice?: StorageNotice;
  onContinue?: () => void;
}) {
  const [restricted, setRestricted] = useState(false);
  const [preferred, setPreferred] = useState('');
  const [busy, setBusy] = useState(false);
  const [message, ...locations] = failure?.split('\n') ?? [];
  const [code, reason] = message?.split(':') ?? [];
  const conflict = code === 'storageConflict';
  const records = code === 'storageRecordsInvalid';
  const detail = failure ? selectionProblem(failure) : undefined;
  if (restricted) return (
    <main className="h-screen grid place-items-center px-8" data-tauri-drag-region>
      <section className="max-w-lg max-h-[85vh] overflow-y-auto p-6 rounded-xl bg-card shadow-card space-y-4">
        <h1 className="font-semibold">{tr('restrictedStorage')}</h1>
        <p className="text-sm">{tr('restrictedHelp')}</p>
        {preferred && <p className="text-sm">{tr('defaultLibraryPath')}<br />
          <span className="font-mono text-xs select-text break-all">{preferred}</span>
        </p>}
        <p className="text-sm text-muted-foreground">{tr('storageRecovery')}</p>
        <p className="text-xs break-words select-text">{conflict ? tr('storageConflictHelp') : detail?.message}</p>
        <div className="flex gap-2">
          <Button onClick={() => setRestricted(false)}>{tr('back')}</Button>
          <Button onClick={() => void storageQuit()}>{tr('quit')}</Button>
        </div>
      </section>
    </main>
  );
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
        {!conflict && !detail?.diagnostic && (failure || notice?.error) && <p className="text-xs break-words select-text text-destructive">
          {detail?.message || notice?.error}
        </p>}
        {failure && !records && <SelectLibrary recovery conflict={conflict} onBusy={setBusy}
          initialError={conflict ? reason : detail?.diagnostic ? failure : undefined} />}
        {failure && <div className="flex flex-wrap gap-2">
          <Button disabled={busy} onClick={() => {
            setRestricted(true);
            void storagePaths().then(paths => setPreferred(paths.preferred)).catch(() => setPreferred(''));
          }}>{tr('restrictedStorage')}</Button>
          <Button disabled={busy} onClick={() => void storageQuit()}>{tr('quit')}</Button>
        </div>}
        {notice && <Button onClick={onContinue}>{tr('continueStorage')}</Button>}
      </section>
    </main>
  );
}
