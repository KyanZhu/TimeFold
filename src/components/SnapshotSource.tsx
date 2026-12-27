import { Camera, CircleHelp, Clock, Undo2, Zap } from 'lucide-react';
import { tr } from '@/lib/i18n';

export function SnapshotSource({ source }: { source?: string | null }) {
  const [Icon, label] = source === 'manual' ? [Camera, tr('pointManual')] as const
    : source === 'pre-rewind' ? [Undo2, tr('pointProtection')] as const
    : source === 'interval' ? [Clock, tr('pointScheduled')] as const
    : source === 'change' || source === 'initial' || source === 'first-scan' ? [Zap, tr('pointAuto')] as const
    : [CircleHelp, tr('pointUnknown')] as const;
  return <span className="inline-flex items-center gap-1 text-xs font-medium">
    <Icon size={13} aria-hidden />{label}
  </span>;
}
