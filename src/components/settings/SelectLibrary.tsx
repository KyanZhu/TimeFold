import { useEffect, useRef, useState } from 'react';
import { Database } from 'lucide-react';
import { locale, tr } from '@/lib/i18n';
import { pickFolder, previewLibrary, selectLibrary, type LibrarySelection } from '@/lib/tauri';
import { Button } from '@/components/ui/Button';
import { Sheet } from '@/components/ui/Sheet';
import { Diagnostic } from './LibraryDiagnostic';
import { Recovery } from './Recovery';

interface Props {
  disabled?: boolean;
  recovery?: boolean;
  conflict?: boolean;
  legacy?: string;
  initialError?: string;
  onBusy?: (value: boolean) => void;
}

export function SelectLibrary({ disabled, recovery, conflict, legacy, initialError, onBusy }: Props) {
  const [busy, setBusy] = useState(false);
  const [plan, setPlan] = useState<LibrarySelection>();
  const [error, setError] = useState('');
  const [first, setFirst] = useState(initialError);
  const lastFolder = useRef<string>();
  const cancel = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!plan) return;
    // In reduced motion the shared sheet can still be hidden on its first frame.
    let frame = requestAnimationFrame(function focusCancel() {
      const button = cancel.current;
      if (!button || button.disabled) return;
      if (getComputedStyle(button).visibility === 'hidden') {
        frame = requestAnimationFrame(focusCancel);
      } else if (document.activeElement === document.body) {
        button.focus({ preventScroll: true });
      }
    });
    return () => cancelAnimationFrame(frame);
  }, [plan]);

  function working(value: boolean) {
    setBusy(value);
    onBusy?.(value);
  }
  async function preview(retry?: string) {
    working(true);
    setError('');
    lastFolder.current = undefined;
    try {
      const path = retry ?? await pickFolder();
      if (path) {
        lastFolder.current = path;
        setPlan(await previewLibrary(path));
      }
    } catch (e) {
      setFirst(old => old || String(e));
      setError(String(e));
    } finally {
      working(false);
    }
  }
  async function confirm() {
    if (!plan || busy || disabled) return;
    working(true);
    try {
      await selectLibrary(plan);
    } catch (e) {
      setError(String(e));
      setPlan(undefined);
      working(false);
    }
  }

  return (
    <div className="space-y-2">
      {first && <Diagnostic key={first} error={first} conflict={conflict} />}
      <div className="flex flex-wrap gap-2">
        <Button size="sm" onClick={() => void preview()} disabled={disabled || busy}>
          <Database size={14} />{tr('selectLibrary')}
        </Button>
        {legacy && <Button size="sm" onClick={() => void preview(legacy)} disabled={disabled || busy}>
          {tr('previewLegacy')}
        </Button>}
      </div>
      {legacy && <p className="text-xs text-muted-foreground select-text break-all font-mono">{legacy}</p>}
      {!conflict && <p className="text-xs leading-relaxed text-muted-foreground">{tr(recovery ? 'selectionRecovery' : 'selectionDetail')}</p>}
      {busy && !plan && <p role="status" className="text-xs">{tr('selectionChecking')}</p>}
      {error && error !== first && <Diagnostic key={error} error={error} conflict={conflict} />}
      <Recovery original={recovery && !conflict} retry={error ? lastFolder.current : undefined}
        disabled={disabled || busy} onBusy={working} onSelect={setPlan} />
      {error && lastFolder.current && <Button size="sm" disabled={disabled || busy} onClick={() => void preview(lastFolder.current)}>
        {tr('selectionRetryPreview')}
      </Button>}
      {plan && <Sheet open label={tr(plan.wal ? 'walCopyConfirm' : 'selectionConfirm')} role="alertdialog" dismissible={!busy} onClose={() => setPlan(undefined)}>
        <h2 className="px-5 pt-5 pb-3 shrink-0 text-md font-semibold">{tr(plan.wal ? 'walCopyConfirm' : 'selectionConfirm')}</h2>
        <div className="min-h-0 overflow-y-auto px-5 space-y-3 text-sm leading-relaxed">
          <dl className="text-xs space-y-2">
            {[
              ...(plan.conflict ? [] : [[tr(plan.recovery ? 'selectionOffline' : 'storageFrom'), plan.source.path]]),
              [tr(plan.wal ? 'walOriginal' : 'storageTo'), plan.target.path],
              ...(plan.wal ? [[tr('storageTo'), plan.wal.copy.path]] : []),
            ].map(([label, path]) => (
                <div key={label}>
                  <dt className="text-muted-foreground">{label}</dt>
                  <dd className="select-text break-all font-mono">{path}</dd>
                </div>
              ))}
          </dl>
          <div className="rounded-md bg-foreground/[0.05] p-3 space-y-1">
            <p>{tr('selectionHistory', plan.versions, plan.points, plan.notes)}</p>
            {plan.latest !== null && <p className="text-xs text-muted-foreground">
              {tr('selectionLatest', new Date(plan.latest).toLocaleString(locale))}
            </p>}
            <p className="text-xs">{tr('selectionWatches', plan.folders, plan.watching)}</p>
          </div>
          <p>{plan.wal ? tr('walCopyImpact', Math.ceil(plan.wal.bytes / 1e6).toLocaleString(locale))
            : tr(plan.conflict ? 'storageConflictImpact' : 'selectionImpact')}</p>
          <p className="text-xs text-muted-foreground">{tr(plan.conflict ? 'storageConflictSafety' : 'selectionSafety')}</p>
        </div>
        <div className="flex flex-wrap justify-end gap-2 p-5 shrink-0">
          <Button ref={cancel} data-autofocus disabled={busy} onClick={() => setPlan(undefined)}>{tr('cancel')}</Button>
          <Button variant="primary" loading={busy} disabled={disabled} onClick={() => void confirm()}>
            {tr(plan.wal ? 'walCopyRestart' : 'selectionRestart')}
          </Button>
        </div>
      </Sheet>}
    </div>
  );
}
