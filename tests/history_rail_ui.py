"""Run with the same isolated Chromium fixture as folder_timeline_ui.py."""
from os import getenv
from pathlib import Path
from folder_timeline_ui import MOCK, serve, sync_playwright, expect

SETUP = MOCK + r"""
window.lang = 'zh-CN';
const invoke = __TAURI_INTERNALS__.invoke;
const day = 86400000;
const start = new Date(2026, 11, 25, 16, 17, 1, 132).getTime();
const files = Array.from({length: 57}, (_, i) => ({
  id: 100+i, fileId: 100+i, path:'synthetic/' + (i===1?'long/'.repeat(40):'') + 'item-'+i+'.txt',
  source:'initial', createdAt:start + i, size:10, available:i!==3, kind:'added', note:null
}));
const initial = {pointId: 1, fileIds:files.map(f=>f.id)};
const manifest = {id:1, source:'initial', createdAt:start+25, excluded:0, oversized:0,
  entries:files.map(f=>({path:f.path, size:f.size, kind:'added', directory:false}))};
window.data = {initial, files, points:[manifest], unavailable:0};
window.multi = () => {
  files.unshift({...files[0], id:201, path:'nested/later.txt', source:'change', createdAt:start+day*2},
    {...files[0], id:202, source:'manual', path:'nested\\manual.txt', note:'version note', createdAt:start+day+1});
  data.points.unshift(...[5,4,3,2].map(id=>({...manifest,id,createdAt:start+(id===5?2*day+1:day),
    note:'point '+id,source:id%2?'manual':'change', entries:[manifest.entries[id]]})));
};
window.refresh = () => callbacks['folder:point']({payload:1});
window.sameMinute = () => {
  data.initial = null;
  data.files = [];
  data.points = [null, '  ', 'Draft v2'].map((note, i) => ({
    ...manifest, id: 3 - i, note, createdAt: new Date(2026, 11, 27, 6, 3, 59, 985 + i).getTime()
  }));
  refresh();
};
window.dense = () => {
  data.points=Array.from({length:300},(_,i)=>({...manifest, source:'manual',
    id:800-i, note:'dense '+(800-i), entries:[manifest.entries[0]]}));
  data.files=Array.from({length:45},(_,i)=>({...manifest.entries[0],source:'change',
    createdAt:start-day*(i+1), id:900+i, fileId:900+i, available:true}));
  data.initial=null;
  refresh();
};
__TAURI_INTERNALS__.invoke = async (cmd,args) => {
  if (cmd==='set_snapshot_note' && args.id>=100) {
    files.find(f=>f.id===args.id).note=args.note;
    return;
  }
  const result = await invoke(cmd,args);
  if (cmd==='folder_timeline') return structuredClone(data);
  return result;
};
"""


def screenshot(page, name):
    if getenv('ZFTM_UI_EVIDENCE'):
        page.evaluate("document.fonts.ready")
        page.screenshot(path=Path(getenv('ZFTM_UI_EVIDENCE')) / (name+'.png'))


def click_mark(page, target):
    expect(target).to_be_in_viewport(ratio=1)
    box = target.bounding_box()
    x, y = box['x'] + box['width']/2, box['y'] + box['height']/2
    page.mouse.move(x, y)
    page.mouse.click(x, y)


