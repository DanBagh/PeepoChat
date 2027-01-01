//! Browser stand-in for uploads: pasted files can't be read or sent to the hosts from a page, so there's nothing to choose either.

use serde::{Deserialize, Serialize};

/// Kept as it was, for settings copied from the desktop.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Uploads(serde_json::Map<String, serde_json::Value>);

pub fn with_link(text: &str, cursor: usize, _link: &str) -> (String, usize) {
    (text.into(), cursor)
}
