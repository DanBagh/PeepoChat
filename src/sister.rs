//! Cross-platform "sister channel" detection.
//!
//! 1. Accounts linked to the same 7TV profile (high confidence).
//! 2. For platforms not found that way, the same login/handle on the other
//!    platform (needs user confirmation).

use crate::model::{ChannelInfo, Platform};
use crate::platforms::{kick, twitch, youtube};

#[derive(Clone, Debug, PartialEq)]
pub enum SisterSource {
    /// Linked on the same 7TV profile — high confidence.
    SevenTvLinked,
    /// Same name exists on the other platform — needs user confirmation.
    SameName,
}

#[derive(Clone, Debug)]
pub struct SisterCandidate {
    pub info: ChannelInfo,
    pub source: SisterSource,
}

type Probe = crate::rt::BoxFuture<'static, Option<SisterCandidate>>;

fn probe(platform: Platform, query: String, source: SisterSource) -> Probe {
    Box::pin(async move {
        let res = match platform {
            Platform::Twitch => twitch::lookup(&query).await,
            Platform::Kick => kick::lookup(&query).await,
            Platform::YouTube => youtube::lookup(&query).await,
            Platform::TikTok => crate::platforms::tiktok::lookup(&query).await,
        };
        match res {
            Ok(info) => Some(SisterCandidate { info, source }),
            Err(err) => {
                log::debug!("sister probe {platform:?} {query:?} failed: {err:#}");
                None
            }
        }
    })
}

/// Find channels on the *other* platforms that likely belong to the same
/// streamer as `info`. Never fails; returns whatever could be resolved.
pub async fn detect(info: &ChannelInfo) -> Vec<SisterCandidate> {
    // 7TV doesn't link TikTok accounts, and TikTok handles rarely match.
    if info.platform == Platform::TikTok {
        return Vec::new();
    }
    let linked = match crate::emotes::seventv::linked_accounts(info.platform, &info.id).await {
        Ok(l) => l,
        Err(err) => {
            log::debug!("7tv linked accounts for {:?} failed: {err:#}", info.key());
            Vec::new()
        }
    };

    let mut linked_probes: Vec<Probe> = Vec::new();
    let mut seen = vec![info.platform];
    for acct in linked {
        if seen.contains(&acct.platform) || !crate::platforms::available(acct.platform) {
            continue;
        }
        seen.push(acct.platform);
        let query = match acct.platform {
            // YouTube lookups by channel id are exact and cheap.
            Platform::YouTube if !acct.id.is_empty() => acct.id.clone(),
            _ if !acct.username.is_empty() => acct.username.clone(),
            _ => acct.display_name.clone(),
        };
        linked_probes.push(probe(acct.platform, query, SisterSource::SevenTvLinked));
    }

    let name = info.login.trim_start_matches('@').to_string();
    let simple = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let mut name_probes: Vec<Probe> = Vec::new();
    if simple {
        for p in Platform::ALL {
            if p == info.platform || !crate::platforms::available(p) {
                continue;
            }
            match p {
                Platform::Twitch if !name.contains('-') => {
                    name_probes.push(probe(p, name.clone(), SisterSource::SameName))
                }
                // Kick slugs use '-' where usernames have '_'.
                Platform::Kick => name_probes.push(probe(p, name.replace('_', "-"), SisterSource::SameName)),
                // Keyless: scrapes youtube.com/@name (no API quota involved).
                Platform::YouTube => name_probes.push(probe(p, format!("@{name}"), SisterSource::SameName)),
                _ => {}
            }
        }
    }

    // Run everything concurrently; 7TV-linked results win over name matches.
    let (linked, named) = futures::join!(futures::future::join_all(linked_probes), futures::future::join_all(name_probes));
    // A same-name hit only counts when the channel found really carries that name: a lookup can land on an unrelated channel (youtube.com/@xqc resolved to "Flasher CS2").
    let squash = |s: &str| s.trim_start_matches('@').chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
    let want = squash(&name);
    let named = named.into_iter().flatten().filter(|c| {
        let ok = squash(&c.info.login) == want || squash(&c.info.display_name) == want;
        if !ok {
            log::debug!("sister: dropping {:?} {:?} / {:?}, name doesn't match {name:?}", c.info.platform, c.info.login, c.info.display_name);
        }
        ok
    });
    let mut out: Vec<SisterCandidate> = Vec::new();
    for c in linked.into_iter().flatten().chain(named) {
        if c.info.platform == info.platform || out.iter().any(|o| o.info.platform == c.info.platform) {
            continue;
        }
        out.push(c);
    }
    out.sort_by_key(|c| c.info.platform);
    out
}
