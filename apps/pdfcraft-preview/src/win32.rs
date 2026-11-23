//! Windows COM `IPreviewHandler` implementation (`pdfcraft-preview.dll`).
//!
//! Runs out-of-process inside Windows' 64-bit preview surrogate (`prevhost.exe`, AppID
//! `{6d2b5079-2f0b-48dd-ab7f-97cec514d30b}`) for 64-bit Classic Outlook and File Explorer.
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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Once};

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, COLORREF, E_FAIL, E_NOTIMPL, E_POINTER, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, RECT,
    S_FALSE, S_OK, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap, CreateCompatibleDC,
    CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW, EndPaint, FF_SWISS, FillRect, FrameRect, HALFTONE, HBRUSH, HDC, HGDIOBJ,
    InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT, RGBQUAD, SRCCOPY, SelectObject, SetBkMode, SetBrushOrgEx, SetStretchBltMode, SetTextColor,
    StretchDIBits, TRANSPARENT,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl, IStream, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW,
};
use windows::Win32::System::Ole::{IObjectWithSite, IObjectWithSite_Impl, IOleWindow, IOleWindow_Impl};
use windows::Win32::UI::Controls::SetScrollInfo;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, SetFocus, VK_ADD, VK_CONTROL, VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_NEXT, VK_NUMPAD0, VK_OEM_MINUS, VK_OEM_PLUS, VK_PRIOR,
    VK_RIGHT, VK_SUBTRACT, VK_UP,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithFile_Impl, IInitializeWithStream, IInitializeWithStream_Impl};
use windows::Win32::UI::Shell::{IPreviewHandler, IPreviewHandler_Impl, IPreviewHandlerFrame, IPreviewHandlerVisuals, IPreviewHandlerVisuals_Impl};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect, GetScrollInfo, GetWindowLongPtrW,
    IDC_ARROW, LoadCursorW, MSG, RegisterClassExW, SB_BOTTOM, SB_HORZ, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_THUMBPOSITION,
    SB_THUMBTRACK, SB_TOP, SB_VERT, SCROLLBAR_CONSTANTS, SCROLLINFO, SIF_ALL, SIF_TRACKPOS, SWP_NOACTIVATE, SWP_NOZORDER, SetParent,
    SetWindowLongPtrW, SetWindowPos, WINDOW_EX_STYLE, WM_ERASEBKGND, WM_HSCROLL, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEWHEEL,
    WM_NCDESTROY, WM_PAINT, WM_SIZE, WM_VSCROLL, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_HSCROLL, WS_VISIBLE, WS_VSCROLL,
};
use windows_core::{BOOL, Error, GUID, HRESULT, IUnknown, Interface, PCWSTR, Ref, Result as WinResult, implement, w};

use crate::viewer::{MAX_PDF_BYTES, PageSlot, PreviewSession, STATUS_BAR_HEIGHT};

/// COM Class ID for `PdfCraft PDF Previewer` (`{FC89FAF2-5C5A-4206-9E63-6DD2DDAD732F}`).
pub const CLSID_PDFCRAFT_PREVIEW: GUID = GUID::from_u128(0xfc89faf2_5c5a_4206_9e63_6dd2ddad732f);

const WND_CLASS_NAME: PCWSTR = w!("PdfCraftPreviewHostWnd");
const WHEEL_STEP_PX: i32 = 72;
const KEY_SCROLL_STEP_PX: i32 = 48;
const ZOOM_STEP_FACTOR: f32 = 1.15;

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
const STATUS_BG_COLOR: COLORREF = rgb(245, 246, 248);
const STATUS_BORDER_COLOR: COLORREF = rgb(210, 214, 220);
const STATUS_TEXT_COLOR: COLORREF = rgb(60, 66, 74);

