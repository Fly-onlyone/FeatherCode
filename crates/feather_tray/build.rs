fn main() {
    #[cfg(not(target_os = "windows"))]
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(target_os = "windows")]
    {
        println!("cargo:rerun-if-env-changed=RELEASE_CHANNEL");
        println!("cargo:rerun-if-env-changed=GITHUB_RUN_NUMBER");

        // GPUI's feature `windows-manifest` brings the manifest. A second one does not link.
        windows_resources::compile(false).expect("failed to compile Windows resources");
    }
}
