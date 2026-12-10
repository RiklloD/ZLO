//! The picture viewer: a click on a staged thumbnail or a sent picture
//! opens it over the window on a dimmed, blurred scrim (rune-kit's image
//! preview). A pinch or ⌘ + wheel zooms about the pointer, a drag pans, a
//! double click goes to 100 % and back, ⌘ + / ⌘ − step and ⌘ 0 fits; the
//! bar under the picture has the same. Escape fits a zoomed picture, then
//! closes; so does a click on the scrim.
//!
//! Pictures decode off the main thread through the thumbnails' cache
//! (`chat::thumbs`); until one is ready the scrim shows a spinner.

use rune::{Cx, El, Image, Tx, col, el, text};
use rune_kit::{ImageZoom, Kit, Preview};
use zlo_client::attachments::{Body, StagedFile};

use super::flow;
use crate::state::State;

/// What Rune's decoders read (`rune-image`): the viewer opens these and
/// leaves the rest to the system's own app.
const EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "avif", "svg"];

#[derive(Default)]
pub struct ViewerState {
    zoom: ImageZoom,
    showing: Option<Showing>,
}

struct Showing {
    image: Image,
    name: String,
    /// The decode had finished when the view last looked ([`poll`] flips it).
    ready: bool,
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
    s.viewer.showing = Some(Showing {
        ready: image.is_ready(),
        image,
        name: name.to_string(),
    });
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
    if !showing.ready && showing.image.is_ready() {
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
    scrim = match showing.image.size().filter(|_| showing.image.error().is_none()) {
        Some([w, h]) => scrim.child(
            Preview::new(
                |s: &mut State| &mut s.viewer.zoom,
                [w as f32, h as f32],
                el().key("viewer-image").pixels(showing.image.pixels()),
            )
            .on_close(|s: &mut State, _tx| {
                close(s);
            })
            .build(
                &s.viewer.zoom,
                k,
                window,
                crate::design::look::motion_reduced(),
            ),
        ),
        // Still decoding, or it could not be read: say which, and let a
        // click anywhere put it away.
        None => {
            let note = match showing.image.error() {
                Some(_) => El::from(
                    text(format!("Couldn't open {}", showing.name))
                        .font(flow::type_at(s, 13., 18., 400.))
                        .color(rune::Color::WHITE.alpha(0.8)),
                ),
                None => crate::design::kit::Spinner::new().size(16.).build(k),
            };
            scrim
                .child(col().w_full().h_full().center().child(note))
                .on_press(|s: &mut State| {
                    close(s);
                })
        }
    };
    layer.push(scrim);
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
