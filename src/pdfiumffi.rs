// The part of PDFium's C API that `pdfium.rs` needs: open a document from a
// file, count pages, rasterise one. It replaces `pdfium-render` and repeats what
// that crate did around each call (form environment, render flags, rounding,
// byte order), so pages come out pixel for pixel as before.
//
// PDFium is not thread-safe, so every public operation holds one process-wide
// lock for all of its FFI calls. The handles are raw pointers, which also keeps
// `Document` on the thread that opened it.

use std::ffi::{c_char, c_int, c_uchar, c_ulong, c_void};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock};

use super::dl::Library;

type Handle = *mut c_void;

/// `FPDF_ANNOT`: draw annotations.
const ANNOT: c_int = 0x01;
/// `FPDF_REVERSE_BYTE_ORDER`: write RGBA rather than BGRA.
const REVERSE_BYTE_ORDER: c_int = 0x10;
/// `FPDFBitmap_BGRA`.
const BGRA: c_int = 4;
/// The `FORMTYPE_*` values that mean "has a form": AcroForm and the two XFA kinds.
const FORM_TYPES: std::ops::RangeInclusive<c_int> = 1..=3;

/// Largest raster accepted, 1 GiB of pixels. Page sizes come from the file, and
/// a hostile one could otherwise ask for all the memory there is.
const MAX_PIXELS: u64 = 1 << 28;

/// `FPDF_FILEACCESS`, followed by the file its callback reads. `repr(C)` keeps
/// the three fields PDFium knows about first.
#[repr(C)]
struct FileAccess {
    len: c_ulong,
    get_block: unsafe extern "C" fn(*mut c_void, c_ulong, *mut c_uchar, c_ulong) -> c_int,
    param: *mut c_void,
    file: File,
}

/// Fill `buf` with the `size` bytes at `position` for PDFium: 1 on success, 0 on
/// any failure, including a file that shrank under us.
unsafe extern "C" fn get_block(
    param: *mut c_void,
    position: c_ulong,
    buf: *mut c_uchar,
    size: c_ulong,
) -> c_int {
    // SAFETY: `param` is the `File` inside the boxed `FileAccess` that the
    // document keeps alive, and `buf` has room for `size` bytes.
    let (file, buf) = unsafe {
        (
            &mut *param.cast::<File>(),
            std::slice::from_raw_parts_mut(buf, size as usize),
        )
    };
    #[allow(clippy::useless_conversion)] // `c_ulong` is 32 bits on Windows.
    let position = u64::from(position);
    if file.seek(SeekFrom::Start(position)).is_err() {
        return 0;
    }
    c_int::from(file.read_exact(buf).is_ok())
}

/// `FPDF_FORMFILLINFO` version 2 with every callback null: sucher never interacts
/// with a form, but without an environment field values are not drawn. In C it is
/// an int, 16 pointers, another int (`xfa_disabled`) and 17 more pointers.
#[repr(C)]
struct FormFillInfo {
    version: c_int,
    before_xfa: [usize; 16],
    xfa_disabled: c_int,
    after_xfa: [usize; 17],
}

/// The bound entry points. Lives in a static, so the library is never unloaded.
struct Api {
    _lib: Library,
    load_custom_document: unsafe extern "C" fn(*mut FileAccess, *const c_char) -> Handle,
    get_last_error: unsafe extern "C" fn() -> c_ulong,
    close_document: unsafe extern "C" fn(Handle),
    get_page_count: unsafe extern "C" fn(Handle) -> c_int,
    load_page: unsafe extern "C" fn(Handle, c_int) -> Handle,
    close_page: unsafe extern "C" fn(Handle),
    page_width: unsafe extern "C" fn(Handle) -> f32,
    page_height: unsafe extern "C" fn(Handle) -> f32,
    bitmap_create: unsafe extern "C" fn(c_int, c_int, c_int, *mut c_void, c_int) -> Handle,
    bitmap_fill: unsafe extern "C" fn(Handle, c_int, c_int, c_int, c_int, c_ulong) -> c_int,
    bitmap_buffer: unsafe extern "C" fn(Handle) -> *const u8,
    bitmap_stride: unsafe extern "C" fn(Handle) -> c_int,
    bitmap_destroy: unsafe extern "C" fn(Handle),
    render_page: unsafe extern "C" fn(Handle, Handle, c_int, c_int, c_int, c_int, c_int, c_int),
    init_form: unsafe extern "C" fn(Handle, *mut FormFillInfo) -> Handle,
    exit_form: unsafe extern "C" fn(Handle),
    form_type: unsafe extern "C" fn(Handle) -> c_int,
    draw_forms:
        unsafe extern "C" fn(Handle, Handle, Handle, c_int, c_int, c_int, c_int, c_int, c_int),
}

