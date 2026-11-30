# Changelog

All notable changes to Editor Helper are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
semantic versioning.

## [Unreleased]

### Added
- Update signatures: a release is now offered only if CI published the
  installer, its `.sha256` and a `.sig` (ECDSA P-256). The client verifies the
  signature with a key built into the app; it binds the version, file hash and
  file name, so a swapped installer or an old build passed off as new is
  rejected. Tool: `Tools/UpdateSigner`; key handling is in `docs/RELEASING.md`.
- One-click update: the installer has an `--update` mode (no wizard, installs
  over the current folder, waits for the app to exit, starts the new version).
- Transactional installation: files are staged and verified, then swapped in;
  any failure restores the previous version, and an installer killed halfway
  finishes the rollback on its next start. An install manifest lets upgrades
  remove files that no longer ship and lets uninstall remove only what was
  installed.
- Installer safety: single-instance guard, system requirement checks (64-bit
  Windows 10+, free space, no drive root or system folder).
- Update downloads go to a `.part` file with retries on network failures.
- Web admin panel: sign in with Telegram (the old admin token works only in
  Development).
- Installer test suite (`Setup/tests`), update security tests for client and
  server, CI jobs for the server, the installer and repository checks.

- Simpler and safer sign-in: press "Sign in", then Start in Telegram, and the
  app signs in by itself on a known device (no code to type). On a new device
  the bot shows six numbers and you tap the one shown in the app window. The
  server decides from the device binding: another device for a bound account
  is refused, the device id is required at every step, and only the device that
  started a login can finish it (a leaked request id is useless). Stale
  challenges and old sessions are purged.
- Server and admin hardening (details in `docs/HARDENING.md`): the owner
  gets a 4-hour session; the owner
  is alerted in Telegram on every sign-in and blocked attempt, with a
  "close all my sessions" button; security headers and a nonce-based CSP for
  the admin page; optional network allow-list for the admin
  (`EDITORHELPER_ADMIN_ALLOWED_IPS`); the server refuses to start with
  development login or the static admin token in production; data folder
  permissions on Linux.

### Fixed
- Logging in without a device id skipped the device-binding check for every
  account except the owner, so the binding could be bypassed with a direct API
  request. A device id is now mandatory and bound to the login.
- Publishing the server copied the local `server-data` folder (including
  `secrets.json` with the Telegram token) into the release output. It is now
  excluded, and CI checks the publish output for local data.
- Beta builds were treated as their stable number (the assembly version drops
  the `-beta.N` suffix), so a beta user was never offered the stable release.
  The app now reads the informational version.
- Prerelease ordering compared suffixes as text (`beta.10` older than
  `beta.9`). Client, server and installer now share one SemVer implementation.
- The client wrote downloaded files to whatever path the server named
  (`..\..\x`, `C:\x`); file names are now reduced to a plain name. An existing
  file with a wrong checksum is re-downloaded instead of trusted.
- Plain HTTP to a non-local server is refused for session, updates and
  downloads (the session token is never sent over it).
- Logging out with the server offline left the token on disk.
- The web admin panel script had lost a function declaration and did not run
  at all.
- Request body limits were applied only when rate limiting was enabled and
  skipped for banner uploads; they are now always on.
- The update rate limiter could be bypassed with random bearer tokens; it now
  also counts per address. Update endpoints are rate limited. Added support for
  running behind a reverse proxy (`EDITORHELPER_BEHIND_PROXY`).
- The server queried GitHub on every update request; release lists are cached
  (default 2 minutes, stale data is served if GitHub is down). Access rights are
  still checked on every request.
- The installer version came from a second, hand-edited `Version`; it is now
  the client's.

### Changed
- Project layout: the installer is fully separated from the client. Installer
  sources (`EditorHelper.Setup`, SFX stub, PackTool), the build script
  (`pack-installer.cmd`), intermediate build files and the distributable
  output now live in the sibling `Setup` folder; the client tree contains
  only client sources and its payload publish. `pack-installer.cmd` reads the
  client payload from `Editor Helper Client\Release\payload` by a relative
  path, so no step of the process builds the installer inside the client
  tree and the installer never ends up in the client payload.
