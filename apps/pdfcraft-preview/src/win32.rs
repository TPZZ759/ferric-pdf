//! Windows COM `IPreviewHandler` & `IThumbnailProvider` implementation (`pdfcraft-preview.dll`).
//!
//! Exports two COM classes via `DllGetClassObject`:
//! - `CLSID_PDFCRAFT_PREVIEW` (`{FC89FAF2-5C5A-4206-9E63-6DD2DDAD732F}`): Native 64-bit Preview
//!   Handler running inside `prevhost.exe` for Classic Outlook and Windows File Explorer.
//! - `CLSID_PDFCRAFT_THUMBNAIL` (`{A8F3D4B1-9E2C-4A7F-8B51-3E6D4C2A9F10}`): Native File Explorer
//!   PDF Page-1 Cover Thumbnail Provider (`IInitializeWithStream` + `IThumbnailProvider`).
//!
//! Every `unsafe` block is isolated to Win32/COM FFI with an explicit safety rationale, and every
//! COM / `WndProc` entry point catches panics so nothing can unwind across the C ABI.

#![allow(non_snake_case, unsafe_code)]

use std::cell::RefCell;
use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};
use std::sync::{Arc, Once};

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, COLORREF, E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER, GlobalFree, HANDLE, HINSTANCE, HMODULE,
    HWND, LPARAM, LRESULT, RECT, S_FALSE, S_OK, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap, CreateCompatibleDC,
    CreateDIBSection, CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW, EndPaint, FF_SWISS, FillRect, FrameRect,
    GetStockObject, HALFTONE, HBITMAP, HBRUSH, HDC, HGDIOBJ, InvalidateRect, NULL_PEN, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, R2_COPYPEN,
    R2_MASKPEN, RGBQUAD, Rectangle, RoundRect, SRCCOPY, SelectObject, SetBkMode, SetBrushOrgEx, SetROP2, SetStretchBltMode, SetTextColor,
    StretchDIBits, TRANSPARENT,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl, IStream, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{CF_UNICODETEXT, IObjectWithSite, IObjectWithSite_Impl, IOleWindow, IOleWindow_Impl};
use windows::Win32::UI::Controls::SetScrollInfo;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, SetFocus, VK_ADD, VK_BACK, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_F3, VK_HOME, VK_LEFT, VK_NEXT, VK_NUMPAD0,
    VK_OEM_MINUS, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SUBTRACT, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithFile_Impl, IInitializeWithStream, IInitializeWithStream_Impl};
use windows::Win32::UI::Shell::{
    IPreviewHandler, IPreviewHandler_Impl, IPreviewHandlerFrame, IPreviewHandlerVisuals, IPreviewHandlerVisuals_Impl, IThumbnailProvider,
    IThumbnailProvider_Impl, WTS_ALPHATYPE, WTSAT_ARGB, WTSAT_UNKNOWN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect, GetScrollInfo, GetWindowLongPtrW,
    IDC_ARROW, IDC_HAND, KillTimer, LoadCursorW, MSG, PostMessageW, RegisterClassExW, SB_BOTTOM, SB_HORZ, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN,
    SB_PAGEUP, SB_THUMBPOSITION, SB_THUMBTRACK, SB_TOP, SB_VERT, SCROLLBAR_CONSTANTS, SCROLLINFO, SIF_ALL, SIF_TRACKPOS, SWP_NOACTIVATE,
    SWP_NOZORDER, SetCursor, SetParent, SetTimer, SetWindowLongPtrW, SetWindowPos, WINDOW_EX_STYLE, WM_APP, WM_CHAR, WM_DPICHANGED,
    WM_DPICHANGED_AFTERPARENT, WM_ERASEBKGND, WM_HSCROLL, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY,
    WM_PAINT, WM_SETCURSOR, WM_SIZE, WM_TIMER, WM_VSCROLL, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_HSCROLL, WS_VISIBLE, WS_VSCROLL,
};
use windows_core::{BOOL, Error, GUID, HRESULT, IUnknown, Interface, PCWSTR, Ref, Result as WinResult, implement, w};

use crate::viewer::{
    BASE_DPI, MAX_PDF_BYTES, PageSlot, PreviewSession, SearchAction, SlotRenderState, ToolbarAction, UiRect, active_worker_threads,
    prepare_launch_pdf_path, render_cover_thumbnail, resolve_pdfcraft_exe,
};

/// COM Class ID for `PdfCraft PDF Previewer` (`{FC89FAF2-5C5A-4206-9E63-6DD2DDAD732F}`).
pub const CLSID_PDFCRAFT_PREVIEW: GUID = GUID::from_u128(0xfc89faf2_5c5a_4206_9e63_6dd2ddad732f);

/// COM Class ID for `PdfCraft PDF Thumbnail Provider` (`{A8F3D4B1-9E2C-4A7F-8B51-3E6D4C2A9F10}`).
pub const CLSID_PDFCRAFT_THUMBNAIL: GUID = GUID::from_u128(0xa8f3d4b1_9e2c_4a7f_8b51_3e6d4c2a9f10);

/// Custom Win32 message posted by the background render worker when a page raster is ready.
pub const WM_PDFCRAFT_RENDER_READY: u32 = WM_APP + 1;

const WND_CLASS_NAME: PCWSTR = w!("PdfCraftPreviewHostWnd");
const WHEEL_STEP_PX: i32 = 72;
const KEY_SCROLL_STEP_PX: i32 = 48;
const ZOOM_STEP_FACTOR: f32 = 1.15;
const TOAST_TIMER_ID: usize = 1;
const TOAST_DURATION_MS: u32 = 2400;
const HTCLIENT_CODE: usize = 1;

static LIVE_OBJECTS: AtomicUsize = AtomicUsize::new(0);
static SERVER_LOCKS: AtomicUsize = AtomicUsize::new(0);
static REGISTER_CLASS: Once = Once::new();

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

/// Default subtle cool-gray canvas so white PDF pages stand out clearly.
const DEFAULT_BG_COLOR: COLORREF = rgb(235, 238, 242);
const DEFAULT_TEXT_COLOR: COLORREF = rgb(38, 42, 48);
const PAGE_BORDER_COLOR: COLORREF = rgb(184, 190, 200);
const LOADING_TEXT_COLOR: COLORREF = rgb(120, 128, 140);
const LOADING_SHIMMER_COLOR: COLORREF = rgb(236, 239, 244);

const STATUS_BG_COLOR: COLORREF = rgb(245, 246, 248);
const STATUS_BORDER_COLOR: COLORREF = rgb(210, 214, 220);
const STATUS_TEXT_COLOR: COLORREF = rgb(48, 54, 64);
const STATUS_MUTED_TEXT_COLOR: COLORREF = rgb(156, 163, 175);

const BTN_BG_COLOR: COLORREF = rgb(255, 255, 255);
const BTN_HOVER_BG_COLOR: COLORREF = rgb(232, 236, 244);
const BTN_BORDER_COLOR: COLORREF = rgb(206, 212, 222);
const BTN_ACTIVE_BG_COLOR: COLORREF = rgb(219, 234, 254);
const BTN_ACTIVE_BORDER_COLOR: COLORREF = rgb(59, 130, 246);
const BTN_ACTIVE_TEXT_COLOR: COLORREF = rgb(29, 78, 216);

const PRIMARY_BG_COLOR: COLORREF = rgb(29, 78, 216);
const PRIMARY_HOVER_BG_COLOR: COLORREF = rgb(30, 64, 175);
const PRIMARY_TEXT_COLOR: COLORREF = rgb(255, 255, 255);

const SEARCH_BAR_BG_COLOR: COLORREF = rgb(249, 250, 252);
const SEARCH_INPUT_BG_COLOR: COLORREF = rgb(255, 255, 255);
const SEARCH_INPUT_BORDER_COLOR: COLORREF = rgb(59, 130, 246);

const HIGHLIGHT_FILL_COLOR: COLORREF = rgb(255, 243, 140);
const HIGHLIGHT_ACTIVE_FILL_COLOR: COLORREF = rgb(255, 204, 82);
const HIGHLIGHT_ACTIVE_BORDER_COLOR: COLORREF = rgb(217, 119, 6);

const TOAST_BG_COLOR: COLORREF = rgb(31, 41, 55);
const TOAST_TEXT_COLOR: COLORREF = rgb(255, 255, 255);

/// COM DLL export: create the `IClassFactory` for [`CLSID_PDFCRAFT_PREVIEW`] or [`CLSID_PDFCRAFT_THUMBNAIL`].
///
/// # Safety
/// Called by Windows COM (`CoGetClassObject` / `prevhost.exe` / `dllhost.exe`) with valid
/// `rclsid`, `riid`, and writable `ppv` pointers.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(rclsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if rclsid.is_null() || riid.is_null() || ppv.is_null() {
            return E_POINTER;
        }
        // SAFETY: `ppv` was verified non-null above; COM contract requires zeroing on entry.
        unsafe { *ppv = std::ptr::null_mut() };
        // SAFETY: `rclsid` was verified non-null above and points to a caller-owned `GUID`.
        let clsid = unsafe { *rclsid };
        let factory: IUnknown = if clsid == CLSID_PDFCRAFT_PREVIEW {
            PreviewClassFactory::new().into()
        } else if clsid == CLSID_PDFCRAFT_THUMBNAIL {
            ThumbnailClassFactory::new().into()
        } else {
            return CLASS_E_CLASSNOTAVAILABLE;
        };
        // SAFETY: `riid` and `ppv` are non-null caller-supplied COM out-parameters.
        unsafe { (factory.vtable().QueryInterface)(factory.as_raw(), riid, ppv) }
    }));
    result.unwrap_or(E_FAIL)
}

/// COM DLL export: report whether the DLL has zero live COM objects, server locks, and worker threads.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if LIVE_OBJECTS.load(Ordering::Acquire) == 0 && SERVER_LOCKS.load(Ordering::Acquire) == 0 && active_worker_threads() == 0 {
            S_OK
        } else {
            S_FALSE
        }
    }));
    result.unwrap_or(S_FALSE)
}

/// Shared COM `IStream` reader honoring `MAX_PDF_BYTES`.
enum StreamReadResult {
    Bytes(Arc<Vec<u8>>),
    Oversized,
}

#[allow(unsafe_code)]
fn read_istream_bytes(stream: &IStream) -> WinResult<StreamReadResult> {
    let mut stat = STATSTG::default();
    // SAFETY: `stream` is a valid COM `IStream` reference provided by the host.
    if unsafe { stream.Stat(&mut stat, STATFLAG_NONAME) }.is_ok() && stat.cbSize > MAX_PDF_BYTES as u64 {
        return Ok(StreamReadResult::Oversized);
    }

    // Best-effort rewind to start of stream (some Outlook streams start at non-zero pos).
    // SAFETY: `stream` is a valid COM `IStream`.
    let _ = unsafe { stream.Seek(0, STREAM_SEEK_SET, None) };

    let initial_cap = usize::try_from(stat.cbSize).unwrap_or(0).min(16 * 1024 * 1024);
    let mut bytes = Vec::with_capacity(initial_cap);
    let mut chunk = [0u8; 64 * 1024];

    loop {
        let mut read: u32 = 0;
        // SAFETY: `chunk` is a valid writable buffer of `chunk.len()` bytes.
        let hr = unsafe { stream.Read(chunk.as_mut_ptr().cast(), chunk.len() as u32, Some(&mut read)) };
        if hr.is_err() {
            return Err(Error::from(hr));
        }
        let n = (read as usize).min(chunk.len());
        if n == 0 {
            break;
        }
        if bytes.len().saturating_add(n) > MAX_PDF_BYTES {
            return Ok(StreamReadResult::Oversized);
        }
        bytes.extend_from_slice(&chunk[..n]);
        if hr == S_FALSE {
            break;
        }
    }

    Ok(StreamReadResult::Bytes(Arc::new(bytes)))
}

