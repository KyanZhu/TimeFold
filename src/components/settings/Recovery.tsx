import { useState } from 'react';
import { tr, type MessageKey } from '@/lib/i18n';
import { capacity } from '@/lib/storageCapacity';
import {
  cancelRecovery, diagnoseLibrary, pickFolder, previewRecovery, recoverLibrary,
  type LibrarySelection, type RecoveryDestination, type RecoveryProject, type RecoveryReport,
} from '@/lib/tauri';
import { Button } from '@/components/ui/Button';
import { Sheet, SheetFooter, SheetHeader } from '@/components/ui/Sheet';
import { selectionProblem } from './LibraryDiagnostic';

const modes = ['recoverAll', 'recoverComplete', 'recoverManual'] as const;
type Mode = typeof modes[number];
const reasons: Record<string, MessageKey> = {
  duplicate: 'recoverDuplicate',
  extraPins: 'recoverExtraPins',
  folder: 'recoverBadFolder', file: 'recoverBadFile', manifest: 'recoverBadManifest',
  point: 'recoverBadPoint', unknownPoints: 'recoverUnknownPoints', excluded: 'recoverExcluded', current: 'recoverCurrent',
  empty: 'recoverEmpty', missing: 'recoverMissing', pins: 'recoverPins',
  damaged: 'recoverDamaged', invalidHash: 'recoverDamaged', size: 'recoverSize', version: 'recoverDamaged',
};
const available = (f: RecoveryProject) => f.points.length + f.versions.length > 0;
const describe = (e: unknown) => selectionProblem(String(e)).message;

