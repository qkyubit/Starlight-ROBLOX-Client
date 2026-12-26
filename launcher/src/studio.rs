//! Roblox Studio: the macOS version in the same runtime as the player, with a guest home of its own in each profile. Its MCP
//! server is reached through StudioMCP, a small program inside Studio, which has to run with the same guest home.
use crate::{App, Config, Result, RunOptions, cache_dir, data_dir, download, normalize_uri, percent_decode, place_of, profiles, proxy, run, runtime_binary, runtime_env, session, web_link};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const STUDIO: App = App {
    name: "Roblox Studio",
    version_url: "https://clientsettingscdn.roblox.com/v2/client-version/MacStudio",
    zip: "RobloxStudioApp.zip",
    bundle: "RobloxStudio.app",
    binary: "Contents/MacOS/RobloxStudio",
    dir: "studio",
};
/// How the message begins when Studio did not end by itself: worth a window of its own.
pub const STOPPED: &str = "Roblox Studio stopped by a fault";
const MCP: &str = "Contents/MacOS/StudioMCP";

pub fn install(progress: Option<&dyn Fn(&str)>) -> Result<()> {
    // A running Studio reads its files as it goes, from the folder that an update removes.
    if running().is_some() {
        return Err("Close Roblox Studio first: the update replaces the files it is using.".into());
    }
    download(&STUDIO, progress)
}
/// Studio's guest home: settings, plugins' data and its login, which is not the player's.
fn home() -> PathBuf {
    profiles::dir().join("studio-home")
}
fn running() -> Option<profiles::Program> {
    profiles::programs().into_iter().find(|p| p.name == "RobloxStudio")
}
/// This launcher as other programs can start it, also after an update.
pub fn command_path() -> PathBuf {
    let installed = crate::user_bin().join("starlight");
    let me = std::env::current_exe().unwrap_or_else(|_| installed.clone());
    if installed.is_file() && crate::update::release_dir().is_some() { installed } else { me }
}

/// The runtime with one of Studio's programs, in Studio's home.
fn command(config: &Config, program: &str) -> Result<Command> {
    use std::os::unix::fs::DirBuilderExt;
    let home = home();
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&home).map_err(|e| format!("{}: {e}", home.display()))?;
    // What Studio shares with the player. Upscaling, overlay, effects, mods and FastFlags are for playing.
    let shared = ["STARLIGHT_UNRESOLVED", "STARLIGHT_BLOCK_HOSTS", "STARLIGHT_GPU", "STARLIGHT_MTU", "STARLIGHT_AUDIO_OUT", "STARLIGHT_AUDIO_IN",
        "STARLIGHT_AUDIO_OUT_VOLUME", "STARLIGHT_AUDIO_IN_VOLUME", "STARLIGHT_NO_MIC", "STARLIGHT_DEAD_ZONE"];
    let env = runtime_env(config);
    let mut cmd = Command::new(runtime_binary());
    cmd.arg(STUDIO.current().join(program)).envs(proxy::game_env(&config.proxy, &env["STARLIGHT_BLOCK_HOSTS"])?);
    cmd.envs(env.into_iter().filter(|(k, _)| shared.contains(&k.as_str())));
    cmd.env("STARLIGHT_METAL", "1").env("STARLIGHT_WEB_DATA", profiles::web_data(&home, false)?);
    cmd.env("STARLIGHT_DOCUMENTS", documents()).env("STARLIGHT_HOME", home);
    if let Some(icon) = crate::icons::studio_file() {
        cmd.env("STARLIGHT_WINDOW_ICON", icon);
    }
    Ok(cmd)
}
/// The user's own documents folder: Studio keeps plugins and autosaves in `Roblox` there, as on a Mac.
fn documents() -> PathBuf {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let named = run(Command::new("xdg-user-dir").arg("DOCUMENTS")).map(|s| PathBuf::from(s.trim()));
    // xdg-user-dir answers with the home folder itself when there is no such folder.
    named.ok().filter(|p| p.is_absolute() && *p != home).unwrap_or_else(|| home.join("Documents"))
}

