//! Profiles: each has its own Starlight settings, Roblox login, mods, effects and server history. The first profile is the
//! files Starlight always had, where they always were; every other one is a folder, `<data>/profiles/<id>`. The Roblox client,
//! shader caches, DLSS and XeSS files and what Roblox's public APIs said about places are shared. `<data>/profiles/profiles.json`
//! holds the names, which profile's login each one uses, and the games bound to profiles.
//!
//! One process has one profile (`active`): the launcher window's can be switched, each game is a process of its own.
//!
//! A login may have a password: its files are then encrypted (`vault`) with a random key, which the lock file beside them
//! holds encrypted with the password's key.

use crate::vault::{self, Key};
use crate::*;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;
use std::sync::Mutex;

/// The id of the first profile.
pub const FIRST: &str = "main";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub id: String,
    pub name: String,
    /// The profile whose Roblox login this one uses, if not its own. That one never has a link itself.
    pub login: Option<String>,
}
/// A game whose links from the browser open in this profile: "ask" first, "force" (no question), or "off".
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Binding {
    /// The game, not one of its places.
    pub universe: u64,
    pub game: String,
    pub profile: String,
    pub mode: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    pub profiles: Vec<Profile>,
    /// The one picked in the launcher.
    pub current: String,
    /// The one for links from the browser.
    pub default: String,
    /// A link to a game that no profile is bound to: "ask" for the profile, or take the "default".
    pub unbound: String,
    pub bindings: Vec<Binding>,
}
impl Default for Store {
    fn default() -> Self {
        Store { profiles: Vec::new(), current: FIRST.into(), default: FIRST.into(), unbound: "ask".into(), bindings: Vec::new() }
    }
}

/// What a link from the browser starts: a profile, or a question with these to choose from (best first).
#[derive(Debug, PartialEq)]
pub enum Pick {
    Start(String),
    Ask(Vec<String>),
}

impl Store {
    pub fn get(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }
    pub fn name(&self, id: &str) -> String {
        self.get(id).map_or_else(|| id.to_owned(), |p| p.name.clone())
    }
    pub fn find(&self, name: &str) -> Result<String> {
        let names = || self.profiles.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ");
        self.profiles.iter().find(|p| p.id == name || p.name.to_lowercase() == name.to_lowercase()).map(|p| p.id.clone()).ok_or_else(|| format!("no profile {name:?} (there are: {})", names()))
    }
    /// The guest home that holds the login a profile uses.
    pub fn login_home(&self, id: &str) -> PathBuf {
        home(self.get(id).and_then(|p| p.login.as_deref()).unwrap_or(id))
    }
    pub fn pick(&self, universe: Option<u64>) -> Pick {
        if self.profiles.len() < 2 {
            return Pick::Start(FIRST.into());
        }
        let bound: Vec<&Binding> = self.bindings.iter().filter(|b| Some(b.universe) == universe && b.mode != "off").collect();
        match bound[..] {
            [b] if b.mode == "force" => return Pick::Start(b.profile.clone()),
            [] if self.unbound == "default" => return Pick::Start(self.default.clone()),
            _ => {}
        }
        let mut ids: Vec<String> = Vec::new();
        for id in bound.iter().map(|b| &b.profile).chain([&self.default]).chain(self.profiles.iter().map(|p| &p.id)) {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
        Pick::Ask(ids)
    }
    fn check_name(&self, name: &str, id: &str) -> Result<()> {
        if !(1..=40).contains(&name.chars().count()) {
            return Err("A profile's name has 1 to 40 characters.".into());
        }
        if self.profiles.iter().any(|p| p.id != id && p.name.to_lowercase() == name.to_lowercase()) {
            return Err(format!("There is already a profile named {name}."));
        }
        Ok(())
    }
}

fn store_path() -> PathBuf {
    data_dir().join("profiles/profiles.json")
}
pub fn load() -> Result<Store> {
    let path = store_path();
    let mut store: Store = match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?,
        Err(_) => Store::default(),
    };
    store.profiles.retain(|p| !p.id.is_empty() && p.id.bytes().all(|b| b.is_ascii_alphanumeric())); // an id is a folder's name
    if store.get(FIRST).is_none() {
        store.profiles.insert(0, Profile { id: FIRST.into(), name: "Main".into(), login: None });
    }
    for id in [&mut store.current, &mut store.default] {
        if !store.profiles.iter().any(|p| p.id == *id) {
            *id = FIRST.into();
        }
    }
    Ok(store)
}
fn change<T>(f: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
    let mut store = load()?;
    let out = f(&mut store)?;
    let text = serde_json::to_string_pretty(&store).map_err(|e| e.to_string())?;
    vault::write_private(&store_path(), text.as_bytes()).map_err(|e| format!("{}: {e}", store_path().display()))?;
    Ok(out)
}

