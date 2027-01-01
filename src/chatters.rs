//! Who's in a Twitch chat. Twitch itself tells only a channel's moderators, so this asks tackling.cc, which keeps the lists public.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use parking_lot::Mutex;
use serde::Deserialize;

use crate::rt::Instant;

/// Where the list comes from, as shown with it.
pub const SOURCE: &str = "tackling.cc";
/// Most names to ask for.
const LIMIT: usize = 20_000;
/// How long a list is good for.
const FRESH: Duration = Duration::from_secs(120);

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Chatters {
    /// Everyone, also those past the limit.
    pub count: u64,
    pub broadcasters: Vec<String>,
    pub staff: Vec<String>,
    pub moderators: Vec<String>,
    pub vips: Vec<String>,
    pub chatbots: Vec<String>,
    pub viewers: Vec<String>,
}

impl Chatters {
    pub fn groups(&self) -> [(&'static str, &[String]); 6] {
        [
            ("Broadcaster", &self.broadcasters),
            ("Staff", &self.staff),
            ("Moderators", &self.moderators),
            ("VIPs", &self.vips),
            ("Bots", &self.chatbots),
            ("Viewers", &self.viewers),
        ]
    }
}

static KEPT: LazyLock<Mutex<HashMap<String, (Instant, Arc<Chatters>)>>> = LazyLock::new(Default::default);

pub async fn twitch(login: &str) -> anyhow::Result<Arc<Chatters>> {
    if let Some((at, list)) = KEPT.lock().get(login) {
        if at.elapsed() < FRESH {
            return Ok(list.clone());
        }
    }
    let resp = crate::rt::http().get("https://api.tackling.cc/twitch/Chatters").query(&[("login", login), ("limit", &LIMIT.to_string())]).send().await?;
    anyhow::ensure!(resp.status().is_success(), "{SOURCE} returned {}", resp.status());
    let list: Arc<Chatters> = Arc::new(serde_json::from_str(&resp.text().await?)?);
    let mut kept = KEPT.lock();
    kept.retain(|_, (at, _)| at.elapsed() < FRESH);
    kept.insert(login.to_string(), (Instant::now(), list.clone()));
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_list() {
        let list: Chatters = serde_json::from_str(r#"{"count":3,"broadcasters":["a"],"staff":[],"moderators":["b"],"vips":[],"chatbots":[],"viewers":["c"],"more":1}"#).unwrap();
        let shown: Vec<_> = list.groups().into_iter().filter(|g| !g.1.is_empty()).map(|g| (g.0, g.1.len())).collect();
        assert_eq!((list.count, shown), (3, vec![("Broadcaster", 1), ("Moderators", 1), ("Viewers", 1)]));
    }
}