/// While no limit was ever chosen (-1), Studio stops at 60 frames a second. Without one it follows the screen's refresh rate. A limit
/// that the user chose stays.
fn uncapped(xml: &str) -> Option<String> {
    const UNSET: &str = r#"<int name="FramerateCap">-1<"#;
    xml.contains(UNSET).then(|| xml.replacen(UNSET, r#"<int name="FramerateCap">9999<"#, 1))
}

/// Starts Studio, installing it first if need be, and stays until it is closed. `target`: a place file, a place ID, a link to
/// a game or one of Studio's own links.
pub fn start(config: Config, target: Option<&str>, opts: &RunOptions) -> Result<()> {
    if crate::gui::init() { crate::gui::studio(config, target, opts) } else { wait(&config, target, None, std::sync::Arc::new(|_| {})) }
}
/// The same without a popup. `from_runtime` hears the runtime's messages, e.g. that the first window is up.
pub fn wait(config: &Config, target: Option<&str>, progress: Option<&dyn Fn(&str)>, from_runtime: session::OnMessage) -> Result<()> {
    let args = target.map_or(Ok(Vec::new()), |t| arguments(t, &universe))?;
    // A Mac gives files and the browser's answer to a sign-in to the Studio that runs already.
    if let [flag, what] = &args[..]
        && flag == "--url"
        && session::tell_studio(&json!({ "open": what }))
    {
        return Ok(());
    }
    if STUDIO.installed().is_none() {
        install(progress)?;
    }
    if let Some(progress) = progress {
        progress("Loading");
    }
    let settings = home().join("Library/Roblox/GlobalBasicSettings_13_Studio.xml"); // written by Studio's first start
    if let Some(xml) = std::fs::read_to_string(&settings).ok().and_then(|xml| uncapped(&xml)) {
        std::fs::write(&settings, xml).map_err(|e| format!("{}: {e}", settings.display()))?;
    }
    let mut cmd = command(config, STUDIO.binary)?;
    cmd.args(args);
    let socket = crate::runtime_dir().join(format!("starlight-{}.sock", std::process::id()));
    if let Ok(control) = session::Control::listen(&socket, from_runtime) {
        cmd.env("STARLIGHT_CONTROL", &socket);
        let _ = session::serve(&session::studio_socket(), move |m| {
            control.send(&m);
        });
    }
    let log = cache_dir().join("last-studio.log");
    if !std::io::IsTerminal::is_terminal(&std::io::stderr()) {
        let _ = std::fs::create_dir_all(cache_dir());
        let _ = std::fs::remove_file(&log); // a Studio that is still running goes on with its own
        if let Ok(file) = std::fs::File::create(&log) {
            cmd.stdout(file.try_clone().map_or_else(|_| Stdio::null(), Stdio::from)).stderr(file);
        }
    }
    let status = cmd.status().map_err(|e| format!("start {:?}: {e}", cmd.get_program()))?;
    let _ = std::fs::remove_file(&socket);
    let _ = std::fs::remove_file(session::studio_socket());
    // Started in a terminal, Studio writes there and there is no file.
    let log = if std::io::IsTerminal::is_terminal(&std::io::stderr()) { "in the terminal".into() } else { log.display().to_string() };
    if status.success() { Ok(()) } else { Err(format!("{STOPPED} ({status}). Its log: {log}")) }
}
/// Becomes StudioMCP, which speaks MCP on standard input and output: nothing else may be written there.
pub fn mcp(config: &Config) -> Result<()> {
    use std::os::unix::process::CommandExt;
    if STUDIO.installed().is_none() {
        return Err("Roblox Studio is not installed: run `starlight studio install`".into());
    }
    let mut cmd = command(config, MCP)?;
    if let Some(studio) = running() {
        cmd.env("STARLIGHT_HOME", studio.home); // perhaps another profile's
    }
    let error = cmd.exec();
    Err(format!("start {:?}: {error}", cmd.get_program()))
}

/// Studio's command line for what the user wants to open; `--url` is the runtime's: an event, as a Mac sends it.
fn arguments(target: &str, universe: &dyn Fn(u64) -> Result<u64>) -> Result<Vec<String>> {
    let list = |args: &[&str]| args.iter().map(|&a| a.to_owned()).collect();
    if target.starts_with("roblox-studio-auth:") {
        return Ok(list(&["--url", target]));
    }
    // What a Mac's handler of these links starts Studio with.
    let link = |link: &str| Ok(list(&["-protocolString", link, "-protocolHandlerLaunch"]));
    if target.starts_with("roblox-studio:") {
        return link(&normalize_uri(target));
    }
    if let Some(place) = target.parse::<u64>().ok().or_else(|| place_of(&web_link(target)?)) {
        // The website's Edit in Studio.
        return link(&format!("roblox-studio:1+launchmode:edit+task:EditPlace+placeId:{place}+universeId:{}", universe(place)?));
    }
    let path = target.strip_prefix("file://").map_or_else(|| target.to_owned(), percent_decode);
    let file = Path::new(&path).canonicalize().map_err(|e| format!("{path}: {e}"))?;
    if !file.extension().is_some_and(|e| ["rbxl", "rbxlx"].iter().any(|known| e.eq_ignore_ascii_case(known))) {
        return Err(format!("{}: not a place file (.rbxl or .rbxlx)", file.display()));
    }
    Ok(list(&["--url", &file.display().to_string()]))
}
fn universe(place: u64) -> Result<u64> {
    let url = format!("https://apis.roblox.com/universes/v1/places/{place}/universe");
    let answer: serde_json::Value = serde_json::from_str(&crate::fetch(&url)?).map_err(|e| e.to_string())?;
    answer["universeId"].as_u64().ok_or_else(|| format!("Roblox knows no place {place}"))
}

// ---- links and place files --------------------------------------------------------------------

pub const SCHEMES: [&str; 2] = ["roblox-studio", "roblox-studio-auth"];
/// Place files, under the names that Vinegar gave them.
const FILES: [(&str, &str); 2] = [("application/x-roblox-rbxl", "rbxl"), ("application/x-roblox-rbxlx", "rbxlx")];
/// Named after the window's app ID, so that the taskbar finds name and icon there.
const DESKTOP_FILE: &str = "starlight-studio.desktop";

fn types() -> Vec<String> {
    SCHEMES.iter().map(|s| format!("x-scheme-handler/{s}")).chain(FILES.iter().map(|f| f.0.to_owned())).collect()
}
fn previous() -> PathBuf {
    data_dir().join("previous-studio-handlers")
}
fn mime_dir() -> PathBuf {
    crate::applications_dir().with_file_name("mime")
}
/// Opens Studio's links and place files in Starlight from now on, and puts Studio into the app menu.
pub fn register() -> Result<()> {
    let exe = crate::install_launcher_copy(copy_name())?;
    let apps = crate::applications_dir();
    let packages = mime_dir().join("packages");
    [&apps, &packages].into_iter().try_for_each(std::fs::create_dir_all).map_err(|e| e.to_string())?;
    let kinds: String = FILES.iter().map(|(kind, end)| format!(
        "  <mime-type type=\"{kind}\">\n    <comment>Roblox place</comment>\n    <glob pattern=\"*.{end}\"/>\n  </mime-type>\n")).collect();
    let kinds = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<mime-info xmlns=\"http://www.freedesktop.org/standards/shared-mime-info\">\n{kinds}</mime-info>\n");
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Roblox Studio\nComment=Build Roblox games through Starlight\nExec={} studio %u\nIcon={}\n\
         Terminal=false\nCategories=Development;Game;\nStartupWMClass=starlight-studio\nMimeType={};\n",
        crate::quoted(&exe), crate::icons::studio_file().unwrap_or_else(|| "starlight".into()).display(), types().join(";"));
    std::fs::write(packages.join("starlight-studio.xml"), kinds).and_then(|()| std::fs::write(apps.join(DESKTOP_FILE), entry)).map_err(|e| e.to_string())?;
    let _ = Command::new("update-mime-database").arg(mime_dir()).output();
    crate::take_over(&types(), DESKTOP_FILE, &previous())
}
/// The launcher copy that links start: the installed one, or for a development build one beside it.
fn copy_name() -> &'static str {
    if crate::update::release_dir().is_some() { "starlight" } else { "starlight-studio" }
}
pub fn registered() -> bool {
    crate::applications_dir().join(DESKTOP_FILE).exists()
}
pub fn unregister() -> Result<()> {
    crate::give_back(&previous())?;
    let _ = std::fs::remove_file(crate::applications_dir().join(DESKTOP_FILE));
    let _ = std::fs::remove_file(mime_dir().join("packages/starlight-studio.xml"));
    if copy_name() != "starlight" {
        let _ = std::fs::remove_file(crate::user_bin().join(copy_name()));
        let _ = std::fs::remove_file(crate::runtime_path(copy_name()));
    }
    let _ = Command::new("update-mime-database").arg(mime_dir()).output();
    let _ = Command::new("update-desktop-database").arg(crate::applications_dir()).output();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unset_frame_limit_is_lifted() {
        assert_eq!(uncapped(r#"<int name="FramerateCap">-1</int>"#).unwrap(), r#"<int name="FramerateCap">9999</int>"#);
        assert_eq!(uncapped(r#"<int name="FramerateCap">60</int>"#), None);
    }
    #[test]
    fn what_studio_is_told() {
        let args = |t: &str| arguments(t, &|place| Ok(place + 1)).map(|a| a.join(" "));
        let edit = "-protocolString roblox-studio:1+launchmode:edit+task:EditPlace+placeId:41+universeId:42 -protocolHandlerLaunch";
        assert_eq!([args("41").unwrap(), args("https://www.roblox.com/games/41/A-Game").unwrap()], [edit; 2]);
        assert_eq!(args("roblox-studio:///1+launchmode:edit").unwrap(), "-protocolString roblox-studio:1+launchmode:edit -protocolHandlerLaunch");
        assert_eq!(args("roblox-studio-auth:/?code=x").unwrap(), "--url roblox-studio-auth:/?code=x");
        let dir = std::env::temp_dir().join(format!("starlight studio {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let place = dir.join("my place.rbxl");
        std::fs::write(&place, "").unwrap();
        let wanted = format!("--url {}", place.canonicalize().unwrap().display());
        assert_eq!(args(&place.display().to_string()).unwrap(), wanted);
        assert_eq!(args(&format!("file://{}", place.display()).replace(' ', "%20")).unwrap(), wanted);
        std::fs::write(dir.join("a.txt"), "").unwrap();
        assert!(args(&dir.join("a.txt").display().to_string()).is_err() && args("/nowhere/x.rbxl").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
