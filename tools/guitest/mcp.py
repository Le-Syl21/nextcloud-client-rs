#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
"""A small egui-mcp client (`cargo install egui_mcp`) for the walk-throughs
of nc-client over its inspection port (walk.py, walk_more.py)."""
import base64
import json
import os
import subprocess
import time


class Mcp:
    def __init__(self, work):
        self.work = work
        self.p = subprocess.Popen(
            ["egui-mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
        )
        self.n = 0
        self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                "clientInfo": {"name": "walk", "version": "0"}})
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        self.shots = 0

    def send(self, msg):
        self.p.stdin.write(json.dumps(msg) + "\n")
        self.p.stdin.flush()

    def rpc(self, method, params):
        self.n += 1
        self.send({"jsonrpc": "2.0", "method": method, "params": params, "id": self.n})
        while True:
            r = json.loads(self.p.stdout.readline())
            if r.get("id") == self.n:
                return r

    def tool(self, name, **args):
        r = self.rpc("tools/call", {"name": name, "arguments": args})
        if "error" in r:
            raise RuntimeError(f"{name}: {r['error']}")
        res = r["result"]
        text = "".join(c.get("text", "") for c in res.get("content", []) if c.get("type") == "text")
        if res.get("isError"):
            raise RuntimeError(f"{name} {args}: {text}")
        return res, text

    def wait(self, content, timeout=15):
        self.tool("ui_wait_for", content_contains=content, timeout_secs=timeout)

    def widgets(self, **flt):
        _, text = self.tool("ui_widget_tree", **flt)
        out = []

        def walk(nodes):
            for w in nodes:
                out.append(w)
                walk(w.get("children", []))
        data = json.loads(text)
        walk(data.get("nodes", []))
        return out

    def click(self, label, role=None):
        """Clicks the widget whose label is exactly `label`."""
        flt = {"label_contains": label}
        if role:
            flt["role"] = role
        for w in self.widgets(**flt):
            if w.get("label") == label:
                self.tool("ui_click", id=w["id"])
                return
        raise RuntimeError(f"no widget labelled {label!r}")

    def label_with(self, part):
        """The full label of the widget showing `part` (the tree cuts long
        labels; ui_get_widget does not)."""
        for w in self.widgets(content_contains=part):
            _, text = self.tool("ui_get_widget", id=w["id"])
            full = json.loads(text)
            full = full.get("node", full)
            for k in ("label", "value"):
                if part in (full.get(k) or ""):
                    return full[k]
        raise RuntimeError(f"no widget showing {part!r}")

    def shot(self, name):
        res, _ = self.tool("ui_screenshot")
        for c in res.get("content", []):
            if c.get("type") == "image":
                with open(os.path.join(self.work, f"walk-{name}.png"), "wb") as f:
                    f.write(base64.b64decode(c["data"]))

    def attach(self, timeout=60):
        until(lambda: self.rpc("tools/call", {"name": "ui_attach", "arguments": {}})
              .get("result", {}).get("isError") is False, "attach", timeout)


def until(check, what, timeout=60):
    end = time.time() + timeout
    while time.time() < end:
        if check():
            return
        time.sleep(1)
    raise RuntimeError(f"timed out: {what}")
