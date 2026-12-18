//! Discord Rich Presence over Discord's local IPC socket (no SDK): frames of op (u32 LE), length (u32 LE), JSON.
//! Handshake (op 0) with Starlight's Discord application ID, then SET_ACTIVITY commands (op 1). Discord missing or
//! closed is not an error: presence is simply not shown.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

pub struct Discord {
    stream: UnixStream,
    nonce: u64,
}

/// Where Discord listens: $XDG_RUNTIME_DIR (or /tmp), also inside Flatpak and Snap sandboxes.
fn sockets() -> Vec<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    let dirs = [base.clone(), base.join("app/com.discordapp.Discord"), base.join("app/dev.vencord.Vesktop"), base.join("snap.discord")];
    dirs.iter().flat_map(|d| (0..10).map(move |i| d.join(format!("discord-ipc-{i}")))).collect()
}

impl Discord {
    /// Connects and identifies as `app_id`; None if Discord is not running (or refuses the ID).
    pub fn connect(app_id: &str) -> Option<Discord> {
        let stream = sockets().into_iter().find_map(|p| UnixStream::connect(p).ok())?;
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        let mut d = Discord { stream, nonce: 0 };
        d.send(0, &json!({ "v": 1, "client_id": app_id }))?;
        let ready = d.recv()?;
        if ready["evt"] != "READY" {
            // A refusal closes the connection (op 2): {"code": 4000, "message": "Invalid Client ID"}.
            eprintln!("starlight: Discord refused application ID {app_id}: {}", ready["message"]);
            return None;
        }
        Some(d)
    }

    fn send(&mut self, op: u32, payload: &Value) -> Option<()> {
        let body = payload.to_string();
        let mut frame = Vec::with_capacity(8 + body.len());
        frame.extend_from_slice(&op.to_le_bytes());
        frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
        frame.extend_from_slice(body.as_bytes());
        self.stream.write_all(&frame).ok()
    }
    fn recv(&mut self) -> Option<Value> {
        let mut head = [0u8; 8];
        self.stream.read_exact(&mut head).ok()?;
        let len = u32::from_le_bytes(head[4..8].try_into().ok()?) as usize;
        let mut body = vec![0; len.min(1 << 20)];
        self.stream.read_exact(&mut body).ok()?;
        serde_json::from_slice(&body).ok()
    }

    /// Shows `activity` (None clears it). False if Discord went away.
    pub fn set_activity(&mut self, activity: Option<Value>) -> bool {
        self.nonce += 1;
        let cmd = json!({ "cmd": "SET_ACTIVITY", "args": { "pid": std::process::id(), "activity": activity }, "nonce": self.nonce.to_string() });
        self.send(1, &cmd).is_some() && self.recv().is_some()
    }
}

/// The activity for playing `name` (icon URL `icon`) since `start` (Unix seconds). `buttons`: "game" (a link to
/// the game's page), "game_and_server" (also a link that joins this server), "none".
pub fn activity(name: &str, icon: &str, place: u64, job: &str, start: u64, location: Option<&str>, buttons: &str) -> Value {
    let mut a = json!({ "details": name, "timestamps": { "start": start }, "type": 0 });
    if let Some(l) = location {
        a["state"] = json!(format!("Server in {l}"));
    }
    if !icon.is_empty() {
        a["assets"] = json!({ "large_image": icon, "large_text": name });
    }
    let game = json!({ "label": "View game", "url": format!("https://www.roblox.com/games/{place}") });
    // Discord buttons need http(s) links: roblox.com's own launcher page starts the client for this server.
    let server = json!({ "label": "Join server", "url": format!("https://www.roblox.com/games/start?placeId={place}&gameInstanceId={job}") });
    match buttons {
        "game" => a["buttons"] = json!([game]),
        "game_and_server" => a["buttons"] = json!([game, server]),
        _ => {}
    }
    a
}

#[cfg(test)]
mod tests {
    #[test]
    fn activity_buttons() {
        let a = super::activity("Game", "", 7, "job", 1, Some("London, GB"), "game_and_server");
        assert_eq!(a["state"], "Server in London, GB");
        assert_eq!(a["buttons"][1]["url"], "https://www.roblox.com/games/start?placeId=7&gameInstanceId=job");
        assert!(super::activity("Game", "", 7, "job", 1, None, "none").get("buttons").is_none());
        assert_eq!(super::activity("Game", "", 7, "job", 1, None, "game")["buttons"].as_array().map(Vec::len), Some(1));
    }
}
