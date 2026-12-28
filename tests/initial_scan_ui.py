"""Run with Python Playwright + Chromium against dist/ after the frontend build."""
from os import getenv
from pathlib import Path
from playwright.sync_api import expect, sync_playwright
from folder_timeline_ui import MOCK, serve


SCAN = r"""
const baseInvoke = window.__TAURI_INTERNALS__.invoke;
const progress = new Set();
window.reads = [];
window.finished = false;
window.checkpoint = {folder_id:1, generation:1, created_at:10, scanned:2, total:4,
  succeeded:2, skipped:0, failed:0, status:scenario === 'paused' ? 'paused' : 'running'};
window.scan = (scanned, total = 4) => {
  // The default scan skips one of four candidates. Only list_files knows
  // which paths actually have versions.
  finished = scanned === total;
  checkpoint = {...checkpoint, scanned, total, status:finished ? 'partial' : 'running',
    succeeded:scanned - Number(finished), skipped:Number(finished)};
  for (const id of progress) handlers[id]({payload:checkpoint});
};
window.__TAURI_EVENT_PLUGIN_INTERNALS__.unregisterListener = (_, id) => progress.delete(id);
window.__TAURI_INTERNALS__.invoke = async (cmd, args) => {
  if (cmd === 'plugin:event|listen' && args.event === 'folder:scan-progress') {
    progress.add(args.handler);
    return args.handler;
  }
  if (cmd === 'get_folder_scan_progress') return args.id === 1 ? structuredClone(checkpoint) : null;
  if (cmd === 'list_folders') {
    const [first] = await baseInvoke(cmd, args);
    first.paused = scenario === 'paused';
    return [first, {...first, id:2, displayName:'Other', path:'synthetic/other'}];
  }
  if (cmd !== 'list_files') return baseInvoke(cmd, args);
  const {folderId} = args;
  reads.push(folderId);
  const paths = folderId === 2 ? ['other.txt'] : scenario === 'empty' ? []
      : finished ? ['a.txt','dir/b.txt','dir/c.txt'] : ['a.txt'];
  if (scenario === 'race' && reads.length === 1)
    await new Promise(resolve => {window.release = resolve});
  return paths.map((relPath, i) => ({folderId, id:10*folderId+i, relPath, snapshotCount:1}));
};
"""


def check(browser, scenario):
    page = browser.new_page(viewport={"width": 1200, "height": 800}, reduced_motion="reduce")
    errors = []
    page.on("pageerror", lambda exc: errors.append(str(exc)))
    page.route("**/*", serve)
    page.add_init_script(MOCK + f"\nwindow.scenario = '{scenario}';\n" + SCAN)
    page.goto("https://fixture.invalid/folder/" + ("2" if scenario == "fast" else "1"))
    tab = page.locator('[data-value="files"]')
    if scenario == "paused":
        expect(page.get_by_text("File scan paused")).to_be_visible()
        expect(page.get_by_text("2 verified · 0 skipped · 0 failed")).to_be_visible()
        assert page.locator("progress").get_attribute("value") == "2"
        page.locator('[data-folder-id="2"] a').click()
        expect(page.get_by_text("File scan paused")).to_have_count(0)
        page.locator('[data-folder-id="1"] a').click()
        expect(page.get_by_text("File scan paused")).to_be_visible()
        assert not errors, errors
        page.close()
        print("PASS persisted pause")
        return
    if scenario == "empty":
        expect(page.get_by_text("No files yet.", exact=False)).to_be_visible()
        expect(tab).to_have_text("Files")
    elif scenario == "fast":
        # Completion before the detail view has mounted.
        expect(page.get_by_role("treeitem")).to_contain_text("other.txt")
        page.evaluate("scan(4)")
        page.locator('[data-folder-id="1"] a').click()
    else:
        if scenario == "race":
            page.wait_for_function("!!window.release")
        else:
            expect(tab).to_have_text("Files1")
            page.evaluate("scan(2)")
            assert page.evaluate("reads") == [1]
        if scenario == "away":
            page.locator('[data-folder-id="2"] a').click()
            expect(page.get_by_role("treeitem")).to_contain_text("other.txt")
        page.evaluate("scan(4)")
        if scenario == "away":
            page.locator('[data-folder-id="1"] a').click()
        if scenario == "race":
            # A stale first response must neither suppress nor replace the new one.
            expect(tab).to_have_text("Files3")
            page.evaluate("release()")
    if scenario != "empty":
        expect(page.get_by_text("File scan incomplete")).to_be_visible()
        expect(page.get_by_text("3 verified · 1 skipped · 0 failed")).to_be_visible()
        expect(page.get_by_text("File versions checked")).to_have_count(0)
        expect(tab).to_have_text("Files3")
        directory = page.locator('[role="treeitem"][aria-expanded]')
        expect(directory).to_have_text("dir2")
        if directory.get_attribute("aria-expanded") == "false":
            directory.click()
        expect(page.get_by_role("treeitem", name="c.txt", exact=False)).to_be_visible()
    expected = {"empty": [1], "fast": [2, 1], "away": [1, 2, 1]}.get(scenario, [1, 1])
    assert page.evaluate("reads") == expected
    assert not page.evaluate("calls.some(c=>['capture_folder','trigger_manual_snapshot','update_folder_config'].includes(c.cmd))")
    assert not errors, errors
    print("PASS initial scan", scenario)
    page.close()


