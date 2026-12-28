"""Controlled IPC races against dist/. No scan-completion event or reload."""
from os import getenv
from pathlib import Path
from playwright.sync_api import sync_playwright, expect
from folder_timeline_ui import MOCK, serve

STUB = r"""
const original = __TAURI_INTERNALS__.invoke;
window.reads = [];
let stopped = false, readded = false, failStop = true, folder;
const batch = Array.from({length:38}, (_,i) => ({
  id:i+1, fileId:i+1, path:'sample-'+i+'.txt', source:'first-scan',
  createdAt:1700000000000+i, size:12, kind:'added', available:true, note:null
}));
__TAURI_INTERNALS__.invoke = async (cmd,args) => {
  const raw = await original(cmd,args);
  if (cmd === 'list_folders') {
    folder = {...raw[0],active:!stopped};
    return [folder,
      {...raw[0],id:2,path:'synthetic/other',displayName:'Other',active:true},
      {...raw[0],id:3,path:'synthetic/archive',displayName:'Archive',active:false}];
  }
  if (cmd === 'remove_folder') {
    if (failStop) {failStop=false; throw 'write failed';}
    stopped=true;
    return;
  }
  if (cmd === 'plugin:dialog|open') return folder.path;
  if (cmd === 'confirm_folder') {
    stopped=false;
    readded=true;
    return {...folder,active:true};
  }
  if (cmd === 'list_files' || cmd === 'folder_timeline') {
    const rows = batch.slice(0,readded ? 38 : stopped ? 37 : 11);
    reads.push([cmd,args.folderId,rows.length]);
    if (cmd === pending && rows.length === 11) await new Promise(ok => window.release=ok);
    return cmd === 'list_files'
      ? rows.map(f => ({id:f.fileId,folderId:1,relPath:f.path,snapshotCount:1}))
      : {points:[],files:rows,unavailable:0,initial:{pointId:null,fileIds:rows.map(f=>f.id)}};
  }
  return raw;
};
"""


def check_history(page, count):
    expect(page.locator('[data-value=files]')).to_have_text(f"Files{count}")
    paths = page.locator("section:has([data-folder-rail]) button bdi")
    slider = page.locator("[data-folder-rail] input[type=range]")
    expect(page.locator("[data-folder-rail]")).to_be_visible()
    if slider.count() and slider.is_enabled():
        # The rail is virtualized. The newest version lists all known paths.
        expect(slider).to_have_attribute("max", str(count - 1))
        slider.fill("0")
    else:
        # A grouped interrupted scan has one node and no complete folder point.
        expect(page.locator("[data-node]")).to_have_count(1)
        summary = page.locator("details:not([open]) summary")
        if summary.count():
            summary.click()
    expect(paths).to_have_count(count)
    actual = paths.all_text_contents()
    assert set(actual) == {f"sample-{i}.txt" for i in range(count)}
    print("verified", len(actual), "paths", actual, flush=True)


def run(browser, pending, readd):
    page = browser.new_page(viewport={"width":1200,"height":830}, reduced_motion="reduce")
    page.set_default_timeout(5000)
    page.route("**/*", serve)
    page.add_init_script(MOCK + f"const pending='{pending}';" + STUB)
    page.goto("https://fixture.invalid/folder/1")
    page.locator('[data-value=timeline]').click()
    page.wait_for_function("window.release && reads.length === 2")
    target = page.locator('[data-folder-id="1"]')
    archived = page.locator('[data-archive-id="1"]')
    dialog = page.get_by_role("alertdialog")
    stop = "Stop watching folder"
    confirm = dialog.get_by_role("button", name=stop, exact=True)

    def open_dialog():
        target.click(button="right")
        page.get_by_role("menuitem", name=stop, exact=True).click()

    print(pending, "readd", readd, flush=True)
    open_dialog()
    dialog.get_by_role("button", name="Cancel", exact=True).click()
    expect(dialog).to_have_count(0)
    assert not page.evaluate("calls.some(c=>c.cmd==='remove_folder')")
    open_dialog()
    confirm.click()
    expect(dialog.get_by_role("alert")).to_contain_text("write failed")
    expect(target).to_be_visible()
    assert len(page.evaluate("reads")) == 2
    confirm.click()
    expect(archived).to_be_visible()
    expect(target).to_have_count(0)
    expect(page.locator('[data-folder-id="2"]')).to_be_visible()
    expect(page.locator('[data-value=files]')).to_have_text("Files37")
    page.wait_for_function("reads.some(r => r[0]==='folder_timeline' && r[2]===37)")
    if readd:
        page.get_by_role("button", name="Add folder", exact=True).click()
        page.get_by_role("button", name="Start watching", exact=True).click()
        expect(target).to_be_visible()
        expect(archived).to_have_count(0)
        page.locator('[data-value=timeline]').click()
        expect(page.locator('[data-value=files]')).to_have_text("Files38")
    page.evaluate("release()")
    page.evaluate("new Promise(done=>requestAnimationFrame(()=>requestAnimationFrame(()=>done(true))))")
    check_history(page, 38 if readd else 37)
    expect(target if readd else archived).to_be_visible()
    expect(page.locator('[data-folder-id="2"]')).to_be_visible()
    expect(page.locator('[data-archive-id="3"]')).to_be_visible()
    reads = page.evaluate("reads")
    print(reads, flush=True)
    assert all(row[1] == 1 for row in reads)
    for cmd in ("list_files", "folder_timeline"):
        assert [row[2] for row in reads if row[0] == cmd] == ([11,37,38] if readd else [11,37])
    assert not page.evaluate("calls.some(c=>c.cmd==='capture_folder')")
    if getenv("ZFTM_UI_EVIDENCE"):
        page.screenshot(path=Path(getenv("ZFTM_UI_EVIDENCE")) / f"refresh-{pending}-{readd}.png")
    page.close()


if __name__ == "__main__":
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True)
        for readd in (False, True):
            for pending in ("list_files", "folder_timeline"):
                run(browser, pending, readd)
        browser.close()