// ── COM Class Factories ─────────────────────────────────────────────────────────────────────────

/// COM class factory producing [`PdfCraftPreviewHandler`] instances.
#[allow(unsafe_code)]
#[implement(IClassFactory)]
struct PreviewClassFactory;

impl PreviewClassFactory {
    fn new() -> Self {
        LIVE_OBJECTS.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for PreviewClassFactory {
    fn drop(&mut self) {
        LIVE_OBJECTS.fetch_sub(1, Ordering::AcqRel);
    }
}

impl IClassFactory_Impl for PreviewClassFactory_Impl {
    fn CreateInstance(&self, punkouter: Ref<IUnknown>, riid: *const GUID, ppvobject: *mut *mut c_void) -> WinResult<()> {
        let res = catch_unwind(AssertUnwindSafe(|| -> WinResult<()> {
            if riid.is_null() || ppvobject.is_null() {
                return Err(Error::from(E_POINTER));
            }
            // SAFETY: `ppvobject` was checked non-null above.
            #[allow(unsafe_code)]
            unsafe {
                *ppvobject = std::ptr::null_mut();
            }
            if punkouter.is_some() {
                return Err(Error::from(CLASS_E_NOAGGREGATION));
            }
            let handler: IUnknown = PdfCraftPreviewHandler::new().into();
            // SAFETY: `riid` and `ppvobject` are non-null COM out-parameters.
            #[allow(unsafe_code)]
            let hr = unsafe { (handler.vtable().QueryInterface)(handler.as_raw(), riid, ppvobject) };
            hr.ok()
        }));
        match res {
            Ok(inner) => inner,
            Err(_) => Err(Error::from(E_FAIL)),
        }
    }

    fn LockServer(&self, flock: BOOL) -> WinResult<()> {
        update_server_lock(flock);
        Ok(())
    }
}

/// COM class factory producing [`PdfCraftThumbnailProvider`] instances.
#[allow(unsafe_code)]
#[implement(IClassFactory)]
struct ThumbnailClassFactory;

impl ThumbnailClassFactory {
    fn new() -> Self {
        LIVE_OBJECTS.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for ThumbnailClassFactory {
    fn drop(&mut self) {
        LIVE_OBJECTS.fetch_sub(1, Ordering::AcqRel);
    }
}

impl IClassFactory_Impl for ThumbnailClassFactory_Impl {
    fn CreateInstance(&self, punkouter: Ref<IUnknown>, riid: *const GUID, ppvobject: *mut *mut c_void) -> WinResult<()> {
        let res = catch_unwind(AssertUnwindSafe(|| -> WinResult<()> {
            if riid.is_null() || ppvobject.is_null() {
                return Err(Error::from(E_POINTER));
            }
            // SAFETY: `ppvobject` was checked non-null above.
            #[allow(unsafe_code)]
            unsafe {
                *ppvobject = std::ptr::null_mut();
            }
            if punkouter.is_some() {
                return Err(Error::from(CLASS_E_NOAGGREGATION));
            }
            let provider: IUnknown = PdfCraftThumbnailProvider::new().into();
            // SAFETY: `riid` and `ppvobject` are non-null COM out-parameters.
            #[allow(unsafe_code)]
            let hr = unsafe { (provider.vtable().QueryInterface)(provider.as_raw(), riid, ppvobject) };
            hr.ok()
        }));
        match res {
            Ok(inner) => inner,
            Err(_) => Err(Error::from(E_FAIL)),
        }
    }

    fn LockServer(&self, flock: BOOL) -> WinResult<()> {
        update_server_lock(flock);
        Ok(())
    }
}

fn update_server_lock(flock: BOOL) {
    if flock.as_bool() {
        SERVER_LOCKS.fetch_add(1, Ordering::AcqRel);
    } else {
        // Saturating decrement so an unmatched unlock never underflows.
        let _ = SERVER_LOCKS.fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| Some(v.saturating_sub(1)));
    }
}

// ── File Explorer PDF Cover Thumbnail Provider (`IThumbnailProvider`) ───────────────────────────

/// Native Windows File Explorer PDF page-1 cover thumbnail provider.
#[allow(unsafe_code)]
#[implement(IThumbnailProvider, IInitializeWithStream)]
struct PdfCraftThumbnailProvider {
    pdf_bytes: RefCell<Option<Arc<Vec<u8>>>>,
}

impl PdfCraftThumbnailProvider {
    fn new() -> Self {
        LIVE_OBJECTS.fetch_add(1, Ordering::AcqRel);
        Self { pdf_bytes: RefCell::new(None) }
    }
}

impl Drop for PdfCraftThumbnailProvider {
    fn drop(&mut self) {
        LIVE_OBJECTS.fetch_sub(1, Ordering::AcqRel);
    }
}

impl IInitializeWithStream_Impl for PdfCraftThumbnailProvider_Impl {
    fn Initialize(&self, pstream: Ref<IStream>, _grfmode: u32) -> WinResult<()> {
        let res = catch_unwind(AssertUnwindSafe(|| -> WinResult<()> {
            let stream = pstream.ok()?;
            match read_istream_bytes(stream)? {
                StreamReadResult::Bytes(bytes) => {
                    if let Ok(mut slot) = self.pdf_bytes.try_borrow_mut() {
                        *slot = Some(bytes);
                    }
                    Ok(())
                }
                StreamReadResult::Oversized => Err(Error::from(E_FAIL)),
            }
        }));
        match res {
            Ok(inner) => inner,
            Err(_) => Err(Error::from(E_FAIL)),
        }
    }
}

impl IThumbnailProvider_Impl for PdfCraftThumbnailProvider_Impl {
    fn GetThumbnail(&self, cx: u32, phbmp: *mut HBITMAP, pdwalpha: *mut WTS_ALPHATYPE) -> WinResult<()> {
        let res = catch_unwind(AssertUnwindSafe(|| -> WinResult<()> {
            if phbmp.is_null() || pdwalpha.is_null() {
                return Err(Error::from(E_POINTER));
            }
            // SAFETY: Both out-parameters were verified non-null above.
            #[allow(unsafe_code)]
            unsafe {
                *phbmp = HBITMAP::default();
                *pdwalpha = WTSAT_UNKNOWN;
            }
            if cx == 0 {
                return Err(Error::from(E_INVALIDARG));
            }

            let bytes = self.pdf_bytes.try_borrow().ok().and_then(|b| b.clone()).ok_or_else(|| Error::from(E_FAIL))?;
            let bmp = render_cover_thumbnail(bytes, cx).ok_or_else(|| Error::from(E_FAIL))?;
            let byte_len = (bmp.width as usize).checked_mul(bmp.height as usize).and_then(|n| n.checked_mul(4)).ok_or_else(|| Error::from(E_FAIL))?;
            if bmp.bgra.len() < byte_len {
                return Err(Error::from(E_FAIL));
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: bmp.width as i32,
                    // Negative height produces a top-down 32-bit BGRA DIB section matching `BgraBitmap`.
                    biHeight: -(bmp.height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                bmiColors: [RGBQUAD::default()],
            };

            let mut bits_ptr: *mut c_void = std::ptr::null_mut();
            // SAFETY: `bmi` is fully initialized; `CreateDIBSection` allocates a 32-bit BGRA buffer of `byte_len` bytes.
            #[allow(unsafe_code)]
            let hbmp = unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) }?;
            if bits_ptr.is_null() {
                // SAFETY: Clean up created GDI handle on unexpected null pixel buffer.
                #[allow(unsafe_code)]
                unsafe {
                    let _ = DeleteObject(hbmp.into());
                }
                return Err(Error::from(E_FAIL));
            }

            // SAFETY: `bits_ptr` points to a valid writable `byte_len`-byte DIB buffer and `bmp.bgra` has at least `byte_len` bytes.
            #[allow(unsafe_code)]
            unsafe {
                std::ptr::copy_nonoverlapping(bmp.bgra.as_ptr(), bits_ptr.cast::<u8>(), byte_len);
                *phbmp = hbmp;
                *pdwalpha = WTSAT_ARGB;
            }
            Ok(())
        }));
        match res {
            Ok(inner) => inner,
            Err(_) => Err(Error::from(E_FAIL)),
        }
    }
}

// ── Async Worker -> Win32 HWND Wakeup Bridge ────────────────────────────────────────────────────

/// Safe cross-thread wakeup handle posting `WM_PDFCRAFT_RENDER_READY` only while the child window lives.
struct HwndWakeup {
    raw_hwnd: AtomicIsize,
    alive: AtomicBool,
}

impl HwndWakeup {
    fn new(hwnd: HWND) -> Arc<Self> {
        Arc::new(Self { raw_hwnd: AtomicIsize::new(hwnd.0 as isize), alive: AtomicBool::new(true) })
    }

    fn invalidate(&self) {
        self.alive.store(false, Ordering::Release);
        self.raw_hwnd.store(0, Ordering::Release);
    }

    #[allow(unsafe_code)]
    fn post_render_ready(&self) {
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        let raw = self.raw_hwnd.load(Ordering::Acquire);
        if raw == 0 {
            return;
        }
        let hwnd = HWND(raw as *mut c_void);
        // SAFETY: `PostMessageW` is thread-safe and returns an error harmlessly if the window is closing.
        let _ = unsafe { PostMessageW(Some(hwnd), WM_PDFCRAFT_RENDER_READY, WPARAM(0), LPARAM(0)) };
    }
}

// ── Preview Handler Window & COM State ──────────────────────────────────────────────────────────

struct WindowState {
    session: PreviewSession,
    bg_color: COLORREF,
    text_color: COLORREF,
    wakeup: Option<Arc<HwndWakeup>>,
    hovered_toolbar: Option<ToolbarAction>,
    hovered_search: Option<SearchAction>,
    pending_high_surrogate: Option<u16>,
}

struct HandlerInner {
    pdf_bytes: Option<Arc<Vec<u8>>>,
    source_path: Option<PathBuf>,
    load_error: Option<String>,
    parent_hwnd: Option<HWND>,
    rect: RECT,
    child_hwnd: Option<HWND>,
    window_state: Option<Rc<RefCell<WindowState>>>,
    site: Option<IUnknown>,
    bg_color: COLORREF,
    text_color: COLORREF,
}

impl Default for HandlerInner {
    fn default() -> Self {
        Self {
            pdf_bytes: None,
            source_path: None,
            load_error: None,
            parent_hwnd: None,
            rect: RECT::default(),
            child_hwnd: None,
            window_state: None,
            site: None,
            bg_color: DEFAULT_BG_COLOR,
            text_color: DEFAULT_TEXT_COLOR,
        }
    }
}

/// Native PdfCraft COM preview handler for Outlook and File Explorer.
#[allow(unsafe_code)]
#[implement(IPreviewHandler, IPreviewHandlerVisuals, IOleWindow, IObjectWithSite, IInitializeWithStream, IInitializeWithFile)]
struct PdfCraftPreviewHandler {
    inner: RefCell<HandlerInner>,
}

impl PdfCraftPreviewHandler {
    fn new() -> Self {
        LIVE_OBJECTS.fetch_add(1, Ordering::AcqRel);
        Self { inner: RefCell::new(HandlerInner::default()) }
    }

    fn unload_internal(&self) {
        let (child, state) = {
            let Ok(mut inner) = self.inner.try_borrow_mut() else { return };
            inner.pdf_bytes = None;
            inner.source_path = None;
            inner.load_error = None;
            (inner.child_hwnd.take(), inner.window_state.take())
        };
        if let Some(st) = state
            && let Ok(mut ws) = st.try_borrow_mut()
        {
            if let Some(wakeup) = ws.wakeup.take() {
                wakeup.invalidate();
            }
            ws.session.shutdown_worker();
            ws.session.clear_cache();
        }
        if let Some(hwnd) = child {
            // SAFETY: `hwnd` is our own child window created in `DoPreview`; borrow is dropped.
            #[allow(unsafe_code)]
            unsafe {
                let _ = KillTimer(Some(hwnd), TOAST_TIMER_ID);
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

impl Drop for PdfCraftPreviewHandler {
    fn drop(&mut self) {
        self.unload_internal();
        LIVE_OBJECTS.fetch_sub(1, Ordering::AcqRel);
    }
}

impl IInitializeWithStream_Impl for PdfCraftPreviewHandler_Impl {
    fn Initialize(&self, pstream: Ref<IStream>, _grfmode: u32) -> WinResult<()> {
        let res = catch_unwind(AssertUnwindSafe(|| -> WinResult<()> {
            let stream = pstream.ok()?;
            match read_istream_bytes(stream)? {
                StreamReadResult::Oversized => {
                    if let Ok(mut inner) = self.inner.try_borrow_mut() {
                        inner.pdf_bytes = None;
                        inner.source_path = None;
                        inner.load_error = Some(
                            "This PDF is larger than 256 MB for inline preview.\nDouble-click the attachment to open it in PdfCraft.".to_owned(),
                        );
                    }
                    Ok(())
                }
                StreamReadResult::Bytes(bytes) => {
                    if let Ok(mut inner) = self.inner.try_borrow_mut() {
                        inner.pdf_bytes = Some(bytes);
                        inner.source_path = None;
                        inner.load_error = None;
                    }
                    Ok(())
                }
            }
        }));
        match res {
            Ok(inner) => inner,
            Err(_) => Err(Error::from(E_FAIL)),
        }
    }
}

impl IInitializeWithFile_Impl for PdfCraftPreviewHandler_Impl {
    fn Initialize(&self, pszfilepath: &PCWSTR, _grfmode: u32) -> WinResult<()> {
        let res = catch_unwind(AssertUnwindSafe(|| -> WinResult<()> {
            if pszfilepath.is_null() {
                return Err(Error::from(E_POINTER));
            }
            // SAFETY: `pszfilepath` is a caller-provided NUL-terminated UTF-16 path.
            #[allow(unsafe_code)]
            let wide = unsafe { pszfilepath.as_wide() };
            let path = PathBuf::from(OsString::from_wide(wide));
            let meta = std::fs::metadata(&path).map_err(|_| Error::from(E_FAIL))?;
            if meta.len() > MAX_PDF_BYTES as u64 {
                if let Ok(mut inner) = self.inner.try_borrow_mut() {
                    inner.pdf_bytes = None;
                    inner.source_path = Some(path);
                    inner.load_error =
                        Some("This PDF is larger than 256 MB for inline preview.\nDouble-click the attachment to open it in PdfCraft.".to_owned());
                }
                return Ok(());
            }
            let bytes = std::fs::read(&path).map_err(|_| Error::from(E_FAIL))?;
            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                inner.pdf_bytes = Some(Arc::new(bytes));
                inner.source_path = Some(path);
                inner.load_error = None;
            }
            Ok(())
        }));
        match res {
            Ok(inner) => inner,
            Err(_) => Err(Error::from(E_FAIL)),
        }
    }
}

impl IPreviewHandler_Impl for PdfCraftPreviewHandler_Impl {
    fn SetWindow(&self, hwnd: HWND, prc: *const RECT) -> WinResult<()> {
        let res = catch_unwind(AssertUnwindSafe(|| -> WinResult<()> {
            if prc.is_null() {
                return Err(Error::from(E_POINTER));
            }
            // SAFETY: `prc` was checked non-null above.
            #[allow(unsafe_code)]
            let rect = unsafe { *prc };
            let existing_child = {
                let Ok(mut inner) = self.inner.try_borrow_mut() else {
                    return Err(Error::from(E_FAIL));
                };
                inner.parent_hwnd = if hwnd.is_invalid() { None } else { Some(hwnd) };
                inner.rect = rect;
                inner.child_hwnd
            };
            if let Some(child) = existing_child {
                let w = (rect.right - rect.left).max(1);
                let h = (rect.bottom - rect.top).max(1);
                // SAFETY: Reparent and reposition our child window after releasing `RefCell`.
                #[allow(unsafe_code)]
                unsafe {
                    if !hwnd.is_invalid() {
                        let _ = SetParent(child, Some(hwnd));
                    }
                    let _ = SetWindowPos(child, None, rect.left, rect.top, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                    let _ = InvalidateRect(Some(child), None, false);
                }
            }
            Ok(())
        }));
        match res {
            Ok(inner) => inner,
            Err(_) => Err(Error::from(E_FAIL)),
        }
    }

    fn SetRect(&self, prc: *const RECT) -> WinResult<()> {
        let res = catch_unwind(AssertUnwindSafe(|| -> WinResult<()> {
            if prc.is_null() {
                return Err(Error::from(E_POINTER));
            }
            // SAFETY: `prc` was checked non-null above.
            #[allow(unsafe_code)]
            let rect = unsafe { *prc };
            let existing_child = {
                let Ok(mut inner) = self.inner.try_borrow_mut() else {
                    return Err(Error::from(E_FAIL));
                };
                inner.rect = rect;
                inner.child_hwnd
            };
            if let Some(child) = existing_child {
                let w = (rect.right - rect.left).max(1);
                let h = (rect.bottom - rect.top).max(1);
                // SAFETY: Reposition our child window; `WM_SIZE` updates layout and scrollbars.
                #[allow(unsafe_code)]
                unsafe {
                    let _ = SetWindowPos(child, None, rect.left, rect.top, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                    let _ = InvalidateRect(Some(child), None, false);
                }
            }
            Ok(())
        }));
        match res {
            Ok(inner) => inner,
            Err(_) => Err(Error::from(E_FAIL)),
        }
    }

    fn DoPreview(&self) -> WinResult<()> {
        let res = catch_unwind(AssertUnwindSafe(|| -> WinResult<()> {
            let (parent, rect, existing_child, bytes, source_path, err_msg, bg_color, text_color) = {
                let Ok(inner) = self.inner.try_borrow() else {
                    return Err(Error::from(E_FAIL));
                };
                (
                    inner.parent_hwnd,
                    inner.rect,
                    inner.child_hwnd,
                    inner.pdf_bytes.clone(),
                    inner.source_path.clone(),
                    inner.load_error.clone(),
                    inner.bg_color,
                    inner.text_color,
                )
            };

            let Some(parent) = parent else {
                return Err(Error::from(E_FAIL));
            };

            let w = (rect.right - rect.left).max(1);
            let h = (rect.bottom - rect.top).max(1);

            if let Some(child) = existing_child {
                // SAFETY: Child already exists; resize & repaint cleanly.
                #[allow(unsafe_code)]
                unsafe {
                    let _ = SetWindowPos(child, None, rect.left, rect.top, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                    let _ = InvalidateRect(Some(child), None, false);
                }
                return Ok(());
            }

            let mut session = if let Some(msg) = err_msg {
                PreviewSession::with_message(msg)
            } else if let Some(data) = bytes {
                PreviewSession::from_bytes(data)
            } else {
                PreviewSession::with_message("No PDF data was provided for preview.")
            };
            session.set_source_path(source_path);
            session.set_dpi(window_dpi(parent));
            session.resize(w, h);

            let win_state = Rc::new(RefCell::new(WindowState {
                session,
                bg_color,
                text_color,
                wakeup: None,
                hovered_toolbar: None,
                hovered_search: None,
                pending_high_surrogate: None,
            }));
            let hinst = current_module_instance();
            ensure_window_class_registered(hinst);

            // SAFETY: Creating a Win32 child window inside the host-provided parent `HWND`.
            #[allow(unsafe_code)]
            let child = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    WND_CLASS_NAME,
                    w!("PdfCraft Preview"),
                    WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_VSCROLL | WS_HSCROLL,
                    rect.left,
                    rect.top,
                    w,
                    h,
                    Some(parent),
                    None,
                    Some(hinst),
                    None,
                )?
            };

            let wakeup = HwndWakeup::new(child);
            let wakeup_for_worker = Arc::clone(&wakeup);
            if let Ok(mut ws) = win_state.try_borrow_mut() {
                ws.session.set_dpi(window_dpi(child));
                ws.session.enable_async_rendering(Arc::new(move || {
                    wakeup_for_worker.post_render_ready();
                }));
                ws.wakeup = Some(wakeup);
            }

            // Transfer one `Rc` reference into `GWLP_USERDATA`; reclaimed in `WM_NCDESTROY`.
            let raw_state = Rc::into_raw(Rc::clone(&win_state));
            // SAFETY: `child` is our freshly created window; `WM_NCDESTROY` reclaims `raw_state`.
            #[allow(unsafe_code)]
            unsafe {
                SetWindowLongPtrW(child, GWLP_USERDATA, raw_state as isize);
            }

            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                inner.child_hwnd = Some(child);
                inner.window_state = Some(Rc::clone(&win_state));
            }

            // Resize to actual client area (after scrollbars) and trigger initial paint.
            update_window_size_and_scrollbars(child, &win_state);
            // SAFETY: `child` is valid.
            #[allow(unsafe_code)]
            unsafe {
                let _ = InvalidateRect(Some(child), None, false);
            }
            Ok(())
        }));
        match res {
            Ok(inner) => inner,
            Err(_) => Err(Error::from(E_FAIL)),
        }
    }

    fn Unload(&self) -> WinResult<()> {
        let _ = catch_unwind(AssertUnwindSafe(|| self.unload_internal()));
        Ok(())
    }

    fn SetFocus(&self) -> WinResult<()> {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let child = self.inner.try_borrow().ok().and_then(|i| i.child_hwnd);
            if let Some(hwnd) = child {
                // SAFETY: `hwnd` is our valid child window.
                #[allow(unsafe_code)]
                let _ = unsafe { SetFocus(Some(hwnd)) };
            }
        }));
        Ok(())
    }

    fn QueryFocus(&self) -> WinResult<HWND> {
        let res = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: Win32 `GetFocus` has no preconditions.
            #[allow(unsafe_code)]
            Ok(unsafe { GetFocus() })
        }));
        match res {
            Ok(inner) => inner,
            Err(_) => Err(Error::from(E_FAIL)),
        }
    }

    fn TranslateAccelerator(&self, pmsg: *const MSG) -> WinResult<()> {
        let res = catch_unwind(AssertUnwindSafe(|| -> WinResult<()> {
            if pmsg.is_null() {
                return Err(Error::from(E_POINTER));
            }
            // SAFETY: `pmsg` was verified non-null above.
            #[allow(unsafe_code)]
            let msg = unsafe { *pmsg };

            // Keep preview-owned shortcuts (Ctrl+F, Ctrl+C, R, search typing) out of Outlook's
            // accelerator table (otherwise Outlook intercepts Ctrl+F as Forward and R as Reply).
            let search_open = self
                .inner
                .try_borrow()
                .ok()
                .and_then(|i| i.window_state.as_ref().and_then(|s| s.try_borrow().ok().map(|ws| ws.session.is_search_open())))
                .unwrap_or(false);
            if is_preview_owned_key(&msg, search_open) {
                return Err(Error::from(S_FALSE));
            }

            let site = self.inner.try_borrow().ok().and_then(|i| i.site.clone());
            if let Some(site) = site
                && let Ok(frame) = site.cast::<IPreviewHandlerFrame>()
            {
                // SAFETY: `pmsg` was verified non-null above.
                #[allow(unsafe_code)]
                return unsafe { frame.TranslateAccelerator(pmsg) };
            }
            Err(Error::from(S_FALSE))
        }));
        match res {
            Ok(inner) => inner,
            Err(_) => Err(Error::from(E_FAIL)),
        }
    }
}

