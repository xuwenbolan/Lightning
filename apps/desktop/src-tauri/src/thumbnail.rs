//! Real file previews for list rows, rendered by the OS the same way Finder / Explorer do it:
//! Quick Look (`QLThumbnailGenerator`) on macOS, the Shell (`IShellItemImageFactory`) on Windows.
//!
//! The webview loads them as images from the `thumb` URI scheme (`convertFileSrc(path, "thumb")`
//! on the frontend). Only *content* thumbnails are produced; when the OS has none (unknown type,
//! missing file, other platforms) the request fails and the UI keeps its own type icon.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::SystemTime,
};

use crate::files::KnownFiles;
use lightning_core::LightningService;
use percent_encoding::percent_decode_str;
use tauri::http::{header, Request, Response, StatusCode};

pub const SCHEME: &str = "thumb";

const DEFAULT_SIZE: u32 = 96;
const MAX_SIZE: u32 = 512;
const CACHE_ENTRIES: usize = 256;
/// The Shell may hand back a larger bitmap than asked for, so the entry count alone does not
/// bound the memory.
const CACHE_BYTES: usize = 32 * 1024 * 1024;

type CacheKey = (PathBuf, u32, Option<SystemTime>, u64);

#[derive(Default)]
struct CacheState {
    images: HashMap<CacheKey, Arc<Vec<u8>>>,
    /// Oldest first.
    order: VecDeque<CacheKey>,
    bytes: usize,
}

/// Small in-memory cache of encoded PNGs, oldest out first. The OS keeps its own on-disk
/// caches, so this only saves re-rendering while the user scrolls the same list.
struct ThumbnailCache {
    max_entries: usize,
    max_bytes: usize,
    state: Mutex<CacheState>,
}

impl ThumbnailCache {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries,
            max_bytes,
            state: Mutex::default(),
        }
    }

    fn get(&self, key: &CacheKey) -> Option<Arc<Vec<u8>>> {
        self.state.lock().ok()?.images.get(key).cloned()
    }

    fn put(&self, key: CacheKey, png: Arc<Vec<u8>>) {
        // One huge image is not worth emptying the cache for.
        if png.len() > self.max_bytes / 4 {
            return;
        }
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.bytes += png.len();
        match state.images.insert(key.clone(), png) {
            Some(replaced) => state.bytes -= replaced.len(),
            None => state.order.push_back(key),
        }
        while state.order.len() > self.max_entries || state.bytes > self.max_bytes {
            let Some(oldest) = state.order.pop_front() else {
                break;
            };
            if let Some(evicted) = state.images.remove(&oldest) {
                state.bytes -= evicted.len();
            }
        }
    }
}

/// Handle one `thumb://localhost/<percent-encoded path>?size=<px>` request.
/// Blocking: call it from a blocking thread.
pub fn serve(
    known: &KnownFiles,
    service: &LightningService,
    request: &Request<Vec<u8>>,
) -> Response<Vec<u8>> {
    static CACHE: LazyLock<ThumbnailCache> =
        LazyLock::new(|| ThumbnailCache::new(CACHE_ENTRIES, CACHE_BYTES));
    let cache = &*CACHE;
    let uri = request.uri();
    let raw = uri.path().trim_start_matches('/');
    let Ok(decoded) = percent_decode_str(raw).decode_utf8() else {
        return status(StatusCode::BAD_REQUEST);
    };
    let path = PathBuf::from(decoded.as_ref());
    let size = uri
        .query()
        .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("size=")))
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(DEFAULT_SIZE)
        .clamp(16, MAX_SIZE);

    // The webview may only preview files the app itself sent or received, never arbitrary
    // paths. Answered from memory: a list of rows asks once per row.
    if !known.contains(service, &path) {
        return status(StatusCode::FORBIDDEN);
    }
    let Ok(meta) = std::fs::metadata(&path) else {
        return status(StatusCode::NOT_FOUND);
    };
    let key = (path.clone(), size, meta.modified().ok(), meta.len());
    let png = match cache.get(&key) {
        Some(png) => png,
        None => match render_png(&path, size) {
            Some(png) => {
                let png = Arc::new(png);
                cache.put(key, png.clone());
                png
            }
            None => return status(StatusCode::NOT_FOUND),
        },
    };
    // No CORS header: the previews are for `<img>` in the app's own pages, and no other
    // origin has any business reading them.
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/png")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(png.as_ref().clone())
        .unwrap_or_else(|_| status(StatusCode::INTERNAL_SERVER_ERROR))
}

