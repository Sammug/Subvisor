//! The Claude Code plugin Subvisor installs: hooks that run `subvisor hook <Event>
//! --template <n>` (see [`HOOKS_TEMPLATE_VERSION`]).

use std::io::{self, Write};
use std::path::Path;

use subvisor_protocol::HOOKS_TEMPLATE_VERSION;

const HOOKS_TMPL: &str = include_str!("../../../claude-plugin/hooks/hooks.json.tmpl");
const PLUGIN_TMPL: &str = include_str!("../../../claude-plugin/.claude-plugin/plugin.json");
const MARKETPLACE_TMPL: &str =
    include_str!("../../../claude-plugin/.claude-plugin/marketplace.json");

/// Plugin name (`subvisor@subvisor-local`).
pub const PLUGIN_NAME: &str = "subvisor";
/// Marketplace name.
pub const MARKETPLACE_NAME: &str = "subvisor-local";

/// Write the plugin and its marketplace manifest into `dir`, with the absolute,
/// canonicalized `subvisor_bin` and the template version substituted into every
/// hook command. Directories are
/// `0700` and files `0600` on Unix. Safe to call repeatedly.
pub fn materialize_plugin(dir: &Path, subvisor_bin: &Path) -> io::Result<()> {
    let bin = subvisor_bin.canonicalize()?;
    let bin = bin
        .to_str()
        .ok_or_else(|| io::Error::other("subvisor path is not valid UTF-8"))?;
    // Single-quote for the shell (nothing expands inside), then JSON-escape because the
    // template places the command inside a JSON string.
    let quoted = format!("'{}'", bin.replace('\'', "'\\''"));
    let escaped = serde_json::to_string(&quoted).map_err(io::Error::other)?;
    let escaped = &escaped[1..escaped.len() - 1];
    let version = env!("CARGO_PKG_VERSION");

    let hooks = HOOKS_TMPL
        .replace("{{SUBVISOR_BIN}}", escaped)
        .replace("{{TEMPLATE}}", &HOOKS_TEMPLATE_VERSION.to_string());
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
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{n}", std::process::id()));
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
