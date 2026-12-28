import { useFolderConfirmation } from '@/hooks/useFolderConfirmation';
import { tr } from '@/lib/i18n';
import { useLayoutEffect, useRef, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { FolderPlus, Eye, History, RotateCcw, Check, X, ArrowRight, FolderCheck } from 'lucide-react';
import logoUrl from '../assets/logo.png';
import { useFolders } from '@/hooks/useFolders';
import { ScanProgress } from './ScanProgress';
import { DEFAULT_GLOBS } from '@/lib/folderDefaults';
import { FolderContentPicker } from './FolderContentPicker';
import { formatPath } from '@/lib/tauri';
import { Sheet } from './ui/Sheet';
import { Button } from './ui/Button';
import SplitText from './reactbits/SplitText';
import { gsap, dur } from '@/lib/motion';
import type { Folder } from '@/lib/types';

interface Props {
  open: boolean;
  onComplete: () => void;
}

type Step = 'welcome' | 'intro' | 'add-folder' | 'ignore' | 'done';
const STEPS: Step[] = ['welcome', 'intro', 'add-folder', 'ignore', 'done'];


function Progress({ step }: { step: Step }) {
  const idx = STEPS.indexOf(step);
  return (
    <div className="flex items-center gap-1.5" aria-label={tr('stepOf', idx + 1, STEPS.length)}>
      {STEPS.map((s, i) => (
        <span
          key={s}
          className={`h-1.5 rounded-full transition-[width,background-color] duration-500 ease-zftm
                      ${i === idx ? 'w-6 bg-primary' : i < idx ? 'w-1.5 bg-primary/45' : 'w-1.5 bg-foreground/15'}`}
        />
      ))}
    </div>
  );
}

export function OnboardingModal({ open, onComplete }: Props) {
  const navigate = useNavigate();
  const [step, setStep] = useState<Step>('welcome');
  const [addedFolder, setAddedFolder] = useState<Folder | null>(null);
  const [pickedPath, setPickedPath] = useState<string | null>(null);
  const [globs, setGlobs] = useState<string[]>(DEFAULT_GLOBS);
  function reset() {
    setPickedPath(null);
    setAddedFolder(null);
    setStep('welcome');
  }
  const flow = useFolderConfirmation(() => { if (!addedFolder) reset(); });
  const { data: folders } = useFolders();
  const paused = folders?.find(f => f.id === addedFolder?.id)?.paused ?? false;
  function dismiss() {
    void flow.cancel(() => { onComplete(); reset(); });
  }
  const frameRef = useRef<HTMLDivElement>(null);
  const innerRef = useRef<HTMLDivElement>(null);
  const lastHeight = useRef<number | null>(null);
  const lastIndex = useRef(0);

  useLayoutEffect(() => {
    const frame = frameRef.current;
    const inner = innerRef.current;
    if (!frame || !inner) return;
    const h = inner.offsetHeight;
    const idx = STEPS.indexOf(step);
    const forward = idx >= lastIndex.current;
    if (lastHeight.current != null && lastHeight.current !== h) {
      gsap.fromTo(frame, { height: lastHeight.current }, { height: h, duration: dur(0.55), ease: 'zftm', clearProps: 'height' });
    }
    if (lastHeight.current != null) {
      gsap.fromTo(inner.children, { autoAlpha: 0, x: forward ? 18 : -18 }, { autoAlpha: 1, x: 0, duration: dur(0.5), stagger: 0.04, ease: 'zftm', clearProps: 'transform' });
    }
    lastHeight.current = h;
    lastIndex.current = idx;
  }, [step]);

  function handlePickFolder() {
    void flow.pick(path => { setPickedPath(path); setGlobs(DEFAULT_GLOBS); });
  }

  function startWatching() {
    if (!pickedPath) return;
    void flow.confirm(pickedPath, globs, folder => { setAddedFolder(folder); setStep('done'); });
  }

  function finish() {
    dismiss();
    if (addedFolder) navigate(`/folder/${addedFolder.id}`);
  }

  const busy = flow.phase !== 'idle';
  const stopping = flow.phase === 'stopping';

  return (
    <Sheet open={open} onClose={dismiss} width={620} label={tr('welcomeToTimeFold')} dismissible={!stopping && flow.phase !== 'picking'}>
      <div ref={frameRef} className="min-h-0 overflow-y-auto overflow-x-hidden">
        <div ref={innerRef} className="px-8 pt-7 pb-7">
          {step !== 'welcome' && (
            <div className="flex items-center justify-between mb-6">
              <Progress step={step} />
              <button onClick={dismiss} aria-label={tr('skipTheGuide')} data-tip={tr('skipTheGuide')}
                className="press w-7 h-7 -mr-2 rounded-full grid place-items-center text-faint hover:text-foreground hover:bg-foreground/[0.07]">
                <X size={14} />
              </button>
            </div>
          )}

          {step === 'welcome' && (
            <div className="text-center">
              <div className="relative w-20 h-20 mx-auto mb-7">
                <div className="absolute inset-0 rounded-[calc(24px*var(--rs))] bg-primary/25 blur-2xl" aria-hidden />
                <img src={logoUrl} alt="" draggable={false} className="relative w-20 h-20 drop-shadow-[0_10px_18px_hsl(var(--shadow)/0.45)]" />
              </div>
              <SplitText
                text={tr('welcomeToTimeFold')}
                tag="h1"
                className="text-2xl font-semibold tracking-tight"
                splitType="words"
                effect="blur"
                trigger="load"
                delay={60}
                duration={0.8}
              />
              <p className="text-base text-muted-foreground mt-3 leading-relaxed max-w-[380px] mx-auto [text-wrap:balance]">
                {tr('everyTimeAFileInA')}
              </p>
              <div className="mt-8 flex flex-col gap-2">
                <Button variant="primary" size="lg" onClick={() => setStep('intro')} trailing={<ArrowRight size={15} />} data-autofocus>
                  {tr('showMeHowItWorks')}
                </Button>
                <Button variant="ghost" size="lg" onClick={dismiss}>
                  {tr('skipILlFindMyWay')}
                </Button>
              </div>
              <p className="text-xs text-faint mt-4">{tr('replayHint')}</p>
            </div>
          )}

          {step === 'intro' && (
            <div>
              <h2 className="text-xl font-semibold">{tr('threeThingsToKnow')}</h2>
              <div className="mt-5 space-y-1">
                {[
                  { Icon: Eye, title: tr('itWatchesFoldersYouPick'), desc: tr('backgroundHint') },
                  { Icon: History, title: tr('everySaveBecomesAVersion'), desc: tr('localOnlyHint') },
                  { Icon: RotateCcw, title: tr('oneClickRestore'), desc: tr('restoreGuide') },
                ].map(({ Icon, title, desc }) => (
                  <div key={title} className="flex gap-4 py-3">
                    <div className="w-10 h-10 rounded-[calc(11px*var(--rs))] bg-foreground/[0.055] shadow-[inset_0_0_0_1px_hsl(var(--line))] grid place-items-center shrink-0 text-foreground/80">
                      <Icon size={18} />
                    </div>
                    <div className="pt-0.5">
                      <p className="text-md font-medium">{title}</p>
                      <p className="text-sm text-muted-foreground mt-0.5 leading-relaxed">{desc}</p>
                    </div>
                  </div>
                ))}
              </div>
              <div className="mt-6 flex justify-between">
                <Button variant="ghost" onClick={() => setStep('welcome')}>{tr('back')}</Button>
                <Button variant="primary" onClick={() => setStep('add-folder')} trailing={<ArrowRight size={14} />} data-autofocus>{tr('setItUp')}</Button>
              </div>
            </div>
          )}

          {step === 'add-folder' && (
            <div>
              <h2 className="text-xl font-semibold">{tr('pickYourFirstFolder')}</h2>
              <p className="text-sm text-muted-foreground mt-1.5 leading-relaxed">
                {tr('chooseFolderHint')}
              </p>
              {!pickedPath ? (
                <button
                  onClick={handlePickFolder}
                  disabled={busy}
                  className="press group mt-5 w-full flex flex-col items-center justify-center gap-3 py-10 rounded-xl
                             bg-foreground/[0.03] shadow-[inset_0_0_0_1.5px_hsl(var(--line-strong))]
                             hover:bg-primary/[0.06] hover:shadow-[inset_0_0_0_1.5px_hsl(var(--primary)/0.45)] disabled:opacity-60"
                >
                  <span className="w-12 h-12 rounded-[calc(14px*var(--rs))] bg-surface-raised shadow-card grid place-items-center text-muted-foreground group-hover:text-primary transition-colors">
                    <FolderPlus size={22} />
                  </span>
                  <span className="text-sm font-medium">{tr('chooseAFolder')}</span>
                </button>
              ) : (
                <div className="mt-5 flex items-center gap-3 p-3.5 rounded-xl bg-primary/[0.07] shadow-[inset_0_0_0_1px_hsl(var(--primary)/0.25)]">
                  <div className="w-10 h-10 rounded-[calc(11px*var(--rs))] bg-primary/15 text-primary grid place-items-center shrink-0">
                    <FolderCheck size={19} />
                  </div>
                  <div className="flex-1 min-w-0">
                    <p className="text-sm font-semibold truncate">{pickedPath.split(/[\\/]/).filter(Boolean).pop()}</p>
                    <p className="text-xs text-faint font-mono truncate">{formatPath(pickedPath)}</p>
                  </div>
                  <button
                    disabled={busy}
                    onClick={handlePickFolder}
                    className="press text-xs text-muted-foreground hover:text-foreground px-2 h-7 rounded-md hover:bg-foreground/[0.06]"
                  >
                    {tr('change')}
                  </button>
                </div>
              )}
              <div className="mt-6 flex justify-between">
                <Button variant="ghost" onClick={() => (pickedPath ? setStep('intro') : setStep('done'))}>{pickedPath ? tr('back') : tr('iLlAddOneLater')}</Button>
                <Button variant="primary" onClick={() => setStep('ignore')} disabled={!pickedPath || busy} trailing={<ArrowRight size={14} />}>{tr('next')}</Button>
              </div>
            </div>
          )}

          {step === 'ignore' && pickedPath && (
            <div>
              <h2 className="text-xl font-semibold">{tr('chooseWhatToWatch')}</h2>
              <p className="text-sm text-muted-foreground mt-1.5 leading-relaxed">
                {tr('skipBuildFoldersHint')}
              </p>
              <div className="mt-5">
                {flow.busy ? <div role="status" className="py-5 text-sm">
                  <p>{tr(stopping ? 'stoppingFolder' : 'addingFolder')}</p>
                  <p className="mt-2 text-muted-foreground">{tr('cancelFolderHint')}</p>
                </div> : <FolderContentPicker key={pickedPath} root={pickedPath} globs={globs} onChange={setGlobs} height={250} />}
              </div>
              <div className="sticky bottom-0 mt-6 flex justify-between bg-surface-raised py-2">
                <div className="flex gap-2">
                  {!flow.busy && <Button variant="ghost" onClick={() => setStep('add-folder')}>{tr('back')}</Button>}
                  <Button onClick={dismiss} disabled={stopping}>{tr('cancel')}</Button>
                </div>
                <Button variant="primary" onClick={startWatching} loading={flow.busy} icon={<Check size={14} />}>
                  {tr('startWatching')}
                </Button>
              </div>
            </div>
          )}

          {step === 'done' && (
            <div className="text-center">
              <div className="w-16 h-16 mx-auto rounded-[calc(18px*var(--rs))] bg-positive/12 text-positive grid place-items-center mb-5 shadow-[inset_0_0_0_1px_hsl(var(--positive)/0.25)]">
                <Check size={30} strokeWidth={2.2} />
              </div>
              <h2 className="text-xl font-semibold">{tr('youReSet')}</h2>
              <p className="text-sm text-muted-foreground mt-2 leading-relaxed max-w-[360px] mx-auto">
                {addedFolder
                  ? paused ? tr('pausedNotice', addedFolder.displayName) : tr('watchingStarted', addedFolder.displayName)
                  : tr('addAFolderFromTheSidebar')}
              </p>
              {addedFolder && <div className="mt-4"><ScanProgress key={addedFolder.id} folderId={addedFolder.id} paused={paused} /></div>}
              <Button variant="primary" size="lg" className="mt-7 w-full" onClick={finish} trailing={<ArrowRight size={15} />} data-autofocus>
                {addedFolder ? tr('open', addedFolder.displayName) : tr('startUsingTimeFold')}
              </Button>
            </div>
          )}
        </div>
      </div>
    </Sheet>
  );
}
