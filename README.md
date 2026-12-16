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
* Unplugging or replugging the cable and restarting either app reconnects
  automatically. The PC app re-creates the `adb reverse` tunnel by itself.

## Components

| Folder | What |
|---|---|
| `desktop-rust/` | Windows receiver: egui window, TCP server, ADB watcher, audio output |
| `android-kotlin/` | Android app: Compose UI, foreground service, `AudioRecord` streamer |
| `docs/PROTOCOL.md` | Wire protocol (16-byte hello + `PMOK`/`PMER` reply + raw PCM) |
| `docs/PLAN.md` | Original design notes (Turkish) |
| `tools/sine_sender.py` | Fake phone for testing the desktop side without a device |

## Setup

### PC (Windows)

1. Install [VB-Cable](https://vb-audio.com/Cable/).
2. Make sure `adb` is available: on `PATH`, next to `usbmic.exe`, in
   `%LOCALAPPDATA%\Android\Sdk\platform-tools`, or installed via
   `winget install Google.PlatformTools`.
3. Build and run:
   ```sh
   cd desktop-rust
   cargo build --release
   target\release\usbmic.exe
   ```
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

# android (JDK 17+, compileSdk 37.1)
cd android-kotlin && gradlew testDebugUnitTest lintDebug assembleDebug
```

Debug builds of the desktop app keep a console window. Set
`RUST_LOG=usbmic=debug` to log buffer fill and drift statistics every 5 s.

## License

MIT
