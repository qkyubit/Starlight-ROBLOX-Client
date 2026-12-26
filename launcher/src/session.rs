//! What the player is doing, read from Roblox's own log (as other launchers do): joins, the server's address, and
//! returning to the app. The launcher stays beside the game, follows the newest log, and talks to the runtime over
//! a control socket (JSON lines; the runtime draws toasts with it).

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, PartialEq)]
pub enum Event {
    /// `launchUGCGame`: a game was asked for; `Joining` follows once Roblox has a server.
    Starting,
    /// `! Joining game '<job>' place <place> at <address>`
    Joining { place: u64, job: String },
    /// `UDMUX Address = <ip>, Port = <port>`: the public address of the game server.
    Server { ip: String, port: u16 },
    /// `returnToLuaApp`: back in the app's menus. A teleport to another place does not log it.
    Left,
}

pub fn parse(line: &str) -> Option<Event> {
    if let Some(rest) = line.split("! Joining game '").nth(1) {
        let (job, rest) = rest.split_once('\'')?;
        let place = rest.trim_start().strip_prefix("place ")?.split_whitespace().next()?.parse().ok()?;
        return Some(Event::Joining { place, job: job.to_owned() });
    }
    if let Some(rest) = line.split("UDMUX Address = ").nth(1) {
        let (ip, rest) = rest.split_once(", Port = ")?;
        let port = rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
        return Some(Event::Server { ip: ip.to_owned(), port });
    }
    if line.contains("[FLog::SingleSurfaceApp] launchUGCGame:") {
        return Some(Event::Starting);
    }
    line.contains("[FLog::SingleSurfaceApp] returnToLuaApp:").then_some(Event::Left)
}

/// The runtime's end of the control socket, once it has connected.
#[derive(Clone, Default)]
pub struct Control(Arc<Mutex<Option<UnixStream>>>);

/// The running game's control socket (for the tray's Quit).
pub static ACTIVE: Mutex<Option<Control>> = Mutex::new(None);


/// Messages between Starlight's own processes (the launcher window and each game's), one JSON value per line. Calls `f` on a
/// thread of its own.
pub fn serve(path: &Path, f: impl Fn(serde_json::Value) + Send + 'static) -> std::io::Result<()> {
    let _ = fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            use std::io::BufRead;
            let lines = std::io::BufReader::new(stream).lines().map_while(Result::ok);
            lines.filter_map(|l| serde_json::from_str(&l).ok()).for_each(&f);
        }
    });
    Ok(())
}
/// False when nobody listens there.
pub fn tell(path: &Path, message: &serde_json::Value) -> bool {
    UnixStream::connect(path).is_ok_and(|mut s| writeln!(s, "{message}").is_ok())
}
/// Where the launcher beside a game listens (`starlight-<pid>.sock` is for the runtime alone).
const GAME: &str = "starlight.game-";
pub fn game_socket() -> PathBuf {
    crate::runtime_dir().join(format!("{GAME}{}.sock", std::process::id()))
}
/// The same beside Studio.
const STUDIO: &str = "starlight.studio-";
pub fn studio_socket() -> PathBuf {
    crate::runtime_dir().join(format!("{STUDIO}{}.sock", std::process::id()))
}
/// Tells the Studio that was started last; false when none runs.
pub fn tell_studio(message: &serde_json::Value) -> bool {
    let sockets = fs::read_dir(crate::runtime_dir()).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(STUDIO));
    let mut sockets: Vec<_> = sockets.map(|e| (e.metadata().and_then(|m| m.modified()).ok(), e.path())).collect();
    sockets.sort();
    sockets.iter().rev().any(|(_, path)| {
        let told = tell(path, message);
        if !told {
            let _ = fs::remove_file(path); // its launcher was killed
        }
        told
    })
}
/// Tells every running game's launcher.
pub fn tell_games(message: &serde_json::Value) {
    for e in fs::read_dir(crate::runtime_dir()).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with(GAME) && !tell(&e.path(), message) {
            let _ = fs::remove_file(e.path()); // its launcher was killed
        }
    }
}

/// Receives what the runtime sends (one JSON value per line).
pub type OnMessage = Arc<dyn Fn(serde_json::Value) + Send + Sync>;

