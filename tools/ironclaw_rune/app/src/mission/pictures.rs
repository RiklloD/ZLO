//! The picture an agent made, where its result is told: a chart or a poster
//! is taken in at a glance, sooner than any words about it. Read once it is
//! about to be shown, from this computer's disk or from the one it is on. A
//! press looks at it at its full size, over the window (`chat::viewer`).

use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;

use rune::{Cursor, El, Image, ImageCache, SurfaceFit, Tx, el};
use zlo_client::mission::MadeFile;

use super::{made, optics, round};
use crate::chat::viewer;
use crate::state::State;

/// The longest side it is decoded for, in points.
const SIDE: f32 = 480.;
/// The same in pixels: a picture this large may be larger on disk.
pub(crate) const READ_AT: f32 = 2. * SIDE;
/// Files past this are not read for a look at them.
const MOST: u64 = 12 * 1024 * 1024;
/// How many are kept.
const KEPT: usize = 16;
/// What is too narrow or too long to be taken in small stays a name.
const SHAPES: std::ops::RangeInclusive<f32> = 0.4..=3.6;

thread_local! {
    static CACHE: RefCell<Option<ImageCache>> = const { RefCell::new(None) };
}

/// The pictures read so far, by thread and path; none for one on its way, or
/// that could not be read.
#[derive(Default)]
pub struct Pictures(Vec<(String, Option<Image>)>);

fn key_of(thread: &str, file: &MadeFile) -> String {
    format!("{thread}\n{}", file.path)
}

fn is_picture(file: &MadeFile) -> bool {
    let ext = file.name.rsplit_once('.').map_or("", |(_, ext)| ext);
    let ext = ext.to_ascii_lowercase();
    ["png", "jpg", "jpeg", "webp", "gif"].contains(&ext.as_str())
}

/// The first picture among what `thread` made.
fn first(made: &[MadeFile]) -> Option<&MadeFile> {
    made.iter().find(|f| is_picture(f))
}

fn with_cache<T>(s: &State, f: impl FnOnce(&ImageCache) -> T) -> T {
    let handle = s.rt.handle.clone();
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        f(c.get_or_insert_with(|| ImageCache::new(Arc::new(move || handle.wake()))))
    })
}

/// Read what is about to be shown and was not read yet. Called before every
/// frame; most of them find nothing to do.
pub(super) fn fetch(s: &mut State) {
    let mut due: Vec<(String, MadeFile)> = Vec::new();
    let ahead = round::ahead(s);
    let told = ahead.iter().filter_map(|id| made::of(s, id));
    for (thread, made) in told.chain(super::sheet::handed(s)) {
        if let Some(file) = first(made) {
            let key = key_of(thread, file);
            if s.mission.pictures.0.iter().all(|(k, _)| *k != key) {
                due.push((thread.to_string(), file.clone()));
            }
        }
    }
    for (thread, file) in due {
        read(s, thread, file);
    }
}

fn read(s: &mut State, thread: String, file: MadeFile) {
    let key = key_of(&thread, &file);
    let kept = &mut s.mission.pictures.0;
    if kept.len() >= KEPT {
        kept.remove(0);
    }
    kept.push((key.clone(), None));
    if s.fixture {
        return;
    }
    if let Some(path) = made::at(s, &thread, &file) {
        let small = move || {
            let meta = std::fs::metadata(&path).ok(); // silent-ok: a picture that is gone is not shown
            meta.filter(|m| m.is_file() && m.len() <= MOST)
                .map(|_| path)
        };
        crate::jobs::blocking(s, small, move |s, path, _| {
            if let Some(path) = path {
                land(s, &key, &path);
            }
        });
        return;
    }
    made::fetch(s, &thread, &file, move |s, got, _| match got {
        Ok(path) => land(s, &key, &path),
        // Its name still stands there, and a press on it says why.
        Err(why) => tracing::debug!(why, "a picture was not fetched"),
    });
}

fn land(s: &mut State, key: &str, path: &Path) {
    let image = with_cache(s, |cache| cache.file(path, SIDE, 2.));
    let mut kept = s.mission.pictures.0.iter_mut();
    if let Some((_, slot)) = kept.find(|(k, _)| k == key) {
        *slot = Some(image);
    }
}

/// Scenes: a picture that is there already.
pub(super) fn put(s: &mut State, thread: &str, file: &MadeFile, [w, h]: [u32; 2], rgba: Vec<u8>) {
    let image = with_cache(s, |cache| cache.rgba(w, h, rgba));
    let key = key_of(thread, file);
    s.mission.pictures.0.push((key, Some(image)));
}

