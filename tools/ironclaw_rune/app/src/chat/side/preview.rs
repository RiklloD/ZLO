//! One file shown inside the pane: code in
//! colour (rune-kit Markdown's fenced blocks), Markdown rendered, images
//! drawn, PDF, Office, slides, HTML and media in a native view
//! (`native_view`), anything else offered to its default app. Shared by
//! Outputs and Files.
//!
//! Images: PNG, JPEG and WebP decode here (macOS ImageIO thumbnail decode so
//! large files never materialize full-size RGBA buffers, falling back to the
//! `image` crate with downscaling, off the UI thread) and draw as Rune pixels;
//! the other image types (GIF, BMP, ICO, TIFF, SVG) go to QuickLook, which
//! draws them natively.

use std::path::{Path, PathBuf};

use rune::{El, Pixels, SurfaceFit, col, el, memo, row};
use rune_kit::{Kit, Markdown};

use super::ui::{self, sm, sm_med, xs};
use super::{WIDTH_DEFAULT, WIDTH_MAX, WIDTH_MIN};
use crate::icons;
use crate::state::State;

/// Text past this is cut; the full file opens in its app.
const TEXT_LIMIT: usize = 256 * 1024;
/// Files past this are not read at all.
const READ_LIMIT: u64 = 8 * 1024 * 1024;
/// Hard ceiling for any single preview texture side (matches Rune Metal's
/// 16384-px texture limit so tall full-page screenshots stay sharp).
const MAX_TEXTURE_DIM: u32 = 16_384;
/// Total decoded RGBA byte cap per preview image (48 MiB, e.g. 1290×8000 at
/// full retina width fits comfortably while pathological 16k×16k images clamp).
const MAX_DECODED_BYTES: u64 = 48 * 1024 * 1024;
/// Expanded work dock width cap in points when computing preview pixel budget.
const EXPANDED_PANE_PT: f32 = 1200.;
/// Minimum horizontal pixel budget so previews stay crisp even in narrow panes.
const MIN_PANE_PX: u32 = 256;

pub(super) enum Preview {
    Loading,
    Text {
        /// Markdown source ready for `Markdown::new` (pre-fenced for code files).
        source: String,
        /// Byte range of the original (unfenced) text inside `source`.
        raw_range: (usize, usize),
        cut: bool,
    },
    /// Decoded pixels and their aspect (width / height).
    Image(Pixels, f32),
    /// Drawn by QuickLook or WebKit.
    Native,
    Binary(u64),
    TooLarge(u64),
    Failed(String),
}

impl Preview {
    /// Original (unfenced) text for table parsing and before/after diffs.
    pub(super) fn raw_text(&self) -> Option<&str> {
        match self {
            Preview::Text {
                source,
                raw_range: (start, end),
                ..
            } => source.get(*start..*end),
            _ => None,
        }
    }

    /// Plain unfenced text preview (for scenes/fixtures).
    pub(super) fn plain_text(text: &str) -> Self {
        Self::Text {
            source: text.into(),
            raw_range: (0, text.len()),
            cut: false,
        }
    }
}

/// A file opened in a tab, with the local copy that Open and Reveal use.
pub(super) struct Opened {
    pub title: String,
    pub path: PathBuf,
    pub preview: Preview,
}

impl Opened {
    pub fn loading(title: String, path: PathBuf) -> Self {
        Self {
            title,
            path,
            preview: Preview::Loading,
        }
    }
}

/// Target horizontal pixel width for decoded preview images in the Work dock.
/// Always budgets for the expanded dock width (never upscaling small images)
/// so toggling the Work dock wider never blurs an already-open preview.
/// Must be called on the main thread (reads `NSScreen` scale on macOS).
pub(super) fn max_pane_px(s: &State) -> u32 {
    let saved = if s.prefs.work_width > 0. {
        s.prefs.work_width.clamp(WIDTH_MIN, WIDTH_MAX)
    } else {
        WIDTH_DEFAULT
    };
    let width_pt = saved.max(EXPANDED_PANE_PT);
    let scale = display_scale_factor();
    ((width_pt * scale).ceil() as u32).clamp(MIN_PANE_PX, MAX_TEXTURE_DIM)
}

