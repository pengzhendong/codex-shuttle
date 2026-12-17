use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::thread;

use anyhow::{Context, Result, bail};
use cxs_core::Profile;
use cxs_ssh::{RemoteFacts, batch_command};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const SHUTTLE_RELEASES: &str = "https://github.com/pengzhendong/codex-shuttle/releases/download";
const CODEX_RELEASES: &str = "https://github.com/openai/codex/releases/download";
const EXECUTOR_SHA256_PLACEHOLDER: &str = "CXS_EXECUTOR_SHA256_PLACEHOLDER";
const REMOTE_LAYOUT_VERSION: u32 = 5;
const REMOTE_INSPECT_COMMAND: &str = "set -eu; cat \"$HOME/.config/codex-shuttle/install.json\"; printf '\\n'; \"$HOME/.local/bin/codex\" --version >&2; \"${SHELL:-/bin/sh}\" -l -i -c 'command -v codex >/dev/null' >/dev/null 2>&1";
const REMOTE_SHA256_FUNCTION: &str = r#"sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    echo "remote host has neither sha256sum nor shasum" >&2
    return 127
  fi
}"#;

fn shuttle_release_tag(release_base: &str) -> Result<String> {
    if let Some(tag) = option_env!("CXS_RELEASE_TAG") {
        return Ok(tag.to_owned());
    }
    resolve_published_release_tag(release_base)
}

fn shuttle_release_page_url(release_base: &str, page: u32) -> Result<String> {
    let repository = release_base
        .trim_end_matches('/')
        .strip_prefix("https://github.com/")
        .and_then(|rest| rest.strip_suffix("/releases/download"))
        .filter(|repository| repository.matches('/').count() == 1)
        .with_context(|| {
            format!(
                "cannot derive a GitHub repository from Shuttle release base '{release_base}'; pass --shim to install from a custom source"
            )
        })?;
    Ok(format!(
        "https://github.com/{repository}/releases?page={page}"
    ))
}

fn is_numeric_version(value: &str) -> bool {
    value.split('.').count() == 3
        && value
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn extract_shuttle_release_tag(html: &str, crate_version: &str) -> Option<String> {
    let prefix = format!("v{crate_version}-codex.");
    let mut rest = html;
    while let Some((_, after_link)) = rest.split_once("/releases/tag/") {
        let end = after_link
            .find(|character: char| {
                !(character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '+'))
            })
            .unwrap_or(after_link.len());
        let candidate = &after_link[..end];
        if let Some(codex_version) = candidate.strip_prefix(&prefix) {
            if is_numeric_version(codex_version) {
                return Some(candidate.to_owned());
            }
        }
        rest = &after_link[end..];
    }
    None
}

fn resolve_published_release_tag(release_base: &str) -> Result<String> {
    let crate_version = env!("CARGO_PKG_VERSION");
    for page in 1..=10_u32 {
        let url = shuttle_release_page_url(release_base, page)?;
        let response = tempfile::NamedTempFile::new()?;
        download(&url, response.path())
            .with_context(|| format!("could not list Shuttle releases from {url}"))?;
        let html = fs::read_to_string(response.path())
            .with_context(|| format!("could not read Shuttle releases from {url}"))?;
        if let Some(tag) = extract_shuttle_release_tag(&html, crate_version) {
            return Ok(tag);
        }
        if !html.contains("/releases/tag/") {
            break;
        }
    }
    bail!(
        "no published Shuttle release matches crate version {crate_version}; publish a Shuttle release for this version or pass --shim <path>"
    )
}

fn release_asset_url(release_base: &str, release_tag: &str, asset: &str) -> String {
    format!(
        "{}/{release_tag}/{asset}",
        release_base.trim_end_matches('/')
    )
}

#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub local_download: bool,
    pub shim: Option<PathBuf>,
    pub shuttle_release_base: String,
    pub codex_release_base: String,
}

