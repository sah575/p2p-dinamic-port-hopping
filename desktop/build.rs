fn main() {
    // Ayarlar'da gösterilen derleme bilgisi: CI'da çalıştırma numarası ve commit,
    // yerelde "yerel" ve git'ten kısa commit.
    let build = std::env::var("HOP_BUILD").unwrap_or_else(|_| "yerel".into());
    let commit = std::env::var("GITHUB_SHA")
        .ok()
        .or_else(|| {
            std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| String::from_utf8(o.stdout).ok())
        })
        .map(|s| s.trim().chars().take(7).collect::<String>())
        .unwrap_or_else(|| "bilinmiyor".into());
    println!("cargo:rustc-env=HOP_BUILD={build}");
    println!("cargo:rustc-env=HOP_COMMIT={commit}");
    println!("cargo:rerun-if-env-changed=HOP_BUILD");
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    println!("cargo:rerun-if-changed=../.git/HEAD");
    tauri_build::build()
}
