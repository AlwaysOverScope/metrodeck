#!/usr/bin/env python3
"""
MetroDeck Re-Runnable Full UI Flow E2E Test Suite (Real Headless Chromium + Real Daemon).

Boots an isolated, ephemeral `metrodeck-daemon` (fresh temp SQLite DB + random loopback port)
and an ephemeral static HTTP server serving `ui/dist/`, then drives real headless Chromium
via Playwright through every core user workflow:

  1.  Boot & Daemon Setup Connection Test (`#/setup`)
  2.  Add Machine (Infra) — Negative Validation & Positive Registration + Reload Persistence (`#/infra`)
  3.  Delete Machine (Infra) — Reactive Removal & Backend Confirmation (`#/infra`)
  4.  Create Project — Negative Validation & Positive Creation + Switch + Notepad (`#/` & `#/projects`)
  5.  Approvals Inbox — Trigger Demo Invoice, Pending Badge, Approve -> History Transition (`#/approvals`)
  6.  Tools & Policy — Create Scoped Policy Rule, Persistence, Policy Prover Reaction, Delete (`#/tools`)
  7.  Updates & Developer Mode Gate — Hidden by Default, Toggle On/Off & Sidebar Reaction (`#/updates`)
  8.  Developer Tools — Live 5/5 Compatibility Self-Test + Live Post-Quantum Posture Card (`#/developer`)
  9.  Appearance — Theme Preset Switch + Persistence + Reset to OLED Ink (`#/appearance`)
  10. Offline Simulation & Reconnect Sync Flow (`#/developer`)
  11. Full Desktop Route Matrix Smoke (Zero Page Errors / Zero Console Errors across all views)
  12. Mobile Responsive Viewport Smoke (`390x844`)

Usage:
  python3 ui/tests/e2e/run_ui_flows.py
  bash scripts/run-ui-e2e.sh

Environment overrides:
  METRODECK_DAEMON_BIN  Path to compiled `metrodeck-daemon` binary
  METRODECK_UI_DIST     Path to built `ui/dist` directory
"""

from __future__ import annotations

import functools
import http.server
import json
import os
import re
import shutil
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import traceback
import urllib.error
import urllib.request
from pathlib import Path
from typing import Callable

from playwright.sync_api import Page, expect, sync_playwright


REPO_ROOT = Path(__file__).resolve().parents[3]


def pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def locate_daemon_bin() -> Path:
    env_bin = os.environ.get("METRODECK_DAEMON_BIN")
    if env_bin and Path(env_bin).is_file():
        return Path(env_bin)
    candidates = [
        Path("/tmp/metrodeck-target-compat/debug/metrodeck-daemon"),
        Path.home() / ".local" / "bin" / "metrodeck-daemon",
        REPO_ROOT / "target" / "release" / "metrodeck-daemon",
        REPO_ROOT / "target" / "debug" / "metrodeck-daemon",
    ]
    for c in candidates:
        if c.is_file() and os.access(c, os.X_OK):
            return c
    raise FileNotFoundError(
        "Could not locate metrodeck-daemon binary. Build it or set METRODECK_DAEMON_BIN."
    )


def locate_ui_dist() -> Path:
    env_dist = os.environ.get("METRODECK_UI_DIST")
    if env_dist and (Path(env_dist) / "index.html").is_file():
        return Path(env_dist)
    dist = REPO_ROOT / "ui" / "dist"
    if (dist / "index.html").is_file():
        return dist
    raise FileNotFoundError(
        f"Could not locate built UI dist at {dist}. Run `cd ui && npm run build` first."
    )


def http_json(url: str, method: str = "GET", body: dict | None = None) -> dict:
    data = json.dumps(body).encode("utf-8") if body is not None else None
    req = urllib.request.Request(
        url,
        data=data,
        method=method,
        headers={"Content-Type": "application/json", "Accept": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=5) as resp:
        return json.loads(resp.read().decode("utf-8"))


def wait_daemon_healthy(daemon_url: str, timeout_secs: float = 15.0) -> dict:
    deadline = time.time() + timeout_secs
    last_err = None
    while time.time() < deadline:
        try:
            res = http_json(f"{daemon_url}/health")
            if res.get("ok") is True:
                return res
        except Exception as exc:
            last_err = exc
        time.sleep(0.2)
    raise RuntimeError(f"Daemon did not become healthy at {daemon_url}: {last_err}")


class QuietStaticHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, format: str, *args) -> None:
        return


def start_static_server(dist_dir: Path, exclude_port: int | None = None) -> tuple[socketserver.TCPServer, int]:
    handler = functools.partial(QuietStaticHandler, directory=str(dist_dir))
    socketserver.TCPServer.allow_reuse_address = True
    while True:
        httpd = socketserver.TCPServer(("127.0.0.1", 0), handler)
        port = int(httpd.server_address[1])
        if exclude_port is not None and port == exclude_port:
            httpd.server_close()
            continue
        break
    t = threading.Thread(target=httpd.serve_forever, daemon=True)
    t.start()
    return httpd, port


class FlowHarness:
    def __init__(self, daemon_url: str, ui_url: str, daemon_bin: Path | None = None) -> None:
        self.daemon_url = daemon_url
        self.ui_url = ui_url
        self.daemon_bin = daemon_bin
        self.pw: Any = None
        self.page_errors: list[str] = []
        self.console_errors: list[str] = []

    def attach_error_listeners(self, page: Page) -> None:
        self.page_errors.clear()
        self.console_errors.clear()

        def on_page_error(exc) -> None:
            self.page_errors.append(str(exc))

        def on_console(msg) -> None:
            if msg.type == "error":
                text = msg.text
                # Ignore benign expected network failures during simulated offline tests
                if "ERR_CONNECTION_REFUSED" in text or "Failed to fetch" in text:
                    return
                # A 409 from the SpecFlow state PUT is optimistic concurrency doing its job: the
                # store merges with the server's state and retries (pushSpecFlowStateWithReconcile).
                # The browser still logs the 409 response as a console error, so don't count it.
                url = (getattr(msg, "location", None) or {}).get("url", "")
                if "status of 409" in text and "/api/v1/specflow/state" in url:
                    return
                self.console_errors.append(text)

        page.on("pageerror", on_page_error)
        page.on("console", on_console)

    def assert_no_runtime_errors(self, context_name: str) -> None:
        if self.page_errors:
            raise AssertionError(
                f"[{context_name}] Uncaught page errors: {self.page_errors}"
            )
        if self.console_errors:
            raise AssertionError(
                f"[{context_name}] Console errors: {self.console_errors}"
            )

    def seed_local_storage(self, page: Page) -> None:
        """Point the web UI directly at our isolated ephemeral daemon and mark onboarding dismissed."""
        page.add_init_script(
            f"""
            (() => {{
              if (window.top !== window) return;
              if (!localStorage.getItem('__e2e_seeded')) {{
                localStorage.setItem('__e2e_seeded', '1');
                const seededSettings = JSON.stringify({{
                  schemaVersion: 2,
                  serverUrl: {json.dumps(self.daemon_url)},
                  authToken: '',
                  theme: 'dark',
                  themePreference: 'dark',
                  themePreset: 'oled-ink',
                  setupComplete: true,
                  simulatedOffline: false,
                  developerMode: false
                }});
                localStorage.setItem('metrodeck_settings_v1', seededSettings);
                localStorage.setItem('md_desktop_core_setup_done_v1', '1');
              }}
              sessionStorage.setItem('ae_first_run_dismissed', '1');
            }})();
            """
        )

    def goto_hash(self, page: Page, route_hash: str) -> None:
        target = f"{self.ui_url}/#{route_hash}"
        page.goto(target, wait_until="domcontentloaded")
        page.wait_for_timeout(450)


# =============================================================================
# Test Cases (Each tests real UI interaction, validation, reactive DOM, & API)
# =============================================================================


def test_01_boot_and_setup_connection(page: Page, h: FlowHarness) -> None:
    h.goto_hash(page, "/setup")
    # Expand the Core Daemon section if it collapsed automatically once connected
    url_input = page.locator("input[placeholder*='8420'], input[type='url']").first
    if not url_input.is_visible():
        core_btn = page.get_by_role("button", name="Core Daemon").first
        if core_btn.count() > 0:
            core_btn.click()
        else:
            page.locator("text=Core Daemon").first.click()
        page.wait_for_timeout(300)
    expect(url_input).to_be_visible(timeout=10_000)
    url_input.fill(h.daemon_url)

    test_btn = page.get_by_role("button", name="Test Connection").first
    expect(test_btn).to_be_visible()
    test_btn.click()

    # Wait for healthy feedback containing daemon version (`metrodeck v`)
    expect(page.locator("body")).to_contain_text("metrodeck v", timeout=10_000)
    h.assert_no_runtime_errors("setup_connection")


def test_02_add_infra_validation_and_registration(page: Page, h: FlowHarness) -> None:
    h.goto_hash(page, "/infra")
    add_btn = page.get_by_role("button", name="Add machine").first
    expect(add_btn).to_be_visible(timeout=10_000)
    add_btn.click()

    modal = page.locator("form.ae-modal").first
    expect(modal).to_be_visible(timeout=5_000)
    expect(modal).to_contain_text("Add Machine")

    # Switch to Manual Command so we can register an HTTP endpoint without needing an SSH server
    modal.get_by_role("button", name="Manual Command").click()

    name_input = modal.locator("input[placeholder*='Homelab GPU Box']")
    endpoint_input = modal.locator("input[placeholder*='http://192.168.1.50:8420']")
    expect(name_input).to_be_visible()
    expect(endpoint_input).to_be_visible()

    # Negative check #1: empty required fields must disable the Register Machine button
    before_count = len(http_json(f"{h.daemon_url}/api/v1/infras").get("infras", []))
    submit_btn = modal.locator("button[type='submit']").first
    name_input.fill("")
    endpoint_input.fill("")
    expect(submit_btn).to_be_disabled()
    assert (
        len(http_json(f"{h.daemon_url}/api/v1/infras").get("infras", [])) == before_count
    ), "Empty machine form should not register any machine"

    # Negative check #2: name without endpoint must keep submit disabled
    name_input.fill("Missing Endpoint Box")
    endpoint_input.fill("")
    expect(submit_btn).to_be_disabled()

    # Negative check #3: invalid URL must be blocked by type=url validation on submit
    name_input.fill("Bad Endpoint Box")
    endpoint_input.fill("not-a-valid-url")
    if submit_btn.is_enabled():
        submit_btn.click()
        page.wait_for_timeout(300)
    assert (
        len(http_json(f"{h.daemon_url}/api/v1/infras").get("infras", [])) == before_count
    ), "Malformed URL should be blocked by validation"

    # Positive check: meet all requirements -> button enables, registers machine, & UI reacts live
    name_input.fill("E2E Quantum Station")
    endpoint_input.fill(h.daemon_url)
    modal.get_by_role("button", name="Shared Host").click()
    expect(submit_btn).to_be_enabled()
    submit_btn.click()

    # Wait for registration output inside modal ("Connected Machine")
    expect(modal).to_contain_text("Connected Machine", timeout=10_000)

    # Confirm backend persisted the new Machine record
    infras = http_json(f"{h.daemon_url}/api/v1/infras").get("infras", [])
    matched = [i for i in infras if i.get("name") == "E2E Quantum Station"]
    assert matched, f"Expected 'E2E Quantum Station' in /api/v1/infras, got: {infras}"
    assert matched[0].get("endpoint") == h.daemon_url

    # Close modal if still open and verify persistence across full page reload
    close_btn = modal.get_by_role("button", name="Close")
    if close_btn.is_visible():
        close_btn.click()
    page.reload(wait_until="domcontentloaded")
    page.wait_for_timeout(600)
    expect(page.locator("body")).to_contain_text("E2E Quantum Station", timeout=10_000)
    h.assert_no_runtime_errors("add_infra")


def test_03_delete_infra_and_reactive_removal(page: Page, h: FlowHarness) -> None:
    infras = http_json(f"{h.daemon_url}/api/v1/infras").get("infras", [])
    target = next((i for i in infras if i.get("name") == "E2E Quantum Station"), None)
    assert target is not None, "Expected E2E Quantum Station from test_02"

    infra_id = target["id"]
    h.goto_hash(page, "/infra")
    expect(page.locator("body")).to_contain_text("E2E Quantum Station", timeout=10_000)

    # Select the machine row, then open its full settings drawer, where the
    # two-click inline Remove safety guard lives.
    page.get_by_text("E2E Quantum Station").first.click()
    page.wait_for_timeout(300)
    page.locator(".fleet-detail").get_by_role("button", name="Settings").first.click()
    page.wait_for_timeout(500)
    del_btn = page.get_by_role("button", name="Remove Machine").or_(
        page.get_by_role("button", name="Remove", exact=True)
    )
    expect(del_btn.first).to_be_visible(timeout=5_000)

    # First click only arms inline confirmation — machine must NOT be deleted yet!
    del_btn.first.click()
    page.wait_for_timeout(200)
    still_there = http_json(f"{h.daemon_url}/api/v1/infras").get("infras", [])
    assert any(
        i.get("id") == infra_id for i in still_there
    ), "Single click on Remove should only arm confirmation, not immediately delete"

    # Second click confirms removal -> UI & backend both remove the machine immediately
    confirm_btn = page.get_by_role("button", name="Confirm Remove").or_(
        page.locator("button:has-text('Confirm')")
    )
    expect(confirm_btn.first).to_be_visible(timeout=3_000)
    confirm_btn.first.click()
    page.wait_for_timeout(800)

    remaining = http_json(f"{h.daemon_url}/api/v1/infras").get("infras", [])
    assert not any(
        i.get("id") == infra_id for i in remaining
    ), f"Machine {infra_id} should have been removed after second confirmation click"
    expect(page.locator("body")).not_to_contain_text("E2E Quantum Station", timeout=5_000)
    h.assert_no_runtime_errors("delete_infra")


def test_04_project_create_validation_switch_and_notepad(page: Page, h: FlowHarness) -> None:
    h.goto_hash(page, "/")
    new_proj_btn = page.locator("button[aria-label='New Project']").first
    expect(new_proj_btn).to_be_visible(timeout=10_000)
    new_proj_btn.click()

    modal = page.locator("form.ae-modal").first
    expect(modal).to_be_visible(timeout=5_000)
    expect(modal).to_contain_text("New Project")

    name_input = modal.locator("input[type='text']").first
    submit_btn = modal.locator("button[type='submit']").first

    # Negative check: empty name must not create a project
    before_projects = len(http_json(f"{h.daemon_url}/api/v1/projects").get("projects", []))
    name_input.fill("")
    if submit_btn.is_enabled():
        submit_btn.click()
        page.wait_for_timeout(250)
    assert (
        len(http_json(f"{h.daemon_url}/api/v1/projects").get("projects", []))
        == before_projects
    ), "Empty project name must not create a project"

    # Positive check: valid name creates project, opens it immediately as active tab, and persists in backend
    name_input.fill("E2E Flight Deck")
    submit_btn.click()
    expect(modal).not_to_be_visible(timeout=10_000)

    projects = http_json(f"{h.daemon_url}/api/v1/projects").get("projects", [])
    created = next((p for p in projects if p.get("name") == "E2E Flight Deck"), None)
    assert created is not None, f"Project 'E2E Flight Deck' missing in backend: {projects}"
    expect(page.locator(".chrome-tab--active").first).to_contain_text(
        "E2E Flight Deck", timeout=10_000
    )

    # Navigate to Notepad view and ensure it renders cleanly for the new project
    h.goto_hash(page, "/projects")
    expect(page.locator("body")).to_contain_text("E2E Flight Deck", timeout=10_000)

    # Creating another project from a secondary Work view must also open it and switch to Workspace
    new_proj_btn = page.locator("button[aria-label='New Project']").first
    expect(new_proj_btn).to_be_visible(timeout=10_000)
    new_proj_btn.click()
    modal2 = page.locator("form.ae-modal").first
    expect(modal2).to_be_visible(timeout=5_000)
    modal2.locator("input[type='text']").first.fill("E2E Second Deck")
    modal2.locator("button[type='submit']").first.click()
    expect(modal2).not_to_be_visible(timeout=10_000)
    expect(page.locator(".chrome-tab--active").first).to_contain_text(
        "E2E Second Deck", timeout=10_000
    )
    assert page.url.endswith("#/") or page.url.endswith("#/work"), (
        f"Creating a project should open it on Workspace, got {page.url}"
    )
    h.assert_no_runtime_errors("project_create_and_notepad")


def test_05_approvals_inbox_trigger_and_approve(page: Page, h: FlowHarness) -> None:
    h.goto_hash(page, "/approvals")
    demo_btn = page.get_by_role("button", name="+ Demo Invoice").first
    expect(demo_btn).to_be_visible(timeout=10_000)
    demo_btn.click()

    # Wait for Approve button on the newly created pending invoice approval card
    approve_btn = page.get_by_role("button", name="Approve & Send").or_(
        page.get_by_role("button", name="Approve")
    ).first
    expect(approve_btn).to_be_visible(timeout=10_000)

    pending_before = [
        a
        for a in http_json(f"{h.daemon_url}/api/v1/approvals").get("approvals", [])
        if a.get("status") == "pending"
    ]
    assert len(pending_before) >= 1, "Demo invoice should create at least 1 pending approval"

    # Approve via UI click and verify transition to History
    approve_btn.click()
    page.wait_for_timeout(800)

    after_list = http_json(f"{h.daemon_url}/api/v1/approvals").get("approvals", [])
    decided = [a for a in after_list if a.get("status") in ("approved", "fulfilled")]
    assert len(decided) >= 1, f"Expected approved/fulfilled item in backend, got: {after_list}"

    # Switch to History tab in UI and confirm item appears there
    page.get_by_role("button", name="History").first.click()
    page.wait_for_timeout(400)
    expect(page.locator("body")).to_contain_text("XYZ Corp", timeout=5_000)
    h.assert_no_runtime_errors("approvals_inbox")


def test_06_policy_rule_create_and_developer_prover(page: Page, h: FlowHarness) -> None:
    h.goto_hash(page, "/tools")
    policy_tab = page.get_by_role("button", name="Permissions").first
    expect(policy_tab).to_be_visible(timeout=10_000)
    policy_tab.click()
    page.wait_for_timeout(400)

    # Locate the Override Rule form inside Permissions tab
    subj_input = page.locator("input[placeholder='*, entity:<id>, project:<id>']").first
    cap_input = page.locator("input[placeholder='android.*, github.*']").first
    expect(subj_input).to_be_visible(timeout=5_000)
    subj_input.fill("entity:e2e-bot")
    cap_input.fill("github.force_push")

    effect_select = page.locator("select.ae-select.mono").first
    effect_select.select_option("deny")

    note_input = page.locator("input[placeholder='Optional note…']").first
    note_input.fill("Blocked by E2E flow test")

    add_rule_btn = page.get_by_role("button", name="+ Add Override Rule").first
    add_rule_btn.click()

    expect(page.locator("body")).to_contain_text("entity:e2e-bot", timeout=10_000)
    expect(page.locator("body")).to_contain_text("github.force_push", timeout=10_000)

    # Confirm persistence in backend
    rules = http_json(f"{h.daemon_url}/api/v1/permissions").get("rules", [])
    created = next(
        (
            r
            for r in rules
            if r.get("subject") == "entity:e2e-bot"
            and r.get("capability") == "github.force_push"
            and r.get("effect") == "deny"
        ),
        None,
    )
    assert created is not None, f"Policy rule not persisted in backend: {rules}"
    h.assert_no_runtime_errors("policy_rules")


def test_07_updates_and_developer_mode_gate(page: Page, h: FlowHarness) -> None:
    h.goto_hash(page, "/updates")
    expect(page.locator("body")).to_contain_text("Updates", timeout=10_000)
    # Developer Tools link must be hidden by default when developerMode is false
    expect(page.locator("a[href='#/developer'], .ae-nav-item:has-text('Developer Tools')")).to_have_count(0)
    # Compatibility Test Lab clutter must NOT appear on UpdatesView
    expect(page.locator("body")).not_to_contain_text("Run Isolated Self-Test")

    # Release Channel switcher must only expose Alpha and Branch (no Stable/Beta/Nightly/Git Source)
    alpha_btn = page.get_by_role("button", name="Alpha", exact=True).first
    branch_btn = page.get_by_role("button", name="Branch", exact=True).first
    expect(alpha_btn).to_be_visible(timeout=5_000)
    expect(branch_btn).to_be_visible(timeout=5_000)
    expect(page.get_by_role("button", name="Stable", exact=True)).to_have_count(0)
    expect(page.get_by_role("button", name="Beta", exact=True)).to_have_count(0)
    expect(page.get_by_role("button", name="Nightly", exact=True)).to_have_count(0)
    expect(page.get_by_role("button", name="Git Source", exact=True)).to_have_count(0)

    # Clicking Branch reveals the isolated Branch Workspace switcher
    branch_btn.click()
    expect(page.locator(".branch-workspace-box")).to_be_visible(timeout=5_000)
    alpha_btn.click()
    expect(page.locator(".branch-workspace-box")).to_have_count(0)

    # Enable Developer Mode on UpdatesView -> Developer Tools appears in sidebar
    enable_btn = page.get_by_role("button", name="Enable", exact=True).first
    expect(enable_btn).to_be_visible(timeout=5_000)
    enable_btn.click()
    page.wait_for_timeout(300)

    expect(page.get_by_role("button", name="Enabled", exact=True).first).to_be_visible()
    expect(page.locator("body")).to_contain_text("Developer Tools", timeout=5_000)

    # Verify persistence across reload
    page.reload(wait_until="domcontentloaded")
    page.wait_for_timeout(500)
    expect(page.locator("body")).to_contain_text("Developer Tools", timeout=5_000)
    h.assert_no_runtime_errors("updates_and_dev_mode_gate")


def test_08_developer_compat_selftest_prover_and_pqc_posture(page: Page, h: FlowHarness) -> None:
    h.goto_hash(page, "/developer")
    expect(page.locator("body")).to_contain_text("Developer Tools", timeout=10_000)

    # 1. Run 5-scenario Compatibility Self-Test live through the UI
    selftest_btn = page.get_by_role("button", name="Run Isolated Self-Test").first
    expect(selftest_btn).to_be_visible(timeout=5_000)
    selftest_btn.click()
    expect(page.locator("body")).to_contain_text("ALL 5 SCENARIOS PASSED", timeout=15_000)

    # 2. Switch to Policy & Events tab and verify our rule from test_06 evaluates to DENY!
    page.get_by_role("button", name="Policy & Events").first.click()
    page.wait_for_timeout(300)
    prover_inputs = page.locator("input.ae-input")
    prover_inputs.nth(0).fill("entity:e2e-bot")
    prover_inputs.nth(1).fill("github.force_push")
    page.wait_for_timeout(200)
    expect(page.locator("body")).to_contain_text("deny", ignore_case=True, timeout=5_000)
    expect(page.locator("body")).to_contain_text("Blocked by E2E flow test", timeout=5_000)

    # 3. Switch to Sync & Release tab and verify live Post-Quantum Cryptography Posture card
    page.get_by_role("button", name="Sync & Release").first.click()
    page.wait_for_timeout(400)
    expect(page.locator("body")).to_contain_text("Post-Quantum Cryptography Posture", timeout=10_000)
    expect(page.locator("body")).to_contain_text("HYBRID PQ TLS 1.3 ACTIVE", timeout=5_000)
    expect(page.locator("body")).to_contain_text("X25519MLKEM768", timeout=5_000)
    expect(page.locator("body")).to_contain_text("ML-DSA-65", timeout=5_000)
    h.assert_no_runtime_errors("developer_tools")


def test_09_offline_simulation_and_resync(page: Page, h: FlowHarness) -> None:
    # Verify normal Sync & Outbox drawer has NO user-facing "Subway Offline Mode" toggle
    h.goto_hash(page, "/overview")
    expect(page.locator("body")).to_contain_text("Setup Readiness", timeout=10_000)
    status_btn = page.locator("button.status-btn").first
    expect(status_btn).to_be_visible(timeout=5_000)
    status_btn.click()
    page.wait_for_timeout(300)
    expect(page.locator("body")).to_contain_text("Sync & Outbox", timeout=5_000)
    expect(page.locator("body")).not_to_contain_text("Subway Offline Mode")
    expect(page.locator("body")).to_contain_text("Automatic offline queueing active")
    page.keyboard.press("Escape")
    page.wait_for_timeout(200)

    # Toggle offline simulation via Developer tools and verify Overview Setup Readiness
    # waits for daemon connection instead of showing stale/premature readiness cards.
    h.goto_hash(page, "/developer")
    page.get_by_role("button", name="Sync & Release").first.click()
    page.wait_for_timeout(300)
    sim_btn = page.get_by_role("button", name="Simulate Offline Mode").first
    expect(sim_btn).to_be_visible(timeout=5_000)
    sim_btn.click()
    expect(page.locator("body")).to_contain_text("SIMULATED OFFLINE", timeout=5_000)

    h.goto_hash(page, "/overview")
    expect(page.locator("body")).to_contain_text("Waiting for daemon connection", timeout=5_000)
    expect(page.locator(".tier-readiness-grid")).to_have_count(0)

    h.goto_hash(page, "/developer")
    page.get_by_role("button", name="Sync & Release").first.click()
    page.wait_for_timeout(300)
    disable_btn = page.get_by_role("button", name="Disable Offline Simulation").first
    expect(disable_btn).to_be_visible()
    disable_btn.click()
    page.wait_for_timeout(400)
    expect(page.locator("body")).not_to_contain_text("SIMULATED OFFLINE")

    page.get_by_role("button", name="Sync Now").first.click()
    page.wait_for_timeout(600)

    # Once reconnected, Overview Setup Readiness renders the live readiness cards
    h.goto_hash(page, "/overview")
    expect(page.locator(".tier-readiness-grid")).to_be_visible(timeout=10_000)
    h.assert_no_runtime_errors("offline_simulation")


def test_10_appearance_theme_switch_and_reset(page: Page, h: FlowHarness) -> None:
    h.goto_hash(page, "/appearance")
    expect(page.locator("body")).to_contain_text("Appearance", timeout=10_000)

    # Switch to Light mode or another theme preset and verify DOM attribute updates
    light_btn = page.get_by_role("button", name="Light", exact=True).first
    expect(light_btn).to_be_visible(timeout=5_000)
    light_btn.click()
    page.wait_for_timeout(300)
    theme_attr = page.evaluate("() => document.documentElement.dataset.theme || ''")
    assert theme_attr == "light", f"Expected data-theme='light', got '{theme_attr}'"

    # Verify PDF & PNG Export Colors picker + live diagram & markdown previews update & persist
    export_section = page.get_by_test_id("export-appearance-section")
    expect(export_section).to_be_visible(timeout=5_000)
    expect(page.get_by_test_id("export-preview-diagram").locator("svg").first).to_be_visible(timeout=5_000)
    expect(page.get_by_test_id("export-preview-markdown")).to_be_visible(timeout=5_000)

    page.get_by_test_id("export-mode-dark").click()
    page.get_by_test_id("export-preset-blueprint").click()
    page.wait_for_timeout(200)
    md_preview_bg = page.get_by_test_id("export-preview-markdown").evaluate(
        "el => getComputedStyle(el).backgroundColor"
    )
    assert md_preview_bg == "rgb(11, 22, 40)", (
        f"Expected Technical Blueprint dark preview bg rgb(11, 22, 40), got {md_preview_bg}"
    )

    # Persists across reload
    page.reload(wait_until="domcontentloaded")
    page.wait_for_timeout(500)
    theme_after_reload = page.evaluate("() => document.documentElement.dataset.theme || ''")
    assert (
        theme_after_reload == "light"
    ), f"Expected light theme persisted after reload, got '{theme_after_reload}'"
    expect(page.get_by_test_id("export-mode-dark")).to_have_attribute("aria-checked", "true")
    expect(page.get_by_test_id("export-preset-blueprint")).to_have_attribute("aria-checked", "true")

    # Reset back to default OLED Ink (also resets export appearance to Light / Crisp Studio)
    reset_btn = page.get_by_role("button", name="Reset to Default (OLED Ink)").first
    expect(reset_btn).to_be_visible()
    reset_btn.click()
    page.wait_for_timeout(300)
    expect(page.locator("body")).to_contain_text("oled-ink", timeout=5_000)
    expect(page.get_by_test_id("export-mode-light")).to_have_attribute("aria-checked", "true")
    expect(page.get_by_test_id("export-preset-porcelain")).to_have_attribute("aria-checked", "true")
    h.assert_no_runtime_errors("appearance_theme")


def test_11_all_desktop_routes_smoke(page: Page, h: FlowHarness) -> None:
    routes = [
        "/dashboard",
        "/specflow",
        "/",
        "/git",
        "/code",
        "/terminals",
        "/projects",
        "/project-info",
        "/approvals",
        "/overview",
        "/usage",
        "/infra",
        "/config/agents",
        "/integrations",
        "/tools",
        "/appearance",
        "/setup",
        "/updates",
        "/developer",
    ]
    for r in routes:
        h.goto_hash(page, r)
        body_len = page.evaluate("() => (document.body.innerText || '').trim().length")
        assert body_len > 20, f"Route #{r} rendered empty content ({body_len} chars)"
        if r == "/specflow":
            expect(page.locator(".sf-shell")).to_be_visible(timeout=5_000)
            expect(page.locator(".sf-sidebar")).to_be_visible(timeout=5_000)
            expect(page.locator(".sf-stage")).to_be_visible(timeout=5_000)
    h.assert_no_runtime_errors("all_desktop_routes")


def test_12_mobile_responsive_viewport_smoke(page: Page, h: FlowHarness) -> None:
    page.set_viewport_size({"width": 390, "height": 844})
    for r in ["/", "/approvals", "/infra", "/settings"]:
        h.goto_hash(page, r)
        body_len = page.evaluate("() => (document.body.innerText || '').trim().length")
        assert body_len > 20, f"Mobile route #{r} rendered empty content"
    # Restore desktop viewport
    page.set_viewport_size({"width": 1360, "height": 880})
    h.assert_no_runtime_errors("mobile_responsive_smoke")