impl Default for InstallOptions {
    fn default() -> Self {
        Self {
            local_download: false,
            shim: None,
            shuttle_release_base: SHUTTLE_RELEASES.to_owned(),
            codex_release_base: CODEX_RELEASES.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallRecord {
    pub target: String,
    pub remote_home: String,
    pub remote_release: String,
    pub package_sha256: Option<String>,
    pub shim_sha256: String,
    pub executor_source: ExecutorSource,
    pub executor_path: String,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutorSource {
    ManagedRuntime,
    RemoteExisting,
    OfficialRelease,
}

impl std::fmt::Display for ExecutorSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ManagedRuntime => formatter.write_str("managed-runtime"),
            Self::RemoteExisting => formatter.write_str("remote-existing"),
            Self::OfficialRelease => formatter.write_str("official-release"),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct RemoteInstall {
    #[serde(default = "legacy_layout_version")]
    pub layout_version: u32,
    pub profile: String,
    pub codex_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_version: Option<String>,
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_sha256: Option<String>,
    pub shim_sha256: String,
    pub release: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_source: Option<ExecutorSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_sha256: Option<String>,
}

const fn legacy_layout_version() -> u32 {
    1
}

#[derive(Debug, Serialize)]
struct ShimConfig<'a> {
    profile: &'a str,
    codex_version: &'a str,
    agent_socket: String,
    control_socket: String,
    token_file: String,
    exec_server: String,
    exec_server_args: Vec<String>,
    exec_server_port: u16,
    codex_home: String,
    original_codex: String,
}

enum PackageSource {
    LocalDownload {
        package_url: String,
        manifest_url: String,
        package_name: String,
        path: PathBuf,
    },
    RemoteDownload {
        package_url: String,
        manifest_url: String,
        package_name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PackageTransfer {
    sha256: String,
}

pub fn codex_release_version(version_output: &str) -> Result<&str> {
    let version = version_output
        .split_ascii_whitespace()
        .last()
        .context("Codex version output was empty")?;
    if version.is_empty()
        || version.len() > 80
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
    {
        bail!("unsupported Codex version string '{version}'");
    }
    Ok(version)
}

pub fn codex_source_version(version_output: &str) -> Result<&str> {
    let version = codex_release_version(version_output)?;
    Ok(version
        .split_once('-')
        .map_or(version, |(source_version, _)| source_version))
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct RemotePlatform {
    kernel: Option<String>,
    uname_arches: Vec<String>,
    rust_target: String,
    remote: bool,
    shim_asset: Option<String>,
    requires_bwrap: bool,
}

#[derive(Debug, Deserialize)]
struct PlatformManifest {
    platforms: Vec<RemotePlatform>,
}

static PLATFORM_MANIFEST: LazyLock<PlatformManifest> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../data/platforms.json"))
        .expect("bundled platform manifest must be valid")
});

fn remote_platform(facts: &RemoteFacts) -> Result<&'static RemotePlatform> {
    PLATFORM_MANIFEST
        .platforms
        .iter()
        .find(|platform| {
            platform.remote
                && platform.kernel.as_deref() == Some(facts.kernel.as_str())
                && platform.uname_arches.iter().any(|arch| arch == &facts.arch)
        })
        .with_context(|| {
            format!(
                "unsupported remote platform {} {}",
                facts.kernel, facts.arch
            )
        })
}

pub fn remote_target(facts: &RemoteFacts) -> Result<&'static str> {
    remote_platform(facts).map(|platform| platform.rust_target.as_str())
}

#[allow(clippy::too_many_lines)]
pub fn install(
    profile: &Profile,
    token: &str,
    facts: &RemoteFacts,
    options: &InstallOptions,
) -> Result<InstallRecord> {
    let platform = remote_platform(facts)?;
    let target = platform.rust_target.as_str();
    let version = codex_source_version(&profile.codex_version)?;
    let temporary = tempfile::tempdir().context("could not create installer workspace")?;
    let root = format!("{}/.local/lib/codex-shuttle", facts.home);
    let package_name = format!("codex-package-{target}.tar.gz");
    let remote_package = format!("/tmp/cxs-{}-codex.tar.gz", profile.name);
    let remote_package_partial = format!("{remote_package}.partial");
    let codex_tag = format!("rust-v{version}");
    let package_url = release_asset_url(&options.codex_release_base, &codex_tag, &package_name);
    let manifest_url = release_asset_url(
        &options.codex_release_base,
        &codex_tag,
        "codex-package_SHA256SUMS",
    );
    let local_package_source = PackageSource::LocalDownload {
        package_url: package_url.clone(),
        manifest_url: manifest_url.clone(),
        package_name: package_name.clone(),
        path: temporary.path().join("runtime.tar.gz"),
    };
    let remote_package_source = PackageSource::RemoteDownload {
        package_url,
        manifest_url,
        package_name,
    };

    let shim_name = platform
        .shim_asset
        .as_deref()
        .context("supported remote platform has no shim asset")?;
    let shim = if let Some(path) = &options.shim {
        canonical_file(path, "Shuttle shim")?
    } else {
        let release_tag = shuttle_release_tag(&options.shuttle_release_base)?;
        download_shim(
            &temporary,
            &release_tag,
            shim_name,
            &options.shuttle_release_base,
        )?
    };
    let shim_sha256 = sha256_file(&shim)?;

    let remote_shim = format!("/tmp/cxs-{}-shim", profile.name);
    let (package_result, shim_result) = transfer_install_artifacts(
        || {
            if options.local_download {
                transfer_package(&local_package_source, &profile.source_host, &remote_package)
            } else {
                transfer_package_with_fallback(
                    &remote_package_source,
                    &local_package_source,
                    &profile.source_host,
                    &remote_package,
                )
            }
        },
        || upload(&profile.source_host, &shim, &remote_shim),
    );
    let transferred = match (package_result, shim_result) {
        (Ok(transferred), Ok(())) => transferred,
        (Err(package_error), Ok(())) => {
            let _ = cleanup_remote_temp(&profile.source_host, &[&remote_shim]);
            return Err(package_error.context("official Codex package transfer failed"));
        }
        (Ok(_), Err(shim_error)) => {
            let _ = cleanup_remote_temp(&profile.source_host, &[&remote_shim]);
            return Err(shim_error
                .context("shim upload failed; the verified Codex package was retained for retry"));
        }
        (Err(package_error), Err(shim_error)) => {
            let _ = cleanup_remote_temp(&profile.source_host, &[&remote_shim]);
            return Err(package_error.context(format!(
                "Codex package transfer and shim upload both failed; shim error: {shim_error:#}"
            )));
        }
    };
    let package_sha256 = Some(transferred.sha256);
    let executor_source = ExecutorSource::OfficialRelease;
    let exec_server = format!("{root}/current/bin/codex");

    let token_file = format!("{root}/profiles/{}/token", profile.name);
    let codex_home = format!("{root}/profiles/{}/codex-home", profile.name);
    let agent_socket = format!("{root}/profiles/{}/agent.sock", profile.name);
    let config = ShimConfig {
        profile: &profile.name,
        codex_version: &profile.codex_version,
        control_socket: format!(
            "{root}/profiles/{}/app-{}.sock",
            profile.name,
            &shim_sha256[..12]
        ),
        agent_socket,
        token_file,
        exec_server: exec_server.clone(),
        exec_server_args: vec![
            "exec-server".to_owned(),
            "--disable".to_owned(),
            "plugins".to_owned(),
            "--disable".to_owned(),
            "remote_plugin".to_owned(),
            "--disable".to_owned(),
            "plugin_sharing".to_owned(),
            "--disable".to_owned(),
            "apps".to_owned(),
        ],
        exec_server_port: profile.remote_exec_port,
        codex_home,
        original_codex: exec_server.clone(),
    };
    let config_json = serde_json::to_string_pretty(&config)?;
    let config_sha256 = sha256_bytes(config_json.as_bytes());
    let artifact_identity = package_sha256
        .as_deref()
        .context("official package identity was unavailable")?;
    let release_name = format!(
        "codex-{version}-r{REMOTE_LAYOUT_VERSION}-{}-{}-{}",
        &artifact_identity[..8],
        &shim_sha256[..8],
        &config_sha256[..8]
    );
    let metadata = RemoteInstall {
        layout_version: REMOTE_LAYOUT_VERSION,
        profile: profile.name.clone(),
        codex_version: profile.codex_version.clone(),
        runtime_version: Some(format!("codex-cli {version}")),
        target: target.to_owned(),
        package_sha256: package_sha256.clone(),
        shim_sha256: shim_sha256.clone(),
        release: release_name.clone(),
        executor_source: Some(executor_source),
        executor_path: Some(exec_server.clone()),
        executor_sha256: Some(EXECUTOR_SHA256_PLACEHOLDER.to_owned()),
    };
    let metadata_json = serde_json::to_string_pretty(&metadata)?;
    let executor_version = metadata
        .runtime_version
        .as_deref()
        .unwrap_or(&profile.codex_version);
    let script = render_install_script(
        &profile.name,
        token,
        &profile.codex_version,
        executor_version,
        &root,
        &release_name,
        &remote_package,
        &exec_server,
        &remote_shim,
        &config_json,
        &metadata_json,
        platform.requires_bwrap,
    );
    let result = run_ssh_script(&profile.source_host, &script);
    let _ = cleanup_remote_temp(
        &profile.source_host,
        &[&remote_package, &remote_package_partial, &remote_shim],
    );
    result?;

    Ok(InstallRecord {
        target: target.to_owned(),
        remote_home: facts.home.clone(),
        remote_release: release_name,
        package_sha256,
        shim_sha256,
        executor_source,
        executor_path: exec_server,
    })
}

fn transfer_package(
    source: &PackageSource,
    host: &str,
    destination: &str,
) -> Result<PackageTransfer> {
    match source {
        PackageSource::LocalDownload {
            package_url,
            manifest_url,
            package_name,
            path,
        } => {
            let manifest = path.with_extension("SHA256SUMS");
            download(manifest_url, &manifest)?;
            let sha256 = checksum_from_file(&manifest, package_name)?;
            download_with_progress(
                package_url,
                path,
                Some("Downloading the official Codex package on the desktop"),
            )?;
            verify_sha256(path, &sha256)?;
            upload_with_progress(
                host,
                path,
                destination,
                Some("Uploading the official Codex package over SSH"),
            )?;
            Ok(PackageTransfer { sha256 })
        }
        PackageSource::RemoteDownload {
            package_url,
            manifest_url,
            package_name,
        } => remote_download_from_manifest(
            host,
            package_url,
            manifest_url,
            package_name,
            destination,
        )
        .map(|sha256| PackageTransfer { sha256 }),
    }
}

fn transfer_package_with_fallback(
    remote_source: &PackageSource,
    local_source: &PackageSource,
    host: &str,
    destination: &str,
) -> Result<PackageTransfer> {
    transfer_with_fallback(
        || transfer_package(remote_source, host, destination),
        || transfer_package(local_source, host, destination),
    )
}

fn transfer_with_fallback<Remote, Local>(remote: Remote, local: Local) -> Result<PackageTransfer>
where
    Remote: FnOnce() -> Result<PackageTransfer>,
    Local: FnOnce() -> Result<PackageTransfer>,
{
    match remote() {
        Ok(transfer) => Ok(transfer),
        Err(remote_error) => {
            eprintln!(
                "remote Codex download failed; downloading on the desktop and uploading over SSH: {remote_error:#}"
            );
            local().map_err(|local_error| {
                anyhow::anyhow!(
                    "remote Codex download failed: {remote_error:#}; desktop download/upload fallback also failed: {local_error:#}"
                )
            })
        }
    }
}

fn remote_download_from_manifest(
    host: &str,
    url: &str,
    manifest_url: &str,
    package_name: &str,
    destination: &str,
) -> Result<String> {
    let script = format!(
        r#"set -eu
umask 077
destination={destination}
temporary="$destination.partial"
manifest="$destination.SHA256SUMS"
trap 'unlink "$manifest" 2>/dev/null || true' EXIT HUP INT TERM
{sha256_function}
echo '==> Downloading the official Codex package on the remote host' >&2
curl --http1.1 --fail --location --retry 3 --retry-delay 1 --connect-timeout 10 --max-time 900 --speed-limit 1024 --speed-time 30 --silent --show-error --output "$manifest" {manifest_url}
expected=$(awk -v wanted={package_name} '$2 == wanted || $2 == "*" wanted {{ print $1; exit }}' "$manifest")
test -n "$expected" || {{ echo "official checksum manifest did not contain the package" >&2; exit 1; }}
if test -f "$destination"; then
  actual=$(sha256_file "$destination")
  if test "$actual" = "$expected"; then printf '%s\n' "$expected"; exit 0; fi
  unlink "$destination"
fi
curl --http1.1 --fail --location --retry 3 --retry-delay 1 --connect-timeout 10 --max-time 900 --speed-limit 1024 --speed-time 30 --progress-bar --continue-at - --output "$temporary" {url} >&2
actual=$(sha256_file "$temporary")
test "$actual" = "$expected" || {{ unlink "$temporary"; echo "official Codex package checksum mismatch" >&2; exit 1; }}
mv "$temporary" "$destination"
printf '%s\n' "$expected"
"#,
        destination = shell_quote(destination),
        manifest_url = shell_quote(manifest_url),
        package_name = shell_quote(package_name),
        url = shell_quote(url),
        sha256_function = REMOTE_SHA256_FUNCTION,
    );
    let output = run_ssh_script_with_output(host, &script)
        .context("could not download the verified official Codex package")?;
    let digest = String::from_utf8(output)
        .context("remote Codex checksum output was not UTF-8")?
        .trim()
        .to_ascii_lowercase();
    validate_sha256(&digest)?;
    Ok(digest)
}

fn transfer_install_artifacts<P, S>(package: P, shim: S) -> (Result<PackageTransfer>, Result<()>)
where
    P: FnOnce() -> Result<PackageTransfer> + Send,
    S: FnOnce() -> Result<()> + Send,
{
    thread::scope(|scope| {
        let package = scope.spawn(package);
        let shim = scope.spawn(shim);
        let package = package
            .join()
            .map_err(|_| anyhow::anyhow!("Codex package transfer thread panicked"))
            .and_then(|result| result);
        let shim = shim
            .join()
            .map_err(|_| anyhow::anyhow!("shim upload thread panicked"))
            .and_then(|result| result);
        (package, shim)
    })
}

pub fn inspect(profile: &Profile) -> Result<RemoteInstall> {
    let output = ssh_output(&profile.source_host, REMOTE_INSPECT_COMMAND)?;
    serde_json::from_slice(&output).context("remote install metadata is invalid")
}

pub fn verify_executor(profile: &Profile, install: &RemoteInstall) -> Result<()> {
    let path = install.executor_path.clone().unwrap_or_else(|| {
        format!(
            "$HOME/.local/lib/codex-shuttle/releases/{}/bin/codex",
            install.release
        )
    });
    let resolved_path = if path.starts_with("$HOME/") {
        format!(
            "\"$HOME\"/{}",
            shell_quote(path.trim_start_matches("$HOME/"))
        )
    } else {
        shell_quote(&path)
    };
    let checksum = install.executor_sha256.as_ref().map_or_else(
        String::new,
        |expected| {
            format!(
                "{REMOTE_SHA256_FUNCTION}\nactual=$(sha256_file \"$executor\")\ntest \"$actual\" = {} || {{ echo \"remote executor checksum changed\" >&2; exit 1; }}",
                shell_quote(expected)
            )
        },
    );
    let script = format!(
        r#"set -eu
executor={resolved_path}
expected_version={expected_version}
test -x "$executor" || {{ echo "remote executor is unavailable: $executor" >&2; exit 1; }}
actual_version=$("$executor" --version)
test "$actual_version" = "$expected_version" || {{ echo "remote executor version changed: $actual_version" >&2; exit 1; }}
"$executor" exec-server --help >/dev/null 2>&1 || {{ echo "remote executor lacks exec-server" >&2; exit 1; }}
{checksum}
"#,
        expected_version = shell_quote(
            install
                .runtime_version
                .as_deref()
                .unwrap_or(&install.codex_version),
        ),
    );
    run_ssh_script(&profile.source_host, &script).context("remote executor verification failed")
}

pub fn rollback(profile: &Profile) -> Result<RemoteInstall> {
    let script = r#"set -eu
umask 077
root="$HOME/.local/lib/codex-shuttle"
previous="$root/previous"
current="$root/current"
test -L "$previous" || { echo "no previous Shuttle release" >&2; exit 1; }
old_current=$(readlink "$current")
new_current=$(readlink "$previous")
test -x "$new_current/cxs-shim"
if test -f "$new_current/executor.path"; then
  executor=$(cat "$new_current/executor.path")
else
  executor="$new_current/bin/codex"
fi
test -x "$executor" || { echo "previous release executor is unavailable: $executor" >&2; exit 1; }
"$executor" exec-server --help >/dev/null 2>&1 || { echo "previous release executor lacks exec-server" >&2; exit 1; }
ln -sfn "$new_current" "$current"
ln -sfn "$old_current" "$previous"
cp "$new_current/install.json" "$HOME/.config/codex-shuttle/install.json"
cp "$new_current/shim.json" "$HOME/.config/codex-shuttle/shim.json"
cat "$HOME/.config/codex-shuttle/install.json"
"$HOME/.local/bin/codex" --version >&2
"#;
    let output = run_ssh_script_with_output(&profile.source_host, script)?;
    serde_json::from_slice(&output).context("rolled-back install metadata is invalid")
}

pub fn uninstall(profile: &Profile, purge_releases: bool) -> Result<()> {
    let purge = if purge_releases { "1" } else { "0" };
    let script = format!(
        r##"set -eu
umask 077
expected={expected}
owner_file="$HOME/.config/codex-shuttle/owner"
test -f "$owner_file" || {{ echo "Shuttle is not installed" >&2; exit 1; }}
owner=$(cat "$owner_file")
test "$owner" = "$expected" || {{ echo "remote install belongs to profile $owner" >&2; exit 1; }}
managed="$HOME/.local/lib/codex-shuttle/current/cxs-shim"
link="$HOME/.local/bin/codex"
if test -L "$link" && test "$(readlink "$link")" = "$managed"; then unlink "$link"; fi
original="$HOME/.local/lib/codex-shuttle/original-codex"
if test -e "$original" || test -L "$original"; then mv "$original" "$link"; fi
unlink "$HOME/.config/codex-shuttle/shim.json" 2>/dev/null || true
unlink "$HOME/.config/codex-shuttle/install.json" 2>/dev/null || true
unlink "$owner_file"
profile_dir="$HOME/.local/lib/codex-shuttle/profiles/$expected"
if test -d "$profile_dir"; then find "$profile_dir" -depth -delete; fi
case "${{SHELL:-/bin/sh}}" in
  */zsh) shell_profile="$HOME/.zprofile" ;;
  */bash)
    if test -f "$HOME/.bash_profile"; then shell_profile="$HOME/.bash_profile"
    elif test -f "$HOME/.bash_login"; then shell_profile="$HOME/.bash_login"
    else shell_profile="$HOME/.profile"
    fi
    ;;
  */sh|*/dash) shell_profile="$HOME/.profile" ;;
  *) shell_profile="" ;;
