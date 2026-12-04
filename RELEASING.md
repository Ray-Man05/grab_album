# Releasing Download Album

The app updates itself with Tauri's signed updater. Each release publishes the
normal installers plus an update manifest (`latest.json`) and `.sig` files to
GitHub Releases. Installed copies check that manifest at startup.

`yt-dlp` and `ffmpeg` are not part of the app bundle. The app downloads and
updates them itself, so a release only needs the Tauri binary.

## One-time setup

### 1. Point the updater at the real repository

`src-tauri/tauri.conf.json` currently uses:

```json
"endpoints": [
  "https://github.com/rayane/download-album/releases/latest/download/latest.json"
]
```

Change `rayane/download-album` to the actual GitHub owner/repository. The
`latest.json` asset is read from the **latest published** release, so do not
leave releases as drafts once users are on the app.

### 2. Signing key

Updater artifacts must be signed. A development keypair was generated for this
checkout:

- Private key: `%USERPROFILE%\.tauri\download-album.key`
- Public key: `%USERPROFILE%\.tauri\download-album.key.pub`
- Development password: `download-album-release`

The public key is already in `tauri.conf.json`. **Generate your own keypair
before the first public release** and replace both the key and the password:

```powershell
cargo tauri signer generate -w $env:USERPROFILE\.tauri\download-album.key
```

Add these repository secrets under **Settings → Secrets and variables →
Actions**:

| Secret | Value |
|---|---|
| `TAURI_SIGNING_PRIVATE_KEY` | The full contents of `download-album.key` |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | The key password |

The private key must never be committed. Losing it (or its password) means
existing installs cannot accept future updates and users must reinstall once.

### 3. Release workflow

`.github/workflows/release.yml` builds Windows, Linux and macOS (universal)
artifacts with `tauri-action` and creates a draft release containing the
installers, `.sig` files and `latest.json`.

## Cutting a release

1. Bump the version in **both** places:
   - `src-tauri/tauri.conf.json` → `"version"`
   - `src-tauri/Cargo.toml` → `[package] version`
2. Run the checks:

   ```powershell
   cargo test --release --manifest-path src-tauri/Cargo.toml
   cargo build --release --manifest-path src-tauri/Cargo.toml
   node --check src/frontend/main.js
   ```

3. Commit, then tag and push:

   ```powershell
   git tag v0.2.0
   git push origin master --tags
   ```

4. Wait for the workflow, smoke-test the draft installers, then **publish** the
   release. Publishing is what makes it visible to `latest.json`.

## Local bundle

A local `cargo tauri build` also creates updater artifacts, so it needs the
signing key:

```powershell
$env:TAURI_SIGNING_PRIVATE_KEY = Get-Content "$env:USERPROFILE\.tauri\download-album.key" -Raw
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = "download-album-release"
cargo tauri build
```

A plain `cargo build --release` does not sign anything and is enough for normal
development.

## Tool updates

- **yt-dlp** is checked at most once per `[tools] update_interval_hours`
  (default 24). The app runs `yt-dlp --update-to stable` on the resolved copy.
  If that copy is a read-only system install, the app downloads a managed copy
  into its data directory and uses that from then on. A failed track also
  triggers one update-and-retry per album.
- **ffmpeg** is used from `PATH` when present. When it is missing, the app
  downloads a BtbN build (with `ffprobe`) into its data directory and verifies
  it against the publisher's SHA-256 sums. macOS has no automatic build yet;
  install it with Homebrew or set `FFMPEG_PATH`.

Both can be tuned in `[tools]` in `src-tauri/config.toml` or the user override
at `%APPDATA%\download-album\config.toml`:

```toml
[tools]
auto_update = true
auto_install_ffmpeg = true
update_interval_hours = 24
```
