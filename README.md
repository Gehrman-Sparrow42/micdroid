# MicDroid

Use your Android phone as a low-latency microphone for Windows, over a USB cable
or Wi-Fi.

MicDroid streams uncompressed 48 kHz audio from the phone to a small tray app on
the PC, which plays it into a virtual audio device. Any program that accepts a
microphone (Discord, OBS, Zoom, Teams, games) can then use the phone as its
input. There are no ads, no time limits, and no account. Nothing leaves your own
cable or local network.

## How it works

```mermaid
flowchart LR
    subgraph Phone["Android phone (MicDroid app)"]
        Mic["Microphone<br/>AAudio / AudioRecord<br/>48 kHz mono PCM"]
        Svc["Foreground service<br/>Auto: USB or Wi-Fi"]
        Mic --> Svc
    end
    subgraph PC["Windows PC (micdroid.exe, tray)"]
        Rx["Jitter buffer<br/>re-ordering, concealment<br/>drift correction"]
        Dsp["Gain, gate, limiter<br/>(optional)"]
        Out["WASAPI → CABLE Input"]
        Rx --> Dsp --> Out
    end
    Svc -- "USB: adb reverse, TCP 5000" --> Rx
    Svc -- "Wi-Fi: TCP 5000 control +<br/>UDP 5001 encrypted audio" --> Rx
    Out --> Apps["Discord, OBS, ...<br/>select CABLE Output"]
```

- **USB** goes through an `adb reverse` tunnel, so it needs USB debugging but no
  network. The PC app sets up the tunnel by itself whenever the phone is plugged in.
- **Wi-Fi** sends 10 ms UDP packets. A TCP connection carries the handshake and
  network statistics. Only phones paired with the PC can connect, and every
  audio packet is encrypted and authenticated (AES-GCM).
- In **Auto** mode (the default) the phone streams over USB while the cable is
  plugged in. It moves to Wi-Fi when you unplug and back to USB a few seconds
  after you plug in again.

## Features

- **Low latency, lossless audio.** 16-bit PCM in 10 ms packets, no codec delay.
- **No clicks from clock drift.** The phone's and the PC's audio clocks never run
  at exactly the same speed. The receiver resamples by up to ±0.5 % to hold its
  buffer at the target, so it never drops or repeats samples.
- **Works with the screen off.** Capture runs in a microphone foreground service.
  It uses AAudio's low-latency path for Mic and Raw, and the VoIP path for Voice.
  These avoid the ~200 ms batching some phones (seen on MediaTek/HyperOS) apply
  to ordinary capture while the screen is off.
- **Three capture modes:** *Raw* (the default: unprocessed, no automatic gain),
  *Voice* (noise suppression and echo cancellation), and *Mic* (standard tuning).
- **Dim black theme** on both apps: true black backgrounds keep OLED pixels off,
  and text and colours are toned down for use in the dark.
- **Latency presets:** Low latency, Balanced, Stable, and Custom. On Wi-Fi the
  buffer grows with the jitter it measures. *Stable* also sends every frame twice.
- **Pair once, then no cable.** The phone pairs through the USB cable on its own
  and finds the PC on the network by broadcast. You don't need to type an IP address.
- **Standby when nobody listens.** When the last app (Discord, OBS and the like)
  stops recording from "CABLE Output", the phone turns its microphone off and
  drops its wake locks after 2 minutes. If no app has used the connection at
  all, 30 seconds are enough, and a phone that reconnects on standby keeps its
  microphone off. It comes back within about a second once an app starts
  recording.
- **No PC, no microphone.** When the PC shuts down or the connection drops, the
  microphone goes off after 5 seconds and comes back when the PC answers. After
  10 minutes the phone also drops its wake locks and checks once a minute, or
  right away when the screen turns on or the cable goes in.
- **Tray app.** Starts with Windows. The icon colour shows the state: grey for
  no phone, amber for waiting, green for streaming, red for muted or error.
- **Optional processing**, off by default: a noise gate, and a hard limiter with
  boost, ceiling, and 5 ms look-ahead.

### Measured performance

Measured on a Xiaomi 2311DRK48G and a Windows 11 PC on a 5 GHz network, with the
phone's screen off:

| | Result |
|---|---|
| Wi-Fi latency, 20 min run | median 62 ms, p95 69 ms, 0.01 % of frames concealed, no underruns |
| Wi-Fi packet loss | 0 % |
| Reconnect after the PC app restarts | 1.3 s |
| Wi-Fi up after USB loss is detected | 0.17 s |
| CPU, phone (release build) | 2.8 % of one core on USB, 7.9 % on Wi-Fi, 0 when stopped |
| CPU, PC | 0.4–0.5 % of one core while streaming, ~0.1 % idle; 4 MB private memory |
| Memory, phone | ~40 MB PSS; no wakelock or background work when stopped |

