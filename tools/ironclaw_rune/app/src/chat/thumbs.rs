//! Staged pictures as thumbnails above the composer's text (t3code's
//! look): one rounded tile per image, an ✕ in its corner to take it out.
//! Thumbnails decode off the main thread through one `ImageCache`; each
//! staged file keeps its handle until it leaves the composer.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use rune::{El, Image, ImageCache, SurfaceFit, TextEdit, el, icon, row};
use zlo_client::attachments::{Body, StagedFile};

use crate::icons;
use crate::state::State;

const TILE: f32 = 56.;
const MAX_HANDLES: usize = 128;

thread_local! {
    static CACHE: RefCell<Option<ImageCache>> = const { RefCell::new(None) };
    static HANDLES: RefCell<HashMap<u64, Image>> = RefCell::new(HashMap::new());
}

/// Once, from `App::init`, with a waker that redraws when a thumbnail decodes.
pub fn start(s: &State) {
    let handle = s.rt.handle.clone();
    CACHE.with(|c| *c.borrow_mut() = Some(ImageCache::new(Arc::new(move || handle.wake()))));
}

fn thumbnail(file: &StagedFile) -> Option<Image> {
    if let Some(image) = HANDLES.with(|h| h.borrow().get(&file.key).cloned()) {
        return Some(image);
    }
    let image = CACHE.with(|c| {
        let cache = c.borrow();
        let cache = cache.as_ref()?;
        Some(match &file.body {
            Body::Path(path) => cache.file(path, TILE, 2.),
            Body::Bytes(bytes) => cache.load_scaled(bytes.clone(), TILE, 2.),
        })
    })?;
    HANDLES.with(|h| {
        let mut h = h.borrow_mut();
        // Thumbnails are small; a long session just starts the map over.
        if h.len() >= MAX_HANDLES {
            h.clear();
        }
        h.insert(file.key, image.clone());
    });
    Some(image)
}

/// The picture at `path` at its own size, for the viewer (`chat::viewer`).
pub fn full_file(path: &std::path::Path) -> Option<Image> {
    CACHE.with(|c| Some(c.borrow().as_ref()?.file(path, 0., 1.)))
}

/// A picture held in memory at its own size, for the viewer.
pub fn full_bytes(bytes: Arc<[u8]>) -> Option<Image> {
    CACHE.with(|c| Some(c.borrow().as_ref()?.load(bytes)))
}

/// Raw pixels as a picture, for the viewer's scene.
pub fn full_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Option<Image> {
    CACHE.with(|c| Some(c.borrow().as_ref()?.rgba(width, height, rgba)))
}

/// Takes the staged file with this key out of its composer.
pub type RemoveStaged = Rc<dyn Fn(&mut State, u64)>;

/// The strip for `staged`, or `None` when no picture is staged. `remove`
/// takes the file's key out of the composer.
pub fn strip(s: &State, staged: &[StagedFile], remove: RemoveStaged) -> Option<El> {
    let images: Vec<&StagedFile> = staged
        .iter()
        .filter(|f| f.mime_type.starts_with("image/") && !crate::snapshot::is_companion(f, staged))
        .collect();
    if images.is_empty() {
        return None;
    }
    let p = &s.palette;
    let mut out = row().key("composer-thumbs").gap(8.).wrap().pb(6.);
    for file in images {
        let key = file.key;
        let mut tile = el()
            .key(format!("thumb-{key}"))
            .size(TILE, TILE)
            .radius(10.)
            .border(1., p.border_strong)
            .fill(p.hover)
            .help(file.filename.clone())
            // A click opens it large (`chat::viewer`).
            .cursor(rune::Cursor::Pointer)
            .press_scale(crate::design::motion::press())
            .on_press({
                let file = file.clone();
                move |s: &mut State| super::viewer::open_staged(s, &file)
            });
        if let Some(image) = thumbnail(file).filter(|i| i.error().is_none()) {
            tile = tile.pixels_fit(image.pixels(), SurfaceFit::Fill);
        }
        let remove = remove.clone();
        let close = row()
            .key(format!("thumb-x-{key}"))
            .size(18., 18.)
            .center()
            .radius(9.)
            .fill(rune::Color::BLACK.alpha(0.6))
            .pin(None, Some(3.), Some(3.), None)
            .help("Remove")
            .on_press(move |s: &mut State| remove(s, key))
            .child(icon(&icons::CLOSE, 10.).color(rune::Color::WHITE));
        out = out.child(el().size(TILE, TILE).child(tile).child(close));
    }
    Some(out)
}

/// Take the pill for `key` (and the space after it) out of `composer`.
pub fn remove_pill(composer: &mut TextEdit, key: u64) {
    let id = key.to_string();
    let Some(range) = composer
        .pills()
        .find(|(_, pill)| *pill == id)
        .map(|(range, _)| range)
    else {
        return;
    };
    let end = if composer.text[range.end..].starts_with(' ') {
        range.end + 1
    } else {
        range.end
    };
    composer.undo_group(|e| {
        e.set_selection(range.start, end);
        e.insert("");
    });
}