/// COM DLL export: create the `IClassFactory` for [`CLSID_PDFCRAFT_PREVIEW`].
///
/// # Safety
/// Called by Windows COM (`CoGetClassObject` / `prevhost.exe`) with valid `rclsid`, `riid`, and
/// writable `ppv` pointers.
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
        if clsid != CLSID_PDFCRAFT_PREVIEW {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IUnknown = PreviewClassFactory::new().into();
        // SAFETY: `riid` and `ppv` are non-null caller-supplied COM out-parameters.
        unsafe { (factory.vtable().QueryInterface)(factory.as_raw(), riid, ppv) }
    }));
    result.unwrap_or(E_FAIL)
}

/// COM DLL export: report whether the DLL has zero live COM objects and server locks.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if LIVE_OBJECTS.load(Ordering::Acquire) == 0 && SERVER_LOCKS.load(Ordering::Acquire) == 0 { S_OK } else { S_FALSE }
}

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
        if flock.as_bool() {
            SERVER_LOCKS.fetch_add(1, Ordering::AcqRel);
        } else {
            // Saturating decrement so an unmatched unlock never underflows.
            let _ = SERVER_LOCKS.fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| Some(v.saturating_sub(1)));
        }
        Ok(())
    }
}

struct WindowState {
    session: PreviewSession,
    bg_color: COLORREF,
    text_color: COLORREF,
}

