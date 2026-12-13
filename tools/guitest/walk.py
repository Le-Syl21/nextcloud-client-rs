#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
"""The P5 walk-through of nc-client (plan §9 P5), driven with egui-mcp
(`cargo install egui_mcp`) over the app's inspection port, against the
itest server: walk.py <work dir>.

Add an account with Login Flow v2 (the grant is done by grant.py), choose
what to sync, check the files, include the folder again, change an
advanced setting, dismiss a server notification, remove the folder and the account; the configuration
file is checked after each step."""
import json
import os
import subprocess
import sys
import time

from mcp import Mcp, until

work = sys.argv[1]
here = os.path.dirname(os.path.abspath(__file__))
home = os.path.join(work, "home")
cfg_path = os.path.join(home, ".config/ncsyncd/ncsyncd.cfg")
local = os.path.join(home, "Nextcloud")
server = os.environ.get("NCRS_URL", "http://127.0.0.1:18080")
nc_container = os.environ.get("NCRS_NC", "ncrs-itest-nc")
host = server.split("://", 1)[1]


def config():
    try:
        return open(cfg_path).read()
    except FileNotFoundError:
        return ""


def step(msg):
    print("  " + msg, flush=True)


ui = Mcp(work)


def main():
    ui.attach()

    step("wizard: server page")
    ui.wait("Log in to your Nextcloud")
    ui.tool("ui_type_text", role="TextInput", text=server)
    ui.shot("1-server")
    ui.click("Log in", "Button")
    ui.wait("login/v2/flow", 20)
    url = ui.label_with("login/v2/flow")
    ui.shot("2-browser")
    step("wizard: grant " + url.split("/flow/")[0] + "/flow/…")
    subprocess.run([sys.executable, os.path.join(here, "grant.py"), url, "admin",
                    os.path.join(work, "app-password")], check=True)

    ui.wait("Choose where and what to sync", 30)
    assert "0\\webflow_user=admin" in config(), config()
    ui.click("Choose what to sync", "RadioButton")
    ui.wait("Photos (", 30)
    ui.shot("3-sync-options")
    ui.click(ui.label_with("Photos ("), "CheckBox")
    ui.click("Done", "Button")

    step("account page, first sync without Photos")
    ui.wait(f"Connected to {server} as admin.", 30)
    ui.wait("Last sync was successful.", 180)
    ui.shot("4-account")
    assert os.path.isdir(os.path.join(local, "Documents")), os.listdir(local)
    assert not os.path.exists(os.path.join(local, "Photos")), os.listdir(local)
    assert "Folders" in config(), config()

    step("choose what to sync: Photos again")
    ui.click("…", "Button")
    ui.click("Choose what to sync", "Button")
    ui.wait("Photos (", 30)
    ui.click(ui.label_with("Photos ("), "CheckBox")
    ui.shot("5-selective")
    ui.click("Apply", "Button")
    until(lambda: os.path.isdir(os.path.join(local, "Photos")), "Photos downloaded", 120)

    step("advanced: move removed files to trash")
    ui.click("Advanced")
    ui.wait("Move removed files to trash")
    ui.click("Move removed files to trash", "CheckBox")
    until(lambda: "moveToTrash=true" in config(), "moveToTrash written", 10)
    ui.shot("6-advanced")

    step("activity: a server notification, then dismiss it")
    subprocess.run(["docker", "exec", "-u", "www-data", nc_container, "php", "occ",
                    "notification:generate", "admin", "Walk notification",
                    "-l", "Sent by walk.py"], check=True, capture_output=True)
    ui.click("Activity")
    # the notifications are polled every minute
    ui.wait("Walk notification", 90)
    ui.shot("7-activity")

    def notified():
        try:
            with open(os.path.join(work, "notify.jsonl")) as f:
                return [json.loads(l) for l in f]
        except FileNotFoundError:
            return []
    until(lambda: any(n["summary"] == "Walk notification" and n["body"] == "Sent by walk.py"
                      and n["desktop_entry"] == "io.github.le_syl21.nc_client"
                      for n in notified()),
          "desktop notification sent", 10)
    # the notifications already on the server at the first poll stay quiet
    assert not any("app password" in n["summary"] for n in notified()), notified()
    ui.click("Dismiss", "Button")

    def server_notifications():
        r = subprocess.run(
            ["curl", "-s", "-u", "admin:ncrs-itest-admin-pw", "-H", "OCS-APIRequest: true",
             "-H", "Accept: application/json",
             f"{server}/ocs/v2.php/apps/notifications/api/v2/notifications"],
            check=True, capture_output=True, text=True)
        return [n["subject"] for n in json.loads(r.stdout)["ocs"]["data"]]
    until(lambda: "Walk notification" not in server_notifications(),
          "notification dismissed on the server", 15)

    step("remove the folder, then the account")
    ui.click(f"admin@{host}")
    ui.wait("Add Folder Sync Connection")
    ui.click("…", "Button")
    ui.click("Remove folder sync connection", "Button")
    ui.click("Remove Folder Sync Connection", "Button")
    ui.wait("There are no sync folders configured.", 20)
    assert "\\localPath=" not in config(), config()
    assert os.path.isdir(os.path.join(local, "Documents")), "files kept"
    ui.click("Remove account", "Button")
    ui.shot("7-remove-account")
    ui.click("Remove connection", "Button")
    ui.wait("No account is configured yet.", 20)
    assert "webflow_user" not in config(), config()
    print("walk OK")


try:
    main()
except Exception:
    try:
        ui.shot("failed")
    finally:
        raise
