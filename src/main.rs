//! user-services: an overlay listing systemd user units (running / ran / stopped / failed) and their keybinds.

mod card;
mod config;
mod overlay;
mod services;
mod text;
mod theme;

use std::{
    io::{self, IsTerminal, Write},
    os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixListener, UnixStream},
    },
    process::ExitCode,
    sync::Arc,
    thread,
};

const USAGE: &str = "\
usage: user-services [--overlay | --print | --list]

  (no option)  open the overlay, or print the table when run in a terminal
  --overlay    open the overlay; if it is already open, close it instead
  --print      print an aligned table
  --list       print state<TAB>name<TAB>hint lines

Config: $XDG_CONFIG_HOME/user-services/config.json (written by the Home Manager module).";

fn main() -> ExitCode {
    let mode = std::env::args().nth(1);
    let result = config::Config::load().and_then(|cfg| match mode.as_deref() {
        None if io::stdout().is_terminal() => print(&cfg, false),
        None | Some("--overlay") => overlay(cfg),
        Some("--print") => print(&cfg, false),
        Some("--list") => print(&cfg, true),
        Some("-h" | "--help") => {
            println!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown option {other}\n{USAGE}")),
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("user-services: {e}");
            ExitCode::FAILURE
        }
    }
}

fn print(cfg: &config::Config, tsv: bool) -> Result<(), String> {
    let rows = services::collect(cfg);
    let name_w = rows
        .iter()
        .map(|r| r.name.chars().count())
        .max()
        .unwrap_or(0);
    let mut out = io::stdout().lock();
    for r in &rows {
        let line = if tsv {
            format!("{}\t{}\t{}", r.state.label(), r.name, r.hint)
        } else {
            format!("{:<8} {:<name_w$}  {}", r.state.label(), r.name, r.hint)
                .trim_end()
                .to_owned()
        };
        if writeln!(out, "{line}").is_err() {
            break; // closed pipe
        }
    }
    Ok(())
}

/// Single instance through an abstract socket (freed by the kernel on exit, so it can never go stale): the first
/// instance listens and exits when anyone connects; a second instance connects (closing the first) and exits.
fn overlay(cfg: config::Config) -> Result<(), String> {
    let name = format!("user-services-{}", rustix::process::getuid().as_raw());
    let addr = SocketAddr::from_abstract_name(name.as_bytes()).map_err(|e| e.to_string())?;
    match UnixListener::bind_addr(&addr) {
        Ok(listener) => {
            thread::spawn(move || {
                let _ = listener.accept();
                std::process::exit(0);
            });
        }
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
            let _ = UnixStream::connect_addr(&addr);
            return Ok(());
        }
        Err(e) => return Err(format!("single-instance socket: {e}")),
    }

    // D-Bus query on its own thread while fonts, colours and the Wayland surfaces are set up
    let cfg = Arc::new(cfg);
    let rows = {
        let cfg = Arc::clone(&cfg);
        thread::spawn(move || services::collect(&cfg))
    };
    let palette = theme::Palette::load(cfg.scheme.as_deref());
    let fonts = card::Fonts {
        regular: text::Font::open(&cfg.fonts.regular)?,
        semibold: text::Font::open(&cfg.fonts.semibold)?,
    };
    overlay::run(rows, cfg, palette, fonts)
}
