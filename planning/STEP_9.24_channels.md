# STEP 9.24: Channels (WP-R11)

Status: done on 2026-12-22, in two builds. Wave 7 of `WP-R04-parity-waves.md`.

## First build

- **"Add channel…", "Edit channel…", "Remove channel…"** in a channel's menu, only with the right to. Adding also needs a
  certificate or a registration, and is not offered inside a temporary channel, because the server refuses both.
- **One dialog for adding and editing** (`ui::channel_dialog`). It waits for the server: it closes when the server announces the
  change, and stays open with the reason after a refusal or five seconds of silence. A refusal does not name what it answers, so
  the next one counts.
- **Only changed fields are sent** (`net::ChannelEdit`). The server refuses a name that is the channel's own already.
- **A long description** is loaded before it can be edited.
- **Removing** asks first and says what goes with the channel. The numbers follow what happens on the server meanwhile.
- **Refusals in words**: which permission is missing and where, a missing certificate, a name that is taken.

**Fixed:** a link is kept on both channels and ends on both; the links to a removed channel leave with it; the maximum number of
users is kept.

**Checked live** with the official server 1.5, as SuperUser: adding, a refused name, all the fields and their values in the
server's database, a temporary channel, removing a channel with a sub-channel and oneself in it. As an ordinary user: none of the
entries.

## Second build

- **"Link to my channel"** or **"Unlink from my channel"**, whichever fits the state, and **"Remove all links"** on a channel that
  has some. Linking needs the right in both channels, unlinking in one of them: rumble names that one to the server.
- **A link icon** on the channels that are linked with one's own, also through other channels; a screen reader hears it too.
- **"Inside"** in "Edit channel…" moves the channel. The list has a search and is indented like the tree. It leaves out the channel
  itself, its sub-channels and temporary channels, which the server refuses.
- **Notices about linked channels** now follow links of links, as upstream (`Channel::allLinks()`).

`librumble-bot` had the same defect with the two ends of a link: fixed there in WP-B11.

**Checked live** with the official server 1.5, as SuperUser: linking, a chain of three channels, removing all the links, moving a
channel with the search. Not checked: linking and moving as a user with only some of the rights (covered by tests), Fedora,
Wayland, a screen reader.

**Left for later:** the channel password, in wave 9 with the access tokens.
