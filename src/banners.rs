//! What a platform pins above its chat: polls, predictions and pinned messages.
//!
//! Twitch tells about them over its site's own socket, which needs no sign-in; Kick over the chat's socket (see `platforms::kick`).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use futures::{SinkExt, StreamExt};
use gpui_kit::{Rgba, SharedString};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use crate::rt::ws::tungstenite::Message;

use crate::channel::ChannelState;
use crate::rt::BrowserUa;

/// How long a result stays up.
const RESULT_SECS: i64 = 60;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    Open,
    /// A prediction that takes no more votes and waits for its outcome.
    Locked,
    Ended,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    id: String,
    pub title: SharedString,
    /// Votes, or the points put on it.
    pub amount: u64,
    pub people: u64,
}

/// A poll or a prediction.
#[derive(Clone, Debug, PartialEq)]
pub struct Vote {
    pub id: String,
    pub prediction: bool,
    pub title: SharedString,
    pub choices: Vec<Choice>,
    pub state: State,
    /// When voting closes.
    pub closes: Option<DateTime<Utc>>,
    pub winner: Option<usize>,
    /// When to take it down.
    hide: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pin {
    pub id: String,
    pub author: SharedString,
    pub color: Option<Rgba>,
    pub text: String,
    hide: Option<DateTime<Utc>>,
}

#[derive(Debug, Default)]
pub struct Banners {
    pub poll: Option<Vote>,
    pub prediction: Option<Vote>,
    pub pin: Option<Pin>,
}

impl Vote {
    pub fn total(&self) -> u64 {
        self.choices.iter().map(|c| c.amount).sum()
    }

    pub fn shown(&self, now: DateTime<Utc>) -> bool {
        self.hide.is_none_or(|t| now < t)
    }

    /// The choice ahead of the others, or that won.
    pub fn leader(&self) -> Option<usize> {
        if self.winner.is_some() {
            return self.winner;
        }
        let best = self.choices.iter().map(|c| c.amount).max().filter(|n| *n > 0)?;
        let mut at = self.choices.iter().enumerate().filter(|(_, c)| c.amount == best);
        // None on a tie.
        let first = at.next()?.0;
        at.next().is_none().then_some(first)
    }
}

impl Pin {
    pub fn shown(&self, now: DateTime<Utc>) -> bool {
        self.hide.is_none_or(|t| now < t)
    }
}

// ---------------------------------------------------------------------------
// Reading what the platforms send
// ---------------------------------------------------------------------------

/// The first of these fields that's there. Twitch's socket and its site's API name them differently.
fn get<'a>(v: &'a Value, names: &[&str]) -> &'a Value {
    names.iter().filter_map(|n| v.pointer(n)).find(|x| !x.is_null()).unwrap_or(&Value::Null)
}