struct HandlerInner {
    pdf_bytes: Option<Arc<Vec<u8>>>,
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
            inner.load_error = None;
            (inner.child_hwnd.take(), inner.window_state.take())
        };
        if let Some(st) = state
            && let Ok(mut ws) = st.try_borrow_mut()
        {
            ws.session.clear_cache();
        }
        if let Some(hwnd) = child {
            // SAFETY: `hwnd` is our own child window created in `DoPreview`; borrow is dropped.
            #[allow(unsafe_code)]
            let _ = unsafe { DestroyWindow(hwnd) };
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
            let mut stat = STATSTG::default();
            // SAFETY: `stream` is a valid COM `IStream` reference provided by the host.
            #[allow(unsafe_code)]
            if unsafe { stream.Stat(&mut stat, STATFLAG_NONAME) }.is_ok() && stat.cbSize > MAX_PDF_BYTES as u64 {
                if let Ok(mut inner) = self.inner.try_borrow_mut() {
                    inner.pdf_bytes = None;
                    inner.load_error =
                        Some("This PDF is larger than 256 MB for inline preview.\nDouble-click the attachment to open it in PdfCraft.".to_owned());
                }
                return Ok(());
            }

            // Best-effort rewind to start of stream (some Outlook streams start at non-zero pos).
            // SAFETY: `stream` is a valid COM `IStream`.
            #[allow(unsafe_code)]
            let _ = unsafe { stream.Seek(0, STREAM_SEEK_SET, None) };

            let initial_cap = usize::try_from(stat.cbSize).unwrap_or(0).min(16 * 1024 * 1024);
            let mut bytes = Vec::with_capacity(initial_cap);
            let mut chunk = [0u8; 64 * 1024];
            let mut oversized = false;

            loop {
                let mut read: u32 = 0;
                // SAFETY: `chunk` is a valid writable buffer of `chunk.len()` bytes.
                #[allow(unsafe_code)]
                let hr = unsafe { stream.Read(chunk.as_mut_ptr().cast(), chunk.len() as u32, Some(&mut read)) };
                if hr.is_err() {
                    return Err(Error::from(hr));
                }
                let n = (read as usize).min(chunk.len());
                if n == 0 {
                    break;
                }
                if bytes.len().saturating_add(n) > MAX_PDF_BYTES {
                    oversized = true;
                    break;
                }
                bytes.extend_from_slice(&chunk[..n]);
                if hr == S_FALSE {
                    break;
                }
            }

            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                if oversized {
                    inner.pdf_bytes = None;
                    inner.load_error =
                        Some("This PDF is larger than 256 MB for inline preview.\nDouble-click the attachment to open it in PdfCraft.".to_owned());
                } else {
                    inner.pdf_bytes = Some(Arc::new(bytes));
                    inner.load_error = None;
                }
            }
            Ok(())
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
                    inner.load_error =
                        Some("This PDF is larger than 256 MB for inline preview.\nDouble-click the attachment to open it in PdfCraft.".to_owned());
                }
                return Ok(());
            }
            let bytes = std::fs::read(&path).map_err(|_| Error::from(E_FAIL))?;
            if let Ok(mut inner) = self.inner.try_borrow_mut() {
                inner.pdf_bytes = Some(Arc::new(bytes));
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
            let (parent, rect, existing_child, bytes, err_msg, bg_color, text_color) = {
                let Ok(inner) = self.inner.try_borrow() else {
                    return Err(Error::from(E_FAIL));
                };
                (inner.parent_hwnd, inner.rect, inner.child_hwnd, inner.pdf_bytes.clone(), inner.load_error.clone(), inner.bg_color, inner.text_color)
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
            session.resize(w, h);

            let win_state = Rc::new(RefCell::new(WindowState { session, bg_color, text_color }));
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
        let child = self.inner.try_borrow().ok().and_then(|i| i.child_hwnd);
        if let Some(hwnd) = child {
            // SAFETY: `hwnd` is our valid child window.
            #[allow(unsafe_code)]
            let _ = unsafe { SetFocus(Some(hwnd)) };
        }
        Ok(())
    }

    fn QueryFocus(&self) -> WinResult<HWND> {
        // SAFETY: Win32 `GetFocus` has no preconditions.
        #[allow(unsafe_code)]
        Ok(unsafe { GetFocus() })
    }

    fn TranslateAccelerator(&self, pmsg: *const MSG) -> WinResult<()> {
        if pmsg.is_null() {
            return Err(Error::from(E_POINTER));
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
    }
}

impl IPreviewHandlerVisuals_Impl for PdfCraftPreviewHandler_Impl {
    fn SetBackgroundColor(&self, color: COLORREF) -> WinResult<()> {
        let child = {
            let Ok(mut inner) = self.inner.try_borrow_mut() else {
                return Ok(());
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
        Ok(())
    }

    fn SetFont(&self, _plf: *const windows::Win32::Graphics::Gdi::LOGFONTW) -> WinResult<()> {
        Ok(())
    }

    fn SetTextColor(&self, color: COLORREF) -> WinResult<()> {
        let child = {
            let Ok(mut inner) = self.inner.try_borrow_mut() else {
                return Ok(());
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
        Ok(())
    }
}

impl IOleWindow_Impl for PdfCraftPreviewHandler_Impl {
    fn GetWindow(&self) -> WinResult<HWND> {
        let hwnd = self.inner.try_borrow().ok().and_then(|i| i.child_hwnd.or(i.parent_hwnd));
        hwnd.ok_or_else(|| Error::from(E_FAIL))
    }

    fn ContextSensitiveHelp(&self, _fentermode: BOOL) -> WinResult<()> {
        Err(Error::from(E_NOTIMPL))
    }
}

impl IObjectWithSite_Impl for PdfCraftPreviewHandler_Impl {
    fn SetSite(&self, punksite: Ref<IUnknown>) -> WinResult<()> {
        if let Ok(mut inner) = self.inner.try_borrow_mut() {
            inner.site = punksite.cloned();
        }
        Ok(())
    }

    fn GetSite(&self, riid: *const GUID, ppvsite: *mut *mut c_void) -> WinResult<()> {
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
    }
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

/// RAII guard for a Win32 GDI object (`HBITMAP`, `HBRUSH`, `HFONT`).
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
    if let Ok(mut ws) = state.try_borrow_mut() {
        ws.session.resize(w, h);
    }
    sync_scrollbars(hwnd, state);
}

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

        // Fill background.
        let bg_brush = GdiObj(unsafe { CreateSolidBrush(bg) }.into());
        unsafe {
            let _ = FillRect(draw_dc, &client, HBRUSH(bg_brush.0.0));
        }

        if let Some(msg) = ws.session.message().map(str::to_owned) {
            draw_centered_message(draw_dc, &client, &msg, text_col);
        } else {
            let scroll_x = ws.session.scroll_x();
            let scroll_y = ws.session.scroll_y();
            let canvas_h = ws.session.canvas_height();
            let visible: Vec<PageSlot> = ws.session.layout().visible_pages(scroll_y, canvas_h).copied().collect();

            let border_brush = GdiObj(unsafe { CreateSolidBrush(PAGE_BORDER_COLOR) }.into());
            let white_brush = GdiObj(unsafe { CreateSolidBrush(rgb(255, 255, 255)) }.into());
            unsafe {
                let _ = SetStretchBltMode(draw_dc, HALFTONE);
                let _ = SetBrushOrgEx(draw_dc, 0, 0, None);
            }

            for slot in visible {
                let dx = slot.x - scroll_x;
                let dy = slot.y - scroll_y;
                let page_rc = RECT { left: dx, top: dy, right: dx + slot.width, bottom: dy + slot.height };
                let border_rc = RECT { left: dx - 1, top: dy - 1, right: dx + slot.width + 1, bottom: dy + slot.height + 1 };

                if let Some(bmp) = ws.session.render_slot(slot) {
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
                } else {
                    unsafe {
                        let _ = FillRect(draw_dc, &page_rc, HBRUSH(white_brush.0.0));
                    }
                }
                unsafe {
                    let _ = FrameRect(draw_dc, &border_rc, HBRUSH(border_brush.0.0));
                }
            }

            // Draw crisp bottom status strip.
            if ch > STATUS_BAR_HEIGHT {
                let bar_top = ch - STATUS_BAR_HEIGHT;
                let bar_rc = RECT { left: 0, top: bar_top, right: cw, bottom: ch };
                let div_rc = RECT { left: 0, top: bar_top, right: cw, bottom: bar_top + 1 };
                let bar_brush = GdiObj(unsafe { CreateSolidBrush(STATUS_BG_COLOR) }.into());
                let div_brush = GdiObj(unsafe { CreateSolidBrush(STATUS_BORDER_COLOR) }.into());
                unsafe {
                    let _ = FillRect(draw_dc, &bar_rc, HBRUSH(bar_brush.0.0));
                    let _ = FillRect(draw_dc, &div_rc, HBRUSH(div_brush.0.0));
                }
                let status = ws.session.status_text();
                let mut text_rc = RECT { left: 10, top: bar_top + 1, right: (cw - 10).max(10), bottom: ch };
                draw_ui_text(draw_dc, &mut text_rc, &status, STATUS_TEXT_COLOR, 14, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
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
fn draw_centered_message(hdc: HDC, client: &RECT, msg: &str, color: COLORREF) {
    let pad = 24;
    let mut rc = RECT {
        left: client.left + pad,
        top: client.top + pad,
        right: (client.right - pad).max(client.left + pad + 1),
        bottom: (client.bottom - pad).max(client.top + pad + 1),
    };
    draw_ui_text(hdc, &mut rc, msg, color, 16, DT_CENTER | DT_VCENTER | DT_WORDBREAK);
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

#[allow(unsafe_code)]
fn handle_scroll_bar(hwnd: HWND, state: &RefCell<WindowState>, bar: SCROLLBAR_CONSTANTS, wparam: WPARAM) {
    let code = (wparam.0 & 0xffff) as u32;
    let mut si = SCROLLINFO { cbSize: std::mem::size_of::<SCROLLINFO>() as u32, fMask: SIF_TRACKPOS, ..Default::default() };
    // SAFETY: `hwnd` is valid.
    let _ = unsafe { GetScrollInfo(hwnd, bar, &mut si) };

    let changed = {
        let Ok(mut ws) = state.try_borrow_mut() else { return };
        let page_step = if bar == SB_VERT { ws.session.canvas_height().saturating_sub(32).max(64) } else { 160 };
        if bar == SB_VERT {
            match code {
                c if c == SB_LINEUP.0 as u32 => ws.session.scroll_y_by(-KEY_SCROLL_STEP_PX),
                c if c == SB_LINEDOWN.0 as u32 => ws.session.scroll_y_by(KEY_SCROLL_STEP_PX),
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
                c if c == SB_LINEUP.0 as u32 => ws.session.scroll_x_by(-KEY_SCROLL_STEP_PX),
                c if c == SB_LINEDOWN.0 as u32 => ws.session.scroll_x_by(KEY_SCROLL_STEP_PX),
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

/// Win32 window procedure for the child preview canvas.
#[allow(unsafe_code)]
unsafe extern "system" fn preview_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: Reading our own `GWLP_USERDATA` slot.
        let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowState>;

        if msg == WM_NCDESTROY {
            if !raw.is_null() {
                // SAFETY: Reclaim the `Rc` transferred in `DoPreview` and clear the slot.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Rc::from_raw(raw));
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
            WM_LBUTTONDOWN => {
                let _ = unsafe { SetFocus(Some(hwnd)) };
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) as u16) as i16;
                let changed = if let Ok(mut ws) = state.try_borrow_mut() {
                    if ctrl_pressed() {
                        let factor = if delta > 0 { ZOOM_STEP_FACTOR } else { 1.0 / ZOOM_STEP_FACTOR };
                        ws.session.zoom_by(factor)
                    } else {
                        let px = (-(delta as i32) * WHEEL_STEP_PX) / 120;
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
                    let px = ((delta as i32) * WHEEL_STEP_PX) / 120;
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
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                let ctrl = ctrl_pressed();
                let changed = if let Ok(mut ws) = state.try_borrow_mut() {
                    let page_step = ws.session.canvas_height().saturating_sub(32).max(64);
                    if ctrl {
                        match vk {
                            k if k == VK_OEM_PLUS.0 || k == VK_ADD.0 => ws.session.zoom_by(ZOOM_STEP_FACTOR),
                            k if k == VK_OEM_MINUS.0 || k == VK_SUBTRACT.0 => ws.session.zoom_by(1.0 / ZOOM_STEP_FACTOR),
                            k if k == b'0' as u16 || k == VK_NUMPAD0.0 => ws.session.reset_zoom(),
                            _ => false,
                        }
                    } else {
                        match vk {
                            k if k == VK_DOWN.0 => ws.session.scroll_y_by(KEY_SCROLL_STEP_PX),
                            k if k == VK_UP.0 => ws.session.scroll_y_by(-KEY_SCROLL_STEP_PX),
                            k if k == VK_NEXT.0 => ws.session.scroll_y_by(page_step),
                            k if k == VK_PRIOR.0 => ws.session.scroll_y_by(-page_step),
                            k if k == VK_HOME.0 => ws.session.set_scroll_y(0),
                            k if k == VK_END.0 => {
                                let max_y = ws.session.max_scroll_y();
                                ws.session.set_scroll_y(max_y)
                            }
                            k if k == VK_RIGHT.0 => ws.session.scroll_x_by(KEY_SCROLL_STEP_PX),
                            k if k == VK_LEFT.0 => ws.session.scroll_x_by(-KEY_SCROLL_STEP_PX),
                            _ => false,
                        }
                    }
                } else {
                    false
                };
                if changed {
                    sync_scrollbars(hwnd, state);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    LRESULT(0)
                } else {
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }));
    result.unwrap_or_else(|_| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer::minimal_test_pdf;
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
    use windows::Win32::UI::WindowsAndMessaging::WS_OVERLAPPEDWINDOW;

    #[test]
    fn dll_get_class_object_rejects_unknown_clsid() {
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let bogus = GUID::from_u128(0x11111111_2222_3333_4444_555555555555);
        let hr = unsafe { DllGetClassObject(&bogus, &IClassFactory::IID, &mut ptr) };
        assert_eq!(hr, CLASS_E_CLASSNOTAVAILABLE);
        assert!(ptr.is_null());
    }

    #[allow(unsafe_code)]
    #[test]
    fn com_preview_handler_end_to_end_via_istream() {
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

        // Feed a real 2-page PDF via Win32 `IStream` (exactly what Outlook Classic does).
        let pdf_bytes = minimal_test_pdf(2);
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

        // Create a real invisible Win32 host window, preview into it, resize, and unload.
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
        assert_eq!(DllCanUnloadNow(), S_OK, "expected all COM objects cleanly released");
    }
}
