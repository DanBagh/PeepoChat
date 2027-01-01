#![cfg_attr(all(not(debug_assertions), target_os = "windows"), windows_subsystem = "windows")]

mod assets;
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
mod secrets;
mod sister;
mod sounds;
mod streamer;
mod tokenize;
mod translate;
mod ui;
mod update;
mod upload;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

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

    gpui_kit::application().with_assets(assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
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
