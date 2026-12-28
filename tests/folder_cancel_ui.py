"""Offline dist/ fixture. No Windows dialog or real client. IPC races are controlled."""
import json
from os import getenv
from pathlib import Path
from playwright.sync_api import sync_playwright, expect
from folder_timeline_ui import MOCK, serve

IPC = r'''
const base = __TAURI_INTERNALS__.invoke;
window.jobs = new Map();
window.ended = [];
window.picks = [null, 'D:/Synthetic/Old', 'D:/Synthetic/Atlas'];
window.added = null;
window.pauseCount = 0;
window.confirms = 0;
window.old = null;
const row = name => ({name, relPath:name, size:128, protected:false, ignored:false, isDir:false});
__TAURI_INTERNALS__.invoke = async (cmd,a) => {
  if (cmd === 'plugin:dialog|open') return picks.shift() ?? null;
  if (cmd === 'begin_folder_request') {
    const id = 'job'+(++seq);
    jobs.set(id,'open');
    return id;
  }
  if (cmd === 'list_directory') {
    jobs.set(a.token,a.root);
    if (a.root.endsWith('Old')) return new Promise(ok=>window.old=()=>ok([row('stale.txt')]));
    return [row('Atlas.txt'), row('Outline.md')];
  }
  if (cmd === 'end_folder_request') {
    const job=jobs.get(a.token);
    if (!jobs.delete(a.token)) throw 'expired';
    if (a.cancel) ended.push(job);
    if (job === 'adding' && a.cancel) {
      await new Promise(ok=>window.drained=ok);
      if (race) return added = {...added,paused:true};
    }
    return null;
  }
  if (cmd === 'confirm_folder') {
    confirms++;
    jobs.set(a.token,'adding');
    const folder = {id:2,path:a.path,displayName:'Atlas',config:a.config,active:true,paused:false};
    if (race || !block) added=folder;
    if (block) await new Promise(ok=>window.finishAdd=ok);
    return folder;
  }
  if (cmd === 'list_folders') {
    const rows = await base(cmd,a);
    return added ? [...rows, added] : rows;
  }
  if (cmd === 'get_folder_scan_progress') return a.id===2 ?
    {status:added.paused?'paused':'pending',folder_id:2,scanned:0,total:0,succeeded:0,skipped:0,failed:0} : null;
  if (cmd === 'toggle_folder_pause') {
    pauseCount++;
    await new Promise(ok=>window.stopped=ok);
    return added={...added,paused:a.paused};
  }
  if (cmd === 'list_files' && a.folderId===2) return [];
  return base(cmd,a);
};
'''


def check(browser, lang, guide, block, race):
    messages = json.loads((Path(__file__).parents[1] / 'src/locales' / (lang+'.json')).read_text(encoding='utf-8'))
    page = browser.new_page(viewport={'width':1200,'height':800}, reduced_motion='reduce')
    page.set_default_timeout(5000)
    errors = []
    page.on('pageerror', lambda e: errors.append(str(e)))
    page.route('**/*', serve)
    init = 'window.lang='+json.dumps(lang)+';window.block='+json.dumps(block)+';window.race='+json.dumps(race)+';'
    if guide:
        init += "localStorage.removeItem('zftm:onboarding:seen');"
    page.add_init_script(MOCK+init+IPC)
    page.goto('https://fixture.invalid/folder/1')
    modal = page.get_by_role('dialog')

    def click(key, scope=modal):
        scope.get_by_role('button', name=messages[key], exact=True).click()

    def photo(stage):
        if getenv('ZFTM_UI_EVIDENCE') and lang=='zh-CN':
            page.screenshot(path=Path(getenv('ZFTM_UI_EVIDENCE')) / (('guide' if guide else 'sidebar')+'-'+stage+'.png'))

    if guide:
        click('showMeHowItWorks')
        click('setItUp')
        click('chooseAFolder')
        click('chooseAFolder')
        click('next')
    else:
        click('addFolder',page)
        expect(modal).to_have_count(0)
        click('addFolder',page)
    page.wait_for_function('!!window.old')
    expect(modal).to_contain_text(messages['readingFolder'])
    photo('reading')
    if guide:
        click('back')
        click('change')
        click('next')
    else:
        page.keyboard.press('Escape')
        expect(modal).to_have_count(0)
        click('addFolder',page)
    expect(modal.get_by_role('treeitem',name='Atlas.txt')).to_be_visible()
    page.evaluate('old()')
    expect(modal).not_to_contain_text('stale.txt')
    assert page.evaluate('ended.length===1 && ended[0].endsWith("Old") && confirms===0 && !added')
    click('startWatching')
    if block:
        page.wait_for_function('!!window.finishAdd')
        photo('confirm')
        click('cancel')
        page.wait_for_function('!!window.drained')
        page.keyboard.press('Escape')
        expect(modal).to_contain_text(messages['stoppingFolder'])
        photo('stopping')
        page.evaluate('drained()')
        expect(modal).to_have_count(0)
        page.evaluate('finishAdd()')
        assert page.evaluate('ended.length===2 && confirms===1 && jobs.size===0 && (race?added.paused:!added)')
        assert page.url.endswith('/folder/1')
    else:
        expect(page.get_by_text(messages['fileScanPending'],exact=True)).to_be_visible()
        photo('scan')
        click('pauseScan',page)
        page.wait_for_function('!!window.stopped')
        expect(page.get_by_text(messages['stoppingFolder'],exact=True)).to_be_visible()
        assert page.evaluate('!added.paused && pauseCount===1')
        page.evaluate('stopped()')
        expect(page.get_by_text(messages['fileScanPaused'],exact=True)).to_be_visible()
        assert page.evaluate('added.paused && added.active && jobs.size===0')
        photo('paused')
    assert not errors, errors
    assert not page.evaluate('calls.some(c=>["remove_folder","delete_trash"].includes(c.cmd))')
    print('PASS', lang, 'guide' if guide else 'sidebar', 'blocked' if block else 'pause', 'race' if race else '', flush=True)
    page.close()


if __name__ == '__main__':
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True)
        for language in ('zh-CN', 'en'):
            for onboarding in (False, True):
                for waiting, committed in [(True,False),(True,True),(False,False)]:
                    check(browser, language, onboarding, waiting, committed)
        browser.close()
