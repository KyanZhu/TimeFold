import { useCallback, useEffect, useLayoutEffect, useRef } from 'react';
import { useVirtualizer } from '@tanstack/react-virtual';
import { CalendarDays, ChevronDown, ChevronRight, FileText, Folders } from 'lucide-react';
import type { HistoryNode, RailModel } from '@/lib/historyNodes';
import { format } from '@/lib/time';
import { tr } from '@/lib/i18n';
import { SnapshotSource } from './SnapshotSource';
import { HistoryTrack } from './HistoryTrack';

interface Props {
  model: RailModel;
  index: number;
  disabled: boolean;
  select: (key: string) => void;
  jump: (node: HistoryNode) => void;
  toggle: (day: string) => void;
  collapsed: Set<string>;
}

function caption(node: HistoryNode) {
  return node.scope === 'folder' ? node.record.note?.trim() : node.batch ? null : node.record.path;
}

function warning(node: HistoryNode) {
  if (node.scope === 'folder') return node.record.excluded || node.record.oversized ? tr('historyScoped') : null;
  return node.batch ? tr('historyNoRestore') : !node.record.available ? tr('capacityUnavailable') : null;
}

function rowHeight(node: HistoryNode) {
  return 52 + (caption(node) ? 16 : 0) + (node.batch ? 16 : 0) + (warning(node) ? 16 : 0);
}