static ACTIVE: Mutex<String> = Mutex::new(String::new());
/// This process's profile.
pub fn active() -> String {
    let id = ACTIVE.lock().unwrap();
    if id.is_empty() { FIRST.into() } else { id.clone() }
}
pub fn activate(id: &str) {
    *ACTIVE.lock().unwrap() = id.to_owned();
}
/// At start: the profile asked for, else the browser's default, else the one last picked in the launcher.
pub fn start(name: Option<&str>, browser: bool) -> Result<()> {
    let store = load()?;
    activate(&match name {
        Some(name) => store.find(name)?,
        None if browser => store.default,
        None => store.current,
    });
    Ok(())
}
/// The launcher window goes over to another profile, if its settings can be read.
pub fn switch(id: &str) -> Result<()> {
    let before = active();
    activate(&load()?.find(id)?);
    load_config().inspect_err(|_| activate(&before))?;
    change(|s| {
        s.current = active();
        Ok(())
    })
}

/// Where a profile keeps everything of its own.
fn dir_of(id: &str) -> PathBuf {
    if id == FIRST { data_dir() } else { data_dir().join("profiles").join(id) }
}
pub fn dir() -> PathBuf {
    dir_of(&active())
}
/// A profile's settings file; `first` is the first profile's (its name differs in the development build).
pub fn config_file(id: &str, first: PathBuf) -> PathBuf {
    if id == FIRST { first } else { dir_of(id).join(first.file_name().unwrap_or("config.toml".as_ref())) }
}
/// A profile's guest home, which its settings may place elsewhere.
fn home(id: &str) -> PathBuf {
    let config = fs::read_to_string(config_file(id, first_config_path())).ok().and_then(|t| t.parse::<toml_edit::DocumentMut>().ok());
    let set = config.and_then(|c| c.get("env")?.get("STARLIGHT_HOME")?.as_str().map(PathBuf::from));
    set.unwrap_or_else(|| dir_of(id).join("home"))
}

// ---- running games ----------------------------------------------------------------------------

/// Roblox running under Starlight, whichever launcher started it.
pub struct Game {
    pub home: PathBuf,
    pub login: PathBuf,
}
pub fn games() -> Vec<Game> {
    let games = programs().into_iter().filter(|p| p.name == "RobloxPlayer");
    games.map(|p| Game { login: p.login.unwrap_or_else(|| p.home.clone()), home: p.home }).collect()
}
/// One of Roblox's programs in our runtime.
pub struct Program {
    pub name: String,
    pub home: PathBuf,
    login: Option<PathBuf>,
}
pub fn programs() -> Vec<Program> {
    fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| {
        let command = fs::read(e.path().join("cmdline")).ok()?;
        let mut args = command.split(|&b| b == 0);
        if !args.next()?.ends_with(b"starlight-rt") {
            return None;
        }
        let name = Path::new(std::str::from_utf8(args.next()?).ok()?).file_name()?.to_str()?.to_owned();
        let env = fs::read(e.path().join("environ")).ok()?;
        let var = |name: &str| env.split(|&b| b == 0).find_map(|v| Some(PathBuf::from(std::str::from_utf8(v).ok()?.strip_prefix(name)?.strip_prefix('=')?)));
        Some(Program { name, home: var("STARLIGHT_HOME").unwrap_or_else(|| data_dir().join("home")), login: var("STARLIGHT_LOGIN") })
    })
    .collect()
}

