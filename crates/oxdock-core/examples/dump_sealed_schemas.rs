//! Regenerate the rolling sealed-schema locks committed beside
//! this crate. Run after editing a spec in
//! `src/exec/sealed_schemas.rs`:
//! `cargo run -p oxdock-core --example dump_sealed_schemas`

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = oxdock_fs::GuardedPath::new_root_from_str(env!("CARGO_MANIFEST_DIR"))
        .map_err(|err| err.to_string())?;
    let dir = root.join("schemas").map_err(|err| err.to_string())?;
    schema_seal::dump_specs_to_dir(
        &oxdock_core::sealed_schemas::sealed_specs(),
        dir.as_path(),
        true,
    )?;
    Ok(())
}
