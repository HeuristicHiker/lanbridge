//! Checking for a newer build, downloading it, and putting it in place.
//!
//! This is the only part of lanbridge that touches the internet, and it runs
//! only when asked: nothing here happens without a click.
//!
//! Each file in the project's rolling release has a small companion,
//! `<file>.build`, holding the commit it was built from. Checking means
//! fetching that and comparing it with this build.
//!
//! There are two ways to take a newer build:
//!
//! * [`download`] saves it to the Downloads folder and does nothing more.
//! * [`install`] puts it where the running copy is, keeping the old copy
//!   beside it until the new one has started, and [`Installed::relaunch`]
//!   opens it. The app then quits. Nothing else is involved: no installer,
//!   no helper process, nothing that keeps running.
//!
//! The transfers are done by the `curl` that ships with Windows and macOS,
//! run by its full system path, restricted to HTTPS. That keeps a TLS
//! implementation out of this program and uses the operating system's own
//! certificate store. Nothing is sent beyond the two requests themselves.
//!
//! What this trusts: GitHub, the HTTPS connection to it, and whatever is in
//! the release. On macOS an update is also required to be signed by the same
//! certificate as the running copy. On Windows the builds are unsigned, so
//! an update is exactly as trustworthy as the repository's release.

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

/// A newer build that has been put where the running copy was.
#[derive(Debug)]
pub struct Installed {
    /// What to open: the program file on Windows, the app bundle on macOS.
    target: PathBuf,
}

impl Installed {
    /// Opens the new copy. Call this once the running copy has let go of
    /// its network port and its single-instance lock, then quit.
    pub fn relaunch(&self) -> Result<(), String> {
        let mut command = if cfg!(target_os = "macos") {
            let mut c = Command::new("/usr/bin/open");
            // -n: a new instance, even though this one is still closing.
            c.arg("-n").arg(&self.target);
            c
        } else {
            Command::new(&self.target)
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("the update is in place but could not be opened ({e}). Close LanBridge and open it again."))
    }
}

/// Where the previous copy waits until the new one has started, and where a
/// new copy is assembled before it takes the real name.
fn beside(target: &Path, suffix: &str) -> PathBuf {
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    target.with_file_name(name)
}

/// Downloads the release's build for this operating system and puts it in
/// place of the running copy. The running copy keeps running: an open
/// program can be renamed, just not overwritten.
pub fn install() -> Result<Installed, String> {
    let asset = asset()?;
    let target = install_target()?;
    let (staged, previous) = (beside(&target, ".new"), beside(&target, ".old"));
    remove(&staged);
    let fetched = fetch_into(asset, &staged);
    if let Err(e) = fetched {
        remove(&staged);
        return Err(e);
    }
    // The swap: two renames in one folder. If the second fails, the first
    // is undone, so there is always a working copy under the real name.
    remove(&previous);
    std::fs::rename(&target, &previous).map_err(|e| {
        remove(&staged);
        format!("could not replace {} ({e}). Use Download instead and replace it by hand.", target.display())
    })?;
    if let Err(e) = std::fs::rename(&staged, &target) {
        let _ = std::fs::rename(&previous, &target);
        remove(&staged);
        return Err(format!("could not put the update in place ({e})"));
    }
    Ok(Installed { target })
}

