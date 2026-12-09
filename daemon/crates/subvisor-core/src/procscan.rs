//! Finding `claude` processes that do not report to Subvisor: sessions started
//! before the hooks were installed (spec §5.5, §5.8).
//!
//! Only the same user's processes are looked at, and only the pid, the
//! working directory and the start time leave this module. A command line is
//! never read: `ps` is asked for `comm` (the executable) and nothing more.
//!
//! A `claude` does not count when
//! - a reporting terminal session has its pid, or a terminal session in the
//!   log does and the process started no later than that session (after a
//!   daemon restart, until the session's next hook registers it again),
//! - it is a Subvisor-run agent's process or a descendant of one (found by
//!   ancestry from the daemon's own pid, so the adapters need not record
//!   child pids), or
//! - its parent is itself a `claude` (a helper process).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};
use subvisor_protocol::{UnconnectedSession, UnconnectedSessionsResult};

use crate::supervisor::Supervisor;

/// One line of `ps -A -o pid=,ppid=,uid=,lstart=,comm=`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcRow {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub started_at: DateTime<Utc>,
    /// The executable's base name.
    pub comm: String,
}

/// The `claude` processes that are terminal sessions.
#[derive(Debug, Clone, Default)]
pub(crate) struct KnownPids {
    /// Pids of live terminal sessions in this daemon run.
    pub reporting: HashSet<u32>,
    /// Pids of terminal sessions in the log, with when each session started.
    pub logged: HashMap<u32, DateTime<Utc>>,
}

impl KnownPids {
    /// Whether `row` is a known session's process. A logged pid counts only
    /// for a process that started no later than its session (`lstart` has
    /// whole seconds, so it never reads later): a reused pid does not.
    fn covers(&self, row: &ProcRow) -> bool {
        self.reporting.contains(&row.pid)
            || self
                .logged
                .get(&row.pid)
                .is_some_and(|started| row.started_at <= *started)
    }
}

/// Looks up the unconnected sessions, given the known sessions' pids.
/// Blocking: it runs `ps` and `lsof`.
pub(crate) type Scanner = Arc<dyn Fn(&KnownPids) -> Vec<UnconnectedSession> + Send + Sync>;

/// `lstart` is `Tue Dec  8 15:45:09 2026`, in local time.
fn parse_lstart(fields: &[&str]) -> Option<DateTime<Utc>> {
    let naive = NaiveDateTime::parse_from_str(&fields.join(" "), "%a %b %d %H:%M:%S %Y").ok()?;
    Some(
        Local
            .from_local_datetime(&naive)
            .earliest()?
            .with_timezone(&Utc),
    )
}

/// The rows of `ps` output owned by `me_uid`; lines that do not parse are skipped.
pub(crate) fn parse_ps(output: &str, me_uid: u32) -> Vec<ProcRow> {
    output
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            // pid ppid uid, five `lstart` words, then `comm` (a path, may hold spaces).
            if f.len() < 9 {
                return None;
            }
            let uid: u32 = f[2].parse().ok()?;
            if uid != me_uid {
                return None;
            }
            let comm = f[8..].join(" ");
            Some(ProcRow {
                pid: f[0].parse().ok()?,
                ppid: f[1].parse().ok()?,
                uid,
                started_at: parse_lstart(&f[3..8])?,
                comm: comm.rsplit('/').next().unwrap_or_default().to_string(),
            })
        })
        .collect()
}

/// Every process below `root` in the process tree (not `root` itself).
pub(crate) fn descendants(rows: &[ProcRow], root: u32) -> HashSet<u32> {
    let mut found = HashSet::new();
    let mut frontier = vec![root];
    while let Some(parent) = frontier.pop() {
        for r in rows.iter().filter(|r| r.ppid == parent) {
            if r.pid != root && found.insert(r.pid) {
                frontier.push(r.pid);
            }
        }
    }
    found
}

/// The pids of `claude` processes in `rows` that do not report to Subvisor.
pub(crate) fn unconnected(
    rows: &[ProcRow],
    known: &KnownPids,
    subvisor_children: &HashSet<u32>,
) -> Vec<u32> {
    let claude: HashSet<u32> = rows
        .iter()
        .filter(|r| r.comm == "claude")
        .map(|r| r.pid)
        .collect();
    rows.iter()
        .filter(|r| r.comm == "claude")
        .filter(|r| !known.covers(r))
        .filter(|r| !subvisor_children.contains(&r.pid) && !subvisor_children.contains(&r.ppid))
        .filter(|r| !claude.contains(&r.ppid))
        .map(|r| r.pid)
        .collect()
}

