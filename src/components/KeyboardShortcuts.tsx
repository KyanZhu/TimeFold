import { tr } from '@/lib/i18n';
import { Keyboard } from 'lucide-react';
import { Sheet, SheetHeader } from './ui/Sheet';
import { IS_MAC } from '@/lib/platform';

const MOD = IS_MAC ? '⌘' : 'Ctrl';

const SHORTCUTS: { keys: string[]; desc: string }[] = [
  { keys: [MOD, 'K'], get desc() { return tr('searchFilesFoldersAndActions'); } },
  { keys: [MOD, 'B'], get desc() { return tr('showOrHideTheSidebar'); } },
  { keys: ['↑', '↓'], get desc() { return tr('moveThroughFilesAndVersions'); } },
  { keys: ['↵'], get desc() { return tr('restoreTheSelectedVersion'); } },
  { keys: [MOD, 'F'], get desc() { return tr('findInAComparison'); } },
  { keys: [MOD, '↵'], get desc() { return tr('saveANote'); } },
  { keys: [MOD, 'S'], get desc() { return tr('saveChangedSettings'); } },
  { keys: [MOD, 'A'], get desc() { return tr('selectEveryFileWhenRecovering'); } },
  { keys: ['Esc'], get desc() { return tr('closeADialogOrMenu'); } },
  { get keys() { return [tr('rightClick')]; }, get desc() { return tr('contextMenuShortcut'); } },
  { keys: ['?'], get desc() { return tr('showThisList'); } },
];

export function KeyboardShortcuts({ open, onClose }: { open: boolean; onClose: () => void }) {
  return (
    <Sheet open={open} onClose={onClose} width={420} label={tr('keyboardShortcuts')}>
      <SheetHeader icon={<Keyboard size={18} />} title={tr('keyboardShortcuts')} onClose={onClose} />
      <div className="px-6 pt-2 pb-6">
        {SHORTCUTS.map(({ keys, desc }) => (
          <div key={desc} className="flex items-center justify-between gap-4 py-2 border-b border-[hsl(var(--line))] last:border-0">
            <span className="text-sm text-muted-foreground">{desc}</span>
            <span className="flex gap-1 shrink-0">
              {keys.map((k) => (
                <kbd key={k} className="min-w-[24px] h-6 px-1.5 grid place-items-center rounded-[calc(6px*var(--rs))] text-xs font-sans text-foreground/85
                                        bg-foreground/[0.06] shadow-[inset_0_-1px_0_hsl(var(--line-strong)),inset_0_0_0_1px_hsl(var(--line))]">
                  {k}
                </kbd>
              ))}
            </span>
          </div>
        ))}
      </div>
    </Sheet>
  );
}
