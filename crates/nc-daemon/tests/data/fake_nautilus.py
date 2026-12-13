# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
"""Loads contrib/linux/file-manager/syncstate.py with a stand-in for
gi.repository (GObject's main loop and Nautilus' extension classes) and
drives it as Nautilus would: a file shown, a directory shown, the context
menu of a file and its "Share Options" entry. Prints what the extension
did as JSON.

    fake_nautilus.py <syncstate.py> <file> <directory>
"""
import importlib.util
import json
import select
import sys
import time
import types

watches = []


class _GObject:
    IO_IN = 1

    class GObject:
        def __init__(self):
            pass

    @staticmethod
    def io_add_watch(sock, condition, callback):
        watches.append((sock, callback))
        return len(watches)

    @staticmethod
    def timeout_add(ms, callback):
        return 0

    @staticmethod
    def source_remove(watch_id):
        pass


class _Nautilus:
    class MenuProvider:
        pass

    class InfoProvider:
        pass

    class Menu:
        def __init__(self):
            self.items = []

        def append_item(self, item):
            self.items.append(item)

    class MenuItem:
        def __init__(self, name, label, sensitive=True):
            self.name, self.label, self.sensitive = name, label, sensitive
            self.submenu = None
            self.handlers = []

        def set_submenu(self, menu):
            self.submenu = menu

        def connect(self, signal, callback, *args):
            self.handlers.append((callback, args))

        def activate(self):
            for callback, args in self.handlers:
                callback(None, *args)


repository = types.ModuleType("gi.repository")
repository.GObject = _GObject
repository.Nautilus = _Nautilus
gi = types.ModuleType("gi")
gi.repository = repository
sys.modules["gi"] = gi
sys.modules["gi.repository"] = repository


class FakeFile:
    def __init__(self, path, directory):
        self.path, self.directory = path, directory
        self.emblems = []

    def get_uri_scheme(self):
        return "file"

    def get_uri(self):
        return "file://" + self.path

    def is_directory(self):
        return self.directory

    def add_emblem(self, emblem):
        self.emblems.append(emblem)

    def invalidate_extension_info(self):
        pass


def pump(until, timeout=10.0):
    """The main loop: runs the socket's watch until `until()` holds."""
    end = time.time() + timeout
    while not until():
        if time.time() > end:
            raise SystemExit("timed out")
        for sock, callback in list(watches):
            ready, _, _ = select.select([sock], [], [], 0.05)
            if ready:
                callback(sock, _GObject.IO_IN)


spec = importlib.util.spec_from_file_location("syncstate", sys.argv[1])
syncstate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(syncstate)
# Nautilus makes its extensions right after loading the module
menu = syncstate.MenuExtension_NcClient()
info = syncstate.SyncStateExtension_NcClient()
connect = syncstate.socketConnect
pump(lambda: connect.registered_paths and connect.protocolVersion == "1.1"
     and "CONTEXT_MENU_TITLE" in menu.strings)

out = {"registered": sorted(connect.registered_paths), "version": connect.protocolVersion}
f = FakeFile(sys.argv[2], False)
d = FakeFile(sys.argv[3], True)
info.update_file_info(f)
info.update_file_info(d)
pump(lambda: f.emblems and d.emblems)
out["file_emblems"] = f.emblems
out["directory_emblems"] = d.emblems

items = menu.get_file_items(None, [FakeFile(sys.argv[2], False)])
top = items[0]
out["menu_title"] = top.label
out["menu"] = [[i.name, i.label, i.sensitive] for i in top.submenu.items]
for i in top.submenu.items:
    if i.name == "SHARE":
        i.activate()
print(json.dumps(out))