#[cfg(unix)]
fn run_ps() -> Option<String> {
    // An absolute path: never a `ps` found on the daemon's PATH.
    let ps = ["/bin/ps", "/usr/bin/ps"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())?;
    let out = std::process::Command::new(ps)
        .args(["-A", "-o", "pid=,ppid=,uid=,lstart=,comm="])
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The working directory of `pid`, if it can be read.
#[cfg(target_os = "linux")]
fn cwd_of(pid: u32) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/cwd"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

#[cfg(all(unix, not(target_os = "linux")))]
fn cwd_of(pid: u32) -> Option<String> {
    let lsof = ["/usr/sbin/lsof", "/usr/bin/lsof"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())?;
    let out = std::process::Command::new(lsof)
        .args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.strip_prefix('n'))
        .map(str::to_string)
}

/// The scanner of the real process table. A pid's cwd is looked up once
/// (keyed by pid and start time, so a reused pid is looked up again).
pub(crate) fn system_scanner() -> Scanner {
    let cwds: Mutex<HashMap<(u32, DateTime<Utc>), String>> = Mutex::new(HashMap::new());
    Arc::new(move |known| scan_system(known, &cwds))
}

#[cfg(unix)]
fn scan_system(
    known: &KnownPids,
    cwds: &Mutex<HashMap<(u32, DateTime<Utc>), String>>,
) -> Vec<UnconnectedSession> {
    let Some(text) = run_ps() else {
        return Vec::new();
    };
    let me = nix::unistd::getuid().as_raw();
    // Ancestry needs every user's rows (a helper may be reparented); only the
    // same user's are kept by `parse_ps`, which is all a Subvisor child can be.
    let rows = parse_ps(&text, me);
    let children = descendants(&rows, std::process::id());
    let pids = unconnected(&rows, known, &children);
    let mut cache = cwds.lock().unwrap_or_else(|e| e.into_inner());
    let found: Vec<UnconnectedSession> = rows
        .iter()
        .filter(|r| pids.contains(&r.pid))
        .map(|r| {
            let cwd = cache
                .entry((r.pid, r.started_at))
                .or_insert_with(|| cwd_of(r.pid).unwrap_or_default())
                .clone();
            UnconnectedSession {
                pid: r.pid,
                cwd,
                started_at: r
                    .started_at
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            }
        })
        .collect();
    cache.retain(|(pid, _), _| pids.contains(pid));
    found
}

#[cfg(not(unix))]
fn scan_system(
    _known: &KnownPids,
    _cwds: &Mutex<HashMap<(u32, DateTime<Utc>), String>>,
) -> Vec<UnconnectedSession> {
    Vec::new()
}

/// Start `sup`'s process scan, every `every`, only while an
/// approvals-capable client is connected. It holds the supervisor weakly and
/// stops on [`Supervisor::shutdown`] or once the supervisor is dropped. Not
/// started outside a Tokio runtime.
pub(crate) fn start_scan(sup: &Arc<Supervisor>, every: Duration, scanner: Scanner) {
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let weak = Arc::downgrade(sup);
    let stop = sup.sweep_stop.clone();
    rt.spawn(async move {
        let mut tick = tokio::time::interval(every.max(Duration::from_millis(1)));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                _ = tick.tick() => {}
            }
            let Some(sup) = weak.upgrade() else {
                return;
            };
            if sup.approvals_capable_clients() == 0 {
                // Nobody is looking: do not keep a stale list.
                sup.set_unconnected(Vec::new());
                continue;
            }
            let known = sup.known_terminal_pids();
            let scan = scanner.clone();
            if let Ok(found) = tokio::task::spawn_blocking(move || scan(&known)).await {
                sup.set_unconnected(found);
            }
        }
    });
}

impl Supervisor {
    /// The sessions the last process scan found (empty while no
    /// approvals-capable client is connected).
    pub fn unconnected_sessions(&self) -> UnconnectedSessionsResult {
        UnconnectedSessionsResult {
            sessions: self
                .unconnected
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        }
    }