/// Deletes what an update leaves beside the app: the previous copy, kept
/// until the new one had started. Called when the app opens. The previous
/// copy may still be closing, so this keeps trying for a few seconds.
pub fn clean_up_after_install() {
    let Ok(target) = install_target() else { return };
    let leftovers = [beside(&target, ".old"), beside(&target, ".new")];
    for _ in 0..20 {
        leftovers.iter().for_each(|path| remove(path));
        if leftovers.iter().all(|path| !path.exists()) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// Deletes a file or a folder, whichever it is. A missing one is fine.
fn remove(path: &Path) {
    if path.is_dir() {
        let _ = std::fs::remove_dir_all(path);
    } else {
        let _ = std::fs::remove_file(path);
    }
}

/// The thing an update replaces: this program's file on Windows.
#[cfg(not(target_os = "macos"))]
fn install_target() -> Result<PathBuf, String> {
    if !cfg!(target_os = "windows") {
        return Err("there are no builds for this operating system".to_string());
    }
    std::env::current_exe().map_err(|e| format!("could not find where LanBridge is running from ({e})"))
}

/// The thing an update replaces: on macOS the app bundle this program is
/// running inside, `LanBridge.app/Contents/MacOS/lanbridge`.
#[cfg(target_os = "macos")]
fn install_target() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("could not find where LanBridge is running from ({e})"))?;
    let bundle = exe.ancestors().nth(3).filter(|b| b.extension().is_some_and(|e| e == "app") && exe.starts_with(b.join("Contents").join("MacOS")));
    let Some(bundle) = bundle else {
        return Err("this copy of LanBridge is not inside an app bundle, so it cannot replace itself".to_string());
    };
    // Opened straight from the disk image or the Downloads folder, macOS
    // runs a read-only temporary copy: there is nothing lasting to replace.
    if bundle.components().any(|c| c.as_os_str() == "AppTranslocation") || bundle.starts_with("/Volumes") {
        return Err("macOS is running LanBridge from a temporary copy. Move it to Applications, open it from there, then update.".to_string());
    }
    Ok(bundle.to_path_buf())
}

/// Windows: the release file is the program itself.
#[cfg(not(target_os = "macos"))]
fn fetch_into(asset: &str, staged: &Path) -> Result<(), String> {
    curl(&["--max-time", "900", "--max-filesize", "268435456", "--output"], Some(staged), &format!("{RELEASE}{asset}"))?;
    // Not a check of who made it, only that it is a whole Windows program
    // and not, say, an error page saved under its name.
    let looks_right = std::fs::read(staged).is_ok_and(|bytes| is_windows_program(&bytes));
    if looks_right {
        Ok(())
    } else {
        Err("what was downloaded is not a Windows program".to_string())
    }
}

/// True for the layout every Windows program file has: an "MZ" header
/// pointing at a "PE" header that lies inside the file.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn is_windows_program(bytes: &[u8]) -> bool {
    let Some(at) = bytes.get(0x3C..0x40) else { return false };
    let pe = u32::from_le_bytes([at[0], at[1], at[2], at[3]]) as usize;
    bytes.starts_with(b"MZ") && pe.checked_add(4).and_then(|end| bytes.get(pe..end)) == Some(b"PE\0\0".as_slice())
}

/// macOS: the release file is a disk image holding the app. It is mounted
/// out of sight, checked, copied out, and unmounted.
#[cfg(target_os = "macos")]
fn fetch_into(asset: &str, staged: &Path) -> Result<(), String> {
    let work = std::env::temp_dir().join(format!("lanbridge-update-{}", std::process::id()));
    remove(&work);
    let (image, mount) = (work.join("update.dmg"), work.join("mount"));
    std::fs::create_dir_all(&mount).map_err(|e| format!("could not use {}: {e}", work.display()))?;
    let result = (|| {
        curl(&["--max-time", "900", "--max-filesize", "268435456", "--output"], Some(&image), &format!("{RELEASE}{asset}"))?;
        let mount_point = mount.to_string_lossy();
        tool("/usr/bin/hdiutil", &["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint", &mount_point, &image.to_string_lossy()])
            .map_err(|e| format!("could not open the downloaded disk image ({e})"))?;
        let copied = copy_checked_app(&mount.join("LanBridge.app"), staged);
        let _ = tool("/usr/bin/hdiutil", &["detach", &mount_point, "-force"]);
        copied
    })();
    remove(&work);
    result
}

/// Checks the app in the mounted image and copies it to `staged`.
#[cfg(target_os = "macos")]
fn copy_checked_app(new_app: &Path, staged: &Path) -> Result<(), String> {
    if !new_app.join("Contents").join("MacOS").join("lanbridge").is_file() {
        return Err("the downloaded disk image does not contain LanBridge".to_string());
    }
    let new_app_text = new_app.to_string_lossy();
    // Whole and unmodified since it was signed.
    tool("/usr/bin/codesign", &["--verify", "--deep", "--strict", &new_app_text])
        .map_err(|e| format!("the update's signature does not check out ({e})"))?;
    // And signed by whoever signed this copy. A signed app carries a rule,
    // its "designated requirement", that says what counts as the same app;
    // it is the rule macOS itself uses to decide whether an update keeps
    // this app's privacy permissions. The update must satisfy this copy's.
    if let Some(rule) = install_target().ok().and_then(|current| designated_requirement(&current)) {
        tool("/usr/bin/codesign", &["--verify", &format!("-R={rule}"), &new_app_text])
            .map_err(|_| "the update is not signed by the same certificate as this copy of LanBridge, so it was not installed".to_string())?;
    }
    tool("/usr/bin/ditto", &[&new_app_text, &staged.to_string_lossy()]).map_err(|e| format!("could not copy the update into place ({e})"))?;
    Ok(())
}

