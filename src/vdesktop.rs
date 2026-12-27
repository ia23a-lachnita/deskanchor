use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::{self, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use windows_sys::core::{GUID, HRESULT};
use windows_sys::Win32::Foundation::{E_NOINTERFACE, HWND, S_OK};
use windows_sys::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
};
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

const CLSID_IMMERSIVE_SHELL: GUID = GUID::from_u128(0xC2F03A33_21F5_47FA_B4BB_156362A2F239);
const CLSID_VIRTUAL_DESKTOP_MANAGER_INTERNAL: GUID =
    GUID::from_u128(0xC5E0CDCA_7B6E_41B2_9FC4_D93975CC467B);
const CLSID_VIRTUAL_NOTIFICATION_SERVICE: GUID =
    GUID::from_u128(0xA501FDEC_4A09_464C_AE4E_1B9C21B84918);

const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_C000_000000000046);
const IID_ISERVICE_PROVIDER: GUID = GUID::from_u128(0x6D5140C1_7436_11CE_8034_00AA006009FA);
const IID_IAPPLICATION_VIEW_COLLECTION: GUID =
    GUID::from_u128(0x1841C6D7_4F9D_42C0_AF41_8747538F10E5);
const IID_IVIRTUAL_DESKTOP: GUID = GUID::from_u128(0x3F07F4BE_B107_441A_AF0F_39D82529072C);
const IID_IVIRTUAL_DESKTOP_MANAGER_INTERNAL: GUID =
    GUID::from_u128(0x53F5CA0B_158F_4124_900C_057158060B27);
const IID_IVIRTUAL_DESKTOP_NOTIFICATION_SERVICE: GUID =
    GUID::from_u128(0x0CD45E71_D927_4F15_8B0A_8FEF525337BF);
const IID_IVIRTUAL_DESKTOP_NOTIFICATION: GUID =
    GUID::from_u128(0xB9E5E94D_233E_49AB_AF5C_2B4541C3AADE);

pub fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

pub fn format_guid(g: &GUID) -> String {
    format!(
        "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7]
    )
}

#[repr(C)]
struct IUnknownVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct IServiceProviderVtbl {
    base: IUnknownVtbl,
    query_service: unsafe extern "system" fn(
        *mut c_void,
        *const GUID,
        *const GUID,
        *mut *mut c_void,
    ) -> HRESULT,
}

