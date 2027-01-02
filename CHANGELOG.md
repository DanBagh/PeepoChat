# Changelog

All notable changes to PeepoChat are listed here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0-preview.14] - 2027-01-02

### Fixed

- On a Mac, adding a channel, the emote picker and the channel search no longer close as soon as they open.

## [0.1.0-preview.13] - 2027-01-01

### Added

- Channel points: your balance is next to the message box on Twitch, and clicking it opens the channel's rewards to redeem. This takes one extra sign-in, which Twitch doesn't officially support.
- In the desktop app, paste an image or video into the message box to upload it. You see its progress, and its link is put in the message box. Choose the host (Catbox, Litterbox, your Zipline or any other of your own), or turn it off, in Settings > Chat.
- Click an unban request to see that person's messages in the chat, including when they were banned. Answer there and go on to the next one.
- Timeouts and bans show among the older messages on a user card.
- Scrolling with the middle mouse button works everywhere, not only in chats.

### Changed

- An open thread sits right on top of the message box, like a small split, instead of floating over the chat.

## [0.1.0-preview.12] - 2027-01-01

### Added

- Drag the Mentions button onto a chat to keep mentions open in a split of their own.
- Pin a split to keep its chat in view. Picking another chat then replaces one that isn't pinned.
- Search in Settings, also with Ctrl+F.
- Any colour for a highlight, from a colour picker.
- An option to stop dimming older messages, in Settings > Chat.
- Select all and Select defaults in Settings > Badges.
- An option to send the same message twice in a row on Twitch, in Settings > Chat.
- Channel point redeems show in Twitch and Kick chats, with the reward's name and, on Twitch, its price. They can be turned off in Settings > Chat.
- A button on open polls and predictions that takes you to where you can vote, as Twitch and Kick only allow it on their own pages.

### Changed

- Of the badges from other apps, only those from 7TV, FrankerFaceZ and BetterTTV show until you turn on more.
- A thread opens just above the message box instead of covering the whole chat.
- Selected text is one even highlight, without gaps between words.
- A highlight for a chatter gives its colour before one for their badge.
- Saving splits as a layout moved from the sidebar to the title bar.
- Settings line up along one edge, with more even spacing.

### Fixed

- PeepoChat uses less memory: pictures you haven't seen for a while are let go.
- Chats reconnect when the computer wakes up, and fetch what was said in the meantime.
- After a ban on Twitch the chat can still be read, and an unban no longer leaves it silent.
- The moderator panel has a button to sign in again when a permission is missing.

## [0.1.0-preview.11] - 2026-12-31

### Added

- Translate a whole chat as it comes in, or have your own messages sent in another language. Both are per chat: right-click its header and pick Translation.
- Cosmetic news also covers Twitch emotes, BadgeHQ, BetterTTV and FrankerFaceZ, with the real dates for Twitch badges. Click one to open its page.

### Changed

- Emotes, badges, paints and avatars are kept between runs, so they show right away after a restart.
- With names on and the sidebar on top or bottom, chats go onto more rows instead of scrolling sideways.
- Mentions and your account take up less of the sidebar.

### Fixed

- Long lines in Japanese, Chinese and other languages without spaces wrap instead of running off the edge.
- Translations no longer garble < and &.

## [0.1.0-preview.10] - 2026-12-31

### Added

- Streamers' names wear their 7TV paint in the chat's header, in the cards you get by hovering, and in the sidebar when it lists names.
- Badges from Chatterino, Homies, BadgeHQ and two dozen more apps, each of which can be turned off in Settings > Badges.
- Pick the 7TV paint and badge you wear in Settings > 7TV, and your BadgeHQ badge in Settings > Badges.
- Highlights for badges, emotes, and events like raids, gifts and first messages. Each can have its own sound, leave out some chats, and several that match one message add up.
- Your own commands, in Settings > Commands. They can fill in words you type and things like the stream's title, run built-in commands, and show when right-clicking a message.
- Polls, predictions and pinned messages show above the chat on Twitch and Kick. Click one to see more.
- Click the viewer count to see who's in the chat. On Twitch the list comes from tackling.cc.
- Translate a message with Microsoft from its right-click menu, into the language you pick in Settings.
- Splits can be stacked: drag a chat to the top or bottom of another, or use the new button in the title bar.

