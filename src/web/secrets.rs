//! Browser stand-in for the OS credential store: there is none, so tokens stay
//! in the stored config like on platforms without a keyring.

use crate::config::Account;

pub fn supported() -> bool {
    false
}

pub fn load(_accounts: &mut [Account]) {}

pub fn store(_accounts: &mut [Account]) {}

/// The 7TV token, for editing emote sets.
pub fn seventv() -> Option<String> {
    Some(crate::config::config().read().settings.seventv_token.clone()).filter(|t| !t.is_empty())
}

/// Keep a 7TV token, or forget it.
pub fn set_seventv(token: Option<&str>) {
    {
        let mut cfg = crate::config::config().write();
        cfg.settings.seventv_connected = token.is_some();
        cfg.settings.seventv_token = token.unwrap_or_default().to_string();
    }
    crate::config::save();
}

/// An account's sign-in for channel points.
pub fn points(user_id: &str) -> Option<String> {
    crate::config::config().read().settings.points_tokens.get(user_id).cloned()
}

/// Keep an account's sign-in for channel points, or forget it.
pub fn set_points(user_id: &str, token: Option<&str>) {
    {
        let s = &mut crate::config::config().write().settings;
        s.points_accounts.retain(|a| a != user_id);
        s.points_tokens.remove(user_id);
        if let Some(t) = token {
            s.points_accounts.push(user_id.into());
            s.points_tokens.insert(user_id.into(), t.into());
        }
    }
    crate::config::save();
}