TIMELINE = r"""
const scanInvoke = __TAURI_INTERNALS__.invoke;
const start = new Date(2026, 11, 25, 12).getTime();
const batch = Array.from({length:56}, (_,i)=>({id:i+1, fileId:i+1, path:'sample-'+i+'.txt',
  source:'first-scan', createdAt:start+i, size:12, kind:'added', available:true, note:null}));
const manifest = {id:1, source:'first-scan', createdAt:start, excluded:0, oversized:0,
  entries:batch.map(({path, size, kind})=>({path,size,kind,directory:false}))};
window.timelineReads = [];
window.held = [];
let count = 11;
let later = [];
window.publish = n => {
  count = n;
  if (n === batch.length) scan(n,n);
  callbacks['folder:point']({payload:1});
};
window.addFiles = () => {
  later = ['change','manual'].map((source,i)=>({...batch[i],source,id:60+i,fileId:60+i,
    path:source+'.txt',createdAt:start+86400000+i}));
  callbacks['snapshot:created']({payload:{folder_id:1,file_id:60,snapshot_id:60}});
  callbacks['folder:point']({payload:1});
};
__TAURI_INTERNALS__.invoke = async (cmd,args) => {
  if (cmd === 'list_files' && args.folderId === 1) {
    reads.push(1);
    return [...batch.slice(0,count), ...later].map(f=>({
      id:f.fileId, folderId:1, relPath:f.path, snapshotCount:1
    }));
  }
  if (cmd !== 'folder_timeline') return scanInvoke(cmd,args);
  const {folderId} = args;
  // Cancelling a query cannot stop native IPC. Freeze each response before
  // the event so the test can release obsolete reads in any order.
  const result = folderId === 1 ? {
    points:[manifest], files:[...batch.slice(0,count), ...later], unavailable:0,
    initial:{pointId:1,fileIds:batch.slice(0,count).map(f=>f.id)}
  } : {points:[],files:[{...batch[0],source:'change',path:'other.txt'}],unavailable:0};
  timelineReads.push([folderId, result.files.length]);
  if (folderId === 2 || count < batch.length)
    await new Promise(resolve=>held.push(resolve));
  return result;
};
"""


def timeline_race(browser, scenario):
    page = browser.new_page(viewport={"width": 1200, "height": 830}, reduced_motion="reduce")
    page.set_default_timeout(5000)
    errors = []
    page.on("pageerror", lambda exc: errors.append(str(exc)))
    page.route("**/*", serve)
    page.add_init_script(MOCK + "window.scenario='timeline';" + SCAN + TIMELINE)
    page.goto("https://fixture.invalid/folder/1")
    files = page.locator('[data-value="files"]')
    timeline = page.locator('[data-value="timeline"]')
    rail = page.locator('[data-folder-rail]')
    summary = page.locator('summary')
    expect(files).to_have_text("Files11")
    timeline.click()
    page.wait_for_function("held.length === 1")
    if scenario == "consecutive":
        page.evaluate("publish(37)")
        page.wait_for_function("held.length === 2")
    if scenario == "switch":
        page.locator('[data-folder-id="2"] a').click()
        expect(files).to_have_text("Files1")
        timeline.click()
        page.wait_for_function("held.length === 2")
    page.evaluate("publish(56)")
    if scenario == "switch":
        page.evaluate("held[1](); held[0]()")
        expect(rail.locator('[data-node]')).to_contain_text("other.txt")
        assert page.evaluate("timelineReads") == [[1, 11], [2, 1]]
        page.locator('[data-folder-id="1"] a').click()
        expect(files).to_have_text("Files56")
        timeline.click()
    else:
        expect(files).to_have_text("Files56")
        if scenario == "late":
            page.evaluate("held[0]()")
        else:
            expect(summary).to_contain_text("Individual versions · 56")
            page.evaluate("held[1](); held[0]()")
    expect(rail.locator('[data-node]')).to_have_count(1)
    expect(rail.locator('[aria-current=true]')).to_contain_text("First folder backup")
    if getenv('ZFTM_UI_EVIDENCE'):
        page.screenshot(path=Path(getenv('ZFTM_UI_EVIDENCE')) / f'first-query-{scenario}.png')
    expect(summary).to_have_text("Individual versions · 56 · Unavailable · 0")
    summary.click()
    expected = {f"sample-{i}.txt" for i in range(56)}
    details = page.locator("details button bdi")
    expect(details).to_have_count(56)
    assert set(details.all_text_contents()) == expected
    assert page.evaluate("reads") == ([1, 2, 1] if scenario == "switch" else [1, 1])
    if scenario == "consecutive":
        page.evaluate("addFiles()")
        expect(files).to_have_text("Files58")
        expect(rail.locator('[data-node]')).to_have_count(3)
        expect(rail.locator('[aria-current=true]')).to_have_attribute('data-node', 'initial')
        expect(summary).to_contain_text("Individual versions · 56")
        assert set(details.all_text_contents()) == expected
    else:
        files.click()
        page.set_viewport_size({"width":1200,"height":2800})
        rows = page.locator('[role=treeitem][aria-selected]')
        expect(rows).to_have_count(56)
        assert set(rows.locator("span > span").all_text_contents()) == expected
        if getenv('ZFTM_UI_EVIDENCE') and scenario == "late":
            page.screenshot(path=Path(getenv('ZFTM_UI_EVIDENCE')) / 'first-query-tree.png')
    assert not page.evaluate("calls.some(c=>['capture_folder','trigger_manual_snapshot','restore_folder'].includes(c.cmd))")
    assert not errors, errors
    print("PASS initial timeline", scenario, page.evaluate("({reads,timelineReads})"))
    page.close()


if __name__ == "__main__":
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True)
        for scenario in ("paused", "slow", "race", "away", "fast", "empty"):
            check(browser, scenario)
        for scenario in ("late", "consecutive", "switch"):
            timeline_race(browser, scenario)
        browser.close()
