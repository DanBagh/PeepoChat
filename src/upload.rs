//! Putting pasted pictures and videos on a file host, for a link to send.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use gpui_kit::{ClipboardEntry, ClipboardItem, ImageFormat};
use serde::{Deserialize, Serialize};

/// Sent this much at a time, which is also how finely progress moves.
const CHUNK: usize = 64 * 1024;
/// Give up once nothing has moved for this long.
const STALLED: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Host {
    Off,
    #[default]
    Catbox,
    Litterbox,
    Custom,
}

/// Where pasted files go.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Uploads {
    pub host: Host,
    /// Your own host: where files are sent, the form field they go in, and where the link is in the answer.
    pub url: String,
    pub field: String,
    pub link: String,
    /// The site you said files may go to. Another one asks again.
    pub agreed: String,
}

impl Uploads {
    /// The site files go to.
    pub fn site(&self) -> String {
        match self.host {
            Host::Off => String::new(),
            Host::Catbox => "catbox.moe".into(),
            Host::Litterbox => "litterbox.catbox.moe".into(),
            Host::Custom => url::Url::parse(self.url.trim()).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default(),
        }
    }

    pub fn is_agreed(&self) -> bool {
        let site = self.site();
        !site.is_empty() && self.agreed == site
    }

    /// The most the host takes, in bytes.
    fn limit(&self, gif: bool) -> u64 {
        match self.host {
            Host::Catbox if gif => 20 << 20,
            Host::Catbox => 200 << 20,
            Host::Litterbox => 1 << 30,
            Host::Off | Host::Custom => u64::MAX,
        }
    }

    fn form(&self) -> (String, String, Vec<(&'static str, &'static str)>) {
        match self.host {
            Host::Litterbox => ("https://litterbox.catbox.moe/resources/internals/api.php".into(), "fileToUpload".into(), vec![("reqtype", "fileupload"), ("time", "72h")]),
            Host::Custom => {
                let field = self.field.trim();
                (self.url.trim().into(), if field.is_empty() { "file".into() } else { field.into() }, Vec::new())
            }
            Host::Off | Host::Catbox => ("https://catbox.moe/user/api.php".into(), "fileToUpload".into(), vec![("reqtype", "fileupload")]),
        }
    }
}

/// A pasted picture or video.
#[derive(Clone)]
pub struct Pasted {
    pub name: String,
    /// Its kind, as a file extension.
    ext: String,
    data: Data,
}

#[derive(Clone)]
enum Data {
    Bytes(Bytes),
    File(PathBuf),
}

const PICTURES: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "avif", "bmp", "tif", "tiff"];
const VIDEOS: &[&str] = &["mp4", "webm", "mov", "mkv", "m4v"];

impl Pasted {
    pub fn is_video(&self) -> bool {
        VIDEOS.contains(&self.ext.as_str())
    }

    pub fn file(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_lowercase();
        (PICTURES.contains(&ext.as_str()) || VIDEOS.contains(&ext.as_str())).then(|| Self { name: path.file_name().unwrap_or_default().to_string_lossy().into_owned(), ext, data: Data::File(path.into()) })
    }
}

/// The pictures and videos in a paste. None when it's text, or files of other kinds.
pub fn pasted(item: &ClipboardItem) -> Vec<Pasted> {
    let files: Vec<Pasted> = item.entries().iter().filter_map(|e| if let ClipboardEntry::ExternalPaths(p) = e { Some(p.paths()) } else { None }).flatten().filter_map(|p| Pasted::file(p)).collect();
    // Spreadsheets and the like put a picture of copied text next to it.
    if !files.is_empty() || item.entries().iter().any(|e| matches!(e, ClipboardEntry::String(s) if !s.text().trim().is_empty())) {
        return files;
    }
    item.entries()
        .iter()
        .filter_map(|e| {
            let ClipboardEntry::Image(image) = e else { return None };
            let ext = match image.format {
                ImageFormat::Png => "png",
                ImageFormat::Jpeg => "jpg",
                ImageFormat::Webp => "webp",
                ImageFormat::Gif => "gif",
                ImageFormat::Bmp => "bmp",
                ImageFormat::Tiff => "tiff",
                _ => return None,
            };
            Some(Pasted { name: "Image".into(), ext: ext.into(), data: Data::Bytes(image.bytes.clone().into()) })
        })
        // The same picture can be there in several formats.
        .take(1)
        .collect()
}

/// Ready to send.
#[derive(Clone)]
pub struct Prepared {
    ext: String,
    data: Data,
    pub size: u64,
    /// A small version to show, as BGRA.
    pub thumb: Option<image::RgbaImage>,
}

