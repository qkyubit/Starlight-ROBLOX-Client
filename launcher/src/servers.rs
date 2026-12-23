//! Where the player has been: place details from Roblox's public APIs, the server's location from a geo-IP
//! service (`[region] geoip_url`, ipinfo.io by default; it receives each server's IP, accepted by the user), and a
//! history of joined servers for the Servers page. Lookups are cached in the data folder.

use crate::{data_dir, fetch, profiles};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Place {
    pub name: String,
    pub icon: String,
    /// The game this place belongs to (0: unknown).
    pub universe: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Geo {
    pub city: String,
    pub region: String,
    /// ISO 3166 two-letter code.
    pub country: String,
}
impl Geo {
    /// "Frankfurt, DE".
    pub fn short(&self) -> String {
        match (self.city.is_empty(), self.country.is_empty()) {
            (false, false) => format!("{}, {}", self.city, self.country),
            (true, false) => self.country.clone(),
            _ => "unknown".into(),
        }
    }
}

fn cache(name: &str) -> BTreeMap<String, Value> {
    fs::read_to_string(data_dir().join(name)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}
fn store(name: &str, key: &str, value: Value) {
    let mut map = cache(name);
    map.insert(key.to_owned(), value);
    let _ = fs::create_dir_all(data_dir());
    let _ = fs::write(data_dir().join(name), serde_json::to_string(&map).unwrap_or_default());
}

/// The place's game name and icon URL (cached; fetched once per place).
pub fn place(place: u64) -> Option<Place> {
    let key = place.to_string();
    let from = |v: &Value| Place { name: v["name"].as_str().unwrap_or_default().into(), icon: v["icon"].as_str().unwrap_or_default().into(), universe: v["universe"].as_u64().unwrap_or(0) };
    let known = cache("places.json").get(&key).map(from);
    if known.as_ref().is_some_and(|p| p.universe != 0) {
        return known;
    }
    lookup(place).map(|v| {
        store("places.json", &key, v.clone());
        from(&v)
    }).or(known) // up to 0.2.0 the game's number was not kept
}
fn lookup(place: u64) -> Option<Value> {
    let json = |url: &str| fetch(url).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let universe = json(&format!("https://apis.roblox.com/universes/v1/places/{place}/universe"))?["universeId"].as_u64()?;
    let name = json(&format!("https://games.roblox.com/v1/games?universeIds={universe}"))?["data"][0]["name"].as_str()?.to_owned();
    let icon = json(&format!("https://thumbnails.roblox.com/v1/games/icons?universeIds={universe}&returnPolicy=PlaceHolder&size=512x512&format=Png&isCircular=false"))
        .and_then(|v| v["data"][0]["imageUrl"].as_str().map(str::to_owned))
        .unwrap_or_default();
    Some(json!({ "name": name, "icon": icon, "universe": universe }))
}

/// The location of `ip` from the geo-IP service (`url` with `{ip}`), cached per IP.
pub fn geo(ip: &str, url: &str) -> Option<Geo> {
    let from = |v: &Value| Geo {
        city: v["city"].as_str().unwrap_or_default().into(),
        region: v["region"].as_str().unwrap_or_default().into(),
        country: v["country"].as_str().unwrap_or_default().to_ascii_uppercase(),
    };
    if let Some(v) = cache("geoip.json").get(ip) {
        return Some(from(v));
    }
    let v: Value = serde_json::from_str(&fetch(&url.replace("{ip}", ip)).ok()?).ok()?;
    let g = from(&v);
    if g.country.is_empty() {
        return None;
    }
    store("geoip.json", ip, json!({ "city": g.city, "region": g.region, "country": g.country }));
    Some(g)
}

/// One joined server, as kept in `servers.jsonl` (newest last).
pub fn record(place: u64, name: &str, job: &str, ip: &str, geo: Option<&Geo>) {
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let line = json!({ "time": time, "place": place, "name": name, "job": job, "ip": ip,
                       "location": geo.map(Geo::short).unwrap_or_default(), "country": geo.map(|g| g.country.clone()).unwrap_or_default() });
    let _ = fs::create_dir_all(profiles::dir());
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(profiles::dir().join("servers.jsonl")) {
        let _ = writeln!(f, "{line}");
    }
}

/// The last `n` joined servers, newest first.
pub fn recent(n: usize) -> Vec<Value> {
    let text = fs::read_to_string(profiles::dir().join("servers.jsonl")).unwrap_or_default();
    text.lines().rev().filter_map(|l| serde_json::from_str(l).ok()).take(n).collect()
}

/// The deep link that joins this exact server (public servers; private ones need their link code).
pub fn join_link(place: u64, job: &str) -> String {
    format!("roblox://experiences/start?placeId={place}&gameInstanceId={job}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn geo_short_names() {
        let g = super::Geo { city: "Frankfurt am Main".into(), region: "Hesse".into(), country: "DE".into() };
        assert_eq!(g.short(), "Frankfurt am Main, DE");
        assert_eq!(super::Geo { country: "US".into(), ..Default::default() }.short(), "US");
        assert_eq!(super::join_link(1, "ab-c"), "roblox://experiences/start?placeId=1&gameInstanceId=ab-c");
    }
}
