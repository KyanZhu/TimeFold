import { useState, useRef } from 'react';
import { tr } from '@/lib/i18n';
import { Button } from '@/components/ui/Button';

const problems = [
  'storageRecordsMissing', 'storageLocationLost', 'storageChooseRoot', 'storageEvidenceOnly', 'storageForeignControl',
  'storageRecordsInvalid', 'storageMarkerMissing', 'storageOperationPending', 'storageOriginalPresent', 'storageOverlap',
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
  const cleanup = error === 'storageScratchCleanup' || error.startsWith('storageScratchCleanup|');
  const cause = cleanup ? error.slice('storageScratchCleanup|'.length) : error;
  const [code, detail, ...extra] = cause.split('|');
  const key = problems.find(value => value === code);
  const counters = key?.startsWith('storageWal') && !extra.length && detail
    ? /^TFW1 w=\d+ s=-?\d+ p=\d+ i=-?\d+ f=(-?\d+) c=(-?\d+) b=(-?\d+)$/.exec(detail) : null;
  const diagnostic = counters ? key + ' ' + detail : '';
  const inspection = counters && key?.startsWith('storageWalIndex') && Number(counters[1]) > 0
    && counters[1] === counters[2] && counters[3] === '0' ? tr('walIndexInspection', counters[1]) : '';
  const message = key ? tr(key) : !cause ? '' : conflict ? tr('storageVerificationFailed') : cause;
  return {
    message: cleanup ? [message, tr('storageScratchCleanup')].filter(Boolean).join(' ') : message,
    diagnostic,
    inspection,
  };
}

export function Diagnostic({ error, conflict }: { error: string; conflict?: boolean }) {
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

  return <div className="space-y-1">
    <p role="alert" className="text-xs text-destructive break-words select-text">{tr('selectionError', message)}</p>
    {diagnostic && <>
      {inspection && <p className="text-xs text-muted-foreground select-text">{inspection}</p>}
      <input ref={diagnosticText} readOnly value={diagnostic} aria-label={tr('walDiagnostic')}
        className="w-full font-mono text-xs bg-transparent select-text" onFocus={e => e.currentTarget.select()} />
      <Button size="sm" onClick={() => void copyDiagnostic()}>
        {tr(copied ? 'walDiagnosticCopied' : 'walDiagnostic')}
      </Button>
    </>}
  </div>;
}
