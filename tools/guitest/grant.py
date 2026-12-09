#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
"""Grant a Login Flow v2 request without a browser, the way a user does on
the server's "Connect to your account" page with "Alternative log in using
app password": grant.py <login URL> <user> <app password file>.

Only for the itest server (tools/itest)."""
import base64
import http.cookiejar
import json
import re
import sys
import urllib.parse
import urllib.request

login_url, user, password_file = sys.argv[1:4]
password = open(password_file).read().strip()
jar = http.cookiejar.CookieJar()
opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
opener.addheaders = [("User-Agent", "Mozilla/5.0 (ncrs-guitest)")]


def get(url):
    with opener.open(url) as r:
        return r.geturl(), r.read().decode()


# /login/v2/flow/<token> keeps the token in the session and redirects to
# the picker page, which carries the state token and the CSRF token.
url, page = get(login_url)
# the state token is in the page's initial state (base64 JSON)
auth = re.search(r'initial-state-core-loginFlowAuth" value="([^"]+)"', page)
csrf = re.search(r'data-requesttoken="([^"]+)"', page)
if not auth or not csrf:
    sys.exit(f"grant: no state or request token on {url}")
state = json.loads(base64.b64decode(auth.group(1)))["stateToken"]
base = login_url.split("/login/v2/")[0]
body = urllib.parse.urlencode(
    {
        "stateToken": state,
        "user": user,
        "password": password,
        "requesttoken": csrf.group(1),
    }
).encode()
req = urllib.request.Request(f"{base}/login/v2/apptoken", data=body, method="POST")
req.add_header("requesttoken", csrf.group(1))
with opener.open(req) as r:
    if r.status != 200:
        sys.exit(f"grant: HTTP {r.status}")
# the client's poll now gets the app password
print("granted")
