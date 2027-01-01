//! Changing 7TV emote sets: adding, removing and renaming emotes in the sets you can edit.
//!
//! 7TV has no sign-in for other apps, so this uses the token its own site keeps in your browser, which you paste in Settings.

use parking_lot::RwLock;
use serde_json::{Value, json};

const GQL: &str = "https://7tv.io/v4/gql";

/// The connected 7TV account.
#[derive(Clone, Debug, PartialEq)]
pub struct Editor {
    pub name: String,
    /// Emote sets it may change.
    pub sets: Vec<String>,
}

static EDITOR: RwLock<Option<Editor>> = RwLock::new(None);

#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    /// With another name than its own, if any.
    Add(Option<String>),
    Remove,
    Rename(String),
}

pub fn editor() -> Option<Editor> {
    EDITOR.read().clone()
}

pub fn can_edit(set: &str) -> bool {
    EDITOR.read().as_ref().is_some_and(|e| e.sets.iter().any(|s| s == set))
}

async fn gql(token: &str, query: &str, variables: Value) -> anyhow::Result<Value> {
    let resp = crate::rt::http().post(GQL).bearer_auth(token).json(&json!({ "query": query, "variables": variables })).send().await?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        anyhow::bail!("7TV didn't accept the token. Paste a new one in Settings");
    }
    let status = resp.status();
    let v: Value = resp.json().await.map_err(|_| anyhow::anyhow!("7TV answered {status}"))?;
    match error_of(&v) {
        Some(err) => anyhow::bail!(err),
        None => Ok(v),
    }
}

/// Ask 7TV something as the connected account.
pub(super) async fn ask(query: &str, variables: Value) -> anyhow::Result<Value> {
    let Some(token) = crate::secrets::seventv() else { anyhow::bail!("Connect 7TV first") };
    gql(&token, query, variables).await
}

/// `LOAD_ERROR emote set not found` → `emote set not found`.
fn error_of(v: &Value) -> Option<String> {
    let m = v.pointer("/errors/0/message")?.as_str().unwrap_or("7TV refused it");
    let code = m.split(' ').next().unwrap_or_default();
    let rest = m[code.len()..].trim();
    Some(if !rest.is_empty() && code.len() > 1 && code.chars().all(|c| c.is_ascii_uppercase() || c == '_') { rest } else { m }.to_string())
}

/// Read who a token belongs to and which sets they can edit.
async fn check(token: &str) -> anyhow::Result<Editor> {
    let v = gql(token, "{users{me{mainConnection{platformDisplayName} editableEmoteSetIds}}}", json!({})).await?;
    let me = v.pointer("/data/users/me").filter(|m| m.is_object()).ok_or_else(|| anyhow::anyhow!("That isn't a working 7TV token"))?;
    Ok(Editor {
        name: me.pointer("/mainConnection/platformDisplayName").and_then(Value::as_str).unwrap_or("7TV").to_string(),
        sets: me.get("editableEmoteSetIds").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect(),
    })
}

/// Connect with a pasted token and keep it.
pub async fn connect(pasted: String) -> anyhow::Result<()> {
    let token = pasted.trim().trim_matches('"').to_string();
    // Anything else on the clipboard isn't sent anywhere.
    if token.len() < 20 || token.contains(char::is_whitespace) || token.split('.').count() != 3 {
        anyhow::bail!("There's no 7TV token on the clipboard");
    }
    let editor = check(&token).await?;
    crate::secrets::set_seventv(Some(&token));
    *EDITOR.write() = Some(editor);
    Ok(())
}

pub fn disconnect() {
    crate::secrets::set_seventv(None);
    *EDITOR.write() = None;
}

/// At startup: which sets the kept token can edit now.
pub fn start() {
    if !crate::config::config().read().settings.seventv_connected {
        return;
    }
    crate::rt::spawn(async {
        let Some(token) = crate::secrets::seventv() else { return };
        match check(&token).await {
            Ok(e) => *EDITOR.write() = Some(e),
            Err(err) => log::warn!("7tv: could not use the kept token: {err:#}"),
        }
    });
}

/// The mutation for an edit of `emote`, which is called `name` in the set.
fn request(set: &str, emote: &str, name: &str, edit: &Edit) -> (&'static str, Value) {
    let id = |alias: Option<&str>| json!({ "emoteId": emote, "alias": alias });
    match edit {
        Edit::Add(alias) => ("mutation($set:Id!,$e:EmoteSetEmoteId!){emoteSets{emoteSet(id:$set){addEmote(id:$e){id}}}}", json!({ "set": set, "e": id(alias.as_deref()) })),
        Edit::Remove => ("mutation($set:Id!,$e:EmoteSetEmoteId!){emoteSets{emoteSet(id:$set){removeEmote(id:$e){id}}}}", json!({ "set": set, "e": id(Some(name)) })),
        Edit::Rename(to) => (
            "mutation($set:Id!,$e:EmoteSetEmoteId!,$a:String!){emoteSets{emoteSet(id:$set){updateEmoteAlias(id:$e,alias:$a){__typename}}}}",
            json!({ "set": set, "e": id(Some(name)), "a": to }),
        ),
    }
}

pub async fn apply(set: String, emote: String, name: String, edit: Edit) -> anyhow::Result<()> {
    let Some(token) = crate::secrets::seventv() else { anyhow::bail!("Connect 7TV in Settings first") };
    let (query, variables) = request(&set, &emote, &name, &edit);
    gql(&token, query, variables).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::{Edit, error_of, request};
    use serde_json::json;

    #[test]
    fn edits_name_the_emote_as_it_is_in_the_set() {
        assert_eq!(request("s", "e", "Old", &Edit::Rename("New".into())).1, json!({"set": "s", "e": {"emoteId": "e", "alias": "Old"}, "a": "New"}));
        assert_eq!(request("s", "e", "Old", &Edit::Remove).1, json!({"set": "s", "e": {"emoteId": "e", "alias": "Old"}}));
        assert_eq!(request("s", "e", "Old", &Edit::Add(None)).1, json!({"set": "s", "e": {"emoteId": "e", "alias": null}}));
    }

    #[test]
    fn errors_lose_their_code() {
        let e = |m: &str| error_of(&json!({"errors": [{"message": m}]})).unwrap();
        assert_eq!(e("LOAD_ERROR emote set not found"), "emote set not found");
        assert_eq!(e("Something else"), "Something else");
        assert!(error_of(&json!({"data": {}})).is_none());
    }
}
