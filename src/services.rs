//! Unit states from systemd over D-Bus (one ListUnitsByNames call, plus three property reads per stopped service to
//! tell a finished oneshot apart), and pidfile-based extras. Also starts, stops and restarts them.

use crate::config::{Config, Extra};
use dbus::{
    Message, Path,
    blocking::{Connection, stdintf::org_freedesktop_dbus::Properties},
};
use std::{
    fs,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    Failed,
    Running,
    /// A oneshot that ran and exited successfully.
    Ran,
    Stopped,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            State::Failed => "failed",
            State::Running => "running",
            State::Ran => "ran",
            State::Stopped => "stopped",
        }
    }
}

/// What a row stands for: stays the same while its name and state change.
#[derive(Clone, PartialEq, Eq)]
pub enum Target {
    /// Full unit name.
    Unit(String),
    /// Index into `Config::extras`.
    Extra(usize),
}

#[derive(Clone, Copy)]
pub enum Action {
    /// Stop if running, start otherwise.
    Toggle,
    Restart,
}

pub struct Row {
    pub target: Target,
    pub state: State,
    pub name: String,
    pub hint: String,
}

const SYSTEMD: &str = "org.freedesktop.systemd1";
const TIMEOUT: Duration = Duration::from_secs(2);

type UnitInfo = (
    String,
    String,
    String,
    String,
    String,
    String,
    Path<'static>,
    u32,
    String,
    Path<'static>,
);

/// Every row, ordered failed, running, ran, stopped (config order within each).
pub fn collect(cfg: &Config) -> Vec<Row> {
    let mut rows = units(cfg).unwrap_or_else(|e| {
        eprintln!("user-services: systemd query failed: {e}");
        Vec::new()
    });
    rows.extend(cfg.extras.iter().enumerate().map(|(i, e)| extra(i, e)));
    rows.sort_by_key(|r| r.state as u8); // stable: keeps config order within a state
    rows
}

fn units(cfg: &Config) -> Result<Vec<Row>, dbus::Error> {
    if cfg.units.is_empty() {
        return Ok(Vec::new());
    }
    let conn = Connection::new_session()?;
    let manager = conn.with_proxy(SYSTEMD, "/org/freedesktop/systemd1", TIMEOUT);
    let (infos,): (Vec<UnitInfo>,) = manager.method_call(
        "org.freedesktop.systemd1.Manager",
        "ListUnitsByNames",
        (&cfg.units,),
    )?;

    Ok(infos
        .into_iter()
        .map(|(id, _, _, active, _, _, path, ..)| {
            let state = match active.as_str() {
                "active" | "reloading" | "activating" | "refreshing" => State::Running,
                "failed" => State::Failed,
                _ if id.ends_with(".service") && finished_oneshot(&conn, path) => State::Ran,
                _ => State::Stopped,
            };
            Row {
                state,
                hint: cfg.hints.get(&id).cloned().unwrap_or_default(),
                name: id.strip_suffix(".service").unwrap_or(&id).to_owned(),
                target: Target::Unit(id),
            }
        })
        .collect())
}

fn finished_oneshot(conn: &Connection, path: Path<'static>) -> bool {
    const SERVICE: &str = "org.freedesktop.systemd1.Service";
    let unit = conn.with_proxy(SYSTEMD, path, TIMEOUT);
    unit.get::<String>(SERVICE, "Type")
        .is_ok_and(|t| t == "oneshot")
        && unit
            .get::<String>(SERVICE, "Result")
            .is_ok_and(|r| r == "success")
        && unit
            .get::<u64>(SERVICE, "ExecMainExitTimestampMonotonic")
            .is_ok_and(|t| t != 0)
}

fn extra(i: usize, e: &Extra) -> Row {
    let live = live_processes(e);
    if live > 0 {
        Row {
            target: Target::Extra(i),
            state: State::Running,
            name: e
                .running_label
                .as_deref()
                .map_or_else(|| e.name.clone(), |l| l.replace("{n}", &live.to_string())),
            hint: e.running_hint.clone(),
        }
    } else {
        Row {
            target: Target::Extra(i),
            state: State::Stopped,
            name: e.name.clone(),
            hint: e.stopped_hint.clone(),
        }
    }
}

