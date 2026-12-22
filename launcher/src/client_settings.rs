//! Roblox's own client settings (`Library/Roblox/GlobalBasicSettings_13.xml` in the guest home): read and edit
//! values in place, keeping the rest of the file byte for byte. Roblox rewrites the file when it exits, so edits are
//! made while it is not running; pinned values (config `[client_pins]`) are written again before every launch.

/// One `<kind name="Name">value</kind>` entry. `value` is the element's text (Vector2: "x,y").
#[derive(Debug, Clone, PartialEq)]
pub struct Setting {
    pub name: String,
    pub kind: String,
    pub value: String,
}

/// Serialisation fields of the settings object itself, not settings.
const INTERNAL: &[&str] = &["AttributesSerialize", "Capabilities", "DefinesCapabilities", "Name", "SerializedOverrides", "SourceAssetId", "Tags", "gaID"];
const KINDS: &[&str] = &["bool", "int", "int64", "float", "token", "string", "Vector2"];

pub fn parse(xml: &str) -> Vec<Setting> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find('<') {
        rest = &rest[start + 1..];
        let Some((kind, after)) = rest.split_once(" name=\"") else { continue };
        if !KINDS.contains(&kind) {
            continue;
        }
        let Some((name, after)) = after.split_once("\">") else { continue };
        let Some(end) = after.find(&format!("</{kind}>")) else { continue };
        if !INTERNAL.contains(&name) {
            out.push(Setting { name: name.to_owned(), kind: kind.to_owned(), value: text_value(kind, &after[..end]) });
        }
    }
    out
}

fn text_value(kind: &str, inner: &str) -> String {
    if kind == "Vector2" {
        let part = |tag: &str| inner.split(&format!("<{tag}>")).nth(1).and_then(|s| s.split('<').next()).unwrap_or("0").trim().to_owned();
        return format!("{},{}", part("X"), part("Y"));
    }
    inner.trim().to_owned()
}

/// Checks `value` for `kind` and returns it as the file writes it.
pub fn normalise(kind: &str, value: &str) -> Result<String, String> {
    let v = value.trim();
    let bad = || Err(format!("{value:?} is not a valid {kind}"));
    match kind {
        "bool" => match v {
            "true" | "false" => Ok(v.to_owned()),
            _ => bad(),
        },
        "int" | "int64" | "token" => v.parse::<i64>().map(|n| n.to_string()).or_else(|_| bad()),
        "float" => v.parse::<f64>().ok().filter(|f| f.is_finite()).map(|f| f.to_string()).map_or_else(bad, Ok),
        "Vector2" => {
            let mut parts = v.split(',').map(|p| p.trim().parse::<f64>());
            match (parts.next(), parts.next(), parts.next()) {
                (Some(Ok(x)), Some(Ok(y)), None) => Ok(format!("{x},{y}")),
                _ => bad(),
            }
        }
        "string" => Ok(value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")),
        _ => Err(format!("{kind} values cannot be edited")),
    }
}

/// `xml` with setting `name` set to `value` (already normalised for its kind).
pub fn set(xml: &str, name: &str, value: &str) -> Result<String, String> {
    let setting = parse(xml).into_iter().find(|s| s.name == name).ok_or(format!("no client setting {name}"))?;
    let open = format!("<{} name=\"{name}\">", setting.kind);
    let start = xml.find(&open).ok_or("setting vanished")? + open.len();
    let end = start + xml[start..].find(&format!("</{}>", setting.kind)).ok_or("unterminated setting")?;
    let inner = if setting.kind == "Vector2" {
        let (x, y) = value.split_once(',').ok_or("Vector2 needs x,y")?;
        let indent = xml[..start].rsplit('\n').next().map_or("", |l| &l[..l.len() - l.trim_start().len()]);
        format!("\n{indent}\t<X>{x}</X>\n{indent}\t<Y>{y}</Y>\n{indent}")
    } else {
        value.to_owned()
    };
    Ok(format!("{}{inner}{}", &xml[..start], &xml[end..]))
}

/// Roblox's `appStorage.json` with every account's theme set to its own "follow the system" choice, resolved to
/// `dark`. `DeviceLevelTheme` holds JSON in a string: account id to light, dark, systemLight or systemDark (the four
/// values the client's reader knows). None when nothing changes or the file is not what we expect.
pub fn follow_system_theme(storage: &str, dark: bool) -> Option<String> {
    use serde_json::{Map, Value};
    let mut all: Map<String, Value> = serde_json::from_str(storage).ok()?;
    let old = all.get("DeviceLevelTheme").and_then(Value::as_str).unwrap_or("{}").to_owned();
    let mut themes: Map<String, Value> = serde_json::from_str(&old).ok()?;
    if let Some(user) = all.get("UserId").and_then(Value::as_str).filter(|u| !u.is_empty()) {
        themes.entry(user).or_insert(Value::Null);
    }
    let choice = if dark { "systemDark" } else { "systemLight" };
    themes.values_mut().for_each(|v| *v = choice.into());
    let new = Value::Object(themes).to_string();
    if new == old {
        return None;
    }
    all.insert("DeviceLevelTheme".into(), new.into());
    Some(Value::Object(all).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    const XML: &str = "<roblox>\n\t<Item class=\"UserGameSettings\">\n\t\t<Properties>\n\t\t\t<bool name=\"Fullscreen\">true</bool>\n\t\t\t<int name=\"FramerateCap\">240</int>\n\t\t\t<float name=\"MouseSensitivity\">0.519999981</float>\n\t\t\t<Vector2 name=\"StartScreenSize\">\n\t\t\t\t<X>800</X>\n\t\t\t\t<Y>600</Y>\n\t\t\t</Vector2>\n\t\t\t<string name=\"Name\">GameSettings</string>\n\t\t</Properties>\n\t</Item>\n</roblox>";

    #[test]
    fn theme_follows_the_system() {
        let old = r#"{"UserId":"7","Username":"a","DeviceLevelTheme":"{\"1\":\"light\"}"}"#;
        let new = follow_system_theme(old, true).unwrap();
        let v: serde_json::Value = serde_json::from_str(&new).unwrap();
        assert_eq!(v["DeviceLevelTheme"], r#"{"1":"systemDark","7":"systemDark"}"#);
        assert_eq!(v["Username"], "a");
        assert_eq!(follow_system_theme(&new, true), None);
        assert!(follow_system_theme(&new, false).unwrap().contains("systemLight"));
        assert_eq!(follow_system_theme("not json", true), None);
    }
    #[test]
    fn parse_and_set() {
        let s = parse(XML);
        assert_eq!(s.len(), 4, "Name is internal");
        assert_eq!(s[3], Setting { name: "StartScreenSize".into(), kind: "Vector2".into(), value: "800,600".into() });
        let x = set(XML, "FramerateCap", &normalise("int", " 9999 ").unwrap()).unwrap();
        assert!(x.contains("<int name=\"FramerateCap\">9999</int>"));
        let x = set(&x, "StartScreenSize", &normalise("Vector2", "1280, 720").unwrap()).unwrap();
        assert_eq!(parse(&x)[3].value, "1280,720");
        assert_eq!(x.len(), XML.len() + 1 + 1, "only the edited values changed");
        assert!(normalise("bool", "yes").is_err());
        assert!(set(XML, "Name", "x").is_err());
    }
}
