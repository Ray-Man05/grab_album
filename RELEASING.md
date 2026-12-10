# Releasing Grab Album

The app updates itself with Tauri's signed updater. Each release publishes the
normal installers, a portable Windows executable, an update manifest
(`latest.json`), and `.sig` files to GitHub Releases. Installed copies check
that manifest at startup.

`yt-dlp` and `ffmpeg` are not part of the app bundle. The app downloads and
updates them itself, so a release only needs the Tauri binary.

## One-time setup

### 1. Repository

The updater endpoint in `src-tauri/tauri.conf.json` points at:

```json
"endpoints": [
  "https://github.com/Ray-Man05/grab_album/releases/latest/download/latest.json"
]
```

If the repository is ever renamed or moved, update that URL. `latest.json` is
read from the **latest published** release, so do not leave releases as drafts
once users are on the app.

### 2. Signing key

Updater artifacts must be signed. The keypair for this repository lives at:

- Private key: `%USERPROFILE%\.tauri\grab_album.key`
- Public key: `%USERPROFILE%\.tauri\grab_album.key.pub`

The public key is committed in `tauri.conf.json`. The private key and its
password are **not** in the repository and must never be. The current key ID is
`3F83018CB5B88CA2` (shown in the public key comment). Keep the password in a
password manager and keep an offline copy of the key and password together;
losing either means installed copies cannot accept updates. To replace the
pair:

```powershell
cargo tauri signer generate -w $env:USERPROFILE\.tauri\grab_album.key
```

Then put the new public key in `plugins.updater.pubkey`.

Add these repository secrets under **Settings → Secrets and variables →
Actions** (or with `gh secret set`):

| Secret | Value |
|---|---|
| `TAURI_SIGNING_PRIVATE_KEY` | The full contents of `grab_album.key` |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | The key password |

The private key must never be committed. Losing it (or its password) means
existing installs cannot accept future updates and users must reinstall once.

### 3. Release workflow

`.github/workflows/release.yml` builds Windows, Linux and macOS (universal)
artifacts with `tauri-action` and creates a draft release containing the
installers, `.sig` files and `latest.json`. On Windows it also attaches the
portable `grab_album.exe`.

`.github/workflows/ci.yml` runs formatting, clippy, tests and the frontend
syntax check on every push and pull request.

## Cutting a release

1. Bump the version in **both** places:
   - `src-tauri/tauri.conf.json` → `"version"`
   - `src-tauri/Cargo.toml` → `[package] version`
2. Run the checks:

   ```powershell
   cargo fmt --manifest-path src-tauri/Cargo.toml -- --check
   cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
   cargo test --manifest-path src-tauri/Cargo.toml --all-targets
   node --check src/frontend/main.js
   ```

3. Commit, then tag and push:

   ```powershell
   git tag v0.1.0
   git push origin master --tags
   ```

4. Wait for the workflow, smoke-test the draft assets, then **publish** the
   release. Publishing is what makes it visible to `latest.json`.
5. Test the update path once per release: install the previous version, start
   it, confirm the title-bar pill shows the new version, install it, and check
   that the app relaunches on the new version. This is the only end-to-end test
   of the signing key and manifest.

## Local bundle

A local `cargo tauri build` also creates updater artifacts, so it needs the
signing key:

```powershell
$env:TAURI_SIGNING_PRIVATE_KEY = Get-Content "$env:USERPROFILE\.tauri\grab_album.key" -Raw
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = "<your-key-password>"
cargo tauri build
```

A plain `cargo build --release` does not sign anything and is enough for normal
development. It produces the portable executable at
`target/release/grab_album.exe`.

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
at `%APPDATA%\grab-album\config.toml`:

```toml
[tools]
auto_update = true
auto_install_ffmpeg = true
update_interval_hours = 24
```