fn is_preview_owned_key(msg: &MSG, search_open: bool) -> bool {
    if msg.message == WM_CHAR {
        return search_open;
    }
    if msg.message != WM_KEYDOWN {
        return false;
    }
    let vk = msg.wParam.0 as u16;
    if vk == VK_TAB.0 {
        return false;
    }
    let ctrl = ctrl_pressed();
    if ctrl {
        return matches!(
            vk,
            k if k == b'F' as u16
                || k == b'C' as u16
                || k == VK_OEM_PLUS.0
                || k == VK_ADD.0
                || k == VK_OEM_MINUS.0
                || k == VK_SUBTRACT.0
                || k == b'0' as u16
                || k == VK_NUMPAD0.0
        );
    }
    if search_open {
        return true;
    }
    vk == b'R' as u16 || vk == VK_F3.0
}

impl IPreviewHandlerVisuals_Impl for PdfCraftPreviewHandler_Impl {
    fn SetBackgroundColor(&self, color: COLORREF) -> WinResult<()> {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let child = {
                let Ok(mut inner) = self.inner.try_borrow_mut() else {
                    return;
                };
                inner.bg_color = color;
                if let Some(st) = inner.window_state.as_ref()
                    && let Ok(mut ws) = st.try_borrow_mut()
                {
                    ws.bg_color = color;
                }
                inner.child_hwnd
            };
            if let Some(hwnd) = child {
                // SAFETY: Repaint child window with updated background color.
                #[allow(unsafe_code)]
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
        }));
        Ok(())
    }

    fn SetFont(&self, _plf: *const windows::Win32::Graphics::Gdi::LOGFONTW) -> WinResult<()> {
        Ok(())
    }

    fn SetTextColor(&self, color: COLORREF) -> WinResult<()> {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let child = {
                let Ok(mut inner) = self.inner.try_borrow_mut() else {
                    return;
                };
                inner.text_color = color;
                if let Some(st) = inner.window_state.as_ref()
                    && let Ok(mut ws) = st.try_borrow_mut()
                {
                    ws.text_color = color;
                }
                inner.child_hwnd
            };
            if let Some(hwnd) = child {
                // SAFETY: Repaint child window with updated text color.
                #[allow(unsafe_code)]
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
        }));
        Ok(())
    }
}

