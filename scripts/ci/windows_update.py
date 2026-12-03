"""Exercise the installed Windows updater on a disposable GitHub-hosted runner."""
import datetime
import functools
import hashlib
import http.server
import json
import os
from pathlib import Path
import re
import shutil
import socket
import sqlite3
import ssl
import subprocess
import tempfile
import threading
import time
from contextlib import closing
from urllib.request import urlopen

import psutil
from playwright.sync_api import Error, expect, sync_playwright


ROOT = Path(__file__).resolve().parents[2]
EXE = "harness-scope-desktop.exe"
SETTINGS = re.compile(r"^(设置|Settings)$")
ABOUT = re.compile(r"^(关于|About)$")
CHECK = re.compile(r"^(检查更新|Check for updates)$")
MARKER = "CI installed update"
SCOPE_DB = Path(os.environ["APPDATA"]) / "dev.inariaimu.harness-scope/harness-scope.db"


def run(*args, **kwargs):
    return subprocess.run(args, check=True, cwd=ROOT, **kwargs)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def build_pair(work, feed_url, debug_port):
    # Keep the downloadable CI artifact on its original release configuration.
    # Only these disposable installers use a loopback feed and WebView2 test port.
    config = json.loads((ROOT / "output/ci-tauri-release.json").read_text())
    config["plugins"]["updater"]["endpoints"] = [feed_url]
    windows = json.loads((ROOT / "src-tauri/tauri.conf.json").read_text())["app"]["windows"]
    windows[0]["additionalBrowserArgs"] = f"--remote-debugging-port={debug_port}"
    config["app"] = {"windows": windows}
    override = work / "tauri-test.json"
    override.write_text(json.dumps(config))
    env = dict(os.environ, TAURI_SIGNING_PRIVATE_KEY=str(Path(os.environ["RUNNER_TEMP"]) / "ci-updater.key"),
               TAURI_SIGNING_PRIVATE_KEY_PASSWORD="")
    old = json.loads((ROOT / "package.json").read_text())["version"]
    major, minor, patch = map(int, old.split("."))
    new = f"{major}.{minor}.{patch + 1}"
    manifests = ["Cargo.toml", "Cargo.lock", "package.json", "package-lock.json", "src-tauri/tauri.conf.json"]
    originals = {ROOT / name: (ROOT / name).read_bytes() for name in manifests}
    try:
        for version in (old, new):
            if version == new:
                cargo = ROOT / "Cargo.toml"
                text, count = re.subn(rf'(?m)^version = "{re.escape(old)}"$', f'version = "{new}"', cargo.read_text())
                assert count == 1, "Expected one workspace version"
                cargo.write_text(text)
                run("node", "scripts/version.mjs", "--sync")
            run("node", "node_modules/@tauri-apps/cli/tauri.js", "build", "--debug", "--ci",
                "--config", "src-tauri/tauri.release.conf.json", "--config", override,
                "--bundles", "nsis", "--", "--locked", env=env)
            [setup] = (ROOT / "target/debug/bundle/nsis").glob(f"*_{version}_x64-setup.exe")
            shutil.copyfile(setup, work / f"{version}.exe")
            shutil.copyfile(str(setup) + ".sig", work / f"{version}.sig")
    finally:
        for path, original in originals.items():
            path.write_bytes(original)
    return old, new


