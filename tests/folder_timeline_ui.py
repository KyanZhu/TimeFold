"""Run against dist/ after the frontend build with Python Playwright + Chromium.
No server, native client, existing browser profile or real paths are used.
"""
from pathlib import Path
import re
from os import getenv
from urllib.parse import urlparse
from playwright.sync_api import sync_playwright, expect

DIST = Path(getenv("ZFTM_UI_DIST", Path(__file__).resolve().parents[1] / "dist"))
MOCK = r"""
localStorage.setItem('zftm:onboarding:seen', '1');
window.calls = [];
window.lang = 'en-US';
Object.defineProperty(navigator, 'language', { get: () => window.lang });
const changes = [
  { path: 'old/empty', directory: true, kind: 'added', size: 0 },
  { path: 'new.txt', directory: false, kind: 'removed', size: 10 }
];
const points = ['manual','change','legacy','interval'].map((source, i) => ({
  source, createdAt: 1700000000000 - i * 1000, id: 8 - i, excluded: i === 3 ? 1 : 0,
  oversized: 0, entries: [{path:'file-'+i, kind:'modified', size:18, directory:false},...changes]
}));
const versions = points.slice(0,3).map((p,i)=>({...p, fileId:2, sizeBytes:1, deltaBytes:1,
  note:i===0?'previous note':null}));
window.callbacks = {};
const handlers = {};
let seq = 0;
window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {unregisterListener(){}};
window.__TAURI_INTERNALS__ = {
  metadata: {currentWindow:{label:'main'}, currentWebview:{label:'main'}},
  transformCallback: fn => {handlers[++seq]=fn; return seq;}, unregisterCallback() {},
  invoke: async (cmd, args) => {
    calls.push({cmd,args});
    switch(cmd) {
      case 'plugin:app|version': return '0.3.4';
      case 'get_global_settings': return {log_level:'info',close_to_tray:true,start_on_boot:false};
      case 'get_dedup_stats': return null;
      case 'storage_location': return {path:'synthetic/current',default:false};
      case 'preview_storage': return {source:'synthetic/current',target:args.chosen || 'synthetic/default',
        bytes:116065,free:220776288256,default:!args.chosen,id:'next',sourceId:'current',directoryId:'folder'};
      case 'storage_ready': return null;
      case 'sync_language': return 'system';
      case 'get_window_material': return 'none';
      case 'get_platform': return 'windows';
      case 'list_folders': return [{id:1, path:'synthetic/watched',displayName:'Fixture',
        config:{trigger:{type:'OnChange'},retention:{type:'KeepLast',count:10},ignoreGlobs:[]}}];
      case 'list_files': return [{id:2,folderId:1,relPath:'sample.txt',snapshotCount:3,lastSnapshotAt:1700000000000}];
      case 'plugin:event|listen': callbacks[args.event]=handlers[args.handler]; return args.handler;
      case 'list_snapshots': return structuredClone(versions);
      case 'trigger_manual_snapshot': {
        const row = {...versions[0], id:versions[0].id+1, note:args.note};
        versions.unshift(row);
        return structuredClone(row);
      }
      case 'set_snapshot_note': versions.find(v=>v.id===args.id).note=args.note; return;
      case 'preview_diff': return { is_binary:false, too_large:false, lines:[] };
      case 'folder_timeline': return {points:structuredClone(points),unavailable:1,
        files:[8,7,6].map((id,i)=>({id,fileId:2,path:'sample.txt',source:i?'change':'manual',
          createdAt:1699900000000,kind:'modified',size:10,available:true,note:null}))};
      case 'folder_history_diff': return { is_binary:false, too_large:false,
        lines:[{kind:'insert',content:'revision '+args.id,old_lineno:null,new_lineno:1}] };
      case 'plugin:dialog|open': return 'synthetic/empty';
      case 'preview_folder': return {destination:args.request.destination || 'synthetic/watched',
        token:'preview-'+args.request.pointId,changes,currentExcluded:0,currentUnavailable:false};
      case 'restore_folder': return args.confirmInPlace ? 'synthetic/rollback/originals' : null;
      case 'capture_folder':
        if (args.note === 'fault') throw 'note fault';
        if (points.length > 4) return null;
        points.unshift({...points[0],id:9,note:args.note});
        return 9;
      case 'set_folder_point_note': points.find(p=>p.id===args.pointId).note=args.note; return;
      default: return [];
    }
  }
};
"""


