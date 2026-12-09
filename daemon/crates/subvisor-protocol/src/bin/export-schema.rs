//! Writes `protocol/schemas/subvisor-protocol.schema.json` from the Rust protocol types
//! and removes any other (stale) schema files there.

fn main() -> anyhow::Result<()> {
    let dir = subvisor_protocol::protocol_dir().join("schemas");
    std::fs::create_dir_all(&dir)?;
    for entry in std::fs::read_dir(&dir)? {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.ends_with(".schema.json") && name != subvisor_protocol::SCHEMA_FILE {
            std::fs::remove_file(&path)?;
            println!("removed {}", path.display());
        }
    }
    let path = dir.join(subvisor_protocol::SCHEMA_FILE);
    std::fs::write(
        &path,
        subvisor_protocol::render(&subvisor_protocol::schema())?,
    )?;
    println!("wrote {}", path.display());
    Ok(())
}
