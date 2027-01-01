fn main() {
  // `tauri_build::build()` embeds the Windows Common Controls v6 manifest on
  // the app binary, but not on `cargo test` harnesses. Without it, Windows
  // loads comctl32 v5.82 and fails before `main` with STATUS_ENTRYPOINT_NOT_FOUND
  // (0xc0000139) on `TaskDialogIndirect` imported by `tauri-plugin-dialog`/`rfd`.
  if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
    && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
  {
    println!("cargo:rustc-link-arg-tests=/MANIFEST:EMBED");
    println!(
      "cargo:rustc-link-arg-tests=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
    );
  }
  tauri_build::build()
}
