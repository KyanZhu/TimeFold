"""Run after the isolated frontend build. Mock IPC, never open Explorer."""
from os import getenv
from pathlib import Path
from playwright.sync_api import sync_playwright, expect
from folder_timeline_ui import MOCK, serve

STUB = r"""
const original = window.__TAURI_INTERNALS__.invoke;
let failOpen = true, failStop = true, failRead = true;
window.__TAURI_INTERNALS__.invoke = async (cmd, args) => {
  const result = await original(cmd, args);
  if (cmd === 'list_folders') {
    const active = !localStorage.getItem('stopped');
    const folder = {...result[0], active, paused:active && paused};
    return [folder, {...folder, id:3, active:true, paused:false, displayName:'Other'}];
  }
  if (cmd === 'list_files') return result.map(f => ({...f, currentHash:'old'}));
  if (cmd === 'list_snapshots') return result.map((s,i) => ({...s,contentHash:i?'other':'old'}));
  if (cmd === 'storage_location') {
    if (failRead) { failRead=false; throw 'unavailable'; }
    return {path:backup,default:!paused};
  }
  if (cmd === 'open_storage_location' && failOpen) { failOpen=false; throw 'open failed'; }
  if (cmd === 'remove_folder') {
    if (failStop) { failStop=false; throw 'write failed'; }
    localStorage.setItem('stopped','yes');
  }
  return result;
};
"""


def run(browser, zh):
    page = browser.new_page(viewport={"width": 840 if zh else 1160, "height": 610}, reduced_motion="reduce")
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.route("**/*", serve)
    backup = "synthetic/custom/历史 备份" if zh else "synthetic/default"
    page.add_init_script(MOCK + f"const backup='{backup}', paused={'true' if zh else 'false'};" +
                         ("window.lang='zh-CN';" if zh else "") + STUB)
    page.goto("https://fixture.invalid/folder/1")
    target = page.locator('[data-folder-id="1"]')
    archived = page.locator('[data-archive-id="1"]')
    dialog = page.get_by_role("alertdialog")
    stop = "取消监控文件夹" if zh else "Stop watching folder"
    confirm = dialog.get_by_role("button", name=stop, exact=True)

    def open_dialog():
        target.click(button="right")
        expect(page.get_by_role("menuitem", name="恢复监控" if zh else "Pause watching")).to_be_visible()
        page.get_by_role("menuitem", name=stop, exact=True).click()
        expect(dialog).to_contain_text("synthetic/watched")

    open_dialog()
    expect(confirm).to_be_disabled()
    dialog.get_by_role("button", name="重新读取位置" if zh else "Retry location").click()
    expect(dialog).to_contain_text(backup)
    for term in (["原文件", "备注", "手动清理", "请勿直接删除"] if zh else
                 ["Original files", "notes", "manual cleanup", "Do not delete"]):
        expect(dialog).to_contain_text(term)
    reveal = dialog.get_by_role("button", name="打开备份位置" if zh else "Open backup location")
    reveal.click()
    expect(dialog.get_by_role("alert")).to_contain_text("open failed")
    expect(target).to_be_visible()
    reveal.click()
    expect(dialog.get_by_role("alert")).to_have_count(0)
    if getenv("ZFTM_UI_EVIDENCE"):
        page.screenshot(path=Path(getenv("ZFTM_UI_EVIDENCE")) / f"stop-{'zh' if zh else 'en'}.png")
    dialog.get_by_role("button", name="取消" if zh else "Cancel", exact=True).click()
    expect(dialog).to_have_count(0)
    open_dialog()
    page.keyboard.press("Escape")
    expect(dialog).to_have_count(0)
    assert not page.evaluate("calls.some(c=>['remove_folder','toggle_folder_pause','add_folder'].includes(c.cmd))")
    assert page.evaluate("calls.filter(c=>c.cmd==='open_storage_location').length") == 2
    open_dialog()
    confirm.click()
    expect(dialog.get_by_role("alert")).to_contain_text("write failed")
    expect(target).to_be_visible()
    confirm.click()
    expect(dialog).to_have_count(0)
    expect(target).to_have_count(0)
    expect(archived).to_be_visible()
    expect(page.locator('[data-folder-id="3"]')).to_be_visible()
    assert page.evaluate("calls.filter(c=>c.cmd==='remove_folder').map(c=>c.args.id)") == [1, 1]
    page.reload()
    expect(archived).to_be_visible()
    page.locator('[data-folder-id="3"]').click()
    archived.click()
    expect(page.get_by_text("已取消监控" if zh else "Unmonitored", exact=True)).to_be_visible()
    for name in (["立即保存版本", "文件夹快照", "恢复监控", "暂停监控"] if zh else
                 ["Save a version now", "Folder snapshot", "Resume watching", "Pause watching"]):
        expect(page.get_by_role("button", name=name, exact=True)).to_have_count(0)
    version = page.locator("[data-version]").first
    expect(version).to_contain_text("previous note")
    version.click()
    expect(page.get_by_role("button", name="恢复此版本" if zh else "Restore this version")).to_be_enabled()
    page.get_by_role("treeitem").first.click(button="right")
    expect(page.get_by_role("menuitem")).to_have_count(1)
    page.keyboard.press("Escape")
    page.locator('[data-value="timeline"]').click()
    expect(page.locator('[data-folder-rail]')).to_be_visible()
    if getenv("ZFTM_UI_EVIDENCE"):
        page.screenshot(path=Path(getenv("ZFTM_UI_EVIDENCE")) / f"archive-{'zh' if zh else 'en'}.png")
    page.get_by_role("button", name="恢复文件" if zh else "Recover files", exact=True).click()
    expect(page).to_have_url("https://fixture.invalid/folder/1/recover")
    expect(page.locator("main")).to_contain_text("synthetic/watched")
    page.get_by_role("link", name="概览" if zh else "Overview", exact=True).click()
    expect(page.locator("main")).not_to_contain_text("Fixture")
    card = page.locator("main [role=link]").filter(has_text="Other")
    card.click(button="right")
    page.get_by_role("menuitem", name=stop, exact=True).click()
    expect(dialog).to_contain_text("Other")
    page.keyboard.press("Escape")
    expect(dialog).to_have_count(0)
    assert not errors, errors
    print("PASS", "zh" if zh else "en", backup, "open failure/retry, cancel, stop failure/retry, archived history and recovery")
    page.close()


if __name__ == "__main__":
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True)
        try:
            run(browser, False)
            run(browser, True)
        finally:
            browser.close()
