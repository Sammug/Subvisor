//! The Claude Code plugin Helm installs: hooks that run `helm hook <Event>`.

use std::io::{self, Write};
use std::path::Path;

const HOOKS_TMPL: &str = include_str!("../../../claude-plugin/hooks/hooks.json.tmpl");
const PLUGIN_TMPL: &str = include_str!("../../../claude-plugin/.claude-plugin/plugin.json");
const MARKETPLACE_TMPL: &str =
    include_str!("../../../claude-plugin/.claude-plugin/marketplace.json");

/// Plugin name (`helm@helm-local`).
pub const PLUGIN_NAME: &str = "helm";
/// Marketplace name.
pub const MARKETPLACE_NAME: &str = "helm-local";

/// Write the plugin and its marketplace manifest into `dir`, with the absolute,
/// canonicalized `helm_bin` substituted into every hook command. Directories are
/// `0700` and files `0600` on Unix. Safe to call repeatedly.
pub fn materialize_plugin(dir: &Path, helm_bin: &Path) -> io::Result<()> {
    let bin = helm_bin.canonicalize()?;
    let bin = bin
        .to_str()
        .ok_or_else(|| io::Error::other("helm path is not valid UTF-8"))?;
    // The template places the path inside a JSON string, so substitute it escaped.
    let escaped = serde_json::to_string(bin).map_err(io::Error::other)?;
    let escaped = &escaped[1..escaped.len() - 1];
    let version = env!("CARGO_PKG_VERSION");

    let hooks = HOOKS_TMPL.replace("{{HELM_BIN}}", escaped);
    let plugin = PLUGIN_TMPL.replace("{{VERSION}}", version);
    let marketplace = MARKETPLACE_TMPL.replace("{{VERSION}}", version);

    make_dir(dir)?;
    make_dir(&dir.join(".claude-plugin"))?;
    make_dir(&dir.join("hooks"))?;
    write_file(&dir.join("hooks/hooks.json"), &hooks)?;
    write_file(&dir.join(".claude-plugin/plugin.json"), &plugin)?;
    write_file(&dir.join(".claude-plugin/marketplace.json"), &marketplace)
}

fn make_dir(p: &Path) -> io::Result<()> {
    std::fs::create_dir_all(p)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Atomic replace (a running `claude` never reads a half-written file).
fn write_file(path: &Path, content: &str) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    f.write_all(content.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}
