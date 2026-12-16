//! The protobuf messages of TikTok's webcast chat socket.
//!
//! Each type below decodes only the fields PeepoChat shows and skips the rest.
//! The numbers in the comments are TikTok's field numbers.

/// A field's value. Fixed-width fields are skipped, so they carry nothing.
#[derive(Clone, Copy)]
enum Value<'a> {
    Int(u64),
    Bytes(&'a [u8]),
    Fixed,
}

/// More fields than this in one message means the data isn't a message.
const FIELD_LIMIT: usize = 8192;

fn read_varint(buf: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for i in 0..10u32 {
        let byte = *buf.get(*at)?;
        *at += 1;
        // A u64 has one bit left for the tenth byte.
        if i == 9 && byte > 1 {
            return None;
        }
        value |= u64::from(byte & 0x7F) << (7 * i);
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

fn write_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let low = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(low);
            return;
        }
        out.push(low | 0x80);
    }
}

/// Calls `on_field` with each field of `buf` in order. `None` if `buf` is not
/// a well-formed message (fields already visited stay visited).
fn visit<'a>(buf: &'a [u8], mut on_field: impl FnMut(u32, Value<'a>)) -> Option<()> {
    let mut at = 0;
    let mut count = 0;
    while at < buf.len() {
        count += 1;
        if count > FIELD_LIMIT {
            return None;
        }
        let key = read_varint(buf, &mut at)?;
        let number = u32::try_from(key >> 3).ok().filter(|n| (1..1 << 29).contains(n))?;
        let value = match key & 7 {
            0 => Value::Int(read_varint(buf, &mut at)?),
            2 => {
                let len = usize::try_from(read_varint(buf, &mut at)?).ok()?;
                let end = at.checked_add(len).filter(|end| *end <= buf.len())?;
                let bytes = &buf[at..end];
                at = end;
                Value::Bytes(bytes)
            }
            wire @ (1 | 5) => {
                at += if wire == 1 { 8 } else { 4 };
                if at > buf.len() {
                    return None;
                }
                Value::Fixed
            }
            _ => return None,
        };
        on_field(number, value);
    }
    Some(())
}

/// Integers of a repeated field, sent packed (one length-delimited run) or one by one.
fn push_ints(into: &mut Vec<u64>, value: Value) {
    match value {
        Value::Int(v) => into.push(v),
        Value::Bytes(run) => {
            let mut at = 0;
            while let Some(v) = (at < run.len()).then(|| read_varint(run, &mut at)).flatten() {
                into.push(v);
            }
        }
        Value::Fixed => {}
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Builds a message, field by field.
#[derive(Default)]
pub struct Writer(Vec<u8>);

impl Writer {
    fn key(&mut self, number: u32, wire: u64) {
        write_varint(&mut self.0, (u64::from(number) << 3) | wire);
    }

    pub fn int(mut self, number: u32, value: u64) -> Self {
        self.key(number, 0);
        write_varint(&mut self.0, value);
        self
    }

    pub fn bytes(mut self, number: u32, value: &[u8]) -> Self {
        self.key(number, 2);
        write_varint(&mut self.0, value.len() as u64);
        self.0.extend_from_slice(value);
        self
    }

    #[cfg(test)]
    pub fn packed(self, number: u32, values: &[u64]) -> Self {
        let mut run = Vec::new();
        for v in values {
            write_varint(&mut run, *v);
        }
        self.bytes(number, &run)
    }

    pub fn build(self) -> Vec<u8> {
        self.0
    }
}

// ---------------------------------------------------------------------------
// Socket frames
// ---------------------------------------------------------------------------

/// A socket frame (`PushFrame`): 2 log id, 6 encoding, 7 type, 8 payload.
#[derive(Debug, Default)]
pub struct Frame<'a> {
    pub log_id: u64,
    pub kind: &'a [u8],
    pub payload: &'a [u8],
}

impl<'a> Frame<'a> {
    pub fn decode(buf: &'a [u8]) -> Option<Self> {
        let mut frame = Frame::default();
        visit(buf, |n, v| match (n, v) {
            (2, Value::Int(id)) => frame.log_id = id,
            (7, Value::Bytes(b)) => frame.kind = b,
            (8, Value::Bytes(b)) => frame.payload = b,
            _ => {}
        })?;
        Some(frame)
    }

    pub fn encode(kind: &str, payload: &[u8], log_id: u64) -> Vec<u8> {
        Writer::default().int(2, log_id).bytes(6, b"pb").bytes(7, kind.as_bytes()).bytes(8, payload).build()
    }
}

/// What a `msg` frame carries (`Response`): 1 messages, 5 ack data, 9 wants an
/// ack, 11 the messages are backlog.
#[derive(Debug, Default)]
pub struct Response<'a> {
    pub messages: Vec<&'a [u8]>,
    pub ack_data: &'a [u8],
    pub wants_ack: bool,
    pub backlog: bool,
}