def serve(route):
    url = urlparse(route.request.url)
    if url.hostname != "fixture.invalid":
        return route.abort()
    path = DIST / ("index.html" if url.path.startswith(("/folder/", "/about", "/settings")) else url.path[1:])
    if path.is_file() and DIST in path.resolve().parents:
        return route.fulfill(path=path)
    return route.abort()


def run(page):
    errors = []
    page.on("pageerror", lambda exc: errors.append(str(exc)))
    page.route("**/*", serve)
    page.add_init_script(MOCK)
    page.goto("https://fixture.invalid/folder/1")
    versions = page.locator("[data-version]")
    expect(versions).to_have_count(3)
    for i, label in enumerate(["Manual", "Automatic", "Unknown source"]):
        expect(versions.nth(i)).to_contain_text(label)
        expect(versions.nth(i)).to_contain_text("Single file")
    dialog = page.get_by_role("dialog")
    expect(dialog).to_have_count(0)
    page.get_by_text("Edit note", exact=True).click()
    page.locator("textarea:visible").fill("edited before")
    page.locator("textarea:visible").press("Control+Enter")
    expect(versions.nth(0)).to_contain_text("edited before")
    save = page.get_by_role("button", name="Save a version now", exact=True)
    save.click()
    expect(dialog).to_have_count(1)
    expect(dialog).to_contain_text("sample.txt")
    dialog.locator("textarea").fill("cancelled")
    dialog.get_by_text("Cancel", exact=True).click()
    expect(dialog).to_have_count(0)
    assert not page.evaluate("calls.some(c=>c.cmd==='trigger_manual_snapshot')")
    save.click()
    expect(dialog.locator("textarea")).to_have_value("")
    dialog.locator("textarea").fill("  launch  ")
    if getenv("ZFTM_UI_EVIDENCE"):
        page.screenshot(path=Path(getenv("ZFTM_UI_EVIDENCE")) / "note-en.png")
    dialog.get_by_text("Create snapshot").click()
    expect(dialog).to_have_count(0)
    expect(versions.nth(0)).to_contain_text("launch")
    page.get_by_role("treeitem").first.click(button="right")
    page.get_by_role("menuitem", name="Save a version now").click()
    expect(dialog).to_have_count(1)
    dialog.get_by_text("Create snapshot").click()
    expect(dialog).to_have_count(0)
    expect(versions).to_have_count(5)
    expect(versions.nth(2)).to_contain_text("edited before")
    assert page.evaluate("calls.filter(c=>c.cmd==='trigger_manual_snapshot').map(c=>c.args)") == [
        dict(fileId=2, expectedPath="sample.txt", note="launch"), dict(fileId=2, expectedPath="sample.txt", note=None)]
    page.evaluate("callbacks['snapshot:created']({payload:{folder_id:1,file_id:2,snapshot_id:10}})")
    expect(dialog).to_have_count(0)
    page.locator('[data-value="timeline"]').click()
    rail = page.locator("[data-folder-rail]")
    nodes = rail.locator("[data-node]")
    expect(nodes).to_have_count(7)
    expect(rail.locator("select option")).to_have_count(2)
    slider = rail.get_by_role("slider")
    expect(slider).to_have_attribute("aria-orientation", "vertical")
    for i, label in enumerate(["Manual", "Automatic", "Unknown source", "Auto · scheduled"]):
        row = nodes.nth(6 - i)
        expect(row).not_to_contain_text(label)
        expect(row).to_have_accessible_name(re.compile(re.escape(label)))
        expect(row.locator("time")).to_have_text(re.compile(r"^\d{2}:\d{2}$"))
        expect(row).to_have_attribute("title", re.compile(r"\d{2}:\d{2}:\d{2}\.\d{3}"))
        expect(row).not_to_contain_text("Folder snapshot")
        if i == 3:
            expect(row).to_contain_text("Partial")
        expect(row.locator("svg")).to_have_count(2)
    expect(slider).to_have_value("6")
    expect(nodes.last).to_have_attribute("aria-current", "true")
    expect(page.get_by_text("1 damaged", exact=False)).to_be_visible()
    export = page.get_by_text("Preview export to empty folder", exact=True)
    expect(export).to_be_visible()
    export.click(trial=True, timeout=1000)
    if getenv("ZFTM_UI_EVIDENCE"):
        page.screenshot(path=Path(getenv("ZFTM_UI_EVIDENCE")) / "timeline-en.png")
    rail.locator("select").select_option(index=0)
    expect(slider).to_have_value("2")
    expect(export).to_have_count(0)
    expect(page.get_by_text("revision 8", exact=False)).to_be_visible()
    rail.hover()
    page.mouse.wheel(0, -1000)
    expect(slider).to_have_value("1")
    expect(page.get_by_text("revision 7", exact=False)).to_be_visible()
    box = slider.bounding_box()
    x = box["x"] + box["width"] / 2
    page.mouse.move(x, box["y"] + box["height"] - 6)
    page.mouse.down()
    page.mouse.move(x, box["y"] + 5, steps=12)
    page.mouse.up()
    expect(slider).to_have_value("0")
    rail.hover()
    for delta, idx in [(1000, 1), (100, 2), (100, 3), (100, 4), (-100, 3), (120, 4), (120, 5)]:
        page.mouse.wheel(0, delta)
        expect(nodes.nth(idx)).to_have_attribute("aria-current", "true")
        expect(page.locator("section").get_by_text("sample.txt" if idx < 3 else "file-" + str(6 - idx), exact=True).first).to_be_visible()
    assert not page.evaluate("calls.some(c=>['restore_folder','capture_folder','preview_folder','bulk_recover'].includes(c.cmd))")
    page.evaluate("window.lang='zh-CN';window.dispatchEvent(new Event('languagechange'))")
    expect(nodes.nth(5)).to_have_accessible_name(re.compile("自动"))
    expect(nodes.nth(5)).not_to_contain_text("自动")
    expect(page.locator('[aria-live="polite"] [role="status"]')).to_have_count(0)
    expect(nodes.nth(5)).not_to_contain_text("文件夹快照")
    expect(nodes.nth(5)).to_have_attribute("aria-current", "true")
    expect(nodes.nth(6)).to_have_accessible_name(re.compile("手动"))
    expect(nodes.nth(6)).not_to_contain_text("手动")
    expect(nodes.nth(4)).to_have_accessible_name(re.compile("来源未知"))
    page.get_by_text("预览原位恢复").click()
    expect(dialog.get_by_text("new.txt", exact=True)).to_be_visible()
    expect(dialog.get_by_text("old/empty/", exact=True)).to_be_visible()
    if getenv("ZFTM_UI_EVIDENCE"):
        page.screenshot(path=Path(getenv("ZFTM_UI_EVIDENCE")) / "preview-zh.png")
    confirm = dialog.get_by_text("确认原位替换")
    expect(confirm).to_be_disabled()
    dialog.get_by_text("取消", exact=True).click()
    expect(dialog).to_have_count(0)
    assert not page.evaluate("calls.some(c=>c.cmd==='restore_folder')")
    page.get_by_text("预览原位恢复").click()
    dialog.get_by_role("checkbox").check()
    confirm.click()
    expect(page.get_by_text("synthetic/rollback", exact=False)).to_be_visible()
    expect(dialog).to_have_count(0)
    nodes.nth(3).click()
    expect(page.get_by_text("预览原位恢复")).to_have_count(0)
    page.get_by_text("预览导出到空目录").click()
    expect(dialog).to_contain_text("synthetic/empty")
    dialog.get_by_text("确认导出副本").click()
    expect(dialog).to_have_count(0)
    calls = page.evaluate("calls.filter(c=>c.cmd==='restore_folder').map(c=>c.args)")
    assert calls == [
        dict(request=dict(folderId=1, pointId=7, destination=None), token="preview-7", confirmInPlace=True),
        dict(request=dict(folderId=1, pointId=5, destination="synthetic/empty"), token="preview-5", confirmInPlace=False)
    ], calls
    page.locator('[data-value="files"]').click()
    trigger = page.get_by_role("button", name="文件夹快照", exact=True)
    trigger.click()
    expect(dialog).to_have_count(1)
    dialog.locator("textarea").fill("取消")
    page.keyboard.press("Escape")
    expect(dialog).to_have_count(0)
    assert not page.evaluate("calls.some(c=>c.cmd==='capture_folder')")
    trigger.click()
    dialog.locator("textarea").fill("  目录备注  ")
    if getenv("ZFTM_UI_EVIDENCE"):
        page.screenshot(path=Path(getenv("ZFTM_UI_EVIDENCE")) / "note-zh.png")
    dialog.get_by_text("创建快照").click()
    expect(page.get_by_text("文件夹快照已保存。")).to_be_visible()
    page.locator('[data-value="timeline"]').click()
    expect(rail.locator('[aria-current=true]')).to_contain_text("目录备注")
    page.get_by_text("编辑备注", exact=True).click()
    page.locator("textarea:visible").fill("已编辑")
    page.locator("textarea:visible").press("Control+Enter")
    expect(rail.locator('[aria-current=true]')).to_contain_text("已编辑")
    expect(rail.locator('.history-point[data-active=true]')).to_contain_text("已编辑")
    page.locator('[data-value="files"]').click()
    trigger.click()
    dialog.get_by_text("创建快照").click()
    expect(page.get_by_text("备份范围内的路径和内容没有变化。")).to_be_visible()
    trigger.click()
    dialog.locator("textarea").fill("fault")
    dialog.get_by_text("创建快照").click()
    expect(page.get_by_role("alert")).to_contain_text("note fault")
    page.locator('[data-value="timeline"]').click()
    expect(rail.locator('[aria-current=true]')).to_contain_text("已编辑")
    assert page.evaluate("calls.filter(c=>c.cmd==='capture_folder').map(c=>c.args.note)") == ["目录备注", None, "fault"]
    assert not errors, errors
    print("PASS file and folder sources, wheel, language switch, preview, cancel, confirmation, export, dedup")
    print("PASS manual note prompts, context menu, blank, cancellation, automatic event, editing, failure")