/// Read a picture's preview, and turn formats browsers don't show into PNG.
pub fn prepare(pasted: &Pasted) -> anyhow::Result<Prepared> {
    let gone = |_| anyhow::anyhow!("The file is gone");
    let mut ext = pasted.ext.clone();
    let mut data = pasted.data.clone();
    let mut thumb = None;
    if !pasted.is_video() {
        let bytes = match &data {
            Data::Bytes(b) => b.clone(),
            Data::File(path) => std::fs::read(path).map_err(gone)?.into(),
        };
        let convert = matches!(ext.as_str(), "bmp" | "tif" | "tiff");
        match image::load_from_memory(&bytes) {
            Ok(picture) => {
                let mut picture = picture.into_rgba8();
                // Windows leaves the alpha of copied pictures empty.
                if convert && picture.pixels().all(|p| p[3] == 0) {
                    picture.pixels_mut().for_each(|p| p[3] = 255);
                }
                if convert {
                    let mut png = Vec::new();
                    picture.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)?;
                    (ext, data) = ("png".into(), Data::Bytes(png.into()));
                }
                let (w, h) = picture.dimensions();
                let scale = 72. / w.min(h).max(1) as f32;
                let mut small = if scale < 1. { image::imageops::thumbnail(&picture, (w as f32 * scale).ceil().min(288.) as u32, (h as f32 * scale).ceil().min(288.) as u32) } else { picture };
                small.pixels_mut().for_each(|p| p.0.swap(0, 2));
                thumb = Some(small);
            }
            Err(_) if convert => anyhow::bail!("Couldn't read this picture"),
            Err(_) => {}
        }
    }
    let size = match &data {
        Data::Bytes(b) => b.len() as u64,
        Data::File(path) => std::fs::metadata(path).map_err(gone)?.len(),
    };
    anyhow::ensure!(size > 0, "The file is empty");
    Ok(Prepared { ext, data, size, thumb })
}

/// Send a file, counting what has gone out in `sent`. Gives its link.
pub async fn send(file: Prepared, to: Uploads, sent: Arc<AtomicU64>) -> anyhow::Result<String> {
    let site = to.site();
    let limit = to.limit(file.ext == "gif");
    anyhow::ensure!(file.size <= limit, "Over {site}'s limit of {}", size_text(limit));
    let (url, field, extra) = to.form();
    let mut form = reqwest::multipart::Form::new();
    for (k, v) in extra {
        form = form.text(k, v);
    }
    // Not the file's own name, which can say things its owner didn't mean to share.
    let (kind, video) = (file.ext.as_str(), VIDEOS.contains(&file.ext.as_str()));
    let mime = match kind {
        "jpg" | "jpeg" => "image/jpeg",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "m4v" => "video/mp4",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "webm" => "video/webm",
        _ => "video/mp4",
    };
    let name = format!("{}.{kind}", if video { "video" } else { "image" });
    let body = reqwest::Body::wrap_stream(chunks(file.data.clone(), sent.clone()).await?);
    form = form.part(field, reqwest::multipart::Part::stream_with_length(body, file.size).file_name(name).mime_str(mime)?);
    let request = async {
        let res = crate::rt::http().post(url).timeout(Duration::from_secs(6 * 3600)).multipart(form).send().await.map_err(|err| {
            log::debug!("upload failed: {err:?}");
            anyhow::anyhow!(if err.is_connect() { format!("Couldn't reach {site}") } else { format!("{site} stopped the upload") })
        })?;
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        if !status.is_success() {
            let why = text.trim().lines().next().filter(|l| !l.starts_with('<') && !l.starts_with('{') && l.len() < 120).unwrap_or_default();
            anyhow::bail!("{site} refused it ({}){}{why}", status.as_u16(), if why.is_empty() { "" } else { ": " });
        }
        let pattern = if to.host == Host::Custom { to.link.trim() } else { "" };
        link_in(&text, pattern).ok_or_else(|| anyhow::anyhow!("{site} gave no link"))
    };
    let stalled = async {
        let mut last = (sent.load(Ordering::Relaxed), tokio::time::Instant::now());
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let now = sent.load(Ordering::Relaxed);
            if now != last.0 {
                last = (now, tokio::time::Instant::now());
            } else if last.1.elapsed() > STALLED {
                return;
            }
        }
    };
    tokio::select! {
        res = request => res,
        _ = stalled => anyhow::bail!("{site} isn't answering"),
    }
}

