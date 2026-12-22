# STEP 9.26: access rules

Wave 9 of `WP-R04-parity-waves.md`, planned in `WP-R13-access-rules.md`. Done on 2026-12-22, delivered as one build instead of two.

## What there is now

- **"Edit channel…" has a "Password" field.** It writes and recognises the two rules of the official client. A new password joins the
  user's own access tokens in place of the old one, and is saved with them for a saved server. Removing a password leaves the token.
- **"Access rules…"** in the menu of a channel, for whoever may change that channel or the root. Two tabs, Rules and Groups, saved
  together. Each permission has a three-way switch: deny, not set, allow (owner, after Discord's).
- If somebody else changed the rules meanwhile, nothing is sent and the user chooses which ones to keep. If the server drops
  something without a word, the window says so and shows what the server has.
- The rules of the channels above are shown grey and cannot be changed there.

- A rule for a group is chosen in two steps, as for a user: "A group", then which one in a second field (owner's remark after the
  first build, which listed every group among the kinds).

## How

- `net/access_rules.rs`: the rules as rumble's own types. What rumble does not understand goes back to the server as it came.
  `RulesQuestions` asks for the present rules before a change and again after it, because the server answers a change with nothing.
- `ui/access_rules.rs`, `ui/access_groups.rs`: the editor. `ui/channel_dialog.rs`: the password.
- librumble WP-L12 and librumble-bot WP-B13: channel passwords no longer appear in the debug text of a message.

## Different from the plan

- A password cannot begin with `!`, `~`, `#` or `$`: the server reads them as something else, and `!word` would let in everybody
  who does **not** have the word. The official client does not check this.
- "Edit channel…" shows fewer hints and a lower description field: with the password, its buttons were out of sight.

## Checks

- 874 tests; clippy with only the known `enum_variant_names`.
- On the official server 1.5.517, with its database read after each step: a password set, changed, refused and removed; the padlock
  for another user; a group with a member and a rule that lets it in, seen by that member; the question when another user changed
  the rules, and replacing theirs; a name that nobody has; the menu for a user who may change one channel only; the root's own
  permissions.
- Not checked: speaking in a channel with a password, loading the rules of somebody else and members excluded on a real server (unit tests only), server 1.6, Fedora and
  Wayland, a screen reader.
