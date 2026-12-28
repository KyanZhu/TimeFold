"""Run against dist/ with Python Playwright, synthetic Tauri IPC and no profile."""
from os import getenv
from pathlib import Path
from playwright.sync_api import expect, sync_playwright
from folder_timeline_ui import MOCK, serve

STORAGE = r"""
window.mode = location.search.slice(1);
if (window.mode === 'fresh') localStorage.removeItem('zftm:onboarding:seen');
const invoke = window.__TAURI_INTERNALS__.invoke;
const source = {path:'D:\\Fixture\\Current', id:'current', default:false};
const target = {path:'E:\\TimeFold\\历史 2026', id:'archive', default:false};
window.pick = window.libraryRoot = target.path;
window.__TAURI_INTERNALS__.invoke = async (cmd,args) => {
  const value = await invoke(cmd,args);
  switch(cmd) {
    case 'storage_location': return source;
    case 'plugin:dialog|open': return window.pick;
    case 'preview_storage': throw 'storageLocationLost';
    case 'preview_library':
      if (args.chosen !== target.path) throw 'Missing db.sqlite';
      if (window.fail) throw window.fail;
      return {source, target, versions:3, points:3, notes:7, folders:2, watching:1,
        wal:window.wal ? {copy:{path:'E:\\TimeFold\\TimeFold-recovered-example'},bytes:12345678} : undefined,
        latest:1798372800000, recovery:['offline','conflict'].includes(window.mode),
        conflict:window.mode==='conflict' ? {generations:[2,2]} : undefined, digest:'approved', identity:['original']};
    case 'storage_ready':
      if (window.mode === 'invalid') throw 'storageRecordsInvalid';
      if (window.mode === 'lost') throw 'storageLocationLost';
      if (window.mode === 'blank') throw 'storageWalIndexBlank|TFW1 w=16512 s=32768 p=4096 i=-1 f=4 c=4 b=0';
      if (window.mode === 'absent') throw 'storageWalIndexAbsent|TFW1 w=16512 s=-1 p=4096 i=-1 f=4 c=4 b=0';
      if (window.mode === 'conflict') throw 'storageConflict:\nD:\\TimeFold\\data\nD:\\Fixture\\ZFileTimeMachine\\data';
      if (window.mode === 'offline') throw source.path + ' (offline)';
      if (window.mode === 'success') return {source:source.path,target:target.path,selection:true,error:null};
      return null;
    default: return value;
  }
};
"""


def screenshot(page, name):
    if getenv("ZFTM_UI_EVIDENCE"):
        page.screenshot(path=Path(getenv("ZFTM_UI_EVIDENCE")) / f"{name}.png")


