import { useEffect, useRef, useState } from 'react';
import { Database } from 'lucide-react';
import { locale, tr } from '@/lib/i18n';
import { pickFolder, previewLibrary, selectLibrary, type LibrarySelection } from '@/lib/tauri';
import { Button } from '@/components/ui/Button';
import { Sheet } from '@/components/ui/Sheet';

interface Props {
  disabled?: boolean;
  recovery?: boolean;
  conflict?: boolean;
  legacy?: string;
  initialError?: string;
  onBusy?: (value: boolean) => void;
}

const problems = [
  'storageRecordsInvalid', 'storageMarkerMissing', 'storageOperationPending', 'storageOverlap',
  'storageLocked', 'storageIncompatible', 'storageRootMissing', 'storageSelectionChanged',
  'storageAccessDenied', 'storageCopySpace', 'storageWalUnverified', 'storageRollbackJournal',
  'storageWalMissing', 'storageDatabaseInvalid',
  'storageWalIndexSize', 'storageWalIndexHeader', 'storageWalIndexCommit',
  'storageWalIndexAbsent', 'storageWalIndexBlank',
  'storageWalIndexSplit', 'storageWalIndexResidual', 'storageWalIndexEndian',
  'storageWalIndexVersion', 'storageWalIndexUninitialized', 'storageWalIndexRebuild', 'storageWalIndexMap',
  'storageWalCheckpoint', 'storageWalFrameSize', 'storageWalNoCommit',
  'storageWalCurrentTail', 'storageWalTailUnproven',
  'storageVerificationFailed',
] as const;

export function selectionProblem(error: string, conflict = false) {
  const [code, detail, ...extra] = error.split('|');
  const key = problems.find(value => value === code);
  const counters = key?.startsWith('storageWal') && !extra.length && detail
    ? /^TFW1 w=\d+ s=-?\d+ p=\d+ i=-?\d+ f=(-?\d+) c=(-?\d+) b=(-?\d+)$/.exec(detail) : null;
  const diagnostic = counters ? key + ' ' + detail : '';
  const inspection = counters && key?.startsWith('storageWalIndex') && Number(counters[1]) > 0
    && counters[1] === counters[2] && counters[3] === '0' ? tr('walIndexInspection', counters[1]) : '';
  return {
    message: key ? tr(key) : conflict ? tr('storageVerificationFailed') : error,
    diagnostic,
    inspection,
  };
}

export function SelectLibrary({ disabled, recovery, conflict, legacy, initialError, onBusy }: Props) {
  const [busy, setBusy] = useState(false);
  const [plan, setPlan] = useState<LibrarySelection>();
  const [error, setError] = useState(initialError ?? '');
  const lastFolder = useRef<string>();
  const { message, diagnostic, inspection } = selectionProblem(error, conflict);
  const [copied, setCopied] = useState(false);
  const diagnosticText = useRef<HTMLInputElement>(null);

  async function copyDiagnostic() {
    try {
      await navigator.clipboard.writeText(diagnostic);
      setCopied(true);
    } catch {
      diagnosticText.current?.select();
    }
  }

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
    setCopied(false);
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
      {error && <p role="alert" className="text-xs text-destructive break-all select-text">{tr('selectionError', message)}</p>}
      {diagnostic && <div className="space-y-1">
        {inspection && <p className="text-xs text-muted-foreground select-text">{inspection}</p>}
        <input ref={diagnosticText} readOnly value={diagnostic} aria-label={tr('walDiagnostic')}
          className="w-full font-mono text-xs bg-transparent select-text" onFocus={e => e.currentTarget.select()} />
        <Button size="sm" onClick={() => void copyDiagnostic()}>
          {tr(copied ? 'walDiagnosticCopied' : 'walDiagnostic')}
        </Button>
      </div>}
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
