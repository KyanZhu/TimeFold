"""Run against dist/ after the frontend build with Python Playwright + Chromium.
No server, native client, existing browser profile or real paths are used.
"""
from pathlib import Path
from os import getenv
from urllib.parse import urlparse
from playwright.sync_api import sync_playwright, expect

DIST = Path(__file__).resolve().parents[1] / "dist"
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
window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {unregisterListener(){}};
window.__TAURI_INTERNALS__ = {
  metadata: {currentWindow:{label:'main'}, currentWebview:{label:'main'}},
  transformCallback: () => 1, unregisterCallback() {},
  invoke: async (cmd, args) => {
    calls.push({cmd,args});
    switch(cmd) {
      case 'sync_language': return 'system';
      case 'get_window_material': return 'none';
      case 'get_platform': return 'windows';
      case 'list_folders': return [{id:1, path:'synthetic/watched',displayName:'Fixture',
        config:{trigger:{type:'OnChange'},retention:{type:'KeepLast',count:10},ignoreGlobs:[]}}];
      case 'list_files': return [{id:2,folderId:1,relPath:'sample.txt',snapshotCount:3,lastSnapshotAt:1700000000000}];
      case 'list_snapshots': return points.slice(0,3).map(p=>({...p, fileId:2,sizeBytes:1,deltaBytes:1}));
      case 'preview_diff': return { is_binary:false, too_large:false, lines:[] };
      case 'folder_timeline': return {points,unavailable:1};
      case 'plugin:dialog|open': return 'synthetic/empty';
      case 'preview_folder': return {destination:args.request.destination || 'synthetic/watched',
        token:'preview-'+args.request.pointId,changes,currentExcluded:0,currentUnavailable:false};
      case 'restore_folder': return args.confirmInPlace ? 'synthetic/rollback/originals' : null;
      case 'capture_folder': return null;
      default: return [];
    }
  }
};
"""


def serve(route):
    url = urlparse(route.request.url)
    if url.hostname != "fixture.invalid":
        return route.abort()
    path = DIST / ("index.html" if url.path.startswith("/folder/") else url.path[1:])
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
    page.locator('[data-value="timeline"]').click()
    rail = page.locator("[data-folder-rail]")
    nodes = rail.get_by_role("button")
    expect(nodes).to_have_count(4)
    for i, label in enumerate(["Manual", "Automatic", "Unknown source", "Auto · scheduled"]):
        expect(nodes.nth(i)).to_contain_text(label)
        expect(nodes.nth(i)).to_contain_text("Whole folder" if i < 3 else "Filtered folder")
        expect(nodes.nth(i).locator("svg")).to_have_count(2)
    expect(page.get_by_text("1 damaged", exact=False)).to_be_visible()
    if getenv("ZFTM_UI_EVIDENCE"):
        page.screenshot(path=Path(getenv("ZFTM_UI_EVIDENCE")) / "timeline-en.png")
    rail.hover()
    for delta, idx in [(1000, 1), (100, 2), (100, 3), (100, 3), (-120, 2), (-120, 1)]:
        page.mouse.wheel(0, delta)
        expect(nodes.nth(idx)).to_have_attribute("aria-current", "true")
        expect(page.get_by_text("file-" + str(idx), exact=True)).to_be_visible()
    assert not page.evaluate("calls.some(c=>['restore_folder','capture_folder','preview_folder','bulk_recover'].includes(c.cmd))")
    page.evaluate("window.lang='zh-CN';window.dispatchEvent(new Event('languagechange'))")
    expect(nodes.nth(1)).to_contain_text("自动")
    expect(nodes.nth(1)).to_contain_text("整目录")
    expect(nodes.nth(1)).to_have_attribute("aria-current", "true")
    expect(nodes.nth(0)).to_contain_text("手动")
    expect(nodes.nth(2)).to_contain_text("来源未知")
    dialog = page.get_by_role("dialog")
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
    page.get_by_text("备份整目录", exact=True).click()
    expect(page.get_by_text("备份范围内的路径和内容没有变化。")).to_be_visible()
    assert not errors, errors
    print("PASS file and folder sources, wheel, language switch, preview, cancel, confirmation, export, dedup")


if __name__ == "__main__":
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True)
        try:
            run(browser.new_page(viewport={"width": 1000, "height": 690}, reduced_motion="reduce"))
        finally:
            browser.close()