#[cfg(target_os = "macos")]
fn display_scale_factor() -> f32 {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};

    let Some(cls) = AnyClass::get(c"NSScreen") else {
        return 2.0;
    };
    // SAFETY: `mainScreen` is a standard AppKit class method returning a
    // nullable `NSScreen*`; `backingScaleFactor` returns a `CGFloat` (`f64`).
    let scale: f64 = unsafe {
        let screen: *mut AnyObject = msg_send![cls, mainScreen];
        if screen.is_null() {
            2.0
        } else {
            msg_send![screen, backingScaleFactor]
        }
    };
    if scale.is_finite() && scale >= 1.0 {
        (scale as f32).clamp(1.0, 3.0)
    } else {
        2.0
    }
}

#[cfg(not(target_os = "macos"))]
fn display_scale_factor() -> f32 {
    2.0
}

/// Read `path` and decide how to show it. Blocking: run with `jobs::blocking`.
pub(super) fn read(path: &Path, max_pane_px: u32) -> Preview {
    let ext = ext(path);
    if decodes(&ext) {
        return decode(path, max_pane_px);
    }
    if is_image(&ext) || crate::native_view::shows_natively(path) {
        return Preview::Native;
    }
    let size = match std::fs::metadata(path) {
        Ok(m) => m.len(),
        Err(e) => return Preview::Failed(e.to_string()),
    };
    if size > READ_LIMIT {
        return Preview::TooLarge(size);
    }
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => return Preview::Failed(e.to_string()),
    };
    // NUL bytes in the first 8 KB: treat as binary, as git does.
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return Preview::Binary(size);
    }
    let Ok(mut text) = String::from_utf8(bytes) else {
        return Preview::Binary(size);
    };
    let cut = text.len() > TEXT_LIMIT;
    if cut {
        let mut end = TEXT_LIMIT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    let (source, raw_range) = if matches!(ext.as_str(), "md" | "markdown" | "mdx") {
        let len = text.len();
        (text, (0, len))
    } else {
        let lang = lang_for(&ext, path);
        fenced(lang, &text)
    };
    Preview::Text {
        source,
        raw_range,
        cut,
    }
}

/// Target longest side (`max(w, h)`) so an image fills `max_pane_px` cleanly
/// without upscaling, never exceeds `max_dim` on either axis, and stays within
/// `MAX_DECODED_BYTES` RGBA memory. Preserves full pane-width sharpness on tall
/// full-page portrait screenshots.
fn target_max_side(w: u32, h: u32, max_pane_px: u32, max_dim: u32) -> u32 {
    let pane = max_pane_px.clamp(1, max_dim);
    if w == 0 || h == 0 {
        return pane;
    }
    let wf = f64::from(w);
    let hf = f64::from(h);
    let bytes_at_native = wf * hf * 4.0;
    let byte_scale = if bytes_at_native > MAX_DECODED_BYTES as f64 {
        (MAX_DECODED_BYTES as f64 / bytes_at_native).sqrt()
    } else {
        1.0
    };
    let scale = (f64::from(pane) / wf)
        .min(f64::from(max_dim) / hf)
        .min(byte_scale)
        .min(1.0);
    let longest = f64::from(w.max(h));
    (longest * scale).ceil().clamp(1.0, f64::from(max_dim)) as u32
}

fn decode(path: &Path, max_pane_px: u32) -> Preview {
    match std::fs::metadata(path) {
        Ok(m) if m.len() > READ_LIMIT * 4 => return Preview::TooLarge(m.len()),
        Ok(_) => {}
        Err(e) => return Preview::Failed(e.to_string()),
    }
    match decode_rgba(path, max_pane_px) {
        Some((w, h, rgba)) => {
            let pixels = Pixels::new();
            pixels.set(w, h, rgba);
            Preview::Image(pixels, w as f32 / (h.max(1)) as f32)
        }
        // Formats the decoder doesn't know still show through QuickLook.
        None => Preview::Native,
    }
}

