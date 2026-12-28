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
    matchMedia: () => ({ matches: true }),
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

  const selection = { source: { path: plan.source }, target: { path: plan.target }, versions: 3, points: 2, notes: 1 };
  await api.previewLibrary(plan.target);
  await api.selectLibrary(selection);
  assert.deepEqual(calls.slice(-2), [['preview_library', { chosen: plan.target }], ['select_library', { plan: selection }]]);

  const { StorageStartup } = await server.ssrLoadModule('/src/components/StorageStartup.tsx');
  const { syncLanguage } = await server.ssrLoadModule('/src/lib/i18n.ts');
  const render = (props) => {
    const markup = renderToStaticMarkup(createElement(StorageStartup, props));
    assert.doesNotMatch(markup, /存储设置（只读）|Storage settings \(read-only\)|restrictedStorage/);
    if (props.failure) assert.match(markup, />退出<|>Quit</);
    return markup;
  };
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
    assert.match(fatal, language === 'zh-CN' ? /选择已有数据库/ : /Select existing database/);
    const choice = render({ failure: 'storageConflict:storageLocked' });
    assert.equal(choice.split(language === 'zh-CN' ? '检测到多个备份位置' : 'conflicting backup locations').length, 2);
    assert.match(choice, language === 'zh-CN' ? /数据库被占用/ : /database is busy/);
    assert.doesNotMatch(choice, /storageConflict|storageLocked|ZFileTimeMachine|original path is offline|原路径离线/);
    assert.doesNotMatch(choice, language === 'zh-CN' ? /conflicting backup/i : /备份/);
    for (const [key, zh, en] of [
      ['storageLocked', '系统托盘', 'system tray'],
      ['storageAccessDenied', '读写权限', 'permissions'],
      ['storageCopySpace', '释放空间', 'Free up space'],
      ['storageWalUnverified', 'WAL 日志', 'full WAL'],
      ['storageWalIndexSize', '索引长度异常', 'index size is unexpected'],
      ['storageWalIndexAbsent', '缺少配套的 SHM 索引', 'no matching SHM index'],
      ['storageWalIndexBlank', '较早的提交处被截断', 'earlier commit'],
      ['storageWalIndexHeader', '索引头不一致', 'index headers disagree'],
      ['storageWalIndexSplit', '指向不同状态', 'two SHM headers conflict'],
      ['storageWalIndexResidual', '仍有索引数据', 'index data remains'],
      ['storageWalIndexEndian', '字节序', 'byte order'],
      ['storageWalIndexVersion', '无法识别', 'Unrecognized SHM'],
      ['storageWalIndexUninitialized', '初始化标记', 'initialization flag'],
      ['storageWalIndexRebuild', '独立重建', 'independently rebuilt'],
      ['storageWalIndexMap', '帧映射', 'frame map'],
      ['storageWalIndexCommit', '最后提交记录不一致', 'disagree on the last commit'],
      ['storageWalCheckpoint', '临时副本校验', 'checking the temporary database'],
      ['storageWalFrameSize', '完整的 SQLite 日志帧', 'complete SQLite frames'],
      ['storageWalNoCommit', '未找到可验证的提交', 'no verifiable commit'],
      ['storageWalCurrentTail', '本轮 WAL 日志帧', 'current WAL'],
      ['storageWalTailUnproven', '旧检查点', 'earlier checkpoints'],
      ['storageWalMissing', '缺少 WAL', 'without its WAL'],
      ['storageDatabaseInvalid', 'SQLite 数据库校验失败', 'SQLite could not verify'],
      ['storageRollbackJournal', '回滚日志', 'rollback journal'],
      ['storageSelectionChanged', '重新预览', 'Preview the library again'],
    ]) {
      const problem = render({ failure: 'storageConflict:' + key });
      assert.ok(problem.includes(language === 'zh-CN' ? zh : en));
      assert.ok(!problem.includes(key));
      if (key.startsWith('storageWalIndex')) {
        const detail = 'TFW1 w=4169472 s=32768 p=4096 i=-1 f=26 c=26 b=0';
        const entry = 'storageConflict:' + key + '|' + detail;
        const markup = render({ failure: entry });
        const inspection = language === 'zh-CN' ? '临时副本中合并 26 帧' : 'applied 26 WAL frames';
        assert.ok(markup.includes(inspection));
        assert.ok(!render({ failure: entry.replace('c=26', 'c=25') }).includes(inspection));
        assert.ok(!render({ failure: entry.replace('b=0', 'b=1') }).includes(inspection));
        assert.ok(markup.includes(key + ' ' + detail));
        assert.ok(markup.includes(language === 'zh-CN' ? '复制诊断码' : 'Copy diagnostic code'));
        assert.doesNotMatch(render({ failure: entry + '||private-name' }), /private-name|TFW1/);
      }
    }
    const code = 'storageWalIndexCommit';
    const counters = 'TFW1 w=8272 s=32768 p=4096 i=2 f=0 c=0 b=0';
    const diagnostic = render({ failure: 'storageConflict:' + code + '|' + counters });
    assert.ok(diagnostic.includes(code + ' ' + counters));
    const warning = render({ failure: 'storageScratchCleanup|' + code + '|' + counters });
    assert.ok(warning.includes(code + ' ' + counters));
    assert.ok(warning.includes(language === 'zh-CN' ? '临时校验文件未能清除' : 'Temporary verification files could not be removed'));
    assert.ok(warning.includes(language === 'zh-CN' ? '再次选库或正常退出' : 'select the library again or quit normally'));
    assert.ok(!warning.includes('storageScratchCleanup'));
    const automatic = render({ failure: code + '|' + counters });
    assert.ok(automatic.includes(code + ' ' + counters));
    assert.match(automatic, language === 'zh-CN' ? /最后提交记录不一致/ : /disagree on the last commit/);
    const invalid = render({ failure: 'storageRecordsInvalid' });
    assert.match(invalid, language === 'zh-CN' ? /库内管理记录/ : /Library records/);
    assert.match(invalid, language === 'zh-CN' ? /迁移和清理已停用/ : /Migration and cleanup are disabled/);
    assert.doesNotMatch(invalid, /storageRecordsInvalid|Select existing database|选择已有数据库/);
    const unsafe = render({ failure: 'storageConflict:' + code + '|' + counters + ' private-name' });
    assert.doesNotMatch(unsafe, /private-name|TFW1/);
    const selected = render({ notice: { ...plan, selection: true, error: null } });
    assert.match(selected, language === 'zh-CN' ? /监控已全部暂停/ : /All watches are paused/);
    assert.ok(selected.includes('历史 {0} &amp; data'));
    const failed = render({ notice: { ...plan, selection: true, error: 'busy' } });
    assert.match(failed, language === 'zh-CN' ? /仍使用原库/ : /original library is active/);
    assert.match(failed, /busy/);
  }
});