def start_feed(work):
    # Certificate and signing keys stay outside the directory served over TLS.
    public = work / "public"
    public.mkdir()
    cert = work / "localhost.crt"
    key = work / "localhost.key"
    run("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
        "-subj", "/CN=Harness Scope CI loopback", "-addext", "subjectAltName=IP:127.0.0.1",
        "-addext", "extendedKeyUsage=serverAuth", "-keyout", key, "-out", cert,
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    # The CurrentUser Root store prompts on an interactive desktop. The hosted
    # runner can provision its disposable machine store without that dialog.
    run("certutil", "-f", "-addstore", "Root", cert, timeout=30)
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0),
        functools.partial(http.server.SimpleHTTPRequestHandler, directory=public))
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(cert, key)
    server.socket = tls.wrap_socket(server.socket, server_side=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def publish(work, version, origin):
    # Generate both platform entries and their signatures using the release code.
    source = """
        import { readFileSync } from 'node:fs';
        import { windowsUpdateManifest } from './scripts/release.mjs';
        const [version, sig] = process.argv.slice(1);
        console.log(JSON.stringify(windowsUpdateManifest('v' + version, process.env.GITHUB_REPOSITORY, readFileSync(sig, 'utf8'))));
    """
    manifest = json.loads(run("node", "--input-type=module", "-e", source, version,
                              work / f"{version}.sig", capture_output=True).stdout)
    public = work / "public"
    for target in manifest["platforms"].values():
        name = target["url"].rsplit("/", 1)[1]
        target["url"] = f"{origin}/{name}"
    (public / "latest.json").write_text(json.dumps(manifest))
    return public / name


def wait_for(description, check, timeout=60):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(0.3)
    raise TimeoutError(description)


def attach(pw, port):
    def endpoint():
        try:
            with urlopen(f"http://127.0.0.1:{port}/json/version", timeout=2) as response:
                return json.load(response)["webSocketDebuggerUrl"]
        except OSError:
            return None

    browser = pw.chromium.connect_over_cdp(wait_for("WebView2 debugging endpoint", endpoint))
    context = browser.contexts[0]
    # A new WebView may still be at about:blank when CDP attaches. Let
    # Playwright dispatch the page and navigation events while we wait.
    with urlopen(f"http://127.0.0.1:{port}/json/list", timeout=3) as response:
        print("WebView2 targets:", [(t["type"], t["url"]) for t in json.load(response)])
    page = context.pages[0] if context.pages else context.wait_for_event("page", timeout=30000)
    try:
        page.get_by_title(SETTINGS).click(timeout=45000)
    except Error:
        print("WebView2 page:", page.url, page.locator("body").inner_text(timeout=3000)[:800])
        raise
    return page


def command(page, name, args=None):
    return page.evaluate("([name,args]) => window.__TAURI_INTERNALS__.invoke('command', {name,args})",
                         [name, args or {}])


def facts():
    with closing(sqlite3.connect(SCOPE_DB.as_uri() + "?mode=ro", uri=True)) as db:
        assert db.execute("PRAGMA quick_check").fetchone() == ("ok",)
        return db.execute("""
            SELECT device_id, id, session_id, input_tokens, output_tokens, cache_read, cache_write
            FROM usage_index WHERE harness='codex' AND deleted=0 ORDER BY id
        """).fetchall()


def seed(page, work):
    fixture = work / "source"
    fixture.mkdir()
    log = fixture / "fixture.jsonl"
    today = datetime.datetime.now(datetime.timezone.utc).date().isoformat()
    log.write_text((ROOT / "tests/fixtures/codex/session.jsonl").read_text().replace("2026-10-16", today))
    config = command(page, "snapshot")["config"]
    config["sources"] = [dict(id="update-fixture", harness="codex", root=str(fixture), enabled=True)]
    command(page, "save_config", {"config": config})
    command(page, "scan")
    rows = facts()
    assert len(rows) == 2 and sum(sum(r[3:]) for r in rows) == 190, rows
    # A fresh DB cannot reconstruct these records on restart.
    config["sources"][0]["enabled"] = False
    command(page, "save_config", {"config": config})
    log.rename(work / "consumed-fixture.jsonl")
    field = page.get_by_label(re.compile(r"^(设备名称|Device name)$"))
    field.fill(MARKER)
    field.press("Enter")
    wait_for("persisted device name", lambda: command(page, "snapshot")["config"]["deviceName"] == MARKER)
    return rows


def installed_process(path, previous):
    for proc in psutil.process_iter(["pid", "name", "exe"], ad_value=None):
        if (proc.pid != previous and proc.info["name"] == EXE and proc.info["exe"]
                and Path(proc.info["exe"]) == path):
            return proc
    return None


def exercise(work, old, new, origin, port):
    installed = Path(os.environ["LOCALAPPDATA"]) / "Harness Scope" / EXE
    assert not installed.exists() and not SCOPE_DB.exists(), "Expected a fresh Windows user profile"
    download = publish(work, new, origin)
    with sync_playwright() as pw:
        portable = subprocess.Popen([ROOT / "target/debug" / EXE])
        try:
            page = attach(pw, port)
            page.get_by_role("button", name=ABOUT).click()
            expect(page.get_by_text("*-setup.exe", exact=False)).to_be_visible()
            expect(page.get_by_role("button", name=CHECK)).to_have_count(0)
        finally:
            portable.terminate()
            portable.wait(timeout=30)
        print("Portable EXE shows installation guidance only.")

        run(work / f"{old}.exe", "/S", timeout=120)
        first = subprocess.Popen([installed])
        page = attach(pw, port)
        initial = command(page, "snapshot")
        assert initial["appBuild"]["version"] == old
        rows = seed(page, work)
        page.get_by_role("button", name=ABOUT).click()
        # The first request receives a valid manifest and an invalid package.
        download.write_bytes(b"invalid update fixture")
        page.get_by_role("button", name=CHECK).click()
        install = page.get_by_role("button", name=re.compile(re.escape("v" + new) + "$"))
        install.click()
        expect(page.get_by_role("alert").filter(has_text=re.compile("signature", re.I))).to_be_visible(timeout=30000)
        assert first.poll() is None and facts() == rows
        print(f"Installed {old}, PID {first.pid}; invalid package rejected, {len(rows)} records / 190 tokens intact.")

        shutil.copyfile(work / f"{new}.exe", download)
        try:
            install.click()
        except Error:
            if not page.is_closed():
                raise
        assert first.wait(timeout=90) == 0
        # Only the NSIS updater starts the second process.
        second = wait_for("automatic restart at the installed path", lambda: installed_process(installed, first.pid), 120)
        page = attach(pw, port)
        final = command(page, "snapshot")
        assert final["appBuild"]["version"] == new and final["deviceId"] == initial["deviceId"]
        assert final["config"]["deviceName"] == MARKER and facts() == rows
        expect(page.get_by_label(re.compile(r"^(设备名称|Device name)$"))).to_have_value(MARKER)
        page.get_by_role("button", name=ABOUT).click()
        expect(page.get_by_text(re.compile(r"^v" + re.escape(new) + r".*MIT"))).to_be_visible()
        page.get_by_role("button", name=CHECK).click()
        expect(page.get_by_role("status").filter(has_text=re.compile("已是最新版本|latest version"))).to_be_visible()
        result = (f"Windows NSIS {old} (PID {first.pid}) → {new} (PID {second.pid}), automatically restarted "
                  f"at {installed}. Same device ID and setting, {len(rows)} identical usage records / 190 tokens, "
                  "SQLite quick_check ok. Portable guidance, signature rejection and already-current check passed.")
        print(result)
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
            print(result, file=summary)
        second.terminate()
        second.wait(timeout=30)


if __name__ == "__main__":
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted" or os.name != "nt":
        raise SystemExit("Run on a disposable GitHub-hosted Windows runner.")
    with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as directory:
        work = Path(directory)
        server = start_feed(work)
        try:
            origin = f"https://127.0.0.1:{server.server_port}"
            port = free_port()
            old, new = build_pair(work, origin + "/latest.json", port)
            exercise(work, old, new, origin, port)
        finally:
            server.shutdown()
            server.server_close()
            thumbprint = hashlib.sha1(ssl.PEM_cert_to_DER_cert((work / "localhost.crt").read_text())).hexdigest()
            run("certutil", "-delstore", "Root", thumbprint, timeout=30)