esac
if test -n "$shell_profile" && test -f "$shell_profile"; then
  awk 'BEGIN {{ skip=0 }} $0 == "# >>> Codex Shuttle >>>" {{ skip=1; next }} $0 == "# <<< Codex Shuttle <<<" {{ skip=0; next }} !skip {{ print }}' "$shell_profile" > "$shell_profile.cxs-new"
  mv "$shell_profile.cxs-new" "$shell_profile"
fi
if test {purge} = 1; then
  root="$HOME/.local/lib/codex-shuttle"
  test "$root" = "$HOME/.local/lib/codex-shuttle"
  if test -d "$root"; then find "$root" -depth -delete; fi
fi
"##,
        expected = shell_quote(&profile.name),
    );
    run_ssh_script(&profile.source_host, &script)
}

fn download_shim(
    temporary: &TempDir,
    release_tag: &str,
    shim_name: &str,
    release_base: &str,
) -> Result<PathBuf> {
    let sums = temporary.path().join("SHA256SUMS");
    download(
        &release_asset_url(release_base, release_tag, "SHA256SUMS"),
        &sums,
    )
    .with_context(|| {
        "could not download the Shuttle shim manifest; for a source checkout, build the remote shim and pass --shim"
    })?;
    let expected = checksum_from_file(&sums, shim_name)?;
    let shim = temporary.path().join(shim_name);
    download(
        &release_asset_url(release_base, release_tag, shim_name),
        &shim,
    )?;
    verify_sha256(&shim, &expected)?;
    Ok(shim)
}

