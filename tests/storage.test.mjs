import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { createServer } from 'vite';

test('storage IPC keeps the preview, confirmation and default request distinct', async (t) => {
  const calls = [];
  const plan = {
    source: 'D:\\默认', sourceId: 'original', target: 'E:\\历史 {0} & data',
    default: false, id: 'next', directoryId: 'directory', bytes: 42, free: 50000000,
  };
  Object.defineProperty(globalThis, 'navigator', { configurable: true, value: { language: 'en' } });
  globalThis.document = { documentElement: {} };
  globalThis.window = {
    __TAURI_INTERNALS__: {
      async invoke(command, args) {
        if (command === 'sync_language') return args.preference;
        calls.push([command, args]);
        if (command === 'preview_storage') return plan;
      },
    },
  };
  const server = await createServer({
    server: { middlewareMode: true, hmr: false, watch: null },
    optimizeDeps: { noDiscovery: true },
  });
  t.after(() => server.close());
  const api = await server.ssrLoadModule('/src/lib/tauri.ts');
  const preview = await api.previewStorage(plan.target);
  assert.deepEqual(calls, [['preview_storage', { chosen: plan.target }]]);
  await api.migrateStorage(preview);
  await api.previewStorage(null);
  assert.deepEqual(calls.slice(1), [['migrate_storage', { plan }], ['preview_storage', { chosen: null }]]);

  const { StorageStartup } = await server.ssrLoadModule('/src/components/StorageStartup.tsx');
  const { syncLanguage } = await server.ssrLoadModule('/src/lib/i18n.ts');
  const render = (props) => renderToStaticMarkup(createElement(StorageStartup, props));
  for (const language of ['zh-CN', 'en']) {
    await syncLanguage(language);
    const success = render({ notice: { ...plan, error: null } });
    assert.match(success, language === 'zh-CN' ? /校验通过/ : /moved and verified/);
    assert.ok(success.includes('历史 {0} &amp; data'));
    const stopped = render({ notice: { ...plan, error: 'disk offline' } });
    assert.match(stopped, language === 'zh-CN' ? /仍使用源库/ : /source is still active/);
    assert.match(stopped, /disk offline/);
    const fatal = render({ failure: 'missing db' });
    assert.match(fatal, language === 'zh-CN' ? /监控尚未启动/ : /Monitoring has not started/);
    assert.match(fatal, /missing db/);
  }
});