/// A file's contents in pieces, counted as they're taken.
async fn chunks(data: Data, sent: Arc<AtomicU64>) -> anyhow::Result<std::pin::Pin<Box<dyn futures::Stream<Item = std::io::Result<Bytes>> + Send + Sync>>> {
    use tokio::io::AsyncReadExt;
    let count = move |b: Bytes| {
        sent.fetch_add(b.len() as u64, Ordering::Relaxed);
        b
    };
    Ok(match data {
        Data::Bytes(all) => Box::pin(futures::stream::iter((0..all.len()).step_by(CHUNK).map(move |at| Ok(count(all.slice(at..(at + CHUNK).min(all.len()))))))),
        Data::File(path) => {
            let file = tokio::fs::File::open(path).await.map_err(|_| anyhow::anyhow!("The file is gone"))?;
            Box::pin(futures::stream::try_unfold((file, count), |(mut file, count)| async move {
                let mut piece = vec![0; CHUNK];
                let n = file.read(&mut piece).await?;
                piece.truncate(n);
                Ok((n > 0).then(|| (count(piece.into()), (file, count))))
            }))
        }
    })
}

/// The link in a host's answer. `pattern` says where it is in JSON, like `{data.link}` or `https://my.site/{id}`; without one the answer is the link.
fn link_in(answer: &str, pattern: &str) -> Option<String> {
    let link = if pattern.is_empty() {
        answer.trim().to_string()
    } else {
        let json: serde_json::Value = serde_json::from_str(answer).ok()?;
        let mut out = String::new();
        let mut rest = pattern;
        while let Some((before, after)) = rest.split_once('{') {
            let (path, after) = after.split_once('}')?;
            out += before;
            let value = path.split('.').try_fold(&json, |v, key| match v {
                serde_json::Value::Array(list) => list.get(key.parse::<usize>().ok()?),
                _ => v.get(key),
            })?;
            out += &value.as_str().map(str::to_string).unwrap_or_else(|| value.to_string());
            rest = after;
        }
        out + rest
    };
    let ok = (link.starts_with("https://") || link.starts_with("http://")) && !link.contains(char::is_whitespace);
    ok.then_some(link)
}

pub fn size_text(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64).replace(".0 ", " "),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64).replace(".0 ", " "),
        b => format!("{} KB", b.div_ceil(1024)),
    }
}

