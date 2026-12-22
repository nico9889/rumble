# WP-R13: access rules (wave 9, STEP 9.26)

**Status: done** (`STEP_9.26_access_rules.md`), accepted by the owner on 2026-12-22: all as recommended. For D-2 the owner asked for a three-way switch like Discord's: for each
permission its name, the explanation below, and beside them one switch of three icons, deny (cross), not set (slash) and allow
(check), with the chosen one filled.

Wave 9 of `WP-R04-parity-waves.md`: the password of a channel, its groups and its access rules (in Mumble "ACL", access control
list).

**Sources.** Upstream `master` and `1.5.x`, read on 2026-12-22: `mumble/ACLEditor.cpp`, `ACL.cpp`, `Group.cpp`,
`murmur/Messages.cpp`, `murmur/Server.cpp`, `Mumble.proto`. In rumble: `ui/channel_dialog.rs`, `ui/access_tokens.rs`,
`ui/roster_menu.rs`, `state/chat.rs`, `net/bridge.rs`. Nothing was tried live yet.

## 1. How it works

**Rules.** Each channel has an ordered list. A rule names a user or a group, allows some permissions and denies others, and applies
to the channel, its sub-channels or both.
- The server starts from the default (everyone may look into, enter, speak, whisper, write, listen) and applies the rules from the
  root down to the channel, in order: **a later rule wins**. A permission both allowed and denied in one rule is denied.
- A channel can refuse the rules of the channels above. It then starts again from the default.
- Without the permission to look into a channel, everything below is closed too.
- `Write` brings most others with it, but **not** speaking and whispering.
- Kicking, banning, registering and removing content count only in the root, in a rule that applies to the root itself.

**Groups.** Named sets of registered users. A channel can take a group from the channel above, add members and exclude some, and
decide whether its sub-channels get it. Some names have a meaning of their own: `all`, `auth` (registered), `strong` (verified
certificate), `in` and `out` (in the channel or not), `sub` (in a sub-channel), `none`. Prefixes: `!` is the opposite, `~` looks at
the channel that has the rule, `#` is an access token, `$` a certificate.

**The password of a channel** is not a thing of its own: it is two rules at the end of the list. The first denies everyone to look
into, enter, speak, whisper, write and link; the second allows the same to who has the password among their access tokens.
- Whoever may edit the channel can read it, and the server keeps it in clear. Capitals make no difference.
- Being last, the two rules also win over an earlier rule that let a group in.
- Whoever sets one can still enter, because of `Write`, but **may no longer speak** there without the token.

**The messages** (right `Write` in the channel or in the root)
- `ACL` with `query` gives rules and groups, the inherited ones marked. `QueryUsers` then gives the names of the users in them. The
  same message finds the number of a registered user by name; a name that nobody has is missing from the answer.
- A change sends **all** the channel's own rules and groups, and replaces what is there. As with the bans, the last of two
  administrators wins. Upstream sends the list as it was when the editor opened.
- The server drops in silence a rule for a user who is not registered and, from 1.6, for a group that does not exist.
- Whoever would lose `Write` through their own change gets it back in an extra rule, if registered or with a certificate.
- After a change the server tells everybody again whether they may enter the channel. That is the only sign that it worked.

## 2. What rumble has

- The access tokens (STEP 9.21), the padlock on channels one may not enter, the refusals in words (STEP 9.24), with a name for each
  permission.
- "Edit channel…" without password. The answers `ACL` and `QueryUsers` are thrown away in `net/bridge.rs`.
- **librumble writes a channel's password into its debug text**: the `Debug` of `Message` hides the tokens of `Authenticate`, but
  prints the rules, where the password is `#word`. Nothing in rumble logs that message today. To be closed first.

## 3. What changes

**"Edit channel…" gets a "Password" field**, filled with the present one and hidden until one asks to see it. Emptying it removes
the two rules. It writes and recognizes exactly the rules of the official client, so each sees the other's password. It is off
until the rules have arrived.