def capture_selection(browser, timing):
    page = browser.new_page(viewport={"width": 900, "height": 600}, reduced_motion="reduce")
    page.route("**/*", serve)
    page.add_init_script(MOCK + """
        const invoke = __TAURI_INTERNALS__.invoke;
        const stamp = points[0].createdAt;
        window.publishPoint = () => {
          points.unshift({...points[0], id:10, createdAt:points[0].createdAt + 2, source:'change'});
          callbacks['folder:point']({payload:1});
        };
        __TAURI_INTERNALS__.invoke = async (cmd, args) => {
          if (cmd === 'capture_folder') await new Promise(resolve => window.finishCapture = resolve);
          const result = await invoke(cmd, args);
          if (cmd === 'folder_timeline' && window.holdRead) {
            window.holdRead = false;
            await new Promise(resolve => window.finishRead = resolve);
          }
          if (cmd === 'folder_timeline' && points.length > 4) {
            // A newer file event, then a tie across independent IDs and scopes.
            result.files[0].createdAt = stamp + 1;
            result.files[1].createdAt = stamp;
            result.files[1].id = 9;
          }
          return result;
        };
    """)
    page.goto("https://fixture.invalid/folder/1")
    timeline = page.locator('[data-value="timeline"]')
    rail = page.locator("[data-folder-rail]")
    active = rail.locator('[aria-current="true"]')
    if timing == "cold":
        page.evaluate("window.holdRead = true")
    else:
        timeline.click()
        expect(active).to_have_attribute("data-node", "folder-8")
        page.locator('[data-value="files"]').click()
    page.get_by_role("button", name="Folder snapshot", exact=True).click()
    dialog = page.get_by_role("dialog")
    dialog.locator("textarea").fill("  checkpoint  ")
    dialog.get_by_text("Create snapshot").click()
    page.wait_for_function("!!window.finishCapture")
    if timing == "cold":
        timeline.click()
        page.wait_for_function("!!window.finishRead")
    elif timing == "during":
        timeline.click()
        expect(active).to_have_attribute("data-node", "folder-8")
    page.evaluate("finishCapture()")
    expect(page.get_by_text("Folder snapshot saved.", exact=True)).to_be_visible()
    if timing == "cold":
        page.evaluate("finishRead()")
    elif timing == "after":
        timeline.click()
    expect(active).to_have_attribute("data-node", "folder-9")
    expect(active).to_contain_text("checkpoint")
    expect(rail.get_by_role("slider")).to_have_value("6")
    rail.locator('[data-node="file-9"]').click()
    expect(page.get_by_text("revision 9", exact=False)).to_be_visible()
    expect(page.get_by_text("Preview in place", exact=True)).to_have_count(0)
    expect(page.get_by_text("Preview export to empty folder", exact=True)).to_have_count(0)
    page.evaluate("publishPoint()")
    expect(rail.get_by_role("slider")).to_have_value("4")
    expect(active).to_have_attribute("data-node", "file-9")
    page.locator('[data-value="files"]').click()
    timeline.click()
    expect(active).to_have_attribute("data-node", "folder-10")
    page.close()
    print("PASS one-shot manual folder selection", timing)


