# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
# The Linux GUI bench of nc-client: Xvfb, Mesa (software GL), a session
# D-Bus and python3-dbus for the test StatusNotifierWatcher.
FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends xvfb libgl1-mesa-dri libegl-mesa0 libgl1 xauth \
    fonts-noto-core libxkbcommon-x11-0 libxcursor1 libxrandr2 libxi6 dbus dbus-x11 imagemagick x11-utils procps ca-certificates gnome-keyring python3-dbus python3-gi \
    && rm -rf /var/lib/apt/lists/*
