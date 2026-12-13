# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
# The file manager bench of nc-client (fm.sh): Debian 13 with the real
# Nautilus, Nemo, Caja and Dolphin, their Python bindings, the KF6 headers
# to build the Dolphin plugin, libcloudproviders, Xvfb and xdotool.
FROM debian:trixie
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    xvfb xauth dbus dbus-x11 at-spi2-core libgl1-mesa-dri libegl-mesa0 libgl1 libxkbcommon-x11-0 libxcursor1 libxrandr2 libxi6 \
    fonts-noto-core fonts-dejavu-core adwaita-icon-theme hicolor-icon-theme imagemagick xdotool x11-utils procps ca-certificates curl \
    gnome-keyring python3-dbus python3-gi gir1.2-glib-2.0 libcloudproviders0 gir1.2-cloudproviders-0.3.0 libglib2.0-bin \
    nautilus python3-nautilus gvfs nemo nemo-python caja python3-caja \
    dolphin kio breeze-icon-theme \
    cmake g++ make extra-cmake-modules qt6-base-dev libkf6kio-dev libkf6coreaddons-dev \
    && rm -rf /var/lib/apt/lists/*
# the session bus refuses (no reply) a uid without a passwd entry: the
# bench runs as the host user, uid 1000 as on the Ubuntu images
RUN useradd -m -u 1000 -s /bin/bash bench
# a window manager (focus and stacking as on a desktop), the clipboard, the
# SVG icons of Dolphin, secret-tool (the official client's keychain item), and
# the MIME and desktop databases for the .nextcloud files and nc:// links
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    openbox xclip desktop-file-utils shared-mime-info xdg-utils qt6-svg-plugins libsecret-tools \
    && rm -rf /var/lib/apt/lists/*