**"Access rules…" in the channel's menu** (D-1), with `Write` in the channel or in the root, has two tabs:
- **Rules**: on the left the list in order, the inherited ones grey and fixed, with "Add", "Remove", "Move up", "Move down"; on the
  right who the rule is for, where it applies, and the permissions (D-2), each with a line that explains it. "Use the rules of the
  channels above" turns the inherited ones off. The five permissions of the root appear only there.
- **Groups**: the list, "Add" and "Remove", and for each one the members added here, excluded here and inherited, with the two
  choices about inheriting.
- Who a rule is for is chosen in words: everyone, registered users, users in this channel, users in its sub-channels, a group, a
  user, an access token. "Other" takes any text the server understands, such as `~sub,0,1`, and shows it when it is already there.
- Users are written by name, and the server is asked for the number. A name it does not know is said at once and is not sent.

**Saving.** All together, because rules make sense only together: applying them one by one would open or close the channel
halfway. rumble asks for the present rules just before. If somebody else changed them since the editor opened, it sends nothing and
asks (D-4). It then waits for the server, as "Edit channel…" does, and reads the rules again to see that all of them stayed.

There is no warning about locking others out: groups depend on who is connected, so it could not be exact. The server's extra rule
protects whoever makes the change.

**Where the code goes**
- **librumble first (WP-L12)**: the `Debug` of `Acl` without the tokens. librumble-bot follows by moving its version, as decided.
- `net/access_rules.rs` (new): rules, groups, who a rule is for (an enum, with the unknown text kept as it came), the password read
  from and written to them, the comparison for D-4. `Debug` hides tokens, as `CLAUDE.md` asks.
- `net/bridge.rs`: asking, replacing, names of users.
- `ui/access_rules.rs`, `ui/access_groups.rs` (new), `ui/channel_dialog.rs`, `ui/roster_menu.rs`, `ui/roster_actions.rs`.

No new crate.

## 4. Order of work

**First build: the password**, with the librumble correction, the rules in `net` and the field in "Edit channel…".

**Second build: "Access rules…"** with its two tabs.

Each build: `rust-review` of its diff, live check on the official server 1.5 as SuperUser, as a user with `Write` in one channel only
and as an ordinary user, release build.

## 5. Tests besides the live check

A password written, read, changed and removed, also in the older form without "look into", with other rules left as they were; a
rule rumble does not understand goes back as it came; inherited rules and groups are never sent; the order after moving; a name that
does not exist; rules changed by somebody else meanwhile; another connection; no token in any debug text.

## 6. Not included

- A password while adding a channel: the server takes rules only for a channel that exists. Upstream does not have it either.
- "What may this user do here?", a check of the result. Upstream does not have it; the server gives only one's own permissions.
- Putting users in a group until the server restarts: only the server's own interfaces can.

## 7. Decisions for the owner

**D-1. Where rules and groups are.**
1. **(recommended)** Their own window, from "Access rules…" in the channel's menu. The password, which is what most people need,
   stays in "Edit channel…".
2. Two more tabs in "Edit channel…", as upstream: one place for all, but a larger window, and one "Save" for two things that can
   fail separately.

**D-2. How a permission is set in a rule.**
1. **(recommended)** One choice of three for each: "Not set", "Allow", "Deny". A rule from another client with both shows "Deny",
   which is what the server does.
2. Two checkboxes, "Deny" and "Allow", as upstream. One can tick both, which means "Deny" without saying so.

**D-3. One's own access after setting a password.**
1. **(recommended)** rumble adds the password to one's own access tokens by itself, and says so under the field. On a saved server
   it is kept with the others. When the password changes, the old one is replaced.
2. A checkbox "Add to my access tokens", ticked at first.
3. Nothing, as upstream: one adds it by hand in "Access tokens…", and cannot speak in the channel until then.

**D-4. If somebody else changed the rules meanwhile.**
1. **(recommended)** rumble says so and lets one choose: "Load the new rules", losing one's own changes, or "Replace them".
2. One's own rules always win, as upstream, without a word.