fn decode_rgba(path: &Path, max_pane_px: u32) -> Option<(u32, u32, Vec<u8>)> {
    #[cfg(target_os = "macos")]
    if let Some(decoded) = mac_imageio::decode_thumbnail(path, max_pane_px, MAX_TEXTURE_DIM) {
        return Some(decoded);
    }
    decode_fallback(path, max_pane_px)
}

fn decode_fallback(path: &Path, max_pane_px: u32) -> Option<(u32, u32, Vec<u8>)> {
    match image::open(path) {
        Ok(img) => {
            let (w, h) = (img.width(), img.height());
            let max_side = target_max_side(w, h, max_pane_px, MAX_TEXTURE_DIM);
            let scaled = if w.max(h) > max_side {
                img.thumbnail(max_side, max_side)
            } else {
                img
            };
            let rgba = scaled.into_rgba8();
            let (out_w, out_h) = rgba.dimensions();
            Some((out_w, out_h, rgba.into_raw()))
        }
        Err(e) => {
            tracing::debug!(error = %e, "image decode failed, previewing natively");
            None
        }
    }
}

#[cfg(target_os = "macos")]
mod mac_imageio {
    use std::ffi::c_void;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    type CfRef = *const c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CgPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CgSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CgRect {
        origin: CgPoint,
        size: CgSize,
    }

    const CF_NUMBER_SINT32: isize = 3;
    /// `kCGImageAlphaPremultipliedLast (1) | kCGBitmapByteOrder32Big (4 << 12)`
    const RGBA8_PREMULTIPLIED_BIG: u32 = 1 | (4 << 12);

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFBooleanTrue: CfRef;
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        fn CFRelease(cf: CfRef);
        fn CFURLCreateFromFileSystemRepresentation(
            allocator: CfRef,
            buffer: *const u8,
            buf_len: isize,
            is_directory: bool,
        ) -> CfRef;
        fn CFDictionaryCreate(
            allocator: CfRef,
            keys: *const CfRef,
            values: *const CfRef,
            num_values: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CfRef;
        fn CFDictionaryGetValue(dict: CfRef, key: CfRef) -> CfRef;
        fn CFNumberCreate(allocator: CfRef, kind: isize, value: *const c_void) -> CfRef;
        fn CFNumberGetValue(number: CfRef, kind: isize, out: *mut c_void) -> bool;
    }

