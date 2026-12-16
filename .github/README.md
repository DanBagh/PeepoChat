<p align="center">
    <img src="../assets/logo.png" alt="PeepoChat" width="112" height="112" />
</p>

<h1 align="center">PeepoChat</h1>

<p align="center">
    <b>A fast, native desktop chat client for Twitch, Kick, and YouTube.</b>
    <br />
    Built in support for 7TV, BTTV, and FFZ, with a creator's channels on every platform merged into one chat.
</p>

<p align="center">
    <a href="https://github.com/DanBagh/PeepoChat/releases" target="_blank">
        <img src="https://img.shields.io/github/v/release/DanBagh/PeepoChat?include_prereleases&color=33f594&style=for-the-badge" alt="Latest release"/>
    </a>
    <a href="https://github.com/DanBagh/PeepoChat/issues" target="_blank">
        <img src="https://img.shields.io/github/issues/DanBagh/PeepoChat?color=red&style=for-the-badge" alt="Issues"/>
    </a>
</p>

## ✨ **Features**

-   Twitch, Kick, and YouTube chats, and merged chats that show a creator's channels on every platform as one, with a choice of which platform to send from.
-   7TV, BTTV, and FFZ emotes, 7TV name paints, badges, and personal emotes, updated live.
-   Emote and chatter suggestions while typing, replies, mentions, highlights, and ignored users and phrases.
-   Link previews for videos, posts, and pages, and inline players for audio links.
-   Splits, sidebar folders, live status, themes with a live editor, and streamer mode.
-   Updates itself from GitHub releases.

## 📥 **Download**

Get the latest version for Windows, macOS, or Linux from [GitHub Releases](https://github.com/DanBagh/PeepoChat/releases). The app checks for new versions every hour and offers to install them; turn on preview releases in Settings > About to get new features first.

## 🛠️ **Building**

Install [Rust](https://rustup.rs/) (2024 edition, so 1.85 or newer), then:

```bash
cargo run              # build and start the app for development
cargo build --release  # build an optimized app into target/release/
cargo test             # run the tests
```

On Windows the [Visual Studio C++ Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) are also needed. On Linux, install the packages listed in the Linux step of [`release.yml`](workflows/release.yml).

## 🧪 **Developing**

Settings, chats, and themes are saved in `%APPDATA%/PeepoChat` (`~/.config/PeepoChat` on Linux). Set `PEEPOCHAT_CONFIG_DIR` to use another folder while testing, and `RUST_LOG=peepochat=debug` for more logging. Sign-in tokens are kept in the system's credential store (Windows Credential Manager, macOS Keychain).

Themes are JSON files in the `themes` folder there and reload as soon as they are saved.

Reading chat works without logging in. Logging in and sending messages need a developer app from each platform, baked into the build: copy [`.env.example`](../.env.example) to `.env` and fill it in, or set the same `PEEPOCHAT_*` variables in the environment. `PEEPOCHAT_YOUTUBE_API_KEY` is optional and adds view counts to YouTube link previews.

Development builds never update themselves; set `PEEPOCHAT_UPDATE_CHECK=1` to try the update check anyway.

## 🚀 **Releases**

Releases are built by [`release.yml`](workflows/release.yml) when a version tag is pushed, so ordinary commits use no Actions minutes:

```bash
git tag v0.2.0-preview.1 && git push origin v0.2.0-preview.1  # a preview release (pre-release on GitHub)
git tag v0.2.0 && git push origin v0.2.0                      # a stable release
```

Each release has a Windows `.zip`, macOS `.zip` apps for Apple silicon and Intel, and a Linux `.tar.gz`. Previews go to people who opted into them; stable releases go to everyone. The workflow needs the `PEEPOCHAT_*` values from `.env` as repository secrets.

## 📄 **License**

PeepoChat is licensed under the [PolyForm Noncommercial License 1.0.0](../LICENSE). You may use, change, and share it, and build on it, for any noncommercial purpose; commercial use is not allowed. The PeepoChat name and logo are not covered by the license.

## 🔠 **Languages**

-   [Rust](https://www.rust-lang.org/)

## 📚 **Libraries**

-   [Tokio](https://tokio.rs/)
-   [Reqwest](https://github.com/seanmonstar/reqwest)
-   [Rodio](https://github.com/RustAudio/rodio)

## 🏗️ **Frameworks**

-   [GPUI](https://www.gpui.rs/)
-   [GPUI Kit](https://crates.io/crates/gpui-kit)
