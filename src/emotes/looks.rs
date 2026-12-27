//! Looks up chatters' 7TV paints and badges. The EventAPI only announces people whose own 7TV extension checks in while we're connected, which leaves out most of them.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::model::{Badge, Paint, Platform};

type Who = (Platform, String);

/// How many people one request asks about.
const BATCH: usize = 80;

#[derive(Default)]
struct Queue {
    asked: HashSet<Who>,
    waiting: Vec<Who>,
    running: bool,
}

static QUEUE: Mutex<Option<Queue>> = Mutex::new(None);

fn platform_key(platform: Platform) -> Option<&'static str> {
    match platform {
        Platform::Twitch => Some("TWITCH"),
        Platform::Kick => Some("KICK"),
        Platform::YouTube => Some("GOOGLE"),
        Platform::TikTok => None,
    }
}

/// Look up someone who chatted, once per run. People are gathered for a moment and asked about together.
pub fn ask(platform: Platform, user_id: &str) {
    if cfg!(test) || user_id.is_empty() || platform_key(platform).is_none() || !crate::config::config().read().settings.seventv_paints {
        return;
    }
    let mut lock = QUEUE.lock();
    let q = lock.get_or_insert_default();
    let who = (platform, user_id.to_string());
    if !q.asked.insert(who.clone()) {
        return;
    }
    q.waiting.push(who);
    if !std::mem::replace(&mut q.running, true) {
        crate::rt::spawn(run());
    }
}

/// The next people to ask about; stops the worker when there are none.
fn next() -> Option<Vec<Who>> {
    let mut lock = QUEUE.lock();
    let q = lock.as_mut()?;
    let n = q.waiting.len().min(BATCH);
    q.running = n > 0;
    (n > 0).then(|| q.waiting.drain(..n).collect())
}

async fn run() {
    let mut wait = 1;
    loop {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        let Some(people) = next() else { return };
        match fetch(&people).await {
            Ok(()) => {
                wait = 1;
                crate::rt::request_redraw();
            }
            Err(err) => {
                log::debug!("7tv looks: {err:#}");
                if let Some(q) = QUEUE.lock().as_mut() {
                    q.waiting.extend(people);
                }
                wait = (wait * 2).min(300);
            }
        }
    }
}

fn query(people: &[Who]) -> String {
    let users: String = people
        .iter()
        .enumerate()
        .filter_map(|(i, (platform, id))| Some(format!("u{i}:userByConnection(platform:{},platformId:{}){{style{{activePaintId activeBadgeId}}}} ", platform_key(*platform)?, json!(id))))
        .collect();
    format!("{{users{{{users}}}}}")
}

/// Who wears what: (person, paint id, badge id).
fn worn(people: &[Who], v: &Value) -> Vec<(Who, Option<String>, Option<String>)> {
    people
        .iter()
        .enumerate()
        .filter_map(|(i, who)| {
            let style = v.pointer(&format!("/data/users/u{i}/style"))?;
            let id = |k: &str| style.get(k).and_then(Value::as_str).map(str::to_string);
            Some((who.clone(), id("activePaintId"), id("activeBadgeId")))
        })
        .collect()
}

async fn fetch(people: &[Who]) -> anyhow::Result<()> {
    let v: Value = crate::rt::http().post("https://7tv.io/v4/gql").json(&json!({ "query": query(people) })).send().await?.error_for_status()?.json().await?;
    anyhow::ensure!(v.pointer("/data/users").is_some_and(Value::is_object), "no users in the answer");
    let worn = worn(people, &v);
    let missing: HashSet<String> = {
        let cos = super::cosmetics().read();
        let paints = worn.iter().filter_map(|w| w.1.clone()).filter(|id| !cos.paints.contains_key(id));
        let badges = worn.iter().filter_map(|w| w.2.clone()).filter(|id| !cos.badges.contains_key(id));
        paints.chain(badges).collect()
    };
    let (paints, badges) = if missing.is_empty() { Default::default() } else { by_id(missing.into_iter().collect()).await? };
    let mut cos = super::cosmetics().write();
    for p in paints {
        cos.paints.entry(p.id.clone()).or_insert_with(|| Arc::new(p));
    }
    for b in badges {
        cos.badges.entry(b.id.clone()).or_insert_with(|| Arc::new(b));
    }
    // What the EventAPI said meanwhile is newer.
    for (who, paint, badge) in worn {
        if let Some(id) = paint {
            cos.user_paint.entry(who.clone()).or_insert(id);
        }
        if let Some(id) = badge {
            cos.user_badge.entry(who).or_insert(id);
        }
    }
    Ok(())
}

/// Paints and badges by their ids.
pub(super) async fn by_id(ids: Vec<String>) -> anyhow::Result<(Vec<Paint>, Vec<Badge>)> {
    let layer = "function angle shape image_url repeat stops{at color}";
    let v = super::news::cosmetics(format!(
        "{{cosmetics(list:{}){{paints{{id name color {layer} shadows{{x_offset y_offset radius color}} gradients{{{layer}}}}} badges{{id name tooltip host{{url files{{name format}}}}}}}}}}",
        serde_json::to_string(&ids)?
    ))
    .await?;
    let list = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    Ok((list("paints").iter().filter_map(super::seventv::parse_paint).collect(), list("badges").iter().filter_map(super::seventv::parse_badge).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_who_wears_what() {
        let people = [(Platform::Twitch, "1".to_string()), (Platform::YouTube, "UC2".to_string()), (Platform::Kick, "3".to_string())];
        let q = query(&people);
        assert!(q.contains(r#"u1:userByConnection(platform:GOOGLE,platformId:"UC2")"#), "{q}");
        let v = json!({"data": {"users": {"u0": null, "u1": {"style": {"activePaintId": "P", "activeBadgeId": null}}, "u2": {"style": {"activePaintId": null, "activeBadgeId": "B"}}}}});
        assert_eq!(worn(&people, &v), vec![(people[1].clone(), Some("P".into()), None), (people[2].clone(), None, Some("B".into()))]);
    }

    /// Asks 7TV about a real account with a paint and a badge.
    #[test]
    #[ignore]
    fn looks_live() {
        crate::rt::runtime().block_on(async {
            fetch(&[(Platform::Twitch, "71092938".into()), (Platform::Twitch, "1".into()), (Platform::Kick, "676".into())]).await.unwrap();
            for (platform, id) in [(Platform::Twitch, "71092938"), (Platform::Kick, "676")] {
                let paint = crate::emotes::paint_for(platform, id).expect("paint");
                let badge = crate::emotes::seventv_badge_for(platform, id).expect("badge");
                println!("{platform:?}: {} / {}", paint.name, badge.title);
            }
            assert!(crate::emotes::paint_for(Platform::Twitch, "1").is_none());
        });
    }
}