fn status(code: StatusCode) -> Response<Vec<u8>> {
    let mut res = Response::new(Vec::new());
    *res.status_mut() = code;
    res
}

/// What became of a Quick Look request, shared between the thread that waits for it and the
/// completion handler Quick Look calls on a thread of its own.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum QuickLook {
    Pending,
    /// The handler ran; `true` when the image was written.
    Finished(bool),
    /// The waiter gave up. An image written from now on is the handler's to delete.
    Abandoned,
}

#[cfg(target_os = "macos")]
fn render_png(path: &Path, size: u32) -> Option<Vec<u8>> {
    use block2::RcBlock;
    use objc2::AnyThread;
    use objc2_core_foundation::CGSize;
    use objc2_foundation::{NSError, NSString, NSURL};
    use objc2_quick_look_thumbnailing::{
        QLThumbnailGenerationRequest, QLThumbnailGenerationRequestRepresentationTypes,
        QLThumbnailGenerator,
    };
    use objc2_uniform_type_identifiers::UTType;
    use std::sync::{Condvar, PoisonError};
    use std::time::Duration;

    let out = std::env::temp_dir().join(format!("lightning-thumb-{}.png", uuid::Uuid::new_v4()));
    let shared = Arc::new((Mutex::new(QuickLook::Pending), Condvar::new()));

    // SAFETY: plain Foundation / QuickLookThumbnailing calls with valid, retained arguments. The
    // completion block only touches the shared state and the output file, and is retained by
    // the generator until called.
    let (generator, request) = unsafe {
        let file_url = NSURL::fileURLWithPath(&NSString::from_str(path.to_str()?));
        let out_url = NSURL::fileURLWithPath(&NSString::from_str(out.to_str()?));
        let png_type = UTType::typeWithIdentifier(&NSString::from_str("public.png"))?;
        let edge = f64::from(size);
        let request =
            QLThumbnailGenerationRequest::initWithFileAtURL_size_scale_representationTypes(
                QLThumbnailGenerationRequest::alloc(),
                &file_url,
                CGSize::new(edge, edge),
                1.0,
                // Content previews only; no generic file-type icons.
                QLThumbnailGenerationRequestRepresentationTypes::Thumbnail,
            );
        let done = RcBlock::new({
            let (shared, out) = (shared.clone(), out.clone());
            move |err: *mut NSError| {
                let (state, finished) = &*shared;
                let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
                if *state == QuickLook::Pending {
                    *state = QuickLook::Finished(err.is_null());
                    finished.notify_one();
                } else {
                    // Nobody is waiting any more: without this a late result would stay in
                    // the temporary folder for good.
                    let _ = std::fs::remove_file(&out);
                }
            }
        });
        let generator = QLThumbnailGenerator::sharedGenerator();
        generator.saveBestRepresentationForRequest_toFileAtURL_asContentType_completionHandler(
            &request, &out_url, &png_type, &done,
        );
        (generator, request)
    };

    let (state, finished) = &*shared;
    let waiting = state.lock().unwrap_or_else(PoisonError::into_inner);
    let (mut state, _) = finished
        .wait_timeout_while(waiting, Duration::from_secs(10), |state| {
            *state == QuickLook::Pending
        })
        .unwrap_or_else(PoisonError::into_inner);
    let written = match *state {
        QuickLook::Finished(written) => written,
        _ => {
            *state = QuickLook::Abandoned;
            false
        }
    };
    let abandoned = *state == QuickLook::Abandoned;
    drop(state);
    if abandoned {
        // Stop the work instead of letting it run on for a result nobody will read.
        // SAFETY: `generator` and `request` are alive; the call only withdraws the request.
        unsafe { generator.cancelRequest(&request) };
    }
    let bytes = if written {
        std::fs::read(&out).ok()
    } else {
        None
    };
    let _ = std::fs::remove_file(&out);
    bytes
}