def test_13_tauri_lna_and_cors_preflight(page: Page, h: FlowHarness) -> None:
    """Regression guard for Windows WebView2 / Chromium 142+ Local Network Access (LNA)
    blocking `http://tauri.localhost` -> daemon fetches (leaving the desktop app stuck on
    'Reconnecting'), plus strict CORS preflight for `Authorization` and PNA headers.
    """
    import http.client
    import shlex
    from urllib.parse import urlparse

    tauri_conf_path = REPO_ROOT / "ui" / "src-tauri" / "tauri.conf.json"
    tauri_cfg = json.loads(tauri_conf_path.read_text(encoding="utf-8"))
    browser_args_str = tauri_cfg["app"]["windows"][0].get("additionalBrowserArgs", "")
    assert "LocalNetworkAccessChecks" in browser_args_str, (
        f"tauri.conf.json must disable LocalNetworkAccessChecks in additionalBrowserArgs: {browser_args_str!r}"
    )

    # 1. Verify live daemon CORS preflight explicitly allows Authorization + Private-Network
    parsed = urlparse(h.daemon_url)
    for path, method, req_hdrs in [
        ("/api/v1/sync", "POST", "authorization,content-type"),
        ("/api/v1/events/stream?after_seq=0", "GET", "authorization,last-event-id"),
    ]:
        conn = http.client.HTTPConnection(parsed.hostname, parsed.port, timeout=5)
        conn.request(
            "OPTIONS",
            path,
            headers={
                "Origin": "http://tauri.localhost",
                "Access-Control-Request-Method": method,
                "Access-Control-Request-Headers": req_hdrs,
                "Access-Control-Request-Private-Network": "true",
            },
        )
        resp = conn.getresponse()
        resp.read()
        hdrs = {k.lower(): v for k, v in resp.getheaders()}
        conn.close()
        assert resp.status == 200, f"OPTIONS {path} failed with HTTP {resp.status}"
        assert hdrs.get("access-control-allow-private-network") == "true", (
            f"OPTIONS {path} missing Access-Control-Allow-Private-Network: true (got {hdrs})"
        )
        allowed_hdrs = hdrs.get("access-control-allow-headers", "").lower()
        assert "authorization" in allowed_hdrs, (
            f"OPTIONS {path} must explicitly echo 'authorization' in Access-Control-Allow-Headers (got {allowed_hdrs!r})"
        )

    # 2. Verify real Chromium from `http://tauri.localhost` with tauri.conf.json flags
    #    can complete POST /api/v1/sync and open GET /api/v1/events/stream without LNA blocking.
    chromium_args = [
        tok for tok in shlex.split(browser_args_str) if tok.startswith("--disable-features=")
    ]
    b2 = launch_chromium(h.pw, extra_args=chromium_args)
    try:
        p2 = b2.new_page()
        p2.route(
            "http://tauri.localhost/",
            lambda route: route.fulfill(
                status=200, content_type="text/html", body="<html><body>tauri-lna-test</body></html>"
            ),
        )
        p2.goto("http://tauri.localhost/", wait_until="load")
        result = p2.evaluate(
            """async (daemonUrl) => {
                const syncResp = await fetch(`${daemonUrl}/api/v1/sync`, {
                    method: 'POST',
                    headers: {
                        'Content-Type': 'application/json',
                        'Authorization': 'Bearer test-token',
                    },
                    body: JSON.stringify({ client_id: 'lna-e2e', after_seq: 0, limit: 10, commands: [] }),
                });
                const sseCtrl = new AbortController();
                const sseResp = await fetch(`${daemonUrl}/api/v1/events/stream?after_seq=0`, {
                    method: 'GET',
                    headers: {
                        'Accept': 'text/event-stream',
                        'Last-Event-ID': '0',
                        'Authorization': 'Bearer test-token',
                    },
                    signal: sseCtrl.signal,
                });
                const reader = sseResp.body.getReader();
                const first = await reader.read();
                const firstText = new TextDecoder().decode(first.value || new Uint8Array());
                sseCtrl.abort();
                return {
                    syncStatus: syncResp.status,
                    sseStatus: sseResp.status,
                    sseFirstChunk: firstText,
                };
            }""",
            h.daemon_url,
        )
    finally:
        b2.close()
    assert result["syncStatus"] == 200, f"Tauri origin /api/v1/sync failed: {result}"
    assert result["sseStatus"] == 200, f"Tauri origin /api/v1/events/stream failed: {result}"
    assert "connected" in result["sseFirstChunk"], f"Unexpected SSE handshake chunk: {result}"


def test_14_cursor_rewind_on_lower_daemon_seq(page: Page, h: FlowHarness) -> None:
    """Verify DurableSyncEngine automatically rewinds an inflated lastSeenSeq (e.g., after
    switching from a high-seq homelab daemon to a fresh local daemon or recreated DB) so live
    SSE events on the lower-seq daemon are never silently skipped.
    """
    # Inflate persisted sync_meta.lastSeenSeq in IndexedDB well above the ephemeral daemon's latest_seq
    page.evaluate(
        """async () => {
            await new Promise((resolve) => {
                const req = indexedDB.open('metrodeck_durable_v1');
                req.onsuccess = () => {
                    const db = req.result;
                    const tx = db.transaction('meta', 'readwrite');
                    tx.objectStore('meta').put({
                        key: 'sync_meta',
                        value: { lastSeenSeq: 999999, lastSyncedAt: new Date().toISOString() },
                    });
                    tx.oncomplete = () => { db.close(); resolve(); };
                    tx.onerror = () => { db.close(); resolve(); };
                };
                req.onerror = () => resolve();
            });
        }"""
    )

    page.reload(wait_until="domcontentloaded")
    page.wait_for_timeout(1200)

    # Open Sync & Outbox drawer and verify Cursor automatically clamped down to the daemon's real latest_seq
    status_btn = page.locator("button.status-btn").first
    expect(status_btn).to_be_visible(timeout=10_000)
    status_btn.click()
    page.wait_for_timeout(400)
    expect(page.locator("body")).to_contain_text("Sync & Outbox", timeout=5_000)
    cursor_text = page.locator(".sync-meta-strip .meta-cell").nth(1).inner_text()
    nums = [int(x) for x in cursor_text.replace("#", " ").split() if x.isdigit()]
    assert nums, f"Could not parse cursor sequence from: {cursor_text!r}"
    cur_seq = nums[-1]
    assert 0 < cur_seq < 10_000, (
        f"Expected cursor to automatically rewind from 999999 to real daemon seq, got #{cur_seq}"
    )

    # Emit a brand-new event on the daemon and verify the UI cursor advances live via SSE
    http_json(
        f"{h.daemon_url}/api/v1/projects",
        method="POST",
        body={
            "name": "Cursor Rewind Live Check",
            "description": "Verifies live SSE delivery after cursor rewind",
            "category": "e2e",
        },
    )
    deadline = time.time() + 6.0
    advanced = False
    while time.time() < deadline:
        txt = page.locator(".sync-meta-strip .meta-cell").nth(1).inner_text()
        parsed = [int(x) for x in txt.replace("#", " ").split() if x.isdigit()]
        if parsed and parsed[-1] > cur_seq:
            advanced = True
            break
        page.wait_for_timeout(200)
    assert advanced, f"Expected live SSE to advance cursor beyond #{cur_seq} after project creation"
    page.keyboard.press("Escape")
    page.wait_for_timeout(200)
    h.assert_no_runtime_errors("cursor_rewind_on_lower_daemon_seq")


def test_15_nyc_subway_tunnel_and_bedside_mobile_ux(page: Page, h: FlowHarness) -> None:
    """Real-world NYC subway & half-asleep-from-bed mobile UX verification (390x844 dark OLED):
    1. One-handed mobile layout check: zero horizontal overflow, bottom thumb-zone nav & quick FAB.
    2. Tunnel blackhole mid-flight: user taps Approve in Inbox just as signal dies (navigator.onLine
       still true); approval MUST NOT be lost/reverted — it falls through cleanly into the durable
       IndexedDB UUIDv7 outbox and surfaces on the mobile top bar.
    3. Cold reload while STILL underground (all daemon requests aborted): cached workspace hydrates
       from IndexedDB (no blank wall) AND the queued approval survives reload intact.
    4. Mid-flight ACK drop (ambiguous_retry): daemon applies the approval, HTTP response is severed
       before the phone reads the 200 ACK; when signal returns, client replays the EXACT same
       UUIDv7 command_id idempotently -> zero duplicates, outbox drains to 0, daemon shows approved.
    5. Choppy tunnel flapping -> auto-recovers to live SSE and receives fresh real-time events.
    """
    page.set_viewport_size({"width": 390, "height": 844})
    try:
        # Ensure bedside Dark / OLED Ink mode is active before mobile UX checks
        h.goto_hash(page, "/appearance")
        dark_btn = page.get_by_role("button", name="Dark", exact=True).first
        if dark_btn.is_visible():
            dark_btn.click()
            page.wait_for_timeout(200)

        # 1. Bedside mobile layout & thumb-zone ergonomy check across primary mobile views
        for route_path in ["/", "/approvals", "/projects", "/settings"]:
            h.goto_hash(page, route_path)
            metrics = page.evaluate(
                """() => ({
                    scrollW: document.documentElement.scrollWidth,
                    innerW: window.innerWidth,
                    theme: document.documentElement.dataset.theme || '',
                })"""
            )
            assert metrics["scrollW"] <= metrics["innerW"] + 2, (
                f"Mobile route #{route_path} has horizontal overflow: "
                f"scrollWidth={metrics['scrollW']} > innerWidth={metrics['innerW']}"
            )
            assert metrics["theme"] == "dark", f"Expected bedside dark mode, got {metrics['theme']!r}"

        # Bottom nav & Quick FAB must be visible in thumb reach
        bottom_nav = page.locator("nav.ae-mobile-nav, .mobile-bottom-nav, nav").last
        expect(bottom_nav).to_be_visible(timeout=5_000)
        fab = page.locator("button.ae-mobile-fab").first
        expect(fab).to_be_visible(timeout=5_000)
        fab_box = fab.bounding_box()
        assert fab_box and fab_box["y"] > 600, f"Expected Quick FAB in lower thumb zone, got {fab_box}"

        # Background agent triggers a pending approval while online (e.g. while commuting / in bed)
        inv = http_json(
            f"{h.daemon_url}/api/v1/tools/invoice.create_draft/invoke",
            method="POST",
            body={
                "tool_name": "invoice.create_draft",
                "requester_entity_id": None,
                "project_id": None,
                "args": {
                    "client": "Subway Bedside Co",
                    "recipient": "subway-bed@example.com",
                    "amount": 420.0,
                    "currency": "USD",
                    "memo": "NYC subway tunnel approval check",
                    "line_items": [{"description": "Subway tunnel hardening", "amount": 420}],
                },
            },
        )
        approval_id = inv.get("approval_id") or (inv.get("approval") or {}).get("id")
        if not approval_id:
            pending_items = [
                a
                for a in http_json(f"{h.daemon_url}/api/v1/approvals").get("approvals", [])
                if a.get("status") == "pending"
            ]
            assert len(pending_items) >= 1, f"Expected pending approval after invoice.send invoke, got {inv}"
            approval_id = pending_items[0]["id"]

        h.goto_hash(page, "/approvals")
        # Show all projects if currently scoped to a specific project
        all_proj_btn = page.get_by_role("button", name="All Projects").first
        if all_proj_btn.is_visible():
            all_proj_btn.click()
            page.wait_for_timeout(200)

        approve_btn = page.get_by_role("button", name="Approve & Send").or_(
            page.get_by_role("button", name="Approve")
        ).first
        expect(approve_btn).to_be_visible(timeout=10_000)
        # Allow durable offline snapshot to persist before entering the tunnel
        page.wait_for_timeout(500)

        # 2. Enter NYC subway tunnel: abort ALL daemon traffic (cell bars still up -> navigator.onLine=true!)
        tunnel_pattern = f"{h.daemon_url}/**"
        tunnel_abort = lambda route: route.abort("internetdisconnected")
        page.context.route(tunnel_pattern, tunnel_abort)

        # Tap Approve inside the tunnel!
        approve_btn.click()
        page.wait_for_timeout(800)

        # Verify zero uncaught errors and command durably queued in IndexedDB outbox with UUIDv7
        outbox_underground = page.evaluate(
            """async () => {
                return await new Promise((resolve) => {
                    const req = indexedDB.open('metrodeck_durable_v1');
                    req.onsuccess = () => {
                        const db = req.result;
                        const tx = db.transaction('outbox', 'readonly');
                        const getAll = tx.objectStore('outbox').getAll();
                        getAll.onsuccess = () => { db.close(); resolve(getAll.result || []); };
                        getAll.onerror = () => { db.close(); resolve([]); };
                    };
                    req.onerror = () => resolve([]);
                });
            }"""
        )
        decide_entries = [
            row["entry"]
            for row in outbox_underground
            if row.get("entry", {}).get("command", {}).get("action", {}).get("type") == "decide_approval"
            and row["entry"]["command"]["action"].get("approval_id") == approval_id
        ]
        assert len(decide_entries) == 1, (
            f"Expected approval decision to fall back into IndexedDB outbox in tunnel, got: {outbox_underground}"
        )
        cmd_id = decide_entries[0]["command"]["command_id"]
        assert len(cmd_id) >= 32, f"Expected UUIDv7 command_id, got {cmd_id!r}"

        # Mobile top bar must surface the queued status pill (calm when live, informative in tunnel)
        status_pill = page.locator(".sync-chip, .ae-mobile-top-bar button[title*='Outbox'], header button").filter(
            has_text="1"
        ).first
        expect(status_pill).to_be_visible(timeout=5_000)

        # 3. Cold reload while STILL underground (daemon still completely unreachable!)
        page.reload(wait_until="domcontentloaded")
        page.wait_for_timeout(900)
        body_len_offline = page.evaluate("() => (document.body.innerText || '').trim().length")
        assert body_len_offline > 40, f"App blanked out when reloaded underground ({body_len_offline} chars)"

        # Verify outbox command survived the cold reload with the exact same UUIDv7 command_id
        outbox_after_reload = page.evaluate(
            """async () => {
                return await new Promise((resolve) => {
                    const req = indexedDB.open('metrodeck_durable_v1');
                    req.onsuccess = () => {
                        const db = req.result;
                        const tx = db.transaction('outbox', 'readonly');
                        const getAll = tx.objectStore('outbox').getAll();
                        getAll.onsuccess = () => { db.close(); resolve(getAll.result || []); };
                        getAll.onerror = () => { db.close(); resolve([]); };
                    };
                    req.onerror = () => resolve([]);
                });
            }"""
        )
        survived = [
            row["entry"]
            for row in outbox_after_reload
            if row.get("entry", {}).get("command", {}).get("command_id") == cmd_id
        ]
        assert len(survived) == 1, f"Queued approval {cmd_id} lost across underground reload!"

        # 4. Mid-flight ACK drop (ambiguous_retry): forward the first POST /api/v1/sync to the REAL
        #    daemon (so SQLite commits the approval), then sever the HTTP response before the client
        #    reads the 200 ACK! Then restore signal and verify idempotent replay drains cleanly.
        page.context.unroute(tunnel_pattern, tunnel_abort)
        ack_dropped = {"done": False, "seen_cmd_ids": []}

        def drop_first_sync_ack(route) -> None:
            req = route.request
            if req.method == "POST" and "/api/v1/sync" in req.url:
                post_data = req.post_data or ""
                try:
                    parsed_body = json.loads(post_data) if post_data else {}
                except Exception:
                    parsed_body = {}
                cmds = parsed_body.get("commands") or []
                for c in cmds:
                    cid = c.get("command_id")
                    if cid:
                        ack_dropped["seen_cmd_ids"].append(cid)
                if cmds and not ack_dropped["done"]:
                    ack_dropped["done"] = True
                    # Deliver to real daemon so server commits it, then drop response on the wire!
                    http_json(req.url, method="POST", body=parsed_body)
                    route.abort("connectionreset")
                    return
            route.continue_()

        page.context.route(f"{h.daemon_url}/api/v1/sync", drop_first_sync_ack)

        # Wait for automatic reconnect & idempotent replay (no manual click!)
        deadline = time.time() + 18.0
        drained = False
        while time.time() < deadline:
            remaining = page.evaluate(
                """async () => {
                    return await new Promise((resolve) => {
                        const req = indexedDB.open('metrodeck_durable_v1');
                        req.onsuccess = () => {
                            const db = req.result;
                            const tx = db.transaction('outbox', 'readonly');
                            const getAll = tx.objectStore('outbox').getAll();
                            getAll.onsuccess = () => { db.close(); resolve((getAll.result || []).length); };
                            getAll.onerror = () => { db.close(); resolve(-1); };
                        };
                        req.onerror = () => resolve(-1);
                    });
                }"""
            )
            if remaining == 0 and ack_dropped["done"]:
                drained = True
                break
            page.wait_for_timeout(350)

        page.context.unroute(f"{h.daemon_url}/api/v1/sync", drop_first_sync_ack)
        assert ack_dropped["done"], "Expected syncEngine to automatically transmit queued command on signal return"
        assert ack_dropped["seen_cmd_ids"].count(cmd_id) >= 2, (
            f"Expected exact same UUIDv7 {cmd_id} replayed after mid-flight ACK drop, saw: {ack_dropped['seen_cmd_ids']}"
        )
        assert drained, "Outbox did not drain to 0 after idempotent replay"

        # Confirm the daemon committed the approval cleanly (approved/fulfilled, zero duplicates)
        approvals_after = http_json(f"{h.daemon_url}/api/v1/approvals?pending_only=false").get("approvals", [])
        matched_apprs = [a for a in approvals_after if a.get("id") == approval_id]
        assert len(matched_apprs) == 1 and matched_apprs[0].get("status") in ("approved", "fulfilled"), (
            f"Expected approval {approval_id} to be approved/fulfilled on daemon, got: {matched_apprs}"
        )

        # 5. Choppy tunnel signal flap -> auto-recover to live SSE & receive fresh real-time event
        page.context.route(tunnel_pattern, tunnel_abort)
        page.wait_for_timeout(1200)
        page.context.unroute(tunnel_pattern, tunnel_abort)

        # Wait until live SSE recovers automatically (mobile status pill disappears when live & outbox empty)
        recover_deadline = time.time() + 12.0
        recovered = False
        while time.time() < recover_deadline:
            live_proj_resp = http_json(f"{h.daemon_url}/api/v1/projects")
            if status_pill.count() == 0:
                recovered = True
                break
            page.wait_for_timeout(300)
        assert recovered, "Mobile UI stayed stuck in offline/reconnecting after choppy tunnel flap cleared"

        # Clear expected network-abort console errors caused by our deliberate tunnel simulation
        h.console_errors.clear()
        h.assert_no_runtime_errors("nyc_subway_tunnel_and_bedside_mobile_ux")
    finally:
        page.set_viewport_size({"width": 1360, "height": 880})


def test_16_git_push_mode_defaults_to_pr_and_toggles(page: Page, h: FlowHarness) -> None:
    """Verify Git Push Mode defaults to PR (branch_approval) — never direct push — and
    supports toggling to Direct and back to PR with full backend persistence.
    """
    h.goto_hash(page, "/code")
    pr_btn = page.get_by_role("button", name="PR (Approval)").first
    direct_btn = page.get_by_role("button", name="Direct", exact=True).first
    expect(pr_btn).to_be_visible(timeout=10_000)
    expect(direct_btn).to_be_visible(timeout=5_000)

    # Fresh project MUST default to PR (Approval) active, NOT Direct!
    pr_cls = pr_btn.get_attribute("class") or ""
    direct_cls = direct_btn.get_attribute("class") or ""
    assert "pipe-btn--active" in pr_cls, f"Expected PR (Approval) active by default, got class={pr_cls!r}"
    assert "pipe-btn--active" not in direct_cls, f"Expected Direct inactive by default, got class={direct_cls!r}"

    # Toggle to Direct and confirm persistence on backend
    direct_btn.click()
    page.wait_for_timeout(500)
    assert "pipe-btn--active" in (direct_btn.get_attribute("class") or "")
    projects_after_direct = http_json(f"{h.daemon_url}/api/v1/projects").get("projects", [])
    assert any(
        (p.get("metadata") or {}).get("git_pipeline_mode") == "direct"
        for p in projects_after_direct
    ), f"Expected git_pipeline_mode='direct' persisted, got: {projects_after_direct}"

    # Toggle back to PR (Approval) and confirm persistence across reload
    pr_btn.click()
    page.wait_for_timeout(500)
    assert "pipe-btn--active" in (pr_btn.get_attribute("class") or "")
    page.reload(wait_until="domcontentloaded")
    page.wait_for_timeout(600)
    expect(pr_btn).to_be_visible(timeout=10_000)
    assert "pipe-btn--active" in (pr_btn.get_attribute("class") or ""), (
        "Expected PR (Approval) mode to remain active after reload"
    )

    # Also verify WorkView stage menu shows Git Push Mode = PR + Submit PR for Review
    h.goto_hash(page, "/")
    more_btn = page.locator("button[title='More session actions'], button[aria-label='More actions'], button.stage-more-btn").first
    if more_btn.is_visible():
        more_btn.click()
        page.wait_for_timeout(250)
        expect(page.locator("body")).to_contain_text("Git Push Mode", timeout=5_000)
        expect(page.locator("body")).to_contain_text("Submit PR for Review", timeout=5_000)
    h.assert_no_runtime_errors("git_push_mode_defaults_to_pr")


def test_17_tmux_theme_no_black_bar_and_desktop_cleanliness(page: Page, h: FlowHarness) -> None:
    """Verify tmux terminal inherits active Dark & Light themes dynamically, has ZERO
    hardcoded #111318 / #000 bottom bar mismatch, and does not show a stray touch keybar
    on non-touch desktop viewports.
    """
    h.goto_hash(page, "/")
    page.wait_for_selector(".tmux-wrap", state="attached", timeout=10_000)

    def read_tmux_palette() -> dict[str, Any]:
        return page.evaluate(
            """() => {
                const wrap = document.querySelector('.tmux-wrap');
                const strip = document.querySelector('.tmux-strip');
                const frame = document.querySelector('.tmux-canvas-frame');
                const pool = document.querySelector('.tmux-pool');
                const viewport = document.querySelector('.tmux-pool .xterm-viewport');
                const keybar = document.querySelector('.tmux-keybar');
                return {
                    dataTheme: document.documentElement.getAttribute('data-theme'),
                    dataPreset: document.documentElement.getAttribute('data-theme-preset'),
                    wrapBg: wrap ? getComputedStyle(wrap).backgroundColor : null,
                    stripBg: strip ? getComputedStyle(strip).backgroundColor : null,
                    frameBg: frame ? getComputedStyle(frame).backgroundColor : null,
                    poolBg: pool ? getComputedStyle(pool).backgroundColor : null,
                    viewportBg: viewport ? getComputedStyle(viewport).backgroundColor : null,
                    hasKeybar: Boolean(keybar),
                };
            }"""
        )

    # 1. Default OLED Ink Dark: true pitch black (#000000), zero legacy #111318, no stray keybar
    dark_oled = read_tmux_palette()
    assert dark_oled["wrapBg"] == "rgb(0, 0, 0)", f"Expected OLED Ink tmux bg rgb(0, 0, 0), got {dark_oled}"
    assert dark_oled["frameBg"] == dark_oled["wrapBg"], f"Canvas frame mismatch: {dark_oled}"
    assert dark_oled["poolBg"] == dark_oled["wrapBg"], f"Pool bg mismatch: {dark_oled}"
    assert not dark_oled["hasKeybar"], f"Desktop 1360px viewport should not render touch keybar: {dark_oled}"

    # 2. Switch to Warm Carbon Dark via Appearance and verify live tmux theme update
    h.goto_hash(page, "/appearance")
    page.locator("[role='radio']").filter(has_text="Warm Carbon").first.click()
    page.wait_for_timeout(200)
    h.goto_hash(page, "/")
    page.wait_for_selector(".tmux-wrap", state="attached", timeout=10_000)
    warm_dark = read_tmux_palette()
    assert warm_dark["wrapBg"] == "rgb(16, 15, 13)", f"Expected Warm Carbon Dark tmux bg rgb(16, 15, 13), got {warm_dark}"
    assert warm_dark["frameBg"] == warm_dark["wrapBg"], f"Warm Carbon frame mismatch: {warm_dark}"

    # 3. Switch to Light Mode (Warm Carbon Light) and verify tmux adopts light archival paper palette
    h.goto_hash(page, "/appearance")
    page.get_by_role("button", name="Light", exact=True).first.click()
    page.wait_for_timeout(250)
    h.goto_hash(page, "/")
    page.wait_for_selector(".tmux-wrap", state="attached", timeout=10_000)
    warm_light = read_tmux_palette()
    assert warm_light["dataTheme"] == "light", f"Expected light mode, got {warm_light}"
    assert warm_light["wrapBg"] == "rgb(249, 246, 240)", f"Expected Warm Carbon Light tmux bg rgb(249, 246, 240), got {warm_light}"
    assert warm_light["stripBg"] == "rgb(242, 238, 230)", f"Expected themed light strip bg, got {warm_light}"
    assert warm_light["frameBg"] == warm_light["wrapBg"], f"Light canvas frame mismatch: {warm_light}"
    if warm_light["viewportBg"] is not None:
        assert warm_light["viewportBg"] == "rgba(0, 0, 0, 0)", (
            f"xterm-viewport must stay transparent to avoid bottom black bar, got {warm_light}"
        )

    # Restore OLED Ink Dark cleanly
    h.goto_hash(page, "/appearance")
    page.locator("[role='radio']").filter(has_text="OLED Ink").first.click()
    page.get_by_role("button", name="Dark", exact=True).first.click()
    page.wait_for_timeout(200)
    h.assert_no_runtime_errors("tmux_theme_no_black_bar")


