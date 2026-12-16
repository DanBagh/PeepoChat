//! Asset source: our bundled brand icons (Simple Icons, CC0) layered over
//! GPUI Kit's Lucide icon set.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

const BRAND: &[(&str, &[u8])] = &[
    ("brand/twitch.svg", include_bytes!("../assets/brand/twitch.svg")),
    ("brand/kick.svg", include_bytes!("../assets/brand/kick.svg")),
    ("brand/youtube.svg", include_bytes!("../assets/brand/youtube.svg")),
    ("brand/tiktok.svg", include_bytes!("../assets/brand/tiktok.svg")),
    // The PeepoChat emote, used as the app logo.
    ("logo.png", include_bytes!("../assets/logo.png")),
];

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = BRAND.iter().find(|(p, _)| *p == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        gpui_kit::assets::AllAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut out: Vec<SharedString> = BRAND.iter().filter(|(p, _)| p.starts_with(path)).map(|(p, _)| (*p).into()).collect();
        out.extend(gpui_kit::assets::AllAssets.list(path)?);
        Ok(out)
    }
}
