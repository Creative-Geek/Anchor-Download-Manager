//! Browser Native Messaging manifest generation and per-browser registration (Chrome, Edge,
//! Brave, Chromium/Helium, and Firefox).

use std::path::{Path, PathBuf};

use crate::{HostConfig, HostError, native_host_executable};

use super::PINNED_EXTENSION_ID;

/// The native messaging host name the extension connects to; also the manifest's file name.
const NATIVE_HOST_NAME: &str = "com.anchor.host";

/// The Firefox add-on id. It is fixed in `manifest.firefox.json`; a temporary add-on keeps it,
/// and the host's `allowed_extensions` must name exactly this string.
pub const FIREFOX_EXTENSION_ID: &str = "anchor@anchor-download-manager";

/// The Chromium manifest body, given the host executable and the extension id.
pub(super) fn native_messaging_manifest(host_exe: &Path, ext_id: &str) -> serde_json::Value {
    serde_json::json!({
        "name": NATIVE_HOST_NAME,
        "description": "Anchor Downloader Native Messaging Host",
        "path": host_exe.to_string_lossy(),
        "type": "stdio",
        "allowed_origins": [
            format!("chrome-extension://{ext_id}/")
        ]
    })
}

/// The Firefox manifest body. Firefox names allowed add-ons by their Gecko id, not by a
/// `chrome-extension://` origin, so this is a separate file (and a separate registration).
pub(super) fn firefox_manifest(host_exe: &Path) -> serde_json::Value {
    serde_json::json!({
        "name": NATIVE_HOST_NAME,
        "description": "Anchor Downloader Native Messaging Host",
        "path": host_exe.to_string_lossy(),
        "type": "stdio",
        "allowed_extensions": [FIREFOX_EXTENSION_ID]
    })
}

/// Where each browser family looks for a native messaging host: the base key or directory the
/// manifest is filed under, under the current user's account.
///
/// A browser reads only its own location, with one exception: a chromium-branded build (Helium is
/// one) reads Chromium's key first and falls back to Chrome's. That fallback is why Helium worked
/// with nothing but Chrome's registration (docs/tracking.md, P-39); Chromium's location is written
/// explicitly so a build that stops falling back still finds the host.
#[cfg(windows)]
pub(super) const BROWSER_TARGETS: &[(&str, &str)] = &[
    (
        "Google Chrome",
        r"Software\Google\Chrome\NativeMessagingHosts",
    ),
    (
        "Microsoft Edge",
        r"Software\Microsoft\Edge\NativeMessagingHosts",
    ),
    (
        "Brave",
        r"Software\BraveSoftware\Brave-Browser\NativeMessagingHosts",
    ),
    ("Helium", r"Software\Chromium\NativeMessagingHosts"),
];

#[cfg(target_os = "macos")]
pub(super) const BROWSER_TARGETS: &[(&str, &str)] = &[
    (
        "Google Chrome",
        "Library/Application Support/Google/Chrome/NativeMessagingHosts",
    ),
    (
        "Brave",
        "Library/Application Support/BraveSoftware/Brave-Browser/NativeMessagingHosts",
    ),
    (
        "Helium",
        "Library/Application Support/Chromium/NativeMessagingHosts",
    ),
];

#[cfg(all(unix, not(target_os = "macos")))]
pub(super) const BROWSER_TARGETS: &[(&str, &str)] = &[
    (
        "Google Chrome",
        ".config/google-chrome/NativeMessagingHosts",
    ),
    (
        "Brave",
        ".config/BraveSoftware/Brave-Browser/NativeMessagingHosts",
    ),
    ("Helium", ".config/chromium/NativeMessagingHosts"),
];

/// Where Firefox reads its native messaging manifest. Firefox is not a Chromium location: on
/// Windows it is a registry key under Mozilla, and on Unix it is a per-user directory beside the
/// other Mozilla data.
#[cfg(windows)]
const FIREFOX_TARGET: &str = r"Software\Mozilla\NativeMessagingHosts";
#[cfg(target_os = "macos")]
const FIREFOX_TARGET: &str = "Library/Application Support/Mozilla/NativeMessagingHosts";
#[cfg(all(unix, not(target_os = "macos")))]
const FIREFOX_TARGET: &str = ".mozilla/native-messaging-hosts";

/// One browser family's registration outcome, ready to be reported.
#[derive(Debug)]
pub struct RegistrationTarget {
    /// The browser family the location belongs to.
    pub browser: &'static str,
    /// The registry key or directory that was written, as the user would see it.
    pub location: String,
    /// `Ok(())` when the browser can now find the manifest; the reason when it cannot.
    pub outcome: Result<(), String>,
}

/// The manifest path and what each browser family's registration said.
#[derive(Debug)]
pub struct RegistrationReport {
    pub manifest: PathBuf,
    pub targets: Vec<RegistrationTarget>,
}