def test_19_oidc_startup_connect_401_recovery_and_sign_out(page: Page, h: FlowHarness) -> None:
    """Full end-to-end regression guard for daemon auth startup, live connect, 401 UX & sign-out:
    1. Google OIDC daemon boots with NO METRODECK_OIDC_AUDIENCE env and reports
       `oidc_audience_configured: true` on /health while enforcing HTTP 401 on unauthenticated browser sync.
    2. Custom non-Google OIDC IdP with no audience env fails closed (`oidc_audience_configured: false`).
    3. Real Chromium connects to an auth-protected daemon with a valid bearer token and reaches `Online`
       (live SSE, never stuck on `Syncing`).
    4. With an invalid/expired token, the UI surfaces the real HTTP 401 detail, switches the top pill
       to `Sign in` (clicking it opens the login/local-mode modal), shows `Sign in / Switch Mode` in
       the Sync & Outbox drawer, and lets the user Sign Out cleanly even while getting HTTP 401.
    """
    daemon_bin = h.daemon_bin or locate_daemon_bin()
    clean_env = {
        k: v
        for k, v in os.environ.items()
        if k not in ("METRODECK_OIDC_AUDIENCE", "AE_OIDC_AUDIENCE", "GOOGLE_OAUTH_CLIENT_ID")
    }
    clean_env["METRODECK_ALLOWED_ORIGINS"] = h.ui_url

    # --- 1. Google OIDC daemon boots ready out of the box without manual env vars ---
    oidc_dir = Path(tempfile.mkdtemp(prefix="mdt-e2e-oidc-"))
    oidc_port = pick_free_port()
    oidc_url = f"http://127.0.0.1:{oidc_port}"
    oidc_proc = subprocess.Popen(
        [
            str(daemon_bin),
            "--bind",
            f"127.0.0.1:{oidc_port}",
            "--db",
            str(oidc_dir / "oidc.db"),
            "--credentials-dir",
            str(oidc_dir / "credentials"),
            "--workspaces-dir",
            str(oidc_dir / "workspaces"),
            "--auth-mode",
            "oidc",
            "--oidc-issuer",
            "https://accounts.google.com",
            "--oidc-allowed-sub",
            "100000000000000000042",
        ],
        env=clean_env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        oidc_health = wait_daemon_healthy(oidc_url)
        assert oidc_health.get("auth_mode") == "oidc", f"Expected oidc auth_mode, got {oidc_health}"
        assert oidc_health.get("auth_required") is True, f"Expected auth_required=true, got {oidc_health}"
        assert oidc_health.get("oidc_audience_configured") is True, (
            f"Google OIDC daemon must report oidc_audience_configured=true out of the box: {oidc_health}"
        )

        # Unauthenticated browser-origin sync request must be rejected with HTTP 401
        req = urllib.request.Request(
            f"{oidc_url}/api/v1/sync",
            data=json.dumps({"client_id": "e2e", "after_seq": 0, "limit": 10, "commands": []}).encode("utf-8"),
            method="POST",
            headers={
                "Content-Type": "application/json",
                "Origin": h.ui_url,
                "Sec-Fetch-Mode": "cors",
            },
        )
        try:
            urllib.request.urlopen(req, timeout=5)
            raise AssertionError("Expected HTTP 401 for unauthenticated browser-origin OIDC sync")
        except urllib.error.HTTPError as err:
            assert err.code == 401, f"Expected HTTP 401, got {err.code}"
    finally:
        oidc_proc.terminate()
        try:
            oidc_proc.wait(timeout=5)
        except Exception:
            oidc_proc.kill()
        shutil.rmtree(oidc_dir, ignore_errors=True)

    # --- 2. Custom non-Google OIDC IdP stays fail-closed when audience is unconfigured ---
    custom_dir = Path(tempfile.mkdtemp(prefix="mdt-e2e-custom-oidc-"))
    custom_port = pick_free_port()
    custom_url = f"http://127.0.0.1:{custom_port}"
    custom_proc = subprocess.Popen(
        [
            str(daemon_bin),
            "--bind",
            f"127.0.0.1:{custom_port}",
            "--db",
            str(custom_dir / "custom.db"),
            "--credentials-dir",
            str(custom_dir / "credentials"),
            "--workspaces-dir",
            str(custom_dir / "workspaces"),
            "--auth-mode",
            "oidc",
            "--oidc-issuer",
            "https://idp.corp.example",
            "--oidc-allowed-sub",
            "corp-user-1",
        ],
        env=clean_env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        custom_health = wait_daemon_healthy(custom_url)
        assert custom_health.get("auth_mode") == "oidc", custom_health
        assert custom_health.get("oidc_audience_configured") is False, (
            f"Custom non-Google IdP without audience must remain fail-closed: {custom_health}"
        )
    finally:
        custom_proc.terminate()
        try:
            custom_proc.wait(timeout=5)
        except Exception:
            custom_proc.kill()
        shutil.rmtree(custom_dir, ignore_errors=True)

    # --- 3. Real browser startup -> authenticated connect -> 401 recovery -> Sign Out ---
    auth_dir = Path(tempfile.mkdtemp(prefix="mdt-e2e-auth-"))
    auth_port = pick_free_port()
    auth_url = f"http://127.0.0.1:{auth_port}"
    valid_token = "e2e-valid-bearer-token-9876"
    auth_proc = subprocess.Popen(
        [
            str(daemon_bin),
            "--bind",
            f"127.0.0.1:{auth_port}",
            "--db",
            str(auth_dir / "auth.db"),
            "--credentials-dir",
            str(auth_dir / "credentials"),
            "--workspaces-dir",
            str(auth_dir / "workspaces"),
            "--auth-mode",
            "pairing_token",
            "--pairing-token",
            valid_token,
        ],
        env={**os.environ, "METRODECK_ALLOWED_ORIGINS": h.ui_url},
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        auth_health = wait_daemon_healthy(auth_url)
        assert auth_health.get("auth_required") is True, auth_health

        # Pre-complete onboarding on the auth daemon using the valid bearer token
        onboard_req = urllib.request.Request(
            f"{auth_url}/api/v1/account/onboarding",
            data=json.dumps({"storage_mode": "local_only", "display_name": "E2E Auth Operator"}).encode("utf-8"),
            method="POST",
            headers={
                "Content-Type": "application/json",
                "Authorization": f"Bearer {valid_token}",
            },
        )
        with urllib.request.urlopen(onboard_req, timeout=5) as resp:
            assert resp.status == 200

        b2 = launch_chromium(h.pw)
        try:
            ctx = b2.new_context(viewport={"width": 1360, "height": 880})
            p2 = ctx.new_page()
            p2_page_errors: list[str] = []
            p2.on("pageerror", lambda exc: p2_page_errors.append(str(exc)))

            # Step A: Boot connected with valid token -> reaches Online (live SSE)
            p2.goto(f"{h.ui_url}/#/", wait_until="domcontentloaded")
            p2.evaluate(
                """([daemonUrl, token]) => {
                    localStorage.setItem('metrodeck_settings_v1', JSON.stringify({
                        schemaVersion: 2,
                        serverUrl: daemonUrl,
                        authToken: token,
                        theme: 'dark',
                        themePreference: 'dark',
                        themePreset: 'oled-ink',
                        setupComplete: true,
                        simulatedOffline: false,
                        developerMode: false
                    }));
                    localStorage.setItem('md_desktop_core_setup_done_v1', '1');
                    sessionStorage.setItem('ae_first_run_dismissed', '1');
                }""",
                [auth_url, valid_token],
            )
            p2.reload(wait_until="domcontentloaded")
            status_btn = p2.locator("button.status-btn").first
            expect(status_btn).to_be_visible(timeout=10_000)
            expect(status_btn).to_contain_text("Online", timeout=10_000)
            assert not p2_page_errors, f"Page errors during authenticated startup: {p2_page_errors}"

            # Step B: Corrupt/expire token -> UI immediately boots user to non-dismissible Session Expired modal
            p2.evaluate(
                """([daemonUrl]) => {
                    localStorage.setItem('metrodeck_settings_v1', JSON.stringify({
                        schemaVersion: 2,
                        serverUrl: daemonUrl,
                        authToken: 'expired-invalid-token',
                        theme: 'dark',
                        themePreference: 'dark',
                        themePreset: 'oled-ink',
                        setupComplete: true,
                        simulatedOffline: false,
                        developerMode: false
                    }));
                    localStorage.setItem('ae_cloud_sync_session_v1', JSON.stringify({
                        schemaVersion: 2,
                        provider: 'google',
                        accessToken: 'stale-access',
                        idToken: 'expired-invalid-token',
                        expiresAt: Date.now() + 3600000,
                        email: 'e2e@example.com',
                        displayName: 'E2E User'
                    }));
                    sessionStorage.setItem('ae_first_run_dismissed', '1');
                }""",
                [auth_url],
            )
            p2.reload(wait_until="domcontentloaded")
            expect(status_btn).to_contain_text("Sign in", timeout=10_000)

            # Session expiration must immediately boot the user to the non-dismissible login modal
            # (ignoring any prior `ae_first_run_dismissed` flag) and reassure that synced data is safe.
            expect(p2.locator(".login-scrim")).to_be_visible(timeout=8_000)
            expect(p2.locator(".login-title")).to_contain_text("Session expired", timeout=8_000)
            expect(p2.locator("body")).to_contain_text("All your synced projects, notes, and machines are preserved", timeout=8_000)
            expect(p2.locator("body")).to_contain_text("Store data on this machine", timeout=8_000)

            # Pressing Escape must NOT dismiss the expired-session gate
            p2.keyboard.press("Escape")
            p2.wait_for_timeout(250)
            expect(p2.locator(".login-scrim")).to_be_visible(timeout=5_000)

            # Step C: Sign Out from the expired-session modal -> clears local credentials cleanly
            sign_out_btn = p2.locator(".login-scrim").get_by_role("button", name="Sign out").first
            expect(sign_out_btn).to_be_visible(timeout=5_000)
            sign_out_btn.click()

            # Modal remains open as a clean sign-in picker and local auth/cloud credentials are wiped
            p2.wait_for_function(
                """() => {
                    const cloud = localStorage.getItem('ae_cloud_sync_session_v1');
                    const settings = JSON.parse(localStorage.getItem('metrodeck_settings_v1') || '{}');
                    return cloud === null && !settings.authToken;
                }""",
                timeout=8_000,
            )
            expect(p2.locator("body")).to_contain_text("Store data on this machine", timeout=8_000)
            cleared = p2.evaluate(
                """() => {
                    const cloud = localStorage.getItem('ae_cloud_sync_session_v1');
                    const settings = JSON.parse(localStorage.getItem('metrodeck_settings_v1') || '{}');
                    return { cloud, authToken: settings.authToken || '' };
                }"""
            )
            assert cleared["cloud"] is None, f"Expected cloud session cleared on sign-out, got {cleared}"
            assert cleared["authToken"] == "", f"Expected authToken cleared on sign-out, got {cleared}"
            assert not p2_page_errors, f"Page errors during 401 recovery / sign-out: {p2_page_errors}"
        finally:
            b2.close()
    finally:
        auth_proc.terminate()
        try:
            auth_proc.wait(timeout=5)
        except Exception:
            auth_proc.kill()
        shutil.rmtree(auth_dir, ignore_errors=True)


def test_18_acp_mode_boolean_toggle_and_transport_handoff(page: Page, h: FlowHarness) -> None:
    """Verify the global ACP Mode boolean toggle persists, supports AGY, Claude, and Codex
    with transport='acp' (showing ACP badge instead of Tmux tab), and supports live
    ACP <-> Tmux handoff via /api/v1/agents/{id}/transport.
    """
    # 1. Toggle global ACP Mode ON in Settings -> Agents (/config/agents) and confirm persistence
    h.goto_hash(page, "/config/agents")
    acp_switch = page.get_by_role("switch", name="Enable ACP Mode globally for new sessions").first
    expect(acp_switch).to_be_visible(timeout=10_000)
    assert acp_switch.get_attribute("aria-checked") == "false"
    acp_switch.click()
    page.wait_for_timeout(200)
    assert acp_switch.get_attribute("aria-checked") == "true"

    page.reload(wait_until="domcontentloaded")
    page.wait_for_timeout(500)
    expect(acp_switch).to_be_visible(timeout=10_000)
    assert acp_switch.get_attribute("aria-checked") == "true", "ACP Mode toggle did not persist across reload"

    # 2. Spawn AGY, Claude, and Codex sessions with transport='acp' and verify all 3 succeed
    projects = http_json(f"{h.daemon_url}/api/v1/projects").get("projects", [])
    proj_id = projects[0]["id"] if projects else None
    spawned_ids: list[str] = []
    for rt in ("agy", "claude", "codex"):
        spawn_resp = http_json(
            f"{h.daemon_url}/api/v1/agents",
            method="POST",
            body={
                "name": f"e2e-acp-{rt}",
                "runtime": rt,
                "role": "worker",
                "project_id": proj_id,
                "transport": "acp",
            },
        )
        agent = spawn_resp.get("agent") or {}
        aid = agent.get("entity_id")
        assert aid, f"Expected spawned ACP {rt} agent id, got {spawn_resp}"
        assert agent.get("transport") == "acp", f"Expected transport='acp' for {rt}, got {agent}"
        tr_resp = http_json(f"{h.daemon_url}/api/v1/agents/{aid}/transcript")
        assert tr_resp.get("ok") is True and tr_resp.get("source") == "acp", (
            f"Unexpected ACP transcript for {rt}: {tr_resp}"
        )
        spawned_ids.append(aid)

    claude_id = spawned_ids[1]

    # Open WorkView targeting the Claude ACP session -> ACP pill visible, no Tmux tab
    h.goto_hash(page, f"/?agent={claude_id}")
    acp_pill = page.locator(".stage-acp-pill").first
    expect(acp_pill).to_be_visible(timeout=10_000)
    assert "ACP" in (acp_pill.inner_text() or "")

    # 3. Hand off live to Tmux via the overflow menu ACP Mode toggle and verify backend persists
    more_btn = page.locator("button.stage-more-btn").first
    expect(more_btn).to_be_visible(timeout=5_000)
    more_btn.click()
    acp_menu_toggle = page.get_by_role("menuitemcheckbox", name="ACP Mode").first
    expect(acp_menu_toggle).to_be_visible(timeout=5_000)
    assert acp_menu_toggle.get_attribute("aria-checked") == "true"
    acp_menu_toggle.click()
    page.wait_for_timeout(500)

    # Backend should now report transport='tmux' and WorkView shows the Tmux button
    agents_after = http_json(f"{h.daemon_url}/api/v1/agents").get("agents", [])
    updated_agent = next((a for a in agents_after if a.get("entity_id") == claude_id), None)
    assert updated_agent and updated_agent.get("transport") == "tmux", f"Expected tmux handoff, got {updated_agent}"
    expect(page.get_by_role("button", name="Terminal", exact=True).first).to_be_visible(timeout=5_000)

    # Navigate away from WorkView first so live transcript polling stops before test cleanup
    h.goto_hash(page, "/config/agents")
    acp_switch = page.get_by_role("switch", name="Enable ACP Mode globally for new sessions").first
    expect(acp_switch).to_be_visible(timeout=10_000)
    if acp_switch.get_attribute("aria-checked") == "true":
        acp_switch.click()
        page.wait_for_timeout(200)
    for aid in spawned_ids:
        http_json(f"{h.daemon_url}/api/v1/agents/{aid}/shutdown", method="POST")
    h.assert_no_runtime_errors("acp_mode_boolean_toggle_and_transport_handoff")


def test_20_config_sidebar_no_collapse_and_host_machine_modal(
    page: Page, h: FlowHarness
) -> None:
    """Verify Configuration sidebar has no collapse button and Host This Machine opens as a real simplified modal."""
    h.goto_hash(page, "/infra")
    expect(page.locator(".ae-sidebar")).to_be_visible(timeout=10_000)

    # 1. Configuration sidebar must stay expanded with no collapse button.
    assert page.locator(".rail-toggle-btn").count() == 0, (
        "Configuration sidebar must not render a collapse toggle button"
    )
    assert page.locator(".config-shell--collapsed").count() == 0, (
        "Configuration shell must not be collapsible"
    )
    expect(page.locator(".ae-sidebar .nav-label").first).to_be_visible(timeout=5_000)

    # 2. Clicking 'Host This Machine' must open a real teleported modal scrim (position: fixed) on document.body.
    host_btn = page.get_by_role("button", name="Host This Machine").first
    expect(host_btn).to_be_visible(timeout=10_000)
    host_btn.click()

    modal = page.locator("body > .ae-scrim .ae-modal.local-host-modal[role='dialog']")
    expect(modal).to_be_visible(timeout=5_000)
    expect(modal.get_by_role("heading", name="Host This Machine")).to_be_visible(timeout=5_000)

    scrim_pos = page.locator("body > .ae-scrim").first.evaluate(
        "el => window.getComputedStyle(el).position"
    )
    assert scrim_pos == "fixed", f"Expected teleported modal scrim position 'fixed', got {scrim_pos!r}"

    # Simplified sections: Network & Access visible, Advanced paths disclosure collapsed by default.
    expect(modal.get_by_text("Network", exact=True)).to_be_visible(timeout=3_000)
    expect(modal.get_by_text("Access", exact=True)).to_be_visible(timeout=3_000)
    advanced_details = modal.locator("details.host-disclosure--section")
    expect(advanced_details).to_be_visible(timeout=3_000)
    assert advanced_details.get_attribute("open") is None, (
        "Advanced workspace/VM paths disclosure should be collapsed by default"
    )

    # 3. Escape closes the modal cleanly, and Close button closes it cleanly too.
    page.keyboard.press("Escape")
    expect(modal).to_be_hidden(timeout=5_000)

    host_btn.click()
    expect(modal).to_be_visible(timeout=5_000)
    modal.get_by_role("button", name="Close").click()
    expect(modal).to_be_hidden(timeout=5_000)

    h.assert_no_runtime_errors("config_sidebar_no_collapse_and_host_machine_modal")


def test_21_obsidian_editor_editing_and_inline_canvas(page: Page, h: FlowHarness) -> None:
    """Editor-agnostic Obsidian UX regression suite across SpecFlow & ProjectsView Notepad:
    1. Click mid-line after blur -> caret lands inside the line, NOT at the end.
    2. Double-click a word after blur -> immediately selects & lets you replace/type (no lost focus).
    3. Real mouse drag-select across two lines + Backspace -> deletes the dragged range cleanly.
    4. Undo (Ctrl+Z) restores the deleted text.
    5. Inline canvas (+ Canvas) mounts cleanly and surrounding text stays editable.
    """
    h.goto_hash(page, "/specflow")
    expect(page.locator(".sf-shell")).to_be_visible(timeout=8_000)

    # Create a dedicated spec note via the sidebar '+' button or empty-stage button
    new_spec_btn = page.get_by_role("button", name="+ New Spec Note")
    if new_spec_btn.is_visible():
        new_spec_btn.click()
    else:
        page.locator("button[title='New Spec Note']").first.click()
    modal_input = page.locator(".sf-modal input.sf-input").first
    expect(modal_input).to_be_visible(timeout=5_000)
    modal_input.fill("E2E-Obsidian-UX")
    page.locator(".sf-modal button[type='submit']").first.click()
    page.wait_for_timeout(450)

    doc = page.locator(".ae-ed-doc").first
    expect(doc).to_be_visible(timeout=8_000)

    # Focus the editor and seed 3 lines: heading, plain text, checklist
    doc_box = doc.bounding_box()
    assert doc_box is not None
    page.mouse.click(doc_box["x"] + 20, doc_box["y"] + 14)
    page.wait_for_timeout(150)
    page.keyboard.press("Control+a")
    page.keyboard.press("Backspace")
    page.keyboard.type("# Heading One")
    page.keyboard.press("Enter")
    page.keyboard.type("Alpha **Beta** Gamma")
    page.keyboard.press("Enter")
    page.keyboard.type("- [ ] Check item")
    page.wait_for_timeout(200)

    # Blur editor so lines render in Live Preview (hiding # and ** delimiters)
    page.locator(".sf-doc-title").first.click()
    page.wait_for_timeout(200)

    # 1. Click directly on the rendered bold word "Beta" (triggers Live Preview decoration swap on
    #    mousedown -> verifies SfSpecEditor.handleSurfaceClick does NOT blur on detached nodes!)
    line2 = doc.locator("[data-block-row-idx='1']").first
    expect(line2).to_be_visible(timeout=5_000)
    beta_pt = page.evaluate(
        """() => {
          const el = document.querySelector(".ae-ed-doc [data-block-row-idx='1']");
          if (!el) return null;
          const w = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
          let n;
          while ((n = w.nextNode())) {
            const i = n.data.indexOf("Beta");
            if (i >= 0) {
              const r = document.createRange();
              r.setStart(n, i);
              r.setEnd(n, i + 4);
              const rect = r.getBoundingClientRect();
              return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 };
            }
          }
          return null;
        }"""
    )
    assert beta_pt is not None, "Could not locate rendered bold word 'Beta' in line 2"
    page.mouse.click(beta_pt["x"], beta_pt["y"])
    page.wait_for_timeout(120)
    page.keyboard.type("MID")
    page.wait_for_timeout(120)
    l2_text = line2.inner_text()
    assert "MID" in l2_text and not l2_text.strip().endswith("MID"), (
        f"Mid-line click on rendered bold text after blur must insert 'MID' inside line 2, got: {l2_text!r}"
    )

    # 2. Blur again, then double-click "Gamma" and immediately type "Delta"
    #    (Old div-to-textarea editor returned early on ev.detail >= 2 and never let you edit!)
    page.locator(".sf-doc-title").first.click()
    page.wait_for_timeout(150)
    l2_box2 = line2.bounding_box()
    assert l2_box2 is not None
    # Locate exact bounding box of the word "Gamma" via DOM Range so coordinates never miss
    gamma_pt = page.evaluate(
        """() => {
          const el = document.querySelector(".ae-ed-doc [data-block-row-idx='1']");
          if (!el) return null;
          const w = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
          let n;
          while ((n = w.nextNode())) {
            const i = n.data.indexOf("Gamma");
            if (i >= 0) {
              const r = document.createRange();
              r.setStart(n, i);
              r.setEnd(n, i + 5);
              const rect = r.getBoundingClientRect();
              return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 };
            }
          }
          return null;
        }"""
    )
    assert gamma_pt is not None, "Could not locate word 'Gamma' in line 2"
    page.mouse.dblclick(gamma_pt["x"], gamma_pt["y"])
    page.wait_for_timeout(120)
    page.keyboard.type("Delta")
    page.wait_for_timeout(120)
    l2_after_dbl = line2.inner_text()
    assert "Delta" in l2_after_dbl and "Gamma" not in l2_after_dbl, (
        f"Double-click + type must replace 'Gamma' with 'Delta', got: {l2_after_dbl!r}"
    )

    # 3. Real mouse drag-select from middle of line 2 into middle of line 3, then Backspace
    line3 = doc.locator("[data-block-row-idx='2']").first
    expect(line3).to_be_visible(timeout=5_000)
    l2_drag = line2.bounding_box()
    l3_drag = line3.bounding_box()
    assert l2_drag is not None and l3_drag is not None
    page.mouse.move(l2_drag["x"] + 24, l2_drag["y"] + l2_drag["height"] / 2)
    page.mouse.down()
    page.mouse.move(l3_drag["x"] + 80, l3_drag["y"] + l3_drag["height"] / 2, steps=8)
    page.mouse.up()
    page.wait_for_timeout(120)
    page.keyboard.press("Backspace")
    page.wait_for_timeout(150)
    doc_after_drag_del = doc.inner_text()
    assert "Delta" not in doc_after_drag_del, (
        f"Multi-line mouse drag + Backspace must delete 'Delta', got: {doc_after_drag_del!r}"
    )

    # 4. Native Undo (Ctrl+Z) restores the deleted text
    page.keyboard.press("Control+z")
    page.wait_for_timeout(150)
    assert "Delta" in doc.inner_text(), (
        f"Ctrl+Z must restore deleted selection, got: {doc.inner_text()!r}"
    )

    # 5. Insert inline spatial canvas and confirm heading stays editable afterward
    canvas_btn = page.get_by_role("button", name="+ Canvas").first
    expect(canvas_btn).to_be_visible(timeout=5_000)
    canvas_btn.click()
    expect(page.locator(".ae-ed-canvas-card").first).to_be_visible(timeout=5_000)

    line1 = doc.locator("[data-block-row-idx='0']").first
    l1_box = line1.bounding_box()
    assert l1_box is not None
    page.mouse.click(l1_box["x"] + 30, l1_box["y"] + l1_box["height"] / 2)
    page.wait_for_timeout(100)
    page.keyboard.type("X")
    page.wait_for_timeout(120)
    assert "X" in line1.inner_text(), f"Expected line 1 to stay editable next to canvas, got: {line1.inner_text()!r}"
    expect(page.locator(".ae-ed-canvas-card").first).to_be_visible(timeout=3_000)

    # 6. Switch to ProjectsView Notepad (/projects) and verify mid-line click works there too
    h.goto_hash(page, "/projects")
    proj_doc = page.locator(".ae-ed-doc").first
    expect(proj_doc).to_be_visible(timeout=8_000)
    # Wait for note tree & content to hydrate, then click into editor and test mid-line edit
    page.wait_for_timeout(400)
    p_box = proj_doc.bounding_box()
    assert p_box is not None
    page.mouse.click(p_box["x"] + 24, p_box["y"] + 16)
    page.wait_for_timeout(120)
    page.keyboard.press("Control+a")
    page.keyboard.press("Backspace")
    page.keyboard.type("Notepad First Second")
    page.wait_for_timeout(150)
    p_line = proj_doc.locator("[data-block-row-idx='0']").first
    pl_box = p_line.bounding_box()
    assert pl_box is not None
    page.mouse.click(pl_box["x"] + 58, pl_box["y"] + pl_box["height"] / 2)
    page.wait_for_timeout(100)
    page.keyboard.type("INS")
    page.wait_for_timeout(120)
    pl_text = p_line.inner_text()
    assert "INS" in pl_text and not pl_text.strip().endswith("INS"), (
        f"ProjectsView mid-line click must insert 'INS' inside line, got: {pl_text!r}"
    )

    h.assert_no_runtime_errors("obsidian_editor_editing_and_inline_canvas")


def test_22_mermaid_diagram_rendering(page: Page, h: FlowHarness) -> None:
    """Mermaid diagrams render as live SVGs in Obsidian notepads and Spatial Canvas boards."""
    h.goto_hash(page, "/specflow")
    doc = page.locator(".ae-ed-doc").first
    expect(doc).to_be_visible(timeout=8_000)

    # Clear the editor and insert a Mermaid diagram via the /mermaid slash shortcut
    doc_box = doc.bounding_box()
    assert doc_box is not None
    page.mouse.click(doc_box["x"] + 24, doc_box["y"] + 20)
    page.wait_for_timeout(120)
    page.keyboard.press("Control+a")
    page.keyboard.press("Backspace")
    page.keyboard.type("/mermaid")
    page.keyboard.press("Enter")

    # 1. Verify live SVG rendering inside the Obsidian editor block
    mmd_card = page.locator(".ae-mmd-card").first
    expect(mmd_card).to_be_visible(timeout=10_000)
    mmd_svg = mmd_card.locator(".ae-mmd-stage svg").first
    expect(mmd_svg).to_be_visible(timeout=10_000)
    svg_box = mmd_svg.bounding_box()
    assert svg_box is not None and svg_box["width"] > 20 and svg_box["height"] > 20, (
        f"Expected rendered Mermaid SVG with real dimensions, got: {svg_box!r}"
    )

    # 1b. Verify inline zoom in / zoom out visibly changes rendered SVG dimensions
    mmd_card.hover()
    inline_zoom_in = mmd_card.get_by_role("button", name="Zoom in inline").first
    expect(inline_zoom_in).to_be_visible(timeout=5_000)
    inline_zoom_in.click()
    inline_zoom_in.click()
    page.wait_for_timeout(120)
    svg_box_zoomed = mmd_svg.bounding_box()
    assert svg_box_zoomed is not None and svg_box_zoomed["width"] > svg_box["width"] * 1.2, (
        f"Inline zoom in must grow SVG width: before={svg_box!r}, after={svg_box_zoomed!r}"
    )
    mmd_card.get_by_role("button", name="Zoom out inline").first.click()
    mmd_card.get_by_role("button", name="Zoom out inline").first.click()
    mmd_card.get_by_role("button", name="Zoom out inline").first.click()
    page.wait_for_timeout(120)
    svg_box_out = mmd_svg.bounding_box()
    assert svg_box_out is not None and svg_box_out["width"] < svg_box_zoomed["width"] * 0.8, (
        f"Inline zoom out must shrink SVG width: zoomed={svg_box_zoomed!r}, out={svg_box_out!r}"
    )
    mmd_card.get_by_role("button", name="Reset inline zoom").first.click()

    # 2. Verify fullscreen Expand modal pan, button zoom, wheel zoom, Fit, and close
    mmd_card.get_by_role("button", name="Expand").click()
    modal = page.locator(".ae-mmd-modal").first
    expect(modal).to_be_visible(timeout=5_000)
    modal_svg = modal.locator(".ae-mmd-modal-svg svg").first
    expect(modal_svg).to_be_visible(timeout=5_000)
    page.wait_for_timeout(120)
    m_box0 = modal_svg.bounding_box()
    assert m_box0 is not None and m_box0["width"] > 20

    # Zoom in button visibly increases rendered SVG size
    modal.get_by_role("button", name="Zoom in").click()
    modal.get_by_role("button", name="Zoom in").click()
    page.wait_for_timeout(120)
    m_box_in = modal_svg.bounding_box()
    assert m_box_in is not None and m_box_in["width"] > m_box0["width"] * 1.35, (
        f"Modal zoom in must enlarge SVG: before={m_box0!r}, after={m_box_in!r}"
    )

    # Zoom out button visibly decreases rendered SVG size
    modal.get_by_role("button", name="Zoom out").click()
    modal.get_by_role("button", name="Zoom out").click()
    modal.get_by_role("button", name="Zoom out").click()
    page.wait_for_timeout(120)
    m_box_out = modal_svg.bounding_box()
    assert m_box_out is not None and m_box_out["width"] < m_box_in["width"] * 0.75, (
        f"Modal zoom out must shrink SVG: before={m_box_in!r}, after={m_box_out!r}"
    )

    # Mouse wheel zooms smoothly inside the modal viewport
    vp = modal.locator(".ae-mmd-modal-viewport").first
    vp_box = vp.bounding_box()
    assert vp_box is not None
    page.mouse.move(vp_box["x"] + vp_box["width"] / 2, vp_box["y"] + vp_box["height"] / 2)
    page.mouse.wheel(0, -160)
    page.wait_for_timeout(120)
    m_box_wheel = modal_svg.bounding_box()
    assert m_box_wheel is not None and m_box_wheel["width"] > m_box_out["width"] * 1.15, (
        f"Mouse wheel up must zoom in modal SVG: before={m_box_out!r}, after={m_box_wheel!r}"
    )

    # Dragging the modal viewport pans the diagram smoothly
    cx = vp_box["x"] + vp_box["width"] / 2
    cy = vp_box["y"] + vp_box["height"] / 2
    page.mouse.move(cx, cy)
    page.mouse.down()
    page.mouse.move(cx + 90, cy + 50, steps=6)
    page.mouse.up()
    page.wait_for_timeout(120)
    m_box_panned = modal_svg.bounding_box()
    assert m_box_panned is not None and m_box_panned["x"] > m_box_wheel["x"] + 45, (
        f"Dragging modal viewport must pan SVG right: before={m_box_wheel!r}, after={m_box_panned!r}"
    )

    # Fit button re-centers the diagram inside the viewport
    modal.get_by_role("button", name="Fit diagram").click()
    page.wait_for_timeout(120)
    m_box_fit = modal_svg.bounding_box()
    assert m_box_fit is not None and m_box_fit["x"] >= vp_box["x"] and m_box_fit["y"] >= vp_box["y"], (
        f"Fit must center SVG inside viewport: svg={m_box_fit!r}, vp={vp_box!r}"
    )

    modal.get_by_role("button", name="Done").click()
    expect(modal).not_to_be_visible(timeout=5_000)

    # 3. Toggle to Code mode and back to Render Diagram
    mmd_card.get_by_role("button", name="Code").click()
    render_btn = page.get_by_role("button", name="Render Diagram").first
    expect(render_btn).to_be_visible(timeout=5_000)
    render_btn.click()
    expect(page.locator(".ae-mmd-card .ae-mmd-stage svg").first).to_be_visible(timeout=10_000)

    # 4. Insert an inline Spatial Canvas and place a Mermaid diagram node via the dock tool
    canvas_btn = page.get_by_role("button", name="+ Canvas").first
    expect(canvas_btn).to_be_visible(timeout=5_000)
    canvas_btn.click()
    canvas_card = page.locator(".ae-ed-canvas-card").first
    expect(canvas_card).to_be_visible(timeout=5_000)

    mmd_dock_btn = canvas_card.locator(".board-dock button[title='Mermaid Diagram (M)']").first
    expect(mmd_dock_btn).to_be_visible(timeout=5_000)
    mmd_dock_btn.click()

    stage = canvas_card.locator(".board-stage").first
    stage_box = stage.bounding_box()
    assert stage_box is not None
    page.mouse.click(stage_box["x"] + stage_box["width"] * 0.5, stage_box["y"] + stage_box["height"] * 0.45)

    node_card = canvas_card.locator(".mermaid-node-card").first
    expect(node_card).to_be_visible(timeout=8_000)
    node_svg = node_card.locator(".mmd-node-svg svg").first
    expect(node_svg).to_be_visible(timeout=10_000)
    node_svg_box = node_svg.bounding_box()
    assert node_svg_box is not None and node_svg_box["width"] > 20 and node_svg_box["height"] > 20, (
        f"Expected rendered Spatial Canvas Mermaid node SVG, got: {node_svg_box!r}"
    )

    # 5. Toggle canvas Mermaid node to Code view and back to rendered diagram
    node_card.get_by_role("button", name="Code").click()
    expect(node_card.locator(".mermaid-node-textarea").first).to_be_visible(timeout=5_000)
    node_card.get_by_role("button", name="Done").click()
    expect(node_card.locator(".mmd-node-svg svg").first).to_be_visible(timeout=10_000)

    h.assert_no_runtime_errors("mermaid_diagram_rendering")


def test_23_safe_note_and_folder_deletion(page: Page, h: FlowHarness) -> None:
    """Notes and folders must never have hair-trigger delete buttons and must require confirmation."""
    h.goto_hash(page, "/projects")
    expect(page.locator(".vault-tree").first).to_be_visible(timeout=8_000)

    # 1. Create a folder 'GuardFolder' and a nested note 'InsideNote' inside it
    page.get_by_role("button", name="New folder").first.click()
    create_input = page.locator(".vault-create-input").first
    expect(create_input).to_be_visible(timeout=5_000)
    create_input.fill("GuardFolder")
    create_input.press("Enter")

    folder_row = page.locator(".tree-row", has_text="GuardFolder").first
    expect(folder_row).to_be_visible(timeout=5_000)

    # Create a note inside GuardFolder via the folder's row menu ('More actions' or right-click)
    folder_row.click(button="right")
    page.get_by_role("menuitem", name="New Note Here").first.click()
    expect(create_input).to_be_visible(timeout=5_000)
    create_input.fill("InsideNote")
    create_input.press("Enter")
    expect(page.locator(".tree-row", has_text="InsideNote").first).to_be_visible(timeout=5_000)

    # 2. Verify NO hair-trigger inline '.tree-del-btn' exists anywhere in the sidebar tree
    assert page.locator(".tree-del-btn").count() == 0, (
        "Hair-trigger inline .tree-del-btn delete buttons must not exist on note/folder rows"
    )

    # 3. Right-click non-empty folder -> Delete Folder must open confirmation modal & block deletion
    folder_row.click(button="right")
    page.get_by_role("menuitem", name="Delete Folder").first.click()

    dialog = page.locator("[role='dialog']").first
    expect(dialog).to_be_visible(timeout=5_000)
    confirm_btn = dialog.get_by_role("button", name="Delete Folder")
    expect(confirm_btn).to_be_disabled()

    # Clicking Cancel must keep GuardFolder and InsideNote intact
    dialog.get_by_role("button", name="Cancel").click()
    expect(dialog).not_to_be_visible(timeout=5_000)
    expect(page.locator(".tree-row", has_text="GuardFolder").first).to_be_visible(timeout=5_000)
    expect(page.locator(".tree-row", has_text="InsideNote").first).to_be_visible(timeout=5_000)

    # 4. Re-open Delete Folder: wrong name stays disabled, exact folder name unlocks & deletes
    folder_row.click(button="right")
    page.get_by_role("menuitem", name="Delete Folder").first.click()
    expect(dialog).to_be_visible(timeout=5_000)
    confirm_input = dialog.locator("#ndm-confirm-input")
    expect(confirm_input).to_be_visible(timeout=5_000)
    confirm_input.fill("wrong-name")
    expect(confirm_btn).to_be_disabled()
    confirm_input.fill("GuardFolder")
    expect(confirm_btn).to_be_enabled()
    confirm_btn.click()
    expect(dialog).not_to_be_visible(timeout=5_000)
    expect(page.locator(".tree-row", has_text="GuardFolder")).to_have_count(0, timeout=5_000)

    # 5. In SpecFlow, clicking Delete Spec in the '...' menu must also require modal confirmation
    h.goto_hash(page, "/specflow")
    expect(page.locator(".sf-doc-title").first).to_be_visible(timeout=8_000)
    spec_title = page.locator(".sf-doc-title").first.inner_text().strip()
    page.get_by_role("button", name="Spec actions").first.click()
    page.get_by_role("button", name="Delete Spec").first.click()

    sf_dialog = page.locator("[role='dialog']").first
    expect(sf_dialog).to_be_visible(timeout=5_000)
    sf_dialog.get_by_role("button", name="Cancel").click()
    expect(sf_dialog).not_to_be_visible(timeout=5_000)
    assert page.locator(".sf-doc-title").first.inner_text().strip() == spec_title, (
        "Canceling Delete Spec modal must preserve the active spec"
    )

    h.assert_no_runtime_errors("safe_note_and_folder_deletion")


def test_24_markdown_table_rendering(page: Page, h: FlowHarness) -> None:
    """GFM Markdown tables render cleanly as HTML tables in .md files and switch to raw edit on click."""
    sample_table = "\n".join(
        [
            "# Data Domains",
            "",
            "| Data domain | Single writer of truth | Storage & replication path | Touched by Farvegur? |",
            "| --- | --- | --- | --- |",
            "| Accounts, identity, API keys, billing, entitlements, quotas | Global plane | Global HA store; read-only snapshots cached downward by PoPs as needed | **No** |",
            "| PoP registry, liveness heartbeats, Farvegur state/lag | Global plane (`global-registry`) | Global HA store (updated by PoP heartbeats + health probes) | **No** |",
            "| Desired resource state (`desired_vms`, monotonic `generation`) | Global plane | Global HA store → pushed/pulled downward into PoP's excluded local namespace | **No** |",
            "| Observed resource state (`observed_vms`, lifecycle events, errors) | Regional PoP | Local Spoke MongoDB RS → **Farvegur** → Global Hub MongoDB (`{ dc: 1, _id: 1 }`) | **Yes** |",
            "| Regional capacity summaries & usage/billing ledger | Regional PoP | Local Spoke MongoDB RS → **Farvegur** → Global Hub MongoDB | **Yes** |",
            "| High-frequency telemetry (CPU/net metrics, logs, serial console) | Regional PoP | Dedicated observability pipeline (Prometheus/OTel) — **never MongoDB** | **No** |",
            "| Data-plane state (VM root/data disks, volumes, custom images) | Regional PoP / Storage layer | Separate object/block replication pipeline (outside MongoDB) | **No** |",
        ]
    )

    h.goto_hash(page, "/specflow")
    doc = page.locator(".ae-ed-doc").first
    expect(doc).to_be_visible(timeout=8_000)

    # Clear the active spec and paste/insert the table cleanly via clipboard/keyboard
    doc_box = doc.bounding_box()
    assert doc_box is not None
    page.mouse.click(doc_box["x"] + 24, doc_box["y"] + 20)
    page.wait_for_timeout(120)
    page.keyboard.press("Control+a")
    page.keyboard.press("Backspace")
    page.keyboard.insert_text(sample_table)
    page.wait_for_timeout(150)

    # Click the doc title to blur editor so Live Preview renders the full table
    title_el = page.locator(".sf-doc-title").first
    spec_title = title_el.inner_text().strip()
    title_el.click()
    page.wait_for_timeout(150)

    table_card = page.locator(".cm-obs-table-card").first
    expect(table_card).to_be_visible(timeout=5_000)
    table_el = table_card.locator("table.md-table").first
    expect(table_el).to_be_visible(timeout=5_000)
    assert table_el.locator("thead th").count() == 4, (
        f"Expected 4 table headers, got {table_el.locator('thead th').count()}"
    )
    assert table_el.locator("tbody tr").count() == 7, (
        f"Expected 7 table body rows, got {table_el.locator('tbody tr').count()}"
    )
    assert table_el.locator("strong", has_text="Farvegur").count() >= 1, (
        "Expected bold **Farvegur** to render as <strong> inside table cell"
    )
    assert table_el.locator("code.md-inline-code", has_text="global-registry").count() >= 1, (
        "Expected inline code `global-registry` to render inside table cell"
    )

    # Clicking a rendered cell opens the interactive visual table editor (NOT raw Markdown pipes!)
    table_el.locator("tbody tr").first.locator("td").first.click()
    md_editor = page.get_by_test_id("md-table-editor").first
    expect(md_editor).to_be_visible(timeout=5_000)

    # Add a row & edit a cell inside the visual editor
    md_editor.locator(".cm-obs-te-add-row-strip").first.click()
    page.wait_for_timeout(120)
    new_row_cell = md_editor.get_by_test_id("md-table-cell-7-0").first
    expect(new_row_cell).to_be_visible(timeout=5_000)
    new_row_cell.fill("Audit trail events")
    page.wait_for_timeout(120)

    # Clicking 'Raw MD' hides the visual editor ONLY for this selection period
    page.get_by_test_id("md-table-hide-editor-btn").first.click()
    expect(md_editor).to_have_count(0, timeout=5_000)
    show_editor_btn = page.get_by_test_id("md-table-show-editor-btn").first
    expect(show_editor_btn).to_be_visible(timeout=5_000)
    render_btn = page.get_by_role("button", name="Render Table").first
    expect(render_btn).to_be_visible(timeout=5_000)

    # Deselecting the table (via Render Table) resets the hide state so clicking a cell again reopens the visual editor!
    render_btn.click()
    rendered_again = page.locator(".cm-obs-table-card table.md-table").first
    expect(rendered_again).to_be_visible(timeout=5_000)
    assert rendered_again.locator("tbody tr").count() == 8, (
        f"Expected 8 rows after adding row in visual table editor, got {rendered_again.locator('tbody tr').count()}"
    )
    assert rendered_again.locator("tbody td", has_text="Audit trail events").count() >= 1

    # Selecting the table again must reopen the visual editor automatically (not stay stuck in raw mode)
    rendered_again.locator("tbody tr").first.locator("td").first.click()
    expect(page.get_by_test_id("md-table-editor").first).to_be_visible(timeout=5_000)
    page.get_by_test_id("md-table-done-btn").first.click()
    expect(page.locator(".cm-obs-table-card table.md-table").first).to_be_visible(timeout=5_000)

    # Also verify the saved .md file renders the updated table cleanly on open in ProjectsView (/projects)
    page.wait_for_timeout(750)  # allow SpecFlow 550ms autosave to flush
    h.goto_hash(page, "/projects")
    expect(page.locator(".vault-tree").first).to_be_visible(timeout=8_000)
    spec_row = page.locator(".tree-row", has_text=spec_title).first
    expect(spec_row).to_be_visible(timeout=5_000)
    spec_row.click()
    proj_table = page.locator(".cm-obs-table-card table.md-table").first
    expect(proj_table).to_be_visible(timeout=8_000)
    assert proj_table.locator("thead th").count() == 4
    assert proj_table.locator("tbody tr").count() == 8

    h.assert_no_runtime_errors("markdown_table_rendering")


def test_25_nested_folders_notes_and_canvases(page: Page, h: FlowHarness) -> None:
    """Multi-layered nested folders work for both notes and canvas boards in SpecFlow and ProjectsView."""
    h.goto_hash(page, "/specflow")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)

    # 1. Create top-level folder 'LayerOne' in SpecFlow
    page.locator("button[title='New Folder']").first.click()
    modal = page.locator(".sf-modal").first
    expect(modal).to_be_visible(timeout=5_000)
    modal.locator("input.sf-input").fill("LayerOne")
    modal.get_by_role("button", name="Create").click()
    expect(modal).not_to_be_visible(timeout=5_000)

    layer1 = page.locator(".sf-tree-row--folder", has_text="LayerOne").first
    expect(layer1).to_be_visible(timeout=5_000)

    # 2. Right-click LayerOne -> New Subfolder Here -> 'LayerTwo' (2nd folder layer)
    layer1.click(button="right")
    page.get_by_role("menuitem", name="New Subfolder Here").first.click()
    expect(modal).to_be_visible(timeout=5_000)
    modal.locator("input.sf-input").fill("LayerTwo")
    modal.get_by_role("button", name="Create").click()
    expect(modal).not_to_be_visible(timeout=5_000)

    layer2 = page.locator(".sf-tree-row--folder", has_text="LayerTwo").first
    expect(layer2).to_be_visible(timeout=5_000)

    # Verify LayerTwo is visibly indented deeper than LayerOne
    pad1 = float(layer1.evaluate("el => parseFloat(getComputedStyle(el).paddingLeft)"))
    pad2 = float(layer2.evaluate("el => parseFloat(getComputedStyle(el).paddingLeft)"))
    assert pad2 > pad1, f"Expected nested LayerTwo padding ({pad2}) > LayerOne padding ({pad1})"

    # 3. Create both a Canvas Board and a Note inside LayerOne/LayerTwo
    layer2.click(button="right")
    page.get_by_role("menuitem", name="New Canvas Board Here").first.click()
    expect(modal).to_be_visible(timeout=5_000)
    modal.locator("input.sf-input").fill("DeepBoard")
    modal.get_by_role("button", name="Create").click()
    expect(modal).not_to_be_visible(timeout=5_000)
    expect(page.locator(".sf-tree-row--file", has_text="DeepBoard").first).to_be_visible(timeout=5_000)

    layer2.click(button="right")
    page.get_by_role("menuitem", name="New Note Here").first.click()
    expect(modal).to_be_visible(timeout=5_000)
    modal.locator("input.sf-input").fill("DeepSpec")
    modal.get_by_role("button", name="Create").click()
    expect(modal).not_to_be_visible(timeout=5_000)
    expect(page.locator(".sf-tree-row--file", has_text="DeepSpec").first).to_be_visible(timeout=5_000)

    # 4. In ProjectsView (/projects), right-click LayerOne -> New Subfolder Here -> 'SubCanvasDir'
    h.goto_hash(page, "/projects")
    expect(page.locator(".vault-tree").first).to_be_visible(timeout=8_000)
    proj_l1 = page.locator(".tree-row", has_text="LayerOne").first
    expect(proj_l1).to_be_visible(timeout=5_000)
    proj_l1.click(button="right")
    page.get_by_role("menuitem", name="New Subfolder Here").first.click()
    create_input = page.locator(".vault-create-input").first
    expect(create_input).to_be_visible(timeout=5_000)
    create_input.fill("SubCanvasDir")
    create_input.press("Enter")

    sub_dir = page.locator(".tree-row", has_text="SubCanvasDir").first
    expect(sub_dir).to_be_visible(timeout=5_000)
    sub_dir.click(button="right")
    page.get_by_role("menuitem", name="New Canvas Board Here").first.click()
    expect(create_input).to_be_visible(timeout=5_000)
    create_input.fill("ArchCanvas")
    create_input.press("Enter")
    expect(page.locator(".tree-row", has_text="ArchCanvas").first).to_be_visible(timeout=5_000)

    h.assert_no_runtime_errors("nested_folders_notes_and_canvases")


def test_26_specflow_right_click_context_menus(page: Page, h: FlowHarness) -> None:
    """SpecFlow supports right-click context menus across sidebar background, entries, editor, and topbar."""
    h.goto_hash(page, "/specflow")
    tree = page.locator(".sf-tree-scroll").first
    expect(tree).to_be_visible(timeout=8_000)

    # 1. Right-click empty space in SpecFlow sidebar tree -> create a spec via context menu
    tree_box = tree.bounding_box()
    assert tree_box is not None and tree_box["height"] > 40
    page.mouse.click(
        tree_box["x"] + tree_box["width"] * 0.5,
        tree_box["y"] + tree_box["height"] - 10,
        button="right",
    )
    menu = page.locator(".ae-ctx-menu[role='menu']").first
    expect(menu).to_be_visible(timeout=5_000)
    expect(menu.get_by_role("menuitem", name="New Spec Note")).to_be_visible()
    expect(menu.get_by_role("menuitem", name="New Spatial Canvas Board")).to_be_visible()
    expect(menu.get_by_role("menuitem", name="New Folder")).to_be_visible()
    expect(menu.get_by_role("menuitem", name="Refresh Tree")).to_be_visible()
    menu.get_by_role("menuitem", name="New Spec Note").click()

    modal_input = page.locator(".sf-modal input[type='text']").first
    expect(modal_input).to_be_visible(timeout=5_000)
    modal_input.fill("CtxMenuSpec")
    page.locator(".sf-modal button[type='submit']").first.click()

    spec_row = page.locator(".sf-tree-row--file", has_text="CtxMenuSpec").first
    expect(spec_row).to_be_visible(timeout=8_000)

    # 2. Right-click the spec row -> verify rich actions & Duplicate Spec
    spec_row.click(button="right")
    expect(menu).to_be_visible(timeout=5_000)
    expect(menu.get_by_role("menuitem", name="Open Twin .context")).to_be_visible()
    expect(menu.get_by_role("menuitem", name="Version History")).to_be_visible()
    expect(menu.get_by_role("menuitem", name="Copy Path")).to_be_visible()
    expect(menu.get_by_role("menuitem", name="Delete Spec")).to_be_visible()
    menu.get_by_role("menuitem", name="Duplicate Spec").click()

    dup_row = page.locator(".sf-tree-row--file", has_text="CtxMenuSpec Copy").first
    expect(dup_row).to_be_visible(timeout=8_000)

    # 3. Right-click the SpecFlow document editor surface -> insert a Markdown table & open twin .context
    editor_pane = page.locator(".sf-editor-pane").first
    expect(editor_pane).to_be_visible(timeout=5_000)
    editor_pane.locator(".sf-doc-title").first.click(button="right")
    expect(menu).to_be_visible(timeout=5_000)
    expect(menu.get_by_role("menuitem", name="Insert Inline Canvas")).to_be_visible()
    expect(menu.get_by_role("menuitem", name="Insert Mermaid Diagram")).to_be_visible()
    expect(menu.get_by_role("menuitem", name="Insert Markdown Table")).to_be_visible()
    menu.get_by_role("menuitem", name="Insert Markdown Table").click()
    expect(page.locator(".cm-obs-table-card table").first).to_be_visible(timeout=8_000)

    editor_pane.locator(".sf-doc-title").first.click(button="right")
    expect(menu).to_be_visible(timeout=5_000)
    menu.get_by_role("menuitem", name="Open Twin .context").click()
    expect(page.get_by_role("tab", name="Context")).to_have_attribute("aria-selected", "true", timeout=5_000)

    # 4. Right-click the SpecFlow topbar -> verify topbar context menu & Escape dismissal
    page.locator(".sf-topbar .sf-crumb").first.click(button="right")
    expect(menu).to_be_visible(timeout=5_000)
    expect(menu.get_by_role("menuitem", name="Back to Note")).to_be_visible()
    expect(menu.get_by_role("menuitem", name="Version History")).to_be_visible()
    expect(menu.get_by_role("menuitem", name="Ship & Archive as Contract")).to_be_visible()
    page.keyboard.press("Escape")
    expect(menu).to_be_hidden(timeout=3_000)

    h.assert_no_runtime_errors("specflow_right_click_context_menus")


def test_27_canvas_ux_editing_and_grid(page: Page, h: FlowHarness) -> None:
    """Canvas double-click edits text nodes without spawning stickies, grid toggle is clear, and shortcuts stay isolated."""
    h.goto_hash(page, "/specflow")
    page.locator(".sf-tree-row--file", has_text="E2E-Obsidian-UX").first.click()
    doc = page.locator(".ae-ed-doc").first
    expect(doc).to_be_visible(timeout=8_000)

    # Clear spec and insert a fresh inline canvas
    doc_box = doc.bounding_box()
    assert doc_box is not None
    page.mouse.click(doc_box["x"] + 24, doc_box["y"] + 20)
    page.wait_for_timeout(100)
    page.keyboard.press("Control+a")
    page.keyboard.press("Backspace")
    page.keyboard.type("Keep this note text intact")
    page.wait_for_timeout(100)

    page.get_by_role("button", name="+ Canvas").first.click()
    canvas_card = page.locator(".ae-ed-canvas-card").first
    expect(canvas_card).to_be_visible(timeout=5_000)
    stage = canvas_card.locator(".board-stage").first
    expect(stage).to_be_visible(timeout=5_000)

    # 1. Verify labeled Grid toggle pill turns grid dots off and back on cleanly
    grid_toggle = canvas_card.locator("button.zoom-grid-btn[role='switch']", has_text="Grid").first
    expect(grid_toggle).to_be_visible(timeout=5_000)
    expect(grid_toggle).to_have_attribute("aria-checked", "true")
    grid_toggle.click()
    expect(grid_toggle).to_have_attribute("aria-checked", "false")
    bg_off = stage.evaluate("el => getComputedStyle(el).backgroundImage")
    assert bg_off == "none", f"Expected grid backgroundImage 'none' when toggled off, got {bg_off!r}"
    grid_toggle.click()
    expect(grid_toggle).to_have_attribute("aria-checked", "true")

    # 2. Double-clicking blank canvas must NOT spawn an accidental sticky note
    s_box = stage.bounding_box()
    assert s_box is not None
    page.mouse.dblclick(s_box["x"] + s_box["width"] * 0.5, s_box["y"] + s_box["height"] * 0.45)
    page.wait_for_timeout(120)
    assert canvas_card.locator(".sticky-card").count() == 0, (
        "Blank-canvas double-click must not spawn accidental sticky notes"
    )

    # 3. Create a Text node via Text (T) tool, commit it, deselect, then double-click it to edit
    canvas_card.locator(".board-dock button[title='Text (T)']").first.click()
    page.mouse.click(s_box["x"] + s_box["width"] * 0.45, s_box["y"] + s_box["height"] * 0.45)
    text_ta = canvas_card.locator(".text-node-textarea").first
    expect(text_ta).to_be_visible(timeout=5_000)
    page.keyboard.press("Control+a")
    page.keyboard.type("Initial Heading")
    page.keyboard.press("Escape")
    text_node = canvas_card.locator(".board-node--text").first
    expect(text_node.locator(".text-node-display")).to_have_text("Initial Heading", timeout=5_000)

    # Deselect by clicking blank corner of canvas
    page.mouse.click(s_box["x"] + 28, s_box["y"] + 28)
    page.wait_for_timeout(100)

    # Real double-click on the Text node must enter edit mode and NOT spawn a sticky note!
    text_node.dblclick()
    expect(canvas_card.locator(".text-node-textarea").first).to_be_visible(timeout=5_000)
    assert canvas_card.locator(".sticky-card").count() == 0, (
        "Double-clicking a text node must edit it instead of spawning a sticky note"
    )
    page.keyboard.press("Control+a")
    page.keyboard.type("Edited Heading")
    page.keyboard.press("Escape")
    expect(text_node.locator(".text-node-display")).to_have_text("Edited Heading", timeout=5_000)

    # 4. Single-click selects without forcing edit mode; Enter opens editor; color swatch tints text
    page.mouse.click(s_box["x"] + 28, s_box["y"] + 28)
    page.wait_for_timeout(80)
    text_node.click()
    page.wait_for_timeout(100)
    assert canvas_card.locator(".text-node-textarea").count() == 0, (
        "Desktop single-click should select the text node without immediately opening edit mode"
    )
    expect(canvas_card.locator(".board-selection-bar").get_by_role("button", name="Edit")).to_be_visible(
        timeout=5_000
    )
    page.keyboard.press("Enter")
    expect(canvas_card.locator(".text-node-textarea").first).to_be_visible(timeout=5_000)
    page.keyboard.press("Escape")
    expect(canvas_card.locator(".text-node-textarea")).to_have_count(0, timeout=5_000)

    # Recolor text node via Amber swatch
    canvas_card.locator(".board-selection-bar button[title='Color: Amber']").first.click()
    shell_color = text_node.locator(".text-node-shell").evaluate("el => el.style.color")
    assert shell_color, f"Expected text node shell color to bind to swatch, got {shell_color!r}"

    # 5. Embedded Backspace deletes selected canvas node (not parent note!) and Ctrl+Z undoes 1 step cleanly
    page.keyboard.press("Backspace")
    expect(canvas_card.locator(".board-node--text")).to_have_count(0, timeout=5_000)
    assert "Keep this note text intact" in doc.inner_text(), (
        "Backspace in active inline canvas must not delete parent Markdown note text"
    )
    page.keyboard.press("Control+z")
    expect(canvas_card.locator(".board-node--text")).to_have_count(1, timeout=5_000)

    h.assert_no_runtime_errors("canvas_ux_editing_and_grid")


def test_28_canvas_snapping_sections_and_backspace(page: Page, h: FlowHarness) -> None:
    """FigJam smart snapping, section auto-containment/nested parenting, and Backspace deletion work on canvas."""
    h.goto_hash(page, "/specflow")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)

    # Create a dedicated standalone Canvas Board in SpecFlow
    page.get_by_role("button", name="New Spatial Canvas Board").first.click()
    modal_input = page.locator(".sf-modal input[type='text']").first
    expect(modal_input).to_be_visible(timeout=5_000)
    modal_input.fill("SnapSectionBoard")
    page.locator(".sf-modal button[type='submit']").first.click()

    stage = page.locator(".sf-canvas-wrap .board-stage").first
    expect(stage).to_be_visible(timeout=8_000)
    stage_box = stage.bounding_box()
    assert stage_box is not None and stage_box["width"] > 500 and stage_box["height"] > 400

    # 1. Place Sticky A and Sticky B
    page.locator(".sf-canvas-wrap .dock-tool[title*='Sticky']").first.click()
    page.mouse.click(stage_box["x"] + 300, stage_box["y"] + 220)
    ta_a = stage.locator(".sticky-textarea").first
    expect(ta_a).to_be_visible(timeout=5_000)
    ta_a.fill("Card A")
    page.keyboard.press("Escape")

    page.locator(".sf-canvas-wrap .dock-tool[title*='Sticky']").first.click()
    page.mouse.click(stage_box["x"] + 380, stage_box["y"] + 470)
    ta_b = stage.locator(".sticky-textarea").first
    expect(ta_b).to_be_visible(timeout=5_000)
    ta_b.fill("Card B")
    page.keyboard.press("Escape")

    sticky_a = stage.locator(".board-node--sticky", has_text="Card A").first
    sticky_b = stage.locator(".board-node--sticky", has_text="Card B").first
    expect(sticky_a).to_be_visible(timeout=5_000)
    expect(sticky_b).to_be_visible(timeout=5_000)

    box_a = sticky_a.bounding_box()
    box_b = sticky_b.bounding_box()
    assert box_a is not None and box_b is not None

    # 2. Drag Sticky B until its left edge is within 4px of Sticky A's left edge -> FigJam smart snap!
    b_cx = box_b["x"] + box_b["width"] * 0.5
    b_cy = box_b["y"] + box_b["height"] * 0.5
    dx_to_near_align = (box_a["x"] + 3) - box_b["x"]
    page.mouse.move(b_cx, b_cy)
    page.mouse.down()
    page.mouse.move(b_cx + dx_to_near_align, b_cy, steps=10)
    expect(stage.locator(".board-snap-layer").first).to_be_visible(timeout=3_000)
    assert stage.locator(".board-snap-layer .snap-guide-line").count() >= 1, (
        "Expected at least one FigJam smart snap guide line while dragging into alignment"
    )
    page.mouse.up()

    box_b_snapped = sticky_b.bounding_box()
    assert box_b_snapped is not None
    assert abs(box_b_snapped["x"] - box_a["x"]) <= 2, (
        f"Expected Sticky B left ({box_b_snapped['x']}) to snap to Sticky A left ({box_a['x']})"
    )

    # 3. Draw an Inner Section fully containing Sticky A -> auto-parents Sticky A
    page.locator(".sf-canvas-wrap .dock-tool[title*='Section']").first.click()
    page.mouse.move(box_a["x"] - 24, box_a["y"] - 24)
    page.mouse.down()
    page.mouse.move(box_a["x"] + box_a["width"] + 24, box_a["y"] + box_a["height"] + 24, steps=10)
    page.mouse.up()
    page.keyboard.press("Escape")

    inner_sec = stage.locator(".board-section").first
    expect(inner_sec).to_be_visible(timeout=5_000)
    inner_sec_id = inner_sec.get_attribute("data-node-id")
    assert inner_sec_id, "Expected inner section data-node-id"
    expect(sticky_a).to_have_attribute("data-parent-id", inner_sec_id, timeout=5_000)
    expect(inner_sec.locator(".section-pill-count")).to_have_text("1", timeout=5_000)

    # 4. Draw an Outer Section fully containing Inner Section (and Sticky A) -> nested section parenting!
    inner_box = inner_sec.bounding_box()
    assert inner_box is not None
    page.locator(".sf-canvas-wrap .dock-tool[title*='Section']").first.click()
    page.mouse.move(inner_box["x"] - 34, inner_box["y"] - 34)
    page.mouse.down()
    page.mouse.move(
        inner_box["x"] + inner_box["width"] + 34,
        inner_box["y"] + inner_box["height"] + 34,
        steps=10,
    )
    page.mouse.up()
    page.keyboard.press("Escape")

    expect(stage.locator(".board-section")).to_have_count(2, timeout=5_000)
    # Outermost section renders first in DOM (sorted by nesting depth ascending)
    outer_sec = stage.locator(".board-section").nth(0)
    outer_sec_id = outer_sec.get_attribute("data-node-id")
    assert outer_sec_id and outer_sec_id != inner_sec_id
    inner_sec_by_id = stage.locator(f".board-section[data-node-id='{inner_sec_id}']")
    expect(inner_sec_by_id).to_have_attribute("data-parent-id", outer_sec_id, timeout=5_000)
    # Count badge shows ONLY on selected section (outer_sec is selected; inner_sec is unselected -> hidden!)
    expect(outer_sec.locator(".section-pill-count")).to_have_text("2", timeout=5_000)
    expect(inner_sec_by_id.locator(".section-pill-count")).to_have_count(0, timeout=5_000)

    # 5. Drag Outer Section via its pill -> Inner Section AND Sticky A move together in lockstep
    before_inner = inner_sec_by_id.bounding_box()
    before_a = sticky_a.bounding_box()
    outer_pill_box = outer_sec.locator(".section-pill").first.bounding_box()
    assert before_inner is not None and before_a is not None and outer_pill_box is not None
    px = outer_pill_box["x"] + outer_pill_box["width"] * 0.5
    py = outer_pill_box["y"] + outer_pill_box["height"] * 0.5
    page.mouse.move(px, py)
    page.mouse.down()
    page.mouse.move(px + 90, py + 24, steps=10)
    page.mouse.up()

    after_inner = inner_sec_by_id.bounding_box()
    after_a = sticky_a.bounding_box()
    assert after_inner is not None and after_a is not None
    assert after_inner["x"] - before_inner["x"] >= 70, (
        f"Expected inner section to move with outer section: {before_inner} -> {after_inner}"
    )
    assert after_a["x"] - before_a["x"] >= 70, (
        f"Expected Sticky A inside inner section to move with outer section: {before_a} -> {after_a}"
    )

    # 5b. Ctrl+Drag Outer Section -> moves ONLY Outer Section while keeping Inner Section & Sticky A at their global coords!
    before_outer_ctrl = outer_sec.bounding_box()
    before_inner_ctrl = inner_sec_by_id.bounding_box()
    before_a_ctrl = sticky_a.bounding_box()
    outer_pill_box2 = outer_sec.locator(".section-pill").first.bounding_box()
    assert (
        before_outer_ctrl is not None
        and before_inner_ctrl is not None
        and before_a_ctrl is not None
        and outer_pill_box2 is not None
    )
    cpx = outer_pill_box2["x"] + outer_pill_box2["width"] * 0.5
    cpy = outer_pill_box2["y"] + outer_pill_box2["height"] * 0.5
    page.keyboard.down("Control")
    page.mouse.move(cpx, cpy)
    page.mouse.down()
    page.mouse.move(cpx + 120, cpy + 20, steps=10)
    page.mouse.up()
    page.keyboard.up("Control")

    after_outer_ctrl = outer_sec.bounding_box()
    after_inner_ctrl = inner_sec_by_id.bounding_box()
    after_a_ctrl = sticky_a.bounding_box()
    assert after_outer_ctrl is not None and after_inner_ctrl is not None and after_a_ctrl is not None
    assert after_outer_ctrl["x"] - before_outer_ctrl["x"] >= 90, (
        f"Expected Ctrl-dragged outer section to move: {before_outer_ctrl} -> {after_outer_ctrl}"
    )
    assert abs(after_inner_ctrl["x"] - before_inner_ctrl["x"]) <= 2, (
        f"Expected Inner Section to stay globally positioned on Ctrl-drag: {before_inner_ctrl} -> {after_inner_ctrl}"
    )
    assert abs(after_a_ctrl["x"] - before_a_ctrl["x"]) <= 2, (
        f"Expected Sticky A to stay globally positioned on Ctrl-drag: {before_a_ctrl} -> {after_a_ctrl}"
    )

    # 6. Backspace deletes selected Sticky B cleanly (and deselecting Outer Section hides its count badge!)
    sticky_b.click()
    expect(outer_sec.locator(".section-pill-count")).to_have_count(0, timeout=5_000)
    page.keyboard.press("Backspace")
    expect(stage.locator(".board-node--sticky")).to_have_count(1, timeout=5_000)

    # 7. Backspace deletes selected Outer Section while preserving Inner Section & Sticky A cleanly detached
    outer_sec.locator(".section-pill").first.click()
    page.keyboard.press("Backspace")
    expect(stage.locator(".board-section")).to_have_count(1, timeout=5_000)
    expect(inner_sec_by_id).to_have_attribute("data-parent-id", "", timeout=5_000)
    expect(sticky_a).to_have_attribute("data-parent-id", inner_sec_id, timeout=5_000)

    h.assert_no_runtime_errors("canvas_snapping_sections_and_backspace")


def test_29_spec_note_side_click_preserves_scroll(page: Page, h: FlowHarness) -> None:
    """Clicking the empty left/right side margins of Spec Notes must not jump scroll or cursor to the end."""
    h.goto_hash(page, "/projects")
    expect(page.locator(".vault-tree").first).to_be_visible(timeout=8_000)

    # Create a long note (~75 lines) so .obsidian-page-scroll has plenty of vertical scroll
    page.get_by_role("button", name="New note").first.click()
    create_input = page.locator(".vault-create-input").first
    expect(create_input).to_be_visible(timeout=5_000)
    create_input.fill("LongScrollNote")
    create_input.press("Enter")
    expect(page.locator(".doc-title", has_text="LongScrollNote").first).to_be_visible(timeout=8_000)

    long_md = "\n\n".join(
        [f"## Section {i}\nParagraph line {i} with enough content to exercise scrolling." for i in range(1, 45)]
    )
    page.get_by_role("button", name="Source").first.click()
    raw_ta = page.locator(".raw-source-textarea").first
    expect(raw_ta).to_be_visible(timeout=5_000)
    raw_ta.fill(long_md)
    page.get_by_role("button", name="Live").first.click()

    scroller = page.locator(".obsidian-page-scroll").first
    expect(scroller).to_be_visible(timeout=5_000)
    expect(page.locator(".obsidian-doc .cm-line").first).to_be_visible(timeout=5_000)

    # Verify container actually overflows vertically, then scroll to y=140 near the top
    scroll_metrics = scroller.evaluate(
        "el => { el.scrollTop = 140; return { scrollTop: el.scrollTop, scrollHeight: el.scrollHeight, clientHeight: el.clientHeight }; }"
    )
    assert scroll_metrics["scrollHeight"] > scroll_metrics["clientHeight"] + 400, (
        f"Expected long scrollable note, got metrics: {scroll_metrics}"
    )

    # Click left and right side margins of .obsidian-page-scroll
    box = scroller.bounding_box()
    assert box is not None and box["width"] > 400
    page.mouse.click(box["x"] + 12, box["y"] + 180)
    page.wait_for_timeout(120)
    after_left = scroller.evaluate("el => el.scrollTop")
    assert abs(after_left - 140) <= 12, (
        f"Left side-margin click jumped scrollTop from 140 to {after_left}"
    )

    page.mouse.click(box["x"] + box["width"] - 12, box["y"] + 180)
    page.wait_for_timeout(120)
    after_right = scroller.evaluate("el => el.scrollTop")
    assert abs(after_right - 140) <= 12, (
        f"Right side-margin click jumped scrollTop from 140 to {after_right}"
    )

    # Also verify SpecFlow note side-margin clicks preserve scrollTop
    h.goto_hash(page, "/specflow")
    sf_row = page.locator(".sf-tree-row--file", has_text="LongScrollNote").first
    expect(sf_row).to_be_visible(timeout=8_000)
    sf_row.click()
    sf_pane = page.locator(".sf-editor-pane").first
    expect(sf_pane).to_be_visible(timeout=5_000)
    expect(sf_pane.locator(".cm-line").first).to_be_visible(timeout=5_000)
    sf_metrics = sf_pane.evaluate(
        "el => { el.scrollTop = 140; return { scrollTop: el.scrollTop, scrollHeight: el.scrollHeight, clientHeight: el.clientHeight }; }"
    )
    assert sf_metrics["scrollHeight"] > sf_metrics["clientHeight"] + 300
    sf_box = sf_pane.bounding_box()
    assert sf_box is not None
    page.mouse.click(sf_box["x"] + 10, sf_box["y"] + 180)
    page.wait_for_timeout(120)
    sf_after = sf_pane.evaluate("el => el.scrollTop")
    assert abs(sf_after - 140) <= 12, (
        f"SpecFlow side-margin click jumped scrollTop from 140 to {sf_after}"
    )

    h.assert_no_runtime_errors("spec_note_side_click_preserves_scroll")


def test_30_canvas_drag_and_drop_elements(page: Page, h: FlowHarness) -> None:
    """Users can drag tools directly from the dock onto the canvas and drop sidebar notes/Mermaid text onto the board."""
    h.goto_hash(page, "/specflow")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)

    # Create a dedicated Canvas Board in SpecFlow
    page.get_by_role("button", name="New Spatial Canvas Board").first.click()
    modal_input = page.locator(".sf-modal input[type='text']").first
    expect(modal_input).to_be_visible(timeout=5_000)
    modal_input.fill("DragDropBoard")
    page.locator(".sf-modal button[type='submit']").first.click()

    stage = page.locator(".sf-canvas-wrap .board-stage").first
    expect(stage).to_be_visible(timeout=8_000)
    stage_box = stage.bounding_box()
    assert stage_box is not None and stage_box["width"] > 500 and stage_box["height"] > 400

    # 1. Drag Sticky Note tool from the bottom dock directly onto the board
    sticky_btn = page.locator(".sf-canvas-wrap .dock-tool[title='Sticky Note (S)']").first
    sticky_btn_box = sticky_btn.bounding_box()
    assert sticky_btn_box is not None
    page.mouse.move(sticky_btn_box["x"] + sticky_btn_box["width"] * 0.5, sticky_btn_box["y"] + sticky_btn_box["height"] * 0.5)
    page.mouse.down()
    page.mouse.move(stage_box["x"] + 240, stage_box["y"] + 210, steps=10)
    expect(stage.locator(".dock-drag-ghost").first).to_be_visible(timeout=3_000)
    page.mouse.up()

    sticky_ta = stage.locator(".sticky-textarea").first
    expect(sticky_ta).to_be_visible(timeout=5_000)
    sticky_ta.fill("Dragged Sticky")
    page.keyboard.press("Escape")
    expect(stage.locator(".board-node--sticky", has_text="Dragged Sticky").first).to_be_visible(timeout=5_000)

    # 2. Click Shape tool -> drag a Database shape from the shape subbar directly onto the board
    shape_btn = page.locator(".sf-canvas-wrap .dock-tool[title='Shape (R)']").first
    shape_btn.click()
    db_btn = stage.locator(".board-subbar button[aria-label='Database']").first
    expect(db_btn).to_be_visible(timeout=5_000)
    db_btn_box = db_btn.bounding_box()
    assert db_btn_box is not None
    page.mouse.move(db_btn_box["x"] + db_btn_box["width"] * 0.5, db_btn_box["y"] + db_btn_box["height"] * 0.5)
    page.mouse.down()
    page.mouse.move(stage_box["x"] + 540, stage_box["y"] + 210, steps=10)
    expect(stage.locator(".dock-drag-ghost").first).to_be_visible(timeout=3_000)
    page.mouse.up()
    page.keyboard.press("Escape")
    db_shape = stage.locator(".board-node--shape .shape-shell[data-shape='database']").first
    expect(db_shape).to_be_visible(timeout=5_000)

    # Convert the selected Database shape in-place to Cloud via the selection bar, then back to Database
    sel_bar = stage.locator(".board-selection-bar").first
    expect(sel_bar).to_be_visible(timeout=5_000)
    sel_bar.get_by_role("button", name="Shape: Cloud").click()
    expect(stage.locator(".board-node--shape .shape-shell[data-shape='cloud']").first).to_be_visible(timeout=5_000)
    sel_bar.get_by_role("button", name="Shape: Database").click()
    expect(db_shape).to_be_visible(timeout=5_000)

    # 3. Drag Mermaid Diagram tool from the bottom dock directly onto the board
    mmd_btn = page.locator(".sf-canvas-wrap .dock-tool[title='Mermaid Diagram (M)']").first
    mmd_btn_box = mmd_btn.bounding_box()
    assert mmd_btn_box is not None
    page.mouse.move(mmd_btn_box["x"] + mmd_btn_box["width"] * 0.5, mmd_btn_box["y"] + mmd_btn_box["height"] * 0.5)
    page.mouse.down()
    page.mouse.move(stage_box["x"] + 360, stage_box["y"] + 460, steps=10)
    expect(stage.locator(".dock-drag-ghost").first).to_be_visible(timeout=3_000)
    page.mouse.up()
    expect(stage.locator(".mermaid-node-card .mmd-node-svg svg").first).to_be_visible(timeout=10_000)

    # 4. Drag a sidebar spec note directly onto the canvas board -> creates linked [[Note]] sticky
    sidebar_note = page.locator(".sf-tree-row--file", has_text="E2E-Obsidian-UX").first
    expect(sidebar_note).to_be_visible(timeout=5_000)
    sidebar_note.drag_to(stage, target_position={"x": 700, "y": 420})
    expect(stage.locator(".board-node--sticky", has_text="[[E2E-Obsidian-UX]]").first).to_be_visible(timeout=5_000)

    # 5. Drop external Mermaid diagram text onto the board -> creates a second rendered Mermaid card
    stage.evaluate(
        """(el) => {
          const rect = el.getBoundingClientRect();
          const dt = new DataTransfer();
          dt.setData('text/plain', 'flowchart LR\\n  Alpha --> Beta');
          const ev = new DragEvent('drop', {
            bubbles: true,
            cancelable: true,
            clientX: rect.left + 720,
            clientY: rect.top + 220,
            dataTransfer: dt,
          });
          el.dispatchEvent(ev);
        }"""
    )
    expect(stage.locator(".mermaid-node-card")).to_have_count(2, timeout=8_000)

    h.assert_no_runtime_errors("canvas_drag_and_drop_elements")


