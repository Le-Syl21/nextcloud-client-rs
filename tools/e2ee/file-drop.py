#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
"""Drops a file into an end-to-end encrypted folder the way a secure file
drop does (end_to_end_encryption RFC 2.x, "filedrop"): the file is
encrypted with a key of its own and uploaded under a random name, and its
metadata (name, MIME type, key, nonce, tag) is gzipped, encrypted with a
new key and appended to the folder's `filedrop` part through
`PUT meta-data/<id>/filedrop`, that key encrypted for the folder's user.
The folder owner's client then moves the entry into the folder's files
(UpdateE2eeFolderMetadataJob). Test tool for tools/e2ee/run-engine-interop.sh
(matrix row 8 of docs/e2ee-plan.md).

    file-drop.py URL USER PASSWORD FOLDER NAME SOURCE

As the server's own file drop page does, the file goes through a public
upload-only link on the folder (`public.php/dav`, no lock needed) and the
entry is added with that link's token; the link is deleted afterwards.
"""

import base64
import gzip
import json
import os
import sys
import urllib.parse
import urllib.request
import uuid
import xml.etree.ElementTree as ET

from cryptography import x509
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import padding
from cryptography.hazmat.primitives.ciphers.aead import AESGCM

UA = "Mozilla/5.0 (Linux) mirall/34.0.5"


def b64(data: bytes) -> str:
    return base64.b64encode(data).decode()


def request(method, url, auth, body=None, headers=None):
    req = urllib.request.Request(url, data=body, method=method)
    if auth:
        req.add_header("Authorization", "Basic " + b64(auth.encode()))
    req.add_header("User-Agent", UA)
    req.add_header("OCS-APIREQUEST", "true")
    for k, v in (headers or {}).items():
        req.add_header(k, v)
    with urllib.request.urlopen(req) as r:
        return r.read()


def main():
    url, user, password, folder, name, source = sys.argv[1:7]
    auth = f"{user}:{password}"
    dav = f"{url}/remote.php/dav/files/{urllib.parse.quote(user)}/{urllib.parse.quote(folder)}"
    api = f"{url}/ocs/v2.php/apps/end_to_end_encryption/api/v2"
    propfind = b'<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop><oc:fileid/></d:prop></d:propfind>'
    xml = request("PROPFIND", dav, auth, propfind, {"Depth": "0"})
    folder_id = ET.fromstring(xml).find(".//{http://owncloud.org/ns}fileid").text

    users = urllib.parse.quote(json.dumps([user]))
    keys = json.loads(request("GET", f"{api}/public-key?users={users}&format=json", auth))
    cert = x509.load_pem_x509_certificate(keys["ocs"]["data"]["public-keys"][user].encode())

    data = open(source, "rb").read()
    mangled = uuid.uuid4().hex

    shares = f"{url}/ocs/v2.php/apps/files_sharing/api/v1/shares"
    form = urllib.parse.urlencode({"path": f"/{folder}", "shareType": 3, "permissions": 4}).encode()
    share = json.loads(request("POST", f"{shares}?format=json", auth, form))["ocs"]["data"]
    try:
        _drop(url, api, auth, user, cert, folder_id, share["token"], name, data, mangled)
    finally:
        request("DELETE", f"{shares}/{share['id']}?format=json", auth)
    print(f"dropped {name} as {mangled}")


def _drop(url, api, auth, user, cert, folder_id, share_token, name, data, mangled):
    # The file: AES-128-GCM with a 16-byte nonce, the tag appended.
    file_key, file_nonce = os.urandom(16), os.urandom(16)
    body = AESGCM(file_key).encrypt(file_nonce, data, None)
    request("PUT", f"{url}/public.php/dav/files/{share_token}/{mangled}", None, body)

    entry = {
        "filename": name,
        "mimetype": "text/plain",
        "key": b64(file_key),
        "nonce": b64(file_nonce),
        "authenticationTag": b64(body[-16:]),
    }
    drop_key, drop_nonce = os.urandom(16), os.urandom(16)
    sealed = AESGCM(drop_key).encrypt(drop_nonce, gzip.compress(json.dumps(entry).encode()), None)
    oaep = padding.OAEP(mgf=padding.MGF1(hashes.SHA256()), algorithm=hashes.SHA256(), label=None)
    filedrop = {
        mangled: {
            "ciphertext": b64(sealed),
            "nonce": b64(drop_nonce),
            "authenticationTag": b64(sealed[-16:]),
            "users": [{"userId": user, "encryptedFiledropKey": b64(cert.public_key().encrypt(drop_key, oaep))}],
        }
    }
    form = urllib.parse.urlencode({"filedrop": json.dumps(filedrop), "shareToken": share_token}).encode()
    request(
        "PUT",
        f"{api}/meta-data/{folder_id}/filedrop?format=json",
        auth,
        form,
        {"Content-Type": "application/x-www-form-urlencoded"},
    )


if __name__ == "__main__":
    main()
