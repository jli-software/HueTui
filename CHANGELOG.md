# Changelog

## [Unreleased]

- The installers connect the bridge right away and, on Linux and macOS, add huetui to the `PATH`

## [0.1.0] - 2026-12-20

First release.

- Interface with sliders for brightness, white tone, colour and saturation, scenes, keyboard and mouse
- Everything can be clicked: switches and brightness in the list, − and + at the sliders, ready-made colours, scenes, buttons
- Rooms can be folded
- Live updates when lights are switched elsewhere
- Commands: `list` (with `--json`), `on`, `off`, `toggle`, `set`, `scene`
- Pairing by pressing the bridge button; the key is stored in the system keychain
- HTTPS only, with a full check of the bridge certificate
