#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
"""Puts a folder with metadata 1.2 on a server whose end_to_end_encryption
app is 2.x, the state an account has when its folders were encrypted
before the server moved to 2.x: the 2.x app refuses the v1 endpoints that
a 1.2 client would use, so the folder is made through the v2 ones (the
metadata is stored as given, the signature header is only required to be
non-empty). Test tool for the migration row of
tools/e2ee/run-engine-interop.sh (docs/e2ee-plan.md §8.3, row 6).

    plant-legacy-folder.py URL USER PASSWORD FOLDER DIR

DIR is the output of `format_peer write` with ORACLE_API=1.2:
metadata.json and the encrypted files under their mangled names.
"""

import base64
import json
import os
import sys
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET

UA = "Mozilla/5.0 (Linux) mirall/34.0.5"


def request(method, url, auth, body=None, headers=None):
    req = urllib.request.Request(url, data=body, method=method)
    req.add_header("Authorization", "Basic " + base64.b64encode(auth.encode()).decode())
    req.add_header("User-Agent", UA)
    req.add_header("OCS-APIREQUEST", "true")
    for k, v in (headers or {}).items():
        req.add_header(k, v)
    with urllib.request.urlopen(req) as r:
        return r.read()


def main():
    url, user, password, folder, src = sys.argv[1:6]
    auth = f"{user}:{password}"
    dav = f"{url}/remote.php/dav/files/{urllib.parse.quote(user)}/{urllib.parse.quote(folder)}"
    api = f"{url}/ocs/v2.php/apps/end_to_end_encryption/api/v2"
    request("MKCOL", dav, auth)
    propfind = b'<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop><oc:fileid/></d:prop></d:propfind>'
    xml = request("PROPFIND", dav, auth, propfind, {"Depth": "0"})
    folder_id = ET.fromstring(xml).find(".//{http://owncloud.org/ns}fileid").text
    request("PUT", f"{api}/encrypted/{folder_id}?format=json", auth, b"")
    lock = json.loads(request("POST", f"{api}/lock/{folder_id}?format=json", auth, b"", {"X-NC-E2EE-COUNTER": "1"}))
    token = lock["ocs"]["data"]["e2e-token"]
    try:
        for name in sorted(os.listdir(src)):
            if name in ("metadata.json", "signature"):
                continue
            with open(os.path.join(src, name), "rb") as f:
                request("PUT", f"{dav}/{name}", auth, f.read(), {"e2e-token": token})
        metadata = open(os.path.join(src, "metadata.json")).read()
        form = urllib.parse.urlencode({"metaData": metadata}).encode()
        request("POST", f"{api}/meta-data/{folder_id}?format=json", auth, form,
                {"e2e-token": token, "X-NC-E2EE-SIGNATURE": "legacy",
                 "Content-Type": "application/x-www-form-urlencoded"})
    except Exception:
        request("DELETE", f"{api}/lock/{folder_id}?abort=true&format=json", auth, None, {"e2e-token": token})
        raise
    request("DELETE", f"{api}/lock/{folder_id}?format=json", auth, None, {"e2e-token": token})
    print(f"planted {folder} (metadata 1.2)")


if __name__ == "__main__":
    main()
