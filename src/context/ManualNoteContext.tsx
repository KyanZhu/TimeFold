import { createContext, useContext, useRef, useState, type ReactNode } from 'react';
import { tr } from '@/lib/i18n';
import { Button } from '@/components/ui/Button';
import { Sheet } from '@/components/ui/Sheet';

interface Request {
  scope: 'file' | 'folder';
  path: string;
  submit: (note: string | null) => void;
}

const ManualNoteContext = createContext<((request: Request) => void) | null>(null);

export function useManualNote() {
  const request = useContext(ManualNoteContext);
  if (!request) throw new Error('Missing ManualNoteProvider');
  return request;
}

export function ManualNoteProvider({ children }: { children: ReactNode }) {
  const active = useRef<Request | null>(null);
  const [request, setRequest] = useState<Request | null>(null);
  const [note, setNote] = useState('');

  function show(next: Request) {
    if (active.current) return;
    active.current = next;
    setNote('');
    setRequest(next);
  }
  function finish(save: boolean) {
    const current = active.current;
    active.current = null;
    setRequest(null);
    if (save) current?.submit(note.trim() || null);
  }

  return <ManualNoteContext.Provider value={show}>
    {children}
    <Sheet open={!!request} label={tr('manualNoteTitle')} onClose={() => finish(false)}>
      {request && <form className="flex flex-col gap-3 p-5" onSubmit={e => { e.preventDefault(); finish(true); }}>
        <h2 className="font-semibold">{tr('manualNoteTitle')}</h2>
        <p className="text-xs text-muted-foreground break-all">
          {tr(request.scope === 'file' ? 'singleFileScope' : 'folderSave')} · {request.path}
        </p>
        <label className="text-sm">{tr('manualNoteHint')}
          <textarea data-autofocus rows={4} value={note} onChange={e => setNote(e.target.value)}
            placeholder={tr('whyThisVersionMatters')} className="field mt-2 py-2 !h-auto resize-none"
            onKeyDown={e => {
              if (e.key === 'Enter' && (e.metaKey || e.ctrlKey) && !e.nativeEvent.isComposing) {
                e.preventDefault();
                finish(true);
              }
            }} />
        </label>
        <div className="flex justify-end gap-2">
          <Button type="button" onClick={() => finish(false)}>{tr('cancel')}</Button>
          <Button type="submit" variant="primary">{tr('createManualPoint')}</Button>
        </div>
      </form>}
    </Sheet>
  </ManualNoteContext.Provider>;
}
