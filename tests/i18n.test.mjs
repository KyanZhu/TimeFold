import assert from 'node:assert/strict';
import ts from 'typescript';
import { readFile, readdir } from 'node:fs/promises';
import { test } from 'node:test';
import { createServer } from 'vite';

const catalog = async (name) => JSON.parse(await readFile(new URL('../src/locales/' + name + '.json', import.meta.url), 'utf8'));
const en = await catalog('en');
const cn = await catalog('zh-CN');

test('TimeFold keeps one desktop identity and matching window titles and icons', async () => {
  const file = (name) => readFile(new URL('../' + name, import.meta.url));
  const config = JSON.parse(await file('src-tauri/tauri.conf.json'));
  assert.equal(config.productName, 'TimeFold');
  assert.equal(config.identifier, 'com.zfiletimemachine.app');
  assert.equal(config.version, JSON.parse(await file('package.json')).version);
  for (const suffix of ['', '.windows', '.macos']) {
    const platform = JSON.parse(await file('src-tauri/tauri' + suffix + '.conf.json'));
    assert.equal(platform.app.windows[0].title, config.productName);
  }
  assert.deepEqual(await file('src/assets/logo.png'), await file('src-tauri/icons/icon.png'));
  for (const icon of config.bundle.icon) assert.ok((await file('src-tauri/' + icon)).length);
});

test('local catalogs contain the same nonempty keys and numbered placeholders', () => {
  assert.deepEqual(Object.keys(cn).sort(), Object.keys(en).sort());
  const slots = (text) => (text.match(/\{\d+\}/g) ?? []).sort();
  for (const key of Object.keys(en)) {
    assert.ok(en[key].trim() && cn[key].trim(), key);
    assert.deepEqual(slots(cn[key]), slots(en[key]), key);
  }
});

test('About distinguishes the fork maintainer from the original author in both languages', () => {
  for (const messages of [en, cn]) {
    assert.equal(messages.forkBadge, 'Fork');
    for (const key of ['trayOpen', 'trayQuit', 'welcomeToTimeFold', 'startUsingTimeFold', 'forkAttribution']) {
      assert.match(messages[key], /TimeFold/);
    }
    for (const [key, text] of Object.entries(messages)) {
      if (key !== 'forkAttribution') assert.doesNotMatch(text, /ZFileTimeMachine|ZFTM|\bB1\b/i, key);
    }
    assert.match(messages.forkMaintainer, /KyanZhu/);
    assert.match(messages.originalAuthor, /TheHolyOneZ/);
    assert.match(messages.forkAttribution, /TheHolyOneZ.*ZFileTimeMachine.*KyanZhu/);
    assert.notEqual(messages.forkSource, messages.upstreamSource);
    assert.match(messages.licenseNotice, /GPL-3\.0.*© 2026 TheHolyOneZ/);
  }
  assert.match(cn.forkAttribution, /二次开发.*独立维护/);
  assert.match(en.forkAttribution, /independently maintained/);
});

test('literal translation calls provide exactly the required variables', async () => {
  const root = new URL('../src/', import.meta.url);
  const errors = [];
  for (const file of await readdir(root, { recursive: true })) {
    if (!/\.tsx?$/.test(file)) continue;
    const source = ts.createSourceFile(file, await readFile(new URL(file.replaceAll('\\', '/'), root), 'utf8'), ts.ScriptTarget.Latest);
    function visit(node) {
      if (ts.isCallExpression(node) && ts.isIdentifier(node.expression) && node.expression.text === 'tr') {
        const [key, ...values] = node.arguments;
        if (ts.isStringLiteral(key)) {
          const slots = [...en[key.text].matchAll(/\{(\d+)\}/g)].map((match) => Number(match[1]));
          if (Math.max(-1, ...slots) + 1 !== values.length) errors.push(file + ' ' + key.text);
        }
      }
      ts.forEachChild(node, visit);
    }
    visit(source);
  }
  assert.deepEqual(errors, []);
});

test('system, overrides, restart, fallback, formatting and opaque data', async (t) => {
  const server = await createServer({
    configFile: false,
    server: { middlewareMode: true, hmr: false, watch: null },
    optimizeDeps: { noDiscovery: true },
  });
  t.after(() => server.close());

  let preference = 'system';
  let onLanguageChange;
  let system = 'zh-Hans-CN';
  Object.defineProperty(globalThis, 'navigator', { configurable: true, value: { get language() { return system; } } });
  globalThis.document = { documentElement: {} };
  globalThis.window = {
    addEventListener(event, callback) {
      assert.equal(event, 'languagechange');
      onLanguageChange = callback;
    },
    __TAURI_INTERNALS__: {
      async invoke(command, args) {
        assert.equal(command, 'sync_language');
        preference = args.preference ?? preference;
        return preference;
      },
    },
  };
  const i18n = await server.ssrLoadModule('/src/lib/i18n.ts');
  const { diagnostic } = await server.ssrLoadModule('/src/lib/diagnostic.ts');
  const { format, ago } = await server.ssrLoadModule('/src/lib/time.ts');
  const date = new Date(2026, 11, 27, 15, 5);
  await i18n.initLanguage();
  assert.equal(document.documentElement.lang, 'zh-CN');
  assert.equal(i18n.tr('settings'), '设置');
  assert.equal(i18n.resolveLanguage('system', 'ZH_cn'), 'zh-CN');
  assert.equal(i18n.resolveLanguage('system', 'de-DE'), 'en');
  assert.equal(i18n.translate({}, 'trayOpen'), en.trayOpen);
  assert.equal(i18n.translate({ trayOpen: '' }, 'trayOpen'), en.trayOpen);
  assert.equal(i18n.count('fileCount', 1), '1 个文件');
  assert.equal(i18n.count('fileCount', 2), '2 个文件');
  assert.equal(format(date, 'MMM d, HH:mm'), '12月27日 15:05');
  assert.equal(ago(0, 60_000), '1 分钟前');
  const path = 'D:\\Saved\\{1} $& 中文.txt';
  assert.equal(i18n.tr('restoreError', path, 'EIO'), '无法恢复 ' + path + '：EIO');
  assert.equal(diagnostic('Path does not exist: ' + path), '路径不存在：' + path);
  assert.equal(diagnostic('pinned snapshot 72 not found'), '找不到指定的版本 72');
  assert.equal(diagnostic('pre-rewind failed — skipped to protect data: IO error: EIO 5'), '恢复前备份失败，已跳过以保护数据：读写错误：EIO 5');
  assert.ok(diagnostic('cas read: snapshot hash mismatch: expected abc, got def').includes('expected abc, got def'));
  assert.ok(diagnostic('new diagnostic ' + path).includes(path));

  system = 'en-US';
  onLanguageChange();
  assert.equal(i18n.locale, 'en');
  await i18n.syncLanguage('zh-CN');
  onLanguageChange();
  assert.equal(i18n.locale, 'zh-CN');
  await i18n.initLanguage();
  assert.equal(i18n.locale, 'zh-CN');
  await i18n.syncLanguage('en');
  assert.equal(i18n.tr('settings'), 'Settings');
  assert.equal(i18n.count('fileCount', 0), '0 files');
  assert.equal(i18n.count('fileCount', 1), '1 file');
  assert.equal(i18n.count('fileCount', 2), '2 files');
  assert.equal(format(date, 'MMM d, HH:mm'), 'Dec 27, 15:05');
  assert.equal(diagnostic('IO error: EIO 5'), 'IO error: EIO 5');
  system = 'zh-CN';
  await i18n.syncLanguage('system');
  assert.equal(i18n.locale, 'zh-CN');
});