def legacy_selection(browser):
    page = browser.new_page(viewport={"width": 900, "height": 600}, reduced_motion="reduce")
    page.route("**/*", serve)
    page.add_init_script(MOCK + """
        const invoke = __TAURI_INTERNALS__.invoke;
        __TAURI_INTERNALS__.invoke = async (cmd, args) => {
          const result = await invoke(cmd, args);
          if (cmd === 'list_files') result[0].note = 'long note '.repeat(400);
          if (cmd === 'folder_timeline') {
            result.points = [];
            result.unavailable = 0;
            result.files[0].createdAt += 86400000;
            result.files[0].kind = 'unchanged';
            result.files[1].available = false;
          }
          if (cmd === 'folder_history_diff' && args.id === 8) result.lines = [];
          return result;
        };
    """)
    page.goto("https://fixture.invalid/folder/1")
    page.get_by_role("button", name="Expand sidebar").click()
    disk = page.get_by_text("This version is the same as the file on disk.", exact=True)
    expect(disk).to_be_in_viewport(ratio=1)
    expect(page.get_by_text("Restore this version", exact=True)).to_be_in_viewport(ratio=1)
    expect(page.locator("[data-version]").first).to_be_in_viewport()
    page.get_by_role("button", name="Save a version now").click(trial=True)
    page.locator('[data-value="timeline"]').click()
    rail = page.locator("[data-folder-rail]")
    expect(page.get_by_text("no change", exact=True)).to_be_visible()
    expect(disk).to_have_count(0)
    rail.locator("select").select_option(index=0)
    expect(page.get_by_text("Backup data is missing", exact=False)).to_be_visible()
    expect(page.get_by_text("Preview in place", exact=True)).to_have_count(0)
    expect(page.get_by_text("Preview export to empty folder", exact=True)).to_have_count(0)
    rail.hover()
    page.mouse.wheel(0, -1000)
    expect(page.get_by_text("revision 6", exact=True)).to_be_visible()
    assert not page.evaluate("calls.some(c=>c.cmd==='folder_history_diff' && c.args.id===7)")
    page.close()
    print("PASS narrow file history, long notes, saved comparisons and unavailable file versions")


