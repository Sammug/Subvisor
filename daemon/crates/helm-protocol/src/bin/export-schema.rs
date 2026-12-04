//! Writes `protocol/schemas/helm-protocol.schema.json` from the Rust protocol types
//! and removes any other (stale) schema files there.

fn main() -> anyhow::Result<()> {
    let dir = helm_protocol::protocol_dir().join("schemas");
    std::fs::create_dir_all(&dir)?;
    for entry in std::fs::read_dir(&dir)? {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.ends_with(".schema.json") && name != helm_protocol::SCHEMA_FILE {
            std::fs::remove_file(&path)?;
            println!("removed {}", path.display());
        }
    }
    let path = dir.join(helm_protocol::SCHEMA_FILE);
    std::fs::write(&path, helm_protocol::render(&helm_protocol::schema())?)?;
    println!("wrote {}", path.display());
    Ok(())
}
