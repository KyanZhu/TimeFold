import { useLayoutEffect, useMemo, useRef, useState } from 'react';
import { CalendarDays, Folders } from 'lucide-react';
import type { HistoryNode, RailModel } from '@/lib/historyNodes';
import { tr } from '@/lib/i18n';
import { format } from '@/lib/time';
import './HistoryTrack.css';

type Mark = RailModel['marks'][number];
type Group = { y: number; items: Mark[]; day?: string };

function markText({ node, date }: Mark) {
  if (date) return node.day;
  return node.scope === 'folder' ? node.record.note?.trim() : tr('historyInitial');
}

function label({ node, date }: Mark) {
  if (date) return `${tr('historyDateMark')} · ${node.day}`;
  const name = node.batch ? tr('historyInitial')
    : node.scope === 'folder' && (node.record.excluded || node.record.oversized) ? tr('pointScoped') : tr('pointWhole');
  const source = node.record.source === 'manual' ? tr('pointManual')
    : node.record.source === 'interval' ? tr('pointScheduled')
    : node.batch || node.record.source === 'change' || node.record.source === 'initial' ? tr('pointAuto') : tr('pointUnknown');
  const note = node.scope === 'folder' ? node.record.note?.trim() : tr('historyNoRestore');
  return [note, `${name} · ${source} #${node.record.id}`, format(new Date(node.record.createdAt), 'yyyy-MM-dd HH:mm:ss.SSS')].filter(Boolean).join('\n');
}

function clusters({ marks, visible, days }: RailModel, height: number) {
  // Reserve two adjacent lines per stop so coincident dates and snapshots
  // remain independently clickable, including at the ends of the slider.
  const line = Math.min(20, height / 2);
  const stops: Group[] = [];
  const dayIndex = new Map([...days.keys()].map((day, i) => [day, i]));
  for (const mark of marks) {
    const fraction = visible.length > 1 ? mark.offset / (visible.length - 1)
      : visible.length === 1 ? mark.offset + 0.5
      : dayIndex.get(mark.node.day)! / Math.max(1, days.size - 1);
    const y = Math.max(line, Math.min(height - line, 12 + fraction * (height - 24)));
    const last = stops[stops.length - 1];
    if (last && y - last.y < line * 2) last.items.push(mark);
    else stops.push({ y, items: [mark] });
  }
  return stops.flatMap(({ y, items }, i) => {
    if (i === stops.length - 1 && visible.length > 1 && items[items.length - 1].offset >= visible.length - 1) {
      y = height - line;
    }
    const dates = items.filter(m => m.date);
    const points = items.filter(m => !m.date);
    if (!dates.length || !points.length) return [{ y, items }];
    return [{ y: y - line / 2, items: dates },
      { y: y + line / 2, items: points, day: dates[dates.length - 1].node.day }];
  });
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
  const groups = useMemo(() => height ? clusters(model, height) : [], [model, height]);
  return <div ref={track} className="history-track relative shrink-0" onMouseLeave={() => setHover(undefined)}>
    <input type="range" min={0} max={Math.max(0, visible.length - 1)} step={1} value={Math.max(index, 0)}
      aria-orientation="vertical" aria-label={tr('folderTimeline')}
      aria-valuetext={selected ? format(new Date(selected.record.createdAt), 'yyyy-MM-dd HH:mm:ss.SSS') : tr('historyCollapsed')}
      disabled={disabled || visible.length < 2}
      onChange={e => jump(visible[e.target.valueAsNumber])} />
    {groups.map(({ y, items, day }) => {
      const first = items[0];
      const id = (first.date ? 'day-' : 'point-') + first.node.key;
      const many = items.length > 1;
      const active = items.find(m => m.date ? m.node.day === selected?.day : m.node === selected);
      // When a date and a snapshot share a stop, prefer the snapshot on
      // the displayed date, even while browsing a file on that date.
      const paired = day ? items.find(m => m.node.day === selected?.day)
        ?? items.find(m => m.node === model.days.get(day)) : undefined;
      const shown = active ?? paired ?? items[items.length - 1];
      const text = many ? tr('historyMarkGroup', label(shown), items.length) : label(shown);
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
          disabled={disabled} style={{ top: y }} data-active={!!active}
          className={first.date ? 'history-date' : 'history-point'}
          onMouseEnter={() => setHover(id)} onMouseLeave={() => setHover(undefined)}
          onFocus={() => setHover(id)}
          onClick={() => {
            setHover(undefined);
            if (many) setOpen(expanded ? undefined : id);
            else jump(first.node);
          }}>
          <span className="history-dot" />
          <span className="truncate">{markText(shown)}</span>
          {many && <span className="history-count">{items.length > 99 ? '99+' : items.length}</span>}
        </button>
        {(expanded || hint) && <div data-mark-options style={{ top: Math.max(0, Math.min(height - 210, y - 16)),
          maxHeight: Math.min(210, height) }}
          className={`absolute right-full z-10 rounded-lg shadow-lg bg-card border border-[hsl(var(--line))] text-xs w-56 whitespace-pre-line [overflow-wrap:anywhere] overflow-y-auto ${hint ? 'pointer-events-none p-2' : 'p-1'}`}>
          {hint ? text : items.map(item => {
            const Icon = item.date ? CalendarDays : Folders;
            return <button key={item.node.key} disabled={disabled} className="flex items-start gap-2 w-full text-left p-2 rounded-md hover:bg-primary/10 focus-visible:bg-primary/10"
              onClick={() => { setOpen(undefined); setHover(undefined); jump(item.node); }}>
              <Icon size={15} className={item.date ? 'text-caution shrink-0' : 'text-primary shrink-0'} />
              <span className="min-w-0">{label(item)}</span>
            </button>;
          })}
        </div>}
      </div>;
    })}
  </div>;
}