function Details({ project: f }: { project: RecoveryProject }) {
  return <div className="space-y-1 text-xs leading-relaxed select-text break-all">
    <p className="text-muted-foreground font-mono">{f.path}</p>
    <p>{tr('recoverCounts', f.versions.length, f.points.length)} · {tr(f.scanComplete ? 'recoverScanned' : 'recoverUnknown')}</p>
    {(f.issues.length > 0 || available(f)) && <details>
      <summary className="cursor-pointer text-muted-foreground">
        {f.issues.length ? tr('recoverIssues', f.issues.length) : tr('recoverDetails')}
      </summary>
      {f.versions.length > 0 && <p>{tr('recoverVersions', f.versions.join(', '))}</p>}
      {f.points.length > 0 && <p>{tr('recoverPoints', f.points.join(', '))}</p>}
      {f.issues.map(({ kind, id, detail }, index) =>
        <p className="text-destructive" key={index}>{tr(reasons[kind] ?? 'recoverDamaged')} #{id} {detail}</p>)}
    </details>}
  </div>;
}

interface Props {
  original?: boolean;
  retry?: string;
  disabled: boolean;
  onBusy: (busy: boolean) => void;
  onSelect: (selection: LibrarySelection) => void;
  onDiagnostic: (error: string, path?: string) => void;
}

export function Recovery({ original, retry, disabled, onBusy, onSelect, onDiagnostic }: Props) {
  const [report, setReport] = useState<RecoveryReport>();
  const [mode, setMode] = useState<Mode>('recoverAll');
  const [manual, setManual] = useState<number[]>([]);
  const [plan, setPlan] = useState<RecoveryDestination>();
  const [result, setResult] = useState<LibrarySelection | null>();
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const done = result !== undefined;
  const isolation = !!report?.isolation;
  const selected = report?.folders.filter(f => available(f) &&
    (mode === 'recoverAll' || (mode === 'recoverComplete' ? f.complete : manual.includes(f.id)))) ?? [];

  async function run(action: () => Promise<void>) {
    if (busy || disabled) return;
    setBusy(true);
    onBusy(true);
    setError('');
    try {
      await action();
    } catch (e) {
      if (report) setError(describe(e));
      else onDiagnostic(String(e), retry);
    } finally {
      setBusy(false);
      onBusy(false);
    }
  }

  function diagnose(source?: string | null) {
    void run(async () => {
      const chosen = source === undefined ? await pickFolder() : source;
      if (chosen || source === null) {
        try {
          setReport(await diagnoseLibrary(chosen));
          onDiagnostic('');
        } catch (e) {
          onDiagnostic(String(e), chosen ?? undefined);
        }
      }
    });
  }

  function close() {
    if (busy) return;
    if (report && !done) void cancelRecovery(report.token).catch(() => undefined);
    setReport(undefined);
    setManual([]);
    setPlan(undefined);
    setResult(undefined);
    setMode('recoverAll');
    setError('');
  }

  function prepare() {
    void run(async () => {
      const parent = await pickFolder();
      if (parent && report) setPlan(await previewRecovery(report.token, parent, selected.map(f => f.id)));
    });
  }

  const title = done ? tr(isolation ? 'recoverIsolated' : 'recoverDone')
    : plan ? tr(isolation ? 'recoverConfirmEvidence' : 'recoverConfirm') : tr('recoverReview');
  const enough = !plan || plan.bytes + 16 * 1024 * 1024 <= plan.free;
  const problem = error && <p role="alert" className="text-xs text-destructive break-all select-text">{error}</p>;
  return <>
    <div className="flex flex-wrap gap-2">
      {original && <Button size="sm" disabled={disabled} onClick={() => diagnose(null)}>{tr('recoverOriginal')}</Button>}
      <Button size="sm" disabled={disabled} onClick={() => diagnose(retry)}>
        {tr(retry ? 'recoverRetry' : 'recoverChoose')}
      </Button>
    </div>
    {report && <Sheet open width={560} label={title} role="alertdialog" dismissible={!busy} onClose={close}>
      <SheetHeader title={title} />
      <div className="min-h-0 overflow-y-auto px-6 pb-2 space-y-3 text-sm leading-relaxed" key={done ? 2 : plan ? 1 : 0}>
        <p className="text-xs text-muted-foreground select-text break-all">{tr('storageFrom')} · {report.source}</p>
        {isolation ? <div className="p-3 bg-destructive/10 rounded-md space-y-1">
          <p className="font-medium">{tr('recoverUncertain')}</p>
          <p className="text-xs select-text">{describe(report.isolation)}</p>
          <p className="text-xs select-text font-mono break-all">{selectionProblem(report.isolation ?? '').diagnostic}</p>
          <p className="text-xs">{tr('recoverEvidenceHelp')}</p>
        </div> : <p>{tr('recoverImpact')}</p>}
        {report.issues.length > 0 && <p className="text-destructive text-xs break-all select-text">
          {tr('recoverOrphans', report.issues.join(', '))}
        </p>}
        {!plan && <fieldset className="space-y-1.5">
          {modes.map(m => <label key={m} className="flex gap-2 items-center">
            <input type="radio" name="recovery-mode" checked={mode === m} disabled={busy ||
              (m === 'recoverComplete' && !report.folders.some(f => f.complete))} onChange={() => setMode(m)} />
            {tr(m)}
          </label>)}
        </fieldset>}
        {plan && <div className="rounded-md bg-foreground/[0.05] p-3 space-y-1">
          <p className="font-medium">{tr('storageTo')}</p>
          <p className="text-xs font-mono select-text break-all">{plan.library.path}</p>
          <p className="text-xs">{tr('recoverSpace', capacity(plan.bytes), capacity(plan.free))}</p>
          {!enough && <p className="text-destructive">{tr('storageCopySpace')}</p>}
        </div>}
        <p className="font-medium">{tr(done ? 'recoverTotals' : 'recoverSelected', selected.length, report.folders.length - selected.length)}</p>
        <div className="space-y-2">
          {report.folders.map(f => {
            const included = selected.includes(f);
            return <section key={f.id} className="rounded-md border border-[hsl(var(--line))] p-3 space-y-1">
              <div className="flex flex-wrap items-center gap-2">
                <label className="min-w-0 flex gap-2 items-center font-medium break-all">
                  {mode === 'recoverManual' && !plan && <input type="checkbox" disabled={busy || !available(f)}
                    checked={included} onChange={() => setManual(included ? manual.filter(id => id !== f.id) : [...manual, f.id])} />}
                  {f.name || '#' + f.id}
                </label>
                {f.archived && <span className="text-xs">{tr('archived')}</span>}
                <span className={f.complete ? 'text-xs text-primary' : 'text-xs text-destructive'}>
                  {tr(!available(f) ? 'recoverNone' : f.complete ? 'recoverFull' : 'recoverPartial')}
                </span>
                <span className="text-xs ml-auto">{tr(included ? (done ? 'recoverSaved' : 'recoverIncluded') : 'recoverSkipped')}</span>
              </div>
              <Details project={f} />
            </section>;
          })}
        </div>
        {!report.folders.some(available) && <p role="alert">{tr('recoverEmpty')}</p>}
        <p className="text-xs text-muted-foreground">{tr(isolation ? 'recoverKeepEvidence' : 'recoverRollback')}</p>
      </div>
      {problem && <div className="px-6 pt-2 max-h-24 overflow-y-auto">{problem}</div>}
      <SheetFooter className="flex-wrap">
        <Button data-autofocus disabled={busy} onClick={close}>{tr(done ? 'close' : 'cancel')}</Button>
        {done ? result && <Button variant="primary" onClick={() => { close(); onSelect(result); }}>{tr('recoverReviewSwitch')}</Button>
          : plan ? <>
            <Button disabled={busy} onClick={() => { setPlan(undefined); setError(''); }}>{tr('back')}</Button>
            <Button variant="primary" disabled={!enough || disabled || !!error} loading={busy}
              onClick={() => void run(async () => {
                const outcome = await recoverLibrary(plan.token);
                setResult(outcome.selection);
                if (outcome.switchError) setError(describe(outcome.switchError));
              })}>
              {tr(isolation ? 'recoverWriteEvidence' : 'recoverWrite')}
            </Button>
          </> : <Button variant="primary" loading={busy} disabled={disabled || !selected.length} onClick={prepare}>
            {tr('recoverDestination')}
          </Button>}
      </SheetFooter>
    </Sheet>}
  </>;
}