fn text(v: &Value, names: &[&str]) -> String {
    match get(v, names) {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn number(v: &Value, names: &[&str]) -> u64 {
    match get(v, names) {
        Value::String(s) => s.parse().unwrap_or(0),
        n => n.as_u64().or_else(|| n.as_f64().map(|f| f.max(0.) as u64)).unwrap_or(0),
    }
}

/// A date, or seconds since 1970.
fn time(v: &Value, names: &[&str]) -> Option<DateTime<Utc>> {
    match get(v, names) {
        Value::String(s) => DateTime::parse_from_rfc3339(s).ok().map(|t| t.with_timezone(&Utc)),
        n => n.as_i64().and_then(|s| DateTime::from_timestamp(s, 0)),
    }
}

fn after(t: DateTime<Utc>, secs: u64) -> DateTime<Utc> {
    t + TimeDelta::seconds(secs.min(10_000_000) as i64)
}

fn twitch_poll(v: &Value, now: DateTime<Utc>) -> Option<Vote> {
    let id = text(v, &["/poll_id", "/id"]);
    let state = match text(v, &["/status"]).as_str() {
        "ACTIVE" => State::Open,
        "COMPLETED" | "TERMINATED" => State::Ended,
        // Archived, or taken down by a moderator.
        _ => return None,
    };
    let choices: Vec<Choice> = get(v, &["/choices"])
        .as_array()?
        .iter()
        .map(|c| Choice { id: text(c, &["/choice_id", "/id"]), title: text(c, &["/title"]).into(), amount: number(c, &["/votes/total"]), people: number(c, &["/total_voters", "/totalVoters"]) })
        .collect();
    let closes = time(v, &["/started_at", "/startedAt"]).map(|t| after(t, number(v, &["/duration_seconds", "/durationSeconds"])));
    let ended = time(v, &["/ended_at", "/endedAt"]).or(closes).unwrap_or(now);
    let mut vote = Vote { id, prediction: false, title: text(v, &["/title"]).into(), choices, state, closes, winner: None, hide: None };
    vote.settle(ended);
    vote.valid()
}

fn prediction(v: &Value, now: DateTime<Utc>) -> Option<Vote> {
    // Kick sends the same things under other names.
    let state = match text(v, &["/status", "/state"]).to_ascii_uppercase().as_str() {
        "ACTIVE" => State::Open,
        "LOCKED" => State::Locked,
        "RESOLVED" | "RESOLVE_PENDING" => State::Ended,
        "CANCELED" | "CANCELLED" | "CANCEL_PENDING" => State::Cancelled,
        _ => return None,
    };
    let choices: Vec<Choice> = get(v, &["/outcomes"])
        .as_array()?
        .iter()
        .map(|c| Choice { id: text(c, &["/id"]), title: text(c, &["/title"]).into(), amount: number(c, &["/total_points", "/totalPoints", "/total_vote_amount"]), people: number(c, &["/total_users", "/totalUsers", "/vote_count"]) })
        .collect();
    let winner = text(v, &["/winning_outcome_id", "/winningOutcome/id"]);
    let winner = (state == State::Ended && !winner.is_empty()).then(|| choices.iter().position(|c| c.id == winner)).flatten();
    let closes = time(v, &["/created_at", "/createdAt"]).map(|t| after(t, number(v, &["/prediction_window_seconds", "/predictionWindowSeconds", "/duration"])));
    let ended = time(v, &["/ended_at", "/endedAt", "/updated_at"]).unwrap_or(now);
    let mut vote = Vote { id: text(v, &["/id"]), prediction: true, title: text(v, &["/title"]).into(), choices, state, closes, winner, hide: None };
    vote.settle(ended);
    vote.valid()
}

impl Vote {
    fn settle(&mut self, ended: DateTime<Utc>) {
        self.hide = match self.state {
            // In case word of its end never comes.
            State::Open => self.closes.map(|t| t + TimeDelta::minutes(if self.prediction { 60 } else { 2 })),
            State::Locked => None,
            State::Ended | State::Cancelled => Some(ended + TimeDelta::seconds(RESULT_SECS)),
        };
        if self.state == State::Ended && !self.prediction {
            self.winner = self.leader();
        }
    }

    fn valid(self) -> Option<Self> {
        (!self.id.is_empty() && !self.choices.is_empty()).then_some(self)
    }
}

/// `#8A2BE2`.
fn color(s: &str) -> Option<Rgba> {
    let hex = s.strip_prefix('#').filter(|h| h.len() == 6)?;
    Some(crate::model::rgba_u32((u32::from_str_radix(hex, 16).ok()? << 8) | 0xFF))
}

/// `v` is the pin; its message is in it.
fn twitch_pin(v: &Value) -> Option<Pin> {
    let m = get(v, &["/message", "/pinnedMessage"]);
    let pin = Pin {
        id: text(v, &["/id"]),
        author: text(m, &["/sender/display_name", "/sender/displayName", "/sender/login"]).into(),
        color: color(&text(m, &["/sender/chat_color", "/sender/chatColor"])),
        text: text(m, &["/content/text"]),
        hide: time(m, &["/ends_at"]).or_else(|| time(v, &["/endsAt", "/ends_at"])),
    };
    (!pin.text.is_empty()).then_some(pin)
}

fn redraw_if(changed: bool) {
    if changed {
        crate::rt::request_redraw();
    }
}

fn put<T: PartialEq>(slot: &mut Option<T>, new: Option<T>) -> bool {
    let changed = *slot != new;
    *slot = new;
    changed
}

/// Something from one of Twitch's topics.
fn twitch_event(channel: &ChannelState, topic: &str, v: &Value) {
    let now = Utc::now();
    let mut b = channel.banners.write();
    let kind = text(v, &["/type"]);
    let changed = match topic {
        POLLS => put(&mut b.poll, twitch_poll(get(v, &["/data/poll"]), now)),
        PREDICTIONS => put(&mut b.prediction, prediction(get(v, &["/data/event"]), now)),
        PINS => match kind.as_str() {
            "pin-message" => put(&mut b.pin, twitch_pin(get(v, &["/data"]))),
            "unpin-message" => {
                let id = text(v, &["/data/id"]);
                b.pin.as_ref().is_some_and(|p| p.id == id) && put(&mut b.pin, None)
            }
            // Its end was moved.
            "update-message" => {
                let (id, end) = (text(v, &["/data/id"]), time(v, &["/data/ends_at"]));
                match &mut b.pin {
                    Some(p) if p.id == id && end.is_some() => put(&mut p.hide, end),
                    _ => false,
                }
            }
            _ => false,
        },
        _ => false,
    };
    drop(b);
    redraw_if(changed);
}

/// Something from Kick's chat or predictions. Returns whether it was for here.
pub fn kick_event(channel: &ChannelState, event: &str, v: &Value) -> bool {
    let now = Utc::now();
    let mut b = channel.banners.write();
    let changed = match event {
        "PredictionCreated" | "PredictionUpdated" => put(&mut b.prediction, prediction(get(v, &["/prediction"]), now)),
        "PollUpdateEvent" => put(&mut b.poll, kick_poll(get(v, &["/poll"]), now)),
        // The result stays up for a moment.
        "PollDeleteEvent" => match &mut b.poll {
            Some(p) if p.state == State::Open => {
                p.state = State::Ended;
                p.settle(now);
                true
            }
            _ => false,
        },
        "PinnedMessageCreatedEvent" => put(&mut b.pin, kick_pin(v, now)),
        "PinnedMessageDeletedEvent" => put(&mut b.pin, None),
        _ => return false,
    };
    drop(b);
    redraw_if(changed);
    true
}

fn kick_poll(v: &Value, now: DateTime<Utc>) -> Option<Vote> {
    let choices: Vec<Choice> = get(v, &["/options"]).as_array()?.iter().map(|c| Choice { id: text(c, &["/id"]), title: text(c, &["/label"]).into(), amount: number(c, &["/votes"]), people: number(c, &["/votes"]) }).collect();
    let title = text(v, &["/title"]);
    let left = number(v, &["/remaining"]);
    let state = if left == 0 { State::Ended } else { State::Open };
    // Polls there have no id.
    let mut vote = Vote { id: format!("kick:{title}"), prediction: false, title: title.into(), choices, state, closes: Some(after(now, left)), winner: None, hide: None };
    vote.settle(now);
    vote.valid()
}

fn kick_pin(v: &Value, now: DateTime<Utc>) -> Option<Pin> {
    let m = get(v, &["/message"]);
    let secs = number(v, &["/duration"]);
    // [emote:123:name] reads as its name.
    let text_raw = text(m, &["/content"]);
    let words = text_raw.replace("[emote:", " [emote:").split_whitespace().map(|w| match w.strip_prefix("[emote:").and_then(|e| e.split_once(']')) {
        Some((e, rest)) => format!("{}{rest}", e.split_once(':').map_or(e, |(_, name)| name)),
        None => w.to_string(),
    }).collect::<Vec<_>>();
    let pin = Pin { id: text(m, &["/id"]), author: text(m, &["/sender/username"]).into(), color: color(&text(m, &["/sender/identity/color"])), text: words.join(" "), hide: (secs > 0).then(|| after(now, secs)) };
    (!pin.text.is_empty()).then_some(pin)
}

/// What's up on a Kick channel when it's opened. `room` is its chatroom, as the site's API gives it.
pub async fn kick_now(channel: &ChannelState, login: &str, room: Option<&Value>) {
    let ask = |path: String| async move {
        let resp = crate::rt::http().get(crate::rt::kick_url(format!("https://kick.com/api/v2/channels/{path}"))).browser_ua().header("Accept", "application/json").send().await.ok()?;
        serde_json::from_str::<Value>(&resp.text().await.ok()?).ok()
    };
    let (latest, poll) = futures::join!(ask(format!("{login}/predictions/latest")), ask(format!("{login}/polls")));
    let now = Utc::now();
    let mut b = channel.banners.write();
    let mut changed = false;
    if let Some(v) = latest {
        // The latest may be weeks old.
        changed |= put(&mut b.prediction, prediction(get(&v, &["/data/prediction"]), now).filter(|p| p.shown(now)));
    }
    if let Some(v) = poll {
        changed |= put(&mut b.poll, kick_poll(get(&v, &["/data/poll", "/data"]), now).filter(|p| p.state == State::Open));
    }
    if let Some(v) = room.and_then(|r| r.get("pinned_message")) {
        changed |= put(&mut b.pin, kick_pin(v, now));
    }
    drop(b);
    redraw_if(changed);
}

// ---------------------------------------------------------------------------
// Twitch's socket
// ---------------------------------------------------------------------------

pub const CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
const POLLS: &str = "polls";
const PREDICTIONS: &str = "predictions-channel-v1";
const PINS: &str = "pinned-chat-updates-v1";
const POINTS: &str = "community-points-channel-v1";
const TOPICS: [&str; 4] = [POLLS, PREDICTIONS, PINS, POINTS];
/// Twitch takes 150 topics on one socket.
const PER_SOCKET: usize = 37;

type Watched = Arc<Mutex<HashMap<String, Weak<ChannelState>>>>;

struct Socket {
    channels: Watched,
    added: UnboundedSender<String>,
}

static SOCKETS: OnceLock<Mutex<Vec<Socket>>> = OnceLock::new();

/// Keep a Twitch channel's banners up to date for as long as it's open.
pub fn watch(channel: &Arc<ChannelState>) {
    let id = channel.key.id.clone();
    let mut sockets = SOCKETS.get_or_init(Default::default).lock();
    for s in sockets.iter() {
        let mut list = s.channels.lock();
        list.retain(|_, c| c.strong_count() > 0);
        // Connected again.
        if list.get(&id).is_some_and(|c| std::ptr::eq(c.as_ptr(), Arc::as_ptr(channel))) {
            return;
        }
        // The same channel can be open again before it was noticed gone.
        if list.len() < PER_SOCKET && !list.contains_key(&id) {
            list.insert(id.clone(), Arc::downgrade(channel));
            let _ = s.added.send(id);
            return;
        }
    }
    let (added, rx) = unbounded_channel();
    let channels: Watched = Arc::new(Mutex::new(HashMap::from([(id, Arc::downgrade(channel))])));
    crate::rt::spawn(run(channels.clone(), rx));
    sockets.push(Socket { channels, added });
}

fn open_ids(channels: &Watched) -> Vec<String> {
    let mut list = channels.lock();
    list.retain(|_, c| c.strong_count() > 0);
    list.keys().cloned().collect()
}

async fn run(channels: Watched, mut added: UnboundedReceiver<String>) {
    let mut wait = 2u64;
    loop {
        if open_ids(&channels).is_empty() {
            if added.recv().await.is_none() {
                return;
            }
            continue;
        }
        let started = crate::rt::Instant::now();
        if let Err(err) = session(&channels, &mut added).await {
            log::info!("twitch banners: {err:#}");
        }
        if started.elapsed() > Duration::from_secs(60) {
            wait = 2;
        }
        crate::rt::sleep(Duration::from_secs(wait)).await;
        wait = (wait * 2).min(120);
    }
}

fn request(kind: &str, channel: &str) -> Vec<Message> {
    TOPICS
        .iter()
        .map(|topic| {
            let topic = format!("{topic}.{channel}");
            // Twitch refuses an id over 36 letters.
            let id = topic.replace("community-points-channel-v1", "points");
            let mut v = json!({ "type": kind, "id": format!("{kind}.{id}"), "timestamp": Utc::now().to_rfc3339() });
            v[kind] = if kind == "subscribe" { json!({ "id": id, "type": "pubsub", "pubsub": { "topic": topic } }) } else { json!({ "id": id }) };
            Message::text(v.to_string())
        })
        .collect()
}

async fn session(channels: &Watched, added: &mut UnboundedReceiver<String>) -> anyhow::Result<()> {
    let ws = crate::rt::ws::connect(&format!("wss://hermes.twitch.tv/v1?clientId={CLIENT_ID}")).await?;
    let (mut sink, mut stream) = ws.split();
    while added.try_recv().is_ok() {}
    let mut here = open_ids(channels);
    for id in &here {
        for m in request("subscribe", id) {
            sink.send(m).await?;
        }
    }
    crate::rt::spawn(load(channels.clone(), here.clone()));
    let mut tidy = crate::rt::Instant::now();
    let mut heard = crate::rt::Instant::now();
    loop {
        tokio::select! {
            id = added.recv() => {
                let Some(id) = id else { return Ok(()) };
                if !here.contains(&id) {
                    for m in request("subscribe", &id) {
                        sink.send(m).await?;
                    }
                    here.push(id.clone());
                }
                crate::rt::spawn(load(channels.clone(), vec![id]));
            }
            // It says something at least every 15 seconds.
            _ = crate::rt::sleep((heard + Duration::from_secs(40)).saturating_duration_since(crate::rt::Instant::now())) => anyhow::bail!("gone quiet"),
            _ = crate::rt::sleep((tidy + Duration::from_secs(30)).saturating_duration_since(crate::rt::Instant::now())) => {
                tidy = crate::rt::Instant::now();
                let open = open_ids(channels);
                for id in here.iter().filter(|id| !open.contains(id)) {
                    for m in request("unsubscribe", id) {
                        sink.send(m).await?;
                    }
                }
                here.retain(|id| open.contains(id));
                if here.is_empty() {
                    return Ok(());
                }
            }
            msg = stream.next() => {
                heard = crate::rt::Instant::now();
                let text = match msg.ok_or_else(|| anyhow::anyhow!("closed"))?? {
                    Message::Text(t) => t,
                    Message::Close(_) => anyhow::bail!("closed by Twitch"),
                    _ => continue,
                };
                let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
                match v.get("type").and_then(Value::as_str) {
                    Some("notification") => {
                        let Some((topic, id)) = v.pointer("/notification/subscription/id").and_then(Value::as_str).and_then(|s| s.rsplit_once('.')) else { continue };
                        let Some(data) = v.pointer("/notification/pubsub").and_then(Value::as_str).and_then(|s| serde_json::from_str(s).ok()) else { continue };
                        let channel = channels.lock().get(id).and_then(Weak::upgrade);
                        if let Some(channel) = channel {
                            if topic == "points" {
                                crate::rewards::show(&channel, &data);
                            } else {
                                twitch_event(&channel, topic, &data);
                            }
                        }
                    }
                    Some("reconnect") => return Ok(()),
                    Some("subscribeResponse") if v.pointer("/subscribeResponse/result").and_then(Value::as_str) != Some("ok") => log::info!("twitch banners: {text}"),
                    _ => {}
                }
            }
        }
    }
}

const NOW: &str = "query($id:ID!){user(id:$id){viewablePoll{id title status startedAt durationSeconds choices{id title totalVoters votes{total}}}channel{activePredictionEvents{...P}lockedPredictionEvents{...P}pinnedChatMessages{edges{node{id endsAt pinnedMessage{content{text}sender{login displayName chatColor}}}}}}}}fragment P on PredictionEvent{id title status createdAt predictionWindowSeconds outcomes{id title totalPoints totalUsers}}";

/// What's up right now; the socket only tells about changes.
async fn load(channels: Watched, ids: Vec<String>) {
    for id in ids {
        let body = json!({ "query": NOW, "variables": { "id": id } });
        let Ok(resp) = crate::rt::http().post("https://gql.twitch.tv/gql").header("Client-Id", CLIENT_ID).json(&body).send().await else { continue };
        let Ok(v) = resp.json::<Value>().await else { continue };
        let Some(user) = v.pointer("/data/user").filter(|u| u.is_object()) else {
            log::info!("twitch banners: {v}");
            continue;
        };
        let Some(channel) = channels.lock().get(&id).and_then(Weak::upgrade) else { continue };
        let changed = now_from(&channel, user);
        redraw_if(changed);
    }
}

fn now_from(channel: &ChannelState, user: &Value) -> bool {
    let now = Utc::now();
    let mut b = channel.banners.write();
    let mut changed = put(&mut b.poll, twitch_poll(get(user, &["/viewablePoll"]), now).filter(|p| p.shown(now)));
    changed |= put(&mut b.prediction, prediction(get(user, &["/channel/activePredictionEvents/0", "/channel/lockedPredictionEvents/0"]), now));
    changed |= put(&mut b.pin, twitch_pin(get(user, &["/channel/pinnedChatMessages/edges/0/node"])));
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    #[test]
    fn reads_twitch_polls_from_both_places() {
        let now = at("2027-01-01T01:52:00Z");
        let live = json!({"poll_id": "p", "title": "Conduit ", "started_at": "2027-01-01T01:51:43.25Z", "duration_seconds": 120, "status": "ACTIVE",
            "choices": [{"choice_id": "a", "title": "yes", "votes": {"total": 13}, "total_voters": 13}, {"choice_id": "b", "title": "no", "votes": {"total": 7}, "total_voters": 7}]});
        let api = json!({"id": "p", "title": "Conduit ", "startedAt": "2027-01-01T01:51:43.25Z", "durationSeconds": 120, "status": "ACTIVE",
            "choices": [{"id": "a", "title": "yes", "votes": {"total": 13}, "totalVoters": 13}, {"id": "b", "title": "no", "votes": {"total": 7}, "totalVoters": 7}]});
        let vote = twitch_poll(&live, now).unwrap();
        assert_eq!(Some(&vote), twitch_poll(&api, now).as_ref());
        assert_eq!((vote.total(), vote.state, vote.closes, vote.leader()), (20, State::Open, Some(at("2027-01-01T01:53:43.25Z")), Some(0)));
        let mut done = live.clone();
        done["status"] = "COMPLETED".into();
        done["ended_at"] = "2027-01-01T01:53:43Z".into();
        let done = twitch_poll(&done, now).unwrap();
        assert_eq!((done.winner, done.shown(at("2027-01-01T01:54:00Z")), done.shown(at("2027-01-01T01:55:00Z"))), (Some(0), true, false));
        let mut gone = live;
        gone["status"] = "ARCHIVED".into();
        assert_eq!(twitch_poll(&gone, now), None);
    }

    #[test]
    fn reads_predictions() {
        let now = at("2027-01-01T01:54:00Z");
        let mut v = json!({"id": "e", "title": "1st or no 1st", "status": "ACTIVE", "created_at": "2027-01-01T01:49:51Z", "prediction_window_seconds": 300,
            "outcomes": [{"id": "x", "title": "1st", "total_points": 21890, "total_users": 7}, {"id": "y", "title": "not 1st", "total_points": 76500, "total_users": 4}]});
        let open = prediction(&v, now).unwrap();
        assert_eq!((open.state, open.total(), open.closes, open.leader()), (State::Open, 98390, Some(at("2027-01-01T01:54:51Z")), Some(1)));
        v["status"] = "LOCKED".into();
        assert!(prediction(&v, now).unwrap().shown(at("2027-01-01T09:00:00Z")));
        v["status"] = "RESOLVED".into();
        v["winning_outcome_id"] = "x".into();
        v["ended_at"] = "2027-01-01T01:54:00Z".into();
        assert_eq!(prediction(&v, now).unwrap().winner, Some(0));
        // Kick's, long over.
        let kick = json!({"id": "k", "title": "Where will xQc place? ", "state": "CANCELLED", "duration": 600, "created_at": "2026-12-04T01:51:39Z", "updated_at": "2026-12-04T01:59:50Z",
            "outcomes": [{"id": "a", "title": "1-6", "total_vote_amount": 1425683, "vote_count": 44}]});
        let kick = prediction(&kick, now).unwrap();
        assert_eq!((kick.state, kick.total(), kick.shown(now)), (State::Cancelled, 1425683, false));
    }

    #[test]
    fn reads_pins() {
        let live = json!({"id": "1", "message": {"sender": {"login": "abra", "display_name": "Abra", "chat_color": "#8A2BE2"}, "content": {"text": "hi"}, "ends_at": 1798769623}});
        let pin = twitch_pin(&live).unwrap();
        assert_eq!((pin.author.as_ref(), pin.text.as_str(), pin.hide.map(|t| t.timestamp())), ("Abra", "hi", Some(1798769623)));
        assert!(pin.color.is_some());
        let kick = json!({"message": {"id": "2", "content": "gg[emote:37226:KEKW] now", "sender": {"username": "bob", "identity": {"color": "#00FF00"}}}, "duration": "1200"});
        let pin = kick_pin(&kick, at("2027-01-01T00:00:00Z")).unwrap();
        assert_eq!((pin.text.as_str(), pin.hide), ("gg KEKW now", Some(at("2027-01-01T00:20:00Z"))));
        assert_eq!(kick_pin(&Value::Null, Utc::now()), None);
    }

    /// Needs the network: `xqc` and whoever has something pinned.
    #[tokio::test]
    #[ignore]
    async fn banners_live() {
        let channel = ChannelState::new(crate::model::ChannelInfo { platform: crate::model::Platform::Twitch, id: std::env::var("CHANNEL").unwrap_or("472066926".into()), ..serde_json::from_value(json!({"platform": "Twitch", "id": "", "login": "", "display_name": "", "avatar_url": null, "live": null})).unwrap() });
        watch(&channel);
        crate::rt::sleep(Duration::from_secs(8)).await;
        println!("{:#?}", channel.banners.read());
    }
}