    #[link(name = "ImageIO", kind = "framework")]
    unsafe extern "C" {
        static kCGImagePropertyPixelWidth: CfRef;
        static kCGImagePropertyPixelHeight: CfRef;
        static kCGImagePropertyOrientation: CfRef;
        static kCGImageSourceCreateThumbnailFromImageAlways: CfRef;
        static kCGImageSourceCreateThumbnailWithTransform: CfRef;
        static kCGImageSourceThumbnailMaxPixelSize: CfRef;
        static kCGImageSourceShouldCacheImmediately: CfRef;
        fn CGImageSourceCreateWithURL(url: CfRef, options: CfRef) -> CfRef;
        fn CGImageSourceCopyPropertiesAtIndex(isrc: CfRef, index: usize, options: CfRef) -> CfRef;
        fn CGImageSourceCreateThumbnailAtIndex(isrc: CfRef, index: usize, options: CfRef) -> CfRef;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        static kCGColorSpaceSRGB: CfRef;
        fn CGColorSpaceCreateWithName(name: CfRef) -> CfRef;
        fn CGColorSpaceCreateDeviceRGB() -> CfRef;
        fn CGImageGetWidth(image: CfRef) -> usize;
        fn CGImageGetHeight(image: CfRef) -> usize;
        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: CfRef,
            bitmap_info: u32,
        ) -> CfRef;
        fn CGContextDrawImage(ctx: CfRef, rect: CgRect, image: CfRef);
    }

    struct OwnedCf(CfRef);

    impl OwnedCf {
        fn new(raw: CfRef) -> Option<Self> {
            (!raw.is_null()).then_some(Self(raw))
        }
    }

    impl Drop for OwnedCf {
        fn drop(&mut self) {
            // SAFETY: owned by the CoreFoundation create/copy rule.
            unsafe { CFRelease(self.0) };
        }
    }

    fn dict_i32(dict: CfRef, key: CfRef) -> Option<i32> {
        // SAFETY: `dict` is a valid CFDictionary and `key` is a static CFStringRef.
        let val = unsafe { CFDictionaryGetValue(dict, key) };
        if val.is_null() {
            return None;
        }
        let mut out = 0i32;
        // SAFETY: `val` is a non-null CFNumberRef from ImageIO properties;
        // `CFNumberGetValue` returns false if conversion fails.
        let ok = unsafe { CFNumberGetValue(val, CF_NUMBER_SINT32, (&raw mut out).cast()) };
        ok.then_some(out)
    }

    /// Decode `path` directly to a downscaled straight-alpha RGBA8 buffer via
    /// macOS ImageIO, avoiding full-resolution RGBA allocation on large files.
    pub(super) fn decode_thumbnail(
        path: &Path,
        max_pane_px: u32,
        max_dim: u32,
    ) -> Option<(u32, u32, Vec<u8>)> {
        let raw_path = path.as_os_str().as_bytes();
        let path_len = isize::try_from(raw_path.len()).ok()?;
        // SAFETY: `raw_path` is a valid byte slice for `path_len` bytes.
        let url = OwnedCf::new(unsafe {
            CFURLCreateFromFileSystemRepresentation(
                std::ptr::null(),
                raw_path.as_ptr(),
                path_len,
                false,
            )
        })?;
        // SAFETY: `url.0` is a valid CFURLRef.
        let source = OwnedCf::new(unsafe { CGImageSourceCreateWithURL(url.0, std::ptr::null()) })?;

        let (src_w, src_h) = read_oriented_dimensions(source.0);
        let max_side = super::target_max_side(src_w, src_h, max_pane_px, max_dim);
        let max_side_i32 = i32::try_from(max_side).ok()?;

        // SAFETY: `max_side_i32` is a valid stack `i32`.
        let max_num = OwnedCf::new(unsafe {
            CFNumberCreate(
                std::ptr::null(),
                CF_NUMBER_SINT32,
                (&raw const max_side_i32).cast(),
            )
        })?;

        // SAFETY: static CFString/CFBoolean keys and live `max_num`.
        let opts = unsafe {
            let keys = [
                kCGImageSourceCreateThumbnailFromImageAlways,
                kCGImageSourceCreateThumbnailWithTransform,
                kCGImageSourceShouldCacheImmediately,
                kCGImageSourceThumbnailMaxPixelSize,
            ];
            let values = [kCFBooleanTrue, kCFBooleanTrue, kCFBooleanTrue, max_num.0];
            OwnedCf::new(CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                keys.len() as isize,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            ))
        }?;

        // SAFETY: `source.0` and `opts.0` are valid CF objects.
        let image =
            OwnedCf::new(unsafe { CGImageSourceCreateThumbnailAtIndex(source.0, 0, opts.0) })?;
        // SAFETY: `image.0` is a valid CGImageRef.
        let (w_usize, h_usize) = unsafe { (CGImageGetWidth(image.0), CGImageGetHeight(image.0)) };
        if w_usize == 0 || h_usize == 0 {
            return None;
        }
        let w = u32::try_from(w_usize).ok()?;
        let h = u32::try_from(h_usize).ok()?;
        let bytes_per_row = w_usize.checked_mul(4)?;
        let total_bytes = bytes_per_row.checked_mul(h_usize)?;

        // SAFETY: `kCGColorSpaceSRGB` is a static CFStringRef.
        let color_space = OwnedCf::new(unsafe {
            let srgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
            if srgb.is_null() {
                CGColorSpaceCreateDeviceRGB()
            } else {
                srgb
            }
        })?;

        let mut rgba = vec![0u8; total_bytes];
        // SAFETY: `rgba` has exact length `bytes_per_row * h_usize` and stays
        // alive until `ctx` is dropped before returning.
        let ctx = OwnedCf::new(unsafe {
            CGBitmapContextCreate(
                rgba.as_mut_ptr().cast(),
                w_usize,
                h_usize,
                8,
                bytes_per_row,
                color_space.0,
                RGBA8_PREMULTIPLIED_BIG,
            )
        })?;
        let rect = CgRect {
            origin: CgPoint { x: 0.0, y: 0.0 },
            size: CgSize {
                width: w_usize as f64,
                height: h_usize as f64,
            },
        };
        // SAFETY: `ctx.0` and `image.0` are valid CoreGraphics objects.
        unsafe { CGContextDrawImage(ctx.0, rect, image.0) };
        drop(ctx);

        unpremultiply_rgba_in_place(&mut rgba);
        Some((w, h, rgba))
    }

    fn read_oriented_dimensions(source: CfRef) -> (u32, u32) {
        // SAFETY: `source` is a valid CGImageSourceRef.
        let Some(props) = OwnedCf::new(unsafe {
            CGImageSourceCopyPropertiesAtIndex(source, 0, std::ptr::null())
        }) else {
            return (0, 0);
        };
        // SAFETY: static ImageIO property keys.
        let (w, h, orient) = unsafe {
            (
                dict_i32(props.0, kCGImagePropertyPixelWidth)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0),
                dict_i32(props.0, kCGImagePropertyPixelHeight)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0),
                dict_i32(props.0, kCGImagePropertyOrientation).unwrap_or(1),
            )
        };
        // EXIF orientations 5..=8 swap width and height after transform.
        if (5..=8).contains(&orient) {
            (h, w)
        } else {
            (w, h)
        }
    }

    fn unpremultiply_rgba_in_place(rgba: &mut [u8]) {
        for px in rgba.as_chunks_mut::<4>().0 {
            let a = px[3];
            if a == 255 {
                continue;
            }
            if a == 0 {
                px[0] = 0;
                px[1] = 0;
                px[2] = 0;
                continue;
            }
            let alpha = u32::from(a);
            let half = alpha / 2;
            px[0] = ((u32::from(px[0]) * 255 + half) / alpha).min(255) as u8;
            px[1] = ((u32::from(px[1]) * 255 + half) / alpha).min(255) as u8;
            px[2] = ((u32::from(px[2]) * 255 + half) / alpha).min(255) as u8;
        }
    }
}