impl<'a> Response<'a> {
    pub fn decode(buf: &'a [u8]) -> Option<Self> {
        let mut r = Response::default();
        visit(buf, |n, v| match (n, v) {
            (1, Value::Bytes(b)) => r.messages.push(b),
            (5, Value::Bytes(b)) => r.ack_data = b,
            (9, Value::Int(x)) => r.wants_ack = x != 0,
            (11, Value::Int(x)) => r.backlog = x != 0,
            _ => {}
        })?;
        Some(r)
    }
}

/// One message of a response (`Message`): 1 method, 2 payload, 3 id, 6 backlog.
#[derive(Debug, Default)]
pub struct Envelope<'a> {
    pub method: String,
    pub payload: &'a [u8],
    pub id: u64,
    pub backlog: bool,
}

impl<'a> Envelope<'a> {
    pub fn decode(buf: &'a [u8]) -> Option<Self> {
        let mut e = Envelope::default();
        visit(buf, |n, v| match (n, v) {
            (1, Value::Bytes(b)) => e.method = text(b),
            (2, Value::Bytes(b)) => e.payload = b,
            (3, Value::Int(x)) => e.id = x,
            (6, Value::Int(x)) => e.backlog = x != 0,
            _ => {}
        })?;
        Some(e)
    }
}

/// Field 1 of every payload (`Common`): 2 message id, 3 room id, 4 sent at (seconds).
#[derive(Debug, Default, Clone, Copy)]
pub struct Common {
    pub id: u64,
    pub room_id: u64,
    pub sent_at: u64,
}

impl Common {
    pub fn of_payload(payload: &[u8]) -> Common {
        let mut header: &[u8] = &[];
        let _ = visit(payload, |n, v| {
            if let (1, Value::Bytes(b)) = (n, v) {
                header = b;
            }
        });
        let mut c = Common::default();
        let ok = visit(header, |n, v| match (n, v) {
            (2, Value::Int(x)) => c.id = x,
            (3, Value::Int(x)) => c.room_id = x,
            (4, Value::Int(x)) => c.sent_at = x,
            _ => {}
        });
        if ok.is_some() { c } else { Common::default() }
    }
}

// ---------------------------------------------------------------------------
// Users, badges and emotes
// ---------------------------------------------------------------------------

/// First https link of an `Image` (1 url list).
fn image_link(image: &[u8]) -> Option<String> {
    let mut links = Vec::new();
    visit(image, |n, v| {
        if let (1, Value::Bytes(b)) = (n, v) {
            links.push(b);
        }
    })?;
    links
        .into_iter()
        .filter_map(|b| std::str::from_utf8(b).ok())
        .find(|url| url.starts_with("https://") && url.len() <= 4096)
        .map(str::to_string)
}