fn print_progress(label: &str, transferred: u64, total: Option<u64>, last_width: &mut usize) {
    let line = match total.filter(|total| *total > 0) {
        Some(total) => {
            let percent = ((transferred.saturating_mul(100)) / total).min(100);
            format!("==> {label} [{percent:3}%]")
        }
        None => format!("==> {label} [{transferred} bytes]"),
    };
    let padding = last_width.saturating_sub(line.len());
    eprint!("\r{line}{}", " ".repeat(padding));
    let _ = std::io::stderr().flush();
    *last_width = line.len();
}

fn finish_progress(last_width: &mut usize) {
    if *last_width > 0 {
        eprintln!();
        *last_width = 0;
    }
}

fn download(url: &str, destination: &Path) -> Result<()> {
    download_with_progress(url, destination, None)
}

fn download_with_progress(url: &str, destination: &Path, label: Option<&str>) -> Result<()> {
    let mut last_width = 0_usize;
    if let Some(label) = label {
        eprintln!("==> {label}");
    }
    let result = download_file_with_progress(url, destination, |bytes, total, complete| {
        if let Some(label) = label {
            let (bytes, total) = if !complete && total.is_some_and(|total| bytes >= total) {
                (99, Some(100))
            } else {
                (bytes, total)
            };
            print_progress(label, bytes, total, &mut last_width);
        }
    });
    finish_progress(&mut last_width);
    result
}

fn response_headers(headers: &str) -> Option<&str> {
    let (complete, _) = headers.rsplit_once("\r\n\r\n")?;
    complete.rsplit("\r\n\r\n").next()
}

fn response_status(headers: &str) -> Option<u16> {
    let line = response_headers(headers)?.lines().next()?;
    if !line.starts_with("HTTP/") || line.to_ascii_lowercase().contains("connection established") {
        return None;
    }
    line.split_whitespace().nth(1)?.parse().ok()
}

