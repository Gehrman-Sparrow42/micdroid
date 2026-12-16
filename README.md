# USB Mic

Use an Android phone as a low-latency, ad-free microphone on Windows over a
USB cable.

```
Phone mic --AudioRecord--> TCP 127.0.0.1:5000 --adb reverse (USB)--> PC app --cpal/WASAPI--> VB-Cable "CABLE Input"
                                                                                                   |
                                         Discord / OBS / Zoom use "CABLE Output" as microphone <---+
```

* Raw 48 kHz mono 16-bit PCM, no compression (about 94 KB/s, trivial over USB).
* About 30 ms jitter buffer (adjustable), with adaptive drift correction instead of
  dropping samples, so there are no periodic clicks.
* The phone keeps streaming with the screen off (microphone foreground service and wake lock).
  On MediaTek/HyperOS phones, the normal capture path delivers audio in ~200 ms
  batches while the screen is off, which sounds choppy. **Mic** and **Raw**
  therefore capture through AAudio low-latency (fast/MMAP path), and **Voice**
  uses the VoIP path. Both stay smooth with the screen off. The PC also raises
  its jitter buffer automatically if audio ever arrives in bursts.
* Unplugging or replugging the cable and restarting either app reconnects
  automatically. The PC app re-creates the `adb reverse` tunnel by itself.
* The PC app lives in the notification area (tray) and starts with Windows. The
  icon colour shows the state: grey = no phone, amber = waiting, green = streaming,
  red = muted or error. Left click opens the window; right click opens a menu with
  Mute, Start with Windows, and Quit.
* The window has an FPS limit (10, 15, 30, or 60; default 30). A minimized or closed window is not
  rendered at all.
* Optional processing, off by default and free when off:
  * **Noise gate**: silences the mic below a threshold.
  * **Hard limiter**: Premiere-style input boost, maximum amplitude, and release,
    with 5 ms look-ahead. The output never exceeds the ceiling.

## Components

| Folder | What |
|---|---|
| `desktop-rust/` | Windows receiver: tray icon, egui window, TCP server, ADB watcher, DSP, audio output |
| `android-kotlin/` | Android app: Compose UI, foreground service, `AudioRecord` streamer |
| `docs/PROTOCOL.md` | Wire protocol (16-byte hello + `PMOK`/`PMER` reply + raw PCM) |
| `docs/PLAN.md` | Original design notes (Turkish) |
| `docs/WIFI_PLAN.md` | Wi-Fi support: design and implementation plan (Turkish, not implemented yet) |
| `tools/sine_sender.py` | Fake phone for testing the desktop side without a device |
| `tools/install-desktop.bat` | Build the release exe, install it to `dist\`, and (re)start it |

## Setup

### PC (Windows)

1. Install [VB-Cable](https://vb-audio.com/Cable/).
2. Make sure `adb` is available: on `PATH`, next to `usbmic.exe`, in
   `%LOCALAPPDATA%\Android\Sdk\platform-tools`, or installed via
   `winget install Google.PlatformTools`.
3. Build, install, and start it with `tools\install-desktop.bat`. This copies
   the exe to `dist\usbmic.exe`, which the "Start with Windows" entry points at,
   so later rebuilds do not clash with the running copy. Closing the window
   keeps the app running in the tray; use **Quit** (window or tray menu) to stop it.
   Settings are stored in `%LOCALAPPDATA%\usbmic\settings.json` and the log in
   `usbmic.log` in the same folder.
4. In Discord, OBS, or any other app, choose **CABLE Output (VB-Audio Virtual Cable)** as the
   microphone.

### Phone

1. Turn on Developer options, then **USB debugging**. On Xiaomi/HyperOS, also turn on
   **Install via USB**.
2. Build and install:
   ```sh
   cd android-kotlin
   gradlew assembleDebug
   adb install -r app/build/outputs/apk/debug/app-debug.apk
   ```
3. Open **USB Mic** and press **Start**. On Xiaomi phones, also disable battery
   optimization for the app (the app shows a button for this).

## Development

```sh
# desktop
cd desktop-rust && cargo test && cargo clippy --all-targets

# end-to-end without a phone (desktop app running)
python tools/sine_sender.py --freq 1000 --seconds 10 --drift-ppm 300

# android (JDK 17+, compileSdk 37.1, NDK 28 + CMake 3.22 for the AAudio wrapper)
cd android-kotlin && gradlew testDebugUnitTest lintDebug assembleDebug

# start streaming from the PC (permission must already be granted)
adb shell am start -n com.local.usbmic/.MainActivity --es source RAW --ez start true

# screen-off check: per-5 s capture timing from the phone
adb shell cmd power sleep
adb logcat -s UsbMic:*        # look for "stats screen=OFF ... maxReadGap"
python tools/analyze_wav.py recording.wav   # per-second dropout/click report (numpy)
```

Debug builds of the desktop app keep a console window. Set
`RUST_LOG=usbmic=debug` to log buffer fill and drift statistics every 5 s.

## License

MIT