fn ext(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// Image types decoded here.
fn decodes(ext: &str) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "webp")
}

pub(super) fn is_image(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "tiff"
    )
}

/// Fence names for common extensions; anything else is plain text.
fn lang_for(ext: &str, path: &Path) -> &'static str {
    match ext {
        "rs" => "rust",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "jsx",
        "py" => "python",
        "go" => "go",
        "rb" => "ruby",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "swift" => "swift",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "cpp",
        "cs" => "csharp",
        "php" => "php",
        "sh" | "bash" | "zsh" => "bash",
        "json" | "jsonc" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "html" | "htm" => "html",
        "css" | "scss" => "css",
        "sql" => "sql",
        "lua" => "lua",
        "xml" | "plist" => "xml",
        "tex" => "latex",
        _ => match path.file_name().and_then(|n| n.to_str()) {
            Some("Dockerfile") => "dockerfile",
            Some("Makefile") => "makefile",
            _ => "text",
        },
    }
}

/// A fence longer than any backtick run inside, so code can't close it.
fn fenced(lang: &str, text: &str) -> (String, (usize, usize)) {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat((longest + 1).max(3));
    let start = fence.len() + lang.len() + 1;
    let end = start + text.len();
    (format!("{fence}{lang}\n{text}\n{fence}"), (start, end))
}

