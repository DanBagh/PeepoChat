//! Settings: a window of its own with a page per topic.

use std::collections::HashMap;

use gpui_kit::component::TitleBar;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::{
    AnyWindowHandle, App, Bounds, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Task, Window, WindowBounds, WindowOptions, div,
    prelude::*, px,
};

use crate::auth::{self, DeviceCodePrompt};
use crate::config::{self, Settings};
use crate::model::Platform;
use crate::ui::theme::*;
use crate::ui::theme_editor::{ThemeEditor, ThemeEditorEvent};
use crate::ui::widgets::{button, icon, platform_glyph};

pub enum SettingsEvent {
    AccountsChanged,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Accounts,
    Appearance,
    Chat,
    Mentions,
    SevenTv,
    Advanced,
}

impl Page {
    const ALL: [Page; 6] = [Page::Accounts, Page::Appearance, Page::Chat, Page::Mentions, Page::SevenTv, Page::Advanced];

    fn label(self) -> &'static str {
        match self {
            Page::Accounts => "Accounts",
            Page::Appearance => "Appearance",
            Page::Chat => "Chat",
            Page::Mentions => "Mentions",
            Page::SevenTv => "7TV",
            Page::Advanced => "Advanced",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Page::Accounts => "users",
            Page::Appearance => "palette",
            Page::Chat => "message-square",
            Page::Mentions => "at-sign",
            Page::SevenTv => "sparkles",
            Page::Advanced => "wrench",
        }
    }
}

/// Open the settings window (or bring it forward) on `page`.
pub fn open_window(page: Page, login: Option<Platform>, cx: &mut App) -> Task<anyhow::Result<(AnyWindowHandle, Entity<SettingsPanel>)>> {
    let size = gpui_kit::size(px(920.), px(680.));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size, cx))),
        window_min_size: Some(gpui_kit::size(px(640.), px(420.))),
        titlebar: Some(gpui_kit::TitlebarOptions { title: Some("Settings - PeepoChat".into()), ..TitleBar::title_bar_options() }),
        ..TitleBar::window_options()
    };
    gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| SettingsPanel::new(page, login, window, cx)))
}

struct CredField {
    label: &'static str,
    hint: &'static str,
    input: Entity<InputState>,
}