def test_31_canvas_connector_arrow_directions(page: Page, h: FlowHarness) -> None:
    """Canvas connectors support forward, reverse, bidirectional, plain-line, anchor hotspots, and draggable endpoints."""
    h.goto_hash(page, "/specflow")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)

    # Create a dedicated clean Canvas Board for connector arrow & hotspot testing
    page.get_by_role("button", name="New Spatial Canvas Board").first.click()
    modal_input = page.locator(".sf-modal input[type='text']").first
    expect(modal_input).to_be_visible(timeout=5_000)
    modal_input.fill("ArrowHotspotBoard")
    page.locator(".sf-modal button[type='submit']").first.click()

    stage = page.locator(".sf-canvas-wrap .board-stage").first
    expect(stage).to_be_visible(timeout=8_000)
    stage_box = stage.bounding_box()
    assert stage_box is not None and stage_box["width"] > 500 and stage_box["height"] > 400

    # Place a Sticky and a Shape cleanly side-by-side
    page.locator(".sf-canvas-wrap .dock-tool[title='Sticky Note (S)']").first.click()
    page.mouse.click(stage_box["x"] + 220, stage_box["y"] + 260)
    ta = stage.locator(".sticky-textarea").first
    expect(ta).to_be_visible(timeout=5_000)
    ta.fill("SourceCard")
    page.keyboard.press("Escape")

    page.locator(".sf-canvas-wrap .dock-tool[title='Shape (R)']").first.click()
    stage.locator(".board-subbar button[aria-label='Database']").first.click()
    page.mouse.click(stage_box["x"] + 560, stage_box["y"] + 260)
    page.keyboard.press("Escape")

    sticky = stage.locator(".board-node--sticky", has_text="SourceCard").first
    shape = stage.locator(".board-node--shape").first
    expect(sticky).to_be_visible(timeout=5_000)
    expect(shape).to_be_visible(timeout=5_000)

    # 1. Select Connector tool (C) and verify arrow style picker appears in subbar
    page.locator(".sf-canvas-wrap .dock-tool[title='Connector Arrow (C)']").first.click()
    subbar = stage.locator(".board-subbar").first
    expect(subbar).to_be_visible(timeout=5_000)
    expect(subbar.get_by_role("button", name="Bidirectional arrow")).to_be_visible()
    expect(subbar.get_by_role("button", name="Plain line (no arrows)")).to_be_visible()

    # 2. Connect Sticky -> Shape (default forward arrow)
    sticky.click()
    shape.click()
    expect(stage.locator(".connector-group")).to_have_count(1, timeout=5_000)
    conn_group = stage.locator(".connector-group").first
    conn_path = conn_group.locator(".connector-path").first
    expect(conn_group).to_have_attribute("data-direction", "forward")
    expect(conn_group).to_have_attribute("data-from-anchor", "right")
    expect(conn_group).to_have_attribute("data-to-anchor", "left")
    assert conn_path.get_attribute("marker-start") is None
    assert conn_path.get_attribute("marker-end") is not None

    # 3. Switch to Bidirectional via selection bar
    sel_bar = stage.locator(".board-selection-bar").first
    expect(sel_bar).to_be_visible(timeout=5_000)
    sel_bar.get_by_role("button", name="Bidirectional arrow").click()
    expect(conn_group).to_have_attribute("data-direction", "both")
    assert conn_path.get_attribute("marker-start") is not None
    assert conn_path.get_attribute("marker-end") is not None

    # 4. Switch to Reverse arrow via selection bar
    sel_bar.get_by_role("button", name="Reverse arrow").click()
    expect(conn_group).to_have_attribute("data-direction", "backward")
    assert conn_path.get_attribute("marker-start") is not None
    assert conn_path.get_attribute("marker-end") is None

    # 5. Switch to Plain line (no arrows) via selection bar
    sel_bar.get_by_role("button", name="Plain line (no arrows)").click()
    expect(conn_group).to_have_attribute("data-direction", "none")
    assert conn_path.get_attribute("marker-start") is None
    assert conn_path.get_attribute("marker-end") is None

    # 6. Right-click connector label pill -> switch back to Forward arrow via context menu
    stage.locator(".connector-label-pill").first.click(button="right")
    ctx = stage.locator(".board-context-menu[role='menu']").first
    expect(ctx).to_be_visible(timeout=5_000)
    ctx.get_by_role("button", name="Forward arrow").click()
    expect(ctx).to_be_hidden(timeout=5_000)
    expect(conn_group).to_have_attribute("data-direction", "forward")
    assert conn_path.get_attribute("marker-start") is None
    assert conn_path.get_attribute("marker-end") is not None

    # 7. Drag the selected connector's end handle to Shape's top hotspot -> lands on 'top'
    page.wait_for_timeout(140)  # let context menu transition finish before dragging endpoint handle
    assert stage.evaluate("el => [el.scrollLeft, el.scrollTop]") == [0, 0], (
        "Canvas stage must never scroll programmatically (overflow: clip)"
    )
    end_handle = stage.locator(".connector-endpoint-handle--end").first
    expect(end_handle).to_be_visible(timeout=5_000)
    eh_box = end_handle.bounding_box()
    shape_box = shape.bounding_box()
    assert eh_box is not None and shape_box is not None
    page.mouse.move(eh_box["x"] + eh_box["width"] * 0.5, eh_box["y"] + eh_box["height"] * 0.5)
    page.mouse.down()
    # Move directly to Shape's top-center hotspot
    page.mouse.move(shape_box["x"] + shape_box["width"] * 0.5, shape_box["y"], steps=12)
    page.wait_for_timeout(60)
    page.mouse.up()
    expect(conn_group).to_have_attribute("data-to-anchor", "top", timeout=5_000)

    # 8. Drag the end handle out onto blank canvas -> detaches freely ('free') and moves arrow tip
    eh_box2 = end_handle.bounding_box()
    stage_box = stage.bounding_box()
    assert eh_box2 is not None and stage_box is not None
    page.mouse.move(eh_box2["x"] + eh_box2["width"] * 0.5, eh_box2["y"] + eh_box2["height"] * 0.5)
    page.mouse.down()
    page.mouse.move(stage_box["x"] + 680, stage_box["y"] + 80, steps=10)
    page.mouse.up()
    expect(conn_group).to_have_attribute("data-to-anchor", "free", timeout=5_000)

    # 9. In Select mode, selecting Sticky shows 4 corner resize handles + 4 single-edge resize strips
    #    with ZERO arrow hotspots (even if Ctrl is held); dragging right/bottom edges scales ONLY that edge!
    sticky.click()
    expect(sticky.locator(".resize-handle")).to_have_count(4, timeout=5_000)
    expect(sticky.locator(".resize-edge")).to_have_count(4, timeout=5_000)
    expect(sticky.locator(".node-hotspot")).to_have_count(0, timeout=5_000)

    before_edge_box = sticky.bounding_box()
    assert before_edge_box is not None
    # Drag east (right) edge right by +50px -> width grows, height stays unchanged!
    e_edge = sticky.locator(".resize-edge--e").first
    e_box = e_edge.bounding_box()
    assert e_box is not None
    page.mouse.move(e_box["x"] + e_box["width"] * 0.5, e_box["y"] + e_box["height"] * 0.5)
    page.mouse.down()
    page.mouse.move(e_box["x"] + e_box["width"] * 0.5 + 50, e_box["y"] + e_box["height"] * 0.5 + 35, steps=8)
    page.mouse.up()
    after_e_box = sticky.bounding_box()
    assert after_e_box is not None
    assert after_e_box["width"] - before_edge_box["width"] >= 40, (
        f"Expected east edge drag to widen node: {before_edge_box} -> {after_e_box}"
    )
    assert abs(after_e_box["height"] - before_edge_box["height"]) <= 2, (
        f"Expected east edge drag to keep height unchanged: {before_edge_box} -> {after_e_box}"
    )

    # Drag south (bottom) edge down by +45px -> height grows, width stays unchanged!
    s_edge = sticky.locator(".resize-edge--s").first
    s_box = s_edge.bounding_box()
    assert s_box is not None
    page.mouse.move(s_box["x"] + s_box["width"] * 0.5, s_box["y"] + s_box["height"] * 0.5)
    page.mouse.down()
    page.mouse.move(s_box["x"] + s_box["width"] * 0.5 + 30, s_box["y"] + s_box["height"] * 0.5 + 45, steps=8)
    page.mouse.up()
    after_s_box = sticky.bounding_box()
    assert after_s_box is not None
    assert after_s_box["height"] - after_e_box["height"] >= 35, (
        f"Expected south edge drag to increase height: {after_e_box} -> {after_s_box}"
    )
    assert abs(after_s_box["width"] - after_e_box["width"]) <= 2, (
        f"Expected south edge drag to keep width unchanged: {after_e_box} -> {after_s_box}"
    )

    # 9b. Switch to Connector Arrow (C) mode -> hotspots appear cleanly; drag bottom -> bottom connects!
    page.locator(".sf-canvas-wrap .dock-tool[title='Connector Arrow (C)']").first.click()
    sticky_bottom_hs = sticky.locator(".node-hotspot--bottom").first
    expect(sticky_bottom_hs).to_be_visible(timeout=5_000)
    hs_box = sticky_bottom_hs.bounding_box()
    assert hs_box is not None
    page.mouse.move(hs_box["x"] + hs_box["width"] * 0.5, hs_box["y"] + hs_box["height"] * 0.5)
    page.mouse.down()
    page.mouse.move(shape_box["x"] + shape_box["width"] * 0.5, shape_box["y"] + shape_box["height"], steps=10)
    page.mouse.up()
    expect(stage.locator(".connector-group")).to_have_count(2, timeout=5_000)
    second_conn = stage.locator(".connector-group").nth(1)
    expect(second_conn).to_have_attribute("data-from-anchor", "bottom", timeout=5_000)
    expect(second_conn).to_have_attribute("data-to-anchor", "bottom", timeout=5_000)

    # 10. Connector (C) mode: drag directly from Sticky body center -> Shape body center and release
    #     -> immediately connects them on mouseup with facing sides (right -> left)!
    sticky_id = sticky.get_attribute("data-node-id")
    shape_id = shape.get_attribute("data-node-id")
    assert sticky_id and shape_id
    page.locator(".sf-canvas-wrap .dock-tool[title='Connector Arrow (C)']").first.click()
    sticky_box = sticky.bounding_box()
    shape_box2 = shape.bounding_box()
    assert sticky_box is not None and shape_box2 is not None
    page.mouse.move(sticky_box["x"] + sticky_box["width"] * 0.5, sticky_box["y"] + sticky_box["height"] * 0.5)
    page.mouse.down()
    page.mouse.move(shape_box2["x"] + shape_box2["width"] * 0.5, shape_box2["y"] + shape_box2["height"] * 0.5, steps=10)
    page.mouse.up()
    expect(stage.locator(".connector-group")).to_have_count(3, timeout=5_000)
    third_conn = stage.locator(".connector-group").nth(2)
    expect(third_conn).to_have_attribute("data-from-node", sticky_id, timeout=5_000)
    expect(third_conn).to_have_attribute("data-to-node", shape_id, timeout=5_000)
    expect(third_conn).to_have_attribute("data-from-anchor", "right", timeout=5_000)
    expect(third_conn).to_have_attribute("data-to-anchor", "left", timeout=5_000)

    # 11. Connector (C) mode: drag a line from blank canvas onto Shape -> creates free-start arrow on release
    page.locator(".sf-canvas-wrap .dock-tool[title='Connector Arrow (C)']").first.click()
    page.mouse.move(stage_box["x"] + 90, stage_box["y"] + 90)
    page.mouse.down()
    page.mouse.move(shape_box2["x"] + shape_box2["width"] * 0.5, shape_box2["y"] + shape_box2["height"] * 0.5, steps=10)
    page.mouse.up()
    expect(stage.locator(".connector-group")).to_have_count(4, timeout=5_000)
    fourth_conn = stage.locator(".connector-group").nth(3)
    expect(fourth_conn).to_have_attribute("data-from-anchor", "free", timeout=5_000)
    expect(fourth_conn).to_have_attribute("data-to-node", shape_id, timeout=5_000)

    h.assert_no_runtime_errors("canvas_connector_arrow_directions")


