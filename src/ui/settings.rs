//! Settings & accounts panel.

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::{
    Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Task, Window, div, prelude::*, px,
};

use crate::auth::{self, DeviceCodePrompt};
use crate::config::{self, Settings};
use crate::model::Platform;
use crate::ui::theme::*;
use crate::ui::widgets::{button, icon, platform_glyph};

pub enum SettingsEvent {
    Close,
    AccountsChanged,
}

struct CredField {
    label: &'static str,
    hint: &'static str,
    input: Entity<InputState>,
}

pub struct SettingsPanel {
    creds: Vec<CredField>,
    /// Extra words that count as mentions, comma separated.
    mention_words: Entity<InputState>,
    /// Result of the last theme action, shown under the theme list.
    theme_note: Option<(bool, String)>,
    login_state: Option<(Platform, LoginState)>,
    _task: Option<Task<()>>,
}

enum LoginState {
    Waiting,
    Code(DeviceCodePrompt),
    Error(String),
}

impl EventEmitter<SettingsEvent> for SettingsPanel {}

impl SettingsPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let c = config::config().read().credentials.clone();
        let mut field = |label, hint, value: String, secret: bool| {
            let input = cx.new(|cx| {
                let mut s = InputState::new(window, cx).placeholder(hint);
                if secret {
                    s = s.masked(true);
                }
                s.default_value(value)
            });
            CredField { label, hint, input }
        };
        let creds = vec![
            field("Twitch client ID", "Public client ID from dev.twitch.tv (Device Code flow)", c.twitch_client_id, false),
            field("YouTube API key", "Google Cloud API key with YouTube Data API v3 enabled", c.youtube_api_key, true),
            field("Google OAuth client ID", "Desktop OAuth client for sending YouTube messages", c.google_client_id, false),
            field("Google OAuth client secret", "Secret for the desktop OAuth client", c.google_client_secret, true),
            field("Kick client ID", "From kick.com developer settings", c.kick_client_id, false),
            field("Kick client secret", "Kick app secret", c.kick_client_secret, true),
        ];
        let words = config::config().read().settings.mention_words.join(", ");
        let mention_words = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. dan, danny").default_value(words));
        Self { creds, mention_words, theme_note: None, login_state: None, _task: None }
    }

    fn save_credentials(&self, cx: &mut Context<Self>) {
        let v: Vec<String> = self.creds.iter().map(|f| f.input.read(cx).value().trim().to_string()).collect();
        let words: Vec<String> = self.mention_words.read(cx).value().split(',').map(|w| w.trim().trim_start_matches('@').to_string()).filter(|w| !w.is_empty()).collect();
        {
            let mut cfg = config::config().write();
            cfg.settings.mention_words = words;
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
        self.save_credentials(cx);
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
        config::config().write().accounts.remove(platform, user_id);
        config::save();
        cx.emit(SettingsEvent::AccountsChanged);
        cx.notify();
    }

    fn toggle(label: &'static str, desc: &'static str, value: bool, set: fn(&mut Settings, bool), cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id(SharedString::from(label))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .py_1p5()
            .cursor_pointer()
            .on_click(cx.listener(move |_, _, _, cx| {
                set(&mut config::config().write().settings, !value);
                config::save();
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(div().text_size(px(13.)).text_color(c(pal().text)).child(label))
                    .child(div().text_size(px(11.5)).text_color(c(pal().muted)).child(desc)),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(34.))
                    .h(px(20.))
                    .rounded_full()
                    .p(px(2.))
                    .bg(if value { c(pal().accent) } else { c(pal().elevated_2) })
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

    fn theme_section(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::ui::theme;
        let p = pal();
        let current = config::config().read().settings.theme.clone();
        let mut rows = div().flex().flex_col().gap_1();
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
                    .px_2()
                    .py_1p5()
                    .rounded(px(lay().radius))
                    .border_1()
                    .border_color(if selected { c(p.accent) } else { c(p.border_soft) })
                    .when(selected, |d| d.bg(c(p.accent_soft)))
                    .cursor_pointer()
                    .hover(|s| s.bg(c(p.hover)))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_theme(name.clone(), cx)))
                    .child(div().flex().flex_none().rounded(px(4.)).overflow_hidden().border_1().border_color(c(p.border)).children(
                        swatches.into_iter().map(|col| div().w(px(12.)).h(px(22.)).bg(c(col))),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_size(px(13.)).text_color(c(p.text)).child(entry.name.clone()))
                            .when(!sub.is_empty(), |d| d.child(div().truncate().text_size(px(11.)).text_color(c(p.muted)).child(sub))),
                    )
                    .when(selected, |d| d.child(icon("check", 15., p.accent))),
            );
        }
        let note = self.theme_note.clone();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(rows)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button("theme-edit", "Customize", false).on_click(cx.listener(|this, _, _, cx| {
                        this.theme_note = Some(match theme::customize() {
                            Ok(path) => {
                                let _ = open::that(&path);
                                (true, format!("Editing {}. Changes apply live when you save the file.", path.display()))
                            }
                            Err(e) => (false, format!("Could not create the theme file: {e:#}")),
                        });
                        config::save();
                        theme::sync_kit(cx);
                        cx.refresh_windows();
                    })))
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
            .when_some(note, |d, (ok, text)| d.child(div().text_size(px(11.5)).text_color(if ok { c(p.muted) } else { c(p.danger) }).child(text)))
            .child(div().text_size(px(11.)).text_color(c(p.faint)).child(
                "Themes are JSON files covering colours, fonts and spacing. A theme can start with \"base\": \"Classic Compact\" and list only what it changes.",
            ))
    }

    fn account_row(&self, platform: Platform, cx: &mut Context<Self>) -> impl IntoElement {
        let accounts: Vec<config::Account> = config::config().read().accounts.list.iter().filter(|a| a.platform == platform).cloned().collect();
        let mut row = div()
            .flex()
            .flex_col()
            .gap_1p5()
            .p_3()
            .rounded(px(10.))
            .bg(c(pal().elevated));
        let top = div()
            .flex()
            .items_center()
            .gap_2()
            .child(platform_glyph(platform, 18.))
            .child(div().flex_1().text_size(px(13.)).text_color(c(pal().text)).child(if accounts.is_empty() {
                format!("{} — not signed in (read-only)", platform.label())
            } else {
                platform.label().to_string()
            }))
            .child(
                button(SharedString::from(format!("login-{}", platform.label())), if accounts.is_empty() { "Sign in" } else { "Add account" }, accounts.is_empty())
                    .on_click(cx.listener(move |this, _, _, cx| this.login(platform, cx))),
            );
        row = row.child(top);
        for a in accounts {
            let active = config::is_active(&a);
            let uid = a.user_id.clone();
            row = row.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl(px(26.))
                    .child(div().flex_1().text_size(px(12.5)).text_color(c(if active { pal().text } else { pal().text_dim })).child(a.display_name.clone()))
                    .when(active, |d| d.child(div().text_size(px(11.)).text_color(c(pal().accent)).child("chatting as")))
                    .child(button(SharedString::from(format!("logout-{}-{}", platform.label(), a.user_id)), "Sign out", false).on_click(cx.listener(
                        move |this, _, _, cx| this.logout(platform, &uid, cx),
                    ))),
            );
        }
        if let Some((p, state)) = &self.login_state {
            if *p == platform {
                row = row.child(match state {
                    LoginState::Waiting => div().text_size(px(12.)).text_color(c(pal().muted)).child("Waiting for the browser…"),
                    LoginState::Code(prompt) => div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .text_size(px(12.5))
                        .text_color(c(pal().text_dim))
                        // The browser page already has the code filled in, so only a hint is shown
                        // here: safe to have on stream, still enough to check it's the same login.
                        .child("Approve PeepoChat in the browser window that just opened.")
                        .child(div().text_color(c(pal().muted)).child({
                            let tail: String = prompt.user_code.chars().rev().take(2).collect::<Vec<_>>().into_iter().rev().collect();
                            format!("The code there should end in {tail}.")
                        }))
                        .child({
                            let url = prompt.verification_uri.clone();
                            div()
                                .id("reopen-login")
                                .text_color(c(pal().accent))
                                .cursor_pointer()
                                .hover(|s| s.underline())
                                .on_click(move |_, _, _| {
                                    let _ = open::that(&url);
                                })
                                .child("Open it again")
                        }),
                    LoginState::Error(e) => div().text_size(px(12.)).text_color(c(pal().danger)).child(e.clone()),
                });
            }
        }
        row
    }
}

