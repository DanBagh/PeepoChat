#![cfg_attr(all(not(debug_assertions), target_os = "windows"), windows_subsystem = "windows")]
// The browser build leaves out the desktop-only paths (keyring, OBS check,
// updater, loopback sign-in) that use some shared helpers.
#![cfg_attr(target_family = "wasm", allow(dead_code))]

mod assets;
#[cfg_attr(target_family = "wasm", path = "web/audio.rs")]
mod audio;
mod auth;
mod background;
mod banners;
mod cache;
mod changelog;
mod channel;
mod chatters;
mod clock;
mod commands;
mod config;
#[cfg(target_family = "wasm")]
#[path = "web/crash.rs"]
mod crash;
#[cfg(target_family = "wasm")]
#[path = "web/download.rs"]
mod download;
mod embeds;
mod emotes;
mod highlights;
mod images;
mod mentions;
mod model;
mod notify;
mod platforms;
mod points;
mod rewards;
mod rt;
#[cfg_attr(target_family = "wasm", path = "web/secrets.rs")]
mod secrets;
mod sister;
mod sounds;
mod store;
mod streamer;
mod tokenize;
mod translate;
mod ui;
mod update;
#[cfg_attr(target_family = "wasm", path = "web/upload.rs")]
mod upload;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

#[cfg(not(target_family = "wasm"))]
fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("peepochat=info")).init();
    let _ = rt::runtime();
    let _ = config::config();
    #[cfg(windows)]
    if background::show_running() {
        return;
    }
    // Move tokens an older config.json still holds into the credential store.
    if config::config().read().accounts.list.iter().any(|a| !a.access_token.is_empty()) && secrets::supported() {
        config::save();
    }
    run(gpui_kit::application());
}

/// The browser build: wasm-bindgen calls this once the module has loaded (see webapp/).
/// The page is single-threaded, so this builds on stable Rust and needs no
/// cross-origin isolation.
#[cfg(target_family = "wasm")]
fn main() {
    gpui_kit::platform::web_init();
    // After web_init, which installs the hook that logs panics to the console.
    crash::install_panic_hook();
    let _ = config::config();
    download::start();
    // Like `gpui_kit::platform::single_threaded_web`, but Chinese, Japanese and Korean, which Inter has no letters for, are drawn with the browser's fonts.
    let platform = gpui_platform_web::WebPlatform::new_with_backend_and_font_fallback(false, gpui_platform_web::WebBackendPreference::Auto, gpui_platform_web::CanvasFontFallback::EmojiAndCjk);
    run(gpui_kit::Application::with_platform(std::rc::Rc::new(platform)));
}

/// A web page can't use the system's fonts, so the browser build brings its own
/// (Inter, Fira Mono and two Noto Sans, all under the SIL Open Font License; see assets/fonts).
#[cfg(target_family = "wasm")]
fn web_fonts(cx: &mut App) {
    let fonts = vec![
        std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/InterVariable.ttf").as_slice()),
        std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/FiraMono-Medium.ttf").as_slice()),
        // For letters Inter doesn't have. Their letters join up, so the browser can't draw them one by one like Chinese, Japanese and Korean.
        std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/NotoSansArabic-Regular.ttf").as_slice()),
        std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/NotoSansDevanagari-Regular.ttf").as_slice()),
    ];
    if let Err(err) = cx.text_system().add_fonts(fonts) {
        log::error!("could not load the bundled fonts: {err:#}");
        return;
    }
    let names = cx.text_system().all_font_names();
    log::debug!("fonts: {names:?}");
    let pick = |want: &str| names.iter().find(|n| n.starts_with(want)).cloned().unwrap_or_else(|| want.to_string());
    ui::theme::set_web_fonts(pick("Inter"), pick("Fira Mono"));
}

fn run(app: gpui_kit::Application) {
    app.with_assets(assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        #[cfg(target_family = "wasm")]
        web_fonts(cx);
        Theme::change(ThemeMode::Dark, None, cx);
        ui::theme::init();
        ui::select::init(cx);
        clock::detect();
        ui::theme::sync_kit(cx);
        images::init(cx.svg_renderer());

        let (bounds, display_id) = ui::place::main_window(cx);
        let options = WindowOptions {
            window_bounds: Some(bounds),
            display_id,
            titlebar: Some(TitlebarOptions {
                title: Some("PeepoChat".into()),
                // Centre the macOS traffic lights in our bar, whose height comes from the theme.
                traffic_light_position: Some(gpui::point(px(9.), px(9. + (ui::theme::lay().titlebar_height - 34.) / 2.))),
                ..gpui_kit::component::TitleBar::title_bar_options()
            }),
            app_owns_titlebar_drag: true,
            show: !background::started_hidden(),
            focus: !background::started_hidden(),
            window_min_size: Some(size(px(ui::place::MIN_WIDTH), px(ui::place::MIN_HEIGHT))),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| ui::Workspace::new(window, cx)))
            .detach_and_log_err(cx);
        update::start();
        changelog::start();
        cx.on_app_quit(|_| async {
            config::save();
            ui::place::save();
        })
        .detach();
        if !background::started_hidden() {
            cx.activate(true);
        }
    });
}