// ---- passwords --------------------------------------------------------------------------------

/// A login's files in its guest home, and what each is (bound to its encryption).
const LOGIN_FILES: [(&str, &str); 2] = [("Library/Cookies/starlight-cookies.tsv", "cookies"), ("Library/Keychains/starlight-keychain.json", "keychain")];

#[derive(Serialize, Deserialize)]
struct Lock {
    salt: Vec<u8>,
    cost: u64,
    /// The login's key, encrypted with the password's.
    key: Vec<u8>,
}
fn lock_path(home: &Path) -> PathBuf {
    home.join("starlight-lock.json")
}
pub fn locked(home: &Path) -> bool {
    lock_path(home).exists()
}
fn write_lock(home: &Path, password: &str, key: &Key) -> Result<()> {
    if password.is_empty() {
        return Err("The password is empty.".into());
    }
    let salt = vault::random::<16>()?.to_vec();
    let sealed = vault::seal(&vault::derive(password, &salt, vault::COST)?, "key", key)?;
    let text = serde_json::to_string(&Lock { salt, cost: vault::COST, key: sealed }).map_err(|e| e.to_string())?;
    vault::write_private(&lock_path(home), text.as_bytes()).map_err(|e| format!("{}: {e}", lock_path(home).display()))
}
/// The key of a login with a password; None: wrong password.
pub fn unlock(home: &Path, password: &str) -> Result<Option<Key>> {
    let path = lock_path(home);
    let lock: Lock = fs::read(&path).map_err(|e| e.to_string()).and_then(|t| serde_json::from_slice(&t).map_err(|e| e.to_string())).map_err(|e| format!("{}: {e}", path.display()))?;
    if !lock.cost.is_power_of_two() || lock.cost > 1 << 22 {
        return Err(format!("{}: damaged", path.display()));
    }
    let key = vault::open(&vault::derive(password, &lock.salt, lock.cost)?, "key", &lock.key)?;
    Ok(key.and_then(|k| k.try_into().ok()))
}
/// Encrypts the login files that are not (all of them when a password is set; none, normally, at a launch).
pub fn seal_login(home: &Path, key: &Key) -> Result<()> {
    for (rel, what) in LOGIN_FILES {
        let path = home.join(rel);
        if let Ok(data) = fs::read(&path) && !vault::is_sealed(&data) {
            vault::write_private(&path, &vault::seal(key, what, &data)?).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    Ok(())
}
fn set_password(home: &Path, password: &str) -> Result<()> {
    let key = vault::random()?;
    write_lock(home, password, &key)?; // first: a login file in the clear beside a lock is encrypted at the next launch
    seal_login(home, &key)
}
fn remove_password(home: &Path, key: &Key) -> Result<()> {
    let mut clear = Vec::new();
    for (rel, what) in LOGIN_FILES {
        let path = home.join(rel);
        if let Ok(data) = fs::read(&path) && vault::is_sealed(&data) {
            clear.push((vault::open(key, what, &data)?.ok_or(format!("{}: damaged", path.display()))?, path));
        }
    }
    for (data, path) in clear {
        vault::write_private(&path, &data).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    fs::remove_file(lock_path(home)).map_err(|e| e.to_string())
}

/// Where the web pages in a game keep their data. Their cache can hold the login, so it is private; with a password it is
/// in memory only, for the time of the game (`starlight-web-<launcher's pid>`).
pub fn web_data(home: &Path, locked: bool) -> Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = if locked { runtime_dir().join(format!("starlight-web-{}", std::process::id())) } else { home.join("Library/WebKit/Starlight") };
    fs::create_dir_all(dir.parent().unwrap_or(home)).and_then(|()| fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}
/// Removes what a game with a locked login left in memory: this process's, and those of launchers that were killed.
pub fn clear_web_data() {
    for e in fs::read_dir(runtime_dir()).into_iter().flatten().flatten() {
        if let Some(pid) = e.file_name().to_str().and_then(|n| n.strip_prefix("starlight-web-"))
            && (pid == std::process::id().to_string() || !Path::new("/proc").join(pid).exists())
        {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

// ---- the Play page ----------------------------------------------------------------------------

pub fn gui_state() -> Value {
    let store = load().unwrap_or_default();
    let (me, games) = (active(), games());
    let list = store.profiles.iter().map(|p| {
        let login = store.login_home(&p.id);
        json!({
            "id": p.id, "name": p.name, "login": p.login, "locked": locked(&login), "running": games.iter().any(|g| g.home == home(&p.id)),
            "loginInUse": games.iter().any(|g| g.login == login), "linked": store.profiles.iter().any(|o| o.login.as_ref() == Some(&p.id)),
        })
    });
    let mut recent: Vec<(u64, String)> = Vec::new();
    for v in servers::recent(200) {
        let (place, name) = (v["place"].as_u64().unwrap_or(0), v["name"].as_str().unwrap_or_default());
        if !name.is_empty() && recent.iter().all(|(_, n)| n != name) && recent.len() < 20 {
            recent.push((place, name.to_owned()));
        }
    }
    json!({
        "list": list.collect::<Vec<_>>(), "current": me, "default": store.default, "unbound": store.unbound, "first": FIRST,
        "bindings": store.bindings.iter().filter(|b| b.profile == me).collect::<Vec<_>>(), "recent": recent,
    })
}

/// The Play page's changes to profiles; the text is for the user.
pub fn command(v: &Value) -> Result<String> {
    let text = |key: &str| v[key].as_str().unwrap_or_default();
    let me = active();
    let name = text("name").trim();
    let done = |s: &str| Ok(s.to_owned());
    match text("op") {
        "use" => switch(text("id")).map(|()| String::new()),
        "new" => {
            let id: String = vault::random::<4>()?.iter().map(|b| format!("{b:02x}")).collect();
            load()?.check_name(name, &id)?;
            fs::create_dir_all(dir_of(&id)).map_err(|e| e.to_string())?;
            if v["copy"] == true {
                copy_settings(&id)?;
            }
            change(|s| {
                s.profiles.push(Profile { id: id.clone(), name: name.to_owned(), login: None });
                Ok(())
            })?;
            switch(&id)?;
            Ok(format!("{name} is ready. Play starts Roblox with it."))
        }
        "rename" => change(|s| {
            s.check_name(name, &me)?;
            s.profiles.iter_mut().filter(|p| p.id == me).for_each(|p| p.name = name.to_owned());
            done("Saved")
        }),
        "delete" => {
            let store = load()?;
            if me == FIRST {
                return Err("The first profile cannot be deleted.".into());
            }
            if let Some(p) = store.profiles.iter().find(|p| p.login.as_ref() == Some(&me)) {
                return Err(format!("{} uses this profile's login. Give it its own login first.", p.name));
            }
            if games().iter().any(|g| g.home == home(&me)) {
                return Err("Close its Roblox first.".into());
            }
            change(|s| {
                s.profiles.retain(|p| p.id != me);
                s.bindings.retain(|b| b.profile != me);
                Ok(())
            })?;
            let gone = dir_of(&me);
            switch(FIRST)?;
            fs::remove_dir_all(&gone).map_err(|e| format!("{}: {e}", gone.display()))?;
            Ok(format!("{} is deleted.", store.name(&me)))
        }
        "login" => {
            let to = Some(text("id")).filter(|id| !id.is_empty() && *id != me).map(str::to_owned);
            if games().iter().any(|g| g.home == home(&me)) {
                return Err("Close this profile's Roblox first.".into());
            }
            change(|s| {
                if let Some(to) = &to {
                    if s.get(to).is_none_or(|p| p.login.is_some()) {
                        return Err("That profile has no login of its own.".into());
                    }
                    if let Some(p) = s.profiles.iter().find(|p| p.login.as_ref() == Some(&me)) {
                        return Err(format!("{} uses this profile's login. Give it its own login first.", p.name));
                    }
                }
                s.profiles.iter_mut().filter(|p| p.id == me).for_each(|p| p.login = to.clone());
                done("Saved")
            })
        }
        "default" => change(|s| {
            s.default = s.find(text("id"))?;
            done("Saved")
        }),
        "unbound" if matches!(text("mode"), "ask" | "default") => change(|s| {
            s.unbound = text("mode").to_owned();
            done("Saved")
        }),
        "bind" => {
            let link = client_url(Some(text("target").trim()))?.unwrap_or_default();
            let place = place_of(&link).ok_or("This link does not say which game it is. Use the game page's link or a place ID.")?;
            let game = servers::place(place).filter(|p| p.universe != 0).ok_or("Roblox did not say which game this is. Check the link and your connection.")?;
            change(|s| {
                if s.bindings.iter().any(|b| b.universe == game.universe && b.profile == me) {
                    return Err(format!("{} is bound to this profile already.", game.name));
                }
                s.bindings.push(Binding { universe: game.universe, game: game.name.clone(), profile: me.clone(), mode: "ask".into() });
                done("Saved")
            })
        }
        "bound" if matches!(text("mode"), "ask" | "force" | "off" | "remove") => change(|s| {
            let mine = |b: &Binding| b.profile == me && Some(b.universe) == v["universe"].as_u64();
            if text("mode") == "remove" {
                s.bindings.retain(|b| !mine(b));
            }
            s.bindings.iter_mut().filter(|b| mine(b)).for_each(|b| b.mode = text("mode").to_owned());
            done("Saved")
        }),
        "password" => password(text("action"), text("password"), text("new")),
        op => Err(format!("profiles: unknown command {op}")),
    }
}

/// Sets, changes or removes the password of the login this profile uses, or (`forget`) removes password and login.
fn password(action: &str, password: &str, new: &str) -> Result<String> {
    let store = load()?;
    let home = store.login_home(&active());
    if games().iter().any(|g| g.login == home) {
        return Err("Close the Roblox that uses this login first.".into());
    }
    let key = || unlock(&home, password)?.ok_or_else(|| "Wrong password.".to_owned());
    match action {
        "set" if !locked(&home) => {
            set_password(&home, new)?;
            // The web pages' old caches may hold the login in the clear.
            for p in store.profiles.iter().filter(|p| store.login_home(&p.id) == home) {
                let _ = fs::remove_dir_all(self::home(&p.id).join("Library/WebKit/Starlight"));
            }
            if home == self::home(FIRST) {
                // Up to 0.2.0 they were in the runtime's own folders.
                let _ = fs::remove_dir_all(data_dir().with_file_name("starlight-rt"));
                let _ = fs::remove_dir_all(cache_dir().with_file_name("starlight-rt"));
            }
            Ok("Password set. Starlight asks for it each time this login is used.".into())
        }
        "change" => write_lock(&home, new, &key()?).map(|()| "Password changed.".into()),
        "remove" => remove_password(&home, &key()?).map(|()| "Password removed.".into()),
        "forget" if locked(&home) => {
            for (rel, _) in LOGIN_FILES {
                let _ = fs::remove_file(home.join(rel));
            }
            fs::remove_file(lock_path(&home)).map_err(|e| e.to_string())?;
            Ok("Password and login are removed. Log in to Roblox again when you play.".into())
        }
        _ => Err("The password was changed elsewhere: look again.".into()),
    }
}

/// A new profile's start: this profile's settings, own CSS, mods and chosen files; never its login.
fn copy_settings(id: &str) -> Result<()> {
    let (from, to) = (config_path(), config_file(id, first_config_path()));
    let mut doc: toml_edit::DocumentMut = fs::read_to_string(&from).map_err(|e| e.to_string())?.parse().map_err(|e| format!("{}: {e}", from.display()))?;
    if let Some(env) = doc.get_mut("env").and_then(|e| e.as_table_like_mut()) {
        env.remove("STARLIGHT_HOME");
    }
    fs::write(&to, doc.to_string()).map_err(|e| format!("{}: {e}", to.display()))?;
    let _ = fs::copy(from.with_file_name("custom.css"), to.with_file_name("custom.css"));
    for folder in [mods_dir(), customise::custom_dir()].iter().filter(|f| f.exists()) {
        run(Command::new("cp").args(["-r", "--reflink=auto"]).arg(folder).arg(dir_of(id)))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_pick_a_profile() {
        let profile = |id: &str| Profile { id: id.into(), name: id.to_uppercase(), login: None };
        let bind = |universe, profile: &str, mode: &str| Binding { universe, profile: profile.into(), mode: mode.into(), ..Default::default() };
        let mut s = Store { profiles: vec![profile(FIRST)], bindings: vec![bind(1, "b", "ask")], ..Default::default() };
        assert_eq!(s.pick(Some(9)), Pick::Start(FIRST.into()), "one profile: no question");
        s.profiles.extend([profile("a"), profile("b"), profile("c")]);
        s.default = "a".into();
        let ask = |ids: &[&str]| Pick::Ask(ids.iter().map(|i| i.to_string()).collect());
        assert_eq!(s.pick(Some(1)), ask(&["b", "a", FIRST, "c"]), "the bound one, the default, the others");
        assert_eq!(s.pick(None), ask(&["a", FIRST, "b", "c"]));
        s.unbound = "default".into();
        assert_eq!((s.pick(None), s.pick(Some(9))), (Pick::Start("a".into()), Pick::Start("a".into())));
        s.bindings[0].mode = "force".into();
        assert_eq!(s.pick(Some(1)), Pick::Start("b".into()));
        s.bindings.push(bind(1, "c", "force"));
        assert_eq!(s.pick(Some(1)), ask(&["b", "c", "a", FIRST]), "two profiles for one game: always ask");
        s.bindings[1].mode = "off".into();
        assert_eq!(s.pick(Some(1)), Pick::Start("b".into()));
        assert!(s.find("B").unwrap() == "b" && s.find("x").is_err() && s.check_name("A", "b").is_err() && s.check_name("A", "a").is_ok());
    }

    #[test]
    fn password_locks_the_login() {
        let home = env::temp_dir().join(format!("starlight-lock-{}", std::process::id()));
        let (cookies, _) = LOGIN_FILES[0];
        vault::write_private(&home.join(cookies), b"token").unwrap();
        set_password(&home, "one").unwrap();
        assert!(locked(&home) && !fs::read(home.join(cookies)).unwrap().windows(5).any(|w| w == b"token"));
        assert_eq!(unlock(&home, "two").unwrap(), None);
        let key = unlock(&home, "one").unwrap().unwrap();
        write_lock(&home, "two", &key).unwrap();
        assert!(unlock(&home, "one").unwrap().is_none() && unlock(&home, "two").unwrap() == Some(key), "a new password, the same key");
        remove_password(&home, &key).unwrap();
        assert!(!locked(&home) && fs::read(home.join(cookies)).unwrap() == b"token");
        fs::remove_dir_all(home).unwrap();
    }
}
