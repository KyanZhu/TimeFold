import { useLayoutEffect, useMemo, useRef, useState } from 'react';
import { CalendarDays, Folders } from 'lucide-react';
import type { HistoryNode, RailModel } from '@/lib/historyNodes';
import { tr } from '@/lib/i18n';
import { format } from '@/lib/time';
import './HistoryTrack.css';

type Mark = RailModel['marks'][number];
type Group = { y: number; items: Mark[] };

function label({ node, date }: Mark) {
  if (date) return `${tr('historyDateMark')} · ${node.day}`;
  const name = node.batch ? tr('historyInitial')
    : node.scope === 'folder' && (node.record.excluded || node.record.oversized) ? tr('pointScoped') : tr('pointWhole');
  const source = node.record.source === 'manual' ? tr('pointManual')
    : node.record.source === 'interval' ? tr('pointScheduled')
    : node.batch || node.record.source === 'change' || node.record.source === 'initial' ? tr('pointAuto') : tr('pointUnknown');
  return `${name} · ${source} #${node.record.id}\n${format(new Date(node.record.createdAt), 'yyyy-MM-dd HH:mm:ss.SSS')}`;
}

function clusters({ marks, visible, days }: RailModel, height: number) {
  const lanes: Group[][] = [[], []];
  const dayIndex = new Map([...days.keys()].map((day, i) => [day, i]));
  for (const mark of marks) {
    const lane = lanes[Number(mark.date)];
    const fraction = visible.length > 1 ? mark.offset / (visible.length - 1)
      : visible.length === 1 ? mark.offset + 0.5
      : dayIndex.get(mark.node.day)! / Math.max(1, days.size - 1);
    const y = 12 + Math.max(0, Math.min(1, fraction)) * Math.max(0, height - 24);
    const last = lane[lane.length - 1];
    if (last && y - last.y < 24) last.items.push(mark);
    else lane.push({ y, items: [mark] });
  }
  return lanes.flat();
}

interface Props {
  model: RailModel;
  index: number;
  disabled: boolean;
  jump: (node: HistoryNode) => void;
}

export function HistoryTrack({ model, index, disabled, jump }: Props) {
  const track = useRef<HTMLDivElement>(null);
  const [height, setHeight] = useState(0);
  const [open, setOpen] = useState<string>();
  const [hover, setHover] = useState<string>();
  const { visible } = model;
  const selected = visible[index];
  useLayoutEffect(() => {
    const observer = new ResizeObserver(([entry]) => setHeight(entry.contentRect.height));
    observer.observe(track.current!);
    return () => observer.disconnect();
  }, []);
  const groups = useMemo(() => clusters(model, height), [model, height]);
  return <div ref={track} className="history-track relative shrink-0" onMouseLeave={() => setHover(undefined)}>
    <input type="range" min={0} max={Math.max(0, visible.length - 1)} step={1} value={Math.max(index, 0)}
      aria-orientation="vertical" aria-label={tr('folderTimeline')}
      aria-valuetext={selected ? format(new Date(selected.record.createdAt), 'yyyy-MM-dd HH:mm:ss.SSS') : tr('historyCollapsed')}
      disabled={disabled || visible.length < 2}
      onChange={e => jump(visible[e.target.valueAsNumber])} />
    {groups.map(({ y, items }) => {
      const first = items[0];
      const id = (first.date ? 'day-' : 'point-') + first.node.key;
      const many = items.length > 1;
      const text = many ? tr('historyMarkGroup', label(first), items.length) : label(first);
      const expanded = open === id && many;
      const hint = hover === id && !open;
      return <div key={id} onBlur={e => {
        if (!e.currentTarget.contains(e.relatedTarget)) { setOpen(undefined); setHover(undefined); }
      }} onKeyDown={e => {
        if (e.key === 'Escape') {
          e.currentTarget.querySelector('button')?.focus();
          setOpen(undefined);
          setHover(undefined);
        }
      }}>
        <button data-mark={id} aria-label={text} aria-expanded={many ? expanded : undefined}
          disabled={disabled} style={{ top: y }}
          className={first.date ? 'history-date' : 'history-point'}
          onMouseEnter={() => setHover(id)} onMouseLeave={() => setHover(undefined)}
          onFocus={() => setHover(id)}
          onClick={() => {
            setHover(undefined);
            if (many) setOpen(expanded ? undefined : id);
            else jump(first.node);
          }}>
          <span>{many && (items.length > 99 ? '99+' : items.length)}</span>
        </button>
        {(expanded || hint) && <div data-mark-options style={{ top: Math.max(0, Math.min(height - (expanded ? 210 : 80), y - 16)),
          maxHeight: Math.min(210, height) }}
          className={`absolute right-full z-10 rounded-lg shadow-lg bg-card border border-[hsl(var(--line))] text-xs w-52 whitespace-pre-line overflow-y-auto ${hint ? 'pointer-events-none p-2' : 'p-1'}`}>
          {hint ? text : items.map(item => {
            const Icon = item.date ? CalendarDays : Folders;
            return <button key={item.node.key} disabled={disabled} className="flex items-start gap-2 w-full text-left p-2 rounded-md hover:bg-primary/10 focus-visible:bg-primary/10"
              onClick={() => { setOpen(undefined); setHover(undefined); jump(item.node); }}>
              <Icon size={15} className={item.date ? 'text-caution shrink-0' : 'text-primary shrink-0'} />
              {label(item)}
            </button>;
          })}
        </div>}
      </div>;
    })}
  </div>;
}
