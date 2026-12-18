# USB Mic

Use your Android phone as a low-latency microphone for Windows, over a USB cable
or (experimental) Wi-Fi.

USB Mic streams uncompressed audio from the phone to a small tray app on the PC,
which plays it into a virtual audio device. Any program that accepts a microphone
(Discord, OBS, Zoom, Teams, games) can then use the phone as its input. There are
no ads, no time limits, no account, and no network connection involved.

```
 Android phone                           Windows PC
┌──────────────────────┐   USB cable   ┌──────────────────────────────┐
│ Microphone           │  adb reverse  │ usbmic.exe (tray)            │
│   AAudio/AudioRecord ├──────────────►│   jitter buffer              │
│   48 kHz mono PCM    │  TCP :5000    │   drift correction           │
│   foreground service │               │   gate / limiter (optional)  │
└──────────────────────┘               │   WASAPI ──► CABLE Input     │
                                       └──────────────┬───────────────┘
                                                      │ VB-Cable
                                  Discord, OBS, ... ◄─┘ "CABLE Output"
```

## Features

- **Low latency, lossless audio.** 48 kHz, 16-bit mono PCM with no compression,
  sent in 10 ms packets. The default jitter buffer is 30 ms and is adjustable.
- **No clicks from clock drift.** The phone's and the PC's audio clocks never run
  at exactly the same speed. Instead of dropping or repeating samples, the
  receiver resamples by up to ±0.5 % to keep the buffer at its target.
- **Works with the screen off.** Streaming runs in a microphone foreground
  service with a wake lock. Some phones (observed on MediaTek/HyperOS) batch
  normal microphone capture into ~200 ms chunks while the screen is off. USB Mic
  avoids this by using AAudio's low-latency path for the Mic and Raw modes and
  the VoIP path for Voice mode. Android's scheduled app backup is disabled for
  the app, because the backup kills the app's process and would end long
  sessions. If the system kills the app for some other reason, opening it
  resumes streaming.
- **Three capture modes on the phone:**
  - *Voice*: the phone's noise suppression and echo cancellation, best for calls.
  - *Mic*: standard microphone tuning.
  - *Raw*: unprocessed audio without automatic gain, for recording and OBS.
- **Hands-off connection.** The PC app watches for the phone and sets up the
  `adb reverse` tunnel itself. Unplugging the cable or restarting either app
  reconnects automatically.
- **Tray app.** Starts with Windows and stays in the notification area. The icon
  colour shows the state: grey for no phone, amber for waiting, green for
  streaming, red for muted or error. Left-click opens the window; right-click
  offers Mute, Start with Windows, and Quit.
- **Optional processing**, off by default and costing nothing while off:
  - *Noise gate* that silences the input below a threshold.
  - *Hard limiter* with input boost, output ceiling, release time, and 5 ms
    look-ahead. The output never exceeds the ceiling.
- **Light on resources.** The window has an FPS cap (10, 15, 30, or 60; default
  30) and is not rendered at all while minimized or hidden in the tray.

