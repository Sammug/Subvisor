//! Writes `protocol/schemas/*.schema.json` from the Rust protocol types.

fn main() -> anyhow::Result<()> {
    let dir = helm_protocol::protocol_dir().join("schemas");
    std::fs::create_dir_all(&dir)?;
    for (name, schema) in helm_protocol::schemas() {
        let path = dir.join(format!("{name}.schema.json"));
        std::fs::write(&path, helm_protocol::render(&schema)?)?;
        println!("wrote {}", path.display());
    }
    Ok(())
}
