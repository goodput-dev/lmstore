"""Capture the VS Code window started by scripts/screenshots/ui.sh over the DevTools protocol."""
import sys, time
from playwright.sync_api import sync_playwright
port, out = sys.argv[1], sys.argv[2]
with sync_playwright() as p:
    b = p.chromium.connect_over_cdp(f"http://127.0.0.1:{port}")
    page = next(pg for c in b.contexts for pg in c.pages if 'workbench' in pg.url)
    cdp = page.context.new_cdp_session(page)
    cdp.send("Emulation.setDeviceMetricsOverride", {"width": 1600, "height": 960, "deviceScaleFactor": 1, "mobile": False})
    time.sleep(3)
    # widen the side bar by dragging its sash
    sb = page.locator('.part.sidebar').bounding_box()
    x, y = sb['x'] + sb['width'], sb['y'] + 300
    page.mouse.move(x, y); page.mouse.down(); page.mouse.move(x + 330, y, steps=10); page.mouse.up()
    time.sleep(1)
    rows = page.locator('.pane-body .monaco-list-row')
    trace = page.locator('.pane-body .monaco-list-row', has_text='invoke_agent').filter(has=page.locator('.codicon-error, .codicon-pass, [class*=error]')).first
    if not trace.count():
        trace = page.locator('.pane-body .monaco-list-row', has_text='invoke_agent').first
    trace.click(); page.keyboard.press('ArrowRight'); time.sleep(2)
    page.keyboard.press('ArrowDown'); page.keyboard.press('ArrowRight'); time.sleep(1)
    chat = page.locator('.pane-body .monaco-list-row', has_text='chat ').first
    if chat.count():
        chat.click(); time.sleep(2)
    page.keyboard.press('Escape')
    for n in page.locator('.notifications-toasts .codicon-notifications-clear, .notification-toast .codicon-close').all():
        try: n.click()
        except Exception: pass
    time.sleep(1)
    page.screenshot(path=out)
    print("saved", out)
