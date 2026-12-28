# STEP 12.4: a theme for light and one for dark

Asked for on 2026-12-28: many themes have a light and a dark variant, but rumble had one choice, which stayed when the desktop changed.

- **Settings, "Appearance":** "Mode" (follow system, light, dark), "Light theme" and "Dark theme". Each list has only the themes that fit; only the
  lists that make a difference in the present mode are shown. The owner chose two lists over one list of families: 12 of the 22
  bundled families have only one variant, and Catppuccin has three dark ones.
- **Light or dark** is what the theme file says (`mode`, light if it is missing), also for the user's own themes.
- `ui::settings::apply_theme` gives `gpui-component` its light and its dark theme, or the same one twice if the mode does not follow the
  desktop. A name that no theme has, or one of the other mode, counts as the default theme.
- **Earlier settings** (`theme_name`) become the mode and the theme of that mode at the next start (`adopt_earlier_theme`), so nothing changes for
  the user until they choose "Follow system".
- **Fixed on the way:** "Follow system" kept the mode of the theme chosen before until the desktop changed. It asks the desktop now.

## Checked

Tests for the themes of each mode, for following again, and for earlier settings. Live under X11 with a stand-in for the desktop's
setting: light, dark and light again while rumble runs. Not tried: a real desktop, Windows.