/// Writes the manifest under every browser family's location.
///
/// Failure per target is collected, not returned: the manifest itself is already written, and the
/// caller reports which browsers can find it and which cannot.
#[cfg(windows)]
fn register_targets(manifest_path: &Path, _manifest_bytes: &[u8]) -> Vec<RegistrationTarget> {
    let manifest = manifest_path.to_string_lossy().into_owned();
    BROWSER_TARGETS
        .iter()
        .map(|&(browser, base)| {
            let key = format!(r"HKCU\{base}\{NATIVE_HOST_NAME}");
            let outcome = match std::process::Command::new("reg")
                .args(["add", &key, "/ve", "/t", "REG_SZ", "/d", &manifest, "/f"])
                .output()
            {
                Ok(output) if output.status.success() => Ok(()),
                Ok(output) => Err(reg_failure(&output)),
                Err(e) => Err(format!("could not run reg: {e}")),
            };
            RegistrationTarget {
                browser,
                location: key,
                outcome,
            }
        })
        .collect()
}

/// The first useful line `reg` printed, or its exit code when it printed none.
#[cfg(windows)]
fn reg_failure(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    match stderr.lines().map(str::trim).find(|line| !line.is_empty()) {
        Some(line) => line.to_string(),
        None => format!("reg exited with {}", output.status),
    }
}

#[cfg(not(windows))]
fn register_targets(_manifest_path: &Path, manifest_bytes: &[u8]) -> Vec<RegistrationTarget> {
    let home = std::env::var("HOME").ok().map(PathBuf::from);
    BROWSER_TARGETS
        .iter()
        .map(|&(browser, dir)| {
            let Some(home) = &home else {
                return RegistrationTarget {
                    browser,
                    location: dir.to_string(),
                    outcome: Err("HOME is not set".into()),
                };
            };
            let directory = home.join(dir);
            let outcome = std::fs::create_dir_all(&directory)
                .and_then(|()| {
                    std::fs::write(
                        directory.join(format!("{NATIVE_HOST_NAME}.json")),
                        manifest_bytes,
                    )
                })
                .map_err(|e| e.to_string());
            RegistrationTarget {
                browser,
                location: directory.to_string_lossy().into_owned(),
                outcome,
            }
        })
        .collect()
}

/// Registers the Firefox manifest. Windows points its own registry key at the manifest file; Unix
/// writes the manifest into Firefox's per-user directory.
#[cfg(windows)]
fn register_firefox(manifest_path: &Path, _manifest_bytes: &[u8]) -> RegistrationTarget {
    let manifest = manifest_path.to_string_lossy().into_owned();
    let key = format!(r"HKCU\{FIREFOX_TARGET}\{NATIVE_HOST_NAME}");
    let outcome = match std::process::Command::new("reg")
        .args(["add", &key, "/ve", "/t", "REG_SZ", "/d", &manifest, "/f"])
        .output()
    {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(reg_failure(&output)),
        Err(e) => Err(format!("could not run reg: {e}")),
    };
    RegistrationTarget {
        browser: "Firefox",
        location: key,
        outcome,
    }
}

#[cfg(not(windows))]
fn register_firefox(_manifest_path: &Path, manifest_bytes: &[u8]) -> RegistrationTarget {
    let home = std::env::var("HOME").ok().map(PathBuf::from);
    let Some(home) = home else {
        return RegistrationTarget {
            browser: "Firefox",
            location: FIREFOX_TARGET.to_string(),
            outcome: Err("HOME is not set".into()),
        };
    };
    let directory = home.join(FIREFOX_TARGET);
    let outcome = std::fs::create_dir_all(&directory)
        .and_then(|()| {
            std::fs::write(
                directory.join(format!("{NATIVE_HOST_NAME}.json")),
                manifest_bytes,
            )
        })
        .map_err(|e| e.to_string());
    RegistrationTarget {
        browser: "Firefox",
        location: directory.to_string_lossy().into_owned(),
        outcome,
    }
}

/// Registers the Native Messaging manifest for Chrome, Brave and Chromium's own location (Helium)
/// and Firefox on the current user account.
///
/// The manifest points at the sibling `anchor-host` executable when one exists, so a GUI that
/// offers registration (`anchor.exe`) cannot register itself. The Chromium manifest declares the
/// pinned extension id with its `key`, so the same `allowed_origins` holds in every browser.
/// Firefox has its own manifest with `allowed_extensions` and a separate Mozilla location.
pub fn register_native_messaging_manifest(
    config: &HostConfig,
    extension_id: Option<&str>,
) -> Result<RegistrationReport, HostError> {
    let ext_id = extension_id.unwrap_or(PINNED_EXTENSION_ID);
    let exe = native_host_executable(&std::env::current_exe()?)?;

    let manifest = native_messaging_manifest(&exe, ext_id);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    let manifest_path = config.data_dir.join(format!("{NATIVE_HOST_NAME}.json"));
    std::fs::write(&manifest_path, &manifest_bytes)?;

    let firefox = firefox_manifest(&exe);
    let firefox_bytes = serde_json::to_vec_pretty(&firefox)?;
    let firefox_path = config
        .data_dir
        .join(format!("{NATIVE_HOST_NAME}.firefox.json"));
    std::fs::write(&firefox_path, &firefox_bytes)?;

    let mut targets = register_targets(&manifest_path, &manifest_bytes);
    targets.push(register_firefox(&firefox_path, &firefox_bytes));

    Ok(RegistrationReport {
        manifest: manifest_path,
        targets,
    })
}