def settings_and_about(browser):
    for zh in [False, True]:
        page = browser.new_page(viewport={"width": 1200, "height": 1050}, reduced_motion="reduce")
        page.set_default_timeout(5000)
        errors = []
        page.on("pageerror", lambda exc: errors.append(str(exc)))
        page.route("**/*", serve)
        page.add_init_script(MOCK + ("window.lang='zh-CN';" if zh else ""))
        lang = "zh" if zh else "en"
        page.goto("https://fixture.invalid/about")
        expect(page).to_have_title("TimeFold")
        expect(page.get_by_role("heading", name="TimeFold", exact=True)).to_be_visible()
        expect(page.get_by_text("版本 0.3.4" if zh else "Version 0.3.4", exact=True)).to_be_visible()
        expect(page.locator("main")).not_to_contain_text(re.compile(r"试用版|Test build|\bbeta\b", re.I))
        expect(page.locator("main")).to_contain_text("GPL-3.0")
        for text in (["本版维护者 · KyanZhu", "原作者 · TheHolyOneZ"] if zh else
                     ["Fork maintainer · KyanZhu", "Original author · TheHolyOneZ"]):
            expect(page.get_by_text(text, exact=True)).to_be_visible()
        for label, path in [
            ("本版源代码" if zh else "Source code for this fork", "KyanZhu/TimeFold"),
            ("上游项目仓库" if zh else "Upstream repository", "TheHolyOneZ/ZFileTimeMachine"),
            ("TheHolyOneZ 的 GitHub 主页" if zh else "TheHolyOneZ on GitHub", "TheHolyOneZ"),
        ]:
            page.get_by_text(label, exact=True).click()
            assert page.evaluate("calls.filter(c=>c.cmd==='open_path').at(-1).args.path") == f"https://github.com/{path}"
        if getenv("ZFTM_UI_EVIDENCE"):
            page.screenshot(path=Path(getenv("ZFTM_UI_EVIDENCE")) / f"about-{lang}.png")
        page.goto("https://fixture.invalid/settings")
        page.locator("main nav").get_by_text("存储空间" if zh else "Storage", exact=True).click()
        expect(page.get_by_text("synthetic/current", exact=True)).to_be_visible()
        pick = page.get_by_role("button", name="迁移数据库" if zh else "Migrate database", exact=True)
        expect(page.get_by_role("button", name="选择已有数据库" if zh else "Select existing database", exact=True)).to_be_visible()
        pick.click()
        dialog = page.get_by_role("alertdialog")
        expect(dialog).to_contain_text("synthetic/empty")
        expect(dialog).to_contain_text("synthetic/current")
        expect(dialog).to_contain_text("0.12 MB")
        expect(dialog).to_contain_text("220.78 GB")
        if getenv("ZFTM_UI_EVIDENCE"):
            page.screenshot(path=Path(getenv("ZFTM_UI_EVIDENCE")) / f"storage-{lang}.png")
        dialog.get_by_text("取消" if zh else "Cancel", exact=True).click()
        expect(dialog).to_have_count(0)
        assert not page.evaluate("calls.some(c=>c.cmd==='migrate_storage')")
        if zh:
            page.get_by_text("迁回默认位置", exact=True).click()
            expect(dialog).to_contain_text("synthetic/default")
        else:
            pick.click()
        dialog.get_by_text("确认并重启" if zh else "Confirm and restart", exact=True).click()
        moves = page.evaluate("calls.filter(c=>c.cmd==='migrate_storage').map(c=>c.args.plan.target)")
        assert moves == ["synthetic/default" if zh else "synthetic/empty"], moves
        assert not errors, errors
        print("PASS", lang, "fork credits, settings, preview, cancel, queue", moves)
        page.close()


if __name__ == "__main__":
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True)
        try:
            run(browser.new_page(viewport={"width": 1000, "height": 690}, reduced_motion="reduce"))
            for timing in ["after", "during", "cold"]:
                capture_selection(browser, timing)
            legacy_selection(browser)
            settings_and_about(browser)
        finally:
            browser.close()
