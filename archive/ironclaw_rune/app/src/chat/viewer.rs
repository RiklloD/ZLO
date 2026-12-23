//! The picture viewer: a click on a staged thumbnail or a sent picture
//! opens it over the window on a dimmed, blurred scrim (rune-kit's image
//! preview). A pinch or ⌘ + wheel zooms about the pointer, a drag pans, a
//! double click goes to 100 % and back, ⌘ + / ⌘ − step and ⌘ 0 fits; the
//! bar under the picture has the same. Escape fits a zoomed picture, then
//! closes; so does a click on the scrim.
//!
//! A picture an agent made (`mission::pictures`) grows out of the small one
//! that was pressed. Its name stands beside the bar, and the arrows go to the
//! others that came with it.
//!
//! Pictures decode off the main thread through the thumbnails' cache
//! (`chat::thumbs`); until one is ready the scrim shows a spinner, or the
//! small one if there was one.

use rune::{Cursor, Cx, El, Image, Key, KeyEvent, Spring, Tx, col, el, icon, row, text};
use rune_kit::{ImageZoom, Kit, Preview, PreviewFrame};
use zlo_client::attachments::{Body, StagedFile};
use zlo_client::mission::MadeFile;

use super::flow;
use crate::icons;
use crate::state::State;

/// How a small picture grows into the large one, and goes back.
pub const FLIGHT: Spring = Spring::new(0.36, 0.0);
/// The most of a name beside the bar.
const NAME_W: f32 = 300.;

/// What Rune's decoders read (`rune-image`): the viewer opens these and
/// leaves the rest to the system's own app.
const EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "avif", "svg"];

#[derive(Default)]
pub struct ViewerState {
    zoom: ImageZoom,
    showing: Option<Showing>,
}

/// Pictures that came together, and which of them is looked at.
#[derive(Clone)]
pub struct Album {
    /// The thread that made them.
    pub thread: String,
    pub files: Vec<MadeFile>,
    pub at: usize,
}

struct Showing {
    /// None while it is still fetched from the computer it is on.
    image: Option<Image>,
    name: String,
    /// The decode had finished when the view last looked ([`poll`] flips it).
    ready: bool,
    /// The small picture this grew out of, until the whole one is read.
    small: Option<Image>,
    /// Why there is nothing to show.
    failed: Option<String>,
    album: Option<Album>,
}

impl Showing {
    fn new(name: &str, image: Option<Image>) -> Self {
        Self {
            ready: image.as_ref().is_some_and(Image::is_ready),
            image,
            name: name.to_string(),
            small: None,
            failed: None,
            album: None,
        }
    }

    fn file(&self) -> Option<&MadeFile> {
        let album = self.album.as_ref()?;
        album.files.get(album.at)
    }

    /// What can be drawn now, and its size.
    fn drawn(&self) -> Option<(&Image, [f32; 2])> {
        let whole = self.image.as_ref().filter(|i| i.error().is_none());
        if let Some(size) = whole.and_then(Image::intrinsic_size) {
            return whole.map(|image| (image, size));
        }
        let small = self.small.as_ref().filter(|i| i.error().is_none())?;
        let [w, h] = small.intrinsic_size()?;
        // One that was read smaller than it is takes the room the whole of
        // it will have.
        let cut = w.max(h) + 1. >= crate::mission::pictures::READ_AT;
        let k = if cut { 4. } else { 1. };
        Some((small, [w * k, h * k]))
    }

    /// Why it is not shown, once that is known.
    fn why(&self) -> Option<String> {
        let unread = self.image.as_ref().is_some_and(|i| i.error().is_some());
        self.failed
            .clone()
            .or_else(|| unread.then(|| "It could not be read.".to_string()))
    }
}

