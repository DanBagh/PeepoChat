//! Settings: a window of its own with a page per topic.

use std::collections::HashMap;

use gpui_kit::component::TitleBar;
use gpui_kit::component::Sizable;
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::{
    AnyWindowHandle, App, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Task, Window, WindowOptions, div,
    prelude::*, px,
};

use crate::auth::{self, DeviceCodePrompt};
use crate::config::{self, Settings};
use crate::emotes::wardrobe;
use crate::model::Platform;
use crate::sounds::{Alert, Sound};
use crate::ui::theme::*;
use crate::ui::theme_editor::{ThemeEditor, ThemeEditorEvent};
use crate::ui::widgets::{pill, button, icon, platform_glyph};
#[cfg(not(target_family = "wasm"))]
use crate::upload::Host;

pub enum SettingsEvent {
    AccountsChanged,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Accounts,
    Appearance,
    Chat,
    Mentions,
    Highlights,
    Ignored,
    Commands,
    Badges,
    SevenTv,
    News,
    About,
}

impl Page {
    const ALL: [Page; 11] = [Page::Accounts, Page::Appearance, Page::Chat, Page::Mentions, Page::Highlights, Page::Ignored, Page::Commands, Page::Badges, Page::SevenTv, Page::News, Page::About];

    fn label(self) -> &'static str {
        match self {
            Page::Accounts => "Accounts",
            Page::Appearance => "Appearance",
            Page::Chat => "Chat",
            Page::Mentions => "Mentions",
            Page::Highlights => "Highlights",
            Page::Ignored => "Ignored",
            Page::Commands => "Commands",
            Page::Badges => "Badges",
            Page::SevenTv => "7TV",
            Page::News => "Cosmetic news",
            Page::About => "About",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Page::Accounts => "users",
            Page::Appearance => "palette",
            Page::Chat => "message-square",
            Page::Mentions => "at-sign",
            Page::Highlights => "highlighter",
            Page::Ignored => "eye-off",
            Page::Commands => "terminal",
            Page::Badges => "badge-check",
            Page::SevenTv => "sparkles",
            Page::News => "newspaper",
            Page::About => "info",
        }
    }
}

/// What the search box finds: where it is, its name there, and other words for it.
const INDEX: &[(Page, &str, &str)] = &[
    (Page::Accounts, "Sign in", "login log out account twitch kick youtube"),
    (Page::Appearance, "Theme", "color colour dark light midnight"),
    (Page::Appearance, "Theme editor", "custom font size compact spacing"),
    (Page::Appearance, "Sidebar position", "left right top bottom tabs"),
    (Page::Appearance, "Show chats as", "names icons tabs sidebar"),
    (Page::Chat, "Timestamps", "time"),
    (Page::Chat, "Clock", "time 12 24 hour am pm"),
    (Page::Chat, "Seconds in times", "timestamps clock"),
    (Page::Chat, "Platform icons", "merged"),
    (Page::Chat, "Smooth chat", "animation scroll glide"),
    (Page::Chat, "Send the same message twice", "identical duplicate repeat filter bypass spam 30 seconds"),
    #[cfg(not(target_family = "wasm"))]
    (Page::Chat, "Pasted images and videos", "upload paste clipboard picture screenshot catbox litterbox zipline host link token"),
    (Page::Chat, "Dim older messages", "history fade grey gray recent"),
    (Page::Chat, "Polls, predictions and pins", "banner pinned"),
    (Page::Chat, "Channel point redeems", "rewards redemption"),
    (Page::Chat, "Animated emotes", "gif motion"),
    (Page::Chat, "Link previews", "embed url image"),
    (Page::Chat, "Inline audio player", "sound mp3"),
    (Page::Chat, "Translate into", "language translation"),
    (Page::Chat, "Streamer mode", "hide obs privacy"),
    (Page::Chat, "Anonymous mode", "viewer list hidden privacy"),
    (Page::Chat, "Streamer mode while OBS runs", ""),
    (Page::Chat, "Mentions", "notifications sound ping alert"),
    (Page::Chat, "Channels going live", "notifications sound alert"),
    (Page::Chat, "Sound volume", "notifications loud"),
    (Page::Chat, "Mention sound while in PeepoChat", "notifications ping"),
    (Page::Chat, "Keep running when closed", "background tray notifications"),
    #[cfg(windows)]
    (Page::Chat, "Start with Windows", "startup boot tray"),
    (Page::Mentions, "Mention words", "ping keyword name"),
    (Page::Highlights, "Highlights", "color colour keyword user badge ping"),
    (Page::Ignored, "Ignored chatters", "block mute hide user"),
    (Page::Ignored, "Ignored phrases", "block mute hide word filter"),
    (Page::Ignored, "Never highlighted", "bot quiet"),
    (Page::Ignored, "Blur instead of hiding", "ignored"),
    (Page::Ignored, "Blurred emotes", "hide"),
    (Page::Commands, "Commands", "custom shortcut slash macro"),
    (Page::Badges, "Badges from other apps", "badgehq chatterino"),
    (Page::SevenTv, "Name paints", "7tv color colour cosmetics"),
    (Page::SevenTv, "Live emote updates", "7tv"),
    (Page::SevenTv, "Emote sets", "7tv add remove emotes token"),
    (Page::News, "Cosmetic news", "paint badge emote new"),
    (Page::About, "Preview updates", "beta version"),
    (Page::About, "Check for updates", "version"),
    (Page::About, "What's new", "changelog changes version"),
];

/// Settings with every word of `query` in their name, page or other words. Names come first.
fn find(query: &str) -> Vec<(Page, &'static str)> {
    let query = query.trim().to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<_> = INDEX
        .iter()
        .filter(|(page, name, more)| {
            let all = format!("{} {name} {more}", page.label()).to_lowercase();
            words.iter().all(|w| all.contains(w))
        })
        .map(|(page, name, _)| (*page, *name))
        .collect();
    out.sort_by_key(|(_, name)| !name.to_lowercase().contains(&query));
    out
}

thread_local! {
    /// The setting picked in the search, marked on its page.
    static FOUND: std::cell::RefCell<Option<(&'static str, gpui_kit::ScrollAnchor)>> = const { std::cell::RefCell::new(None) };
}

/// Mark the setting picked in the search.
fn mark_found(row: gpui_kit::Stateful<gpui_kit::Div>, label: &str) -> gpui_kit::Stateful<gpui_kit::Div> {
    match FOUND.with_borrow(|f| f.as_ref().filter(|f| f.0 == label).map(|f| f.1.clone())) {
        Some(anchor) => row.bg(c(pal().accent_soft)).rounded(px(8.)).anchor_scroll(Some(anchor)),
        None => row,
    }
}

/// Open the settings window (or bring it forward) on `page`.
pub fn open_window(page: Page, login: Option<Platform>, cx: &mut App) -> Task<anyhow::Result<(AnyWindowHandle, Entity<SettingsPanel>)>> {
    let (bounds, display_id) = crate::ui::place::centered(gpui_kit::size(px(920.), px(680.)), cx);
    let options = WindowOptions {
        window_bounds: Some(bounds),
        display_id,
        window_min_size: Some(gpui_kit::size(px(640.), px(420.))),
        titlebar: Some(gpui_kit::TitlebarOptions { title: Some("Settings - PeepoChat".into()), ..TitleBar::title_bar_options() }),
        ..TitleBar::window_options()
    };
    gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| SettingsPanel::new(page, login, window, cx)))
}

