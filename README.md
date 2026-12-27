# dg-lab-music

[![CI](https://github.com/Sn0wo2/dg-lab-music/actions/workflows/ci.yml/badge.svg)](https://github.com/Sn0wo2/dg-lab-music/actions/workflows/ci.yml) [![CodeQL](https://github.com/Sn0wo2/dg-lab-music/actions/workflows/codeql.yml/badge.svg)](https://github.com/Sn0wo2/dg-lab-music/actions/workflows/codeql.yml) [![Release](https://github.com/Sn0wo2/dg-lab-music/actions/workflows/release.yml/badge.svg)](https://github.com/Sn0wo2/dg-lab-music/actions/workflows/release.yml) [![Ask DeepWiki](https://deepwiki.com/badge.svg)](https://deepwiki.com/Sn0wo2/dg-lab-music)

> Turn system audio or microphone input into real-time, dual-channel pulses for DG-LAB Coyote 2.0 and 3.0.

**English** | [简体中文](README.zh-CN.md)

![Terminal showing the live waveform, amplitude, and pulse rate for channel A](.github/assets/preview.png)

## Local preview

Open a terminal in the directory containing the executable, play a song, and run the following command to see the waveform without connecting a phone or device.

```sh
./dg-lab-music --preview
```

By default, `layered` mode maps system audio to channels A and B. Add `--hook` to overlay pulses from key presses and mouse clicks. Press `Ctrl+C` to stop.

## Connect a device

1. Connect your phone and computer to the same local network. Pair your Coyote in the DG-LAB app and set both channels to zero intensity.
2. Run `./dg-lab-music` on your computer. In DG-LAB 4, open Socket Control and scan the QR code in the terminal.
3. Play music and check that the waveform responds to the sound. Slowly adjust the intensity on your phone. The percentage in the terminal shows waveform amplitude. Your phone controls device intensity.

The default LAN port is `9998`. If your computer has multiple network adapters, use `--ip` to specify an IPv4 address your phone can reach. If a direct connection is unavailable, run `./dg-lab-music --relay` to use the official relay.

## Common options

| Option                         | Effect                                                                                          |
| ------------------------------ | ----------------------------------------------------------------------------------------------- |
| `--mic --mode vocal`           | Use the default microphone in vocal mode                                                        |
| `--mode rhythm`                | Switch to rhythm mode. Other modes include `guitar`, `piano`, `vocal`, `layered`, and `spatial` |
| `--channel a`                  | Mix both channels into A. Use `--channel b` for B only                                          |
| `--hook --mouse double`        | Trigger random pulses with key presses and double pulses with mouse clicks                      |
| `--no-audio --bind Space=rise` | Disable audio capture and trigger a rising pulse with the space bar only                        |

Try any of these options with `--preview`. Run `./dg-lab-music --help` for the full list.

## Build from source

```sh
bash .cargo/opentui.sh
cargo build --release --locked
```