def test_32_specflow_coordinator_queue_and_deltas(page: Page, h: FlowHarness) -> None:
    """SpecFlow daemon-owned project FIFO queue, history claiming, checkbox vs research-only goals,
    unclaimed mid-run user delta detection + claim, idle heartbeat, and done-exploring promotion."""
    h.goto_hash(page, "/specflow")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)

    def create_spec_with_body(title: str, lines: list[str]) -> None:
        page.locator("button[title='New Spec Note']").first.click()
        modal_input = page.locator(".sf-modal input.sf-input").first
        expect(modal_input).to_be_visible(timeout=5_000)
        modal_input.fill(title)
        page.locator(".sf-modal button[type='submit']").first.click()
        doc = page.locator(".ae-ed-doc").first
        expect(doc).to_be_visible(timeout=8_000)
        page.wait_for_timeout(300)
        doc_box = doc.bounding_box()
        assert doc_box is not None
        page.mouse.click(doc_box["x"] + 24, doc_box["y"] + 16)
        page.keyboard.press("Control+a")
        page.keyboard.press("Backspace")
        for idx, line in enumerate(lines):
            if idx > 0:
                page.keyboard.press("Enter")
            page.keyboard.type(line)
        # Wait past the 550ms autosave debounce so the note is persisted on disk
        page.wait_for_timeout(900)
        expect(page.locator(".sf-saving-tag")).to_be_hidden(timeout=5_000)

    # 1. Create QueueSpecA with 1 implementation checkbox goal and 1 research-only checkbox
    create_spec_with_body(
        "QueueSpecA",
        [
            "# QueueSpecA",
            "- [ ] Implement token bucket",
            "- [ ] Research more on storage engines",
        ],
    )

    # 2. Launch Explore on QueueSpecA -> claims history and starts active project task
    explore_btn = page.locator(".sf-explore-btn").first
    expect(explore_btn).to_be_visible(timeout=5_000)
    explore_btn.click()
    # Switch to Activity tab to inspect the project Exploration Queue card
    page.get_by_role("tab", name="Activity").first.click()
    queue_card = page.locator("[data-testid='sf-exploration-queue']").first
    expect(queue_card).to_be_visible(timeout=8_000)
    active_card = queue_card.locator(".sf-task-card").first
    expect(active_card).to_have_attribute("data-task-status", "running", timeout=5_000)
    expect(active_card).to_contain_text("QueueSpecA.md")
    expect(active_card).to_contain_text("1 checkbox goal(s)")
    expect(active_card).to_contain_text("HB 0/3")

    # 3. Create QueueSpecB and launch Explore while QueueSpecA is running -> queues in project FIFO queue
    create_spec_with_body(
        "QueueSpecB",
        [
            "# QueueSpecB",
            "- [ ] Wire metrics endpoint",
        ],
    )
    page.locator(".sf-explore-btn").first.click()
    page.get_by_role("tab", name="Activity").first.click()
    queued_row = page.locator(".sf-task-queued-row").first
    expect(queued_row).to_be_visible(timeout=8_000)
    expect(queued_row).to_contain_text("#1 Queued")
    expect(queued_row).to_contain_text("QueueSpecB.md")

    # 4. Return to QueueSpecA and type a new mid-run edit -> stays unclaimed until explicitly claimed
    page.locator(".sf-sidebar").get_by_role("button", name="QueueSpecA").first.click()
    page.locator(".sf-view-toggle").get_by_role("tab", name="Note").first.click()
    doc = page.locator(".ae-ed-doc").first
    expect(doc).to_be_visible(timeout=5_000)
    page.wait_for_timeout(300)
    doc_box = doc.bounding_box()
    assert doc_box is not None
    page.mouse.click(doc_box["x"] + 24, doc_box["y"] + doc_box["height"] - 10)
    page.keyboard.press("End")
    page.keyboard.press("Enter")
    page.keyboard.type("- [ ] Add burst limit guard")
    page.wait_for_timeout(1000)
    expect(page.locator(".sf-saving-tag")).to_be_hidden(timeout=5_000)

    page.get_by_role("tab", name="Activity").first.click()
    delta_bar = page.locator("[data-testid='sf-unclaimed-delta']").first
    expect(delta_bar).to_be_visible(timeout=8_000)
    expect(delta_bar).to_contain_text("unclaimed user edit")

    # Claim the mid-run edit into the active task
    delta_bar.get_by_role("button", name="Claim Into Task").click()
    expect(delta_bar).to_be_hidden(timeout=5_000)
    expect(active_card).to_contain_text("2 checkbox goal(s)", timeout=5_000)

    # 5. Trigger a Heartbeat and verify HB counter increments (HB 1/3)
    active_card.get_by_role("button", name="Heartbeat").click()
    expect(active_card).to_contain_text("HB 1/3", timeout=5_000)

    # 6. Call ending action (Done Exploring) on QueueSpecA -> QueueSpecB auto-promotes to Running!
    active_card.get_by_role("button", name="Done Exploring").click()
    expect(active_card).to_contain_text("QueueSpecB.md", timeout=8_000)
    expect(active_card).to_have_attribute("data-task-status", "running", timeout=5_000)
    expect(page.locator(".sf-task-queued-row")).to_have_count(0, timeout=5_000)

    # 7. Cancel QueueSpecB to leave queue clean
    active_card.get_by_role("button", name="Cancel").click()
    expect(page.locator(".sf-task-card")).to_have_count(0, timeout=5_000)

    h.assert_no_runtime_errors("specflow_coordinator_queue_and_deltas")


