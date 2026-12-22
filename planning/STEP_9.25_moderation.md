# STEP 9.25: Moderation (WP-R12)

Status: done on 2026-12-22, in two parts and one build. Wave 8 of `WP-R04-parity-waves.md`.

## A user's "Moderation" menu

- **"Register…", "Remove comment…", "Remove avatar…"**, each only with the right to and only when there is something to act on.
  They ask first, and do nothing if the user has left meanwhile: the server gives the session number to the next one who comes.
- **"Ban…"** (`ui::ban_dialog`) has a reason, a duration and what to ban: the certificate, the address or both. A permanent ban of
  both is the server's own message. Any other goes through the list of bans, followed by a kick.
- Whoever leaves while the dialog is open can still be banned, without the kick.

## The "Server" menu

- **"Registered users"** (`ui::registered_users`): name, last seen, last channel. Renaming, and removing one or more. A name that
  another registered user has is refused at once, because the server says nothing about it.
- **"Ban list"** (`ui::ban_list`, `ui::ban_editor`): name, what is banned, reason and end. Adding, editing, removing one or more.
  An address can be a range ("192.0.2.0/24"). An edited ban keeps its end unless another duration is chosen, counted from now.
- Both are tables that sort by any column, with a search (`ui::records_table`). A selection follows its records into a newer list.

## How the list of bans is changed

`net::bans` keeps the change, asks the server for the present list, applies the change to it, sends it and asks again. Only the
answer to the last question counts, because an earlier one may be older than a change made since. A ban that rumble does not
understand goes back as it came.

**Found on the way:** server 1.5 silently drops a ban without a valid address, also when it has a certificate. A ban of the
certificate alone therefore carries `100::`, which nobody can have (RFC 6666). Other clients show that address.

**Fixed:** a user whose registration was removed still looked registered (the server writes -1). The same in librumble-bot
(WP-B12).

**Checked live** with the official server 1.5, as SuperUser: registering, removing comment and avatar, a ban of the certificate
for a day (the user cannot come back, somebody else from the same address can), adding a range, editing a duration, removing two
bans at once, renaming and removing a registration, with the values in the server's database. As an ordinary user: none of the
entries in the user's menu.

**Not checked:** two administrators at the same time (only in unit tests), a ban of an address on a real network, server 1.6, a
screen reader.

**To watch:** in the server's `master`, removing the comment of another user deletes the administrator's own (WP-R12, section 1).
