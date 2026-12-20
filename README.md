# HueTui

Control your Philips Hue lights from the terminal. Fast, local, one small program for Linux, macOS and Windows, written in Rust with [Ratatui](https://ratatui.rs).

```
  HueTui                                                       All off   ?   ×
╭──────────────────────────────────╮╭ Floor lamp ──────────────────────────────╮
│   All lights             55% ━━● ││   On     Off                             │
│                                  ││                                          │
│ ▾ Kitchen                75% ━━● ││ ▸ Brightness                         45% │
│     Counter              90% ━━● ││  −  ██████████████┃░░░░░░░░░░░░░░░░░  +  │
│     Table                    ●━━ ││   Colour                             28° │
│                                  ││  −  ██┃█████████████████████████████  +  │
│ ▾ Living room            49% ━━● ││                                          │
│     Ceiling              72% ━━● ││ ██ ██ ██ ██ ██ ██ ██ ██ ██ ██ ██         │
│▌    Floor lamp           45% ━━● ││ Scenes                                   │
│     TV light             30% ━━● ││    Bright     Nightlight      Relax      │
╰──────────────────────────────────╯╰──────────────────────────────────────────╯
```

## Install

Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/jli-software/HueTui/main/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/jli-software/HueTui/main/install.ps1 | iex
```

Or with Rust: `cargo install --locked --git https://github.com/jli-software/HueTui`

No admin rights needed. The installer checks the SHA-256 sum of the download, adds its folder to your `PATH` and offers to connect your bridge. To update, run it again.

## Start

```sh
huetui
```

The first time, HueTui finds your bridge and asks you to press its button. That is all: the bridge creates the key itself, nothing to look up or type in. No bridge at hand? Try `huetui --demo`.

On another computer, install and press the button again: every device gets its own key.

## Mouse

Everything can be clicked: the switch and the small brightness bar of each lamp, the sliders with their − and +, the colours, the scenes and the buttons. Drag a slider or scroll over it. A right click on a lamp switches it. `▾` hides the lamps of a room.

## Keys

| Key | |
|---|---|
| `↑` `↓` | choose a room or light |
| `space` | on or off |
| `←` `→` | move the slider, with `shift` in fine steps |
| `tab` | next slider |
| `1` … `9`, `0` | brightness 10 … 90, 100% |
| `c` | next colour, with `shift` back |
| `s` | scenes |
| `f` | hide or show the lamps of a room |
| `a` | all lights on or off |
| `?` | help |

## Commands

```sh
huetui list                  # add --json for scripts
huetui toggle Kitchen
huetui off all
huetui set "Floor lamp" 40% warm
huetui set Desk "#ff8800"
huetui scene Bedroom Relax
huetui forget                # remove key and settings from this device
```

Part of a name is enough if it is unique.

## Security

- **Local only.** HueTui talks to your bridge in your network. No cloud, no account, no telemetry.
- **Checked connection.** HTTPS only. The bridge must show a certificate issued by Signify for exactly the bridge you paired with, otherwise HueTui refuses to connect and never sends the key.
- **Key in the keychain.** Secret Service on Linux, Keychain on macOS, Credential Manager on Windows. If there is none, HueTui asks before using a file that only you can read.

A bridge with an old self-signed certificate is refused: update it in the Hue app first. The round first-generation bridge is not supported.

## License

[MIT](LICENSE). Not affiliated with Signify. Philips Hue is a trademark of Koninklijke Philips N.V.