def exercise(browser, theme, before):
    page = browser.new_page(viewport={"width": 900, "height": 600}, reduced_motion="reduce",
                            color_scheme=theme, timezone_id="Europe/Berlin")
    page.set_default_timeout(4000)
    errors = []
    page.on("pageerror", lambda exc: errors.append(str(exc)))
    page.route("**/*", serve)
    page.add_init_script(SETUP + f"localStorage.setItem('zftm-theme','{theme}');")
    page.goto("https://fixture.invalid/folder/1")
    page.locator('[data-value="timeline"]').click()
    expect(page.locator("html")).to_have_class(theme)
    rail = page.locator('[data-folder-rail]')
    slider = rail.get_by_role('slider')
    active = rail.locator('[aria-current=true]')
    expect(active).to_be_visible()
    page.mouse.move(0, 0)
    if before:
        expect(slider).to_have_attribute('max', '57')
        expect(page.get_by_text('revision 156')).to_be_visible()
        screenshot(page, 'before-'+theme)
        page.close()
        return
    expect(active).to_contain_text('首次备份文件夹')
    expect(rail.locator('[data-mark=point-initial]')).to_have_text('16:17')
    expect(slider).to_be_disabled()
    expect(page.get_by_text('revision 1', exact=True)).to_be_visible()
    screenshot(page, 'after-first-'+theme)
    page.evaluate('multi(); refresh()')
    expect(slider).to_have_attribute('max', '6')
    expect(active).to_have_attribute('data-node', 'initial')
    days = rail.locator('[data-day]')
    expect(days).to_have_count(3)
    top, mid, last = [days.nth(i) for i in range(3)]
    expect(mid).to_contain_text('4')
    last.locator('svg').first.click()
    expect(slider).to_have_attribute('max', '4')
    mid.get_by_text('2026-12-26').click()
    expect(slider).to_be_disabled()
    top.locator('svg').last.click()
    expect(active).to_have_count(0)
    expect(page.get_by_text('所有日期均已折叠', exact=False)).to_be_visible()
    expect(page.get_by_text('预览原位恢复')).to_have_count(0)
    page.evaluate('data.files[0].note="refresh";refresh()')
    expect(rail.locator('[aria-expanded=false][data-day]')).to_have_count(3)
    screenshot(page, 'after-closed-'+theme)
    click_mark(page, rail.locator('[data-mark=day-2026-12-26] .history-dot'))
    expect(active).to_have_attribute('data-node', 'file-202')
    assert active.inner_text().splitlines() == ['16:17', 'manual.txt', 'version note']
    assert 'nested\\manual.txt' in active.get_attribute('title')
    assert '16:17:01.133' in active.get_attribute('title')
    expect(active.locator('.lucide-camera')).to_have_count(1)
    expect(slider).to_have_attribute('max', '3')
    expect(top).to_have_attribute('aria-expanded', 'false')
    expect(last).to_have_attribute('aria-expanded', 'false')
    slider.press('Home')
    expect(active).to_have_attribute('data-node','folder-2')
    slider.press('End')
    expect(active).to_have_attribute('data-node','file-202')
    slider.press('ArrowUp')
    expect(active).to_have_attribute('data-node','folder-4')
    slider.press('ArrowDown')
    expect(active).to_have_attribute('data-node','file-202')
    rail.hover()
    page.mouse.wheel(0, -100)
    expect(active).to_have_attribute('data-node','folder-4')
    active.press('ArrowUp')
    expect(active).to_have_attribute('data-node','folder-3')
    expect(active).to_contain_text('point 3')
    box = slider.bounding_box()
    x = box['x'] + box['width']/2
    page.mouse.move(x, box['y'] + 12)
    page.mouse.down()
    page.mouse.move(x, box['y'] + box['height']-12, steps=8)
    page.mouse.up()
    expect(slider).to_have_value('3')
    rail.locator('select').select_option('2026-12-27')
    expect(active).to_have_attribute('data-node','folder-5')
    expect(active.locator('.lucide-camera')).to_have_count(1)
    earlier = rail.locator('[data-node="file-201"]')
    assert earlier.inner_text().splitlines() == ['16:17', 'later.txt', 'refresh']
    assert 'nested/later.txt' in earlier.get_attribute('title')
    expect(earlier.locator('.lucide-zap')).to_have_count(1)
    expect(top).to_have_attribute('aria-expanded', 'false')
    mid.click()
    expect(rail.locator('.history-point')).to_have_count(5)
    point = rail.locator('[data-mark=point-folder-3]')
    expect(point).to_contain_text('point 3')
    click_mark(page, point.locator('.truncate'))
    screenshot(page, 'after-direct-'+theme)
    expect(active).to_have_attribute('data-node','folder-3')
    expect(top).to_have_attribute('aria-expanded','false')
    expect(active).to_contain_text('point 3')
    rail.locator('select').select_option('2026-12-25')
    expect(active).to_have_attribute('data-node','initial')
    click_mark(page, rail.locator('[data-mark=point-folder-5] .history-dot'))
    expect(active).to_have_attribute('data-node','folder-5')
    page.mouse.move(0, 0)
    expect(page.get_by_text('revision 5', exact=True)).to_be_visible()
    screenshot(page, 'after-multi-'+theme)
    page.set_viewport_size({"width":1200, "height":820})
    rail.locator('[data-mark=point-initial]').press('Enter')
    expect(page.get_by_text('revision 1', exact=True)).to_be_visible()
    page.mouse.move(0, 0)
    screenshot(page, 'after-wide-'+theme)
    page.locator('summary').click()
    expect(page.locator('details button').filter(has_text='item-3.txt')).to_contain_text('不可用')
    page.locator('details button').filter(has_text='item-3.txt').click()
    expect(page.locator('details .text-negative').last).to_be_visible()
    page.locator('details button').filter(has_text='item-2.txt').click()
    expect(page.get_by_text('revision 102', exact=True)).to_be_visible()
    page.locator('details').get_by_text('添加备注', exact=True).click()
    page.locator('textarea:visible').fill('batch note')
    page.locator('textarea:visible').press('Control+Enter')
    expect(page.get_by_text('batch note', exact=True)).to_be_visible()
    page.set_viewport_size({"width":900, "height":600})
    page.evaluate("""data.points = []; data.initial.pointId=null; data.unavailable=1;
                     data.files=data.files.filter(f=>f.id<200); refresh()""")
    expect(page.get_by_text('本批次仅有', exact=False)).to_be_visible()
    expect(page.get_by_text('预览原位恢复')).to_have_count(0)
    expect(page.get_by_text('预览导出到空目录')).to_have_count(0)
    expect(active).to_contain_text('首次备份文件夹')
    expect(rail.locator('[data-node]')).to_have_count(1)
    expect(rail.locator('[data-mark=point-initial]')).to_have_text('首次备份文件夹')
    screenshot(page, 'after-partial-'+theme)
    page.evaluate("window.lang='en-US';window.dispatchEvent(new Event('languagechange'))")
    expect(active).to_contain_text('First folder backup')
    expect(rail.locator('[data-mark=point-initial]')).to_have_text('First folder backup')
    expect(page.get_by_text('Only saved file versions', exact=False)).to_be_visible()
    page.evaluate("data.files=[];data.unavailable=0;refresh()")
    expect(page.get_by_text('No file versions or folder snapshots', exact=False)).to_be_visible()
    expect(rail).to_have_count(0)
    page.evaluate("dense()")
    expect(slider).to_have_attribute('max','344')
    expect(slider).to_have_value('344')
    expect(active).to_have_attribute('data-node','folder-800')
    expect(active).to_be_in_viewport(ratio=1)
    page.set_viewport_size({"width":1200, "height":820})
    expect(active).to_be_in_viewport(ratio=1)
    page.set_viewport_size({"width":900, "height":600})
    expect(active).to_be_in_viewport(ratio=1)
    expect(rail.locator('.history-point')).to_have_count(300)
    expect(rail.locator('.history-date')).to_have_count(46)
    expect(rail.locator('[data-mark-options]')).to_have_count(0)
    click_mark(page, rail.locator('[data-mark=point-folder-795] .truncate'))
    expect(active).to_have_attribute('data-node','folder-795')
    expect(active).to_contain_text('dense 795')
    expect(slider).to_have_value('339')
    slider.press('Home')
    expect(active).to_have_attribute('data-node','file-944')
    expect(active).to_be_in_viewport()
    click_mark(page, rail.locator('.history-date .truncate').nth(1))
    expect(active).to_have_attribute('data-node','file-943')
    expect(active).to_be_in_viewport()
    expect(rail.locator('select')).to_have_value(page.evaluate("""() => {
        const n=Number(document.querySelector('[aria-current=true][data-node]').dataset.node.split('-')[1]);
        return new Date(data.files.find(f=>f.id===n).createdAt).toLocaleDateString('sv-SE')
    }"""))
    assert not page.evaluate("calls.some(c=>['preview_folder','restore_folder','capture_folder'].includes(c.cmd))")
    expect(page.locator('body')).to_be_visible()
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.evaluate('sameMinute()')
    marks = rail.locator('.history-point')
    expect(marks).to_have_text(['06:03', '06:03', 'Draft v2'])
    for i in [1, 0, 2]:
        stamp = f'2026-12-27 06:03:59.{985 + i}'
        mark = marks.nth(i)
        assert stamp in mark.get_attribute('title')
        click_mark(page, mark.locator('.history-dot'))
        expect(active).to_have_attribute('data-node', f'folder-{3 - i}')
        expect(slider).to_have_attribute('aria-valuetext', stamp)
        expect(page.get_by_text(stamp, exact=True)).to_be_visible()
    assert not page.evaluate("calls.some(c=>['preview_folder','restore_folder','capture_folder'].includes(c.cmd))")
    assert not errors, errors
    page.close()
    print('PASS', theme, 'day toggles, all closed, refresh, rail marks, keyboard, wheel, drag, batch notes, missing data, empty history, 300 tied snapshots and 45 more dates')


if __name__ == '__main__':
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True)
        for theme in ['light', 'dark']:
            exercise(browser, theme, bool(getenv('ZFTM_UI_BEFORE')))
        browser.close()