#[repr(C)]
struct IObjectArrayVtbl {
    base: IUnknownVtbl,
    get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    get_at: unsafe extern "system" fn(*mut c_void, u32, *const GUID, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IVirtualDesktopVtbl {
    base: IUnknownVtbl,
    is_view_visible: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i32) -> HRESULT,
    get_id: unsafe extern "system" fn(*mut c_void, *mut GUID) -> HRESULT,
}

#[repr(C)]
struct IApplicationViewCollectionVtbl {
    base: IUnknownVtbl,
    get_views: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    get_views_by_zorder: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    get_views_by_aumid:
        unsafe extern "system" fn(*mut c_void, *const u16, *mut *mut c_void) -> HRESULT,
    get_view_for_hwnd: unsafe extern "system" fn(*mut c_void, HWND, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IVirtualDesktopManagerInternalVtbl {
    base: IUnknownVtbl,
    get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    move_view_to_desktop: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT,
    can_view_move_desktops: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i32) -> HRESULT,
    get_current_desktop: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    get_desktops: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    get_adjacent_desktop:
        unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut *mut c_void) -> HRESULT,
    switch_desktop: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    switch_desktop_and_move_fg: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    create_desktop: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    move_desktop: unsafe extern "system" fn(*mut c_void, *mut c_void, i32) -> HRESULT,
    remove_desktop: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT,
    find_desktop: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IVirtualDesktopNotificationServiceVtbl {
    base: IUnknownVtbl,
    register: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut u32) -> HRESULT,
    unregister: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
}

#[repr(C)]
struct IVirtualDesktopNotificationVtbl {
    base: IUnknownVtbl,
    virtual_desktop_created: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    virtual_desktop_destroy_begin:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT,
    virtual_desktop_destroy_failed:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT,
    virtual_desktop_destroyed:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT,
    virtual_desktop_moved:
        unsafe extern "system" fn(*mut c_void, *mut c_void, i64, i64) -> HRESULT,
    virtual_desktop_name_changed:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT,
    view_virtual_desktop_changed: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    current_virtual_desktop_changed:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT,
    virtual_desktop_wallpaper_changed:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT,
    virtual_desktop_switched: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    remote_virtual_desktop_connected: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
}

unsafe fn com_release(ptr: *mut c_void) {
    if !ptr.is_null() {
        let vtbl = *(ptr as *const *const IUnknownVtbl);
        ((*vtbl).release)(ptr);
    }
}

unsafe fn desktop_get_id(desktop: *mut c_void) -> Result<GUID, HRESULT> {
    if desktop.is_null() {
        return Err(-1);
    }
    let vtbl = *(desktop as *const *const IVirtualDesktopVtbl);
    let mut guid = GUID::from_u128(0);
    let hr = ((*vtbl).get_id)(desktop, &mut guid);
    if hr < 0 {
        Err(hr)
    } else {
        Ok(guid)
    }
}

/// Queue of `(old_desktop_guid, new_desktop_guid)` pushed by COM notifications.
static SWITCH_QUEUE: Mutex<VecDeque<(GUID, GUID)>> = Mutex::new(VecDeque::new());

pub fn pop_desktop_switches() -> Vec<(GUID, GUID)> {
    let mut out = Vec::new();
    if let Ok(mut q) = SWITCH_QUEUE.lock() {
        while let Some(item) = q.pop_front() {
            out.push(item);
        }
    }
    out
}

#[repr(C)]
struct NotificationObject {
    vtbl: *const IVirtualDesktopNotificationVtbl,
    ref_count: AtomicU32,
    notify_hwnd: isize,
    notify_msg: u32,
}

static NOTIFICATION_VTBL: IVirtualDesktopNotificationVtbl = IVirtualDesktopNotificationVtbl {
    base: IUnknownVtbl {
        query_interface: notif_query_interface,
        add_ref: notif_add_ref,
        release: notif_release,
    },
    virtual_desktop_created: notif_noop_1,
    virtual_desktop_destroy_begin: notif_noop_2,
    virtual_desktop_destroy_failed: notif_noop_2,
    virtual_desktop_destroyed: notif_noop_2,
    virtual_desktop_moved: notif_noop_moved,
    virtual_desktop_name_changed: notif_noop_2,
    view_virtual_desktop_changed: notif_noop_1,
    current_virtual_desktop_changed: notif_current_desktop_changed,
    virtual_desktop_wallpaper_changed: notif_noop_2,
    virtual_desktop_switched: notif_noop_1,
    remote_virtual_desktop_connected: notif_noop_1,
};

unsafe extern "system" fn notif_query_interface(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() || riid.is_null() {
        return E_NOINTERFACE;
    }
    let r = &*riid;
    if std::env::var_os("DESKANCHOR_DEBUG").is_some() {
        eprintln!("[deskanchor] notif QI: {}", format_guid(r));
    }
    if guid_eq(r, &IID_IUNKNOWN) || guid_eq(r, &IID_IVIRTUAL_DESKTOP_NOTIFICATION) {
        *ppv = this;
        notif_add_ref(this);
        S_OK
    } else {
        *ppv = null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn notif_add_ref(this: *mut c_void) -> u32 {
    let obj = &*(this as *const NotificationObject);
    obj.ref_count.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn notif_release(this: *mut c_void) -> u32 {
    let obj = &*(this as *const NotificationObject);
    let prev = obj.ref_count.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(Box::from_raw(this as *mut NotificationObject));
    }
    prev - 1
}

unsafe extern "system" fn notif_noop_1(_this: *mut c_void, _a: *mut c_void) -> HRESULT {
    S_OK
}

unsafe extern "system" fn notif_noop_2(
    _this: *mut c_void,
    _a: *mut c_void,
    _b: *mut c_void,
) -> HRESULT {
    S_OK
}

unsafe extern "system" fn notif_noop_moved(
    _this: *mut c_void,
    _a: *mut c_void,
    _old: i64,
    _new: i64,
) -> HRESULT {
    S_OK
}

unsafe extern "system" fn notif_current_desktop_changed(
    this: *mut c_void,
    desktop_old: *mut c_void,
    desktop_new: *mut c_void,
) -> HRESULT {
    let obj = &*(this as *const NotificationObject);
    if let (Ok(old_id), Ok(new_id)) = (desktop_get_id(desktop_old), desktop_get_id(desktop_new)) {
        if let Ok(mut q) = SWITCH_QUEUE.lock() {
            q.push_back((old_id, new_id));
        }
        if obj.notify_hwnd != 0 {
            PostMessageW(obj.notify_hwnd as HWND, obj.notify_msg, 0, 0);
        }
    }
    S_OK
}

pub struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    pub fn init_sta() -> Result<Self, HRESULT> {
        let hr = unsafe { CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED as u32) };
        if hr < 0 {
            Err(hr)
        } else {
            Ok(Self { initialized: true })
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}

pub struct VDesktopApi {
    manager: *mut c_void,
    views: *mut c_void,
    notif_service: *mut c_void,
    notif_cookie: Option<u32>,
    notif_obj: *mut c_void,
}

impl VDesktopApi {
    pub fn connect() -> Result<Self, HRESULT> {
        unsafe {
            let mut sp: *mut c_void = null_mut();
            let hr = CoCreateInstance(
                &CLSID_IMMERSIVE_SHELL,
                null_mut(),
                CLSCTX_LOCAL_SERVER,
                &IID_ISERVICE_PROVIDER,
                &mut sp,
            );
            if hr < 0 || sp.is_null() {
                return Err(hr);
            }

            let sp_vtbl = *(sp as *const *const IServiceProviderVtbl);

            let mut manager: *mut c_void = null_mut();
            let hr_mgr = ((*sp_vtbl).query_service)(
                sp,
                &CLSID_VIRTUAL_DESKTOP_MANAGER_INTERNAL,
                &IID_IVIRTUAL_DESKTOP_MANAGER_INTERNAL,
                &mut manager,
            );
            if hr_mgr < 0 || manager.is_null() {
                com_release(sp);
                return Err(hr_mgr);
            }

            let mut views: *mut c_void = null_mut();
            let hr_views = ((*sp_vtbl).query_service)(
                sp,
                &IID_IAPPLICATION_VIEW_COLLECTION,
                &IID_IAPPLICATION_VIEW_COLLECTION,
                &mut views,
            );
            if hr_views < 0 || views.is_null() {
                com_release(manager);
                com_release(sp);
                return Err(hr_views);
            }

            let mut notif_service: *mut c_void = null_mut();
            let _ = ((*sp_vtbl).query_service)(
                sp,
                &CLSID_VIRTUAL_NOTIFICATION_SERVICE,
                &IID_IVIRTUAL_DESKTOP_NOTIFICATION_SERVICE,
                &mut notif_service,
            );

            com_release(sp);

            Ok(Self {
                manager,
                views,
                notif_service,
                notif_cookie: None,
                notif_obj: null_mut(),
            })
        }
    }

    pub fn register_notifications(&mut self, notify_hwnd: HWND, msg: u32) -> Result<(), HRESULT> {
        if self.notif_service.is_null() {
            return Err(-1);
        }
        unsafe {
            let obj = Box::new(NotificationObject {
                vtbl: &NOTIFICATION_VTBL,
                ref_count: AtomicU32::new(1),
                notify_hwnd: notify_hwnd as isize,
                notify_msg: msg,
            });
            let raw = Box::into_raw(obj) as *mut c_void;
            let vtbl = *(self.notif_service as *const *const IVirtualDesktopNotificationServiceVtbl);
            let mut cookie: u32 = 0;
            let hr = ((*vtbl).register)(self.notif_service, raw, &mut cookie);
            if hr < 0 {
                com_release(raw);
                return Err(hr);
            }
            self.notif_cookie = Some(cookie);
            self.notif_obj = raw;
            Ok(())
        }
    }

    pub fn desktop_count(&self) -> Result<u32, HRESULT> {
        unsafe {
            let vtbl = *(self.manager as *const *const IVirtualDesktopManagerInternalVtbl);
            let mut count: u32 = 0;
            let hr = ((*vtbl).get_count)(self.manager, &mut count);
            if hr < 0 {
                Err(hr)
            } else {
                Ok(count)
            }
        }
    }

    pub fn current_desktop_id(&self) -> Result<GUID, HRESULT> {
        unsafe {
            let vtbl = *(self.manager as *const *const IVirtualDesktopManagerInternalVtbl);
            let mut desktop: *mut c_void = null_mut();
            let hr = ((*vtbl).get_current_desktop)(self.manager, &mut desktop);
            if hr < 0 || desktop.is_null() {
                return Err(hr);
            }
            let id = desktop_get_id(desktop);
            com_release(desktop);
            id
        }
    }

    pub fn list_desktop_ids(&self) -> Result<Vec<GUID>, HRESULT> {
        unsafe {
            let vtbl = *(self.manager as *const *const IVirtualDesktopManagerInternalVtbl);
            let mut arr: *mut c_void = null_mut();
            let hr = ((*vtbl).get_desktops)(self.manager, &mut arr);
            if hr < 0 || arr.is_null() {
                return Err(hr);
            }

            let arr_vtbl = *(arr as *const *const IObjectArrayVtbl);
            let mut count: u32 = 0;
            let hr_c = ((*arr_vtbl).get_count)(arr, &mut count);
            if hr_c < 0 {
                com_release(arr);
                return Err(hr_c);
            }

            let mut out = Vec::with_capacity(count as usize);
            for i in 0..count {
                let mut desktop: *mut c_void = null_mut();
                let hr_at = ((*arr_vtbl).get_at)(arr, i, &IID_IVIRTUAL_DESKTOP, &mut desktop);
                if hr_at >= 0 && !desktop.is_null() {
                    if let Ok(id) = desktop_get_id(desktop) {
                        out.push(id);
                    }
                    com_release(desktop);
                }
            }
            com_release(arr);
            Ok(out)
        }
    }

    pub fn move_hwnd_to_desktop(&self, hwnd: HWND, target_id: &GUID) -> Result<(), HRESULT> {
        unsafe {
            let views_vtbl = *(self.views as *const *const IApplicationViewCollectionVtbl);
            let mut view: *mut c_void = null_mut();
            let hr_v = ((*views_vtbl).get_view_for_hwnd)(self.views, hwnd, &mut view);
            if hr_v < 0 || view.is_null() {
                return Err(hr_v);
            }

            let mgr_vtbl = *(self.manager as *const *const IVirtualDesktopManagerInternalVtbl);
            let mut desktop: *mut c_void = null_mut();
            let hr_d = ((*mgr_vtbl).find_desktop)(self.manager, target_id, &mut desktop);
            if hr_d < 0 || desktop.is_null() {
                com_release(view);
                return Err(hr_d);
            }

            let hr_m = ((*mgr_vtbl).move_view_to_desktop)(self.manager, view, desktop);
            com_release(desktop);
            com_release(view);

            if hr_m < 0 {
                Err(hr_m)
            } else {
                Ok(())
            }
        }
    }
}

impl Drop for VDesktopApi {
    fn drop(&mut self) {
        unsafe {
            if let Some(cookie) = self.notif_cookie.take() {
                if !self.notif_service.is_null() {
                    let vtbl =
                        *(self.notif_service as *const *const IVirtualDesktopNotificationServiceVtbl);
                    let _ = ((*vtbl).unregister)(self.notif_service, cookie);
                }
            }
            if !self.notif_obj.is_null() {
                com_release(self.notif_obj);
                self.notif_obj = ptr::null_mut();
            }
            com_release(self.notif_service);
            com_release(self.views);
            com_release(self.manager);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::zeroed;
    use std::ptr::null;
    use std::thread;
    use std::time::Duration;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, PeekMessageW, RegisterClassW, ShowWindow,
        TranslateMessage, DispatchMessageW, CW_USEDEFAULT, MSG, PM_REMOVE, SW_SHOWNOACTIVATE,
        WNDCLASSW, WS_OVERLAPPEDWINDOW,
    };

    #[test]
    fn verify_move_hwnd_to_other_desktop() {
        let _com = ComGuard::init_sta().expect("COM init");
        let api = VDesktopApi::connect().expect("VDesktopApi connect");
        let cur = api.current_desktop_id().expect("current_desktop_id");
        let all = api.list_desktop_ids().expect("list_desktop_ids");
        assert!(!all.is_empty(), "expected at least 1 desktop");
        let Some(other) = all.iter().find(|g| !guid_eq(g, &cur)) else {
            return; // only 1 desktop exists
        };

        unsafe {
            let hinst = GetModuleHandleW(null());
            let cls: Vec<u16> = "DeskAnchorUnitTestWnd\0".encode_utf16().collect();
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(DefWindowProcW),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: null_mut(),
                hCursor: null_mut(),
                hbrBackground: null_mut(),
                lpszMenuName: null(),
                lpszClassName: cls.as_ptr(),
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                0,
                cls.as_ptr(),
                cls.as_ptr(),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                200,
                100,
                null_mut(),
                null_mut(),
                hinst,
                null(),
            );
            assert!(!hwnd.is_null());
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);

            let mut moved = Err(-1);
            for _ in 0..20 {
                let mut msg: MSG = zeroed();
                while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                moved = api.move_hwnd_to_desktop(hwnd, other);
                if moved.is_ok() {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            DestroyWindow(hwnd);
            assert!(moved.is_ok(), "move_hwnd_to_desktop failed: {:?}", moved);
        }
    }
}