    fn set_unconnected(&self, sessions: Vec<UnconnectedSession>) {
        *self.unconnected.lock().unwrap_or_else(|e| e.into_inner()) = sessions;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::EventBus;
    use crate::supervisor::SupervisorConfig;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use subvisor_store::Store;

    // Synthetic values only. 501 is "me".
    const PS: &str = "\
    1     0     0 Mon Dec  1 08:00:00 2026 /sbin/launchd
  100     1   501 Tue Dec  8 15:45:09 2026 /opt/tools/native-binary/claude
  101   100   501 Tue Dec  8 15:45:10 2026 /opt/tools/native-binary/claude
  102     1   502 Tue Dec  8 15:46:00 2026 claude
  200     1   501 Tue Dec  8 16:00:00 2026 claude
  300     1   501 Tue Dec  8 16:01:00 2026 /usr/local/bin/subvisor
  301   300   501 Tue Dec  8 16:02:00 2026 /bin/sh
  302   301   501 Tue Dec  8 16:02:01 2026 claude
  400     1   501 Tue Dec  8 16:03:00 2026 /Applications/My Tool/claude
garbage line
";

    fn rows() -> Vec<ProcRow> {
        parse_ps(PS, 501)
    }

    #[test]
    fn parse_ps_reads_rows() {
        let r = rows();
        let first = &r[0];
        assert_eq!((first.pid, first.ppid, first.uid), (100, 1, 501));
        assert_eq!(first.comm, "claude");
        let naive =
            NaiveDateTime::parse_from_str("2026-12-08 15:45:09", "%Y-%m-%d %H:%M:%S").unwrap();
        let want = Local.from_local_datetime(&naive).earliest().unwrap();
        assert_eq!(first.started_at, want.with_timezone(&Utc));
        // A path with spaces keeps its base name; the garbage line is skipped.
        assert_eq!(r.last().unwrap().comm, "claude");
        assert_eq!(r.last().unwrap().pid, 400);
    }

    #[test]
    fn filters_other_users() {
        let r = rows();
        assert!(r.iter().all(|r| r.uid == 501));
        assert!(!r.iter().any(|r| r.pid == 102 || r.pid == 1));
    }

    #[test]
    fn excludes_known_helpers_and_subvisor_children() {
        let r = rows();
        let children = descendants(&r, 300);
        assert_eq!(children, HashSet::from([301, 302]));
        let known = KnownPids {
            reporting: HashSet::from([200]),
            ..KnownPids::default()
        };
        // 101 is a helper of 100, 200 reports, 302 is under the daemon.
        assert_eq!(unconnected(&r, &known, &children), vec![100, 400]);
        assert_eq!(
            unconnected(&r, &KnownPids::default(), &HashSet::new()),
            vec![100, 200, 302, 400]
        );
    }

    /// F6: after a restart, a session in the log whose process is still
    /// running is not unconnected; a process that reuses the pid of a session
    /// started before it is.
    #[test]
    fn excludes_logged_sessions_still_running() {
        let r = rows();
        let start_of = |pid: u32| r.iter().find(|row| row.pid == pid).unwrap().started_at;
        let known = KnownPids {
            reporting: HashSet::new(),
            logged: HashMap::from([
                // Its session started 2 s after the process.
                (100, start_of(100) + chrono::Duration::seconds(2)),
                // In the same second (`lstart` has whole seconds).
                (200, start_of(200)),
                // A session of an earlier process with pid 400.
                (400, start_of(400) - chrono::Duration::hours(1)),
            ]),
        };
        assert_eq!(unconnected(&r, &known, &HashSet::new()), vec![302, 400]);
    }

    #[tokio::test]
    async fn seeded_pids_are_known() {
        let sup = sup().await;
        let t = Utc::now();
        sup.seed_terminal_pids(vec![(7, t - chrono::Duration::hours(1)), (7, t), (8, t)]);
        let known = sup.known_terminal_pids();
        assert!(known.reporting.is_empty());
        assert_eq!(known.logged, HashMap::from([(7, t), (8, t)]));
    }

    async fn sup() -> Arc<Supervisor> {
        let store = Store::open_memory().await.unwrap();
        let cfg = SupervisorConfig {
            scan_every: Duration::from_secs(3600),
            ..SupervisorConfig::default()
        };
        Supervisor::new(Arc::new(EventBus::new(store, 64)), vec![], cfg)
    }

    #[tokio::test]
    async fn scan_runs_only_with_clients() {
        let sup = sup().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let scanner: Scanner = Arc::new(move |_| {
            c.fetch_add(1, Ordering::SeqCst);
            vec![UnconnectedSession {
                pid: 7,
                cwd: "/work".into(),
                started_at: "2026-12-08T15:45:09Z".into(),
            }]
        });
        start_scan(&sup, Duration::from_millis(20), scanner);

        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 0, "no client, no scan");
        assert!(sup.unconnected_sessions().sessions.is_empty());

        let guard = sup.approvals_client_connected();
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(calls.load(Ordering::SeqCst) > 0);
        assert_eq!(sup.unconnected_sessions().sessions[0].pid, 7);

        drop(guard);
        tokio::time::sleep(Duration::from_millis(60)).await;
        let settled = calls.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(calls.load(Ordering::SeqCst), settled, "scan stopped");
        assert!(sup.unconnected_sessions().sessions.is_empty());
    }

    /// Reads the real process table: `cargo test -- --ignored`.
    #[cfg(unix)]
    #[test]
    #[ignore = "reads the real process table"]
    fn system_scan_smoke() {
        let found = system_scanner()(&KnownPids::default());
        eprintln!("{} unconnected claude process(es)", found.len());
        for s in &found {
            assert!(s.pid > 0 && s.started_at.ends_with('Z'));
        }
    }
}