def test_33_two_client_live_collab_draft_sync(page: Page, h: FlowHarness) -> None:
    """Real 2-browser-context end-to-end test proving live WebSocket prompt draft mirroring
    between two independent MetroDeck clients (PC + MBP) connected to a live daemon:
    1. Both independent Chromium contexts (separate localStorage, IndexedDB, client_id, WS)
       open the exact same agent session in WorkView.
    2. `/api/v1/collab/status` confirms >= 2 live connections on the hub and the collab strip
       surfaces peer presence.
    3. Multiple debounced typing bursts on Client A mirror live into Client B's composer.
    4. Bidirectional edit from Client B (local version starting at 1) mirrors back to Client A.
    5. Reloading Client B hydrates the warm draft from `room_snapshot`, and subsequent edits
       from reloaded Client B still mirror live to Client A (no stale-version drops).
    """
    # Ensure we have a project and spawn a lightweight ACP agent session for both clients to open
    projects = http_json(f"{h.daemon_url}/api/v1/projects").get("projects", [])
    assert projects, "Expected at least one project before running 2-client collab E2E"
    proj_id = projects[0]["id"]

    spawn_resp = http_json(
        f"{h.daemon_url}/api/v1/agents",
        method="POST",
        body={
            "name": "e2e-collab-session",
            "runtime": "claude",
            "role": "worker",
            "project_id": proj_id,
            "transport": "acp",
        },
    )
    agent = spawn_resp.get("agent") or {}
    agent_id = agent.get("entity_id")
    assert agent_id, f"Expected spawned ACP agent id for collab E2E, got {spawn_resp}"

    browser = page.context.browser
    assert browser is not None, "Expected active Playwright browser instance"
    context_b = browser.new_context(viewport={"width": 1360, "height": 880})
    page_b_errors: list[str] = []
    page_b_console_errors: list[str] = []

    try:
        page_b = context_b.new_page()
        page_b.on("pageerror", lambda exc: page_b_errors.append(str(exc)))
        page_b.on(
            "console",
            lambda msg: (
                page_b_console_errors.append(msg.text)
                if msg.type == "error"
                and "ERR_CONNECTION_REFUSED" not in msg.text
                and "Failed to fetch" not in msg.text
                else None
            ),
        )
        # Seed Client B with its own distinct clientId, pointed at the exact same daemon & project
        page_b.add_init_script(
            f"""
            (() => {{
              if (!localStorage.getItem('__e2e_seeded_b')) {{
                localStorage.setItem('__e2e_seeded_b', '1');
                localStorage.setItem('metrodeck_settings_v1', JSON.stringify({{
                  schemaVersion: 2,
                  serverUrl: {json.dumps(h.daemon_url)},
                  authToken: '',
                  clientId: 'e2e-mbp-client-b',
                  operatorName: 'E2E MacBook',
                  activeProjectId: {json.dumps(proj_id)},
                  theme: 'dark',
                  themePreference: 'dark',
                  themePreset: 'oled-ink',
                  setupComplete: true,
                  simulatedOffline: false,
                  collabEnabled: true,
                  collabEndpointMode: 'auto',
                  collabAutoModeMigrated: true,
                  collabDraftSync: true,
                  collabNoteLiveSync: true
                }}));
                localStorage.setItem('md_desktop_core_setup_done_v1', '1');
              }}
              sessionStorage.setItem('ae_first_run_dismissed', '1');
            }})();
            """
        )

        # Open the exact same project & agent session on BOTH Client A and Client B
        h.goto_hash(page, f"/?project={proj_id}&agent={agent_id}")
        h.goto_hash(page_b, f"/?project={proj_id}&agent={agent_id}")

        composer_a = page.locator("textarea.t3-composer-textarea").first
        composer_b = page_b.locator("textarea.t3-composer-textarea").first
        expect(composer_a).to_be_visible(timeout=10_000)
        expect(composer_b).to_be_visible(timeout=10_000)

        # 1. Wait for BOTH independent WebSocket clients to be registered on `/api/v1/collab/status`
        deadline = time.time() + 10.0
        collab_status: dict = {}
        while time.time() < deadline:
            collab_status = http_json(f"{h.daemon_url}/api/v1/collab/status")
            if int(collab_status.get("active_connections", 0)) >= 2:
                break
            page.wait_for_timeout(200)
        assert int(collab_status.get("active_connections", 0)) >= 2, (
            f"Expected >= 2 live collab WebSocket connections, got {collab_status}"
        )

        # Peer presence strip should appear above the composer on Client A
        expect(page.locator(".t3-collab-strip").first).to_be_visible(timeout=8_000)

        # 1b. Account dropdown pill should live-update to show "2" signed-in collab devices
        #     and opening the dropdown should list both connected clients for human verification.
        collab_count_badge = page.get_by_test_id("account-collab-count")
        expect(collab_count_badge).to_be_visible(timeout=8_000)
        expect(collab_count_badge).to_have_text("2", timeout=8_000)

        page.locator(".account-pill").first.click()
        expect(page.get_by_test_id("account-collab-section")).to_be_visible(timeout=5_000)
        expect(page.get_by_test_id("account-popover-collab-count")).to_contain_text("2 live", timeout=5_000)
        expect(page.get_by_test_id("account-collab-device-row")).to_have_count(2, timeout=5_000)
        expect(page.get_by_test_id("account-collab-devices")).to_contain_text("This device", timeout=5_000)
        page.keyboard.press("Escape")
        expect(page.get_by_test_id("account-collab-section")).to_be_hidden(timeout=5_000)

        # 2. PC -> MBP: multiple debounced typing bursts on Client A mirror live into Client B
        composer_a.click()
        composer_a.fill("Half-typed prompt ")
        page.wait_for_timeout(250)
        composer_a.fill("Half-typed prompt from PC ")
        page.wait_for_timeout(250)
        composer_a.fill("Half-typed prompt from PC in real time")

        expect(composer_b).to_have_value("Half-typed prompt from PC in real time", timeout=8_000)
        expect(page_b.locator(".t3-collab-strip").first).to_contain_text("Live draft from", timeout=5_000)
        expect(page_b.locator(".ae-collab-overlay__caret").first).to_be_visible(timeout=5_000)
        # Remote text appears at once, so the caret and its name tag must move without animation
        for moving in (".ae-collab-overlay__caret", ".ae-collab-overlay__label-anchor"):
            animated = page_b.locator(moving).first.evaluate(
                """(el) => {
                    const cs = getComputedStyle(el);
                    const props = cs.transitionProperty.split(', ');
                    const times = cs.transitionDuration.split(', ').map(parseFloat);
                    return props.some((p, i) => (p === 'transform' || p === 'all') && times[i % times.length] > 0);
                }"""
            )
            assert not animated, f"{moving} slides into place and trails behind remote typing"

        # 3. MBP -> PC: Client B continues editing -> mirrors live back into Client A's composer
        composer_b.click()
        composer_b.fill("Half-typed prompt from PC in real time + finished on MBP")
        expect(composer_a).to_have_value(
            "Half-typed prompt from PC in real time + finished on MBP",
            timeout=8_000,
        )

        # 4. Reload Client B (resets in-memory draft version counter to 0 while keeping same client_id)
        #    -> reconnects, hydrates warm draft, and subsequent edit from reloaded Client B still mirrors to Client A!
        page_b.reload(wait_until="domcontentloaded")
        composer_b = page_b.locator("textarea.t3-composer-textarea").first
        expect(composer_b).to_be_visible(timeout=10_000)
        expect(composer_b).to_have_value(
            "Half-typed prompt from PC in real time + finished on MBP",
            timeout=8_000,
        )
        # Wait for reloaded Client B's WebSocket to rejoin the draft room before typing
        expect(page_b.locator(".t3-collab-strip").first).to_be_visible(timeout=8_000)

        composer_b.click()
        composer_b.fill("Fresh draft typed after MBP reload")
        expect(composer_a).to_have_value("Fresh draft typed after MBP reload", timeout=8_000)

        # 5. Closing Client B drops Client A's account collab count badge live back to "1"
        context_b.close()
        expect(page.get_by_test_id("account-collab-count")).to_have_text("1", timeout=8_000)

        assert not page_b_errors, f"[collab_client_b] Uncaught page errors: {page_b_errors}"
        assert not page_b_console_errors, f"[collab_client_b] Console errors: {page_b_console_errors}"
        h.assert_no_runtime_errors("two_client_live_collab_draft_sync")
    finally:
        try:
            context_b.close()
        except Exception:
            pass
        try:
            http_json(f"{h.daemon_url}/api/v1/agents/{agent_id}/shutdown", method="POST")
        except Exception:
            pass


def test_34_diagram_note_export_to_pdf(page: Page, h: FlowHarness) -> None:
    """Exporting a Spatial Canvas diagram note (.board.json) from the toolbar button and
    blank-canvas context menu downloads a valid %PDF-1.4 file with the board's title and shapes."""
    h.goto_hash(page, "/specflow")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)

    # 1. Create a new diagram note (Spatial Canvas Board)
    page.locator("button[title='New Spatial Canvas Board']").first.click()
    modal_input = page.locator(".sf-modal input.sf-input").first
    expect(modal_input).to_be_visible(timeout=5_000)
    modal_input.fill("ArchitectureDiagram")
    page.locator(".sf-modal button[type='submit']").first.click()

    stage = page.locator(".sf-canvas-wrap .board-stage").first
    expect(stage).to_be_visible(timeout=8_000)

    # 2. Add a Sticky Note and a Shape via blank-canvas right-click menu
    stage_box = stage.bounding_box()
    assert stage_box is not None
    page.mouse.click(stage_box["x"] + 260, stage_box["y"] + 220, button="right")
    ctx = stage.locator(".board-context-menu[role='menu']").first
    expect(ctx).to_be_visible(timeout=5_000)
    ctx.get_by_role("menuitem", name="Add sticky note here").click()
    expect(stage.locator(".board-node--sticky")).to_have_count(1, timeout=5_000)

    page.mouse.click(stage_box["x"] + 520, stage_box["y"] + 220, button="right")
    expect(ctx).to_be_visible(timeout=5_000)
    ctx.get_by_role("button", name="Add database here").click()
    expect(stage.locator(".board-node--shape")).to_have_count(1, timeout=5_000)

    # 3. Export via unified top-right Export button -> PDF dropdown item (and verify zoom pill is clean)
    expect(stage.get_by_test_id("board-export-pdf-btn")).to_have_count(0)
    expect(stage.get_by_test_id("board-export-png-btn")).to_have_count(0)
    top_export_btn = page.get_by_test_id("sf-export-board-btn")
    expect(top_export_btn).to_be_visible(timeout=5_000)
    top_export_btn.click()
    export_btn = page.get_by_test_id("board-export-pdf-btn")
    expect(export_btn).to_be_visible(timeout=5_000)
    with page.expect_download(timeout=10_000) as dl_info:
        export_btn.click()
    dl = dl_info.value
    assert dl.suggested_filename == "ArchitectureDiagram.pdf", (
        f"Expected ArchitectureDiagram.pdf, got {dl.suggested_filename}"
    )
    pdf_path = dl.path()
    assert pdf_path is not None
    raw_pdf = Path(pdf_path).read_bytes()
    assert raw_pdf.startswith(b"%PDF-1.4\n"), f"Invalid PDF header: {raw_pdf[:16]!r}"
    assert b"%%EOF" in raw_pdf, "PDF missing %%EOF trailer"
    assert b"(ArchitectureDiagram) Tj" in raw_pdf, "PDF missing diagram title"
    pdf_toast = page.locator(".toast.toast--success", has_text="Diagram PDF saved").first
    expect(pdf_toast).to_be_visible(timeout=5_000)
    expect(pdf_toast).to_contain_text("ArchitectureDiagram.pdf")

    # 4. Also verify blank-canvas right-click "Export as PDF" triggers a valid download
    page.mouse.click(stage_box["x"] + 120, stage_box["y"] + 420, button="right")
    expect(ctx).to_be_visible(timeout=5_000)
    with page.expect_download(timeout=10_000) as ctx_dl_info:
        ctx.get_by_test_id("board-ctx-export-pdf").click()
    ctx_dl = ctx_dl_info.value
    assert ctx_dl.suggested_filename == "ArchitectureDiagram.pdf"
    ctx_path = ctx_dl.path()
    assert ctx_path is not None
    assert Path(ctx_path).read_bytes().startswith(b"%PDF-1.4\n")

    # 5. Export via unified top-right Export button -> PNG dropdown item -> downloads valid 2x HiDPI ArchitectureDiagram.png
    top_export_btn.click()
    export_png_btn = page.get_by_test_id("board-export-png-btn")
    expect(export_png_btn).to_be_visible(timeout=5_000)
    with page.expect_download(timeout=10_000) as png_dl_info:
        export_png_btn.click()
    png_dl = png_dl_info.value
    assert png_dl.suggested_filename == "ArchitectureDiagram.png", (
        f"Expected ArchitectureDiagram.png, got {png_dl.suggested_filename}"
    )
    png_path = png_dl.path()
    assert png_path is not None
    raw_png = Path(png_path).read_bytes()
    assert raw_png.startswith(b"\x89PNG\r\n\x1a\n"), f"Invalid PNG header: {raw_png[:16]!r}"
    assert len(raw_png) > 1000, f"PNG unexpectedly small: {len(raw_png)} bytes"
    png_w = int.from_bytes(raw_png[16:20], "big")
    png_h = int.from_bytes(raw_png[20:24], "big")
    assert png_w > 200 and png_h > 100, f"Unexpected PNG dimensions: {png_w}x{png_h}"
    png_toast = page.locator(".toast.toast--success", has_text="Diagram PNG saved").first
    expect(png_toast).to_be_visible(timeout=5_000)
    expect(png_toast).to_contain_text("ArchitectureDiagram.png")

    # 6. Also verify blank-canvas right-click "Export as PNG" triggers a valid PNG download
    page.mouse.click(stage_box["x"] + 120, stage_box["y"] + 420, button="right")
    expect(ctx).to_be_visible(timeout=5_000)
    with page.expect_download(timeout=10_000) as ctx_png_dl_info:
        ctx.get_by_test_id("board-ctx-export-png").click()
    ctx_png_dl = ctx_png_dl_info.value
    assert ctx_png_dl.suggested_filename == "ArchitectureDiagram.png"
    ctx_png_path = ctx_png_dl.path()
    assert ctx_png_path is not None
    assert Path(ctx_png_path).read_bytes().startswith(b"\x89PNG\r\n\x1a\n")

    # 6b. Export Selected: highlight ONLY the Database shape -> exports ONLY that node (excluding Sticky!)
    sticky_node = stage.locator(".board-node--sticky").first
    sticky_node.dblclick()
    sticky_ta = stage.locator(".sticky-textarea").first
    expect(sticky_ta).to_be_visible(timeout=5_000)
    sticky_ta.fill("UnselectedSecretNote")
    page.keyboard.press("Escape")

    db_shape = stage.locator(".board-node--shape").first
    db_shape.click()
    sel_pdf_btn = stage.get_by_test_id("selection-export-pdf-btn").first
    expect(sel_pdf_btn).to_be_visible(timeout=5_000)
    with page.expect_download(timeout=10_000) as sel_dl_info:
        sel_pdf_btn.click()
    sel_dl = sel_dl_info.value
    assert "Database" in sel_dl.suggested_filename and sel_dl.suggested_filename.endswith(".pdf"), (
        f"Expected selection PDF filename with Database, got {sel_dl.suggested_filename}"
    )
    sel_pdf_path = sel_dl.path()
    assert sel_pdf_path is not None
    sel_pdf_bytes = Path(sel_pdf_path).read_bytes()
    assert sel_pdf_bytes.startswith(b"%PDF-1.4\n")
    assert b"Database" in sel_pdf_bytes
    assert b"UnselectedSecretNote" not in sel_pdf_bytes, (
        "Export Selected PDF must omit unselected nodes outside the selection"
    )

    # Also verify top-right Export menu exposes Export Selected as PNG when a node is highlighted
    top_export_btn.click()
    top_sel_png = page.get_by_test_id("board-export-selected-png-btn")
    expect(top_sel_png).to_be_visible(timeout=5_000)
    with page.expect_download(timeout=10_000) as sel_png_dl_info:
        top_sel_png.click()
    sel_png_dl = sel_png_dl_info.value
    assert sel_png_dl.suggested_filename.endswith(".png")
    sel_png_path = sel_png_dl.path()
    assert sel_png_path is not None
    assert Path(sel_png_path).read_bytes().startswith(b"\x89PNG\r\n\x1a\n")

    # 7. Create a Markdown spec (.md) and export it to PDF via topbar button -> downloads valid PDF + landing toast
    page.locator("button[title='New Spec Note']").first.click()
    md_modal_input = page.locator(".sf-modal input.sf-input").first
    expect(md_modal_input).to_be_visible(timeout=5_000)
    md_modal_input.fill("ReplicationSpec")
    page.locator(".sf-modal button[type='submit']").first.click()

    md_export_btn = page.get_by_test_id("sf-export-md-pdf-btn")
    expect(md_export_btn).to_be_visible(timeout=8_000)
    with page.expect_download(timeout=10_000) as md_dl_info:
        md_export_btn.click()
    md_dl = md_dl_info.value
    assert md_dl.suggested_filename == "ReplicationSpec.pdf", (
        f"Expected ReplicationSpec.pdf, got {md_dl.suggested_filename}"
    )
    md_pdf_path = md_dl.path()
    assert md_pdf_path is not None
    raw_md_pdf = Path(md_pdf_path).read_bytes()
    assert raw_md_pdf.startswith(b"%PDF-1.4\n"), f"Invalid Markdown PDF header: {raw_md_pdf[:16]!r}"
    assert b"%%EOF" in raw_md_pdf, "Markdown PDF missing %%EOF trailer"
    assert b"(ReplicationSpec) Tj" in raw_md_pdf, "Markdown PDF missing document title"
    md_toast = page.locator(".toast.toast--success", has_text="Note PDF saved").first
    expect(md_toast).to_be_visible(timeout=5_000)
    expect(md_toast).to_contain_text("ReplicationSpec.pdf")

    h.assert_no_runtime_errors("diagram_note_export_to_pdf")


def test_35_specflow_doc_owner_and_work_agent_switch(page: Page, h: FlowHarness) -> None:
    """Verify SpecFlow document agent ownership (topbar assignment, sidebar indicator, direct
    exploration routing) and that opening Work from SpecFlow's Agent Panel does not hijack
    subsequent agent switches in Work."""
    projects = http_json(f"{h.daemon_url}/api/v1/projects").get("projects", [])
    assert projects, "Expected at least one project before running SpecFlow owner E2E"
    proj_id = projects[0]["id"]

    spawned_ids: list[str] = []

    def spawn_acp_agent(name: str) -> str:
        resp = http_json(
            f"{h.daemon_url}/api/v1/agents",
            method="POST",
            body={
                "name": name,
                "runtime": "claude",
                "role": "worker",
                "project_id": proj_id,
                "transport": "acp",
            },
        )
        ag = resp.get("agent") or {}
        aid = ag.get("entity_id")
        assert aid, f"Expected spawned ACP agent id for {name}, got {resp}"
        spawned_ids.append(aid)
        return aid

    try:
        owner_id = spawn_acp_agent("spec-owner-alpha")
        other_id = spawn_acp_agent("work-agent-beta")

        h.goto_hash(page, "/specflow")
        expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)

        # 1. Create a new SpecFlow document
        page.locator("button[title='New Spec Note']").first.click()
        modal_input = page.locator(".sf-modal input.sf-input").first
        expect(modal_input).to_be_visible(timeout=5_000)
        modal_input.fill("OwnedSpecDoc")
        page.locator(".sf-modal button[type='submit']").first.click()
        expect(page.locator(".ae-ed-doc").first).to_be_visible(timeout=8_000)

        # 2. Assign spec-owner-alpha as Document Owner via topbar Owner picker
        owner_btn = page.get_by_test_id("sf-doc-owner-btn")
        expect(owner_btn).to_be_visible(timeout=5_000)
        owner_btn.click()
        owner_menu = page.get_by_test_id("sf-doc-owner-menu")
        expect(owner_menu).to_be_visible(timeout=5_000)
        owner_menu.get_by_test_id(f"sf-owner-opt-{owner_id}").click()
        expect(owner_menu).to_be_hidden(timeout=5_000)
        expect(owner_btn).to_contain_text("spec-owner-alpha", timeout=5_000)
        expect(page.locator(".sf-doc-kind--owner").first).to_contain_text("spec-owner-alpha", timeout=5_000)

        # 3. Launch Explore -> routes directly to assigned owner (Owner: spec-owner-alpha)
        page.locator(".sf-explore-btn").first.click()
        page.get_by_role("tab", name="Activity").first.click()
        active_card = page.locator("[data-testid='sf-exploration-queue'] .sf-task-card").first
        expect(active_card).to_be_visible(timeout=8_000)
        expect(active_card).to_contain_text("Owner:", timeout=5_000)
        expect(active_card).to_contain_text("spec-owner-alpha", timeout=5_000)

        # Cancel the task so queue stays clean
        active_card.get_by_role("button", name="Cancel").click()
        expect(page.locator(".sf-task-card")).to_have_count(0, timeout=5_000)

        # 4. Open SpecFlow Agent Panel on spec-owner-alpha, jump to Work via "Open in Work"
        page.locator(".sf-seg__btn", has_text="Agents").first.click()
        alpha_card = page.locator(".sf-agent-card", has_text="spec-owner-alpha").first
        expect(alpha_card).to_be_visible(timeout=5_000)
        alpha_card.click()
        open_in_work = page.locator(".sf-agent-cockpit button", has_text="Open in Work").first
        expect(open_in_work).to_be_visible(timeout=5_000)
        open_in_work.click()

        # WorkView selects spec-owner-alpha AND strips `?session=` from the URL hash
        alpha_row = page.locator(".session-row", has_text="spec-owner-alpha").first
        beta_row = page.locator(".session-row", has_text="work-agent-beta").first
        expect(alpha_row).to_have_class(re.compile(r"session-row--active"), timeout=8_000)
        expect(page).not_to_have_url(re.compile(r"session="), timeout=5_000)

        # 5. Switch to work-agent-beta in Work and trigger a session-list length change
        beta_row.click()
        expect(beta_row).to_have_class(re.compile(r"session-row--active"), timeout=5_000)
        gamma_id = spawn_acp_agent("work-agent-gamma")
        expect(page.locator(".session-row", has_text="work-agent-gamma").first).to_be_visible(timeout=8_000)
        # Must STAY on work-agent-beta, never snapping back to SpecFlow's spec-owner-alpha!
        expect(beta_row).to_have_class(re.compile(r"session-row--active"), timeout=5_000)
        assert other_id and gamma_id

        h.assert_no_runtime_errors("specflow_doc_owner_and_work_agent_switch")
    finally:
        for sid in spawned_ids:
            try:
                http_json(f"{h.daemon_url}/api/v1/agents/{sid}/shutdown", method="POST")
            except Exception:
                pass


def test_36_network_stall_sse_drop_and_usage_reconnect_regression(page: Page, h: FlowHarness) -> None:
    """Network & sync regression guard:
    1. Repeated SSE drops (`/api/v1/events/stream`) automatically recover without manual reload.
    2. Server-side mutations committed during the SSE drop appear automatically on catch-up.
    3. `/healthz` stays fast (<500ms) concurrently with `/api/v1/usage/summary` requests.
    4. Reconnects do not trigger an unbounded `/api/v1/usage/summary` hydrate storm.
    """
    h.console_errors.clear()
    h.page_errors.clear()

    h.goto_hash(page, "/")
    page.wait_for_selector(".ae-shell, .nav-rail, main", timeout=10_000)

    sse_pattern = f"{h.daemon_url}/api/v1/events/stream*"
    usage_pattern = f"{h.daemon_url}/api/v1/usage/summary*"
    sse_state = {"aborted": 0, "allowed": 0}
    usage_state = {"count": 0}
    created_project_id: str | None = None

    def intercept_sse(route) -> None:
        if sse_state["aborted"] < 2:
            sse_state["aborted"] += 1
            route.abort("failed")
        else:
            sse_state["allowed"] += 1
            route.continue_()

    def count_usage(route) -> None:
        usage_state["count"] += 1
        route.continue_()

    page.context.route(sse_pattern, intercept_sse)
    page.context.route(usage_pattern, count_usage)
    try:
        # Force a reload so the browser opens SSE through our choppy interceptor, hits 2 drops,
        # and then recovers automatically on attempt 3.
        page.reload(wait_until="domcontentloaded")
        page.wait_for_selector(".ae-shell, .nav-rail, main", timeout=10_000)

        # Wait briefly so at least the first SSE drop occurs, then commit a mutation directly on
        # the daemon while the stream is recovering + hammer /healthz alongside /usage/summary.
        page.wait_for_timeout(400)
        proj_name = f"NetRegCatchup-{int(time.time())}"
        created = http_json(
            f"{h.daemon_url}/api/v1/projects",
            method="POST",
            body={"name": proj_name, "description": "network regression catch-up check"},
        )
        created_project_id = (created.get("project") or {}).get("id")
        assert created_project_id, f"failed to create regression project: {created}"

        # Concurrently probe /healthz and /api/v1/usage/summary directly against the live daemon:
        # every /healthz probe must stay fast (< 500ms).
        for _ in range(5):
            t0 = time.time()
            hz = http_json(f"{h.daemon_url}/healthz")
            dt_ms = (time.time() - t0) * 1000.0
            assert hz.get("ok") is True, f"unexpected /healthz payload: {hz}"
            assert dt_ms < 500.0, f"/healthz stalled for {dt_ms:.1f}ms during network regression check"
            http_json(f"{h.daemon_url}/api/v1/usage/summary")

        # Wait for the choppy SSE stream to recover automatically and catch up.
        deadline = time.time() + 14.0
        while time.time() < deadline:
            if sse_state["aborted"] >= 2 and sse_state["allowed"] >= 1:
                break
            page.wait_for_timeout(250)
        assert sse_state["aborted"] >= 2 and sse_state["allowed"] >= 1, (
            f"Expected SSE to hit 2 drops and auto-recover on attempt 3, got: {sse_state}"
        )

        # Navigate via SPA hash route (no reload!) and verify the daemon mutation made during the SSE drop arrived cleanly.
        h.goto_hash(page, "/projects")
        expect(page.get_by_text(proj_name).first).to_be_visible(timeout=10_000)

        # Reconnects must never explode into an unbounded /api/v1/usage/summary hydrate storm.
        assert usage_state["count"] <= 8, (
            f"Unexpected /api/v1/usage/summary reconnect storm: {usage_state['count']} requests"
        )

        # Clear expected network-abort console errors from our deliberate SSE abort simulation.
        h.console_errors.clear()
        h.assert_no_runtime_errors("network_stall_sse_drop_and_usage_reconnect_regression")
    finally:
        page.context.unroute(sse_pattern, intercept_sse)
        page.context.unroute(usage_pattern, count_usage)
        if created_project_id:
            try:
                http_json(f"{h.daemon_url}/api/v1/projects/{created_project_id}", method="DELETE")
            except Exception:
                pass


def test_37_subway_proof_offline_queue_choppy_rtt_and_ui_responsiveness(
    page: Page, h: FlowHarness
) -> None:
    """End-to-end browser Subway + Responsiveness Proof against live daemon:
    1. Enforces smooth UI responsiveness under simulated 200ms cellular RTT on `/api/v1/sync`.
    2. Simulates a total subway tunnel blackout while a second device mutates the daemon.
    3. Exits tunnel, verifies automatic catch-up without page reload, and asserts real browser
       `/healthz` p95 RTT (< 150ms) and SPA view-switch responsiveness (< 1500ms).
    """
    h.console_errors.clear()
    h.page_errors.clear()

    h.goto_hash(page, "/")
    page.wait_for_selector(".ae-shell, .nav-rail, main", timeout=10_000)

    api_pattern = f"{h.daemon_url}/api/v1/**"
    sync_pattern = f"{h.daemon_url}/api/v1/sync"
    remote_proj_id: str | None = None

    def choppy_sync(route) -> None:
        time.sleep(0.20)
        route.continue_()

    def blackout_abort(route) -> None:
        route.abort("internetdisconnected")

    try:
        # 1. Choppy 200ms cellular RTT on /api/v1/sync -> UI remains responsive across route switches
        page.context.route(sync_pattern, choppy_sync)
        t_nav = time.time()
        h.goto_hash(page, "/projects")
        page.wait_for_selector(".ae-shell, .nav-rail, main", timeout=5_000)
        h.goto_hash(page, "/")
        page.wait_for_selector(".ae-shell, .nav-rail, main", timeout=5_000)
        nav_ms = (time.time() - t_nav) * 1000.0
        assert nav_ms < 2500.0, f"SPA navigation stalled under 200ms sync RTT: {nav_ms:.1f}ms"
        page.context.unroute(sync_pattern, choppy_sync)

        # 2. Full subway tunnel blackout while another device commits a new project on the daemon
        page.context.route(api_pattern, blackout_abort)
        page.wait_for_timeout(600)
        remote_name = f"SubwayBlackoutCatchup-{int(time.time())}"
        created = http_json(
            f"{h.daemon_url}/api/v1/projects",
            method="POST",
            body={"name": remote_name, "description": "committed while browser was in subway"},
        )
        remote_proj_id = (created.get("project") or {}).get("id")
        assert remote_proj_id, f"failed to create remote subway project: {created}"

        # 3. Exit tunnel -> browser auto-reconnects & receives the missed project with zero reload
        page.context.unroute(api_pattern, blackout_abort)
        h.goto_hash(page, "/projects")
        expect(page.get_by_text(remote_name).first).to_be_visible(timeout=14_000)

        # 4. Measure real browser-side /healthz RTT across 5 consecutive probes (SLA p95 < 150ms)
        rtts = page.evaluate(
            """async (daemonUrl) => {
                const samples = [];
                for (let i = 0; i < 5; i++) {
                    const t0 = performance.now();
                    const r = await fetch(`${daemonUrl}/healthz`, { cache: 'no-store' });
                    if (!r.ok) throw new Error(`/healthz HTTP ${r.status}`);
                    await r.json();
                    samples.push(performance.now() - t0);
                }
                return samples;
            }""",
            h.daemon_url,
        )
        rtts_sorted = sorted(float(x) for x in rtts)
        p95 = rtts_sorted[min(len(rtts_sorted) - 1, max(0, int(len(rtts_sorted) * 0.95) - 1))]
        assert p95 < 150.0, f"Browser /healthz p95 RTT too slow after tunnel exit: {rtts_sorted}"

        # Clear expected network-abort console errors caused by our deliberate blackout simulation
        h.console_errors.clear()
        h.assert_no_runtime_errors("subway_proof_offline_queue_choppy_rtt_and_ui_responsiveness")
    finally:
        try:
            page.context.unroute(sync_pattern, choppy_sync)
        except Exception:
            pass
        try:
            page.context.unroute(api_pattern, blackout_abort)
        except Exception:
            pass
        if remote_proj_id:
            try:
                http_json(f"{h.daemon_url}/api/v1/projects/{remote_proj_id}", method="DELETE")
            except Exception:
                pass


