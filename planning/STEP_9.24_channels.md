# STEP 9.24: Channels (WP-R11)

Status: first build done on 2026-12-22; the second one (links, moving a channel) follows. Wave 7 of
`WP-R04-parity-waves.md`.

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