### Changed

- A folder goes away when taking a chat out of it leaves only one behind.
- Mentions keep their links, emotes, badges and replies after a restart, also from chats you've closed, and have the same right-click menu as chat.
- Replying puts the cursor in the message box.
- The sidebar is as wide as the longest name when it lists names.
- New folders have no name until you give them one.
- YouTube names show without the @.
- The moderator panel's tooltips say what each button does.

### Fixed

- Tooltips show in the moderator panel and other pop-ups.

## [0.1.0-preview.9] - 2026-12-27

### Added

- Text in chats and user cards can be selected with the mouse, across as many messages as you like, and copied with Ctrl+C or from the right-click menu. Double-click selects a word, triple-click a message. The chat holds still while you select.

### Fixed

- The reply and copy buttons, and anything else lit up under the mouse, no longer stay after the mouse leaves the window on Windows.

## [0.1.0-preview.8] - 2026-12-27

### Changed

- Emotes that contain what you're typing show in a strip above the message box, without needing a `:`. Left and right move through it, Enter picks, and Tab shows which one it put in.
- With the sidebar on top or bottom, the button to hide it sits beside the chat like on the other sides: before the first chat's name, or next to the message box.

### Fixed

- Messages that arrive while a channel is still loading get their emotes and badges once those are ready.
- Twitch emotes show in your own messages, and completion knows them without opening the emote picker first.
- 7TV name paints and badges show for everyone who has one, not only people whose 7TV extension checked in while you were watching.

## [0.1.0-preview.7] - 2026-12-27

### Added

- Sounds for mentions and for channels going live: the system's, one of three built in, your own file, or none, with a volume. In Settings > Chat.
- Choose which chats tell you when they go live, when adding one or from its right-click menu.
- Marks on the chat scrollbar where someone mentioned or replied to you.

### Changed

- Completion works like Chatterino's. The list opens on `:` and `@`, the arrow keys move through it, and Enter or Tab picks. Tab after a plain word fills in the best match, and pressing it again goes to the next.
- Messages that mention or reply to you stand out more.

### Fixed

- Replies to you count as mentions, so they are highlighted and notify you.
- Short names no longer break onto two lines.
- The up arrow no longer swaps your message for an old one while an emote list is open.

## [0.1.0-preview.6] - 2026-12-27

### Added

- Desktop notifications for mentions, with a bell on each highlight. Clicking one opens the message.
- An option to keep PeepoChat running after its window is closed, so notifications still come, and to start it with Windows.
- What's new, in Settings > About.
- Chat modes (slow, followers only and so on) show in the chat header on Twitch and Kick.
- A moderator panel for chats you moderate: chat modes, unban requests, messages held by AutoMod, clearing chat, and nuke, which acts on everyone who just said a phrase. Kick and YouTube show only what they allow other apps to do.
- Bans and timeouts on YouTube.
- Commands for all of it, such as /mod, /nuke and /slow. /help lists them.
- The Twitch channels you follow, live ones first, when adding a chat.
- Ignored messages can be blurred until clicked instead of hidden, and so can single emotes, from their right-click menu.
- Anonymous mode: read Twitch chat without being in the viewer list, and still chat as yourself.
- Adding, removing and renaming 7TV emotes from the right-click menu of an emote or a 7TV link, once your 7TV account is connected in Settings > 7TV.
- Cosmetic news, in Settings: new 7TV paints, badges and global emotes, and new Twitch badges.
- New messages glide in instead of jumping. Smooth chat in Settings > Chat turns it off.
- The sidebar can list chats by name instead of icon, in Settings > Appearance.

### Changed

- Notifications on Windows are named PeepoChat instead of PowerShell.

### Fixed

- Messages sent with a conversation open are replies to it.
- Replying to a message from another platform, or on YouTube, mentions its author.

## [0.1.0-preview.5] - 2026-12-25

### Added

- The day is shown where it changes in user cards, chats and search.
- The main window reopens where you left it, at the same size.

