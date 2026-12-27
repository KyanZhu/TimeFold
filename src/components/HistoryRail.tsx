import { useCallback, useEffect, useLayoutEffect, useMemo, useRef } from 'react';
import { useVirtualizer } from '@tanstack/react-virtual';
import { CalendarDays, FileText, Folders } from 'lucide-react';
import { dayAnchors, type HistoryNode } from '@/lib/historyNodes';
import { format } from '@/lib/time';
import { tr } from '@/lib/i18n';
import { SnapshotSource } from './SnapshotSource';

interface Props {
  nodes: HistoryNode[];
  index: number;
  disabled: boolean;
  select: (key: string) => void;
}

export function HistoryRail({ nodes, index, disabled, select }: Props) {
  const rail = useRef<HTMLElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const dates = useMemo(() => dayAnchors(nodes), [nodes]);
  const keyAt = useCallback((i: number) => nodes[i].key, [nodes]);
  const rows = useVirtualizer({
    count: nodes.length,
    getScrollElement: () => list.current,
    estimateSize: i => dates.get(nodes[i].day) === i ? 98 : 68,
    getItemKey: keyAt,
    overscan: 4,
  });
  const cursor = useRef(index);
  const selected = nodes[index];
  useLayoutEffect(() => {
    cursor.current = index;
    rows.scrollToIndex(index, { align: 'auto' });
  }, [rows, index, nodes]);
  useEffect(() => {
    const element = rail.current;
    if (!element || disabled) return;
    function wheel(event: WheelEvent) {
      if (event.ctrlKey || !event.deltaY || Math.abs(event.deltaX) > Math.abs(event.deltaY)) return;
      event.preventDefault();
      const next = cursor.current + Math.sign(event.deltaY);
      if (nodes[next]) {
        cursor.current = next;
        select(nodes[next].key);
      }
    }
    element.addEventListener('wheel', wheel, { passive: false });
    return () => element.removeEventListener('wheel', wheel);
  }, [disabled, nodes, select]);

  return <aside ref={rail} data-folder-rail aria-label={tr('folderTimeline')}
    className="w-[29%] min-w-[226px] max-w-[320px] shrink-0 border-l border-[hsl(var(--line))] flex flex-col bg-surface-sunken/50">
    <div className="p-3 pb-2 space-y-2">
      <div className="flex items-center gap-2 text-sm">
        <CalendarDays size={16} className="text-caution" />
        <select className="bg-card rounded-md shadow-control px-2 py-1 font-medium flex-1"
          aria-label={tr('historyDay')} title={tr('historyDay')} value={selected.day} disabled={disabled}
          onChange={event => select(nodes[dates.get(event.target.value)!].key)}>
          {[...dates.keys()].map(day => <option key={day}>{day}</option>)}
        </select>
        <span className="text-xs tabular-nums text-muted-foreground">{index + 1} / {nodes.length}</span>
      </div>
      <p className="text-xs text-muted-foreground">{tr('folderWheel')}</p>
    </div>
    <div className="flex min-h-0 flex-1 pb-3 pr-2">
      <div ref={list} className="flex-1 min-w-0 overflow-y-auto overscroll-contain [scrollbar-width:none]">
        <div className="relative" style={{ height: rows.getTotalSize() }}>
          <div className="absolute inset-y-0 left-[23px] w-px bg-foreground/20" />
          {rows.getVirtualItems().map(row => {
            const node = nodes[row.index];
            const active = row.index === index;
            const folder = node.scope === 'folder';
            const Icon = folder ? Folders : FileText;
            const tone = folder ? 'bg-primary text-primary-foreground' : 'bg-positive text-white';
            return <div key={node.key} className="absolute inset-x-0 top-0" style={{ transform: `translateY(${row.start}px)` }}>
              {dates.get(node.day) === row.index && <button className="flex items-center gap-3 pl-[14px] h-[30px] text-xs font-semibold text-caution"
                disabled={disabled} title={tr('historyDay')} onClick={() => select(node.key)}>
                <CalendarDays size={18} className="bg-surface-sunken" />{node.day}
              </button>}
              <button data-node={node.key} aria-current={active} disabled={disabled} onClick={() => select(node.key)}
                className="flex w-full items-center h-[68px] pl-3 gap-2 text-left">
                <span className={`w-[23px] h-[23px] shrink-0 grid place-items-center ${folder ? 'rounded-md' : 'rounded-full'} ${tone} ${active ? 'ring-4 ring-primary/20' : ''}`}>
                  <Icon size={14} />
                </span>
                <span className={`flex-1 min-w-0 px-2 py-1 rounded-md ${active ? 'bg-primary/10 text-primary' : 'hover:bg-foreground/5'}`}>
                  <time className="block font-semibold text-sm">{format(new Date(node.record.createdAt), 'HH:mm:ss.SSS')}</time>
                  <span className={`block truncate text-xs ${node.record.source === 'manual' ? 'text-primary' : 'text-positive'}`}>
                    <SnapshotSource source={node.record.source} />
                  </span>
                  <span className="block truncate text-xs text-muted-foreground">
                    {node.scope === 'folder'
                      ? tr(node.record.excluded + node.record.oversized ? 'pointScoped' : 'pointWhole')
                      : node.record.path}
                  </span>
                </span>
              </button>
            </div>;
          })}
        </div>
      </div>
      <input type="range" min={0} max={nodes.length - 1} step={1} value={index} disabled={disabled || nodes.length === 1}
        aria-orientation="vertical" aria-label={tr('folderTimeline')}
        aria-valuetext={format(new Date(selected.record.createdAt), 'yyyy-MM-dd HH:mm:ss.SSS')}
        className="w-5 h-full accent-primary cursor-ns-resize touch-none [writing-mode:vertical-lr]"
        onChange={e => select(nodes[e.target.valueAsNumber].key)} />
    </div>
  </aside>;
}