impl IOleWindow_Impl for PdfCraftPreviewHandler_Impl {
    fn GetWindow(&self) -> WinResult<HWND> {
        let res = catch_unwind(AssertUnwindSafe(|| {
            let hwnd = self.inner.try_borrow().ok().and_then(|i| i.child_hwnd.or(i.parent_hwnd));
            hwnd.ok_or_else(|| Error::from(E_FAIL))
        }));
        match res {
            Ok(inner) => inner,
            Err(_) => Err(Error::from(E_FAIL)),
        }
    }

    fn ContextSensitiveHelp(&self, _fentermode: BOOL) -> WinResult<()> {
        Err(Error::from(E_NOTIMPL))
    }
}

impl IObjectWithSite_Impl for PdfCraftPreviewHandler_Impl {
    fn SetSite(&self, punksite: Ref<IUnknown>) -> WinResult<()> {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                inner.site = punksite.cloned();
            }
        }));
        Ok(())
    }

    fn GetSite(&self, riid: *const GUID, ppvsite: *mut *mut c_void) -> WinResult<()> {
        let res = catch_unwind(AssertUnwindSafe(|| -> WinResult<()> {
            if riid.is_null() || ppvsite.is_null() {
                return Err(Error::from(E_POINTER));
            }
            // SAFETY: `ppvsite` was verified non-null above.
            #[allow(unsafe_code)]
            unsafe {
                *ppvsite = std::ptr::null_mut();
            }
            let site = self.inner.try_borrow().ok().and_then(|i| i.site.clone());
            let Some(site) = site else {
                return Err(Error::from(E_FAIL));
            };
            // SAFETY: `riid` and `ppvsite` are non-null COM out-parameters.
            #[allow(unsafe_code)]
            let hr = unsafe { (site.vtable().QueryInterface)(site.as_raw(), riid, ppvsite) };
            hr.ok()
        }));
        match res {
            Ok(inner) => inner,
            Err(_) => Err(Error::from(E_FAIL)),
        }
    }
}

// ── Win32 Helpers (DPI, DLL Path, Clipboard, Launch) ────────────────────────────────────────────

/// Query effective DPI for `hwnd` via `GetDpiForWindow`, falling back to `96` if unavailable.
#[allow(unsafe_code)]
fn window_dpi(hwnd: HWND) -> u32 {
    if hwnd.is_invalid() {
        return BASE_DPI;
    }
    // SAFETY: `GetDpiForWindow` safely returns 0 if `hwnd` is invalid.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { BASE_DPI } else { dpi }
}

/// Obtain the `HINSTANCE` of this DLL without needing a `DllMain` hook.
#[allow(unsafe_code)]
fn current_module_instance() -> HINSTANCE {
    let mut module = HMODULE::default();
    let addr = current_module_instance as *const () as *const u16;
    // SAFETY: Passing a function address in this module with `FROM_ADDRESS | UNCHANGED_REFCOUNT`.
    let _ = unsafe {
        GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, PCWSTR(addr), &mut module)
    };
    HINSTANCE(module.0)
}

/// Resolve the directory containing `pdfcraft-preview.dll`.
#[allow(unsafe_code)]
fn current_dll_dir() -> Option<PathBuf> {
    let hmod = HMODULE(current_module_instance().0);
    if hmod.is_invalid() {
        return None;
    }
    let mut buf = vec![0u16; 1024];
    loop {
        // SAFETY: `hmod` is our loaded module handle and `buf` is a writable UTF-16 buffer.
        let len = unsafe { GetModuleFileNameW(Some(hmod), &mut buf) } as usize;
        if len == 0 {
            return None;
        }
        if len < buf.len() {
            let full = PathBuf::from(OsString::from_wide(&buf[..len]));
            return full.parent().map(PathBuf::from);
        }
        if buf.len() >= 32_768 {
            return None;
        }
        buf.resize(buf.len() * 2, 0);
    }
}

/// Normalize LF line endings into CRLF for native Windows clipboard paste compatibility.
pub(crate) fn normalize_clipboard_crlf(text: &str) -> String {
    let mut out = String::with_capacity(text.len().saturating_add(16));
    let mut prev_cr = false;
    for ch in text.chars() {
        if ch == '\n' && !prev_cr {
            out.push('\r');
        }
        out.push(ch);
        prev_cr = ch == '\r';
    }
    out
}

/// Copy UTF-16 text (`CF_UNICODETEXT`) to the Windows clipboard cleanly without leaking global memory.
#[allow(unsafe_code)]
fn copy_text_to_clipboard(hwnd: HWND, text: &str) -> bool {
    let crlf = normalize_clipboard_crlf(text);
    let mut utf16: Vec<u16> = crlf.encode_utf16().collect();
    utf16.push(0);
    let Some(byte_len) = utf16.len().checked_mul(std::mem::size_of::<u16>()) else {
        return false;
    };

    // SAFETY: Paired with `CloseClipboard` below on success.
    if unsafe { OpenClipboard(Some(hwnd)) }.is_err() {
        return false;
    }
    // SAFETY: Clipboard is open and owned by this thread.
    let _ = unsafe { EmptyClipboard() };

    // SAFETY: Allocate moveable global memory block for `CF_UNICODETEXT`.
    let Ok(hmem) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) }) else {
        // SAFETY: Matches `OpenClipboard` above.
        unsafe {
            let _ = CloseClipboard();
        }
        return false;
    };

    // SAFETY: `hmem` is a freshly allocated valid `HGLOBAL` of `byte_len` bytes.
    let ptr = unsafe { GlobalLock(hmem) };
    if ptr.is_null() {
        // SAFETY: Release unused `HGLOBAL` and close clipboard.
        unsafe {
            let _ = GlobalFree(Some(hmem));
            let _ = CloseClipboard();
        }
        return false;
    }

    // SAFETY: `ptr` points to `byte_len` writable bytes matching `utf16`.
    unsafe {
        std::ptr::copy_nonoverlapping(utf16.as_ptr(), ptr.cast::<u16>(), utf16.len());
        let _ = GlobalUnlock(hmem);
    }

    // SAFETY: Transfer ownership of `hmem` to the clipboard; free only if `SetClipboardData` fails.
    let set_ok = unsafe { SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hmem.0))) }.is_ok();
    if !set_ok {
        // SAFETY: Clipboard did not take ownership, so we must free `hmem`.
        unsafe {
            let _ = GlobalFree(Some(hmem));
        }
    }
    // SAFETY: Matches `OpenClipboard` above.
    unsafe {
        let _ = CloseClipboard();
    }
    set_ok
}

