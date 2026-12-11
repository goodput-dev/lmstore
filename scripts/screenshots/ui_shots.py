#!/usr/bin/env python3
"""Capture the LMStore web UI from a running server with headless Chromium.

Signs in, selects a project and saves one PNG per view into --out.

  uv run --with playwright scripts/screenshots/ui_shots.py \
      --url http://127.0.0.1:18480 --email admin@example.com --password ... \
      --project support --out docs/assets
"""
from __future__ import annotations

import argparse
import os
from pathlib import Path

from playwright.sync_api import sync_playwright


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", required=True)
    ap.add_argument("--email", required=True)
    ap.add_argument("--password", required=True)
    ap.add_argument("--project", required=True)
    ap.add_argument("--out", default="docs/assets")
    args = ap.parse_args()
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    base = args.url.rstrip("/")

    with sync_playwright() as p:
        # CHROMIUM: use an existing Chromium instead of Playwright's download
        browser = p.chromium.launch(executable_path=os.environ.get("CHROMIUM") or None)
        page = browser.new_page(viewport={"width": 1440, "height": 900}, device_scale_factor=2)
        page.add_init_script(f"localStorage.setItem('lmstore.project', '{args.project}')")

        page.goto(f"{base}/ui/login")
        page.wait_for_selector("#email")
        page.screenshot(path=str(out / "ui-login.png"))
        page.fill("#email", args.email)
        page.fill("#password", args.password)
        page.click("button[type=submit]")
        page.wait_for_url("**/ui/traces")

        def shot(name: str, path: str, wait: str) -> None:
            page.goto(f"{base}/ui{path}")
            page.wait_for_selector(wait)
            page.wait_for_load_state("networkidle")
            page.screenshot(path=str(out / f"ui-{name}.png"))
            print(f"ui-{name}.png")

        shot("traces", "/traces", "table.data tbody tr")
        # The first trace with an error makes the most telling waterfall
        page.goto(f"{base}/ui/traces")
        page.wait_for_selector("table.data tbody tr")
        page.wait_for_load_state("networkidle")
        row = page.locator("tr.clickable", has=page.locator(".pill.err")).first
        (row if row.count() else page.locator("tr.clickable").first).click()
        page.wait_for_selector(".wf-row")
        page.locator(".wf-row").nth(1).click()
        page.wait_for_load_state("networkidle")
        page.screenshot(path=str(out / "ui-trace.png"))
        print("ui-trace.png")

        shot("sessions", "/sessions", "table.data tbody tr")
        page.locator("tr.clickable").first.click()
        page.wait_for_url("**/ui/sessions/**")
        page.wait_for_selector(".grid.cols-4 .big")
        page.wait_for_load_state("networkidle")
        page.screenshot(path=str(out / "ui-session.png"))
        print("ui-session.png")

        page.goto(f"{base}/ui/query")
        page.wait_for_selector("textarea")
        page.get_by_role("button", name="LLM call followed by a failure").click()
        page.click("button.primary")
        page.wait_for_selector(".results table tbody tr")
        page.screenshot(path=str(out / "ui-query.png"))
        print("ui-query.png")

        shot("spend", "/spend", ".bar-row")
        shot("projects", "/projects", "table.data tbody tr")
        browser.close()


if __name__ == "__main__":
    main()
