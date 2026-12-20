<p align="center"><img src="assets/banner.png" alt="HueTui – your Hue lights, in the terminal" width="100%"></p>

<p align="center">
  <a href="https://github.com/jli-software/HueTui/releases/latest"><img src="https://img.shields.io/github/v/release/jli-software/HueTui?color=ff8a3d" alt="Release"></a>
  <a href="https://github.com/jli-software/HueTui/actions/workflows/ci.yml"><img src="https://github.com/jli-software/HueTui/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-7a3cff" alt="MIT license"></a>
</p>

Control your Philips Hue lights with mouse or keyboard. Fast, local, no cloud, no account. One small program for Linux, macOS and Windows.

<p align="center"><img src="assets/screenshot.png" alt="Rooms and lights on the left, sliders, colours and scenes on the right" width="820"></p>

## Install

**Linux**

```sh
curl -fsSL https://raw.githubusercontent.com/jli-software/HueTui/main/install.sh | sh
```

**macOS**

```sh
curl -fsSL https://raw.githubusercontent.com/jli-software/HueTui/main/install.sh | sh
```

**Windows** (PowerShell)

```powershell
irm https://raw.githubusercontent.com/jli-software/HueTui/main/install.ps1 | iex
```

No admin rights needed. Run the same line again to update.

## Set up

1. Say yes when the installer offers to connect your bridge.
2. Press the round button on the bridge.
3. Start `huetui`.

That is all. The bridge creates the key itself, nothing to look up or type in. Every computer gets its own key.

Just curious? `huetui --demo` works without a bridge.

## Use

<p align="center">
  <img src="assets/colour.png" alt="A lamp in violet with its scenes" width="49%">
  <img src="assets/white.png" alt="A whole room in warm white" width="49%">
</p>

**Mouse:** click, drag or scroll anything. A right click switches a light.

| Key | |
|---|---|
| `↑` `↓` | choose a room or light |
| `space` | on or off |
| `←` `→` | move the slider, `tab` for the next one |
| `1` … `9`, `0` | brightness 10 … 90, 100% |
| `c` | next colour |
| `s` | scenes |
| `?` | all keys |

**Commands**, for scripts and shortcuts:

```sh
huetui toggle Kitchen
huetui set "Floor lamp" 40% warm
huetui set Desk "#ff8800"
huetui scene Bedroom Relax
huetui off all
huetui list --json
```

<details>
<summary><b>Security</b></summary>

- **Local only.** HueTui talks to the bridge in your network and nothing else. No telemetry.
- **Checked connection.** HTTPS only. The bridge must show a certificate issued by Signify for exactly the bridge you paired with, otherwise the key is never sent.
- **Key in the system keychain.** If there is none, HueTui asks before using a file that only you can read.
- **Checked download.** The installer compares the SHA-256 sum. It adds one line for the `PATH` to your shell settings; `HUETUI_NO_PATH=1` prevents that on Linux and macOS.
- `huetui forget` removes key and settings from the computer.

</details>

<details>
<summary><b>Troubleshooting</b></summary>

- **Bridge not found?** `huetui pair --ip <address>`. The Hue app shows the address in the bridge settings.
- **Certificate refused?** Update the bridge in the Hue app.
- The round first-generation bridge is not supported.

</details>

## Open source

[MIT licensed](LICENSE), written in Rust with [Ratatui](https://ratatui.rs). Build it yourself:

```sh
cargo install --locked --git https://github.com/jli-software/HueTui
```

Issues and pull requests are welcome.

<sub>Not affiliated with Signify. Philips Hue is a trademark of Koninklijke Philips N.V.</sub>
