<img src=".github/flags/gb.svg" height="14" alt="GB"> [English](#english) | <img src=".github/flags/fr.svg" height="14" alt="FR"> [Français](#français)

# nextcloud-client-rs

[![License: GPL-2.0-or-later](https://img.shields.io/badge/license-GPL--2.0--or--later-blue.svg)](LICENSE)
[![Status: beta](https://img.shields.io/badge/status-beta-orange.svg)](#limitations)
[![Reference: nextcloud/desktop v34.0.5](https://img.shields.io/badge/reference-desktop%20v34.0.5-0082c9.svg)](https://github.com/nextcloud/desktop/tree/v34.0.5)
[![Discord](https://img.shields.io/badge/Discord-Le--Syl21%20Tools-5865F2?logo=discord&logoColor=white)](https://discord.gg/BbmDMkUjdC)

## <a name="english"></a><img src=".github/flags/gb.svg" height="14" alt="GB"> English

**An unofficial Rust port of the Nextcloud desktop client: the desktop client with its
window and tray icon, `nc-client`, a command-line tool, `ncsync`, and a headless daemon,
`ncsyncd`.**

> **Beta.** It syncs, and it is checked against the official client (below), but it has
> not run for long on real desktops yet: see [Limitations](#limitations) before you trust
> it with data you have no other copy of. What is in it: [CHANGELOG.md](CHANGELOG.md).

This project is not affiliated with, endorsed by, or supported by Nextcloud GmbH.
"Nextcloud" is a trademark of Nextcloud GmbH, used here only to name the server this
software talks to; the project does not use the Nextcloud logo.

### What it is

- **`ncsync sync`** syncs a folder once, like `nextcloudcmd`, with the same options.
- **`ncsyncd`** syncs continuously, like the official desktop client without its window:
  it watches the folders (inotify), hears remote changes through notify_push (or polls),
  retries with the same back-off, handles several accounts and folders, and runs as a
  systemd user service or as one system service per user (`ncsyncd@alice`).
- **`ncsync account|folder|takeover|handback|status|pause|resume|sync-now`** set it up and
  drive it.
- **`nc-client`** is the desktop client: the settings window and the tray icon of the
  official client (account wizard with Login Flow v2, choose what to sync, folder pages,
  activity, server notifications, conflicts), running the engine itself or attached to a
  running `ncsyncd`. See [The desktop client](#the-desktop-client-nc-client).

The goal is to **behave exactly like the official client**: same discovery,
reconciliation and propagation decisions, same journal on disk (`.sync_xxxxxxxxxxxx.db`),
same configuration format (`nextcloud.cfg`). The behavioural reference is the upstream
[nextcloud/desktop](https://github.com/nextcloud/desktop) tag **v34.0.5** (commit
`62ebad6043b1e7c8e319f41be25d41f5a2c733e5`). Because the journal and the configuration are
the official ones, a folder can move from the official client to `ncsyncd` and back
(**takeover / hand-back**) without a resync.

How close it is:

- **384 of the 472 upstream test functions** of the files covering the ported code are
  ported one to one, by name, and pass; the other 88 do not apply (GUI, Windows, macOS,
  Qt internals), none is pending. Every one is listed in
  [docs/test-parity.md](docs/test-parity.md).
- **0 differences in 19 scripted scenarios** run side by side with the official
  `nextcloudcmd` v34.0.5 against the same server (local trees, server trees and a dump of
  every journal table compared after every step), and in the round trip where the two
  clients alternate on one folder and journal: after every takeover the other client had
  nothing to do (19/19). Details at the end of [docs/test-parity.md](docs/test-parity.md).
- Where a well-known crate gives exactly the upstream behaviour it is used instead of a
  port (SQLite, HTTP, TLS, XML, hashes...): see [docs/crates-vs-port.md](docs/crates-vs-port.md).

### Install

**Release binaries**: download your system's archive and `SHA256SUMS` from the
[releases page](https://github.com/Le-Syl21/nextcloud-client-rs/releases):

| system | archive |
|---|---|
| Debian 13, Ubuntu 24.04 and later, x86_64 or aarch64: packages, with everything (`gui`) or for servers (`cli`) | `nextcloud-client-rs-gui-linux-*.deb`, `nextcloud-client-rs-cli-linux-*.deb` |
| Fedora 40, openSUSE Tumbleweed and later, x86_64 or aarch64: the same packages | `nextcloud-client-rs-gui-linux-*.rpm`, `nextcloud-client-rs-cli-linux-*.rpm` |
| Linux x86_64, aarch64 (glibc 2.39 or later: Debian 13, Ubuntu 24.04 and later): AppImage, or archive with the systemd units | `nextcloud-client-rs-linux-*.AppImage`, `nextcloud-client-rs-linux-*.tar.gz` |
| Windows 10 and 11, x86_64 (signed): installer, or portable archive | `nextcloud-client-rs-windows-x86_64-setup.exe`, `nextcloud-client-rs-windows-x86_64.zip` |
| macOS 11 or later, Apple silicon or Intel (signed and notarized): disk image, or archive | `nextcloud-client-rs-macos-*.dmg`, `nextcloud-client-rs-macos-*.tar.gz` |

The AppImages and the disk images come with the releases after 0.1.0-beta.6, the .deb and
.rpm packages with those after 0.1.0-rc.2.

All of them hold `ncsync` and `ncsyncd` (up to 0.1.0-rc.3, the AppImages, the disk images
and the `gui` packages had the desktop client only).

**Packages**: `gui` has everything: the desktop client (`nc-client`, its menu entry, and the
emblems in Nautilus, Nemo and Caja), `ncsync`, `ncsyncd` and the systemd units; `cli` is the
same without anything graphical, for servers. One of the two is enough: `gui` takes the
place of `cli`. Install it with the system's package manager, which brings the dependencies:

```sh
sudo apt install ./nextcloud-client-rs-gui-linux-x86_64.deb   # Debian, Ubuntu
sudo dnf install ./nextcloud-client-rs-gui-linux-x86_64.rpm   # Fedora
```

The packages enable no service: start `ncsyncd` as below. They are not in a repository yet,
so updates mean installing the next release's packages the same way.

The AppImage: make it executable (`chmod +x`) and start it for the desktop client; its
autostart entry starts the AppImage itself. The command line tools are inside: put their name
first (`./nextcloud-client-rs-linux-x86_64.AppImage ncsync --help`), or start them through a
link (`ln -s nextcloud-client-rs-linux-x86_64.AppImage ncsync`). It needs no FUSE library.

On Linux, check them and install the programs where the systemd units expect them:

```sh
sha256sum -c --ignore-missing SHA256SUMS
gh attestation verify nextcloud-client-rs-linux-x86_64.tar.gz -R Le-Syl21/nextcloud-client-rs   # optional: built by this repository's CI
tar xzf nextcloud-client-rs-linux-x86_64.tar.gz
cd nextcloud-client-rs-linux-x86_64
sudo install -m755 ncsync ncsyncd nc-client /usr/bin/
# the desktop client in the application menu
sudo cp -r share/applications share/icons /usr/share/
```

The units in `systemd/` start `/usr/bin/ncsyncd`; if you put it elsewhere
(`/usr/local/bin`, `~/.cargo/bin`), change their `ExecStart=`.

On Windows, run the installer: no administrator rights are needed, it installs for the
current user in `%LOCALAPPDATA%\Programs\nc-client` with a Start-menu shortcut, and
"Installed apps" uninstalls it (your configuration and synced files are kept). Or unzip
the portable archive anywhere and start `nc-client.exe`. On macOS, open the disk image
and drag `nc-client.app` to `Applications`. The command line tools are inside the
application; to call them by their name in the Terminal:

```sh
sudo mkdir -p /usr/local/bin
sudo ln -s /Applications/nc-client.app/Contents/MacOS/ncsync /Applications/nc-client.app/Contents/MacOS/ncsyncd /usr/local/bin/
```

**From source** (Rust 1.89 or later; SQLite is built in, no system library is needed):

```sh
cargo install --locked --git https://github.com/Le-Syl21/nextcloud-client-rs ncsync ncsyncd nc-client
# or, from a clone:
cargo build --release -p ncsync -p ncsyncd -p nc-client   # in target/release/
```

### The desktop client: `nc-client`

`nc-client` is the official client's window and tray icon on top of the same engine. At the
first start it opens the account wizard: the server address, then Login Flow v2 in the
browser (or an app password), then where and what to sync. After that it lives in the
tray; the window has the overview, one page per account (folders with their progress and
menu, choose what to sync, ignored files, connection settings, log in and out), the
Activity page (sync errors, conflicts to resolve, invalid names to rename, the server's
notifications and activity), and the General, Advanced and Info pages. It speaks English
and French, follows the system theme, and can start with the session.

- If a `ncsyncd` already runs for the same configuration, `nc-client` attaches to it
  instead of running a second engine: the window then drives the daemon (log out becomes
  pause, with an explicit "Log out…").
- `nc-client --background` starts in the tray only; a second launch shows the window.
- Desktop notifications: errors and conflicts at the end of a sync, new big folders, the
  server's notifications, the quota at 80, 90 and 95 % (each one can be turned off).
- Advanced → Logs writes a log file to a temporary folder, and "Create debug archive"
  zips the logs, the configuration and the journals for a bug report.

### One-shot sync: `ncsync sync`

```sh
ncsync sync [OPTIONS] <source_dir> <server_url>
```

The options are those of `nextcloudcmd` (`-u`, `-p`, `-n`, `--non-interactive`,
`--exclude`, `--unsyncedfolders`, `--path`, `--trust`, `--httpproxy`,
`--max-sync-retries`, `-h` for hidden files, `-s`, `--logdebug`, ...); see
`ncsync sync --help`. Prefer an app password given with `--password-file` or `NC_PASSWORD`
(with `--non-interactive`) to `-p`, which other users can see in the process list.
Extensions: `--new-big-folder-size-limit`, `--confirm-external-storage`,
`--abort-on-mass-deletion` and `--max-deletions`, `--password-file`.

The journal is the official client's `.sync_xxxxxxxxxxxx.db`, named the same way, in the
synchronized folder.

#### Account provisioning (`nextcloudcmd --userid`)

With `--userid`, `ncsync sync` does what `nextcloudcmd`'s provisioning mode does: instead
of syncing, it adds an account (and a folder) to the `ncsyncd` configuration:

```sh
ncsync sync --userid alice --serverurl https://cloud.example.com --apppassword "$APP_PASSWORD" \
    [--localdirpath ~/Nextcloud] [--remotedirpath /Photos] [--isvfsenabled 0] [--confdir DIR]
```

* the app password is checked against the server (`ocs/v1.php/cloud/user`, then a
  PROPFIND) before anything is written: on failure nothing is stored and the exit code is 1;
* the account goes to `~/.config/ncsyncd/ncsyncd.cfg` (`DIR/ncsyncd.cfg` with
  `--confdir DIR`), the app password to the keyring or a password file like
  `ncsync account add` (`--password-file FILE` reads it from a file instead of the command
  line);
* the folder is `--localdirpath` (default `~/Nextcloud`, made unique), which must be
  missing or empty, synced with `--remotedirpath` (default `/`);
* without `--apppassword` the login is done with **Login Flow v2** in the terminal: the
  link (login name prefilled) and its QR code are printed, and the setup goes on once access
  is granted in a browser; with `--non-interactive` an app password is required instead
  (exit 255, nothing written). This differs from upstream, see
  [Divergences from upstream](#divergences-from-upstream);
* `--isvfsenabled 1` creates the folder in virtual files mode with an "online only" root:
  Windows virtual files (`wincfapi`) on Windows, suffix mode elsewhere (files stay
  `name.nextcloud` placeholders until hydrated);
* a rejected command line or setup (missing `--userid`/`--serverurl`, existing account,
  non-empty local folder) exits with 255, like `nextcloudcmd`'s `return -1`;
* `--trust` and `--httpproxy` apply to the setup too (every request, the Login Flow v2
  polling included), unlike upstream.

`--confdir DIR` also applies to the sync mode: the client status reporting database
(below) goes there.

### Mount without syncing: `ncsync mount` (preview)

Not in the official client: `ncsync mount` shows a remote folder of a configured account as
a local folder, without copying it. Files are downloaded when they are read (into a cache
of limited size) and uploaded when a written file is closed, all through WebDAV, so the
server knows about every change at once (no `occ files:scan`, versions and shares keep
working). With `notify_push` on the server, changes made elsewhere show within a second.

```
ncsync mount ~/nextcloud-photos --remote /Photos [--account ID] [--read-only]
             [--cache-size 5G] [--cache-dir DIR] [--dir-cache-ttl 10s] [--allow-other]
```

It runs until Ctrl-C (edits not sent yet are uploaded first) or `fusermount3 -u`. An edit
made while the file changed on the server is saved as a conflict copy next to it; the
server's version is never overwritten. Needs FUSE (`fusermount3`) on Linux.

On Windows it needs [WinFsp](https://winfsp.dev/rel/) (ncsync itself starts without it): the
installer offers it as the optional "Drive mount" component, the one part that asks for
administrator rights, since WinFsp is a driver for the whole computer. Unlike virtual files,
a mount keeps no copy on the local disk beyond its size-limited cache. The
mount point is a free drive letter or a folder that does not exist yet:
`ncsync mount N: --remote /Photos`. Names ignore case there, as Windows programs expect
(an exact match wins when the server has two names that differ by case only). Names
Windows cannot hold (`a:b`, `what?`, `CON`, a trailing dot) are shown with look-alike
characters (`a：b`, `what？`, as rclone does) and keep their real name on the server.
Ctrl-C, Ctrl-Break, closing the console or logging off upload what is left, then unmount.

On macOS it needs macOS 27 or later and nothing else: the folder is mounted by the system's own
network file client, without macFUSE. The first time a program opens the folder, macOS may ask
whether it can use files on a network volume. Such a volume has no Trash: what is deleted there
goes to the server's. `.DS_Store` files and extended attributes (Finder tags) stay on the Mac and
last until the unmount. More in [docs/mount-plan.md](docs/mount-plan.md).

### The daemon: `ncsyncd`

`ncsyncd` syncs every folder of its configuration continuously, like the official desktop
client without its GUI:

* local changes are seen by inotify (and a full local scan every hour, as upstream);
  remote changes by notify_push ("Client Push") when the server has it, otherwise by
  checking the remote etag every 30 s;
* one folder syncs at a time, failed syncs are retried with upstream's back-off, a folder
  is fully synced every 2 hours anyway;
* the configuration file has the format of the official client's `nextcloud.cfg` (same
  groups and keys), so folders can move between the two clients without losing their
  journal (`ncsync takeover` / `ncsync handback`);
* a folder that the official client's configuration also lists is never synced (never run
  both clients on one folder): take it over first;
* folders in suffix virtual files mode (`virtualFilesMode=suffix`, an experimental option
  of the official client on Linux and macOS) and in Windows virtual files mode
  (`wincfapi`, Windows only) are synced like the official client does;
* when the server has file locking (the `files_lock` app), a document opened in an office
  application (LibreOffice/Office `.~lock.*#` and `~$*` lock files, AutoCAD, Adobe
  InDesign/InCopy/Premiere and Affinity lock files) is locked on the server while its lock
  file exists, and unlocked when the application removes it; a file locked by someone else
  is made read-only locally;
* a request refused for its credentials (HTTP 401) signs the account out, like the official
  client, and asks the server whether this device was wiped (`index.php/core/wipe/check`).
  When the server's administrator asked for a **remote wipe**, every folder of the account
  is deleted, local files included, the account and its stored app password are removed,
  and the server is told (`index.php/core/wipe/success`). Otherwise the account stays
  signed out until new credentials are given (`ncsync account add`, which the running
  daemon picks up);
* when the server enables the `security_guard` diagnostics, the counts of some sync
  failures (conflicts, server errors, viruses detected) are sent to it once a day, like the
  official client; they are kept meanwhile in `.userdata_<hash>.db` next to the
  configuration.

#### Setting it up (user service)

```sh
ncsync account add https://cloud.example.com          # Login Flow v2: open the URL (or scan the QR code)
ncsync account add https://cloud.example.com -u alice --app-password-file ~/app-password   # or an app password
ncsync folder add ~/Nextcloud                         # --remote /Photos to sync a subfolder; --account ID
ncsync folder list
install -Dm644 contrib/systemd/ncsyncd.service ~/.config/systemd/user/ncsyncd.service
systemctl --user daemon-reload && systemctl --user enable --now ncsyncd
loginctl enable-linger "$USER"                        # keep syncing when logged out
```

(In a release archive the units are in `systemd/`, not `contrib/systemd/`.)

The configuration is `~/.config/ncsyncd/ncsyncd.cfg`; the app password goes to the Secret
Service (service `ncsyncd`, key `<login>:<url>/:<account id>`, the official client's key
layout), or, when there is no keyring (a headless server), to
`~/.local/state/ncsyncd/credentials/ncsyncd-<id>` (mode 0600), referenced by the account's
`ncsyncd_passwordFile` key.

A configuration made by these commands looks like this (any key of the official client's
`nextcloud.cfg` is understood, e.g. `[Nextcloud] remotePollInterval`, `forceSyncInterval`,
`fullLocalDiscoveryInterval`, `newBigFolderSizeLimit`, `moveToTrash`, the per-account
bandwidth limits):

```ini
[Accounts]
version=13
0\version=13
0\url=https://cloud.example.com
0\authType=webflow
0\webflow_user=alice
0\dav_user=alice
0\networkUploadLimitSetting=1
0\networkUploadLimit=500
0\Folders\1\localPath=/home/alice/Nextcloud/
0\Folders\1\journalPath=.sync_cf3fcd105d51.db
0\Folders\1\targetPath=/
0\Folders\1\paused=false
0\Folders\1\ignoreHiddenFiles=false
0\Folders\1\virtualFilesMode=off
0\Folders\1\version=2

[Nextcloud]
remotePollInterval=30000
```

(`networkUploadLimitSetting=1` with `networkUploadLimit=500`: 500 KB/s.)

The `ncsync` commands that change the configuration (`account add|remove`,
`folder add|remove`, `takeover`, `handback`) tell a running daemon to reload it and say so
(`The running ncsyncd picked up the change.`); without a daemon they just edit the file.
After editing the file by hand (preferably while the daemon is stopped: it writes the file
too), `systemctl --user reload ncsyncd` (SIGHUP) does the same: new accounts and folders
are added, the ones that are gone stop (a running sync is aborted first, their journals are
kept), and the credentials are read again. Global settings (the `[Nextcloud]` group) and an
account's proxy need `systemctl --user restart ncsyncd`.

To remove an account:

```sh
ncsync account remove 0          # refused while folders use it
ncsync account remove 0 --force  # removes its folders too (their files are kept)
```

Like the official client's "Remove account", its app password is revoked on the server
(`DELETE ocs/v2.php/core/apppassword`, a warning if that fails) and forgotten: the keyring
item of service `ncsyncd` and the password file `ncsync` wrote are deleted. Nothing of the
official client's (keyring service `Nextcloud`) is touched, and the app password is kept
on the server when the official client has the same account (a takeover copies its app
password). A password file of your own and systemd credentials are left in place, and
named. An account a taken-over folder belongs to needs `ncsync handback` first, or
`--force` (the folder is then dropped and its journal kept, as with
`ncsync folder remove --force`).

#### Choosing what to sync

Like the official client's "Choose what to sync", remote subfolders of a folder can be left
out:

```sh
ncsync folder exclude 1 Photos/2019 Videos   # paths relative to the folder's remote path,
                                             # or local paths inside the folder
ncsync folder excluded 1                     # the excluded subfolders (--json)
ncsync folder include 1 Photos/2019          # sync it again
```

The list is the folder's selective sync blacklist in its journal, as upstream. The next
sync (started at once by a running daemon) removes the local copies of newly excluded
folders, except the files changed locally since the last sync, which are kept and ignored;
nothing is deleted on the server. An included folder is downloaded again. While the daemon
runs, the change goes through it (it keeps the journal open); otherwise `ncsync` edits the
journal itself and the daemon's next start syncs it. A subfolder of an excluded folder
cannot be included on its own: include the parent, then exclude the other subfolders.

#### Setting it up (system service, one per user)

The template `ncsyncd@.service` runs one daemon per user, as that user (`User=%i`, never as
root): `ncsyncd@alice` runs as `alice`, with its configuration and state in
`/var/lib/ncsyncd/alice/` (owned by `alice`). It needs no login session and no keyring.
Set it up as root:

```sh
install -Dm644 contrib/systemd/ncsyncd@.service /etc/systemd/system/ncsyncd@.service
ncsync account add https://cloud.example.com -u alice --app-password-file /root/app-password --instance alice
ncsync folder add /srv/data --remote /Server --instance alice
systemctl daemon-reload && systemctl enable --now ncsyncd@alice
```

The synchronized folders must belong to the user (`folder add` gives a folder it creates to
the user; everything `ncsync ... --instance alice` writes in `/var/lib/ncsyncd/alice/` is
given to `alice` too).

For a system instance the app password is never put in a keyring. It is read, in this
order, from the systemd credential `ncsyncd-<user>-<account id>` (`$CREDENTIALS_DIRECTORY`),
then from the account's `ncsyncd_passwordFile` (`account add --instance alice` writes
`/var/lib/ncsyncd/alice/credentials/ncsyncd-<id>`, mode 0600). The unit imports the user's
credentials from the systemd credential store (`ImportCredential=ncsyncd-%i-*`, systemd
254 or later), so with a credential encrypted at rest by `systemd-creds` the password file
is not needed:

```sh
systemd-creds encrypt --name=ncsyncd-alice-0 /root/app-password /etc/credstore.encrypted/ncsyncd-alice-0
# then remove the account's ncsyncd_passwordFile key and the file
systemctl restart ncsyncd@alice
```

The user name is part of the credential name to keep users apart:
`ImportCredential=ncsyncd-%i-*` makes systemd hand `ncsyncd@alice` only the credentials
whose name starts with `ncsyncd-alice-`, so one user's instance never receives another
user's app passwords, although all of them sit in the same credential store. The account id
then picks the account within the user's configuration.

#### Controlling it

```sh
ncsync status                   # accounts and folders (--json for the daemon's JSON answer)
ncsync pause [ALIAS|PATH]       # all folders without an argument
ncsync resume [ALIAS|PATH]
ncsync sync-now [ALIAS|PATH]    # like the tray's "Sync now"
ncsync status --instance alice  # a system instance (as root or alice)
ncsync events                   # the daemon's events as they happen, one JSON object per line
```

The same socket carries what a GUI needs to drive a running daemon: adding and removing
accounts (also through Login Flow v2) and folders, signing in and out, bandwidth limits,
and the event stream `ncsync events` prints.

One program at a time uses a configuration file: `ncsyncd` takes an exclusive lock
(`instance-<hash>.lock` in its state directory, `<hash>` naming the configuration file)
before it reads it, so a second `ncsyncd` on the same file is refused with the pid of the
first. The OS frees the lock when the process ends, even after a crash. The control socket
carries the same name: `$XDG_RUNTIME_DIR/ncsyncd/<hash>.sock` (user) or
`/run/ncsyncd/<user>/<hash>.sock` (system), mode 0600; `ncsync` finds it from the
configuration (`--config`, `--instance`) or takes `--socket`. The daemon reports `READY`, a
one-line `STATUS` and the watchdog to systemd (`Type=notify`, `WatchdogSec=120`); the
watchdog is fed from the event loop, so a stuck loop gets the service restarted.

#### Moving a folder from the official client

With the official client **stopped** (it rewrites its configuration when it quits):

```sh
ncsync takeover ~/Nextcloud   # or the folder's alias in the official client
ncsync handback 1             # gives it back, restoring its original entry
```

`takeover` copies the account (with its app password from the official client's keyring
entry when it can be read, otherwise Login Flow v2 or `--app-password-file`) and the folder
entry, keeping the local path and the journal, and removes the folder from the official
configuration (a backup of the official file is kept as `nextcloud.cfg.ncsyncd-bak`). Both
commands refuse while the official client runs. Virtual files folders are taken over as
they are, without downloading anything: for a Windows virtual files folder (the official
client's default on Windows), `takeover` also moves the official client's Explorer
registration (the `SyncRootManager` key) into a backup and the folder is registered as
`nc-client` when it starts; `handback` puts the official key back. Placeholders, pins
("Always keep on this device", "Free up space") and the journal are kept both ways.

### Divergences from upstream

Deliberate behavioural differences with the official client v34.0.5:

* **inotify queue overflow.** When the kernel's inotify queue overflows (`IN_Q_OVERFLOW`),
  events are lost. Upstream's Linux folder watcher ignores that event, so the changes made
  meanwhile wait for the next full local discovery (one hour by default). `ncsyncd` treats
  the overflow as lost changes: the next sync does a full local discovery, and it is
  scheduled right away.
* **Provisioning without an app password.** `nextcloudcmd --userid ... --serverurl ...`
  without `--apppassword` stores the account without credentials, for the desktop client's
  GUI to ask for a login later. A command line has no such later, and an account without
  credentials would only be signed out by `ncsyncd`; so `ncsync sync --userid ...` logs in
  right away with Login Flow v2 (link and QR code in the terminal), and with
  `--non-interactive` refuses the setup (exit 255) and asks for an app password.
* **`--trust` in provisioning mode.** Upstream parses `--trust` but does not apply it to the
  account setup, so a server with a self-signed certificate cannot be provisioned from the
  command line; `ncsync` applies it to every request of the setup.
* **`--httpproxy` in provisioning mode.** Upstream parses `--httpproxy` but does not apply
  it to the account setup; `ncsync` sends every request of the setup through it
  (`status.php`, Login Flow v2 and its polling, `ocs/v1.php/cloud/user`, the PROPFIND).
* **Removing an account with folders.** The official client's "Remove account" removes the
  account's folders with it; `ncsync account remove` refuses while folders use the account
  and removes them only with `--force`. Its app password is not revoked on the server when
  the official client has the same account, since a takeover shares it between the two
  clients.
* **Removing a folder that is syncing.** Upstream wipes the journal of a removed folder at
  once (its sync engine aborts synchronously); `ncsyncd` aborts the sync and wipes the
  journal when the engine is back, so the aborted sync cannot write to a deleted journal.

### Limitations

- **Linux first.** The engine now builds and is tested in CI on Windows and macOS too
  (`docs/gui-plan.md`, phases P1 to P3) and Windows and macOS archives are published, but
  Linux is the system that is fully ported and used every day. On
  Windows the folder watcher (`ReadDirectoryChangesW`), the Credential Manager takeover,
  long paths, file attributes and share-mode lock detection, case-clash handling and folder ACLs are
  ported; the lock watcher is not. macOS is **experimental**: built and tested in CI on GitHub's macOS runners only, never
  validated by hand on a real Mac (GUI window, menu-bar tray, Keychain prompt, takeover from
  the sandboxed official app); its folder watcher (FSEvents) is only exercised by CI.
- **End-to-end encryption.** With the account's E2EE keys set up (account page, or `ncsync
  e2ee`), encrypted folders are synced both ways, an empty folder can be encrypted, an
  encrypted top-level folder can be shared with users, secure file drops are taken in and
  1.x metadata is migrated to 2.x. Hardware tokens (PKCS#11) and certificate migration are
  not supported. Without keys encrypted folders are skipped, as the official client does
  when E2EE is not set up.
- **Assistant.** With the server's Assistant app: chat with it, or run its text tasks,
  from the account page.
- **Import from the official client.** At first start, the official client's folders can
  be imported with their accounts; their sync goes on where it stopped.
- **Talk.** Reply to a chat message from the Activity list; an incoming call rings in a
  small window (answer in the browser, or decline).
- **Updates.** The client checks this project's GitHub releases (Info page: channel,
  automatic check, check now) and announces a newer one with its download page; it does
  not download or install it.
- **GNOME Files.** The sync folders appear in the sidebar with their status and a menu
  (libcloudproviders) once `share/cloud-providers/io.github.le_syl21.nc_client.ini` from the
  archive is copied to `/usr/share/cloud-providers/` (not possible from the AppImage).
- **Explorer navigation pane.** On Windows, each sync folder has its entry in Explorer's
  navigation pane, as with the official client (an option of the Advanced settings).
- **Virtual files.** On Windows, the Explorer integration (`wincfapi`, Cloud Files API):
  dehydrated files hydrate when opened, and Explorer's "Always keep on this device" and
  "Free up space" work; the shell extensions (`nc_shellext.dll`, installed next to
  `nc-client.exe`) show the locked and shared states in the "Status" column and the
  server's thumbnails of files that are not on the disk. Elsewhere, suffix mode: dehydrated files are 1-byte
  `name.nextcloud` placeholders, as in the official client's experimental suffix mode:
  `ncsync folder add --virtual-files`, `ncsync folder vfs F on|off`,
  `ncsync availability PATH [--always-local|--online-only]` and
  `ncsync hydrate FILE.nextcloud [--open]`; in `nc-client` the folder menu entries
  ("Availability", "Enable/Disable virtual file support") and the folder wizard checkbox
  show with `showExperimentalOptions=true`, like upstream, and opening a `.nextcloud` file
  downloads then opens it. On Windows the folder wizard checkbox shows by default, as
  upstream, and is disabled for a drive root; the account wizard offers "Virtual files"
  first and selects it (`docs/vfs-plan.md`).
- **File manager integration** on Linux comes as extensions to install by hand: for
  Nautilus (GNOME Files), Nemo and Caja, `file-manager/install.sh` from the Linux archive
  (status emblems and the "nc-client" menu: share options, internal link, availability);
  for Dolphin, the plugin in `contrib/linux/dolphin` to build against KDE Frameworks. None
  on macOS. On Windows and macOS the sharing dialog opens from a file activity only (no
  "Share" in Explorer or Finder). The updater only checks and links to the release (no
  download or install). The server search is a "Search" page of the window (the tray is a menu,
  without the official tray window's search field); the user status is set from the account
  page, and emoji show as boxes (no emoji font). The desktop client has the official client's window,
  wizard and tray, but it has been tested on Linux (desktop session, containers with a
  test tray and notification server) far more than on Windows and macOS.
- **Bulk upload is off**, as in v34.0.5, which disables it: it is ported (one
  `POST /remote.php/dav/bulk` for many small files) but not exposed.
- **Not verified on a real desktop yet** (everything below is covered by tests and
  containers, not by everyday use):
  - storing and reading app passwords in a real Secret Service keyring (GNOME Keyring,
    KWallet);
  - reading the official client's app password from its keyring entry (QtKeychain) during
    `ncsync takeover`; if it cannot be read, Login Flow v2 or `--app-password-file` is used
    instead;
  - a long run under a real systemd (user service with linger, `ncsyncd@` with
    `ImportCredential=` and `systemd-creds`).
- **Beta.** The version is `0.x`: the command line and the files under
  `~/.config/ncsyncd` may still change. Keep another copy of what matters, and please
  report what you find (see [Help and feedback](#help-and-feedback)).

### Building and testing

```sh
cargo build --release -p ncsync -p ncsyncd -p nc-client
cargo test --workspace
tools/itest/run.sh          # ncsync sync end to end against a throw-away Nextcloud container (Docker)
tools/itest/run-daemon.sh   # ncsyncd end to end, with redis and notify_push
tools/itest/run.sh --down
tools/guitest/run.sh        # nc-client in a container: tray, attach, and the wizard walk-through (egui-mcp)
```

The integration stack is its own compose project (`ncrs-itest`, loopback port 18080) and
never touches other containers. The work directories default to `~/.cache/ncrs-itest*`
(first argument of the scripts).

The side-by-side bench runs the official `nextcloudcmd` of the pinned tag and `ncsync`
through the same scripted scenarios against the test server (each with its own user) and
compares the local trees, the server trees and a normalized dump of the journals after
every step; `--roundtrip` alternates the two clients on one folder and journal (a takeover
and a hand-back at every step) and checks that the other client then has nothing to do:

```sh
tools/bench/build-oracle.sh          # once: nextcloudcmd v34.0.5 in the upstream CI image (Docker)
docker compose -f tools/itest/compose.yml -p ncrs-itest up -d
tools/bench/bench.py                 # side by side
tools/bench/bench.py --roundtrip     # one folder, alternating clients
```

The oracle goes to `~/.cache/ncrs-oracle/nccmd-34.0.5` (`build-oracle.sh DIR`, or
`NCRS_ORACLE` for the bench), the bench work to `~/.cache/ncrs-bench` (`NCRS_BENCH_WORK`).

Layout of the workspace:

| Crate | Mirrors upstream | Content |
|---|---|---|
| `nc-journal` | `src/common`, `src/csync` | journal (`SyncJournalDb`), `c_jhash64`, exclude engine, checksums, remote permissions |
| `nc-dav` | `src/libsync` (network layer) | HTTP transport (reqwest), `QNetworkReply` error model, PROPFIND parser, account, capabilities, network jobs |
| `nc-sync` | `src/libsync` (engine) | discovery, reconciliation, propagator (downloads with resume, uploads v1 and chunked v2, bulk upload, remote and local operations, conflicts, file locking), sync engine, sync file status tracker |
| `nc-daemon` | `src/gui` (sync logic, no GUI) | folder manager, folders, inotify folder watcher, account state and connection validator, `nextcloud.cfg` settings, credentials, Login Flow v2, takeover, remote wipe, control socket, event loop |
| `ncsync` | `src/cmd` | `ncsync sync` (the `nextcloudcmd` equivalent), configuration commands, daemon control |
| `ncsyncd` | `src/gui/application.cpp` | the daemon |
| `nc-gui` | `src/gui` (widgets, tray, wizard, `QML` tray window) | the egui settings window, account and folder wizards, Activity page, conflict dialogs, tray icon and menu, desktop notifications |
| `nc-client` | `src/gui/main.cpp` | the desktop client |
| `nc-testutils` | `test/syncenginetestutils.*` | FakeFolder harness (in-memory server behind the transport trait) and the ported FakeFolder tests |

### Help and feedback

- Project: <https://github.com/Le-Syl21/nextcloud-client-rs> (issues welcome)
- Discord: <https://discord.gg/BbmDMkUjdC>

Please report problems here, not to Nextcloud: the official client's developers do not
support this port.

### License

**GPL-2.0-or-later** (see [LICENSE](LICENSE)), like the upstream client, and every crate
declares it (`nc-testutils`, never published, is CC0-1.0 like upstream `test/`). Every
ported file keeps the copyright lines and SPDX header of the upstream file it was ported
from:

* files ported from upstream `src/common` and `src/csync` that are LGPL-2.1-or-later keep
  their LGPL-2.1-or-later header (most of `nc-journal`); LGPL-2.1-or-later code may be
  distributed under the GPL, so the crate as a whole is GPL-2.0-or-later;
* a few upstream files in `src/common` and `src/csync` are GPL-2.0-or-later (`c_jhash.h`,
  `checksumcalculator.*`, `checksumconsts.h`) and so are their ports;
* files ported from `src/libsync`, `src/gui` and `src/cmd` are GPL-2.0-or-later;
* ported tests and test utilities are CC0-1.0 like upstream `test/`, except the few
  upstream test files with another header (`testcapabilities.cpp`,
  `testpushnotifications.cpp`, `pushnotificationstestutils.*` and
  `testclientstatusreporting.cpp` GPL-2.0-or-later, `testlongpath.cpp`
  LGPL-2.1-or-later), whose ports keep it.

The project follows [REUSE](https://reuse.software/): see `REUSE.toml` and `LICENSES/`.

### Credits

This is a port: the design, the decisions and the tests are those of the
[Nextcloud desktop client](https://github.com/nextcloud/desktop), by Nextcloud GmbH and the
Nextcloud contributors, built on the ownCloud client by ownCloud GmbH and its contributors,
and on csync. Their copyright lines are kept in every ported file. Thanks to them; any bug
here is the port's.

`ncsync mount` on Windows uses WinFsp - Windows File System Proxy, Copyright (C) Bill
Zissimopoulos ([github.com/winfsp/winfsp](https://github.com/winfsp/winfsp)), whose
installer is shipped unmodified under its licence's FLOSS exception.

"Nextcloud" is a trademark of Nextcloud GmbH. nextcloud-client-rs is an independent
project, neither affiliated with nor endorsed by Nextcloud GmbH.

---

## <a name="français"></a><img src=".github/flags/fr.svg" height="14" alt="FR"> Français

**Un portage non officiel en Rust du client de bureau Nextcloud : le client de bureau avec
sa fenêtre et son icône de notification, `nc-client`, un outil en ligne de commande,
`ncsync`, et un service sans interface, `ncsyncd`.**

> **Bêta.** Il synchronise, et il est comparé au client officiel (voir plus bas), mais il
> n'a pas encore tourné longtemps sur de vrais postes : lisez les [Limites](#limites) avant
> de lui confier des données dont vous n'avez pas d'autre copie. Ce qu'il contient :
> [CHANGELOG.md](CHANGELOG.md).

Ce projet n'est ni affilié à Nextcloud GmbH, ni approuvé ni pris en charge par elle.
« Nextcloud » est une marque de Nextcloud GmbH, citée ici uniquement pour nommer le serveur
auquel ce logiciel parle ; le projet n'utilise pas le logo Nextcloud.

### Ce que c'est

- **`ncsync sync`** synchronise un dossier une fois, comme `nextcloudcmd`, avec les mêmes
  options.
- **`ncsyncd`** synchronise en continu, comme le client de bureau officiel sans sa
  fenêtre : il surveille les dossiers (inotify), apprend les changements distants par
  notify_push (ou en interrogeant le serveur), réessaie avec les mêmes délais, gère
  plusieurs comptes et dossiers, et tourne en service systemd utilisateur ou en un service
  système par utilisateur (`ncsyncd@alice`).
- **`ncsync account|folder|takeover|handback|status|pause|resume|sync-now`** le configurent
  et le pilotent.
- **`nc-client`** est le client de bureau : la fenêtre de réglages et l'icône de
  notification du client officiel (assistant de compte avec Login Flow v2, choix de ce qui
  est synchronisé, pages des dossiers, activité, notifications du serveur, conflits), qui
  fait tourner le moteur lui-même ou se branche sur un `ncsyncd` déjà lancé. Voir
  [Le client de bureau](#le-client-de-bureau--nc-client).

Le but est de **se comporter exactement comme le client officiel** : mêmes décisions de
découverte, de réconciliation et de propagation, même journal sur le disque
(`.sync_xxxxxxxxxxxx.db`), même format de configuration (`nextcloud.cfg`). La référence est
le tag **v34.0.5** de [nextcloud/desktop](https://github.com/nextcloud/desktop) (commit
`62ebad6043b1e7c8e319f41be25d41f5a2c733e5`). Comme le journal et la configuration sont ceux
du client officiel, un dossier peut passer du client officiel à `ncsyncd` et revenir
(**reprise / restitution**, `takeover` / `handback`) sans tout resynchroniser.

À quel point il est proche :

- **384 des 472 fonctions de test amont** des fichiers qui couvrent le code porté sont
  portées une à une, sous le même nom, et passent ; les 88 autres ne s'appliquent pas
  (interface graphique, Windows, macOS, mécanique interne de Qt), aucune n'est en attente.
  Toutes sont listées dans [docs/test-parity.md](docs/test-parity.md).
- **0 différence sur 19 scénarios** joués côte à côte avec le `nextcloudcmd` officiel
  v34.0.5 contre le même serveur (arborescences locales, arborescences du serveur et
  contenu de chaque table des journaux comparés après chaque étape), et dans l'aller-retour
  où les deux clients se relaient sur un même dossier et un même journal : après chaque
  reprise, l'autre client n'avait rien à faire (19/19). Détails à la fin de
  [docs/test-parity.md](docs/test-parity.md).
- Quand une bibliothèque Rust reconnue donne exactement le comportement amont, elle est
  utilisée plutôt qu'un portage (SQLite, HTTP, TLS, XML, empreintes...) : voir
  [docs/crates-vs-port.md](docs/crates-vs-port.md).

### Installation

**Binaires des versions publiées** : téléchargez l'archive de votre système et
`SHA256SUMS` sur la [page des versions](https://github.com/Le-Syl21/nextcloud-client-rs/releases) :

| système | archive |
|---|---|
| Debian 13, Ubuntu 24.04 et suivantes, x86_64 ou aarch64 : paquets, avec tout (`gui`) ou pour les serveurs (`cli`) | `nextcloud-client-rs-gui-linux-*.deb`, `nextcloud-client-rs-cli-linux-*.deb` |
| Fedora 40, openSUSE Tumbleweed et suivantes, x86_64 ou aarch64 : les mêmes paquets | `nextcloud-client-rs-gui-linux-*.rpm`, `nextcloud-client-rs-cli-linux-*.rpm` |
| Linux x86_64, aarch64 (glibc 2.39 ou plus récente : Debian 13, Ubuntu 24.04 et suivantes) : AppImage, ou archive avec les unités systemd | `nextcloud-client-rs-linux-*.AppImage`, `nextcloud-client-rs-linux-*.tar.gz` |
| Windows 10 et 11, x86_64 (signé) : installateur, ou archive portable | `nextcloud-client-rs-windows-x86_64-setup.exe`, `nextcloud-client-rs-windows-x86_64.zip` |
| macOS 11 ou plus récent, Apple silicon ou Intel (signé et notarisé) : image disque, ou archive | `nextcloud-client-rs-macos-*.dmg`, `nextcloud-client-rs-macos-*.tar.gz` |

Les AppImage et les images disque accompagnent les versions publiées après 0.1.0-beta.6,
les paquets .deb et .rpm celles après 0.1.0-rc.2.

Tous contiennent `ncsync` et `ncsyncd` (jusqu'à la 0.1.0-rc.3, les AppImage, les images
disque et les paquets `gui` n'avaient que le client de bureau).

**Paquets** : `gui` contient tout : le client de bureau (`nc-client`, son entrée de menu et
les emblèmes dans Nautilus, Nemo et Caja), `ncsync`, `ncsyncd` et les unités systemd ; `cli`
contient la même chose sans rien de graphique, pour les serveurs. Un seul des deux suffit :
`gui` prend la place de `cli`. Installez-le avec le gestionnaire de paquets du système, qui
amène les dépendances :

```sh
sudo apt install ./nextcloud-client-rs-gui-linux-x86_64.deb   # Debian, Ubuntu
sudo dnf install ./nextcloud-client-rs-gui-linux-x86_64.rpm   # Fedora
```

Les paquets n'activent aucun service : démarrez `ncsyncd` comme indiqué plus bas. Ils ne
sont pas encore dans un dépôt : pour mettre à jour, installez de la même façon les paquets
de la version suivante.

L'AppImage : rendez-la exécutable (`chmod +x`) et lancez-la pour le client de bureau ; son
entrée de démarrage automatique lance l'AppImage elle-même. Les outils en ligne de commande
sont dedans : mettez leur nom en premier
(`./nextcloud-client-rs-linux-x86_64.AppImage ncsync --help`), ou lancez-les par un lien
(`ln -s nextcloud-client-rs-linux-x86_64.AppImage ncsync`). Elle ne demande aucune
bibliothèque FUSE.

Sous Linux, vérifiez-les puis installez les programmes là où les unités systemd les
attendent :

```sh
sha256sum -c --ignore-missing SHA256SUMS
gh attestation verify nextcloud-client-rs-linux-x86_64.tar.gz -R Le-Syl21/nextcloud-client-rs   # facultatif : construit par la CI de ce dépôt
tar xzf nextcloud-client-rs-linux-x86_64.tar.gz
cd nextcloud-client-rs-linux-x86_64
sudo install -m755 ncsync ncsyncd nc-client /usr/bin/
# le client de bureau dans le menu des applications
sudo cp -r share/applications share/icons /usr/share/
```

Les unités du dossier `systemd/` lancent `/usr/bin/ncsyncd` ; si vous le placez ailleurs
(`/usr/local/bin`, `~/.cargo/bin`), modifiez leur `ExecStart=`.

Sous Windows, lancez l'installateur : il ne demande pas de droits d'administrateur,
installe pour l'utilisateur courant dans `%LOCALAPPDATA%\Programs\nc-client` avec un
raccourci dans le menu Démarrer, et « Applications installées » le désinstalle (votre
configuration et vos fichiers synchronisés sont gardés). Ou décompressez l'archive portable
où vous voulez et lancez `nc-client.exe`. Sous macOS, ouvrez l'image disque et faites
glisser `nc-client.app` dans `Applications`. Les outils en ligne de commande sont dans
l'application ; pour les appeler par leur nom dans le Terminal :

```sh
sudo mkdir -p /usr/local/bin
sudo ln -s /Applications/nc-client.app/Contents/MacOS/ncsync /Applications/nc-client.app/Contents/MacOS/ncsyncd /usr/local/bin/
```

**Depuis les sources** (Rust 1.89 ou plus récent ; SQLite est intégré, aucune bibliothèque
système n'est nécessaire) :

```sh
cargo install --locked --git https://github.com/Le-Syl21/nextcloud-client-rs ncsync ncsyncd nc-client
# ou, depuis un clone :
cargo build --release -p ncsync -p ncsyncd -p nc-client   # dans target/release/
```

### Le client de bureau : `nc-client`

`nc-client` reprend la fenêtre et l'icône de notification du client officiel, sur le même
moteur. Au premier lancement, il ouvre l'assistant de compte : l'adresse du serveur, puis
Login Flow v2 dans le navigateur (ou un mot de passe d'application), puis où et quoi
synchroniser. Ensuite il vit dans la zone de notification ; la fenêtre contient la vue
d'ensemble, une page par compte (dossiers avec leur progression et leur menu, choix de ce
qui est synchronisé, fichiers ignorés, réglages de connexion, connexion et déconnexion), la
page Activité (erreurs de synchronisation, conflits à résoudre, noms invalides à renommer,
notifications et activité du serveur), et les pages Général, Avancé et À propos. Il parle
anglais et français, suit le thème du système et peut démarrer avec la session.

- Si un `ncsyncd` tourne déjà pour la même configuration, `nc-client` s'y branche au lieu
  de lancer un second moteur : la fenêtre pilote alors le service (la déconnexion devient
  une pause, avec un « Se déconnecter… » explicite).
- `nc-client --background` démarre dans la zone de notification seulement ; un second
  lancement affiche la fenêtre.
- Notifications de bureau : erreurs et conflits en fin de synchronisation, nouveaux gros
  dossiers, notifications du serveur, quota à 80, 90 et 95 % (chacune se désactive).
- Avancé → Journaux écrit un journal dans un dossier temporaire, et « Créer une archive de
  débogage » réunit journaux, configuration et bases de synchronisation dans un zip pour un
  rapport de bogue.

### Synchronisation ponctuelle : `ncsync sync`

```sh
ncsync sync [OPTIONS] <dossier_local> <url_du_serveur>
```

Les options sont celles de `nextcloudcmd` (`-u`, `-p`, `-n`, `--non-interactive`,
`--exclude`, `--unsyncedfolders`, `--path`, `--trust`, `--httpproxy`,
`--max-sync-retries`, `-h` pour les fichiers cachés, `-s`, `--logdebug`...) ; voir
`ncsync sync --help`. Préférez un mot de passe d'application passé par `--password-file`
ou `NC_PASSWORD` (avec `--non-interactive`) à `-p`, visible des autres utilisateurs dans la
liste des processus. Ajouts : `--new-big-folder-size-limit`, `--confirm-external-storage`,
`--abort-on-mass-deletion` et `--max-deletions`, `--password-file`.

Le journal est le `.sync_xxxxxxxxxxxx.db` du client officiel, nommé de la même façon, dans
le dossier synchronisé.

#### Création de compte (`nextcloudcmd --userid`)

Avec `--userid`, `ncsync sync` fait ce que fait le mode de création de compte de
`nextcloudcmd` : au lieu de synchroniser, il ajoute un compte (et un dossier) à la
configuration de `ncsyncd` :

```sh
ncsync sync --userid alice --serverurl https://cloud.example.com --apppassword "$APP_PASSWORD" \
    [--localdirpath ~/Nextcloud] [--remotedirpath /Photos] [--isvfsenabled 0] [--confdir DIR]
```

* le mot de passe d'application est vérifié auprès du serveur (`ocs/v1.php/cloud/user`,
  puis un PROPFIND) avant toute écriture : en cas d'échec rien n'est enregistré et le code
  de sortie est 1 ;
* le compte va dans `~/.config/ncsyncd/ncsyncd.cfg` (`DIR/ncsyncd.cfg` avec
  `--confdir DIR`), le mot de passe dans le trousseau ou dans un fichier, comme avec
  `ncsync account add` (`--password-file FICHIER` le lit dans un fichier plutôt que sur la
  ligne de commande) ;
* le dossier est `--localdirpath` (par défaut `~/Nextcloud`, rendu unique), qui doit être
  absent ou vide, synchronisé avec `--remotedirpath` (par défaut `/`) ;
* sans `--apppassword`, la connexion se fait par **Login Flow v2** dans le terminal : le
  lien (identifiant prérempli) et son QR code s'affichent, et la création continue une fois
  l'accès accordé dans un navigateur ; avec `--non-interactive`, un mot de passe
  d'application est exigé (sortie 255, rien n'est écrit). C'est un écart avec l'amont, voir
  [Écarts avec l'amont](#écarts-avec-lamont) ;
* `--isvfsenabled 1` crée le dossier en fichiers virtuels avec une racine « en ligne
  uniquement » : fichiers virtuels Windows (`wincfapi`) sous Windows, mode suffixe
  ailleurs ;
* une ligne de commande ou une création refusée (`--userid`/`--serverurl` manquant, compte
  existant, dossier local non vide) sort avec 255, comme le `return -1` de `nextcloudcmd` ;
* `--trust` et `--httpproxy` s'appliquent aussi à la création (chaque requête, y compris
  l'attente du Login Flow v2), contrairement à l'amont.

`--confdir DIR` vaut aussi pour la synchronisation : la base des rapports d'état du client
(voir plus bas) y est rangée.

### Monter sans synchroniser : `ncsync mount` (aperçu)

Absent du client officiel : `ncsync mount` affiche un dossier distant d'un compte configuré
comme un dossier local, sans le copier. Les fichiers sont téléchargés quand on les lit (dans
un cache de taille limitée) et envoyés quand un fichier modifié est fermé, le tout par
WebDAV : le serveur voit chaque changement tout de suite (pas de `occ files:scan`, les
versions et les partages continuent de marcher). Avec `notify_push` sur le serveur, les
changements faits ailleurs apparaissent en moins d'une seconde.

```
ncsync mount ~/photos-nextcloud --remote /Photos [--account ID] [--read-only]
             [--cache-size 5G] [--cache-dir DOSSIER] [--dir-cache-ttl 10s] [--allow-other]
```

Il tourne jusqu'à Ctrl-C (les modifications pas encore envoyées partent d'abord) ou
`fusermount3 -u`. Une modification faite pendant que le fichier changeait sur le serveur est
enregistrée comme copie de conflit à côté ; la version du serveur n'est jamais écrasée.
Il faut FUSE (`fusermount3`) sous Linux.

Sous Windows il faut [WinFsp](https://winfsp.dev/rel/) (ncsync démarre sans) : l'installeur le
propose comme composant facultatif « Montage de lecteur », la seule partie qui demande les
droits administrateur, car WinFsp est un pilote pour tout l'ordinateur. Contrairement aux
fichiers virtuels, un montage ne garde aucune copie sur le disque local hors de son cache de
taille limitée. Le point de
montage est une lettre de lecteur libre ou un dossier qui n'existe pas encore :
`ncsync mount N: --remote /Photos`. Les noms y ignorent la casse, comme les programmes
Windows s'y attendent (le nom exact l'emporte quand le serveur a deux noms qui ne diffèrent
que par la casse). Les noms que Windows refuse (`a:b`, `quoi?`, `CON`, un point final)
s'affichent avec des caractères ressemblants (`a：b`, `quoi？`, comme rclone) et gardent leur
vrai nom sur le serveur. Ctrl-C, Ctrl-Pause, la fermeture de la console ou la déconnexion
de la session envoient ce qui reste, puis démontent.

Sous macOS il faut macOS 27 ou plus récent, et rien d'autre : le dossier est monté par le client
de fichiers réseau du système, sans macFUSE. La première fois qu'un programme ouvre le dossier,
macOS peut demander s'il a le droit d'accéder aux fichiers d'un volume de réseau. Un tel volume
n'a pas de Corbeille : ce qu'on y supprime va dans celle du serveur. Les fichiers `.DS_Store` et
les attributs étendus (tags du Finder) restent sur le Mac et durent jusqu'au démontage. Détails
dans [docs/mount-plan.md](docs/mount-plan.md).

### Le service : `ncsyncd`

`ncsyncd` synchronise en continu tous les dossiers de sa configuration, comme le client de
bureau officiel sans son interface :

* les changements locaux sont vus par inotify (plus un parcours local complet toutes les
  heures, comme l'amont) ; les changements distants par notify_push (« Client Push ») quand
  le serveur l'a, sinon en vérifiant l'etag distant toutes les 30 s ;
* un seul dossier se synchronise à la fois, les échecs sont réessayés avec les délais de
  l'amont, et chaque dossier est de toute façon entièrement resynchronisé toutes les 2 h ;
* le fichier de configuration a le format du `nextcloud.cfg` du client officiel (mêmes
  groupes et clés), ce qui permet de passer un dossier d'un client à l'autre sans perdre son
  journal (`ncsync takeover` / `ncsync handback`) ;
* un dossier que la configuration du client officiel liste aussi n'est jamais synchronisé
  (ne faites jamais tourner les deux clients sur un même dossier) : reprenez-le d'abord ;
* les dossiers en fichiers virtuels en mode suffixe (`virtualFilesMode=suffix`, une option
  expérimentale du client officiel sous Linux et macOS) sont synchronisés comme le fait le
  client officiel, de même que ceux du mode Windows (`wincfapi`, sous Windows seulement) ;
* quand le serveur gère le verrouillage de fichiers (l'application `files_lock`), un
  document ouvert dans une suite bureautique (fichiers de verrou `.~lock.*#` et `~$*` de
  LibreOffice/Office, verrous d'AutoCAD, d'Adobe InDesign/InCopy/Premiere et d'Affinity) est
  verrouillé sur le serveur tant que son fichier de verrou existe, puis déverrouillé quand
  l'application le supprime ; un fichier verrouillé par quelqu'un d'autre passe en lecture
  seule en local ;
* une requête refusée pour ses identifiants (HTTP 401) déconnecte le compte, comme le
  client officiel, et demande au serveur si cet appareil doit être effacé
  (`index.php/core/wipe/check`). Si l'administrateur du serveur a demandé un **effacement à
  distance**, tous les dossiers du compte sont supprimés, fichiers locaux compris, le compte
  et son mot de passe enregistré sont retirés, et le serveur en est informé
  (`index.php/core/wipe/success`). Sinon, le compte reste déconnecté jusqu'à ce que de
  nouveaux identifiants soient fournis (`ncsync account add`, que le service en marche
  prend en compte) ;
* quand le serveur active les diagnostics `security_guard`, le nombre de certains échecs de
  synchronisation (conflits, erreurs du serveur, virus détectés) lui est envoyé une fois par
  jour, comme le fait le client officiel ; ils sont conservés en attendant dans
  `.userdata_<hash>.db`, à côté de la configuration.

#### Mise en place (service utilisateur)

```sh
ncsync account add https://cloud.example.com          # Login Flow v2 : ouvrez le lien (ou scannez le QR code)
ncsync account add https://cloud.example.com -u alice --app-password-file ~/app-password   # ou un mot de passe d'application
ncsync folder add ~/Nextcloud                         # --remote /Photos pour un sous-dossier ; --account ID
ncsync folder list
install -Dm644 contrib/systemd/ncsyncd.service ~/.config/systemd/user/ncsyncd.service
systemctl --user daemon-reload && systemctl --user enable --now ncsyncd
loginctl enable-linger "$USER"                        # continuer à synchroniser une fois déconnecté
```

(Dans une archive publiée, les unités sont dans `systemd/` et non `contrib/systemd/`.)

La configuration est `~/.config/ncsyncd/ncsyncd.cfg` ; le mot de passe d'application va
dans le Secret Service (service `ncsyncd`, clé `<identifiant>:<url>/:<id du compte>`, la
disposition des clés du client officiel), ou, en l'absence de trousseau (un serveur sans
écran), dans `~/.local/state/ncsyncd/credentials/ncsyncd-<id>` (droits 0600), indiqué par la
clé `ncsyncd_passwordFile` du compte.

Une configuration créée par ces commandes ressemble à ceci (toute clé du `nextcloud.cfg`
officiel est comprise, par exemple `[Nextcloud] remotePollInterval`, `forceSyncInterval`,
`fullLocalDiscoveryInterval`, `newBigFolderSizeLimit`, `moveToTrash`, les limites de débit
par compte) :

```ini
[Accounts]
version=13
0\version=13
0\url=https://cloud.example.com
0\authType=webflow
0\webflow_user=alice
0\dav_user=alice
0\networkUploadLimitSetting=1
0\networkUploadLimit=500
0\Folders\1\localPath=/home/alice/Nextcloud/
0\Folders\1\journalPath=.sync_cf3fcd105d51.db
0\Folders\1\targetPath=/
0\Folders\1\paused=false
0\Folders\1\ignoreHiddenFiles=false
0\Folders\1\virtualFilesMode=off
0\Folders\1\version=2

[Nextcloud]
remotePollInterval=30000
```

(`networkUploadLimitSetting=1` avec `networkUploadLimit=500` : 500 Ko/s.)

Les commandes `ncsync` qui modifient la configuration (`account add|remove`,
`folder add|remove`, `takeover`, `handback`) demandent au service en marche de la relire, et
le disent (`The running ncsyncd picked up the change.`) ; sans service, elles modifient
seulement le fichier. Après une modification à la main (de préférence service arrêté : il
écrit aussi le fichier), `systemctl --user reload ncsyncd` (SIGHUP) fait de même : les
nouveaux comptes et dossiers sont ajoutés, ceux qui ont disparu s'arrêtent (une
synchronisation en cours est d'abord interrompue, leurs journaux sont gardés), et les
identifiants sont relus. Les réglages généraux (le groupe `[Nextcloud]`) et le proxy d'un
compte demandent `systemctl --user restart ncsyncd`.

Pour retirer un compte :

```sh
ncsync account remove 0          # refusé tant que des dossiers l'utilisent
ncsync account remove 0 --force  # retire aussi ses dossiers (leurs fichiers sont gardés)
```

Comme « Supprimer le compte » du client officiel, son mot de passe d'application est
révoqué sur le serveur (`DELETE ocs/v2.php/core/apppassword`, un avertissement en cas
d'échec) et oublié : l'entrée du trousseau du service `ncsyncd` et le fichier de mot de
passe écrit par `ncsync` sont supprimés. Rien du client officiel (service de trousseau
`Nextcloud`) n'est touché, et le mot de passe d'application est gardé sur le serveur quand
le client officiel a le même compte (une reprise copie son mot de passe). Un fichier de mot
de passe à vous et les identifiants systemd restent en place, et sont nommés. Un compte
auquel appartient un dossier repris demande d'abord `ncsync handback`, ou `--force` (le
dossier est alors abandonné et son journal gardé, comme avec
`ncsync folder remove --force`).

#### Choisir ce qui est synchronisé

Comme « Choisir ce qu'il faut synchroniser » du client officiel, des sous-dossiers distants
d'un dossier peuvent être laissés de côté :

```sh
ncsync folder exclude 1 Photos/2019 Videos   # chemins relatifs au chemin distant du dossier,
                                             # ou chemins locaux dans le dossier
ncsync folder excluded 1                     # les sous-dossiers exclus (--json)
ncsync folder include 1 Photos/2019          # le synchroniser de nouveau
```

La liste est la liste noire de synchronisation sélective du journal du dossier, comme dans
l'amont. La synchronisation suivante (lancée aussitôt par un service en marche) supprime
les copies locales des dossiers nouvellement exclus, sauf les fichiers modifiés en local
depuis la dernière synchronisation, qui sont gardés et ignorés ; rien n'est supprimé sur le
serveur. Un dossier réinclus est téléchargé de nouveau. Quand le service tourne, le
changement passe par lui (il garde le journal ouvert) ; sinon `ncsync` modifie le journal
lui-même et le prochain démarrage du service synchronise. Un sous-dossier d'un dossier
exclu ne peut pas être réinclus seul : réincluez le parent, puis excluez les autres
sous-dossiers.

#### Mise en place (service système, un par utilisateur)

Le modèle `ncsyncd@.service` lance un service par utilisateur, sous cet utilisateur
(`User=%i`, jamais root) : `ncsyncd@alice` tourne sous `alice`, avec sa configuration et
son état dans `/var/lib/ncsyncd/alice/` (appartenant à `alice`). Il n'a besoin ni d'une
session ouverte ni d'un trousseau. Mise en place, en root :

```sh
install -Dm644 contrib/systemd/ncsyncd@.service /etc/systemd/system/ncsyncd@.service
ncsync account add https://cloud.example.com -u alice --app-password-file /root/app-password --instance alice
ncsync folder add /srv/data --remote /Server --instance alice
systemctl daemon-reload && systemctl enable --now ncsyncd@alice
```

Les dossiers synchronisés doivent appartenir à l'utilisateur (`folder add` lui donne le
dossier qu'il crée ; tout ce que `ncsync ... --instance alice` écrit dans
`/var/lib/ncsyncd/alice/` est aussi donné à `alice`).

Pour un service système, le mot de passe d'application n'est jamais mis dans un trousseau.
Il est lu, dans cet ordre, dans l'identifiant systemd `ncsyncd-<utilisateur>-<id du compte>`
(`$CREDENTIALS_DIRECTORY`), puis dans le `ncsyncd_passwordFile` du compte
(`account add --instance alice` écrit `/var/lib/ncsyncd/alice/credentials/ncsyncd-<id>`,
droits 0600). L'unité importe les identifiants de l'utilisateur depuis le magasin
d'identifiants de systemd (`ImportCredential=ncsyncd-%i-*`, systemd 254 ou plus récent) :
avec un identifiant chiffré par `systemd-creds`, le fichier de mot de passe devient
inutile :

```sh
systemd-creds encrypt --name=ncsyncd-alice-0 /root/app-password /etc/credstore.encrypted/ncsyncd-alice-0
# puis retirez la clé ncsyncd_passwordFile du compte, et le fichier
systemctl restart ncsyncd@alice
```

Le nom d'utilisateur fait partie du nom de l'identifiant pour séparer les utilisateurs :
`ImportCredential=ncsyncd-%i-*` fait que systemd ne remet à `ncsyncd@alice` que les
identifiants dont le nom commence par `ncsyncd-alice-` ; le service d'un utilisateur ne
reçoit donc jamais les mots de passe d'un autre, bien qu'ils soient tous dans le même
magasin. L'id du compte désigne ensuite le compte dans la configuration de l'utilisateur.

#### Le piloter

```sh
ncsync status                   # comptes et dossiers (--json pour la réponse JSON du service)
ncsync pause [ALIAS|CHEMIN]     # tous les dossiers sans argument
ncsync resume [ALIAS|CHEMIN]
ncsync sync-now [ALIAS|CHEMIN]  # comme « Synchroniser maintenant » de l'icône de notification
ncsync status --instance alice  # un service système (en root ou en alice)
ncsync events                   # les événements du service au fil de l'eau, un objet JSON par ligne
```

La même socket porte ce dont une interface graphique a besoin pour piloter un service en
marche : ajout et retrait de comptes (aussi par Login Flow v2) et de dossiers, connexion et
déconnexion, limites de bande passante, et le flux d'événements qu'affiche `ncsync events`.

Un seul programme à la fois utilise un fichier de configuration : `ncsyncd` prend un verrou
exclusif (`instance-<hash>.lock` dans son dossier d'état, `<hash>` désignant le fichier de
configuration) avant de le lire, si bien qu'un second `ncsyncd` sur le même fichier est
refusé, avec le pid du premier. Le système libère le verrou à la fin du processus, même
après un plantage. La socket de contrôle porte le même nom :
`$XDG_RUNTIME_DIR/ncsyncd/<hash>.sock` (utilisateur) ou
`/run/ncsyncd/<utilisateur>/<hash>.sock` (système), droits 0600 ; `ncsync` la retrouve à
partir de la configuration (`--config`, `--instance`) ou prend `--socket`. Le service signale à
systemd `READY`, un `STATUS` d'une ligne et le chien de garde (`Type=notify`,
`WatchdogSec=120`) ; le chien de garde est nourri par la boucle d'événements elle-même, si
bien qu'une boucle bloquée fait redémarrer le service.

#### Reprendre un dossier au client officiel

Avec le client officiel **arrêté** (il réécrit sa configuration en quittant) :

```sh
ncsync takeover ~/Nextcloud   # ou l'alias du dossier dans le client officiel
ncsync handback 1             # le rend, en restaurant son entrée d'origine
```

`takeover` copie le compte (avec son mot de passe d'application, lu dans l'entrée du
trousseau du client officiel quand c'est possible, sinon par Login Flow v2 ou
`--app-password-file`) et l'entrée du dossier, en gardant le chemin local et le journal, et
retire le dossier de la configuration officielle (une copie du fichier officiel est gardée
sous `nextcloud.cfg.ncsyncd-bak`). Les deux commandes refusent de s'exécuter tant que le
client officiel tourne. Les dossiers en fichiers virtuels sont repris tels quels, sans rien
télécharger : pour un dossier en fichiers virtuels Windows (le réglage par défaut du client
officiel sous Windows), `takeover` met aussi de côté l'inscription du client officiel auprès
de l'Explorateur (la clé `SyncRootManager`) et le dossier est inscrit sous le nom
`nc-client` à son démarrage ; `handback` remet la clé officielle. Fichiers virtuels,
épinglages (« Toujours conserver sur cet appareil », « Libérer de l'espace ») et journal
sont conservés dans les deux sens.

### Écarts avec l'amont

Différences de comportement voulues avec le client officiel v34.0.5 :

* **Débordement de la file inotify.** Quand la file inotify du noyau déborde
  (`IN_Q_OVERFLOW`), des événements sont perdus. Le surveillant de dossiers Linux de l'amont
  ignore cet événement : les changements faits entre-temps attendent le prochain parcours
  local complet (une heure par défaut). `ncsyncd` considère le débordement comme des
  changements perdus : la synchronisation suivante fait un parcours local complet, et elle
  est lancée tout de suite.
* **Création de compte sans mot de passe d'application.** `nextcloudcmd --userid ...
  --serverurl ...` sans `--apppassword` enregistre le compte sans identifiants, pour que
  l'interface du client de bureau demande la connexion plus tard. Une ligne de commande n'a
  pas de « plus tard », et un compte sans identifiants serait seulement déconnecté par
  `ncsyncd` ; `ncsync sync --userid ...` se connecte donc tout de suite par Login Flow v2
  (lien et QR code dans le terminal), et avec `--non-interactive` refuse la création
  (sortie 255) en demandant un mot de passe d'application.
* **`--trust` en création de compte.** L'amont lit `--trust` mais ne l'applique pas à la
  création du compte : un serveur à certificat auto-signé ne peut pas être configuré en
  ligne de commande. `ncsync` l'applique à chaque requête de la création.
* **`--httpproxy` en création de compte.** L'amont lit `--httpproxy` mais ne l'applique pas
  à la création du compte ; `ncsync` fait passer par lui chaque requête de la création
  (`status.php`, Login Flow v2 et son attente, `ocs/v1.php/cloud/user`, le PROPFIND).
* **Retrait d'un compte qui a des dossiers.** « Supprimer le compte » du client officiel
  retire ses dossiers avec lui ; `ncsync account remove` refuse tant que des dossiers
  utilisent le compte, et ne les retire qu'avec `--force`. Son mot de passe d'application
  n'est pas révoqué sur le serveur quand le client officiel a le même compte, puisqu'une
  reprise le partage entre les deux clients.
* **Retrait d'un dossier en cours de synchronisation.** L'amont efface tout de suite le
  journal d'un dossier retiré (son moteur s'interrompt de façon synchrone) ; `ncsyncd`
  interrompt la synchronisation et efface le journal au retour du moteur, pour que la
  synchronisation interrompue ne puisse pas écrire dans un journal supprimé.

### Limites

- **Linux d'abord.** Le moteur se compile et est testé en CI sous Windows et macOS aussi
  (`docs/gui-plan.md`, phases P1 à P3) et des archives Windows et macOS sont publiées, mais
  Linux est le seul système entièrement porté et utilisé au quotidien. Sous
  Windows, le surveillant de dossiers (`ReadDirectoryChangesW`), la reprise via le
  gestionnaire d'identifiants, les chemins longs, les attributs de fichiers et la détection
  de verrous, la gestion des conflits de casse et les ACL de dossiers sont portés ; le
  surveillant de verrous ne l'est pas. macOS est **expérimental** : compilé et testé uniquement en CI sur les machines macOS de
  GitHub, jamais validé à la main sur un vrai Mac (fenêtre, icône de barre de menus, invite
  du Trousseau, reprise depuis l'application officielle sandboxée), son surveillant de
  dossiers (FSEvents) n'est exercé que par la CI.
- **Pas de chiffrement de bout en bout.** Les dossiers chiffrés sont ignorés, comme le fait
  le client officiel quand le chiffrement de bout en bout n'est pas configuré.
- **Assistant.** Avec l'app Assistant du serveur : discuter avec lui ou lancer ses tâches
  de texte, depuis la page du compte.
- **Import depuis le client officiel.** Au premier lancement, les dossiers du client
  officiel peuvent être importés avec leurs comptes ; leur synchronisation reprend là où
  elle s'était arrêtée.
- **Talk.** Répondre à un message depuis la liste d'activité ; un appel entrant sonne dans
  une petite fenêtre (répondre dans le navigateur, ou refuser).
- **Mises à jour.** Le client consulte les publications GitHub du projet (page Infos :
  canal, vérification automatique, vérifier maintenant) et annonce une version plus récente
  avec sa page de téléchargement ; il ne la télécharge ni ne l'installe.
- **GNOME Fichiers.** Les dossiers synchronisés apparaissent dans le panneau latéral avec
  leur état et un menu (libcloudproviders) une fois
  `share/cloud-providers/io.github.le_syl21.nc_client.ini` de l'archive copié dans
  `/usr/share/cloud-providers/` (impossible depuis l'AppImage).
- **Volet de navigation de l'Explorateur.** Sous Windows, chaque dossier synchronisé a son
  entrée dans le volet de navigation, comme avec le client officiel (une option des
  réglages avancés).
- **Fichiers virtuels.** Sous Windows, l'intégration à l'Explorateur (`wincfapi`, Cloud
  Files API) : un fichier non téléchargé se télécharge à l'ouverture, et « Toujours
  conserver sur cet appareil » et « Libérer de l'espace » fonctionnent ; les extensions
  du shell (`nc_shellext.dll`, installée à côté de `nc-client.exe`) affichent les états
  verrouillé et partagé dans la colonne « Statut » et les miniatures du serveur pour les
  fichiers absents du disque. Ailleurs, le mode
  suffixe : un fichier non téléchargé est un fichier `nom.nextcloud` d'un octet, comme dans
  le mode suffixe expérimental du client officiel :
  `ncsync folder add --virtual-files`, `ncsync folder vfs D on|off`,
  `ncsync availability CHEMIN [--always-local|--online-only]` et
  `ncsync hydrate FICHIER.nextcloud [--open]` ; dans `nc-client`, les entrées du menu du
  dossier (« Disponibilité », « Activer/Désactiver la prise en charge des fichiers
  virtuels ») et la case de l'assistant apparaissent avec `showExperimentalOptions=true`,
  comme en amont, et ouvrir un fichier `.nextcloud` le télécharge puis l'ouvre. Sous
  Windows, la case de l'assistant de dossier apparaît par défaut, comme en amont, et elle
  est grisée pour la racine d'un lecteur ; l'assistant de compte propose « Fichiers
  virtuels » en premier et le sélectionne (`docs/vfs-plan.md`).
- **L'intégration au gestionnaire de fichiers** sous Linux s'installe à la main : pour
  Nautilus (Fichiers de GNOME), Nemo et Caja, `file-manager/install.sh` de l'archive Linux
  (emblèmes de statut et menu « nc-client » : options de partage, lien interne,
  disponibilité) ; pour Dolphin, le greffon de `contrib/linux/dolphin` à compiler avec KDE
  Frameworks. Rien sous macOS. Sous Windows et macOS, la fenêtre de partage s'ouvre
  seulement depuis une activité de fichier (pas de « Partager » dans l'Explorateur ni le
  Finder). La mise à jour vérifie seulement et renvoie vers la version publiée (pas de
  téléchargement ni d'installation). La recherche sur le serveur est une page « Recherche » de la fenêtre
  (l'icône de notification est un menu, sans le champ de recherche de la fenêtre de
  l'icône du client officiel) ; le statut se règle depuis la page du compte, et les émojis
  s'affichent en carrés (pas de police d'émojis). Le client de bureau
  a la fenêtre, l'assistant et l'icône du client officiel, mais il a été testé sous Linux
  (session de bureau, conteneurs avec une zone de notification et un serveur de
  notifications de test) bien plus que sous Windows et macOS.
- **L'envoi groupé (bulk upload) est désactivé**, comme dans la v34.0.5 qui le désactive :
  il est porté (un seul `POST /remote.php/dav/bulk` pour beaucoup de petits fichiers) mais
  pas proposé.
- **Pas encore vérifié sur un vrai poste de travail** (tout ce qui suit est couvert par des
  tests et des conteneurs, pas par un usage quotidien) :
  - l'enregistrement et la lecture des mots de passe dans un vrai trousseau Secret Service
    (GNOME Keyring, KWallet) ;
  - la lecture du mot de passe du client officiel dans son entrée de trousseau
    (QtKeychain) pendant `ncsync takeover` ; si elle échoue, Login Flow v2 ou
    `--app-password-file` prend le relais ;
  - un fonctionnement prolongé sous un vrai systemd (service utilisateur avec linger,
    `ncsyncd@` avec `ImportCredential=` et `systemd-creds`).
- **Bêta.** La version est en `0.x` : la ligne de commande et les fichiers de
  `~/.config/ncsyncd` peuvent encore changer. Gardez une autre copie de ce qui compte, et
  signalez ce que vous trouvez (voir [Aide et retours](#aide-et-retours)).

### Compiler et tester

```sh
cargo build --release -p ncsync -p ncsyncd -p nc-client
cargo test --workspace
tools/itest/run.sh          # ncsync sync de bout en bout contre un conteneur Nextcloud jetable (Docker)
tools/itest/run-daemon.sh   # ncsyncd de bout en bout, avec redis et notify_push
tools/itest/run.sh --down
tools/guitest/run.sh        # nc-client dans un conteneur : icône, branchement, parcours de l'assistant (egui-mcp)
```

La pile d'intégration est un projet compose à part (`ncrs-itest`, port 18080 sur
l'interface locale) et ne touche jamais aux autres conteneurs. Les dossiers de travail sont
par défaut `~/.cache/ncrs-itest*` (premier argument des scripts).

Le banc côte à côte fait passer le `nextcloudcmd` officiel du tag de référence et `ncsync`
par les mêmes scénarios contre le serveur de test (chacun avec son utilisateur), et compare
après chaque étape les arborescences locales, celles du serveur et le contenu normalisé des
journaux ; `--roundtrip` fait se relayer les deux clients sur un même dossier et un même
journal (une reprise et une restitution à chaque étape) et vérifie que l'autre client n'a
alors rien à faire :

```sh
tools/bench/build-oracle.sh          # une fois : nextcloudcmd v34.0.5 dans l'image de CI amont (Docker)
docker compose -f tools/itest/compose.yml -p ncrs-itest up -d
tools/bench/bench.py                 # côte à côte
tools/bench/bench.py --roundtrip     # un seul dossier, clients en alternance
```

L'oracle est rangé dans `~/.cache/ncrs-oracle/nccmd-34.0.5` (`build-oracle.sh DIR`, ou
`NCRS_ORACLE` pour le banc), le travail du banc dans `~/.cache/ncrs-bench`
(`NCRS_BENCH_WORK`).

L'organisation des crates est décrite dans le tableau de la partie anglaise
([Building and testing](#building-and-testing)).

### Aide et retours

- Projet : <https://github.com/Le-Syl21/nextcloud-client-rs> (les tickets sont bienvenus)
- Discord : <https://discord.gg/BbmDMkUjdC>

Signalez les problèmes ici, pas à Nextcloud : les développeurs du client officiel ne
prennent pas en charge ce portage.

### Licence

**GPL-2.0-or-later** (voir [LICENSE](LICENSE)), comme le client amont, et chaque crate la
déclare (`nc-testutils`, jamais publié, est en CC0-1.0 comme le `test/` amont). Chaque
fichier porté garde les lignes de copyright et l'en-tête SPDX du fichier amont dont il est
issu : LGPL-2.1-or-later pour la plupart des fichiers de `src/common` et `src/csync`
(distribuables sous GPL, d'où la GPL-2.0-or-later pour l'ensemble), GPL-2.0-or-later pour
ceux de `src/libsync`, `src/gui` et `src/cmd`, CC0-1.0 pour les tests (sauf les quelques
fichiers de test amont sous une autre licence, dont les portages la gardent). Le détail est
dans la partie anglaise ; le projet suit [REUSE](https://reuse.software/) : voir
`REUSE.toml` et `LICENSES/`.

### Remerciements

Ceci est un portage : la conception, les choix et les tests sont ceux du
[client de bureau Nextcloud](https://github.com/nextcloud/desktop), par Nextcloud GmbH et
les contributeurs de Nextcloud, lui-même issu du client ownCloud d'ownCloud GmbH et de ses
contributeurs, et de csync. Leurs lignes de copyright sont conservées dans chaque fichier
porté. Merci à eux ; les bogues d'ici sont ceux du portage.

Sous Windows, `ncsync mount` utilise WinFsp - Windows File System Proxy, Copyright (C) Bill
Zissimopoulos ([github.com/winfsp/winfsp](https://github.com/winfsp/winfsp)), dont
l'installeur est fourni sans modification selon l'exception FLOSS de sa licence.

« Nextcloud » est une marque de Nextcloud GmbH. nextcloud-client-rs est un projet
indépendant, ni affilié à Nextcloud GmbH ni approuvé par elle.