def verify(browser, zh):
    lang = "zh" if zh else "en"
    page = browser.new_page(viewport={"width": 900, "height": 600}, reduced_motion="reduce")
    page.set_default_timeout(5000)
    errors = []
    page.on("pageerror", lambda exc: errors.append(str(exc)))
    page.route("**/*", serve)
    page.add_init_script(MOCK + STORAGE + ("window.lang='zh-CN';" if zh else ""))
    pick = page.get_by_role("button", name="选择已有数据库" if zh else "Select existing database")
    quit_button = page.get_by_role("button", name="退出" if zh else "Quit", exact=True)

    def check_failure(can_select=True):
        expect(quit_button).to_be_enabled()
        expect(pick).to_have_count(int(can_select))
        if can_select:
            expect(pick).to_be_enabled()
        expect(page.get_by_text("存储设置（只读）" if zh else "Storage settings (read-only)")).to_have_count(0)
        assert not page.evaluate("calls.some(c=>['storage_paths','select_library','migrate_storage','list_folders','get_global_settings'].includes(c.cmd))")

    page.goto("https://fixture.invalid/index.html?invalid")
    expect(page.get_by_role("alert")).to_contain_text("库内管理记录" if zh else "Library records")
    check_failure(False)
    expect(page.get_by_role("button")).to_have_count(1)
    quit_button.click()
    assert page.evaluate("calls.filter(c=>c.cmd==='storage_quit').length") == 1
    page.goto("https://fixture.invalid/index.html?lost")
    expect(page.get_by_role("alert")).to_contain_text("上次使用的库" if zh else "last library")
    check_failure()
    page.goto("https://fixture.invalid/index.html?fresh")
    expect(page.get_by_role("dialog")).to_be_visible()
    assert not page.evaluate("calls.some(c=>['preview_library','storage_paths','select_library','plugin:dialog|open'].includes(c.cmd))")
    screenshot(page, f"first-start-{lang}")
    page.goto("https://fixture.invalid/settings")
    expect(page.get_by_role("dialog")).to_have_count(0)
    page.locator("main nav").get_by_text("存储空间" if zh else "Storage", exact=True).click()
    expect(pick).to_be_in_viewport()
    expect(page.get_by_role("button", name="迁移数据库" if zh else "Migrate database")).to_be_in_viewport()
    screenshot(page, f"settings-{lang}")
    page.evaluate("window.pick=null")
    pick.click()
    expect(pick).to_be_enabled()
    assert not page.evaluate("calls.some(c=>c.cmd==='preview_library')")
    page.evaluate("window.pick='wrong'")
    pick.click()
    expect(page.get_by_role("alert")).to_contain_text("Missing db.sqlite")
    move = page.get_by_role("button", name="迁移数据库" if zh else "Migrate database")
    move.click()
    expect(page.get_by_role("alert")).to_have_count(1)
    expect(page.get_by_role("alert")).to_contain_text("上次使用的库" if zh else "last library")
    page.evaluate("window.pick=null")
    pick.click()
    expect(page.get_by_role("alert")).to_have_count(0)
    page.evaluate("window.pick=window.libraryRoot")
    pick.click()
    dialog = page.get_by_role("alertdialog")
    expect(dialog).to_contain_text("历史 2026")
    expect(dialog).to_contain_text("7 条备注" if zh else "7 notes")
    cancel = dialog.get_by_role("button", name="取消" if zh else "Cancel")
    confirm = dialog.get_by_role("button", name="确认切换并重启" if zh else "Switch and restart")
    expect(cancel).to_be_focused()
    expect(confirm).to_be_in_viewport()
    screenshot(page, f"confirm-{lang}")
    cancel.click()
    expect(dialog).to_have_count(0)
    assert not page.evaluate("calls.some(c=>['select_library','migrate_storage'].includes(c.cmd))")
    expect(page.get_by_role("button", name="预览旧版备份库" if zh else "Preview previous library")).to_have_count(0)
    expect(pick).to_have_count(1)
    assert not page.evaluate("calls.some(c=>c.cmd==='storage_paths')")
    pick.click()
    confirm.click()
    assert page.evaluate("calls.filter(c=>c.cmd==='select_library').map(c=>c.args.plan.digest)") == ["approved"]
    assert not page.evaluate("calls.some(c=>c.cmd==='migrate_storage')")
    page.set_viewport_size({"width": 650, "height": 480})
    for mode, reason in [
        ("blank", "SHM 索引为空" if zh else "The SHM index is empty"),
        ("absent", "缺少配套的 SHM" if zh else "no matching SHM index"),
    ]:
        page.goto("https://fixture.invalid/index.html?" + mode)
        expect(page.get_by_text(reason, exact=False)).to_be_visible()
        check_failure()
        expect(page.get_by_text("临时副本中合并 4 帧" if zh else "applied 4 WAL frames", exact=False)).to_be_visible()
        expect(page.get_by_role("button", name="复制诊断码" if zh else "Copy diagnostic code")).to_be_visible()
        assert not page.evaluate("calls.some(c=>['select_library','preview_library','storage_paths','list_folders','migrate_storage'].includes(c.cmd))")
        screenshot(page, f"{mode}-{lang}")
    for mode in ["success", "offline", "conflict"]:
        page.goto("https://fixture.invalid/settings?" + mode)
        if mode == "success":
            expect(page.get_by_role("status")).to_contain_text("历史 2026")
            screenshot(page, f"result-{lang}")
        else:
            check_failure()
            if mode == "conflict":
                expect(page.get_by_text("ZFileTimeMachine", exact=False)).to_have_count(0)
            screenshot(page, f"{mode}-{lang}")
            pick.click()
            expect(confirm).to_be_in_viewport()
            if mode == "conflict":
                expect(dialog).not_to_contain_text("离线" if zh else "offline")
                expect(dialog).to_contain_text("历史 2026")
                expect(dialog).to_contain_text("7 条备注" if zh else "7 notes")
                cancel.click()
                expect(dialog).to_have_count(0)
                assert not page.evaluate("calls.some(c=>c.cmd==='select_library')")
                page.evaluate("window.fail='storageLocked'")
                pick.click()
                expect(page.get_by_text("系统托盘" if zh else "system tray", exact=False)).to_be_visible()
                diagnostic = "storageWalCurrentTail|TFW1 w=527392 s=32768 p=4096 i=2 f=2 c=2 b=0"
                page.evaluate("""error => {
                    window.fail = error;
                    Object.defineProperty(navigator, 'clipboard', {
                      configurable: true, value: {writeText: async value => { window.copiedCode = value; }}
                    });
                }""", diagnostic)
                pick.click()
                expect(page.get_by_text("本轮 WAL 日志帧" if zh else "current WAL", exact=False)).to_be_visible()
                page.get_by_role("button", name="复制诊断码" if zh else "Copy diagnostic code").click()
                assert page.evaluate("window.copiedCode") == diagnostic.replace("|", " ")
                assert not page.evaluate("calls.some(c=>c.cmd==='select_library')")
                page.evaluate("window.fail=null; window.wal=true; window.pick=window.libraryRoot")
                pick.click()
                page.evaluate("window.pick=window.libraryRoot")
                expect(dialog).to_contain_text("TimeFold-recovered-example")
                expect(dialog).to_contain_text("13 MB")
                expect(dialog).to_contain_text("保留原库及日志" if zh else "logs stay intact")
                recover = dialog.get_by_role("button", name="确认创建副本并重启" if zh else "Create copy and restart")
                expect(recover).to_be_in_viewport()
                cancel.click()
                assert not page.evaluate("calls.some(c=>c.cmd==='select_library')")
                pick.click()
                recover.click()
                assert page.evaluate("calls.find(c=>c.cmd==='select_library').args.plan.wal.copy.path.endsWith('TimeFold-recovered-example')")
                assert page.evaluate("calls.filter(c=>c.cmd==='select_library').map(c=>c.args.plan.conflict.generations)") == [[2, 2]]
            else:
                expect(dialog).to_contain_text("历史 2026")
    assert not errors, errors
    page.close()
    print("PASS", lang, "onboarding, settings, single picker, cancel, invalid, confirm, active path, blank and absent SHM, startup safeguards, conflict")


if __name__ == "__main__":
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True)
        try:
            for zh in [False, True]:
                verify(browser, zh)
        finally:
            browser.close()
