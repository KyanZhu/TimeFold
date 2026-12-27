import { tr, locale } from './i18n';
import { format as formatDate, isToday, isYesterday } from 'date-fns';
import { zhCN } from 'date-fns/locale/zh-CN';

const chineseFormats: Record<string, string> = {
  'MMM d': 'M月d日',
  'MMM d, yyyy': 'yyyy年M月d日',
  'MMMM d, yyyy': 'yyyy年M月d日',
  'EEEE, MMMM d': 'M月d日 EEEE',
  'MMM d, HH:mm': 'M月d日 HH:mm',
  'MMM d yyyy, HH:mm': 'yyyy年M月d日 HH:mm',
  'MMM d, HH:mm:ss': 'M月d日 HH:mm:ss',
  "MMMM d 'at' HH:mm": 'M月d日 HH:mm',
  "MMMM d 'at' HH:mm:ss": 'M月d日 HH:mm:ss',
};

export function format(date: Date, pattern: string) {
  return locale === 'zh-CN'
    ? formatDate(date, chineseFormats[pattern] ?? pattern, { locale: zhCN })
    : formatDate(date, pattern);
}

export function ago(ts: number, now = Date.now()): string {
  const s = Math.max(0, Math.round((now - ts) / 1000));
  if (s < 45) return tr('justNow');
  const m = Math.round(s / 60);
  if (m < 60) return tr('minAgo', m);
  const h = Math.round(m / 60);
  if (h < 24 && isToday(new Date(ts))) return tr('hAgo', h);
  if (isYesterday(new Date(ts))) return tr('yesterdayLabel', format(new Date(ts), 'HH:mm'));
  const d = new Date(ts);
  return format(d, d.getFullYear() === new Date(now).getFullYear() ? 'MMM d' : 'MMM d, yyyy');
}

export function agoShort(ts: number, now = Date.now()): string {
  const s = Math.max(0, Math.round((now - ts) / 1000));
  if (s < 45) return tr('nowShort');
  const m = Math.round(s / 60);
  if (m < 60) return tr('min', m);
  const h = Math.round(m / 60);
  if (h < 48) return tr('h', h);
  const d = Math.round(h / 24);
  if (d < 31) return tr('d', d);
  return format(new Date(ts), 'MMM d');
}