Wi-Fi latency depends on the network. With Android's background Wi-Fi scanning
on, some runs had stall clusters every ~2 minutes, which pushed p95 to ~140 ms.
2.4 GHz networks do worse than 5 GHz. Full results are in
[docs/WIFI_PLAN.md](docs/WIFI_PLAN.md).

## Requirements

| Component | Requirement |
|---|---|
| PC | Windows 10 or 11 |
| Virtual audio device | [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) (free) |
| ADB | Android platform-tools (`winget install Google.PlatformTools`) |
| Phone | Android 9 (API 28) or newer, USB debugging enabled |
| Cable | Any USB data cable (needed for USB mode and for pairing once) |

There are no prebuilt binaries yet; both apps are built from source (see
[Building from source](#building-from-source)).

## Getting started

### 1. Set up the PC

1. Install VB-Cable and reboot if the installer asks you to.
2. Install ADB. MicDroid looks for `adb.exe` on `PATH`, next to `micdroid.exe`,
   and in `%LOCALAPPDATA%\Android\Sdk\platform-tools`.
3. Build and start the desktop app (from the repository root):
   ```bat
   tools\install-desktop.bat
   ```
   This builds a release binary, copies it to `dist\micdroid.exe`, and starts it
   in the notification area.

### 2. Set up the phone

1. Enable **Developer options** and turn on **USB debugging**. On Xiaomi, Redmi,
   and POCO phones, also turn on **Install via USB**.
2. Connect the phone and accept the "Allow USB debugging" prompt.
3. Build and install the app, then confirm the install on the phone if it asks:
   ```sh
   cd android-kotlin
   gradlew assembleRelease
   adb install -r app/build/outputs/apk/release/MicDroid-release.apk
   ```
   Use the release build for everyday use. The debug build is debuggable, so
   Android runs it much slower; it uses about twice the CPU while streaming. Both
   are signed with the same local key, so either can replace the other without
   losing the pairing.
4. Open **MicDroid** and grant the microphone and notification permissions.
5. If the app warns about battery optimization, tap **Disable optimization**.
   On Xiaomi/HyperOS this stops the system from ending the stream in the
   background.

### 3. Stream

1. Press **Start** on the phone. The phone shows "Streaming to PC" and the tray
   icon turns green.
2. In Discord, OBS, or any other program, choose
   **CABLE Output (VB-Audio Virtual Cable)** as the microphone.

You can lock the phone and streaming continues.

## Using Wi-Fi

1. In the PC window, turn on **Allow Wi-Fi connections**.
2. Pair once: keep the phone on the USB cable, leave Connection on **Auto**, and
   press **Start**. The phone pairs through the cable by itself. The PC window
   then lists it under **Paired phones**.
3. After that, unplug whenever you like. The phone finds the PC on the same
   network. Leave the address field empty, or type the address the PC window
   shows if the phone can't find the PC.
4. If the phone can't connect, the Windows network profile is probably "Public".
   Set it to "Private", or allow MicDroid in Windows Firewall (TCP 5000,
   UDP 5001).

For the best results, connect the PC to the router by cable and the phone to a
5 GHz network. While streaming, the phone shows packet loss, jitter, buffer
size, round-trip time, and the Wi-Fi band.

**Security.** The phone and the PC prove to each other that they hold the key
made at pairing, and each session gets a fresh audio key. Forged or replayed
packets are dropped. The PC stores keys encrypted with Windows DPAPI and the
phone keeps them in the Android Keystore. **Remove** in the PC's paired list
revokes a phone, including one that is streaming. Details are in
[docs/PROTOCOL.md](docs/PROTOCOL.md).

## Configuration

Open the window from the tray icon. Settings save automatically.

| Setting | Default | Notes |
|---|---|---|
| Output device | Auto | "CABLE Input" if present, otherwise the system default |
| Gain | 0 dB | Applied before the gate and limiter |
| Latency | Balanced | Sets the buffer range (USB minimum 15 / 30 / 60 ms) |
| Allow Wi-Fi connections | Off | Listens on the local network (TCP 5000, UDP 5001) |
| Noise gate | Off | Threshold in dBFS |
| Hard limiter | Off | Boost, ceiling, and release |
| Phone standby | after 2 min | 1 / 2 / 5 / 10 / 30 min after the last app stops recording, or Never; only with VB-Cable, where the PC can see who records |
| FPS limit | 30 | Window redraw cap; nothing is drawn while hidden |
| Start with Windows | On | Starts hidden in the tray |

Settings, paired phones, and the log live in `%LOCALAPPDATA%\micdroid\`.
The log of the previous run is kept as `micdroid.previous.log`.
Closing the window keeps MicDroid in the tray; use **Quit** to stop it.

## Troubleshooting

**The phone says "Waiting for PC".**
Check that the PC app is running (look in the tray) and that `adb devices` lists
the phone as `device`, not `unauthorized`. If it says unauthorized, replug the
phone and accept the prompt.

**`adb install` fails with `INSTALL_FAILED_USER_RESTRICTED`.**
On Xiaomi/HyperOS, unlock the phone, turn on **Install via USB**, and tap
**Install** on the prompt. If you declined the prompt once, the system may
cancel later attempts silently until you turn the option off and on again.

**The phone says it isn't paired with this PC.**
Connect it once by USB with the PC app running and press Start. It pairs, then
continues over Wi-Fi. This is also needed after **Remove**, or after
reinstalling either app.

**Audio crackles or drops out.**
Pick a more stable latency preset. The *Latency & diagnostics* section shows
the buffer fill, underruns, and the largest gap between packets.

**Audio is choppy only while the screen is off.**
Make sure battery optimization is disabled for MicDroid, and try Voice mode to
compare.

**Nothing reaches Discord or OBS.**
Check that the program uses **CABLE Output** as its microphone, and that both
CABLE devices are set to 48000 Hz in the Windows sound settings.

## Building from source

**Desktop (Rust):** needs the stable MSVC toolchain and the Visual Studio C++
build tools.

```sh
cd desktop-rust
cargo build --release
cargo test
cargo clippy --all-targets
```

Debug builds keep a console window. To log buffer fill, drift, and packet timing
every 5 seconds, set `RUST_LOG=micdroid=debug`.

**Android (Kotlin):** needs JDK 17+, Android SDK platform 37.1, NDK 28, and
CMake 3.22. The NDK builds a small C wrapper around AAudio.

```sh
cd android-kotlin
gradlew testDebugUnitTest lintDebug assembleDebug
```

### Test tools

```sh
# Fake USB phone: a sine wave with simulated clock drift
python tools/sine_sender.py --freq 1000 --seconds 10 --drift-ppm 300

# Fake Wi-Fi phone (pairs, encrypts) over a simulated bad network
python tools/wifi_sender.py --seconds 30 --loss 2 --jitter 40 --spike-ms 150

# Start or stop streaming from the PC (permissions already granted)
adb shell am start -n com.local.micdroid/.MainActivity --es source RAW --ez start true
adb shell am start -n com.local.micdroid/.MainActivity --ez stop true

# The phone logs capture timing every 5 seconds
adb logcat -s MicDroid:*

# Dropout and click report for a recording of CABLE Output (needs numpy)
python tools/analyze_wav.py recording.wav
```

`wifi_sender.py` needs the `cryptography` package.

## Project layout

| Path | Contents |
|---|---|
| [`desktop-rust/src`](desktop-rust/src) | Windows receiver. `main.rs` is the entry point; `server.rs` handles USB (v1) and `net.rs` Wi-Fi (v2); `playout.rs` and `resample.rs` do buffering and drift correction; `crypto.rs` and `pairing.rs` handle security; `ui.rs` and `tray.rs` are the window and tray |
| [`android-kotlin/app/src/main`](android-kotlin/app/src/main) | Android app. `AudioStreamer.kt` runs capture and connections; `PcLink.kt` has the USB and Wi-Fi links; `Pairing.kt`, `Crypto.kt`, and `Discovery.kt` handle pairing and finding the PC; `MainActivity.kt` is the Compose UI; `cpp/` is the AAudio wrapper |
| [`docs/PROTOCOL.md`](docs/PROTOCOL.md) | Wire protocols: v1 (USB) and v2 (Wi-Fi handshake, encryption, discovery) |
| [`docs/WIFI_PLAN.md`](docs/WIFI_PLAN.md) | Wi-Fi design, phases, and test results (Turkish) |
| [`tools/`](tools) | Install script, fake phones, WAV analyzer |

## Status and roadmap

USB streaming is stable. Wi-Fi works with pairing, encryption, discovery, and
Auto switching. Each was tested on one phone and one PC.

Not done yet:
- Opus with FEC. It was deferred because a 5 GHz network showed no loss and raw PCM
  adds no codec delay. It will come back if lossy networks turn out to matter.
- Pairing by QR code, for phones that never connect by USB.
- Longer soak runs (30 min or more), and real cable-unplug tests.

## License

[MIT](LICENSE)