pub struct SettingsPanel {
    page: Page,
    search: Entity<InputState>,
    scroll: gpui_kit::ScrollHandle,
    /// Shared mention words, comma separated.
    mention_words: Entity<InputState>,
    /// Each account's own mention words, by (platform, user id).
    account_words: HashMap<(Platform, String), Entity<InputState>>,
    /// Result of the last theme action, shown under the theme list.
    theme_note: Option<(bool, String)>,
    /// A file that couldn't be used as a sound.
    sound_error: Option<(Alert, &'static str)>,
    /// Custom theme whose delete button was pressed once (press again to delete).
    confirm_delete: Option<String>,
    editor: Option<(Entity<ThemeEditor>, Subscription)>,
    login_state: Option<(Platform, LoginState)>,
    /// One pattern box per highlight rule (rebuilt when rules are added or removed).
    hl_inputs: Vec<Entity<InputState>>,
    /// One "only in these chats" box per highlight rule.
    hl_channels: Vec<Entity<InputState>>,
    /// The picker for a colour of your own, per highlight rule.
    hl_colors: Vec<Entity<ColorPickerState>>,
    hl_subs: Vec<Subscription>,
    /// The trigger and text boxes of each command (rebuilt when some are added or removed).
    cmd_inputs: Vec<(Entity<InputState>, Entity<InputState>)>,
    cmd_subs: Vec<Subscription>,
    ignored_users: Entity<InputState>,
    ignored_phrases: Entity<InputState>,
    quiet_users: Entity<InputState>,
    /// Your own upload host: address, form field and where the link is. Then where your Zipline is.
    #[cfg(not(target_family = "wasm"))]
    upload_host: [Entity<InputState>; 4],
    #[cfg(not(target_family = "wasm"))]
    upload_note: Option<String>,
    _subs: Vec<Subscription>,
    _task: Option<Task<()>>,
    /// Result of the last "Check for updates" press.
    update_note: Option<String>,
    checking: bool,
    /// Connecting 7TV: under way, or why it failed.
    seventv_note: Option<String>,
    /// Your own 7TV and BadgeHQ looks: what you own, or why it couldn't be read. None until asked.
    looks: Option<Result<wardrobe::SevenTv, String>>,
    own_badges: Option<Result<wardrobe::BadgeHq, String>>,
    /// Reading or changing those.
    looks_task: Option<Task<()>>,
    own_badges_task: Option<Task<()>>,
    /// Reading the cosmetic news.
    news_task: Option<Task<()>>,
    update_task: Option<Task<()>>,
}

enum LoginState {
    Waiting,
    Code(DeviceCodePrompt),
    Error(String),
}

impl EventEmitter<SettingsEvent> for SettingsPanel {}

fn split_words(s: &str) -> Vec<String> {
    s.split(',').map(|w| w.trim().trim_start_matches('@').to_string()).filter(|w| !w.is_empty()).collect()
}

impl SettingsPanel {
    pub fn new(page: Page, login: Option<Platform>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subs = Vec::new();
        let words = config::config().read().settings.mention_words.join(", ");
        let mention_words = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. dan, danny").default_value(words));
        subs.push(cx.subscribe(&mention_words, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Blur | InputEvent::PressEnter { .. } | InputEvent::Change) {
                this.save_inputs(cx);
            }
        }));
        let (users, phrases, quiet) = {
            let s = &config::config().read().settings;
            (s.ignored_users.join(", "), s.ignored_phrases.join(", "), s.quiet_users.join(", "))
        };
        let ignored_users = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. nightbot, streamelements").default_value(users));
        let ignored_phrases = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. spoiler, !gamble").default_value(phrases));
        let quiet_users = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. nightbot, streamelements").default_value(quiet));
        #[cfg(not(target_family = "wasm"))]
        let to = config::config().read().settings.uploads.clone();
        #[cfg(not(target_family = "wasm"))]
        let upload_host = [("https://example.com/upload", to.url), ("file", to.field), ("{data.link}", to.link), ("zipline.example.com", to.zipline)].map(|(hint, value)| cx.new(|cx| InputState::new(window, cx).placeholder(hint).default_value(value)));
        #[cfg(not(target_family = "wasm"))]
        let own_host = &upload_host;
        #[cfg(target_family = "wasm")]
        let own_host: [&Entity<InputState>; 0] = [];
        for input in [&ignored_users, &ignored_phrases, &quiet_users].into_iter().chain(own_host) {
            subs.push(cx.subscribe(input, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Blur | InputEvent::PressEnter { .. } | InputEvent::Change) {
                    this.save_inputs(cx);
                }
            }));
        }
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        subs.push(cx.subscribe_in(&search, window, |this, input, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => {
                if let Some(&(page, name)) = find(&input.read(cx).value()).first() {
                    this.show_found(page, name, window, cx);
                }
            }
            _ => {}
        }));
        FOUND.set(None);
        let mut this = Self {
            page,
            search,
            scroll: Default::default(),
            mention_words,
            account_words: HashMap::new(),
            theme_note: None,
            sound_error: None,
            confirm_delete: None,
            editor: None,
            login_state: None,
            hl_inputs: Vec::new(),
            hl_channels: Vec::new(),
            hl_colors: Vec::new(),
            hl_subs: Vec::new(),
            cmd_inputs: Vec::new(),
            cmd_subs: Vec::new(),
            ignored_users,
            ignored_phrases,
            quiet_users,
            #[cfg(not(target_family = "wasm"))]
            upload_host,
            #[cfg(not(target_family = "wasm"))]
            upload_note: None,
            _subs: subs,
            _task: None,
            update_note: None,
            checking: false,
            seventv_note: None,
            looks: None,
            own_badges: None,
            looks_task: None,
            own_badges_task: None,
            news_task: None,
            update_task: None,
        };
        if let Some(p) = login {
            this.login(p, cx);
        }
        this
    }

    /// Open the page a found setting is on, scrolled to it.
    fn show_found(&mut self, page: Page, name: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |i, cx| i.set_value("", window, cx));
        self.set_page(page, cx);
        FOUND.set(Some((name, gpui_kit::ScrollAnchor::for_handle(self.scroll.clone()))));
        // Once the page has been drawn, it's known where the setting is.
        window.on_next_frame(move |window, cx| {
            if let Some(anchor) = FOUND.with_borrow(|f| f.as_ref().filter(|f| f.0 == name).map(|f| f.1.clone())) {
                anchor.scroll_to(window, cx);
                window.refresh();
            }
        });
    }

    pub fn set_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.save_inputs(cx);
        FOUND.set(None);
        if self.page != page {
            self.scroll.set_offset(Default::default());
        }
        self.page = page;
        cx.notify();
    }

    fn save_inputs(&self, cx: &mut Context<Self>) {
        let words = split_words(&self.mention_words.read(cx).value());
        let per_account: Vec<((Platform, String), Vec<String>)> = self.account_words.iter().map(|(k, i)| (k.clone(), split_words(&i.read(cx).value()))).collect();
        let ignored_users = split_words(&self.ignored_users.read(cx).value());
        let quiet_users = split_words(&self.quiet_users.read(cx).value());
        #[cfg(not(target_family = "wasm"))]
        let upload_host = self.upload_host.each_ref().map(|i| i.read(cx).value().trim().to_string());
        let ignored_phrases: Vec<String> = self.ignored_phrases.read(cx).value().split(',').map(|w| w.trim().to_string()).filter(|w| !w.is_empty()).collect();
        {
            let mut cfg = config::config().write();
            cfg.settings.mention_words = words;
            #[cfg(not(target_family = "wasm"))]
            {
                [cfg.settings.uploads.url, cfg.settings.uploads.field, cfg.settings.uploads.link, cfg.settings.uploads.zipline] = upload_host;
            }
            if cfg.settings.ignored_users != ignored_users || cfg.settings.ignored_phrases != ignored_phrases || cfg.settings.quiet_users != quiet_users {
                cfg.settings.quiet_users = quiet_users;
                cfg.settings.ignored_users = ignored_users;
                cfg.settings.ignored_phrases = ignored_phrases;
                crate::highlights::changed();
            }
            for ((platform, id), words) in per_account {
                if let Some(a) = cfg.accounts.list.iter_mut().find(|a| a.platform == platform && a.user_id == id) {
                    a.mention_words = words;
                }
            }
        }
        config::save();
    }

    pub fn login(&mut self, platform: Platform, cx: &mut Context<Self>) {
        self.save_inputs(cx);
        self.page = Page::Accounts;
        self.login_state = Some((platform, LoginState::Waiting));
        cx.notify();
        let (prompt_tx, mut prompt_rx) = futures::channel::mpsc::unbounded::<DeviceCodePrompt>();
        self._task = Some(cx.spawn(async move |this, cx| {
            let login = crate::rt::spawn(async move {
                auth::login(platform, Box::new(move |p| {
                    let _ = prompt_tx.unbounded_send(p);
                }))
                .await
            });
            // Show the device code as soon as it arrives.
            let prompt_watch = {
                let this = this.clone();
                let mut cx2 = cx.clone();
                async move {
                    use futures::StreamExt;
                    while let Some(p) = prompt_rx.next().await {
                        let _ = this.update(&mut cx2, |this, cx| {
                            this.login_state = Some((platform, LoginState::Code(p)));
                            cx.notify();
                        });
                    }
                }
            };
            let (res, _) = futures::join!(login, prompt_watch);
            let res = res.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match res {
                    Ok(account) => {
                        auth::store(account);
                        this.login_state = None;
                        cx.emit(SettingsEvent::AccountsChanged);
                    }
                    Err(err) => this.login_state = Some((platform, LoginState::Error(format!("{err:#}")))),
                }
                cx.notify();
            });
        }));
    }

    fn logout(&mut self, platform: Platform, user_id: &str, cx: &mut Context<Self>) {
        self.save_inputs(cx);
        self.account_words.remove(&(platform, user_id.to_string()));
        if platform == Platform::Twitch {
            crate::points::disconnect(user_id);
        }
        config::config().write().accounts.remove(platform, user_id);
        config::save();
        cx.emit(SettingsEvent::AccountsChanged);
        cx.notify();
    }

    fn toggle(label: &'static str, desc: &'static str, value: bool, set: fn(&mut Settings, bool), cx: &mut Context<Self>) -> impl IntoElement {
        // Its text lines up with the page's edge; only the hover colour goes past it.
        mark_found(Self::switch(label, desc, value, set, cx), label).mx_neg_3()
    }

    fn switch(label: &'static str, desc: &'static str, value: bool, set: fn(&mut Settings, bool), cx: &mut Context<Self>) -> gpui_kit::Stateful<gpui_kit::Div> {
        let p = pal();
        div()
            .id(SharedString::from(label))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px_3()
            .py_2p5()
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|s| s.bg(c(p.hover)))
            .on_click(cx.listener(move |_, _, _, cx| {
                set(&mut config::config().write().settings, !value);
                config::save();
                cx.refresh_windows();
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(px(13.)).text_color(c(p.text)).child(label))
                    .when(!desc.is_empty(), |d| d.child(div().text_size(px(11.5)).text_color(c(p.muted)).child(desc))),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(34.))
                    .h(px(20.))
                    .rounded_full()
                    .p(px(2.))
                    .bg(if value { c(p.accent) } else { c(p.elevated_2) })
                    .flex()
                    .when(value, |d| d.justify_end())
                    .child(div().size(px(16.)).rounded_full().bg(c(0xFFFFFFFF))),
            )
    }

    /// A setting with a few named options, shown as pills.
    #[allow(clippy::too_many_arguments)]
    fn choice<T: Copy + PartialEq + 'static>(
        id: &'static str,
        label: &'static str,
        desc: &'static str,
        options: Vec<(T, &'static str)>,
        current: T,
        set: fn(&mut Settings, T),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = pal();
        let pills = options.into_iter().enumerate().map(|(i, (value, name))| {
            crate::ui::widgets::pill((id, i), name, value == current).on_click(cx.listener(move |_, _, _, cx| {
                set(&mut config::config().write().settings, value);
                config::save();
                cx.refresh_windows();
            }))
        });
        mark_found(div().id(label), label)
            .flex()
            .flex_col()
            .gap(px(8.))
            .mx_neg_3()
            .px_3()
            .py_2p5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(px(13.)).text_color(c(p.text)).child(label))
                    .when(!desc.is_empty(), |d| d.child(div().text_size(px(11.5)).text_color(c(p.muted)).child(desc))),
            )
            .child(div().flex().flex_wrap().gap(px(6.)).children(pills))
    }

    fn set_theme(&mut self, name: String, cx: &mut Context<Self>) {
        crate::ui::theme::apply(&name);
        config::save();
        crate::ui::theme::sync_kit(cx);
        cx.refresh_windows();
    }

    fn open_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = cx.new(|cx| ThemeEditor::new(window, cx));
        let sub = cx.subscribe(&editor, |this, _, ev: &ThemeEditorEvent, cx| match ev {
            ThemeEditorEvent::Done => {
                this.editor = None;
                cx.notify();
            }
        });
        self.editor = Some((editor, sub));
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Pages
    // -----------------------------------------------------------------------

    fn page_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal();
        let accounts: Vec<config::Account> = config::config().read().accounts.list.clone();
        let mut list = div().flex().flex_col().gap_2();
        if accounts.is_empty() {
            list = list.child(card().text_size(px(12.5)).text_color(c(p.muted)).child("Not signed in. Chats are read-only."));
        }
        if crate::platforms::eventsub::missing_scopes() && config::account(Platform::Twitch).is_some() {
            list = list.child(
                card()
                    .flex()
                    .items_center()
                    .gap_3()
                    .border_color(c(p.accent))
                    .child(platform_glyph(Platform::Twitch, 18.))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child("Sign in to Twitch again"))
                            .child(div().text_size(px(12.)).text_color(c(p.muted)).child("Newer features need more permissions.")),
                    )
                    .child(button("twitch-rescope", "Sign in again", true).on_click(cx.listener(|this, _, _, cx| this.login(Platform::Twitch, cx)))),
            );
        }
        for a in accounts {
            let key = (a.platform, a.user_id.clone());
            let words = self
                .account_words
                .entry(key.clone())
                .or_insert_with(|| cx.new(|cx| InputState::new(window, cx).placeholder("Nicknames, comma separated").default_value(a.mention_words.join(", "))))
                .clone();
            let active = config::is_active(&a);
            let several = config::config().read().accounts.list.iter().filter(|x| x.platform == a.platform).count() > 1;
            let (platform, uid, uid2) = (a.platform, a.user_id.clone(), a.user_id.clone());
            let avatar = match &a.avatar_url {
                Some(url) => crate::images::remote_image(url.clone(), 36., 36., 18.).into_any_element(),
                None => div().size(px(36.)).rounded_full().bg(c(p.elevated_2)).flex().items_center().justify_center().child(icon("user", 18., p.muted)).into_any_element(),
            };
            list = list.child(
                card()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(div().relative().flex_none().child(avatar).child(div().absolute().right(px(-3.)).bottom(px(-3.)).p(px(2.)).rounded_full().bg(c(p.elevated)).child(platform_glyph(a.platform, 13.))))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(div().flex().items_center().gap_2().child(div().font_weight(FontWeight::SEMIBOLD).text_size(px(13.5)).child(a.display_name.clone())).when(active && several, |d| {
                                        d.child(div().px_1p5().rounded(px(4.)).bg(c(p.accent_soft)).text_color(c(p.accent)).text_size(px(10.5)).child("CHATTING AS"))
                                    }))
                                    .child(div().text_size(px(11.5)).text_color(c(p.muted)).child(format!("{} · @{}", a.platform.label(), a.login.trim_start_matches('@')))),
                            )
                            .when(!active, |d| {
                                d.child(button(SharedString::from(format!("use-{}-{}", platform.label(), uid)), "Chat as this account", false).on_click(cx.listener(move |_, _, _, cx| {
                                    config::config().write().accounts.set_active(platform, &uid);
                                    config::save();
                                    cx.emit(SettingsEvent::AccountsChanged);
                                    cx.notify();
                                })))
                            })
                            .child(button(SharedString::from(format!("logout-{}-{}", platform.label(), uid2)), "Sign out", false).on_click(cx.listener(move |this, _, _, cx| this.logout(platform, &uid2, cx)))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .pl(px(48.))
                            .child(div().flex_none().w(px(110.)).text_size(px(12.)).text_color(c(p.text_dim)).child("Mention words"))
                            .child(div().flex_1().child(Input::new(&words))),
                    ),
            );
        }
        let mut add = div().flex().flex_wrap().gap_2();
        // YouTube sign-in isn't offered in the browser yet (it needs Google's
        // quota increase and a privacy policy first).
        let platforms: &[Platform] =
            if cfg!(target_family = "wasm") { &[Platform::Twitch, Platform::Kick] } else { &[Platform::Twitch, Platform::Kick, Platform::YouTube] };
        for &platform in platforms {
            add = add.child(
                div()
                    .id(SharedString::from(format!("add-{}", platform.label())))
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(34.))
                    .px_3()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(c(p.border))
                    .bg(c(p.elevated))
                    .cursor_pointer()
                    .hover(|s| s.bg(c(p.elevated_2)))
                    .on_click(cx.listener(move |this, _, _, cx| this.login(platform, cx)))
                    .child(platform_glyph(platform, 15.))
                    .child(format!("Sign in with {}", platform.label())),
            );
        }
        let status = self.login_state.as_ref().map(|(platform, state)| {
            let body = match state {
                LoginState::Waiting => div().text_color(c(p.muted)).child("Waiting for the browser…"),
                LoginState::Code(prompt) => div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_color(c(p.text_dim))
                    // The browser page already has the code filled in, so only a hint is shown
                    // here: safe to have on stream, still enough to check it's the same login.
                    .child("Approve PeepoChat in the browser window that just opened.")
                    .child(div().text_color(c(p.muted)).child({
                        let tail: String = prompt.user_code.chars().rev().take(2).collect::<Vec<_>>().into_iter().rev().collect();
                        format!("The code there should end in {tail}.")
                    }))
                    .child({
                        let url = prompt.verification_uri.clone();
                        div()
                            .id("reopen-login")
                            .text_color(c(p.accent))
                            .cursor_pointer()
                            .hover(|s| s.underline())
                            .on_click(move |_, _, _| {
                                crate::rt::open_url(&url);
                            })
                            .child("Open it again")
                    }),
                LoginState::Error(e) => div().text_color(c(p.danger)).child(e.clone()),
            };
            card().flex().items_start().gap_2().text_size(px(12.5)).child(platform_glyph(*platform, 15.)).child(body)
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(page_title("Accounts", ""))
            .child(list)
            .child(section("Add an account"))
            .child(add)
            .children(status)
            .child(note("Mention words here only count on that account's platform."))
    }

    fn page_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        use crate::ui::theme;
        if let Some((editor, _)) = &self.editor {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .gap_3()
                .child(page_title("Theme editor", ""))
                .child(div().flex_1().min_h_0().child(editor.clone()))
                .into_any_element();
        }
        let p = pal();
        let current = config::config().read().settings.theme.clone();
        let mut rows = div().grid().grid_cols(2).gap_2();
        for (i, entry) in theme::list().into_iter().enumerate() {
            let selected = entry.name == current;
            let preview = theme::parse(&format!("{{\"base\":{:?}}}", entry.name)).ok();
            let swatches: Vec<u32> = match (&entry.path, preview) {
                _ if entry.name == theme::SYSTEM_THEME => vec![0x0F1013FF, 0x33F594FF, 0xFAFAFBFF, 0x01B85DFF],
                (None, Some(t)) => vec![t.colors.bg, t.colors.panel, t.colors.accent, t.colors.text],
                _ => entry
                    .path
                    .as_ref()
                    .and_then(|path| theme::files::read(path).ok())
                    .and_then(|json| theme::parse(&json).ok())
                    .map(|t| vec![t.colors.bg, t.colors.panel, t.colors.accent, t.colors.text])
                    .unwrap_or_default(),
            };
            let name = entry.name.clone();
            let sub = match (entry.author.is_empty(), entry.description.is_empty()) {
                (false, false) => format!("{} · by {}", entry.description, entry.author),
                (true, false) => entry.description.clone(),
                (false, true) => format!("by {}", entry.author),
                (true, true) => if entry.path.is_some() { "Custom theme".into() } else { String::new() },
            };
            rows = rows.child(
                div()
                    .id(("theme", i))
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .px_2p5()
                    .py_2()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if selected { c(p.accent) } else { c(p.border_soft) })
                    .when(selected, |d| d.bg(c(p.accent_soft)))
                    .cursor_pointer()
                    .hover(|s| s.bg(c(p.hover)))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_theme(name.clone(), cx)))
                    .child(div().flex().flex_none().rounded(px(4.)).overflow_hidden().border_1().border_color(c(p.border)).children(swatches.into_iter().map(|col| div().w(px(12.)).h(px(24.)).bg(c(col)))))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_size(px(13.)).text_color(c(p.text)).child(entry.name.clone()))
                            .when(!sub.is_empty(), |d| d.child(div().truncate().text_size(px(11.)).text_color(c(p.muted)).child(sub))),
                    )
                    .when(selected, |d| d.child(icon("check", 15., p.accent)))
                    .when_some(entry.path.clone(), |d, path| {
                        // Custom themes (files in the themes folder) can be deleted: first press asks, second deletes.
                        let confirming = self.confirm_delete.as_deref() == Some(entry.name.as_str());
                        let (tname, tname2) = (entry.name.clone(), entry.name.clone());
                        d.on_mouse_down(gpui_kit::MouseButton::Right, cx.listener(move |this, _, _, cx| {
                            this.confirm_delete = Some(tname2.clone());
                            cx.notify();
                        }))
                        .child(
                            div()
                                .id(("theme-del", i))
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_1()
                                .px_1p5()
                                .h(px(24.))
                                .rounded(px(5.))
                                .text_size(px(11.5))
                                .text_color(c(p.danger))
                                .when(confirming, |d| d.bg(c(p.danger)).text_color(c(p.on_accent)))
                                .when(!confirming, |d| d.hover(|s| s.bg(c(p.hover))))
                                .tooltip(|_, cx| crate::ui::widgets::TooltipView::build(crate::ui::widgets::TooltipContent::Text("Delete".into()), cx))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if this.confirm_delete.as_deref() != Some(tname.as_str()) {
                                        this.confirm_delete = Some(tname.clone());
                                    } else {
                                        this.confirm_delete = None;
                                        this.delete_theme(&tname, &path, cx);
                                    }
                                    cx.notify();
                                }))
                                .child(icon("trash", 13., if confirming { p.on_accent } else { p.danger }))
                                .when(confirming, |d| d.child("Delete?")),
                        )
                    }),
            );
        }
        let theme_note = self.theme_note.clone();
        let _ = window;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(page_title("Appearance", ""))
            .child(rows)
            .child(Self::choice(
                "sidebar-side",
                "Sidebar position",
                "",
                config::SidebarSide::ALL.iter().map(|s| (*s, s.label())).collect(),
                config::config().read().settings.sidebar_side,
                |s, v| s.sidebar_side = v,
                cx,
            ))
            .child(Self::choice("sidebar-names", "Show chats as", "", vec![(false, "Icons"), (true, "Names")], config::config().read().settings.sidebar_names, |s, v| s.sidebar_names = v, cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button("theme-edit", "Open theme editor", true).on_click(cx.listener(|this, _, window, cx| this.open_editor(window, cx))))
                    .child(button("theme-copy", "Copy to share", false).on_click(cx.listener(|this, _, _, cx| {
                        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(theme::export_current()));
                        this.theme_note = Some((true, "Theme copied.".into()));
                        cx.notify();
                    })))
                    .child(button("theme-paste", "Paste theme", false).on_click(cx.listener(|_, _, _, cx| {
                        // Asked for right away, while the click still counts: browsers
                        // only hand over the clipboard during the user's own input.
                        let read = cx.read_from_clipboard_async();
                        cx.spawn(async move |this, cx| {
                            let text = match read.await {
                                Ok(item) => item.and_then(|c| c.text()).unwrap_or_default(),
                                Err(e) => {
                                    let _ = this.update(cx, |this, cx| {
                                        this.theme_note = Some((false, format!("Couldn't read the clipboard: {e}")));
                                        cx.notify();
                                    });
                                    return;
                                }
                            };
                            let _ = this.update(cx, |this, cx| {
                                this.theme_note = Some(match theme::import(&text) {
                                    Ok(name) => (true, format!("Imported and switched to {name}.")),
                                    Err(e) => (false, format!("The clipboard does not hold a valid theme: {e}")),
                                });
                                config::save();
                                theme::sync_kit(cx);
                                cx.refresh_windows();
                            });
                        })
                        .detach();
                    })))
                    // The browser keeps themes in its own storage: there is no folder to open.
                    .when(!cfg!(target_family = "wasm"), |d| {
                        d.child(button("theme-folder", "Open themes folder", false).on_click(|_, _, _| {
                            let dir = crate::ui::theme::themes_dir();
                            let _ = std::fs::create_dir_all(&dir);
                            crate::rt::open_path(&dir);
                        }))
                    }),
            )
            .when_some(theme_note, |d, (ok, text)| d.child(div().text_size(px(12.)).text_color(if ok { c(p.muted) } else { c(p.danger) }).child(text)))
            .child(note(if WEB { "Custom themes stay in this browser. Copy one to use it elsewhere." } else { "Themes are JSON files. Edits to one show up live." }))
            .into_any_element()
    }

    /// Delete a custom theme's file; if it was in use, switch to the System theme.
    fn delete_theme(&mut self, name: &str, path: &std::path::Path, cx: &mut Context<Self>) {
        match crate::ui::theme::files::remove(path) {
            Ok(()) => {
                self.theme_note = Some((true, format!("Deleted {name}.")));
                if config::config().read().settings.theme == name {
                    self.set_theme(crate::ui::theme::SYSTEM_THEME.to_string(), cx);
                }
            }
            Err(e) => self.theme_note = Some((false, format!("Could not delete {name}: {e}"))),
        }
        cx.notify();
    }

    /// Settings that match the search.
    fn page_found(&mut self, query: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal();
        let found = find(query);
        div()
            .flex()
            .flex_col()
            .gap_1()
            .when(found.is_empty(), |d| d.child(div().px_3().py_2().text_size(px(13.)).text_color(c(p.muted)).child("No matches")))
            .children(found.into_iter().enumerate().map(|(i, (page, name))| {
                div()
                    .id(("found", i))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2p5()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .hover(|s| s.bg(c(p.hover)))
                    .on_click(cx.listener(move |this, _, window, cx| this.show_found(page, name, window, cx)))
                    .child(icon(page.icon(), 15., p.muted))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).child(name))
                    .child(div().flex_none().text_size(px(11.5)).text_color(c(p.muted)).child(page.label()))
            }))
    }

    fn page_chat(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = config::config().read().settings.clone();
        let own_sound = (s.mention_notifications && Alert::Mention.sound(&s).ours()) || (s.live_notifications && Alert::Live.sound(&s).ours());
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(page_title("Chat", ""))
            .child(Self::toggle("Timestamps", "", s.show_timestamps, |s, v| s.show_timestamps = v, cx))
            .child(Self::choice(
                "clock",
                "Clock",
                "",
                crate::clock::Clock::ALL.iter().map(|c| (*c, c.label())).collect(),
                s.clock,
                |s, v| s.clock = v,
                cx,
            ))
            .child(Self::toggle("Seconds in times", "", s.clock_seconds, |s, v| s.clock_seconds = v, cx))
            .child(Self::toggle("Platform icons", "In merged chats", s.show_platform_icons, |s, v| s.show_platform_icons = v, cx))
            .child(Self::toggle("Smooth chat", "New messages glide in", s.smooth_chat, |s, v| s.smooth_chat = v, cx))
            .child(Self::toggle("Dim older messages", "From before you opened the chat", s.dim_history, |s, v| s.dim_history = v, cx))
            .child(Self::toggle("Polls, predictions and pins", "", s.chat_banners, |s, v| s.chat_banners = v, cx))
            .child(Self::toggle("Channel point redeems", "", s.show_redeems, |s, v| s.show_redeems = v, cx))
            .child(Self::toggle("Animated emotes", "", s.animate_emotes, |s, v| s.animate_emotes = v, cx))
            .child(Self::toggle("Link previews", "Contacts the linked site", s.link_previews, |s, v| s.link_previews = v, cx))
            .child(Self::toggle("Inline audio player", "For .mp3, .ogg and .wav links", s.inline_audio, |s, v| s.inline_audio = v, cx))
            .child(Self::choice(
                "translate",
                "Translate into",
                "Right-click a message, or a chat's header for the whole chat",
                crate::translate::LANGUAGES.to_vec(),
                crate::translate::LANGUAGES.iter().map(|l| l.0).find(|l| *l == s.translate_to).unwrap_or("en"),
                |s, v| s.translate_to = v.into(),
                cx,
            ))
            .child(Self::toggle("Streamer mode", "Hides link previews, stream images and notifications", s.streamer_mode, |s, v| s.streamer_mode = v, cx))
            .child(Self::toggle("Send the same message twice", "Twitch blocks repeats within 30 seconds", s.allow_repeats, |s, v| s.allow_repeats = v, cx))
            .map(|d| self.upload_rows(d, &s, cx))
            .child(Self::toggle("Anonymous mode", "Keeps you out of the viewer list on Twitch", s.anonymous_mode, |s, v| s.anonymous_mode = v, cx))
            // A web page can't see other programs.
            .when(!WEB, |d| d.child(Self::toggle("Streamer mode while OBS runs", "", s.streamer_mode_obs, |s, v| s.streamer_mode_obs = v, cx)))
            .child(section(if WEB { "Sounds" } else { "Notifications" }))
            .child(Self::toggle("Mentions", "Highlights have their own bell", s.mention_notifications, |s, v| s.mention_notifications = v, cx))
            .when(s.mention_notifications, |d| d.child(self.sound_row(Alert::Mention, cx)))
            .child(Self::toggle("Channels going live", "Right-click a chat to leave it out", s.live_notifications, |s, v| s.live_notifications = v, cx))
            .when(s.live_notifications, |d| d.child(self.sound_row(Alert::Live, cx)))
            .when(own_sound, |d| d.child(Self::choice("sound-volume", "Sound volume", "", vec![(25, "25%"), (50, "50%"), (75, "75%"), (100, "100%")], s.sound_volume, |s, v| s.sound_volume = v, cx)))
            .when(s.mention_notifications && Alert::Mention.sound(&s).ours(), |d| d.child(Self::toggle("Mention sound while in PeepoChat", "", s.sound_in_front, |s, v| s.sound_in_front = v, cx)))
            .when(crate::background::supported(), |d| d.child(Self::toggle("Keep running when closed", "So notifications still come", s.run_in_background, |s, v| {
                s.run_in_background = v;
                #[cfg(windows)]
                if !v {
                    crate::background::set_start_with_system(false);
                }
            }, cx)))
            .children(self.start_with_windows(s.run_in_background, cx))
    }

    /// Which sound an alert makes. Choosing one plays it.
    fn sound_row(&self, alert: Alert, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal();
        let (current, file) = {
            let cfg = config::config().read();
            (alert.sound(&cfg.settings), alert.file(&cfg.settings).to_string())
        };
        let id = if alert == Alert::Mention { "mention-sound" } else { "live-sound" };
        let error = self.sound_error.filter(|(a, _)| *a == alert).map(|(_, e)| e);
        let pills = Sound::ALL.iter().enumerate().map(|(i, &(sound, name))| {
            let name = match std::path::Path::new(&file).file_name() {
                Some(f) if sound == Sound::File && current == Sound::File => f.to_string_lossy().into_owned(),
                _ => name.to_string(),
            };
            crate::ui::widgets::pill((id, i), name, sound == current).on_click(cx.listener(move |this, _, _, cx| {
                this.sound_error = None;
                if sound == Sound::File { this.pick_sound(alert, cx) } else { Self::set_sound(alert, sound, None, cx) }
            }))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pt_1()
            .pb_2()
            .child(div().flex().flex_wrap().items_center().gap_1p5().child(icon("volume-2", 14., p.muted)).children(pills))
            .children(error.map(|e| div().text_size(px(11.5)).text_color(c(p.danger)).child(e)))
    }

    fn set_sound(alert: Alert, sound: Sound, file: Option<String>, cx: &mut Context<Self>) {
        {
            let s = &mut config::config().write().settings;
            let (kept, path) = match alert {
                Alert::Mention => (&mut s.mention_sound, &mut s.mention_sound_file),
                Alert::Live => (&mut s.live_sound, &mut s.live_sound_file),
            };
            *kept = sound;
            if let Some(file) = file {
                *path = file;
            }
        }
        config::save();
        crate::sounds::play(alert);
        cx.refresh_windows();
    }

    #[cfg(target_family = "wasm")]
    fn pick_sound(&mut self, _: Alert, _: &mut Context<Self>) {}

    #[cfg(not(target_family = "wasm"))]
    fn pick_sound(&mut self, alert: Alert, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(gpui_kit::PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let Some(file) = paths.first().map(|p| p.to_string_lossy().into_owned()) else { return };
            let path = file.clone();
            let ok = cx.background_executor().spawn(async move { crate::sounds::check(&path) }).await;
            let _ = this.update(cx, |this, cx| {
                match ok {
                    Ok(()) => Self::set_sound(alert, Sound::File, Some(file), cx),
                    Err(err) => {
                        log::info!("sound {file}: {err:#}");
                        this.sound_error = Some((alert, "Can't play that file"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(windows)]
    fn start_with_windows(&self, shown: bool, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        shown.then(|| Self::toggle("Start with Windows", "Hidden, in the tray", crate::background::starts_with_system(), |_, v| crate::background::set_start_with_system(v), cx))
    }

    #[cfg(not(windows))]
    fn start_with_windows(&self, _: bool, _: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        None
    }

    fn page_mentions(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let scoped = config::config().read().settings.highlights.iter().filter(|r| r.mention && !r.channels.is_empty()).count();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(page_title(
                "Mentions",
                "",
            ))
            .child(
                card()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(div().text_size(px(13.)).child("Mention words for every chat"))
                    .child(div().text_size(px(12.)).text_color(c(pal().muted)).child("Separated by commas"))
                    .child(Input::new(&self.mention_words)),
            )
            .child(note("Your own names already count, each on its own platform."))
            .child(
                card()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(div().text_size(px(13.)).child("Words for some chats only"))
                            .child(div().text_size(px(12.)).text_color(c(pal().muted)).child(match scoped {
                                0 => "Highlights with Mention on and a list of chats".to_string(),
                                1 => "1 highlight".to_string(),
                                n => format!("{n} highlights"),
                            })),
                    )
                    .child(div().flex_none().child(button("mention-scoped-add", "Add one", false).on_click(cx.listener(|this, _, _, cx| {
                        config::config().write().settings.highlights.push(crate::highlights::HighlightRule { mention: true, color: None, ..Default::default() });
                        config::save();
                        crate::highlights::changed();
                        this.hl_inputs.clear();
                        this.set_page(Page::Highlights, cx);
                    })))),
            )
    }

    /// Change highlight rule `ix` and apply it everywhere.
    fn edit_rule(ix: usize, f: impl FnOnce(&mut crate::highlights::HighlightRule), cx: &mut App) {
        if let Some(r) = config::config().write().settings.highlights.get_mut(ix) {
            f(r);
        }
        config::save();
        crate::highlights::changed();
        cx.refresh_windows();
    }

    fn page_highlights(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::highlights::{COLORS, HighlightRule, Kind};
        let p = pal();
        let rules = config::config().read().settings.highlights.clone();
        if self.hl_inputs.len() != rules.len() {
            self.hl_subs.clear();
            self.hl_colors = rules
                .iter()
                .enumerate()
                .map(|(ix, r)| {
                    let start = r.color.as_deref().and_then(crate::ui::theme::hex::parse).unwrap_or(p.mention_bar);
                    let state = cx.new(|cx| ColorPickerState::new(window, cx).default_value(c(start)));
                    self.hl_subs.push(cx.subscribe(&state, move |_, _, ev: &ColorPickerEvent, cx| {
                        let ColorPickerEvent::Change(Some(color)) = ev else { return };
                        let rgb = gpui_kit::Rgba::from(*color);
                        let [r, g, b] = [rgb.r, rgb.g, rgb.b].map(|v| (v.clamp(0., 1.) * 255.).round() as u8);
                        Self::edit_rule(ix, |rule| rule.color = Some(format!("{r:02X}{g:02X}{b:02X}")), cx);
                    }));
                    state
                })
                .collect();
            self.hl_channels = rules
                .iter()
                .enumerate()
                .map(|(ix, r)| {
                    let input = cx.new(|cx| InputState::new(window, cx).placeholder("Every chat (or list some: xqc, forsen)").default_value(r.channels.join(", ")));
                    self.hl_subs.push(cx.subscribe(&input, move |_, input, ev: &InputEvent, cx| {
                        if matches!(ev, InputEvent::Change) {
                            let v = crate::highlights::split_channels(&input.read(cx).value());
                            Self::edit_rule(ix, |r| r.channels = v, cx);
                        }
                    }));
                    input
                })
                .collect();
            self.hl_inputs = rules
                .iter()
                .enumerate()
                .map(|(ix, r)| {
                    let input = cx.new(|cx| InputState::new(window, cx).placeholder(match r.kind() {
                        Kind::Text => "Word or phrase",
                        Kind::User => "Names, with commas between them",
                        Kind::Badge => "Badge names, or an app like Chatterino",
                        Kind::Emote => "Emote names, with commas between them",
                        Kind::Event => "",
                    }).default_value(r.pattern.clone()));
                    self.hl_subs.push(cx.subscribe(&input, move |_, input, ev: &InputEvent, cx| {
                        if matches!(ev, InputEvent::Change) {
                            let v = input.read(cx).value().to_string();
                            Self::edit_rule(ix, |r| r.pattern = v, cx);
                        }
                    }));
                    input
                })
                .collect();
        }
        let chip = |id: (&'static str, usize), label: &'static str, ico: &'static str, on: bool, tip: &'static str| {
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .h(px(26.))
                .px_2()
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(11.5))
                .border_1()
                .border_color(c(if on { p.accent } else { p.border_soft }))
                .bg(c(if on { p.accent_soft } else { p.bg }))
                .text_color(c(if on { p.text } else { p.muted }))
                .hover(|s| s.border_color(c(p.accent)))
                .tooltip(move |_, cx| crate::ui::widgets::TooltipView::build(crate::ui::widgets::TooltipContent::Text(tip.into()), cx))
                .child(icon(ico, 12., if on { p.accent } else { p.muted }))
                .when(!label.is_empty(), |d| d.child(label))
        };
        let mut list = div().flex().flex_col().gap_2();
        for (ix, r) in rules.iter().enumerate() {
            let (Some(input), Some(channels)) = (self.hl_inputs.get(ix), self.hl_channels.get(ix)) else { continue };
            let valid = crate::highlights::is_valid(r);
            let mut colors = div().flex().items_center().gap_1();
            let swatch = |id: usize, color: Option<&'static str>, current: &Option<String>| {
                let on = current.as_deref() == color;
                let fill = color.and_then(crate::ui::theme::hex::parse).unwrap_or(p.mention_bar);
                div()
                    .id(("hl-color", ix * 16 + id))
                    .size(px(18.))
                    .rounded_full()
                    .cursor_pointer()
                    .bg(c(fill))
                    .border_2()
                    .border_color(c(if on { p.text } else { p.elevated }))
                    .on_click(move |_, _, cx| Self::edit_rule(ix, |r| r.color = color.map(str::to_string), cx))
            };
            colors = colors.child(swatch(0, None, &r.color).tooltip(|_, cx| crate::ui::widgets::TooltipView::build(crate::ui::widgets::TooltipContent::Text("Mention colours".into()), cx)));
            for (i, col) in COLORS.iter().enumerate() {
                colors = colors.child(swatch(i + 1, Some(col), &r.color));
            }
            let own = r.color.as_deref().filter(|col| !COLORS.contains(col)).and_then(crate::ui::theme::hex::parse);
            colors = colors
                .children(own.map(|col| div().size(px(18.)).rounded_full().bg(c(col)).border_2().border_color(c(p.text))))
                .children(self.hl_colors.get(ix).map(|state| {
                    ColorPicker::new(state)
                        .large()
                        .icon(gpui_kit::component::Icon::empty().path("icons/palette.svg"))
                        .accessibility_label("Your own color")
                        .featured_colors(COLORS.iter().filter_map(|col| crate::ui::theme::hex::parse(col)).map(|col| gpui_kit::Hsla::from(c(col))).collect())
                }));
            list = list.child(
                card()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when(!r.enabled, |d| d.opacity(0.6))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex().flex_none().items_center().gap_1p5().text_size(px(12.5)).child(icon(r.kind().icon(), 14., p.muted)).child(r.kind().label()))
                            .map(|d| if r.kind() == Kind::Event { d.child(div().flex_1()) } else { d.child(div().flex_1().min_w_0().child(Input::new(input))) })
                            .child(crate::ui::widgets::icon_button(("hl-del", ix), "x", 14.).tooltip(|_, cx| crate::ui::widgets::TooltipView::build(crate::ui::widgets::TooltipContent::Text("Delete".into()), cx)).on_click(cx.listener(move |this, _, _, cx| {
                                {
                                    let mut cfg = config::config().write();
                                    if ix < cfg.settings.highlights.len() {
                                        cfg.settings.highlights.remove(ix);
                                    }
                                }
                                config::save();
                                crate::highlights::changed();
                                this.hl_inputs.clear();
                                cx.refresh_windows();
                            }))),
                    )
                    .when(!r.kind().choices().is_empty() && !r.regex, |d| {
                        let picked = r.names();
                        d.child(div().flex().flex_wrap().gap_1p5().children(r.kind().choices().iter().enumerate().map(|(i, name)| {
                            let on = picked.iter().any(|n| n.eq_ignore_ascii_case(name));
                            pill(("hl-choice", ix * 16 + i), *name, on).on_click(cx.listener(move |this, _, _, cx| {
                                Self::edit_rule(
                                    ix,
                                    |r| {
                                        let mut names = r.names();
                                        names.retain(|n| !n.eq_ignore_ascii_case(name));
                                        if !on {
                                            names.push(name.to_string());
                                        }
                                        r.pattern = names.join(", ");
                                    },
                                    cx,
                                );
                                // The box shows the new list.
                                this.hl_inputs.clear();
                                cx.notify();
                            }))
                        })))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .child(chip(("hl-on", ix), if r.enabled { "On" } else { "Off" }, "power", r.enabled, "Turn this highlight on or off").on_click(move |_, _, cx| Self::edit_rule(ix, |r| r.enabled = !r.enabled, cx)))
                            .when(r.kind() != Kind::Event, |d| {
                                d.child(chip(("hl-re", ix), "", "regex", r.regex, "Regular expression").on_click(move |_, _, cx| Self::edit_rule(ix, |r| r.regex = !r.regex, cx)))
                                    .child(chip(("hl-case", ix), "", "case-sensitive", r.case_sensitive, "Match case").on_click(move |_, _, cx| Self::edit_rule(ix, |r| r.case_sensitive = !r.case_sensitive, cx)))
                            })
                            .child(chip(("hl-mention", ix), "Mention", "at-sign", r.mention, "Count as a mention").on_click(move |_, _, cx| Self::edit_rule(ix, |r| r.mention = !r.mention, cx)))
                            .when(!WEB, |d| d.child(chip(("hl-notify", ix), "", if r.notify { "bell" } else { "bell-off" }, r.notify, "Desktop notification").on_click(move |_, _, cx| Self::edit_rule(ix, |r| r.notify = !r.notify, cx))))
                            .when(r.notify && !WEB, |d| {
                                // Your own file goes with the alert it was picked for, not with one highlight.
                                let mut sounds: Vec<(Option<Sound>, &'static str)> = vec![(None, "Mention sound")];
                                sounds.extend(Sound::ALL.iter().filter(|(s, _)| *s != Sound::File).map(|(s, name)| (Some(*s), *name)));
                                let at = sounds.iter().position(|(s, _)| *s == r.sound).unwrap_or(0);
                                let next = sounds[(at + 1) % sounds.len()].0;
                                d.child(chip(("hl-sound", ix), sounds[at].1, if r.sound == Some(Sound::Off) { "volume-x" } else { "volume-2" }, r.sound.is_some(), "Its sound (click for the next)").on_click(move |_, _, cx| {
                                    Self::edit_rule(ix, |r| r.sound = next, cx);
                                    match next {
                                        Some(s) => crate::sounds::play_one(s, String::new()),
                                        None => crate::sounds::play(Alert::Mention),
                                    }
                                }))
                            })
                            .child(div().flex_1())
                            .child(colors),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(chip(("hl-except", ix), if r.except { "Not in" } else { "Only in" }, if r.except { "ban" } else { "hash" }, r.except, "Only in these chats, or in all but these").on_click(move |_, _, cx| Self::edit_rule(ix, |r| r.except = !r.except, cx)))
                            .child(div().flex_1().min_w_0().child(Input::new(channels))),
                    )
                    .when(!valid, |d| d.child(div().text_size(px(11.5)).text_color(c(p.danger)).child("Invalid regex"))),
            );
        }
        let add = |kind: Kind| {
            move |this: &mut Self, _: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                config::config().write().settings.highlights.push(HighlightRule::new(kind));
                config::save();
                this.hl_inputs.clear();
                cx.notify();
            }
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(page_title("Highlights", "The first match gives the colour, chatters before badges."))
            .when(rules.is_empty(), |d| d.child(note("No highlights yet.")))
            .child(list)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .flex_wrap()
                    .children(Kind::ALL.iter().enumerate().map(|(i, &kind)| {
                        button(("hl-add", i), kind.label(), false).child(icon("plus", 13., p.muted)).on_click(cx.listener(add(kind)))
                    })),
            )
            .child(note("Phrases match whole words."))
    }

    fn edit_command(ix: usize, f: impl FnOnce(&mut crate::commands::Command)) {
        if let Some(c) = config::config().write().settings.commands.get_mut(ix) {
            f(c);
        }
        config::save();
    }

    fn page_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal();
        let commands = config::config().read().settings.commands.clone();
        if self.cmd_inputs.len() != commands.len() {
            self.cmd_subs.clear();
            self.cmd_inputs = commands
                .iter()
                .enumerate()
                .map(|(ix, command)| {
                    let trigger = cx.new(|cx| InputState::new(window, cx).placeholder("/hug").default_value(command.trigger.clone()));
                    let text = cx.new(|cx| InputState::new(window, cx).placeholder("hugs {1}").default_value(command.text.clone()));
                    self.cmd_subs.push(cx.subscribe(&trigger, move |_, input, ev: &InputEvent, cx| {
                        if matches!(ev, InputEvent::Change) {
                            let v = input.read(cx).value().trim().to_string();
                            Self::edit_command(ix, |c| c.trigger = v);
                            cx.notify();
                        }
                    }));
                    self.cmd_subs.push(cx.subscribe(&text, move |_, input, ev: &InputEvent, cx| {
                        if matches!(ev, InputEvent::Change) {
                            let v = input.read(cx).value().to_string();
                            Self::edit_command(ix, |c| c.text = v);
                        }
                    }));
                    (trigger, text)
                })
                .collect();
        }
        let tip = |text: &'static str| move |_: &mut Window, cx: &mut App| crate::ui::widgets::TooltipView::build(crate::ui::widgets::TooltipContent::Text(text.into()), cx);
        let rows = commands.iter().enumerate().zip(&self.cmd_inputs).map(|((ix, command), (trigger, text))| {
            let menu = command.menu;
            card()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(130.)).flex_none().child(Input::new(trigger)))
                        .child(div().flex_1().min_w_0().child(Input::new(text)))
                        .child(pill(("cmd-menu", ix), "", menu).child(icon("mouse-pointer-click", 14., if menu { p.accent } else { p.muted })).tooltip(tip("Show when right-clicking a message")).on_click(cx.listener(move |_, _, _, cx| {
                            Self::edit_command(ix, |c| c.menu = !c.menu);
                            cx.notify();
                        })))
                        .child(crate::ui::widgets::icon_button(("cmd-del", ix), "x", 14.).tooltip(tip("Delete")).on_click(cx.listener(move |this, _, _, cx| {
                            {
                                let list = &mut config::config().write().settings.commands;
                                if ix < list.len() {
                                    list.remove(ix);
                                }
                            }
                            config::save();
                            this.cmd_inputs.clear();
                            cx.notify();
                        }))),
                )
                .when(crate::commands::is_duplicate(&commands, ix), |d| d.child(div().text_size(px(11.5)).text_color(c(p.danger)).child("Another command has this name")))
        });
        let rows: Vec<_> = rows.collect();
        let code = |s: &'static str, what: &'static str| div().flex().gap_3().text_size(px(12.)).child(div().w(px(96.)).flex_none().text_color(c(p.text)).child(s)).child(div().text_color(c(p.muted)).child(what));
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(page_title("Commands", ""))
            .children(rows)
            .child(div().flex().child(button("cmd-add", "Add command", true).on_click(cx.listener(|this, _, _, cx| {
                config::config().write().settings.commands.push(Default::default());
                config::save();
                this.cmd_inputs.clear();
                cx.notify();
            }))))
            .child(
                card()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(code("{1}", "First word you type after it"))
                    .child(code("{1+}", "That word and all after it"))
                    .child(code("{1;hi}", "“hi” if you type none"))
                    .children(crate::commands::NAMES.chunks(4).map(|names| div().text_size(px(12.)).text_color(c(p.text)).child(names.iter().map(|n| format!("{{{n}}}")).collect::<Vec<_>>().join("   ")))),
            )
    }

    fn page_ignored(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = config::config().read().settings.clone();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(page_title("Ignored", ""))
            .child(
                card()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(div().text_size(px(13.)).child("Ignored chatters"))
                    .child(div().text_size(px(12.)).text_color(c(pal().muted)).child("Separated by commas"))
                    .child(Input::new(&self.ignored_users)),
            )
            .child(
                card()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(div().text_size(px(13.)).child("Ignored phrases"))
                    .child(div().text_size(px(12.)).text_color(c(pal().muted)).child("Separated by commas"))
                    .child(Input::new(&self.ignored_phrases)),
            )
            .child(
                card()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(div().text_size(px(13.)).child("Never highlighted"))
                    .child(div().text_size(px(12.)).text_color(c(pal().muted)).child("Chatters, separated by commas"))
                    .child(Input::new(&self.quiet_users)),
            )
            .child(Self::toggle("Blur instead of hiding", "Click a message to see it", s.blur_ignored, |s, v| s.blur_ignored = v, cx))
            .when(!s.blurred_emotes.is_empty(), |d| {
                d.child(
                    card().flex().flex_col().gap_1p5().child(div().text_size(px(13.)).child("Blurred emotes")).child(div().flex().flex_wrap().gap_1p5().children(s.blurred_emotes.iter().enumerate().map(|(i, e)| {
                        let name = e.clone();
                        pill(("blurred", i), format!("{e}  ×"), false).on_click(cx.listener(move |_, _, _, cx| {
                            crate::highlights::set_emote_blurred(&name, false);
                            cx.refresh_windows();
                        }))
                    }))),
                )
            })
            .child(note("Applies to new messages."))
    }

    fn page_about(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::update::{self, State};
        crate::changelog::mark_seen();
        let p = pal();
        let s = config::config().read().settings.clone();
        let status: String = if WEB {
            "Browser version. Reload to update.".into()
        } else { match update::current_state() {
            State::UpToDate => self.update_note.clone().unwrap_or_else(|| "Updates are checked every hour.".into()),
            State::Available(r) => format!("{} {} is available.", if r.preview { "Preview" } else { "Version" }, r.version),
            State::Installing(r) => format!("Installing {}…", r.version),
            State::Ready(r) => format!("{} is ready. Restart to use it.", r.version),
            State::Failed(r, e) => format!("Installing {} failed: {e}", r.version),
        } };
        let checking = self.checking;
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(page_title("About", ""))
            .child(
                card()
                    .flex()
                    .items_center()
                    .gap_3()
                    .p_3()
                    .child(gpui_kit::img("logo.png").size(px(40.)).flex_none())
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(c(p.text)).child("PeepoChat"))
                            .child(div().text_size(px(12.)).text_color(c(p.muted)).child(format!("Version {}{}", update::current(), if cfg!(debug_assertions) { " (development build)" } else { "" })))
                            .child(div().text_size(px(12.)).text_color(c(p.text_dim)).child(status)),
                    )
                    .when(!WEB, |d| d.child(
                        button("check-updates", if checking { "Checking…" } else { "Check for updates" }, false).on_click(cx.listener(|this, _, _, cx| {
                            if this.checking {
                                return;
                            }
                            this.checking = true;
                            cx.notify();
                            this.update_task = Some(cx.spawn(async move |this, cx| {
                                let result = crate::rt::run(update::check()).await;
                                let _ = this.update(cx, |this, cx| {
                                    this.checking = false;
                                    this.update_note = Some(match result {
                                        Ok(State::UpToDate) => format!("You're on the latest version (checked {}).", crate::clock::time(&chrono::Local::now())),
                                        Ok(_) => String::new(),
                                        Err(e) => format!("Couldn't check: {e:#}"),
                                    });
                                    cx.notify();
                                });
                            }));
                        })),
                    )),
            )
            // The browser loads the newest version each time: nothing to install.
            .when(!WEB, |d| d.child(Self::toggle("Preview updates", "New features first, may have bugs", s.preview_updates, |s, v| s.preview_updates = v, cx)))
            .child(
                div()
                    .id("releases-link")
                    .py_2()
                    .text_size(px(12.5))
                    .text_color(c(p.link))
                    .cursor_pointer()
                    .on_click(|_, _, _| {
                        crate::rt::open_url(update::RELEASES_PAGE);
                    })
                    .child("All releases on GitHub"),
            )
            .children(match update::current_state() {
                State::Available(r) | State::Installing(r) | State::Ready(r) | State::Failed(r, _) if !r.notes.is_empty() => {
                    Some(changes(&format!("Coming in {}", r.version), None, &r.notes, true))
                }
                _ => None,
            })
            .child(section("What's new"))
            .children(crate::changelog::all().iter().map(|s| {
                let here = s.version == update::current();
                let title = if s.version == "Unreleased" { "Not released yet".to_string() } else { s.version.clone() };
                changes(&title, s.date, &s.groups, here)
            }))
    }

    fn page_seventv(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = config::config().read().settings.clone();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(page_title("7TV", ""))
            .child(Self::toggle("Name paints", "Also lets others see yours", s.seventv_paints, |s, v| s.seventv_paints = v, cx))
            .child(Self::toggle("Live emote updates", "", s.seventv_live_updates, |s, v| s.seventv_live_updates = v, cx))
            .children(s.seventv_connected.then(|| self.seventv_looks(cx)))
            .child(section("Emote sets"))
            .child(self.seventv_account(s.seventv_connected, cx))
    }

    /// Pick the paint and badge you wear on 7TV.
    fn seventv_looks(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        use wardrobe::Piece;
        if self.looks.is_none() && self.looks_task.is_none() {
            self.change_looks(wardrobe::seventv(), cx);
        }
        let p = pal();
        let busy = self.looks_task.is_some();
        let (own, error) = match &self.looks {
            Some(Ok(own)) => (own.clone(), None),
            Some(Err(err)) => (Default::default(), Some(err.clone())),
            None => Default::default(),
        };
        let base = gpui_kit::rgba(p.text);
        let wear = |piece: Piece, id: Option<String>| {
            let own = own.clone();
            cx.listener(move |this, _, _, cx| {
                if this.looks_task.is_none() {
                    this.change_looks(own.clone().wear(piece, id.clone()), cx);
                }
            })
        };
        let none = |id: &'static str, piece: Piece, on: bool| pill(id, "None", on).on_click(wear(piece, None));
        let paints = own.paints.iter().enumerate().map(|(i, paint)| {
            let on = own.paint.as_ref() == Some(&paint.id);
            pill(("own-paint", i), "", on).font_weight(FontWeight::BOLD).child(crate::ui::message::painted(paint.name.clone(), base, Some(paint.clone()))).on_click(wear(Piece::Paint, Some(paint.id.clone())))
        });
        let badges = own.badges.iter().enumerate().map(|(i, b)| {
            let on = own.badge.as_ref() == Some(&b.id);
            pill(("own-badge", i), "", on).child(crate::ui::message::badge_image(b, ("own-badge-img", i), 20.)).on_click(wear(Piece::Badge, Some(b.id.clone())))
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(busy, |d| d.opacity(0.6))
            .children(error.map(|e| div().text_size(px(12.)).text_color(c(p.danger)).child(e)))
            .when(!own.paints.is_empty(), |d| d.child(section("Your paint")).child(div().flex().flex_wrap().gap_1p5().child(none("own-paint-none", Piece::Paint, own.paint.is_none())).children(paints)))
            .when(!own.badges.is_empty(), |d| d.child(section("Your badge")).child(div().flex().flex_wrap().gap_1p5().child(none("own-badge-none", Piece::Badge, own.badge.is_none())).children(badges)))
    }

    /// Read or change your 7TV looks. What you had stays on screen if it fails.
    fn change_looks(&mut self, work: impl Future<Output = anyhow::Result<wardrobe::SevenTv>> + crate::rt::MaybeSend + 'static, cx: &mut Context<Self>) {
        self.looks_task = Some(cx.spawn(async move |this, cx| {
            let res = crate::rt::run(work).await;
            let _ = this.update(cx, |this, cx| {
                this.looks_task = None;
                match (res, &this.looks) {
                    (Err(err), Some(Ok(_))) => this.seventv_note = Some(format!("{err:#}")),
                    (res, _) => {
                        this.seventv_note = None;
                        this.looks = Some(res.map_err(|e| format!("{e:#}")));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn page_badges(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = config::config().read().settings.clone();
        let all: Vec<String> = crate::emotes::badges::sources().iter().map(|b| b.id.to_string()).collect();
        let shown: Vec<String> = all.iter().filter(|id| s.shows_badges_of(id)).cloned().collect();
        let set = |on: Option<Vec<String>>, cx: &mut App| {
            {
                let s = &mut config::config().write().settings;
                s.badges_on = on;
                s.badges_off.clear();
            }
            config::save();
            cx.refresh_windows();
        };
        let is_all = shown.len() == all.len();
        let is_usual = all.iter().all(|id| shown.contains(id) == config::USUAL_BADGES.contains(&id.as_str()));
        let picks = div()
            .flex()
            .gap_1p5()
            .child(button("badges-all", "Select all", false).when(is_all, |d| d.opacity(0.5)).on_click(move |_, _, cx| set(Some(all.clone()), cx)))
            .child(button("badges-usual", "Select defaults", false).when(is_usual, |d| d.opacity(0.5)).on_click(move |_, _, cx| set(None, cx)));
        let sources = crate::emotes::badges::sources().into_iter().enumerate().map(|(i, source)| {
            let on = s.shows_badges_of(source.id);
            let shown = shown.clone();
            pill(("badge-source", i), source.name, on).on_click(move |_, _, cx| {
                let mut shown = shown.clone();
                shown.retain(|o| o != source.id);
                if !on {
                    shown.push(source.id.to_string());
                }
                set(Some(shown), cx);
            })
        });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(page_title("Badges", ""))
            .child(
                mark_found(card().id("badge-sources"), "Badges from other apps")
                    .p_0()
                    .child(Self::switch("Badges from other apps", "Collected by BadgeHQ", s.third_party_badges, |s, v| s.third_party_badges = v, cx))
                    .when(s.third_party_badges, |d| d.child(div().flex().flex_col().gap_3().px_3().pt_1().pb_3().child(div().flex().flex_wrap().gap_1p5().children(sources)).child(picks))),
            )
            .children(config::account(Platform::Twitch).map(|_| self.badgehq_badge(s.badgehq_allowed, cx)))
    }

    /// Pick the badge you wear on BadgeHQ.
    fn badgehq_badge(&mut self, allowed: bool, cx: &mut Context<Self>) -> impl IntoElement {
        if self.own_badges.is_none() && self.own_badges_task.is_none() {
            self.change_own_badge(wardrobe::badgehq(), cx);
        }
        let p = pal();
        let (own, error) = match &self.own_badges {
            Some(Ok(own)) => (own.clone(), None),
            Some(Err(err)) => (Default::default(), Some(err.clone())),
            None => Default::default(),
        };
        let wear = |id: Option<String>| {
            cx.listener(move |this, _, _, cx| {
                if allowed && this.own_badges_task.is_none() {
                    this.change_own_badge(wardrobe::wear_badgehq(id.clone()), cx);
                }
            })
        };
        let badges = own.owned.iter().enumerate().map(|(i, b)| {
            let tip: SharedString = b.title.clone().into();
            pill(("bhq", i), "", own.selected.as_ref() == Some(&b.id))
                .child(crate::images::remote_image(b.image.clone(), 20., 20., 2.))
                .tooltip(move |_, cx| crate::ui::widgets::TooltipView::build(crate::ui::widgets::TooltipContent::Text(tip.clone()), cx))
                .on_click(wear(Some(b.id.clone())))
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section("Your BadgeHQ badge"))
            .children(error.map(|e| div().text_size(px(12.)).text_color(c(p.danger)).child(e)))
            .map(|d| {
                if own.owned.is_empty() {
                    let none = matches!(self.own_badges, Some(Ok(_)));
                    return d.when(none, |d| d.child(div().flex().items_center().gap_3().child(note("You have none yet.")).child(button("bhq-get", "Get one", false).on_click(|_, _, _| {
                        crate::rt::open_url("https://www.badgehq.xyz");
                    }))));
                }
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1p5()
                        .when(!allowed || self.own_badges_task.is_some(), |d| d.opacity(0.6))
                        .child(pill("bhq-none", "None", own.selected.is_none()).on_click(wear(None)))
                        .children(badges),
                )
                .when(!allowed, |d| {
                    d.child(
                        card()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(c(p.muted)).child("To change it, BadgeHQ gets your Twitch sign-in to check that it's you. It says it doesn't keep it."))
                            .child(button("bhq-allow", "Allow", true).on_click(cx.listener(|_, _, _, cx| {
                                config::config().write().settings.badgehq_allowed = true;
                                config::save();
                                cx.notify();
                            }))),
                    )
                })
            })
    }

    fn change_own_badge(&mut self, work: impl Future<Output = anyhow::Result<wardrobe::BadgeHq>> + crate::rt::MaybeSend + 'static, cx: &mut Context<Self>) {
        self.own_badges_task = Some(cx.spawn(async move |this, cx| {
            let res = crate::rt::run(work).await;
            let _ = this.update(cx, |this, cx| {
                this.own_badges_task = None;
                this.own_badges = Some(res.map_err(|e| format!("{e:#}")));
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Where pasted files go. A page can't send them anywhere.
    #[cfg(target_family = "wasm")]
    fn upload_rows(&self, d: gpui_kit::Div, _: &config::Settings, _: &mut Context<Self>) -> gpui_kit::Div {
        d
    }

    /// Where pasted files go.
    #[cfg(not(target_family = "wasm"))]
    fn upload_rows(&self, d: gpui_kit::Div, s: &config::Settings, cx: &mut Context<Self>) -> gpui_kit::Div {
        d.child(Self::choice(
                "uploads",
                "Pasted images and videos",
                "Uploaded, with the link put in the message box",
                vec![(Host::Off, "Off"), (Host::Catbox, "Catbox"), (Host::Litterbox, "Litterbox, for 3 days"), (Host::Zipline, "Zipline"), (Host::Custom, "Your own host")],
                s.uploads.host,
                |s, v| s.uploads.host = v,
                cx,
            ))
            .when(s.uploads.host == Host::Custom, |d| {
                let labels = ["Address", "Form field", "Link in the answer (empty if it is the answer)"];
                d.child(card().flex().flex_col().gap_2().children(labels.into_iter().zip(&self.upload_host).map(|(label, input)| labelled(label, Input::new(input)))).child(labelled("Token, if it needs one", self.upload_token(&s.uploads, cx))))
            })
            .when(s.uploads.host == Host::Zipline, |d| {
                d.child(card().flex().flex_col().gap_2().child(labelled("Address", Input::new(&self.upload_host[3]))).child(labelled("Token, from your user menu in Zipline", self.upload_token(&s.uploads, cx))))
            })
    }

    /// The token of the chosen upload host: paste one, or take it away.
    #[cfg(not(target_family = "wasm"))]
    fn upload_token(&self, to: &crate::upload::Uploads, cx: &mut Context<Self>) -> impl IntoElement {
        let row = div().flex().items_center().gap_2();
        let row = if to.has_token() {
            row.child(icon("check", 14., pal().accent)).child(div().text_size(px(12.5)).child("Saved")).child(button("upload-token-off", "Remove", false).on_click(cx.listener(|this, _, _, cx| {
                let site = config::config().read().settings.uploads.token_for();
                if let Some(site) = site {
                    crate::secrets::set_upload(&site, None);
                }
                this.upload_note = None;
                cx.notify();
            })))
        } else {
            row.child(button("upload-token", "Paste token", true).on_click(cx.listener(|this, _, _, cx| {
                this.save_inputs(cx);
                let pasted = cx.read_from_clipboard().and_then(|i| i.text()).unwrap_or_default();
                let to = config::config().read().settings.uploads.clone();
                this.upload_note = Some("Checking…".into());
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let res = crate::rt::run(crate::upload::connect(to, pasted)).await;
                    let _ = this.update(cx, |this, cx| {
                        this.upload_note = res.err().map(|e| format!("{e:#}"));
                        cx.notify();
                    });
                })
                .detach();
            })))
        };
        row.when_some(self.upload_note.clone().filter(|_| !to.has_token()), |d, note| d.child(div().text_size(px(12.)).text_color(c(pal().muted)).child(note)))
    }

    /// Connecting the 7TV account that emote sets are edited with.
    fn seventv_account(&mut self, connected: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal();
        let editor = crate::emotes::edit::editor();
        let title = match &editor {
            Some(e) => e.name.clone(),
            None if connected => "Connected".into(),
            None => "Add, remove and rename emotes from chat".into(),
        };
        let about = self.seventv_note.clone().unwrap_or_else(|| {
            if connected { "Right-click an emote or a 7TV link".into() } else { "Sign in on 7tv.app, press F12, open Application > Local storage, and copy 7tv-token. It gives full access to your 7TV account.".into() }
        });
        card()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(title))
            .child(div().text_size(px(12.)).text_color(c(p.muted)).child(about))
            .child(if connected {
                div().flex().child(button("seventv-off", "Disconnect", false).on_click(cx.listener(|this, _, _, cx| {
                    crate::emotes::edit::disconnect();
                    this.looks = None;
                    this.seventv_note = None;
                    cx.notify();
                })))
            } else {
                div()
                    .flex()
                    .gap_2()
                    .child(button("seventv-paste", "Paste token", true).on_click(cx.listener(|this, _, _, cx| {
                        // Asked for now: a browser only hands it over during the click.
                        let read = cx.read_from_clipboard_async();
                        this.seventv_note = Some("Connecting…".into());
                        cx.notify();
                        cx.spawn(async move |this, cx| {
                            let res = match read.await {
                                Ok(item) => crate::rt::run(crate::emotes::edit::connect(item.and_then(|i| i.text()).unwrap_or_default())).await,
                                Err(e) => Err(anyhow::anyhow!("Couldn't read the clipboard: {e}")),
                            };
                            let _ = this.update(cx, |this, cx| {
                                this.seventv_note = res.err().map(|e| format!("{e:#}"));
                                cx.notify();
                            });
                        })
                        .detach();
                    })))
                    .child(button("seventv-open", "Open 7tv.app", false).on_click(|_, _, _| {
                        crate::rt::open_url("https://7tv.app");
                    }))
            })
    }

    fn load_news(&mut self, cx: &mut Context<Self>) {
        if self.news_task.is_some() {
            return;
        }
        self.news_task = Some(cx.spawn(async move |this, cx| {
            let _ = crate::rt::spawn(crate::emotes::news::load()).await;
            let _ = this.update(cx, |this, cx| {
                this.news_task = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn page_news(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::emotes::news;
        if news::stale() {
            self.load_news(cx);
        }
        let p = pal();
        let loading = self.news_task.is_some();
        let found = news::last().unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div().flex().items_center().justify_between().child(page_title("Cosmetic news", "")).child(button("news-check", if loading { "Checking…" } else { "Check now" }, false).on_click(cx.listener(|this, _, _, cx| this.load_news(cx)))),
            )
            .children(found.failed.iter().map(|f| div().text_size(px(12.)).text_color(c(p.danger)).child(format!("Couldn't read {f}"))))
            .children(found.items.iter().enumerate().map(|(n, i)| {
                let base = gpui_kit::rgba(p.text);
                div()
                    .id(("news", n))
                    .when_some(i.link.clone(), |d, link| {
                        d.cursor_pointer().hover(|s| s.bg(c(p.hover))).on_click(move |_, _, _| {
                            crate::rt::open_url(&link);
                        })
                    })
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded(px(8.))
                    .bg(c(p.elevated))
                    .child(div().flex_none().w(px(32.)).flex().justify_center().child(match &i.image {
                        Some(url) => crate::images::lazy_image(url.clone(), crate::images::width_for(url, 28., 1.).min(32.), 28.).into_any_element(),
                        None => icon("paintbrush", 18., p.muted).into_any_element(),
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(crate::ui::message::painted(i.name.clone().into(), base, i.paint.clone())))
                            .children(i.about.clone().map(|a| div().text_size(px(12.)).text_color(c(p.muted)).child(a))),
                    )
                    .child(
                        div().flex_none().flex().flex_col().items_end().text_size(px(11.5)).text_color(c(p.muted)).child(i.kind.label()).child(i.at.format("%-d %b %Y").to_string()),
                    )
            }))
    }
}

impl Render for SettingsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal();
        let l = lay();
        let t = th();
        let titlebar = TitleBar::new()
            .h(px(34.))
            .when(!cfg!(target_os = "macos"), |t| t.pl(px(12.)))
            .bg(c(p.panel))
            .border_color(c(p.border_soft))
            .child(div().flex().items_center().gap_2().child(icon("settings", 14., p.muted)).child(div().text_size(px(12.5)).text_color(c(p.muted)).child("Settings")));

        let mut nav = div().w(px(190.)).flex_none().h_full().flex().flex_col().gap(px(2.)).p_2().bg(c(p.panel)).border_r_1().border_color(c(p.border_soft));
        let query = self.search.read(cx).value().to_string();
        let searching = !query.trim().is_empty();
        nav = nav.child(
            div()
                .pb_1()
                .capture_key_down(cx.listener(|this, ev: &gpui_kit::KeyDownEvent, window, cx| {
                    if ev.keystroke.key == "escape" && !this.search.read(cx).value().is_empty() {
                        cx.stop_propagation();
                        this.search.update(cx, |i, cx| i.set_value("", window, cx));
                        cx.notify();
                    }
                }))
                .child(Input::new(&self.search).prefix(icon("search", 14., p.faint))),
        );
        for page in Page::ALL {
            let on = page == self.page && !searching;
            nav = nav.child(
                div()
                    .id(page.label())
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .h(px(34.))
                    .px_2p5()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .text_size(px(13.))
                    .text_color(c(if on { p.text } else { p.text_dim }))
                    .when(on, |d| d.bg(c(p.accent_soft)))
                    .when(!on, |d| d.hover(|s| s.bg(c(p.hover))))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.search.update(cx, |i, cx| i.set_value("", window, cx));
                        this.set_page(page, cx);
                    }))
                    .child(icon(page.icon(), 15., if on { p.accent } else { p.muted }))
                    .child(page.label()),
            );
        }

        let editing = self.page == Page::Appearance && self.editor.is_some() && !searching;
        let content: gpui_kit::AnyElement = match self.page {
            _ if searching => self.page_found(&query, cx).into_any_element(),
            Page::Accounts => self.page_accounts(window, cx).into_any_element(),
            Page::Appearance => self.page_appearance(window, cx),
            Page::Chat => self.page_chat(cx).into_any_element(),
            Page::Mentions => self.page_mentions(cx).into_any_element(),
            Page::Highlights => self.page_highlights(window, cx).into_any_element(),
            Page::Ignored => self.page_ignored(cx).into_any_element(),
            Page::Commands => self.page_commands(window, cx).into_any_element(),
            Page::Badges => self.page_badges(cx).into_any_element(),
            Page::SevenTv => self.page_seventv(cx).into_any_element(),
            Page::News => self.page_news(cx).into_any_element(),
            Page::About => self.page_about(cx).into_any_element(),
        };
        let body = if editing {
            // The editor scrolls its own column.
            div().flex_1().min_w_0().h_full().p_5().child(content).into_any_element()
        } else {
            div().id("settings-content").flex_1().min_w_0().h_full().overflow_y_scroll().track_scroll(&self.scroll).child(div().max_w(px(720.)).p_5().pb_8().child(content)).into_any_element()
        };

        div()
            .id("settings-window")
            // Clicking anywhere first lets go of the focused text box; a click on a box focuses it again right after, so clicking empty space leaves nothing focused.
            .capture_any_mouse_down(|_, window, cx| window.blur(cx))
            .on_key_down(cx.listener(|this, ev: &gpui_kit::KeyDownEvent, window, cx| {
                let m = &ev.keystroke.modifiers;
                if ev.keystroke.key == "f" && (m.control || m.platform) {
                    cx.stop_propagation();
                    this.search.update(cx, |i, cx| gpui_kit::Focusable::focus_handle(i, cx).focus(window, cx));
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(c(p.bg))
            .text_color(c(p.text))
            .text_size(px(l.ui_font_size))
            .font_family(SharedString::from(t.fonts.ui.clone()))
            .child(crate::ui::autoscroll::watch(window))
            .child(titlebar)
            .child(div().flex_1().min_h_0().flex().child(nav).child(body))
    }
}

/// The browser build, where settings for things a web page can't do are hidden.
const WEB: bool = cfg!(target_family = "wasm");

/// One version's changes, under Added, Changed and Fixed icons.
fn changes(title: &str, date: Option<chrono::NaiveDate>, groups: &[(String, Vec<String>)], marked: bool) -> gpui_kit::Div {
    let p = pal();
    card()
        .mt_2()
        .flex()
        .flex_col()
        .gap_1p5()
        .when(marked, |d| d.border_color(c(p.accent)))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_baseline()
                .gap_2()
                .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(title.to_string()))
                .children(date.map(|d| div().text_size(px(11.5)).text_color(c(p.muted)).child(d.format("%-d %B %Y").to_string()))),
        )
        .children(groups.iter().flat_map(|(kind, items)| {
            let (name, color) = match kind.as_str() {
                "Added" => ("plus", p.accent),
                "Fixed" => ("wrench", p.muted),
                "Removed" => ("minus", p.danger),
                "Security" => ("shield", p.danger),
                _ => ("refresh-cw", p.muted),
            };
            items.iter().map(move |item| {
                div()
                    .flex()
                    .gap_2()
                    .child(div().flex_none().pt(px(3.)).child(icon(name, 12., color)))
                    .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(c(p.text_dim)).child(item.clone()))
            })
        }))
}

fn labelled(label: &'static str, field: impl IntoElement) -> gpui_kit::Div {
    div().flex().flex_col().gap_1().child(div().text_size(px(12.)).text_color(c(pal().muted)).child(label)).child(field)
}

fn card() -> gpui_kit::Div {
    div().p_3().rounded(px(10.)).bg(c(pal().elevated)).border_1().border_color(c(pal().border_soft))
}

fn page_title(title: &'static str, desc: &'static str) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .pb_2()
        .child(div().text_size(px(20.)).font_weight(FontWeight::BOLD).child(title))
        .when(!desc.is_empty(), |d| d.child(div().text_size(px(12.5)).text_color(c(pal().muted)).child(desc)))
}

fn section(title: &'static str) -> impl IntoElement {
    div().pt_2().text_size(px(11.)).font_weight(FontWeight::BOLD).text_color(c(pal().muted)).child(title.to_uppercase())
}

fn note(text: &'static str) -> impl IntoElement {
    div().text_size(px(11.5)).text_color(c(pal().faint)).child(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_finds_settings() {
        assert_eq!(find("  "), vec![]);
        assert_eq!(find("DIM").first(), Some(&(Page::Chat, "Dim older messages")));
        assert_eq!(find("history").first(), Some(&(Page::Chat, "Dim older messages")));
        assert_eq!(find("sidebar left").first(), Some(&(Page::Appearance, "Sidebar position")));
        assert!(find("zzz").is_empty());
    }

    /// A new switch has to be findable too.
    #[test]
    fn every_switch_is_listed() {
        let source = include_str!("settings.rs").split("mod tests").next().unwrap();
        for part in source.split("Self::toggle(\"").skip(1) {
            let label = part.split('"').next().unwrap();
            assert!(label == "Start with Windows" || INDEX.iter().any(|i| i.1 == label), "{label} isn't in INDEX");
        }
    }
}
