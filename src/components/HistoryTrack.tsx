import { useLayoutEffect, useMemo, useRef } from 'react';
import type { HistoryNode, RailModel } from '@/lib/historyNodes';
import { locale, tr } from '@/lib/i18n';
import { format } from '@/lib/time';
import './HistoryTrack.css';

type Mark = RailModel['marks'][number];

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

interface Props {
  model: RailModel;
  index: number;
  disabled: boolean;
  jump: (node: HistoryNode) => void;
}

export function HistoryTrack({ model, index, disabled, jump }: Props) {
  const list = useRef<HTMLDivElement>(null);
  const { visible, marks } = model;
  const selected = visible[index];
  const entries = useMemo(() => marks.map(mark => {
    const { node, date } = mark;
    const id = date ? 'day-' + node.day : 'point-' + node.key;
    const text = date ? node.day : node.scope === 'folder'
      ? node.record.note?.trim() || format(new Date(node.record.createdAt), 'HH:mm:ss.SSS') : tr('historyInitial');
    return { node, date, id, text, description: label(mark) };
  }), [marks, locale]);
  useLayoutEffect(() => {
    const viewport = list.current!;
    if (!selected) return;
    const reveal = () => {
      // Keep a clicked date under the pointer even if its final snapshot
      // is several screens away. Outside navigation follows the active mark.
      const focused = document.activeElement;
      const direct = focused instanceof HTMLElement && viewport.contains(focused) && focused.dataset.target === selected.key;
      const active = direct ? focused : viewport.querySelector<HTMLElement>('.history-point[data-active=true]')
          ?? viewport.querySelector<HTMLElement>('.history-date[data-active=true]');
      if (!active) return;
      const top = active.offsetTop;
      const bottom = top + active.offsetHeight;
      const context = direct ? 0 : Math.min(active.offsetHeight * 4, viewport.clientHeight / 4);
      if (top < viewport.scrollTop) viewport.scrollTop = top - context;
      else if (bottom > viewport.scrollTop + viewport.clientHeight) viewport.scrollTop = bottom + context - viewport.clientHeight;
    };
    reveal();
    const observer = new ResizeObserver(reveal);
    observer.observe(viewport);
    return () => observer.disconnect();
  }, [selected, marks]);

  return <div className="history-track relative shrink-0">
    <input type="range" min={0} max={Math.max(0, visible.length - 1)} step={1} value={Math.max(index, 0)}
      aria-orientation="vertical" aria-label={tr('folderTimeline')}
      aria-valuetext={selected ? format(new Date(selected.record.createdAt), 'yyyy-MM-dd HH:mm:ss.SSS') : tr('historyCollapsed')}
      disabled={disabled || visible.length < 2}
      onChange={e => jump(visible[e.target.valueAsNumber])} />
    <div ref={list} data-history-marks className="history-marks">
      {entries.map(({ node, date, id, text, description }) => {
        const active = date ? node.day === selected?.day : node === selected;
        return <button key={id} data-mark={id} data-target={node.key} data-active={active}
          title={description} aria-label={description} disabled={disabled}
          className={date ? 'history-date' : 'history-point'} onClick={() => jump(node)}>
          <span className="history-mark-label">
            <span className="history-dot" />
            <span className="truncate">{text}</span>
          </span>
        </button>;
      })}
    </div>
  </div>;
}
