# WP-R17: a Flatpak of rumble (STEP 10.1)

**Status: done** (2026-12-22, see `STEP_10.1_flatpak.md`). Accepted by the owner on 2026-12-22: D-1 to D-4 and D-6 as recommended; D-5 as recommended, but starting from **1.0.0**, because rumble
is stable enough.

The first part of STEP 10. The result is a file that installs rumble on any Linux desktop with Flatpak, with its name and icon in the
menu, separated from the rest of the system.

**Sources.** Read on 2026-12-22: Flathub's requirements (`flathub-infra/documentation`), the recipes of `freedesktop-sdk` 25.08 and
26.08, Flathub's Rust extension, gpui 0.3.0 for Linux, and the table "What a sandbox (Flatpak) changes" in
`reviews/2026-12_beautifulrust_review.md`. Nothing was built or run in a sandbox yet.

## 1. How it is today

- Test builds are archives with the bare program: no menu entry, no icon, and system packages to install by hand.
- There is no icon of rumble. The version has always been 0.1.0, and there are no tags.
- The windows do not carry the application's id, so a desktop cannot connect them to a menu entry.

## 2. What is added

- `packaging/linux/`: the menu entry, the AppStream description, the icon, all named `me.nico9889.rumble`.
- `packaging/flatpak/`: the recipe and the list of sources, generated from `Cargo.lock` with `flatpak-cargo-generator` (the build has no
  network, and `librumble` and `sonora` come from git).
- `scripts/build-flatpak.sh`: builds and makes one installable file, here or on Fedora.
- In rumble: the application's id on every window. No other change is foreseen, except what the checks find.

**Base:** `org.freedesktop.Platform` 26.08. It brings ALSA with the PulseAudio plugin as its default device, which is what rumble's
audio needs on PipeWire too. The Rust extension for it has 1.100.1.

## 3. What rumble may reach

| Permission | Why |
| --- | --- |
| Network | Mumble servers. |
| Wayland and X11 | The windows. X11 also on Wayland, because copying an image goes through it (`arboard`). |
| Graphics card | gpui draws with it. |
| PulseAudio socket | Microphone and loudspeakers. |
| `org.freedesktop.secrets` | The optional Keychain. |
| `Rumble` in the Documents folder | Recordings (STEP 13). Any other folder comes from the file dialog. |
| `org.freedesktop.Notifications` | gpui sends notifications there, not through the portal. |

No access to the user's files. Opening, saving and exporting go through the system's file dialog, which gives access to the chosen
file only.

## 4. What changes for the user

- Settings and identities are in `~/.var/app/me.nico9889.rumble`, so an existing installation is not found: D-2.
- The certificate backup of the official client in Documents is not found by itself: D-3.
- A private certificate authority installed in the system is unknown inside: rumble asks about the certificate, as for a self-signed one.
- Files dropped on the window or pasted as paths may not be readable. To be tried; if so, the message must say what to do.

## 5. Order of work

1. Icon, menu entry, description, id on the windows. Checked with `desktop-file-validate` and `appstreamcli`.
2. Recipe, sources, script; first build in the cloud. This needs `dl.flathub.org` among the allowed hosts of the environment.
3. Checks inside the sandbox: a call, device names, a device unplugged, Keychain, notification, exporting an identity, copying and
   dropping an image, the themes folder.
4. The move from the existing installation (D-2), a build for the owner, STEP log.

**For the owner, on Fedora:** installing, the menu entry and icon, the microphone, a notification and its click, the move of the settings.

**Risks.** The first build may ask for tools the base lacks (`clang` for `sonora`). The cloud may refuse a sandbox inside its own; then
the checks of point 3 move to Fedora.

## 6. Decisions for the owner

**D-1. How it is distributed.** Flathub needs public sources, and the repository of rumble is private. Flathub also refuses recipes
written with AI, wants the submission opened by a person, and asks to declare which code is written with AI, which its reviewers may
refuse.
1. **(recommended)** A `.flatpak` file, sent as the builds are now. Updating means installing the next file. Nothing has to be public,
   and a repository or Flathub remain possible later.
2. A repository of our own, from which the desktop updates rumble by itself. It needs a public web space and a signing key to keep safe.
3. Flathub. The owner makes the repository public, writes the recipe and opens the submission; it may be refused.

**D-2. The existing installation.**
1. **(recommended)** A script, run once, copies settings, identities and accepted certificates into the new folder and corrects the
   path of the active identity. The old folder stays as it is. rumble gets no permission for it. It is enough while there are few testers.
2. rumble does it by itself at the first start. Easier for many users, but it needs lasting permission to read the two old folders,
   and code that will be of no use later.
3. Nothing: one starts anew and imports the identity from its file.

**D-3. The official client's certificate backup,** which rumble looks for in Documents.
1. **(recommended)** No permission: in the Flatpak one uses "Import from file".
2. Permission to read the whole Documents folder, so that it is found by itself.

**D-4. The icon.** It must not resemble the official one of Mumble.
1. **(recommended)** Three sketches are prepared and the owner chooses.
2. The owner provides it.

**D-5. The version number.**
1. **(recommended; the owner chose 1.0.0 as the first number)** The first Flatpak is 0.1.0, with a tag. From there it follows from the commits: a new feature raises the second
   number, a correction the third. Test builds between two versions are marked "-dev".
2. Chosen by hand each time.

**D-6. System tray,** put off to this STEP in `WP-R15`.
1. **(recommended)** A work package of its own after the Flatpak. gpui 0.3.0 still has none, and GNOME, Fedora's default desktop,
   shows no such icons without an extension.
2. In this one, on Linux only, with the new dependency `ksni` and one more permission: mute, deafen and quit. It cannot hide the window.

## 7. Not included

Windows and macOS packages, the system tray (D-6), automatic updates (D-1), builds on GitHub.