/// Show a temporary toast banner in the preview pane and arm a one-shot hide timer.
#[allow(unsafe_code)]
fn show_toast(hwnd: HWND, state: &RefCell<WindowState>, msg: impl Into<String>) {
    if let Ok(mut ws) = state.try_borrow_mut() {
        ws.session.set_toast(msg);
    }
    // SAFETY: Arm one-shot UI timer on our valid child window.
    unsafe {
        let _ = SetTimer(Some(hwnd), TOAST_TIMER_ID, TOAST_DURATION_MS, None);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Extract the visible page's text and copy it to the Windows clipboard (`Ctrl+C` or `Copy` button).
fn copy_visible_page_to_clipboard(hwnd: HWND, state: &RefCell<WindowState>) {
    let extracted = {
        let Ok(mut ws) = state.try_borrow_mut() else { return };
        let page_num = ws.session.current_page_index().map(|i| i + 1).unwrap_or(1);
        (page_num, ws.session.visible_page_text())
    };
    let (page_num, text) = extracted;
    let Some(text) = text else {
        show_toast(hwnd, state, format!("No selectable text on page {page_num}"));
        return;
    };
    if text.trim().is_empty() {
        show_toast(hwnd, state, format!("No selectable text on page {page_num}"));
        return;
    }
    if copy_text_to_clipboard(hwnd, &text) {
        let chars = text.chars().count();
        show_toast(hwnd, state, format!("Copied page {page_num} text ({chars} chars)"));
    } else {
        show_toast(hwnd, state, "Clipboard unavailable");
    }
}

/// Resolve `pdfcraft.exe`, stage stream bytes to `%TEMP%\PdfCraftPreview\` if needed, and launch it.
fn open_current_pdf_in_pdfcraft(hwnd: HWND, state: &RefCell<WindowState>) {
    let local_app = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let dll_dir = current_dll_dir();
    let Some(exe) = resolve_pdfcraft_exe(dll_dir.as_deref(), local_app.as_deref()) else {
        show_toast(hwnd, state, "Could not locate pdfcraft.exe");
        return;
    };

    let launch_target = {
        let Ok(ws) = state.try_borrow() else { return };
        let bytes = ws.session.pdf_bytes().unwrap_or(&[]);
        prepare_launch_pdf_path(ws.session.source_path(), bytes, &std::env::temp_dir())
    };

    let Ok(pdf_path) = launch_target else {
        show_toast(hwnd, state, "Unable to prepare PDF for PdfCraft");
        return;
    };

    match std::process::Command::new(&exe).arg(&pdf_path).spawn() {
        Ok(_) => show_toast(hwnd, state, "Opened in PdfCraft"),
        Err(_) => show_toast(hwnd, state, "Failed to launch PdfCraft"),
    }
}

#[allow(unsafe_code)]
fn ensure_window_class_registered(hinst: HINSTANCE) {
    REGISTER_CLASS.call_once(|| {
        // SAFETY: Loading standard system arrow cursor and registering a process-local class.
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(preview_wnd_proc),
            hInstance: hinst,
            hCursor: cursor,
            lpszClassName: WND_CLASS_NAME,
            ..Default::default()
        };
        // SAFETY: `wc` is fully initialized and `WND_CLASS_NAME` has `'static` lifetime.
        unsafe {
            let _ = RegisterClassExW(&wc);
        }
    });
}

/// RAII guard for a Win32 GDI object (`HBITMAP`, `HBRUSH`, `HFONT`, `HPEN`).
struct GdiObj(HGDIOBJ);

impl Drop for GdiObj {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Owned GDI object created by this module.
            #[allow(unsafe_code)]
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

/// RAII guard for a memory `HDC`.
struct MemDc(HDC);

impl Drop for MemDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Owned memory DC created via `CreateCompatibleDC`.
            #[allow(unsafe_code)]
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

fn to_win_rect(r: UiRect) -> RECT {
    RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

#[allow(unsafe_code)]
fn sync_scrollbars(hwnd: HWND, state: &RefCell<WindowState>) {
    let params = {
        let Ok(ws) = state.try_borrow() else { return };
        let s = &ws.session;
        let layout = s.layout();
        let canvas_h = s.canvas_height().max(1);
        let max_y = layout.content_height.saturating_sub(1).max(0);
        let max_x = layout.content_width.saturating_sub(1).max(0);
        let mut client = RECT::default();
        // SAFETY: `hwnd` is valid.
        let _ = unsafe { GetClientRect(hwnd, &mut client) };
        let client_w = (client.right - client.left).max(1);
        (max_y, canvas_h as u32, s.scroll_y(), max_x, client_w as u32, s.scroll_x())
    };
    let (max_y, page_y, pos_y, max_x, page_x, pos_x) = params;

    let si_v = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_ALL,
        nMin: 0,
        nMax: max_y,
        nPage: page_y,
        nPos: pos_y,
        nTrackPos: 0,
    };
    let si_h = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_ALL,
        nMin: 0,
        nMax: max_x,
        nPage: page_x,
        nPos: pos_x,
        nTrackPos: 0,
    };
    // SAFETY: `RefCell` borrow was dropped before calling `SetScrollInfo` (which may re-enter `WM_SIZE`).
    unsafe {
        let _ = SetScrollInfo(hwnd, SB_VERT, &si_v, true);
        let _ = SetScrollInfo(hwnd, SB_HORZ, &si_h, true);
    }
}

#[allow(unsafe_code)]
fn update_window_size_and_scrollbars(hwnd: HWND, state: &RefCell<WindowState>) {
    let mut rc = RECT::default();
    // SAFETY: `hwnd` is valid.
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
        return;
    }
    let w = (rc.right - rc.left).max(0);
    let h = (rc.bottom - rc.top).max(0);
    let dpi = window_dpi(hwnd);
    if let Ok(mut ws) = state.try_borrow_mut() {
        let _ = ws.session.set_dpi(dpi);
        ws.session.resize(w, h);
    }
    sync_scrollbars(hwnd, state);
}

// ── GDI Painting (Pages, Loading State, Search Highlights, Search Bar, Toolbar, Toast) ──────────

#[allow(unsafe_code)]
fn paint_window(hwnd: HWND, state: &RefCell<WindowState>) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: Paired with `EndPaint` below.
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    if hdc.is_invalid() {
        return;
    }

    let mut client = RECT::default();
    // SAFETY: `hwnd` is valid.
    let _ = unsafe { GetClientRect(hwnd, &mut client) };
    let cw = (client.right - client.left).max(1);
    let ch = (client.bottom - client.top).max(1);

    // Double-buffer into an offscreen compatible bitmap to eliminate scroll flicker.
    // SAFETY: `hdc` is a valid paint DC; guards clean up on drop.
    let mem_dc = MemDc(unsafe { CreateCompatibleDC(Some(hdc)) });
    let mem_bmp = GdiObj(unsafe { CreateCompatibleBitmap(hdc, cw, ch) }.into());
    let draw_dc = if !mem_dc.0.is_invalid() && !mem_bmp.0.is_invalid() {
        // SAFETY: Both `mem_dc` and `mem_bmp` are valid.
        unsafe {
            let _ = SelectObject(mem_dc.0, mem_bmp.0);
        }
        mem_dc.0
    } else {
        hdc
    };

    if let Ok(mut ws) = state.try_borrow_mut() {
        let bg = ws.bg_color;
        let text_col = ws.text_color;
        let dpi = ws.session.dpi();
        let hovered_tb = ws.hovered_toolbar;
        let hovered_sb = ws.hovered_search;

        // Fill background.
        let bg_brush = GdiObj(unsafe { CreateSolidBrush(bg) }.into());
        unsafe {
            let _ = FillRect(draw_dc, &client, HBRUSH(bg_brush.0.0));
        }

        if let Some(msg) = ws.session.message().map(str::to_owned) {
            draw_centered_message(draw_dc, &client, &msg, text_col, dpi.msg_font_height(), dpi.px(24));
        } else {
            let scroll_x = ws.session.scroll_x();
            let scroll_y = ws.session.scroll_y();
            let canvas_h = ws.session.canvas_height();
            let visible: Vec<PageSlot> = ws.session.layout().visible_pages(scroll_y, canvas_h).copied().collect();

            let border_brush = GdiObj(unsafe { CreateSolidBrush(PAGE_BORDER_COLOR) }.into());
            let white_brush = GdiObj(unsafe { CreateSolidBrush(rgb(255, 255, 255)) }.into());
            let shimmer_brush = GdiObj(unsafe { CreateSolidBrush(LOADING_SHIMMER_COLOR) }.into());
            unsafe {
                let _ = SetStretchBltMode(draw_dc, HALFTONE);
                let _ = SetBrushOrgEx(draw_dc, 0, 0, None);
            }

            for slot in visible {
                let dx = slot.x - scroll_x;
                let dy = slot.y - scroll_y;
                let page_rc = RECT { left: dx, top: dy, right: dx + slot.width, bottom: dy + slot.height };
                let border_rc = RECT { left: dx - 1, top: dy - 1, right: dx + slot.width + 1, bottom: dy + slot.height + 1 };

                match ws.session.request_slot_async(slot) {
                    SlotRenderState::Ready(bmp) => {
                        let bmi = BITMAPINFO {
                            bmiHeader: BITMAPINFOHEADER {
                                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                                biWidth: bmp.width as i32,
                                // Negative height specifies a top-down DIB matching `pdfcraft-render`.
                                biHeight: -(bmp.height as i32),
                                biPlanes: 1,
                                biBitCount: 32,
                                biCompression: BI_RGB.0,
                                ..Default::default()
                            },
                            bmiColors: [RGBQUAD::default()],
                        };
                        // SAFETY: `bmp.bgra` holds at least `width * height * 4` bytes.
                        unsafe {
                            let _ = StretchDIBits(
                                draw_dc,
                                dx,
                                dy,
                                slot.width,
                                slot.height,
                                0,
                                0,
                                bmp.width as i32,
                                bmp.height as i32,
                                Some(bmp.bgra.as_ptr().cast()),
                                &bmi,
                                DIB_RGB_COLORS,
                                SRCCOPY,
                            );
                        }
                        let highlights = ws.session.page_highlight_rects(slot);
                        if !highlights.is_empty() {
                            draw_search_highlights(draw_dc, &highlights);
                        }
                    }
                    SlotRenderState::Loading => {
                        unsafe {
                            let _ = FillRect(draw_dc, &page_rc, HBRUSH(white_brush.0.0));
                        }
                        draw_loading_placeholder(draw_dc, &page_rc, slot.index + 1, HBRUSH(shimmer_brush.0.0), dpi.ui_font_height(), dpi.px(24));
                    }
                    SlotRenderState::Failed => {
                        unsafe {
                            let _ = FillRect(draw_dc, &page_rc, HBRUSH(white_brush.0.0));
                        }
                        let mut msg_rc = page_rc;
                        let label = format!("Unable to render page {}", slot.index + 1);
                        draw_ui_text(draw_dc, &mut msg_rc, &label, LOADING_TEXT_COLOR, dpi.ui_font_height(), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                    }
                }
                unsafe {
                    let _ = FrameRect(draw_dc, &border_rc, HBRUSH(border_brush.0.0));
                }
            }

            // Draw inline `Ctrl+F` search bar above the bottom mini-toolbar when open.
            let search_bar = ws.session.search_bar_layout();
            if let Some(sb) = search_bar.as_ref() {
                draw_search_bar(draw_dc, sb, ws.session.search_query(), hovered_sb, dpi.ui_font_height(), dpi.px(4));
            }

            // Draw interactive DPI-scaled bottom mini-toolbar.
            let toolbar = ws.session.toolbar_layout();
            if toolbar.bar_rect.height() > 0 {
                draw_mini_toolbar(draw_dc, &toolbar, hovered_tb, dpi.ui_font_height(), dpi.px(4));
            }

            // Draw floating toast pill above the bottom chrome if active.
            if let Some(toast) = ws.session.toast_message() {
                let bottom_chrome_top = search_bar.as_ref().map(|s| s.bar_rect.top).unwrap_or(toolbar.bar_rect.top);
                draw_toast_pill(draw_dc, cw, bottom_chrome_top, toast, dpi.ui_font_height(), dpi.px(8));
            }
        }
    }

    if draw_dc != hdc {
        // SAFETY: Copy finished offscreen frame into the paint DC.
        unsafe {
            let _ = BitBlt(hdc, 0, 0, cw, ch, Some(draw_dc), 0, 0, SRCCOPY);
        }
    }
    // SAFETY: Matches `BeginPaint` above.
    unsafe {
        let _ = EndPaint(hwnd, &ps);
    }
}

