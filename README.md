# Outcast

**Cast your Linux desktop to a Miracast display: as a mirror of a screen you already have, or as an extra screen that extends your desktop.**

Outcast is a Miracast *sender* for Linux. It does on Linux what the wireless display tools on other systems do: it finds Miracast receivers, such as wireless display adapters, smart TVs and dongles, and sends your picture and sound to them.

## Who is this for

Outcast is perfect for business people who need to make presentations on large TV screens. Just bring your Linux laptop and a Microsoft Wireless Adapter, plug the adapter into the TV, launch Outcast and you are in business. 

Outcast is also perfect for artwork demos at the client's location.

Lastly, photographers and cinematographers who want to use large TVs as virtual background can use Outcast to show the background for their scene. A "poor man's Christopher Nolan background" of sorts ;)



This project by Paolo Ciccone, written with Craft Anything. Released under the MIT License. There is no support whatsoever but if you have any feedback, please let me know. I'll do what I can.

This was tested only under MX Linux 25, with KDE Plasma 6.

![Outcast, with a display picked and ready to extend the desktop onto it](docs/screenshot.png)

## Install

Download the latest package from the [Releases page](https://github.com/porpho/outcast/releases/latest).

**Debian, Ubuntu, Linux Mint, Pop!_OS and other Debian-based systems** (64-bit PC):

```sh
sudo apt install ./outcast_0.1.0_amd64.deb
```

This also installs `ffmpeg` and `xrandr` if they are missing. Outcast then appears in your applications menu.

**Any other distribution** (64-bit PC): download the AppImage, make it executable and run it:

```sh
chmod +x Outcast-0.1.0-x86_64.AppImage
./Outcast-0.1.0-x86_64.AppImage
```

With the AppImage, install `ffmpeg` and `xrandr` yourself, using your distribution's package manager.

Both packages need a recent system: Debian 13, Ubuntu 24.04 or newer, or another distribution with glibc 2.39 or later.

## What it does

1. **Finds displays.** It lists the Miracast receivers it can find:
   - receivers on your home network (Miracast over Infrastructure, found through mDNS and a quick scan of the local network);
   - Wi-Fi Direct receivers, when your Wi-Fi card supports it.

   You can also type in a receiver's address by hand.
2. **Adds a screen.** When you pick a display, you choose how to use it:
   - **Duplicate**: shows a copy of one of your existing screens.
   - **Extend**: creates a new virtual monitor next to the screen you choose, so the TV works as one more screen. Windows can be moved onto it, and it appears in your system's display settings.
3. **Casts.** It agrees a picture format with the receiver, then streams the picture as H.264 video, with AAC sound if you want it. Resolutions go up to 4K (3840×2160 at 30 fps) on receivers that support it, and up to 1080p at 60 fps otherwise.
4. **Stops cleanly.** One button ends the cast, removes the virtual screen and moves any windows on it back to your other screens.

While casting, the window shows live statistics: resolution, bit rate and encoder. It also has a list of windows you can send to the new screen. An activity log is kept in `~/.local/state/outcast/activity.log` to help with troubleshooting.

## Requirements

- Linux with an X11 desktop. Code for Wayland desktops (GNOME, sway, Hyprland) is included but has not been tested yet.
- `ffmpeg`. It uses NVIDIA (NVENC) or VA-API hardware encoding when available and falls back to `libx264`.
- PulseAudio or PipeWire, for sound.
- For **Extend** on X11: the `evdi` kernel driver, which provides real virtual monitors, including on NVIDIA cards through "reverse PRIME". Outcast can install it for you: click **Set up virtual displays** and enter your password. If your distribution's package doesn't build on your kernel, it falls back to a pinned upstream release.
- For displays on your network: the receiver must be able to connect back to your computer on TCP port 7236. If a firewall (ufw or firewalld) is active, Outcast offers to open that port for your local network only.

## Building

Outcast is written in Rust and uses [egui](https://github.com/emilk/egui) for its window.

```sh
cargo build --release
./target/release/outcast
```

To make the installable packages (results go to `target/packages/`):

```sh
packaging/build-packages.sh deb        # Debian package
packaging/build-packages.sh appimage   # AppImage (downloads the pinned appimagetool)
```

## Command-line options

| Option | What it does |
| --- | --- |
| `--discover` | List the Miracast displays found, then exit |
| `--loopback-test` | Cast to a pretend display on this computer, to check the whole pipeline |
| `--cast-test <ip>` | Cast to a real receiver for a few seconds without opening the window |
| `--probe-caps <ip>` | Print what a receiver says it supports (formats, sound, resolutions) |
| `--feed-test` | Check the virtual-screen video feed |
| `--extend-test` | Add a virtual screen, check that it produces frames, then remove it |
| `--list-windows` | List the windows that can be moved to the virtual screen |
| `--screenshot <file.png>` | Draw the window, save it as a PNG, then exit |

## How it works

- **Discovery**: mDNS browsing for `_display._tcp`, plus a TCP port 7250 sweep of the local subnet. Wi-Fi Direct goes through NetworkManager over D-Bus.
- **Session**: the MS-MICE control channel (`SOURCE_READY` / `STOP_PROJECTION`) on port 7250. The receiver then connects back for the Wi-Fi Display RTSP exchange (M1–M7, keep-alives, teardown). For 4K, the Miracast R2 format list (`wfd2_video_formats`) is used, with an automatic fallback to the standard formats.
- **Picture**: screen capture (x11grab, an evdi client, wf-recorder or PipeWire) goes to ffmpeg, which encodes H.264 and AAC into an MPEG transport stream. It is sent over RTP/UDP.
- **Virtual monitors**: on X11, an evdi device with a generated EDID is plugged in, linked to the GPU with `xrandr --setprovideroutputsource`, and placed with `xrandr`. A watchdog unplugs it automatically if the desktop ever stops responding.

## Status

Tested with a 4K wireless display adapter on KDE Plasma (X11) with an NVIDIA graphics card, in both Duplicate and Extend modes. 4K casting and the Wayland paths are new and need more testing; reports are welcome.

## A Special Thanks To The ArtCraft people

This project has been possible because of the generosity of the ArtCraft developers. While I developed code for 40 years, mainly C/C++, I could not have done this in my spare time. Linux did not have, to my knowledge, as really workable solution for Miracast. With Craft Anything I was able to build this app in between projects and test it with ease. We are really at the dawn of a new era. Thanks!

## If you find Outcast useful...

I would love to know. You can email me at outcast@paoloportraits.com with a simple note; like "I just used outcast to make a BNI presentation." Anything. Thanks!

## License

MIT. See [LICENSE](LICENSE).
