"""Run with Python Playwright + Chromium against dist/ after the frontend build."""
from playwright.sync_api import expect, sync_playwright
from folder_timeline_ui import MOCK, serve


SCAN = r"""
const baseInvoke = window.__TAURI_INTERNALS__.invoke;
const progress = new Set();
window.reads = [];
window.finished = false;
window.scan = scanned => {
  // Four candidates, one skipped by the size limit. Only list_files knows
  // which paths actually have versions.
  finished = scanned === 4;
  for (const id of progress) handlers[id]({payload:{folder_id:1, scanned, total:4}});
};
window.__TAURI_EVENT_PLUGIN_INTERNALS__.unregisterListener = (_, id) => progress.delete(id);
window.__TAURI_INTERNALS__.invoke = async (cmd, args) => {
  if (cmd === 'plugin:event|listen' && args.event === 'folder:scan-progress') {
    progress.add(args.handler);
    return args.handler;
  }
  if (cmd === 'list_folders') {
    const [first] = await baseInvoke(cmd, args);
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
    if scenario == "empty":
        # No progress event is emitted for an empty scan.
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


if __name__ == "__main__":
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True)
        for scenario in ("slow", "race", "away", "fast", "empty"):
            check(browser, scenario)
        browser.close()
