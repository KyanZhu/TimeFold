import { useSyncExternalStore } from 'react';
import { invoke } from '@tauri-apps/api/core';
import en from '../locales/en.json';
import zhCN from '../locales/zh-CN.json';

const catalogs = { en, 'zh-CN': zhCN };
type Locale = keyof typeof catalogs;
export type Preference = Locale | 'system';
export type MessageKey = keyof typeof en;
type PluralKey = { [K in MessageKey]: K extends `${infer Base}One` ? Base : never }[MessageKey];

export function resolveLanguage(choice: Preference, system: string): Locale {
  if (choice !== 'system') return choice;
  return /^zh(?:[-_]|$)/i.test(system) ? 'zh-CN' : 'en';
}

let choice: Preference = 'system';
export let locale = resolveLanguage(choice, navigator.language);
const listeners = new Set<() => void>();
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

// Refresh the shell without remounting forms, editors or dialogs.
export function useLanguage() {
  useSyncExternalStore(subscribe, () => choice + ':' + locale);
  return choice;
}

function apply(preference: Preference) {
  choice = preference;
  locale = resolveLanguage(choice, navigator.language);
  document.documentElement.lang = locale;
  listeners.forEach((listener) => listener());
}

export async function syncLanguage(preference?: Preference) {
  const stored = await invoke<Preference>('sync_language', {
    preference: preference ?? null,
    systemLocale: resolveLanguage('system', navigator.language),
  });
  apply(stored === 'zh-CN' || stored === 'en' ? stored : 'system');
}

export async function initLanguage() {
  apply('system');
  await syncLanguage().catch((error) => console.warn('Language preference unavailable', error));
  window.addEventListener('languagechange', () => {
    if (choice === 'system') {
      apply('system');
      void syncLanguage().catch(console.warn);
    }
  });
}

export function translate(catalog: Partial<Record<MessageKey, string>>, key: MessageKey, ...values: unknown[]): string {
  const template = catalog[key] || en[key] || key;
  // A single pass keeps braces, dollar signs and other user content literal.
  return template.replace(/\{(\d+)\}/g, (token, n) => n < values.length ? String(values[n]) : token);
}

export function tr(key: MessageKey, ...values: unknown[]) {
  return translate(catalogs[locale], key, ...values);
}

export function count(key: PluralKey, n: number) {
  const form = new Intl.PluralRules(locale).select(n) === 'one' ? 'One' : 'Other';
  return tr((key + form) as MessageKey, n.toLocaleString(locale));
}
