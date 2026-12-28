import { tr } from '@/lib/i18n';
import { useLayoutEffect, useState } from 'react';
import { FolderPlus } from 'lucide-react';
import { Sheet, SheetHeader, SheetFooter } from './ui/Sheet';
import { Button } from './ui/Button';
import { FolderContentPicker } from './FolderContentPicker';
import { CopyPath } from './ui/CopyPath';
import { DEFAULT_GLOBS } from '@/lib/folderDefaults';

interface Props {
  path: string | null;
  onConfirm: (ignoreGlobs: string[]) => void;
  onCancel: () => void;
  isLoading?: boolean;
  stopping?: boolean;
}

export function AddFolderDialog({ path, onConfirm, onCancel, isLoading, stopping }: Props) {
  const [lastPath, setLastPath] = useState(path);
  const [globs, setGlobs] = useState<string[]>(DEFAULT_GLOBS);

  useLayoutEffect(() => {
    if (path) {
      setLastPath(path);
      setGlobs(DEFAULT_GLOBS);
    }
  }, [path]);

  const shown = path ?? lastPath ?? '';
  const folderName = shown.split(/[\\/]/).filter(Boolean).pop() ?? shown;

  return (
    <Sheet open={path != null} onClose={onCancel} width={680} label={tr('watch', folderName)} dismissible={!stopping}>
      <SheetHeader
        icon={<FolderPlus size={18} />}
        title={<>{tr('watchLabel')} <span className="text-foreground">{folderName}</span></>}
        description={<CopyPath path={shown} className="text-xs" />}
        onClose={stopping ? undefined : onCancel}
      />
      <div className="px-6 pt-3 pb-1 overflow-auto">
        <p className="text-sm text-muted-foreground leading-relaxed mb-4">
          {tr('watchSelectionHint')}
        </p>
        {isLoading && <p role="status" className="text-sm py-5">{tr(stopping ? 'stoppingFolder' : 'addingFolder')}</p>}
        {path && !isLoading && <FolderContentPicker key={path} root={path} globs={globs} onChange={setGlobs} height={300} />}
      </div>
      <SheetFooter className="justify-between">
        <span className="text-xs text-faint">{tr(isLoading ? 'cancelFolderHint' : 'watchSettingsHint')}</span>
        <div className="flex gap-2">
          <Button onClick={onCancel} disabled={stopping}>{tr('cancel')}</Button>
          <Button variant="primary" loading={isLoading} onClick={() => onConfirm(globs)} data-autofocus>
            {tr('startWatching')}
          </Button>
        </div>
      </SheetFooter>
    </Sheet>
  );
}
