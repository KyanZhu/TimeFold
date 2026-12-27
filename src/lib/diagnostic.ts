import { tr, locale, type MessageKey } from './i18n';
import en from '../locales/en.json';

// These are the existing command and recovery response formats. Only parse
// known envelopes. Paths, OS errors and hash diagnostics remain opaque.
const keys = [
  'noFileChanges', 'trashStale', 'trashConflict',
  'unsafeFolder', 'invalidManifest', 'folderRace', 'zeroRetention', 'emptyTarget',
  'excludedTarget', 'confirmTarget', 'inspectRollback',
  'missingPin', 'missingPoint', 'destinationExists', 'readVersion', 'protection',
  'cannotVerify', 'noBackup', 'noMatch', 'backupLost', 'duringBackup', 'hashMismatch',
  'binaryCap', 'textCap', 'pathMissing', 'notDirectory', 'alreadyWatched', 'ownFolder',
  'badPath', 'readFolder', 'exportRequired', 'destinationMissing', 'watchedMissing',
  'destinationLocked', 'watchedLocked', 'noNewVersion', 'missingSnapshot',
  'missingFolder', 'missingFile', 'fileNotFound', 'recordNotFound', 'folderNotFound',
  'dbError', 'ioError', 'watchError', 'jsonError', 'dbLock', 'failedPath',
] satisfies MessageKey[];

const patterns = keys.map((key) => {
  const pattern = en[key].split(/\{\d+\}/).map((part) => part.replace(/[.*+?^$()|[\]{}\\]/g, '\\$&')).join('(.*?)');
  return { key, regex: new RegExp('^' + pattern + '$', 's') };
});

export function diagnostic(error: unknown, nested = false): string {
  const original = String(error ?? '');
  if (!original || locale === 'en') return original;
  for (const { key, regex } of patterns) {
    const match = regex.exec(original);
    if (!match) continue;
    const values = match.slice(1);
    if (['readVersion', 'protection', 'cannotVerify', 'noBackup', 'inspectRollback'].includes(key)) {
      const last = values.length - 1;
      values[last] = diagnostic(values[last], true);
    }
    return tr(key, ...values);
  }
  return nested ? original : tr('operationError', original);
}
