//! Unit states from systemd over D-Bus (one ListUnitsByNames call, plus three property reads per stopped service to
//! tell a finished oneshot apart), and pidfile-based extras.

use crate::config::{Config, Extra};
use dbus::{
    Path,
    blocking::{Connection, stdintf::org_freedesktop_dbus::Properties},
};
use std::{fs, time::Duration};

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

pub struct Row {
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
    rows.extend(cfg.extras.iter().map(extra));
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
                name: id.strip_suffix(".service").map(str::to_owned).unwrap_or(id),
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

fn extra(e: &Extra) -> Row {
    let live = live_processes(e);
    if live > 0 {
        Row {
            state: State::Running,
            name: e
                .running_label
                .as_deref()
                .map_or_else(|| e.name.clone(), |l| l.replace("{n}", &live.to_string())),
            hint: e.running_hint.clone(),
        }
    } else {
        Row {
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