/// Pidfiles matching the pattern whose PID is still a process named `comm`.
fn live_processes(e: &Extra) -> usize {
    let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return 0;
    };
    let (prefix, suffix) = e.pidfiles.split_once('*').unwrap_or((&e.pidfiles, ""));
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.len() >= prefix.len() + suffix.len()
                && name.starts_with(prefix)
                && name.ends_with(suffix)
                && (e.pidfiles.contains('*') || *name == *e.pidfiles)
        })
        .filter(|entry| {
            fs::read_to_string(entry.path()).is_ok_and(|pid| {
                fs::read_to_string(format!("/proc/{}/comm", pid.trim()))
                    .is_ok_and(|c| c.trim_end() == e.comm)
            })
        })
        .count()
}

/// How long to wait for a systemd job, or an extra's command, before reading the states again anyway.
const JOB_TIMEOUT: Duration = Duration::from_secs(15);
const EXTRA_WAIT: Duration = Duration::from_secs(1);

impl Row {
    /// Whether clicking can do anything: always for units, for extras only with a command configured.
    pub fn actionable(&self, cfg: &Config) -> bool {
        match self.target {
            Target::Unit(_) => true,
            Target::Extra(i) => cfg.extras[i].start.is_some() || cfg.extras[i].stop.is_some(),
        }
    }
}

/// Runs `action` on what `row` stands for and returns once it has finished (or [`JOB_TIMEOUT`] has passed).
pub fn act(cfg: &Config, target: &Target, state: State, action: Action) -> Result<(), String> {
    let running = state == State::Running;
    match target {
        Target::Unit(unit) => {
            let method = match action {
                Action::Toggle if running => "StopUnit",
                Action::Toggle => "StartUnit",
                Action::Restart => "RestartUnit",
            };
            unit_job(unit, method).map_err(|e| format!("{method} {unit}: {e}"))
        }
        Target::Extra(i) => {
            let e = &cfg.extras[*i];
            let commands: Vec<&Vec<String>> = match action {
                Action::Toggle if running => e.stop.iter().collect(),
                Action::Toggle => e.start.iter().collect(),
                Action::Restart => match &e.restart {
                    Some(r) => vec![r],
                    None => e.stop.iter().chain(&e.start).collect(),
                },
            };
            for argv in commands {
                run(argv).map_err(|err| format!("{}: {}: {err}", e.name, argv.join(" ")))?;
            }
            Ok(())
        }
    }
}

/// Queues a start/stop/restart job and waits for systemd's JobRemoved signal for it.
fn unit_job(unit: &str, method: &str) -> Result<(), dbus::Error> {
    const MANAGER: &str = "org.freedesktop.systemd1.Manager";
    let conn = Connection::new_session()?;
    let manager = conn.with_proxy(SYSTEMD, "/org/freedesktop/systemd1", TIMEOUT);
    // Signals are only sent to subscribed clients; the subscription ends with this connection
    manager.method_call::<(), _, _, _>(MANAGER, "Subscribe", ())?;
    conn.add_match_no_cb(&format!(
        "type='signal',sender='{SYSTEMD}',interface='{MANAGER}',member='JobRemoved'"
    ))?;
    let (job,): (Path,) = manager.method_call(MANAGER, method, (unit, "replace"))?;

    let deadline = Instant::now() + JOB_TIMEOUT;
    let done = |m: &Message| {
        m.member().as_deref() == Some("JobRemoved")
            && m.read2::<u32, Path>().is_ok_and(|(_, p)| p == job)
    };
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if conn
            .channel()
            .blocking_pop_message(left)?
            .is_some_and(|m| done(&m))
        {
            break;
        }
    }
    Ok(())
}

/// Spawns `argv` in its own process group (so long-running children outlive the overlay untouched) and waits up to
/// [`EXTRA_WAIT`] for it, which is enough for a pidfile to appear or go.
fn run(argv: &[String]) -> std::io::Result<()> {
    let (cmd, args) = argv
        .split_first()
        .ok_or_else(|| std::io::Error::other("empty command"))?;
    let mut child = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .process_group(0)
        .spawn()?;
    let deadline = Instant::now() + EXTRA_WAIT;
    while Instant::now() < deadline {
        if child.try_wait()?.is_some() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}
