fn main() {
    // CI stamps the commit so both machines can be checked to run the same
    // build. Local builds are just "dev".
    let build = std::env::var("GITHUB_SHA")
        .ok()
        .filter(|sha| sha.len() >= 7)
        .map(|sha| sha[..7].to_string())
        .unwrap_or_else(|| "dev".into());
    println!("cargo:rustc-env=LANBRIDGE_BUILD={build}");
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    // The UI is embedded in the executable; rebuild when it changes.
    println!("cargo:rerun-if-changed=../ui");

    tauri_build::build();
}