impl Render for SettingsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = config::config().read().settings.clone();

        let mut creds = div().flex().flex_col().gap_2();
        for f in &self.creds {
            creds = creds.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_size(px(12.)).text_color(c(pal().text_dim)).child(f.label))
                    .child(Input::new(&f.input))
                    .child(div().text_size(px(11.)).text_color(c(pal().faint)).child(f.hint)),
            );
        }

        div()
            .id("settings-panel")
            // Clicking anywhere outside the panel closes it, like the X.
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.save_credentials(cx);
                cx.emit(SettingsEvent::Close);
            }))
            .w(px(620.))
            .max_w_full()
            .max_h(px(720.))
            .max_h_full()
            .overflow_y_scroll()
            .bg(c(pal().panel))
            .border_1()
            .border_color(c(pal().border))
            .rounded(px(14.))
            .shadow_lg()
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_size(px(18.)).font_weight(FontWeight::BOLD).text_color(c(pal().text)).child("Settings"))
                    .child(
                        div()
                            .id("settings-close")
                            .cursor_pointer()
                            .p_1()
                            .rounded(px(5.))
                            .hover(|s| s.bg(c(pal().hover)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.save_credentials(cx);
                                cx.emit(SettingsEvent::Close);
                            }))
                            .child(icon("x", 16., pal().muted)),
                    ),
            )
            .child(section("Accounts"))
            .child(div().text_size(px(12.)).text_color(c(pal().muted)).child(
                "Log in on any platform to chat there. In merged rooms, pick which platform you send from with the selector next to the message box.",
            ))
            .child(self.account_row(Platform::Twitch, cx))
            .child(self.account_row(Platform::Kick, cx))
            .child(self.account_row(Platform::YouTube, cx))
            .child(section("Theme"))
            .child(self.theme_section(cx))
            .child(section("Chat"))
            .child(Self::toggle("Timestamps", "Show the time next to each message", s.show_timestamps, |s, v| s.show_timestamps = v, cx))
            .child(Self::toggle("Platform icons", "Mark which platform each chatter is on in merged chats", s.show_platform_icons, |s, v| s.show_platform_icons = v, cx))
            .child(Self::toggle("Animated emotes", "Play GIF / animated WebP emotes", s.animate_emotes, |s, v| s.animate_emotes = v, cx))
            .child(Self::toggle("Link previews", "Show titles and details for links (contacts the linked site)", s.link_previews, |s, v| s.link_previews = v, cx))
            .child(Self::toggle("Inline audio player", "Play .mp3 / .ogg / .wav links right in chat", s.inline_audio, |s, v| s.inline_audio = v, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_size(px(13.)).child("Mention words"))
                    .child(div().text_size(px(12.)).text_color(c(pal().muted)).child("Nicknames or other words that count as mentioning you, besides your account names. Separate with commas. Matching messages are highlighted and collected on the Mentions page."))
                    .child(Input::new(&self.mention_words)),
            )
            .child(section("7TV"))
            .child(Self::toggle("Name paints", "Show 7TV name paints, and let other 7TV users see yours when you chat", s.seventv_paints, |s, v| s.seventv_paints = v, cx))
            .child(Self::toggle("Live emote updates", "Apply 7TV emote changes in real time", s.seventv_live_updates, |s, v| s.seventv_live_updates = v, cx))
            .child(section("Developer credentials"))
            .child(div().text_size(px(12.)).text_color(c(pal().muted)).child(
                "These identify the app to each platform. Reading Twitch and Kick chat needs none; YouTube needs an API key. Env vars PEEPOCHAT_* override these.",
            ))
            .child(creds)
    }
}

fn section(title: &'static str) -> impl IntoElement {
    div()
        .pt_1()
        .text_size(px(11.))
        .font_weight(FontWeight::BOLD)
        .text_color(c(pal().muted))
        .child(title.to_uppercase())
}