fn download_content_length(headers: &str) -> Option<u64> {
    let status = response_status(headers)?;
    if !(200..300).contains(&status) {
        return None;
    }
    let block = response_headers(headers)?;
    // Content-Length on a resumed response counts only the remaining bytes.
    let range_total = block.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-range")
            .then(|| value.split_once('/')?.1.trim().parse().ok())
            .flatten()
    });
    if status == 206 {
        return range_total;
    }
    range_total.or_else(|| {
        block.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().ok())
                .flatten()
        })
    })
}

fn download_file_with_progress(
    url: &str,
    destination: &Path,
    mut progress: impl FnMut(u64, Option<u64>, bool),
) -> Result<()> {
    for attempt in 0..3 {
        let (status, http_status, detail) = curl_download_attempt(url, destination, &mut progress)?;
        if status.success() {
            return Ok(());
        }
        let retry = matches!(status.code(), Some(5 | 6 | 7 | 18 | 28 | 52 | 55 | 56))
            || (status.code() == Some(22)
                && matches!(http_status, Some(408 | 429 | 500 | 502 | 503 | 504)));
        if !retry || attempt == 2 {
            bail!("download failed: {url}: {status}: {}", detail.trim());
        }
        thread::sleep(std::time::Duration::from_secs(1));
    }
    unreachable!("each download attempt either succeeds, retries, or returns an error")
}

fn curl_download_attempt(
    url: &str,
    destination: &Path,
    progress: &mut impl FnMut(u64, Option<u64>, bool),
) -> Result<(std::process::ExitStatus, Option<u16>, String)> {
    // curl owns body writes. Headers and errors cannot enter the archive or fill a pipe.
    let headers = tempfile::NamedTempFile::new()?;
    let errors = tempfile::NamedTempFile::new()?;
    let mut command = Command::new("curl");
    command.args([
        "--http1.1",
        "--fail",
        "--location",
        "--connect-timeout",
        "10",
        "--max-time",
        "900",
        "--speed-limit",
        "1024",
        "--speed-time",
        "30",
        "--silent",
        "--show-error",
    ]);
    if fs::metadata(destination).is_ok_and(|metadata| metadata.len() > 0) {
        command.args(["--continue-at", "-"]);
    }
    let mut child = command
        .arg("--dump-header")
        .arg(headers.path())
        .arg("--output")
        .arg(destination)
        .arg("--url")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(errors.reopen()?)
        .spawn()
        .context("could not run curl; install curl or provide local artifacts")?;
    let status = loop {
        let status = match child.try_wait() {
            Ok(status) => status,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error).context("could not wait for curl");
            }
        };
        let text = fs::read_to_string(headers.path()).unwrap_or_default();
        let total = download_content_length(&text);
        let bytes = fs::metadata(destination).map_or(0, |metadata| metadata.len());
        progress(bytes, total, status.is_some_and(|status| status.success()));
        if let Some(status) = status {
            break status;
        }
        thread::sleep(std::time::Duration::from_millis(100));
    };
    let mut detail = String::new();
    errors.reopen()?.take(8192).read_to_string(&mut detail)?;
    let text = fs::read_to_string(headers.path()).unwrap_or_default();
    Ok((status, response_status(&text), detail))
}

#[cfg(test)]
mod download_tests;

fn upload(host: &str, source: &Path, remote: &str) -> Result<()> {
    upload_with_progress(host, source, remote, None)
}

fn upload_with_progress(
    host: &str,
    source: &Path,
    remote: &str,
    label: Option<&str>,
) -> Result<()> {
    let mut file = File::open(source)
        .with_context(|| format!("could not open upload source {}", source.display()))?;
    let total = file.metadata().ok().map(|metadata| metadata.len());
    let command = format!("umask 077; cat > {}", shell_quote(remote));
    let mut child = batch_command(host)?
        .arg(&command)
        .stdin(Stdio::piped())
        .spawn()
        .with_context(|| format!("could not upload {} to {host}", source.display()))?;
    let mut stdin = child
        .stdin
        .take()
        .with_context(|| format!("could not upload {} to {host}", source.display()))?;
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut transferred = 0_u64;
    let mut last_width = 0_usize;
    if let Some(label) = label {
        eprintln!("==> {label}");
        print_progress(label, 0, total, &mut last_width);
    }
    loop {
        let read = file
            .read(&mut buffer)
            .with_context(|| format!("could not read upload source {}", source.display()))?;
        if read == 0 {
            break;
        }
        stdin
            .write_all(&buffer[..read])
            .with_context(|| format!("could not upload {} to {host}", source.display()))?;
        transferred += read as u64;
        if let Some(label) = label {
            print_progress(label, transferred, total, &mut last_width);
        }
    }
    drop(stdin);
    let status = child
        .wait()
        .with_context(|| format!("could not upload {} to {host}", source.display()))?;
    if !status.success() {
        bail!("upload to {host} failed");
    }
    if let Some(label) = label {
        if let Some(total) = total {
            print_progress(label, total, Some(total), &mut last_width);
        }
    }
    finish_progress(&mut last_width);
    Ok(())
}

fn cleanup_remote_temp(host: &str, paths: &[&str]) -> Result<()> {
    let mut command = String::from("set -eu;");
    for path in paths {
        command.push_str(" unlink ");
        command.push_str(&shell_quote(path));
        command.push_str(" 2>/dev/null || true;");
    }
    let status = batch_command(host)?.arg(&command).status()?;
    if !status.success() {
        bail!("could not clean remote installer files");
    }
    Ok(())
}

fn run_ssh_script(host: &str, script: &str) -> Result<()> {
    run_ssh_script_with_output(host, script).map(|_| ())
}