- **Wi-Fi mode (experimental).** Audio over UDP with packet re-ordering, loss
  concealment, optional redundant packets, and a buffer that adapts to the
  measured network jitter. Off by default on the PC. Only paired phones can
  connect, and the audio is encrypted (AES-GCM). See [Wi-Fi](#wi-fi-experimental).
- **Latency presets.** Low latency, Balanced, Stable, or Custom.

## Requirements

| Component | Requirement |
|---|---|
| PC | Windows 10 or 11 |
| Virtual audio device | [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) (free) |
| ADB | Android platform-tools (`winget install Google.PlatformTools`) |
| Phone | Android 9 (API 28) or newer, with USB debugging enabled |
| Cable | Any USB data cable |

There are no prebuilt binaries yet, so both apps are built from source (see
[Building from source](#building-from-source)).

## Getting started

### 1. Prepare the PC

1. Install VB-Cable and reboot if the installer asks you to.
2. Install ADB. The app looks for `adb.exe` on `PATH`, next to `usbmic.exe`, and
   in `%LOCALAPPDATA%\Android\Sdk\platform-tools`.
3. Build and install the desktop app:
   ```bat
   tools\install-desktop.bat
   ```
   This builds a release binary, copies it to `dist\usbmic.exe`, and starts it.
   The app appears in the notification area.

### 2. Prepare the phone

1. Enable **Developer options**, then turn on **USB debugging**. On Xiaomi,
   Redmi, and POCO phones, also turn on **Install via USB**.
2. Connect the phone and accept the "Allow USB debugging" prompt.
3. Build and install the app:
   ```sh
   cd android-kotlin
   gradlew assembleDebug
   adb install -r app/build/outputs/apk/debug/app-debug.apk
   ```
4. Open **USB Mic** and grant the microphone and notification permissions.
5. If the app shows a battery optimization warning, tap **Disable optimization**.
   On Xiaomi/HyperOS this keeps the system from stopping the stream in the
   background.

### 3. Stream

1. Press **Start** on the phone. The phone shows "Streaming to PC" and the tray
   icon turns green.
2. In the program you want to use, select **CABLE Output (VB-Audio Virtual Cable)**
   as the microphone.

You can lock the phone; streaming continues.

## Wi-Fi (experimental)

1. In the PC window, turn on **Allow Wi-Fi connections**.
2. Pair the phone once: connect it with the USB cable (as in
   [Getting started](#getting-started)), choose **Auto** or **Wi-Fi** under
   Connection, and press **Start**. The phone pairs through the cable by itself; the PC
   window lists it under **Paired phones**.
3. From then on the cable is not needed: press **Start** on the same network
   and the phone finds the PC by itself. Leave the address field empty, or
   type the address the PC window shows if finding it fails.
   In **Auto** (the default) the phone streams over the cable while it is
   plugged in, moves to Wi-Fi when you unplug it, and back to USB within a
   few seconds of plugging it in again.
4. If the phone cannot connect, the Windows network profile is probably
   "Public". Set it to "Private" or allow USB Mic in Windows Firewall
   (TCP 5000, UDP 5001).

The PC wired to the router gives the best results; a 5 GHz network is better
than 2.4 GHz. The **Stable** preset sends every frame twice and uses a larger
buffer for busy networks. The phone shows packet loss, jitter, buffer size, and
round-trip time while streaming.

Security: the phone and the PC prove to each other that they hold the key
made at pairing, and every audio packet is encrypted and authenticated with a
fresh key per session; forged or replayed packets are dropped. The PC keeps
the keys encrypted with Windows DPAPI, the phone in the Android Keystore.
**Remove** in the PC's paired list revokes a phone. Details:
[docs/PROTOCOL.md](docs/PROTOCOL.md).

## Configuration

Open the window from the tray icon. Settings are saved automatically.

| Setting | Default | Notes |
|---|---|---|
| Output device | Auto | Uses "CABLE Input" if present, otherwise the system default |
| Gain | 0 dB | Applied before the gate and limiter |
| Latency | Balanced | Low latency / Balanced / Stable / Custom. Sets the buffer range (USB: 15 / 30 / 60 ms minimum); the buffer grows automatically with measured jitter |
| Allow Wi-Fi connections | Off | Listen on the local network (TCP 5000, UDP 5001) |
| Noise gate | Off | Threshold in dBFS |
| Hard limiter | Off | Boost, ceiling, and release |
| FPS limit | 30 | Window redraw cap |
| Start with Windows | On | Starts hidden in the tray |

Files:

- Settings: `%LOCALAPPDATA%\usbmic\settings.json`
- Log: `%LOCALAPPDATA%\usbmic\usbmic.log`

Closing the window keeps the app running in the tray. Use **Quit** in the window
or the tray menu to stop it.

## Troubleshooting

**The phone says "Waiting for PC".**
Make sure the PC app is running (check the tray) and that `adb devices` lists the
phone as `device`, not `unauthorized`. If it is unauthorized, unplug the phone,
plug it back in, and accept the prompt on the phone.

**`adb install` fails with `INSTALL_FAILED_USER_RESTRICTED`.**
On Xiaomi/HyperOS, enable **Install via USB** in Developer options. If you
declined the on-screen install prompt once, the system may cancel later
attempts without asking until you turn the option off and on again.

**The phone says it is not paired with this PC.**
Connect it once with the USB cable (USB debugging on, PC app running) and
press Start; it pairs and then continues over Wi-Fi. This also happens after
**Remove** in the PC window, or after reinstalling either app.

**Audio crackles or drops out.**
Raise the jitter buffer target in the PC window. The *Latency & diagnostics*
section shows the buffer fill, underruns, and the largest gap between packets.

**Audio is choppy only while the phone screen is off.**
Make sure you are on the latest app build and that battery optimization is
disabled for USB Mic. Try Voice mode to compare.

**Nothing reaches Discord or OBS.**
Check that the program uses **CABLE Output** as its microphone, and that both
CABLE devices are set to 48000 Hz in the Windows sound settings.

## Building from source

### Desktop (Rust)

Requires the stable Rust toolchain (MSVC target) and the Visual Studio C++ build
tools.

```sh
cd desktop-rust
cargo build --release
cargo test
cargo clippy --all-targets
```

Debug builds keep a console window. Set `RUST_LOG=usbmic=debug` to log buffer
fill, drift, and packet timing every 5 seconds.

### Android (Kotlin)

Requires JDK 17 or newer, Android SDK platform 37.1, NDK 28, and CMake 3.22. The
NDK builds a small C wrapper around AAudio.

```sh
cd android-kotlin
gradlew testDebugUnitTest lintDebug assembleDebug
```

### Testing tools

```sh
# Fake phone: sends a sine wave to the PC app, with simulated clock drift
python tools/sine_sender.py --freq 1000 --seconds 10 --drift-ppm 300

# Start streaming from the PC (permissions must already be granted)
adb shell am start -n com.local.usbmic/.MainActivity --es source RAW --ez start true

# Screen-off check: the phone logs capture timing every 5 seconds
adb shell cmd power sleep
adb logcat -s UsbMic:*

# Fake Wi-Fi phone (protocol v2) with a simulated bad network
python tools/wifi_sender.py --seconds 30 --loss 2 --jitter 40 --spike-ms 150

# Per-second dropout and click report for a recording of CABLE Output (needs numpy)
python tools/analyze_wav.py recording.wav
python tools/analyze_wav.py recording.wav --tone   # summary for a test tone
```

## Project layout

```
desktop-rust/               Windows receiver
  src/main.rs               entry point, single-instance guard
  src/controller.rs         starts and supervises the worker threads
  src/adb.rs                finds adb, watches for devices, maintains the tunnel
  src/server.rs             TCP listener, USB protocol (v1)
  src/net.rs                Wi-Fi sessions (v2): handshake, control, UDP receiver, discovery
  src/crypto.rs             handshake MACs, AES-GCM audio, replay window
  src/pairing.rs            paired phones and their keys (DPAPI)
  src/measure.rs, drain.rs  clock offset and latency stats; quiet-frame buffer drain
  src/playout.rs            packet re-ordering, recovery, concealment, jitter
  src/latency.rs            latency presets and buffer targets
  src/proto.rs              v2 wire format
  src/pipeline.rs           gain, gate, limiter, metering
  src/resample.rs           drift-correcting resampler, adaptive buffer target
  src/audio.rs              output device selection and audio callback (cpal)
  src/dsp.rs                noise gate and look-ahead limiter
  src/ui.rs, src/tray.rs    egui window and tray icon
android-kotlin/             Android app
  .../AudioStreamer.kt      capture loop, connection thread, reconnects
  .../PcLink.kt             USB (v1) and Wi-Fi (v2) links
  .../Pairing.kt, Crypto.kt pairing over USB, Keystore storage, handshake and encryption
  .../Discovery.kt          finds the PC on the network (UDP broadcast, then unicast)
  .../Capture.kt            AAudio and AudioRecord capture back ends
  .../MicForegroundService.kt
  .../MainActivity.kt       Compose UI
  src/main/cpp/             AAudio JNI wrapper
docs/
  PROTOCOL.md               wire protocols (v1 USB, v2 Wi-Fi)
  WIFI_PLAN.md              Wi-Fi design and implementation plan (Turkish)
  PLAN.md                   original design notes (Turkish)
tools/                      install script, fake phone, WAV analyzer
```

## Protocol

The phone opens a TCP connection to `127.0.0.1:5000`, which `adb reverse`
forwards to the PC. It sends a 16-byte hello (`PMIC`, version, channels, sample
rate, bit depth) and waits for `PMOK` before streaming raw little-endian PCM. The
reply lets the phone tell a running PC app apart from an idle tunnel. See
[docs/PROTOCOL.md](docs/PROTOCOL.md) for details.

## Roadmap

Wi-Fi phases 1, 2, 4 and 5 are in: UDP with latency presets, latency
measurement, pairing over USB with encrypted audio, automatic discovery, and
the **Auto** connection mode (USB while the cable is in, Wi-Fi otherwise).
Next: Opus with FEC and pairing by QR code. Raw PCM stays available as an option. See
[docs/WIFI_PLAN.md](docs/WIFI_PLAN.md).

## License

[MIT](LICENSE)
