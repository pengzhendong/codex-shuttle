# Release and install flow

Codex Shuttle does not compile or redistribute Codex. It uses the official,
versioned packages published by OpenAI and releases only Shuttle's macOS and
Windows CLIs plus the Linux and macOS shims.

## Automatic Shuttle releases

1. Every day, GitHub Actions discovers stable OpenAI `rust-vX.Y.Z` tags at or
   above the baseline in `runtime/codex-versions.txt`.
2. It selects the newest version without a matching
   `v<shuttle-version>-codex.<codex-version>` Shuttle release, so a new
   workspace version immediately covers the current Codex version and older
   unpublished versions are backfilled by later daily runs.
3. The workflow verifies that OpenAI published official packages for Linux
   x86_64, Linux arm64, Apple Silicon macOS, and Intel macOS. Formatting, Clippy,
   and all workspace tests run natively on macOS ARM64, macOS x64, Windows x64,
   Linux x64, and Linux ARM64. Real-package SSH end-to-end tests run on all four server targets.
4. It publishes two macOS CLIs, one Windows CLI, four remote shims, and
   `SHA256SUMS`. No Codex source is
   checked out and no Codex runtime is compiled or stored by Shuttle.

A failed build creates no partial release and is retried by the next scheduled
run. `workflow_dispatch` can publish a specific stable version. Older releases
remain available for older desktop-bundled Codex versions.

The supported runner, Rust target, architecture alias, CLI asset, and shim
asset mapping lives in `crates/cxs-install/data/platforms.json`. The installer
and both CI workflows consume that manifest so a platform cannot be added to
only one stage of the release process.

## crates.io

The workspace crates are also published to crates.io so users with a Rust
toolchain can run `cargo install cxs-cli`. The `Publish crates.io` workflow
(`.github/workflows/publish-crates.yml`) publishes the current workspace version
in dependency order after CI passes on `master` or after a Release run succeeds,
using the `CARGO_REGISTRY_TOKEN` repository secret. It skips crates whose
version already exists on crates.io, so retries are safe, and it waits until a
GitHub Release tagged `v<workspace-version>-codex.*` exists for the current
workspace version.

crates.io versions follow the workspace crate version, not the Codex runtime
version. Routine Codex version releases at the same workspace version do not
publish a new crates.io version; bump `[workspace.package] version` and the
`cxs-*` versions in `[workspace.dependencies]` together only when Shuttle crate
code changes. Release tags carry both versions
(`v<workspace-version>-codex.<codex-version>`); binaries installed from
crates.io have no `CXS_RELEASE_TAG` baked in, so at install time they resolve
the newest published GitHub Release whose tag starts with
`v<workspace-version>-codex.` and download the shim assets from that tag.

To publish manually:

```bash
cargo login
for crate in cxs-core cxs-mux cxs-ssh cxs-install cxs-sessions cxs-bridge cxs-probe cxs-shim cxs-cli; do
  cargo publish --locked -p "$crate"
done
```

crates.io versions are immutable: bump `[workspace.package] version` and the
`cxs-*` versions in `[workspace.dependencies]` together before publishing a new
version of an already-published crate. The workspace version must already have
a matching `v<workspace-version>-codex.*` GitHub Release so crates.io builds can
download the shim; use `workflow_dispatch` on `Release` or let the daily
schedule create one first.

## Install and activation

1. `cxs install` reads the Codex version bundled with ChatGPT Desktop, derives
   its public source baseline, and detects the remote operating system and architecture.
2. It selects OpenAI's immutable
   `rust-v<version>/codex-package-<target>.tar.gz` and
   `codex-package_SHA256SUMS` assets.
3. By default the SSH host downloads and verifies the official package while
   the desktop uploads the small Shuttle shim. If the remote download fails,
   the desktop automatically downloads and verifies the same Codex package and
   uploads it over SSH. `--local-download` forces that desktop path immediately.
4. The installer extracts to a private staging directory and checks the
   official Codex binary, code-mode host, ripgrep, Linux bubblewrap when applicable, exact version,
   and `exec-server` entry point before atomically switching `current`. It also
   records the extracted Codex digest so later `doctor` runs detect changes.
5. `cxs up` starts one SSH stdio session. The shim starts official Codex's Exec
   Server and restricted Host App Servers; the local App Server remains the
   authority for the real thread and account state.
6. A profile becomes ready only after live environment registration, remote
   command execution, and a remote directory read succeed.

The official package is not installed system-wide. It lives under
`~/.local/lib/codex-shuttle/releases/`, while `~/.local/bin/codex` remains the
Shuttle shim expected by the desktop SSH bootstrap.
