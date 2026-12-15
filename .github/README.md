> ⚠️ Currently in development. This branch is a native rewrite of PeepoChat and has no releases yet; build it from source below.

<h1 align="center">PeepoChat</h1>

<p align="center">
    <b>A native desktop chat client for Twitch, Youtube, and Kick.</b>
    </br>
    Built in support for 7tv, BTTV, and FFZ, with a creator's channels on every platform merged into one chat.
</p>

<p align="center">
    <a href="https://github.com/Dan-Mizu/PeepoChat/issues" target="_blank">
        <img src="https://img.shields.io/github/issues/Dan-Mizu/PeepoChat?color=red&style=for-the-badge" alt="Issues"/>
    </a>
    <a href="https://github.com/Dan-Mizu/PeepoChat/commits/gpui" target="_blank">
        <img src="https://img.shields.io/github/last-commit/Dan-Mizu/PeepoChat/gpui?color=darkgreen&style=for-the-badge" alt="Last Commit"/>
    </a>
</p>

## 🛠️ **Building**

Install [Rust](https://rustup.rs/) (2024 edition, so 1.85 or newer), then:

```bash
cargo run              # build and start the app for development
cargo build --release  # build an optimized app into target/release/
cargo test             # run the tests
```

On Windows the [Visual Studio C++ Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) are also needed.

## 🧪 **Developing**

Settings, chats, and themes are saved in `%APPDATA%/PeepoChat` (`~/.config/PeepoChat` on Linux). Set `PEEPOCHAT_CONFIG_DIR` to use another folder while testing, and `RUST_LOG=peepochat=debug` for more logging.

Themes are JSON files in the `themes` folder there and reload as soon as they are saved.

Reading chat works without logging in. To log in and send messages, the app needs a developer app from each platform, set in Settings or with `PEEPOCHAT_TWITCH_CLIENT_ID`, `PEEPOCHAT_KICK_CLIENT_ID` / `PEEPOCHAT_KICK_CLIENT_SECRET`, and `PEEPOCHAT_GOOGLE_CLIENT_ID` / `PEEPOCHAT_GOOGLE_CLIENT_SECRET`. `PEEPOCHAT_YOUTUBE_API_KEY` is optional and adds view counts to YouTube link previews.

## 🔠 **Languages**

-   [Rust](https://www.rust-lang.org/)

## 📚 **Libraries**

-   [Tokio](https://tokio.rs/)
-   [Reqwest](https://github.com/seanmonstar/reqwest)
-   [Rodio](https://github.com/RustAudio/rodio)

## 🏗️ **Frameworks**

-   [GPUI](https://www.gpui.rs/)
-   [GPUI Kit](https://crates.io/crates/gpui-kit)