/// The message box's text with a link added, and where the cursor goes. A half-typed word stays whole, with the cursor still in it.
pub fn with_link(text: &str, cursor: usize, link: &str) -> (String, usize) {
    if text.is_empty() || (cursor >= text.len() && text.ends_with(' ')) {
        let out = format!("{text}{link} ");
        let end = out.len();
        return (out, end);
    }
    let sep = if text.ends_with(' ') { "" } else { " " };
    (format!("{text}{sep}{link}"), cursor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{ClipboardString, ExternalPaths, Image};

    fn paths(list: &[&str]) -> ClipboardEntry {
        ClipboardEntry::ExternalPaths(ExternalPaths(list.iter().map(PathBuf::from).collect()))
    }

    fn names(entries: Vec<ClipboardEntry>) -> Vec<String> {
        pasted(&ClipboardItem { entries }).into_iter().map(|p| p.name).collect()
    }

    #[test]
    fn takes_only_pictures_and_videos() {
        let image = || ClipboardEntry::Image(Image::from_bytes(ImageFormat::Png, vec![1]));
        let text = |t: &str| ClipboardEntry::String(ClipboardString::new(t.into()));
        assert_eq!(names(vec![paths(&["C:/a/cat.PNG", "b/notes.txt", "clip.mp4"])]), ["cat.PNG", "clip.mp4"]);
        assert!(names(vec![paths(&["notes.txt"])]).is_empty());
        // A Mac gives a copied file's name as text too.
        assert_eq!(names(vec![paths(&["cat.png"]), text("cat.png")]), ["cat.png"]);
        assert_eq!(names(vec![image(), image()]), ["Image"]);
        assert!(names(vec![text("A1 B1"), image()]).is_empty());
        assert!(names(vec![text("hello")]).is_empty());
    }

    #[test]
    fn finds_the_link() {
        assert_eq!(link_in("https://files.catbox.moe/a.png\n", "").as_deref(), Some("https://files.catbox.moe/a.png"));
        assert_eq!(link_in("Something went wrong", ""), None);
        assert_eq!(link_in(r#"{"data":{"link":"https://i.site/a.png"}}"#, "{data.link}").as_deref(), Some("https://i.site/a.png"));
        assert_eq!(link_in(r#"{"files":[{"id":7}]}"#, "https://i.site/{files.0.id}.png").as_deref(), Some("https://i.site/7.png"));
        assert_eq!(link_in(r#"{"error":"no"}"#, "{data.link}"), None);
    }

    #[test]
    fn link_goes_after_what_you_typed() {
        assert_eq!(with_link("", 0, "L"), ("L ".into(), 2));
        assert_eq!(with_link("look ", 5, "L"), ("look L ".into(), 7));
        assert_eq!(with_link("loo", 3, "L"), ("loo L".into(), 3));
        assert_eq!(with_link("look ", 2, "L"), ("look L".into(), 2));
    }

    #[test]
    fn another_host_asks_again() {
        let mut to = Uploads { agreed: "catbox.moe".into(), ..Default::default() };
        assert!(to.is_agreed());
        to.host = Host::Custom;
        assert!(!to.is_agreed());
        to.url = "https://my.site/upload".into();
        assert!(!to.is_agreed() && to.site() == "my.site");
    }

    #[test]
    fn bitmaps_become_png() {
        let mut bmp = Vec::new();
        image::RgbaImage::from_pixel(200, 100, image::Rgba([10, 20, 30, 0])).write_to(&mut std::io::Cursor::new(&mut bmp), image::ImageFormat::Bmp).unwrap();
        let item = ClipboardItem { entries: vec![ClipboardEntry::Image(Image::from_bytes(ImageFormat::Bmp, bmp))] };
        let ready = prepare(&pasted(&item)[0]).unwrap();
        let Data::Bytes(png) = &ready.data else { panic!() };
        let back = image::load_from_memory(png).unwrap().into_rgba8();
        assert_eq!((ready.ext.as_str(), back.dimensions(), back.get_pixel(0, 0).0), ("png", (200, 100), [10, 20, 30, 255]));
        assert_eq!(ready.thumb.unwrap().get_pixel(0, 0).0, [30, 20, 10, 255]);
    }

    /// A host on this computer that answers every upload the same way.
    async fn host(answer: &'static str) -> (Uploads, tokio::task::JoinHandle<Vec<u8>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/up", server.local_addr().unwrap());
        let got = tokio::spawn(async move {
            let (mut s, _) = server.accept().await.unwrap();
            let mut all = Vec::new();
            let mut buf = vec![0; 1 << 16];
            loop {
                let n = s.read(&mut buf).await.unwrap();
                all.extend_from_slice(&buf[..n]);
                let head = all.windows(4).position(|w| w == b"\r\n\r\n");
                let len = head.and_then(|h| String::from_utf8_lossy(&all[..h]).to_lowercase().lines().find_map(|l| l.strip_prefix("content-length: ")?.parse::<usize>().ok()));
                if n == 0 || head.zip(len).is_some_and(|(h, len)| all.len() >= h + 4 + len) {
                    break;
                }
            }
            s.write_all(answer.as_bytes()).await.unwrap();
            all
        });
        (Uploads { host: Host::Custom, url, link: "{url}".into(), ..Default::default() }, got)
    }

    #[tokio::test]
    async fn sends_the_whole_file_and_counts_it() {
        let path = std::env::temp_dir().join(format!("peepochat-upload-{}.mp4", std::process::id()));
        let contents: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &contents).unwrap();
        let (to, got) = host("HTTP/1.1 200 OK\r\nContent-Length: 30\r\nConnection: close\r\n\r\n{\"url\":\"https://i.site/a.mp4\"}").await;
        let ready = prepare(&Pasted::file(&path).unwrap()).unwrap();
        let sent = Arc::new(AtomicU64::new(0));
        let link = send(ready, to, sent.clone()).await;
        let _ = std::fs::remove_file(&path);
        let got = got.await.unwrap();
        let head = String::from_utf8_lossy(&got[..600]).to_string();
        assert!(head.contains("name=\"file\"; filename=\"video.mp4\"") && !head.contains("peepochat-upload"), "{head}");
        assert!(got.windows(contents.len()).any(|w| w == contents));
        assert_eq!((link.unwrap().as_str(), sent.load(Ordering::Relaxed)), ("https://i.site/a.mp4", 300_000));
    }

    #[tokio::test]
    async fn says_why_it_failed() {
        let file = Prepared { ext: "png".into(), data: Data::Bytes(vec![1; 10].into()), size: 10, thumb: None };
        let (to, _got) = host("HTTP/1.1 413 No\r\nContent-Length: 7\r\nConnection: close\r\n\r\nToo big").await;
        assert_eq!(send(file.clone(), to, Default::default()).await.unwrap_err().to_string(), "127.0.0.1 refused it (413): Too big");
        let to = Uploads { host: Host::Catbox, ..Default::default() };
        assert_eq!(send(Prepared { size: 300 << 20, ..file }, to, Default::default()).await.unwrap_err().to_string(), "Over catbox.moe's limit of 200 MB");
    }
}