impl Control {
    /// Listens at `path`; the runtime connects to it at start ($STARLIGHT_CONTROL).
    pub fn listen(path: &Path, on_message: OnMessage) -> std::io::Result<Control> {
        // Sockets left by launchers that were killed (starlight-<pid>.sock, pid gone).
        for e in fs::read_dir(path.parent().unwrap_or(Path::new("."))).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(pid) = name.strip_prefix("starlight-").and_then(|n| n.strip_suffix(".sock"))
                && !Path::new("/proc").join(pid).exists()
            {
                let _ = fs::remove_file(e.path());
            }
        }
        let _ = fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        let control = Control::default();
        let slot = control.0.clone();
        std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else { return };
            let Ok(reader) = stream.try_clone() else { return };
            *slot.lock().unwrap() = Some(stream);
            use std::io::BufRead;
            for line in std::io::BufReader::new(reader).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str(&line) {
                    on_message(v);
                }
            }
        });
        Ok(control)
    }
    /// False when the runtime is not (or no longer) connected.
    pub fn send(&self, message: &serde_json::Value) -> bool {
        self.0.lock().unwrap().as_mut().is_some_and(|s| writeln!(s, "{message}").is_ok())
    }
    pub fn toast(&self, text: &str, secs: f32) {
        self.send(&serde_json::json!({ "toast": { "text": text, "secs": secs } }));
    }
}

/// Follows the Roblox player log of the game `pid`, calling `on` for each event, until `running` says it has exited.
pub fn watch(pid: u32, mut running: impl FnMut() -> bool, mut on: impl FnMut(Event)) {
    let mut current: Option<(PathBuf, u64)> = None;
    let mut partial = String::new();
    // Roblox also logs returnToLuaApp while the app starts: only a return after a join is leaving a game.
    let mut in_game = false;
    while running() {
        if let Some(log) = log_of(pid)
            && current.as_ref().is_none_or(|(p, _)| *p != log)
        {
            current = Some((log, 0));
            partial.clear();
        }
        if let Some((path, offset)) = current.as_mut()
            && let Ok(mut f) = fs::File::open(&*path)
            && f.seek(SeekFrom::Start(*offset)).is_ok()
        {
            let mut bytes = Vec::new();
            if let Ok(n) = f.read_to_end(&mut bytes) {
                *offset += n as u64;
                partial.push_str(&String::from_utf8_lossy(&bytes));
                while let Some(end) = partial.find('\n') {
                    match parse(&partial[..end]) {
                        Some(Event::Left) if !in_game => {}
                        Some(e) => {
                            in_game = matches!(e, Event::Joining { .. }) || in_game && e != Event::Left;
                            on(e);
                        }
                        None => {}
                    }
                    partial.drain(..=end);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The log a game writes. Each game has its own open, also when two share a home.
fn log_of(pid: u32) -> Option<PathBuf> {
    let open = fs::read_dir(format!("/proc/{pid}/fd")).ok()?.flatten().filter_map(|e| fs::read_link(e.path()).ok());
    open.into_iter().find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().contains("_Player_")))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_roblox_log_lines() {
        let join = "2026-12-17T19:15:43.030Z,2.030960,680041f0,6 [FLog::Output] ! Joining game '1c189e02-bc9c-4ccd-a5e6-489f2711db21' place 734159876 at 10.34.6.157";
        assert_eq!(parse(join), Some(Event::Joining { place: 734159876, job: "1c189e02-bc9c-4ccd-a5e6-489f2711db21".into() }));
        let server = "2026-12-17T19:15:43.032Z,2.032739,cdc6bd90,7 [FLog::Network] UDMUX Address = 128.116.31.33, Port = 49750 | RCC Server Address = 10.34.6.157, Port = 49750";
        assert_eq!(parse(server), Some(Event::Server { ip: "128.116.31.33".into(), port: 49750 }));
        let left = "2026-12-17T19:20:00.000Z,1.0,680041f0,6 [FLog::SingleSurfaceApp] returnToLuaApp: (stage:InitializedLuaApp).";
        assert_eq!(parse(left), Some(Event::Left));
        assert_eq!(parse("6 [FLog::SingleSurfaceApp] launchUGCGame: (stage:LuaApp)"), Some(Event::Starting));
        assert_eq!(parse("6 [FLog::SessionTransitionFSM] Teleported."), None);
        assert_eq!(parse("[FLog::Network] something else"), None);
    }
}
