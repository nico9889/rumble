# WP-R12: moderation (wave 8, STEP 9.25)

**Status: accepted** (owner, 2026-12-22): all four decisions as recommended. **Done** in STEP 9.25.

Wave 8 of `WP-R04-parity-waves.md`: registering other users, removing their comment and avatar, a ban with duration and address,
the list of bans and the list of registered users.

**Sources.** Upstream `master` and `1.5.x` read on 2026-12-22: `mumble/MainWindow.cpp`, `BanEditor.cpp`, `UserEdit.cpp`,
`UserListModel.cpp`, `widgets/BanDialog.cpp`, `Ban.cpp`, `murmur/Messages.cpp`, `murmur/Server.cpp`, `Mumble.proto`. In rumble:
`ui/roster_menu.rs`, `ui/roster_actions.rs`, `ui/app_menu.rs`, `net/bridge.rs`, `net/user_stats.rs`. Nothing was tried live yet.

## 1. How the server works

All of it needs a right in the root channel.

**Ban from the menu** (`UserRemove`, right `Ban`)
- It is always permanent: the message has no duration.
- Server 1.5 bans certificate and address together. Server 1.6, not released yet, lets the client choose; without a choice it does
  both.

**List of bans** (`BanList`, right `Ban`)
- The client asks for the list, or sends a whole new one that **replaces** the old. There is no message for one ban. If two
  administrators edit at the same time, the last one wins and the other's changes are lost without a word. Upstream sends the list
  as it was when the window opened.
- A ban has an address with a mask, a certificate, or both; a name and a reason, which only inform; a start and a duration in
  seconds, 0 for ever. An address needs a mask of at least 8 bits. IPv4 addresses travel inside IPv6 ones, so the server's mask is
  96 bits longer than the one people write.
- Server 1.5 takes a ban without a valid address for an invalid one, even with a certificate; it compares the certificate
  whatever the address is. So a ban of the certificate alone carries `100::`, which nobody can have (RFC 6666). Other clients show
  that address in the list. Server 1.6 would not need it, but it does no harm there.
- The server does not answer a new list, and drops invalid bans in silence. Expired bans go away when somebody connects.
- A new ban in the list does not disconnect anybody.

**Registered users** (`UserList`, right `Register`)
- The client asks for the list: number, name, last seen, last channel. The SuperUser is not in it.
- A change sends only the users it concerns: with a new name to rename, without a name to remove the registration.
- An invalid name is refused. Any other failure, such as a name already taken, is silent.

**Registering another user** (`UserState`, right `Register`): only somebody with a certificate who is not registered yet.

**Removing the comment or avatar of another** (`UserState`, right `ResetUserContent`): the server accepts only an empty one.
- **Defect in the server's `master`:** removing the comment of somebody else deletes the *administrator's own* from the server
  (`murmur/Messages.cpp:1047` passes `uSource` instead of the target). 1.5.x is right (`hashAssign(pDstServerUser->…)`). It is not
  released: to be checked again when 1.6 comes out. No workaround in rumble.

## 2. What rumble has

- "Kick…" and "Ban…" ask for a reason only.
- Nothing for the two lists: the answers are thrown away in `net/bridge.rs`.
- Useful already: the address of a user (`net::UserStats`, for whoever may ban), `may_administer`, the refusals in words of
  STEP 9.24, `chrono`, and the table of `gpui-component` (sorting, selecting several rows, keyboard).

## 3. What changes

**In a user's "Moderation" menu**, each entry only with the right to, and only when it can work:
- "Register…": says that the name will belong to the user's certificate, and that this can be undone in "Registered users".
- "Remove comment…" and "Remove avatar…", with a question, because it cannot be undone.
- "Ban…" opens the new dialog: reason, duration and what to ban (D-1, D-2).

**In the "Server" menu**, off without a connection or the right:
- "Ban list…": a table with name, address, reason and end; a search; "Add…", "Edit…", "Remove". The dialog of one ban has address
  and mask, certificate, name, reason and duration.
- "Registered users…": a table with name, last seen and last channel; a search; "Rename…" and "Remove…".

**How a change of the bans is sent.** rumble keeps the change, not the list: it asks for the present list, applies the change to
it, sends it and asks again to show the result. Changes of others are lost only if they fall in the moment between two messages.

**How a ban with a duration, or with only one of address and certificate, is made.** rumble adds the ban to the list as above and
then kicks the user. It works with 1.5 too. The price: the others read "kicked" and not "banned" in the log. A permanent ban of
both keeps the simple message.

**Where the code goes**
- `net/bans.rs` (new): one ban, with an `IpAddr` and the mask as people write it, `chrono` times, conversion to and from the
  message. What the server sends and rumble does not understand is kept as it came, so that rewriting the list never drops it.
- `net/registered_users.rs` (new), `net/bridge.rs`: commands and events.
- `ui/ban_dialog.rs`, `ui/ban_list.rs`, `ui/registered_users.rs` (new). `ui/roster_menu.rs`, `ui/roster_actions.rs`,
  `ui/app_menu.rs`: the entries.

librumble does not change: it decodes these messages already. librumble-bot does not need them either (its plan WP-B01 leaves the
ban list out), so the ban type stays in rumble until a second user appears. No new crate.

## 4. Order of work

**First build: the user's menu.** Registering, removing comment and avatar, the new ban dialog, the ban list in `net`.

**Second build: the two lists** in the "Server" menu.

Each build: `rust-review` of its diff, live check on the official server 1.5 as SuperUser and as an ordinary user, release build.

## 5. Tests besides the live check

IPv4 and IPv6 with their masks, there and back; a ban that is not understood survives a change; a change applied to a list that
somebody else changed; no kick if the list never arrived; each entry with and without its right; an address that is not known
yet; an empty list of users.

## 6. Not included

- Groups, access rules and the channel password: wave 9.
- The global bans and the settings in the server's own configuration: the protocol does not reach them.

## 7. Decisions for the owner

**D-1. Duration of a ban in "Ban…".** Upstream has none there: one bans for ever and then edits the list.
1. **(recommended)** A choice in the dialog: "Forever", "1 hour", "1 day", "1 week", "30 days", "Other…" with a number and a unit.
   "Forever" is the one selected at first, as today.
2. As upstream: reason only, the duration is changed later in the ban list.

**D-2. What "Ban…" bans.** Today, with server 1.5, always certificate and address. An address is often shared by a home, a school
or a mobile operator, so others are shut out too. A certificate can be replaced by whoever is banned, in a minute.
1. **(recommended)** Two checkboxes, "Certificate" and "Address". At first only "Certificate" is ticked, or only "Address" for who
   has no certificate: the choice of upstream 1.6.
2. The same checkboxes, both ticked at first, as it works today: safer against who comes back, harsher on others.
3. No choice, always both.

**D-3. When the changes in the two lists are applied.**
1. **(recommended)** At once, one by one, with a question before removing. The list shown is always the server's, and the changes
   of other administrators stay.
2. All together with "Save", as upstream. One can change one's mind before saving, but overwrites what others did meanwhile.

**D-4. Finding registered users who no longer come.** Upstream has a filter "inactive for at least N days, weeks, months, years".
1. **(recommended)** No filter: a click on "Last seen" sorts the table, then one selects several rows and removes them together.
2. Upstream's filter as well.
