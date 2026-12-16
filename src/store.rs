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
        storage.set_item(&key(name), contents).map_err(|e| anyhow::anyhow!("{e:?}"))
    }
}