#[cfg(target_os = "windows")]
fn render_png(path: &Path, size: u32) -> Option<Vec<u8>> {
    use std::ffi::c_void;
    use windows::core::HSTRING;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
        SIIGBF_THUMBNAILONLY,
    };

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: balances the successful CoInitializeEx on this same thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    // SAFETY: standard Shell/GDI calls; every handle created here is released before returning.
    unsafe {
        let _com = ComGuard(CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok());
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()?;
        let edge = i32::try_from(size).ok()?;
        // THUMBNAILONLY: fail instead of handing back the generic file-type icon.
        let hbmp = factory
            .GetImage(
                SIZE { cx: edge, cy: edge },
                SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK,
            )
            .ok()?;
        let obj = HGDIOBJ(hbmp.0);

        let mut bm = BITMAP::default();
        let got = GetObjectW(
            obj,
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut BITMAP as *mut c_void),
        );
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        if got == 0 || w <= 0 || h <= 0 {
            let _ = DeleteObject(obj);
            return None;
        }

        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
        let dc = CreateCompatibleDC(None);
        let lines = GetDIBits(
            dc,
            hbmp,
            0,
            h as u32,
            Some(bgra.as_mut_ptr() as *mut c_void),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(dc);
        let _ = DeleteObject(obj);
        if lines == 0 {
            return None;
        }
        encode_png(w as u32, h as u32, bgra_premultiplied_to_rgba(bgra))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn render_png(_path: &Path, _size: u32) -> Option<Vec<u8>> {
    None
}

/// Shell bitmaps are premultiplied BGRA. Many (JPEG/video frames) carry no alpha at all, i.e.
/// every alpha byte is 0; those are opaque.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn bgra_premultiplied_to_rgba(mut px: Vec<u8>) -> Vec<u8> {
    let has_alpha = px.chunks_exact(4).any(|p| p[3] != 0);
    for p in px.chunks_exact_mut(4) {
        p.swap(0, 2);
        if !has_alpha {
            p[3] = 255;
        } else if p[3] != 0 && p[3] != 255 {
            let a = u16::from(p[3]);
            for c in &mut p[..3] {
                *c = ((u16::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    px
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn encode_png(width: u32, height: u32, rgba: Vec<u8>) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().ok()?;
        writer.write_image_data(&rgba).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> CacheKey {
        (PathBuf::from(name), 96, None, 0)
    }

    #[test]
    fn the_cache_is_bounded_by_bytes_as_well_as_by_entries() {
        let cache = ThumbnailCache::new(3, 100);
        cache.put(key("a"), Arc::new(vec![0; 20]));
        cache.put(key("b"), Arc::new(vec![0; 20]));
        cache.put(key("c"), Arc::new(vec![0; 20]));
        // A fourth entry pushes the oldest out.
        cache.put(key("d"), Arc::new(vec![0; 20]));
        assert!(cache.get(&key("a")).is_none());
        assert!(cache.get(&key("d")).is_some());

        // Three entries fit by count, but not by size: the oldest go until they do.
        let cache = ThumbnailCache::new(8, 100);
        for name in ["a", "b", "c", "d", "e"] {
            cache.put(key(name), Arc::new(vec![0; 25]));
        }
        assert!(cache.get(&key("a")).is_none());
        for name in ["b", "c", "d", "e"] {
            assert!(cache.get(&key(name)).is_some(), "{name}");
        }
        assert_eq!(cache.state.lock().unwrap().bytes, 100);
    }

    #[test]
    fn an_oversized_image_is_served_but_not_kept() {
        let cache = ThumbnailCache::new(8, 100);
        cache.put(key("small"), Arc::new(vec![0; 10]));
        cache.put(key("huge"), Arc::new(vec![0; 60]));
        assert!(cache.get(&key("huge")).is_none());
        assert!(cache.get(&key("small")).is_some());
    }

    #[test]
    fn replacing_an_entry_keeps_the_byte_count_right() {
        let cache = ThumbnailCache::new(8, 100);
        cache.put(key("a"), Arc::new(vec![0; 20]));
        cache.put(key("a"), Arc::new(vec![0; 10]));
        let state = cache.state.lock().unwrap();
        assert_eq!(state.bytes, 10);
        assert_eq!(state.order.len(), 1);
    }

    #[test]
    fn opaque_bitmap_without_alpha_becomes_opaque_rgba() {
        let px = bgra_premultiplied_to_rgba(vec![10, 20, 30, 0]);
        assert_eq!(px, vec![30, 20, 10, 255]);
    }

    #[test]
    fn premultiplied_pixels_are_unpremultiplied() {
        let px = bgra_premultiplied_to_rgba(vec![0, 0, 64, 128, 0, 0, 0, 0]);
        assert_eq!(&px[..4], &[128, 0, 0, 128]);
        assert_eq!(&px[4..], &[0, 0, 0, 0]);
    }

    #[test]
    fn encodes_valid_png() {
        let png = encode_png(1, 1, vec![1, 2, 3, 255]).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }
}