#[allow(unsafe_code)]
fn draw_loading_placeholder(hdc: HDC, page_rc: &RECT, page_1based: usize, shimmer_brush: HBRUSH, font_px: i32, pad: i32) {
    let w = page_rc.right - page_rc.left;
    let h = page_rc.bottom - page_rc.top;
    if w > pad * 3 && h > pad * 4 {
        let bar_h = (font_px / 2).max(6);
        let gap = (bar_h * 2).max(12);
        let y0 = page_rc.top + pad;
        for (i, frac) in [65i32, 88, 78, 52].iter().enumerate() {
            let top = y0 + (i as i32) * gap;
            let bottom = top + bar_h;
            if bottom >= page_rc.bottom - pad {
                break;
            }
            let bar_w = ((w - pad * 2) * (*frac)) / 100;
            let rc = RECT { left: page_rc.left + pad, top, right: page_rc.left + pad + bar_w, bottom };
            // SAFETY: `hdc` and `shimmer_brush` are valid GDI handles during paint.
            unsafe {
                let _ = FillRect(hdc, &rc, shimmer_brush);
            }
        }
    }
    let mut text_rc = *page_rc;
    let msg = format!("Rendering page {page_1based}\u{2026}");
    draw_ui_text(hdc, &mut text_rc, &msg, LOADING_TEXT_COLOR, font_px, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
}

#[allow(unsafe_code)]
fn draw_search_highlights(hdc: HDC, highlights: &[(UiRect, bool)]) {
    let normal_brush = GdiObj(unsafe { CreateSolidBrush(HIGHLIGHT_FILL_COLOR) }.into());
    let active_brush = GdiObj(unsafe { CreateSolidBrush(HIGHLIGHT_ACTIVE_FILL_COLOR) }.into());
    let active_border = GdiObj(unsafe { CreateSolidBrush(HIGHLIGHT_ACTIVE_BORDER_COLOR) }.into());
    let null_pen = unsafe { GetStockObject(NULL_PEN) };

    // SAFETY: `R2_MASKPEN` multiplies yellow highlight over white paper while preserving crisp dark text.
    let prev_rop = unsafe { SetROP2(hdc, R2_MASKPEN) };
    let prev_pen = unsafe { SelectObject(hdc, null_pen) };

    for &(rect, is_active) in highlights {
        let brush = if is_active { active_brush.0 } else { normal_brush.0 };
        // SAFETY: `hdc` and `brush` are valid GDI objects.
        let prev_brush = unsafe { SelectObject(hdc, brush) };
        unsafe {
            let _ = Rectangle(hdc, rect.left, rect.top, rect.right + 1, rect.bottom + 1);
            let _ = SelectObject(hdc, prev_brush);
        }
    }

    // Restore normal ROP2 and draw a crisp frame around the active search hit.
    unsafe {
        let _ = SelectObject(hdc, prev_pen);
        let _ = SetROP2(hdc, if prev_rop != 0 { windows::Win32::Graphics::Gdi::R2_MODE(prev_rop) } else { R2_COPYPEN });
    }
    for &(rect, is_active) in highlights {
        if is_active {
            let rc = to_win_rect(rect);
            unsafe {
                let _ = FrameRect(hdc, &rc, HBRUSH(active_border.0.0));
            }
        }
    }
}

#[allow(unsafe_code)]
fn draw_rounded_box(hdc: HDC, rect: UiRect, fill: COLORREF, border: COLORREF, radius: i32) {
    let brush = GdiObj(unsafe { CreateSolidBrush(fill) }.into());
    let pen = GdiObj(unsafe { CreatePen(PS_SOLID, 1, border) }.into());
    // SAFETY: `hdc`, `brush`, and `pen` are valid GDI objects; prior selections are restored.
    unsafe {
        let prev_b = SelectObject(hdc, brush.0);
        let prev_p = SelectObject(hdc, pen.0);
        let _ = RoundRect(hdc, rect.left, rect.top, rect.right, rect.bottom, radius, radius);
        let _ = SelectObject(hdc, prev_b);
        let _ = SelectObject(hdc, prev_p);
    }
}

#[allow(unsafe_code)]
fn draw_mini_toolbar(hdc: HDC, toolbar: &crate::viewer::ToolbarLayout, hovered: Option<ToolbarAction>, font_px: i32, radius: i32) {
    let bar_rc = to_win_rect(toolbar.bar_rect);
    let div_rc = RECT { left: bar_rc.left, top: bar_rc.top, right: bar_rc.right, bottom: bar_rc.top + 1 };
    let bar_brush = GdiObj(unsafe { CreateSolidBrush(STATUS_BG_COLOR) }.into());
    let div_brush = GdiObj(unsafe { CreateSolidBrush(STATUS_BORDER_COLOR) }.into());
    // SAFETY: Valid GDI handles during paint.
    unsafe {
        let _ = FillRect(hdc, &bar_rc, HBRUSH(bar_brush.0.0));
        let _ = FillRect(hdc, &div_rc, HBRUSH(div_brush.0.0));
    }

    if toolbar.page_label_rect.width() > 8 {
        let mut lbl_rc = to_win_rect(toolbar.page_label_rect);
        draw_ui_text(hdc, &mut lbl_rc, &toolbar.page_label, STATUS_TEXT_COLOR, font_px, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    }

    for btn in &toolbar.buttons {
        let is_hovered = btn.enabled && hovered == Some(btn.action);
        let (fill, border, text_col) = if btn.primary {
            let bg = if is_hovered { PRIMARY_HOVER_BG_COLOR } else { PRIMARY_BG_COLOR };
            (bg, bg, PRIMARY_TEXT_COLOR)
        } else if !btn.enabled {
            (STATUS_BG_COLOR, STATUS_BORDER_COLOR, STATUS_MUTED_TEXT_COLOR)
        } else if btn.active {
            (BTN_ACTIVE_BG_COLOR, BTN_ACTIVE_BORDER_COLOR, BTN_ACTIVE_TEXT_COLOR)
        } else if is_hovered {
            (BTN_HOVER_BG_COLOR, BTN_BORDER_COLOR, STATUS_TEXT_COLOR)
        } else {
            (BTN_BG_COLOR, BTN_BORDER_COLOR, STATUS_TEXT_COLOR)
        };
        draw_rounded_box(hdc, btn.rect, fill, border, radius);
        let mut text_rc = to_win_rect(btn.rect);
        draw_ui_text(hdc, &mut text_rc, &btn.label, text_col, font_px, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    }
}

#[allow(unsafe_code)]
fn draw_search_bar(hdc: HDC, sb: &crate::viewer::SearchBarLayout, query: &str, hovered: Option<SearchAction>, font_px: i32, radius: i32) {
    let bar_rc = to_win_rect(sb.bar_rect);
    let div_rc = RECT { left: bar_rc.left, top: bar_rc.top, right: bar_rc.right, bottom: bar_rc.top + 1 };
    let bar_brush = GdiObj(unsafe { CreateSolidBrush(SEARCH_BAR_BG_COLOR) }.into());
    let div_brush = GdiObj(unsafe { CreateSolidBrush(STATUS_BORDER_COLOR) }.into());
    // SAFETY: Valid GDI handles during paint.
    unsafe {
        let _ = FillRect(hdc, &bar_rc, HBRUSH(bar_brush.0.0));
        let _ = FillRect(hdc, &div_rc, HBRUSH(div_brush.0.0));
    }

    draw_rounded_box(hdc, sb.input_rect, SEARCH_INPUT_BG_COLOR, SEARCH_INPUT_BORDER_COLOR, radius);
    let pad = (radius + 2).max(4);
    let mut input_text_rc = RECT {
        left: sb.input_rect.left + pad,
        top: sb.input_rect.top,
        right: (sb.input_rect.right - pad).max(sb.input_rect.left + pad),
        bottom: sb.input_rect.bottom,
    };
    if query.is_empty() {
        draw_ui_text(
            hdc,
            &mut input_text_rc,
            "Find in PDF\u{2026} (Enter: next, Esc: close)",
            STATUS_MUTED_TEXT_COLOR,
            font_px,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
    } else {
        let display = format!("{query}|");
        draw_ui_text(hdc, &mut input_text_rc, &display, STATUS_TEXT_COLOR, font_px, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    }

    if !sb.count_label.is_empty() && sb.count_rect.width() > 8 {
        let mut count_rc = to_win_rect(sb.count_rect);
        draw_ui_text(hdc, &mut count_rc, &sb.count_label, STATUS_TEXT_COLOR, font_px, DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    }

    for btn in &sb.buttons {
        let is_hovered = btn.enabled && hovered == Some(btn.action);
        let (fill, border, text_col) = if !btn.enabled {
            (SEARCH_BAR_BG_COLOR, STATUS_BORDER_COLOR, STATUS_MUTED_TEXT_COLOR)
        } else if is_hovered {
            (BTN_HOVER_BG_COLOR, BTN_BORDER_COLOR, STATUS_TEXT_COLOR)
        } else {
            (BTN_BG_COLOR, BTN_BORDER_COLOR, STATUS_TEXT_COLOR)
        };
        draw_rounded_box(hdc, btn.rect, fill, border, radius);
        let mut text_rc = to_win_rect(btn.rect);
        draw_ui_text(hdc, &mut text_rc, &btn.label, text_col, font_px, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
}

#[allow(unsafe_code)]
fn draw_toast_pill(hdc: HDC, client_w: i32, bottom_chrome_top: i32, msg: &str, font_px: i32, pad: i32) {
    let pill_h = (font_px + pad * 2).max(24);
    if bottom_chrome_top <= pill_h + pad {
        return;
    }
    let est_w = ((msg.chars().count() as i32) * (font_px * 6 / 10) + pad * 3).clamp(120, (client_w - pad * 2).max(120));
    let rect = UiRect::new(pad, bottom_chrome_top - pill_h - pad, (pad + est_w).min(client_w - pad), bottom_chrome_top - pad);
    if rect.width() < 40 {
        return;
    }
    draw_rounded_box(hdc, rect, TOAST_BG_COLOR, TOAST_BG_COLOR, pad);
    let mut text_rc = RECT { left: rect.left + pad, top: rect.top, right: rect.right - pad, bottom: rect.bottom };
    draw_ui_text(hdc, &mut text_rc, msg, TOAST_TEXT_COLOR, font_px, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
}

#[allow(unsafe_code)]
fn draw_centered_message(hdc: HDC, client: &RECT, msg: &str, color: COLORREF, font_px: i32, pad: i32) {
    let mut rc = RECT {
        left: client.left + pad,
        top: client.top + pad,
        right: (client.right - pad).max(client.left + pad + 1),
        bottom: (client.bottom - pad).max(client.top + pad + 1),
    };
    draw_ui_text(hdc, &mut rc, msg, color, font_px, DT_CENTER | DT_VCENTER | DT_WORDBREAK);
}

#[allow(unsafe_code)]
fn draw_ui_text(hdc: HDC, rect: &mut RECT, text: &str, color: COLORREF, height_px: i32, flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT) {
    let font = GdiObj(
        unsafe {
            CreateFontW(
                -height_px,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 as u32) | (FF_SWISS.0 as u32),
                w!("Segoe UI"),
            )
        }
        .into(),
    );
    let prev_font = if !font.0.is_invalid() { unsafe { SelectObject(hdc, font.0) } } else { HGDIOBJ::default() };
    let mut utf16: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, color);
        let _ = DrawTextW(hdc, &mut utf16, rect, flags | DT_NOPREFIX);
        if !prev_font.is_invalid() {
            let _ = SelectObject(hdc, prev_font);
        }
    }
}

// ── Scrollbar & Input Dispatch ──────────────────────────────────────────────────────────────────

#[allow(unsafe_code)]
fn handle_scroll_bar(hwnd: HWND, state: &RefCell<WindowState>, bar: SCROLLBAR_CONSTANTS, wparam: WPARAM) {
    let code = (wparam.0 & 0xffff) as u32;
    let mut si = SCROLLINFO { cbSize: std::mem::size_of::<SCROLLINFO>() as u32, fMask: SIF_TRACKPOS, ..Default::default() };
    // SAFETY: `hwnd` is valid.
    let _ = unsafe { GetScrollInfo(hwnd, bar, &mut si) };

    let changed = {
        let Ok(mut ws) = state.try_borrow_mut() else { return };
        let step = ws.session.dpi().px(KEY_SCROLL_STEP_PX);
        let page_step = ws.session.canvas_height().saturating_sub(ws.session.dpi().px(32)).max(64);
        if bar == SB_VERT {
            match code {
                c if c == SB_LINEUP.0 as u32 => ws.session.scroll_y_by(-step),
                c if c == SB_LINEDOWN.0 as u32 => ws.session.scroll_y_by(step),
                c if c == SB_PAGEUP.0 as u32 => ws.session.scroll_y_by(-page_step),
                c if c == SB_PAGEDOWN.0 as u32 => ws.session.scroll_y_by(page_step),
                c if c == SB_TOP.0 as u32 => ws.session.set_scroll_y(0),
                c if c == SB_BOTTOM.0 as u32 => {
                    let max_y = ws.session.max_scroll_y();
                    ws.session.set_scroll_y(max_y)
                }
                c if c == SB_THUMBTRACK.0 as u32 || c == SB_THUMBPOSITION.0 as u32 => ws.session.set_scroll_y(si.nTrackPos),
                _ => false,
            }
        } else {
            match code {
                c if c == SB_LINEUP.0 as u32 => ws.session.scroll_x_by(-step),
                c if c == SB_LINEDOWN.0 as u32 => ws.session.scroll_x_by(step),
                c if c == SB_PAGEUP.0 as u32 => ws.session.scroll_x_by(-page_step),
                c if c == SB_PAGEDOWN.0 as u32 => ws.session.scroll_x_by(page_step),
                c if c == SB_THUMBTRACK.0 as u32 || c == SB_THUMBPOSITION.0 as u32 => ws.session.set_scroll_x(si.nTrackPos),
                _ => false,
            }
        }
    };
    if changed {
        sync_scrollbars(hwnd, state);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

#[allow(unsafe_code)]
fn ctrl_pressed() -> bool {
    // SAFETY: `GetKeyState` has no preconditions.
    unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 }
}

#[allow(unsafe_code)]
fn shift_pressed() -> bool {
    // SAFETY: `GetKeyState` has no preconditions.
    unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 }
}

fn lparam_client_point(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xffff) as u16 as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xffff) as u16 as i16 as i32;
    (x, y)
}

#[allow(unsafe_code)]
fn handle_toolbar_action(hwnd: HWND, state: &RefCell<WindowState>, action: ToolbarAction) {
    match action {
        ToolbarAction::CopyPageText => {
            copy_visible_page_to_clipboard(hwnd, state);
            return;
        }
        ToolbarAction::OpenInPdfCraft => {
            open_current_pdf_in_pdfcraft(hwnd, state);
            return;
        }
        _ => {}
    }

    let mut toast_after: Option<String> = None;
    let changed = if let Ok(mut ws) = state.try_borrow_mut() {
        match action {
            ToolbarAction::PrevPage => ws.session.prev_page(),
            ToolbarAction::NextPage => ws.session.next_page(),
            ToolbarAction::ZoomOut => ws.session.zoom_by(1.0 / ZOOM_STEP_FACTOR),
            ToolbarAction::ZoomReset => ws.session.reset_zoom(),
            ToolbarAction::ZoomIn => ws.session.zoom_by(ZOOM_STEP_FACTOR),
            ToolbarAction::RotateCw => {
                let ok = ws.session.rotate_cw();
                if ok {
                    let deg = ws.session.rotation().degrees();
                    toast_after = Some(if deg == 0 { "Rotation reset (0\u{00B0})".to_owned() } else { format!("Rotated {deg}\u{00B0} CW") });
                }
                ok
            }
            ToolbarAction::ToggleSearch => ws.session.toggle_search(),
            ToolbarAction::CopyPageText | ToolbarAction::OpenInPdfCraft => false,
        }
    } else {
        false
    };

    if let Some(msg) = toast_after {
        show_toast(hwnd, state, msg);
    }
    if changed {
        sync_scrollbars(hwnd, state);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

#[allow(unsafe_code)]
fn handle_search_action(hwnd: HWND, state: &RefCell<WindowState>, action: SearchAction) {
    let changed = if let Ok(mut ws) = state.try_borrow_mut() {
        match action {
            SearchAction::FocusInput => false,
            SearchAction::PrevMatch => ws.session.prev_search_match(),
            SearchAction::NextMatch => ws.session.next_search_match(),
            SearchAction::Close => ws.session.close_search(),
        }
    } else {
        false
    };
    if changed {
        sync_scrollbars(hwnd, state);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

/// Win32 window procedure for the child preview canvas.
#[allow(unsafe_code)]
unsafe extern "system" fn preview_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: Reading our own `GWLP_USERDATA` slot.
        let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowState>;

        if msg == WM_NCDESTROY {
            if !raw.is_null() {
                // SAFETY: Reclaim the `Rc` transferred in `DoPreview`, shut down worker, and clear the slot.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let rc = Rc::from_raw(raw);
                    if let Ok(mut ws) = rc.try_borrow_mut() {
                        if let Some(wakeup) = ws.wakeup.take() {
                            wakeup.invalidate();
                        }
                        ws.session.shutdown_worker();
                        ws.session.clear_cache();
                    }
                    drop(rc);
                }
            }
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }

        if raw.is_null() {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        // SAFETY: Non-null `raw` stays alive until `WM_NCDESTROY` on this STA thread.
        let state = unsafe { &*raw };

        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PDFCRAFT_RENDER_READY => {
                let updated = state.try_borrow_mut().map(|mut ws| ws.session.poll_completed_renders()).unwrap_or(false);
                if updated {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_DPICHANGED | WM_DPICHANGED_AFTERPARENT => {
                update_window_size_and_scrollbars(hwnd, state);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_SIZE => {
                update_window_size_and_scrollbars(hwnd, state);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_PAINT => {
                paint_window(hwnd, state);
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == TOAST_TIMER_ID {
                    let _ = unsafe { KillTimer(Some(hwnd), TOAST_TIMER_ID) };
                    let cleared = state.try_borrow_mut().map(|mut ws| ws.session.clear_toast()).unwrap_or(false);
                    if cleared {
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = lparam_client_point(lparam);
                let hover_changed = if let Ok(mut ws) = state.try_borrow_mut() {
                    let next_sb = ws.session.search_bar_layout().and_then(|sb| sb.hit_test(x, y));
                    let next_tb = if next_sb.is_none() { ws.session.toolbar_layout().hit_test(x, y) } else { None };
                    let changed = next_sb != ws.hovered_search || next_tb != ws.hovered_toolbar;
                    ws.hovered_search = next_sb;
                    ws.hovered_toolbar = next_tb;
                    changed
                } else {
                    false
                };
                if hover_changed {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_SETCURSOR => {
                if (lparam.0 as usize & 0xffff) == HTCLIENT_CODE {
                    let over_button = state
                        .try_borrow()
                        .map(|ws| {
                            ws.hovered_toolbar.is_some()
                                || matches!(ws.hovered_search, Some(SearchAction::PrevMatch | SearchAction::NextMatch | SearchAction::Close))
                        })
                        .unwrap_or(false);
                    if over_button {
                        if let Ok(hand) = unsafe { LoadCursorW(None, IDC_HAND) } {
                            let _ = unsafe { SetCursor(Some(hand)) };
                            return LRESULT(1);
                        }
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_LBUTTONDOWN => {
                let _ = unsafe { SetFocus(Some(hwnd)) };
                let (x, y) = lparam_client_point(lparam);
                let hit = state.try_borrow().ok().map(|ws| {
                    let sb = ws.session.search_bar_layout().and_then(|s| s.hit_test(x, y));
                    let tb = if sb.is_none() { ws.session.toolbar_layout().hit_test(x, y) } else { None };
                    (sb, tb)
                });
                if let Some((Some(sa), _)) = hit {
                    handle_search_action(hwnd, state, sa);
                } else if let Some((_, Some(ta))) = hit {
                    handle_toolbar_action(hwnd, state, ta);
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) as u16) as i16;
                let changed = if let Ok(mut ws) = state.try_borrow_mut() {
                    if ctrl_pressed() {
                        let factor = if delta > 0 { ZOOM_STEP_FACTOR } else { 1.0 / ZOOM_STEP_FACTOR };
                        ws.session.zoom_by(factor)
                    } else {
                        let step = ws.session.dpi().px(WHEEL_STEP_PX);
                        let px = (-(delta as i32) * step) / 120;
                        ws.session.scroll_y_by(px)
                    }
                } else {
                    false
                };
                if changed {
                    sync_scrollbars(hwnd, state);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_MOUSEHWHEEL => {
                let delta = ((wparam.0 >> 16) as u16) as i16;
                let changed = if let Ok(mut ws) = state.try_borrow_mut() {
                    let step = ws.session.dpi().px(WHEEL_STEP_PX);
                    let px = ((delta as i32) * step) / 120;
                    ws.session.scroll_x_by(px)
                } else {
                    false
                };
                if changed {
                    sync_scrollbars(hwnd, state);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_VSCROLL => {
                handle_scroll_bar(hwnd, state, SB_VERT, wparam);
                LRESULT(0)
            }
            WM_HSCROLL => {
                handle_scroll_bar(hwnd, state, SB_HORZ, wparam);
                LRESULT(0)
            }
            WM_CHAR => {
                let code = (wparam.0 & 0xffff) as u16;
                if ctrl_pressed() || code < 0x20 || code == 0x7F {
                    return LRESULT(0);
                }
                let changed = if let Ok(mut ws) = state.try_borrow_mut() {
                    if !ws.session.is_search_open() {
                        ws.pending_high_surrogate = None;
                        false
                    } else if (0xD800..=0xDBFF).contains(&code) {
                        ws.pending_high_surrogate = Some(code);
                        false
                    } else if (0xDC00..=0xDFFF).contains(&code) {
                        if let Some(hi) = ws.pending_high_surrogate.take() {
                            let scalar = 0x10000 + (((hi as u32 - 0xD800) << 10) | (code as u32 - 0xDC00));
                            char::from_u32(scalar).is_some_and(|ch| ws.session.push_search_char(ch))
                        } else {
                            false
                        }
                    } else {
                        ws.pending_high_surrogate = None;
                        char::from_u32(code as u32).is_some_and(|ch| ws.session.push_search_char(ch))
                    }
                } else {
                    false
                };
                if changed {
                    sync_scrollbars(hwnd, state);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                let ctrl = ctrl_pressed();
                let shift = shift_pressed();

                if ctrl && vk == b'C' as u16 {
                    copy_visible_page_to_clipboard(hwnd, state);
                    return LRESULT(0);
                }
                if ctrl && vk == b'F' as u16 {
                    let changed = state.try_borrow_mut().map(|mut ws| ws.session.open_search()).unwrap_or(false);
                    if changed {
                        sync_scrollbars(hwnd, state);
                    }
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    return LRESULT(0);
                }

                let mut rotate_toast: Option<String> = None;
                let (handled, changed) = if let Ok(mut ws) = state.try_borrow_mut() {
                    let search_open = ws.session.is_search_open();
                    let step = ws.session.dpi().px(KEY_SCROLL_STEP_PX);
                    let page_step = ws.session.canvas_height().saturating_sub(ws.session.dpi().px(32)).max(64);
                    if ctrl {
                        match vk {
                            k if k == VK_OEM_PLUS.0 || k == VK_ADD.0 => (true, ws.session.zoom_by(ZOOM_STEP_FACTOR)),
                            k if k == VK_OEM_MINUS.0 || k == VK_SUBTRACT.0 => (true, ws.session.zoom_by(1.0 / ZOOM_STEP_FACTOR)),
                            k if k == b'0' as u16 || k == VK_NUMPAD0.0 => (true, ws.session.reset_zoom()),
                            _ => (false, false),
                        }
                    } else if search_open {
                        match vk {
                            k if k == VK_ESCAPE.0 => (true, ws.session.close_search()),
                            k if k == VK_BACK.0 => (true, ws.session.pop_search_char()),
                            k if k == VK_RETURN.0 || k == VK_F3.0 => {
                                let moved = if shift { ws.session.prev_search_match() } else { ws.session.next_search_match() };
                                (true, moved)
                            }
                            k if k == VK_DOWN.0 => (true, ws.session.scroll_y_by(step)),
                            k if k == VK_UP.0 => (true, ws.session.scroll_y_by(-step)),
                            k if k == VK_NEXT.0 => (true, ws.session.scroll_y_by(page_step)),
                            k if k == VK_PRIOR.0 => (true, ws.session.scroll_y_by(-page_step)),
                            _ => (false, false),
                        }
                    } else {
                        match vk {
                            k if k == b'R' as u16 => {
                                let ok = ws.session.rotate_cw();
                                if ok {
                                    let deg = ws.session.rotation().degrees();
                                    rotate_toast =
                                        Some(if deg == 0 { "Rotation reset (0\u{00B0})".to_owned() } else { format!("Rotated {deg}\u{00B0} CW") });
                                }
                                (true, ok)
                            }
                            k if k == VK_F3.0 => {
                                let moved = if shift { ws.session.prev_search_match() } else { ws.session.next_search_match() };
                                (moved, moved)
                            }
                            k if k == VK_DOWN.0 => (true, ws.session.scroll_y_by(step)),
                            k if k == VK_UP.0 => (true, ws.session.scroll_y_by(-step)),
                            k if k == VK_NEXT.0 => (true, ws.session.scroll_y_by(page_step)),
                            k if k == VK_PRIOR.0 => (true, ws.session.scroll_y_by(-page_step)),
                            k if k == VK_HOME.0 => (true, ws.session.set_scroll_y(0)),
                            k if k == VK_END.0 => {
                                let max_y = ws.session.max_scroll_y();
                                (true, ws.session.set_scroll_y(max_y))
                            }
                            k if k == VK_RIGHT.0 => (true, ws.session.scroll_x_by(step)),
                            k if k == VK_LEFT.0 => (true, ws.session.scroll_x_by(-step)),
                            _ => (false, false),
                        }
                    }
                } else {
                    (false, false)
                };

                if let Some(msg) = rotate_toast {
                    show_toast(hwnd, state, msg);
                }
                if changed {
                    sync_scrollbars(hwnd, state);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                if handled { LRESULT(0) } else { unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) } }
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }));
    result.unwrap_or_else(|_| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer::{minimal_test_pdf, minimal_text_test_pdf};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::Graphics::Gdi::{BITMAP, GetObjectW};
    use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PM_REMOVE, PeekMessageW, SendMessageW, WS_OVERLAPPEDWINDOW};

    /// Serialize COM lifecycle tests so `DllCanUnloadNow()` checks are deterministic under parallel test execution.
    static COM_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn normalize_clipboard_crlf_handles_mixed_endings() {
        assert_eq!(normalize_clipboard_crlf("line1\nline2\r\nline3\n"), "line1\r\nline2\r\nline3\r\n");
    }

    #[test]
    fn dll_get_class_object_rejects_unknown_clsid() {
        let _guard = COM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let bogus = GUID::from_u128(0x11111111_2222_3333_4444_555555555555);
        let hr = unsafe { DllGetClassObject(&bogus, &IClassFactory::IID, &mut ptr) };
        assert_eq!(hr, CLASS_E_CLASSNOTAVAILABLE);
        assert!(ptr.is_null());
        assert_eq!(DllCanUnloadNow(), S_OK);
    }

    #[allow(unsafe_code)]
    #[test]
    fn dll_get_class_object_dispatches_both_preview_and_thumbnail_clsids() {
        let _guard = COM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let mut preview_factory_raw: *mut c_void = std::ptr::null_mut();
        let hr_p = unsafe { DllGetClassObject(&CLSID_PDFCRAFT_PREVIEW, &IClassFactory::IID, &mut preview_factory_raw) };
        assert_eq!(hr_p, S_OK);
        assert!(!preview_factory_raw.is_null());
        assert_eq!(DllCanUnloadNow(), S_FALSE);
        let preview_factory = unsafe { IClassFactory::from_raw(preview_factory_raw) };
        let preview: WinResult<IPreviewHandler> = unsafe { preview_factory.CreateInstance(None) };
        assert!(preview.is_ok(), "CreateInstance(IPreviewHandler) failed: {preview:?}");

        let mut thumb_factory_raw: *mut c_void = std::ptr::null_mut();
        let hr_t = unsafe { DllGetClassObject(&CLSID_PDFCRAFT_THUMBNAIL, &IClassFactory::IID, &mut thumb_factory_raw) };
        assert_eq!(hr_t, S_OK);
        assert!(!thumb_factory_raw.is_null());
        let thumb_factory = unsafe { IClassFactory::from_raw(thumb_factory_raw) };
        let thumb: WinResult<IThumbnailProvider> = unsafe { thumb_factory.CreateInstance(None) };
        assert!(thumb.is_ok(), "CreateInstance(IThumbnailProvider) failed: {thumb:?}");

        drop(preview);
        drop(preview_factory);
        drop(thumb);
        drop(thumb_factory);
        assert_eq!(DllCanUnloadNow(), S_OK, "expected all COM class factories and instances cleanly released");
    }

    #[allow(unsafe_code)]
    #[test]
    fn com_thumbnail_provider_returns_argb_hbitmap_of_page_one() {
        let _guard = COM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let mut factory_raw: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { DllGetClassObject(&CLSID_PDFCRAFT_THUMBNAIL, &IClassFactory::IID, &mut factory_raw) };
        assert_eq!(hr, S_OK);
        assert!(!factory_raw.is_null());
        let factory = unsafe { IClassFactory::from_raw(factory_raw) };

        let provider: IThumbnailProvider = unsafe { factory.CreateInstance(None) }.expect("CreateInstance IThumbnailProvider");

        let pdf_bytes = minimal_test_pdf(2);
        let stream = unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true) }.expect("CreateStreamOnHGlobal");
        let mut written: u32 = 0;
        let write_hr = unsafe { stream.Write(pdf_bytes.as_ptr().cast(), pdf_bytes.len() as u32, Some(&mut written)) };
        assert_eq!(write_hr, S_OK);

        let init_stream = provider.cast::<IInitializeWithStream>().expect("QI IInitializeWithStream");
        unsafe { init_stream.Initialize(&stream, 0) }.expect("Initialize thumbnail stream");

        // Null pointer and zero size return clean COM errors without panicking.
        let mut alpha = WTSAT_UNKNOWN;
        assert!(unsafe { provider.GetThumbnail(256, std::ptr::null_mut(), &mut alpha) }.is_err());
        let mut hbmp = HBITMAP::default();
        assert!(unsafe { provider.GetThumbnail(0, &mut hbmp, &mut alpha) }.is_err());

        // Valid request produces a sharp 32-bit BGRA HBITMAP with WTSAT_ARGB.
        unsafe { provider.GetThumbnail(256, &mut hbmp, &mut alpha) }.expect("GetThumbnail");
        assert!(!hbmp.is_invalid(), "expected valid HBITMAP");
        assert_eq!(alpha, WTSAT_ARGB);

        let mut info = BITMAP::default();
        let got = unsafe { GetObjectW(hbmp.into(), std::mem::size_of::<BITMAP>() as i32, Some((&mut info as *mut BITMAP).cast())) };
        assert!(got > 0, "GetObjectW should describe returned HBITMAP");
        assert_eq!(info.bmBitsPixel, 32);
        assert!(info.bmWidth > 0 && info.bmWidth <= 256);
        assert!(info.bmHeight > 0 && info.bmHeight <= 256);
        assert!(info.bmHeight > info.bmWidth, "portrait PDF cover should preserve aspect ratio");

        unsafe {
            let _ = DeleteObject(hbmp.into());
        }
        drop(init_stream);
        drop(provider);
        drop(factory);
        assert_eq!(DllCanUnloadNow(), S_OK, "expected thumbnail provider cleanly unloaded");
    }

    #[allow(unsafe_code)]
    #[test]
    fn com_preview_handler_end_to_end_via_istream() {
        let _guard = COM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let mut factory_raw: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { DllGetClassObject(&CLSID_PDFCRAFT_PREVIEW, &IClassFactory::IID, &mut factory_raw) };
        assert_eq!(hr, S_OK);
        assert!(!factory_raw.is_null());
        assert_eq!(DllCanUnloadNow(), S_FALSE);

        // SAFETY: `DllGetClassObject` returned an AddRef'd `IClassFactory` pointer.
        let factory = unsafe { IClassFactory::from_raw(factory_raw) };

        let preview: WinResult<IPreviewHandler> = unsafe { factory.CreateInstance(None) };
        assert!(preview.is_ok(), "CreateInstance failed: {preview:?}");
        let Ok(preview) = preview else { return };

        // Feed a real 2-page PDF with text via Win32 `IStream` (exactly what Outlook Classic does).
        let pdf_bytes = minimal_text_test_pdf(&["Outlook Invoice 001", "Outlook Summary 002"]);
        let stream = unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true) };
        assert!(stream.is_ok(), "CreateStreamOnHGlobal failed");
        if let Ok(stream) = stream {
            let mut written: u32 = 0;
            let write_hr = unsafe { stream.Write(pdf_bytes.as_ptr().cast(), pdf_bytes.len() as u32, Some(&mut written)) };
            assert_eq!(write_hr, S_OK);
            assert_eq!(written as usize, pdf_bytes.len());

            let init_stream = preview.cast::<IInitializeWithStream>();
            assert!(init_stream.is_ok(), "QI IInitializeWithStream failed");
            if let Ok(init_stream) = init_stream {
                let init_res = unsafe { init_stream.Initialize(&stream, 0) };
                assert!(init_res.is_ok(), "IInitializeWithStream::Initialize failed: {init_res:?}");
            }
        }

        // Create a real invisible Win32 host window, preview into it, pump async render ready, rotate, resize, and unload.
        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("PdfCraftPreviewTestHost"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                640,
                800,
                None,
                None,
                None,
                None,
            )
        };
        assert!(host.is_ok(), "failed to create test host window");
        if let Ok(host_hwnd) = host {
            let rc = RECT { left: 0, top: 0, right: 640, bottom: 800 };
            assert!(unsafe { preview.SetWindow(host_hwnd, &rc) }.is_ok());
            assert!(unsafe { preview.DoPreview() }.is_ok());

            let ole_win = preview.cast::<IOleWindow>();
            assert!(ole_win.is_ok());
            if let Ok(ole_win) = ole_win {
                let child = unsafe { ole_win.GetWindow() };
                assert!(child.is_ok());
                if let Ok(child_hwnd) = child {
                    assert_ne!(child_hwnd, host_hwnd);
                    assert!(!child_hwnd.is_invalid());

                    // Trigger initial WM_PAINT (dispatches page 1 to background worker thread) and pump WM_PDFCRAFT_RENDER_READY.
                    let _ = unsafe { SendMessageW(child_hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0))) };
                    let mut saw_render_ready = false;
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while Instant::now() < deadline && !saw_render_ready {
                        let mut msg = MSG::default();
                        while unsafe { PeekMessageW(&mut msg, Some(child_hwnd), 0, 0, PM_REMOVE) }.as_bool() {
                            if msg.message == WM_PDFCRAFT_RENDER_READY {
                                saw_render_ready = true;
                            }
                            let _ = unsafe { DispatchMessageW(&msg) };
                        }
                        if !saw_render_ready {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }
                    assert!(saw_render_ready, "expected background worker to post WM_APP + 1 render-ready message");
                    let _ = unsafe { SendMessageW(child_hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0))) };

                    // Exercise 'R' key rotation on the live child window.
                    let _ = unsafe { SendMessageW(child_hwnd, WM_KEYDOWN, Some(WPARAM(b'R' as usize)), Some(LPARAM(0))) };
                }
            }

            let visuals = preview.cast::<IPreviewHandlerVisuals>();
            assert!(visuals.is_ok());
            if let Ok(visuals) = visuals {
                assert!(unsafe { visuals.SetBackgroundColor(rgb(32, 32, 36)) }.is_ok());
            }

            let rc2 = RECT { left: 0, top: 0, right: 480, bottom: 600 };
            assert!(unsafe { preview.SetRect(&rc2) }.is_ok());
            assert!(unsafe { preview.Unload() }.is_ok());
            let _ = unsafe { DestroyWindow(host_hwnd) };
        }

        drop(preview);
        drop(factory);
        assert_eq!(DllCanUnloadNow(), S_OK, "expected all COM objects and worker threads cleanly released");
    }
}
