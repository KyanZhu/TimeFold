import { locale, tr } from './i18n';

export function capacity(bytes: number | null | undefined) {
  if (bytes == null || !Number.isFinite(bytes) || bytes < 0) return tr('capacityUnavailable');
  if (bytes > 0 && bytes < 10_000) return '<0.01 MB';
  const gb = bytes >= 1_000_000_000;
  const amount = bytes / (gb ? 1_000_000_000 : 1_000_000);
  return amount.toLocaleString(locale, { maximumFractionDigits: 2, useGrouping: false }) + (gb ? ' GB' : ' MB');
}
