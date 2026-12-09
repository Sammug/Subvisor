//! Discovery file (`$SUBVISOR_HOME/daemon.json`).

use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use subvisor_protocol::DaemonInfo;

const FILE: &str = "daemon.json";

/// `$SUBVISOR_HOME`, or `~/.subvisor`.
pub fn subvisor_home() -> PathBuf {
    if let Some(h) = std::env::var_os("SUBVISOR_HOME") {
        return PathBuf::from(h);
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".subvisor")
}

/// Create the home directory (mode `0700` on Unix).
pub fn ensure_home(home: &Path) -> io::Result<()> {
    std::fs::create_dir_all(home)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Atomically write the discovery file (`0600` on Unix).
pub fn write(home: &Path, info: &DaemonInfo) -> io::Result<()> {
    let tmp = home.join("daemon.json.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    f.write_all(&serde_json::to_vec(info).map_err(io::Error::other)?)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, home.join(FILE))
}

/// Read the discovery file; `None` when it does not exist.
pub fn read(home: &Path) -> io::Result<Option<DaemonInfo>> {
    match std::fs::read(home.join(FILE)) {
        Ok(b) => serde_json::from_slice(&b)
            .map(Some)
            .map_err(io::Error::other),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Remove the discovery file only if it still names `pid`.
pub fn remove_if_owned(home: &Path, pid: u32) -> io::Result<()> {
    match read(home) {
        Ok(Some(i)) if i.pid == pid => match std::fs::remove_file(home.join(FILE)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
        _ => Ok(()),
    }
}

/// Whether something accepts TCP connections on the daemon's port (500 ms timeout).
pub async fn is_alive(info: &DaemonInfo) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], info.port));
    matches!(
        tokio::time::timeout(
            Duration::from_millis(500),
            tokio::net::TcpStream::connect(addr)
        )
        .await,
        Ok(Ok(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use subvisor_protocol::DaemonInfo;

    fn info(pid: u32, port: u16) -> DaemonInfo {
        DaemonInfo {
            port,
            token: "tok".into(),
            pid,
            version: "0.0.1".into(),
        }
    }

    #[test]
    fn write_then_read_round_trips() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(read(d.path()).unwrap(), None);
        write(d.path(), &info(42, 1234)).unwrap();
        assert_eq!(read(d.path()).unwrap(), Some(info(42, 1234)));
    }

    #[cfg(unix)]
    #[test]
    fn discovery_file_is_0600_and_home_0700() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("h");
        ensure_home(&home).unwrap();
        write(&home, &info(1, 2)).unwrap();
        let m = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(m(&home), 0o700);
        assert_eq!(m(&home.join("daemon.json")), 0o600);
    }

    #[test]
    fn remove_if_owned_ignores_other_pid() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), &info(7, 1)).unwrap();
        remove_if_owned(d.path(), 8).unwrap();
        assert!(read(d.path()).unwrap().is_some());
        remove_if_owned(d.path(), 7).unwrap();
        assert!(read(d.path()).unwrap().is_none());
    }

    #[tokio::test]
    async fn is_alive_false_for_closed_port() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(is_alive(&info(1, port)).await);
        drop(l);
        assert!(!is_alive(&info(1, port)).await);
    }
}