/// Look at `file`, a picture `thread` made, at its full size; the others
/// that came with it are an arrow away.
pub(super) fn look(s: &mut State, thread: &str, file: &MadeFile, tx: &mut Tx) {
    tx.animated();
    super::bar::rest(s);
    s.mission.toast = None;
    let store = &s.mission.store;
    let with = match store.task(thread) {
        Some(task) => task.made.as_slice(),
        None => store
            .locate(thread)
            .map_or(&[][..], |(_, project)| project.made.as_slice()),
    };
    let shown = with.iter().filter(|f| viewer::shows(&f.name));
    let mut files: Vec<MadeFile> = shown.cloned().collect();
    let at = files.iter().position(|f| f.path == file.path);
    let at = at.unwrap_or_else(|| {
        // Work put away has only this one to show.
        files = vec![file.clone()];
        0
    });
    turn_to(
        s,
        viewer::Album {
            thread: thread.to_string(),
            files,
            at,
        },
    );
}

/// The picture before or after the one that is looked at.
pub(crate) fn turn(s: &mut State, album: &viewer::Album, by: isize, tx: &mut Tx) {
    let Some(at) = album.at.checked_add_signed(by) else {
        return;
    };
    if at < album.files.len() {
        tx.animated();
        turn_to(
            s,
            viewer::Album {
                at,
                ..album.clone()
            },
        );
    }
}

fn turn_to(s: &mut State, album: viewer::Album) {
    let Some(file) = album.files.get(album.at).cloned() else {
        return;
    };
    let thread = album.thread.clone();
    // As it is known already, small, until the whole of it is read.
    let key = key_of(&thread, &file);
    let mut kept = s.mission.pictures.0.iter();
    let small = kept.find(|(k, _)| *k == key).and_then(|(_, i)| i.clone());
    viewer::open_album(s, album, small);
    if s.fixture {
        return;
    }
    match made::at(s, &thread, &file) {
        Some(path) if path.is_file() => viewer::has(s, &file.path, Ok(path)),
        Some(_) => viewer::has(s, &file.path, Err("It is not there any more.".into())),
        None => {
            let path = file.path.clone();
            made::fetch(s, &thread, &file, move |s, got, _| {
                viewer::has(s, &path, got);
            });
        }
    }
}

/// The picture among `made`, once it can be shown, and how large within
/// `room`.
fn seen<'a>(
    s: &'a State,
    thread: &str,
    made: &'a [MadeFile],
    room: [f32; 2],
) -> Option<(&'a Image, &'a MadeFile, [f32; 2])> {
    let file = first(made)?;
    let key = key_of(thread, file);
    let mut kept = s.mission.pictures.0.iter();
    let image = kept.find(|(k, _)| *k == key)?.1.as_ref()?;
    let [w, h] = image.intrinsic_size().filter(|_| image.error().is_none())?;
    if w < 1. || h < 1. || !SHAPES.contains(&(w / h)) {
        return None;
    }
    let k = (room[0] / w).min(room[1] / h).min(1.);
    Some((image, file, [(w * k).round(), (h * k).round()]))
}

/// How tall it stands within `room`; nothing while there is none.
pub(super) fn height(s: &State, thread: &str, made: &[MadeFile], room: [f32; 2]) -> f32 {
    seen(s, thread, made, room).map_or(0., |(.., [_, h])| h)
}

/// The picture, which a press opens at its full size.
pub(super) fn view(
    s: &State,
    key: &str,
    thread: &str,
    made: &[MadeFile],
    room: [f32; 2],
) -> Option<El> {
    let p = &s.palette;
    let (image, file, [w, h]) = seen(s, thread, made, room)?;
    let (thread, file) = (thread.to_string(), file.clone());
    let place = el().key(key.to_string()).size(w, h);
    if viewer::holds(s, &file.path) {
        // It is the one being looked at: its place waits for it.
        return Some(place);
    }
    Some(
        place
            .matched(viewer::flight(&file.path))
            .motion(viewer::FLIGHT)
            .radius(10.)
            .border(1., optics::wash_hover(p))
            .clip_rounded(10.)
            .pixels_fit(image.pixels(), SurfaceFit::Fill)
            .role("button")
            .cursor(Cursor::Pointer)
            .label(format!("Open {}", file.name))
            .press_scale(crate::design::motion::press_card())
            .on_press(move |s: &mut State, tx: &mut Tx| made::open(s, &thread, &file, tx)),
    )
}