/// A badge as TikTok sends it (`BadgeStruct`): 3 kind, 11 shown, 20 image
/// badge, 23 badge with text. Both badge forms have 2 image, 3 {3 text}, 4 text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Badge {
    /// 1 moderator, 4 and 7 subscriber, 8 gifter level, 10 fan club...
    pub kind: u64,
    pub image: String,
    /// The text of a badge with text (a gifter level, say).
    pub text: String,
}

impl Badge {
    /// `None` for hidden badges and badges without an image.
    fn decode(buf: &[u8]) -> Option<Badge> {
        let (mut kind, mut shown, mut plain, mut with_text) = (0, true, &[][..], &[][..]);
        visit(buf, |n, v| match (n, v) {
            (3, Value::Int(x)) => kind = x,
            (11, Value::Int(x)) => shown = x != 0,
            (20, Value::Bytes(b)) => plain = b,
            (23, Value::Bytes(b)) => with_text = b,
            _ => {}
        })?;
        if !shown {
            return None;
        }
        let has_text = !with_text.is_empty();
        let (mut image, mut label, mut nested) = (None, String::new(), &[][..]);
        visit(if has_text { with_text } else { plain }, |n, v| match (n, v) {
            (2, Value::Bytes(b)) => image = image_link(b),
            (3, Value::Bytes(b)) => nested = b,
            (4, Value::Bytes(b)) => label = text(b),
            _ => {}
        })?;
        if has_text && label.trim().is_empty() {
            let _ = visit(nested, |n, v| {
                if let (3, Value::Bytes(b)) = (n, v) {
                    label = text(b);
                }
            });
        }
        let label = if has_text { label.split_whitespace().collect::<Vec<_>>().join(" ") } else { String::new() };
        Some(Badge { kind, image: image?, text: label.chars().take(32).collect() })
    }
}

/// A chatter (`User`: 1 id, 3 nickname, 32 {2, 3 moderator flags}, 38 handle,
/// 64 badges, 1028 id as text) and their role in the room (`UserIdentity`:
/// 5 moderator, 6 host).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct User {
    pub id: String,
    pub handle: String,
    pub nickname: String,
    pub moderator: bool,
    pub host: bool,
    pub badges: Vec<Badge>,
}

/// Badges kept per chatter.
const MAX_BADGES: usize = 6;

impl User {
    pub fn decode(user: &[u8], identity: &[u8]) -> User {
        let mut u = User::default();
        let (mut id, mut id_text) = (0, String::new());
        let ok = visit(user, |n, v| match (n, v) {
            (1, Value::Int(x)) => id = x,
            (3, Value::Bytes(b)) => u.nickname = text(b).trim().to_string(),
            (32, Value::Bytes(b)) => {
                let _ = visit(b, |n, v| {
                    if let (2 | 3, Value::Int(x)) = (n, v) {
                        u.moderator |= x != 0;
                    }
                });
            }
            (38, Value::Bytes(b)) => u.handle = text(b).trim().to_lowercase(),
            (64, Value::Bytes(b)) if u.badges.len() < MAX_BADGES => u.badges.extend(Badge::decode(b)),
            (1028, Value::Bytes(b)) => id_text = text(b),
            _ => {}
        });
        if ok.is_none() {
            u = User::default();
        } else {
            u.id = if id != 0 { id.to_string() } else { id_text };
        }
        let _ = visit(identity, |n, v| match (n, v) {
            (5, Value::Int(x)) => u.moderator |= x != 0,
            (6, Value::Int(x)) => u.host = x != 0,
            _ => {}
        });
        u
    }
}

/// An emote picture (`Emote`: 1 id, 2 image).
#[derive(Clone, Debug, PartialEq)]
pub struct Emote {
    pub id: String,
    pub image: String,
    /// Where it goes in the text, in UTF-16 units with each earlier emote
    /// counting as one; `None` = after the text.
    pub at: Option<u64>,
}

/// Emotes kept per message.
const MAX_EMOTES: usize = 64;

