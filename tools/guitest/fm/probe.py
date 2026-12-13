#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
"""probe.py <sync folder>: the socket API as the file manager extensions
speak it, and the provider as libcloudproviders (GNOME Files) sees it."""
import os
import socket
import sys
import time

folder = sys.argv[1].rstrip("/")
sock_path = os.path.join(os.environ["XDG_RUNTIME_DIR"], "nc-client", "socket")
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sock_path)
s.settimeout(5)
buf = b""


def send(line):
    s.sendall((line + "\n").encode())


def lines_until(pred, timeout=5):
    global buf
    end = time.time() + timeout
    got = []
    while time.time() < end:
        while b"\n" in buf:
            line, buf = buf.split(b"\n", 1)
            line = line.decode()
            got.append(line)
            if pred(line):
                return got
        try:
            data = s.recv(65536)
        except socket.timeout:
            break
        if not data:
            break
        buf += data
    raise SystemExit(f"timed out; got {got}")


send("VERSION:")
got = lines_until(lambda l: l.startswith("VERSION:"))
print("registered:", [l for l in got if l.startswith("REGISTER_PATH:")])
print([l for l in got if l.startswith("VERSION:")][0])
assert any(l == "REGISTER_PATH:" + folder for l in got), got

for rel in ("Readme.md", "Documents", "Nextcloud.png"):
    p = os.path.join(folder, rel)
    cmd = "RETRIEVE_FOLDER_STATUS" if os.path.isdir(p) else "RETRIEVE_FILE_STATUS"
    send(f"{cmd}:{p}")
    got = lines_until(lambda l: l.startswith("STATUS:") and l.endswith(p))
    print(got[-1])
    assert got[-1].startswith("STATUS:OK"), got[-1]

send("GET_STRINGS:")
got = lines_until(lambda l: l == "GET_STRINGS:END")
print("strings:", [l.split(":", 2)[1] for l in got if l.startswith("STRING:")])
send("GET_MENU_ITEMS:" + os.path.join(folder, "Readme.md"))
got = lines_until(lambda l: l == "GET_MENU_ITEMS:END")
items = [l for l in got if l.startswith("MENU_ITEM:")]
for i in items:
    print("  " + i)
assert any("OPEN_PRIVATE_LINK" in i for i in items), items
assert any("SHARE" in i for i in items), items

# libcloudproviders, as GNOME Files uses it
import gi
gi.require_version("CloudProviders", "0.3")
from gi.repository import CloudProviders, GLib

col = CloudProviders.Collector.dup_singleton()
loop = GLib.MainLoop()
GLib.timeout_add_seconds(3, loop.quit)
loop.run()
# a GDBusMenuModel (and each of its sections) fills itself once asked
def labels(model, out):
    for i in range(model.get_n_items()):
        v = model.get_item_attribute_value(i, "label", None)
        if v:
            out.append(v.get_string())
        for link in ("section", "submenu"):
            sub = model.get_item_link(i, link)
            if sub:
                labels(sub, out)
    return out


def settle(seconds):
    loop = GLib.MainLoop()
    GLib.timeout_add_seconds(seconds, loop.quit)
    loop.run()


found = []
menus = []
for prov in col.get_providers():
    for acc in prov.get_accounts():
        found.append((prov.get_name(), acc.get_name(), acc.get_path(), acc.get_status(),
                      acc.get_status_details()))
        model = acc.get_menu_model()
        if model:
            labels(model, [])
            settle(2)
            labels(model, [])
            settle(1)
            menus.append(labels(model, []))
            print("cloudproviders menu:", menus[-1])
print("cloudproviders:", found)
assert any(f[2].rstrip("/") == folder for f in found), found
assert any("Pause synchronization" in m for m in menus), menus
print("probe OK")
