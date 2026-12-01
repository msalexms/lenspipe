# Development

How LensPipe is built, tested and released. For using the app, see the [README](../README.md).

## Run from source

Requires Node.js `20+`.

```sh
npm install
npm run build
npm start          # https://localhost:8443/control
npm run dev        # rebuilds server and pages on change
```

| Variable | Default | Purpose |
| --- | --- | --- |
| `PORT` | `8443` | HTTPS port. If it is busy, the next free port is used (up to 10 tries). |
| `LOG_LEVEL` | `info` | Server log level. |
| `LENSPIPE_DATA_DIR` | repo folder / user data folder (desktop) | Where `certs/` and `diagnostics/` are stored. |
| `LENSPIPE_LOCAL_HTTP` | off (`1` in the desktop app) | Also serve plain HTTP on `127.0.0.1`, for a local OBS without certificates. |
| `LOCAL_HTTP_PORT` | `PORT + 1` | Port of that loopback listener. |

The first start creates `certs/`: the private key, the local CA certificate, the list of IPs it covers, and the pairing key. Delete the folder to reset everything, or only `certs/pairing-token` to unpair all devices.

## Project layout

```text
pages/          HTML entry points (control, sender, obs, diag), built to dist/<page>.html
public/         Favicon and audio worklets, copied as-is
src/
  sender/       Phone: capture, WebCodecs encoder, camera controls
  control/      PC studio: preview, settings, connection and OBS dialogs, telemetry
  obs/          OBS Browser source
  diag/         Per-lens format benchmark (/diag)
  amstech-ui/   Shared UI tokens, components and fonts
  receiver.ts   Shared decoder (WebGL2 / Canvas 2D) and PCM audio player
  health.ts     Link / encoder / PC bottleneck detection and suggested fixes
  h264-sps.ts   Rewrites the H.264 SPS to max_num_reorder_frames = 0 (no decoder delay)
  protocol.ts, socket.ts, stream-settings.ts, pairing.ts
server/
  index.ts      Fastify HTTPS (+ loopback HTTP) server, security headers, API routes
  vcam.ts       Starts and stops the virtual camera helper, `/api/vcam`
  relay.ts      WebSocket relay: config cache, zero-copy forwarding, per-receiver backpressure
  network.ts    USB tethering and LAN discovery, Windows firewall check
  certificates.ts, cert-trust.ts, pairing.ts, paths.ts, wire.ts
src-tauri/      Desktop app: window, tray, server supervision, splash and error screen
vcam/           Virtual camera: Rust helper (decode + camera backend) and the Windows driver
scripts/        Tests, sidecar and icon builders
```

## How it works

The phone encodes with WebCodecs (H.264 or HEVC) and sends binary packets over a WebSocket. The PC server relays them, without decoding, to the studio (`/control`) and to OBS (`/obs`), which decode them with WebCodecs.

Every packet starts with a 1-byte tag. Timestamps are big-endian `Float64` microseconds.

| Tag | Payload |
| --- | --- |
| `0x01` | JSON video decoder config and orientation |
| `0x02` | Timestamp + keyframe |
| `0x03` | Timestamp + delta frame |
| `0x04` | JSON audio config (`pcm-s16le`) |
| `0x05` | Timestamp + 16-bit mono PCM |
| `0x10` | JSON control: commands (`set-encoding`, …), state, ping/pong, telemetry, `ack` |

- The relay caches the latest `0x01` / `0x04` so a new receiver starts on the next keyframe.
- Flow control: the relay acknowledges received bytes, and the phone skips frames when more than ~`250 ms` of video is unacknowledged. A slow link drops frames instead of adding delay.
- Each receiver has its own queue (~`200 ms`), so a slow or hidden tab never stalls OBS.

## Virtual camera

The virtual camera is the same stream, shown as a system webcam. A helper process, `vcam/` (`lenspipe-vcam`, Rust), joins the relay on `/ws/vcam` over the loopback HTTP listener, like OBS does, and feeds the system's virtual camera:

```text
phone ─WS→ relay ─WS→ lenspipe-vcam ─stdin→ ffmpeg (decode, rotate, fit) ─stdout→ lenspipe-vcam ─→ camera driver ─→ Teams / Meet / Zoom
```

