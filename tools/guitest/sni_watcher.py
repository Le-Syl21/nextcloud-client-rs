#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
"""A test StatusNotifierWatcher + host: records registered items, then
dumps the item's ToolTip, IconPixmap sizes and its DBusMenu layout."""
import sys, json, dbus, dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

DBusGMainLoop(set_as_default=True)
bus = dbus.SessionBus()
W = "org.kde.StatusNotifierWatcher"
items = []

class Watcher(dbus.service.Object):
    @dbus.service.method(W, in_signature="s", sender_keyword="sender")
    def RegisterStatusNotifierItem(self, service, sender=None):
        path = service if service.startswith("/") else "/StatusNotifierItem"
        name = sender if service.startswith("/") else service
        items.append((name, path))
        self.StatusNotifierItemRegistered(name + path)
    @dbus.service.method(W, in_signature="s")
    def RegisterStatusNotifierHost(self, service): pass
    @dbus.service.signal(W, signature="s")
    def StatusNotifierItemRegistered(self, s): pass
    @dbus.service.signal(W, signature="")
    def StatusNotifierHostRegistered(self): pass
    @dbus.service.method(dbus.PROPERTIES_IFACE, in_signature="ss", out_signature="v")
    def Get(self, iface, prop):
        return {"IsStatusNotifierHostRegistered": True, "ProtocolVersion": dbus.Int32(0),
                "RegisteredStatusNotifierItems": dbus.Array([n + p for n, p in items], signature="s")}[prop]
    @dbus.service.method(dbus.PROPERTIES_IFACE, in_signature="s", out_signature="a{sv}")
    def GetAll(self, iface):
        return {"IsStatusNotifierHostRegistered": True, "ProtocolVersion": dbus.Int32(0),
                "RegisteredStatusNotifierItems": dbus.Array([n + p for n, p in items], signature="s")}

name = dbus.service.BusName(W, bus)
Watcher(bus, "/StatusNotifierWatcher")

def menu_labels(layout, depth=0, out=None):
    out = [] if out is None else out
    _id, props, children = layout
    label = props.get("label")
    if label is not None or props.get("type") == "separator":
        out.append("  " * depth + (str(label) if label is not None else "---")
                   + ("" if props.get("enabled", True) else " (disabled)"))
    for c in children:
        menu_labels(c, depth + (1 if label is not None else 0), out)
    return out

def dump():
    report = {"items": len(items)}
    if items:
        n, p = items[-1]
        obj = bus.get_object(n, p)
        props = dbus.Interface(obj, dbus.PROPERTIES_IFACE)
        get = lambda k: props.Get("org.kde.StatusNotifierItem", k)
        tip = get("ToolTip")
        report["title"] = str(get("Title"))
        report["tooltip_title"] = str(tip[2]); report["tooltip_text"] = str(tip[3])
        report["icon_sizes"] = [(int(w), int(h)) for w, h, _ in get("IconPixmap")]
        pix = get("IconPixmap")
        if pix:
            w, h, data = pix[0]
            c = (h // 2 * w + w // 2) * 4  # centre pixel, ARGB
            report["icon_centre_argb"] = [int(x) for x in data[c:c + 4]]
            e = (h // 2 * w + 3) * 4   # left edge of the disk
            report["icon_edge_argb"] = [int(x) for x in data[e:e + 4]]
        mpath = get("Menu")
        menu = dbus.Interface(bus.get_object(n, mpath), "com.canonical.dbusmenu")
        rev, layout = menu.GetLayout(0, -1, dbus.Array([], signature="s"))
        report["menu"] = menu_labels(layout)
    with open(sys.argv[1], "a") as f:
        f.write(json.dumps(report) + "\n")
    return True

GLib.timeout_add_seconds(int(sys.argv[2]) if len(sys.argv) > 2 else 4, dump)
GLib.MainLoop().run()