/// The file's body. `key` must be stable per file so Markdown keeps its blocks.
fn render(s: &State, k: &Kit, opened: &Opened, key: &str) -> El {
    let p = &s.palette;
    let note = |content: String| ui::para(content, sm(), p.text_muted);
    match &opened.preview {
        Preview::Loading => ui::loading(k).key(format!("{key}-loading")),
        Preview::Failed(e) => ui::para(e.clone(), sm(), p.danger),
        Preview::TooLarge(size) => note(format!(
            "{} is too large to show here. Open it in its app.",
            zlo_client::attachments::format_bytes(*size)
        )),
        Preview::Binary(size) => note(format!(
            "Binary file, {}. Open it in its app.",
            zlo_client::attachments::format_bytes(*size)
        )),
        Preview::Native => crate::native_view::surface(crate::native_view::Slot::Preview),
        Preview::Image(pixels, aspect) => el()
            .key(format!("{key}-image"))
            .w_full()
            .aspect_ratio(aspect.max(0.05))
            .pixels_fit(pixels, SurfaceFit::Fit),
        Preview::Text { source, cut, .. } => {
            let cut = *cut;
            let version = (
                source.as_str(),
                cut,
                s.palette_rev,
                s.prefs.ui_font_size.to_bits(),
            );
            memo(format!("side-preview-memo:{key}"), version, || {
                let mut col = col().key(format!("{key}-text")).w_full().gap(8.).child(
                    Markdown::new(source.as_str())
                        .selectable(true)
                        .build(k)
                        .key(format!("side-preview:{key}")),
                );
                if cut {
                    col = col.child(ui::line("Showing the first 256 KB.", xs(), p.text_faint));
                }
                col
            })
        }
    }
}

/// Land a file's read `preview` in `opened`. The first read after the
/// person opened it crossfades from the spinner (the read lands from a job,
/// which Rune would apply at once); a rewrite of a file already shown
/// swaps in place.
pub(super) fn land(opened: &mut Opened, preview: Preview, tx: &mut rune::Tx) {
    if matches!(opened.preview, Preview::Loading) {
        tx.animated();
    }
    opened.preview = preview;
}

/// The body below the toolbar: a native view fills it edge to edge,
/// everything else scrolls with padding.
pub(super) fn body(s: &State, k: &Kit, opened: &Opened, key: &str) -> El {
    measured(s, k, opened, key, None)
}

/// [`body`] with text set no wider than `measure`: a wide pane reads as a
/// page, not as lines running its whole width. Pictures and native views
/// keep the room.
pub(super) fn measured(s: &State, k: &Kit, opened: &Opened, key: &str, measure: Option<f32>) -> El {
    let file = opened.path.display().to_string();
    if matches!(opened.preview, Preview::Native) {
        return ui::fill_col().child(render(s, k, opened, &file));
    }
    let content = render(s, k, opened, &file);
    let content = match measure.filter(|_| matches!(opened.preview, Preview::Text { .. })) {
        Some(measure) => el().w_full().max_w(measure).child(content),
        None => content,
    };
    ui::scroll(key.to_string(), el().w_full().padding(12.).child(content))
}