/// The rule the running app's signature sets for what counts as the same
/// app, or `None` if it names no signer: an ad-hoc signature (a build from
/// source) only ever matches its own exact bytes, so no update could pass.
#[cfg(target_os = "macos")]
fn designated_requirement(app: &Path) -> Option<String> {
    let said = tool("/usr/bin/codesign", &["--display", "--requirements", "-", &app.to_string_lossy()]).ok()?;
    parse_designated_requirement(&said)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_designated_requirement(codesign_output: &str) -> Option<String> {
    let rule = codesign_output.lines().find_map(|line| line.split_once("designated => ").map(|(_, rule)| rule.trim()))?;
    (!rule.is_empty() && !rule.contains("cdhash")).then(|| rule.to_string())
}

/// Runs one of the operating system's own tools, by full path, and returns
/// what it printed. An error carries what the tool said went wrong.
#[cfg(target_os = "macos")]
fn tool(path: &str, args: &[&str]) -> Result<String, String> {
    let result = Command::new(path).args(args).stdin(Stdio::null()).output().map_err(|e| format!("could not run {path} ({e})"))?;
    if result.status.success() {
        Ok(String::from_utf8_lossy(&result.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&result.stderr).trim().to_string())
    }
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
    fn leftovers_sit_beside_the_app_under_its_own_name() {
        assert_eq!(beside(Path::new("/Applications/LanBridge.app"), ".old"), Path::new("/Applications/LanBridge.app.old"));
        assert_eq!(beside(Path::new("C:\\Tools\\lanbridge (1).exe"), ".new"), Path::new("C:\\Tools\\lanbridge (1).exe.new"));
    }

    #[test]
    fn a_windows_program_is_told_from_other_downloads() {
        let mut program = vec![0u8; 0x100];
        program[..2].copy_from_slice(b"MZ");
        program[0x3C] = 0x80;
        program[0x80..0x84].copy_from_slice(b"PE\0\0");
        assert!(is_windows_program(&program));

        assert!(!is_windows_program(b"<!DOCTYPE html><html>Not Found</html>"));
        assert!(!is_windows_program(b"MZ"));
        assert!(!is_windows_program(&[]));
        // The header points past the end of the file.
        let mut cut_short = program.clone();
        cut_short.truncate(0x82);
        assert!(!is_windows_program(&cut_short));
        let mut wild = program.clone();
        wild[0x3C..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(!is_windows_program(&wild));
    }

    #[test]
    fn the_signer_rule_is_read_from_what_codesign_prints() {
        let signed = "Executable=/Applications/LanBridge.app/Contents/MacOS/lanbridge\ndesignated => identifier \"io.github.heuristichiker.lanbridge\" and certificate leaf = H\"b35c58d39ad2982a48c1ee719b37679a50ae9e39\"\n";
        assert_eq!(
            parse_designated_requirement(signed).as_deref(),
            Some("identifier \"io.github.heuristichiker.lanbridge\" and certificate leaf = H\"b35c58d39ad2982a48c1ee719b37679a50ae9e39\"")
        );
        // Some versions print it as a comment.
        assert!(parse_designated_requirement("# designated => identifier \"x\" and certificate leaf = H\"00\"").is_some());
        // An ad-hoc signature names no signer.
        assert_eq!(parse_designated_requirement("designated => cdhash H\"0123456789abcdef0123456789abcdef01234567\""), None);
        assert_eq!(parse_designated_requirement("no requirement here"), None);
    }

    #[test]
    fn only_a_downloaded_file_can_be_revealed() {
        // Must not panic or act on paths outside the Downloads folder.
        reveal(Path::new("/"));
        reveal(Path::new("C:\\Windows\\System32\\cmd.exe"));
    }
}