impl Emote {
    fn decode(buf: &[u8], at: Option<u64>) -> Option<Emote> {
        let (mut id, mut image) = (String::new(), None);
        visit(buf, |n, v| match (n, v) {
            (1, Value::Bytes(b)) => id = text(b),
            (2, Value::Bytes(b)) => image = image_link(b),
            _ => {}
        })?;
        Some(Emote { id, image: image?, at })
    }

    /// An emote placed in a chat message (`IndexedEmote`: 1 position, 2 emote).
    fn decode_placed(buf: &[u8]) -> Option<Emote> {
        let (mut at, mut emote) = (0, &[][..]);
        visit(buf, |n, v| match (n, v) {
            (1, Value::Int(x)) => at = x.min(1 << 20),
            (2, Value::Bytes(b)) => emote = b,
            _ => {}
        })?;
        Emote::decode(emote, Some(at))
    }
}

// ---------------------------------------------------------------------------
// Payloads
// ---------------------------------------------------------------------------

/// The payloads PeepoChat reads, by method name.
#[derive(Clone, Debug, PartialEq)]
pub enum Payload {
    /// `WebcastChatMessage`: 2 user, 3 text, 13 placed emotes, 18 identity.
    /// `WebcastEmoteChatMessage`: 2 user, 3 emotes, 5 identity.
    Chat { user: User, text: String, emotes: Vec<Emote> },
    /// `WebcastGiftMessage`: 5 count, 7 user, 9 streak over, 15 {11 kind, 16 name}, 32 identity.
    Gift { user: User, name: String, count: u64, streak_over: bool, streakable: bool },
    /// `WebcastSubNotifyMessage`: 2 user, 4 months, 8 status.
    Sub { user: User, months: u64, status: u64 },
    /// `WebcastRoomUserSeqMessage`: 3 viewers.
    Viewers(u64),
    /// `WebcastControlMessage`: 2 action.
    Control(u64),
    /// `WebcastRoomVerifyMessage`: 5 nonzero when the room was closed.
    Closed,
    /// `WebcastAccessControlMessage`: 2 present when the viewer is turned away.
    Denied,
    /// `WebcastImDeleteMessage`: 2 message ids, 3 user ids.
    Deleted { messages: Vec<u64>, users: Vec<u64> },
}