static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    // The lock guards no Rust data, so a poisoned one is still usable.
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

static API: OnceLock<Api> = OnceLock::new();

fn load(path: &Path) -> Result<Api, String> {
    // SAFETY: the caller of `Pdfium::bind_to_library` names a pdfium build; each
    // signature below is transcribed from `fpdfview.h` and `fpdf_formfill.h`.
    unsafe {
        let lib = Library::new(path)?;
        macro_rules! sym {
            ($name:literal) => {
                lib.get($name)?
            };
        }
        let init: unsafe extern "C" fn() = sym!(b"FPDF_InitLibrary");
        let api = Api {
            load_custom_document: sym!(b"FPDF_LoadCustomDocument"),
            get_last_error: sym!(b"FPDF_GetLastError"),
            close_document: sym!(b"FPDF_CloseDocument"),
            get_page_count: sym!(b"FPDF_GetPageCount"),
            load_page: sym!(b"FPDF_LoadPage"),
            close_page: sym!(b"FPDF_ClosePage"),
            page_width: sym!(b"FPDF_GetPageWidthF"),
            page_height: sym!(b"FPDF_GetPageHeightF"),
            bitmap_create: sym!(b"FPDFBitmap_CreateEx"),
            bitmap_fill: sym!(b"FPDFBitmap_FillRect"),
            bitmap_buffer: sym!(b"FPDFBitmap_GetBuffer"),
            bitmap_stride: sym!(b"FPDFBitmap_GetStride"),
            bitmap_destroy: sym!(b"FPDFBitmap_Destroy"),
            render_page: sym!(b"FPDF_RenderPageBitmap"),
            init_form: sym!(b"FPDFDOC_InitFormFillEnvironment"),
            exit_form: sym!(b"FPDFDOC_ExitFormFillEnvironment"),
            form_type: sym!(b"FPDF_GetFormType"),
            draw_forms: sym!(b"FPDF_FFLDraw"),
            _lib: lib,
        };
        init();
        Ok(api)
    }
}

/// The bound library.
#[derive(Clone, Copy)]
pub struct Pdfium {
    api: &'static Api,
}

impl Pdfium {
    /// Load and initialise the pdfium at `path`. The first library bound stays
    /// for the life of the process; later calls return it.
    pub fn bind_to_library(path: &Path) -> Result<Pdfium, String> {
        let _guard = lock();
        let api = match API.get() {
            Some(api) => api,
            None => {
                let api = load(path)?;
                API.get_or_init(|| api)
            }
        };
        Ok(Pdfium { api })
    }

    /// Open a document. It is read from the file as pages need it, not slurped.
    /// Encrypted documents open only if their user password is empty.
    pub fn load_pdf_from_file(&self, path: &str) -> Result<Document, String> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        let len = file.metadata().map_err(|e| e.to_string())?.len();
        let len = c_ulong::try_from(len).map_err(|_| "file too large".to_string())?;
        let mut access = Box::new(FileAccess {
            len,
            get_block,
            param: std::ptr::null_mut(),
            file,
        });
        access.param = (&raw mut access.file).cast();
        let access = Box::into_raw(access);

        let _guard = lock();
        // SAFETY: `access` stays allocated until the document is closed (or here,
        // on failure), and the password is a NUL-terminated empty string.
        unsafe {
            let handle = (self.api.load_custom_document)(access, c"".as_ptr());
            if handle.is_null() {
                let code = (self.api.get_last_error)();
                drop(Box::from_raw(access));
                return Err(load_error(code));
            }
            let mut info = Box::new(FormFillInfo {
                version: 2,
                before_xfa: [0; 16],
                xfa_disabled: 0,
                after_xfa: [0; 17],
            });
            let mut form = (self.api.init_form)(handle, &mut *info);
            if !form.is_null() && !FORM_TYPES.contains(&(self.api.form_type)(handle)) {
                (self.api.exit_form)(form);
                form = std::ptr::null_mut();
            }
            Ok(Document {
                api: self.api,
                handle,
                form,
                _info: info,
                access,
            })
        }
    }
}

/// `FPDF_GetLastError` after a failed load, in words.
fn load_error(code: c_ulong) -> String {
    match code {
        2 => "file error",
        3 => "not a PDF or corrupted",
        4 => "password required",
        5 => "unsupported security scheme",
        6 => "page not found or content error",
        _ => "unknown error",
    }
    .to_string()
}

