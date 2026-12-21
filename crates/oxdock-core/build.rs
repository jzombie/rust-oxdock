fn main() {
    // Capture this build's compilation info as typed consts.
    // The materialization (OUT_DIR read, guarded write, rerun
    // directives) is owned by `oxdock_fs::env`.
    oxdock_fs::env::write_compile_info_to_out_dir()
        .expect("write generated compile_info.rs to OUT_DIR");
}
