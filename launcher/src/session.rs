//! What the player is doing, read from Roblox's own log (as other launchers do): joins, the server's address, and
//! returning to the app. The launcher stays beside the game, follows the newest log, and talks to the runtime over
//! a control socket (JSON lines; the runtime draws toasts with it).

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

#[derive(Debug, PartialEq)]
pub enum Event {
    /// `! Joining game '<job>' place <place> at <address>`
    Joining { place: u64, job: String },
    /// `UDMUX Address = <ip>, Port = <port>`: the public address of the game server.
    Server { ip: String, port: u16 },
    /// `returnToLuaApp`: back in the app's menus.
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
    line.contains("[FLog::SingleSurfaceApp] returnToLuaApp:").then_some(Event::Left)
}

/// The runtime's end of the control socket, once it has connected.
#[derive(Clone, Default)]
pub struct Control(Arc<Mutex<Option<UnixStream>>>);

/// The running game's control socket (for the tray's Quit).
pub static ACTIVE: Mutex<Option<Control>> = Mutex::new(None);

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

/// Follows the newest Roblox player log in `dir` written since `since`, calling `on` for each event, until
/// `running` says the game has exited.
pub fn watch(dir: &Path, since: SystemTime, mut running: impl FnMut() -> bool, mut on: impl FnMut(Event)) {
    let mut current: Option<(PathBuf, u64)> = None;
    let mut partial = String::new();
    // Roblox also logs returnToLuaApp while the app starts: only a return after a join is leaving a game.
    let mut in_game = false;
    while running() {
        if let Some(newest) = newest_log(dir, since)
            && current.as_ref().is_none_or(|(p, _)| *p != newest)
        {
            current = Some((newest, 0));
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
                            in_game = !matches!(e, Event::Left);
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

fn newest_log(dir: &Path, since: SystemTime) -> Option<PathBuf> {
    fs::read_dir(dir).ok()?.flatten()
        .filter(|e| e.file_name().to_string_lossy().contains("_Player_"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .filter(|(m, _)| *m >= since)
        .max()
        .map(|(_, p)| p)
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
        assert_eq!(parse("[FLog::Network] something else"), None);
    }
}