pub struct SettingsPanel {
    page: Page,
    creds: Vec<CredField>,
    /// Shared mention words, comma separated.
    mention_words: Entity<InputState>,
    /// Each account's own mention words, by (platform, user id).
    account_words: HashMap<(Platform, String), Entity<InputState>>,
    /// Result of the last theme action, shown under the theme list.
    theme_note: Option<(bool, String)>,
    editor: Option<(Entity<ThemeEditor>, Subscription)>,
    login_state: Option<(Platform, LoginState)>,
    _subs: Vec<Subscription>,
    _task: Option<Task<()>>,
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
        let c = config::config().read().credentials.clone();
        let mut subs = Vec::new();
        let mut field = |label, hint, value: String, secret: bool, subs: &mut Vec<Subscription>| {
            let input = cx.new(|cx| {
                let mut s = InputState::new(window, cx).placeholder(hint);
                if secret {
                    s = s.masked(true);
                }
                s.default_value(value)
            });
            subs.push(cx.subscribe(&input, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    this.save_inputs(cx);
                }
            }));
            CredField { label, hint, input }
        };
        let creds = vec![
            field("Twitch client ID", "Public client ID from dev.twitch.tv (Device Code flow)", c.twitch_client_id, false, &mut subs),
            field("YouTube API key", "Google Cloud API key with YouTube Data API v3 enabled", c.youtube_api_key, true, &mut subs),
            field("Google OAuth client ID", "Desktop OAuth client for sending YouTube messages", c.google_client_id, false, &mut subs),
            field("Google OAuth client secret", "Secret for the desktop OAuth client", c.google_client_secret, true, &mut subs),
            field("Kick client ID", "From kick.com developer settings", c.kick_client_id, false, &mut subs),
            field("Kick client secret", "Kick app secret", c.kick_client_secret, true, &mut subs),
        ];
        let words = config::config().read().settings.mention_words.join(", ");
        let mention_words = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. dan, danny").default_value(words));
        subs.push(cx.subscribe(&mention_words, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Blur | InputEvent::PressEnter { .. } | InputEvent::Change) {
                this.save_inputs(cx);
            }
        }));
        let mut this = Self { page, creds, mention_words, account_words: HashMap::new(), theme_note: None, editor: None, login_state: None, _subs: subs, _task: None };
        if let Some(p) = login {
            this.login(p, cx);
        }
        this
    }

    pub fn set_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.save_inputs(cx);
        self.page = page;
        cx.notify();
    }

    fn save_inputs(&self, cx: &mut Context<Self>) {
        let v: Vec<String> = self.creds.iter().map(|f| f.input.read(cx).value().trim().to_string()).collect();
        let words = split_words(&self.mention_words.read(cx).value());
        let per_account: Vec<((Platform, String), Vec<String>)> = self.account_words.iter().map(|(k, i)| (k.clone(), split_words(&i.read(cx).value()))).collect();
        {
            let mut cfg = config::config().write();
            cfg.settings.mention_words = words;
            for ((platform, id), words) in per_account {
                if let Some(a) = cfg.accounts.list.iter_mut().find(|a| a.platform == platform && a.user_id == id) {
                    a.mention_words = words;
                }
            }
            let c = &mut cfg.credentials;
            c.twitch_client_id = v[0].clone();
            c.youtube_api_key = v[1].clone();
            c.google_client_id = v[2].clone();
            c.google_client_secret = v[3].clone();
            c.kick_client_id = v[4].clone();
            c.kick_client_secret = v[5].clone();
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
        config::config().write().accounts.remove(platform, user_id);
        config::save();
        cx.emit(SettingsEvent::AccountsChanged);
        cx.notify();
    }

    fn toggle(label: &'static str, desc: &'static str, value: bool, set: fn(&mut Settings, bool), cx: &mut Context<Self>) -> impl IntoElement {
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
                    .child(div().text_size(px(11.5)).text_color(c(p.muted)).child(desc)),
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
            list = list.child(card().text_size(px(12.5)).text_color(c(p.muted)).child("You're not signed in anywhere. Chats are read-only until you sign in; add an account below."));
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
                                    .child(div().text_size(px(11.5)).text_color(c(p.muted)).child(format!("{} · @{}", a.platform.label(), a.login))),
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
        for platform in [Platform::Twitch, Platform::Kick, Platform::YouTube] {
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
                                let _ = open::that(&url);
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
            .child(page_title("Accounts", "Sign in to chat. You can add several accounts on the same platform and pick which one you chat as; in merged chats the selector next to the message box picks the platform."))
            .child(list)
            .child(section("Add an account"))
            .child(add)
            .children(status)
            .child(note("Mention words on an account only count in chats on that account's platform. Words that should count everywhere go on the Mentions page."))
    }

    fn page_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        use crate::ui::theme;
        if let Some((editor, _)) = &self.editor {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .gap_3()
                .child(page_title("Theme editor", "Edits a copy of the current theme. The preview shows your changes; the app keeps its theme until you save."))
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
                _ if entry.name == theme::SYSTEM_THEME => vec![0x0F1013FF, 0x8B7BFFFF, 0xFAFAFBFF, 0x6B5BE6FF],
                (None, Some(t)) => vec![t.colors.bg, t.colors.panel, t.colors.accent, t.colors.text],
                _ => entry
                    .path
                    .as_ref()
                    .and_then(|path| std::fs::read_to_string(path).ok())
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
                    .when(selected, |d| d.child(icon("check", 15., p.accent))),
            );
        }
        let theme_note = self.theme_note.clone();
        let _ = window;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(page_title("Appearance", "Pick a theme, or make your own in the editor."))
            .child(rows)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button("theme-edit", "Open theme editor", true).on_click(cx.listener(|this, _, window, cx| this.open_editor(window, cx))))
                    .child(button("theme-copy", "Copy to share", false).on_click(cx.listener(|this, _, _, cx| {
                        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(theme::export_current()));
                        this.theme_note = Some((true, "Theme copied. Anyone can paste it with Paste theme.".into()));
                        cx.notify();
                    })))
                    .child(button("theme-paste", "Paste theme", false).on_click(cx.listener(|this, _, _, cx| {
                        let text = cx.read_from_clipboard().and_then(|c| c.text()).unwrap_or_default();
                        this.theme_note = Some(match theme::import(&text) {
                            Ok(name) => (true, format!("Imported and switched to {name}.")),
                            Err(e) => (false, format!("The clipboard does not hold a valid theme: {e}")),
                        });
                        config::save();
                        theme::sync_kit(cx);
                        cx.refresh_windows();
                    })))
                    .child(button("theme-folder", "Open themes folder", false).on_click(|_, _, _| {
                        let dir = crate::ui::theme::themes_dir();
                        let _ = std::fs::create_dir_all(&dir);
                        let _ = open::that(dir);
                    })),
            )
            .when_some(theme_note, |d, (ok, text)| d.child(div().text_size(px(12.)).text_color(if ok { c(p.muted) } else { c(p.danger) }).child(text)))
            .child(note("Themes are JSON files in the themes folder covering colours, fonts and spacing; edits to a file there show up live. A theme can start with \"base\": \"Classic Compact\" and list only what it changes."))
            .into_any_element()
    }

    fn page_chat(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = config::config().read().settings.clone();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(page_title("Chat", "How messages look and what they show."))
            .child(Self::toggle("Timestamps", "Show the time next to each message", s.show_timestamps, |s, v| s.show_timestamps = v, cx))
            .child(Self::toggle("Platform icons", "Mark which platform each chatter is on in merged chats", s.show_platform_icons, |s, v| s.show_platform_icons = v, cx))
            .child(Self::toggle("Animated emotes", "Play GIF and animated WebP emotes", s.animate_emotes, |s, v| s.animate_emotes = v, cx))
            .child(Self::toggle("Link previews", "Show titles and details for links (contacts the linked site)", s.link_previews, |s, v| s.link_previews = v, cx))
            .child(Self::toggle("Inline audio player", "Play .mp3, .ogg and .wav links right in chat", s.inline_audio, |s, v| s.inline_audio = v, cx))
    }

    fn page_mentions(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = cx;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(page_title(
                "Mentions",
                "Messages that @ you, use your name or one of your mention words are highlighted and collected on the Mentions page (the @ button in the sidebar).",
            ))
            .child(
                card()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(div().text_size(px(13.)).child("Mention words for every chat"))
                    .child(div().text_size(px(12.)).text_color(c(pal().muted)).child("Count in chats on any platform, credited to the account you chat as there. Separate words with commas."))
                    .child(Input::new(&self.mention_words)),
            )
            .child(note("Your account names count automatically, but only on their own platform: your Twitch name isn't a mention in a Kick chat. Each account can have its own extra words on the Accounts page."))
    }

    fn page_seventv(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = config::config().read().settings.clone();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(page_title("7TV", "Emotes, name paints and badges from 7TV."))
            .child(Self::toggle("Name paints", "Show 7TV name paints, and let other 7TV users see yours when you chat", s.seventv_paints, |s, v| s.seventv_paints = v, cx))
            .child(Self::toggle("Live emote updates", "Apply 7TV emote changes in real time", s.seventv_live_updates, |s, v| s.seventv_live_updates = v, cx))
    }

    fn page_advanced(&mut self) -> impl IntoElement {
        let mut creds = div().flex().flex_col().gap_3();
        for f in &self.creds {
            creds = creds.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_size(px(12.5)).text_color(c(pal().text_dim)).child(f.label))
                    .child(Input::new(&f.input))
                    .child(div().text_size(px(11.)).text_color(c(pal().faint)).child(f.hint)),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(page_title(
                "Developer credentials",
                "These identify the app to each platform. Builds can include them; anything here overrides the built-in ones, and PEEPOCHAT_* environment variables override both. Reading Twitch and Kick chat needs none.",
            ))
            .child(card().child(creds))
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
        for page in Page::ALL {
            let on = page == self.page;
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
                    .on_click(cx.listener(move |this, _, _, cx| this.set_page(page, cx)))
                    .child(icon(page.icon(), 15., if on { p.accent } else { p.muted }))
                    .child(page.label()),
            );
        }

        let editing = self.page == Page::Appearance && self.editor.is_some();
        let content: gpui_kit::AnyElement = match self.page {
            Page::Accounts => self.page_accounts(window, cx).into_any_element(),
            Page::Appearance => self.page_appearance(window, cx),
            Page::Chat => self.page_chat(cx).into_any_element(),
            Page::Mentions => self.page_mentions(cx).into_any_element(),
            Page::SevenTv => self.page_seventv(cx).into_any_element(),
            Page::Advanced => self.page_advanced().into_any_element(),
        };
        let body = if editing {
            // The editor scrolls its own column.
            div().flex_1().min_w_0().h_full().p_5().child(content).into_any_element()
        } else {
            div().id("settings-content").flex_1().min_w_0().h_full().overflow_y_scroll().child(div().max_w(px(720.)).p_5().pb_8().child(content)).into_any_element()
        };

        div()
            .id("settings-window")
            .size_full()
            .flex()
            .flex_col()
            .bg(c(p.bg))
            .text_color(c(p.text))
            .text_size(px(l.ui_font_size))
            .font_family(SharedString::from(t.fonts.ui.clone()))
            .child(titlebar)
            .child(div().flex_1().min_h_0().flex().child(nav).child(body))
    }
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
        .child(div().text_size(px(12.5)).text_color(c(pal().muted)).child(desc))
}

fn section(title: &'static str) -> impl IntoElement {
    div().pt_2().text_size(px(11.)).font_weight(FontWeight::BOLD).text_color(c(pal().muted)).child(title.to_uppercase())
}

fn note(text: &'static str) -> impl IntoElement {
    div().text_size(px(11.5)).text_color(c(pal().faint)).child(text)
}
