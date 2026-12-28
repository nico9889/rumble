# Rumble

> [!WARNING]
> **AI-written code.** This client is "vibe-coded": its code, tests and documentation were written almost entirely by
> AI coding agents (Claude Code). A human maintainer set the goals, took the design decisions and tried the builds; the
> plans, reviews and work logs are in `planning/`. No independent human expert has audited the code, the handling of
> certificates, passwords and encryption included.
>
> Use it at your own risk: it is provided "as is", without warranty of any kind (see the [license](LICENSE)).

Rumble is a desktop client for [Mumble](https://www.mumble.info) voice chat servers, written in Rust. It exists to test
[librumble](https://github.com/Mello-Bot/librumble), a Rust implementation of the Mumble protocol, in a real application.

It is developed and tried on Linux. On Windows it starts, but its functions have not been tried there. The code is also
meant for macOS, where nothing has been tried.

## Rumble does not replace Mumble

The official client is and will remain [Mumble](https://github.com/mumble-voip/mumble). Rumble does not aim to replace
it and is not made or endorsed by the Mumble project. It will always be behind Mumble in features, and some are left out
on purpose because of their complexity.

If you need a client to rely on, use Mumble.

## Contributions and future of the project

Pull requests from outside are disabled because of the vibe-coded nature of the project: the code is written by AI
agents, and there is nobody to review contributions properly. You are free to fork Rumble under the terms of its license.

This also means that the future of the project is uncertain. Development can slow down or stop at any time, without
notice.

## Features

Compared with Mumble 1.5.857.

| Feature | Mumble | Rumble |
| --- | --- | --- |
| **Voice** | | |
| Encrypted voice over UDP, with fallback to TCP | Yes | Yes |
| Push to talk, voice activation, continuous transmission | Yes | Yes |
| Echo cancellation, noise suppression (RNNoise included), automatic gain | Yes | Yes |
| Whisper and shout | Yes | Yes, without targets for numbered subchannels |
| Listening to other channels, volume for each user | Yes | Yes |
| Priority speaker | Yes | Yes |
| Speaking on servers older than 1.5 | Yes | No |
| Lowering the volume of other applications | Yes | No |
| Recording, in one file or one for each person | Yes | Yes, as Opus or WAV |
| Positional audio | Yes | Yes, with games and mods that support Mumble Link |
| **Chat and users** | | |
| Text messages with formatting and images | Yes | Yes |
| Comments, avatars, friends, nicknames | Yes | Yes |
| Search, hiding empty channels, desktop notifications | Yes | Yes |
| Text-to-speech | Yes | Not yet |
| Preset messages sent with a shortcut | Yes | Not yet |
| **Servers** | | |
| Saved servers, access tokens, automatic reconnection | Yes | Yes |
| Certificates and registration | Yes | Yes |
| Public server list, servers on the local network | Yes | Not yet |
| `mumble://` links opened from other applications | Yes | Not yet |
| Connecting through a proxy | Yes | Not yet |
| **Administration** | | |
| Creating, editing, linking and moving channels | Yes | Yes |
| Kicks, bans, registered users | Yes | Yes |
| Access rules, groups and channel passwords | Yes | Yes |
| **Application** | | |
| Talking UI | Yes | Yes, without its appearance settings |
| Tray icon | Yes | Yes |
| Global shortcuts on Windows | Yes | Yes, without mouse buttons and modifier keys alone |
| Interface in several languages | Yes | No, English only |
| In-game overlay | Yes | No, on purpose |
| Plugins | Yes | No, on purpose |
| **Only in Rumble** | | |
| Global shortcuts on Wayland, through the desktop portal | No | Yes, if the desktop supports them |
| Several saved identities to choose from | No | Yes |
| Passwords and identities in the system keychain | No | Yes, optional |
| Chat with bubbles, or as plain text | Text only | Yes |
| Emoji suggestions while typing | No | Yes |
| Image viewer with zoom | No | Yes |
| Choosing the visible part of an avatar | No | Yes |
| Exporting the chat | No | Yes |
| Drawing of the path of the sound, with the delay of each filter | No | Yes |

"Not yet" means that nothing prevents it, not that it is planned.

## Credits

Rumble would not exist without the work of others:

- [Mumble](https://github.com/mumble-voip/mumble), by The Mumble Developers: the original client and server. Rumble
  follows its behavior, and parts of its code are ported from it. The notification sounds are softer tones generated with
  AI, with Mumble's own sounds as the reference.
- [libmumble](https://github.com/mumble-voip/libmumble), by The Mumble Developers: the library that librumble ports.
- [librumble](https://github.com/Mello-Bot/librumble): the Mumble protocol.
- [GPUI](https://github.com/zed-industries/zed), by Zed Industries, and
  [gpui-component](https://github.com/longbridge/gpui-component), by Longbridge: the interface and its themes. The authors
  of the themes are named in the files in `crates/rumble/assets/themes/`.
- [Lucide](https://lucide.dev): the icons.
- [sonora](https://github.com/dignifiedquire/sonora), a Rust port of the audio processing of
  [WebRTC](https://webrtc.org), and [nnnoiseless](https://github.com/jneem/nnnoiseless), a Rust port of
  [RNNoise](https://github.com/xiph/rnnoise): echo cancellation, noise suppression and gain.
- [Opus](https://opus-codec.org): the voice codec.
- [SADIE II](https://zenodo.org/records/12092466), by Cal Armstrong, Lewis Thresh and Gavin Kearney, University of York: the
  measured heads behind the sound profiles of positional audio.
- [Kokoro](https://huggingface.co/hexgrad/Kokoro-82M): the voice that demonstrates them.

The other libraries are listed in [`Cargo.toml`](crates/rumble/Cargo.toml).

## License

Rumble is distributed under the [GNU General Public License](LICENSE), version 3 or later. The parts ported from Mumble
are Copyright (C) 2005-2022 The Mumble Developers, under the BSD 3-clause license; its full text, which must be kept, is
in [LICENSE-BSD-Mumble](LICENSE-BSD-Mumble). The sound profiles come from SADIE II, under the
[Apache License 2.0](crates/rumble/assets/head_profiles/LICENSE.txt). The Flatpak and the zip for Windows contain these texts and the licenses of
all the libraries.