### Fixed

- User cards open at their own size on any monitor.

## [0.1.0-preview.4] - 2026-12-24

### Added

- Click an emote in a message to add it to yours.
- Message text on the Mentions page can be selected and copied, and a button goes to the message.
- User cards have Twitch's own card for the channel, and actions that follow your role.

### Changed

- Autocomplete works like Chatterino's.
- User cards open in a smaller window.
- Less text around the app.

### Fixed

- Updating a Mac app that macOS runs from a read-only copy.
- Twitch channels no longer show as live after the stream ends.

## [0.1.0-preview.3] - 2026-12-19

### Added

- The sidebar's side and the spacing can be set in the theme editor.

### Changed

- One hover card for the whole chat header, and a one-line card for offline chats.

### Fixed

- A sidebar at the top or bottom can be shown and hidden from the title bar.
- Link cards without a picture or description stay narrow.

## [0.1.0-preview.2] - 2026-12-19

### Added

- The sidebar can go on any edge of the window.
- 12- or 24-hour times, following the system by default.
- Emoji by name in the message box, with `:name`.
- Cheermotes and their amounts in Twitch cheers.
- Up and down bring back sent messages in the message box.
- Highlights and mention words can be limited to some chats.

### Changed

- Menus, the emote picker and the add-channel dialog can extend past the window.
- Link chips are shorter and show the site's icon.
- The newest mentions are at the bottom, like a chat.
- macOS asks for the keychain password once, and keeps your answer after an update.

### Fixed

- Scrolling to the top of a chat no longer crashes the app.
- Several chats opening together no longer sign you out.
- Live Twitch and Kick messages show when they were sent.
- The add-channel dialog and submenus fit narrow windows.

## [0.1.0-preview.1] - 2026-12-16

### Added

- First preview of PeepoChat: Twitch, Kick, YouTube and TikTok chats in one app for Windows, macOS and Linux.

[Unreleased]: https://github.com/DanBagh/PeepoChat/compare/v0.1.0-preview.14...HEAD
[0.1.0-preview.14]: https://github.com/DanBagh/PeepoChat/compare/v0.1.0-preview.13...v0.1.0-preview.14
[0.1.0-preview.13]: https://github.com/DanBagh/PeepoChat/compare/v0.1.0-preview.12...v0.1.0-preview.13
[0.1.0-preview.12]: https://github.com/DanBagh/PeepoChat/compare/v0.1.0-preview.11...v0.1.0-preview.12
[0.1.0-preview.11]: https://github.com/DanBagh/PeepoChat/compare/v0.1.0-preview.10...v0.1.0-preview.11
[0.1.0-preview.10]: https://github.com/DanBagh/PeepoChat/compare/v0.1.0-preview.9...v0.1.0-preview.10
[0.1.0-preview.9]: https://github.com/DanBagh/PeepoChat/compare/v0.1.0-preview.8...v0.1.0-preview.9
[0.1.0-preview.8]: https://github.com/DanBagh/PeepoChat/compare/v0.1.0-preview.7...v0.1.0-preview.8
[0.1.0-preview.7]: https://github.com/DanBagh/PeepoChat/compare/v0.1.0-preview.6...v0.1.0-preview.7
[0.1.0-preview.6]: https://github.com/DanBagh/PeepoChat/compare/v0.1.0-preview.5...v0.1.0-preview.6
[0.1.0-preview.5]: https://github.com/DanBagh/PeepoChat/compare/v0.1.0-preview.4...v0.1.0-preview.5
[0.1.0-preview.4]: https://github.com/DanBagh/PeepoChat/compare/v0.1.0-preview.3...v0.1.0-preview.4
[0.1.0-preview.3]: https://github.com/DanBagh/PeepoChat/compare/v0.1.0-preview.2...v0.1.0-preview.3
[0.1.0-preview.2]: https://github.com/DanBagh/PeepoChat/compare/v0.1.0-preview.1...v0.1.0-preview.2
[0.1.0-preview.1]: https://github.com/DanBagh/PeepoChat/releases/tag/v0.1.0-preview.1