fn run_ssh_script_with_output(host: &str, script: &str) -> Result<Vec<u8>> {
    let mut child = batch_command(host)?
        .arg("sh -s")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("could not start installer over SSH to {host}"))?;
    child
        .stdin
        .take()
        .context("SSH installer stdin was unavailable")?
        .write_all(script.as_bytes())?;
    let output = child.wait_with_output()?;
    if !output.status.success() {
        bail!(
            "remote installer failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

fn ssh_output(host: &str, command: &str) -> Result<Vec<u8>> {
    let output = batch_command(host)?
        .arg(command)
        .output()
        .with_context(|| format!("could not run remote check on {host}"))?;
    if !output.status.success() {
        bail!(
            "remote check failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render_install_script(
    profile: &str,
    token: &str,
    codex_version: &str,
    executor_version: &str,
    root: &str,
    release_name: &str,
    package: &str,
    executor_installed: &str,
    shim: &str,
    config_json: &str,
    metadata_json: &str,
    requires_bwrap: bool,
) -> String {
    let sandbox_check = if requires_bwrap {
        r#"test -x "$stage/codex-resources/bwrap" || { echo "official Linux package has no bubblewrap" >&2; exit 1; }"#
    } else {
        ""
    };
    format!(
        r#"set -eu
umask 077
profile={profile}
token={token}
expected_version={executor_version}
expected_profile_version={codex_version}
root={root}
release="$root/releases/{release_name}"
stage="$root/.stage-{release_name}"
executor_installed={executor_installed}
package={package}
shim={shim}
config_dir="$HOME/.config/codex-shuttle"
owner_file="$config_dir/owner"
{sha256_function}
if test -f "$owner_file"; then
  owner=$(cat "$owner_file")
  test "$owner" = "$profile" || {{ echo "remote Shuttle install belongs to profile $owner" >&2; exit 1; }}
fi
case "${{SHELL:-/bin/sh}}" in
  */zsh) shell_profile="$HOME/.zprofile" ;;
  */bash)
    if test -f "$HOME/.bash_profile"; then shell_profile="$HOME/.bash_profile"
    elif test -f "$HOME/.bash_login"; then shell_profile="$HOME/.bash_login"
    else shell_profile="$HOME/.profile"
    fi
    ;;
  */sh|*/dash) shell_profile="$HOME/.profile" ;;
  *) echo "unsupported remote login shell ${{SHELL:-unknown}}" >&2; exit 1 ;;
esac
mkdir -p "$root/releases" "$root/profiles/$profile/codex-home" "$config_dir" "$HOME/.local/bin"
if test -e "$root/current" && test ! -L "$root/current"; then echo "$root/current is not a managed symlink" >&2; exit 1; fi
if test -e "$stage"; then find "$stage" -depth -delete; fi
mkdir "$stage"
tar -xzf "$package" -C "$stage"
executor_probe="$stage/bin/codex"
test -x "$executor_probe" || {{ echo "official package has no executable bin/codex" >&2; exit 1; }}
test -x "$stage/bin/codex-code-mode-host" || {{ echo "official package has no code mode host" >&2; exit 1; }}
test -x "$stage/codex-path/rg" || {{ echo "official package has no bundled ripgrep" >&2; exit 1; }}
{sandbox_check}
install -m 0700 "$shim" "$stage/cxs-shim"
actual_version=$("$executor_probe" --version)
test "$actual_version" = "$expected_version" || test "$actual_version" = "$expected_profile_version" || {{ echo "Codex package version mismatch: $actual_version" >&2; exit 1; }}
"$executor_probe" exec-server --help >/dev/null 2>&1 || {{ echo "Codex executor has no exec-server command" >&2; exit 1; }}
executor_sha256=$(sha256_file "$executor_probe")
cat > "$stage/shim.json" <<'CXS_CONFIG'
{config_json}
CXS_CONFIG
cat > "$stage/install.json" <<'CXS_METADATA'
{metadata_json}
CXS_METADATA
sed "s/{executor_sha256_placeholder}/$executor_sha256/" "$stage/install.json" > "$stage/install.json.tmp"
mv "$stage/install.json.tmp" "$stage/install.json"
printf '%s\n' "$executor_installed" > "$stage/executor.path"
if test -e "$release"; then find "$stage" -depth -delete; else mv "$stage" "$release"; fi
printf '%s\n' "$token" > "$root/profiles/$profile/token"
chmod 0600 "$root/profiles/$profile/token"
if test -L "$root/current"; then
  old=$(readlink "$root/current")
  if test ! -f "$old/executor.path"; then
    old_executor=""
    if test -x "$old/bin/codex"; then
      old_executor="$old/bin/codex"
    elif test -x "$old/cxs-shim" && test -f "$old/shim.json"; then
      old_version=$(CXS_SHIM_CONFIG="$old/shim.json" "$old/cxs-shim" --version 2>/dev/null || true)
      if (test "$old_version" = "$expected_version" || test "$old_version" = "$expected_profile_version") && test -x "$executor_installed"; then
        old_executor="$executor_installed"
      fi
    fi
    if test -n "$old_executor"; then
      printf '%s\n' "$old_executor" > "$old/executor.path"
      chmod 0600 "$old/executor.path"
    fi
  fi
  if test "$old" != "$release"; then
    ln -sfn "$old" "$root/previous"
  fi
fi
ln -sfn "$release" "$root/current"
cp "$release/shim.json" "$config_dir/shim.json"
cp "$release/install.json" "$config_dir/install.json"
printf '%s\n' "$profile" > "$owner_file"
chmod 0600 "$release/executor.path" "$config_dir/shim.json" "$config_dir/install.json" "$owner_file"
touch "$shell_profile"
if ! grep -Fqx '# >>> Codex Shuttle >>>' "$shell_profile"; then
  cat >> "$shell_profile" <<'CXS_PATH'

# >>> Codex Shuttle >>>
case ":$PATH:" in
  *":$HOME/.local/bin:"*) ;;
  *) PATH="$HOME/.local/bin:$PATH" ;;
esac
export PATH
# <<< Codex Shuttle <<<
CXS_PATH
fi
managed="$root/current/cxs-shim"
link="$HOME/.local/bin/codex"
if test -e "$link" || test -L "$link"; then
  if test ! -L "$link" || test "$(readlink "$link")" != "$managed"; then
    test ! -e "$root/original-codex" && test ! -L "$root/original-codex" || {{ echo "refusing to replace an existing saved codex" >&2; exit 1; }}
    mv "$link" "$root/original-codex"
  fi
fi
ln -sfn "$root/current/cxs-shim" "$HOME/.local/bin/codex"
test -x "$executor_installed" || {{ echo "configured Codex executor is not executable after activation" >&2; exit 1; }}
"$HOME/.local/bin/codex" --version
"#,
        profile = shell_quote(profile),
        token = shell_quote(token),
        codex_version = shell_quote(codex_version),
        executor_version = shell_quote(executor_version),
        root = shell_quote(root),
        release_name = release_name,
        executor_installed = shell_quote(executor_installed),
        shim = shell_quote(shim),
        package = shell_quote(package),
        executor_sha256_placeholder = EXECUTOR_SHA256_PLACEHOLDER,
        sha256_function = REMOTE_SHA256_FUNCTION,
        sandbox_check = sandbox_check,
    )
}

fn canonical_file(path: &Path, label: &str) -> Result<PathBuf> {
    let path = fs::canonicalize(path)
        .with_context(|| format!("could not find {label} {}", path.display()))?;
    if !path.is_file() {
        bail!("{label} is not a regular file: {}", path.display());
    }
    Ok(path)
}