export function HistoryRail({ model, index, disabled, select, jump, toggle, collapsed }: Props) {
  const rail = useRef<HTMLElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const { visible, rows, days } = model;
  const keyAt = useCallback((i: number) => {
    const row = rows[i];
    return 'node' in row ? row.node.key : row.day;
  }, [rows]);
  const virtual = useVirtualizer({
    count: rows.length, getScrollElement: () => list.current,
    estimateSize: i => 'node' in rows[i] ? rowHeight(rows[i].node) : 34, getItemKey: keyAt, overscan: 6,
  });
  const cursor = useRef(index);
  const selected = visible[index];
  useLayoutEffect(() => {
    cursor.current = index;
    if (!selected) return;
    const i = rows.findIndex(row => 'node' in row && row.index === index);
    const header = i > 0 && 'day' in rows[i - 1] ? i - 1 : -1;
    if (i === rows.length - 1) virtual.scrollToIndex(i, { align: 'end' });
    else if (header >= 0 && (virtual.getOffsetForIndex(header, 'start')?.[0] ?? 0) < (list.current?.scrollTop ?? 0))
      virtual.scrollToIndex(header, { align: 'start' });
    else virtual.scrollToIndex(i, { align: 'auto' });
  }, [virtual, virtual.scrollRect?.height, index, rows, selected]);
  useEffect(() => {
    const element = rail.current;
    if (!element || disabled) return;
    function wheel(event: WheelEvent) {
      if (event.ctrlKey || !event.deltaY || Math.abs(event.deltaX) > Math.abs(event.deltaY)) return;
      const marks = (event.target as Element).closest('[data-history-marks]');
      if (marks && marks.scrollHeight > marks.clientHeight) return;
      event.preventDefault();
      const next = cursor.current + Math.sign(event.deltaY);
      if (visible[next]) {
        cursor.current = next;
        select(visible[next].key);
      } else list.current?.scrollBy(0, event.deltaY);
    }
    element.addEventListener('wheel', wheel, { passive: false });
    return () => element.removeEventListener('wheel', wheel);
  }, [disabled, visible, select]);

  return <aside ref={rail} data-folder-rail aria-label={tr('folderTimeline')}
    className="w-[38%] min-w-[322px] max-w-[416px] shrink-0 border-l border-[hsl(var(--line))] flex flex-col bg-surface-sunken/50">
    <div className="p-3 pb-2 space-y-2">
      <div className="flex items-center gap-2 text-sm">
        <CalendarDays size={16} className="text-caution shrink-0" />
        <select className="bg-card rounded-md shadow-control px-2 py-1 font-medium flex-1 min-w-0"
          aria-label={tr('historyDay')} title={tr('historyDay')} value={selected?.day ?? ''} disabled={disabled}
          onChange={event => jump(days.get(event.target.value)!)}>
          {!selected && <option value="" disabled>{tr('historyPickDay')}</option>}
          {[...days.keys()].map(day => <option key={day}>{day}</option>)}
        </select>
        <span className="text-xs tabular-nums text-muted-foreground">{index + 1} / {visible.length}</span>
      </div>
      <div className="text-xs text-muted-foreground flex items-center flex-wrap gap-x-3 gap-y-1">
        <span className="flex items-center gap-1">
          <span className="w-2 h-2 rounded-full border-2 border-current text-caution" />{tr('historyDateMark')}
        </span>
        <span className="flex items-center gap-1">
          <span className="w-2 h-2 rounded-full bg-primary" />{tr('historySnapshotMark')}
        </span>
        <span>{tr('folderWheel')}</span>
      </div>
    </div>
    <div className="flex min-h-0 flex-1 pb-3 pr-1">
      <div ref={list} className="flex-1 min-w-0 overflow-y-auto overscroll-contain [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
        tabIndex={0} role="group" aria-label={tr('folderTimeline')} onKeyDown={event => {
          if (disabled || !selected) return;
          const step = Math.max(1, Math.floor(event.currentTarget.clientHeight / 68));
          const next = ({ ArrowDown: index + 1, ArrowUp: index - 1, Home: 0, End: visible.length - 1,
            PageUp: index - step, PageDown: index + step } as Record<string, number>)[event.key];
          if (next === undefined) return;
          event.preventDefault();
          event.currentTarget.focus({ preventScroll: true });
          select(visible[Math.max(0, Math.min(visible.length - 1, next))].key);
        }}>
        <div className="relative" style={{ height: virtual.getTotalSize() }}>
          <div className="absolute inset-y-0 left-[19px] w-px bg-foreground/15" />
          {virtual.getVirtualItems().map(item => {
            const row = rows[item.index];
            const style = { transform: `translateY(${item.start}px)` };
            if ('day' in row) {
              const closed = collapsed.has(row.day);
              const Arrow = closed ? ChevronRight : ChevronDown;
              return <button key={row.day} data-day={row.day} aria-expanded={!closed} style={style}
                className="absolute inset-x-0 top-0 flex items-center gap-1.5 pl-[11px] pr-1 h-[34px] text-xs font-semibold text-caution rounded-md hover:bg-foreground/5 focus-visible:outline-offset-[-2px]"
                disabled={disabled} onClick={() => toggle(row.day)}>
                <CalendarDays size={17} className="bg-surface-sunken shrink-0" />
                <span>{row.day}</span>
                <span className="px-1.5 rounded-full bg-foreground/5 text-muted-foreground tabular-nums">{row.count}</span>
                <Arrow size={15} className="ml-auto shrink-0" />
              </button>;
            }
            const { node } = row;
            const active = row.index === index;
            const folder = node.scope === 'folder' || !!node.batch;
            const Icon = folder ? Folders : FileText;
            const tone = folder ? 'bg-primary text-primary-foreground' : 'bg-positive text-white';
            const name = caption(node);
            const status = warning(node);
            return <button key={node.key} data-node={node.key} aria-current={active} disabled={disabled}
              style={{ ...style, height: item.size }} onClick={() => select(node.key)} title={name || undefined}
              className="absolute inset-x-0 top-0 flex w-full items-center pl-2 gap-1 text-left focus-visible:outline-offset-[-2px]">
              <span className={`w-[23px] h-[23px] shrink-0 grid place-items-center ${folder ? 'rounded-md' : 'rounded-full'} ${tone} ${active ? 'ring-4 ring-primary/20' : ''}`}>
                <Icon size={14} />
              </span>
              <span className={`flex-1 min-w-0 px-1.5 py-1 rounded-md ${active ? 'bg-primary/10 text-primary' : 'hover:bg-foreground/5'}`}>
                <time className="block font-semibold text-sm">{format(new Date(node.record.createdAt), 'HH:mm:ss.SSS')}</time>
                <span className={`block truncate text-xs ${node.record.source === 'manual' ? 'text-primary' : 'text-positive'}`}>
                  <SnapshotSource source={node.record.source} />
                </span>
                {node.batch && <span className="block text-xs">{tr('historyInitial')}</span>}
                {status && <span className="block text-xs text-caution">{status}</span>}
                {name && <span className="block truncate text-xs text-muted-foreground">{name}</span>}
              </span>
            </button>;
          })}
        </div>
      </div>
      <HistoryTrack model={model} index={index} disabled={disabled} jump={jump} />
    </div>
  </aside>;
}
