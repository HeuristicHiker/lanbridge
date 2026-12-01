//! Checking for a newer build and downloading it.
//!
//! This is the only part of lanbridge that touches the internet, and it runs
//! only when asked. It never installs or runs what it downloads: the new
//! file is saved to the Downloads folder for the user to open.
//!
//! Each file in the project's rolling release has a small companion,
//! `<file>.build`, holding the commit it was built from. Checking means
//! fetching that and comparing it with this build; downloading means
//! fetching the file itself.
//!
//! The transfers are done by the `curl` that ships with Windows and macOS,
//! run by its full system path, restricted to HTTPS. That keeps a TLS
//! implementation out of this program and uses the operating system's own
//! certificate store. Nothing is sent beyond the two requests themselves.
//!
//! What this trusts: GitHub, the HTTPS connection to it, and whatever is in
//! the release. The builds are unsigned, so a download is exactly as
//! trustworthy as the repository's release and no more.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const RELEASE: &str = "https://github.com/HeuristicHiker/lanbridge/releases/download/latest/";

/// The release file for this operating system.
const ASSET: Option<&str> = if cfg!(target_os = "windows") {
    Some("lanbridge-windows-x64.exe")
} else if cfg!(target_os = "macos") {
    Some("lanbridge-macos-universal.dmg")
} else {
    None
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    /// This build's id: seven characters of a commit hash, or "dev".
    pub current: String,
    /// The id of the build in the release.
    pub latest: String,
    /// True if the release differs from what is running.
    pub available: bool,
}

/// Asks the release which build it holds.
pub fn check(current: &str) -> Result<UpdateInfo, String> {
    let latest = latest_build()?;
    Ok(UpdateInfo { current: current.to_string(), available: latest != current, latest })
}

/// Downloads the release's file for this operating system into the
/// Downloads folder and returns where it was saved.
pub fn download() -> Result<PathBuf, String> {
    let asset = asset()?;
    let build = latest_build()?;
    let folder = downloads_folder();
    std::fs::create_dir_all(&folder).map_err(|e| format!("could not use {}: {e}", folder.display()))?;
    let target = folder.join(versioned_name(asset, &build));
    // Downloaded under a temporary name, so a half-finished file is never
    // mistaken for the real thing.
    let partial = folder.join(format!("{}.part", versioned_name(asset, &build)));
    let result = curl(&["--max-time", "900", "--max-filesize", "268435456", "--output"], Some(&partial), &format!("{RELEASE}{asset}"));
    if let Err(e) = result {
        let _ = std::fs::remove_file(&partial);
        return Err(e);
    }
    std::fs::rename(&partial, &target).map_err(|e| format!("could not save {}: {e}", target.display()))?;
    Ok(target)
}

/// Shows the downloaded file in Explorer or Finder.
pub fn reveal(path: &Path) {
    // Only ever a file this module saved, in the folder it saved it to.
    if path.parent() != Some(downloads_folder().as_path()) || !path.is_file() {
        return;
    }
    let mut command = if cfg!(target_os = "windows") {
        let mut c = Command::new(system_root().join("explorer.exe"));
        c.arg(format!("/select,{}", path.display()));
        c
    } else {
        let mut c = Command::new("/usr/bin/open");
        c.arg("-R").arg(path);
        c
    };
    let _ = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

fn asset() -> Result<&'static str, String> {
    ASSET.ok_or_else(|| "there are no builds for this operating system".to_string())
}

fn latest_build() -> Result<String, String> {
    let asset = asset()?;
    let body = curl(&["--max-time", "20", "--max-filesize", "4096"], None, &format!("{RELEASE}{asset}.build"))?;
    parse_build(&String::from_utf8_lossy(&body))
        .ok_or_else(|| "the release did not say which build it holds".to_string())
}

/// The marker file holds one full commit hash. Anything else is refused, so
/// an error page or a redirect to something unexpected is never taken for a
/// build id.
fn parse_build(text: &str) -> Option<String> {
    let hash = text.trim();
    let valid = hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    valid.then(|| hash[..7].to_string())
}

/// `lanbridge-windows-x64.exe` becomes `lanbridge-windows-x64-abc1234.exe`.
fn versioned_name(asset: &str, build: &str) -> String {
    match asset.rsplit_once('.') {
        Some((stem, extension)) => format!("{stem}-{build}.{extension}"),
        None => format!("{asset}-{build}"),
    }
}