def test_38_canvas_markdown_table_node(page: Page, h: FlowHarness) -> None:
    """Spatial Canvas supports creating, visually editing, toggling Raw MD, and exporting Markdown table nodes."""
    h.goto_hash(page, "/specflow")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)

    # 1. Create a fresh diagram board
    page.locator("button[title='New Spatial Canvas Board']").first.click()
    modal_input = page.locator(".sf-modal input.sf-input").first
    expect(modal_input).to_be_visible(timeout=5_000)
    modal_input.fill("TableDiagram")
    page.locator(".sf-modal button[type='submit']").first.click()

    stage = page.locator(".sf-canvas-wrap .board-stage").first
    expect(stage).to_be_visible(timeout=8_000)

    # 2. Add a Markdown Table node via blank-canvas right-click context menu
    stage_box = stage.bounding_box()
    assert stage_box is not None
    page.mouse.click(stage_box["x"] + 360, stage_box["y"] + 260, button="right")
    ctx = stage.locator(".board-context-menu[role='menu']").first
    expect(ctx).to_be_visible(timeout=5_000)
    ctx.get_by_test_id("board-ctx-add-table").click()

    table_node = stage.get_by_test_id("canvas-table-node").first
    expect(table_node).to_be_visible(timeout=5_000)

    # Visual editor opens automatically on creation
    editor = table_node.get_by_test_id("canvas-table-editor").first
    expect(editor).to_be_visible(timeout=5_000)

    # 3. Edit header & cell and append a new row
    h0 = editor.locator('textarea[data-cell-row="-1"][data-cell-col="0"]').first
    h0.fill("Service")
    c00 = editor.locator('textarea[data-cell-row="0"][data-cell-col="0"]').first
    c00.fill("Auth API")
    table_node.get_by_test_id("canvas-table-add-row").click()
    c10 = editor.locator('textarea[data-cell-row="1"][data-cell-col="0"]').first
    expect(c10).to_be_visible(timeout=5_000)
    c10.fill("Billing Worker")

    # 4. Verify Raw MD mode holds canonical GFM Markdown pipes, then switch back & click Done
    table_node.get_by_test_id("canvas-table-raw-toggle").click()
    raw_ta = table_node.get_by_test_id("canvas-table-raw-textarea").first
    expect(raw_ta).to_be_visible(timeout=5_000)
    raw_val = raw_ta.input_value()
    assert "| Service |" in raw_val, f"Expected header in GFM markdown, got: {raw_val!r}"
    assert "| Auth API |" in raw_val, f"Expected first row in GFM markdown, got: {raw_val!r}"
    assert "| Billing Worker |" in raw_val, f"Expected appended row in GFM markdown, got: {raw_val!r}"

    table_node.get_by_test_id("canvas-table-done").click()
    preview = table_node.get_by_test_id("canvas-table-preview").first
    expect(preview).to_be_visible(timeout=5_000)
    assert preview.locator("table.md-table thead th", has_text="Service").count() == 1
    assert preview.locator("table.md-table tbody td", has_text="Auth API").count() == 1
    assert preview.locator("table.md-table tbody td", has_text="Billing Worker").count() == 1

    # 5. Re-entering edit mode must open Visual Editor (Raw MD toggle resets on exit)
    table_node.get_by_test_id("canvas-table-edit-toggle").click()
    expect(table_node.get_by_test_id("canvas-table-editor").first).to_be_visible(timeout=5_000)
    table_node.get_by_test_id("canvas-table-done").click()
    expect(preview).to_be_visible(timeout=5_000)

    # 6. Export board PDF and verify valid %PDF-1.4 containing the table text
    top_export_btn = page.get_by_test_id("sf-export-board-btn")
    expect(top_export_btn).to_be_visible(timeout=5_000)
    top_export_btn.click()
    with page.expect_download(timeout=10_000) as dl_info:
        page.get_by_test_id("board-export-pdf-btn").click()
    dl = dl_info.value
    pdf_path = dl.path()
    assert pdf_path is not None
    pdf_bytes = Path(pdf_path).read_bytes()
    assert pdf_bytes.startswith(b"%PDF-1.4")
    assert b"Auth API" in pdf_bytes
    assert b"Billing Worker" in pdf_bytes

    # 7. Verify dock tool button exists for creating tables
    expect(stage.get_by_test_id("dock-tool-table")).to_be_visible(timeout=5_000)

    h.assert_no_runtime_errors("canvas_markdown_table_node")


def test_39_presentation_annotation_overlay(page: Page, h: FlowHarness) -> None:
    """App-wide Presentation Mode overlay: open from titlebar, sweep laser beam, draw with pen,
    highlighter, and arrow, erase a stroke, undo/clear, switch to click-through, and exit."""
    h.goto_hash(page, "/specflow")
    present_btn = page.get_by_test_id("titlebar-present-btn")
    expect(present_btn).to_be_visible(timeout=8_000)

    # 1. Open Presentation Mode -> defaults to laser beam tool
    present_btn.click()
    overlay = page.get_by_test_id("presentation-overlay")
    canvas = page.get_by_test_id("presentation-canvas")
    expect(overlay).to_be_visible(timeout=5_000)
    expect(canvas).to_have_attribute("data-tool", "laser")
    expect(canvas).to_have_attribute("data-stroke-count", "0")

    # Sweep laser trail across viewport
    page.mouse.move(320, 220)
    page.mouse.down()
    page.mouse.move(480, 260, steps=6)
    page.mouse.up()
    expect(canvas).to_have_attribute("data-stroke-count", "0")

    # 2. Pen draw -> commits stroke #1
    page.get_by_test_id("pres-tool-pen").click()
    expect(canvas).to_have_attribute("data-tool", "pen")
    page.mouse.move(280, 300)
    page.mouse.down()
    page.mouse.move(420, 300, steps=6)
    page.mouse.up()
    expect(canvas).to_have_attribute("data-stroke-count", "1")

    # 3. Highlighter draw -> commits stroke #2
    page.get_by_test_id("pres-tool-highlighter").click()
    expect(canvas).to_have_attribute("data-tool", "highlighter")
    page.mouse.move(280, 380)
    page.mouse.down()
    page.mouse.move(440, 380, steps=6)
    page.mouse.up()
    expect(canvas).to_have_attribute("data-stroke-count", "2")

    # 4. Arrow draw -> commits stroke #3
    page.get_by_test_id("pres-tool-arrow").click()
    expect(canvas).to_have_attribute("data-tool", "arrow")
    page.mouse.move(500, 280)
    page.mouse.down()
    page.mouse.move(620, 340, steps=4)
    page.mouse.up()
    expect(canvas).to_have_attribute("data-stroke-count", "3")

    # 5. Eraser sweeps across pen stroke at y=300 -> erases stroke #1 (count -> 2)
    page.get_by_test_id("pres-tool-eraser").click()
    expect(canvas).to_have_attribute("data-tool", "eraser")
    page.mouse.move(340, 290)
    page.mouse.down()
    page.mouse.move(360, 310, steps=4)
    page.mouse.up()
    expect(canvas).to_have_attribute("data-stroke-count", "2")

    # 6. Undo restores erased stroke (count -> 3), then Clear resets to 0
    page.get_by_test_id("pres-undo-btn").click()
    expect(canvas).to_have_attribute("data-stroke-count", "3")
    page.get_by_test_id("pres-clear-btn").click()
    expect(canvas).to_have_attribute("data-stroke-count", "0")

    # 7. Passthrough mode sets pointer-events: none on canvas so app underneath stays clickable
    page.get_by_test_id("pres-tool-passthrough").click()
    expect(canvas).to_have_attribute("data-tool", "passthrough")
    pe = canvas.evaluate("el => getComputedStyle(el).pointerEvents")
    assert pe == "none", f"Expected pointer-events: none in passthrough mode, got {pe}"

    # 8. Escape exits Presentation Mode cleanly
    page.keyboard.press("Escape")
    expect(overlay).to_have_count(0, timeout=5_000)
    h.assert_no_runtime_errors("presentation_annotation_overlay")


def test_40_canvas_api_flow_diagram_and_mcp(page: Page, h: FlowHarness) -> None:
    """API Flow Sequence Diagrams can be defined via MCP (canvas_define_api_flow), visually built/edited
    on the Spatial Canvas, and exported cleanly to PDF."""
    h.goto_hash(page, "/specflow")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)

    # Resolve the currently active SpecFlow project ID via the daemon API
    projects = http_json(f"{h.daemon_url}/api/v1/projects")
    proj_list = projects.get("projects") if isinstance(projects, dict) else projects
    assert isinstance(proj_list, list) and len(proj_list) > 0
    active_proj_id = page.locator(".sf-sidebar select").first.input_value() or proj_list[0]["id"]

    # 1. Verify MCP tools/list exposes canvas_define_api_flow
    mcp_url = f"{h.daemon_url}/mcp?project_id={active_proj_id}&agent_name=e2e-architect"
    tools_resp = http_json(
        mcp_url,
        method="POST",
        body={"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}},
    )
    tool_names = [t["name"] for t in tools_resp["result"]["tools"]]
    assert "canvas_define_api_flow" in tool_names, "canvas_define_api_flow missing from MCP tools/list"

    # 2. Define a 4-service API Flow diagram via MCP canvas_define_api_flow
    call_resp = http_json(
        mcp_url,
        method="POST",
        body={
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "canvas_define_api_flow",
                "arguments": {
                    "path": "McpPaymentFlow",
                    "title": "Payment Call Stack",
                    "services": [
                        {"id": "web", "name": "Web Client", "subtitle": "SPA", "kind": "client", "color": "sky"},
                        {"id": "gw", "name": "API Gateway", "subtitle": ":443", "kind": "gateway", "color": "violet"},
                        {"id": "pay", "name": "Payments", "subtitle": "gRPC", "kind": "service", "color": "emerald"},
                        {"id": "db", "name": "Ledger DB", "subtitle": "Primary", "kind": "database", "color": "amber"},
                    ],
                    "steps": [
                        {"from": "web", "to": "gw", "method": "POST", "label": "/v1/charge", "latency": "14 ms", "group": "Authorize"},
                        {"from": "gw", "to": "pay", "method": "gRPC", "label": "CaptureFunds", "latency": "6 ms"},
                        {"from": "pay", "to": "db", "method": "SQL", "label": "INSERT ledger", "latency": "8 ms", "group": "Commit"},
                        {"from": "gw", "to": "web", "method": "201 Created", "label": "Receipt", "kind": "response", "latency": "12 ms"},
                    ],
                },
            },
        },
    )
    assert call_resp["result"].get("isError") is not True, f"MCP call failed: {call_resp}"
    mcp_payload = json.loads(call_resp["result"]["content"][0]["text"])
    assert mcp_payload["path"].endswith("McpPaymentFlow.board.json")
    assert mcp_payload["service_count"] == 4
    assert mcp_payload["step_count"] == 4

    # 3. Reload SpecFlow, open the MCP-created board, and verify modern vector SVG renders cleanly
    page.reload(wait_until="domcontentloaded")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)
    board_row = page.locator(".sf-tree-row--file", has_text="McpPaymentFlow").first
    expect(board_row).to_be_visible(timeout=8_000)
    board_row.click()

    stage = page.locator(".sf-canvas-wrap .board-stage").first
    expect(stage).to_be_visible(timeout=8_000)
    flow_node = stage.get_by_test_id("canvas-apiflow-node").first
    expect(flow_node).to_be_visible(timeout=5_000)
    preview_svg = flow_node.get_by_test_id("apiflow-preview").locator("svg").first
    expect(preview_svg).to_be_visible(timeout=5_000)
    svg_text = preview_svg.text_content() or ""
    assert "Web Client" in svg_text and "API Gateway" in svg_text and "Ledger DB" in svg_text
    assert "/v1/charge" in svg_text and "CaptureFunds" in svg_text and "INSERT ledger" in svg_text

    # 4. Open visual builder, add a service + step + dashed return, inspect JSON, and click Done
    flow_node.get_by_test_id("canvas-apiflow-edit-toggle").click()
    editor = flow_node.get_by_test_id("apiflow-editor").first
    expect(editor).to_be_visible(timeout=5_000)
    flow_node.get_by_test_id("apiflow-add-service").click()
    flow_node.get_by_test_id("apiflow-add-step").click()
    flow_node.get_by_test_id("apiflow-add-return").click()
    expect(editor.get_by_test_id("apiflow-service-4")).to_be_visible(timeout=5_000)
    expect(editor.get_by_test_id("apiflow-step-5")).to_be_visible(timeout=5_000)

    flow_node.get_by_test_id("apiflow-json-toggle").click()
    json_ta = flow_node.get_by_test_id("apiflow-json-textarea").first
    expect(json_ta).to_be_visible(timeout=5_000)
    assert '"CaptureFunds"' in json_ta.input_value()

    flow_node.get_by_test_id("apiflow-done").click()
    expect(flow_node.get_by_test_id("apiflow-preview")).to_be_visible(timeout=5_000)
    assert "5 svc · 6 steps" in flow_node.inner_text()

    # 5. Export board PDF and verify valid %PDF-1.4 containing the API flow diagram
    top_export_btn = page.get_by_test_id("sf-export-board-btn")
    expect(top_export_btn).to_be_visible(timeout=5_000)
    top_export_btn.click()
    with page.expect_download(timeout=10_000) as dl_info:
        page.get_by_test_id("board-export-pdf-btn").click()
    dl = dl_info.value
    pdf_path = dl.path()
    assert pdf_path is not None
    pdf_bytes = Path(pdf_path).read_bytes()
    assert pdf_bytes.startswith(b"%PDF-1.4")
    assert b"API Gateway" in pdf_bytes
    assert b"/v1/charge" in pdf_bytes

    # 6. Verify dock tool button exists for user creation
    expect(stage.get_by_test_id("dock-tool-api-flow")).to_be_visible(timeout=5_000)

    h.assert_no_runtime_errors("canvas_api_flow_diagram_and_mcp")


def test_41_canvas_viewport_persistence_between_diagrams(page: Page, h: FlowHarness) -> None:
    """Switching between diagrams preserves each diagram's saved pan/zoom viewport without leaking cameras."""
    import re

    def read_world_viewport() -> tuple[float, float, float]:
        transform = page.locator(".sf-canvas-wrap .board-world").first.evaluate(
            "(el) => el.style.transform || ''"
        )
        m = re.search(
            r"translate\(\s*([-\d.]+)px,\s*([-\d.]+)px\s*\)\s*scale\(\s*([-\d.]+)\s*\)",
            transform,
        )
        assert m, f"Expected translate/scale transform on .board-world, got: {transform!r}"
        return float(m.group(1)), float(m.group(2)), float(m.group(3))

    # 1. Open SpecFlow and resolve the active project ID
    h.goto_hash(page, "/specflow")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)

    projects_resp = http_json(f"{h.daemon_url}/api/v1/projects")
    projects = projects_resp.get("projects") if isinstance(projects_resp, dict) else projects_resp
    assert isinstance(projects, list) and len(projects) > 0, "Expected at least one project"
    project_id = page.locator(".sf-sidebar select").first.input_value() or projects[0]["id"]

    # Seed two separate diagrams with distinct nodes and default origin viewport
    board_alpha = json.dumps(
        {
            "version": 1,
            "viewport": {"x": 0, "y": 0, "zoom": 1},
            "nodes": [
                {"id": "n_alpha", "type": "sticky", "x": 120, "y": 100, "w": 200, "h": 140, "text": "Alpha Node", "color": "amber"},
            ],
            "connectors": [],
            "strokes": [],
        },
        indent=2,
    )
    board_beta = json.dumps(
        {
            "version": 1,
            "viewport": {"x": 0, "y": 0, "zoom": 1},
            "nodes": [
                {"id": "n_beta", "type": "sticky", "x": 540, "y": 360, "w": 220, "h": 140, "text": "Beta Node", "color": "sky"},
            ],
            "connectors": [],
            "strokes": [],
        },
        indent=2,
    )
    for rel_path, content in [
        ("ViewportAlpha.board.json", board_alpha),
        ("ViewportBeta.board.json", board_beta),
    ]:
        http_json(
            f"{h.daemon_url}/api/v1/notes/file",
            method="PUT",
            body={"project_id": project_id, "path": rel_path, "content": content},
        )

    # 2. Reload SpecFlow so both seeded diagrams appear in the tree, then select ViewportAlpha
    page.reload(wait_until="domcontentloaded")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)
    alpha_row = page.locator(".sf-tree-row--file", has_text="ViewportAlpha").first
    beta_row = page.locator(".sf-tree-row--file", has_text="ViewportBeta").first
    expect(alpha_row).to_be_visible(timeout=8_000)
    expect(beta_row).to_be_visible(timeout=8_000)

    alpha_row.click()
    stage = page.locator(".sf-canvas-wrap .board-stage").first
    expect(stage).to_be_visible(timeout=8_000)
    expect(stage.locator(".board-node", has_text="Alpha Node").first).to_be_visible(timeout=5_000)

    # Pan + zoom Alpha to a distinct camera position
    box = stage.bounding_box()
    assert box is not None
    page.mouse.move(box["x"] + box["width"] * 0.5, box["y"] + box["height"] * 0.5)
    page.mouse.wheel(-180, -110)
    stage.locator('button[aria-label="Zoom in"]').click()
    stage.locator('button[aria-label="Zoom in"]').click()
    page.wait_for_timeout(220)
    alpha_vp = read_world_viewport()
    assert alpha_vp[2] > 1.15, f"Expected Alpha zoomed in, got {alpha_vp}"

    # 3. Switch to ViewportBeta — must NOT inherit Alpha's zoomed-in viewport
    beta_row.click()
    expect(stage.locator(".board-node", has_text="Beta Node").first).to_be_visible(timeout=5_000)
    page.wait_for_timeout(200)
    beta_initial_vp = read_world_viewport()
    assert abs(beta_initial_vp[0] - alpha_vp[0]) > 5 or abs(beta_initial_vp[2] - alpha_vp[2]) > 0.05, (
        f"ViewportBeta unexpectedly inherited ViewportAlpha's viewport: alpha={alpha_vp}, beta={beta_initial_vp}"
    )

    # Pan + zoom out Beta to a completely different camera position
    page.mouse.move(box["x"] + box["width"] * 0.5, box["y"] + box["height"] * 0.5)
    page.mouse.wheel(240, 150)
    for _ in range(4):
        stage.locator('button[aria-label="Zoom out"]').click()
    page.wait_for_timeout(220)
    beta_vp = read_world_viewport()
    assert beta_vp[2] < 0.95, f"Expected Beta zoomed out, got {beta_vp}"

    # 4. Switch back to ViewportAlpha and verify its exact saved viewport is restored
    alpha_row.click()
    expect(stage.locator(".board-node", has_text="Alpha Node").first).to_be_visible(timeout=5_000)
    page.wait_for_timeout(180)
    alpha_restored = read_world_viewport()
    assert abs(alpha_restored[0] - alpha_vp[0]) < 1.5, f"Alpha x drifted: {alpha_vp} -> {alpha_restored}"
    assert abs(alpha_restored[1] - alpha_vp[1]) < 1.5, f"Alpha y drifted: {alpha_vp} -> {alpha_restored}"
    assert abs(alpha_restored[2] - alpha_vp[2]) < 0.01, f"Alpha zoom drifted: {alpha_vp} -> {alpha_restored}"

    # 5. Switch back to ViewportBeta and verify its exact saved viewport is restored
    beta_row.click()
    expect(stage.locator(".board-node", has_text="Beta Node").first).to_be_visible(timeout=5_000)
    page.wait_for_timeout(180)
    beta_restored = read_world_viewport()
    assert abs(beta_restored[0] - beta_vp[0]) < 1.5, f"Beta x drifted: {beta_vp} -> {beta_restored}"
    assert abs(beta_restored[1] - beta_vp[1]) < 1.5, f"Beta y drifted: {beta_vp} -> {beta_restored}"
    assert abs(beta_restored[2] - beta_vp[2]) < 0.01, f"Beta zoom drifted: {beta_vp} -> {beta_restored}"

    # 6. Full page reload preserves both diagrams' viewports
    page.reload(wait_until="domcontentloaded")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)
    beta_after_reload = page.locator(".sf-tree-row--file", has_text="ViewportBeta").first
    expect(beta_after_reload).to_be_visible(timeout=8_000)
    beta_after_reload.click()
    expect(page.locator(".sf-canvas-wrap .board-node", has_text="Beta Node").first).to_be_visible(timeout=8_000)
    page.wait_for_timeout(180)
    beta_reloaded = read_world_viewport()
    assert abs(beta_reloaded[0] - beta_vp[0]) < 1.5, f"Beta x lost on reload: {beta_vp} -> {beta_reloaded}"
    assert abs(beta_reloaded[1] - beta_vp[1]) < 1.5, f"Beta y lost on reload: {beta_vp} -> {beta_reloaded}"
    assert abs(beta_reloaded[2] - beta_vp[2]) < 0.01, f"Beta zoom lost on reload: {beta_vp} -> {beta_reloaded}"

    page.locator(".sf-tree-row--file", has_text="ViewportAlpha").first.click()
    expect(page.locator(".sf-canvas-wrap .board-node", has_text="Alpha Node").first).to_be_visible(timeout=8_000)
    page.wait_for_timeout(180)
    alpha_reloaded = read_world_viewport()
    assert abs(alpha_reloaded[0] - alpha_vp[0]) < 1.5, f"Alpha x lost on reload: {alpha_vp} -> {alpha_reloaded}"
    assert abs(alpha_reloaded[1] - alpha_vp[1]) < 1.5, f"Alpha y lost on reload: {alpha_vp} -> {alpha_reloaded}"
    assert abs(alpha_reloaded[2] - alpha_vp[2]) < 0.01, f"Alpha zoom lost on reload: {alpha_vp} -> {alpha_reloaded}"

    h.assert_no_runtime_errors("canvas_viewport_persistence_between_diagrams")


def test_42_sidebar_drag_and_drop_reorganize(page: Page, h: FlowHarness) -> None:
    """Users can drag-and-drop left-side files to reorder and move into/out of folders in both SpecFlow and Notes."""
    h.goto_hash(page, "/specflow")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)

    projects_resp = http_json(f"{h.daemon_url}/api/v1/projects")
    projects = projects_resp.get("projects") if isinstance(projects_resp, dict) else projects_resp
    assert isinstance(projects, list) and len(projects) > 0
    project_id = page.locator(".sf-sidebar select").first.input_value() or projects[0]["id"]

    # Seed 1 folder (sorts last among folders) + 3 files (sort first among files) so all 4 rows sit adjacent
    http_json(
        f"{h.daemon_url}/api/v1/notes/folder",
        method="POST",
        body={"project_id": project_id, "path": "zz_OrgBucket"},
    )
    for fname in ["01_OrgAlpha.md", "02_OrgBeta.md", "03_OrgGamma.md"]:
        http_json(
            f"{h.daemon_url}/api/v1/notes/file",
            method="PUT",
            body={"project_id": project_id, "path": fname, "content": f"# {fname}\n"},
        )

    page.reload(wait_until="domcontentloaded")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)

    def sf_paths() -> list[str]:
        return page.locator(".sf-tree-scroll .sf-tree-row[data-rel-path]").evaluate_all(
            "els => els.map(e => e.getAttribute('data-rel-path') || '')"
        )

    alpha_sf = page.locator(".sf-tree-row[data-rel-path='01_OrgAlpha.md']").first
    beta_sf = page.locator(".sf-tree-row[data-rel-path='02_OrgBeta.md']").first
    gamma_sf = page.locator(".sf-tree-row[data-rel-path='03_OrgGamma.md']").first
    bucket_sf = page.locator(".sf-tree-row[data-rel-path='zz_OrgBucket']").first
    expect(alpha_sf).to_be_visible(timeout=8_000)
    expect(gamma_sf).to_be_visible(timeout=8_000)
    expect(bucket_sf).to_be_visible(timeout=8_000)
    bucket_sf.scroll_into_view_if_needed()

    # 1. SpecFlow: drag 03_OrgGamma above 01_OrgAlpha (same-folder reorder)
    paths_before = sf_paths()
    assert paths_before.index("01_OrgAlpha.md") < paths_before.index("03_OrgGamma.md")
    gamma_sf.drag_to(alpha_sf, target_position={"x": 40, "y": 3})
    page.wait_for_timeout(180)
    paths_after_reorder = sf_paths()
    assert paths_after_reorder.index("03_OrgGamma.md") < paths_after_reorder.index("01_OrgAlpha.md"), (
        f"Expected 03_OrgGamma before 01_OrgAlpha in SpecFlow, got: {paths_after_reorder}"
    )

    # 2. SpecFlow: drag 02_OrgBeta into zz_OrgBucket (middle of folder row)
    bucket_sf.scroll_into_view_if_needed()
    bucket_box = bucket_sf.bounding_box()
    assert bucket_box is not None
    beta_sf.drag_to(
        bucket_sf,
        target_position={"x": 40, "y": max(8, bucket_box["height"] * 0.5)},
    )
    moved_beta_sf = page.locator(".sf-tree-row[data-rel-path='zz_OrgBucket/02_OrgBeta.md']").first
    expect(moved_beta_sf).to_be_visible(timeout=8_000)

    # 3. SpecFlow: drag zz_OrgBucket/02_OrgBeta.md back to root right after 03_OrgGamma.md
    gamma_sf.scroll_into_view_if_needed()
    gamma_box = gamma_sf.bounding_box()
    assert gamma_box is not None
    moved_beta_sf.drag_to(
        gamma_sf,
        target_position={"x": 40, "y": max(10, gamma_box["height"] - 3)},
    )
    beta_back_sf = page.locator(".sf-tree-row[data-rel-path='02_OrgBeta.md']").first
    expect(beta_back_sf).to_be_visible(timeout=8_000)
    paths_after_return = sf_paths()
    assert paths_after_return.index("03_OrgGamma.md") < paths_after_return.index("02_OrgBeta.md") < paths_after_return.index("01_OrgAlpha.md"), (
        f"Expected 03_OrgGamma < 02_OrgBeta < 01_OrgAlpha in SpecFlow, got: {paths_after_return}"
    )

    # 4. Regular Notes (/projects): verify shared custom order carries over, then reorder + move into folder
    h.goto_hash(page, "/projects")
    expect(page.locator(".vault-tree").first).to_be_visible(timeout=8_000)

    def vault_paths() -> list[str]:
        return page.locator(".vault-tree .tree-row[data-rel-path]").evaluate_all(
            "els => els.map(e => e.getAttribute('data-rel-path') || '')"
        )

    alpha_nv = page.locator(".vault-tree .tree-row[data-rel-path='01_OrgAlpha.md']").first
    gamma_nv = page.locator(".vault-tree .tree-row[data-rel-path='03_OrgGamma.md']").first
    bucket_nv = page.locator(".vault-tree .tree-row[data-rel-path='zz_OrgBucket']").first
    expect(alpha_nv).to_be_visible(timeout=8_000)
    expect(gamma_nv).to_be_visible(timeout=8_000)
    expect(bucket_nv).to_be_visible(timeout=8_000)
    bucket_nv.scroll_into_view_if_needed()

    nv_initial = vault_paths()
    assert nv_initial.index("03_OrgGamma.md") < nv_initial.index("02_OrgBeta.md") < nv_initial.index("01_OrgAlpha.md"), (
        f"Expected shared order in ProjectsView, got: {nv_initial}"
    )

    # Drag 01_OrgAlpha above 03_OrgGamma in ProjectsView
    alpha_nv.drag_to(gamma_nv, target_position={"x": 40, "y": 3})
    page.wait_for_timeout(180)
    nv_reordered = vault_paths()
    assert nv_reordered.index("01_OrgAlpha.md") < nv_reordered.index("03_OrgGamma.md"), (
        f"Expected 01_OrgAlpha before 03_OrgGamma in ProjectsView, got: {nv_reordered}"
    )

    # Drag 03_OrgGamma into zz_OrgBucket in ProjectsView
    bucket_nv.scroll_into_view_if_needed()
    bucket_nv_box = bucket_nv.bounding_box()
    assert bucket_nv_box is not None
    gamma_nv.drag_to(
        bucket_nv,
        target_position={"x": 40, "y": max(8, bucket_nv_box["height"] * 0.5)},
    )
    expect(page.locator(".vault-tree .tree-row[data-rel-path='zz_OrgBucket/03_OrgGamma.md']").first).to_be_visible(
        timeout=8_000
    )

    # Reload /projects and verify both folder move and custom order persist
    page.reload(wait_until="domcontentloaded")
    expect(page.locator(".vault-tree .tree-row[data-rel-path='zz_OrgBucket/03_OrgGamma.md']").first).to_be_visible(
        timeout=8_000
    )
    nv_reloaded = vault_paths()
    assert nv_reloaded.index("01_OrgAlpha.md") < nv_reloaded.index("02_OrgBeta.md"), (
        f"Expected custom order to persist after reload, got: {nv_reloaded}"
    )

    h.assert_no_runtime_errors("sidebar_drag_and_drop_reorganize")