fn checksum_from_file(path: &Path, filename: &str) -> Result<String> {
    let contents = fs::read_to_string(path)?;
    for line in contents.lines() {
        let mut fields = line.split_ascii_whitespace();
        let Some(hash) = fields.next() else { continue };
        let Some(name) = fields.next() else { continue };
        if name.trim_start_matches('*') == filename {
            validate_sha256(hash)?;
            return Ok(hash.to_ascii_lowercase());
        }
    }
    bail!("checksum manifest did not contain {filename}")
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 128 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn sha256_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn verify_sha256(path: &Path, expected: &str) -> Result<()> {
    let actual = sha256_file(path)?;
    if actual != expected.to_ascii_lowercase() {
        bail!(
            "SHA-256 mismatch for {}: expected {expected}, got {actual}",
            path.display()
        );
    }
    Ok(())
}

fn validate_sha256(value: &str) -> Result<()> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("invalid SHA-256 digest in manifest");
    }
    Ok(())
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

#[cfg(test)]
mod platform_tests {
    use super::*;

    #[test]
    fn maps_every_supported_remote_target() {
        for (kernel, arch, expected) in [
            ("Linux", "x86_64", "x86_64-unknown-linux-musl"),
            ("Linux", "amd64", "x86_64-unknown-linux-musl"),
            ("Linux", "aarch64", "aarch64-unknown-linux-musl"),
            ("Linux", "arm64", "aarch64-unknown-linux-musl"),
            ("Darwin", "aarch64", "aarch64-apple-darwin"),
            ("Darwin", "arm64", "aarch64-apple-darwin"),
            ("Darwin", "x86_64", "x86_64-apple-darwin"),
            ("Darwin", "amd64", "x86_64-apple-darwin"),
        ] {
            let facts = RemoteFacts {
                home: "/remote/home".to_owned(),
                kernel: kernel.to_owned(),
                arch: arch.to_owned(),
            };
            assert_eq!(remote_target(&facts).unwrap(), expected);
        }
    }