/// An open document, closed on drop.
pub struct Document {
    api: &'static Api,
    handle: Handle,
    /// Null when the document has no form.
    form: Handle,
    /// PDFium keeps a pointer to it until the form environment is left.
    _info: Box<FormFillInfo>,
    /// From `Box::into_raw`; PDFium reads through it until the document closes.
    access: *mut FileAccess,
}

impl Document {
    pub fn page_count(&self) -> usize {
        let _guard = lock();
        // SAFETY: `handle` is open.
        unsafe { (self.api.get_page_count)(self.handle).max(0) as usize }
    }

    /// Load page `index` (0-based).
    pub fn page(&self, index: usize) -> Result<Page<'_>, String> {
        let count = self.page_count();
        let index = c_int::try_from(index)
            .ok()
            .filter(|_| index < count)
            .ok_or("page out of range")?;
        let _guard = lock();
        // SAFETY: `handle` is open and `index` is below the page count.
        let handle = unsafe { (self.api.load_page)(self.handle, index) };
        if handle.is_null() {
            return Err("page could not be loaded".to_string());
        }
        Ok(Page { doc: self, handle })
    }
}

impl Drop for Document {
    fn drop(&mut self) {
        let _guard = lock();
        // SAFETY: every `Page` borrows the document, so none is left. The form
        // environment goes before the document, the file access after it.
        unsafe {
            if !self.form.is_null() {
                (self.api.exit_form)(self.form);
            }
            (self.api.close_document)(self.handle);
            drop(Box::from_raw(self.access));
        }
    }
}

/// One loaded page.
pub struct Page<'a> {
    doc: &'a Document,
    handle: Handle,
}

impl Page<'_> {
    /// Width in points (1/72 inch), with the page's own rotation applied.
    pub fn width(&self) -> f32 {
        let _guard = lock();
        // SAFETY: `handle` is open.
        unsafe { (self.doc.api.page_width)(self.handle) }
    }

    /// Rasterise at `factor` pixels per point, on white, with annotations and
    /// filled form fields. Returns `(width, height, RGBA bytes)`.
    pub fn render(&self, factor: f32) -> Result<(u32, u32, Vec<u8>), String> {
        let api = self.doc.api;
        let _guard = lock();
        // SAFETY: the page is open; the bitmap is created with positive
        // dimensions, read within `stride * height` and destroyed before return.
        unsafe {
            let w = ((api.page_width)(self.handle) * factor).round() as c_int;
            let h = ((api.page_height)(self.handle) * factor).round() as c_int;
            if w <= 0 || h <= 0 || w as u64 * h as u64 > MAX_PIXELS {
                return Err(format!("cannot render a {w}x{h} page"));
            }
            let bitmap = (api.bitmap_create)(w, h, BGRA, std::ptr::null_mut(), 0);
            if bitmap.is_null() {
                return Err(format!("cannot allocate a {w}x{h} bitmap"));
            }
            (api.bitmap_fill)(bitmap, 0, 0, w, h, 0xFFFF_FFFF);
            let flags = ANNOT | REVERSE_BYTE_ORDER;
            (api.render_page)(bitmap, self.handle, 0, 0, w, h, 0, flags);
            if !self.doc.form.is_null() {
                (api.draw_forms)(self.doc.form, bitmap, self.handle, 0, 0, w, h, 0, flags);
            }
            let buffer = (api.bitmap_buffer)(bitmap);
            let stride = (api.bitmap_stride)(bitmap);
            let pixels = if buffer.is_null() || stride != w * 4 {
                Err("unexpected bitmap layout".to_string())
            } else {
                Ok(std::slice::from_raw_parts(buffer, stride as usize * h as usize).to_vec())
            };
            (api.bitmap_destroy)(bitmap);
            Ok((w as u32, h as u32, pixels?))
        }
    }
}

impl Drop for Page<'_> {
    fn drop(&mut self) {
        let _guard = lock();
        // SAFETY: loaded by `Document::page` and closed once.
        unsafe { (self.doc.api.close_page)(self.handle) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_fill_info_matches_the_c_layout() {
        // Both ints are padded to pointer width.
        assert_eq!(size_of::<FormFillInfo>(), 35 * size_of::<usize>());
    }

    #[test]
    fn load_errors_are_named() {
        assert_eq!(load_error(4), "password required");
        assert_eq!(load_error(99), "unknown error");
    }

    #[test]
    fn a_missing_or_foreign_library_is_an_error() {
        assert!(Pdfium::bind_to_library(Path::new("/nonexistent/libpdfium.so")).is_err());
    }
}
