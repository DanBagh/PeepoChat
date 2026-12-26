//! What changed in each version, read from the `CHANGELOG.md` this build was made with.

use std::sync::OnceLock;

/// One version's changes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Section {
    /// `0.1.0-preview.5`, or `Unreleased`.
    pub version: String,
    pub date: Option<chrono::NaiveDate>,
    /// Added, Changed, Fixed… and the lines under each.
    pub groups: Vec<(String, Vec<String>)>,
}

/// Every version, newest first. The unreleased one is there only while it lists something.
pub fn all() -> &'static [Section] {
    static S: OnceLock<Vec<Section>> = OnceLock::new();
    S.get_or_init(|| {
        let mut list = parse(include_str!("../CHANGELOG.md"));
        list.retain(|s| !s.groups.is_empty());
        list
    })
}

/// The lines of a release's own notes on GitHub, which are its section of the changelog.
pub fn notes(body: &str) -> Vec<(String, Vec<String>)> {
    parse(&format!("## [notes]\n{body}")).into_iter().next().map(|s| s.groups).unwrap_or_default()
}

fn parse(text: &str) -> Vec<Section> {
    let mut out: Vec<Section> = Vec::new();
    for line in text.lines().map(str::trim_end) {
        if let Some(head) = line.strip_prefix("## [") {
            let Some((version, rest)) = head.split_once(']') else { continue };
            out.push(Section { version: version.into(), date: rest.trim_start_matches([' ', '-']).parse().ok(), groups: Vec::new() });
        } else if let Some(section) = out.last_mut() {
            if let Some(name) = line.strip_prefix("### ") {
                section.groups.push((name.into(), Vec::new()));
            } else if let (Some(item), Some((_, items))) = (line.strip_prefix("- "), section.groups.last_mut()) {
                items.push(item.replace('`', ""));
            }
        }
    }
    for s in &mut out {
        s.groups.retain(|(_, items)| !items.is_empty());
    }
    out
}

/// Whether the app was updated to this version and its changes haven't been shown yet.
pub fn unseen() -> bool {
    crate::config::config().read().settings.seen_version != crate::update::current()
}

/// On a first start there is nothing new to point out.
pub fn start() {
    let first = {
        let cfg = crate::config::config().read();
        cfg.settings.seen_version.is_empty() && cfg.rooms.is_empty()
    };
    if first {
        mark_seen();
    }
}

/// Note that the changes of this version were shown.
pub fn mark_seen() {
    let now = crate::update::current();
    if crate::config::config().read().settings.seen_version != now {
        crate::config::config().write().settings.seen_version = now.into();
        crate::config::save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_changelog_is_well_formed() {
        let list = parse(include_str!("../CHANGELOG.md"));
        assert_eq!(list[0].version, "Unreleased");
        for s in &list[1..] {
            assert!(semver::Version::parse(&s.version).is_ok(), "{}", s.version);
            assert!(s.date.is_some() && !s.groups.is_empty(), "{}", s.version);
        }
        for (name, _) in list.iter().flat_map(|s| &s.groups) {
            assert!(["Added", "Changed", "Deprecated", "Removed", "Fixed", "Security"].contains(&name.as_str()), "{name}");
        }
        assert!(list[1..].windows(2).all(|w| semver::Version::parse(&w[0].version).unwrap() > semver::Version::parse(&w[1].version).unwrap()));
    }

    #[test]
    fn release_notes_are_read_the_same_way() {
        assert_eq!(notes("### Fixed\n\n- One `thing`\n\n**Full Changelog**: x"), vec![("Fixed".to_string(), vec!["One thing".to_string()])]);
        assert!(notes("Just words").is_empty());
    }
}