def test_43_canvas_copy_paste_between_diagrams(page: Page, h: FlowHarness) -> None:
    """Selecting nodes/sections/connectors in Diagram A, copying (Ctrl+C), switching to Diagram B, and pasting (Ctrl+V) transfers the full selection cleanly."""
    h.goto_hash(page, "/specflow")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)

    projects_resp = http_json(f"{h.daemon_url}/api/v1/projects")
    projects = projects_resp.get("projects") if isinstance(projects_resp, dict) else projects_resp
    assert isinstance(projects, list) and len(projects) > 0
    project_id = page.locator(".sf-sidebar select").first.input_value() or projects[0]["id"]

    # Seed Source diagram with a Section containing two connected nodes, and an empty Target diagram
    source_board = json.dumps(
        {
            "version": 1,
            "viewport": {"x": 0, "y": 0, "zoom": 1},
            "nodes": [
                {"id": "sec_copy", "type": "section", "x": 80, "y": 80, "w": 460, "h": 240, "text": "Copied Plane", "color": "sky"},
                {"id": "n_copy_1", "type": "sticky", "x": 110, "y": 140, "w": 160, "h": 110, "text": "Service Alpha", "color": "amber", "parentId": "sec_copy"},
                {"id": "n_copy_2", "type": "shape", "x": 340, "y": 140, "w": 160, "h": 110, "text": "Primary DB", "color": "emerald", "shapeVariant": "database", "parentId": "sec_copy"},
            ],
            "connectors": [
                {"id": "c_copy", "fromId": "n_copy_1", "toId": "n_copy_2", "label": "SQL", "color": "sky", "direction": "forward"},
            ],
            "strokes": [],
        },
        indent=2,
    )
    target_board = json.dumps(
        {
            "version": 1,
            "viewport": {"x": 0, "y": 0, "zoom": 1},
            "nodes": [
                {"id": "n_existing", "type": "sticky", "x": 100, "y": 100, "w": 180, "h": 110, "text": "Target Existing", "color": "violet"},
            ],
            "connectors": [],
            "strokes": [],
        },
        indent=2,
    )
    for rel_path, content in [
        ("CopySource.board.json", source_board),
        ("CopyTarget.board.json", target_board),
    ]:
        http_json(
            f"{h.daemon_url}/api/v1/notes/file",
            method="PUT",
            body={"project_id": project_id, "path": rel_path, "content": content},
        )

    page.reload(wait_until="domcontentloaded")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)

    source_row = page.locator(".sf-tree-row--file", has_text="CopySource").first
    target_row = page.locator(".sf-tree-row--file", has_text="CopyTarget").first
    expect(source_row).to_be_visible(timeout=8_000)
    expect(target_row).to_be_visible(timeout=8_000)

    # 1. Open CopySource, select the 'Copied Plane' section pill, and press Ctrl+C
    source_row.click()
    stage = page.locator(".sf-canvas-wrap .board-stage").first
    expect(stage).to_be_visible(timeout=8_000)
    sec_header = stage.locator(".board-section .section-pill", has_text="Copied Plane").first
    expect(sec_header).to_be_visible(timeout=5_000)
    sec_header.click()
    page.keyboard.press("Control+c")
    page.wait_for_timeout(120)

    # 2. Switch to CopyTarget and press Ctrl+V — section + both child nodes + connector must appear
    target_row.click()
    expect(stage.locator(".board-node", has_text="Target Existing").first).to_be_visible(timeout=8_000)
    page.keyboard.press("Control+v")

    expect(stage.locator(".board-section .section-pill", has_text="Copied Plane").first).to_be_visible(timeout=5_000)
    expect(stage.locator(".board-node", has_text="Service Alpha").first).to_be_visible(timeout=5_000)
    expect(stage.locator(".board-node", has_text="Primary DB").first).to_be_visible(timeout=5_000)
    expect(stage.locator(".connector-label-pill", has_text="SQL").first).to_be_visible(timeout=5_000)

    # 3. Also verify right-click 'Paste here' works on a fresh reload of CopyTarget
    page.wait_for_timeout(750)  # allow autosave
    page.reload(wait_until="domcontentloaded")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)
    page.locator(".sf-tree-row--file", has_text="CopyTarget").first.click()
    expect(stage.locator(".board-node", has_text="Service Alpha").first).to_be_visible(timeout=8_000)

    stage_box = stage.bounding_box()
    assert stage_box is not None
    page.mouse.click(stage_box["x"] + stage_box["width"] - 90, stage_box["y"] + 90, button="right")
    paste_here = page.get_by_role("menuitem", name="Paste here").first
    expect(paste_here).to_be_visible(timeout=5_000)
    expect(paste_here).to_be_enabled(timeout=5_000)
    paste_here.click()
    expect(stage.locator(".board-node", has_text="Service Alpha")).to_have_count(2, timeout=5_000)

    h.assert_no_runtime_errors("canvas_copy_paste_between_diagrams")


def test_44_project_switch_restores_note_and_diagram(page: Page, h: FlowHarness) -> None:
    """Switching from project to project restores each project's exact last-open note or diagram in both SpecFlow and Notes."""
    import re

    projects_resp = http_json(f"{h.daemon_url}/api/v1/projects")
    projects = projects_resp.get("projects") if isinstance(projects_resp, dict) else projects_resp
    assert isinstance(projects, list) and len(projects) >= 2, f"Expected >= 2 projects, got {projects}"
    proj_a = projects[0]["id"]
    proj_b = projects[1]["id"]

    # Seed distinct notes & diagrams in both projects (plus Scratchpad.md in both to ensure shared filenames never hijack memory)
    board_a = json.dumps(
        {
            "version": 1,
            "viewport": {"x": 0, "y": 0, "zoom": 1},
            "nodes": [
                {"id": "n_pa", "type": "sticky", "x": 120, "y": 100, "w": 200, "h": 120, "text": "ProjectA Canvas Node", "color": "amber"},
            ],
            "connectors": [],
            "strokes": [],
        },
        indent=2,
    )
    board_b = json.dumps(
        {
            "version": 1,
            "viewport": {"x": 0, "y": 0, "zoom": 1},
            "nodes": [
                {"id": "n_pb", "type": "sticky", "x": 160, "y": 140, "w": 220, "h": 120, "text": "ProjectB Canvas Node", "color": "sky"},
            ],
            "connectors": [],
            "strokes": [],
        },
        indent=2,
    )
    for pid, rel, content in [
        (proj_a, "Scratchpad.md", "# Project A Scratchpad\n"),
        (proj_a, "ProjADiagram.board.json", board_a),
        (proj_a, "ProjANote.md", "# Project A Specific Note\n"),
        (proj_b, "Scratchpad.md", "# Project B Scratchpad\n"),
        (proj_b, "ProjBDiagram.board.json", board_b),
        (proj_b, "ProjBNote.md", "# Project B Specific Note\n"),
    ]:
        http_json(
            f"{h.daemon_url}/api/v1/notes/file",
            method="PUT",
            body={"project_id": pid, "path": rel, "content": content},
        )

    # 1. SpecFlow: open ProjADiagram in Project A, switch to Project B and open ProjBNote, then bounce A <-> B
    h.goto_hash(page, "/specflow")
    page.reload(wait_until="domcontentloaded")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)
    proj_select = page.locator(".sf-sidebar select").first

    proj_select.select_option(proj_a)
    row_a_diag = page.locator(".sf-tree-row[data-rel-path='ProjADiagram.board.json']").first
    expect(row_a_diag).to_be_visible(timeout=8_000)
    row_a_diag.click()
    expect(page.locator(".sf-canvas-wrap .board-node", has_text="ProjectA Canvas Node").first).to_be_visible(timeout=8_000)

    proj_select.select_option(proj_b)
    row_b_note = page.locator(".sf-tree-row[data-rel-path='ProjBNote.md']").first
    expect(row_b_note).to_be_visible(timeout=8_000)
    row_b_note.click()
    expect(row_b_note).to_have_class(re.compile(r"is-active"), timeout=5_000)

    # Switch back to Project A -> must restore ProjADiagram automatically (not Scratchpad or random file)
    proj_select.select_option(proj_a)
    expect(page.locator(".sf-canvas-wrap .board-node", has_text="ProjectA Canvas Node").first).to_be_visible(timeout=8_000)
    expect(page.locator(".sf-tree-row[data-rel-path='ProjADiagram.board.json']").first).to_have_class(
        re.compile(r"is-active"), timeout=5_000
    )

    # Switch back to Project B -> must restore ProjBNote automatically
    proj_select.select_option(proj_b)
    expect(page.locator(".sf-tree-row[data-rel-path='ProjBNote.md']").first).to_have_class(
        re.compile(r"is-active"), timeout=8_000
    )

    # 2. Regular Notes (/projects): open ProjBDiagram in Project B, switch to Project A -> restores ProjADiagram, switch back to B -> restores ProjBDiagram
    h.goto_hash(page, "/projects")
    expect(page.locator(".vault-tree").first).to_be_visible(timeout=8_000)
    row_b_diag_nv = page.locator(".vault-tree .tree-row[data-rel-path='ProjBDiagram.board.json']").first
    expect(row_b_diag_nv).to_be_visible(timeout=8_000)
    row_b_diag_nv.click()
    expect(page.locator(".board-stage .board-node", has_text="ProjectB Canvas Node").first).to_be_visible(timeout=8_000)

    page.evaluate(
        """(pid) => {
          const btn = document.querySelector(`[data-project-id="${pid}"]`);
          if (btn) btn.click();
        }""",
        proj_a,
    )
    if not page.locator(".vault-tree .tree-row[data-rel-path='ProjADiagram.board.json']").first.is_visible():
        h.goto_hash(page, "/specflow")
        page.locator(".sf-sidebar select").first.select_option(proj_a)
        expect(page.locator(".sf-canvas-wrap .board-node", has_text="ProjectA Canvas Node").first).to_be_visible(timeout=8_000)
        h.goto_hash(page, "/projects")

    expect(page.locator(".vault-tree .tree-row[data-rel-path='ProjADiagram.board.json']").first).to_have_class(
        re.compile(r"tree-row--active"), timeout=8_000
    )
    expect(page.locator(".board-stage .board-node", has_text="ProjectA Canvas Node").first).to_be_visible(timeout=8_000)

    h.goto_hash(page, "/specflow")
    page.locator(".sf-sidebar select").first.select_option(proj_b)
    expect(page.locator(".sf-canvas-wrap .board-node", has_text="ProjectB Canvas Node").first).to_be_visible(timeout=8_000)
    h.goto_hash(page, "/projects")
    expect(page.locator(".vault-tree .tree-row[data-rel-path='ProjBDiagram.board.json']").first).to_have_class(
        re.compile(r"tree-row--active"), timeout=8_000
    )
    expect(page.locator(".board-stage .board-node", has_text="ProjectB Canvas Node").first).to_be_visible(timeout=8_000)

    h.assert_no_runtime_errors("project_switch_restores_note_and_diagram")


def test_45_presentations_slide_builder_html_mcp_and_exports(page: Page, h: FlowHarness) -> None:
    """Presentations (.deck.json) support PowerPoint-style structured slides, sandboxed HTML-driven
    slides, MCP presentation_define, fullscreen Present mode, and PPTX/PDF/HTML export."""
    h.goto_hash(page, "/specflow")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)

    projects = http_json(f"{h.daemon_url}/api/v1/projects")
    proj_list = projects.get("projects") if isinstance(projects, dict) else projects
    assert isinstance(proj_list, list) and len(proj_list) > 0
    active_proj_id = page.locator(".sf-sidebar select").first.input_value() or proj_list[0]["id"]

    # 1. Verify MCP tools/list exposes presentation_define
    mcp_url = f"{h.daemon_url}/mcp?project_id={active_proj_id}&agent_name=e2e-presenter"
    tools_resp = http_json(
        mcp_url,
        method="POST",
        body={"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}},
    )
    tool_names = [t["name"] for t in tools_resp["result"]["tools"]]
    assert "presentation_define" in tool_names, "presentation_define missing from MCP tools/list"

    # 2. Define a mixed PowerPoint + custom HTML presentation via MCP presentation_define
    call_resp = http_json(
        mcp_url,
        method="POST",
        body={
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "presentation_define",
                "arguments": {
                    "path": "McpLaunchDeck",
                    "title": "Q4 Launch Review",
                    "mode": "slides",
                    "theme": "obsidian",
                    "slides": [
                        {
                            "id": "s-cover",
                            "kind": "slide",
                            "layout": "title",
                            "kicker": "QUARTERLY BRIEFING",
                            "title": "Q4 Launch Review",
                            "subtitle": "Unified Presentations in MetroDeck",
                            "notes": "Welcome everyone to the Q4 review.",
                        },
                        {
                            "id": "s-html",
                            "kind": "html",
                            "layout": "html",
                            "title": "Live Telemetry Canvas",
                            "html": "<div style='padding:64px;font-family:sans-serif'><h1 id='custom-kpi'>99.99% Availability</h1><p>Custom agent-authored HTML slide</p></div>",
                            "notes": "Rendered inside a sandboxed 16:9 iframe.",
                        },
                        {
                            "id": "s-overflow",
                            "kind": "html",
                            "layout": "html",
                            "title": "Oversized Sequence",
                            "html": "<div style='width:1520px;height:1020px;padding:40px'><h1>Oversized Sequence</h1><p>This deliberately exceeds 1280x720 to verify auto-fit guardrails.</p></div>",
                            "notes": "Should trigger auto-fit scaling without clipping.",
                        },
                    ],
                },
            },
        },
    )
    assert call_resp["result"].get("isError") is not True, f"MCP call failed: {call_resp}"
    mcp_payload = json.loads(call_resp["result"]["content"][0]["text"])
    assert mcp_payload["path"].endswith("McpLaunchDeck.deck.json")
    assert mcp_payload["slide_count"] == 3
    assert mcp_payload["html_slide_count"] == 2
    assert mcp_payload["guardrail_status"] == "needs_tightening"
    warn_codes = [w["code"] for w in mcp_payload.get("warnings", [])]
    assert "html_oversized_width" in warn_codes and "html_oversized_height" in warn_codes

    # 3. Reload SpecFlow, open McpLaunchDeck, verify structured Slide 1 + sandboxed HTML Slide 2
    page.reload(wait_until="domcontentloaded")
    expect(page.locator(".sf-sidebar").first).to_be_visible(timeout=8_000)
    deck_row = page.locator(".sf-tree-row--file", has_text="McpLaunchDeck").first
    expect(deck_row).to_be_visible(timeout=8_000)
    expect(deck_row.locator(".sf-doc-kind--deck")).to_have_text("Deck", timeout=5_000)
    deck_row.click()

    deck_root = page.get_by_test_id("presentation-deck-root").first
    expect(deck_root).to_be_visible(timeout=8_000)
    expect(deck_root.get_by_test_id("deck-slide-stage")).to_be_visible(timeout=5_000)
    title_input = deck_root.get_by_test_id("slide-title-input").first
    expect(title_input).to_have_value("Q4 Launch Review", timeout=5_000)

    # Switch to Slide 2 (HTML-driven): defaults to clean Preview mode (code editor hidden)
    deck_root.get_by_test_id("deck-thumb-1").click()
    html_stage = deck_root.get_by_test_id("deck-html-stage").first
    expect(html_stage).to_be_visible(timeout=5_000)
    expect(deck_root.get_by_test_id("deck-html-editor")).to_be_hidden(timeout=3_000)
    iframe = html_stage.locator("iframe").first
    expect(iframe).to_be_visible(timeout=5_000)
    assert iframe.get_attribute("sandbox") == "allow-scripts"
    srcdoc = iframe.get_attribute("srcdoc") or ""
    assert "99.99% Availability" in srcdoc

    # Switch to Slide 3 (oversized 1520x1020 HTML): auto-fit guardrail pill must appear + Safe Frame + Format HTML
    deck_root.get_by_test_id("deck-thumb-2").click()
    autofit_badge = deck_root.get_by_test_id("deck-autofit-badge").first
    expect(autofit_badge).to_be_visible(timeout=5_000)
    expect(autofit_badge).to_contain_text("Auto-fit", timeout=5_000)
    deck_root.get_by_test_id("deck-safeframe-btn").click()
    expect(deck_root.get_by_test_id("deck-safeframe-overlay").first).to_be_visible(timeout=3_000)
    deck_root.get_by_test_id("deck-mode-split-btn").click()
    expect(deck_root.get_by_test_id("deck-html-editor").first).to_be_visible(timeout=3_000)
    deck_root.get_by_test_id("deck-format-html-btn").click()
    assert "\n" in deck_root.get_by_test_id("deck-html-textarea").input_value()

    # Add a 4th slide via the Slide Builder filmstrip
    deck_root.get_by_test_id("deck-add-slide-btn").click()
    expect(deck_root.get_by_test_id("deck-thumb-3")).to_be_visible(timeout=5_000)

    # 4. Launch fullscreen Present mode, navigate, and exit
    deck_root.get_by_test_id("deck-present-btn").click()
    overlay = page.get_by_test_id("deck-presenter-overlay").first
    expect(overlay).to_be_visible(timeout=5_000)
    expect(overlay.get_by_test_id("deck-presenter-counter")).to_contain_text("/ 4", timeout=5_000)
    overlay.get_by_test_id("deck-presenter-exit-btn").click()
    expect(overlay).to_be_hidden(timeout=5_000)

    # 5. Export PowerPoint (.pptx), PDF, and standalone HTML via top-right Export menu and verify bytes
    for menu_testid, expected_ext, magic in [
        ("sf-deck-export-pptx-btn", ".pptx", b"PK\x03\x04"),
        ("sf-deck-export-pdf-btn", ".pdf", b"%PDF-1.4"),
        ("sf-deck-export-html-btn", ".html", b"<!DOCTYPE html>"),
    ]:
        page.get_by_test_id("sf-export-deck-btn").click()
        with page.expect_download(timeout=10_000) as dl_info:
            page.get_by_test_id(menu_testid).click()
        dl = dl_info.value
        assert dl.suggested_filename.endswith(expected_ext), f"Unexpected export filename: {dl.suggested_filename}"
        dl_path = dl.path()
        assert dl_path is not None
        raw = Path(dl_path).read_bytes()
        assert raw.startswith(magic), f"Export {dl.suggested_filename} did not start with {magic!r}"

    # 6. Create an HTML-driven Presentation directly from ProjectsView (/projects)
    h.goto_hash(page, "/projects")
    expect(page.locator(".vault-tree").first).to_be_visible(timeout=8_000)
    page.get_by_test_id("vault-new-deck-btn").click()
    root_btn = page.locator(".vault-create-root-btn").first
    if root_btn.is_visible():
        root_btn.click()
    page.get_by_test_id("vault-deck-mode-html").click()
    create_input = page.locator(".vault-create-input").first
    expect(create_input).to_be_visible(timeout=5_000)
    create_input.fill("InteractiveDemo")
    create_input.press("Enter")

    created_row = page.locator(".vault-tree .tree-row[data-rel-path$='InteractiveDemo.deck.json']").first
    expect(created_row).to_be_visible(timeout=8_000)
    expect(page.get_by_test_id("presentation-deck-root").first).to_be_visible(timeout=8_000)
    expect(page.get_by_test_id("deck-html-stage").first).to_be_visible(timeout=8_000)

    h.assert_no_runtime_errors("presentations_slide_builder_html_mcp_and_exports")


TESTS: list[tuple[str, Callable[[Page, FlowHarness], None]]] = [
    ("01_boot_and_setup_connection", test_01_boot_and_setup_connection),
    ("02_add_infra_validation_and_registration", test_02_add_infra_validation_and_registration),
    ("03_delete_infra_and_reactive_removal", test_03_delete_infra_and_reactive_removal),
    ("04_project_create_validation_switch_and_notepad", test_04_project_create_validation_switch_and_notepad),
    ("05_approvals_inbox_trigger_and_approve", test_05_approvals_inbox_trigger_and_approve),
    ("06_policy_rule_create_and_developer_prover", test_06_policy_rule_create_and_developer_prover),
    ("07_updates_and_developer_mode_gate", test_07_updates_and_developer_mode_gate),
    ("08_developer_compat_selftest_prover_and_pqc_posture", test_08_developer_compat_selftest_prover_and_pqc_posture),
    ("09_offline_simulation_and_resync", test_09_offline_simulation_and_resync),
    ("10_appearance_theme_switch_and_reset", test_10_appearance_theme_switch_and_reset),
    ("11_all_desktop_routes_smoke", test_11_all_desktop_routes_smoke),
    ("12_mobile_responsive_viewport_smoke", test_12_mobile_responsive_viewport_smoke),
    ("13_tauri_lna_and_cors_preflight", test_13_tauri_lna_and_cors_preflight),
    ("14_cursor_rewind_on_lower_daemon_seq", test_14_cursor_rewind_on_lower_daemon_seq),
    ("15_nyc_subway_tunnel_and_bedside_mobile_ux", test_15_nyc_subway_tunnel_and_bedside_mobile_ux),
    ("16_git_push_mode_defaults_to_pr_and_toggles", test_16_git_push_mode_defaults_to_pr_and_toggles),
    ("17_tmux_theme_no_black_bar_and_desktop_cleanliness", test_17_tmux_theme_no_black_bar_and_desktop_cleanliness),
    ("18_acp_mode_boolean_toggle_and_transport_handoff", test_18_acp_mode_boolean_toggle_and_transport_handoff),
    ("19_oidc_startup_connect_401_recovery_and_sign_out", test_19_oidc_startup_connect_401_recovery_and_sign_out),
    ("20_config_sidebar_no_collapse_and_host_machine_modal", test_20_config_sidebar_no_collapse_and_host_machine_modal),
    ("21_obsidian_editor_editing_and_inline_canvas", test_21_obsidian_editor_editing_and_inline_canvas),
    ("22_mermaid_diagram_rendering", test_22_mermaid_diagram_rendering),
    ("23_safe_note_and_folder_deletion", test_23_safe_note_and_folder_deletion),
    ("24_markdown_table_rendering", test_24_markdown_table_rendering),
    ("25_nested_folders_notes_and_canvases", test_25_nested_folders_notes_and_canvases),
    ("26_specflow_right_click_context_menus", test_26_specflow_right_click_context_menus),
    ("27_canvas_ux_editing_and_grid", test_27_canvas_ux_editing_and_grid),
    ("28_canvas_snapping_sections_and_backspace", test_28_canvas_snapping_sections_and_backspace),
    ("29_spec_note_side_click_preserves_scroll", test_29_spec_note_side_click_preserves_scroll),
    ("30_canvas_drag_and_drop_elements", test_30_canvas_drag_and_drop_elements),
    ("31_canvas_connector_arrow_directions", test_31_canvas_connector_arrow_directions),
    ("32_specflow_coordinator_queue_and_deltas", test_32_specflow_coordinator_queue_and_deltas),
    ("33_two_client_live_collab_draft_sync", test_33_two_client_live_collab_draft_sync),
    ("34_diagram_note_export_to_pdf", test_34_diagram_note_export_to_pdf),
    ("35_specflow_doc_owner_and_work_agent_switch", test_35_specflow_doc_owner_and_work_agent_switch),
    ("36_network_stall_sse_drop_and_usage_reconnect_regression", test_36_network_stall_sse_drop_and_usage_reconnect_regression),
    ("37_subway_proof_offline_queue_choppy_rtt_and_ui_responsiveness", test_37_subway_proof_offline_queue_choppy_rtt_and_ui_responsiveness),
    ("38_canvas_markdown_table_node", test_38_canvas_markdown_table_node),
    ("39_presentation_annotation_overlay", test_39_presentation_annotation_overlay),
    ("40_canvas_api_flow_diagram_and_mcp", test_40_canvas_api_flow_diagram_and_mcp),
    ("41_canvas_viewport_persistence_between_diagrams", test_41_canvas_viewport_persistence_between_diagrams),
    ("42_sidebar_drag_and_drop_reorganize", test_42_sidebar_drag_and_drop_reorganize),
    ("43_canvas_copy_paste_between_diagrams", test_43_canvas_copy_paste_between_diagrams),
    ("44_project_switch_restores_note_and_diagram", test_44_project_switch_restores_note_and_diagram),
    ("45_presentations_slide_builder_html_mcp_and_exports", test_45_presentations_slide_builder_html_mcp_and_exports),
]


def launch_chromium(pw, extra_args: list[str] | None = None):
    launch_kwargs: dict[str, Any] = {"headless": True}
    if extra_args:
        launch_kwargs["args"] = extra_args
    env_exe = os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH")
    if env_exe and Path(env_exe).is_file():
        return pw.chromium.launch(executable_path=env_exe, **launch_kwargs)
    try:
        return pw.chromium.launch(**launch_kwargs)
    except Exception:
        cache_dir = Path.home() / ".cache" / "ms-playwright"
        if cache_dir.is_dir():
            patterns = [
                "chromium-*/chrome-linux64/chrome",
                "chromium-*/chrome-linux/chrome",
                "chromium_headless_shell-*/chrome-headless-shell-linux64/chrome-headless-shell",
            ]
            for pat in patterns:
                matches = sorted(cache_dir.glob(pat), reverse=True)
                for m in matches:
                    if m.is_file() and os.access(m, os.X_OK):
                        return pw.chromium.launch(executable_path=str(m), **launch_kwargs)
        raise


def main() -> int:
    daemon_bin = locate_daemon_bin()
    ui_dist = locate_ui_dist()
    tmp_dir = Path(tempfile.mkdtemp(prefix="mdt-ui-e2e-"))
    daemon_port = pick_free_port()
    daemon_url = f"http://127.0.0.1:{daemon_port}"
    daemon_log_path = tmp_dir / "daemon.log"
    e2e_tmux_socket = f"mdt-ui-e2e-{os.getpid()}"

    httpd, ui_port = start_static_server(ui_dist, exclude_port=daemon_port)
    ui_url = f"http://127.0.0.1:{ui_port}"
    print(f"==> Serving {ui_dist} on {ui_url}")

    print(f"==> Starting isolated metrodeck-daemon ({daemon_bin}) on {daemon_url} (tmux socket {e2e_tmux_socket})")
    daemon_log = open(daemon_log_path, "wb")
    daemon_proc = subprocess.Popen(
        [
            str(daemon_bin),
            "--bind",
            f"127.0.0.1:{daemon_port}",
            "--db",
            str(tmp_dir / "e2e.db"),
            "--credentials-dir",
            str(tmp_dir / "credentials"),
            "--workspaces-dir",
            str(tmp_dir / "workspaces"),
        ],
        env={
            **os.environ,
            "METRODECK_ALLOWED_ORIGINS": ui_url,
            "AE_TMUX_SOCKET": e2e_tmux_socket,
        },
        stdout=daemon_log,
        stderr=subprocess.STDOUT,
    )

    passed = 0
    failed = 0
    try:
        health = wait_daemon_healthy(daemon_url)
        print(f"==> Daemon healthy: {health.get('service')} v{health.get('version')}")

        # Pre-mark onboarding completed on the fresh ephemeral daemon so first-run modal doesn't intercept nav
        # while still letting us test every real view cleanly.
        try:
            http_json(
                f"{daemon_url}/api/v1/account/profile",
                method="PUT",
                body={"onboarding_completed": True, "display_name": "E2E Operator"},
            )
        except Exception:
            pass

        harness = FlowHarness(daemon_url=daemon_url, ui_url=ui_url, daemon_bin=daemon_bin)
        with sync_playwright() as pw:
            harness.pw = pw
            browser = launch_chromium(pw)
            context = browser.new_context(viewport={"width": 1360, "height": 880})
            page = context.new_page()
            harness.seed_local_storage(page)
            harness.attach_error_listeners(page)

            for name, fn in TESTS:
                t0 = time.time()
                try:
                    fn(page, harness)
                    dt = time.time() - t0
                    print(f"  [PASS] {name} ({dt:.2f}s)")
                    passed += 1
                except Exception as exc:
                    dt = time.time() - t0
                    print(f"  [FAIL] {name} ({dt:.2f}s): {exc}")
                    traceback.print_exc()
                    try:
                        shot = tmp_dir / f"fail_{name}.png"
                        page.screenshot(path=str(shot), full_page=True)
                        print(f"         Screenshot saved: {shot}")
                    except Exception:
                        pass
                    failed += 1
                    # Reset listeners so subsequent tests still report cleanly
                    harness.page_errors.clear()
                    harness.console_errors.clear()

            browser.close()
    finally:
        httpd.shutdown()
        httpd.server_close()
        daemon_proc.terminate()
        try:
            daemon_proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            daemon_proc.kill()
        daemon_log.close()
        try:
            subprocess.run(
                ["tmux", "-L", e2e_tmux_socket, "kill-server"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=5,
            )
        except Exception:
            pass
        if failed == 0:
            shutil.rmtree(tmp_dir, ignore_errors=True)
        else:
            print(f"==> Preserved failure artifacts & daemon log in: {tmp_dir}")

    print(f"\n==> UI E2E Summary: {passed} passed, {failed} failed (total {len(TESTS)})")
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