- CI and release workflows moved to the repository root and updated for the
  new layout (`Editor Helper Client\...`, `Setup\...`).

### Removed
- Legacy Inno Setup script (`Release\installer.cmd`, referenced a
  `setup.iss` that no longer exists) and the superseded PowerShell payload
  packer (`Release\pack-payload.ps1`).

## [0.4.0] — 2026-10-20

First public release with the self-update system.

### Added
- Two update channels with server-side gating: Stable for everyone, Beta only
  for users granted the `is_beta_tester` flag by the server Owner. Beta
  metadata and files are never sent to unauthorized users; the grant/revoke
  is audited and takes effect immediately.
- Update check and installer download flow through the server
  (`/api/v1/updates/check`, `/api/v1/updates/download`): the server reads
  GitHub releases (public repo for Stable, private repo for Beta with a
  read-only token) and authorizes every request per user.
- Updates page in Settings: current and available version, release notes,
  byte-accurate download progress, checksum verification, install-and-restart.
- Self-update from GitHub Releases: version check over HTTPS, release notes,
  installer download with byte-accurate progress, SHA-256 verification
  against the `.sha256` release asset, installer launch. Stable and Beta
  channels (opt-in prereleases) in Settings → Updates.
- Release pipeline: GitHub Actions CI (client + server suites on push/PR) and
  a tag-triggered release workflow that builds the installer, computes its
  checksum and publishes both to GitHub Releases.
- Rate limiting on the server: sliding window per route tier (catalog, auth
  completion, auth polling, admin), per-session keys for admin routes,
  configurable via environment variables.
- Request body size limits on the server: 256 KB for JSON endpoints, 5 MB
  banners, 50 MB Telegram uploads, 100 MB file uploads, with the Kestrel
  ceiling aligned to the largest tier.
- Windows installer (Inno Setup): shortcuts, Add/Remove Programs entry,
  upgrade-over-install, uninstall preserving user data.
- User data relocated to `%LOCALAPPDATA%\EditorHelper` — the app now works
  from `Program Files` without admin rights; legacy portable state migrates
  automatically on first run.

### Changed
- Release builds default to the remote server catalog instead of the bundled
  demo data; the API URL is a build parameter (`Release\publish.cmd <url>`).
- Demo `Data/` files and debug artifacts (PDB) are excluded from release
  payloads and verified absent by the pipeline.
- Deterministic release builds (project paths stripped from IL).

## [0.3.0] — 2026-10-18

### Added
- In-app Admin Panel (Owner role, server-enforced): card CRUD, publishing
  workflow (draft/published/hidden), duplication, deletion with
  confirmation, banner and archive uploads, three file sources (server
  file, external HTTP URL, Telegram document), live card preview matching
  the catalog rendering.
- Resource detail pages open inside the main window instead of a separate
  dialog, with a back-to-catalog button.
- Manual installation instructions render as an in-page overlay.
- Server: catalog draft/publish lifecycle, publish-time file availability
  checks, additional links normalization, banner endpoints.

## [0.2.0] — 2026-10-12

### Added
- Telegram login for accounts: one-time codes confirmed by the single bot,
  channel membership check, account binding to one device (DPAPI key,
  hash-only on the server), unbind flow with rate limiting.
- Roles: User / VIP / Owner; Owner determined by server configuration only.
- Server-backed favorites; audit log for admin actions; session revocation.
- SSRF protection for external file sources.

## [0.1.0] — 2026-10-04

### Added
- Initial release: WPF client with the Premium Cosmic UI, local catalog,
  search and filters, downloads with checksums and retries, safe
  installation into Adobe folders, favorites, settings.
- ASP.NET Core catalog server with the web admin panel and Telegram
  channel file storage.