- `server/vcam.ts` starts it (`POST /api/vcam`, local only, same guard as the certificate install), reads its status lines and restarts it if it dies. The on/off choice is kept in `vcam.json` in the data folder.
- The helper converts the phone's frames from length-prefixed NAL units (`avcC` / `hvcC`) to Annex B for ffmpeg, which outputs BGR pictures. Rotation and mirroring from the phone are applied by ffmpeg's filters, and the picture is fitted into the camera's fixed 1920 × 1080 frame.
- Only the newest decoded picture is kept: a slow app sees the present late, never the past. With no app on the camera for 5 s, the helper turns the video subscription off (`video-subscription`) and stops ffmpeg. The delay matters: Chrome, Meet and Teams open and close the camera several times while starting, and each restart would wait for a keyframe.
- **Windows:** the driver is a DirectShow source filter, a patched copy of [softcam](https://github.com/tshino/softcam) (see `vcam/windows/README.md`), registered under `HKCU` so no administrator rights are needed. The helper writes pictures into the shared memory the filter reads. Only 64-bit apps see it.
- **Phone microphone:** a call app takes its microphone from a sound device, and creating one needs a signed kernel driver. So `vcam/src/audio/` plays the phone's PCM (`AUDIO_CHUNK`, mono 16-bit) into one end of a virtual audio cable the user installs (VB-CABLE: the output device whose name contains `CABLE Input`, WASAPI through `cpal`), and apps use the other end as their microphone. A resampler and a short jitter buffer (40 ms to start, 250 ms at most) sit between the network and the device. The server tells the helper which device to use with one-line commands on its stdin (`audio-device <name>`, `audio-off`); the helper keeps trying until the device exists. `lenspipe-vcam audio-devices` lists the output devices, and `lenspipe-vcam audio-test --audio-device <name>` opens one and plays a second of silence.
- **macOS and Linux:** not implemented. `vcam/src/backend/` has one module per system behind the `Camera` trait; Linux would use `v4l2loopback`, macOS a Camera Extension (which needs Apple signing).

Building needs Rust, and on Windows the Visual Studio Build Tools (C++ workload). The ffmpeg that ships with the app is pinned in `scripts/fetch-ffmpeg.mjs`.

```sh
npm run build:vcam     # driver, helper and ffmpeg (Windows); also part of tauri:dev / tauri:build
npm run test:vcam      # end to end: fake phone → server → helper → camera, filmed by ffmpeg and Chrome
cargo test --manifest-path vcam/Cargo.toml
```

| Variable | Purpose |
| --- | --- |
| `LENSPIPE_VCAM_DIR` | Folder with `lenspipe-vcam`, `ffmpeg` and the driver. Default: next to the server (installed app), or the build outputs under `vcam/` (repository). |
| `LENSPIPE_VMIC_DEVICE` | Part of the name of the output device to play the phone mic into (default `CABLE Input`). |
| `LENSPIPE_FFMPEG` | ffmpeg to use instead of the one in that folder (default: `ffmpeg` on the PATH when running from the repository). |

Running from source needs `LENSPIPE_LOCAL_HTTP=1`: the helper has no TLS and joins over the loopback listener.

## Desktop app

The Tauri app runs the server as a sidecar: `server/` bundled by esbuild into a Node single-executable (`npm run build:sidecar`). The server prints `LENSPIPE_READY {json}` when it listens; the app then opens the studio. If the server stops, the app restarts it up to 3 times in 2 minutes, then shows an error screen with **Try again**.

```sh
npm run tauri:dev      # build pages + sidecar, run the app
npm run tauri:build    # installers in src-tauri/target/release/bundle/
```

## Tests

```sh
npm run typecheck
npm test               # unit suites: receiver, SPS, health, pairing, orientation, formats, paths, cert trust, virtual camera paths
npm run test:desktop   # desktop-mode server (add --binary <path> to test a built sidecar)
```

With the server running (`npm start`):

```sh
npm run test:relay     # pages, relay, acknowledgements, control round-trip
npm run test:ui        # headless Chrome layout checks (CHROME_PATH to pick the browser)
npm run test:audio     # audio playback under bursty delivery
npm run measure:pc     # PC decode + draw time while streaming
```

`npm run screenshots` regenerates the README images in `docs/screenshots/` from a real stream: it starts its own server, and headless Chrome plays the phone with a fake camera showing `scripts/assets/demo-scene.svg`. It needs a build, Chrome and `ffmpeg` (or `FFMPEG`). Addresses and the pairing key shown are demo values.

CI (`.github/workflows/ci.yml`) runs typecheck, unit, helper, desktop and relay tests on every pull request and push to `main`.

Camera and encoder changes must be checked on a real phone: desktop browsers cannot emulate phone lenses or hardware encoders.

## Release

1. Update the version in `package.json`, `src-tauri/tauri.conf.json`, `src-tauri/Cargo.toml`, `vcam/Cargo.toml` and the About dialog in `pages/control.html` (numbers only, e.g. `1.1.0`: the Windows MSI rejects pre-release labels), and add the changes to `CHANGELOG.md`.
2. Push a `v<version>` tag. `desktop-build.yml` tests the server binary on each OS, builds every installer and attaches them to a draft GitHub release.
3. Review the draft and publish it.
