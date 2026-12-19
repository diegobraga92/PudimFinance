# PudimFinance client

The `desktop/` package contains the React frontend rendered by Tauri on desktop
and Android, and served by nginx for the browser build. Native capabilities live
in `src-tauri/`; shared translations and icon identifiers live in `../shared/`.

## Stack

- Tauri 2 and Rust
- React 18, TypeScript, Vite, Tailwind CSS
- TanStack Query, React Router
- Radix primitives and Recharts
- IndexedDB offline mirror and sync queue
- Android plugin for notification capture, secure storage, biometrics, and spending overview widgets (4×2 / 4×1 / 2×1)

## Development

```bash
cd desktop
npm ci
npm run dev
npm run tauri dev
```

The Vite server runs on port `1420`. The Tauri command requires the platform
dependencies documented by the [Tauri prerequisites](https://tauri.app/start/prerequisites/).
On Debian/Ubuntu, CI installs:

```bash
sudo apt-get install libwebkit2gtk-4.1-dev build-essential curl wget file \
  libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev \
  libgtk-3-dev libsoup-3.0-dev javascriptcoregtk-4.1-dev patchelf
```

## Android

```bash
npm run tauri android init
python3 ../scripts/android-release-setup.py
npm run tauri android build -- --target aarch64 --apk
```

`src-tauri/gen/android` is generated and ignored. The setup script injects
release signing, the optional cleartext-HTTP policy, and the Kotlin version
required by Credential Manager.

The receipt scanner supports four capture paths: NFC-e QR from the Android
camera, NFC-e QR from a picture, receipt OCR from the Android camera, and
receipt OCR from a picture. The Scan receipt shortcuts prefer the camera when
available and fall back to the corresponding picture picker otherwise.

On Android the QR camera path runs in the native plugin
(`NfcQrScanner.kt`), a full-screen CameraX preview with tap-to-focus, pinch zoom
and the flashlight decoded by ML Kit. It reads dense NFC-e codes more reliably
than the WebView `getUserMedia` overlay, which desktop and browser builds keep.
Camera access is declared by the committed native plugin manifest, requested by
the scanner before it opens, and requested by the Android webview when live
capture starts. Browser builds need a secure origin (HTTPS, or localhost) for
live camera access.

CI builds the arm64 APK with the same commands and publishes the
`pudimfinance-android-apk` artifact for main pushes and manual runs. See the
root [Android release instructions](../README.md#android-release-builds) for
signing secrets and OAuth configuration.

## Browser build

`desktop/Dockerfile.web` builds the frontend and `desktop/nginx.conf` serves it.
For production, `deploy/web/Dockerfile` builds an unprivileged static-only image
(`deploy/web/nginx.conf`, no admin/metrics proxying) behind the gateway in
`deploy/gateway/Caddyfile`; see `docs/runbooks/deployment.md`.
The Compose `web` service uses an empty `VITE_API_BASE_URL`, so nginx proxies
`/api`, `/health`, `/metrics`, `/swagger-ui`, and `/api-docs/` to `backend:3000`.

```bash
docker compose up --build web
```

To preview the static build without Docker:

```bash
npm run build
npm run preview -- --host
```

Browser mode uses `localStorage` for session persistence and disables native-only
features with a user-visible Android-only message.

## Generated API types

The source contract is `../api/openapi/openapi.json`. Regenerate the generated
TypeScript definitions after changing backend API annotations:

```bash
npm run generate-types
```

## Verification

```bash
npm run lint
npm run typecheck
npm run build
npm run test:offline
npm run test:android
```

`test:offline` uses `fake-indexeddb` and requires a reachable backend. The
Android smoke test server-side renders the shell and screens without a browser,
backend, or emulator.

For an emulator build/install/launch and native notification smoke test:

```bash
../scripts/run-android.sh --smoke --keep
```

The runner uses `http://10.0.2.2:3000` inside the emulator, preserves the
database, and exits non-zero when the synthetic notification produces neither a
capture prompt nor native `PudimSyncWorker` evidence. The app must be signed in
and capture must be enabled before `--smoke` can pass.

Native Rust checks run separately:

```bash
cd src-tauri
cargo fmt --check
cargo clippy --all-targets -- -D warnings

cd plugins/pudim-android-native
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

## Diagnostics (Logs screen)

`/logs` (Settings → Logs, or the shortcut on the Server screen) shows a merged,
filterable trail of what the app did, which is the only way to debug a **release**
build on a phone: Android apps cannot read their own logcat, and release
WebViews do not print `console` output.

- **WebView side** (`src/lib/app-log.ts`): a bounded ring buffer (500 live, 200
  persisted) fed by a `console` wrapper, `window.onerror`,
  `unhandledrejection`, and explicit `logEvent()` calls in the request layer
  (`api`), sync engine (`sync`), native outbox (`native`), capture provider
  (`capture`) and server probing (`server`). Tokens and passwords are redacted
  before anything is buffered or stored.
- **Native side** (`PudimNativeLogs.kt`): capture prompt decisions, closed-app
  imports, the WorkManager sync pushes and per-operation rejections, read back
  through the `peek_logs` command (`clear_logs` empties it). Records are still
  written to logcat, so `adb logcat -s PudimCapture:I PudimSyncWorker:I` keeps
  working.
- The screen is mobile-first: filters collapse behind a button on phones, rows
  expand inline there (dialog on desktop), **Follow** is opt-in, and long
  payloads wrap inside a scrollable `<pre>` instead of overflowing.

Both commands are part of the plugin's default permission set, together with
`allow-peek-logs` / `allow-clear-logs` in the app capabilities.


## Source layout

```text
src/app/             providers, router, and application shell
src/components/      reusable UI and design-system primitives
src/features/        screen-specific components and state
src/notifications/   capture parser, inbox, provider, native bridge
src/offline/         IndexedDB mirror, connectivity probe, sync engine
src/lib/             API client, auth, server config, utilities
src-tauri/            Rust core and Android plugin
```

The OpenAPI-generated `src/lib/api-types.ts` file should be regenerated rather
than edited manually.