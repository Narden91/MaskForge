//! Native Win32 OLE IDropTarget implementation (zero external crates).
//!
//! Provides live drag-over cursor and visual feedback (valid .dxf vs invalid files vs busy),
//! extracts all dropped paths via CF_HDROP, and returns immediately on Drop so Windows Explorer
//! never stalls while the Save As dialog opens.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{fence, AtomicU32, Ordering};

use crate::win32_ffi::*;

const IID_IUNKNOWN: GUID = GUID {
    data1: 0x0000_0000,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

const IID_IDROPTARGET: GUID = GUID {
    data1: 0x0000_0122,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragHoverState {
    ValidDxf {
        first_name: String,
        dxf_count: usize,
        ignored_count: usize,
    },
    InvalidFiles {
        first_name: String,
        count: usize,
    },
    Busy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropClassification {
    pub dxf_files: Vec<PathBuf>,
    pub ignored_count: usize,
    pub first_ignored_name: Option<String>,
}

pub fn is_dxf_path(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .map(|e| e.eq_ignore_ascii_case("dxf"))
        .unwrap_or(false)
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string()
}

/// Partition dropped paths into `.dxf` files (preserving order, excluding directories) and ignored entries.
pub fn classify_dropped_paths(paths: &[PathBuf]) -> DropClassification {
    let mut dxf_files = Vec::new();
    let mut ignored_count = 0usize;
    let mut first_ignored_name = None;

    for p in paths {
        if is_dxf_path(p) && !p.is_dir() {
            dxf_files.push(p.clone());
        } else {
            if first_ignored_name.is_none() {
                first_ignored_name = Some(display_name(p));
            }
            ignored_count += 1;
        }
    }

    DropClassification {
        dxf_files,
        ignored_count,
        first_ignored_name,
    }
}

/// Callbacks invoked on the UI thread by the COM IDropTarget vtable methods.
pub struct DropCallbacks {
    pub is_busy: fn() -> bool,
    pub on_hover_change: fn(HWND, Option<DragHoverState>),
    pub on_drop_paths: fn(HWND, Vec<PathBuf>),
}

// ---------------- Minimal COM IDataObject VTable Read ----------------

#[repr(C)]
struct IDataObjectVtbl {
    query_interface: *const c_void,
    add_ref: *const c_void,
    release: *const c_void,
    get_data: unsafe extern "system" fn(*mut IDataObject, *const FORMATETC, *mut STGMEDIUM) -> HRESULT,
    get_data_here: *const c_void,
    query_get_data: unsafe extern "system" fn(*mut IDataObject, *const FORMATETC) -> HRESULT,
}

#[repr(C)]
struct IDataObject {
    lp_vtbl: *const IDataObjectVtbl,
}

fn hdrop_format() -> FORMATETC {
    FORMATETC {
        cf_format: CF_HDROP,
        ptd: null_mut(),
        dw_aspect: DVASPECT_CONTENT,
        lindex: -1,
        tymed: TYMED_HGLOBAL,
    }
}

/// Inspect an OLE IDataObject for CF_HDROP paths.
/// Returns `Some(paths)` when paths were read, or `None` if CF_HDROP is absent/unreadable.
unsafe fn read_data_object_paths(data_obj: *mut IDataObject) -> Option<Vec<PathBuf>> {
    if data_obj.is_null() {
        return None;
    }
    let vtbl = (*data_obj).lp_vtbl;
    if vtbl.is_null() {
        return None;
    }
    let fmt = hdrop_format();
    let mut medium = STGMEDIUM {
        tymed: 0,
        h_global: null_mut(),
        p_unk_for_release: null_mut(),
    };
    let hr = ((*vtbl).get_data)(data_obj, &fmt, &mut medium);
    if hr != S_OK {
        return None;
    }
    let paths = if medium.tymed == TYMED_HGLOBAL && !medium.h_global.is_null() {
        extract_hdrop_paths(medium.h_global as HDROP)
    } else {
        Vec::new()
    };
    ReleaseStgMedium(&mut medium);
    Some(paths)
}

unsafe fn data_object_accepts_hdrop(data_obj: *mut IDataObject) -> bool {
    if data_obj.is_null() {
        return false;
    }
    let vtbl = (*data_obj).lp_vtbl;
    if vtbl.is_null() {
        return false;
    }
    let fmt = hdrop_format();
    ((*vtbl).query_get_data)(data_obj, &fmt) == S_OK
}

// ---------------- COM IDropTarget Object & VTable ----------------

#[repr(C)]
struct IDropTargetVtbl {
    query_interface: unsafe extern "system" fn(*mut MaskForgeDropTarget, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut MaskForgeDropTarget) -> u32,
    release: unsafe extern "system" fn(*mut MaskForgeDropTarget) -> u32,
    drag_enter: unsafe extern "system" fn(*mut MaskForgeDropTarget, *mut IDataObject, DWORD, POINTL, *mut DWORD) -> HRESULT,
    drag_over: unsafe extern "system" fn(*mut MaskForgeDropTarget, DWORD, POINTL, *mut DWORD) -> HRESULT,
    drag_leave: unsafe extern "system" fn(*mut MaskForgeDropTarget) -> HRESULT,
    drop: unsafe extern "system" fn(*mut MaskForgeDropTarget, *mut IDataObject, DWORD, POINTL, *mut DWORD) -> HRESULT,
}

#[repr(C)]
pub struct MaskForgeDropTarget {
    lp_vtbl: *const IDropTargetVtbl,
    ref_count: AtomicU32,
    hwnd: HWND,
    callbacks: DropCallbacks,
    cached_effect: DWORD,
    cached_hover: Option<DragHoverState>,
}

static DROP_TARGET_VTBL: IDropTargetVtbl = IDropTargetVtbl {
    query_interface: dt_query_interface,
    add_ref: dt_add_ref,
    release: dt_release,
    drag_enter: dt_drag_enter,
    drag_over: dt_drag_over,
    drag_leave: dt_drag_leave,
    drop: dt_drop,
};

unsafe extern "system" fn dt_query_interface(
    this: *mut MaskForgeDropTarget,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() || riid.is_null() {
        return E_POINTER;
    }
    let iid = *riid;
    if iid == IID_IUNKNOWN || iid == IID_IDROPTARGET {
        *ppv = this as *mut c_void;
        dt_add_ref(this);
        S_OK
    } else {
        *ppv = null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn dt_add_ref(this: *mut MaskForgeDropTarget) -> u32 {
    (*this).ref_count.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn dt_release(this: *mut MaskForgeDropTarget) -> u32 {
    let prev = (*this).ref_count.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        fence(Ordering::Acquire);
        drop(Box::from_raw(this));
    }
    prev - 1
}

unsafe extern "system" fn dt_drag_enter(
    this: *mut MaskForgeDropTarget,
    data_obj: *mut IDataObject,
    _key_state: DWORD,
    _pt: POINTL,
    pdw_effect: *mut DWORD,
) -> HRESULT {
    if pdw_effect.is_null() {
        return E_POINTER;
    }
    let target = &mut *this;
    let allowed = *pdw_effect;

    if (target.callbacks.is_busy)() {
        target.cached_effect = DROPEFFECT_NONE;
        target.cached_hover = Some(DragHoverState::Busy);
        *pdw_effect = DROPEFFECT_NONE;
        (target.callbacks.on_hover_change)(target.hwnd, target.cached_hover.clone());
        return S_OK;
    }

    let (effect, hover) = if let Some(paths) = read_data_object_paths(data_obj) {
        let cls = classify_dropped_paths(&paths);
        if !cls.dxf_files.is_empty() {
            let eff = if (allowed & DROPEFFECT_COPY) != 0 {
                DROPEFFECT_COPY
            } else {
                allowed
            };
            (
                eff,
                Some(DragHoverState::ValidDxf {
                    first_name: display_name(&cls.dxf_files[0]),
                    dxf_count: cls.dxf_files.len(),
                    ignored_count: cls.ignored_count,
                }),
            )
        } else {
            (
                DROPEFFECT_NONE,
                Some(DragHoverState::InvalidFiles {
                    first_name: cls.first_ignored_name.unwrap_or_else(|| "file".to_string()),
                    count: cls.ignored_count.max(1),
                }),
            )
        }
    } else if data_object_accepts_hdrop(data_obj) {
        let eff = if (allowed & DROPEFFECT_COPY) != 0 {
            DROPEFFECT_COPY
        } else {
            allowed
        };
        (
            eff,
            Some(DragHoverState::ValidDxf {
                first_name: ".dxf file".to_string(),
                dxf_count: 1,
                ignored_count: 0,
            }),
        )
    } else {
        (DROPEFFECT_NONE, None)
    };

    target.cached_effect = effect;
    target.cached_hover = hover.clone();
    *pdw_effect = effect;
    (target.callbacks.on_hover_change)(target.hwnd, hover);
    S_OK
}

unsafe extern "system" fn dt_drag_over(
    this: *mut MaskForgeDropTarget,
    _key_state: DWORD,
    _pt: POINTL,
    pdw_effect: *mut DWORD,
) -> HRESULT {
    if pdw_effect.is_null() {
        return E_POINTER;
    }
    let target = &mut *this;
    if (target.callbacks.is_busy)() {
        *pdw_effect = DROPEFFECT_NONE;
        if target.cached_hover != Some(DragHoverState::Busy) {
            target.cached_hover = Some(DragHoverState::Busy);
            (target.callbacks.on_hover_change)(target.hwnd, Some(DragHoverState::Busy));
        }
    } else {
        *pdw_effect = target.cached_effect & *pdw_effect;
    }
    S_OK
}

unsafe extern "system" fn dt_drag_leave(this: *mut MaskForgeDropTarget) -> HRESULT {
    let target = &mut *this;
    target.cached_effect = DROPEFFECT_NONE;
    target.cached_hover = None;
    (target.callbacks.on_hover_change)(target.hwnd, None);
    S_OK
}

unsafe extern "system" fn dt_drop(
    this: *mut MaskForgeDropTarget,
    data_obj: *mut IDataObject,
    _key_state: DWORD,
    _pt: POINTL,
    pdw_effect: *mut DWORD,
) -> HRESULT {
    let target = &mut *this;
    let busy = (target.callbacks.is_busy)();
    let paths = if busy {
        None
    } else {
        read_data_object_paths(data_obj)
    };

    target.cached_effect = DROPEFFECT_NONE;
    target.cached_hover = None;
    (target.callbacks.on_hover_change)(target.hwnd, None);

    if let Some(files) = paths {
        let cls = classify_dropped_paths(&files);
        if !pdw_effect.is_null() {
            *pdw_effect = if cls.dxf_files.is_empty() {
                DROPEFFECT_NONE
            } else {
                DROPEFFECT_COPY & *pdw_effect
            };
        }
        // Defer modal Save-As via PostMessageW so Drop returns immediately and never stalls Explorer.
        (target.callbacks.on_drop_paths)(target.hwnd, files);
    } else if !pdw_effect.is_null() {
        *pdw_effect = DROPEFFECT_NONE;
    }
    S_OK
}

/// Register our OLE IDropTarget on `hwnd`. Returns true if OLE registration succeeded.
pub unsafe fn register_ole_drop_target(hwnd: HWND, callbacks: DropCallbacks) -> bool {
    let target = Box::into_raw(Box::new(MaskForgeDropTarget {
        lp_vtbl: &DROP_TARGET_VTBL,
        ref_count: AtomicU32::new(1),
        hwnd,
        callbacks,
        cached_effect: DROPEFFECT_NONE,
        cached_hover: None,
    }));
    let hr = RegisterDragDrop(hwnd, target as *mut c_void);
    // Release our initial ref; if RegisterDragDrop succeeded, OLE holds its own AddRef until RevokeDragDrop.
    dt_release(target);
    hr == S_OK
}

/// Revoke OLE IDropTarget registration cleanly before destroying `hwnd`.
pub unsafe fn revoke_ole_drop_target(hwnd: HWND) {
    let _ = RevokeDragDrop(hwnd);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_mixed_and_case_insensitive_dxf_drops() {
        let paths = vec![
            PathBuf::from(r"C:\tmp\notes.txt"),
            PathBuf::from(r"C:\tmp\pattern_a.DXF"),
            PathBuf::from(r"C:\tmp\preview.png"),
            PathBuf::from(r"C:\tmp\pattern_b.dxf"),
        ];
        let cls = classify_dropped_paths(&paths);
        assert_eq!(cls.dxf_files.len(), 2);
        assert_eq!(cls.dxf_files[0], PathBuf::from(r"C:\tmp\pattern_a.DXF"));
        assert_eq!(cls.dxf_files[1], PathBuf::from(r"C:\tmp\pattern_b.dxf"));
        assert_eq!(cls.ignored_count, 2);
        assert_eq!(cls.first_ignored_name.as_deref(), Some("notes.txt"));
    }

    #[test]
    fn rejects_non_dxf_only_drops() {
        let paths = vec![PathBuf::from(r"C:\tmp\drawing.dwg")];
        let cls = classify_dropped_paths(&paths);
        assert!(cls.dxf_files.is_empty());
        assert_eq!(cls.ignored_count, 1);
        assert_eq!(cls.first_ignored_name.as_deref(), Some("drawing.dwg"));
    }

    #[test]
    fn com_struct_sizes_match_win64_abi() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<GUID>(), 16);
            assert_eq!(std::mem::size_of::<POINTL>(), 8);
            assert_eq!(std::mem::size_of::<FORMATETC>(), 32);
            assert_eq!(std::mem::size_of::<STGMEDIUM>(), 24);
        }
    }
}