/// Whether the viewer can show a file of this name.
pub fn shows(name: &str) -> bool {
    std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

fn show(s: &mut State, image: Option<Image>, name: &str) {
    let Some(image) = image else { return };
    s.viewer.zoom.reset();
    s.viewer.showing = Some(Showing::new(name, Some(image)));
}

/// Open the picture `album` is at, as `small` until [`has`] brings all of it.
pub fn open_album(s: &mut State, album: Album, small: Option<Image>) {
    let Some(name) = album.files.get(album.at).map(|f| f.name.clone()) else {
        return;
    };
    s.viewer.zoom.reset();
    s.viewer.showing = Some(Showing {
        small,
        album: Some(album),
        ..Showing::new(&name, None)
    });
}

/// The picture made at `path` there is `got` here, or why it is not. It may
/// come after the person went on to another, or put it away.
pub fn has(s: &mut State, path: &str, got: Result<std::path::PathBuf, String>) {
    let mut showing = s.viewer.showing.as_mut();
    let Some(showing) = showing.take_if(|x| x.file().is_some_and(|f| f.path == path)) else {
        return;
    };
    match got {
        Ok(path) => {
            showing.image = super::thumbs::full_file(&path);
            showing.ready = showing.image.as_ref().is_some_and(Image::is_ready);
        }
        Err(why) => {
            showing.failed = Some(why);
            showing.small = None;
        }
    }
}

/// Whether the picture made at `path` is the one being looked at.
pub fn holds(s: &State, path: &str) -> bool {
    let file = s.viewer.showing.as_ref().and_then(Showing::file);
    file.is_some_and(|f| f.path == path)
}

/// What the small picture made at `path` and the large one share: the one
/// grows into the other.
pub fn flight(path: &str) -> String {
    format!("made-{path}")
}

/// Open the picture at `path`.
pub fn open_file(s: &mut State, path: &std::path::Path, name: &str) {
    show(s, super::thumbs::full_file(path), name);
}

/// Open a picture staged in a composer.
pub fn open_staged(s: &mut State, file: &StagedFile) {
    let image = match &file.body {
        Body::Path(path) => super::thumbs::full_file(path),
        Body::Bytes(bytes) => super::thumbs::full_bytes(bytes.clone().into()),
    };
    show(s, image, &file.filename);
}

/// Close the viewer. True when it was open.
pub fn close(s: &mut State) -> bool {
    s.viewer.showing.take().is_some()
}

/// Step a zoom glide, and show the picture once it has decoded.
pub fn poll(s: &mut State, clock: f64, tx: &mut Tx) -> bool {
    let Some(showing) = s.viewer.showing.as_mut() else {
        return false;
    };
    let mut changed = false;
    if !showing.ready && showing.image.as_ref().is_some_and(Image::is_ready) {
        showing.ready = true;
        changed = true;
    }
    s.viewer.zoom.poll(clock, tx) | changed
}

/// The viewer over the window, while a picture is open.
pub fn layer(s: &State, cx: &mut Cx<State>, k: &Kit, layer: &mut Vec<El>) {
    let Some(showing) = &s.viewer.showing else {
        return;
    };
    let p = &s.palette;
    let mut scrim = el()
        .key("viewer")
        .role("dialog")
        .label(showing.name.clone())
        .absolute(0., 0.)
        .w_full()
        .h_full()
        .fill(rune::Color::BLACK.alpha(if p.light { 0.55 } else { 0.72 }))
        .backdrop_blur(14.)
        .transition(crate::design::motion::fade());
    let window = cx
        .window_layout("window")
        .map_or([1280., 820.], |r| [r[2], r[3]]);
    let shut = |s: &mut State, _: &mut Tx| {
        close(s);
    };
    let beside = showing
        .album
        .as_ref()
        .map(|album| (named(s, showing, k), beside(s, album, k)));
    scrim = match showing.drawn().filter(|_| showing.failed.is_none()) {
        Some((image, natural)) => {
            let mut picture = el().key("viewer-image").pixels(image.pixels());
            if let Some(file) = showing.file() {
                picture = picture.matched(flight(&file.path)).motion(FLIGHT);
            }
            let mut preview = Preview::new(|s: &mut State| &mut s.viewer.zoom, natural, picture)
                .label(showing.name.clone())
                .on_close(shut);
            if let Some((name, ways)) = beside {
                preview = preview.leading(name).trailing(ways).on_key(pressed);
            }
            let still = crate::design::look::motion_reduced();
            scrim.child(preview.build(&s.viewer.zoom, k, window, still))
        }
        // Still on its way, or it could not be read: say which.
        None => {
            let said = |words: String| {
                text(words)
                    .font(flow::type_at(s, 13., 18., 400.))
                    .color(rune::Color::WHITE.alpha(0.8))
            };
            let note = match showing.why() {
                Some(why) => col()
                    .key("viewer-note")
                    .center()
                    .gap(4.)
                    .child(said(format!("{} did not open.", showing.name)))
                    .child(said(why)),
                None => crate::design::kit::Spinner::new().size(16.).build(k),
            };
            let mut frame = PreviewFrame::new(note)
                .label(showing.name.clone())
                .on_close(shut);
            if let Some((name, ways)) = beside {
                frame = frame.leading(name).trailing(ways).on_key(pressed);
            }
            scrim.child(frame.build(k))
        }
    };
    layer.push(scrim);
}

/// The keys of an album: its arrows, and Space, which put the picture there
/// or leads on from it.
fn pressed(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let m = ev.mods;
    if m.cmd || m.ctrl || m.alt || m.shift {
        return false;
    }
    let album = s.viewer.showing.as_ref().and_then(|x| x.album.clone());
    let Some(album) = album else {
        return false;
    };
    match &ev.key {
        Key::Left => crate::mission::pictures::turn(s, &album, -1, tx),
        Key::Right => crate::mission::pictures::turn(s, &album, 1, tx),
        Key::Text(t) if t == " " => {
            tx.animated();
            close(s);
            crate::mission::on_key(s, ev, tx);
        }
        _ => return false,
    }
    true
}

/// A piece of the same make as the zoom bar.
fn plate(k: &Kit) -> El {
    row()
        .h(k.text_size(30.))
        .center_y()
        .radius(k.radius.lg)
        .fill(k.c.layer_01)
}

/// What is looked at, and which of how many.
fn named(s: &State, showing: &Showing, k: &Kit) -> El {
    let p = &s.palette;
    let font = flow::type_at(s, 13., 18., 500.);
    let mut plate = plate(k).px(12.).gap(8.).max_w(NAME_W).child(
        text(showing.name.clone())
            .font(font)
            .color(p.text)
            .truncate(),
    );
    if let Some(album) = showing.album.as_ref().filter(|a| a.files.len() > 1) {
        plate = plate.child(
            text(format!("{} of {}", album.at + 1, album.files.len()))
                .font(font)
                .color(p.text_muted)
                .nowrap(),
        );
    }
    plate
}

/// On to the others, and out to the app the person has for pictures.
fn beside(s: &State, album: &Album, k: &Kit) -> El {
    let p = &s.palette;
    let mut plate = plate(k).px(2.).gap(2.);
    let round = |key: &str, label: String| {
        row()
            .key(key.to_string())
            .h(k.text_size(26.))
            .center()
            .radius(k.radius.lg - 2.)
            .role("button")
            .cursor(Cursor::Pointer)
            .label(label)
            .hover_fill(p.hover)
            .press_scale(crate::design::motion::press())
    };
    if album.files.len() > 1 {
        let ways = [
            ("viewer-back", -1, &icons::CHEVRON_LEFT, "The one before"),
            ("viewer-on", 1, &icons::CHEVRON_RIGHT, "The next one"),
        ];
        for (key, by, sign, label) in ways {
            let to = album.at.checked_add_signed(by);
            let there = to.is_some_and(|at| at < album.files.len());
            let ink = if there { p.text } else { p.text_faint };
            let album = album.clone();
            plate = plate.child(
                round(key, label.to_string())
                    .w(k.text_size(28.))
                    .disabled(!there)
                    .child(icon(sign, 14.).color(ink))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        crate::mission::pictures::turn(s, &album, by, tx)
                    }),
            );
        }
    }
    let Some(file) = album.files.get(album.at).cloned() else {
        return plate;
    };
    let thread = album.thread.clone();
    plate.child(
        round("viewer-app", format!("Open {} in its app", file.name))
            .px(10.)
            .child(
                text("Open in its app")
                    .font(flow::type_at(s, 13., 18., 500.))
                    .color(p.text)
                    .nowrap(),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                close(s);
                crate::mission::made::open_in_app(s, &thread, &file, tx);
            }),
    )
}

/// Scenes: the viewer open on a drawn picture (bands and a block, so a
/// zoom or a pan shows).
pub fn fixture(s: &mut State) {
    super::fixtures::chat(s);
    let (w, h) = (640u32, 400u32);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let band = (x / 80 + y / 80) % 2 == 0;
            let block = (200..440).contains(&x) && (120..280).contains(&y);
            let v = match (block, band) {
                (true, _) => [0x3b, 0x82, 0xf6],
                (false, true) => [0x1f, 0x1f, 0x1f],
                (false, false) => [0x2b, 0x2b, 0x2b],
            };
            rgba.extend_from_slice(&[v[0], v[1], v[2], 0xff]);
        }
    }
    show(s, super::thumbs::full_rgba(w, h, rgba), "screenshot.png");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pictures_rune_decodes_open_in_the_viewer() {
        assert!(shows("shot.PNG"));
        assert!(shows("photo.jpeg"));
        assert!(shows("diagram.svg"));
        assert!(!shows("report.pdf"));
        assert!(!shows("clip.mov"));
        assert!(!shows("png"));
    }
}
