"""Smoke the embedded dashboard with a disposable engine. Requires Chromium and Playwright."""
from importlib.util import find_spec
import os
import shutil
import unittest

from test_awareness import seed_decisions
from test_consolidation import fixture


@unittest.skipUnless(find_spec('playwright'), 'install playwright to run the dashboard smoke test')
class DashboardTests(unittest.TestCase):
    def test_realm_and_modal_verdict(self):
        from playwright.sync_api import sync_playwright
        with fixture() as f, sync_playwright() as pw:
            old, new, _ = seed_decisions(f)
            browser = pw.chromium.launch(executable_path=shutil.which("chromium"))
            try:
                page = browser.new_page(reduced_motion="reduce")
                page.set_default_timeout(4000)
                origin = f["api_url"].split("/api/")[0]
                page.route("**/*", lambda r: r.continue_() if r.request.url.startswith(origin + "/") else r.abort())
                page.add_init_script("localStorage.setItem('memex8_api_key', 'test-only')")
                page.goto(origin, wait_until="networkidle")
                page.evaluate("filterByRealm('Orchard')")
                model = page.locator("#realm-model")
                model.get_by_text("30 minutes", exact=False).first.wait_for()
                self.assertNotIn("10 seconds", model.inner_text())
                model.get_by_role("button").first.click()
                controls = page.locator("#memory-intelligence")
                controls.get_by_role("button", name="Useful", exact=True).click()
                controls.get_by_text("Useful 1 time", exact=False).wait_for()
                controls.get_by_role("button", name="Previous", exact=False).first.click()
                self.assertIn("60 seconds", page.locator("#modal-content").inner_text())
                page.set_viewport_size({"width": 390, "height": 780})
                self.assertTrue(controls.evaluate("e => e.scrollWidth <= e.clientWidth + 1"))
                if os.environ.get("AWARENESS_SCREENSHOT"):
                    page.screenshot(path=os.environ["AWARENESS_SCREENSHOT"])
            finally:
                browser.close()


if __name__ == "__main__":
    unittest.main()
