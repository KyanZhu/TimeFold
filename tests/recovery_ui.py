"""Synthetic IPC and isolated headless Chromium. Run against the frontend dist/."""
from playwright.sync_api import expect, sync_playwright
from storage_ui import MOCK, STORAGE, serve, screenshot

RECOVERY = r"""
const previous = window.__TAURI_INTERNALS__.invoke;
window.__TAURI_INTERNALS__.invoke = async (cmd, args) => {
  const value = await previous(cmd, args);
  if (cmd === 'preview_library' && window.locked) throw 'storageLocked';
  if (cmd === 'preview_library' && !window.healthy) return {
    token:'review', source:'D:\\TimeFold\\data', issues:[],
    isolation:window.isolate?'storageWalIndexAbsent':null,
    folders:['Research','Design','Drafts'].map((name,i)=>({
      id:i+1,name,path:'D:\\Projects\\'+name,archived:i===1,
      scanComplete:i<2, complete:!window.isolate && i<2,
      points:[i+1], versions:i===2?[5]:[2*i+1,2*i+2],
      issues:i===2?[{kind:'missing',id:6,detail:'notes.md'}]:[],
    }))
  };
  if (cmd === 'preview_recovery') return {
    token:'confirm',library:{path:window.isolate?'E:\\Safe\\TimeFold-evidence-example':'E:\\Safe\\TimeFold-recovered-example'},
    ids:args.ids,bytes:11500000,free:window.full?12000000:19300000000,
  };
  if (cmd === 'recover_library') return {selection:window.isolate ? null :
    {source,target:{path:'E:\\Safe\\TimeFold-recovered-example'},recovery:true,conflict:{},versions:5,points:3,notes:2,folders:3,watching:0,latest:null}};
  return value;
};
"""


def verify(browser, zh):
    page = browser.new_page(viewport={"width": 900, "height": 830}, reduced_motion="reduce")
    errors = []
    page.on("pageerror", lambda exc: errors.append(str(exc)))
    page.set_default_timeout(5000)
    page.route("**/*", serve)
    storage = STORAGE.replace("const target =", "const target = window.target =")
    page.add_init_script(MOCK + storage + RECOVERY + ("window.lang='zh-CN';" if zh else ""))
    page.goto("https://fixture.invalid/index.html?absent")
    lang = "zh" if zh else "en"
    page.evaluate("window.fail='storageLocked'")
    page.get_by_role("button", name="选择已有数据库" if zh else "Select existing database").click()
    expect(page.get_by_text("系统托盘" if zh else "system tray", exact=False)).to_be_visible()
    expect(page.get_by_role("textbox")).to_have_value("storageWalIndexAbsent TFW1 w=16512 s=-1 p=4096 i=-1 f=4 c=4 b=0")
    screenshot(page, f"recovery-first-{lang}")
    dialog = page.get_by_role("alertdialog")
    page.evaluate("window.fail=null")
    diagnose = page.get_by_role("button", name="选择已有数据库" if zh else "Select existing database")
    expect(diagnose).to_have_count(1)
    expect(page.get_by_role("button",name="只读诊断" if zh else "Diagnose")).to_have_count(0)
    cancel = dialog.get_by_role("button", name="取消" if zh else "Cancel", exact=True)
    next_step = dialog.get_by_role("button", name="选择保存位置并预览" if zh else "Choose destination and preview")
    confirm = dialog.get_by_role("button", name="确认创建新库" if zh else "Create verified library")
    diagnose.click()
    expect(dialog.get_by_role("radio")).to_have_count(3)
    expect(cancel).to_be_in_viewport()
    expect(dialog.get_by_role("radio").first).to_be_checked()
    screenshot(page, f"recovery-options-{lang}")
    cancel.click()
    expect(dialog).to_have_count(0)
    assert not page.evaluate("calls.some(c=>['preview_recovery','recover_library','select_library'].includes(c.cmd))")
    for mode, ids in [(0, [1, 2, 3]), (1, [1, 2]), (2, [3])]:
        diagnose.click()
        dialog.get_by_role("radio").nth(mode).check()
        if mode == 2:
            expect(next_step).to_be_disabled()
            dialog.get_by_role("checkbox").nth(2).check()
            dialog.get_by_text("查看 1 条原因" if zh else "Review 1", exact=False).click()
            expect(dialog).to_contain_text("notes.md")
            screenshot(page, f"recovery-manual-{lang}")
        next_step.click()
        expect(confirm).to_be_visible()
        assert page.evaluate("calls.filter(c=>c.cmd==='preview_recovery').at(-1).args.ids") == ids
        expect(dialog).to_contain_text("TimeFold-recovered-example")
        if mode == 1:
            screenshot(page, f"recovery-confirm-{lang}")
        confirm.click()
        expect(dialog).to_contain_text("已校验，尚未切换" if zh else "no switch yet")
        assert not page.evaluate("calls.some(c=>c.cmd==='select_library')")
        screenshot(page, f"recovery-result-{mode}-{lang}")
        dialog.get_by_role("button", name="关闭" if zh else "Close", exact=True).click()
    page.evaluate("window.full=true")
    diagnose.click()
    next_step.click()
    expect(confirm).to_be_disabled()
    cancel.click()
    page.evaluate("window.full=false;window.isolate=true")
    diagnose.click()
    expect(dialog.get_by_role("radio").nth(1)).to_be_disabled()
    expect(dialog).to_contain_text("历史完整性未知" if zh else "History integrity unknown")
    next_step.click()
    dialog.get_by_role("button", name="确认抢救到隔离目录" if zh else "Export isolated evidence").click()
    expect(dialog).to_contain_text("无法启用为数据库" if zh else "cannot be opened as a database")
    expect(dialog.get_by_role("button")).to_have_count(1)
    screenshot(page, f"recovery-evidence-{lang}")
    assert not page.evaluate("calls.some(c=>c.cmd==='select_library')")
    page.goto("https://fixture.invalid/settings")
    page.locator("main nav").get_by_text("存储空间" if zh else "Storage", exact=True).click()
    pick = page.get_by_role("button", name="选择已有数据库" if zh else "Select existing database")
    alert = page.get_by_role("alert")
    page.evaluate("window.fail='storageEvidenceOnly'")
    pick.click()
    expect(alert).to_contain_text("隔离导出" if zh else "isolated export")
    page.evaluate("window.fail=null;window.healthy=true")
    for path in ["E:/offline","E:/offline/data"]:
        page.evaluate("p=>window.pick=target.path=p",path)
        pick.click()
        expect(dialog.get_by_role("radio")).to_have_count(0)
        expect(dialog).to_contain_text(path)
        cancel.click()
    page.evaluate("window.healthy=false;window.locked=true")
    pick.click()
    expect(alert).to_have_count(1)
    expect(alert).to_contain_text("系统托盘" if zh else "system tray")
    page.evaluate("window.locked=false")
    pick.click()
    expect(dialog.get_by_role("radio")).to_have_count(3)
    assert page.evaluate("calls.filter(c=>c.cmd==='preview_library').at(-1).args.chosen") == "E:/offline/data"
    assert not page.evaluate("calls.some(c=>c.cmd==='diagnose_library')")
    cancel.click()
    expect(alert).to_have_count(0)
    assert not page.evaluate("calls.some(c=>['select_library','recover_library'].includes(c.cmd))")
    assert not errors, errors
    page.close()
    print("PASS", lang, "first diagnostic, cancel, all, complete, manual, space, evidence")


if __name__ == "__main__":
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True)
        try:
            for zh in [False, True]:
                verify(browser, zh)
        finally:
            browser.close()
