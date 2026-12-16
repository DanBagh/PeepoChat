//! Small documents the app keeps between runs (`config.json`, `mentions.json`):
//! files in the config folder on desktop, `localStorage` in the browser.

/// The stored document called `name`, if there is one.
pub fn read(name: &str) -> Option<String> {
    imp::read(name)
}

/// Replace the document called `name`. On desktop the write is atomic (via a
/// temporary file), so a crash never leaves half a file behind.
pub fn write(name: &str, contents: &str) {
    if let Err(err) = imp::write(name, contents) {
        log::error!("could not save {name}: {err:#}");
    }
}

/// Documents stored under `folder/` in the browser build, by their full name
/// (`themes/dark.json`). The desktop keeps these as files and lists the folder.
#[cfg(target_family = "wasm")]
pub fn list(folder: &str) -> Vec<String> {
    imp::list(folder)
}

/// Delete the document called `name`.
#[cfg(target_family = "wasm")]
pub fn remove(name: &str) -> anyhow::Result<()> {
    imp::remove(name)
}

#[cfg(not(target_family = "wasm"))]
mod imp {
    pub fn read(name: &str) -> Option<String> {
        std::fs::read_to_string(crate::config::config_dir().join(name)).ok()
    }

    pub fn write(name: &str, contents: &str) -> anyhow::Result<()> {
        let dir = crate::config::config_dir();
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join(format!("{name}.tmp"));
        std::fs::write(&tmp, contents)?;
        std::fs::rename(&tmp, dir.join(name))?;
        Ok(())
    }
}

#[cfg(target_family = "wasm")]
mod imp {
    fn storage() -> Option<web_sys::Storage> {
        web_sys::window()?.local_storage().ok()?
    }

    fn key(name: &str) -> String {
        format!("peepochat/{name}")
    }

    pub fn read(name: &str) -> Option<String> {
        storage()?.get_item(&key(name)).ok()?
    }

    pub fn write(name: &str, contents: &str) -> anyhow::Result<()> {
        let storage = storage().ok_or_else(|| anyhow::anyhow!("this browser has no localStorage"))?;
        // Fails when the site's storage (about 5 MB) is full.
        storage.set_item(&key(name), contents).map_err(|_| anyhow::anyhow!("the browser's storage for this site is full"))
    }

    pub fn list(folder: &str) -> Vec<String> {
        let Some(storage) = storage() else { return Vec::new() };
        let prefix = key(&format!("{}/", folder.trim_end_matches('/')));
        let len = storage.length().unwrap_or(0);
        let mut out: Vec<String> = (0..len)
            .filter_map(|i| storage.key(i).ok().flatten())
            .filter(|k| k.starts_with(&prefix))
            .map(|k| k["peepochat/".len()..].to_string())
            .collect();
        out.sort();
        out
    }

    pub fn remove(name: &str) -> anyhow::Result<()> {
        let storage = storage().ok_or_else(|| anyhow::anyhow!("this browser has no localStorage"))?;
        storage.remove_item(&key(name)).map_err(|e| anyhow::anyhow!("{e:?}"))
    }
}