/// Back, the file name, then Open and Reveal for the local copy.
pub(super) fn toolbar(
    s: &State,
    k: &Kit,
    opened: &Opened,
    key: &str,
    on_back: fn(&mut State),
) -> El {
    let p = &s.palette;
    let open = opened.path.clone();
    let reveal = opened.path.clone();
    col()
        .w_full()
        .child(
            row()
                .w_full()
                .px(8.)
                .py(4.)
                .gap(4.)
                .items_center()
                .child(
                    ui::ibtn(&icons::CHEVRON_LEFT, "Back")
                        .on_press(on_back)
                        .build(k)
                        .key(format!("{key}-back")),
                )
                .child(
                    ui::line(opened.title.clone(), sm_med(), p.text)
                        .grow(1.)
                        .min_w(0.),
                )
                .child(
                    ui::ibtn(&icons::EXTERNAL_LINK, "Open in its app")
                        .on_press(move |_: &mut State| ui::open_path(&open, false))
                        .build(k)
                        .key(format!("{key}-open")),
                )
                .child(
                    ui::ibtn(
                        &icons::FOLDER,
                        zlo_client::mac_or!("Show in Finder", "Show in Files"),
                    )
                    .on_press(move |_: &mut State| ui::open_path(&reveal, true))
                    .build(k)
                    .key(format!("{key}-reveal")),
                ),
        )
        .child(el().w_full().h(1.).fill(p.border))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fences_outgrow_backtick_runs() {
        assert_eq!(fenced("rust", "a").0, "```rust\na\n```");
        assert!(fenced("md", "x ```` y").0.starts_with("`````md"));
    }

    #[test]
    fn text_files_pick_a_fence_language() {
        assert_eq!(lang_for("rs", Path::new("a.rs")), "rust");
        assert_eq!(lang_for("", Path::new("Dockerfile")), "dockerfile");
    }

    #[test]
    fn target_max_side_clamps_landscape_preserves_portrait_width_and_never_upscales() {
        // Large 8000x6000 photo in an 800px pane -> 800x600 (max side 800).
        assert_eq!(target_max_side(8000, 6000, 800, MAX_TEXTURE_DIM), 800);
        // Tall 1290x8000 full-page screenshot in a 2400px retina pane stays full 1290x8000.
        assert_eq!(target_max_side(1290, 8000, 2400, MAX_TEXTURE_DIM), 8000);
        // Ultra-tall 800x20000 image hits the 16384 Metal max-texture cap.
        assert_eq!(
            target_max_side(800, 20000, 2400, MAX_TEXTURE_DIM),
            MAX_TEXTURE_DIM
        );
        // Pathological 16000x16000 (1 GiB RGBA) image clamps to the 48 MiB pixel budget.
        let bounded = target_max_side(16000, 16000, 16000, MAX_TEXTURE_DIM);
        assert!(
            u64::from(bounded) * u64::from(bounded) * 4 <= MAX_DECODED_BYTES + 256 * 1024,
            "16000x16000 should clamp near MAX_DECODED_BYTES, got side {bounded}"
        );
        // Small 100x80 icon is never upscaled.
        assert_eq!(target_max_side(100, 80, 2400, MAX_TEXTURE_DIM), 100);
    }

    #[test]
    fn decode_rgba_downscales_large_images_and_preserves_rgba_channels() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Large 2400x1600 image decoded for a 600px pane -> 600x400.
        let large_path = dir.path().join("large.png");
        let large = image::RgbaImage::from_pixel(2400, 1600, image::Rgba([200, 80, 40, 255]));
        large.save(&large_path).unwrap();
        let (w, h, rgba) = decode_rgba(&large_path, 600).expect("decode large png");
        assert_eq!((w, h), (600, 400));
        assert_eq!(rgba.len(), 600 * 400 * 4);
        // Channel order check (R, G, B, A).
        assert!((i32::from(rgba[0]) - 200).abs() <= 4, "R={}", rgba[0]);
        assert!((i32::from(rgba[1]) - 80).abs() <= 4, "G={}", rgba[1]);
        assert!((i32::from(rgba[2]) - 40).abs() <= 4, "B={}", rgba[2]);
        assert_eq!(rgba[3], 255);

        // 2. Small semi-transparent 64x32 image is not upscaled and un-premultiplies cleanly.
        let small_path = dir.path().join("small.png");
        let small = image::RgbaImage::from_pixel(64, 32, image::Rgba([200, 100, 50, 128]));
        small.save(&small_path).unwrap();
        let (sw, sh, srgba) = decode_rgba(&small_path, 800).expect("decode small png");
        assert_eq!((sw, sh), (64, 32));
        assert!((i32::from(srgba[0]) - 200).abs() <= 4, "R={}", srgba[0]);
        assert!((i32::from(srgba[1]) - 100).abs() <= 4, "G={}", srgba[1]);
        assert!((i32::from(srgba[2]) - 50).abs() <= 4, "B={}", srgba[2]);
        assert!((i32::from(srgba[3]) - 128).abs() <= 2, "A={}", srgba[3]);
    }
}