    #[test]
    fn rejects_unsupported_remote_targets() {
        for (kernel, arch) in [("Windows_NT", "x86_64"), ("Linux", "riscv64")] {
            let facts = RemoteFacts {
                home: "/remote/home".to_owned(),
                kernel: kernel.to_owned(),
                arch: arch.to_owned(),
            };
            assert!(remote_target(&facts).is_err());
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn parses_and_rejects_codex_versions() {
        assert_eq!(
            codex_release_version("codex-cli 0.147.0").unwrap(),
            "0.147.0"
        );
        assert_eq!(
            codex_source_version("codex-cli 0.147.0-alpha.6.5").unwrap(),
            "0.147.0"
        );
        assert!(codex_release_version("codex-cli ../../bad").is_err());
    }

    #[test]
    fn quotes_shell_values() {
        assert_eq!(shell_quote("a'b"), "'a'\"'\"'b'");
    }

    #[test]
    fn macos_install_script_uses_shasum_without_requiring_bubblewrap() {
        let script = render_install_script(
            "mac",
            &"a".repeat(64),
            "codex-cli 0.150.1",
            "codex-cli 0.150.1",
            "/Users/dev/.local/lib/codex-shuttle",
            "codex-0.150.1-test",
            "/tmp/codex.tar.gz",
            "/Users/dev/.local/lib/codex-shuttle/current/bin/codex",
            "/tmp/cxs-shim",
            "{\"profile\":\"mac\"}",
            &format!(r#"{{"executor_sha256":"{EXECUTOR_SHA256_PLACEHOLDER}"}}"#),
            false,
        );
        assert!(script.contains("shasum -a 256"));
        assert!(!script.contains("official Linux package has no bubblewrap"));
    }

    #[test]
    fn derives_release_page_url_from_github_release_base() {
        assert_eq!(
            shuttle_release_page_url(
                "https://github.com/pengzhendong/codex-shuttle/releases/download",
                2
            )
            .unwrap(),
            "https://github.com/pengzhendong/codex-shuttle/releases?page=2"
        );
        assert!(shuttle_release_page_url("https://mirror.invalid/releases/download", 1).is_err());
    }

    #[test]
    fn extracts_newest_matching_release_tag_from_release_page() {
        let html = r#"
            <a href="/pengzhendong/codex-shuttle/releases/tag/v0.3.3-codex.0.177.5">newer version</a>
            <a href="/pengzhendong/codex-shuttle/releases/tag/v0.3.2-codex.0.177.5-beta">prerelease</a>
            <a href="/pengzhendong/codex-shuttle/releases/tag/v0.3.2-codex.0.177.4">matching</a>
            <a href="/pengzhendong/codex-shuttle/releases/tag/v0.3.2-codex.0.177.3">older</a>
        "#;
        assert_eq!(
            extract_shuttle_release_tag(html, "0.3.2").as_deref(),
            Some("v0.3.2-codex.0.177.4")
        );
        assert_eq!(extract_shuttle_release_tag(html, "0.9.9"), None);
        assert_eq!(
            extract_shuttle_release_tag("<html>no releases</html>", "0.3.2"),
            None
        );
    }

    #[test]
    fn binds_assets_to_one_release_tag() {
        assert_eq!(
            release_asset_url(
                "https://example.invalid/releases/download/",
                "v0.1.2-codex.0.147.0",
                "SHA256SUMS"
            ),
            "https://example.invalid/releases/download/v0.1.2-codex.0.147.0/SHA256SUMS"
        );
    }

    #[test]
    fn login_banner_does_not_pollute_install_metadata() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let config_directory = directory.path().join(".config/codex-shuttle");
        let bin_directory = directory.path().join(".local/bin");
        fs::create_dir_all(&config_directory)?;
        fs::create_dir_all(&bin_directory)?;
        let install = RemoteInstall {
            layout_version: REMOTE_LAYOUT_VERSION,
            profile: "banner-host".to_owned(),
            codex_version: "codex-cli 0.147.0-alpha.6.5".to_owned(),
            runtime_version: Some("codex-cli 0.147.0".to_owned()),
            target: "x86_64-unknown-linux-musl".to_owned(),
            package_sha256: Some("a".repeat(64)),
            shim_sha256: "b".repeat(64),
            release: "codex-0.147.0-test".to_owned(),
            executor_source: Some(ExecutorSource::ManagedRuntime),
            executor_path: Some("/tmp/codex".to_owned()),
            executor_sha256: None,
        };
        fs::write(
            config_directory.join("install.json"),
            serde_json::to_vec(&install)?,
        )?;
        let codex = bin_directory.join("codex");
        fs::write(
            &codex,
            "#!/bin/sh\nprintf 'codex-cli 0.147.0-alpha.6.5\\n'\n",
        )?;
        fs::set_permissions(&codex, fs::Permissions::from_mode(0o700))?;
        let login_shell = directory.path().join("login-shell");
        fs::write(&login_shell, "#!/bin/sh\nprintf 'Welcome to PAI DSW!\\n'\n")?;
        fs::set_permissions(&login_shell, fs::Permissions::from_mode(0o700))?;

        let output = Command::new("/bin/sh")
            .args(["-c", REMOTE_INSPECT_COMMAND])
            .env("HOME", directory.path())
            .env("SHELL", login_shell)
            .output()?;
        assert!(output.status.success());
        assert_eq!(
            serde_json::from_slice::<RemoteInstall>(&output.stdout)?,
            install
        );
        Ok(())
    }

    #[test]
    fn reads_checksum_manifest() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("sums");
        fs::write(&path, format!("{}  artifact\n", "a".repeat(64)))?;
        assert_eq!(checksum_from_file(&path, "artifact")?, "a".repeat(64));
        Ok(())
    }

    #[test]
    fn progress_messages_follow_homebrew_style() {
        assert_eq!(
            format!(
                "==> {} [{:3}%]",
                "Downloading the official Codex package on the desktop", 42
            ),
            "==> Downloading the official Codex package on the desktop [ 42%]"
        );
    }

    #[test]
    fn transfers_package_and_shim_concurrently() {
        let (package_started_tx, package_started_rx) = mpsc::channel();
        let (shim_started_tx, shim_started_rx) = mpsc::channel();
        let (package, shim) = transfer_install_artifacts(
            move || {
                package_started_tx.send(())?;
                shim_started_rx.recv_timeout(Duration::from_secs(1))?;
                Ok(PackageTransfer {
                    sha256: "a".repeat(64),
                })
            },
            move || {
                shim_started_tx.send(())?;
                package_started_rx.recv_timeout(Duration::from_secs(1))?;
                Ok(())
            },
        );
        let package = package.unwrap();
        assert_eq!(package.sha256, "a".repeat(64));
        shim.unwrap();
    }

    #[test]
    fn falls_back_to_desktop_transfer_after_remote_failure() {
        let mut local_called = false;
        let transfer = transfer_with_fallback(
            || Err(anyhow::anyhow!("HTTP 403")),
            || {
                local_called = true;
                Ok(PackageTransfer {
                    sha256: "a".repeat(64),
                })
            },
        )
        .unwrap();
        assert!(local_called);
        assert_eq!(transfer.sha256, "a".repeat(64));
    }

    #[test]
    fn keeps_remote_transfer_when_it_succeeds() {
        let mut local_called = false;
        let transfer = transfer_with_fallback(
            || {
                Ok(PackageTransfer {
                    sha256: "a".repeat(64),
                })
            },
            || {
                local_called = true;
                Ok(PackageTransfer {
                    sha256: "b".repeat(64),
                })
            },
        )
        .unwrap();
        assert!(!local_called);
        assert_eq!(transfer.sha256, "a".repeat(64));
    }

    #[test]
    fn reads_legacy_install_metadata() -> Result<()> {
        let metadata: RemoteInstall = serde_json::from_str(&format!(
            r#"{{
  "profile": "gpu",
  "codex_version": "codex-cli 0.147.0",
  "target": "aarch64-unknown-linux-musl",
  "package_sha256": "{}",
  "shim_sha256": "{}",
  "release": "legacy"
}}"#,
            "a".repeat(64),
            "b".repeat(64)
        ))?;
        assert_eq!(metadata.package_sha256.as_deref(), Some(&*"a".repeat(64)));
        assert_eq!(metadata.layout_version, 1);
        assert_eq!(metadata.executor_source, None);
        Ok(())
    }

    #[test]
    fn install_script_accepts_an_official_package() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let home = directory.path().join("home");
        let package_root = directory.path().join("codex-package");
        let package_bin = package_root.join("bin");
        let package_path = package_root.join("codex-path");
        let package_resources = package_root.join("codex-resources");
        fs::create_dir_all(&package_bin)?;
        fs::create_dir_all(&package_path)?;
        fs::create_dir_all(&package_resources)?;
        let codex = package_bin.join("codex");
        fs::write(
            &codex,
            "#!/bin/sh\ncase \"$1\" in --version) printf 'codex-cli 0.147.0\\n' ;; exec-server) exit 0 ;; esac\n",
        )?;
        let code_mode_host = package_bin.join("codex-code-mode-host");
        let ripgrep = package_path.join("rg");
        let bubblewrap = package_resources.join("bwrap");
        for executable in [&codex, &code_mode_host, &ripgrep, &bubblewrap] {
            if !executable.exists() {
                fs::write(executable, "#!/bin/sh\nexit 0\n")?;
            }
            fs::set_permissions(executable, fs::Permissions::from_mode(0o700))?;
        }
        let package = directory.path().join("codex-package.tar.gz");
        assert!(
            Command::new("tar")
                .args(["-czf"])
                .arg(&package)
                .arg("-C")
                .arg(&package_root)
                .arg(".")
                .status()?
                .success()
        );
        let shim = directory.path().join("cxs-shim");
        fs::write(&shim, "#!/bin/sh\nprintf 'codex-cli 0.147.0\\n'\n")?;
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
        let sha256sum = directory.path().join("sha256sum");
        fs::write(
            &sha256sum,
            "#!/bin/sh\nif command -v shasum >/dev/null 2>&1; then exec shasum -a 256 \"$@\"; fi\nexec /usr/bin/sha256sum \"$@\"\n",
        )?;
        fs::set_permissions(&sha256sum, fs::Permissions::from_mode(0o700))?;
        let root = home.join(".local/lib/codex-shuttle");
        let release = "codex-0.147.0-official";
        let executor = format!("{}/current/bin/codex", root.display());
        let codex_sha256 = sha256_file(&codex)?;
        let metadata_json = format!(r#"{{"executor_sha256":"{EXECUTOR_SHA256_PLACEHOLDER}"}}"#);
        let script = render_install_script(
            "gpu",
            &"a".repeat(64),
            "codex-cli 0.147.0-alpha.6.5",
            "codex-cli 0.147.0",
            root.to_str().unwrap(),
            release,
            package.to_str().unwrap(),
            &executor,
            shim.to_str().unwrap(),
            "{\"profile\":\"gpu\"}",
            &metadata_json,
            true,
        );
        let output = Command::new("sh")
            .env("HOME", &home)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    directory.path().display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .arg("-c")
            .arg(script)
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(root.join("current/bin/codex").is_file());
        assert_eq!(
            fs::read_to_string(root.join(format!("releases/{release}/executor.path")))?.trim(),
            executor
        );
        assert_eq!(
            fs::read_to_string(root.join(format!("releases/{release}/install.json")))?,
            format!("{{\"executor_sha256\":\"{codex_sha256}\"}}\n")
        );
        Ok(())
    }
}
