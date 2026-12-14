#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
"""The end-to-end encryption walk-through of nc-client (docs/e2ee-plan.md
E6), driven with egui-mcp over the inspection port against the E2EE test
server (tools/guitest/e2ee.sh): walk_e2ee.py <work dir> <user> <password>.

Set end-to-end encryption up (new keys: the mnemonic is shown and must be
confirmed), display the mnemonic again, encrypt an empty folder and sync a
file into it (the server only sees mangled names), forget the setup (the
encrypted folder leaves this device), then set it up again with the
mnemonic (the folder and its file come back)."""
import os
import re
import subprocess
import sys
import time

from mcp import Mcp, until

work, user, password = sys.argv[1:4]
home = os.path.join(work, "home")
local = os.path.join(home, "Nextcloud")
server = os.environ.get("NCRS_URL", "http://127.0.0.1:18083")
host = server.split("://", 1)[1]
WORDS = re.compile(r"^([a-z]+ ){11}[a-z]+$")


def step(msg):
    print("  " + msg, flush=True)


def dav(path, depth="1", props="<d:allprop/>"):
    body = f'<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:nc="http://nextcloud.org/ns">{props}</d:propfind>'
    r = subprocess.run(
        ["curl", "-s", "-u", f"{user}:{password}", "-A", "Mozilla/5.0 (Linux) mirall/34.0.5",
         "-X", "PROPFIND", "-H", f"Depth: {depth}", "--data", body,
         f"{server}/remote.php/dav/files/{user}/{path}"],
        check=True, capture_output=True, text=True)
    return r.stdout


ui = Mcp(work)


def click_nth(label, role, n):
    hits = [w for w in ui.widgets(label_contains=label, role=role) if w.get("label") == label]
    ui.tool("ui_click", id=hits[n]["id"])


def mnemonic_shown():
    for w in ui.widgets(content_contains=" "):
        for k in ("label", "value"):
            v = (w.get(k) or "").strip()
            if WORDS.match(v):
                return v
    return None


def main():
    ui.attach()
    step("account page: end-to-end encryption needs to be set up")
    ui.click(f"{user}@{host}")
    ui.wait("End-to-end encryption", 20)
    ui.wait("needs to be set up first", 60)
    ui.shot("e2ee-1-needs-setup")

    step("set up: new keys, the mnemonic shown once")
    ui.click("Set up encryption", "Button")
    ui.wait("End-to-end encryption mnemonic", 60)
    words = mnemonic_shown()
    assert words, "no 12-word mnemonic in the dialog"
    ui.shot("e2ee-2-mnemonic-generated")
    ui.click("I wrote the 12 words down", "CheckBox")
    ui.click("Close", "Button")
    ui.wait("Encryption is set up", 30)
    ui.wait("Certificate fingerprint", 10)
    ui.shot("e2ee-3-set-up")

    step("display mnemonic")
    ui.click("Display mnemonic", "Button")
    ui.wait("End-to-end encryption mnemonic", 20)
    assert mnemonic_shown() == words, "another mnemonic displayed"
    ui.click("Close", "Button")

    step("encrypt an empty folder")
    os.makedirs(os.path.join(local, "Secret"))
    until(lambda: "/Secret/" in dav(""), "Secret/ uploaded", 120)
    ui.click("…", "Button")
    ui.click("Encrypt a folder…", "Button")
    ui.wait("Encrypt a folder", 10)
    names = sorted((n for n in os.listdir(local)
                    if os.path.isdir(os.path.join(local, n)) and not n.startswith(".")),
                   key=str.lower)
    click_nth("Encrypt", "Button", names.index("Secret"))
    ui.wait("is now end-to-end encrypted", 60)
    ui.shot("e2ee-4-encrypted")
    ui.click("Close", "Button")
    until(lambda: "<nc:is-encrypted>1</nc:is-encrypted>" in
          dav("Secret", "0", "<d:prop><nc:is-encrypted/></d:prop>"), "Secret/ encrypted on the server", 30)

    step("a file in the encrypted folder: only mangled names on the server")
    with open(os.path.join(local, "Secret", "plan.txt"), "w") as f:
        f.write("top secret\n")

    def uploaded():
        listing = dav("Secret")
        hrefs = re.findall(r"<d:href>[^<]*/Secret/([^<]+)</d:href>", listing)
        return hrefs and all(re.fullmatch(r"[0-9a-f]{32}", h) for h in hrefs)
    until(uploaded, "plan.txt uploaded under a mangled name", 120)
    assert "plan.txt" not in dav("Secret")

    step("forget the setup: the encrypted folder leaves this device")
    ui.click("Forget encryption setup…", "Button")
    ui.wait("Forget the end-to-end encryption on this device", 10)
    ui.shot("e2ee-5-forget")
    ui.click("Forget", "Button")
    ui.wait("on another device", 60)
    until(lambda: not os.path.exists(os.path.join(local, "Secret")), "Secret/ removed locally", 120)
    ui.shot("e2ee-6-forgotten")

    step("enter the mnemonic: the folder comes back")
    ui.click("Enter mnemonic…", "Button")
    ui.wait("Enter your mnemonic", 10)
    ui.tool("ui_type_text", role="MultilineTextInput", text=words.upper())
    ui.shot("e2ee-7-enter-mnemonic")
    ui.click("Set up", "Button")
    ui.wait("Encryption is set up", 60)
    target = os.path.join(local, "Secret", "plan.txt")
    until(lambda: os.path.exists(target) and open(target).read() == "top secret\n",
          "Secret/plan.txt decrypted again", 180)
    ui.shot("e2ee-8-restored")
    print("walk e2ee OK")


try:
    main()
except Exception:
    try:
        ui.shot("e2ee-failed")
    finally:
        raise