fn system_root() -> PathBuf {
    std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

/// The operating system's own curl, by full path, so a program of the same
/// name elsewhere on the search path is never run instead.
fn curl_path() -> PathBuf {
    if cfg!(target_os = "windows") {
        system_root().join("System32").join("curl.exe")
    } else {
        PathBuf::from("/usr/bin/curl")
    }
}

/// Fetches `url` over HTTPS only, following redirects to HTTPS only. With
/// `output` the body goes to that file; without, it is returned.
fn curl(options: &[&str], output: Option<&Path>, url: &str) -> Result<Vec<u8>, String> {
    let mut command = Command::new(curl_path());
    command.args(["--fail", "--silent", "--show-error", "--location", "--proto", "=https", "--proto-redir", "=https"]);
    command.args(options);
    if let Some(path) = output {
        command.arg(path);
    }
    command.arg(url).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        // Without this a console window flashes up for the helper.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let result = command.output().map_err(|e| format!("could not run the system's curl ({e})"))?;
    if result.status.success() {
        return Ok(result.stdout);
    }
    let said = String::from_utf8_lossy(&result.stderr);
    let said = said.trim().trim_start_matches("curl: ");
    Err(if said.is_empty() { "the download failed".to_string() } else { said.to_string() })
}

#[cfg(not(target_os = "windows"))]
fn downloads_folder() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home).join("Downloads"),
        None => std::env::temp_dir(),
    }
}

/// Windows lets the Downloads folder be moved, so it is asked for rather
/// than assumed.
#[cfg(target_os = "windows")]
fn downloads_folder() -> PathBuf {
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::OsStringExt;

    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);
    /// FOLDERID_Downloads.
    const DOWNLOADS: Guid = Guid(0x374D_E290, 0x123F, 0x4565, [0x91, 0x64, 0x39, 0xC4, 0x92, 0x5E, 0x46, 0x7B]);

    #[link(name = "shell32")]
    extern "system" {
        fn SHGetKnownFolderPath(id: *const Guid, flags: u32, token: isize, path: *mut *mut u16) -> i32;
    }
    #[link(name = "ole32")]
    extern "system" {
        fn CoTaskMemFree(memory: *mut c_void);
    }

    let mut raw: *mut u16 = std::ptr::null_mut();
    // SAFETY: the id and the out-pointer are valid. On success the system
    // returns a zero-terminated string it allocated, which is read up to
    // its terminator and then freed with the matching call; on failure the
    // pointer may still need freeing, and freeing null is allowed.
    let found = unsafe {
        let ok = SHGetKnownFolderPath(&DOWNLOADS, 0, 0, &mut raw) == 0 && !raw.is_null();
        let path = ok.then(|| {
            let mut len = 0;
            while *raw.add(len) != 0 {
                len += 1;
            }
            PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(raw, len)))
        });
        CoTaskMemFree(raw as *mut c_void);
        path
    };
    found.unwrap_or_else(|| match std::env::var_os("USERPROFILE") {
        Some(profile) => PathBuf::from(profile).join("Downloads"),
        None => std::env::temp_dir(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_marker_is_one_full_commit_hash() {
        let hash = "29fbc8b0a1c2d3e4f5061728394a5b6c7d8e9f00";
        assert_eq!(parse_build(hash), Some("29fbc8b".into()));
        assert_eq!(parse_build(&format!("{hash}\n")), Some("29fbc8b".into()));
    }

    #[test]
    fn anything_else_is_not_taken_for_a_build() {
        for junk in ["", "29fbc8b", "<!DOCTYPE html><html>Not Found</html>", "Not Found", &"g".repeat(40), &"A".repeat(40), &"a".repeat(41)] {
            assert_eq!(parse_build(junk), None, "{junk:?}");
        }
        let two = format!("{}\n{}", "a".repeat(40), "b".repeat(40));
        assert_eq!(parse_build(&two), None);
    }

    #[test]
    fn downloads_are_named_after_their_build() {
        assert_eq!(versioned_name("lanbridge-windows-x64.exe", "29fbc8b"), "lanbridge-windows-x64-29fbc8b.exe");
        assert_eq!(versioned_name("lanbridge-macos-universal.dmg", "abc1234"), "lanbridge-macos-universal-abc1234.dmg");
        assert_eq!(versioned_name("plain", "abc1234"), "plain-abc1234");
    }

    #[test]
    fn the_downloads_folder_is_a_real_absolute_path() {
        let folder = downloads_folder();
        assert!(folder.is_absolute(), "{folder:?}");
    }

    #[test]
    fn only_a_downloaded_file_can_be_revealed() {
        // Must not panic or act on paths outside the Downloads folder.
        reveal(Path::new("/"));
        reveal(Path::new("C:\\Windows\\System32\\cmd.exe"));
    }
}
