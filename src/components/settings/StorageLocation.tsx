import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { FolderOpen, HardDrive } from 'lucide-react';
import { tr } from '@/lib/i18n';
import { pickFolder, storageLocation, previewStorage, migrateStorage, type StoragePlan } from '@/lib/tauri';
import { ConfirmDialog } from '@/components/ConfirmDialog';
import { Button } from '@/components/ui/Button';
import { selectionProblem } from './LibraryDiagnostic';
import { SelectLibrary } from './SelectLibrary';
import { Group } from './Group';
import { capacity } from '@/lib/storageCapacity';

export function StorageLocation({ dirty }: { dirty: boolean }) {
  const { data, error } = useQuery({ queryKey: ['storage-location'], queryFn: storageLocation });
  const [attempt, setAttempt] = useState(0);
  const [selecting, setSelecting] = useState(false);
  const [busy, setBusy] = useState(false);
  const [plan, setPlan] = useState<StoragePlan>();
  const [failure, setFailure] = useState('');
  async function preview(useDefault: boolean) {
    setAttempt(n => n + 1);
    setFailure('');
    setBusy(true);
    try {
      const path = useDefault ? null : await pickFolder();
      if (useDefault || path) setPlan(await previewStorage(path));
    } catch (e) {
      setFailure(String(e));
    } finally {
      setBusy(false);
    }
  }
  async function confirm() {
    if (!plan) return;
    setBusy(true);
    try {
      await migrateStorage(plan);
    } catch (e) {
      setFailure(String(e));
      setPlan(undefined);
      setBusy(false);
    }
  }
  return (
    <Group title={tr('storageLocation')} description={data && !data.default ? tr('storageHint') : undefined}>
      <div className="p-4 space-y-3">
        {data && <>
          <div className="flex items-center gap-2 text-xs text-muted-foreground">
            <HardDrive size={15} />{data.default ? tr('defaultLocation') : tr('customLocation')}
          </div>
          <p className="text-sm break-all select-text font-mono">{data.path}</p>
          <div className="pt-3 border-t border-[hsl(var(--line))] space-y-2">
            <div className="flex flex-wrap gap-2">
              <Button size="sm" onClick={() => void preview(false)} disabled={dirty || busy || selecting || !!error}>
                <FolderOpen size={14} />{tr('migrationTitle')}
              </Button>
              {!data.default && <Button size="sm" variant="ghost" onClick={() => void preview(true)} disabled={dirty || busy || selecting || !!error}>
                {tr('returnToDefault')}
              </Button>}
            </div>
            <p className="text-xs leading-relaxed text-muted-foreground">{tr('migrationDetail')}</p>
          </div>
          <div className="pt-3 border-t border-[hsl(var(--line))]">
            <SelectLibrary disabled={dirty || busy || !!error} key={attempt} onBusy={value => {
              if (value) setFailure('');
              setSelecting(value);
            }} />
          </div>
        </>}
        {dirty && <p className="text-xs">{tr('saveBeforeMigration')}</p>}
        {busy && !plan && <p role="status" className="text-xs">{tr('checkingStorage')}</p>}
        {(error || failure) && <p role="alert" className="text-xs text-destructive break-words select-text">{tr('storageCheckFailed', selectionProblem(failure || String(error)).message)}</p>}
      </div>
      <ConfirmDialog open={!!plan} title={tr('confirmMigration')} confirmLabel={tr('scheduleMigration')}
        icon={<HardDrive size={18} />} loading={busy} onConfirm={() => void confirm()} onCancel={() => setPlan(undefined)}>
        {plan && <div className="space-y-3 max-h-[50vh] overflow-y-auto">
          <dl className="text-xs space-y-1">
            {[[tr('storageFrom'), plan.source], [tr('storageTo'), plan.target],
              [tr('storageBytes'), capacity(plan.bytes)], [tr('storageAvailable'), capacity(plan.free)]].map(([label, value]) => (
              <div key={label}>
                <dt>{label}</dt>
                <dd className="text-foreground select-text break-all">{value}</dd>
              </div>
            ))}
          </dl>
          <p>{tr('migrationInstructions')}</p>
        </div>}
      </ConfirmDialog>
    </Group>
  );
}