impl Payload {
    /// `None` for methods PeepoChat ignores, and for malformed payloads.
    pub fn decode(method: &str, buf: &[u8]) -> Option<Payload> {
        match method {
            "WebcastChatMessage" => {
                let (mut user, mut identity, mut words, mut emotes) = (&[][..], &[][..], String::new(), Vec::new());
                visit(buf, |n, v| match (n, v) {
                    (2, Value::Bytes(b)) => user = b,
                    (3, Value::Bytes(b)) => words = text(b),
                    (13, Value::Bytes(b)) if emotes.len() < MAX_EMOTES => emotes.extend(Emote::decode_placed(b)),
                    (18, Value::Bytes(b)) => identity = b,
                    _ => {}
                })?;
                Some(Payload::Chat { user: User::decode(user, identity), text: words, emotes })
            }
            "WebcastEmoteChatMessage" => {
                let (mut user, mut identity, mut emotes) = (&[][..], &[][..], Vec::new());
                visit(buf, |n, v| match (n, v) {
                    (2, Value::Bytes(b)) => user = b,
                    (3, Value::Bytes(b)) if emotes.len() < MAX_EMOTES => emotes.extend(Emote::decode(b, None)),
                    (5, Value::Bytes(b)) => identity = b,
                    _ => {}
                })?;
                Some(Payload::Chat { user: User::decode(user, identity), text: String::new(), emotes })
            }
            "WebcastGiftMessage" => {
                let (mut user, mut identity, mut gift) = (&[][..], &[][..], &[][..]);
                let (mut count, mut streak_over) = (0, false);
                visit(buf, |n, v| match (n, v) {
                    (5, Value::Int(x)) => count = x,
                    (7, Value::Bytes(b)) => user = b,
                    (9, Value::Int(x)) => streak_over = x != 0,
                    (15, Value::Bytes(b)) => gift = b,
                    (32, Value::Bytes(b)) => identity = b,
                    _ => {}
                })?;
                let (mut name, mut streakable) = (String::new(), false);
                let _ = visit(gift, |n, v| match (n, v) {
                    (11, Value::Int(x)) => streakable = x == 1,
                    (16, Value::Bytes(b)) => name = text(b),
                    _ => {}
                });
                Some(Payload::Gift { user: User::decode(user, identity), name, count, streak_over, streakable })
            }
            "WebcastSubNotifyMessage" => {
                let (mut user, mut months, mut status) = (&[][..], 0, 0);
                visit(buf, |n, v| match (n, v) {
                    (2, Value::Bytes(b)) => user = b,
                    (4, Value::Int(x)) => months = x,
                    (8, Value::Int(x)) => status = x,
                    _ => {}
                })?;
                Some(Payload::Sub { user: User::decode(user, &[]), months, status })
            }
            "WebcastRoomUserSeqMessage" => Some(Payload::Viewers(int_field(buf, 3)?)),
            "WebcastControlMessage" => Some(Payload::Control(int_field(buf, 2)?)),
            "WebcastRoomVerifyMessage" => (int_field(buf, 5)? != 0).then_some(Payload::Closed),
            "WebcastAccessControlMessage" => {
                let mut present = false;
                visit(buf, |n, v| present |= matches!((n, v), (2, Value::Bytes(b)) if !b.is_empty()))?;
                present.then_some(Payload::Denied)
            }
            "WebcastImDeleteMessage" => {
                let (mut messages, mut users) = (Vec::new(), Vec::new());
                visit(buf, |n, v| match n {
                    2 => push_ints(&mut messages, v),
                    3 => push_ints(&mut users, v),
                    _ => {}
                })?;
                messages.retain(|id| *id != 0);
                users.retain(|id| *id != 0);
                Some(Payload::Deleted { messages, users })
            }
            _ => None,
        }
    }
}

/// Integer field `number` of `buf` (0 when absent).
fn int_field(buf: &[u8], number: u32) -> Option<u64> {
    let mut found = 0;
    visit(buf, |n, v| {
        if let (true, Value::Int(x)) = (n == number, v) {
            found = x;
        }
    })?;
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_round_trip() {
        for v in [0u64, 1, 127, 128, 300, 1 << 35, u64::MAX] {
            let mut buf = Vec::new();
            write_varint(&mut buf, v);
            let mut at = 0;
            assert_eq!(read_varint(&buf, &mut at), Some(v));
            assert_eq!(at, buf.len());
        }
        assert_eq!(read_varint(&[0x80], &mut 0), None, "unterminated");
        assert!(visit(&[0x0A, 0x05, 0x01], |_, _| {}).is_none(), "length past the end");
        assert!(visit(&[0x0F], |_, _| {}).is_none(), "unknown wire type");
        assert!(visit(&[0x00, 0x00], |_, _| {}).is_none(), "field number 0");
    }

    #[test]
    fn badges() {
        let image = Writer::default().bytes(1, b"http://insecure").bytes(1, b"https://p16.tiktokcdn.com/b.png").build();
        let detail = Writer::default().bytes(2, &image).bytes(4, b"  Level\n 12 ").build();
        let with_text = Writer::default().int(3, 8).bytes(23, &detail).build();
        assert_eq!(
            Badge::decode(&with_text),
            Some(Badge { kind: 8, image: "https://p16.tiktokcdn.com/b.png".into(), text: "Level 12".into() })
        );
        let hidden = Writer::default().int(3, 1).int(11, 0).bytes(20, &detail).build();
        assert_eq!(Badge::decode(&hidden), None);
        let no_image = Writer::default().int(3, 1).bytes(20, b"").build();
        assert_eq!(Badge::decode(&no_image), None);
    }
}
